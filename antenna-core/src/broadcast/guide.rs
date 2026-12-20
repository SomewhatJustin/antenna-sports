use super::{CLIENT, LazyLock, MINUTE, classify, local_day, ms, studio, text};
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, NaiveTime, Timelike};
use chrono_tz::America::Chicago;
use futures_util::{StreamExt, stream};
use regex_automata::meta::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

// Network, callsign, OTA channel (not cable), provider channel ID.
pub const STATIONS: [(&str, &str, &str, u32); 4] = [
    ("FOX", "KTBC", "7.1", 69022778),
    ("ABC", "KVUE", "24.1", 69023860),
    ("NBC", "KXAN", "36.1", 69022810),
    ("CBS", "KEYE", "42.1", 69023861),
];
fn label(node: Option<ElementRef>) -> String {
    node.map(|n| {
        n.text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })
    .unwrap_or_default()
}

pub fn parse_station(html: &str, network: &str, date: &str) -> Result<Vec<Value>> {
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(teams (tba|tbd)|tba|tbd|episode \d+|[\d/-]+)$").unwrap()
    });
    let doc = Html::parse_document(html);
    let sel = |s| Selector::parse(s).unwrap();
    ensure!(
        doc.select(&sel("#dateselected option[selected]"))
            .next()
            .and_then(|n| n.attr("value"))
            == Some(date),
        "Unexpected guide day"
    );
    let day: NaiveDate = date.parse()?;
    let clock = sel(".ott-channel-time");
    let title = sel(".ott-channel-show__title");
    let anchor = sel("a");
    let meta = sel(".ott-channel-show__meta");
    let sport = sel("img[alt='TV Sport']");
    let mut entries = vec![];
    for row in doc.select(&sel("#schedule tr")) {
        let Ok(time) = NaiveTime::parse_from_str(&label(row.select(&clock).next()), "%I:%M %p")
        else {
            continue;
        };
        let Some(header) = row.select(&title).next() else {
            continue;
        };
        let series = label(Some(header));
        if series.is_empty() {
            continue;
        }
        let mut entry = json!({"network":network,"series":series,"title":series});
        let slug = header
            .select(&anchor)
            .next()
            .and_then(|a| a.attr("href"))
            .and_then(|href| href.rsplit('/').nth(1))
            .unwrap_or_default();
        if row.select(&sport).next().is_some()
            && let Some(fields) = classify(&series, slug)
        {
            let description = label(row.select(&meta).next());
            let episode = description.split(" - Season").next().unwrap();
            if studio(episode) {
                entries.push((time, entry));
                continue;
            }
            if !episode.is_empty() && !PLACEHOLDER.is_match(episode) {
                entry["title"] = json!(episode);
            }
            entry
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
        }
        entries.push((time, entry));
    }
    ensure!(!entries.is_empty(), "Missing local listings");
    // The provider day may start late on the preceding evening.
    let midnight = entries
        .windows(2)
        .position(|w| w[0].0.hour() >= 12 && w[1].0.hour() < 12)
        .map_or(0, |i| i + 1);
    entries
        .into_iter()
        .enumerate()
        .map(|(i, (time, mut entry))| {
            let date = if i < midnight {
                day.pred_opt().context("invalid date")?
            } else {
                day
            };
            let dt = date.and_time(time);
            let start = dt
                .and_local_timezone(Chicago)
                .earliest()
                .or_else(|| {
                    (dt + chrono::Duration::hours(1))
                        .and_local_timezone(Chicago)
                        .earliest()
                })
                .context("invalid clock")?
                .timestamp_millis();
            entry["start"] = json!(start);
            entry["id"] = json!(format!("{network}-{start}"));
            Ok(entry)
        })
        .collect()
}

pub fn intervals(rows: Vec<Value>) -> Vec<Value> {
    let mut result: Vec<Value> = vec![];
    let mut index = HashMap::new();
    for row in rows {
        let i = *index
            .entry(text(&row["id"]).to_owned())
            .or_insert(result.len());
        if i == result.len() {
            result.push(row)
        } else {
            result[i] = row;
        }
    }
    result.sort_by_key(|p| ms(&p["start"]));
    let mut next = HashMap::new();
    for row in result.iter_mut().rev() {
        let start = ms(&row["start"]);
        let fallback_minutes = if row["tier"].is_null() { 60 } else { 240 };
        let end = next
            .insert(text(&row["network"]).to_owned(), start)
            .filter(|end| end - start <= 480 * MINUTE)
            .unwrap_or(start + fallback_minutes * MINUTE);
        row["end"] = json!(end);
    }
    result
}

/// Fetch three Central guide days and return two days of bounded airings.
/// The boolean is true if any station/day failed. Complete outages are errors.
pub async fn fetch_listings(now: i64, previous: &[Value]) -> Result<(Vec<Value>, bool)> {
    fetch_with(now, previous, |url| async move {
        let res = CLIENT
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await?;
        ensure!(res.status().is_success(), "Guide HTTP {}", res.status());
        Ok(res.text().await?)
    })
    .await
}
pub(super) async fn fetch_with<F, Fut>(
    now: i64,
    previous: &[Value],
    request: F,
) -> Result<(Vec<Value>, bool)>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let day = local_day(now).context("invalid date")?;
    let mut pages = stream::iter(0..3 * STATIONS.len())
        .map(|i| {
            let date = day + chrono::Duration::days((i / STATIONS.len()) as i64);
            let (network, station, _, id) = STATIONS[i % STATIONS.len()];
            let slug = station.to_ascii_lowercase();
            let url = format!(
                "https://www.ontvtonight.com/guide/listings/channel/{id}/{slug}-hdtv.html?dt={date}"
            );
            let response = request(url);
            async move {
                (
                    date,
                    network,
                    response
                        .await
                        .and_then(|html| parse_station(&html, network, &date.to_string())),
                )
            }
        })
        .buffered(4);
    let mut rows = vec![];
    let mut missing = vec![];
    while let Some((date, network, page)) = pages.next().await {
        match page {
            Ok(entries) => rows.extend(entries),
            Err(error) => {
                tracing::warn!(%error,%network,%date,"guide unavailable");
                missing.push((date, network));
            }
        }
    }
    ensure!(!rows.is_empty(), "all affiliate pages unavailable");
    let mut cached: Vec<_> = previous
        .iter()
        .filter(|p| {
            ms(&p["end"]) > now
                && missing.iter().any(|(date, n)| {
                    p["network"] == *n && local_day(ms(&p["start"])) == Some(*date)
                })
        })
        .cloned()
        .collect();
    cached.extend(rows);
    let limit = day + chrono::Duration::days(2);
    Ok((
        intervals(cached)
            .into_iter()
            .filter(|p| local_day(ms(&p["start"])).is_some_and(|d| d < limit))
            .collect(),
        !missing.is_empty(),
    ))
}
