//! The periodic report on addresses, read from the counters and index heads only.
use super::lifecycle::horizon;
use crate::{App, time::now};
use sqlx::Row;

pub const OLDEST_EXPIRED: &str =
    "SELECT MIN(watch_until) FROM addresses WHERE state=1 AND open_transfers=0";

#[derive(Debug, PartialEq, Eq)]
pub struct Stats {
    pub permanent: i64,
    /// Unpaid addresses, expired ones included, and the server's limit for them.
    pub unpaid: i64,
    pub unpaid_limit: i64,
    /// Expired and not deleted yet.
    pub expired: i64,
    /// Seconds since the oldest of those that waits only for the chains stopped being watched.
    pub oldest_expired_seconds: Option<i64>,
    /// The chain that is the furthest behind.
    pub holding_back: String,
}

pub async fn gather(app: &App) -> anyhow::Result<Stats> {
    let mut db = app.db.acquire().await?;
    let row = sqlx::query("SELECT unpaid,expired,permanent FROM server_counters")
        .fetch_one(&mut *db)
        .await?;
    let oldest: Option<i64> = sqlx::query_scalar(OLDEST_EXPIRED)
        .fetch_one(&mut *db)
        .await?;
    Ok(Stats {
        permanent: row.get("permanent"),
        unpaid: row.get("unpaid"),
        unpaid_limit: app.config.addresses.server_unpaid,
        expired: row.get("expired"),
        oldest_expired_seconds: oldest.map(|until| now() - until),
        holding_back: horizon(&mut db, &app.config).await?.chain,
    })
}

/// Logs the report; `previous` is the permanent count of the last one, for the growth.
pub async fn log(app: &App, previous: &mut Option<i64>) -> anyhow::Result<()> {
    let stats = gather(app).await?;
    let growth = stats.permanent - previous.unwrap_or(stats.permanent);
    *previous = Some(stats.permanent);
    tracing::info!(
        permanent = stats.permanent,
        permanent_growth = growth,
        unpaid = stats.unpaid,
        unpaid_limit = stats.unpaid_limit,
        expired_not_deleted = stats.expired,
        oldest_expired_seconds = stats.oldest_expired_seconds,
        holding_back = %stats.holding_back,
        "address statistics"
    );
    Ok(())
}
