use anyhow::{bail, Context};
use base64::{engine::general_purpose::STANDARD, Engine};

#[derive(Debug, Clone)]
pub struct PlaidConfig {
    pub client_id: String,
    pub secret: String,
    pub base_url: String,
    /// Full public URL Plaid should call, including the secret path segment.
    pub webhook_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub bind_addr: String,
    /// HS256 signing key for access tokens (at least 32 characters).
    pub jwt_secret: String,
    /// When set, registration requires this code. Strongly recommended while Plaid is on
    /// the Trial plan, because every user's linked institution uses one of 10 Item slots.
    pub invite_code: Option<String>,
    /// AES-256 key that encrypts Plaid access tokens at rest.
    pub token_enc_key: Option<[u8; 32]>,
    pub plaid: Option<PlaidConfig>,
    /// Path secret for the Plaid webhook URL.
    pub webhook_secret: Option<String>,
    pub finnhub_api_key: Option<String>,
    pub finnhub_base_url: Option<String>,
    /// Pause between Finnhub calls. The free tier allows 60 requests/minute.
    pub finnhub_delay_ms: u64,
    pub jobs_enabled: bool,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = opt("DATABASE_URL").context("DATABASE_URL must be set")?;

        // Railway injects PORT. Locally fall back to BIND_ADDR, then 8080.
        let bind_addr = match opt("PORT") {
            Some(port) => format!("0.0.0.0:{port}"),
            None => opt("BIND_ADDR").unwrap_or_else(|| "127.0.0.1:8080".into()),
        };

        let jwt_secret = opt("JWT_SECRET").context("JWT_SECRET must be set")?;
        if jwt_secret.len() < 32 {
            bail!("JWT_SECRET must be at least 32 characters");
        }

        let token_enc_key = opt("TOKEN_ENC_KEY").map(|v| parse_key(&v)).transpose()?;
        let webhook_secret = opt("WEBHOOK_SECRET");
        let public_base_url = opt("PUBLIC_BASE_URL");

        let plaid = match (opt("PLAID_CLIENT_ID"), opt("PLAID_SECRET")) {
            (Some(client_id), Some(secret)) => {
                let base_url = match opt("PLAID_ENV").as_deref().unwrap_or("sandbox") {
                    "sandbox" => "https://sandbox.plaid.com",
                    "production" => "https://production.plaid.com",
                    other => bail!("PLAID_ENV must be 'sandbox' or 'production', got '{other}'"),
                }
                .to_string();
                let webhook_url = match (&public_base_url, &webhook_secret) {
                    (Some(base), Some(secret)) => Some(format!(
                        "{}/plaid/webhook/{}",
                        base.trim_end_matches('/'),
                        secret
                    )),
                    _ => None,
                };
                Some(PlaidConfig { client_id, secret, base_url, webhook_url })
            }
            _ => None,
        };

        Ok(Self {
            database_url,
            bind_addr,
            jwt_secret,
            invite_code: opt("INVITE_CODE"),
            token_enc_key,
            plaid,
            webhook_secret,
            finnhub_api_key: opt("FINNHUB_API_KEY"),
            finnhub_base_url: opt("FINNHUB_BASE_URL"),
            finnhub_delay_ms: opt("FINNHUB_DELAY_MS")
                .map(|v| v.parse())
                .transpose()
                .context("FINNHUB_DELAY_MS must be a number")?
                .unwrap_or(1100),
            jobs_enabled: opt("ENABLE_JOBS")
                .map(|v| !matches!(v.to_lowercase().as_str(), "0" | "false" | "no"))
                .unwrap_or(true),
        })
    }
}

fn opt(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Parses a base64-encoded 32-byte key. Generate one with: `openssl rand -base64 32`.
pub fn parse_key(b64: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = STANDARD
        .decode(b64.trim())
        .context("TOKEN_ENC_KEY must be valid base64")?;
    bytes
        .try_into()
        .map_err(|v: Vec<u8>| anyhow::anyhow!("TOKEN_ENC_KEY must decode to 32 bytes, got {}", v.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_accepts_32_bytes() {
        let key = STANDARD.encode([7u8; 32]);
        assert_eq!(parse_key(&key).unwrap(), [7u8; 32]);
    }

    #[test]
    fn parse_key_rejects_wrong_length_and_garbage() {
        assert!(parse_key(&STANDARD.encode([1u8; 16])).is_err());
        assert!(parse_key("not base64!!").is_err());
    }
}

