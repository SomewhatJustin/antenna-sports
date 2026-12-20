//! Adapt shared affiliate listings to the dashboard's Central-time card model.
use crate::{FootballGame, Program, SportsView, parse_team_score};
use antenna_core::broadcast::{MINUTE, STATIONS, Snapshot, hold_reason, studio};
use chrono::{DateTime, Timelike};
use chrono_tz::America::Chicago;
use serde_json::Value;

fn score_card(game: &antenna_core::broadcast::Game, score: &Value) -> Option<FootballGame> {
    let team = |side: &str| {
        parse_team_score(
            game.competitors.iter().find(|c| c["homeAway"] == side)?,
            game.league.ends_with("college-football"),
        )
    };
    let state = match score["state"].as_str()? {
        "live" => "in",
        "final" => "post",
        "scheduled" => "pre",
        _ => return None,
    };
    Some(FootballGame {
        away: team("away")?,
        home: team("home")?,
        status: score["detail"]
            .as_str()
            .unwrap_or("Status unavailable")
            .into(),
        state: state.into(),
        networks: game.networks.clone(),
        league: game.league.clone(),
        start_minutes: None,
    })
}

pub fn affiliate_view(listings: &[Value], snapshot: &Snapshot, now: i64) -> SportsView {
    let mut view = SportsView {
        live: vec![],
        recent: vec![],
        upcoming: vec![],
    };
    let local = |ms| DateTime::from_timestamp_millis(ms).map(|t| t.with_timezone(&Chicago));
    let Some(today) = local(now) else { return view };
    let minutes = |ms| {
        local(ms)
            .map(|t| {
                ((t.date_naive() - today.date_naive()).num_days() as i32) * 1440
                    + (t.hour() * 60 + t.minute()) as i32
            })
            .unwrap_or_default()
    };
    for row in listings {
        let (Some(id), Some(title), Some(start), Some(end)) = (
            row["id"].as_str(),
            row["title"].as_str(),
            row["start"].as_i64(),
            row["end"].as_i64(),
        ) else {
            continue;
        };
        if row["tier"].is_null()
            || studio(title)
            || studio(row["series"].as_str().unwrap_or_default())
        {
            continue;
        }
        let Some((network, station, channel, _)) = STATIONS.iter().find(|s| row["network"] == s.0)
        else {
            continue;
        };
        let score = &snapshot.scores[id];
        let state = score["state"].as_str();
        // Never guess which regional football matchup the affiliate has selected.
        if state == Some("canceled")
            || (state.is_none()
                && row["league"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("football/")))
        {
            continue;
        }
        let title = if row["series"] == title {
            score["title"].as_str().unwrap_or(title)
        } else {
            title
        };
        let card = Program {
            network: (*network).into(),
            station: format!("{station} HDTV"),
            channel: (*channel).into(),
            title: title.into(),
            start_minutes: minutes(start),
            end_minutes: minutes(end),
            airing_id: Some(id.into()),
            detail_url: None,
            score: snapshot
                .games
                .get(id)
                .and_then(|game| score_card(game, score)),
        };
        if state == Some("final") {
            if start <= now && now <= end + 90 * MINUTE {
                view.recent.push(card);
            }
        } else if start > now {
            if start <= now + 1440 * MINUTE && state != Some("live") {
                view.upcoming.push(card);
            }
        } else if state == Some("scheduled") {
            // The station may begin coverage before the official kickoff.
            if now < end {
                view.upcoming.push(card);
            }
        } else {
            let reason = hold_reason(row, score, now);
            // A new local sporting event on this channel supersedes an old overrun.
            let overtaken = listings.iter().any(|p| {
                p["network"] == *network
                    && !p["tier"].is_null()
                    && p["start"].as_i64().is_some_and(|t| t > start && t <= now)
            });
            if !overtaken
                && (reason == Some("playing")
                    || (reason == Some("overtime") && state == Some("live")))
            {
                view.live.push(card);
            }
        }
    }
    view
}
