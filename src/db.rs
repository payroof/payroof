//! The SQLite pool and its settings.
use sqlx::{
    SqlitePool,
    sqlite::{
        SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions,
        SqliteSynchronous,
    },
};
use std::{str::FromStr, time::Duration};

/// Connections in the pool. SQLite has one writer at a time, so more than a few only help
/// concurrent readers; each one also holds its own page cache.
const POOL_SIZE: u32 = 6;
/// How long a connection waits for the writer lock before the request fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Page cache per connection, in KiB (a negative `cache_size` is a size, not a page count).
const CACHE_KIB: i64 = 8 * 1024;
/// Memory-mapped I/O window: reads of the hot indexes come straight from the OS page cache.
const MMAP_BYTES: i64 = 256 * 1024 * 1024;
/// Rows `PRAGMA optimize` samples per index when it refreshes planner statistics.
const ANALYSIS_LIMIT: i64 = 1_000;
/// The write-ahead log file is truncated back to this size after a checkpoint.
const WAL_LIMIT_BYTES: i64 = 64 * 1024 * 1024;

/// Opens (creating if needed) the database at `url` and applies the migrations.
pub async fn connect(url: &str) -> anyhow::Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        // Every commit reaches the disk before it is answered: an allocation lost to a power cut
        // would give the same index, and so the same address, to another order.
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(BUSY_TIMEOUT)
        // Freed pages are returned to the file by `maintenance::prune` (incremental vacuum), so
        // the file does not stay at its high-water mark after expired rows are deleted.
        .auto_vacuum(SqliteAutoVacuum::Incremental)
        .pragma("cache_size", format!("-{CACHE_KIB}"))
        .pragma("mmap_size", MMAP_BYTES.to_string())
        .pragma("journal_size_limit", WAL_LIMIT_BYTES.to_string())
        .pragma("temp_store", "memory")
        // `PRAGMA optimize` (run hourly by the maintenance worker and when a connection closes)
        // refreshes planner statistics of tables that changed a lot; this bounds its sampling.
        .pragma("analysis_limit", ANALYSIS_LIMIT.to_string())
        .optimize_on_close(true, None);
    let pool = SqlitePoolOptions::new()
        .max_connections(POOL_SIZE)
        .connect_with(options)
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// Reserve the SQLite writer before reading. SQLx rolls back on drop.
pub async fn write(pool: &SqlitePool) -> Result<sqlx::Transaction<'_, sqlx::Sqlite>, sqlx::Error> {
    pool.begin_with("BEGIN IMMEDIATE").await
}
