//! Retention: deletes what the service no longer needs, so the database stays bounded however
//! long it runs. Every statement walks an index in age order and deletes at most [`BATCH`]
//! rows per transaction, so pruning never holds the writer for long and never scans a table.
use crate::{App, time::now};

/// Rows one statement deletes at a time.
const BATCH: i64 = 1_000;
/// Expired pairings and recovery challenges stay this long so late clients get "gone" rather
/// than "not found".
const EXPIRED_FLOW_GRACE: i64 = 86_400;
/// Expired proof-of-work records and rate-limit counters stay this long (clock skew slack).
const EXPIRED_COUNTER_GRACE: i64 = 300;

/// Deletes the rows of an expiring table (it has an index on `expires_at`) that expired before `?1`.
macro_rules! expired {
    ($table:literal) => {
        concat!(
            "DELETE FROM ",
            $table,
            " WHERE rowid IN
             (SELECT rowid FROM ",
            $table,
            " WHERE expires_at<?1 ORDER BY expires_at LIMIT ?2)"
        )
    };
}

// Each statement takes `?1` a cutoff time and `?2` a batch size, and walks an index in age
// order (`tests/query_plans.rs` checks that). They are public so that test can see them.
pub const EXPIRED_PAIRINGS: &str = expired!("pairings");
pub const EXPIRED_RECOVERY_CHALLENGES: &str = expired!("recovery_challenges");
pub const EXPIRED_ALTCHA_REPLAY: &str = expired!("altcha_replay");
pub const EXPIRED_RATE_LIMITS: &str = expired!("rate_limits");
/// Deliveries that were delivered or given up.
pub const FINISHED_DELIVERIES: &str = "DELETE FROM webhook_deliveries WHERE id IN
     (SELECT id FROM webhook_deliveries
      WHERE created_at<?1 AND (sent_at IS NOT NULL OR failed_at IS NOT NULL)
      ORDER BY created_at LIMIT ?2)";
/// Deliveries still pending after the retention period; `?3` is the time they are given up.
pub const ABANDONED_DELIVERIES: &str = "UPDATE webhook_deliveries SET failed_at=?3 WHERE id IN
     (SELECT id FROM webhook_deliveries
      WHERE created_at<?1 AND sent_at IS NULL AND failed_at IS NULL
      ORDER BY created_at LIMIT ?2)";
/// Events no delivery refers to any more.
pub const OLD_EVENTS: &str = "DELETE FROM transfer_events WHERE id IN
     (SELECT e.id FROM transfer_events e
      WHERE e.created_at<?1
        AND NOT EXISTS(SELECT 1 FROM webhook_deliveries d WHERE d.event_id=e.id)
      ORDER BY e.created_at LIMIT ?2)";
pub const REVOKED_ACCESS: &str = "DELETE FROM access WHERE id IN
     (SELECT id FROM access WHERE revoked_at IS NOT NULL AND revoked_at<?1
      ORDER BY revoked_at LIMIT ?2)";

/// What one run removed, for logging and tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub expired: u64,
    pub deliveries: u64,
    pub abandoned: u64,
    pub events: u64,
    pub access: u64,
}

/// Runs every retention rule once, draining each completely.
pub async fn prune(app: &App) -> anyhow::Result<Pruned> {
    let now = now();
    let retention = &app.config.retention;
    let mut pruned = Pruned::default();
    for (sql, cutoff) in [
        (EXPIRED_PAIRINGS, now - EXPIRED_FLOW_GRACE),
        (EXPIRED_RECOVERY_CHALLENGES, now - EXPIRED_FLOW_GRACE),
        (EXPIRED_ALTCHA_REPLAY, now - EXPIRED_COUNTER_GRACE),
        (EXPIRED_RATE_LIMITS, now - EXPIRED_COUNTER_GRACE),
    ] {
        pruned.expired += drain(app, sql, cutoff, &[]).await?;
    }
    let delivery_cutoff = now - retention.delivery_seconds();
    // Finished deliveries first, so the abandon pass below only meets rows that are pending.
    pruned.deliveries = drain(app, FINISHED_DELIVERIES, delivery_cutoff, &[]).await?;
    // A receiver that stays down must not grow the queue forever: old pending deliveries are
    // given up (and deleted by the next run), which also lets the receiver's queue move on.
    pruned.abandoned = drain(app, ABANDONED_DELIVERIES, delivery_cutoff, &[now]).await?;
    pruned.events = drain(app, OLD_EVENTS, delivery_cutoff, &[]).await?;
    let access_cutoff = now - retention.revoked_access_seconds();
    pruned.access = drain(app, REVOKED_ACCESS, access_cutoff, &[]).await?;
    if pruned != Pruned::default() {
        // Return up to 2,000 freed pages to the file (see `auto_vacuum` in `db`), a bounded
        // amount per run.
        sqlx::query("PRAGMA incremental_vacuum(2000)")
            .execute(&app.db)
            .await?;
    }
    Ok(pruned)
}

/// Runs `sql` until a batch comes back short. Its parameters are `?1` the cutoff, `?2` the
/// batch size and `?3...` the `rest`.
async fn drain(app: &App, sql: &'static str, cutoff: i64, rest: &[i64]) -> anyhow::Result<u64> {
    let mut total = 0;
    loop {
        let mut query = sqlx::query(sql).bind(cutoff).bind(BATCH);
        for value in rest {
            query = query.bind(value);
        }
        let done = query.execute(&app.db).await?.rows_affected();
        total += done;
        if done < BATCH as u64 {
            return Ok(total);
        }
    }
}
