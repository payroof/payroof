//! The per-chain scanner loop.
use super::heartbeat::Beat;
use crate::App;
use std::time::Duration;

/// Pause between scan steps while blocks remain to catch up on.
const CATCH_UP_PAUSE: Duration = Duration::from_millis(50);
/// Pause after an error that is not an RPC outage.
const ERROR_PAUSE: Duration = Duration::from_secs(5);

/// Scans one chain forever: start up, then step, pausing between steps according to the outcome.
pub(super) async fn run(app: App, chain: crate::config::Chain) {
    let rpc = match crate::scanner::rpc::Rpc::new(&chain) {
        Ok(rpc) => rpc,
        Err(error) => {
            tracing::error!(chain=%chain.id, %error, "scanner initialization failed");
            return;
        }
    };
    let mut beat = Beat::new(format!("scanner:{}", chain.id));
    let mut last_error = String::new();
    let mut state = crate::scanner::ScanState::default();
    // None until the first step; then whether the last step succeeded.
    let mut ok: Option<bool> = None;
    loop {
        // Start-up comes before every step: a factory that could not be verified is retried.
        let result = match crate::scanner::start(&app, &chain, &rpc, &mut state).await {
            Ok(true) => crate::scanner::scan(
                &app,
                &chain,
                &rpc,
                &mut state,
                crate::scanner::MAX_BLOCKS_PER_STEP,
            )
            .await
            .map(Some),
            Ok(false) => Ok(None),
            Err(error) => Err(error),
        };
        let pause = match &result {
            Ok(outcome) => {
                beat.beat(&app, true).await;
                if ok == Some(false) {
                    tracing::info!(chain=%chain.id, "scanner recovered");
                }
                ok = Some(true);
                last_error.clear();
                // Backfilling (`None`) and catching up both continue at once.
                if outcome.as_ref().is_none_or(|o| o.behind) {
                    CATCH_UP_PAUSE
                } else {
                    chain.poll_interval()
                }
            }
            Err(error) => {
                // Log and mark the chain unhealthy once per state or error change.
                if ok != Some(false) || last_error != error.to_string() {
                    last_error = error.to_string();
                    let _ = sqlx::query("UPDATE chain_state SET healthy=0 WHERE chain=?")
                        .bind(&chain.id)
                        .execute(&app.db)
                        .await;
                    tracing::error!(chain=%chain.id, %error, "scanner unavailable or reorg requires review");
                }
                ok = Some(false);
                state.healthy_marked = false;
                beat.beat(&app, false).await;
                retry_pause(&rpc, error)
            }
        };
        tokio::time::sleep(pause).await;
    }
}
/// Waits for the earliest endpoint recovery when all are cooling down, else a fixed pause.
fn retry_pause(rpc: &crate::scanner::rpc::Rpc, error: &anyhow::Error) -> Duration {
    match error.downcast_ref::<crate::scanner::rpc::Unavailable>() {
        Some(unavailable) => unavailable
            .retry_in
            .max(rpc.retry_in().unwrap_or_default())
            .clamp(Duration::from_secs(1), Duration::from_secs(60)),
        None => ERROR_PAUSE,
    }
}
