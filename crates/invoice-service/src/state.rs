//! shared application state passed to every handler.

use std::{sync::Arc, time::Duration};

use sqlx::PgPool;

use crate::{psp::PspClient, Config};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub psp: PspClient,
}

impl AppState {
    pub fn new(pool: PgPool, config: Config) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.psp_timeout)
            .connect_timeout(Duration::from_secs(2))
            .build()
            .expect("reqwest client builds with valid timeouts");
        let psp = PspClient::new(http, config.psp_base_url.clone());

        Self {
            pool,
            config: Arc::new(config),
            psp,
        }
    }
}
