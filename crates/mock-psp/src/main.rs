//! mock payment processor.
//!
//! token driven outcomes the way the spec describes them:
//!
//!   tok_success            -> 200 succeeded after ~100ms
//!   tok_insufficient_funds -> 200 failed   after ~100ms (code=insufficient_funds)
//!   tok_card_declined      -> 200 failed   after ~100ms (code=card_declined)
//!   tok_timeout            -> 200 succeeded after 30s   (mock_psp_timeout_sleep_secs to override)
//!   tok_network_error      -> 500
//!
//! idempotency: when an `idempotency-key` header is present, the response is
//! cached in memory and replayed for subsequent calls with the same key. this
//! is how the invoice service's reconciler avoids double charging on retry.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Clone, Default)]
struct AppState {
    /// idempotency cache: key -> response.
    cache: Arc<Mutex<HashMap<String, ChargeResponse>>>,
    timeout_sleep: Duration,
}

#[derive(Debug, Deserialize)]
struct ChargeRequest {
    amount_cents: i64,
    currency: String,
    card_token: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
enum ChargeStatus {
    Succeeded,
    Failed,
}

#[derive(Debug, Serialize, Clone)]
struct ChargeResponse {
    status: ChargeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    psp_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: &'static str,
    detail: String,
}

async fn charge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ChargeRequest>,
) -> Result<Json<ChargeResponse>, (StatusCode, Json<ErrorResponse>)> {
    if req.currency != "USD" {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "unsupported_currency",
                detail: format!("only usd is supported, got {}", req.currency),
            }),
        ));
    }
    if req.amount_cents < 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "invalid_amount",
                detail: "amount_cents must be non negative".into(),
            }),
        ));
    }

    let idem_key = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if let Some(ref key) = idem_key {
        if let Some(cached) = state.cache.lock().await.get(key).cloned() {
            info!(idempotency_key = %key, "replaying cached response");
            return Ok(Json(cached));
        }
    }

    let response = match req.card_token.as_str() {
        "tok_success" => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ChargeResponse {
                status: ChargeStatus::Succeeded,
                psp_ref: Some(new_psp_ref()),
                code: None,
            }
        }
        "tok_insufficient_funds" => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ChargeResponse {
                status: ChargeStatus::Failed,
                psp_ref: None,
                code: Some("insufficient_funds".into()),
            }
        }
        "tok_card_declined" => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ChargeResponse {
                status: ChargeStatus::Failed,
                psp_ref: None,
                code: Some("card_declined".into()),
            }
        }
        "tok_timeout" => {
            warn!(
                seconds = state.timeout_sleep.as_secs(),
                "sleeping to simulate slow psp"
            );
            tokio::time::sleep(state.timeout_sleep).await;
            ChargeResponse {
                status: ChargeStatus::Succeeded,
                psp_ref: Some(new_psp_ref()),
                code: None,
            }
        }
        "tok_network_error" => {
            warn!("simulating network error");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: "network_error",
                    detail: "simulated upstream failure".into(),
                }),
            ));
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "unknown_card_token",
                    detail: format!("unknown card token: {other}"),
                }),
            ));
        }
    };

    if let Some(ref key) = idem_key {
        state.cache.lock().await.insert(key.clone(), response.clone());
    }

    Ok(Json(response))
}

fn new_psp_ref() -> String {
    format!("ch_{}", Uuid::now_v7())
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let bind = std::env::var("MOCK_PSP_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8081".into());
    let timeout_sleep_secs: u64 = std::env::var("MOCK_PSP_TIMEOUT_SLEEP_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);

    let state = AppState {
        cache: Arc::new(Mutex::new(HashMap::new())),
        timeout_sleep: Duration::from_secs(timeout_sleep_secs),
    };

    let app = Router::new()
        .route("/v1/charges", post(charge))
        .route("/healthz", get(healthz))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    info!(%bind, "mock psp listening");
    axum::serve(listener, app).await?;
    Ok(())
}
