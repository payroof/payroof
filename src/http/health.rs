//! Liveness and readiness probes.
use super::error;
use crate::App;
use axum::{Json, extract::State};
use serde_json::json;

pub(super) async fn live() -> Json<serde_json::Value> {
    Json(json!({"alive":true}))
}

/// Ready when not draining and every scanner and the delivery worker reported
/// healthy within the last 90 seconds.
pub(super) async fn ready(State(app): State<App>) -> error::Result<Json<serde_json::Value>> {
    let unready = || error::Error::unavailable("worker_unready");
    if app.draining.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(unready());
    }
    let chains = app.config.chains.len() as i64;
    let (healthy_chains, live_workers): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM chain_state WHERE healthy=1),
                (SELECT COUNT(*) FROM worker_state
                 WHERE healthy=1 AND heartbeat>? AND (name='delivery' OR name LIKE 'scanner:%'))",
    )
    .bind(crate::time::now() - crate::workers::HEARTBEAT_STALE)
    .fetch_one(&app.db)
    .await?;
    if healthy_chains != chains || live_workers != chains + 1 {
        return Err(unready());
    }
    Ok(Json(json!({"ready":true})))
}
