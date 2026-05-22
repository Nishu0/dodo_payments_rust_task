//! required test: psp failure does not corrupt invoice state.
//!
//! when the psp hangs past our timeout, or returns 500, the endpoint must
//! return 202 with status=pending, and the invoice must stay open. the
//! reconciler is what eventually resolves the attempt; what this test
//! guards is that the endpoint does not block and the state machine does
//! not move forward.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn psp_timeout_returns_202_and_invoice_stays_open() {
    let pool = test_pool().await;
    let (_, key) = seed_business(&pool).await;
    let psp = start_mock_psp(PspBehavior::HangIndefinitely).await;
    // tight psp timeout so the test does not actually wait the mock's 120s
    let base = start_service(pool.clone(), psp.base_url.clone(), Duration::from_secs(1)).await;

    let client = reqwest::Client::new();
    let customer = create_customer(&client, &base, &key).await;
    let invoice = create_invoice(&client, &base, &key, &customer, 1_000).await;

    let resp = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", Uuid::now_v7().to_string())
        .json(&json!({"card_token": "tok_timeout"}))
        .send()
        .await
        .expect("post pay");

    assert_eq!(
        resp.status().as_u16(),
        202,
        "psp timeout must produce 202 accepted, not block the api"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "pending");

    let invoice_view = get_invoice(&client, &base, &key, &invoice).await;
    assert_eq!(
        invoice_view["status"], "open",
        "invoice must remain open while psp outcome is unknown"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn psp_5xx_returns_202_and_invoice_stays_open() {
    let pool = test_pool().await;
    let (_, key) = seed_business(&pool).await;
    let psp = start_mock_psp(PspBehavior::HttpError500).await;
    let base = start_service(pool.clone(), psp.base_url.clone(), Duration::from_secs(5)).await;

    let client = reqwest::Client::new();
    let customer = create_customer(&client, &base, &key).await;
    let invoice = create_invoice(&client, &base, &key, &customer, 1_000).await;

    let resp = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", Uuid::now_v7().to_string())
        .json(&json!({"card_token": "tok_anything"}))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 202);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "pending");

    let invoice_view = get_invoice(&client, &base, &key, &invoice).await;
    assert_eq!(invoice_view["status"], "open");
}
