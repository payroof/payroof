//! The address feed: where a project was paid, in the order it happened.
use super::{
    auth,
    error::{Error, Result},
};
use crate::{App, crypto::cursor, domain::access::Permission};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

const DEFAULT_LIMIT: u32 = 200;
const SCOPE: &str = "addresses";
/// One page, keyed by the position in the feed.
pub const FEED: &str = "SELECT p.seq,c.chain,p.address_index FROM paid_addresses p
     JOIN chain_state c ON c.id=p.chain_id WHERE p.project_id=? AND p.seq>? ORDER BY p.seq LIMIT ?";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    limit: Option<u32>,
    cursor: Option<String>,
}

/// `GET /v1/projects/{project}/addresses`.
pub async fn list(
    State(app): State<App>,
    Path(p): Path<String>,
    Query(q): Query<Page>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(&p), Some(Permission::Addresses)).await?;
    let most = app.config.limits.address_page;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT.min(most));
    if !(1..=most).contains(&limit) {
        return Err(Error::bad("invalid_page"));
    }
    let mut position: i64 = match q.cursor {
        Some(c) => cursor::decode(&*app.cursor_key, a.project_id, SCOPE, &c)
            .ok()
            .and_then(|position| position.parse().ok())
            .filter(|position| *position >= 0)
            .ok_or_else(|| Error::bad("invalid_cursor"))?,
        None => 0,
    };
    let mut rows = sqlx::query(FEED)
        .bind(a.project_id)
        .bind(position)
        .bind(i64::from(limit) + 1)
        .fetch_all(&app.db)
        .await?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    if let Some(last) = rows.last() {
        position = last.get("seq");
    }
    let items: Vec<Value> = rows
        .iter()
        .map(|r| json!({"chain": r.get::<String,_>("chain"), "index": r.get::<i64,_>("address_index")}))
        .collect();
    // Always present: passing it later returns only what was added since.
    let next = cursor::encode(&*app.cursor_key, a.project_id, SCOPE, &position.to_string());
    Ok(Json(json!({"items":items,"next":next,"has_more":has_more})))
}
