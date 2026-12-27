use axum::{extract::State, routing::get, Json, Router};
use chrono::Utc;

use super::refresh::{index_quotes, IndexQuote};
use crate::{auth::AuthUser, error::AppResult, returns::market_day, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new().route("/market/indices", get(indices))
}

/// Day change always; 30d and YTD fill in as `index_daily` accumulates closes.
async fn indices(State(state): State<AppState>, _user: AuthUser) -> AppResult<Json<Vec<IndexQuote>>> {
    Ok(Json(index_quotes(&state.db, market_day(Utc::now())).await?))
}

