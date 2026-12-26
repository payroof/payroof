//! What a chain needs before its blocks are scanned: a saved start height, a verified deposit
//! factory, and every record watched on it. Each step is durable, so a restart resumes.
use super::{ScanState, head, rpc::Rpc};
use crate::{App, config::Chain, crypto, records};
use serde_json::json;
use sqlx::Row;
use std::time::{Duration, Instant};

/// Pause before a factory that failed verification is asked again.
const VERIFY_RETRY: Duration = Duration::from_secs(60);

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
    if let Some(factory) = chain.factory() {
        let stored: Option<Vec<u8>> = row.get("create2_factory");
        let due = state.verify_after.is_none_or(|at| at <= Instant::now());
        if stored.as_deref() != Some(&factory[..]) && due {
            verify(app, chain, rpc, state, factory).await;
        }
    }
    records::backfill(app, chain).await
}

/// Stores the configured factory once it proves to create the deposits Payroof knows. Until then
/// a previously verified factory stays in use.
async fn verify(app: &App, chain: &Chain, rpc: &Rpc, state: &mut ScanState, factory: [u8; 20]) {
    let result = async {
        let answer = rpc
            .call(
                &mut None,
                "eth_call",
                json!([{"to":crypto::hex::encode(&factory),
                        "data":crypto::create2::deposit_code_hash_call()},"latest"]),
            )
            .await?;
        anyhow::ensure!(
            answer.as_str().and_then(crypto::hex::fixed)
                == Some(crypto::create2::deposit_code_hash()),
            "create2_factory is not a deposit factory of this version"
        );
        // A first factory gives existing records an address here: they must be watched.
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
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => {
            tracing::info!(chain=%chain.id, "create2 factory verified");
            state.verify_after = None;
        }
        Err(error) => {
            tracing::error!(chain=%chain.id, %error, "create2 factory not verified");
            state.verify_after = Some(Instant::now() + VERIFY_RETRY);
        }
    }
}
