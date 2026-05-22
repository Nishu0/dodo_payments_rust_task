//! shared test harness.
//!
//! every integration test spins up:
//!   1. a connection to postgres (DATABASE_URL or local default).
//!   2. an in process mock psp on a random port with configurable behaviour.
//!   3. the invoice service bound to a random port and pointed at the mock psp.
//!
//! tests isolate themselves by creating a fresh business + api key per test,
//! so they share a database safely.

#![allow(dead_code)]

use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{extract::State, routing::post, Json, Router};
use invoice_service::{api_key, router, AppState, Config};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tokio::net::TcpListener;
use uuid::Uuid;

pub fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://dodo:dodo_dev_password@localhost:5432/dodo_payments".into())
}

pub async fn test_pool() -> PgPool {
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&database_url())
        .await
        .expect("connect to test postgres");
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply migrations");
    pool
}

pub async fn seed_business(pool: &PgPool) -> (Uuid, String) {
    let business_id = Uuid::now_v7();
    sqlx::query("INSERT INTO businesses (id, name) VALUES ($1, $2)")
        .bind(business_id)
        .bind(format!("test_{business_id}"))
        .execute(pool)
        .await
        .expect("insert business");

    let generated = api_key::generate();
    sqlx::query(
        "INSERT INTO api_keys (id, business_id, prefix, secret_hash) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(business_id)
    .bind(&generated.prefix)
    .bind(&generated.secret_hash[..])
    .execute(pool)
    .await
    .expect("insert api key");

    (business_id, generated.full)
}

#[derive(Clone, Copy)]
pub enum PspBehavior {
    Success,
    Declined,
    /// hangs longer than the invoice service's psp_timeout, exercising the
    /// "we do not know" branch.
    HangIndefinitely,
    /// returns 500 immediately.
    HttpError500,
}

#[derive(Clone)]
pub struct MockPsp {
    pub base_url: String,
    pub call_count: Arc<AtomicU32>,
}

pub async fn start_mock_psp(behavior: PspBehavior) -> MockPsp {
    let call_count = Arc::new(AtomicU32::new(0));
    let state = (behavior, call_count.clone());

    let app = Router::new()
        .route("/v1/charges", post(handle_charge))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    MockPsp { base_url, call_count }
}

#[derive(Deserialize)]
struct ChargeReq {
    amount_cents: i64,
    currency: String,
    card_token: String,
}

async fn handle_charge(
    State((behavior, count)): State<(PspBehavior, Arc<AtomicU32>)>,
    Json(_req): Json<ChargeReq>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    count.fetch_add(1, Ordering::Relaxed);

    match behavior {
        PspBehavior::Success => {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(Json(json!({
                "status": "succeeded",
                "psp_ref": format!("ch_{}", Uuid::now_v7()),
            })))
        }
        PspBehavior::Declined => {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(Json(json!({
                "status": "failed",
                "code": "card_declined",
            })))
        }
        PspBehavior::HangIndefinitely => {
            tokio::time::sleep(Duration::from_secs(120)).await;
            Ok(Json(json!({"status":"succeeded","psp_ref":"ch_unreachable"})))
        }
        PspBehavior::HttpError500 => {
            Err((axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom".into()))
        }
    }
}

pub async fn start_service(pool: PgPool, psp_url: String, psp_timeout: Duration) -> String {
    let config = Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_url: database_url(),
        psp_base_url: psp_url,
        psp_timeout,
        max_db_connections: 10,
        seed_demo_business: false,
    };
    let state = AppState::new(pool, config);
    let app = router::build(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    format!("http://{addr}")
}

pub async fn create_customer(client: &reqwest::Client, base: &str, key: &str) -> String {
    let resp = client
        .post(format!("{base}/v1/customers"))
        .header("Authorization", format!("Bearer {key}"))
        .json(&json!({"name": "test customer", "email": format!("t+{}@example.test", Uuid::now_v7())}))
        .send()
        .await
        .expect("post customer");
    assert_eq!(
        resp.status().as_u16(),
        201,
        "expected 201, got {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );
    let body: Value = resp.json().await.unwrap();
    body["id"].as_str().unwrap().to_owned()
}

pub async fn create_invoice(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    customer_id: &str,
    unit_amount_cents: i64,
) -> String {
    let resp = client
        .post(format!("{base}/v1/invoices"))
        .header("Authorization", format!("Bearer {key}"))
        .json(&json!({
            "customer_id": customer_id,
            "line_items": [{
                "description": "widget",
                "quantity": 1,
                "unit_amount_cents": unit_amount_cents,
            }],
        }))
        .send()
        .await
        .expect("post invoice");
    assert_eq!(
        resp.status().as_u16(),
        201,
        "expected 201, got {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );
    let body: Value = resp.json().await.unwrap();
    body["id"].as_str().unwrap().to_owned()
}

pub async fn get_invoice(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    invoice_id: &str,
) -> Value {
    let resp = client
        .get(format!("{base}/v1/invoices/{invoice_id}"))
        .header("Authorization", format!("Bearer {key}"))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "get invoice failed: {}", resp.status());
    resp.json().await.unwrap()
}
