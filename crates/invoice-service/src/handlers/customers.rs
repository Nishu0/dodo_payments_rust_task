//! customer crud. all endpoints are business scoped via the auth extractor.

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{auth::AuthContext, error::ApiError, ids, ApiResult, AppState};

#[derive(Debug, Serialize)]
pub struct Customer {
    pub id: String,
    pub name: String,
    pub email: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Customer {
    fn from_row(row: CustomerRow) -> Self {
        Self {
            id: ids::encode(ids::CUSTOMER, row.id),
            name: row.name,
            email: row.email,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct CustomerRow {
    id: Uuid,
    name: String,
    email: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateRequest {
    pub name: String,
    pub email: String,
}

pub async fn create(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(req): Json<CreateRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<Customer>)> {
    let name = req.name.trim();
    let email = req.email.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest {
            code: "invalid_name",
            message: "name must not be empty".into(),
            detail: None,
        });
    }
    if name.len() > 255 {
        return Err(ApiError::BadRequest {
            code: "invalid_name",
            message: "name must be 255 characters or fewer".into(),
            detail: None,
        });
    }
    if email.is_empty() || !email.contains('@') || email.len() > 320 {
        return Err(ApiError::BadRequest {
            code: "invalid_email",
            message: "email is not a valid address".into(),
            detail: None,
        });
    }

    let id = Uuid::now_v7();
    let row: CustomerRow = sqlx::query_as(
        "INSERT INTO customers (id, business_id, name, email) \
         VALUES ($1, $2, $3, $4) \
         RETURNING id, name, email::text AS email, created_at, updated_at",
    )
    .bind(id)
    .bind(auth.business_id)
    .bind(name)
    .bind(email)
    .fetch_one(&state.pool)
    .await?;

    Ok((axum::http::StatusCode::CREATED, Json(Customer::from_row(row))))
}

pub async fn get(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(id_str): Path<String>,
) -> ApiResult<Json<Customer>> {
    let id = ids::parse(ids::CUSTOMER, &id_str).ok_or(ApiError::NotFound)?;

    let row: Option<CustomerRow> = sqlx::query_as(
        "SELECT id, name, email::text AS email, created_at, updated_at \
         FROM customers \
         WHERE id = $1 AND business_id = $2",
    )
    .bind(id)
    .bind(auth.business_id)
    .fetch_optional(&state.pool)
    .await?;

    Ok(Json(Customer::from_row(row.ok_or(ApiError::NotFound)?)))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub limit: Option<i64>,
    pub created_before: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub data: Vec<Customer>,
    pub has_more: bool,
}

pub async fn list(
    auth: AuthContext,
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<ListResponse>> {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);

    let rows: Vec<CustomerRow> = sqlx::query_as(
        "SELECT id, name, email::text AS email, created_at, updated_at \
         FROM customers \
         WHERE business_id = $1 \
           AND ($2::timestamptz IS NULL OR created_at < $2) \
         ORDER BY created_at DESC, id DESC \
         LIMIT $3",
    )
    .bind(auth.business_id)
    .bind(q.created_before)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;

    let has_more = rows.len() as i64 > limit;
    let data = rows
        .into_iter()
        .take(limit as usize)
        .map(Customer::from_row)
        .collect();

    Ok(Json(ListResponse { data, has_more }))
}
