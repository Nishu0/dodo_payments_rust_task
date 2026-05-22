//! webhook dispatcher worker.
//!
//! runs as a tokio task spawned from main. polls `webhook_deliveries` for
//! pending rows whose `next_attempt_at <= now()`, claims one with
//! `for update skip locked` (so we can scale to multiple workers), POSTs
//! the signed body, records the outcome.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::{backoff, signer};

/// poll interval when the queue is empty. when work is found we loop without
/// sleeping until the queue is drained.
const IDLE_POLL: Duration = Duration::from_secs(2);

/// per attempt http timeouts.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

pub fn spawn(pool: PgPool) {
    tokio::spawn(async move {
        run(pool).await;
    });
}

async fn run(pool: PgPool) {
    let http = match Client::builder()
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            tracing::error!(error = ?err, "could not build webhook http client");
            return;
        }
    };

    tracing::info!("webhook dispatcher started");

    loop {
        match drain_once(&pool, &http).await {
            Ok(true) => continue, // had work, look for more immediately
            Ok(false) => tokio::time::sleep(IDLE_POLL).await,
            Err(err) => {
                tracing::warn!(error = ?err, "dispatcher loop error, backing off");
                tokio::time::sleep(IDLE_POLL).await;
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct ClaimedDelivery {
    delivery_id: Uuid,
    event_id: Uuid,
    endpoint_id: Uuid,
    attempts: i32,
}

struct Job {
    delivery_id: Uuid,
    attempts_completed: i32,
    url: String,
    signing_secret: Vec<u8>,
    body: Vec<u8>,
}

/// returns `ok(true)` if a delivery was processed (caller should loop), `ok(false)`
/// if the queue was empty.
async fn drain_once(pool: &PgPool, http: &Client) -> Result<bool, sqlx::Error> {
    let job = match claim(pool).await? {
        Some(j) => j,
        None => return Ok(false),
    };

    let outcome = dispatch(http, &job).await;
    record(pool, &job, outcome).await?;
    Ok(true)
}

/// claim one due delivery and bump its `next_attempt_at` forward as a soft
/// lease so a crash before recording does not block the row forever.
async fn claim(pool: &PgPool) -> Result<Option<Job>, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let claimed: Option<ClaimedDelivery> = sqlx::query_as(
        "SELECT id AS delivery_id, event_id, endpoint_id, attempts \
         FROM webhook_deliveries \
         WHERE status = 'pending' AND next_attempt_at <= now() \
         ORDER BY next_attempt_at \
         LIMIT 1 \
         FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;

    let Some(claimed) = claimed else {
        tx.commit().await?;
        return Ok(None);
    };

    // push next_attempt_at out so concurrent workers do not pick the same row
    // even if this dispatcher gets stuck. covers the case where we crash
    // between commit and `record`.
    sqlx::query(
        "UPDATE webhook_deliveries \
         SET next_attempt_at = now() + interval '5 minutes' \
         WHERE id = $1",
    )
    .bind(claimed.delivery_id)
    .execute(&mut *tx)
    .await?;

    let url_secret: (String, Vec<u8>) = sqlx::query_as(
        "SELECT e.url, e.signing_secret \
         FROM webhook_endpoints e \
         WHERE e.id = $1",
    )
    .bind(claimed.endpoint_id)
    .fetch_one(&mut *tx)
    .await?;

    let payload_row: (Value, String) = sqlx::query_as(
        "SELECT payload, event_type FROM webhook_events WHERE id = $1",
    )
    .bind(claimed.event_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    let envelope = serde_json::json!({
        "type": payload_row.1,
        "data": payload_row.0,
    });
    let body = serde_json::to_vec(&envelope)
        .unwrap_or_else(|_| b"{\"type\":\"unknown\"}".to_vec());

    Ok(Some(Job {
        delivery_id: claimed.delivery_id,
        attempts_completed: claimed.attempts,
        url: url_secret.0,
        signing_secret: url_secret.1,
        body,
    }))
}

enum Outcome {
    Success { status_code: u16 },
    Failure { status_code: Option<u16>, error: String },
}

async fn dispatch(http: &Client, job: &Job) -> Outcome {
    let ts = Utc::now().timestamp();
    let signature = signer::sign(&job.signing_secret, ts, &job.body);
    let header = signer::header_value(ts, &signature);

    let request = http
        .post(&job.url)
        .header("Content-Type", "application/json")
        .header("Dodo-Signature", header)
        .body(job.body.clone());

    match request.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                Outcome::Success { status_code: status }
            } else {
                let body_preview = resp.text().await.unwrap_or_default();
                let trimmed: String = body_preview.chars().take(500).collect();
                Outcome::Failure {
                    status_code: Some(status),
                    error: format!("non 2xx: {trimmed}"),
                }
            }
        }
        Err(err) => Outcome::Failure {
            status_code: None,
            error: err.to_string(),
        },
    }
}

async fn record(pool: &PgPool, job: &Job, outcome: Outcome) -> Result<(), sqlx::Error> {
    let new_attempts = job.attempts_completed + 1;
    match outcome {
        Outcome::Success { status_code } => {
            sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = 'succeeded', \
                     attempts = $1, \
                     last_status_code = $2, \
                     last_error = NULL, \
                     delivered_at = now() \
                 WHERE id = $3",
            )
            .bind(new_attempts)
            .bind(status_code as i32)
            .bind(job.delivery_id)
            .execute(pool)
            .await?;
            tracing::info!(
                delivery_id = %job.delivery_id,
                status_code,
                attempts = new_attempts,
                "webhook delivered"
            );
        }
        Outcome::Failure { status_code, error } => {
            let exhausted = backoff::is_exhausted(new_attempts);
            let status_label = if exhausted { "exhausted" } else { "pending" };
            let next_at: Option<DateTime<Utc>> = if exhausted {
                None
            } else {
                backoff::delay_before_next(new_attempts).map(|d| {
                    Utc::now() + chrono::Duration::from_std(d).unwrap_or_default()
                })
            };

            sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = $1, \
                     attempts = $2, \
                     last_status_code = $3, \
                     last_error = $4, \
                     next_attempt_at = COALESCE($5, next_attempt_at) \
                 WHERE id = $6",
            )
            .bind(status_label)
            .bind(new_attempts)
            .bind(status_code.map(|s| s as i32))
            .bind(&error)
            .bind(next_at)
            .bind(job.delivery_id)
            .execute(pool)
            .await?;
            tracing::warn!(
                delivery_id = %job.delivery_id,
                attempts = new_attempts,
                exhausted,
                error = %error,
                "webhook delivery failed"
            );
        }
    }
    Ok(())
}
