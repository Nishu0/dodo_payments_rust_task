//! payment processor http client.
//!
//! shape: one `charge` call that returns a `chargeoutcome`. the outcome is
//! deliberately three valued, not two:
//!
//!   succeeded { psp_ref }   -> we know the charge happened
//!   declined  { code }      -> we know it did not (insufficient_funds, card_declined, ...)
//!   unknown   { reason }    -> we do *not* know (timeout, network error, 5xx, unparseable)
//!
//! the third case is the whole point of the design. when we do not know, we
//! leave the payment_attempt as pending and let the reconciler ask the psp
//! again using the same idempotency key. see design.md §3 (b) and (c).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct PspClient {
    http: reqwest::Client,
    base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChargeOutcome {
    Succeeded { psp_ref: String },
    Declined { code: String },
    Unknown { reason: String },
}

#[derive(Debug, Serialize)]
struct ChargeRequest<'a> {
    amount_cents: i64,
    currency: &'static str,
    card_token: &'a str,
}

#[derive(Debug, Deserialize)]
struct ChargeResponse {
    status: String,
    psp_ref: Option<String>,
    code: Option<String>,
}

impl PspClient {
    pub fn new(http: reqwest::Client, base_url: String) -> Self {
        Self { http, base_url }
    }

    pub async fn charge(
        &self,
        amount_cents: i64,
        card_token: &str,
        idempotency_key: Uuid,
    ) -> ChargeOutcome {
        let url = format!("{}/v1/charges", self.base_url.trim_end_matches('/'));
        let body = ChargeRequest {
            amount_cents,
            currency: "USD",
            card_token,
        };

        let response = match self
            .http
            .post(&url)
            .header("Idempotency-Key", idempotency_key.to_string())
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) if err.is_timeout() => {
                tracing::warn!(error = ?err, "psp request timed out");
                return ChargeOutcome::Unknown { reason: "psp_timeout".into() };
            }
            Err(err) if err.is_connect() => {
                tracing::warn!(error = ?err, "psp connect failed");
                return ChargeOutcome::Unknown { reason: "psp_unreachable".into() };
            }
            Err(err) => {
                tracing::warn!(error = ?err, "psp request errored");
                return ChargeOutcome::Unknown { reason: "psp_request_error".into() };
            }
        };

        let status = response.status();
        if !status.is_success() {
            tracing::warn!(status = %status, "psp returned non 2xx");
            return ChargeOutcome::Unknown {
                reason: format!("psp_status_{}", status.as_u16()),
            };
        }

        let parsed: ChargeResponse = match response.json().await {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(error = ?err, "could not parse psp response");
                return ChargeOutcome::Unknown { reason: "psp_unparseable".into() };
            }
        };

        match parsed.status.as_str() {
            "succeeded" => match parsed.psp_ref {
                Some(r) => ChargeOutcome::Succeeded { psp_ref: r },
                None => ChargeOutcome::Unknown {
                    reason: "psp_missing_ref".into(),
                },
            },
            "failed" => ChargeOutcome::Declined {
                code: parsed.code.unwrap_or_else(|| "unknown".into()),
            },
            other => ChargeOutcome::Unknown {
                reason: format!("psp_unknown_status_{other}"),
            },
        }
    }
}
