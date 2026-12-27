use axum::{
    extract::FromRequestParts,
    http::{header::AUTHORIZATION, request::Parts},
};
use uuid::Uuid;

use super::{jwt, tokens};
use crate::{error::AppError, state::AppState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Logged-in user (JWT): may read and change things.
    Full,
    /// Long-lived device/widget token: read-only.
    ReadOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub access: Access,
}

impl AuthUser {
    /// Call first in any handler that changes data or spends Plaid/API quota.
    pub fn require_full(&self) -> Result<(), AppError> {
        match self.access {
            Access::Full => Ok(()),
            Access::ReadOnly => Err(AppError::Unauthorized),
        }
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(AppError::Unauthorized)?;
        let token = header.strip_prefix("Bearer ").ok_or(AppError::Unauthorized)?.trim();

        if token.starts_with(tokens::API_PREFIX) {
            let row: Option<(Uuid,)> = sqlx::query_as(
                "UPDATE api_tokens SET last_used_at = now()
                 WHERE token_hash = $1 AND revoked_at IS NULL
                 RETURNING user_id",
            )
            .bind(tokens::hash(token))
            .fetch_optional(&state.db)
            .await?;
            let (user_id,) = row.ok_or(AppError::Unauthorized)?;
            return Ok(AuthUser { user_id, access: Access::ReadOnly });
        }

        let claims = jwt::verify(token, &state.config.jwt_secret).ok_or(AppError::Unauthorized)?;
        Ok(AuthUser { user_id: claims.sub, access: Access::Full })
    }
}

