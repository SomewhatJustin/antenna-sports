use antenna_sports::{
    FootballGame, Program, TeamScore, apply_airing_detail, local_sports_view, render_page,
};
use scraper::{Html, Selector};

fn slot(title: &str, network: &str, start: i32, end: i32) -> Program {
    let (station, channel) = if network == "ABC" {
        ("KVUE HDTV", "24.1")
    } else {
        ("KTBC HDTV", "7.1")
    };
    Program {
        title: title.into(),
        network: network.into(),
        station: station.into(),
        channel: channel.into(),
        start_minutes: start,
        end_minutes: end,
        detail_url: None,
        airing_id: None,
        score: None,
    }
}
fn event(away: &str, home: &str, network: &str, start: i32) -> FootballGame {
    let team = |name: &str| TeamScore {
        name: name.into(),
        location: name.into(),
        abbreviation: String::new(),
        score: "0".into(),
        rank: None,
        winner: false,
    };
    FootballGame {
        away: team(away),
        home: team(home),
        networks: vec![network.into()],
        league: "college-football".into(),
        start_minutes: Some(start),
        state: "pre".into(),
        status: "Scheduled".into(),
    }
}

// Reduced Dec 5 phone lineup. ESPN's Texas kickoff is 3:00, the guide says 3:10.
fn replay(studio: &str) {
    let championship = |series, matchup, network, start, end| {
        let mut p = slot(series, network, start, end);
        p.airing_id = Some("airing-1".into());
        apply_airing_detail(
            &mut p,
            &format!(
                r#"<div class="show-airing"><i class="ott-series-airing__anchor" id="airing-1"></i><span class="show-episode-title">{matchup}</span></div>"#
            ),
        );
        p
    };
    let guide = vec![
        championship(
            "ACC Football Championship",
            "Miami vs. Wake Forest",
            "ABC",
            660,
            840,
        ),
        championship(
            "SEC Football Championship",
            "Texas vs. Georgia",
            "ABC",
            910,
            1080,
        ),
        slot(studio, "ABC", 1080, 1140),
        championship(
            "Big Ten Football Championship",
            "Indiana vs. UCLA",
            "FOX",
            1140,
            1350,
        ),
        championship(
            "American Football Championship",
            "North Texas at UTSA",
            "ABC",
            1147,
            1350,
        ),
    ];
    let games = vec![
        event("Wake Forest", "Miami", "ABC", 660),
        event("Texas", "Georgia", "ABC", 900),
        event("UCLA", "Indiana", "FOX", 1140),
        event("North Texas", "UTSA", "ABC", 1140),
    ];
    let page = Html::parse_document(&render_page(
        &local_sports_view(guide, &games, 477),
        477,
        "7:57 AM",
    ));
    let cards: Vec<_> = page
        .select(&Selector::parse("article").unwrap())
        .map(|c| c.text().collect::<Vec<_>>())
        .collect();
    assert_eq!(
        cards,
        [
            vec![
                "ABC",
                "KVUE · 24.1",
                "Miami vs. Wake Forest",
                "Starts at 11:00 AM"
            ],
            vec![
                "ABC",
                "KVUE · 24.1",
                "Texas vs. Georgia",
                "Starts at 3:10 PM"
            ],
            vec!["FOX", "KTBC · 7.1", "Indiana vs. UCLA", "Starts at 7:00 PM"],
            vec![
                "ABC",
                "KVUE · 24.1",
                "North Texas at UTSA",
                "Starts at 7:07 PM"
            ]
        ]
    );
}
#[test]
fn screenshot_feed() {
    replay("College Football Studio");
}
#[test]
fn renamed_studio_feed() {
    replay("Saturday Football Roundtable");
}

#[test]
fn rejects_unconfirmed_airings() {
    let game = event("Texas", "Georgia", "ABC", 900);
    for (title, network, start, games) in [
        ("College Football", "FOX", 900, vec![game.clone()]),
        ("College Football", "ABC", 910, vec![game.clone()]),
        (
            "College Football",
            "ABC",
            900,
            vec![game.clone(), event("A", "B", "ABC", 900)],
        ),
        ("Texas vs. Georgia", "ABC", 1080, vec![game.clone()]),
        (
            "North Texas vs. Georgia State",
            "ABC",
            900,
            vec![game.clone()],
        ),
        (
            "Texas vs. Georgia Roundtable",
            "ABC",
            900,
            vec![game.clone()],
        ),
        (
            "Texas vs. Georgia",
            "ABC",
            900,
            vec![FootballGame {
                networks: vec![],
                ..game.clone()
            }],
        ),
        (
            "Texas vs. Georgia",
            "ABC",
            900,
            vec![FootballGame {
                start_minutes: None,
                ..game
            }],
        ),
    ] {
        assert!(
            local_sports_view(vec![slot(title, network, start, start + 180)], &games, 600)
                .upcoming
                .is_empty(),
            "{title} {network} {start}"
        );
    }
}
#[test]
fn neighboring_slot_does_not_inherit_a_live_game() {
    let mut game = event("Texas", "Georgia", "ABC", 900);
    game.state = "in".into();
    let guide = vec![
        slot("Texas vs. Georgia", "ABC", 910, 1080),
        slot("College Football Scoreboard", "ABC", 1080, 1140),
    ];
    assert!(local_sports_view(guide, &[game], 1090).live.is_empty());
}

#[test]
fn anonymous_adjacent_generic_slot_cannot_extend_football_carriage() {
    let mut game = event("Texas", "Georgia", "ABC", 900);
    game.state = "in".into();
    let guide = vec![
        slot("College Football", "ABC", 900, 1080),
        slot("College Football", "ABC", 1080, 1140),
    ];
    assert!(local_sports_view(guide, &[game], 1090).live.is_empty());
}
