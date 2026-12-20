use antenna_core::broadcast::*;
use serde_json::{Value, json};
fn board() -> Vec<Game> {
    parse_scores(
        &serde_json::from_str(include_str!("fixtures/bills.json")).unwrap(),
        "football/nfl",
    )
    .unwrap()
}
fn station() -> String {
    let row = |time: &str, title: &str, episode: &str| {
        format!(
            r#"<tr><td class="ott-channel-time">{time}</td><td><h5 class="ott-channel-show__title">{title}</h5><img alt="TV Sport"><h6 class="ott-channel-show__meta">{episode}</h6></td></tr>"#
        )
    };
    format!(
        r#"<select id="dateselected"><option selected value="2026-12-19"></option></select><table id="schedule">{}{}{}{}</table>"#,
        row("11:30 pm", "Swimming", "TBD"),
        row("12:01 am", "The NFL Today", "Bears at Bills"),
        row(
            "7:00 pm",
            "NFL Football",
            "Chicago Bears at Buffalo Bills - Season 10"
        ),
        row("10:30 pm", "NFL Postgame", "Highlights")
    )
}
fn slot() -> Value {
    intervals(parse_station(&station(), "CBS", "2026-12-19").unwrap())[2].clone()
}
#[test]
fn affiliate_local_time_and_episode() {
    let html = station();
    assert!(parse_station(&html, "CBS", "2026-12-20").is_err());
    let rows = intervals(parse_station(&html, "CBS", "2026-12-19").unwrap());
    let stamp = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .timestamp_millis()
    };
    assert_eq!(rows[0]["start"], stamp("2026-12-18T23:30:00-06:00"));
    assert_eq!(rows[0]["title"], "Swimming");
    assert!(rows[1].get("tier").is_none());
    assert!(rows[3].get("league").is_none());
    let start = stamp("2026-12-19T19:00:00-06:00");
    assert_eq!(
        slot(),
        json!({"id":format!("CBS-{start}"),"start":start,"end":start+210*MINUTE,"series":"NFL Football","title":"Chicago Bears at Buffalo Bills","tier":5,"sport":"NFL","league":"football/nfl","network":"CBS"})
    );
}
#[test]
fn strict_matching() {
    let games = board();
    let mut s = slot();
    let kickoff = s["start"].as_i64().unwrap() + 20 * MINUTE;
    for (title, limit) in [
        ("NFL Football", 30),
        ("Chicago Bears at Buffalo Bills", 90),
        ("Bills vs. Bears", 90),
    ] {
        s["title"] = json!(title);
        for delta in [-limit, limit, 0, limit + 1, -limit - 1] {
            s["start"] = json!(kickoff + delta * MINUTE);
            assert_eq!(
                match_games(std::slice::from_ref(&s), &games)[0].is_some(),
                delta.abs() <= limit
            );
        }
    }
    let s = slot();
    assert!(
        match_games(&[s.clone(), s.clone()], &games)
            .iter()
            .all(Option::is_none)
    );
    assert!(
        match_games(
            std::slice::from_ref(&s),
            &[games[0].clone(), games[0].clone()]
        )[0]
        .is_none()
    );
    for (key, v) in [
        ("network", "FOX"),
        ("league", "basketball/nba"),
        ("series", "The NFL Today"),
        ("title", "Bears at Vikings"),
        ("title", "Preview: Bears at Bills"),
    ] {
        let mut p = s.clone();
        p[key] = json!(v);
        assert!(match_games(&[p], &games)[0].is_none());
    }
    let mut g = games[0].clone();
    g.networks.clear();
    assert!(match_games(&[s], &[g])[0].is_none());
}
#[test]
fn score_shape_and_holds() {
    let p = slot();
    let now = p["end"].as_i64().unwrap();
    let score = board()[0].score(now);
    assert_eq!(
        score,
        json!({"eventId":"example","title":"Chicago Bears at Buffalo Bills","spread":3.5,"records":[0.85,null],"state":"live","detail":"2nd","checked":now})
    );
    assert_eq!(hold_reason(&p, &score, now), Some("overtime"));
    assert_eq!(hold_reason(&p, &score, now + 180001), Some("stale"));
    assert_eq!(hold_reason(&p, &Value::Null, now), Some("unconfirmed"));
    assert_eq!(hold_reason(&p, &Value::Null, now + 20 * MINUTE), None);
    let final_score = json!({"state":"final","checked":now});
    assert_eq!(hold_reason(&p, &final_score, now), Some("final"));
    assert_eq!(hold_reason(&p, &final_score, now + MINUTE), None);
    for (status, state) in [
        (
            json!({"state":"post","completed":false,"shortDetail":"0:00"}),
            "scheduled",
        ),
        (
            json!({"name":"STATUS_POSTPONED","completed":true}),
            "canceled",
        ),
        (json!({"name":"STATUS_FINAL"}), "final"),
    ] {
        assert_eq!(game_status(&status)["state"], state);
    }
}
#[test]
fn sports_and_favorites() {
    for (title, league) in [
        ("NBA Basketball", "basketball/nba"),
        (
            "Women's College Volleyball",
            "volleyball/womens-college-volleyball",
        ),
        ("Premier League", "soccer/eng.1"),
        (
            "NCAA Women’s Basketball",
            "basketball/womens-college-basketball",
        ),
        ("MLS Soccer", "soccer/usa.1"),
        ("NHL Hockey", "hockey/nhl"),
        ("Softball", "softball/college-softball"),
        ("WNBA", "basketball/wnba"),
        ("College Baseball", "baseball/college-baseball"),
        ("College Basketball", "basketball/mens-college-basketball"),
        ("MLB Baseball", "baseball/mlb"),
        ("College Football", "football/college-football"),
    ] {
        assert_eq!(classify(title, "").unwrap()["league"], league);
    }
    for title in [
        "College Football Scoreboard",
        "Inside College Basketball",
        "NFL Studio",
        "Saturday Football Roundtable",
        "Football Night in America",
        "FOX NFL Sunday",
        "NFL Countdown",
    ] {
        assert!(classify(title, "").is_none());
    }
    for (title, yes) in [
        ("Oklahoma vs. Texas", true),
        ("Texas Tech at Texas A&M", false),
        ("North Texas at Oklahoma", false),
    ] {
        assert_eq!(
            favorite(&json!({"league":"football/college-football","title":title})),
            yes
        );
    }
    assert!(favorite(
        &json!({"league":"football/nfl","title":"Dallas at Seattle"})
    ));
}
#[test]
fn affiliate_studio_programs_must_not_enter_rotation() {
    for title in [
        "In Depth With Graham Bensinger",
        "Dallas Cowboys Game Night",
        "Sports Stars of Tomorrow",
        "SSN Sports: The Short List",
        "High School Football State Championships Series Show B",
    ] {
        assert!(classify(title, "").is_none(), "{title}");
    }
    let html = station().replace("Chicago Bears at Buffalo Bills", "NFL Pregame");
    let rows = parse_station(&html, "CBS", "2026-12-19").unwrap();
    assert!(rows[2].get("tier").is_none());
}

#[test]
fn december_19_real_affiliate_and_scoreboard_rows() {
    let programs = intervals(
        parse_station(
            include_str!("fixtures/keye-2026-12-19.html"),
            "CBS",
            "2026-12-19",
        )
        .unwrap(),
    );
    assert!(programs[0].get("tier").is_none());
    let slot = &programs[1];
    assert_eq!(slot["title"], "Chicago Bears at Buffalo Bills");
    assert_eq!(slot["start"], event_start("2026-12-20T01:00Z").unwrap());
    let data = serde_json::from_str(include_str!("fixtures/espn-2026-12-19.json")).unwrap();
    let games = parse_scores(&data, "football/nfl").unwrap();
    let matched = match_games(&programs, &games);
    let g = matched[1].unwrap();
    assert_eq!(g.start - slot["start"].as_i64().unwrap(), 20 * MINUTE);
    assert_eq!(g.fields["eventId"], "401873126");
    assert_eq!(g.fields["state"], "final");
    assert_eq!(matched.iter().flatten().count(), 1);
}
#[test]
fn record_is_an_overall_percentage_not_a_partial_parse() {
    for (summary, expected) in [
        ("0-0", None),
        ("0-3", Some(0.0)),
        ("3-2-1", Some(3.5 / 6.0)),
        ("+3-2", None),
        ("2-2-", None),
    ] {
        assert_eq!(
            record(
                &json!({"records":[{"name":"home","summary":"3-1"},{"name":"overall","summary":summary}]})
            ),
            expected,
            "{summary}"
        );
    }
}
