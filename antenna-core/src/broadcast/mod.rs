//! Austin affiliate listings and ESPN scores. All wire times are Unix milliseconds.
mod guide;
mod programs;
mod refresh;
mod scores;
use chrono::{DateTime, NaiveDate};
use chrono_tz::America::Chicago;
pub use guide::*;
pub use programs::*;
pub use refresh::*;
use reqwest::Client;
pub use scores::*;
use serde_json::Value;
use std::sync::LazyLock;

pub const MINUTE: i64 = 60_000;
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn ms(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn local_day(time: i64) -> Option<NaiveDate> {
    Some(
        DateTime::from_timestamp_millis(time)?
            .with_timezone(&Chicago)
            .date_naive(),
    )
}
static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .user_agent("Antenna/1.0 (private TV guide)")
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client")
});
