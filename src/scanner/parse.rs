//! Decoding of JSON-RPC values and of `Transfer` logs.
use num_bigint::BigUint;
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

pub(super) fn quantity(v: &Value) -> anyhow::Result<BigUint> {
    let s = v
        .as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .ok_or_else(|| anyhow::anyhow!("invalid quantity"))?;
    anyhow::ensure!(!s.is_empty() && s.len() <= 64, "invalid quantity");
    BigUint::parse_bytes(s.as_bytes(), 16).ok_or_else(|| anyhow::anyhow!("invalid quantity"))
}
pub(super) fn height(v: &Value) -> anyhow::Result<i64> {
    i64::try_from(quantity(v)?).map_err(|_| anyhow::anyhow!("quantity overflow"))
}
pub(super) fn text(v: &Value, key: &str) -> anyhow::Result<String> {
    Ok(v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing RPC field"))?
        .to_ascii_lowercase())
}

/// A payment to an address, as observed in a block.
pub(super) struct Incoming {
    pub(super) address: String,
    /// The payer: the transaction's `from`, or the `Transfer` log's first indexed topic.
    pub(super) sender: String,
    pub(super) asset: String,
    pub(super) transaction: String,
    /// Log index for tokens, -1 for a native transfer.
    pub(super) index: i64,
    pub(super) amount: String,
}

/// Spending of a watched address: a token `Transfer` out of it, or a native transaction it sent
/// (value, if it succeeded, plus the fee).
pub(super) struct Outgoing {
    pub(super) address: String,
    pub(super) asset: String,
    pub(super) transaction: String,
    /// Log index for tokens, -1 for a native transaction.
    pub(super) index: i64,
    pub(super) amount: String,
}

/// The transfer a log records, if it is a watched token's well-formed `Transfer`.
pub(super) fn parse_log(
    log: &Value,
    block_hash: &str,
    tokens: &BTreeMap<String, String>,
) -> anyhow::Result<Option<Incoming>> {
    if log["removed"] == true || log["blockHash"] != block_hash {
        return Ok(None);
    }
    // Reviewed RPCs still must not be allowed to bypass our configured
    // contract/event allowlist by ignoring eth_getLogs filter arguments.
    let Some(asset) = tokens.get(&text(log, "address")?) else {
        return Ok(None);
    };
    let topics = log["topics"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid topics"))?;
    if topics.first().and_then(Value::as_str) != Some(TRANSFER_TOPIC) {
        return Ok(None);
    }
    anyhow::ensure!(topics.len() == 3, "invalid ERC20 topics");
    for topic in &topics[1..] {
        let topic = topic
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("invalid address topic"))?;
        anyhow::ensure!(
            topic.len() == 66
                && topic.starts_with("0x")
                && topic[2..].bytes().all(|b| b.is_ascii_hexdigit())
                && topic[2..26].bytes().all(|b| b == b'0'),
            "invalid address topic"
        );
    }
    let topic = |i: usize| {
        topics[i]
            .as_str()
            .map(|t| format!("0x{}", &t[26..]).to_ascii_lowercase())
            .ok_or_else(|| anyhow::anyhow!("invalid topic"))
    };
    let data = log["data"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("invalid ERC20 data"))?;
    anyhow::ensure!(
        data.len() == 66 && data.starts_with("0x"),
        "invalid ERC20 data"
    );
    let amount = quantity(&log["data"])?;
    if amount == BigUint::default() {
        return Ok(None);
    }
    Ok(Some(Incoming {
        address: topic(2)?,
        sender: topic(1)?,
        asset: asset.clone(),
        transaction: text(log, "transactionHash")?,
        index: height(&log["logIndex"])?,
        amount: amount.to_string(),
    }))
}
