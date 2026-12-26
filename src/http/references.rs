//! `PUT` of a reference: the one way an address is handed out, idempotent while its record exists.
use super::{
    auth,
    error::{Error, Result},
};
use crate::{
    App,
    config::Config,
    crypto::{bip32::DeriveError, hex},
    domain::{access::Permission, identifiers},
    records::{self, EXPIRED, Keys, PERMANENT, Project, UNPAID},
    security::limits::Bucket,
    time::{now, rfc},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

/// Share of a limit, in percent, from which the operator is warned.
const WARN_PERCENT: i64 = 80;
/// Indexes below this are BIP-32 non-hardened.
const INDEX_END: i64 = 1 << 31;

/// How many unpaid addresses a project may have.
pub(super) fn quota(config: &Config, public_id: &str, permanent: i64) -> i64 {
    config
        .projects
        .get(public_id)
        .and_then(|p| p.unpaid_quota)
        .unwrap_or_else(|| {
            config
                .addresses
                .project_unpaid
                .saturating_add(config.addresses.per_permanent.saturating_mul(permanent))
        })
}

/// Refuses a new address the disk, the project's quota or the server's limit has no room for.
async fn admit(app: &App, db: &mut SqliteConnection, project: i64) -> Result<()> {
    if app.disk.low() {
        return Err(Error(StatusCode::INSUFFICIENT_STORAGE, "storage_low"));
    }
    let row = sqlx::query("SELECT public_id,unpaid,permanent FROM projects WHERE id=?")
        .bind(project)
        .fetch_one(&mut *db)
        .await?;
    let public_id: String = row.get("public_id");
    let (unpaid, permanent): (i64, i64) = (row.get("unpaid"), row.get("permanent"));
    let limits = &app.config.addresses;
    let quota = quota(&app.config, &public_id, permanent);
    let server: i64 = sqlx::query_scalar("SELECT unpaid FROM server_counters")
        .fetch_one(db)
        .await?;
    // Counted with the address being asked for.
    let near = |used: i64, limit: i64| (used + 1) * 100 >= limit * WARN_PERCENT;
    if near(unpaid, quota) && app.warnings.due(&public_id, now()) {
        tracing::warn!(project = %public_id, unpaid, quota, "project is near its quota of unpaid addresses");
    }
    if near(server, limits.server_unpaid) && app.warnings.due("server", now()) {
        tracing::warn!(
            unpaid = server,
            limit = limits.server_unpaid,
            "server is near its limit of unpaid addresses"
        );
    }
    if unpaid >= quota {
        return Err(Error::conflict("address_quota_exceeded"));
    }
    let proven = permanent >= limits.reserved_after_permanent
        || app
            .config
            .projects
            .get(&public_id)
            .is_some_and(|p| p.trusted);
    let share = if proven {
        100
    } else {
        100 - limits.reserved_percent
    };
    if server >= limits.server_unpaid * share / 100 {
        return Err(Error::unavailable("address_capacity"));
    }
    let per_minute = app.config.limits.server_allocations_per_minute;
    if !app
        .limiter
        .project(now(), 0, Bucket::NewAddresses, per_minute)
    {
        return Err(Error::rate_limited());
    }
    Ok(())
}

/// Takes the next index of the project, skipping the invalid BIP-32 children.
async fn allocate_index(db: &mut SqliteConnection, project: &Project) -> Result<u32> {
    let mut next: i64 = sqlx::query_scalar("SELECT next_address_index FROM projects WHERE id=?")
        .bind(project.id)
        .fetch_one(&mut *db)
        .await?;
    let index = loop {
        if next >= INDEX_END {
            return Err(Error::conflict("derivation_exhausted"));
        }
        let index = u32::try_from(next).map_err(|_| Error::corrupt())?;
        if let Keys::Bip32(key) = &project.keys {
            match crate::crypto::bip32::derive_evm_address(key, index) {
                Ok(_) => {}
                Err(DeriveError::InvalidChild) => {
                    next += 1;
                    continue;
                }
                Err(_) => return Err(Error::corrupt()),
            }
        }
        break index;
    };
    sqlx::query("UPDATE projects SET next_address_index=? WHERE id=?")
        .bind(i64::from(index) + 1)
        .bind(project.id)
        .execute(db)
        .await?;
    Ok(index)
}

/// A repeated `PUT` watches an unpaid address longer, and takes an expired one back even above
/// the quota: it was counted before.
async fn extend(
    app: &App,
    db: &mut SqliteConnection,
    record: i64,
    project: i64,
    state: i64,
    until: i64,
) -> Result<i64> {
    let until = until.max(now() + app.config.addresses.watch_seconds());
    sqlx::query("UPDATE addresses SET watch_until=?,state=? WHERE id=?")
        .bind(until)
        .bind(UNPAID)
        .bind(record)
        .execute(&mut *db)
        .await?;
    if state == EXPIRED {
        sqlx::query("UPDATE projects SET unpaid=unpaid+1 WHERE id=?")
            .bind(project)
            .execute(&mut *db)
            .await?;
        sqlx::query("UPDATE server_counters SET expired=expired-1")
            .execute(db)
            .await?;
    }
    Ok(until)
}

/// `PUT /v1/projects/{project}/references/{reference}`.
pub async fn allocate(
    State(app): State<App>,
    Path((p, reference)): Path<(String, String)>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<Value>)> {
    if !body.is_empty() {
        return Err(Error::bad("unexpected_body"));
    }
    if !identifiers::reference(&reference) {
        return Err(Error::bad("invalid_reference"));
    }
    let a = auth::auth(&app, &h, Some(&p), Some(Permission::References)).await?;
    let mut tx = crate::db::write(&app.db).await?;
    let mut project = Project::load(&mut tx, a.project_id).await?;
    let create2 = matches!(project.keys, Keys::Create2 { .. });
    let offered = records::offered(&mut tx, &app.config, create2).await?;
    if offered.is_empty() {
        return Err(Error::unavailable("chains_not_ready"));
    }
    let existing = sqlx::query(
        "SELECT id,address_index,state,watch_until FROM addresses WHERE project_id=? AND reference=?",
    )
    .bind(project.id)
    .bind(&reference)
    .fetch_optional(&mut *tx)
    .await?;
    let is_new = existing.is_none();
    let (record, index, watch_until) = match existing {
        Some(row) => {
            let record: i64 = row.get("id");
            let state: i64 = row.get("state");
            let until = match state {
                PERMANENT => None,
                _ => Some(
                    extend(
                        &app,
                        &mut tx,
                        record,
                        project.id,
                        state,
                        row.get("watch_until"),
                    )
                    .await?,
                ),
            };
            let index =
                u32::try_from(row.get::<i64, _>("address_index")).map_err(|_| Error::corrupt())?;
            (record, index, until)
        }
        None => {
            admit(&app, &mut tx, project.id).await?;
            let index = allocate_index(&mut tx, &project).await?;
            let until = now() + app.config.addresses.watch_seconds();
            let record = sqlx::query(
                "INSERT INTO addresses(project_id,address_index,reference,watch_until) VALUES(?,?,?,?)",
            )
            .bind(project.id)
            .bind(i64::from(index))
            .bind(&reference)
            .bind(until)
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
            sqlx::query("UPDATE projects SET unpaid=unpaid+1 WHERE id=?")
                .bind(project.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE server_counters SET unpaid=unpaid+1")
                .execute(&mut *tx)
                .await?;
            (record, index, Some(until))
        }
    };
    // One derivation serves every chain of a bip32 project.
    let shared = match project.keys {
        Keys::Bip32(_) => project.address(0, index)?,
        Keys::Create2 { .. } => None,
    };
    let mut destinations = Vec::with_capacity(offered.len());
    for chain in offered {
        if let Some(term) = records::current_term(&app.config, &project, chain.id, chain.factory) {
            project
                .ensure_term(&mut tx, term, is_new.then_some(i64::from(index)))
                .await?;
        }
        let address = match shared {
            Some(address) => address,
            None => project
                .address(chain.id, index)?
                .ok_or_else(Error::corrupt)?,
        };
        records::watch(&mut tx, &address, record).await?;
        destinations.push(json!({"chain":chain.chain.id,"address":hex::encode(&address)}));
    }
    tx.commit().await?;
    let status = if is_new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(json!({
            "project": p, "reference": reference, "index": index,
            "watch_until": watch_until.map(rfc), "destinations": destinations
        })),
    ))
}
