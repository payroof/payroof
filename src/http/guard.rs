//! The middleware every request passes through: rate limits, body limit, timeout, request id
//! and security headers, and uniform JSON errors.
use super::{auth, error};
use crate::App;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Time a request may take before it is abandoned.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Seconds in a rate-limit window for per-minute limits.
const MINUTE: i64 = 60;
/// The unauthenticated endpoints, limited per client address.
const PUBLIC_ROUTES: [&str; 4] = ["/v1/projects", "/v1/pairings", "/v1/altcha", "/v1/recovery"];
/// Label of `PUT /v1/recovery/{id}` in rate-limit buckets.
const RECOVERY_COMPLETION: &str = "/v1/recovery/{id}";

/// Whether `path` is `/v1/recovery/{id}`.
fn is_recovery_completion(path: &str) -> bool {
    path.strip_prefix("/v1/recovery/")
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// Whether the request addresses an unauthenticated endpoint.
fn is_public(path: &str) -> bool {
    PUBLIC_ROUTES.contains(&path) || is_recovery_completion(path)
}

/// The (bucket, per-minute limit) a request counts against. Buckets come from a fixed set of
/// labels: counting request-controlled text (a path segment, an arbitrary HTTP method) would let
/// one client mint unlimited buckets, escape its own limit and fill the counter table.
fn rate_bucket(
    l: &crate::config::Limits,
    method: &Method,
    path: &str,
    public: bool,
) -> (String, i64) {
    let max = match path {
        "/v1/projects" => l.project_per_minute,
        "/v1/altcha" => l.challenge_per_minute,
        "/v1/pairings" => l.pairing_per_minute,
        _ if public => l.recovery_per_minute,
        _ if *method == Method::GET && path.ends_with("/paths") => l.paths_per_minute,
        _ if *method == Method::GET => l.reads_per_minute,
        _ if *method == Method::PUT => l.allocations_per_minute,
        _ => l.mutations_per_minute,
    };
    let scope = if is_recovery_completion(path) {
        RECOVERY_COMPLETION
    } else if public {
        path
    } else if path.ends_with("/paths") {
        "paths"
    } else {
        "authenticated"
    };
    let verb = match *method {
        Method::GET => "GET",
        Method::PUT => "PUT",
        Method::POST => "POST",
        Method::DELETE => "DELETE",
        _ => "OTHER",
    };
    (format!("{verb}:{scope}"), max)
}

/// The rate-limit identity of a request's live access credential, if it carries one.
async fn credential(app: &App, h: &axum::http::HeaderMap) -> error::Result<Option<String>> {
    let Some(token) = auth::bearer(h)
        .ok()
        .filter(|t| t.starts_with("prf_") && t.len() == 47)
    else {
        return Ok(None);
    };
    let id: Option<String> =
        sqlx::query_scalar("SELECT id FROM access WHERE secret_hash=? AND revoked_at IS NULL")
            .bind(crate::security::secret::hash(token))
            .fetch_optional(&app.db)
            .await?;
    Ok(id.map(|id| format!("access:{id}")))
}

pub(super) async fn guard(State(app): State<App>, req: Request, next: Next) -> Response {
    let request_id =
        crate::security::secret::id("req_").unwrap_or_else(|_| "req_unavailable".into());
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let mut response = async {
        let peer = req
            .extensions()
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .map(|p| {
                crate::security::trusted_proxy::client_ip(
                    p.0.ip(),
                    req.headers(),
                    &app.config.trusted_proxies,
                )
                .to_string()
            })
            .unwrap_or_else(|| "test".into());
        let public = is_public(&path);
        // A live credential is limited on its own; anything else (no token, an unknown or
        // revoked one, a pairing poll secret) by client IP. Counting unverified header
        // values would let one client mint unlimited identities and fill the counter table.
        let identity = match public {
            true => peer.clone(),
            false => credential(&app, req.headers())
                .await?
                .unwrap_or_else(|| peer.clone()),
        };
        let l = &app.config.limits;
        if path != "/healthz" && path != "/readyz" {
            let (bucket, max) = rate_bucket(l, &method, &path, public);
            crate::security::limits::allow(&app, &identity, &bucket, MINUTE, max).await?;
        }
        if method == Method::POST && matches!(path.as_str(), "/v1/projects" | "/v1/pairings") {
            crate::security::limits::allow(&app, &peer, &path, 86400, l.public_per_day).await?;
        }
        let max_body = if path == "/v1/projects" {
            l.project_body
        } else if path == "/v1/pairings" {
            l.pairing_body
        } else {
            l.general_body
        };
        let (parts, body) = req.into_parts();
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
