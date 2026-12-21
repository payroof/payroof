//! Payroof: watch-only payment references on EVM chains, a block scanner and signed webhooks.
//! See `docs/architecture.md` for how the modules fit together.
pub mod config;
pub mod crypto;
pub mod db;
pub mod delivery;
pub mod domain;
pub mod http;
pub mod maintenance;
pub mod scanner;
pub mod security;
pub mod time;
pub mod workers;
use sqlx::SqlitePool;
use std::sync::{Arc, atomic::AtomicBool};
use zeroize::Zeroizing;
/// Everything a request or a worker needs: the database, configuration and keys.
pub struct State {
    pub db: SqlitePool,
    pub config: config::Config,
    pub cursor_key: Zeroizing<[u8; 32]>,
    pub master: Zeroizing<[u8; 32]>,
    pub altcha_key: Zeroizing<String>,
    /// Set on shutdown so /readyz fails while in-flight requests finish.
    pub draining: AtomicBool,
}
/// Shared handle to [`State`].
pub type App = Arc<State>;
/// Opens the database and loads the three keys from the environment; they must all differ.
pub async fn startup(config: config::Config) -> anyhow::Result<App> {
    let db = db::connect(&config.database).await?;
    let key = security::secret::env_key("PAYROOF_ALTCHA_KEY")?;
    let app = Arc::new(State {
        db,
        config,
        cursor_key: security::secret::env_key("PAYROOF_CURSOR_KEY")?,
        master: security::secret::env_key("PAYROOF_MASTER_KEY")?,
        altcha_key: Zeroizing::new(hex::encode(*key)),
        draining: AtomicBool::new(false),
    });
    anyhow::ensure!(
        *app.cursor_key != *app.master
            && hex::encode(*app.cursor_key) != *app.altcha_key
            && hex::encode(*app.master) != *app.altcha_key,
        "keys must be distinct"
    );
    Ok(app)
}
