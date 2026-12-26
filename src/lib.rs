//! Payroof: watch-only payment references on EVM chains, a block scanner and signed webhooks.
//! See `docs/architecture.md` for how the modules fit together.
pub mod config;
pub mod crypto;
pub mod db;
pub mod delivery;
pub mod domain;
pub mod http;
pub mod maintenance;
pub mod records;
pub mod scanner;
pub mod security;
pub mod startup;
pub mod storage;
pub mod time;
pub mod workers;
use sqlx::SqlitePool;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use zeroize::Zeroizing;

/// Time one webhook delivery attempt may take.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Everything a request or a worker needs: the database, configuration and keys.
pub struct State {
    pub db: SqlitePool,
    pub config: config::Config,
    pub cursor_key: Zeroizing<[u8; 32]>,
    pub master: Zeroizing<[u8; 32]>,
    pub altcha_key: Zeroizing<String>,
    /// Set on shutdown so /readyz fails while in-flight requests finish.
    pub draining: AtomicBool,
    pub limiter: security::limits::Limiter,
    pub warnings: security::warnings::Warnings,
    /// A stored factory address is only a candidate until this process checks its code.
    pub factories: scanner::VerifiedFactories,
    pub disk: storage::Disk,
    pub attempt_timeout: Duration,
}
impl State {
    pub fn new(
        db: SqlitePool,
        config: config::Config,
        cursor_key: Zeroizing<[u8; 32]>,
        master: Zeroizing<[u8; 32]>,
        altcha_key: Zeroizing<String>,
    ) -> Self {
        let disk = storage::Disk::new(&config.database, config.addresses.min_free_bytes);
        Self {
            db,
            config,
            cursor_key,
            master,
            altcha_key,
            draining: AtomicBool::new(false),
            limiter: Default::default(),
            warnings: Default::default(),
            factories: Default::default(),
            disk,
            attempt_timeout: ATTEMPT_TIMEOUT,
        }
    }
}
/// Shared handle to [`State`].
pub type App = Arc<State>;
/// Opens the database and loads the three keys from the environment; they must all differ.
pub async fn startup(config: config::Config) -> anyhow::Result<App> {
    let db = db::connect(&config.database).await?;
    startup::prepare(&db, &config).await?;
    let key = security::secret::env_key("PAYROOF_ALTCHA_KEY")?;
    let app = Arc::new(State::new(
        db,
        config,
        security::secret::env_key("PAYROOF_CURSOR_KEY")?,
        security::secret::env_key("PAYROOF_MASTER_KEY")?,
        Zeroizing::new(hex::encode(*key)),
    ));
    anyhow::ensure!(
        *app.cursor_key != *app.master
            && hex::encode(*app.cursor_key) != *app.altcha_key
            && hex::encode(*app.master) != *app.altcha_key,
        "keys must be distinct"
    );
    Ok(app)
}
