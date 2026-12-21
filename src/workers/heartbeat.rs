//! Worker heartbeats: what `/readyz` reads to know the background workers are alive.
use crate::{App, time::now};
use std::time::{Duration, Instant};

/// How old a worker heartbeat may be for `/readyz` (the interval below plus slack).
pub const HEARTBEAT_STALE: i64 = 90;
/// Healthy workers rewrite their heartbeat at most this often; a change of health is
/// written at once. `/readyz` accepts heartbeats up to `HEARTBEAT_STALE` old.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

/// A worker's throttled heartbeat: avoids a database write on every tick.
pub(super) struct Beat {
    name: String,
    last: Option<(bool, Instant)>,
}
impl Beat {
    pub(super) fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            last: None,
        }
    }
    pub(super) async fn beat(&mut self, app: &App, healthy: bool) {
        let due = match self.last {
            Some((was, at)) => was != healthy || at.elapsed() >= HEARTBEAT_INTERVAL,
            None => true,
        };
        if due {
            heartbeat(app, &self.name, healthy).await;
            self.last = Some((healthy, Instant::now()));
        }
    }
}

pub async fn heartbeat(app: &App, name: &str, healthy: bool) {
    let heartbeat = sqlx::query(
        "INSERT INTO worker_state(name,healthy,heartbeat) VALUES(?,?,?)
         ON CONFLICT(name) DO UPDATE
         SET healthy=excluded.healthy,heartbeat=excluded.heartbeat",
    )
    .bind(name)
    .bind(healthy)
    .bind(now())
    .execute(&app.db)
    .await;
    if heartbeat.is_err() {
        tracing::error!("worker heartbeat unavailable");
    }
}
