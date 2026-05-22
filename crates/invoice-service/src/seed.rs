//! first boot seed: if no businesses exist, create one with an api key and
//! print the key to stderr exactly once so it can be picked up by the demo.

use anyhow::Result;
use sqlx::PgPool;
use uuid::Uuid;

use crate::api_key;

pub async fn bootstrap_if_empty(pool: &PgPool) -> Result<()> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM businesses)")
            .fetch_one(pool)
            .await?;

    if exists {
        tracing::info!("businesses already exist, skipping bootstrap seed");
        return Ok(());
    }

    let business_id = Uuid::now_v7();
    let key = api_key::generate();

    let mut tx = pool.begin().await?;

    sqlx::query("INSERT INTO businesses (id, name) VALUES ($1, $2)")
        .bind(business_id)
        .bind("demo business")
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "INSERT INTO api_keys (id, business_id, prefix, secret_hash) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(business_id)
    .bind(&key.prefix)
    .bind(&key.secret_hash[..])
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    let bar = "=".repeat(72);
    eprintln!("{bar}");
    eprintln!("seeded demo business: {business_id}");
    eprintln!("api key (shown once, save it):");
    eprintln!("    {}", key.full);
    eprintln!("try it:");
    eprintln!(
        "    curl -H 'authorization: bearer {}' http://localhost:8080/healthz",
        key.full
    );
    eprintln!("{bar}");

    Ok(())
}
