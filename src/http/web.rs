//! The home page of this server and the plain-text guide for coding agents, compiled in from
//! `web/`. They are static, so they stay outside the API's rate limits and body handling.
use crate::App;
use axum::{
    Router,
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const HTML: &str = "text/html; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";
const SVG: &str = "image/svg+xml";
/// Styles, script and images come from this origin, so editing the page needs no hashes.
const POLICY: &str = "default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; \
     base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

struct Asset {
    kind: &'static str,
    body: Vec<u8>,
    tag: String,
}

impl Asset {
    fn new(kind: &'static str, body: impl Into<Vec<u8>>) -> Arc<Self> {
        let body = body.into();
        let tag = hex::encode(&Sha256::digest(&body)[..12]);
        Arc::new(Self { kind, body, tag })
    }

    fn answer(&self, request: &HeaderMap) -> Response {
        let headers: [(HeaderName, &str); 6] = [
            (header::ETAG, &format!("\"{}\"", self.tag)),
            (header::CACHE_CONTROL, "no-cache"),
            (header::VARY, "user-agent"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ];
        // A proxy that compresses adds its own suffix to the tag, and `W/` before it.
        let kept = request
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.contains(&self.tag));
        if kept {
            return (StatusCode::NOT_MODIFIED, headers).into_response();
        }
        (
            headers,
            [(header::CONTENT_TYPE, self.kind)],
            self.body.clone(),
        )
            .into_response()
    }
}

/// Whether a command-line client asks: it gets the guide instead of the page.
fn is_command_line(headers: &HeaderMap) -> bool {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase)
        .is_some_and(|agent| agent.starts_with("curl") || agent.starts_with("wget"))
}

/// The guide with this server's address after its title line.
fn guide(origin: &str) -> String {
    let text = include_str!("../../web/llms.txt");
    let (title, rest) = text.split_once('\n').unwrap_or((text, ""));
    format!("{title}\nAPI: {origin}\n{rest}")
}

pub fn router(app: &App) -> Router<App> {
    let origin = app.config.origin.trim_end_matches('/');
    let page = Asset::new(
        HTML,
        include_str!("../../web/index.html").replace("@ORIGIN@", origin),
    );
    let guide = Asset::new(TEXT, guide(origin));
    let home = guide.clone();
    let mut router = Router::new()
        .route(
            "/",
            get(move |headers: HeaderMap| async move {
                let asset = if is_command_line(&headers) {
                    home
                } else {
                    page
                };
                asset.answer(&headers)
            }),
        )
        .route(
            "/llms.txt",
            get(move |headers: HeaderMap| async move { guide.answer(&headers) }),
        );
    let files: [(&str, &'static str, &[u8]); 6] = [
        (
            "/site.css",
            "text/css; charset=utf-8",
            include_bytes!("../../web/site.css"),
        ),
        (
            "/site.js",
            "text/javascript; charset=utf-8",
            include_bytes!("../../web/site.js"),
        ),
        ("/favicon.svg", SVG, include_bytes!("../../web/favicon.svg")),
        ("/logo.svg", SVG, include_bytes!("../../web/logo.svg")),
        (
            "/apple-touch-icon.png",
            "image/png",
            include_bytes!("../../web/apple-touch-icon.png"),
        ),
        (
            "/accept-payments.svg",
            SVG,
            include_bytes!("../../docs/assets/accept-payments.svg"),
        ),
    ];
    for (path, kind, body) in files {
        let asset = Asset::new(kind, body);
        router = router.route(
            path,
            get(move |headers: HeaderMap| async move { asset.answer(&headers) }),
        );
    }
    router
}
