-- portracker 0001_init.sql
-- Multi-user schema for the Rust rewrite.
-- Conventions:
--   * Money / quantities are NUMERIC, never float.
--   * Every timestamp is TIMESTAMPTZ (the Python version stored naive UTC and fought tz bugs).
--   * Everything a user owns hangs off users -> plaid_items -> accounts.
--   * securities, live_prices, index_daily are GLOBAL (shared across users).

CREATE EXTENSION IF NOT EXISTS citext;

CREATE TYPE account_tab AS ENUM ('investment', 'spend', 'cash', 'hidden');

-- ── Auth ─────────────────────────────────────────────────────────────────────
CREATE TABLE users (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    email         CITEXT NOT NULL UNIQUE,
    password_hash TEXT   NOT NULL,                       -- argon2id
    timezone      TEXT   NOT NULL DEFAULT 'America/Chicago',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE refresh_tokens (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash BYTEA NOT NULL UNIQUE,                    -- store a hash, never the token
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX refresh_tokens_user_idx ON refresh_tokens(user_id);

-- Long-lived read-only tokens for the Pi display and Scriptable widgets,
-- so they never hold a user's login token.
CREATE TABLE api_tokens (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id      UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT  NOT NULL,                         -- e.g. 'epaper-pi', 'iphone-widget'
    token_hash   BYTEA NOT NULL UNIQUE,
    last_used_at TIMESTAMPTZ,
    revoked_at   TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX api_tokens_user_idx ON api_tokens(user_id);

-- ── Plaid connections ────────────────────────────────────────────────────────
CREATE TABLE plaid_items (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    plaid_item_id       TEXT NOT NULL UNIQUE,
    access_token_enc    BYTEA NOT NULL,                  -- AES-256-GCM: nonce || ciphertext
    key_version         SMALLINT NOT NULL DEFAULT 1,     -- supports key rotation
    institution_id      TEXT,
    institution_name    TEXT,
    status              TEXT NOT NULL DEFAULT 'good'
                        CHECK (status IN ('good', 'login_required', 'error')),
    transactions_cursor TEXT,                            -- /transactions/sync cursor
    last_synced_at      TIMESTAMPTZ,
    -- Soft delete only. On the Plaid Trial plan removing an Item does NOT give the
    -- slot back, and tokens must be kept. Never hard-delete these rows to "relink".
    removed_at          TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (id, user_id)                                 -- target for the composite FK below
);
CREATE INDEX plaid_items_user_idx ON plaid_items(user_id);

CREATE TABLE accounts (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id          UUID NOT NULL,
    item_id          UUID NOT NULL,
    plaid_account_id TEXT NOT NULL UNIQUE,
    name             TEXT NOT NULL,
    official_name    TEXT,
    mask             TEXT,
    plaid_type       TEXT NOT NULL,                      -- investment | depository | credit | loan
    plaid_subtype    TEXT,
    display_name     TEXT,                               -- user's own label
    -- Setup feature: defaults come from plaid_type, the user can override.
    tab              account_tab NOT NULL,
    configured_at    TIMESTAMPTZ,                        -- NULL until the user confirms it in setup
    in_net_worth     BOOLEAN NOT NULL DEFAULT TRUE,
    is_liability     BOOLEAN NOT NULL DEFAULT FALSE,     -- credit/loan: counts negative in net worth
    current_balance  NUMERIC(18,4),
    available_balance NUMERIC(18,4),
    iso_currency     TEXT NOT NULL DEFAULT 'USD',
    balance_as_of    TIMESTAMPTZ,
    is_active        BOOLEAN NOT NULL DEFAULT TRUE,
    -- Guarantees an account's user_id always matches its item's user_id.
    FOREIGN KEY (item_id, user_id) REFERENCES plaid_items(id, user_id) ON DELETE CASCADE
);
CREATE INDEX accounts_user_idx ON accounts(user_id);
CREATE INDEX accounts_item_idx ON accounts(item_id);

-- ── Investments ──────────────────────────────────────────────────────────────
CREATE TABLE securities (                                 -- global
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plaid_security_id  TEXT NOT NULL UNIQUE,
    ticker             TEXT,
    name               TEXT,
    security_type      TEXT,
    is_cash_equivalent BOOLEAN NOT NULL DEFAULT FALSE,
    iso_currency       TEXT
);
CREATE INDEX securities_ticker_idx ON securities(ticker);

CREATE TABLE holdings (
    account_id              UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    security_id             UUID NOT NULL REFERENCES securities(id),
    quantity                NUMERIC(24,8) NOT NULL,
    cost_basis              NUMERIC(18,4),
    institution_value       NUMERIC(18,4),
    institution_price       NUMERIC(18,6),
    institution_price_as_of DATE,
    PRIMARY KEY (account_id, security_id)
);

CREATE TABLE investment_transactions (
    id                              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plaid_investment_transaction_id TEXT NOT NULL UNIQUE,
    account_id   UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    security_id  UUID REFERENCES securities(id),
    date         DATE NOT NULL,
    name         TEXT,
    quantity     NUMERIC(24,8),
    amount       NUMERIC(18,4),                          -- Plaid sign: + = cash out, - = cash in
    price        NUMERIC(18,6),
    fees         NUMERIC(18,4),
    type         TEXT NOT NULL,
    subtype      TEXT,
    -- Encodes the rule learned the hard way: only cash deposits, contributions and
    -- withdrawals move money across the account boundary. Buys, sells, SPAXX sweeps
    -- and dividend reinvestments are internal and are part of return.
    is_external_flow BOOLEAN GENERATED ALWAYS AS
        (type = 'cash' AND COALESCE(subtype, '') IN ('deposit', 'contribution', 'withdrawal')) STORED
);
CREATE INDEX inv_txn_account_date_idx ON investment_transactions(account_id, date);

-- One-row escape hatch for flows Plaid never reports or reports wrong.
CREATE TABLE manual_flows (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    flow_date  DATE NOT NULL,
    amount     NUMERIC(18,4) NOT NULL,                   -- + = money in, - = money out
    note       TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Single source for the flow-adjusted return math. flow_in: + into the account, - out.
CREATE VIEW external_flows AS
    SELECT account_id, date AS flow_date, -amount AS flow_in, 'plaid'::text AS source
      FROM investment_transactions
     WHERE is_external_flow AND amount IS NOT NULL
    UNION ALL
    SELECT account_id, flow_date, amount AS flow_in, 'manual'::text AS source
      FROM manual_flows;

-- ── Spend / cash ─────────────────────────────────────────────────────────────
CREATE TABLE transactions (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plaid_transaction_id TEXT NOT NULL UNIQUE,
    account_id           UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    posted_date          DATE NOT NULL,
    authorized_date      DATE,
    amount               NUMERIC(18,4) NOT NULL,         -- Plaid sign: + = money out
    name                 TEXT NOT NULL,
    merchant_name        TEXT,
    category_primary     TEXT,
    category_detailed    TEXT,
    pending              BOOLEAN NOT NULL DEFAULT FALSE,
    -- Set by sync code (transfers and credit card payments appear on both sides and
    -- would double count). Not generated, so the rule can change without a migration.
    is_transfer          BOOLEAN NOT NULL DEFAULT FALSE,
    iso_currency         TEXT NOT NULL DEFAULT 'USD'
);
CREATE INDEX transactions_account_date_idx ON transactions(account_id, posted_date DESC);

-- ── Time series ──────────────────────────────────────────────────────────────
-- Net worth history: one balance per account per day.
CREATE TABLE balance_snapshots (
    account_id      UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    snapshot_date   DATE NOT NULL,
    current_balance NUMERIC(18,4) NOT NULL,
    PRIMARY KEY (account_id, snapshot_date)
);

-- Intraday portfolio value, per ACCOUNT (the Python version keyed on a 'slug' hack).
CREATE TABLE portfolio_history (
    account_id   UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    snapshot_at  TIMESTAMPTZ NOT NULL,
    dollar_value NUMERIC(18,4) NOT NULL,
    day_pct      NUMERIC(10,6),                          -- price-only % vs prior close at snapshot time
    source       TEXT NOT NULL DEFAULT 'live' CHECK (source IN ('live', 'backfill', 'csv_import')),
    PRIMARY KEY (account_id, snapshot_at)
);

-- ── Global market data (shared by all users) ─────────────────────────────────
-- Refresh cost scales with distinct tickers, not with users.
CREATE TABLE live_prices (
    ticker     TEXT PRIMARY KEY,
    price      NUMERIC(18,6) NOT NULL,
    prev_close NUMERIC(18,6) NOT NULL,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Own the index history so 30d/YTD no longer depends on yfinance.
CREATE TABLE index_daily (
    ticker     TEXT NOT NULL,
    trade_date DATE NOT NULL,
    close      NUMERIC(18,6) NOT NULL,
    PRIMARY KEY (ticker, trade_date)
);
