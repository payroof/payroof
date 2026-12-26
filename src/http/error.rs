//! The API error type: a status and a stable machine-readable code.
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
pub type Result<T> = std::result::Result<T, Error>;
/// An HTTP status, a stable error code (`snake_case`) and what is wrong, rendered as JSON.
#[derive(Debug)]
pub struct Error {
    status: StatusCode,
    code: &'static str,
    message: Option<String>,
}
/// Longest message: it may quote the request.
const MAX_MESSAGE: usize = 300;
impl Error {
    /// Without a [message](Self::because), the code itself in words is the message.
    pub fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            message: None,
        }
    }
    /// Names the field and the reason, for the developer who sent the request.
    pub fn because(mut self, message: impl std::fmt::Display) -> Self {
        self.message = Some(message.to_string().chars().take(MAX_MESSAGE).collect());
        self
    }
    pub fn bad(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }
    /// 403: the server does not register this project.
    pub fn forbidden(code: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, code)
    }
    pub fn conflict(code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }
    pub fn gone(code: &'static str) -> Self {
        Self::new(StatusCode::GONE, code)
    }
    pub fn denied() -> Self {
        Self::forbidden("permission_denied")
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized")
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found")
    }
    pub fn unavailable(code: &'static str) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code)
    }
    /// 507: the disk has no room.
    pub fn storage(code: &'static str) -> Self {
        Self::new(StatusCode::INSUFFICIENT_STORAGE, code)
    }
    pub fn rate_limited() -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    }
    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
    }
    /// Stored data failed validation: never served, always a server error.
    pub fn corrupt() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "persisted_data_invalid")
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let message = self.message.unwrap_or_else(|| self.code.replace('_', " "));
        (
            self.status,
            Json(json!({"error": self.code, "message": message})),
        )
            .into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
                Self::unavailable("database_unavailable")
            }
            sqlx::Error::Database(ref e) if e.is_unique_violation() => Self::conflict("conflict"),
            sqlx::Error::Database(ref e) if matches!(e.code().as_deref(), Some("5" | "6")) => {
                Self::unavailable("database_unavailable")
            }
            // SQLITE_FULL: the transaction was rolled back, so nothing was written.
            sqlx::Error::Database(ref e) if e.code().as_deref() == Some("13") => {
                Self::storage("storage_full")
            }
            _ => Self::internal(),
        }
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        e.downcast::<sqlx::Error>()
            .map_or_else(|_| Self::internal(), Self::from)
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::corrupt()
    }
}
