//! webhook event outbox. see design.md §4.
//!
//! `emit` writes an immutable `webhook_events` row plus one
//! `webhook_deliveries` row per active endpoint, **inside the caller's
//! transaction**. that way the state change and the delivery intents are
//! atomic: either both land or neither does. the dispatcher (separate
//! tokio task) picks the deliveries up from there.

use serde_json::Value;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::ApiError;

pub async fn emit(
    tx: &mut Transaction<'_, Postgres>,
    business_id: Uuid,
    event_type: &str,
    payload: &Value,
) -> Result<Uuid, ApiError> {
    let event_id = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO webhook_events (id, business_id, event_type, payload) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(event_id)
    .bind(business_id)
    .bind(event_type)
    .bind(payload)
    .execute(&mut **tx)
    .await?;

    let endpoint_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM webhook_endpoints \
         WHERE business_id = $1 AND disabled_at IS NULL",
    )
    .bind(business_id)
    .fetch_all(&mut **tx)
    .await?;

    for endpoint_id in endpoint_ids {
        sqlx::query(
            "INSERT INTO webhook_deliveries (id, event_id, endpoint_id) \
             VALUES ($1, $2, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(event_id)
        .bind(endpoint_id)
        .execute(&mut **tx)
        .await?;
    }

    Ok(event_id)
}
