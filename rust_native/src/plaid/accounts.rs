use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{bad_request, AppError, AppResult},
    state::AppState,
};

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AccountDto {
    pub id: Uuid,
    pub name: String,
    pub display_name: Option<String>,
    pub mask: Option<String>,
    pub institution_name: Option<String>,
    pub plaid_type: String,
    pub plaid_subtype: Option<String>,
    pub tab: String,
    /// False until the user has confirmed (or changed) the tab in setup.
    pub configured: bool,
    pub in_net_worth: bool,
    pub is_liability: bool,
    #[serde(with = "rust_decimal::serde::float_option")]
    pub current_balance: Option<Decimal>,
    pub balance_as_of: Option<DateTime<Utc>>,
}

pub async fn fetch_accounts(
    db: &PgPool,
    user_id: Uuid,
    only: Option<Uuid>,
) -> Result<Vec<AccountDto>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.name, a.display_name, a.mask, i.institution_name,
                a.plaid_type, a.plaid_subtype, a.tab::text AS tab,
                (a.configured_at IS NOT NULL) AS configured,
                a.in_net_worth, a.is_liability, a.current_balance, a.balance_as_of
         FROM accounts a
         JOIN plaid_items i ON i.id = a.item_id AND i.removed_at IS NULL
         WHERE a.user_id = $1 AND a.is_active AND ($2::uuid IS NULL OR a.id = $2)
         ORDER BY a.name, a.id",
    )
    .bind(user_id)
    .bind(only)
    .fetch_all(db)
    .await
}

pub async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<AccountDto>>> {
    Ok(Json(fetch_accounts(&state.db, user.user_id, None).await?))
}

#[derive(Deserialize)]
pub struct UpdateAccount {
    pub tab: Option<String>,
    pub in_net_worth: Option<bool>,
    /// Empty string clears the custom name.
    pub display_name: Option<String>,
}

const TABS: [&str; 4] = ["investment", "spend", "cash", "hidden"];

/// Setup and later edits. Any successful call marks the account as configured.
pub async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> AppResult<Json<AccountDto>> {
    user.require_full()?;
    if let Some(tab) = &req.tab {
        if !TABS.contains(&tab.as_str()) {
            return Err(bad_request("tab must be investment, spend, cash or hidden"));
        }
    }
    if req.display_name.as_ref().is_some_and(|n| n.len() > 80) {
        return Err(bad_request("display_name must be at most 80 characters"));
    }

    let res = sqlx::query(
        "UPDATE accounts SET
            tab = COALESCE($3::account_tab, tab),
            in_net_worth = COALESCE($4, in_net_worth),
            display_name = CASE WHEN $5::text IS NULL THEN display_name
                                ELSE NULLIF(btrim($5::text), '') END,
            configured_at = COALESCE(configured_at, now())
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.user_id)
    .bind(req.tab)
    .bind(req.in_net_worth)
    .bind(req.display_name)
    .execute(&state.db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    let mut rows = fetch_accounts(&state.db, user.user_id, Some(id)).await?;
    rows.pop().map(Json).ok_or(AppError::NotFound)
}
