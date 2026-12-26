//! Background workers: one scanner per chain, webhook delivery and maintenance.
mod heartbeat;
mod scanner;

use crate::App;
use std::time::Duration;

pub use heartbeat::{HEARTBEAT_STALE, heartbeat};

/// Pause between webhook delivery ticks.
const DELIVERY_PAUSE: Duration = Duration::from_secs(1);
/// Pause between maintenance runs; also how quickly an expired address frees its quota.
const MAINTENANCE_PAUSE: Duration = Duration::from_secs(10);
/// Runs between two deletions of addresses, transfers and old rows (one minute).
const CLEAN_EVERY: u32 = 6;
/// Runs between two address reports (ten minutes).
const REPORT_EVERY: u32 = 60;
/// Runs between two refreshes of the query planner's statistics (one hour).
const OPTIMIZE_EVERY: u32 = 360;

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

/// Maintenance is not a readiness condition: a failed task is logged and retried.
async fn maintain(app: App) {
    let mut permanent = None;
    for run in (0..OPTIMIZE_EVERY).cycle() {
        report("expiry", crate::maintenance::lifecycle::expire(&app).await);
        if run % CLEAN_EVERY == 0 {
            clean(&app).await;
        }
        if run % REPORT_EVERY == 0 {
            report(
                "statistics",
                crate::maintenance::stats::log(&app, &mut permanent).await,
            );
        }
        if run == 0 {
            report(
                "query statistics",
                sqlx::query("PRAGMA optimize").execute(&app.db).await,
            );
        }
        tokio::time::sleep(MAINTENANCE_PAUSE).await;
    }
}

async fn clean(app: &App) {
    use crate::maintenance::{self, lifecycle};
    // Transfers first: a record waits for its last transfer row.
    report("transfer cleanup", lifecycle::delete_transfers(app).await);
    report("address cleanup", lifecycle::delete_expired(app).await);
    report("retention", maintenance::prune(app).await);
    report("vacuum", maintenance::vacuum(app).await);
}

fn report<T, E: std::fmt::Display>(task: &'static str, result: Result<T, E>) {
    if let Err(error) = result {
        tracing::error!(task, %error, "maintenance failed");
    }
}
