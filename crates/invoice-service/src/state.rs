//! shared application state passed to every handler.

use std::sync::Arc;

use sqlx::PgPool;

use crate::Config;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub http: reqwest::Client,
}

impl AppState {
    pub fn new(pool: PgPool, config: Config) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.psp_timeout)
            .connect_timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("reqwest client builds with valid timeouts");

        Self {
            pool,
            config: Arc::new(config),
            http,
        }
    }
}
