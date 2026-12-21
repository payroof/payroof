//! Concurrent RPC reads for one scan window.
use super::{parse::TRANSFER_TOPIC, rpc};
use futures_util::{StreamExt, stream};
use rpc::Rpc;
use serde_json::{Value, json};
use std::future::Future;

/// Runs `calls` with at most `limit` in flight, results in input order.
pub(super) async fn concurrently<T, F>(limit: usize, calls: Vec<F>) -> Vec<T>
where
    F: Future<Output = T>,
{
    stream::iter(calls).buffered(limit.max(1)).collect().await
}

pub(super) async fn fetch_blocks(
    rpc: &Rpc,
    pin: Option<usize>,
    heights: &[i64],
    full: bool,
    limit: usize,
) -> Vec<anyhow::Result<Value>> {
    concurrently(
        limit,
        heights
            .iter()
            .map(|height| async move {
                let mut pin = pin;
                rpc.call(
                    &mut pin,
                    "eth_getBlockByNumber",
                    json!([format!("0x{height:x}"), full]),
                )
                .await
            })
            .collect(),
    )
    .await
}

/// Logs of one range, as returned by the node.
#[derive(Default)]
pub(super) struct RangeLogs {
    pub(super) logs: Vec<Value>,
    /// Heights the node refused even one block of; they are asked for by block hash.
    pub(super) unresolved: Vec<i64>,
    /// A range had to be split.
    pub(super) split: bool,
}
/// Token logs of `from..=to` in ranges of at most `span` blocks, splitting a range the node
/// refuses (result or range limits) until it is accepted.
pub(super) async fn range_logs(
    rpc: &Rpc,
    pin: Option<usize>,
    (from, to): (i64, i64),
    span: i64,
    address: &Value,
    limit: usize,
) -> anyhow::Result<RangeLogs> {
    let mut out = RangeLogs::default();
    let mut ranges = Vec::new();
    let mut start = from;
    while start <= to {
        let end = (start + span.max(1) - 1).min(to);
        ranges.push((start, end));
        start = end + 1;
    }
    while !ranges.is_empty() {
        let answers = concurrently(
            limit,
            ranges
                .iter()
                .map(|&(a, b)| async move {
                    let mut pin = pin;
                    rpc.call(
                        &mut pin,
                        "eth_getLogs",
                        json!([{"fromBlock":format!("0x{a:x}"),"toBlock":format!("0x{b:x}"),
                            "address":address,"topics":[TRANSFER_TOPIC]}]),
                    )
                    .await
                })
                .collect(),
        )
        .await;
        let mut again = Vec::new();
        for (&(a, b), answer) in ranges.iter().zip(answers) {
            match answer {
                Ok(logs) => out.logs.extend(match logs {
                    Value::Array(logs) => logs,
                    _ => anyhow::bail!("invalid logs"),
                }),
                Err(error) if error.is::<rpc::RangeLimit>() => {
                    out.split = true;
                    if a < b {
                        let mid = a + (b - a) / 2;
                        again.push((a, mid));
                        again.push((mid + 1, b));
                    } else {
                        out.unresolved.push(a);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        ranges = again;
    }
    Ok(out)
}

/// Raw `eth_getLogs` entries of one block, asked for by its hash.
pub(super) async fn block_logs(
    rpc: &Rpc,
    pin: Option<usize>,
    hash: &str,
    address: &Value,
) -> anyhow::Result<Vec<Value>> {
    let mut pin = pin;
    match rpc
        .call(
            &mut pin,
            "eth_getLogs",
            json!([{"blockHash":hash,"address":address,"topics":[TRANSFER_TOPIC]}]),
        )
        .await?
    {
        Value::Array(logs) => Ok(logs),
        _ => anyhow::bail!("invalid logs"),
    }
}
