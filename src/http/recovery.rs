//! Recovery with the Ed25519 recovery key: challenge, then signed completion.
use super::{
    CheckedJson, auth,
    error::{Error, Result},
    projects::{Grant, recovery_key},
};
use crate::{
    App,
    domain::access::ALL,
    security::secret::{hash, id, random},
    time::{now, rfc},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
/// How long a challenge can be answered.
const LIFETIME: i64 = 120;
/// Body of recovery start.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    recovery_public_key: String,
    altcha: altcha::Payload,
}
/// Body of recovery completion.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Complete {
    signature: String,
    name: String,
}
/// Begins recovery for the project of a recovery key. A key owns at most one project,
/// so the key alone finds it; the project is returned only once the signature proves the
/// key (`complete`).
pub async fn challenge(
    State(app): State<App>,
    CheckedJson(b): CheckedJson<Challenge>,
) -> Result<Json<Value>> {
    super::altcha::consume(&app, &b.altcha, "recovery").await?;
    let pk = recovery_key(&b.recovery_public_key)?;
    let pid: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE recovery_public_key=?")
        .bind(pk.to_vec())
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(Error::not_found)?;
    let id = id("rcv_")?;
    let challenge = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let expires_at = now() + LIFETIME;
    sqlx::query(
        "INSERT INTO recovery_challenges(id_hash,project_id,challenge,expires_at) VALUES(?,?,?,?)",
    )
    .bind(hash(&id))
    .bind(pid)
    .bind(&challenge)
    .bind(expires_at)
    .execute(&app.db)
    .await?;
    Ok(Json(
        json!({"id":id,"challenge":challenge,"expires_at":rfc(expires_at)}),
    ))
}
/// `PUT /v1/recovery/{id}`: a valid signature over the challenge issues a full-permission credential.
pub async fn complete(
    State(app): State<App>,
    Path(id): Path<String>,
    CheckedJson(b): CheckedJson<Complete>,
) -> Result<Json<Grant>> {
    auth::valid_name(&b.name)?;
    let mut tx = crate::db::write(&app.db).await?;
    let r = sqlx::query(
        "SELECT c.project_id,c.challenge,c.used_at,c.expires_at,p.recovery_public_key
         FROM recovery_challenges c JOIN projects p ON p.id=c.project_id WHERE c.id_hash=?",
    )
    .bind(hash(&id))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::not_found)?;
    if r.get::<Option<i64>, _>("used_at").is_some() {
        return Err(Error::gone("recovery_consumed"));
    }
    if r.get::<i64, _>("expires_at") <= now() {
        return Err(Error::gone("recovery_challenge_expired"));
    }
    let invalid = || Error::new(StatusCode::UNAUTHORIZED, "invalid_signature");
    let bytes = URL_SAFE_NO_PAD
        .decode(&b.signature)
        .map_err(|_| invalid())?;
    let signature = ed25519_dalek::Signature::from_slice(&bytes).map_err(|_| invalid())?;
    let key = r
        .get::<Vec<u8>, _>("recovery_public_key")
        .try_into()
        .ok()
        .and_then(|pk: [u8; 32]| ed25519_dalek::VerifyingKey::from_bytes(&pk).ok())
        .ok_or_else(Error::corrupt)?;
    let challenge: String = r.get("challenge");
    // The wallet signs the origin it reached this server at: the configured origin or an alias.
    let signed = app.config.origins().any(|origin| {
        let message = crate::crypto::recovery::recovery_message(origin, &id, &challenge);
        key.verify_strict(message.as_bytes(), &signature).is_ok()
    });
    if !signed {
        return Err(invalid());
    }
    sqlx::query("UPDATE recovery_challenges SET used_at=? WHERE id_hash=?")
        .bind(now())
        .bind(hash(&id))
        .execute(&mut *tx)
        .await?;
    let grant = Grant::issue(&mut tx, r.get("project_id"), &b.name, &ALL).await?;
    tx.commit().await?;
    Ok(Json(grant))
}
