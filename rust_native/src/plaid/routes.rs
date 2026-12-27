use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, patch, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    accounts::{self, AccountDto},
    client::{LinkKind, PlaidError},
    crypto::KEY_VERSION,
    sync::{self, SyncSummary},
    webhook,
};
use crate::{
    auth::AuthUser,
    error::{bad_request, AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/plaid/link-token", post(link_token))
        .route("/plaid/exchange", post(exchange))
        .route("/plaid/items", get(list_items))
        .route("/plaid/items/{id}/sync", post(sync_now))
        .route("/plaid/items/{id}", delete(remove_item))
        .route("/plaid/webhook/{secret}", post(webhook::handle))
        .route("/accounts", get(accounts::list))
        .route("/accounts/{id}", patch(accounts::update))
}

#[derive(Deserialize, Default)]
struct LinkReq {
    /// "banking" (default) or "investments".
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Serialize)]
struct LinkTokenOut {
    link_token: String,
}

async fn link_token(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<LinkReq>,
) -> AppResult<Json<LinkTokenOut>> {
    user.require_full()?;
    let kind = match req.kind.as_deref().unwrap_or("banking") {
        "banking" => LinkKind::Banking,
        "investments" => LinkKind::Investments,
        _ => return Err(bad_request("kind must be 'banking' or 'investments'")),
    };
    let webhook = state.config.plaid.as_ref().and_then(|p| p.webhook_url.as_deref());
    let link_token = state.plaid()?.link_token_create(user.user_id, kind, webhook).await?;
    Ok(Json(LinkTokenOut { link_token }))
}

#[derive(Deserialize)]
struct ExchangeReq {
    public_token: String,
}

#[derive(Serialize)]
struct ExchangeOut {
    item_id: Uuid,
    institution_name: Option<String>,
    synced: bool,
    summary: Option<SyncSummary>,
    /// Accounts the user still needs to confirm in setup.
    accounts: Vec<AccountDto>,
}

async fn exchange(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<ExchangeReq>,
) -> AppResult<Json<ExchangeOut>> {
    user.require_full()?;
    let plaid = state.plaid()?;
    let crypto = state.crypto()?;

    let exchanged = plaid.exchange_public_token(&req.public_token).await?;
    let info = plaid.item_get(&exchanged.access_token).await?;
    let institution_name = match &info.institution_id {
        Some(id) => plaid.institution_name(id).await.ok(),
        None => None,
    };
    let encrypted = crypto.encrypt(&exchanged.access_token, exchanged.item_id.as_bytes())?;

    // The WHERE clause stops one user from taking over another user's item.
    let item_id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO plaid_items
           (user_id, plaid_item_id, access_token_enc, key_version, institution_id, institution_name)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (plaid_item_id) DO UPDATE SET
           access_token_enc = EXCLUDED.access_token_enc, key_version = EXCLUDED.key_version,
           status = 'good', removed_at = NULL
         WHERE plaid_items.user_id = EXCLUDED.user_id
         RETURNING id",
    )
    .bind(user.user_id)
    .bind(&exchanged.item_id)
    .bind(&encrypted)
    .bind(KEY_VERSION)
    .bind(&info.institution_id)
    .bind(&institution_name)
    .fetch_optional(&state.db)
    .await?;
    let item_id = item_id.ok_or(AppError::Conflict("item belongs to another user"))?;

    // First sync is best-effort: Plaid may not have data ready yet, and webhooks follow up.
    let summary = match sync::sync_item(&state, item_id).await {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!(%item_id, error = ?e, "initial sync failed");
            None
        }
    };
    let accounts = accounts::fetch_accounts(&state.db, user.user_id, None)
        .await?
        .into_iter()
        .filter(|a| !a.configured)
        .collect();

    Ok(Json(ExchangeOut { item_id, institution_name, synced: summary.is_some(), summary, accounts }))
}

#[derive(Serialize, sqlx::FromRow)]
struct ItemOut {
    id: Uuid,
    institution_name: Option<String>,
    status: String,
    last_synced_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

async fn list_items(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<ItemOut>>> {
    let rows = sqlx::query_as(
        "SELECT id, institution_name, status, last_synced_at, created_at
         FROM plaid_items WHERE user_id = $1 AND removed_at IS NULL ORDER BY created_at",
    )
    .bind(user.user_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

async fn owned_item(state: &AppState, user: &AuthUser, id: Uuid) -> AppResult<()> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM plaid_items WHERE id = $1 AND user_id = $2 AND removed_at IS NULL",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_optional(&state.db)
    .await?;
    found.map(|_| ()).ok_or(AppError::NotFound)
}

async fn sync_now(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<SyncSummary>> {
    user.require_full()?;
    owned_item(&state, &user, id).await?;
    Ok(Json(sync::sync_item(&state, id).await?))
}

/// Disconnects at Plaid and soft-deletes locally (the row and its history stay, hidden).
async fn remove_item(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    user.require_full()?;
    let row: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT plaid_item_id, access_token_enc FROM plaid_items
         WHERE id = $1 AND user_id = $2 AND removed_at IS NULL",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_optional(&state.db)
    .await?;
    let (plaid_item_id, enc) = row.ok_or(AppError::NotFound)?;

    let token = state.crypto()?.decrypt(&enc, plaid_item_id.as_bytes())?;
    match state.plaid()?.item_remove(&token).await {
        Ok(()) => {}
        // Already gone on Plaid's side: still hide it here.
        Err(PlaidError::Api { code, .. }) => tracing::warn!(%code, "item/remove reported an error"),
        Err(e) => return Err(e.into()),
    }

    sqlx::query("UPDATE plaid_items SET removed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    sqlx::query("UPDATE accounts SET is_active = FALSE WHERE item_id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

