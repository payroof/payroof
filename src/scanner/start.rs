//! What a chain needs before its blocks are scanned: a saved start height, a verified deposit
//! factory, and every record watched on it. Each step is durable, so a restart resumes.
use super::{ScanState, head, rpc::Rpc};
use crate::{App, config::Chain, crypto, records};
use serde_json::json;
use sqlx::Row;
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const VERIFY_INTERVAL: Duration = Duration::from_secs(60);

/// Do not inherit trust across restarts, compiler upgrades or a reset of the chain.
/// A stale worker must not keep offering addresses indefinitely.
#[derive(Default)]
pub struct VerifiedFactories(Mutex<BTreeMap<String, ([u8; 20], Instant)>>);

impl VerifiedFactories {
    pub fn confirm(&self, chain: &Chain, factory: [u8; 20], runtime: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            runtime.eq_ignore_ascii_case(crypto::create2::factory_runtime()),
            "create2_factory runtime does not match this build"
        );
        let expires = Instant::now() + 2 * VERIFY_INTERVAL.max(chain.poll_interval());
        self.0
            .lock()
            .unwrap()
            .insert(chain.id.clone(), (factory, expires));
        Ok(())
    }

    pub(crate) fn verified(&self, chain: &str, factory: [u8; 20]) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(chain)
            .is_some_and(|(address, expires)| *address == factory && Instant::now() < *expires)
    }
}

/// Takes the next start-up step; whether the chain may be scanned now. `false` means records are
/// still being backfilled: call again.
pub async fn start(
    app: &App,
    chain: &Chain,
    rpc: &Rpc,
    state: &mut ScanState,
) -> anyhow::Result<bool> {
    let row = sqlx::query("SELECT next_height,create2_factory FROM chain_state WHERE chain=?")
        .bind(&chain.id)
        .fetch_one(&app.db)
        .await?;
    // The height comes first: from here on a returned address cannot be paid unseen.
    if row.get::<Option<i64>, _>("next_height").is_none() {
        let start = match chain.start_height {
            Some(height) => i64::try_from(height)?,
            None => head(rpc, &mut None).await?,
        };
        sqlx::query(
            "UPDATE chain_state SET start_height=?1,next_height=?1
             WHERE chain=?2 AND next_height IS NULL",
        )
        .bind(start)
        .bind(&chain.id)
        .execute(&app.db)
        .await?;
    }
    if let Some(factory) = chain.factory()
        && state.verify_after.is_none_or(|at| at <= Instant::now())
    {
        let stored = records::stored_factory(&row)?;
        verify(app, chain, rpc, factory, stored).await?;
        state.verify_after = Some(Instant::now() + VERIFY_INTERVAL);
    }
    records::backfill(app, chain).await
}

async fn check(app: &App, chain: &Chain, rpc: &Rpc, factory: [u8; 20]) -> anyhow::Result<()> {
    let address = crypto::hex::encode(&factory);
    let mut pin = None;
    let code = rpc
        .call(&mut pin, "eth_getCode", json!([address, "latest"]))
        .await?;
    // A getter alone is not evidence of the implementation behind it.
    let answer = rpc
        .call(
            &mut pin,
            "eth_call",
            json!([{"to":address,"data":crypto::create2::deposit_code_hash_call()},"latest"]),
        )
        .await?;
    anyhow::ensure!(
        answer.as_str().and_then(crypto::hex::fixed) == Some(crypto::create2::deposit_code_hash()),
        "create2_factory is not a deposit factory of this version"
    );
    app.factories
        .confirm(chain, factory, code.as_str().unwrap_or_default())
}

/// During a rollout keep using the previous address only if it, too, passes today's checks.
async fn verify(
    app: &App,
    chain: &Chain,
    rpc: &Rpc,
    configured: [u8; 20],
    stored: Option<[u8; 20]>,
) -> anyhow::Result<()> {
    let fallback = stored.filter(|old| *old != configured);
    for factory in [Some(configured), fallback].into_iter().flatten() {
        if let Err(error) = check(app, chain, rpc, factory).await {
            tracing::error!(chain=%chain.id, factory=%crypto::hex::encode(&factory), %error, "create2 factory not verified");
            continue;
        }
        if stored != Some(factory) {
            // Only the first factory introduces a new set of addresses to watch.
            sqlx::query(
                "UPDATE chain_state SET
                   backfilled=CASE WHEN create2_factory IS NULL THEN 0 ELSE backfilled END,
                   backfill_next=CASE WHEN create2_factory IS NULL THEN 0 ELSE backfill_next END,
                   create2_factory=? WHERE chain=?",
            )
            .bind(&factory[..])
            .bind(&chain.id)
            .execute(&app.db)
            .await?;
            tracing::info!(chain=%chain.id, "create2 factory verified");
        }
        return Ok(());
    }
    app.factories.0.lock().unwrap().remove(&chain.id);
    Ok(())
}
