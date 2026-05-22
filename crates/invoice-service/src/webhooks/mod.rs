//! webhook delivery: signing, backoff, dispatcher worker.
//!
//! the api path writes to `webhook_events` + `webhook_deliveries` via
//! `outbox::emit`. this module is the consumer side: a background tokio
//! task that drains the `webhook_deliveries` queue with signed http calls
//! and exponential backoff. see design.md §4.

pub mod backoff;
pub mod dispatcher;
pub mod signer;
