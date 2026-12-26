//! Bearer-token authentication, permissions and credential issuing.
use super::error::{Error, Result};
use crate::{App, domain::access::Permission, security::secret::hash};
use axum::http::HeaderMap;
use serde::Serialize;
use sqlx::Row;
/// The bearer token of a request: exactly one well-formed `Authorization` header.
pub fn bearer(h: &HeaderMap) -> Result<&str> {
    if h.get_all("authorization").iter().count() != 1 {
        return Err(Error::unauthorized());
    }
    let s = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(Error::unauthorized)?;
    if s.is_empty() || s.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(Error::unauthorized());
    }
    Ok(s)
}
/// A verified credential.
pub struct Auth {
    pub project_id: i64,
    pub access_id: String,
    pub permissions: Vec<Permission>,
}
/// Parses stored permissions; a malformed or invalid set fails closed as corrupt data.
pub fn stored_permissions(raw: &str) -> Result<Vec<Permission>> {
    let p: Vec<Permission> = serde_json::from_str(raw)?;
    crate::domain::access::validate(&p).map_err(|_| Error::corrupt())?;
    Ok(p)
}
/// Authenticates the request's token, which also selects the project, and checks a permission.
pub async fn auth(app: &App, h: &HeaderMap, permission: Option<Permission>) -> Result<Auth> {
    let t = bearer(h)?;
    if !t.starts_with("prf_") || t.len() != 47 {
        return Err(Error::unauthorized());
    }
    let r = sqlx::query(
        "SELECT id,project_id,permissions_json FROM access WHERE secret_hash=? AND revoked_at IS NULL",
    )
    .bind(hash(t))
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(Error::unauthorized)?;
    let granted = stored_permissions(r.get("permissions_json"))?;
    if permission.is_some_and(|p| !granted.contains(&p)) {
        return Err(Error::denied());
    }
    Ok(Auth {
        project_id: r.get("project_id"),
        access_id: r.get("id"),
        permissions: granted,
    })
}
/// A token's display name, chosen by the wallet or app that holds it.
pub fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 100
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err(Error::bad("invalid_name").because(
            "name: expected 1 to 100 bytes without control characters or surrounding whitespace",
        ));
    }
    Ok(())
}
/// Most live credentials a project may hold; revoke one to make room.
pub const MAX_ACCESS: i64 = 100;
/// Fails with 409 `access_limit` when the project already holds [`MAX_ACCESS`] live credentials.
/// Checked where a credential is delegated (access creation, pairing). Recovery does not call
/// it: whoever proves the recovery key must always get in to revoke the others.
pub async fn ensure_room(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, project: i64) -> Result<()> {
    let live: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM access WHERE project_id=? AND revoked_at IS NULL")
            .bind(project)
            .fetch_one(&mut **tx)
            .await?;
    if live >= MAX_ACCESS {
        return Err(Error::conflict("access_limit"));
    }
    Ok(())
}
/// Checks a permission set of a request.
pub fn valid_permissions(p: &[Permission]) -> Result<()> {
    crate::domain::access::validate(p).map_err(|_| {
        Error::bad("invalid_permissions").because("permissions: expected at least one, each once")
    })
}
/// A credential as the API shows it.
#[derive(Serialize)]
pub struct Access {
    pub id: String,
    pub name: String,
    pub permissions: Vec<Permission>,
    pub created_at: String,
}
/// A new credential with its token, which is never shown again.
#[derive(Serialize)]
pub struct IssuedAccess {
    #[serde(flatten)]
    pub access: Access,
    pub token: String,
}
/// Inserts a new credential.
pub async fn issue(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    project: i64,
    name: &str,
    p: &[Permission],
) -> Result<IssuedAccess> {
    valid_permissions(p)?;
    valid_name(name)?;
    let token = crate::security::secret::id("prf_")?;
    let id = crate::security::secret::id("acc_")?;
    let created_at = crate::time::now();
    sqlx::query(
        "INSERT INTO access(id,project_id,secret_hash,name,permissions_json,created_at)
         VALUES(?,?,?,?,?,?)",
    )
    .bind(&id)
    .bind(project)
    .bind(hash(&token))
    .bind(name)
    .bind(serde_json::to_string(p)?)
    .bind(created_at)
    .execute(&mut **tx)
    .await?;
    Ok(IssuedAccess {
        access: Access {
            id,
            name: name.to_owned(),
            permissions: p.to_vec(),
            created_at: crate::time::rfc(created_at),
        },
        token,
    })
}
