use super::{LazyLock, MINUTE, studio, text, words};
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDateTime};
use regex_automata::meta::Regex;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Game {
    pub league: String,
    pub start: i64,
    pub networks: Vec<String>,
    pub teams: [Vec<String>; 2],
    /// Raw competitors are kept separately for the dashboard, never sent to the scheduler.
    pub competitors: [Value; 2],
    pub fields: Value,
}
impl Game {
    pub fn score(&self, now: i64) -> Value {
        let mut score = self.fields.clone();
        score["checked"] = json!(now);
        score
    }
}

pub fn record(team: &Value) -> Option<f64> {
    let overall = team["records"]
        .as_array()?
        .iter()
        .find(|r| r["type"] == "total" || r["name"] == "overall")?;
    let summary = text(&overall["summary"]);
    if !summary.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return None;
    }
    let numbers = summary
        .split('-')
        .map(|s| s.parse::<u32>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if !(2..=3).contains(&numbers.len()) {
        return None;
    }
    let played = numbers.iter().map(|&n| f64::from(n)).sum::<f64>();
    (played > 0.)
        .then(|| (f64::from(numbers[0]) + f64::from(*numbers.get(2).unwrap_or(&0)) / 2.) / played)
}

pub fn game_status(status: &Value) -> Value {
    let name = text(&status["name"]);
    let state = if ["CANCEL", "POSTPON", "ABANDON"]
        .iter()
        .any(|s| name.contains(s))
    {
        "canceled"
    } else if status["completed"] == true || name == "STATUS_FINAL" {
        "final"
    } else if status["state"] == "in" {
        "live"
    } else {
        "scheduled"
    };
    let mut fields = json!({"state":state});
    if let Some(detail) = status
        .get("shortDetail")
        .filter(|v| !text(v).is_empty())
        .or_else(|| status.get("description"))
    {
        fields["detail"] = detail.clone();
    }
    fields
}

pub fn event_start(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.timestamp_millis())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%MZ")
                .map(|dt| dt.and_utc().timestamp_millis())
        })
        .ok()
}
fn aliases(t: &Value) -> Vec<String> {
    [
        "displayName",
        "location",
        "shortDisplayName",
        "name",
        "abbreviation",
    ]
    .iter()
    .filter_map(|k| t["team"][*k].as_str())
    .map(words)
    .filter(|s| !s.is_empty())
    .collect()
}
pub fn parse_scores(data: &Value, league: &str) -> Result<Vec<Game>> {
    let events = data["events"].as_array().context("Missing scoreboard")?;
    let mut games = vec![];
    for event in events {
        let c = &event["competitions"][0];
        let status = &c["status"]["type"];
        let status = if status.is_null() {
            &event["status"]["type"]
        } else {
            status
        };
        let Some(start) = c["date"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| event["date"].as_str())
            .and_then(event_start)
        else {
            continue;
        };
        let Some([a, b]) = c["competitors"].as_array().map(Vec::as_slice) else {
            continue;
        };
        if event["id"].is_null()
            || event["id"] == ""
            || status.is_null()
            || start == 0
            || a["team"].is_null()
            || b["team"].is_null()
        {
            continue;
        }
        let mut fields = game_status(status);
        fields["eventId"] = event["id"].clone();
        if let Some(title) = event.get("name") {
            fields["title"] = title.clone();
        }
        fields["records"] = json!([record(a), record(b)]);
        fields["spread"] = json!(c["odds"][0]["spread"].as_f64().map(f64::abs));
        let networks = c["broadcasts"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|b| b["names"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::to_uppercase)
            .collect();
        games.push(Game {
            league: league.into(),
            start,
            networks,
            teams: [aliases(a), aliases(b)],
            competitors: [a.clone(), b.clone()],
            fields,
        });
    }
    Ok(games)
}

fn side(s: &str) -> String {
    let s = words(s);
    let s = s.strip_suffix(" fc").unwrap_or(&s);
    let s = s.strip_prefix("fc ").unwrap_or(s);
    if s == "connecticut" {
        "uconn".into()
    } else {
        s.into()
    }
}

/// Exact team aliases in either order. Do not use substring matches (Texas vs North Texas).
pub fn named_match(title: &str, teams: &[Vec<String>; 2]) -> bool {
    static SEP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s+(?:@|at|vs\.?|versus|v\.)\s+").unwrap());
    let title = title.rsplit(':').next().unwrap();
    let Some(m) = SEP.find(title) else {
        return false;
    };
    let left = side(&title[..m.start()]);
    let right = side(&title[m.end()..]);
    let matches = |i: usize, alias: &str| teams[i].iter().any(|name| name == alias);
    !left.is_empty()
        && !right.is_empty()
        && ((matches(0, &left) && matches(1, &right)) || (matches(1, &left) && matches(0, &right)))
}

fn candidate(p: &Value, g: &Game) -> bool {
    let Some(start) = p["start"].as_i64() else {
        return false;
    };
    if g.league.is_empty()
        || p["league"] != g.league
        || !g.networks.iter().any(|n| p["network"] == *n)
    {
        return false;
    }
    let delta = start.abs_diff(g.start);
    let title = text(&p["title"]);
    if title.is_empty()
        || delta > (90 * MINUTE) as u64
        || studio(title)
        || studio(text(&p["series"]))
    {
        return false;
    }
    if named_match(title, &g.teams) {
        return true;
    }
    // A named listing with unexpected teams must never fall back to generic matching.
    p["series"] == title
        && delta <= (30 * MINUTE) as u64
        && !title.split_whitespace().any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "at" | "@" | "vs" | "vs." | "v." | "versus"
            )
        })
}

/// Require exactly one edge on both sides of the slot/event graph.
pub fn match_games<'a>(programs: &[Value], games: &'a [Game]) -> Vec<Option<&'a Game>> {
    let mut counts = vec![0; games.len()];
    let candidates: Vec<_> = programs
        .iter()
        .map(|p| {
            let mut indices = vec![];
            for (i, g) in games.iter().enumerate() {
                if candidate(p, g) {
                    counts[i] += 1;
                    indices.push(i);
                }
            }
            indices
        })
        .collect();
    candidates
        .iter()
        .map(|ids| match ids.as_slice() {
            [i] if counts[*i] == 1 => Some(&games[*i]),
            _ => None,
        })
        .collect()
}
