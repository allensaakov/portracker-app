use axum::{routing::get, Router};
use axum::http::{HeaderValue, Method, header};
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::state::AppState;

/// Production frontend origin — keep this in sync with the deployed app.
const PRODUCTION_ORIGIN: &str = "https://portracker-app-production.up.railway.app";

/// CORS layer: locked to the production origin on Railway, permissive in local dev.
///
/// `allow_credentials(true)` is only safe with a concrete origin (not `*`), so dev
/// intentionally omits it. If you need to send `Authorization` from `file://` or
/// `localhost` during dev, serve the HTML over `http://localhost:5173` instead.
fn cors_layer() -> CorsLayer {
    let cors = CorsLayer::new()
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);

    if std::env::var("RAILWAY_ENVIRONMENT").is_ok() {
        cors.allow_origin(
            PRODUCTION_ORIGIN
                .parse::<HeaderValue>()
                .expect("PRODUCTION_ORIGIN must be a valid header value"),
        )
        .allow_credentials(true)
    } else {
        cors.allow_origin(HeaderValue::from_static("*"))
    }
}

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
        .layer(cors_layer())
        .with_state(state)
}
