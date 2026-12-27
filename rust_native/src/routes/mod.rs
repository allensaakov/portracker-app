use axum::{routing::get, Router};
use tower_http::trace::TraceLayer;

use crate::state::AppState;

mod health;
mod performance;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health::health))
        .merge(crate::auth::routes::routes())
        .merge(crate::plaid::routes::routes())
        .merge(crate::prices::routes::routes())
        .merge(performance::routes())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
