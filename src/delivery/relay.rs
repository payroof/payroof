//! Sending through a relay, so that receivers see the relay's address and not this server's.
//!
//! Both ends are here: [`Relay`] is the sender, and [`router`] is what `payroof relay` serves on
//! another machine. `relay/worker.js` is the same service as a Cloudflare Worker. The protocol
//! is one request, `POST` with a bearer token and an [`Envelope`], answered 200 with an
//! [`Outcome`]; any other status means that the relay itself failed.
use super::ssrf;
use crate::security::secret;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use url::Url;
use zeroize::Zeroizing;

/// The environment variable with the token that both ends share: 32 random bytes in hex.
pub const TOKEN: &str = "PAYROOF_RELAY_TOKEN";
/// Time a relay gives a receiver to answer.
const RECEIVER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time the sender allows on top of its own attempt timeout for the way through the relay.
const DETOUR: Duration = Duration::from_secs(5);
/// Time the sender of an envelope has to upload it.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest envelope a relay accepts.
const MAX_ENVELOPE: usize = 256 * 1024;
/// Envelopes a relay handles at once.
const CONCURRENCY: usize = 64;

/// A request to make: a `POST` of `body` with exactly these headers.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}
/// The receiver's status, or none if it could not be reached or may not be.
#[derive(Serialize, Deserialize)]
pub struct Outcome {
    pub status: Option<u16>,
}

/// The sending end.
pub struct Relay {
    url: Url,
    token: Zeroizing<String>,
    client: reqwest::Client,
}
impl Relay {
    pub fn new(url: &str, token: &[u8; 32]) -> anyhow::Result<Self> {
        Ok(Self {
            url: Url::parse(url)?,
            token: Zeroizing::new(hex::encode(token)),
            // One client for all: every delivery goes to the same host and reuses connections.
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(3))
                .build()?,
        })
    }
    /// The relay of the configuration, if it names one. A token without a relay is refused:
    /// it means that the operator expects a relay that is not used.
    pub fn from_env(url: Option<&str>) -> anyhow::Result<Option<Self>> {
        match url {
            Some(url) => Ok(Some(Self::new(url, &*secret::env_key(TOKEN)?)?)),
            None => {
                anyhow::ensure!(
                    std::env::var_os(TOKEN).is_none(),
                    "{TOKEN} is set, but the configuration has no `relay`"
                );
                Ok(None)
            }
        }
    }
    /// The receiver's status. An error means that the relay failed; the request is then never
    /// sent directly, which would show this server's address.
    pub async fn post(
        &self,
        envelope: &Envelope,
        timeout: Duration,
    ) -> anyhow::Result<Option<u16>> {
        let sent = async {
            let response = self
                .client
                .post(self.url.clone())
                .bearer_auth(&*self.token)
                .timeout(timeout + DETOUR)
                .json(envelope)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(reqwest::Error::without_url)?;
            anyhow::ensure!(
                response.status() == StatusCode::OK,
                "unexpected status {}",
                response.status()
            );
            let outcome = response.json::<Outcome>().await;
            Ok(outcome.map_err(reqwest::Error::without_url)?.status)
        }
        .await;
        sent.inspect_err(|error| tracing::warn!(%error, "webhook relay failed"))
    }
}

struct Service {
    token: Zeroizing<[u8; 32]>,
    allow_private: bool,
}
/// The relay service. `allow_private` lets tests reach receivers on this machine.
pub fn router(token: Zeroizing<[u8; 32]>, allow_private: bool) -> Router {
    Router::new()
        .route("/", post(forward))
        .layer(tower::limit::ConcurrencyLimitLayer::new(CONCURRENCY))
        // Outside the limit, so that a busy relay still answers its probes.
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/readyz", get(|| async { StatusCode::OK }))
        .with_state(Arc::new(Service {
            token,
            allow_private,
        }))
}
/// Whether the request carries the token. Hashes are compared, so timing tells nothing.
fn authorized(service: &Service, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| secret::hash(t) == secret::hash(&hex::encode(*service.token)))
}
async fn forward(State(service): State<Arc<Service>>, request: Request) -> Response {
    // Before the body is read: strangers cost nothing.
    if !authorized(&service, request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let read = axum::body::to_bytes(request.into_body(), MAX_ENVELOPE);
    let body = match tokio::time::timeout(UPLOAD_TIMEOUT, read).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let Ok(envelope) = serde_json::from_slice::<Envelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut headers = HeaderMap::new();
    for (name, value) in &envelope.headers {
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        headers.insert(name, value);
    }
    let sent = async {
        let (client, url) =
            ssrf::client(&envelope.url, service.allow_private, RECEIVER_TIMEOUT).await?;
        let response = client
            .post(url)
            .headers(headers)
            .body(envelope.body)
            .send()
            .await?;
        anyhow::Ok(response.status().as_u16())
    }
    .await;
    Json(Outcome { status: sent.ok() }).into_response()
}
