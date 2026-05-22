//! required test: concurrent /pay requests for the same invoice.
//!
//! fires N concurrent requests at the same invoice and asserts that
//!   1. exactly one succeeds (status 200, status=succeeded in body),
//!   2. the rest get 409 conflict,
//!   3. the psp is called at most once (no double charging),
//!   4. the invoice ends in `paid` state.

mod common;

use std::{
    sync::atomic::Ordering,
    time::Duration,
};

use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_pay_requests_charge_invoice_at_most_once() {
    let pool = test_pool().await;
    let (_, api_key) = seed_business(&pool).await;
    let psp = start_mock_psp(PspBehavior::Success).await;
    let base = start_service(pool.clone(), psp.base_url.clone(), Duration::from_secs(5)).await;

    let client = reqwest::Client::new();
    let customer = create_customer(&client, &base, &api_key).await;
    let invoice = create_invoice(&client, &base, &api_key, &customer, 1_000).await;

    let n: usize = 10;
    let mut tasks = Vec::with_capacity(n);
    for _ in 0..n {
        let client = client.clone();
        let base = base.clone();
        let key = api_key.clone();
        let invoice = invoice.clone();
        tasks.push(tokio::spawn(async move {
            let resp = client
                .post(format!("{base}/v1/invoices/{invoice}/pay"))
                .header("Authorization", format!("Bearer {key}"))
                .header("Idempotency-Key", Uuid::now_v7().to_string())
                .json(&json!({"card_token": "tok_success"}))
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            let body: Value = resp.json().await.unwrap();
            (status, body)
        }));
    }

    let mut results = Vec::with_capacity(n);
    for task in tasks {
        results.push(task.await.unwrap());
    }

    let succeeded = results
        .iter()
        .filter(|(s, b)| *s == 200 && b["status"] == "succeeded")
        .count();
    let conflicts = results.iter().filter(|(s, _)| *s == 409).count();

    assert_eq!(succeeded, 1, "expected exactly one /pay to succeed, results: {results:#?}");
    assert_eq!(
        succeeded + conflicts,
        n,
        "every response must be either success or 409: {results:#?}"
    );

    let psp_calls = psp.call_count.load(Ordering::Relaxed);
    assert!(
        psp_calls <= 1,
        "psp was called {psp_calls} times; design requires <= 1 charge per invoice"
    );

    let invoice_view = get_invoice(&client, &base, &api_key, &invoice).await;
    assert_eq!(invoice_view["status"], "paid", "final invoice state must be paid");
}
