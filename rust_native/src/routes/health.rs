use axum::{extract::State, Json};
use serde::Serialize;

use crate::{error::AppResult, state::AppState};

#[derive(Serialize)]
pub struct Health {
    status: &'static str, 
    db: &'static str,
    version: &'static str,
}

/// Returns 200 only if Postgres answers, so Railway health checks catch a dead DB.
pub async fn health(State(state): State<AppState>) -> AppResult<Json<Health>> {
    sqlx::query("SELECT 1").execute(&state.db).await?;
    Ok(Json(Health {
        status: "ok",
        db: "ok",
        version: env!("CARGO_PKG_VERSION"),
    }))
}

