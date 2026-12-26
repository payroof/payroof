//! ALTCHA proof of work that guards the unauthenticated endpoints.
use super::error::{Error, Result};
use crate::{App, security::secret::hash, time::now};
use altcha::{CreateChallengeOptions, Payload, VerifySolutionOptions};
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
/// PBKDF2-SHA-256 iterations per attempt. A server verifies with one derivation.
const COST: u32 = 5000;
/// The secret counter a client must reach, trying each one from zero: 1,500 to 2,100
/// attempts, about 1.1 to 1.5 s on a current Mac (in a browser or a native solver) and
/// longer on slower devices. A proof is never found early by luck, so each one costs at
/// least that much work.
const COUNTER: std::ops::RangeInclusive<u32> = 1500..=2100;
/// Bytes of the derived key the client must match: a wrong counter matches by
/// chance once in 2^32 attempts.
const PREFIX_BYTES: usize = 4;
fn create(secret: &str, purpose: &str) -> anyhow::Result<altcha::Challenge> {
    let mut random = [0u8; 4];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    let span = COUNTER.end() - COUNTER.start() + 1;
    Ok(altcha::create_challenge(CreateChallengeOptions {
        algorithm: "PBKDF2/SHA-256".into(),
        cost: COST,
        counter: Some(COUNTER.start() + u32::from_le_bytes(random) % span),
        key_prefix_length: Some(PREFIX_BYTES),
        hmac_signature_secret: Some(secret.into()),
        expires_at: Some(now() + 120),
        data: Some(BTreeMap::from([("purpose".into(), json!(purpose))])),
        ..Default::default()
    })?)
}
/// Verifies a proof of work for `purpose` and records it so it cannot be replayed.
pub async fn consume(app: &App, payload: &Payload, purpose: &str) -> Result<()> {
    let p = &payload.challenge.parameters;
    // Bound expensive verification before evaluating attacker supplied KDF inputs.
    if p.algorithm != "PBKDF2/SHA-256"
        || p.cost != COST
        || p.key_length != 32
        || p.key_prefix.len() != PREFIX_BYTES * 2
        || p.memory_cost.is_some()
        || p.parallelism.is_some()
        || p.expires_at.is_none_or(|e| e <= now() || e > now() + 150)
        || p.data
            .as_ref()
            .and_then(|d| d.get("purpose"))
            .and_then(|v| v.as_str())
            != Some(purpose)
    {
        return Err(Error::bad("invalid_altcha"));
    }
    let verified = altcha::verify_solution(VerifySolutionOptions::new(
        &payload.challenge,
        &payload.solution,
        &*app.altcha_key,
    ))
    .map_err(|_| Error::bad("invalid_altcha"))?;
    if !verified.verified {
        return Err(Error::bad("invalid_altcha"));
    }
    let signature = payload
        .challenge
        .signature
        .as_deref()
        .ok_or_else(|| Error::bad("invalid_altcha"))?;
    let n = sqlx::query(
        "INSERT INTO altcha_replay(fingerprint,purpose,expires_at)
         VALUES(?,?,?) ON CONFLICT DO NOTHING",
    )
    .bind(hash(signature))
    .bind(purpose)
    .bind(p.expires_at.unwrap_or(0))
    .execute(&app.db)
    .await?
    .rows_affected();
    if n != 1 {
        return Err(Error::conflict("altcha_replayed"));
    }
    Ok(())
}

/// Query of the challenge endpoint.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Purpose {
    purpose: String,
}
/// What a proof of work may be spent on.
const PURPOSES: [&str; 3] = ["project", "pairing", "recovery"];
/// `GET /v1/altcha?purpose=...`: a fresh challenge bound to one purpose.
pub async fn challenge(
    State(app): State<App>,
    Query(q): Query<Purpose>,
) -> Result<Json<::altcha::Challenge>> {
    if !PURPOSES.contains(&q.purpose.as_str()) {
        return Err(Error::bad("invalid_purpose").because(format_args!(
            "purpose: expected one of {}",
            PURPOSES.join(", ")
        )));
    }
    Ok(Json(create(&app.altcha_key, &q.purpose)?))
}
