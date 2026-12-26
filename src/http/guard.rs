//! The middleware every request passes through: rate limits, body limit, timeout, request id
//! and security headers, and uniform JSON errors.
use super::{auth, error};
use crate::{App, security::limits::Bucket, time::now};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, Method, StatusCode, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Time a request may take before it is abandoned.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Whether the request addresses an unauthenticated endpoint.
fn is_public(segments: &[&str]) -> bool {
    matches!(
        segments,
        ["v1", "projects" | "pairings" | "altcha" | "recovery"] | ["v1", "recovery", _]
    )
}

/// The bucket and per-window limit a request counts against. Request-controlled text (a path
/// segment, an arbitrary HTTP method) never selects a bucket of its own.
fn rate_bucket(l: &crate::config::Limits, method: &Method, segments: &[&str]) -> (Bucket, i64) {
    match segments {
        ["v1", "projects"] => (Bucket::CreateProject, l.project_per_minute),
        ["v1", "altcha"] => (Bucket::Challenge, l.challenge_per_minute),
        ["v1", "pairings"] => (Bucket::CreatePairing, l.pairing_per_minute),
        ["v1", "recovery"] | ["v1", "recovery", _] => (Bucket::Recovery, l.recovery_per_minute),
        ["v1", "projects", _, "addresses"] if method == Method::GET => {
            (Bucket::AddressReads, l.address_reads_per_minute)
        }
        _ if method == Method::GET => (Bucket::Reads, l.reads_per_minute),
        _ if method == Method::PUT => (Bucket::Allocations, l.allocations_per_minute),
        _ => (Bucket::Mutations, l.mutations_per_minute),
    }
}

/// The project of a request's live access credential, if it carries one.
async fn project(app: &App, h: &axum::http::HeaderMap) -> error::Result<Option<i64>> {
    let Some(token) = auth::bearer(h)
        .ok()
        .filter(|t| t.starts_with("prf_") && t.len() == 47)
    else {
        return Ok(None);
    };
    Ok(sqlx::query_scalar(
        "SELECT project_id FROM access WHERE secret_hash=? AND revoked_at IS NULL",
    )
    .bind(crate::security::secret::hash(token))
    .fetch_optional(&app.db)
    .await?)
}

/// Requests of a project count for the project; anything else (no token, an unknown or revoked
/// one, a pairing poll secret) for the client address.
async fn limit(app: &App, req: &Parts, segments: &[&str]) -> error::Result<()> {
    if matches!(segments, ["healthz" | "readyz"]) {
        return Ok(());
    }
    let l = &app.config.limits;
    let client: IpAddr = req.extensions.get::<ConnectInfo<SocketAddr>>().map_or(
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        |peer| {
            crate::security::trusted_proxy::client_ip(
                peer.0.ip(),
                &req.headers,
                &app.config.trusted_proxies,
            )
        },
    );
    let capacity = usize::try_from(l.rate_limit_entries).unwrap_or(usize::MAX);
    let (bucket, max) = rate_bucket(l, &req.method, segments);
    let project = match is_public(segments) {
        true => None,
        false => project(app, &req.headers).await?,
    };
    let now = now();
    let mut allowed = match project {
        Some(project) => app.limiter.project(now, project, bucket, max),
        None => app.limiter.client(now, client, bucket, max, capacity),
    };
    let daily = match bucket {
        Bucket::CreateProject => Some(Bucket::CreateProjectDaily),
        Bucket::CreatePairing => Some(Bucket::CreatePairingDaily),
        _ => None,
    };
    if let Some(daily) = daily.filter(|_| allowed && req.method == Method::POST) {
        allowed = app
            .limiter
            .client(now, client, daily, l.public_per_day, capacity);
    }
    if !allowed {
        return Err(error::Error::rate_limited());
    }
    Ok(())
}

pub(super) async fn guard(State(app): State<App>, req: Request, next: Next) -> Response {
    let request_id =
        crate::security::secret::id("req_").unwrap_or_else(|_| "req_unavailable".into());
    let path = req.uri().path().to_string();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut response = async {
        let (parts, body) = req.into_parts();
        limit(&app, &parts, &segments).await?;
        let l = &app.config.limits;
        let max_body = match segments.as_slice() {
            ["v1", "projects"] => l.project_body,
            ["v1", "pairings"] => l.pairing_body,
            _ => l.general_body,
        };
        let b = to_bytes(body, max_body)
            .await
            .map_err(|_| error::Error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large"))?;
        let req = Request::from_parts(parts, Body::from(b));
        tokio::time::timeout(REQUEST_TIMEOUT, next.run(req))
            .await
            .map_err(|_| error::Error(StatusCode::REQUEST_TIMEOUT, "request_timeout"))
    }
    .await
    .unwrap_or_else(IntoResponse::into_response);
    let status = response.status();
    if status.is_client_error() || status.is_server_error() {
        // Every error body is JSON with a request id; framework rejections get a generic one.
        let b = to_bytes(response.into_body(), 16384)
            .await
            .unwrap_or_default();
        let mut v: serde_json::Value = serde_json::from_slice(&b)
            .unwrap_or_else(|_| json!({"error":"invalid_request","message":"request rejected"}));
        let code = v["error"]
            .as_str()
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .unwrap_or("internal");
        if status.is_server_error() {
            tracing::error!(request_id=%request_id,status=status.as_u16(),code,"request failed");
        } else {
            tracing::warn!(request_id=%request_id,status=status.as_u16(),code,"request rejected");
        }
        v["request_id"] = json!(request_id);
        response = (status, Json(v)).into_response();
    }
    let headers = response.headers_mut();
    if let Ok(id) = HeaderValue::from_str(&request_id) {
        headers.insert("x-request-id", id);
    }
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if status == StatusCode::TOO_MANY_REQUESTS {
        headers.insert("retry-after", HeaderValue::from_static("5"));
    }
    response
}
