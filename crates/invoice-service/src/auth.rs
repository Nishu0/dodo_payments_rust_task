//! api key authentication.
//!
//! resolves a bearer token in `authorization` to an `auth_context` that
//! handlers can take as an extractor. unauthenticated requests fail with
//! 401 before the handler runs.

use axum::{
    extract::FromRequestParts,
    http::{header, request::Parts},
};
use uuid::Uuid;

use crate::{api_key, ApiError, AppState};

/// resolved identity for an authenticated request.
#[derive(Debug, Clone, Copy)]
pub struct AuthContext {
    pub business_id: Uuid,
    pub api_key_id: Uuid,
}

#[async_trait::async_trait]
impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let raw = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(ApiError::Unauthorized)?;

        let token = raw.strip_prefix("Bearer ").ok_or(ApiError::Unauthorized)?;
        let (prefix, secret) = api_key::parse(token).map_err(|_| ApiError::Unauthorized)?;
        let candidate_hash = api_key::hash_secret(&secret);

        let row: Option<(Uuid, Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT id, business_id, secret_hash \
             FROM api_keys \
             WHERE prefix = $1 AND revoked_at IS NULL",
        )
        .bind(&prefix)
        .fetch_optional(&state.pool)
        .await?;

        let (api_key_id, business_id, stored_hash) = row.ok_or(ApiError::Unauthorized)?;

        if !api_key::ct_eq(&stored_hash, &candidate_hash) {
            return Err(ApiError::Unauthorized);
        }

        // best effort last_used_at update. failure must not fail the request,
        // so we fire and forget on a detached task.
        let pool_for_touch = state.pool.clone();
        tokio::spawn(async move {
            let _ = sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE id = $1")
                .bind(api_key_id)
                .execute(&pool_for_touch)
                .await;
        });

        Ok(AuthContext { business_id, api_key_id })
    }
}
