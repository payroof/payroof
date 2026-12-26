//! Deletes what the service no longer needs. Every statement walks an index and works on at most
//! a batch of rows per transaction, so cleanup never holds the writer for long and never scans a
//! table.
//!
//! * [`lifecycle`] expires and deletes unpaid addresses and finished transfers.
//! * [`stats`] reports how the address counts develop.
//! * [`prune`] applies the age-based retention rules.
pub mod lifecycle;
pub mod stats;

use crate::{App, delivery::queue, time::now};

/// Rows one statement deletes at a time.
const BATCH: i64 = 1_000;
/// Expired pairings and recovery challenges stay this long so late clients get "gone" rather
/// than "not found".
const EXPIRED_FLOW_GRACE: i64 = 86_400;
/// Expired proof-of-work records stay this long (clock skew slack).
const EXPIRED_PROOF_GRACE: i64 = 300;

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
/// Deliveries that were delivered or given up.
pub const FINISHED_DELIVERIES: &str = "DELETE FROM webhook_deliveries WHERE id IN
     (SELECT id FROM webhook_deliveries
      WHERE created_at<?1 AND (sent_at IS NOT NULL OR failed_at IS NOT NULL)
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
    pub abandoned: u64,
    pub deliveries: u64,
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
        (EXPIRED_ALTCHA_REPLAY, now - EXPIRED_PROOF_GRACE),
    ] {
        pruned.expired += drain(app, sql, cutoff).await?;
    }
    let delivery_cutoff = now - retention.delivery_seconds();
    pruned.abandoned = queue::expire(app).await?;
    pruned.deliveries = drain(app, FINISHED_DELIVERIES, delivery_cutoff).await?;
    pruned.events = drain(app, OLD_EVENTS, delivery_cutoff).await?;
    pruned.access = drain(
        app,
        REVOKED_ACCESS,
        now - retention.revoked_access_seconds(),
    )
    .await?;
    Ok(pruned)
}

/// Returns up to 2,000 freed pages to the file system (see `auto_vacuum` in `db`).
pub async fn vacuum(app: &App) -> anyhow::Result<()> {
    sqlx::query("PRAGMA incremental_vacuum(2000)")
        .execute(&app.db)
        .await?;
    Ok(())
}

/// Runs `sql` until a batch comes back short.
async fn drain(app: &App, sql: &'static str, cutoff: i64) -> anyhow::Result<u64> {
    let mut total = 0;
    loop {
        let done = sqlx::query(sql)
            .bind(cutoff)
            .bind(BATCH)
            .execute(&app.db)
            .await?
            .rows_affected();
        total += done;
        if done < BATCH as u64 {
            return Ok(total);
        }
    }
}
