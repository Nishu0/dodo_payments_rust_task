//! router assembly. handlers are wired here so each module stays small.

use axum::{
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::json;

use crate::{handlers, AppState};

pub fn build(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route(
            "/v1/customers",
            post(handlers::customers::create).get(handlers::customers::list),
        )
        .route("/v1/customers/:id", get(handlers::customers::get))
        .route(
            "/v1/invoices",
            post(handlers::invoices::create).get(handlers::invoices::list),
        )
        .route("/v1/invoices/:id", get(handlers::invoices::get))
        .route("/v1/invoices/:id/void", post(handlers::invoices::void))
        .route(
            "/v1/invoices/:id/uncollectible",
            post(handlers::invoices::uncollectible),
        )
        .route("/v1/invoices/:id/pay", post(handlers::payments::pay))
        .route(
            "/v1/webhook_endpoints",
            post(handlers::webhook_endpoints::create).get(handlers::webhook_endpoints::list),
        )
        .route(
            "/v1/webhook_endpoints/:id/disable",
            post(handlers::webhook_endpoints::disable),
        )
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

async fn readyz(axum::extract::State(state): axum::extract::State<AppState>) -> impl IntoResponse {
    match sqlx::query("SELECT 1").execute(&state.pool).await {
        Ok(_) => (axum::http::StatusCode::OK, Json(json!({ "status": "ready" }))),
        Err(err) => {
            tracing::warn!(error = ?err, "readyz failed");
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "not_ready", "reason": "db_unreachable" })),
            )
        }
    }
}
