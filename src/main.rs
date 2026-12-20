use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use antenna_core::broadcast::{MINUTE, Snapshot, dashboard_scores, fetch_listings};
#[cfg(test)]
use antenna_sports::{Program, apply_airing_detail, local_sports_view, parse_schedule};
use antenna_sports::{affiliate_view, render_page, render_page_with_watch_links};
use anyhow::Result;
use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use chrono::{Timelike, Utc};
use chrono_tz::America::Chicago;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{Mutex, watch},
};
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

const PORT: u16 = 8790;

type Loader = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<String>> + Send>> + Send + Sync>;
type Outcome = Option<std::result::Result<String, String>>;

#[derive(Clone)]
struct AppState {
    loader: Loader,
    cache: Arc<Mutex<Cache>>,
}

#[derive(Default)]
struct Cache {
    page: Option<CachedPage>,
    refresh: Option<watch::Receiver<Outcome>>,
}

impl AppState {
    fn new(loader: Loader) -> Self {
        Self {
            loader,
            cache: Arc::new(Mutex::new(Cache::default())),
        }
    }

    // Publish the flight under the lock before spawning: all callers join it.
    async fn flight(&self, retry: bool) -> watch::Receiver<Outcome> {
        let mut cache = self.cache.lock().await;
        if let Some(rx) = &cache.refresh {
            let failed = matches!(&*rx.borrow(), Some(Err(_)));
            let fresh = cache
                .page
                .as_ref()
                .is_some_and(|p| p.created.elapsed() < Duration::from_secs(120));
            if rx.borrow().is_none() || fresh || (failed && !retry) {
                return rx.clone();
            }
        }
        let (tx, rx) = watch::channel(None);
        cache.refresh = Some(rx.clone());
        let state = self.clone();
        tokio::spawn(async move {
            // A detached worker survives request cancellation; the join also contains panics.
            let loader = state.loader.clone();
            let task = tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(30), loader()).await
            });
            let result = match task.await {
                Ok(Ok(Ok(html))) => Ok(html),
                other => {
                    warn!(?other, "schedule refresh failed");
                    Err("The schedule source did not answer. Please retry.".to_string())
                }
            };
            let mut cache = state.cache.lock().await;
            if let Ok(html) = &result {
                cache.page = Some(CachedPage {
                    created: Instant::now(),
                    html: html.clone(),
                });
            }
            tx.send_replace(Some(result));
        });
        rx
    }
}

struct CachedPage {
    created: Instant,
    html: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let guide = Arc::new(Mutex::new(GuideCache::default()));
    let watch_links = Arc::new(jellyfin_watch_links());
    let state = AppState::new(Arc::new(move || {
        let guide = guide.clone();
        let watch_links = watch_links.clone();
        Box::pin(async move { build_live_page(&guide, &watch_links).await })
    }));
    let app = Router::new()
        .route("/health", get(health))
        .route("/sports/health", get(health))
        .route("/sports/refresh", get(refresh).post(retry_refresh))
        // Tailscale Serve strips the /sports mount prefix.
        .route("/refresh", get(refresh).post(retry_refresh))
        .fallback(get(index))
        .with_state(state)
        .layer(TraceLayer::new_for_http());

    let listener = TcpListener::bind(("127.0.0.1", PORT)).await?;
    info!(port = PORT, "Antenna Sports listening");
    axum::serve(listener, app).await?;
    Ok(())
}

fn jellyfin_watch_links() -> HashMap<&'static str, Url> {
    [
        ("KTBC HDTV", "ANTENNA_SPORTS_JELLYFIN_KTBC_URL"),
        ("KVUE HDTV", "ANTENNA_SPORTS_JELLYFIN_KVUE_URL"),
        ("KXAN HDTV", "ANTENNA_SPORTS_JELLYFIN_KXAN_URL"),
        ("KEYE HDTV", "ANTENNA_SPORTS_JELLYFIN_KEYE_URL"),
    ]
    .into_iter()
    .filter_map(|(station, variable)| {
        let value = std::env::var(variable).ok()?;
        match Url::parse(value.trim()) {
            Ok(url)
                if url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none() =>
            {
                Some((station, url))
            }
            _ => {
                warn!(variable, "ignoring invalid Jellyfin watch URL");
                None
            }
        }
    })
    .collect()
}

async fn health() -> &'static str {
    "ok"
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}

async fn index(State(state): State<AppState>) -> Response {
    {
        let cache = state.cache.lock().await;
        if let Some(page) = &cache.page
            && page.created.elapsed() < Duration::from_secs(120)
        {
            return no_store(Html(page.html.clone()).into_response());
        }
    }
    state.flight(false).await;
    no_store(Html(loading_page()).into_response())
}

async fn refresh(State(state): State<AppState>) -> Response {
    refresh_response(state, false).await
}

async fn retry_refresh(State(state): State<AppState>) -> Response {
    refresh_response(state, true).await
}

async fn refresh_response(state: AppState, retry: bool) -> Response {
    let mut rx = state.flight(retry).await;
    loop {
        let outcome = rx.borrow().clone();
        if let Some(result) = outcome {
            return no_store(match result {
                Ok(html) => Html(html).into_response(),
                Err(message) => (StatusCode::SERVICE_UNAVAILABLE, message).into_response(),
            });
        }
        if rx.changed().await.is_err() {
            return no_store(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Refresh interrupted. Please retry.",
                )
                    .into_response(),
            );
        }
    }
}

fn loading_page() -> String {
    let view = affiliate_view(&[], &Snapshot::default(), 0);
    let base = render_page(&view, 0, "—");
    let head = base
        .split("<body>")
        .next()
        .unwrap()
        .replace("<meta http-equiv=\"refresh\" content=\"300\">", "");
    format!(
        r##"{head}<body><main aria-busy="true">
<header><div class="brand">Antenna Sports</div><div class="location">Austin, TX · 78746<br>ABC · CBS · FOX · NBC</div></header>
<section><p class="eyebrow">ON YOUR ANTENNA NOW</p><h1>Finding your games.</h1><p class="subhead" id="refresh-status" role="status">Loading live sports on your antenna…</p>
<div class="live-grid" aria-hidden="true"><div class="card skeleton"></div><div class="card skeleton"></div></div>
<button id="retry" type="button" hidden>Retry refresh</button><noscript><p>JavaScript is required to load live scores. Reload this page after a moment to see the refreshed schedule.</p></noscript></section></main>
<style>.refresh-error .live-grid{{display:none}}.skeleton{{min-height:210px;background:linear-gradient(110deg,#141414 25%,#222 45%,#141414 65%);background-size:250% 100%;animation:shimmer 1.6s linear infinite}}[hidden]{{display:none!important}}@keyframes shimmer{{to{{background-position:-250% 0}}}}@media(prefers-reduced-motion:reduce){{.skeleton{{animation:none}}}}</style>
<script>
(() => {{
const retry = document.querySelector('#retry');
async function load(method) {{
 retry.hidden = true;
 const main = document.querySelector('main');
 main.classList.remove('refresh-error');
 main.querySelector('h1').textContent = 'Finding your games.';
 main.setAttribute('aria-busy','true');
 document.querySelector('#refresh-status').textContent = 'Loading live scores…';
 const controller = new AbortController();
 const timeout = setTimeout(() => controller.abort(), 35000);
 try {{
  const response = await fetch('/sports/refresh', {{method, cache:'no-store', signal:controller.signal}});
  if (!response.ok) throw new Error('Schedule refresh failed. Please retry.');
  const doc = new DOMParser().parseFromString(await response.text(), 'text/html');
  const content = doc.querySelector('main');
  if (!content) throw new Error('Invalid schedule response. Please retry.');
  main.replaceWith(content);
  const autoRefresh = doc.querySelector('meta[http-equiv="refresh"]');
  if (autoRefresh) document.head.append(autoRefresh);
 }} catch (error) {{
  main.classList.add('refresh-error');
  main.querySelector('h1').textContent = 'Signal lost.';
  main.setAttribute('aria-busy','false');
  document.querySelector('#refresh-status').textContent = 'Unable to load the schedule. Please retry.';
  retry.hidden = false;
 }} finally {{ clearTimeout(timeout); }}
}}
retry.addEventListener('click', () => load('POST'));
load('GET');
}})();
</script></body></html>"##
    )
}

#[derive(Default)]
struct GuideCache {
    listings: Vec<Value>,
    snapshot: Snapshot,
}

impl GuideCache {
    fn active(&self, listings: &[Value], time: i64) -> (Vec<Value>, Value) {
        let mut active: Vec<_> = listings
            .iter()
            .filter(|p| {
                !p["tier"].is_null()
                    && p["start"]
                        .as_i64()
                        .is_some_and(|s| s <= time + 1440 * MINUTE)
                    && p["end"].as_i64().is_some_and(|e| e >= time - 90 * MINUTE)
            })
            .cloned()
            .collect();
        // Carry a live event through midnight even if it has left the new guide day.
        let mut previous = json!({});
        for row in &self.listings {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let score = &self.snapshot.scores[id];
            if score["state"] != "live" {
                continue;
            }
            if let Some(slot) = active.iter_mut().find(|p| p["id"] == id) {
                if slot["title"] != row["title"] || slot["league"] != row["league"] {
                    continue;
                }
                slot["held"] = json!(true);
            } else if row["end"].as_i64().is_some_and(|e| {
                e <= time
                    && (time - e <= 90 * MINUTE
                        || score["checked"]
                            .as_i64()
                            .is_some_and(|checked| time - checked <= 90 * MINUTE))
            }) {
                let mut held = row.clone();
                held["held"] = json!(true);
                active.push(held);
            } else {
                continue;
            }
            previous[id] = score.clone();
        }
        active.sort_by_key(|p| p["start"].as_i64());
        (active, previous)
    }
}

async fn build_live_page(
    cache: &Mutex<GuideCache>,
    watch_links: &HashMap<&str, Url>,
) -> Result<String> {
    let now = Utc::now().with_timezone(&Chicago);
    let time = now.timestamp_millis();
    let mut cache = cache.lock().await;
    let (listings, partial) = fetch_listings(time, &cache.listings).await?;
    if partial {
        warn!("one or more affiliate pages unavailable");
    }
    let (active, previous) = cache.active(&listings, time);
    let mut snapshot = dashboard_scores(&active, &previous, time).await;
    if snapshot.requested > 0 {
        require_available_source(&[
            snapshot.succeeded > 0,
            snapshot
                .scores
                .as_object()
                .is_some_and(|s| s.values().any(|v| v["checked"] == time)),
        ])?;
    }
    for (id, game) in &cache.snapshot.games {
        if !snapshot.scores[id].is_null() && !snapshot.games.contains_key(id) {
            snapshot.games.insert(id.clone(), game.clone());
        }
    }
    let view = affiliate_view(&active, &snapshot, time);
    cache.listings = listings;
    for p in active.into_iter().filter(|p| p["held"] == true) {
        if !cache.listings.iter().any(|q| q["id"] == p["id"]) {
            cache.listings.push(p);
        }
    }
    cache.snapshot = snapshot;
    let now_minutes = (now.hour() * 60 + now.minute()) as i32;
    Ok(render_page_with_watch_links(
        &view,
        now_minutes,
        &now.format("%-I:%M %p").to_string(),
        watch_links,
    ))
}

// Legacy grid capture compatibility tests; production uses affiliate pages above.
#[cfg(test)]
fn is_supported_listing(program: &Program) -> bool {
    let supported = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.contains("football")
            || name.contains("nfl")
            || name.contains("baseball")
            || name.contains("world series")
    };
    supported(&program.title)
        || program
            .detail_url
            .as_deref()
            .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
            .is_some_and(|slug| supported(&slug.replace('-', " ")))
}

fn require_available_source(available: &[bool]) -> Result<()> {
    anyhow::ensure!(
        available.iter().any(|ok| *ok),
        "all current scoreboard sources failed"
    );
    Ok(())
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;

    #[test]
    fn held_overtime_survives_midnight_and_an_extended_delay() {
        let end = antenna_core::broadcast::event_start("2026-12-20T05:30Z").unwrap();
        let now = end + 100 * MINUTE;
        let listing = json!({"id":"game","league":"football/nfl","network":"CBS","tier":5,"start":end-180*MINUTE,"end":end});
        let cache = GuideCache {
            listings: vec![listing],
            snapshot: Snapshot {
                scores: json!({"game":{"eventId":"e","state":"live","checked":now-MINUTE}}),
                ..Default::default()
            },
        };
        let (active, previous) = cache.active(&[], now);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["held"], true);
        assert_eq!(previous["game"]["eventId"], "e");
        assert!(cache.active(&[], now + 1440 * MINUTE).0.is_empty());
    }

    // Exercise the real refresh without binding a port or talking to a running app.
    #[tokio::test]
    #[ignore = "reads public affiliate and scoreboard endpoints"]
    async fn live_affiliate_page() {
        let guide = Mutex::new(GuideCache::default());
        let page = tokio::time::timeout(
            Duration::from_secs(30),
            build_live_page(&guide, &HashMap::new()),
        )
        .await
        .unwrap()
        .unwrap();
        let cache = guide.lock().await;
        assert!(!cache.listings.is_empty());
        assert!(page.contains("Next 24 hours"));
        println!(
            "{} listings, {} matched games, {} cards",
            cache.listings.len(),
            cache.snapshot.games.len(),
            page.matches("<article").count()
        );
    }

    #[test]
    fn episode_details_do_not_relabel_a_studio_show_or_named_game() {
        let mut slot = parse_schedule(include_str!("../tests/fixtures/afternoon.html"))
            .unwrap()
            .into_iter()
            .find(|p| p.airing_id.as_deref() == Some("airing-276532"))
            .unwrap();
        for original in [
            "College Football Scoreboard",
            "Saturday Football Roundtable",
            "West at East",
        ] {
            slot.title = original.into();
            apply_airing_detail(&mut slot, include_str!("../tests/fixtures/detail.html"));
            assert_eq!(slot.title, original);
        }
        slot.title = "College Football".into();
        apply_airing_detail(&mut slot, include_str!("../tests/fixtures/detail.html"));
        assert_eq!(slot.title, "Ohio State at Penn State");
    }

    #[test]
    fn named_grid_matchup_keeps_its_sport_from_the_guide_series() {
        let mut slot = parse_schedule(include_str!("../tests/fixtures/afternoon.html"))
            .unwrap()
            .into_iter()
            .find(|p| p.airing_id.as_deref() == Some("airing-276532"))
            .unwrap();
        slot.title = "West at East".into();
        assert!(is_supported_listing(&slot));
        slot.detail_url =
            Some("https://www.ontvtonight.com/guide/listings/123/college-basketball/".into());
        assert!(!is_supported_listing(&slot));
    }

    fn fake() -> (AppState, Arc<AtomicUsize>, Arc<Semaphore>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let (c, g) = (calls.clone(), gate.clone());
        let state = AppState::new(Arc::new(move || {
            let (c, g) = (c.clone(), g.clone());
            Box::pin(async move {
                let n = c.fetch_add(1, Ordering::SeqCst);
                g.acquire().await.unwrap().forget();
                if n == 0 {
                    anyhow::bail!("fake source unavailable");
                }
                Ok("<html><body><main>loaded</main></body></html>".into())
            })
        }));
        (state, calls, gate)
    }

    #[test]
    fn rejects_total_source_failure_but_accepts_empty_successful_scoreboards() {
        assert!(require_available_source(&[false, false, false]).is_err());
        assert!(require_available_source(&[false, true, false]).is_ok());
    }

    // Manual browser harness: never compiled into the production binary.
    #[tokio::test]
    #[ignore]
    async fn browser_fixture_server() {
        let calls = Arc::new(AtomicUsize::new(0));
        let state = AppState::new(Arc::new(move || {
            let calls = calls.clone();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    anyhow::bail!("fixture outage");
                }
                Ok(render_page(
                    &local_sports_view(Vec::new(), &[], 0),
                    0,
                    "12:00 PM",
                ))
            })
        }));
        let app = Router::new()
            .route("/sports/refresh", get(refresh).post(retry_refresh))
            // Tailscale Serve strips the /sports mount prefix.
            .route("/refresh", get(refresh).post(retry_refresh))
            .fallback(get(index))
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:18790").await.unwrap();
        axum::serve(listener, app).await.unwrap();
    }

    #[tokio::test]
    async fn immediate_shell_deduplicates_survives_disconnect_errors_and_explicit_retry() {
        let (state, calls, gate) = fake();
        let response = tokio::time::timeout(Duration::from_secs(1), index(State(state.clone())))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("aria-busy=\"true\""));
        assert!(!body.contains("<meta http-equiv=\"refresh\""));
        let disconnected = tokio::spawn(refresh(State(state.clone())));
        tokio::task::yield_now().await;
        disconnected.abort();
        let mut visitors = Vec::new();
        let mut waiters = Vec::new();
        for _ in 0..10 {
            visitors.push(tokio::spawn(index(State(state.clone()))));
            waiters.push(tokio::spawn(refresh(State(state.clone()))));
        }
        for visitor in visitors {
            assert_eq!(visitor.await.unwrap().status(), StatusCode::OK);
        }
        assert!(waiters.iter().all(|waiter| !waiter.is_finished()));
        gate.add_permits(1);
        for waiter in waiters {
            let response = waiter.await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
        assert_eq!(
            refresh(State(state.clone())).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            refresh(State(state.clone())).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let retry = tokio::spawn(retry_refresh(State(state.clone())));
        tokio::task::yield_now().await;
        let other = tokio::spawn(refresh(State(state.clone())));
        gate.add_permits(1);
        assert_eq!(retry.await.unwrap().status(), StatusCode::OK);
        assert_eq!(other.await.unwrap().status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let fresh = index(State(state.clone())).await;
        let body = axum::body::to_bytes(fresh.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8(body.to_vec()).unwrap().contains("loaded"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        state.cache.lock().await.page.as_mut().unwrap().created =
            Instant::now() - Duration::from_secs(120);
        let stale = index(State(state.clone())).await;
        let body = axum::body::to_bytes(stale.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8(body.to_vec())
                .unwrap()
                .contains("aria-busy")
        );
        gate.add_permits(1);
        assert_eq!(refresh(State(state.clone())).await.status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
