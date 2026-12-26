//! Pairing: an app asks, a wallet approves, the app retrieves a delegated credential once.
use super::{
    CheckedJson, auth,
    error::{Error, Result},
    projects::Grant,
};
use crate::{
    App,
    domain::access::Permission,
    security::secret::{hash, id},
    time::{now, rfc},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
/// How long a request can be approved and its credential retrieved.
const LIFETIME: i64 = 300;
/// Seconds between two polls.
const RETRY_AFTER: i64 = 5;
/// What an app asks for, as the API shows it.
#[derive(Serialize)]
pub struct Pairing {
    id: String,
    name: String,
    permissions: Vec<Permission>,
    status: String,
    expires_at: String,
}
/// A new request with what only the app that made it needs.
#[derive(Serialize)]
pub struct CreatedPairing {
    #[serde(flatten)]
    pairing: Pairing,
    url: String,
    poll_secret: String,
    retry_after: i64,
}
/// The answer to the poll that retrieves the credential.
#[derive(Serialize)]
struct Approved {
    status: &'static str,
    #[serde(flatten)]
    grant: Grant,
}
/// Body of pairing creation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    name: String,
    permissions: Vec<Permission>,
    altcha: altcha::Payload,
}
/// `POST /v1/pairings`: an app asks for a credential; returns the request and its poll secret.
pub async fn create(
    State(app): State<App>,
    CheckedJson(b): CheckedJson<Create>,
) -> Result<(StatusCode, Json<CreatedPairing>)> {
    auth::valid_permissions(&b.permissions)?;
    auth::valid_name(&b.name)?;
    super::altcha::consume(&app, &b.altcha, "pairing").await?;
    let mut tx = crate::db::write(&app.db).await?;
    // INDEXED BY: only the live pairings (at most the capacity) may be read, never the expired
    // rows that wait for retention, whatever the planner's statistics say.
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pairings INDEXED BY pairing_expiry
         WHERE expires_at>? AND status IN ('pending','approved')",
    )
    .bind(now())
    .fetch_one(&mut *tx)
    .await?;
    if count >= app.config.limits.pairing_capacity {
        return Err(Error::unavailable("pairing_capacity"));
    }
    let secret = id("pairsec_")?;
    let id = id("pair_")?;
    let expires_at = now() + LIFETIME;
    sqlx::query(
        "INSERT INTO pairings(id_hash,poll_hash,name,permissions_json,status,expires_at)
         VALUES(?,?,?,?,'pending',?)",
    )
    .bind(hash(&id))
    .bind(hash(&secret))
    .bind(&b.name)
    .bind(serde_json::to_string(&b.permissions)?)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedPairing {
            url: format!(
                "{}/v1/pairings/{id}",
                app.config.origin.trim_end_matches('/')
            ),
            pairing: Pairing {
                id,
                name: b.name,
                permissions: b.permissions,
                status: "pending".into(),
                expires_at: rfc(expires_at),
            },
            poll_secret: secret,
            retry_after: RETRY_AFTER,
        }),
    ))
}
/// `GET /v1/pairings/{id}`: what is being asked, for the wallet to show before approving.
pub async fn get(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Pairing>> {
    let r =
        sqlx::query("SELECT name,permissions_json,status,expires_at FROM pairings WHERE id_hash=?")
            .bind(hash(&id))
            .fetch_optional(&app.db)
            .await?
            .ok_or_else(Error::not_found)?;
    if r.get::<i64, _>("expires_at") <= now() {
        return Err(Error::gone("pairing_expired"));
    }
    Ok(Json(Pairing {
        id,
        name: r.get("name"),
        permissions: auth::stored_permissions(r.get("permissions_json"))?,
        status: r.get("status"),
        expires_at: rfc(r.get("expires_at")),
    }))
}
/// `PUT /v1/pairings/{id}`: a credential with `access` approves, never delegating more than it holds.
pub async fn approve(
    State(app): State<App>,
    Path(id): Path<String>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<StatusCode> {
    if !body.is_empty() {
        return Err(Error::bad("unexpected_body"));
    }
    let a = auth::auth(&app, &h, Some(Permission::Access)).await?;
    let mut tx = crate::db::write(&app.db).await?;
    let pairing =
        sqlx::query("SELECT status,expires_at,permissions_json FROM pairings WHERE id_hash=?")
            .bind(hash(&id))
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(Error::not_found)?;
    if pairing.get::<i64, _>("expires_at") <= now() {
        return Err(Error::gone("pairing_expired"));
    }
    if pairing.get::<String, _>("status") != "pending" {
        return Err(Error::conflict("pairing_unavailable"));
    }
    // As with creating access directly, an approver never delegates more than it holds.
    let requested = auth::stored_permissions(pairing.get("permissions_json"))?;
    if requested.iter().any(|p| !a.permissions.contains(p)) {
        return Err(Error::denied());
    }
    let n = sqlx::query(
        "UPDATE pairings SET status='approved',project_id=?,approver=?
         WHERE id_hash=? AND status='pending' AND expires_at>?",
    )
    .bind(a.project_id)
    .bind(a.access_id)
    .bind(hash(&id))
    .bind(now())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n != 1 {
        return Err(Error::conflict("pairing_unavailable"));
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
/// `POST /v1/pairings/{id}/token`: the requester polls with its poll secret and gets the credential once.
pub async fn token(
    State(app): State<App>,
    Path(id): Path<String>,
    h: HeaderMap,
) -> Result<Response> {
    let secret = auth::bearer(&h)?;
    let mut tx = crate::db::write(&app.db).await?;
    let r = sqlx::query(
        "SELECT name,permissions_json,status,project_id,approver,expires_at,last_poll
         FROM pairings WHERE id_hash=? AND poll_hash=?",
    )
    .bind(hash(&id))
    .bind(hash(secret))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::unauthorized)?;
    if r.get::<i64, _>("expires_at") <= now() {
        return Err(Error::gone("pairing_expired"));
    }
    let status: String = r.get("status");
    if status == "consumed" {
        return Err(Error::gone("pairing_consumed"));
    }
    if now() - r.get::<i64, _>("last_poll") < RETRY_AFTER {
        return Err(Error::new(StatusCode::TOO_MANY_REQUESTS, "slow_down"));
    }
    sqlx::query("UPDATE pairings SET last_poll=? WHERE id_hash=?")
        .bind(now())
        .bind(hash(&id))
        .execute(&mut *tx)
        .await?;
    match status.as_str() {
        "pending" => {
            tx.commit().await?;
            Ok((
                StatusCode::ACCEPTED,
                [("retry-after", RETRY_AFTER.to_string())],
                Json(json!({"status":"pending","retry_after":RETRY_AFTER})),
            )
                .into_response())
        }
        "approved" => {
            let pid: i64 = r.get("project_id");
            let approver: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM access WHERE id=? AND revoked_at IS NULL)",
            )
            .bind(r.get::<String, _>("approver"))
            .fetch_one(&mut *tx)
            .await?;
            if !approver {
                return Err(Error::conflict("pairing_approver_revoked"));
            }
            let p = auth::stored_permissions(r.get("permissions_json"))?;
            auth::ensure_room(&mut tx, pid).await?;
            let grant = Grant::issue(&mut tx, pid, r.get("name"), &p).await?;
            sqlx::query("UPDATE pairings SET status='consumed' WHERE id_hash=?")
                .bind(hash(&id))
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(Json(Approved {
                status: "approved",
                grant,
            })
            .into_response())
        }
        _ => Err(Error::corrupt()),
    }
}
