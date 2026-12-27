//! One scan step: verify the checkpoint, observe a contiguous window, then commit it in order.
use super::{
    Outcome, ScanState,
    commit::commit,
    fetch::{Batch, RangeLogs, range_logs},
    parse::{self, NATIVE_INDEX, Observed},
    rewind::rewind,
    rpc::Rpc,
    watched,
};
use crate::{App, config::Chain};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

/// Blocks recorded per database transaction while catching up.
const COMMIT_CHUNK: usize = 25;
/// Load-balanced nodes may not have indexed the newest logs on every backend yet.
const LIVE_MARGIN: i64 = 4;
const IDLE_RECHECK: Duration = Duration::from_secs(30);
/// A node may announce a new block before it can return it.
const MISSING_BLOCK_GRACE: Duration = Duration::from_secs(60);

struct Checkpoint {
    chain_id: i64,
    next: i64,
    previous: Option<String>,
    healthy: bool,
}

impl Checkpoint {
    /// Read health, position and parent in one snapshot, including on idle polls.
    async fn load(app: &App, chain: &Chain) -> anyhow::Result<Self> {
        let row = sqlx::query(
            "SELECT id,start_height,next_height,healthy,hash
             FROM chain_state LEFT JOIN chain_blocks
               ON chain_blocks.chain_id=chain_state.id AND chain_blocks.height=next_height-1
             WHERE chain=?",
        )
        .bind(&chain.id)
        .fetch_one(&app.db)
        .await?;
        let (Some(start), Some(next)) = (
            row.get::<Option<i64>, _>("start_height"),
            row.get::<Option<i64>, _>("next_height"),
        ) else {
            anyhow::bail!("chain {} has no start height yet", chain.id);
        };
        let previous: Option<String> = row.get("hash");
        anyhow::ensure!(
            previous.is_some() || next == start,
            "chain {}: no stored parent block; operator review required",
            chain.id
        );
        Ok(Self {
            chain_id: row.get("id"),
            next,
            previous,
            healthy: row.get("healthy"),
        })
    }
}

async fn canonical_hash(rpc: &Rpc, pin: &mut Option<usize>, height: i64) -> anyhow::Result<String> {
    let block = rpc
        .call(
            pin,
            "eth_getBlockByNumber",
            json!([format!("0x{height:x}"), false]),
        )
        .await?;
    anyhow::ensure!(
        !block.is_null(),
        "RPC endpoint does not have block {height} yet"
    );
    parse::block_hash(&block, height)
}

pub(super) async fn scan_window(
    app: &App,
    chain: &Chain,
    rpc: &Rpc,
    mut pin: Option<usize>,
    state: &mut ScanState,
    head: i64,
    max_blocks: usize,
) -> anyhow::Result<Outcome> {
    let checkpoint = Checkpoint::load(app, chain).await?;
    let tip = checkpoint.next - 1;
    if checkpoint.healthy
        && tip == head
        && state
            .verified_tip
            .is_some_and(|(height, at)| height == tip && at.elapsed() < IDLE_RECHECK)
    {
        return Ok(Outcome { behind: false });
    }
    // An error or rewind must never count as a successful verification on the next poll.
    state.verified_tip = None;
    if let Some(previous) = &checkpoint.previous {
        if tip > head {
            // A fallback that has not reached our checkpoint is not evidence of a reorg.
            if let Some(endpoint) = pin {
                rpc.penalize(endpoint, "RPC endpoint behind checkpoint", None, false);
            }
            return Ok(Outcome { behind: false });
        }
        if canonical_hash(rpc, &mut pin, tip).await? != *previous {
            rewind(app, chain, checkpoint.chain_id, checkpoint.next).await?;
            return Ok(Outcome { behind: true });
        }
    }
    if checkpoint.next > head {
        if !checkpoint.healthy {
            sqlx::query("UPDATE chain_state SET healthy=1 WHERE id=?")
                .bind(checkpoint.chain_id)
                .execute(&app.db)
                .await?;
        }
        state.verified_tip = Some((tip, Instant::now()));
        return Ok(Outcome { behind: false });
    }

    let last = head.min(checkpoint.next.saturating_add(max_blocks as i64 - 1));
    let batch = Batch::new(rpc, pin, state.concurrency(chain));
    let pressure = rpc.pressure();
    let result = observe(&batch, chain, &checkpoint, head, last, state, app).await;
    state.adapt(rpc.pressure() > pressure, chain);
    let blocks = result?;
    let Some(tip) = blocks.last() else {
        return Ok(Outcome { behind: false });
    };
    // The blocks are chained by parentHash, so the newest being canonical implies all are.
    anyhow::ensure!(
        canonical_hash(rpc, &mut pin, tip.height).await? == tip.hash,
        "block changed during scan"
    );
    for chunk in blocks.chunks(COMMIT_CHUNK) {
        commit(app, chain, checkpoint.chain_id, chunk).await?;
    }
    Ok(Outcome {
        behind: state.missing.is_none() && tip.height < head,
    })
}

/// Fetch blocks and older token logs together. Only the contiguous prefix belongs to this step.
async fn observe(
    batch: &Batch<'_>,
    chain: &Chain,
    checkpoint: &Checkpoint,
    head: i64,
    last: i64,
    state: &mut ScanState,
    app: &App,
) -> anyhow::Result<Vec<Observed>> {
    let mut native = None;
    let mut tokens = BTreeMap::new();
    for asset in &chain.assets {
        if asset.kind == "native" {
            native = Some(asset.id.as_str());
        } else {
            let (_, contract) = asset
                .id
                .split_once("/erc20:")
                .ok_or_else(|| anyhow::anyhow!("invalid token"))?;
            tokens.insert(contract.to_owned(), asset.id.clone());
        }
    }
    let address = match tokens.keys().collect::<Vec<_>>().as_slice() {
        [one] => json!(one),
        many => json!(many),
    };
    let next = checkpoint.next;
    let to = last.min(head - LIVE_MARGIN);
    let range = (!tokens.is_empty() && to > next).then_some((next, to));
    let span = state.log_span();
    let (blocks, ranged) = tokio::join!(batch.blocks(next..=last, native), async {
        match range {
            Some(range) => range_logs(batch, range, span, &address).await,
            None => Ok(RangeLogs::default()),
        }
    });
    let ranged = ranged?;
    if range.is_some() {
        state.adapt_span(ranged.split, span);
    }
    let mut window = contiguous(blocks, checkpoint, state, head)?;
    if !window.is_empty() {
        if !tokens.is_empty() {
            add_logs(batch, &mut window, &tokens, &address, range, ranged).await?;
        }
        filter_payments(app, batch, &mut window).await?;
    }
    Ok(window)
}

fn contiguous(
    blocks: Vec<anyhow::Result<Option<Observed>>>,
    checkpoint: &Checkpoint,
    state: &mut ScanState,
    head: i64,
) -> anyhow::Result<Vec<Observed>> {
    let mut window: Vec<Observed> = Vec::with_capacity(blocks.len());
    let mut missing = None;
    for result in blocks {
        let height = checkpoint.next + window.len() as i64;
        let block = match result {
            Ok(Some(block)) => block,
            Ok(None) => {
                let since = match state.missing {
                    Some((h, since)) if h == height => since,
                    _ => Instant::now(),
                };
                anyhow::ensure!(
                    since.elapsed() < MISSING_BLOCK_GRACE,
                    "RPC endpoint does not have block {height} below head {head}"
                );
                missing = Some((height, since));
                break;
            }
            Err(error) if window.is_empty() => return Err(error),
            Err(error) => {
                tracing::debug!(chain_id=checkpoint.chain_id, height, %error, "block fetch failed; window cut short");
                break;
            }
        };
        let expected = window
            .last()
            .map(|b| b.hash.as_str())
            .or(checkpoint.previous.as_deref());
        if expected.is_some_and(|hash| hash != block.parent) {
            anyhow::ensure!(
                !window.is_empty(),
                "inconsistent parent; retry canonical head"
            );
            break;
        }
        window.push(block);
    }
    state.missing = missing;
    Ok(window)
}

/// Use a range response only for heights where it agrees with the canonical window.
/// Live, unresolved or conflicting heights need a fresh query by hash, never a merge.
async fn add_logs(
    batch: &Batch<'_>,
    blocks: &mut [Observed],
    tokens: &BTreeMap<String, String>,
    address: &Value,
    range: Option<(i64, i64)>,
    ranged: RangeLogs,
) -> anyhow::Result<()> {
    let mut logs: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    let mut retry: BTreeSet<_> = ranged.unresolved.into_iter().collect();
    for log in ranged.logs {
        let height = parse::height(&log["blockNumber"])?;
        if log["removed"] == true {
            retry.insert(height);
        } else {
            logs.entry(height).or_default().push(log);
        }
    }
    let needs_hash = |block: &Observed| {
        !range.is_some_and(|(from, to)| (from..=to).contains(&block.height))
            || retry.contains(&block.height)
            || logs.get(&block.height).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|log| !parse::matches_hash(&log["blockHash"], &block.hash))
            })
    };
    let mut requests = Vec::new();
    for block in blocks.iter().filter(|b| needs_hash(b)) {
        requests.push(async move { (block.height, batch.block_logs(&block.hash, address).await) });
    }
    let fetched = batch.collect(requests).await;
    for (height, result) in fetched {
        logs.insert(height, result?);
    }
    for block in blocks {
        for log in logs.remove(&block.height).into_iter().flatten() {
            if let Some(payment) = parse::parse_log(&log, &block.hash, tokens)? {
                block.incoming.push(payment);
            }
        }
    }
    Ok(())
}

/// One indexed lookup covers both native and token recipients. Only a native payment to
/// a watched address needs a receipt; token logs already reflect successful execution.
async fn filter_payments(
    app: &App,
    batch: &Batch<'_>,
    blocks: &mut [Observed],
) -> anyhow::Result<()> {
    let recipients: Vec<_> = blocks
        .iter()
        .flat_map(|b| &b.incoming)
        .map(|item| item.address.as_str())
        .collect();
    let owned = watched(&app.db, &recipients).await?;
    let mut pending = Vec::new();
    for (i, block) in blocks.iter_mut().enumerate() {
        for payment in std::mem::take(&mut block.incoming) {
            if owned.contains(&payment.address) {
                pending.push((i, payment));
            }
        }
    }
    let checks = pending.into_iter().map(|(i, payment)| {
        let hash = &blocks[i].hash;
        async move {
            let succeeded = payment.index != NATIVE_INDEX
                || batch.succeeded(hash, &payment.transaction).await?;
            Ok::<_, anyhow::Error>((i, payment, succeeded))
        }
    });
    for result in batch.collect(checks).await {
        let (i, payment, succeeded) = result?;
        if succeeded {
            blocks[i].incoming.push(payment);
        }
    }
    Ok(())
}
