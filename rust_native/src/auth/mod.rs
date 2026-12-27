//! Email + password (argon2id), short-lived HS256 access tokens, rotating refresh
//! tokens stored hashed, and long-lived read-only API tokens for the Pi and widgets.
//! `AuthUser` is the extractor every protected handler takes; every query that touches
//! user data is scoped by `AuthUser::user_id`.

pub mod extractor;
pub mod jwt;
pub mod password;
pub mod routes;
pub mod tokens;

pub use extractor::{Access, AuthUser};