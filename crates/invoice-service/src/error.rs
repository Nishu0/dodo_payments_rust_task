//! uniform error response shape across every handler.
//!
//! every error response looks like:
//!
//!   { "code": "snake_case_code", "message": "...", "detail": <optional json> }

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::Value;

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("not found")]
    NotFound,
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("bad request: {message}")]
    BadRequest { code: &'static str, message: String, detail: Option<Value> },
    #[error("conflict: {code}")]
    Conflict { code: &'static str, message: String, detail: Option<Value> },
    #[error("unprocessable: {code}")]
    Unprocessable { code: &'static str, message: String, detail: Option<Value> },
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
    #[error("database error")]
    Database(#[from] sqlx::Error),
}

#[derive(Serialize, Clone)]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl ApiError {
    /// build the (status, body) pair without consuming `self`. used by the
    /// idempotency layer to cache the response that will be returned, and
    /// by `into_response` itself.
    pub fn preview_response(&self) -> (StatusCode, ErrorBody) {
        match self {
            ApiError::NotFound => (
                StatusCode::NOT_FOUND,
                ErrorBody { code: "not_found", message: "resource not found".into(), detail: None },
            ),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                ErrorBody { code: "unauthorized", message: "missing or invalid api key".into(), detail: None },
            ),
            ApiError::Forbidden => (
                StatusCode::FORBIDDEN,
                ErrorBody { code: "forbidden", message: "not allowed".into(), detail: None },
            ),
            ApiError::BadRequest { code, message, detail } => (
                StatusCode::BAD_REQUEST,
                ErrorBody { code, message: message.clone(), detail: detail.clone() },
            ),
            ApiError::Conflict { code, message, detail } => (
                StatusCode::CONFLICT,
                ErrorBody { code, message: message.clone(), detail: detail.clone() },
            ),
            ApiError::Unprocessable { code, message, detail } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorBody { code, message: message.clone(), detail: detail.clone() },
            ),
            ApiError::Database(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorBody { code: "internal_error", message: "database error".into(), detail: None },
            ),
            ApiError::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorBody { code: "internal_error", message: "internal error".into(), detail: None },
            ),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // log internal errors before converting; preview_response does not.
        match &self {
            ApiError::Database(err) => tracing::error!(error = ?err, "database error"),
            ApiError::Internal(err) => tracing::error!(error = ?err, "internal error"),
            _ => {}
        }
        let (status, body) = self.preview_response();
        (status, Json(body)).into_response()
    }
}
