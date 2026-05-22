//! `POST /v1/invoices/{id}/pay`.
//!
//! this is the hottest path in the service. the flow, mapped to design.md §3:
//!
//!   1. require an idempotency key header. parse + body validate.
//!   2. reserve the idempotency row (its own tx). replay / in flight / 422
//!      paths short circuit here.
//!   3. tx_a: `select ... for update` the invoice row, validate it is open
//!      and has no in flight attempt, insert a pending payment_attempt,
//!      commit. the row lock is held only for the length of this tx, never
//!      across the psp http call.
//!   4. call the psp with attempt id as the psp side idempotency key.
//!   5. tx_b: based on the outcome, advance the payment_attempt and
//!      (if succeeded) the invoice, and emit the outbox webhook event in
//!      the same tx. on unknown, leave the attempt pending for the
//!      reconciler.
//!   6. record the response on the idempotency row.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    auth::AuthContext,
    error::ApiError,
    handlers::invoices::lock_and_read_status,
    idempotency::{self, Resolution},
    ids,
    invoice_state::{validate_transition, InvoiceStatus},
    outbox,
    psp::ChargeOutcome,
    AppState,
};

#[derive(Debug, Deserialize)]
struct PayRequest {
    card_token: String,
}

#[derive(Debug, Serialize)]
struct PaymentAttemptResponse {
    id: String,
    invoice_id: String,
    status: &'static str,
    amount_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    psp_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

pub async fn pay(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(invoice_id_str): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let idem_key = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError::BadRequest {
            code: "missing_idempotency_key",
            message: "Idempotency-Key header is required for this endpoint".into(),
            detail: None,
        })?
        .to_owned();
    if idem_key.is_empty() || idem_key.len() > 255 {
        return Err(ApiError::BadRequest {
            code: "invalid_idempotency_key",
            message: "Idempotency-Key must be 1 to 255 characters".into(),
            detail: None,
        });
    }

    let invoice_id = ids::parse(ids::INVOICE, &invoice_id_str).ok_or(ApiError::NotFound)?;

    let request_hash: [u8; 32] = Sha256::digest(&body).into();

    let path = format!("/v1/invoices/{invoice_id_str}/pay");

    // step 1: idempotency reservation (own tx).
    match idempotency::reserve_or_replay(
        &state.pool,
        auth.business_id,
        &idem_key,
        "POST",
        &path,
        &request_hash,
    )
    .await?
    {
        Resolution::Replay { status_code, body } => {
            return Ok((
                StatusCode::from_u16(status_code).unwrap_or(StatusCode::OK),
                Json(body),
            ));
        }
        Resolution::InFlight => {
            return Err(ApiError::Conflict {
                code: "idempotent_request_in_progress",
                message: "an in flight request with the same idempotency key already exists, try again shortly".into(),
                detail: None,
            });
        }
        Resolution::Reserved => {}
    }

    // step 2: do the actual payment work. capture any error so we can also
    // cache it on the idempotency row.
    let payment_result = perform_payment(&state, auth, invoice_id, &invoice_id_str, &body).await;

    // step 3: record completion (best effort). 5xx errors do not get cached
    // since they may be transient.
    let (status, response_body): (StatusCode, Value) = match &payment_result {
        Ok((s, b)) => (*s, b.clone()),
        Err(err) => {
            let (status, error_body) = err.preview_response();
            let body_value = serde_json::to_value(&error_body)
                .unwrap_or_else(|_| json!({ "code": error_body.code }));
            (status, body_value)
        }
    };

    if status.as_u16() < 500 {
        if let Err(err) = idempotency::record_completion(
            &state.pool,
            auth.business_id,
            &idem_key,
            status.as_u16(),
            &response_body,
        )
        .await
        {
            tracing::warn!(error = ?err, "failed to cache idempotent response");
        }
    }

    payment_result.map(|(s, b)| (s, Json(b)))
}

async fn perform_payment(
    state: &AppState,
    auth: AuthContext,
    invoice_id: Uuid,
    invoice_id_str: &str,
    body_bytes: &Bytes,
) -> Result<(StatusCode, Value), ApiError> {
    let req: PayRequest = serde_json::from_slice(body_bytes).map_err(|e| ApiError::BadRequest {
        code: "invalid_json",
        message: format!("invalid request body: {e}"),
        detail: None,
    })?;
    if req.card_token.trim().is_empty() {
        return Err(ApiError::BadRequest {
            code: "invalid_card_token",
            message: "card_token must not be empty".into(),
            detail: None,
        });
    }

    // tx a: lock + sanity + reserve a pending attempt.
    let (attempt_id, amount_cents) = reserve_attempt(state, auth, invoice_id).await?;

    let attempt_id_str = ids::encode(ids::PAYMENT_ATTEMPT, attempt_id);

    // call the psp outside any tx.
    let outcome = state
        .psp
        .charge(amount_cents, &req.card_token, attempt_id)
        .await;

    // tx b: finalize state + emit outbox.
    let mut tx = state.pool.begin().await?;
    let (status, resp) = match outcome {
        ChargeOutcome::Succeeded { psp_ref } => {
            sqlx::query(
                "UPDATE payment_attempts \
                 SET status = 'succeeded', psp_ref = $1, updated_at = now() \
                 WHERE id = $2",
            )
            .bind(&psp_ref)
            .bind(attempt_id)
            .execute(&mut *tx)
            .await?;

            // sanity: re lock invoice and validate transition before flipping.
            let current = lock_and_read_status(&mut tx, invoice_id, auth.business_id).await?;
            validate_transition(current, InvoiceStatus::Paid)?;

            sqlx::query(
                "UPDATE invoices SET status = 'paid', updated_at = now() WHERE id = $1",
            )
            .bind(invoice_id)
            .execute(&mut *tx)
            .await?;

            outbox::emit(
                &mut tx,
                auth.business_id,
                "invoice.paid",
                &json!({
                    "invoice_id": invoice_id_str,
                    "payment_attempt_id": attempt_id_str,
                    "amount_cents": amount_cents,
                    "psp_ref": psp_ref,
                }),
            )
            .await?;

            let body = serde_json::to_value(PaymentAttemptResponse {
                id: attempt_id_str.clone(),
                invoice_id: invoice_id_str.to_owned(),
                status: "succeeded",
                amount_cents,
                psp_ref: Some(psp_ref),
                error_code: None,
                reason: None,
            })
            .unwrap();
            (StatusCode::OK, body)
        }
        ChargeOutcome::Declined { code } => {
            sqlx::query(
                "UPDATE payment_attempts \
                 SET status = 'failed', error_code = $1, updated_at = now() \
                 WHERE id = $2",
            )
            .bind(&code)
            .bind(attempt_id)
            .execute(&mut *tx)
            .await?;

            outbox::emit(
                &mut tx,
                auth.business_id,
                "invoice.payment_failed",
                &json!({
                    "invoice_id": invoice_id_str,
                    "payment_attempt_id": attempt_id_str,
                    "error_code": code,
                }),
            )
            .await?;

            let body = serde_json::to_value(PaymentAttemptResponse {
                id: attempt_id_str.clone(),
                invoice_id: invoice_id_str.to_owned(),
                status: "failed",
                amount_cents,
                psp_ref: None,
                error_code: Some(code),
                reason: None,
            })
            .unwrap();
            (StatusCode::OK, body)
        }
        ChargeOutcome::Unknown { reason } => {
            tracing::warn!(
                payment_attempt_id = %attempt_id,
                reason = %reason,
                "psp outcome unknown, leaving attempt pending for the reconciler"
            );
            let body = serde_json::to_value(PaymentAttemptResponse {
                id: attempt_id_str.clone(),
                invoice_id: invoice_id_str.to_owned(),
                status: "pending",
                amount_cents,
                psp_ref: None,
                error_code: None,
                reason: Some(reason),
            })
            .unwrap();
            (StatusCode::ACCEPTED, body)
        }
    };

    tx.commit().await?;
    Ok((status, resp))
}

/// open a tx, lock the invoice row, validate it is open and has no in flight
/// attempt, insert a fresh `pending` payment_attempt, and commit. returns
/// `(attempt_id, amount_cents)` on success.
async fn reserve_attempt(
    state: &AppState,
    auth: AuthContext,
    invoice_id: Uuid,
) -> Result<(Uuid, i64), ApiError> {
    let mut tx = state.pool.begin().await?;

    let status = lock_and_read_status(&mut tx, invoice_id, auth.business_id).await?;
    match status {
        InvoiceStatus::Open => {}
        InvoiceStatus::Paid => {
            return Err(ApiError::Conflict {
                code: "invoice_already_paid",
                message: "invoice is already paid".into(),
                detail: None,
            });
        }
        InvoiceStatus::Void | InvoiceStatus::Uncollectible => {
            return Err(ApiError::Conflict {
                code: "invoice_not_payable",
                message: format!("invoice is in state {} and cannot be paid", status.as_db_str()),
                detail: None,
            });
        }
    }

    let pending_attempt_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payment_attempts \
         WHERE invoice_id = $1 AND status = 'pending' \
         LIMIT 1",
    )
    .bind(invoice_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(existing) = pending_attempt_id {
        return Err(ApiError::Conflict {
            code: "payment_in_progress",
            message: "a payment attempt is already in progress for this invoice".into(),
            detail: Some(json!({
                "payment_attempt_id": ids::encode(ids::PAYMENT_ATTEMPT, existing)
            })),
        });
    }

    let amount_cents: i64 =
        sqlx::query_scalar("SELECT total_cents FROM invoices WHERE id = $1")
            .bind(invoice_id)
            .fetch_one(&mut *tx)
            .await?;

    let attempt_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payment_attempts (id, invoice_id, idempotency_key, amount_cents, status) \
         VALUES ($1, $2, $3, $4, 'pending')",
    )
    .bind(attempt_id)
    .bind(invoice_id)
    .bind(attempt_id.to_string())
    .bind(amount_cents)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((attempt_id, amount_cents))
}
