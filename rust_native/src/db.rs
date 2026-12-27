use std::time::Duration;
use sqlx::{postgres::PgPoolOptions, PgPool};

pub async fn init_db(database_url: &str) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(30))
        .connect(database_url)
        .await?;
    Ok(pool)
}

/// Migrations are append only. Never modify existing migration files, add a new file.
pub async fn migrate_db(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("../server/migrations").run(pool).await?;
    Ok(())
}

