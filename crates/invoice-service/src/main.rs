//! invoice service binary entrypoint.
//!
//! thin wrapper around the library crate: parse config, open the db pool,
//! apply migrations, wire the router, serve until sigint or sigterm.

use anyhow::Result;
use tracing::info;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

use invoice_service::{db, router, seed, webhooks, AppState, Config};

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    let config = Config::from_env()?;
    info!(bind = %config.bind_addr, "starting invoice service");

    let pool = db::connect(&config).await?;
    db::migrate(&pool).await?;

    if config.seed_demo_business {
        seed::bootstrap_if_empty(&pool).await?;
    }

    let state = AppState::new(pool.clone(), config.clone());

    webhooks::dispatcher::spawn(pool.clone());

    let app = router::build(state.clone());

    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;
    info!(addr = %config.bind_addr, "listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

fn init_tracing() {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,invoice_service=debug,sqlx=warn".into()),
        )
        .with(tracing_subscriber::fmt::layer().compact())
        .init();
}

async fn shutdown_signal() {
    use tokio::signal;

    let ctrl_c = async {
        signal::ctrl_c().await.expect("install ctrl-c handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("install sigterm handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("ctrl-c received, shutting down"),
        _ = terminate => info!("sigterm received, shutting down"),
    }
}
