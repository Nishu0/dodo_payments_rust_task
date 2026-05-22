//! invoice crud + manual state transitions (void, uncollectible).
//! payment driven transitions live in the payments handler.

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    auth::AuthContext,
    error::ApiError,
    ids,
    invoice_state::{validate_transition, InvoiceStatus},
    outbox, ApiResult, AppState,
};

// ---------------------------------------------------------------------------
// response shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Invoice {
    pub id: String,
    pub customer_id: String,
    pub status: InvoiceStatus,
    pub currency: String,
    pub total_cents: i64,
    pub due_date: Option<NaiveDate>,
    pub line_items: Vec<LineItem>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct LineItem {
    pub id: String,
    pub position: i32,
    pub description: String,
    pub quantity: i32,
    pub unit_amount_cents: i64,
    pub subtotal_cents: i64,
}

#[derive(sqlx::FromRow)]
struct InvoiceRow {
    id: Uuid,
    customer_id: Uuid,
    status: String,
    currency: String,
    total_cents: i64,
    due_date: Option<NaiveDate>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct LineItemRow {
    id: Uuid,
    position: i32,
    description: String,
    quantity: i32,
    unit_amount_cents: i64,
}

fn render(row: InvoiceRow, items: Vec<LineItemRow>) -> Result<Invoice, ApiError> {
    let status = InvoiceStatus::from_db_str(&row.status).ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("unknown invoice status in db: {}", row.status))
    })?;
    let line_items = items
        .into_iter()
        .map(|li| LineItem {
            id: ids::encode(ids::LINE_ITEM, li.id),
            position: li.position,
            description: li.description,
            quantity: li.quantity,
            unit_amount_cents: li.unit_amount_cents,
            subtotal_cents: i64::from(li.quantity) * li.unit_amount_cents,
        })
        .collect();
    Ok(Invoice {
        id: ids::encode(ids::INVOICE, row.id),
        customer_id: ids::encode(ids::CUSTOMER, row.customer_id),
        status,
        currency: row.currency,
        total_cents: row.total_cents,
        due_date: row.due_date,
        line_items,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

async fn load_invoice(pool: &PgPool, id: Uuid, business_id: Uuid) -> ApiResult<Invoice> {
    let row: InvoiceRow = sqlx::query_as(
        "SELECT id, customer_id, status, currency, total_cents, due_date, created_at, updated_at \
         FROM invoices WHERE id = $1 AND business_id = $2",
    )
    .bind(id)
    .bind(business_id)
    .fetch_optional(pool)
    .await?
    .ok_or(ApiError::NotFound)?;

    let items: Vec<LineItemRow> = sqlx::query_as(
        "SELECT id, position, description, quantity, unit_amount_cents \
         FROM line_items WHERE invoice_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;

    render(row, items)
}

// ---------------------------------------------------------------------------
// create
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateRequest {
    pub customer_id: String,
    pub due_date: Option<NaiveDate>,
    pub line_items: Vec<CreateLineItem>,
}

#[derive(Debug, Deserialize)]
pub struct CreateLineItem {
    pub description: String,
    pub quantity: i32,
    pub unit_amount_cents: i64,
}

pub async fn create(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(req): Json<CreateRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<Invoice>)> {
    let customer_id = ids::parse(ids::CUSTOMER, &req.customer_id).ok_or(ApiError::BadRequest {
        code: "invalid_customer_id",
        message: "customer_id is not a valid prefixed id".into(),
        detail: None,
    })?;

    if req.line_items.is_empty() {
        return Err(ApiError::BadRequest {
            code: "invalid_line_items",
            message: "at least one line item is required".into(),
            detail: None,
        });
    }
    if req.line_items.len() > 250 {
        return Err(ApiError::BadRequest {
            code: "invalid_line_items",
            message: "no more than 250 line items per invoice".into(),
            detail: None,
        });
    }

    let mut total_cents: i64 = 0;
    for (idx, item) in req.line_items.iter().enumerate() {
        if item.description.trim().is_empty() {
            return Err(ApiError::BadRequest {
                code: "invalid_line_items",
                message: format!("line item {idx}: description must not be empty"),
                detail: None,
            });
        }
        if item.quantity <= 0 {
            return Err(ApiError::BadRequest {
                code: "invalid_line_items",
                message: format!("line item {idx}: quantity must be greater than zero"),
                detail: None,
            });
        }
        if item.unit_amount_cents < 0 {
            return Err(ApiError::BadRequest {
                code: "invalid_line_items",
                message: format!("line item {idx}: unit_amount_cents must be non negative"),
                detail: None,
            });
        }
        let subtotal = i64::from(item.quantity)
            .checked_mul(item.unit_amount_cents)
            .ok_or(ApiError::BadRequest {
                code: "amount_overflow",
                message: format!("line item {idx}: subtotal overflows i64"),
                detail: None,
            })?;
        total_cents = total_cents.checked_add(subtotal).ok_or(ApiError::BadRequest {
            code: "amount_overflow",
            message: "invoice total overflows i64".into(),
            detail: None,
        })?;
    }

    let mut tx = state.pool.begin().await?;

    let customer_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM customers WHERE id = $1 AND business_id = $2)",
    )
    .bind(customer_id)
    .bind(auth.business_id)
    .fetch_one(&mut *tx)
    .await?;
    if !customer_exists {
        return Err(ApiError::BadRequest {
            code: "customer_not_found",
            message: "customer does not exist for this business".into(),
            detail: None,
        });
    }

    let invoice_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO invoices (id, business_id, customer_id, status, currency, total_cents, due_date) \
         VALUES ($1, $2, $3, 'open', 'USD', $4, $5)",
    )
    .bind(invoice_id)
    .bind(auth.business_id)
    .bind(customer_id)
    .bind(total_cents)
    .bind(req.due_date)
    .execute(&mut *tx)
    .await?;

    for (pos, item) in req.line_items.iter().enumerate() {
        sqlx::query(
            "INSERT INTO line_items (id, invoice_id, position, description, quantity, unit_amount_cents) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(invoice_id)
        .bind(pos as i32)
        .bind(item.description.trim())
        .bind(item.quantity)
        .bind(item.unit_amount_cents)
        .execute(&mut *tx)
        .await?;
    }

    // emit invoice.created in the same tx as the inserts so the delivery
    // intent and the state change are atomic.
    let invoice_id_str = ids::encode(ids::INVOICE, invoice_id);
    outbox::emit(
        &mut tx,
        auth.business_id,
        "invoice.created",
        &serde_json::json!({
            "invoice_id": invoice_id_str,
            "customer_id": req.customer_id,
            "total_cents": total_cents,
            "currency": "USD",
            "status": "open",
            "due_date": req.due_date,
        }),
    )
    .await?;

    tx.commit().await?;

    let invoice = load_invoice(&state.pool, invoice_id, auth.business_id).await?;
    Ok((axum::http::StatusCode::CREATED, Json(invoice)))
}

// ---------------------------------------------------------------------------
// get
// ---------------------------------------------------------------------------

pub async fn get(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(id_str): Path<String>,
) -> ApiResult<Json<Invoice>> {
    let id = ids::parse(ids::INVOICE, &id_str).ok_or(ApiError::NotFound)?;
    let invoice = load_invoice(&state.pool, id, auth.business_id).await?;
    Ok(Json(invoice))
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<InvoiceStatus>,
    pub limit: Option<i64>,
    pub created_before: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub data: Vec<Invoice>,
    pub has_more: bool,
}

pub async fn list(
    auth: AuthContext,
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<ListResponse>> {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);

    let rows: Vec<InvoiceRow> = sqlx::query_as(
        "SELECT id, customer_id, status, currency, total_cents, due_date, created_at, updated_at \
         FROM invoices \
         WHERE business_id = $1 \
           AND ($2::text IS NULL OR status = $2) \
           AND ($3::timestamptz IS NULL OR created_at < $3) \
         ORDER BY created_at DESC, id DESC \
         LIMIT $4",
    )
    .bind(auth.business_id)
    .bind(q.status.map(|s| s.as_db_str().to_owned()))
    .bind(q.created_before)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;

    let has_more = rows.len() as i64 > limit;
    let truncated: Vec<InvoiceRow> = rows.into_iter().take(limit as usize).collect();

    let mut data = Vec::with_capacity(truncated.len());
    for row in truncated {
        let invoice_id = row.id;
        let items: Vec<LineItemRow> = sqlx::query_as(
            "SELECT id, position, description, quantity, unit_amount_cents \
             FROM line_items WHERE invoice_id = $1 ORDER BY position",
        )
        .bind(invoice_id)
        .fetch_all(&state.pool)
        .await?;
        data.push(render(row, items)?);
    }

    Ok(Json(ListResponse { data, has_more }))
}

// ---------------------------------------------------------------------------
// state transitions: void, uncollectible
// ---------------------------------------------------------------------------

pub async fn void(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(id_str): Path<String>,
) -> ApiResult<Json<Invoice>> {
    transition(state, auth, &id_str, InvoiceStatus::Void).await
}

pub async fn uncollectible(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(id_str): Path<String>,
) -> ApiResult<Json<Invoice>> {
    transition(state, auth, &id_str, InvoiceStatus::Uncollectible).await
}

async fn transition(
    state: AppState,
    auth: AuthContext,
    id_str: &str,
    target: InvoiceStatus,
) -> ApiResult<Json<Invoice>> {
    let id = ids::parse(ids::INVOICE, id_str).ok_or(ApiError::NotFound)?;

    let mut tx = state.pool.begin().await?;
    let current_status = lock_and_read_status(&mut tx, id, auth.business_id).await?;
    validate_transition(current_status, target)?;

    sqlx::query("UPDATE invoices SET status = $1, updated_at = now() WHERE id = $2")
        .bind(target.as_db_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    let invoice = load_invoice(&state.pool, id, auth.business_id).await?;
    Ok(Json(invoice))
}

/// `select ... for update` the invoice row by id and return its current
/// status. used by both manual transitions here and the payments flow.
pub(crate) async fn lock_and_read_status(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    business_id: Uuid,
) -> ApiResult<InvoiceStatus> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM invoices \
         WHERE id = $1 AND business_id = $2 \
         FOR UPDATE",
    )
    .bind(id)
    .bind(business_id)
    .fetch_optional(&mut **tx)
    .await?;

    let s = status.ok_or(ApiError::NotFound)?;
    InvoiceStatus::from_db_str(&s)
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("unknown invoice status in db: {s}")))
}
