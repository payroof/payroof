//! Holdings: confirmed movements applied to per-address balances and the per-asset aggregate.
//! Called only from the transaction that confirms a block, so a movement is applied exactly once
//! and atomically with the checkpoint that says it was.
use num_bigint::BigUint;
use sqlx::{Row, Sqlite, Transaction};

/// Payers remembered per address and asset.
pub(super) const PAYERS: usize = 8;

/// One confirmed movement of one asset on one watched address.
pub(super) struct Movement {
    pub(super) height: i64,
    pub(super) mapping: i64,
    pub(super) asset: String,
    pub(super) amount: BigUint,
    /// `Some(payer)` for an incoming transfer, `None` for spending.
    pub(super) credit: Option<String>,
}

/// The largest balance a row holds (a uint256).
fn ceiling() -> BigUint {
    BigUint::from_bytes_be(&[0xff; 32])
}

/// A balance as 32 big-endian bytes: equal-length blobs sort numerically.
fn blob(balance: &BigUint) -> Vec<u8> {
    let bytes = balance.to_bytes_be();
    let mut out = vec![0; 32 - bytes.len()];
    out.extend(bytes);
    out
}

fn decimal(value: &str) -> anyhow::Result<BigUint> {
    BigUint::parse_bytes(value.as_bytes(), 10)
        .ok_or_else(|| anyhow::anyhow!("stored total is not a number"))
}

/// Adds or subtracts a movement. Spending beyond the balance (funds that predate scanning) clamps
/// at zero and marks the row approximate, as does a balance beyond a uint256.
pub(super) async fn apply(
    tx: &mut Transaction<'_, Sqlite>,
    chain: &str,
    movement: &Movement,
) -> anyhow::Result<()> {
    let row = sqlx::query(
        "SELECT project_id,address_index,balance,approximate,payers_json
         FROM holdings WHERE mapping_id=? AND asset=?",
    )
    .bind(movement.mapping)
    .bind(&movement.asset)
    .fetch_optional(&mut **tx)
    .await?;
    let (project, index, old, mut approximate, mut payers) = if let Some(row) = row {
        (
            row.get::<i64, _>("project_id"),
            row.get::<i64, _>("address_index"),
            BigUint::from_bytes_be(row.get::<&[u8], _>("balance")),
            row.get::<bool, _>("approximate"),
            serde_json::from_str::<Vec<String>>(row.get("payers_json"))?,
        )
    } else {
        let row = sqlx::query("SELECT project_id,address_index FROM receive_mappings WHERE id=?")
            .bind(movement.mapping)
            .fetch_one(&mut **tx)
            .await?;
        (
            row.get("project_id"),
            row.get("address_index"),
            BigUint::default(),
            false,
            Vec::new(),
        )
    };
    let mut new = if let Some(payer) = &movement.credit {
        payers.retain(|p| p != payer);
        payers.insert(0, payer.clone());
        payers.truncate(PAYERS);
        &old + &movement.amount
    } else if old >= movement.amount {
        &old - &movement.amount
    } else {
        approximate = true;
        BigUint::default()
    };
    if new > ceiling() {
        approximate = true;
        new = ceiling();
    }
    sqlx::query(
        "INSERT INTO holdings(mapping_id,asset,project_id,address_index,balance,approximate,payers_json)
         VALUES(?,?,?,?,?,?,?)
         ON CONFLICT(mapping_id,asset) DO UPDATE SET
           balance=excluded.balance,approximate=excluded.approximate,payers_json=excluded.payers_json",
    )
    .bind(movement.mapping)
    .bind(&movement.asset)
    .bind(project)
    .bind(index)
    .bind(blob(&new))
    .bind(approximate)
    .bind(serde_json::to_string(&payers)?)
    .execute(&mut **tx)
    .await?;

    // The aggregate moves by exactly what this row moved.
    let (total, addresses) =
        sqlx::query("SELECT total,addresses FROM holding_totals WHERE project_id=? AND asset=?")
            .bind(project)
            .bind(&movement.asset)
            .fetch_optional(&mut **tx)
            .await?
            .map_or(Ok((BigUint::default(), 0_i64)), |r| {
                decimal(r.get("total")).map(|t| (t, r.get::<i64, _>("addresses")))
            })?;
    anyhow::ensure!(total >= old, "holdings total is below one of its balances");
    let total = total - &old + &new;
    let addresses =
        addresses + i64::from(new != BigUint::default()) - i64::from(old != BigUint::default());
    sqlx::query(
        "INSERT INTO holding_totals(project_id,asset,chain,total,addresses) VALUES(?,?,?,?,?)
         ON CONFLICT(project_id,asset) DO UPDATE SET total=excluded.total,addresses=excluded.addresses",
    )
    .bind(project)
    .bind(&movement.asset)
    .bind(chain)
    .bind(total.to_string())
    .bind(addresses)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
