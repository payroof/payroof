//! Holdings: per-asset totals and the addresses that hold an asset, from confirmed movements.
use super::{
    auth,
    error::{Error, Result},
};
use crate::{
    App,
    crypto::cursor,
    domain::{access::Permission, asset},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

/// Most addresses one page returns.
const MAX_PAGE: u32 = 1000;
const DEFAULT_PAGE: u32 = 200;

/// `GET /v1/projects/{project}/holdings`: one aggregate per asset, maintained by the scanner, so
/// the cost is the number of assets however many addresses there are.
pub async fn totals(
    State(app): State<App>,
    Path(p): Path<String>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(&p), Some(Permission::Holdings)).await?;
    let rows = sqlx::query(
        "SELECT t.chain,t.asset,t.total,t.addresses,
                (SELECT holdings_height FROM chain_state WHERE chain=t.chain) AS holdings_height
         FROM holding_totals t WHERE t.project_id=? AND t.addresses>0 ORDER BY t.asset",
    )
    .bind(a.project_id)
    .fetch_all(&app.db)
    .await?;
    let assets: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "chain": r.get::<String,_>("chain"),
                "asset": r.get::<String,_>("asset"),
                "total": r.get::<String,_>("total"),
                "addresses": r.get::<i64,_>("addresses").to_string(),
                "height": r.get::<i64,_>("holdings_height").to_string(),
            })
        })
        .collect();
    Ok(Json(json!({ "assets": assets })))
}

/// Query of the address listing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    limit: Option<u32>,
    cursor: Option<String>,
}

/// The sort key of a row: its balance as 64 hex digits and its derivation index.
fn position(balance: &[u8], index: i64) -> String {
    format!("{}:{index}", hex(balance))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses a cursor position back into the balance bytes and the index.
fn parse_position(position: &str) -> Option<(Vec<u8>, i64)> {
    let (balance, index) = position.split_once(':')?;
    if balance.len() != 64 || !balance.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let balance = (0..32)
        .map(|i| u8::from_str_radix(&balance[2 * i..2 * i + 2], 16))
        .collect::<std::result::Result<Vec<u8>, _>>()
        .ok()?;
    let index: i64 = index.parse().ok().filter(|i| *i >= 0)?;
    Some((balance, index))
}

/// `GET /v1/projects/{project}/holdings/{asset}/addresses`: addresses with a positive balance,
/// largest first (ties: higher derivation index first), keyset-paged through an index.
pub async fn addresses(
    State(app): State<App>,
    Path((p, asset_id)): Path<(String, String)>,
    Query(q): Query<Page>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(&p), Some(Permission::Holdings)).await?;
    if asset::classify(&asset_id).is_none() {
        return Err(Error::bad("invalid_asset"));
    }
    let limit = q.limit.unwrap_or(DEFAULT_PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(Error::bad("invalid_page"));
    }
    let scope = format!("holdings:{asset_id}");
    let after = match q.cursor {
        Some(c) => Some(
            cursor::decode(&*app.cursor_key, a.project_id, &scope, &c)
                .ok()
                .and_then(|position| parse_position(&position))
                .ok_or_else(|| Error::bad("invalid_cursor"))?,
        ),
        None => None,
    };
    // The positive-balance condition is the one of the partial index `holding_rank`.
    const FIRST: &str =
        "SELECT h.address_index,h.balance,h.approximate,h.payers_json,m.address,m.reference
         FROM holdings h JOIN receive_mappings m ON m.id=h.mapping_id
         WHERE h.project_id=? AND h.asset=? AND h.balance > zeroblob(32)
         ORDER BY h.balance DESC,h.address_index DESC LIMIT ?";
    const NEXT: &str =
        "SELECT h.address_index,h.balance,h.approximate,h.payers_json,m.address,m.reference
         FROM holdings h JOIN receive_mappings m ON m.id=h.mapping_id
         WHERE h.project_id=? AND h.asset=? AND h.balance > zeroblob(32)
           AND (h.balance,h.address_index) < (?,?)
         ORDER BY h.balance DESC,h.address_index DESC LIMIT ?";
    let query = sqlx::query(if after.is_some() { NEXT } else { FIRST })
        .bind(a.project_id)
        .bind(&asset_id);
    let query = match &after {
        Some((balance, index)) => query.bind(balance.as_slice()).bind(index),
        None => query,
    };
    let rows = query.bind(i64::from(limit) + 1).fetch_all(&app.db).await?;
    let page = &rows[..rows.len().min(limit as usize)];
    let items = page
        .iter()
        .map(|r| {
            let balance = num_bigint::BigUint::from_bytes_be(r.get::<&[u8], _>("balance"));
            Ok(json!({
                "address": r.get::<String,_>("address"),
                "index": r.get::<i64,_>("address_index").to_string(),
                "reference": r.get::<String,_>("reference"),
                "balance": balance.to_string(),
                "approximate": r.get::<bool,_>("approximate"),
                "payers": serde_json::from_str::<Vec<String>>(r.get("payers_json"))?,
            }))
        })
        .collect::<Result<Vec<Value>>>()?;
    let next = (rows.len() > page.len()).then(|| {
        let last = &page[page.len() - 1];
        cursor::encode(
            &*app.cursor_key,
            a.project_id,
            &scope,
            &position(last.get::<&[u8], _>("balance"), last.get("address_index")),
        )
    });
    Ok(Json(json!({ "items": items, "next": next })))
}
