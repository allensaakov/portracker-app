# Portracker App

Personal portfolio tracker backend: multi-user Rust (axum + sqlx) service with a Postgres database, Plaid bank/brokerage connections, Finnhub price refreshes, and flow-adjusted performance returns.

## Repo layout

```
portracker-app/                 # repo root
├── CLAUDE.md                   # this file
├── readme.md                   # (empty placeholder)
├── docker-compose.yml          # Postgres 16 for local dev / cargo test
├── rust-toolchain.toml         # stable + rustfmt + clippy
├── .gitignore                  # .env, .env.*, target, etc.
├── rust_native/                # the Rust crate (lib `portracker_server`, bin `portracker-server`)
│   ├── Cargo.toml
│   ├── Cargo.lock
│   ├── src/
│   │   ├── main.rs             # entrypoint: config, DB, migrations, jobs, axum serve
│   │   ├── lib.rs              # module declarations
│   │   ├── config.rs           # Config::from_env() (all settings from env vars)
│   │   ├── db.rs               # init_db + migrate_db (sqlx migrations from ../server/migrations)
│   │   ├── state.rs            # AppState (db, config, crypto, plaid, finnhub)
│   │   ├── error.rs            # AppError -> HTTP status mapping
│   │   ├── auth/               # register/login/refresh/logout/me, JWT, argon2, tokens
│   │   ├── db/...              # (none)
│   │   ├── jobs/               # in-process background jobs: prices, plaid sync, daily snapshots
│   │   ├── plaid/              # client, sync, webhook, accounts, crypto (token encryption), routes
│   │   ├── prices/             # Finnhub client, refresh, routes (/market/indices)
│   │   ├── returns/            # flow-adjusted return math
│   │   └── routes/             # /health, /investments/performance, router composition
│   └── tests/
│       └── schema.rs           # #[sqlx::test] integration tests against throwaway DBs
└── server/migrations/          # SQL migrations, APPEND-ONLY (0001_init.sql, 0002_day_gain.sql)
```

## Getting started

### 1. Start Postgres

```bash
docker compose up -d
```

This gives you `postgres://portracker:portracker@localhost:5432/portracker`.

### 2. Build and run

```bash
cd rust_native
cargo build
```

Create an `.env` (gitignored) — see [Environment variables](#environment-variables) — then:

```bash
cargo run
```

The server binds to `BIND_ADDR` (default `127.0.0.1:8080`, or `$PORT` on Railway) and runs migrations on startup.

### 3. Run tests

```bash
cargo test
```

`#[sqlx::test]` tests (in `tests/schema.rs` and module test blocks) create throwaway databases, so `DATABASE_URL` must point at a Postgres role that can create databases — the `portracker` superuser from docker-compose fits.

```bash
DATABASE_URL=postgres://portracker:portracker@localhost:5432/portracker cargo test
```

Run clippy and fmt:

```bash
cargo clippy -- -D warnings
cargo fmt --check
```

## Environment variables

All configuration comes from the environment (`config.rs`). Required unless noted.

| Variable | Purpose | Example |
|---|---|---|
| `DATABASE_URL` | Postgres connection string (required) | `postgres://portracker:portracker@localhost:5432/portracker` |
| `JWT_SECRET` | HS256 signing key, ≥32 chars (required) | `openssl rand -base64 48` |
| `BIND_ADDR` | HTTP bind address | `127.0.0.1:8080` |
| `PORT` | Railway-style port override | `8080` |
| `TOKEN_ENC_KEY` | AES-256 key encrypting Plaid access tokens at rest, base64 of 32 bytes | `openssl rand -base64 32` |
| `PLAID_CLIENT_ID` / `PLAID_SECRET` | Plaid API credentials | — |
| `PLAID_ENV` | `sandbox` or `production` (default `sandbox`) | `sandbox` |
| `PUBLIC_BASE_URL` | Public URL of this service (used to build Plaid webhook URL) | `https://portracker.example.com` |
| `WEBHOOK_SECRET` | Secret path segment for the Plaid webhook URL | random string |
| `FINNHUB_API_KEY` | Finnhub key for price refreshes | — |
| `FINNHUB_BASE_URL` | Finnhub base URL override | — |
| `FINNHUB_DELAY_MS` | Pause between Finnhub calls (default 1100) | `1100` |
| `INVITE_CODE` | When set, registration requires this code | — |
| `ENABLE_JOBS` | Background jobs on/off (default `true`) | `true` |

Generate keys:

```bash
openssl rand -base64 32    # TOKEN_ENC_KEY
openssl rand -base64 48    # JWT_SECRET
```

## Key conventions

- **Money/quantities are `NUMERIC`, never float.** Use `rust_decimal::Decimal` in Rust.
- **Every timestamp is `TIMESTAMPTZ`.**
- **Migrations are append-only** (`server/migrations/`). Never edit an existing migration file; add a new numbered `.sql` file. `db::migrate_db` applies them via `sqlx::migrate!`.
- **Everything a user owns hangs off `users -> plaid_items -> accounts`.** `securities`, `live_prices`, and `index_daily` are global/shared.
- **Plaid items are soft-deleted** (`removed_at`) — never hard-deleted (Trial plan slot rules).
- **Plaid access tokens are encrypted at rest** (AES-256-GCM, `nonce || ciphertext`) with a key version for rotation.
- **Background jobs are in-process** (`jobs/spawn`): price refresh every 5 min during US market hours, Plaid re-sync every 30 min for items stale >4h, daily balance snapshots + index closes after the 16:15 ET close.
- **Errors to clients are short and safe**; full detail goes to the server log (`error.rs`).

## HTTP API (selected)

Auth (no auth required):
- `POST /auth/register` — `{ email, password, invite_code? }` → access + refresh tokens
- `POST /auth/login` — `{ email, password }` → token pair
- `POST /auth/refresh` — `{ refresh_token }` → new pair (rotation; reuse revokes all sessions)
- `POST /auth/logout` — `{ refresh_token }`
- `GET /auth/me` — Bearer auth
- `GET/POST /auth/api-tokens`, `DELETE /auth/api-tokens/{id}` — long-lived read-only tokens

Plaid (Bearer auth, `require_full()`):
- `POST /plaid/link-token` — `{ kind? }` (`banking` or `investments`) → `{ link_token }`
- `POST /plaid/exchange` — `{ public_token }` → `{ item_id, institution_name, synced, summary, accounts }`
- `GET /plaid/items` — user's items
- `POST /plaid/items/{id}/sync` — force a sync now
- `DELETE /plaid/items/{id}` — remove at Plaid + soft-delete locally
- `POST /plaid/webhook/{secret}` — Plaid webhook endpoint
- `GET /accounts`, `PATCH /accounts/{id}`

Market:
- `GET /health` — DB-backed health check
- `GET /market/indices` — index quotes
- `GET /investments/performance?mode=daily\|monthly\|ytd` — per-account performance

## Plaid Link flow (for the frontend)

1. Call `POST /plaid/link-token` with a Bearer token to get a `link_token`.
2. Initialize Plaid Link with that `link_token`.
3. On `onSuccess(public_token, metadata)`, call `POST /plaid/exchange` with `{ public_token }` and the Bearer token. The backend exchanges it for an access token, encrypts it, stores the item, and runs a first sync.
4. Webhooks hit `POST /plaid/webhook/{secret}` for subsequent updates (transition, sync, etc.).

See `plaid_link.html` for a minimal standalone example.

## Notes

- The workspace is clean on `main`. Recent commits fixed Rust backend compile errors and added the schema integration test.
- There is no frontend yet — `readme.md` is a placeholder. `plaid_link.html` is a minimal hand-rolled Link UI if you need one.