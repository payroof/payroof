//! A chain's JSON-RPC endpoints: priority-ordered failover with per-endpoint cooldowns.
//!
//! Endpoint URLs usually embed API keys. They are therefore never logged, returned in
//! errors or shown by `Debug`: only `scheme://host[:port]` is ever printed.
use crate::config::Chain;
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_RESPONSE: usize = 8 * 1024 * 1024;
/// First cooldown after a failure, doubled per consecutive failure up to `MAX_COOLDOWN`.
const BASE_COOLDOWN: Duration = Duration::from_secs(5);
const MAX_COOLDOWN: Duration = Duration::from_secs(120);
/// A server's `Retry-After` is honoured up to this long.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// HTTP client for RPC endpoints. Responses may be gzip-compressed (`Accept-Encoding: gzip`):
/// full blocks shrink 3-10x on the wire. `MAX_RESPONSE` bounds the decompressed body.
pub fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .gzip(true)
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// `scheme://host[:port]` of a URL: no credentials, path or query.
pub fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => match (u.host_str(), u.port()) {
            (Some(host), Some(port)) => format!("{}://{host}:{port}", u.scheme()),
            (Some(host), None) => format!("{}://{host}", u.scheme()),
            _ => "<rpc>".into(),
        },
        Err(_) => "<rpc>".into(),
    }
}

/// Every endpoint is cooling down; the caller should back off for `retry_in`.
#[derive(Debug)]
pub struct Unavailable {
    pub retry_in: Duration,
    pub detail: String,
}
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "all RPC endpoints unavailable (retry in {}s): {}",
            self.retry_in.as_secs().max(1),
            self.detail
        )
    }
}
impl std::error::Error for Unavailable {}

/// An `eth_getLogs` request was refused for its size (block range or result count); the
/// caller should ask for a smaller range. The endpoint is not penalised for this.
#[derive(Debug)]
pub struct RangeLimit;
impl std::fmt::Display for RangeLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("eth_getLogs range or result limit exceeded")
    }
}
impl std::error::Error for RangeLimit {}

/// Why one attempt failed.
enum Fault {
    /// The request was too large for the node (see [`RangeLimit`]).
    Range,
    /// The endpoint is limiting, down or wrong: cool it down and try the next one.
    Endpoint {
        reason: String,
        retry_after: Option<Duration>,
        long: bool,
    },
    /// This request was refused (unknown method, bad params ...): try the next endpoint
    /// but do not penalise this one.
    Request(String),
}
impl Fault {
    fn endpoint(reason: impl Into<String>) -> Self {
        Self::Endpoint {
            reason: reason.into(),
            retry_after: None,
            long: false,
        }
    }
}

/// Whether a JSON-RPC error message means "ask for fewer logs" (providers word this
/// differently and some reuse the rate-limit code -32005 for it).
fn is_range_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "query returned more than",
        "more than 10000 results",
        "too many results",
        "block range",
        "range is too large",
        "range too large",
        "range limit",
        "response size",
        "limit the query",
        "query timeout exceeded",
        "exceed maximum block range",
        "too many blocks",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// Whether a JSON-RPC error object means "slow down" rather than "bad request".
fn is_limit_error(code: i64, message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    matches!(code, -32005 | -32029 | -32097 | 429)
        || [
            "rate limit",
            "rate-limit",
            "ratelimit",
            "too many requests",
            "exceeded",
            "capacity",
            "throttl",
            "limit reached",
        ]
        .iter()
        .any(|needle| message.contains(needle))
}
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds: u64 = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER))
}

struct Endpoint {
    url: url::Url,
    host: String,
}
#[derive(Default, Clone)]
struct Health {
    failures: u32,
    cooling_until: Option<Instant>,
    /// Requests admitted before a cooldown can neither clear it nor verify the endpoint.
    generation: u64,
    verified: bool,
}
impl Health {
    fn is_cooling(&self, now: Instant) -> bool {
        self.cooling_until.is_some_and(|until| until > now)
    }

    fn invalidate(&mut self) {
        self.generation += 1;
        self.verified = false;
    }
}

pub struct Rpc {
    chain_id: String,
    http: reqwest::Client,
    endpoints: Vec<Endpoint>,
    health: Mutex<Vec<Health>>,
    base: Duration,
    max: Duration,
    pressure: AtomicU64,
}
impl std::fmt::Debug for Rpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rpc")
            .field("chain", &self.chain_id)
            .field(
                "endpoints",
                &self.endpoints.iter().map(|e| &e.host).collect::<Vec<_>>(),
            )
            .finish()
    }
}
impl Rpc {
    pub fn new(chain: &Chain) -> anyhow::Result<Self> {
        Self::with_policy(
            chain.id.clone(),
            chain.rpc.urls(),
            BASE_COOLDOWN,
            MAX_COOLDOWN,
        )
    }
    pub fn with_policy(
        chain_id: String,
        urls: &[String],
        base: Duration,
        max: Duration,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!urls.is_empty(), "no RPC endpoint configured");
        let endpoints = urls
            .iter()
            .map(|raw| {
                let url = url::Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid RPC URL"))?;
                Ok(Endpoint {
                    host: redact(raw),
                    url,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Self {
            chain_id,
            http: client()?,
            health: Mutex::new(vec![Health::default(); endpoints.len()]),
            endpoints,
            base,
            max,
            pressure: AtomicU64::new(0),
        })
    }
    /// How many endpoint failures (limits, outages, timeouts) were recorded so far; a
    /// caller that sees it grow should send fewer requests at once.
    pub fn pressure(&self) -> u64 {
        self.pressure.load(Ordering::Relaxed)
    }
    pub fn len(&self) -> usize {
        self.endpoints.len()
    }
    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty()
    }
    fn health(&self) -> std::sync::MutexGuard<'_, Vec<Health>> {
        self.health.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// How long until some endpoint may be tried again; `None` when one is usable now.
    pub fn retry_in(&self) -> Option<Duration> {
        let health = self.health();
        let now = Instant::now();
        let mut soonest = None;
        for h in health.iter() {
            match h.cooling_until {
                Some(until) if until > now => {
                    let wait = until - now;
                    soonest = Some(soonest.map_or(wait, |s: Duration| s.min(wait)));
                }
                _ => return None,
            }
        }
        soonest
    }
    /// Check eligibility and capture health together, immediately before each attempt.
    fn admit(&self, i: usize) -> Option<(u64, bool)> {
        let health = self.health();
        let h = &health[i];
        (!h.is_cooling(Instant::now())).then_some((h.generation, h.verified))
    }
    fn succeed(&self, i: usize, generation: u64) {
        let mut health = self.health();
        let h = &mut health[i];
        if h.generation != generation {
            return;
        }
        if h.failures > 0 {
            tracing::info!(chain=%self.chain_id, endpoint=%self.endpoints[i].host, "RPC endpoint recovered");
        }
        h.failures = 0;
        h.cooling_until = None;
    }
    /// Starts or extends a cooldown: exponential, at least the server's `Retry-After`.
    pub fn penalize(&self, i: usize, reason: &str, retry_after: Option<Duration>, long: bool) {
        self.record_failure(i, None, reason, retry_after, long);
    }
    /// Only the first failure from a generation increases the backoff; later responses
    /// from that generation can still extend the deadline via Retry-After.
    fn record_failure(
        &self,
        i: usize,
        generation: Option<u64>,
        reason: &str,
        retry_after: Option<Duration>,
        long: bool,
    ) {
        self.pressure.fetch_add(1, Ordering::Relaxed);
        let mut health = self.health();
        let h = &mut health[i];
        let now = Instant::now();
        if generation.is_some_and(|g| g != h.generation) {
            if let Some(until) = retry_after.map(|server| now + server)
                && until > now
                && h.cooling_until.is_none_or(|c| c < until)
            {
                // If the endpoint already reopened, invalidate attempts admitted since
                // then too, so they cannot undo this new cooldown.
                if !h.is_cooling(now) {
                    h.invalidate();
                }
                h.cooling_until = Some(until);
            }
            return;
        }
        h.invalidate();
        h.failures = h.failures.saturating_add(1);
        let exponent = (h.failures - 1).min(16);
        let mut delay = self.base.saturating_mul(1u32 << exponent).min(self.max);
        if long {
            delay = self.max;
        }
        if let Some(server) = retry_after {
            delay = delay.max(server);
        }
        let until = (now + delay).max(h.cooling_until.unwrap_or(now));
        h.cooling_until = Some(until);
        let first = h.failures == 1;
        drop(health);
        let delay = until - now;
        // One warning per outage; repeated failures of an already-cooling endpoint are quiet.
        if first {
            tracing::warn!(chain=%self.chain_id, endpoint=%self.endpoints[i].host, reason,
                cooldown_secs = delay.as_secs(), "RPC endpoint cooling down");
        } else {
            tracing::debug!(chain=%self.chain_id, endpoint=%self.endpoints[i].host, reason,
                cooldown_secs = delay.as_secs(), "RPC endpoint still failing");
        }
    }
    /// Calls `method` on the preferred (then first healthy) endpoint, failing over on
    /// limits and outages. `prefer` is updated to the endpoint that answered, so one scan
    /// step keeps talking to one node unless it fails.
    pub async fn call(
        &self,
        prefer: &mut Option<usize>,
        method: &str,
        params: Value,
    ) -> anyhow::Result<Value> {
        let preferred = (*prefer).filter(|&i| i < self.len());
        let order = preferred
            .into_iter()
            .chain((0..self.len()).filter(|&i| Some(i) != preferred));
        let mut last = None;
        for i in order {
            let Some((generation, verified)) = self.admit(i) else {
                continue;
            };
            match self.attempt(i, generation, verified, method, &params).await {
                Ok(Some(value)) => {
                    self.succeed(i, generation);
                    *prefer = Some(i);
                    return Ok(value);
                }
                Ok(None) => {}
                Err(Fault::Endpoint {
                    reason,
                    retry_after,
                    long,
                }) => {
                    self.record_failure(i, Some(generation), &reason, retry_after, long);
                    if *prefer == Some(i) {
                        *prefer = None;
                    }
                    last = Some(reason);
                }
                Err(Fault::Request(reason)) => last = Some(reason),
                Err(Fault::Range) => return Err(RangeLimit.into()),
            }
        }
        match self.retry_in() {
            Some(retry_in) => Err(Unavailable {
                retry_in,
                detail: last.unwrap_or_else(|| "every endpoint is cooling down".into()),
            }
            .into()),
            None => Err(anyhow::anyhow!(
                last.unwrap_or_else(|| "no endpoint answered".into())
            )),
        }
    }
    // None means another request cooled this endpoint down during chain verification.
    async fn attempt(
        &self,
        i: usize,
        generation: u64,
        verified: bool,
        method: &str,
        params: &Value,
    ) -> Result<Option<Value>, Fault> {
        if !verified {
            let actual = self.send(i, "eth_chainId", &json!([])).await?;
            let actual = actual
                .as_str()
                .and_then(|s| s.strip_prefix("0x"))
                .and_then(|s| u64::from_str_radix(s, 16).ok());
            if actual.map(|id| format!("eip155:{id}")).as_deref() != Some(self.chain_id.as_str()) {
                return Err(Fault::Endpoint {
                    reason: "RPC chain mismatch".into(),
                    retry_after: None,
                    long: true,
                });
            }
            let mut health = self.health();
            let h = &mut health[i];
            if h.generation != generation {
                return Ok(None);
            }
            h.verified = true;
        }
        self.send(i, method, params).await.map(Some)
    }
    async fn send(&self, i: usize, method: &str, params: &Value) -> Result<Value, Fault> {
        // Error texts below are fixed strings: reqwest's own errors embed the URL.
        let mut response = self
            .http
            .post(self.endpoints[i].url.clone())
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .map_err(|e| {
                Fault::endpoint(if e.is_timeout() {
                    "RPC timeout"
                } else if e.is_connect() {
                    "RPC connection failed"
                } else {
                    "RPC transport error"
                })
            })?;
        let status = response.status();
        if !status.is_success() {
            let wait = retry_after(response.headers());
            return Err(match status.as_u16() {
                401 | 403 | 408 | 429 | 500..=599 => Fault::Endpoint {
                    reason: format!("RPC HTTP {}", status.as_u16()),
                    retry_after: wait,
                    long: false,
                },
                code => Fault::Request(format!("RPC HTTP {code}")),
            });
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > MAX_RESPONSE {
                        return Err(if method == "eth_getLogs" {
                            Fault::Range
                        } else {
                            Fault::endpoint("RPC response too large")
                        });
                    }
                    body.extend(chunk);
                }
                Ok(None) => break,
                Err(_) => return Err(Fault::endpoint("RPC response interrupted")),
            }
        }
        let mut value: Value =
            serde_json::from_slice(&body).map_err(|_| Fault::endpoint("RPC response invalid"))?;
        if let Some(error) = value.get("error") {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = error.get("message").and_then(Value::as_str).unwrap_or("");
            if method == "eth_getLogs" && is_range_error(message) {
                return Err(Fault::Range);
            }
            return Err(if is_limit_error(code, message) {
                Fault::endpoint(format!("RPC rate limited (code {code})"))
            } else {
                Fault::Request(format!("RPC rejected request (code {code})"))
            });
        }
        value
            .as_object_mut()
            .and_then(|object| object.remove("result"))
            .ok_or_else(|| Fault::endpoint("RPC response invalid"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;

    /// A scripted node: `mode` picks the reply, `hits` counts non-chainId requests.
    #[derive(Clone)]
    struct Node {
        mode: Arc<Mutex<&'static str>>,
        hits: Arc<AtomicUsize>,
        chain: &'static str,
        held: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Node {
        async fn hold(&self) {
            self.held.notify_one();
            self.release.notified().await;
        }

        async fn wait_until_held(&self) {
            tokio::time::timeout(Duration::from_secs(5), self.held.notified())
                .await
                .expect("request never reached the node");
        }
    }
    /// `body` gzip-compressed, as a node honouring `Accept-Encoding: gzip` sends it.
    fn gzipped(body: &[u8]) -> axum::response::Response {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(body).unwrap();
        (
            [
                ("content-type", "application/json"),
                ("content-encoding", "gzip"),
            ],
            encoder.finish().unwrap(),
        )
            .into_response()
    }
    async fn reply(
        State(node): State<Node>,
        headers: axum::http::HeaderMap,
        axum::Json(req): axum::Json<Value>,
    ) -> axum::response::Response {
        let mode = *node.mode.lock().unwrap();
        if req["method"] == "eth_chainId" {
            if mode == "hold-chain" {
                node.hold().await;
            }
            return axum::Json(json!({"jsonrpc":"2.0","id":1,"result":node.chain})).into_response();
        }
        node.hits.fetch_add(1, Ordering::SeqCst);
        if matches!(mode, "hold-result" | "hold-429" | "hold-500") {
            node.hold().await;
        }
        match mode {
            "429" | "hold-429" => (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", if mode == "429" { "1" } else { "60" })],
                "slow down",
            )
                .into_response(),
            "403" => StatusCode::FORBIDDEN.into_response(),
            "500" | "hold-500" => StatusCode::BAD_GATEWAY.into_response(),
            "limit" => axum::Json(
                json!({"jsonrpc":"2.0","id":1,"error":{"code":-32005,"message":"limit exceeded"}}),
            )
            .into_response(),
            // Compressed replies only for clients that ask for them.
            "gzip" | "gzip-bomb"
                if !headers
                    .get("accept-encoding")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("gzip")) =>
            {
                StatusCode::NOT_ACCEPTABLE.into_response()
            }
            "gzip" => gzipped(br#"{"jsonrpc":"2.0","id":1,"result":"0x10"}"#),
            // About 10 KiB on the wire, more than MAX_RESPONSE once decompressed.
            "gzip-bomb" => {
                let mut body = br#"{"jsonrpc":"2.0","id":1,"result":"0x10""#.to_vec();
                body.resize(MAX_RESPONSE + 1024, b' ');
                body.push(b'}');
                gzipped(&body)
            }
            "bad" => axum::Json(
                json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"invalid params"}}),
            )
            .into_response(),
            _ => axum::Json(json!({"jsonrpc":"2.0","id":1,"result":"0x10"})).into_response(),
        }
    }
    async fn node(mode: &'static str, chain: &'static str) -> (Node, String) {
        let node = Node {
            mode: Arc::new(Mutex::new(mode)),
            hits: Arc::new(AtomicUsize::new(0)),
            chain,
            held: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The path stands in for an API key.
        let url = format!(
            "http://{}/v2/TOPSECRETKEY?token=TOPSECRET",
            listener.local_addr().unwrap()
        );
        let app = Router::new()
            .route("/v2/{key}", post(reply))
            .with_state(node.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (node, url)
    }
    fn pool(urls: &[String], base_ms: u64) -> Rpc {
        Rpc::with_policy(
            "eip155:1".into(),
            urls,
            Duration::from_millis(base_ms),
            Duration::from_millis(base_ms * 8),
        )
        .unwrap()
    }
    async fn call(rpc: &Rpc) -> anyhow::Result<Value> {
        rpc.call(&mut None, "eth_blockNumber", json!([])).await
    }

    #[test]
    fn redaction_keeps_only_scheme_host_and_port() {
        assert_eq!(
            redact("https://user:pw@eth.example:8443/v2/KEY?a=b#f"),
            "https://eth.example:8443"
        );
        assert_eq!(redact("https://eth.example/KEY"), "https://eth.example");
        assert_eq!(redact("not a url with KEY"), "<rpc>");
        assert!(
            is_limit_error(-32005, "")
                && is_limit_error(-32029, "")
                && is_limit_error(1, "Rate limit hit")
        );
        assert!(
            is_limit_error(1, "daily request count exceeded") && is_limit_error(1, "at capacity")
        );
        assert!(!is_limit_error(-32602, "invalid params"));
    }

    #[tokio::test]
    async fn fails_over_on_429_403_5xx_and_json_rpc_limits_then_prefers_the_primary_again() {
        for mode in ["429", "403", "500", "limit"] {
            let (primary, a) = node(mode, "0x1").await;
            let (secondary, b) = node("ok", "0x1").await;
            let rpc = pool(&[a, b], 400);
            assert_eq!(call(&rpc).await.unwrap(), "0x10", "{mode}");
            assert_eq!(primary.hits.load(Ordering::SeqCst), 1);
            // Cooling: the primary is not retried while the secondary answers.
            call(&rpc).await.unwrap();
            assert_eq!(primary.hits.load(Ordering::SeqCst), 1, "{mode}");
            assert_eq!(secondary.hits.load(Ordering::SeqCst), 2);
            // After the cooldown the recovered primary is preferred again.
            *primary.mode.lock().unwrap() = "ok";
            tokio::time::sleep(Duration::from_millis(1300)).await; // covers Retry-After: 1
            call(&rpc).await.unwrap();
            assert_eq!(primary.hits.load(Ordering::SeqCst), 2, "{mode}");
            assert_eq!(secondary.hits.load(Ordering::SeqCst), 2);
            assert!(rpc.retry_in().is_none());
        }
    }

    #[tokio::test]
    async fn accepts_gzip_and_bounds_the_decompressed_response() {
        let (gzip_node, url) = node("gzip", "0x1").await;
        let rpc = pool(&[url], 400);
        assert_eq!(call(&rpc).await.unwrap(), "0x10");
        assert_eq!(gzip_node.hits.load(Ordering::SeqCst), 1);

        // A small compressed body that inflates past MAX_RESPONSE is refused, not buffered.
        let (_, url) = node("gzip-bomb", "0x1").await;
        let rpc = pool(&[url], 400);
        let error = format!("{:#}", call(&rpc).await.unwrap_err());
        assert!(error.contains("RPC response too large"), "{error}");
    }

    #[tokio::test]
    async fn all_endpoints_cooling_reports_unavailable_without_sending_requests() {
        let (a_node, a) = node("429", "0x1").await;
        let (b_node, b) = node("500", "0x1").await;
        let rpc = pool(&[a, b], 10_000);
        let error = call(&rpc).await.unwrap_err();
        let unavailable = error.downcast_ref::<Unavailable>().expect("typed error");
        assert!(unavailable.retry_in > Duration::from_secs(1));
        let hits = (
            a_node.hits.load(Ordering::SeqCst),
            b_node.hits.load(Ordering::SeqCst),
        );
        assert_eq!(hits, (1, 1));
        assert!(
            call(&rpc)
                .await
                .unwrap_err()
                .downcast_ref::<Unavailable>()
                .is_some()
        );
        assert_eq!(
            (
                a_node.hits.load(Ordering::SeqCst),
                b_node.hits.load(Ordering::SeqCst)
            ),
            hits
        );
        assert!(rpc.retry_in().is_some());
    }

    #[tokio::test]
    async fn cooldown_grows_exponentially_and_honours_retry_after() {
        let (_, a) = node("500", "0x1").await;
        let rpc = pool(&[a], 100);
        let _ = call(&rpc).await;
        let first = rpc.retry_in().unwrap();
        assert!(first <= Duration::from_millis(100));
        rpc.penalize(0, "test", None, false);
        assert!(rpc.retry_in().unwrap() > first);
        rpc.penalize(0, "test", Some(Duration::from_secs(30)), false);
        assert!(rpc.retry_in().unwrap() > Duration::from_secs(20));
        // An absurd Retry-After is capped when parsed.
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "999999".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
    }

    #[tokio::test]
    async fn a_burst_of_concurrent_failures_counts_as_one_incident() {
        let (hits, a) = node("429", "0x1").await;
        let rpc = pool(&[a], 1000);
        let calls = (0..8).map(|_| call(&rpc));
        let results = futures_util::future::join_all(calls).await;
        assert!(results.iter().all(Result::is_err));
        assert!(hits.hits.load(Ordering::SeqCst) >= 1);
        // One 1 s cooldown (plus Retry-After: 1), not 2^8 s.
        assert!(rpc.retry_in().unwrap() <= Duration::from_secs(2));
        assert!(rpc.pressure() >= 1);
    }

    #[tokio::test]
    async fn concurrent_failures_count_as_one_incident_but_extend_retry_after() {
        let (node, url) = node("hold-429", "0x1").await;
        let rpc = pool(&[url], 10_000);
        let (result, initial) = tokio::join!(call(&rpc), async {
            node.wait_until_held().await;
            *node.mode.lock().unwrap() = "500";
            assert!(call(&rpc).await.unwrap_err().is::<Unavailable>());
            let initial = rpc.health()[0].cooling_until.unwrap();
            node.release.notify_one();
            initial
        });
        assert!(result.unwrap_err().is::<Unavailable>());
        let extended = rpc.health()[0].cooling_until.unwrap();
        assert!(extended >= initial + Duration::from_secs(50));
        assert_eq!(rpc.health()[0].failures, 1);
        assert_eq!(node.hits.load(Ordering::SeqCst), 2);
        assert_eq!(rpc.pressure(), 2);
        rpc.penalize(0, "test", None, false);
        assert_eq!(rpc.health()[0].cooling_until, Some(extended));
    }

    #[test]
    fn late_retry_after_invalidates_attempts_admitted_after_cooldown_expired() {
        let rpc = pool(&["http://localhost".into()], 10_000);
        let (old, _) = rpc.admit(0).unwrap();
        rpc.record_failure(0, Some(old), "test", None, false);
        rpc.health()[0].cooling_until = Some(Instant::now());
        let (recovery, _) = rpc.admit(0).unwrap();
        rpc.record_failure(0, Some(old), "test", Some(MAX_RETRY_AFTER), false);
        rpc.succeed(0, recovery);
        assert!(rpc.retry_in().is_some());
        assert_eq!(rpc.health()[0].failures, 1);
    }

    #[tokio::test]
    async fn an_in_flight_result_cannot_erase_a_newer_cooldown() {
        let (node, url) = node("hold-result", "0x1").await;
        let rpc = pool(&[url], 10_000);
        let (result, deadline) = tokio::join!(call(&rpc), async {
            node.wait_until_held().await;
            *node.mode.lock().unwrap() = "429";
            assert!(call(&rpc).await.unwrap_err().is::<Unavailable>());
            let deadline = rpc.health()[0].cooling_until;
            node.release.notify_one();
            deadline
        });
        assert_eq!(result.unwrap(), "0x10");
        let health = rpc.health();
        assert_eq!(health[0].cooling_until, deadline);
        assert_eq!(health[0].failures, 1);
        assert!(!health[0].verified);
    }

    #[tokio::test]
    async fn stale_chain_verification_does_not_verify_or_dispatch_a_method() {
        let (node, url) = node("hold-chain", "0x1").await;
        let rpc = pool(&[url], 10_000);
        let (result, ()) = tokio::join!(call(&rpc), async {
            node.wait_until_held().await;
            rpc.penalize(0, "test", None, false);
            node.release.notify_one();
        });
        assert!(result.unwrap_err().is::<Unavailable>());
        assert!(!rpc.health()[0].verified);
        assert_eq!(node.hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn failover_skips_an_endpoint_that_cooled_down_during_the_first_attempt() {
        let (primary, a) = node("hold-500", "0x1").await;
        let (fallback, b) = node("ok", "0x1").await;
        let rpc = pool(&[a, b], 10_000);
        let (result, ()) = tokio::join!(call(&rpc), async {
            primary.wait_until_held().await;
            rpc.penalize(1, "test", None, false);
            primary.release.notify_one();
        });
        assert!(result.unwrap_err().is::<Unavailable>());
        assert_eq!(fallback.hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn range_errors_are_told_apart_from_rate_limits() {
        for message in [
            "query returned more than 10000 results",
            "eth_getLogs is limited to a 10000 block range",
            "Log response size exceeded",
            "exceed maximum block range: 5000",
        ] {
            assert!(is_range_error(message), "{message}");
        }
        assert!(!is_range_error("daily request count exceeded") && !is_range_error("rate limit"));
    }

    #[tokio::test]
    async fn request_errors_do_not_cool_an_endpoint_and_wrong_chains_are_rejected() {
        let (a_node, a) = node("bad", "0x1").await;
        let rpc = pool(&[a], 100);
        let error = call(&rpc).await.unwrap_err();
        assert!(error.to_string().contains("RPC rejected request"));
        assert!(rpc.retry_in().is_none());
        *a_node.mode.lock().unwrap() = "ok";
        assert_eq!(call(&rpc).await.unwrap(), "0x10");

        let (wrong, w) = node("ok", "0x2").await;
        let (_, good) = node("ok", "0x1").await;
        let rpc = pool(&[w, good], 100);
        assert_eq!(call(&rpc).await.unwrap(), "0x10");
        assert_eq!(wrong.hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn errors_and_debug_output_never_contain_the_url_path_or_query() {
        let (_, a) = node("429", "0x1").await;
        let (_, b) = node("500", "0x1").await;
        let rpc = pool(&[a.clone(), b.clone()], 100);
        let error = format!(
            "{:?} / {}",
            call(&rpc).await.unwrap_err(),
            call(&rpc).await.unwrap_err()
        );
        let debug = format!("{rpc:?}");
        for text in [error, debug] {
            assert!(
                !text.contains("TOPSECRET") && !text.contains("/v2/"),
                "{text}"
            );
        }
        // A connection failure must not leak the URL through reqwest's error text either.
        let dead = "http://127.0.0.1:1/v2/TOPSECRETKEY?token=TOPSECRET".to_string();
        let rpc = pool(&[dead], 100);
        let text = format!("{:?}", call(&rpc).await.unwrap_err());
        assert!(
            !text.contains("TOPSECRET") && text.contains("connection failed"),
            "{text}"
        );
    }
}
