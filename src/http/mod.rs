//! The HTTP API: routes and the middleware stack. See `docs/http-api.md`.
pub mod access;
pub mod altcha;
pub mod auth;
pub mod error;
mod guard;
mod health;
pub mod holdings;
pub mod pairings;
pub mod paths;
pub mod projects;
pub mod recovery;
pub mod references;
pub mod webhooks;
use crate::App;
use axum::{
    Json, Router,
    extract::{FromRequest, Request},
    middleware,
    routing::{delete, get, post, put},
};
use serde::de::DeserializeOwned;

/// A JSON body that fails with the API's own `invalid_json` error.
pub struct CheckedJson<T>(pub T);
impl<S, T> FromRequest<S> for CheckedJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = error::Error;
    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(v) = Json::<T>::from_request(req, state)
            .await
            .map_err(|_| error::Error::bad("invalid_json"))?;
        Ok(Self(v))
    }
}

/// The complete API router with its middleware.
pub fn router(app: App) -> Router {
    Router::new()
        .route("/healthz", get(health::live))
        .route("/readyz", get(health::ready))
        .route("/v1/altcha", get(altcha::challenge))
        .route(
            "/v1/projects",
            post(projects::create).layer(tower::limit::ConcurrencyLimitLayer::new(
                app.config.limits.project_concurrency,
            )),
        )
        .route("/v1/projects/{project}", get(projects::view))
        .route(
            "/v1/projects/{project}/references/{reference}",
            put(references::allocate).layer(tower::limit::ConcurrencyLimitLayer::new(
                app.config.limits.allocation_concurrency,
            )),
        )
        .route(
            "/v1/projects/{project}/references/{reference}/transfers",
            get(references::transfers),
        )
        .route("/v1/projects/{project}/paths", get(paths::get))
        .route("/v1/projects/{project}/holdings", get(holdings::totals))
        .route(
            "/v1/projects/{project}/holdings/{asset}/addresses",
            get(holdings::addresses),
        )
        .route(
            "/v1/projects/{project}/access",
            get(access::list).post(access::create),
        )
        .route("/v1/projects/{project}/access/{id}", delete(access::revoke))
        .route(
            "/v1/pairings",
            post(pairings::create).layer(tower::limit::ConcurrencyLimitLayer::new(
                app.config.limits.pairing_concurrency,
            )),
        )
        .route(
            "/v1/pairings/{id}",
            get(pairings::get).put(pairings::approve),
        )
        .route("/v1/pairings/{id}/token", post(pairings::token))
        .route("/v1/recovery", post(recovery::challenge))
        .route("/v1/recovery/{id}", put(recovery::complete))
        .route(
            "/v1/projects/{project}/webhooks",
            get(webhooks::list).post(webhooks::create),
        )
        .route(
            "/v1/projects/{project}/webhooks/{id}",
            delete(webhooks::delete),
        )
        .fallback(|| async { error::Error::not_found() })
        .layer(middleware::from_fn_with_state(app.clone(), guard::guard))
        .layer(tower::limit::ConcurrencyLimitLayer::new(
            app.config.limits.concurrency,
        ))
        .with_state(app)
}
