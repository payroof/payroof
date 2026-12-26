//! Projects: creation from public keys and a recovery key, and the project view.
use super::{
    CheckedJson, auth,
    error::{Error, Result},
};
use crate::{
    App,
    config::Registration,
    crypto::hex,
    domain::{access::ALL, identifiers, watch_root::WatchRoot},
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
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

/// An Ed25519 recovery public key as sent by clients.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryKey {
    algorithm: String,
    public_key: String,
}
impl RecoveryKey {
    /// The raw Ed25519 public key.
    pub(super) fn bytes(&self) -> Result<[u8; 32]> {
        if self.algorithm != "ed25519" {
            return Err(Error::bad("invalid_recovery_key"));
        }
        URL_SAFE_NO_PAD
            .decode(&self.public_key)
            .ok()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| Error::bad("invalid_recovery_key"))
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Bip32,
    Create2,
}
/// The public terms of a `create2` project as sent by clients.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create2 {
    namespace: String,
    merchant: String,
}
/// Body of project creation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    project: String,
    recovery_key: RecoveryKey,
    mode: Mode,
    watch_root: Option<WatchRoot>,
    create2: Option<Create2>,
    invite: Option<String>,
    altcha: altcha::Payload,
}

/// What the addresses of a new project follow from.
enum Source {
    Bip32(WatchRoot),
    Create2 {
        namespace: [u8; 32],
        merchant: [u8; 20],
    },
}

fn source(mode: Mode, watch_root: Option<WatchRoot>, create2: Option<Create2>) -> Result<Source> {
    match (mode, watch_root, create2) {
        (Mode::Bip32, Some(root), None) => {
            if root.family != "eip155" {
                return Err(Error::bad("unsupported_family"));
            }
            root.validate()
                .map_err(|_| Error::bad("invalid_watch_root"))?;
            Ok(Source::Bip32(root))
        }
        (Mode::Create2, None, Some(terms)) => {
            let namespace = hex::fixed(&terms.namespace);
            let merchant = hex::address(&terms.merchant).filter(|m| *m != [0; 20]);
            let (Some(namespace), Some(merchant)) = (namespace, merchant) else {
                return Err(Error::bad("invalid_create2"));
            };
            Ok(Source::Create2 {
                namespace,
                merchant,
            })
        }
        _ => Err(Error::bad("invalid_json")),
    }
}

/// The hash of the one-time code this server accepts for the request, if it needs one.
fn invitation(app: &App, invite: Option<&str>) -> Result<Option<Vec<u8>>> {
    let denied = |code| Err(Error(StatusCode::FORBIDDEN, code));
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

async fn insert_source(db: &mut SqliteConnection, project: i64, source: &Source) -> Result<()> {
    match source {
        Source::Bip32(root) => {
            let identity = root.identity()?;
            let used: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM watch_roots WHERE root_identity=?)",
            )
            .bind(&identity)
            .fetch_one(&mut *db)
            .await?;
            if used {
                return Err(Error::conflict("watch_root_in_use"));
            }
            sqlx::query(
                "INSERT INTO watch_roots(project_id,root_json,fingerprint,root_identity) VALUES(?,?,?,?)",
            )
            .bind(project)
            .bind(serde_json::to_string(root)?)
            .bind(root.fingerprint()?)
            .bind(identity)
            .execute(db)
            .await?;
        }
        Source::Create2 {
            namespace,
            merchant,
        } => {
            let used = taken(
                db,
                "SELECT EXISTS(SELECT 1 FROM create2_projects WHERE namespace=?)",
                namespace,
            )
            .await?;
            if used {
                return Err(Error::conflict("namespace_in_use"));
            }
            sqlx::query(
                "INSERT INTO create2_projects(project_id,namespace,merchant) VALUES(?,?,?)",
            )
            .bind(project)
            .bind(&namespace[..])
            .bind(&merchant[..])
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// `POST /v1/projects`: registers a project and issues its first credential.
pub async fn create(
    State(app): State<App>,
    CheckedJson(b): CheckedJson<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    if !identifiers::project(&b.project) {
        return Err(Error::bad("invalid_project"));
    }
    let key = b.recovery_key.bytes()?;
    let owner = ed25519_dalek::VerifyingKey::from_bytes(&key)
        .map_err(|_| Error::bad("invalid_recovery_key"))?;
    if owner.is_weak() {
        return Err(Error::bad("invalid_recovery_key"));
    }
    let mode = match b.mode {
        Mode::Bip32 => "bip32",
        Mode::Create2 => "create2",
    };
    let source = source(b.mode, b.watch_root, b.create2)?;
    let invite = invitation(&app, b.invite.as_deref())?;
    super::altcha::consume(&app, &b.altcha, "project").await?;
    if app.disk.low() {
        return Err(Error(StatusCode::INSUFFICIENT_STORAGE, "storage_low"));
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
        "INSERT INTO projects(public_id,project,recovery_public_key,mode,created_at) VALUES(?,?,?,?,?)",
    )
    .bind(&public_id)
    .bind(&b.project)
    .bind(&key[..])
    .bind(mode)
    .bind(now())
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    insert_source(&mut tx, project, &source).await?;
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
    let (_, token) = auth::issue(&mut tx, project, "First wallet", &ALL).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":public_id,"project":b.project,"token":token,"permissions":ALL})),
    ))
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
                        "merchant": hex::encode(&t.merchant),
                        "fee_recipient": t.fee_recipient.map(|r| hex::encode(&r)),
                        "fee_bps": t.fee_bps
                    })
                })
        })
        .collect())
}

/// `GET /v1/projects/{project}`: how addresses are made, the configured chains and the quota.
pub async fn view(
    State(app): State<App>,
    axum::extract::Path(p): axum::extract::Path<String>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(&p), None).await?;
    let mut tx = app.db.begin().await?;
    let row = sqlx::query(
        "SELECT p.public_id,p.next_address_index,p.unpaid,p.permanent,p.created_at,w.root_json,w.fingerprint
         FROM projects p LEFT JOIN watch_roots w ON w.project_id=p.id WHERE p.id=?",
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
    let mut view = json!({
        "id": project.public_id, "project": p,
        "next_address_index": row.get::<i64,_>("next_address_index"),
        "chains": chains,
        "quota": {
            "unpaid": row.get::<i64,_>("unpaid"),
            "limit": super::references::quota(&app.config, &project.public_id, permanent),
            "permanent": permanent
        },
        "created_at": rfc(row.get("created_at"))
    });
    match &project.keys {
        Keys::Bip32(_) => {
            let root: WatchRoot = serde_json::from_str(row.get("root_json"))?;
            view["mode"] = json!("bip32");
            view["watch_root"] = json!({"family":root.family,"path":root.path,
                                        "fingerprint":row.get::<String,_>("fingerprint")});
        }
        Keys::Create2 {
            namespace,
            merchant,
        } => {
            view["mode"] = json!("create2");
            view["create2"] = json!({"namespace":hex::encode(namespace),
                                     "merchant":hex::encode(merchant),
                                     "terms":terms(&app, &mut tx, &project).await?});
        }
    }
    Ok(Json(view))
}
