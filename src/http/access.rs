//! Access credentials: list, create and revoke.
use super::{
    CheckedJson,
    auth::{self, Access, IssuedAccess},
    error::{Error, Result},
};
use crate::{
    App,
    domain::access::Permission,
    time::{now, rfc},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
/// `GET /v1/access`: the live credentials, oldest first.
pub async fn list(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(Permission::Access)).await?;
    let rows = sqlx::query(
        "SELECT id,name,permissions_json,created_at
         FROM access WHERE project_id=? AND revoked_at IS NULL ORDER BY created_at,id",
    )
    .bind(a.project_id)
    .fetch_all(&app.db)
    .await?;
    let items = rows
        .iter()
        .map(|r| {
            Ok(Access {
                id: r.get("id"),
                name: r.get("name"),
                permissions: auth::stored_permissions(r.get("permissions_json"))?,
                created_at: rfc(r.get("created_at")),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(json!({"items":items})))
}
/// `DELETE /v1/access/{id}`: revokes a credential (idempotent).
pub async fn revoke(
    State(app): State<App>,
    Path(id): Path<String>,
    h: HeaderMap,
) -> Result<StatusCode> {
    let a = auth::auth(&app, &h, Some(Permission::Access)).await?;
    let n = sqlx::query(
        "UPDATE access SET revoked_at=COALESCE(revoked_at,?) WHERE id=? AND project_id=?",
    )
    .bind(now())
    .bind(&id)
    .bind(a.project_id)
    .execute(&app.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(Error::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}
/// Body of access creation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    name: String,
    permissions: Vec<Permission>,
}
/// `POST /v1/access`: issues a credential with a subset of the caller's permissions.
pub async fn create(
    State(app): State<App>,
    h: HeaderMap,
    CheckedJson(b): CheckedJson<Create>,
) -> Result<(StatusCode, Json<IssuedAccess>)> {
    let a = auth::auth(&app, &h, Some(Permission::Access)).await?;
    auth::valid_name(&b.name)?;
    auth::valid_permissions(&b.permissions)?;
    // A credential can never mint more authority than it holds itself.
    if b.permissions.iter().any(|x| !a.permissions.contains(x)) {
        return Err(Error::denied());
    }
    let mut tx = crate::db::write(&app.db).await?;
    auth::ensure_room(&mut tx, a.project_id).await?;
    let issued = auth::issue(&mut tx, a.project_id, &b.name, &b.permissions).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(issued)))
}
