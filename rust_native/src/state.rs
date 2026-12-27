use std::sync::Arc;

use sqlx::PgPool;

use crate::{
    config::Config,
    error::AppError,
    plaid::{client::PlaidClient, crypto::TokenCrypto},
    prices::finnhub::FinnhubClient,
};

/// Shared by every handler and job. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: Arc<Config>,
    pub crypto: Option<Arc<TokenCrypto>>,
    pub plaid: Option<Arc<PlaidClient>>,
    pub finnhub: Option<Arc<FinnhubClient>>,
}

impl AppState {
    pub fn new(db: PgPool, config: Config) -> Self {
        let crypto = config.token_enc_key.as_ref().map(|k| Arc::new(TokenCrypto::new(k)));
        let plaid = config
            .plaid
            .as_ref()
            .map(|p| Arc::new(PlaidClient::new(&p.base_url, &p.client_id, &p.secret)));
        let finnhub = config.finnhub_api_key.as_ref().map(|key| {
            Arc::new(
                FinnhubClient::new(key, config.finnhub_base_url.as_deref())
                    .with_delay(std::time::Duration::from_millis(config.finnhub_delay_ms)),
            )
        });
        Self { db, config: Arc::new(config), crypto, plaid, finnhub }
    }

    pub fn plaid(&self) -> Result<&PlaidClient, AppError> {
        self.plaid.as_deref().ok_or(AppError::NotConfigured("plaid"))
    }

    pub fn crypto(&self) -> Result<&TokenCrypto, AppError> {
        self.crypto.as_deref().ok_or(AppError::NotConfigured("token encryption"))
    }

    pub fn finnhub(&self) -> Result<&FinnhubClient, AppError> {
        self.finnhub.as_deref().ok_or(AppError::NotConfigured("finnhub"))
    }
}
