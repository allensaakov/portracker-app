use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::plaid::client::PlaidError;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("database error")]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden: {0}")]
    Forbidden(&'static str),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("not found")]
    NotFound,
    #[error("conflict: {0}")]
    Conflict(&'static str),
    #[error("{0} is not configured")]
    NotConfigured(&'static str),
    #[error("plaid error {code}")]
    Plaid { code: String },
}

pub type AppResult<T> = Result<T, AppError>;

pub fn bad_request(msg: impl Into<String>) -> AppError {
    AppError::BadRequest(msg.into())
}

impl From<PlaidError> for AppError {
    fn from(e: PlaidError) -> Self {
        match e {
            PlaidError::Api { code, .. } => AppError::Plaid { code },
            PlaidError::Transport(_) => AppError::Plaid { code: "TRANSPORT".into() },
            PlaidError::Decode(_) => AppError::Plaid { code: "DECODE".into() },
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        // Detail goes to the server log; clients only get a short, safe message.
        match &self {
            AppError::Database(_) | AppError::Internal(_) | AppError::Plaid { .. } => {
                tracing::error!(error = ?self, "request failed")
            }
            _ => tracing::debug!(error = ?self, "request rejected"),
        }

        let (status, body) = match &self {
            AppError::Database(
                sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_),
            ) => (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "database unavailable" })),
            AppError::Database(_) | AppError::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "internal error" }))
            }
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" })),
            AppError::Forbidden(m) => (StatusCode::FORBIDDEN, json!({ "error": m })),
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, json!({ "error": m })),
            AppError::NotFound => (StatusCode::NOT_FOUND, json!({ "error": "not found" })),
            AppError::Conflict(m) => (StatusCode::CONFLICT, json!({ "error": m })),
            AppError::NotConfigured(what) => (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": format!("{what} is not configured") }),
            ),
            AppError::Plaid { code } => {
                (StatusCode::BAD_GATEWAY, json!({ "error": "plaid error", "code": code }))
            }
        };
        (status, Json(body)).into_response()
    }
}
