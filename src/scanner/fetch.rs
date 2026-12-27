//! Concurrent RPC reads for one scan window.
use super::{
    parse::{self, Observed, TRANSFER_TOPIC},
    rpc,
};
use futures_util::{StreamExt, stream};
use rpc::Rpc;
use serde_json::{Value, json};
use std::future::Future;
use tokio::sync::Semaphore;

/// The block and log streams run concurrently and share one per-chain request budget.
/// A permit covers a whole call, including chain verification and endpoint failover.
pub(super) struct Batch<'a> {
    rpc: &'a Rpc,
    pin: Option<usize>,
    slots: Semaphore,
    limit: usize,
}

impl<'a> Batch<'a> {
    pub(super) fn new(rpc: &'a Rpc, pin: Option<usize>, limit: usize) -> Self {
        Self {
            rpc,
            pin,
            slots: Semaphore::new(limit),
            limit,
        }
    }

    async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let _slot = self.slots.acquire().await?;
        let mut pin = self.pin;
        self.rpc.call(&mut pin, method, params).await
    }

    /// Bound the number of allocated futures as well as the number of requests.
    /// Results stay in input order even when the node responds out of order.
    pub(super) async fn collect<F: Future>(
        &self,
        calls: impl IntoIterator<Item = F>,
    ) -> Vec<F::Output> {
        stream::iter(calls).buffered(self.limit).collect().await
    }

    pub(super) async fn blocks(
        &self,
        heights: std::ops::RangeInclusive<i64>,
        native: Option<&str>,
    ) -> Vec<anyhow::Result<Option<Observed>>> {
        self.collect(heights.map(|height| async move {
            let block = self
                .call(
                    "eth_getBlockByNumber",
                    json!([format!("0x{height:x}"), native.is_some()]),
                )
                .await?;
            parse::block(&block, height, native)
        }))
        .await
    }

    pub(super) async fn succeeded(&self, block: &str, tx: &str) -> anyhow::Result<bool> {
        let receipt = self.call("eth_getTransactionReceipt", json!([tx])).await?;
        parse::succeeded(&receipt, block, tx)
    }

    /// Raw `eth_getLogs` entries of one block, asked for by its hash.
    pub(super) async fn block_logs(
        &self,
        hash: &str,
        address: &Value,
    ) -> anyhow::Result<Vec<Value>> {
        self.logs(json!({"blockHash":hash,"address":address,"topics":[TRANSFER_TOPIC]}))
            .await
    }

    async fn logs(&self, filter: Value) -> anyhow::Result<Vec<Value>> {
        match self.call("eth_getLogs", Value::Array(vec![filter])).await? {
            Value::Array(logs) => Ok(logs),
            _ => anyhow::bail!("invalid logs"),
        }
    }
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
    batch: &Batch<'_>,
    (from, to): (i64, i64),
    span: i64,
    address: &Value,
) -> anyhow::Result<RangeLogs> {
    let mut out = RangeLogs::default();
    let mut ranges = Vec::new();
    let mut start = from;
    while start <= to {
        let end = start.saturating_add(span - 1).min(to);
        ranges.push((start, end));
        start = end + 1;
    }
    while !ranges.is_empty() {
        let calls = ranges.iter().copied().map(|(a, b)| {
            batch.logs(
                json!({"fromBlock":format!("0x{a:x}"),"toBlock":format!("0x{b:x}"),
                "address":address,"topics":[TRANSFER_TOPIC]}),
            )
        });
        let answers = batch.collect(calls).await;
        let mut again = Vec::new();
        for (&(a, b), answer) in ranges.iter().zip(answers) {
            match answer {
                Ok(logs) => out.logs.extend(logs),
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
