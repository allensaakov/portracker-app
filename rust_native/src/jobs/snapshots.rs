use chrono::NaiveDate;
use sqlx::PgPool;

/// Writes one balance per active account for `day` (the net worth history).
///
/// Investment accounts use our latest live valuation when there is one, since the broker's
/// own balance can lag by a day; everything else uses the balance from the last Plaid sync.
pub async fn snapshot_balances(pool: &PgPool, day: NaiveDate) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "WITH v AS (
           SELECT a.id,
                  CASE WHEN a.plaid_type = 'investment'
                       THEN COALESCE(
                              (SELECT ph.dollar_value FROM portfolio_history ph
                                WHERE ph.account_id = a.id
                                ORDER BY ph.snapshot_at DESC LIMIT 1),
                              a.current_balance)
                       ELSE a.current_balance END AS bal
           FROM accounts a
           JOIN plaid_items i ON i.id = a.item_id AND i.removed_at IS NULL
           WHERE a.is_active
         )
         INSERT INTO balance_snapshots (account_id, snapshot_date, current_balance)
         SELECT id, $1::date, bal FROM v WHERE bal IS NOT NULL
         ON CONFLICT (account_id, snapshot_date)
         DO UPDATE SET current_balance = EXCLUDED.current_balance",
    )
    .bind(day)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

