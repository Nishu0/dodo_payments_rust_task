//! required test: idempotency.
//!
//! retrying with the same idempotency key and the same body returns the
//! cached response without a second psp call. retrying with the same key but
//! a different body returns 422.

mod common;

use std::{sync::atomic::Ordering, time::Duration};

use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn replay_with_same_key_and_body_returns_cached_response() {
    let pool = test_pool().await;
    let (_, key) = seed_business(&pool).await;
    let psp = start_mock_psp(PspBehavior::Success).await;
    let base = start_service(pool.clone(), psp.base_url.clone(), Duration::from_secs(5)).await;

    let client = reqwest::Client::new();
    let customer = create_customer(&client, &base, &key).await;
    let invoice = create_invoice(&client, &base, &key, &customer, 1_000).await;

    let idem_key = Uuid::now_v7().to_string();
    let body = json!({"card_token": "tok_success"});

    let resp1 = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", &idem_key)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp1.status().as_u16(), 200);
    let body1: Value = resp1.json().await.unwrap();
    assert_eq!(body1["status"], "succeeded");

    let calls_after_first = psp.call_count.load(Ordering::Relaxed);
    assert_eq!(calls_after_first, 1);

    // replay with identical key + body
    let resp2 = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", &idem_key)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status().as_u16(), 200);
    let body2: Value = resp2.json().await.unwrap();

    assert_eq!(body1, body2, "replay must return identical response body");
    assert_eq!(
        psp.call_count.load(Ordering::Relaxed),
        1,
        "psp must not be called twice on idempotent replay"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn same_key_different_body_is_rejected_with_422() {
    let pool = test_pool().await;
    let (_, key) = seed_business(&pool).await;
    let psp = start_mock_psp(PspBehavior::Success).await;
    let base = start_service(pool.clone(), psp.base_url.clone(), Duration::from_secs(5)).await;

    let client = reqwest::Client::new();
    let customer = create_customer(&client, &base, &key).await;
    let invoice = create_invoice(&client, &base, &key, &customer, 1_000).await;

    let idem_key = Uuid::now_v7().to_string();

    let first = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", &idem_key)
        .json(&json!({"card_token": "tok_success"}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status().as_u16(), 200);

    let second = client
        .post(format!("{base}/v1/invoices/{invoice}/pay"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Idempotency-Key", &idem_key)
        .json(&json!({"card_token": "tok_card_declined"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        second.status().as_u16(),
        422,
        "same key with different body must return 422"
    );
    let body: Value = second.json().await.unwrap();
    assert_eq!(body["code"], "idempotency_key_reuse");
}
