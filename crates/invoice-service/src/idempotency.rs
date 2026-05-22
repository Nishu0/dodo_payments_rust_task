//! request idempotency. see design.md §3 (d).
//!
//! flow:
//!   1. `reserve_or_replay` opens its own short tx, inserts an in_progress
//!      row with the request hash, and either returns `reserved` to the
//!      caller (we own the key) or returns `replay` / `inflight` / errors
//!      with 422 on hash mismatch.
//!   2. caller does its work.
//!   3. caller calls `record_completion` with the final response so future
//!      identical requests get the cached response.

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{api_key, error::ApiError};

#[derive(Debug)]
pub enum Resolution {
    /// caller owns the key; proceed and then call `record_completion`.
    Reserved,
    /// request has already completed; return this cached response.
    Replay { status_code: u16, body: Value },
    /// the key is currently in flight (or orphaned by a prior crash).
    InFlight,
}

pub async fn reserve_or_replay(
    pool: &PgPool,
    business_id: Uuid,
    key: &str,
    method: &str,
    path: &str,
    request_hash: &[u8; 32],
) -> Result<Resolution, ApiError> {
    let mut tx = pool.begin().await?;

    let inserted = sqlx::query(
        "INSERT INTO idempotency_keys \
            (business_id, key, request_hash, request_method, request_path, status) \
         VALUES ($1, $2, $3, $4, $5, 'in_progress') \
         ON CONFLICT (business_id, key) DO NOTHING",
    )
    .bind(business_id)
    .bind(key)
    .bind(&request_hash[..])
    .bind(method)
    .bind(path)
    .execute(&mut *tx)
    .await?;

    if inserted.rows_affected() == 1 {
        tx.commit().await?;
        return Ok(Resolution::Reserved);
    }

    // someone else owns the key. read the existing row.
    let row: (Vec<u8>, String, Option<i16>, Option<Value>) = sqlx::query_as(
        "SELECT request_hash, status, response_status, response_body \
         FROM idempotency_keys \
         WHERE business_id = $1 AND key = $2",
    )
    .bind(business_id)
    .bind(key)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    let (stored_hash, status, response_status, response_body) = row;

    if !api_key::ct_eq(&stored_hash, &request_hash[..]) {
        return Err(ApiError::Unprocessable {
            code: "idempotency_key_reuse",
            message: "idempotency key was previously used with a different request body".into(),
            detail: None,
        });
    }

    match status.as_str() {
        "completed" => Ok(Resolution::Replay {
            status_code: response_status.unwrap_or(200).max(0) as u16,
            body: response_body.unwrap_or(Value::Null),
        }),
        "in_progress" => Ok(Resolution::InFlight),
        other => Err(ApiError::Internal(anyhow::anyhow!(
            "unknown idempotency status: {other}"
        ))),
    }
}

pub async fn record_completion(
    pool: &PgPool,
    business_id: Uuid,
    key: &str,
    status_code: u16,
    body: &Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE idempotency_keys \
         SET status = 'completed', \
             response_status = $1, \
             response_body = $2, \
             completed_at = now() \
         WHERE business_id = $3 AND key = $4 AND status = 'in_progress'",
    )
    .bind(status_code as i16)
    .bind(body)
    .bind(business_id)
    .bind(key)
    .execute(pool)
    .await?;
    Ok(())
}
