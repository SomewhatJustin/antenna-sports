use antenna_core::broadcast::{MINUTE, Snapshot, event_start, parse_scores};
use antenna_sports::{affiliate_view, render_page};
use serde_json::{Value, json};
fn slot() -> Value {
    let start = event_start("2026-12-20T01:00Z").unwrap();
    json!({"id":"CBS-game","series":"NFL Football","title":"Chicago Bears at Buffalo Bills","network":"CBS","tier":5,"league":"football/nfl","start":start,"end":start+210*MINUTE})
}
fn snapshot(now: i64) -> Snapshot {
    let game = parse_scores(
        &serde_json::from_str(include_str!("../antenna-core/tests/fixtures/bills.json")).unwrap(),
        "football/nfl",
    )
    .unwrap()
    .remove(0);
    Snapshot {
        scores: json!({"CBS-game":game.score(now)}),
        games: [("CBS-game".into(), game)].into(),
        ..Default::default()
    }
}
#[test]
fn local_card_uses_guide_start_and_live_espn_score() {
    let p = slot();
    let now = p["start"].as_i64().unwrap() + 60 * MINUTE;
    let view = affiliate_view(&[p], &snapshot(now), now);
    let card = &view.live[0];
    assert_eq!(card.channel, "42.1");
    assert_eq!(card.start_minutes, 1140);
    assert_eq!(card.score.as_ref().unwrap().away.score, "7");
    let html = render_page(&view, 1200, "8:00 PM");
    assert!(html.contains("KEYE · 42.1"));
    assert!(html.contains("Chicago Bears at Buffalo Bills"));
    assert!(html.contains("2nd"));
}
#[test]
fn unscored_sports_and_next_game_exclude_studio_and_ambiguous_football() {
    let p = slot();
    let now = p["end"].as_i64().unwrap() + MINUTE;
    let mut next = json!({"network":"CBS","title":"Golf","series":"Golf","id":"CBS-golf","tier":2,"start":now-1,"end":now+MINUTE});
    let view = affiliate_view(&[p.clone(), next.clone()], &snapshot(now), now);
    assert_eq!(view.live.len(), 1);
    assert_eq!(view.live[0].title, "Golf");
    next["title"] = json!("NFL Studio");
    next["tier"] = Value::Null;
    assert!(
        affiliate_view(&[p, next], &Snapshot::default(), now - 5 * MINUTE)
            .live
            .is_empty()
    );
}
#[test]
fn overtime_and_final() {
    let p = slot();
    let now = p["end"].as_i64().unwrap() + MINUTE;
    let mut scores = snapshot(now);
    let slots = [p];
    assert_eq!(affiliate_view(&slots, &scores, now).live.len(), 1);
    scores.scores["CBS-game"]["state"] = json!("final");
    let view = affiliate_view(&slots, &scores, now);
    assert_eq!(view.recent.len(), 1);
    assert!(view.live.is_empty());
}

#[test]
fn kickoff_gap_keeps_local_listing_without_claiming_a_live_score() {
    let slot = slot();
    let now = slot["start"].as_i64().unwrap() + 5 * MINUTE;
    let mut scores = snapshot(now);
    scores.scores["CBS-game"]["state"] = json!("scheduled");
    let view = affiliate_view(&[slot], &scores, now);
    assert!(view.live.is_empty());
    assert_eq!(view.upcoming.len(), 1);
    let page = render_page(&view, 1145, "7:05 PM");
    assert!(page.contains("Awaiting start"));
    assert!(page.contains("Chicago Bears at Buffalo Bills"));
}
