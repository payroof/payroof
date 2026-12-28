//! Webhook subscriptions: create (with its one-time secret), list, delete.
use super::{
    CheckedJson, auth,
    error::{Error, Result},
};
use crate::{
    App,
    delivery::ssrf,
    domain::access::Permission,
    security::secret::{id, seal},
    time::{now, rfc},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
/// Body of webhook creation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    url: String,
    events: Vec<String>,
}
/// A subscription as the API shows it.
#[derive(Serialize)]
pub struct Webhook {
    id: String,
    url: String,
    events: Vec<String>,
    created_at: String,
}
/// A new subscription with its signing secret, which is never shown again.
#[derive(Serialize)]
pub struct CreatedWebhook {
    #[serde(flatten)]
    webhook: Webhook,
    secret: String,
}
const MAX_WEBHOOKS: i64 = 10;
fn validate(events: &[String]) -> Result<()> {
    if events.is_empty()
        || events.len() > 2
        || events.iter().any(|e| e != "seen" && e != "confirmed")
        || events.len() == 2 && events[0] == events[1]
    {
        return Err(Error::bad("invalid_events")
            .because("events: expected `seen`, `confirmed` or both, each once"));
    }
    Ok(())
}
/// Authenticated context binding a webhook secret's ciphertext to its webhook.
pub fn aad(id: &str) -> String {
    format!("payroof:v1:webhook:{id}:secret")
}
/// Whether the URL may be a receiver. With a relay its name is not resolved here: the lookup
/// would show the name's owner which network this server is in. The relay refuses private ones.
async fn reachable(app: &App, url: &str) -> anyhow::Result<()> {
    let development = app.config.development;
    if app.relay.is_some() {
        ssrf::check(url, development)?;
    } else {
        ssrf::client(url, development, app.attempt_timeout).await?;
    }
    Ok(())
}
/// `POST /v1/webhooks`: subscribes a URL; the secret is shown once.
pub async fn create(
    State(app): State<App>,
    h: HeaderMap,
    CheckedJson(b): CheckedJson<Create>,
) -> Result<(StatusCode, Json<CreatedWebhook>)> {
    let a = auth::auth(&app, &h, Some(Permission::Webhooks)).await?;
    validate(&b.events)?;
    reachable(&app, &b.url).await.map_err(|_| {
        // Not the exact reason: it would tell what a private name resolves to.
        Error::bad("invalid_webhook_url").because(
            "url: expected a public HTTPS URL on port 443 without credentials or a fragment",
        )
    })?;
    let mut tx = crate::db::write(&app.db).await?;
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM webhooks WHERE project_id=?")
        .bind(a.project_id)
        .fetch_one(&mut *tx)
        .await?;
    if n >= MAX_WEBHOOKS {
        return Err(Error::conflict("webhook_limit"));
    }
    let secret = id("whsec_")?;
    let id = id("wh_")?;
    let created_at = now();
    sqlx::query(
        "INSERT INTO webhooks
         (id,project_id,url,events_json,secret_ciphertext,created_at)
         VALUES(?,?,?,?,?,?)",
    )
    .bind(&id)
    .bind(a.project_id)
    .bind(&b.url)
    .bind(serde_json::to_string(&b.events)?)
    .bind(seal(&app.master, aad(&id).as_bytes(), secret.as_bytes())?)
    .bind(created_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedWebhook {
            webhook: Webhook {
                id,
                url: b.url,
                events: b.events,
                created_at: rfc(created_at),
            },
            secret,
        }),
    ))
}
/// `GET /v1/webhooks`: subscriptions, never their secrets.
pub async fn list(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let a = auth::auth(&app, &h, Some(Permission::Webhooks)).await?;
    let rows = sqlx::query("SELECT id,url,events_json,created_at FROM webhooks WHERE project_id=?")
        .bind(a.project_id)
        .fetch_all(&app.db)
        .await?;
    let items = rows
        .iter()
        .map(|r| {
            let events: Vec<String> = serde_json::from_str(r.get("events_json"))?;
            validate(&events).map_err(|_| Error::corrupt())?;
            Ok(Webhook {
                id: r.get("id"),
                url: r.get("url"),
                events,
                created_at: rfc(r.get("created_at")),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(json!({"items":items})))
}
/// `DELETE /v1/webhooks/{id}`: removes a subscription and its queued deliveries.
pub async fn delete(
    State(app): State<App>,
    Path(id): Path<String>,
    h: HeaderMap,
) -> Result<StatusCode> {
    let a = auth::auth(&app, &h, Some(Permission::Webhooks)).await?;
    let n = sqlx::query("DELETE FROM webhooks WHERE id=? AND project_id=?")
        .bind(id)
        .bind(a.project_id)
        .execute(&app.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(Error::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}
