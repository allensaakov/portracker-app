use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use super::sync;
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

#[derive(Debug, PartialEq)]
pub enum Action {
    Sync,
    MarkLoginRequired,
    LoginRepaired,
    Ignore,
}

/// Webhook type/code pairs as documented by Plaid (from memory: confirm against the docs
/// for your product mix before relying on them in production).
pub fn action_for(webhook_type: &str, code: &str, error_code: Option<&str>) -> Action {
    match (webhook_type, code) {
        ("TRANSACTIONS", "SYNC_UPDATES_AVAILABLE" | "INITIAL_UPDATE" | "HISTORICAL_UPDATE")
        | ("HOLDINGS", "DEFAULT_UPDATE")
        | ("INVESTMENTS_TRANSACTIONS", "DEFAULT_UPDATE") => Action::Sync,
        ("ITEM", "ERROR") if error_code == Some("ITEM_LOGIN_REQUIRED") => Action::MarkLoginRequired,
        ("ITEM", "LOGIN_REPAIRED") => Action::LoginRepaired,
        _ => Action::Ignore,
    }
}

#[derive(Deserialize)]
pub struct WebhookError {
    pub error_code: Option<String>,
}

#[derive(Deserialize)]
pub struct WebhookBody {
    pub webhook_type: String,
    pub webhook_code: String,
    pub item_id: Option<String>,
    pub error: Option<WebhookError>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Authenticated by a secret path segment (set it in PUBLIC_BASE_URL + WEBHOOK_SECRET).
/// This is weaker than verifying Plaid's signed JWT header; see docs/DECISIONS.md.
pub async fn handle(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Json(body): Json<WebhookBody>,
) -> AppResult<StatusCode> {
    let expected = state.config.webhook_secret.as_deref().ok_or(AppError::NotFound)?;
    if !constant_time_eq(secret.as_bytes(), expected.as_bytes()) {
        return Err(AppError::NotFound);
    }

    let Some(plaid_item_id) = body.item_id else {
        return Ok(StatusCode::OK);
    };
    let item_id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM plaid_items WHERE plaid_item_id = $1 AND removed_at IS NULL")
            .bind(&plaid_item_id)
            .fetch_optional(&state.db)
            .await?;
    let Some(item_id) = item_id else {
        return Ok(StatusCode::OK);
    };

    let error_code = body.error.as_ref().and_then(|e| e.error_code.as_deref());
    match action_for(&body.webhook_type, &body.webhook_code, error_code) {
        Action::Sync | Action::LoginRepaired => {
            // Answer Plaid immediately; the sync runs in the background.
            let state = state.clone();
            tokio::spawn(async move {
                if let Err(e) = sync::sync_item(&state, item_id).await {
                    tracing::warn!(%item_id, error = ?e, "webhook-triggered sync failed");
                }
            });
        }
        Action::MarkLoginRequired => {
            sqlx::query("UPDATE plaid_items SET status = 'login_required' WHERE id = $1")
                .bind(item_id)
                .execute(&state.db)
                .await?;
        }
        Action::Ignore => {}
    }
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_actions() {
        assert_eq!(action_for("TRANSACTIONS", "SYNC_UPDATES_AVAILABLE", None), Action::Sync);
        assert_eq!(action_for("HOLDINGS", "DEFAULT_UPDATE", None), Action::Sync);
        assert_eq!(
            action_for("ITEM", "ERROR", Some("ITEM_LOGIN_REQUIRED")),
            Action::MarkLoginRequired
        );
        assert_eq!(action_for("ITEM", "ERROR", Some("OTHER")), Action::Ignore);
        assert_eq!(action_for("ITEM", "LOGIN_REPAIRED", None), Action::LoginRepaired);
        assert_eq!(action_for("AUTH", "AUTOMATICALLY_VERIFIED", None), Action::Ignore);
    }

    #[test]
    fn secret_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}

