use super::{
    CLIENT, Game, LazyLock, MINUTE, game_status, local_day, match_games, ms, parse_scores, text,
};
use anyhow::{Result, ensure};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use tokio::sync::Mutex;

const API: &str = "https://site.api.espn.com/apis/site/v2/sports";
type Cache = HashMap<(String, String), i64>;
static LAST_FETCH: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

/// Scheduler wire format, keyed by listing id. Scores never include provider-only fields.
pub async fn refresh_scores(active: &[Value], previous: &Value, now: i64) -> Value {
    let mut cache = LAST_FETCH.lock().await;
    refresh_with(active, previous, now, &mut cache, request_json)
        .await
        .scores
}

/// Dashboard refreshes are already single-flight and cached by the HTTP server.
/// Preserve raw team scores/ranks here without changing the scheduler JSON.
#[derive(Default)]
pub struct Snapshot {
    pub scores: Value,
    pub games: HashMap<String, Game>,
    pub requested: usize,
    pub succeeded: usize,
}
pub async fn dashboard_scores(active: &[Value], previous: &Value, now: i64) -> Snapshot {
    refresh_with(active, previous, now, &mut Cache::new(), request_json).await
}
async fn request_json(url: String) -> Result<Value> {
    let response = CLIENT
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await?;
    ensure!(
        response.status().is_success(),
        "ESPN HTTP {}",
        response.status()
    );
    Ok(response.json().await?)
}
fn finished(score: &Value) -> bool {
    matches!(text(&score["state"]), "final" | "canceled")
}

async fn refresh_with<F, Fut>(
    active: &[Value],
    previous: &Value,
    now: i64,
    cache: &mut Cache,
    request: F,
) -> Snapshot
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut result = Snapshot {
        scores: json!({}),
        ..Default::default()
    };
    let mut boards = BTreeMap::<(String, String), bool>::new();
    for p in active {
        let league = text(&p["league"]);
        let id = text(&p["id"]);
        if league.is_empty() || id.is_empty() {
            continue;
        }
        let prior = &previous[id];
        if !prior.is_null() {
            result.scores[id] = prior.clone();
        }
        if finished(prior) {
            continue;
        }
        let Some(day) = local_day(ms(&p["start"])) else {
            continue;
        };
        let live =
            ms(&p["start"]) <= now + 15 * MINUTE && (ms(&p["end"]) >= now || p["held"] == true);
        let key = (league.into(), day.format("%Y%m%d").to_string());
        *boards.entry(key).or_default() |= live;
    }
    cache.retain(|k, _| boards.contains_key(k));
    let mut jobs = stream::iter(boards)
        .filter_map(|(key, live)| {
            let interval = if live { 45000 } else { 15 * MINUTE };
            let due = cache
                .get(&key)
                .is_none_or(|last| now - *last >= interval || now < *last);
            std::future::ready(due.then_some(key))
        })
        .map(|key| {
            let (league, date) = &key;
            let groups = if league.ends_with("college-basketball") {
                "&groups=50"
            } else {
                ""
            };
            let response = request(format!(
                "{API}/{league}/scoreboard?dates={date}&limit=1000{groups}"
            ));
            async move {
                let games = response.await.and_then(|data| parse_scores(&data, &key.0));
                (key, games)
            }
        })
        .buffered(4);
    let mut successes = vec![];
    let mut events = vec![];
    while let Some((key, games)) = jobs.next().await {
        result.requested += 1;
        let games = match games {
            Ok(g) => g,
            Err(error) => {
                tracing::warn!(%error,?key,"score refresh failed");
                continue;
            }
        };
        successes.push(key);
        result.succeeded += 1;
        events.extend(games);
    }
    drop(jobs);
    // ESPN sometimes repeats an event on adjacent days. Resolve the whole graph,
    // not each board independently, so one event can never authorize two cards.
    let mut seen = std::collections::HashSet::new();
    events.retain(|g| seen.insert((g.league.clone(), g.fields["eventId"].to_string())));
    for (slot, candidate) in active.iter().zip(match_games(active, &events)) {
        let id = text(&slot["id"]);
        let prior = &previous[id];
        if id.is_empty() || finished(prior) {
            continue;
        }
        // A known event stays pinned even if kickoff or network data changes.
        let game = if prior.is_null() {
            candidate.filter(|g| {
                !active.iter().any(|other| {
                    other["league"] == slot["league"]
                        && previous[text(&other["id"])]["eventId"] == g.fields["eventId"]
                })
            })
        } else {
            events
                .iter()
                .find(|g| g.league == slot["league"] && g.fields["eventId"] == prior["eventId"])
        };
        if let Some(game) = game {
            result.scores[id] = game.score(now);
            result.games.insert(id.into(), game.clone());
        }
    }
    for key in successes {
        cache.insert(key, now);
    }

    // A held event may have disappeared from the daily board after midnight.
    for p in active.iter().filter(|p| p["held"] == true) {
        let id = text(&p["id"]);
        let Some(prior) = result.scores.get_mut(id) else {
            continue;
        };
        if prior.is_null() || finished(prior) || ms(&prior["checked"]) >= now {
            continue;
        }
        let league = text(&p["league"]);
        let event_id = text(&prior["eventId"]);
        let Ok(url) = reqwest::Url::parse_with_params(
            &format!("{API}/{league}/summary"),
            [("event", event_id)],
        ) else {
            continue;
        };
        match request(url.into()).await {
            Ok(data) => {
                let header = &data["header"];
                let status = &header["competitions"][0]["status"]["type"];
                if status.is_object() && header["id"] == prior["eventId"] {
                    prior.as_object_mut().unwrap().remove("detail");
                    prior
                        .as_object_mut()
                        .unwrap()
                        .extend(game_status(status).as_object().unwrap().clone());
                    prior["checked"] = json!(now);
                }
            }
            Err(error) => tracing::warn!(%error,"held game status unavailable"),
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn active() -> Value {
        json!({"held":true,"id":"slot","network":"CBS","series":"NFL Football","title":"Bears at Bills","league":"football/nfl","start":super::super::event_start("2026-12-20T01:00Z").unwrap()})
    }
    #[tokio::test]
    async fn tracks_identity_and_summary() {
        let p = active();
        let now = ms(&p["start"]);
        let mut cache = HashMap::new();
        let programs = std::slice::from_ref(&p);
        let scores = refresh_with(programs, &json!({}), now, &mut cache, |url| async move {
            assert!(url.ends_with("football/nfl/scoreboard?dates=20261219&limit=1000"));
            Ok(serde_json::from_str(include_str!(
                "../../tests/fixtures/bills.json"
            ))?)
        })
        .await
        .scores;
        assert_eq!(scores["slot"]["eventId"], "example");
        assert_eq!(scores["slot"]["checked"], now);
        let stale = refresh_with(
            programs,
            &scores,
            now + MINUTE,
            &mut cache,
            |url| async move {
                if url.contains("summary") {
                    return Ok(json!({"header": {
                        "id":"wrong", "competitions":[{"status":{"type":{"completed":true}}}]
                    }}));
                }
                let replacement = include_str!("../../tests/fixtures/bills.json")
                    .replace("example", "replacement");
                Ok(serde_json::from_str(&replacement)?)
            },
        )
        .await
        .scores;
        assert_eq!(stale, scores);
        let last = refresh_with(
            programs,
            &stale,
            now + MINUTE + 1,
            &mut cache,
            |url| async move {
                assert!(url.ends_with("summary?event=example"));
                Ok(json!({"header": {
                    "id":"example",
                    "competitions":[{"status":{"type":{"completed":true,"shortDetail":"Final/OT"}}}]
                }}))
            },
        )
        .await
        .scores;
        assert_eq!(last["slot"]["state"], "final");
        assert_eq!(last["slot"]["detail"], "Final/OT");
        assert_eq!(last["slot"]["checked"], now + MINUTE + 1);
        assert_eq!(
            refresh_scores(programs, &last, now + 2 * MINUTE).await,
            last
        );
    }
    #[tokio::test]
    async fn event_on_two_daily_boards_cannot_fill_two_slots() {
        let mut first = active();
        let mut second = active();
        let midnight = super::super::event_start("2026-12-20T06:00Z").unwrap();
        first["start"] = json!(midnight - MINUTE);
        second["start"] = json!(midnight + MINUTE);
        second["id"] = json!("other");
        let programs = [first, second];
        let result = refresh_with(
            &programs,
            &json!({}),
            midnight,
            &mut Cache::new(),
            |_| async {
                let data =
                    include_str!("../../tests/fixtures/bills.json").replace("01:20Z", "06:00Z");
                Ok(serde_json::from_str(&data)?)
            },
        )
        .await;
        assert_eq!(result.requested, 2);
        assert_eq!(result.scores, json!({}));
    }
    #[tokio::test]
    async fn college_groups_and_polling_intervals() {
        let mut slot = active();
        slot["league"] = json!("basketball/womens-college-basketball");
        slot["held"] = json!(false);
        let start = ms(&slot["start"]);
        slot["end"] = json!(start + 120 * MINUTE);
        let mut cache = Cache::new();
        for (offset, expected) in [
            (-60 * MINUTE, 1),
            (-46 * MINUTE, 0),
            (-45 * MINUTE, 1),
            (-16 * MINUTE, 1),
            (-15 * MINUTE, 1),
            (-15 * MINUTE + 44_999, 0),
            (-15 * MINUTE + 45_000, 1),
        ] {
            let snapshot=refresh_with(std::slice::from_ref(&slot),&json!({}),start+offset,&mut cache,|url|async move{
                assert!(url.ends_with("basketball/womens-college-basketball/scoreboard?dates=20261219&limit=1000&groups=50"));
                Ok(json!({"events":[]}))
            }).await;
            assert_eq!(snapshot.succeeded, expected, "offset {offset}");
        }
    }
    #[tokio::test]
    async fn partial_guide() {
        let p = active();
        let now = ms(&p["start"]);
        let previous = json!({"id":"CBS-previous","network":"CBS","start":now,"end":now+MINUTE});
        let (rows, partial) = super::super::guide::fetch_with(
            now,
            std::slice::from_ref(&previous),
            |url| async move {
                if url.contains("keye") {
                    anyhow::bail!("outage");
                }
                let day = url.rsplit("?dt=").next().unwrap();
                Ok(format!(
                    r#"<select id="dateselected"><option selected value="{day}"></option></select>
                <table id="schedule"><tr><td class="ott-channel-time">7:00 pm</td>
                <td class="ott-channel-show__title">News</td></tr></table>"#
                ))
            },
        )
        .await
        .unwrap();
        assert!(partial);
        assert_eq!(rows.len(), 7);
        assert!(rows.iter().any(|row| row["id"] == previous["id"]));
        assert!(
            super::super::guide::fetch_with(now, &[], |_| async { anyhow::bail!("down") })
                .await
                .is_err()
        );
    }
}
