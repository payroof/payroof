//! Decode a block as soon as it arrives. Only the header and potential payments need to
//! stay in memory while the rest of the window is fetched.
use crate::crypto::hex;
use num_bigint::BigUint;
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

fn quantity(v: &Value) -> anyhow::Result<BigUint> {
    let s = v
        .as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .ok_or_else(|| anyhow::anyhow!("invalid quantity"))?;
    anyhow::ensure!(
        (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid quantity"
    );
    BigUint::parse_bytes(s.as_bytes(), 16).ok_or_else(|| anyhow::anyhow!("invalid quantity"))
}
pub(super) fn height(v: &Value) -> anyhow::Result<i64> {
    i64::try_from(quantity(v)?).map_err(|_| anyhow::anyhow!("quantity overflow"))
}
fn text(v: &Value, key: &str) -> anyhow::Result<String> {
    Ok(v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing RPC field"))?
        .to_ascii_lowercase())
}

fn hash(v: &Value, key: &str) -> anyhow::Result<String> {
    let value = text(v, key)?;
    anyhow::ensure!(hex::fixed::<32>(&value).is_some(), "invalid RPC hash");
    Ok(value)
}

/// Check the height even when only re-reading a hash: a block at the wrong height is
/// neither proof of a reorg nor confirmation of the checkpoint.
pub(super) fn block_hash(block: &Value, expected: i64) -> anyhow::Result<String> {
    anyhow::ensure!(
        height(&block["number"])? == expected,
        "unexpected block number"
    );
    hash(block, "hash")
}

pub(super) struct Observed {
    pub(super) height: i64,
    pub(super) hash: String,
    pub(super) parent: String,
    pub(super) time: i64,
    pub(super) incoming: Vec<Incoming>,
}

pub(super) fn block(
    value: &Value,
    number: i64,
    native: Option<&str>,
) -> anyhow::Result<Option<Observed>> {
    if value.is_null() {
        return Ok(None);
    }
    let transactions = value["transactions"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid block"))?;
    let mut block = Observed {
        height: number,
        hash: block_hash(value, number)?,
        parent: hash(value, "parentHash")?,
        time: height(&value["timestamp"])?,
        incoming: Vec::new(),
    };
    if let Some(asset) = native {
        for tx in transactions {
            let amount = quantity(&tx["value"])?;
            // A null `to` is contract creation, not a payment to a watched address.
            if tx.get("to") == Some(&Value::Null) || amount == BigUint::default() {
                continue;
            }
            let address = text(tx, "to")?;
            let sender = text(tx, "from")?;
            anyhow::ensure!(
                hex::address(&address).is_some() && hex::address(&sender).is_some(),
                "invalid transaction address"
            );
            block.incoming.push(Incoming {
                address,
                sender,
                asset: asset.to_owned(),
                transaction: hash(tx, "hash")?,
                index: NATIVE_INDEX,
                amount: amount.to_string(),
            });
        }
    }
    Ok(Some(block))
}

/// Only an explicit failure may discard a payment. Missing or inconsistent receipts
/// must be retried before the checkpoint can move.
pub(super) fn succeeded(receipt: &Value, block: &str, transaction: &str) -> anyhow::Result<bool> {
    anyhow::ensure!(
        matches_hash(&receipt["blockHash"], block)
            && matches_hash(&receipt["transactionHash"], transaction),
        "receipt of the scanned transaction not available yet"
    );
    match receipt["status"].as_str() {
        Some("0x1") => Ok(true),
        Some("0x0") => Ok(false),
        _ => anyhow::bail!("invalid transaction receipt status"),
    }
}

pub(super) fn matches_hash(value: &Value, hash: &str) -> bool {
    value.as_str().is_some_and(|s| s.eq_ignore_ascii_case(hash))
}

pub(super) const NATIVE_INDEX: i64 = -1;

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

/// The transfer a log records, if it is a watched token's well-formed `Transfer`.
pub(super) fn parse_log(
    log: &Value,
    block_hash: &str,
    tokens: &BTreeMap<String, String>,
) -> anyhow::Result<Option<Incoming>> {
    if log["removed"] == true {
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
    if !topics
        .first()
        .is_some_and(|topic| matches_hash(topic, TRANSFER_TOPIC))
    {
        return Ok(None);
    }
    anyhow::ensure!(
        matches_hash(&log["blockHash"], block_hash),
        "unexpected log block hash"
    );
    anyhow::ensure!(topics.len() == 3, "invalid ERC20 topics");
    let address = |topic: &Value| -> anyhow::Result<String> {
        let word = topic
            .as_str()
            .and_then(hex::fixed::<32>)
            .ok_or_else(|| anyhow::anyhow!("invalid address topic"))?;
        anyhow::ensure!(word[..12] == [0; 12], "invalid address topic");
        Ok(hex::encode(&word[12..]))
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
        address: address(&topics[2])?,
        sender: address(&topics[1])?,
        asset: asset.clone(),
        transaction: hash(log, "transactionHash")?,
        index: height(&log["logIndex"])?,
        amount: amount.to_string(),
    }))
}
