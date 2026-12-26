//! Projects: creation from public keys and a recovery key, and the project view.
use super::{
    CheckedJson,
    auth::{self, IssuedAccess},
    error::{Error, Result},
};
use crate::{
    App,
    config::Registration,
    crypto::{bip32::Xpub, hex},
    domain::{
        access::{ALL, Permission},
        identifiers,
    },
    records::{Keys, Project, Term},
    security::secret::{hash, id},
    time::{now, rfc},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

/// The raw Ed25519 recovery public key a client sent as base64url.
pub(super) fn recovery_key(text: &str) -> Result<[u8; 32]> {
    URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| {
            Error::bad("invalid_recovery_key")
                .because("recovery_public_key: expected 32 bytes as base64url without padding")
        })
}
/// How the addresses of a new project are made, as sent by clients.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum AddressSource {
    /// Children of a public BIP-32 key.
    Bip32 { xpub: String },
    /// Deposit contracts at addresses that follow from public terms.
    Create2 { namespace: String, merchant: String },
}
/// Body of project creation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    name: String,
    recovery_public_key: String,
    address_source: AddressSource,
    invite: Option<String>,
    altcha: altcha::Payload,
}

/// A project as other objects name it.
#[derive(Serialize)]
pub struct ProjectName {
    id: String,
    name: String,
}
/// A new credential and the project it belongs to: the answer of every flow that ends with one.
#[derive(Serialize)]
pub struct Grant {
    project: ProjectName,
    access: IssuedAccess,
}
impl Grant {
    pub(super) async fn issue(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        project: i64,
        name: &str,
        permissions: &[Permission],
    ) -> Result<Self> {
        let access = auth::issue(tx, project, name, permissions).await?;
        let (id, name) = sqlx::query_as("SELECT public_id,name FROM projects WHERE id=?")
            .bind(project)
            .fetch_one(&mut **tx)
            .await?;
        Ok(Self {
            project: ProjectName { id, name },
            access,
        })
    }
}

fn keys(source: &AddressSource) -> Result<Keys> {
    let invalid = |field: &str, reason: &dyn std::fmt::Display| {
        Error::bad("invalid_address_source")
            .because(format_args!("address_source.{field}: {reason}"))
    };
    Ok(match source {
        AddressSource::Bip32 { xpub } => {
            Keys::Bip32(Xpub::parse(xpub).map_err(|e| invalid("xpub", &e))?)
        }
        AddressSource::Create2 {
            namespace,
            merchant,
        } => Keys::Create2 {
            namespace: hex::fixed(namespace)
                .ok_or_else(|| invalid("namespace", &"expected 0x and 64 hex digits"))?,
            merchant: hex::address(merchant)
                .filter(|m| *m != [0; 20])
                .ok_or_else(|| invalid("merchant", &"expected a nonzero EVM address"))?,
        },
    })
}

/// The hash of the one-time code this server accepts for the request, if it needs one.
fn invitation(app: &App, invite: Option<&str>) -> Result<Option<Vec<u8>>> {
    let denied = |code| Err(Error::forbidden(code));
    match (app.config.registration, invite) {
        (Registration::Closed, _) => denied("registration_closed"),
        (Registration::Open, None) => Ok(None),
        (Registration::Open, Some(_)) => denied("invalid_invite"),
        (Registration::Invite, None) => denied("invite_required"),
        (Registration::Invite, Some(code)) => {
            let hash = hash(code);
            if !app.config.invite_hashes.contains(&::hex::encode(&hash)) {
                return denied("invalid_invite");
            }
            Ok(Some(hash))
        }
    }
}

/// Whether `sql`, a `SELECT EXISTS`, finds `value`.
async fn taken(db: &mut SqliteConnection, sql: &'static str, value: &[u8]) -> Result<bool> {
    Ok(sqlx::query_scalar(sql).bind(value).fetch_one(db).await?)
}

async fn insert_keys(db: &mut SqliteConnection, project: i64, keys: &Keys) -> Result<()> {
    let (exists, unique) = match keys {
        Keys::Bip32(xpub) => (
            "SELECT EXISTS(SELECT 1 FROM bip32_projects WHERE material=?)",
            &xpub.material()[..],
        ),
        Keys::Create2 { namespace, .. } => (
            "SELECT EXISTS(SELECT 1 FROM create2_projects WHERE namespace=?)",
            &namespace[..],
        ),
    };
    if taken(db, exists, unique).await? {
        return Err(Error::conflict("address_source_in_use"));
    }
    match keys {
        Keys::Bip32(xpub) => {
            sqlx::query("INSERT INTO bip32_projects(project_id,xpub,material) VALUES(?,?,?)")
                .bind(project)
                .bind(xpub.as_str())
                .bind(unique)
        }
        Keys::Create2 { merchant, .. } => {
            sqlx::query("INSERT INTO create2_projects(project_id,namespace,merchant) VALUES(?,?,?)")
                .bind(project)
                .bind(unique)
                .bind(&merchant[..])
        }
    }
    .execute(db)
    .await?;
    Ok(())
}

/// `POST /v1/projects`: registers a project and issues its first credential.
pub async fn create(
    State(app): State<App>,
    CheckedJson(b): CheckedJson<Create>,
) -> Result<(StatusCode, Json<Grant>)> {
    if !identifiers::project(&b.name) {
        return Err(Error::bad("invalid_name").because(
            "name: expected 1 to 63 lowercase letters, digits or hyphens, alphanumeric at both ends",
        ));
    }
    let key = recovery_key(&b.recovery_public_key)?;
    if ed25519_dalek::VerifyingKey::from_bytes(&key).map_or(true, |k| k.is_weak()) {
        return Err(Error::bad("invalid_recovery_key")
            .because("recovery_public_key: not a usable Ed25519 key"));
    }
    let keys = keys(&b.address_source)?;
    let invite = invitation(&app, b.invite.as_deref())?;
    super::altcha::consume(&app, &b.altcha, "project").await?;
    if app.disk.low() {
        return Err(Error::storage("storage_low"));
    }
    let public_id = id("prj_")?;
    let mut tx = crate::db::write(&app.db).await?;
    let exists = taken(
        &mut tx,
        "SELECT EXISTS(SELECT 1 FROM projects WHERE recovery_public_key=?)",
        &key,
    )
    .await?;
    if exists {
        return Err(Error::conflict("project_exists"));
    }
    let project = sqlx::query(
        "INSERT INTO projects(public_id,name,recovery_public_key,address_source,created_at) VALUES(?,?,?,?,?)",
    )
    .bind(&public_id)
    .bind(&b.name)
    .bind(&key[..])
    .bind(keys.kind())
    .bind(now())
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    insert_keys(&mut tx, project, &keys).await?;
    if let Some(invite) = invite {
        let spent = sqlx::query(
            "INSERT INTO used_invites(code_hash,project_id,used_at) VALUES(?,?,?) ON CONFLICT DO NOTHING",
        )
        .bind(&invite[..])
        .bind(project)
        .bind(now())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if spent == 0 {
            return Err(Error::conflict("invite_used"));
        }
    }
    let grant = Grant::issue(&mut tx, project, "First wallet", &ALL).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(grant)))
}

/// The terms of the configured chains, in configured order and then by `from_index`.
async fn terms(app: &App, db: &mut SqliteConnection, project: &Project) -> Result<Vec<Value>> {
    let chains: Vec<(i64, String)> = sqlx::query_as("SELECT id,chain FROM chain_state")
        .fetch_all(db)
        .await?;
    Ok(app
        .config
        .chains
        .iter()
        .filter_map(|c| chains.iter().find(|(_, chain)| *chain == c.id))
        .flat_map(|(id, chain)| {
            project
                .terms
                .iter()
                .filter(move |t| t.chain_id == *id)
                .map(move |t: &Term| {
                    json!({
                        "chain": chain, "from_index": t.from_index,
                        "factory": hex::encode(&t.factory),
                        "init_code_hash": hex::encode(&t.init_code_hash),
                        "fee_recipient": t.fee_recipient.map(|r| hex::encode(&r)),
                        "fee_bps": t.fee_bps
                    })
                })
        })
        .collect())
}

/// `GET /v1/project`: how addresses are made, the configured chains and the quota.
pub async fn view(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, None).await?;
    let mut tx = app.db.begin().await?;
    let row = sqlx::query(
        "SELECT next_address_index,unpaid,permanent,created_at FROM projects WHERE id=?",
    )
    .bind(a.project_id)
    .fetch_one(&mut *tx)
    .await?;
    let project = Project::load(&mut tx, a.project_id).await?;
    let permanent: i64 = row.get("permanent");
    let chains: Vec<Value> = app
        .config
        .chains
        .iter()
        .map(|c| {
            let assets: Vec<Value> = c
                .assets
                .iter()
                .map(|a| {
                    json!({"id": a.id, "symbol": a.symbol, "decimals": a.decimals,
                           "retain_minimum": a.retain_minimum.to_string()})
                })
                .collect();
            json!({"id": c.id, "name": c.name, "confirmations": c.confirmations, "assets": assets})
        })
        .collect();
    let mut source = match &project.keys {
        Keys::Bip32(xpub) => json!({"fingerprint": xpub.fingerprint()}),
        Keys::Create2 {
            namespace,
            merchant,
        } => json!({"namespace": hex::encode(namespace), "merchant": hex::encode(merchant),
                    "terms": terms(&app, &mut tx, &project).await?}),
    };
    source["type"] = json!(project.keys.kind());
    Ok(Json(json!({
        "id": project.public_id, "name": project.name,
        "address_source": source,
        "next_address_index": row.get::<i64,_>("next_address_index"),
        "chains": chains,
        "quota": {
            "unpaid": row.get::<i64,_>("unpaid"),
            "unpaid_limit": super::references::quota(&app.config, &project.public_id, permanent),
            "permanent": permanent
        },
        "created_at": rfc(row.get("created_at"))
    })))
}
