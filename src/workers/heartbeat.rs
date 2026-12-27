//! Worker heartbeats: what `/readyz` reads to know the background workers are alive.
use crate::{App, time::now};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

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

    /// Refresh an already-healthy worker only while it is deliberately idle.
    pub(super) async fn sleep_healthy(&mut self, app: &App, pause: Duration) {
        // Keep a fixed deadline rather than adding a new poll interval after a write.
        let deadline = Instant::now() + pause;
        while wait_for_refresh(deadline).await {
            self.beat(app, true).await;
        }
    }
}

/// Returns true for another heartbeat, or false when the worker should resume scanning.
async fn wait_for_refresh(deadline: Instant) -> bool {
    let next = Instant::now() + HEARTBEAT_INTERVAL;
    sleep_until(next.min(deadline)).await;
    Instant::now() < deadline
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn long_idle_pause_refreshes_before_stale_without_delaying_the_next_poll() {
        let start = Instant::now();
        let pause = Duration::from_secs(300);
        let stale = Duration::from_secs(HEARTBEAT_STALE as u64);
        let mut beats = vec![start];
        while wait_for_refresh(start + pause).await {
            beats.push(Instant::now());
            // Model an inline write taking time; it must not shift the poll deadline.
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let end = Instant::now();
        assert!((pause..pause + Duration::from_secs(1)).contains(&(end - start)));
        assert!(beats.len() > 1);
        beats.push(end);
        for pair in beats.windows(2) {
            assert!(pair[1] - pair[0] < stale);
        }
        for pair in beats[..beats.len() - 1].windows(2) {
            assert!(pair[1] - pair[0] >= HEARTBEAT_INTERVAL);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn short_idle_pause_needs_no_extra_heartbeat() {
        let start = Instant::now();
        let pause = Duration::from_millis(200);
        assert!(!wait_for_refresh(start + pause).await);
        assert!((pause..pause + Duration::from_millis(10)).contains(&start.elapsed()));
    }
}
