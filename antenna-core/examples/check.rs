//! Read-only upstream smoke test. No connection to a running dashboard or scheduler.
use antenna_core::broadcast::{fetch_listings, refresh_scores};
use serde_json::json;
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let (rows, partial) = fetch_listings(now, &[]).await?;
    let sports: Vec<_> = rows
        .iter()
        .filter(|p| p["tier"].is_number())
        .cloned()
        .collect();
    let scores = refresh_scores(&sports, &json!({}), now).await;
    println!(
        "{} listings, {} sports, {} matched, partial={partial}",
        rows.len(),
        sports.len(),
        scores.as_object().unwrap().len()
    );
    for row in sports {
        let id = row["id"].as_str().unwrap();
        println!(
            "{id}: {} / {} => {}",
            row["series"], row["title"], scores[id]
        );
    }
    Ok(())
}
