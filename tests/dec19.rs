use antenna_sports::{Program, local_sports_view, parse_guide_scoreboard};
#[test]
fn bears_bills_keye_dec19() {
    let day = "2026-12-19".parse().unwrap();
    let games = parse_guide_scoreboard(
        include_str!("../antenna-core/tests/fixtures/bills.json"),
        "nfl",
        day,
    )
    .unwrap();
    assert_eq!(games[0].start_minutes, Some(1160));
    for title in ["Chicago Bears at Buffalo Bills", "NFL Football"] {
        let p = Program {
            network: "CBS".into(),
            station: "KEYE HDTV".into(),
            channel: "42.1".into(),
            title: title.into(),
            start_minutes: 1140,
            end_minutes: 1350,
            detail_url: None,
            airing_id: None,
            score: None,
        };
        let view = local_sports_view(vec![p], &games, 1200);
        assert_eq!(view.live.len(), 1, "{title}");
        assert_eq!(view.live[0].start_minutes, 1140);
    }
}
