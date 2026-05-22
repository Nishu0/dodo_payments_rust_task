//! env driven configuration. no config files. everything comes from env vars
//! so it works identically inside docker compose and in `cargo run`.

use std::{env, net::SocketAddr, time::Duration};

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: String,
    pub psp_base_url: String,
    pub psp_timeout: Duration,
    pub max_db_connections: u32,
    pub seed_demo_business: bool,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let bind_addr: SocketAddr = env_or("INVOICE_SERVICE_BIND_ADDR", "0.0.0.0:8080")
            .parse()
            .context("INVOICE_SERVICE_BIND_ADDR must be host:port")?;

        let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;

        let psp_base_url = env_or("PSP_BASE_URL", "http://localhost:8081");

        let psp_timeout_ms: u64 = env_or("PSP_TIMEOUT_MS", "10000")
            .parse()
            .context("PSP_TIMEOUT_MS must be a positive integer in milliseconds")?;

        let max_db_connections: u32 = env_or("DB_MAX_CONNECTIONS", "20")
            .parse()
            .context("DB_MAX_CONNECTIONS must be a positive integer")?;

        let seed_demo_business = env_bool("SEED_DEMO_BUSINESS", true);

        Ok(Self {
            bind_addr,
            database_url,
            psp_base_url,
            psp_timeout: Duration::from_millis(psp_timeout_ms),
            max_db_connections,
            seed_demo_business,
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key).as_deref() {
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes") => true,
        Ok("0") | Ok("false") | Ok("FALSE") | Ok("no") => false,
        _ => default,
    }
}
