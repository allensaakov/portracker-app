use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const ACCESS_TTL_SECS: i64 = 15 * 60;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub iat: i64,
    pub exp: i64,
}

pub fn issue(user_id: Uuid, secret: &str, now: i64) -> anyhow::Result<String> {
    let claims = Claims { sub: user_id, iat: now, exp: now + ACCESS_TTL_SECS };
    Ok(encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )?)
}

/// Returns `None` for any invalid, expired or tampered token.
pub fn verify(token: &str, secret: &str) -> Option<Claims> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 5;
    decode::<Claims>(token, &DecodingKey::from_secret(secret.as_bytes()), &validation)
        .ok()
        .map(|d| d.claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    #[test]
    fn roundtrip() {
        let id = Uuid::new_v4();
        let token = issue(id, SECRET, now()).unwrap();
        assert_eq!(verify(&token, SECRET).unwrap().sub, id);
    }

    #[test]
    fn rejects_wrong_secret() {
        let token = issue(Uuid::new_v4(), SECRET, now()).unwrap();
        assert!(verify(&token, "another-secret-another-secret-123").is_none());
    }

    #[test]
    fn rejects_expired_token() {
        let token = issue(Uuid::new_v4(), SECRET, now() - ACCESS_TTL_SECS - 3600).unwrap();
        assert!(verify(&token, SECRET).is_none());
    }

    #[test]
    fn rejects_garbage() {
        assert!(verify("not.a.jwt", SECRET).is_none());
    }
}


