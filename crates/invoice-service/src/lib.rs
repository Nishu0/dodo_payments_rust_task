//! invoice and payment service library crate.
//!
//! all real logic lives here so the binary stays thin and integration
//! tests can spin up the app in process.

pub mod api_key;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod handlers;
pub mod idempotency;
pub mod ids;
pub mod invoice_state;
pub mod outbox;
pub mod psp;
pub mod router;
pub mod seed;
pub mod state;
pub mod webhooks;

pub use config::Config;
pub use error::{ApiError, ApiResult};
pub use state::AppState;
