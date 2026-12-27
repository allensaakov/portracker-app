use std::collections::HashMap;

use chrono::{Duration, NaiveDate, Utc};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::client::{
    HoldingsResp, PlaidAccount, PlaidClient, PlaidError, PlaidInvTx, PlaidSecurity, PlaidTx,
};
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct SyncSummary {
    pub accounts: usize,
    pub holdings: usize,
    pub investment_transactions: usize,
    pub transactions_upserted: usize,
    pub transactions_removed: usize,
    /// Plaid products that were unavailable for this item (not an error).
    pub skipped: Vec<String>,
}

/// Errors that just mean "this item does not have that product (yet)".
const SKIPPABLE: &[&str] = &[
    "PRODUCTS_NOT_SUPPORTED",
    "PRODUCT_NOT_READY",
    "PRODUCT_NOT_ENABLED",
    "INVALID_PRODUCT",
    "NO_INVESTMENT_ACCOUNTS",
    "NO_ACCOUNTS",
    "ADDITIONAL_CONSENT_REQUIRED",
];

fn skip_code(e: &PlaidError) -> Option<String> {
    match e {
        PlaidError::Api { code, .. } if SKIPPABLE.contains(&code.as_str()) => Some(code.clone()),
        _ => None,
    }
}

/// Where a new account lands before the user confirms it in setup, and whether it counts
/// against net worth. Loans are hidden from the tabs but still reduce net worth.
pub fn default_tab(plaid_type: &str) -> (&'static str, bool) {
    match plaid_type {
        "investment" => ("investment", false),
        "depository" => ("cash", false),
        "credit" => ("spend", true),
        "loan" => ("hidden", true),
        _ => ("hidden", false),
    }
}

/// Transfers and card payments appear on both sides; flag them so spend totals skip them.
/// The category names are from Plaid's personal-finance taxonomy: verify against real data.
pub fn is_transfer(primary: Option<&str>, detailed: Option<&str>) -> bool {
    matches!(primary, Some("TRANSFER_IN") | Some("TRANSFER_OUT"))
        || detailed == Some("LOAN_PAYMENTS_CREDIT_CARD_PAYMENT")
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: Uuid,
    user_id: Uuid,
    plaid_item_id: String,
    access_token_enc: Vec<u8>,
}

pub async fn sync_item(state: &AppState, item_id: Uuid) -> AppResult<SyncSummary> {
    let item: ItemRow = sqlx::query_as(
        "SELECT id, user_id, plaid_item_id, access_token_enc
         FROM plaid_items WHERE id = $1 AND removed_at IS NULL",
    )
    .bind(item_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    let token = state
        .crypto()?
        .decrypt(&item.access_token_enc, item.plaid_item_id.as_bytes())?;

    match sync_inner(state, &item, &token).await {
        Ok(summary) => Ok(summary),
        Err(AppError::Plaid { code }) if code == "ITEM_LOGIN_REQUIRED" => {
            sqlx::query("UPDATE plaid_items SET status = 'login_required' WHERE id = $1")
                .bind(item.id)
                .execute(&state.db)
                .await?;
            Err(AppError::Plaid { code })
        }
        Err(e) => Err(e),
    }
}

async fn sync_inner(state: &AppState, item: &ItemRow, token: &str) -> AppResult<SyncSummary> {
    let plaid = state.plaid()?;
    let db = &state.db;
    let mut summary = SyncSummary::default();

    // 1. Accounts and balances.
    let accounts = plaid.accounts_get(token).await?;
    let mut ids: HashMap<String, (Uuid, String)> = HashMap::new();
    for a in &accounts {
        let id = upsert_account(db, item, a).await?;
        ids.insert(a.account_id.clone(), (id, a.kind.clone()));
    }
    summary.accounts = accounts.len();

    let seen: Vec<String> = accounts.iter().map(|a| a.account_id.clone()).collect();
    sqlx::query(
        "UPDATE accounts SET is_active = FALSE
         WHERE item_id = $1 AND NOT (plaid_account_id = ANY($2))",
    )
    .bind(item.id)
    .bind(&seen)
    .execute(db)
    .await?;

    // 2. Investments.
    let inv_ids: Vec<Uuid> = ids
        .values()
        .filter(|(_, kind)| kind == "investment")
        .map(|(id, _)| *id)
        .collect();
    if !inv_ids.is_empty() {
        match plaid.investments_holdings_get(token).await {
            Ok(resp) => summary.holdings = apply_holdings(db, &ids, &inv_ids, resp).await?,
            Err(e) => match skip_code(&e) {
                Some(code) => summary.skipped.push(format!("holdings:{code}")),
                None => return Err(e.into()),
            },
        }

        let today = Utc::now().date_naive();
        let last: Option<NaiveDate> =
            sqlx::query_scalar("SELECT max(date) FROM investment_transactions WHERE account_id = ANY($1)")
                .bind(&inv_ids)
                .fetch_one(db)
                .await?;
        // Re-read 30 days back: transactions can post late with older dates.
        let start = last
            .map(|d| d - Duration::days(30))
            .unwrap_or(today - Duration::days(730));
        match plaid.investments_transactions_get(token, start, today).await {
            Ok((txs, secs)) => {
                summary.investment_transactions = apply_inv_txs(db, &ids, txs, secs).await?
            }
            Err(e) => match skip_code(&e) {
                Some(code) => summary.skipped.push(format!("investment_transactions:{code}")),
                None => return Err(e.into()),
            },
        }
    }

    // 3. Spend / cash transactions for everything that is not a brokerage account.
    let spend_ids: HashMap<String, Uuid> = ids
        .iter()
        .filter(|(_, (_, kind))| kind != "investment")
        .map(|(plaid_id, (id, _))| (plaid_id.clone(), *id))
        .collect();
    if !spend_ids.is_empty() {
        let cursor: Option<String> =
            sqlx::query_scalar("SELECT transactions_cursor FROM plaid_items WHERE id = $1")
                .bind(item.id)
                .fetch_one(db)
                .await?;
        match fetch_all_pages(plaid, token, cursor).await {
            Ok((added, modified, removed, next_cursor)) => {
                let (upserted, deleted) =
                    apply_transactions(db, item.id, &spend_ids, added, modified, removed, &next_cursor)
                        .await?;
                summary.transactions_upserted = upserted;
                summary.transactions_removed = deleted;
            }
            Err(e) => match skip_code(&e) {
                Some(code) => summary.skipped.push(format!("transactions:{code}")),
                None => return Err(e.into()),
            },
        }
    }

    sqlx::query("UPDATE plaid_items SET last_synced_at = now(), status = 'good' WHERE id = $1")
        .bind(item.id)
        .execute(db)
        .await?;
    Ok(summary)
}

async fn upsert_account(db: &PgPool, item: &ItemRow, a: &PlaidAccount) -> AppResult<Uuid> {
    let (tab, is_liability) = default_tab(&a.kind);
    // The conflict branch only refreshes Plaid-sourced columns: the user's tab,
    // in_net_worth, display_name and configured_at survive every re-sync.
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts
           (user_id, item_id, plaid_account_id, name, official_name, mask, plaid_type,
            plaid_subtype, tab, is_liability, current_balance, available_balance,
            iso_currency, balance_as_of)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::account_tab, $10, $11, $12,
                 COALESCE($13, 'USD'), now())
         ON CONFLICT (plaid_account_id) DO UPDATE SET
            name = EXCLUDED.name, official_name = EXCLUDED.official_name, mask = EXCLUDED.mask,
            plaid_type = EXCLUDED.plaid_type, plaid_subtype = EXCLUDED.plaid_subtype,
            current_balance = EXCLUDED.current_balance,
            available_balance = EXCLUDED.available_balance,
            iso_currency = EXCLUDED.iso_currency, balance_as_of = now(), is_active = TRUE
         RETURNING id",
    )
    .bind(item.user_id)
    .bind(item.id)
    .bind(&a.account_id)
    .bind(&a.name)
    .bind(&a.official_name)
    .bind(&a.mask)
    .bind(&a.kind)
    .bind(&a.subtype)
    .bind(tab)
    .bind(is_liability)
    .bind(a.balances.current)
    .bind(a.balances.available)
    .bind(&a.balances.iso_currency_code)
    .fetch_one(db)
    .await?;
    Ok(id)
}

async fn upsert_security(conn: &mut PgConnection, s: &PlaidSecurity) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO securities
           (plaid_security_id, ticker, name, security_type, is_cash_equivalent, iso_currency)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (plaid_security_id) DO UPDATE SET
           ticker = EXCLUDED.ticker, name = EXCLUDED.name,
           security_type = EXCLUDED.security_type,
           is_cash_equivalent = EXCLUDED.is_cash_equivalent,
           iso_currency = EXCLUDED.iso_currency
         RETURNING id",
    )
    .bind(&s.security_id)
    .bind(&s.ticker_symbol)
    .bind(&s.name)
    .bind(&s.security_type)
    .bind(s.is_cash_equivalent.unwrap_or(false))
    .bind(&s.iso_currency_code)
    .fetch_one(conn)
    .await
}

async fn apply_holdings(
    db: &PgPool,
    ids: &HashMap<String, (Uuid, String)>,
    inv_ids: &[Uuid],
    resp: HoldingsResp,
) -> AppResult<usize> {
    let mut tx = db.begin().await?;
    let mut sec_ids: HashMap<String, Uuid> = HashMap::new();
    for s in &resp.securities {
        sec_ids.insert(s.security_id.clone(), upsert_security(&mut tx, s).await?);
    }

    // Holdings are a snapshot: replace wholesale inside one transaction.
    sqlx::query("DELETE FROM holdings WHERE account_id = ANY($1)")
        .bind(inv_ids)
        .execute(&mut *tx)
        .await?;

    let mut count = 0;
    for h in &resp.holdings {
        let (Some((account_id, _)), Some(security_id)) =
            (ids.get(&h.account_id), sec_ids.get(&h.security_id))
        else {
            continue;
        };
        sqlx::query(
            "INSERT INTO holdings
               (account_id, security_id, quantity, cost_basis, institution_value,
                institution_price, institution_price_as_of)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (account_id, security_id) DO UPDATE SET
               quantity = EXCLUDED.quantity, cost_basis = EXCLUDED.cost_basis,
               institution_value = EXCLUDED.institution_value,
               institution_price = EXCLUDED.institution_price,
               institution_price_as_of = EXCLUDED.institution_price_as_of",
        )
        .bind(account_id)
        .bind(security_id)
        .bind(h.quantity)
        .bind(h.cost_basis)
        .bind(h.institution_value)
        .bind(h.institution_price)
        .bind(h.institution_price_as_of)
        .execute(&mut *tx)
        .await?;
        count += 1;
    }
    tx.commit().await?;
    Ok(count)
}

async fn apply_inv_txs(
    db: &PgPool,
    ids: &HashMap<String, (Uuid, String)>,
    txs: Vec<PlaidInvTx>,
    securities: Vec<PlaidSecurity>,
) -> AppResult<usize> {
    let mut tx = db.begin().await?;
    let mut sec_ids: HashMap<String, Uuid> = HashMap::new();
    for s in &securities {
        sec_ids.insert(s.security_id.clone(), upsert_security(&mut tx, s).await?);
    }

    let mut count = 0;
    for t in &txs {
        let Some((account_id, _)) = ids.get(&t.account_id) else {
            continue;
        };
        let security_id = t.security_id.as_ref().and_then(|s| sec_ids.get(s)).copied();
        sqlx::query(
            "INSERT INTO investment_transactions
               (plaid_investment_transaction_id, account_id, security_id, date, name,
                quantity, amount, price, fees, type, subtype)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (plaid_investment_transaction_id) DO UPDATE SET
               security_id = EXCLUDED.security_id, date = EXCLUDED.date, name = EXCLUDED.name,
               quantity = EXCLUDED.quantity, amount = EXCLUDED.amount, price = EXCLUDED.price,
               fees = EXCLUDED.fees, type = EXCLUDED.type, subtype = EXCLUDED.subtype",
        )
        .bind(&t.investment_transaction_id)
        .bind(account_id)
        .bind(security_id)
        .bind(t.date)
        .bind(&t.name)
        .bind(t.quantity)
        .bind(t.amount)
        .bind(t.price)
        .bind(t.fees)
        .bind(&t.kind)
        .bind(&t.subtype)
        .execute(&mut *tx)
        .await?;
        count += 1;
    }
    tx.commit().await?;
    Ok(count)
}

type Pages = (Vec<PlaidTx>, Vec<PlaidTx>, Vec<String>, String);

/// Pulls every page before touching the database, so the cursor is only advanced after
/// the changes are applied. Restarts from the original cursor if Plaid reports data
/// changed mid-pagination.
async fn fetch_all_pages(
    plaid: &PlaidClient,
    token: &str,
    start_cursor: Option<String>,
) -> Result<Pages, PlaidError> {
    let mut restarts = 0;
    'restart: loop {
        let mut cursor = start_cursor.clone();
        let (mut added, mut modified, mut removed) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            let page = match plaid.transactions_sync(token, cursor.as_deref()).await {
                Ok(p) => p,
                Err(PlaidError::Api { ref code, .. })
                    if code.as_str() == "TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION"
                        && restarts < 2 =>
                {
                    restarts += 1;
                    continue 'restart;
                }
                Err(e) => return Err(e),
            };
            added.extend(page.added);
            modified.extend(page.modified);
            removed.extend(page.removed.into_iter().map(|r| r.transaction_id));
            cursor = Some(page.next_cursor);
            if !page.has_more {
                return Ok((added, modified, removed, cursor.unwrap_or_default()));
            }
        }
    }
}

async fn apply_transactions(
    db: &PgPool,
    item_id: Uuid,
    accounts: &HashMap<String, Uuid>,
    added: Vec<PlaidTx>,
    modified: Vec<PlaidTx>,
    removed: Vec<String>,
    next_cursor: &str,
) -> AppResult<(usize, usize)> {
    let mut tx = db.begin().await?;
    let mut upserted = 0;
    for t in added.iter().chain(modified.iter()) {
        let Some(account_id) = accounts.get(&t.account_id) else {
            continue;
        };
        let (primary, detailed) = match &t.personal_finance_category {
            Some(c) => (c.primary.as_deref(), c.detailed.as_deref()),
            None => (None, None),
        };
        sqlx::query(
            "INSERT INTO transactions
               (plaid_transaction_id, account_id, posted_date, authorized_date, amount, name,
                merchant_name, category_primary, category_detailed, pending, is_transfer,
                iso_currency)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, COALESCE($12, 'USD'))
             ON CONFLICT (plaid_transaction_id) DO UPDATE SET
               posted_date = EXCLUDED.posted_date, authorized_date = EXCLUDED.authorized_date,
               amount = EXCLUDED.amount, name = EXCLUDED.name,
               merchant_name = EXCLUDED.merchant_name,
               category_primary = EXCLUDED.category_primary,
               category_detailed = EXCLUDED.category_detailed,
               pending = EXCLUDED.pending, is_transfer = EXCLUDED.is_transfer",
        )
        .bind(&t.transaction_id)
        .bind(account_id)
        .bind(t.date)
        .bind(t.authorized_date)
        .bind(t.amount)
        .bind(&t.name)
        .bind(&t.merchant_name)
        .bind(primary)
        .bind(detailed)
        .bind(t.pending)
        .bind(is_transfer(primary, detailed))
        .bind(&t.iso_currency_code)
        .execute(&mut *tx)
        .await?;
        upserted += 1;
    }

    let deleted = if removed.is_empty() {
        0
    } else {
        sqlx::query("DELETE FROM transactions WHERE plaid_transaction_id = ANY($1)")
            .bind(&removed)
            .execute(&mut *tx)
            .await?
            .rows_affected() as usize
    };

    sqlx::query("UPDATE plaid_items SET transactions_cursor = $2 WHERE id = $1")
        .bind(item_id)
        .bind(next_cursor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((upserted, deleted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tabs() {
        assert_eq!(default_tab("investment"), ("investment", false));
        assert_eq!(default_tab("depository"), ("cash", false));
        assert_eq!(default_tab("credit"), ("spend", true));
        assert_eq!(default_tab("loan"), ("hidden", true));
        assert_eq!(default_tab("other"), ("hidden", false));
    }

    #[test]
    fn transfer_detection() {
        assert!(is_transfer(Some("TRANSFER_OUT"), Some("TRANSFER_OUT_ACCOUNT_TRANSFER")));
        assert!(is_transfer(Some("TRANSFER_IN"), None));
        assert!(is_transfer(
            Some("LOAN_PAYMENTS"),
            Some("LOAN_PAYMENTS_CREDIT_CARD_PAYMENT")
        ));
        assert!(!is_transfer(Some("FOOD_AND_DRINK"), Some("FOOD_AND_DRINK_COFFEE")));
        assert!(!is_transfer(None, None));
    }

    #[test]
    fn only_missing_product_errors_are_skippable() {
        let api = |code: &str| PlaidError::Api {
            code: code.into(),
            kind: String::new(),
            message: String::new(),
        };
        assert!(skip_code(&api("PRODUCT_NOT_READY")).is_some());
        assert!(skip_code(&api("ITEM_LOGIN_REQUIRED")).is_none());
        assert!(skip_code(&PlaidError::Transport("x".into())).is_none());
    }
}


