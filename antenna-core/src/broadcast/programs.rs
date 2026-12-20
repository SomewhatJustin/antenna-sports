use super::{MINUTE, ms, text};
use icu_normalizer::DecomposingNormalizer;
use regex_automata::meta::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub fn words(value: &str) -> String {
    DecomposingNormalizer::new_nfd()
        .normalize(&value.to_lowercase())
        .chars()
        .filter(|c| !matches!(c, '\u{300}'..='\u{36f}' | '\'' | '’'))
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

macro_rules! pattern {
    ($s:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*RE
    }};
}

pub fn studio(title: &str) -> bool {
    pattern!(r"\b(pre ?game|post ?game|scoreboard|studio|countdown|kickoff|game ?day|recap|highlights|preview|review|high school rewind|inside|showtime|football night in america|nfl today|fox nfl sunday|fox nfl kickoff|football today|game time with|champions edge|front office sports|more than the score|sportscenter|replay|classic games|road to the|shes in the game|whacked out sports|cowboys huddle|special edition|sports report|draft|documentary|awards|roundtable|talk show|in depth with|cowboys game night|sports stars of tomorrow|ssn sports the short list|championships series show)\b").is_match(words(title).as_str())
}

// Apply only to rows marked TV Sport. Order matters: a league wins over a general sport.
pub fn classify(title: &str, slug: &str) -> Option<Value> {
    if studio(title) {
        return None;
    }
    let key = words(title);
    if key.contains("high school football") {
        return Some(json!({"sport":"Football","tier":5}));
    }
    let name = format!("{key} {}", words(slug));
    let categories = [
        (
            pattern!(r"\bnfl\b|(?:sunday|monday|thursday) night football|super bowl"),
            "NFL",
            5,
            "football/nfl",
        ),
        (
            pattern!(r"football|bowl game"),
            "College football",
            5,
            "football/college-football",
        ),
        (
            pattern!(r"\bmlb\b|major league baseball|^world series"),
            "MLB",
            4,
            "baseball/mlb",
        ),
        (pattern!(r"\bnba\b"), "NBA", 3, "basketball/nba"),
        (
            pattern!(r"womens.*volleyball"),
            "Volleyball",
            2,
            "volleyball/womens-college-volleyball",
        ),
        (pattern!(r"volleyball"), "Volleyball", 2, ""),
        (
            pattern!(r"womens.*basketball"),
            "College basketball",
            2,
            "basketball/womens-college-basketball",
        ),
        (pattern!(r"\bwnba\b"), "WNBA", 2, "basketball/wnba"),
        (
            pattern!(r"college basketball|ncaa.*basketball"),
            "College basketball",
            2,
            "basketball/mens-college-basketball",
        ),
        (
            pattern!(r"college baseball|college world series"),
            "College baseball",
            2,
            "baseball/college-baseball",
        ),
        (
            pattern!(r"softball"),
            "Softball",
            2,
            "softball/college-softball",
        ),
        (pattern!(r"\bnhl\b|stanley cup"), "NHL", 2, "hockey/nhl"),
        (
            pattern!(r"premier league"),
            "Premier League",
            2,
            "soccer/eng.1",
        ),
        (
            pattern!(r"\bmls\b|major league soccer"),
            "MLS",
            2,
            "soccer/usa.1",
        ),
        (
            pattern!(
                r"olympic|paralympic|gymnast|track and field|athletics|swimming|diving|skating|skiing|snowboard|biathlon|bobsled|luge|curling|speedskating|hockey|marathon|cycling|wrestling|boxing|rowing|soccer|basketball|golf|tennis|rugby|surfing|triathlon|water polo|climbing|skateboard|badminton|lacrosse|archery|fencing|equestrian|weightlifting"
            ),
            "Sports",
            2,
            "",
        ),
    ];
    for (pattern, sport, tier, league) in categories {
        if pattern.is_match(name.as_str()) {
            let mut result = json!({"sport":sport,"tier":tier});
            if !league.is_empty() {
                result["league"] = json!(league);
            }
            return Some(result);
        }
    }
    Some(json!({"sport":"Sports","tier":1}))
}

/// Scheduler tiebreak: Longhorns (2), Cowboys (1), or neither (0).
pub fn favorite_rank(p: &Value) -> u8 {
    let name = words(text(&p["title"]));
    let league = text(&p["league"]);
    if pattern!(r"\blonghorns\b").is_match(name.as_str())
        || (league.contains("college")
            && pattern!(r"(?:^| (?:vs|at|versus) )texas(?: (?:vs|at|versus) |$)")
                .is_match(name.as_str()))
    {
        2
    } else if pattern!(r"\bdallas cowboys\b").is_match(name.as_str())
        || (league == "football/nfl" && pattern!(r"\b(?:cowboys|dallas)\b").is_match(name.as_str()))
    {
        1
    } else {
        0
    }
}
pub fn favorite(program: &Value) -> bool {
    favorite_rank(program) > 0
}

/// Reasons match the scheduler wire protocol. A tracked game requires an
/// explicit final/cancellation; untracked games get 20 minutes of grace.
pub fn hold_reason(program: &Value, score: &Value, now: i64) -> Option<&'static str> {
    if program.is_null() || score["state"] == "canceled" {
        return None;
    }
    let checked = ms(&score["checked"]);
    if score["state"] == "final" {
        return (now < checked + MINUTE).then_some("final");
    }
    let end = ms(&program["end"]);
    if now < end {
        return Some("playing");
    }
    if !score.is_null() {
        return Some(if now - checked > 3 * MINUTE {
            "stale"
        } else {
            "overtime"
        });
    }
    let can_overrun = !text(&program["league"]).is_empty()
        || pattern!(r"(?i) (?:vs\.?|at|@|versus) ").is_match(text(&program["title"]));
    (can_overrun && now < end + 20 * MINUTE).then_some("unconfirmed")
}
