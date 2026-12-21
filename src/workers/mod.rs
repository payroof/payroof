//! Background workers: one scanner per chain, webhook delivery and maintenance.
mod heartbeat;
mod scanner;

use crate::App;
use std::time::Duration;

pub use heartbeat::{HEARTBEAT_STALE, heartbeat};

/// Pause between webhook delivery ticks.
const DELIVERY_PAUSE: Duration = Duration::from_secs(1);
/// Pause between retention runs.
const MAINTENANCE_PAUSE: Duration = Duration::from_secs(60);
/// Retention runs between two refreshes of the query planner's statistics (one hour).
const OPTIMIZE_EVERY: u32 = 60;

/// Starts every worker; the handles are aborted on shutdown.
pub fn start(app: App) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles: Vec<_> = app
        .config
        .chains
        .iter()
        .map(|chain| tokio::spawn(scanner::run(app.clone(), chain.clone())))
        .collect();
    handles.push(tokio::spawn(deliver(app.clone())));
    handles.push(tokio::spawn(maintain(app)));
    handles
}

async fn deliver(app: App) {
    let mut beat = heartbeat::Beat::new("delivery");
    let mut failing = false;
    loop {
        let result = crate::delivery::tick(&app).await;
        beat.beat(&app, result.is_ok()).await;
        match &result {
            Err(error) if !failing => tracing::error!(%error, "delivery worker unavailable"),
            Ok(()) if failing => tracing::info!("delivery worker recovered"),
            _ => {}
        }
        failing = result.is_err();
        tokio::time::sleep(DELIVERY_PAUSE).await;
    }
}

/// Retention is not a readiness condition: a failed run is logged and retried.
async fn maintain(app: App) {
    for run in (0..OPTIMIZE_EVERY).cycle() {
        match crate::maintenance::prune(&app).await {
            Ok(pruned) => tracing::debug!(?pruned, "retention run finished"),
            Err(error) => tracing::error!(%error, "retention run failed"),
        }
        if run == 0
            && let Err(error) = sqlx::query("PRAGMA optimize").execute(&app.db).await
        {
            tracing::error!(%error, "refreshing query statistics failed");
        }
        tokio::time::sleep(MAINTENANCE_PAUSE).await;
    }
}
