//! webhook endpoint management: register, list, disable, redeliver.
//!
//! the signing secret is returned exactly once on creation. there is no
//! endpoint to read it again later. lose it, rotate the endpoint.

use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{auth::AuthContext, error::ApiError, ids, ApiResult, AppState};

#[derive(Debug, Serialize)]
pub struct WebhookEndpoint {
    pub id: String,
    pub url: String,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    /// only populated on creation. base64 of the 32 byte signing secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateRequest {
    pub url: String,
}

pub async fn create(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(req): Json<CreateRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<WebhookEndpoint>)> {
    let url = req.url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(ApiError::BadRequest {
            code: "invalid_url",
            message: "url must start with http:// or https://".into(),
            detail: None,
        });
    }
    if url.len() > 2048 {
        return Err(ApiError::BadRequest {
            code: "invalid_url",
            message: "url must be 2048 characters or fewer".into(),
            detail: None,
        });
    }

    let id = Uuid::now_v7();
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);

    let row: (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO webhook_endpoints (id, business_id, url, signing_secret) \
         VALUES ($1, $2, $3, $4) \
         RETURNING created_at",
    )
    .bind(id)
    .bind(auth.business_id)
    .bind(url)
    .bind(&secret[..])
    .fetch_one(&state.pool)
    .await?;

    Ok((
        axum::http::StatusCode::CREATED,
        Json(WebhookEndpoint {
            id: ids::encode(ids::WEBHOOK_ENDPOINT, id),
            url: url.to_owned(),
            disabled: false,
            created_at: row.0,
            signing_secret: Some(format!("whsec_{}", hex::encode(secret))),
        }),
    ))
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub data: Vec<WebhookEndpoint>,
}

pub async fn list(
    auth: AuthContext,
    State(state): State<AppState>,
) -> ApiResult<Json<ListResponse>> {
    let rows: Vec<(Uuid, String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT id, url, created_at, disabled_at \
         FROM webhook_endpoints \
         WHERE business_id = $1 \
         ORDER BY created_at DESC",
    )
    .bind(auth.business_id)
    .fetch_all(&state.pool)
    .await?;

    let data = rows
        .into_iter()
        .map(|(id, url, created_at, disabled_at)| WebhookEndpoint {
            id: ids::encode(ids::WEBHOOK_ENDPOINT, id),
            url,
            disabled: disabled_at.is_some(),
            created_at,
            signing_secret: None,
        })
        .collect();

    Ok(Json(ListResponse { data }))
}

pub async fn disable(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(id_str): Path<String>,
) -> ApiResult<Json<WebhookEndpoint>> {
    let id = ids::parse(ids::WEBHOOK_ENDPOINT, &id_str).ok_or(ApiError::NotFound)?;

    let row: Option<(Uuid, String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "UPDATE webhook_endpoints \
         SET disabled_at = COALESCE(disabled_at, now()) \
         WHERE id = $1 AND business_id = $2 \
         RETURNING id, url, created_at, disabled_at",
    )
    .bind(id)
    .bind(auth.business_id)
    .fetch_optional(&state.pool)
    .await?;

    let (id, url, created_at, disabled_at) = row.ok_or(ApiError::NotFound)?;
    Ok(Json(WebhookEndpoint {
        id: ids::encode(ids::WEBHOOK_ENDPOINT, id),
        url,
        disabled: disabled_at.is_some(),
        created_at,
        signing_secret: None,
    }))
}
