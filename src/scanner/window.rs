//! One scan step: fetch a window of blocks concurrently, chain it by `parentHash`, extract the
//! payments to watched addresses and commit them in order.
use super::{
    Block,
    commit::{Observed, commit},
    fetch::{block_logs, concurrently, fetch_blocks, range_logs},
    parse::{Incoming, height, parse_log, quantity, text},
    rewind::rewind,
    rpc::Rpc,
    state::ScanState,
    watched,
};
use crate::{App, config::Chain};
use num_bigint::BigUint;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Blocks recorded per database transaction while catching up.
const COMMIT_CHUNK: usize = 25;
/// The newest blocks (within this many of the head) get their logs by block hash.
const LIVE_MARGIN: i64 = 4;
/// How long a block below the reported head may stay unavailable before the scanner reports
/// it. Load-balanced providers announce a head before every backend has the block; that is
/// retried on the next poll instead of marking the chain unhealthy.
const MISSING_BLOCK_GRACE: Duration = Duration::from_secs(60);

/// Watched assets: exactly the ones configured for this chain, nothing else.
struct Assets {
    natives: Vec<String>,
    /// contract -> asset id
    tokens: BTreeMap<String, String>,
}
impl Assets {
    fn new(chain: &Chain) -> anyhow::Result<Self> {
        let mut natives = Vec::new();
        let mut tokens = BTreeMap::new();
        for a in &chain.assets {
            if a.kind == "native" {
                natives.push(a.id.clone());
            } else {
                let contract =
                    a.id.split_once("/erc20:")
                        .ok_or_else(|| anyhow::anyhow!("invalid token"))?
                        .1;
                tokens.insert(contract.to_owned(), a.id.clone());
            }
        }
        Ok(Self { natives, tokens })
    }
    /// The `address` member of an `eth_getLogs` filter covering every watched token.
    fn address_filter(&self) -> Value {
        match self.tokens.keys().collect::<Vec<_>>().as_slice() {
            [one] => json!(one),
            many => json!(many),
        }
    }
}

pub(super) async fn scan_window(
    app: &App,
    chain: &Chain,
    rpc: &Rpc,
    pin: &mut Option<usize>,
    state: &mut ScanState,
    head: i64,
    max_blocks: usize,
) -> anyhow::Result<Block> {
    let row = sqlx::query("SELECT id,start_height,next_height FROM chain_state WHERE chain=?")
        .bind(&chain.id)
        .fetch_one(&app.db)
        .await?;
    let chain_id: i64 = row.get("id");
    let (Some(start), Some(next)) = (
        row.get::<Option<i64>, _>("start_height"),
        row.get::<Option<i64>, _>("next_height"),
    ) else {
        anyhow::bail!("chain {} has no start height yet", chain.id);
    };
    let previous: Option<String> =
        sqlx::query_scalar("SELECT hash FROM chain_blocks WHERE chain_id=? AND height=?")
            .bind(chain_id)
            .bind(next - 1)
            .fetch_optional(&app.db)
            .await?;
    // Without the parent's hash a reorg would go unnoticed.
    anyhow::ensure!(
        previous.is_some() || next <= start,
        "chain {}: no stored parent block; operator review required",
        chain.id
    );
    // The window is chained to the last committed block by `parentHash` below; that block
    // itself is re-verified against the node once per step.
    if let Some(previous) = previous.as_ref() {
        let actual = rpc
            .call(
                pin,
                "eth_getBlockByNumber",
                json!([format!("0x{:x}", next - 1), false]),
            )
            .await?;
        state.last_check = Some(Instant::now());
        // A node that does not know a block at or below the head it reported is behind
        // (e.g. after failover); that is not evidence of a reorg.
        anyhow::ensure!(
            !actual.is_null() || next - 1 > head,
            "RPC endpoint does not have the last scanned block yet"
        );
        if actual.is_null() || text(&actual, "hash")? != *previous {
            rewind(app, chain, chain_id, next).await?;
            return Ok(Block::Rewound);
        }
    }
    if next > head {
        if !state.healthy_marked {
            sqlx::query("UPDATE chain_state SET healthy=1 WHERE id=?")
                .bind(chain_id)
                .execute(&app.db)
                .await?;
            state.healthy_marked = true;
        }
        return Ok(Block::Idle);
    }
    let assets = Assets::new(chain)?;
    // Transactions are only needed to see native transfers.
    let watches_native = !assets.natives.is_empty();
    let count = usize::try_from(head - next + 1)
        .unwrap_or(usize::MAX)
        .min(max_blocks);
    let heights: Vec<i64> = (next..).take(count).collect();
    let last = *heights.last().expect("window is not empty");
    let limit = state.concurrency(chain);
    // Blocks within LIVE_MARGIN of the head are asked for by hash: load-balanced nodes
    // may not index the newest logs on every backend yet.
    let range_to = last.min(head - LIVE_MARGIN);
    let range = (!assets.tokens.is_empty() && range_to > next).then_some((next, range_to));
    let address = assets.address_filter();
    let pressure = rpc.pressure();
    let span = state.log_span();
    let (blocks, ranged) = tokio::join!(
        fetch_blocks(rpc, *pin, &heights, watches_native, limit),
        async {
            match range {
                Some(range) => {
                    Some(range_logs(rpc, *pin, range, span, &address, (limit / 4).max(1)).await)
                }
                None => None,
            }
        }
    );
    state.adapt(rpc.pressure() > pressure, chain);
    let ranged = ranged.transpose()?;
    if let Some(ranged) = &ranged {
        state.adapt_span(ranged.split, span);
    }

    // The longest run of consecutive blocks that chain to each other and to our last block.
    let mut window: Vec<(i64, Value, String, String)> = Vec::new();
    let mut unavailable = None;
    for (height, block) in heights.iter().zip(blocks) {
        let first = window.is_empty();
        let block = match block {
            Ok(block) => block,
            Err(error) if first => return Err(error),
            Err(error) => {
                tracing::debug!(chain=%chain.id, height, %error, "block fetch failed; window cut short");
                break;
            }
        };
        if block.is_null() {
            if !first {
                // The node announced this block before it can serve it: commit what we
                // have and look again on the next poll, on another backend.
                *pin = None;
                unavailable = Some(*height);
                break;
            }
            let since = match state.missing {
                Some((missing, since)) if missing == next => since,
                _ => Instant::now(),
            };
            anyhow::ensure!(
                since.elapsed() < MISSING_BLOCK_GRACE,
                "RPC endpoint does not have block {next} below head {head}"
            );
            state.missing = Some((next, since));
            tracing::debug!(chain=%chain.id, height = next, "block not available yet; retrying");
            // Ask a different backend next time rather than the one that just lagged.
            *pin = None;
            return Ok(Block::Idle);
        }
        let hash = text(&block, "hash")?;
        let parent = text(&block, "parentHash")?;
        let expected = match window.last() {
            Some((_, _, hash, _)) => Some(hash.as_str()),
            None => previous.as_deref(),
        };
        if expected.is_some_and(|h| h != parent) {
            anyhow::ensure!(!first, "inconsistent parent; retry canonical head");
            // The node answered from two different chains while we fetched; keep the
            // blocks that chain and fetch the rest again next step.
            break;
        }
        anyhow::ensure!(block["transactions"].is_array(), "invalid block");
        window.push((*height, block, hash, parent));
    }
    state.missing = unavailable.map(|height| match state.missing {
        Some((missing, since)) if missing == height => (height, since),
        _ => (height, Instant::now()),
    });
    let last = window.last().expect("first block is present").0;
    let cut = window.len();

    // Token logs per block: from the range query where the block's hash matches, otherwise
    // (live blocks, unresolved or mismatching heights) asked for by block hash.
    let mut raw: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    let mut by_hash: Vec<usize> = Vec::new();
    if !assets.tokens.is_empty() {
        let mut dirty = std::collections::BTreeSet::new();
        let covered = |h: i64| range.is_some_and(|(a, b)| (a..=b).contains(&h));
        if let Some(ranged) = &ranged {
            dirty.extend(ranged.unresolved.iter().copied());
            for log in &ranged.logs {
                if log["removed"] == true {
                    continue;
                }
                let h = height(&log["blockNumber"])?;
                let Some(slot) = h.checked_sub(next).and_then(|i| usize::try_from(i).ok()) else {
                    continue;
                };
                let Some((_, _, hash, _)) = window.get(slot).filter(|_| covered(h)) else {
                    continue;
                };
                if log["blockHash"] == hash.as_str() {
                    raw.entry(h).or_default().push(log.clone());
                } else {
                    dirty.insert(h);
                }
            }
        }
        for (i, (h, ..)) in window.iter().enumerate() {
            if !covered(*h) || dirty.contains(h) {
                raw.remove(h);
                by_hash.push(i);
            }
        }
    }
    let fetched = concurrently(
        limit,
        by_hash
            .iter()
            .map(|&i| {
                let (pin, hash, address) = (*pin, window[i].2.as_str(), &address);
                async move { block_logs(rpc, pin, hash, address).await }
            })
            .collect(),
    )
    .await;
    for (&i, logs) in by_hash.iter().zip(fetched) {
        raw.insert(window[i].0, logs?);
    }

    // Native payments: top-level transactions with value to a watched address, confirmed by
    // receipt. Receipts are fetched only for those.
    let mut pending = Vec::new();
    if watches_native {
        let mut candidates = Vec::new();
        for (i, (_, block, ..)) in window.iter().enumerate() {
            for transaction in block["transactions"].as_array().into_iter().flatten() {
                let value = quantity(&transaction["value"])?;
                if transaction["to"].is_null() || value == BigUint::default() {
                    continue;
                }
                candidates.push((i, transaction, text(transaction, "to")?, value));
            }
        }
        // One indexed lookup for the whole window instead of one per transaction.
        let recipients: Vec<&str> = candidates.iter().map(|c| c.2.as_str()).collect();
        let owned = watched(&app.db, &recipients).await?;
        for (i, transaction, to, value) in candidates {
            if owned.contains(&to) {
                pending.push(Native {
                    block: i,
                    hash: text(transaction, "hash")?,
                    from: text(transaction, "from")?,
                    to,
                    value,
                });
            }
        }
    }
    let preferred = *pin;
    let receipts = concurrently(
        limit,
        pending
            .iter()
            .map(|native| async move {
                let mut pin = preferred;
                rpc.call(&mut pin, "eth_getTransactionReceipt", json!([native.hash]))
                    .await
            })
            .collect(),
    )
    .await;
    let mut observed = window
        .iter()
        .map(|(height_, block, hash, parent)| {
            Ok(Observed {
                height: *height_,
                hash: hash.clone(),
                parent: parent.clone(),
                time: height(&block["timestamp"])?,
                incoming: Vec::new(),
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for (native, receipt) in pending.into_iter().zip(receipts) {
        let receipt = receipt?;
        // A payment is never dropped because a node lags: the step is retried instead.
        anyhow::ensure!(
            receipt["blockHash"] == observed[native.block].hash.as_str(),
            "receipt of the scanned block not available yet"
        );
        if receipt["status"] != "0x1" {
            continue;
        }
        for asset in &assets.natives {
            observed[native.block].incoming.push(Incoming {
                address: native.to.clone(),
                sender: native.from.clone(),
                asset: asset.clone(),
                transaction: native.hash.clone(),
                index: -1,
                amount: native.value.to_string(),
            });
        }
    }
    // Token transfers into watched addresses; one lookup for the whole window.
    let mut logged = Vec::new();
    for (i, block) in observed.iter().enumerate() {
        for log in raw.get(&block.height).into_iter().flatten() {
            if let Some(transfer) = parse_log(log, &block.hash, &assets.tokens)? {
                logged.push((i, transfer));
            }
        }
    }
    let recipients: Vec<&str> = logged.iter().map(|(_, t)| t.address.as_str()).collect();
    let owned = watched(&app.db, &recipients).await?;
    for (i, transfer) in logged {
        if owned.contains(&transfer.address) {
            observed[i].incoming.push(transfer);
        }
    }

    // Verify the window still belongs to the current canonical chain before committing. The
    // blocks are chained by parentHash, so the newest being canonical implies all are.
    let current = rpc
        .call(
            pin,
            "eth_getBlockByNumber",
            json!([format!("0x{last:x}"), false]),
        )
        .await?;
    anyhow::ensure!(
        text(&current, "hash")? == observed[cut - 1].hash,
        "block changed during scan"
    );
    for chunk in observed.chunks(COMMIT_CHUNK) {
        commit(app, chain, chain_id, chunk).await?;
    }
    state.healthy_marked = true;
    if unavailable.is_some() {
        return Ok(Block::Idle);
    }
    Ok(Block::Scanned { next: last + 1 })
}

/// A top-level transaction that pays a watched address.
struct Native {
    /// Index in the window.
    block: usize,
    hash: String,
    from: String,
    to: String,
    value: BigUint,
}
