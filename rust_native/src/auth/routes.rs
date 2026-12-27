use std::sync::OnceLock;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{extractor::AuthUser, jwt, password, tokens};
use crate::{
    error::{bad_request, AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/api-tokens", post(create_api_token).get(list_api_tokens))
        .route("/auth/api-tokens/{id}", delete(revoke_api_token))
        .route("/me", get(me))
}

#[derive(Deserialize)]
struct RegisterReq {
    email: String,
    password: String,
    invite_code: Option<String>,
}

#[derive(Deserialize)]
struct LoginReq {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct RefreshReq {
    refresh_token: String,
}

#[derive(Serialize)]
struct TokenPair {
    access_token: String,
    refresh_token: String,
    token_type: &'static str,
    expires_in: i64,
}

fn validate_email(email: &str) -> AppResult<()> {
    let ok = email.len() <= 254
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
        })
        && !email.contains(char::is_whitespace);
    if ok { Ok(()) } else { Err(bad_request("invalid email")) }
}

fn validate_password(password: &str) -> AppResult<()> {
    if password.chars().count() < 10 {
        return Err(bad_request("password must be at least 10 characters"));
    }
    if password.len() > 128 {
        return Err(bad_request("password must be at most 128 bytes"));
    }
    Ok(())
}

async fn hash_blocking(password: String) -> AppResult<String> {
    tokio::task::spawn_blocking(move || password::hash(&password))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(AppError::from)
}

async fn verify_blocking(password: String, hash: String) -> AppResult<bool> {
    tokio::task::spawn_blocking(move || password::verify(&password, &hash))
        .await
        .map_err(|e| AppError::Internal(e.into()))
}

/// Verified against when the email is unknown, so "no such user" and "wrong password"
/// take about the same time and return the same error.
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| password::hash("timing-equalizer-password").expect("hash dummy"))
}

async fn issue_pair(state: &AppState, user_id: Uuid) -> AppResult<TokenPair> {
    let refresh = tokens::generate(tokens::REFRESH_PREFIX);
    sqlx::query(
        "INSERT INTO refresh_tokens (user_id, token_hash, expires_at)
         VALUES ($1, $2, now() + interval '30 days')",
    )
    .bind(user_id)
    .bind(tokens::hash(&refresh))
    .execute(&state.db)
    .await?;
    let access = jwt::issue(user_id, &state.config.jwt_secret, Utc::now().timestamp())?;
    Ok(TokenPair {
        access_token: access,
        refresh_token: refresh,
        token_type: "Bearer",
        expires_in: jwt::ACCESS_TTL_SECS,
    })
}

async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterReq>,
) -> AppResult<(StatusCode, Json<TokenPair>)> {
    if let Some(code) = &state.config.invite_code {
        if req.invite_code.as_deref() != Some(code.as_str()) {
            return Err(AppError::Forbidden("invalid invite code"));
        }
    }
    let email = req.email.trim().to_string();
    validate_email(&email)?;
    validate_password(&req.password)?;

    let hash = hash_blocking(req.password).await?;
    let inserted: Result<Uuid, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id",
    )
    .bind(&email)
    .bind(&hash)
    .fetch_one(&state.db)
    .await;

    let user_id = match inserted {
        Ok(id) => id,
        Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => {
            return Err(AppError::Conflict("email already registered"));
        }
        Err(e) => return Err(e.into()),
    };
    Ok((StatusCode::CREATED, Json(issue_pair(&state, user_id).await?)))
}

async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> AppResult<Json<TokenPair>> {
    // Cast to citext so the comparison is case-insensitive (a text param would not be).
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT id, password_hash FROM users WHERE email = $1::citext")
            .bind(req.email.trim())
            .fetch_optional(&state.db)
            .await?;

    let (user_id, hash) = match row {
        Some((id, hash)) => (Some(id), hash),
        None => (None, dummy_hash().to_string()),
    };
    let valid = verify_blocking(req.password, hash).await?;

    match (valid, user_id) {
        (true, Some(id)) => Ok(Json(issue_pair(&state, id).await?)),
        _ => Err(AppError::Unauthorized),
    }
}

/// Rotating refresh tokens: each token works once. Presenting one that was already used
/// is treated as theft and revokes every refresh token the user has.
async fn refresh(
    State(state): State<AppState>,
    Json(req): Json<RefreshReq>,
) -> AppResult<Json<TokenPair>> {
    let hash = tokens::hash(&req.refresh_token);

    let rotated: Option<Uuid> = sqlx::query_scalar(
        "UPDATE refresh_tokens SET revoked_at = now()
         WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()
         RETURNING user_id",
    )
    .bind(&hash)
    .fetch_optional(&state.db)
    .await?;

    match rotated {
        Some(user_id) => Ok(Json(issue_pair(&state, user_id).await?)),
        None => {
            let reused: Option<Uuid> = sqlx::query_scalar(
                "SELECT user_id FROM refresh_tokens WHERE token_hash = $1 AND revoked_at IS NOT NULL",
            )
            .bind(&hash)
            .fetch_optional(&state.db)
            .await?;
            if let Some(user_id) = reused {
                tracing::warn!(%user_id, "refresh token reuse detected; revoking all sessions");
                sqlx::query(
                    "UPDATE refresh_tokens SET revoked_at = now()
                     WHERE user_id = $1 AND revoked_at IS NULL",
                )
                .bind(user_id)
                .execute(&state.db)
                .await?;
            }
            Err(AppError::Unauthorized)
        }
    }
}

async fn logout(
    State(state): State<AppState>,
    Json(req): Json<RefreshReq>,
) -> AppResult<StatusCode> {
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = now()
         WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(tokens::hash(&req.refresh_token))
    .execute(&state.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, sqlx::FromRow)]
struct Me {
    id: Uuid,
    email: String,
    timezone: String,
}

async fn me(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Me>> {
    let me: Me = sqlx::query_as("SELECT id, email::text AS email, timezone FROM users WHERE id = $1")
        .bind(user.user_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    Ok(Json(me))
}

#[derive(Deserialize)]
struct CreateApiToken {
    name: String,
}

#[derive(Serialize)]
struct CreatedApiToken {
    id: Uuid,
    name: String,
    /// Shown once. Only its hash is stored.
    token: String,
}

async fn create_api_token(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateApiToken>,
) -> AppResult<(StatusCode, Json<CreatedApiToken>)> {
    user.require_full()?;
    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 64 {
        return Err(bad_request("name must be 1-64 characters"));
    }
    let token = tokens::generate(tokens::API_PREFIX);
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO api_tokens (user_id, name, token_hash) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(user.user_id)
    .bind(&name)
    .bind(tokens::hash(&token))
    .fetch_one(&state.db)
    .await?;
    Ok((StatusCode::CREATED, Json(CreatedApiToken { id, name, token })))
}

#[derive(Serialize, sqlx::FromRow)]
struct ApiTokenInfo {
    id: Uuid,
    name: String,
    last_used_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

async fn list_api_tokens(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<ApiTokenInfo>>> {
    user.require_full()?;
    let rows = sqlx::query_as(
        "SELECT id, name, last_used_at, created_at FROM api_tokens
         WHERE user_id = $1 AND revoked_at IS NULL ORDER BY created_at",
    )
    .bind(user.user_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

async fn revoke_api_token(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    user.require_full()?;
    let res = sqlx::query(
        "UPDATE api_tokens SET revoked_at = now()
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(user.user_id)
    .execute(&state.db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_validation() {
        assert!(validate_email("a@b.co").is_ok());
        assert!(validate_email("a@b").is_err());
        assert!(validate_email("@b.co").is_err());
        assert!(validate_email("a b@c.co").is_err());
        assert!(validate_email("a@.co").is_err());
    }

    #[test]
    fn password_validation() {
        assert!(validate_password("short").is_err());
        assert!(validate_password("long enough pw").is_ok());
        assert!(validate_password(&"x".repeat(129)).is_err());
    }
}
