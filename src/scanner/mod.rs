//! Canonical block observation, fetched in concurrent windows and applied in order. Only incoming
//! transfers are read. Native transfers are top-level EVM transactions; value moved by internal
//! calls is not observed.
//!
//! * [`start`] prepares a chain: start height, deposit factory, backfill.
//! * [`window`] runs one step: fetch, chain by `parentHash`, extract payments.
//! * [`commit`] records a window atomically and confirms transfers that are deep enough.
//! * [`rewind`] undoes unconfirmed transfers when the chain reorganises.
//! * [`events`] records every state change and queues its webhooks.
mod commit;
mod events;
mod fetch;
mod parse;
mod rewind;
pub mod rpc;
mod start;
mod state;
mod window;

use crate::{App, config::Chain};
use parse::height;
use rpc::Rpc;
use serde_json::json;
use sqlx::Row;
use std::{collections::BTreeSet, time::Duration};

pub use start::{VerifiedFactories, start};
pub use state::ScanState;

/// Most blocks one scan step observes before yielding to the poll loop.
pub const MAX_BLOCKS_PER_STEP: usize = 100;
/// A head this many blocks below the highest one seen comes from a lagging node (a real
/// reorg is far shallower) and is not used.
const HEAD_REGRESSION_TOLERANCE: i64 = 32;
/// Block hashes kept per chain behind the checkpoint, never fewer than the chain's
/// confirmations. A rewind cannot pass the oldest, so a transfer row below it is out of reach of
/// every reorg.
pub const KEPT_BLOCKS: i64 = 1024;
/// Most old block hashes one commit deletes, so a large backlog drains in short transactions.
pub const PRUNE_BATCH: i64 = 5_000;
pub const PRUNE_BLOCKS: &str = "DELETE FROM chain_blocks WHERE chain_id=?1 AND height IN
     (SELECT height FROM chain_blocks WHERE chain_id=?1 AND height<?2 ORDER BY height LIMIT ?3)";
/// Which of a window's recipients are watched: one lookup however many there are.
pub const WATCHED: &str =
    "SELECT address FROM watched WHERE address IN (SELECT unhex(value) FROM json_each(?))";

pub(crate) fn kept_blocks(chain: &Chain) -> i64 {
    KEPT_BLOCKS.max(i64::from(chain.confirmations))
}

/// The subset of `0x` addresses that is watched.
pub async fn watched(
    db: &sqlx::SqlitePool,
    addresses: &[&str],
) -> anyhow::Result<BTreeSet<String>> {
    let digits: BTreeSet<&str> = addresses
        .iter()
        .filter_map(|a| a.strip_prefix("0x"))
        .collect();
    if digits.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(sqlx::query(WATCHED)
        .bind(serde_json::to_string(&digits)?)
        .fetch_all(db)
        .await?
        .iter()
        .map(|row| crate::crypto::hex::encode(row.get("address")))
        .collect())
}
/// While the head is unchanged, the last scanned block is re-verified at this interval.
const IDLE_RECHECK: Duration = Duration::from_secs(30);

/// Progress of one `scan` call.
pub struct Outcome {
    /// Blocks remain between the scan height and the head.
    pub behind: bool,
}
/// What one scan step did.
pub(crate) enum Block {
    Idle,
    Rewound,
    Scanned { next: i64 },
}

/// The chain's current block height, from the endpoint recorded in `pin` when usable.
async fn head(rpc: &Rpc, pin: &mut Option<usize>) -> anyhow::Result<i64> {
    height(&rpc.call(pin, "eth_blockNumber", json!([])).await?)
}
/// The current head, or `None` when the answering node lags far behind what was seen
/// (treated as "no new block"; the node is cooled down so another one is asked next).
async fn observe_head(
    rpc: &Rpc,
    pin: &mut Option<usize>,
    state: &ScanState,
) -> anyhow::Result<Option<i64>> {
    let mut lagged = false;
    for _ in 0..rpc.len() {
        let head = match head(rpc, pin).await {
            Ok(head) => head,
            // Only a lagging node answered; no other node is available right now.
            Err(_) if lagged => return Ok(None),
            Err(error) => return Err(error),
        };
        match (state.last_head, *pin) {
            (Some(seen), Some(i)) if head + HEAD_REGRESSION_TOLERANCE < seen => {
                rpc.penalize(i, "RPC endpoint lagging", None, false);
                *pin = None;
                lagged = true;
            }
            _ => return Ok(Some(head)),
        }
    }
    Ok(None)
}
/// Observes up to `max_blocks` new blocks. Cheap when nothing changed: with an unchanged
/// head only `eth_blockNumber` is requested (the last block is re-verified every 30 s).
/// When behind, the blocks of one step are fetched concurrently (see the module notes in
/// `docs/operations.md`), checked against each other by `parentHash`, and committed in
/// order in a few database transactions.
pub async fn scan(
    app: &App,
    chain: &Chain,
    rpc: &Rpc,
    state: &mut ScanState,
    max_blocks: usize,
) -> anyhow::Result<Outcome> {
    let mut pin = None;
    let Some(head) = observe_head(rpc, &mut pin, state).await? else {
        return Ok(Outcome { behind: false });
    };
    let unchanged = state.last_head == Some(head)
        && state
            .last_check
            .is_some_and(|checked| checked.elapsed() < IDLE_RECHECK);
    state.last_head = Some(head);
    if unchanged {
        let next: Option<i64> =
            sqlx::query_scalar("SELECT next_height FROM chain_state WHERE chain=?")
                .bind(&chain.id)
                .fetch_one(&app.db)
                .await?;
        if next.is_some_and(|next| next > head) {
            return Ok(Outcome { behind: false });
        }
    }
    let behind =
        match window::scan_window(app, chain, rpc, &mut pin, state, head, max_blocks.max(1)).await?
        {
            Block::Idle => false,
            Block::Rewound => true,
            Block::Scanned { next } => next <= head,
        };
    Ok(Outcome { behind })
}
