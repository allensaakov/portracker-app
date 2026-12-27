use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::PgPool;

use super::finnhub::FinnhubClient;

/// Index proxies: SPY (S&P 500), DIA (Dow), QQQ (Nasdaq-100).
pub const INDEX_TICKERS: [&str; 3] = ["SPY", "DIA", "QQQ"];

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct RefreshSummary {
    pub requested: usize,
    pub updated: usize,
    pub missing: Vec<String>,
}

/// Every ticker any active holding refers to, plus the index tickers. One list for all
/// users: this is why price cost does not grow with the number of users.
pub async fn tracked_tickers(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT s.ticker
         FROM holdings h
         JOIN securities s ON s.id = h.security_id
         JOIN accounts a ON a.id = h.account_id AND a.is_active
         JOIN plaid_items i ON i.id = a.item_id AND i.removed_at IS NULL
         WHERE s.ticker IS NOT NULL AND NOT s.is_cash_equivalent
           AND s.security_type IS DISTINCT FROM 'cash'
         UNION
         SELECT unnest($1::text[])
         ORDER BY 1",
    )
    .bind(INDEX_TICKERS.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    .fetch_all(pool)
    .await
}

pub async fn refresh_prices(
    pool: &PgPool,
    client: &FinnhubClient,
) -> anyhow::Result<RefreshSummary> {
    let tickers = tracked_tickers(pool).await?;
    let mut summary = RefreshSummary { requested: tickers.len(), ..Default::default() };

    for (n, ticker) in tickers.iter().enumerate() {
        if n > 0 {
            client.pace().await;
        }
        match client.quote(ticker).await {
            Ok(Some(q)) => {
                sqlx::query(
                    "INSERT INTO live_prices (ticker, price, prev_close, fetched_at)
                     VALUES ($1, $2, $3, now())
                     ON CONFLICT (ticker) DO UPDATE SET
                       price = EXCLUDED.price, prev_close = EXCLUDED.prev_close,
                       fetched_at = now()",
                )
                .bind(ticker)
                .bind(q.price)
                .bind(q.prev_close)
                .execute(pool)
                .await?;
                summary.updated += 1;
            }
            Ok(None) => summary.missing.push(ticker.clone()),
            Err(e) => {
                tracing::warn!(%ticker, error = %e, "quote failed");
                summary.missing.push(ticker.clone());
            }
        }
    }
    Ok(summary)
}

/// One row per active investment account at `at`.
///
/// - value: quantity x live price where we have one; otherwise the broker's own value for
///   that position (cash, money market, or a failed quote). A missing quote therefore
///   never makes a position vanish and fake a crash.
/// - day_pct / day_gain: price-only change versus the prior close over positions with live
///   prices, so buying more shares does not register as performance.
pub async fn snapshot_portfolios(pool: &PgPool, at: DateTime<Utc>) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "WITH pos AS (
           SELECT h.account_id,
                  (NOT s.is_cash_equivalent AND lp.price IS NOT NULL AND lp.prev_close > 0) AS priced,
                  CASE WHEN NOT s.is_cash_equivalent AND lp.price IS NOT NULL
                       THEN h.quantity * lp.price
                       ELSE COALESCE(h.institution_value, 0) END AS value,
                  CASE WHEN NOT s.is_cash_equivalent AND lp.price IS NOT NULL AND lp.prev_close > 0
                       THEN h.quantity * lp.prev_close END AS prev_value
           FROM holdings h
           JOIN securities s ON s.id = h.security_id
           LEFT JOIN live_prices lp ON lp.ticker = s.ticker
         )
         INSERT INTO portfolio_history (account_id, snapshot_at, dollar_value, day_pct, day_gain, source)
         SELECT a.id, $1::timestamptz,
                ROUND(SUM(pos.value), 4),
                CASE WHEN SUM(pos.prev_value) > 0
                     THEN ROUND(100 * SUM(pos.value - pos.prev_value) / SUM(pos.prev_value), 6) END,
                ROUND(SUM(pos.value - pos.prev_value), 4),
                'live'
         FROM accounts a
         JOIN plaid_items i ON i.id = a.item_id AND i.removed_at IS NULL
         JOIN pos ON pos.account_id = a.id
         WHERE a.is_active AND a.plaid_type = 'investment'
         GROUP BY a.id
         ON CONFLICT DO NOTHING",
    )
    .bind(at)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Stores today's last known index prices as that day's close.
pub async fn record_index_closes(pool: &PgPool, trade_date: NaiveDate) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO index_daily (ticker, trade_date, close)
         SELECT ticker, $1, price FROM live_prices WHERE ticker = ANY($2)
         ON CONFLICT (ticker, trade_date) DO UPDATE SET close = EXCLUDED.close",
    )
    .bind(trade_date)
    .bind(INDEX_TICKERS.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub fn pct_change(price: Decimal, base: Decimal) -> Option<Decimal> {
    (base > Decimal::ZERO).then(|| (price - base) / base * Decimal::from(100))
}

#[derive(Debug, Serialize)]
pub struct IndexQuote {
    pub symbol: String,
    pub label: &'static str,
    #[serde(with = "rust_decimal::serde::float")]
    pub price: Decimal,
    #[serde(with = "rust_decimal::serde::float_option")]
    pub day_pct: Option<Decimal>,
    /// vs the last close on or before 30 days ago. Null until enough history exists.
    #[serde(with = "rust_decimal::serde::float_option")]
    pub pct_30d: Option<Decimal>,
    /// vs the last close of the previous year. Null until that close is recorded.
    #[serde(with = "rust_decimal::serde::float_option")]
    pub pct_ytd: Option<Decimal>,
}

fn label(ticker: &str) -> &'static str {
    match ticker {
        "SPY" => "S&P 500",
        "DIA" => "Dow",
        "QQQ" => "Nasdaq",
        _ => "",
    }
}

pub async fn index_quotes(
    pool: &PgPool,
    today: NaiveDate,
) -> Result<Vec<IndexQuote>, sqlx::Error> {
    use chrono::{Datelike, Duration};
    let thirty_days_ago = today - Duration::days(30);
    let year_start = NaiveDate::from_ymd_opt(today.year(), 1, 1).expect("valid date");

    let rows: Vec<(String, Decimal, Decimal, Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
        "SELECT lp.ticker, lp.price, lp.prev_close,
                (SELECT d.close FROM index_daily d
                  WHERE d.ticker = lp.ticker AND d.trade_date <= $2
                  ORDER BY d.trade_date DESC LIMIT 1),
                (SELECT d.close FROM index_daily d
                  WHERE d.ticker = lp.ticker AND d.trade_date < $3
                  ORDER BY d.trade_date DESC LIMIT 1)
         FROM live_prices lp
         WHERE lp.ticker = ANY($1)",
    )
    .bind(INDEX_TICKERS.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    .bind(thirty_days_ago)
    .bind(year_start)
    .fetch_all(pool)
    .await?;

    let mut quotes: Vec<IndexQuote> = rows
        .into_iter()
        .map(|(ticker, price, prev, close_30d, close_ytd)| IndexQuote {
            label: label(&ticker),
            day_pct: pct_change(price, prev),
            pct_30d: close_30d.and_then(|b| pct_change(price, b)),
            pct_ytd: close_ytd.and_then(|b| pct_change(price, b)),
            price,
            symbol: ticker,
        })
        .collect();
    quotes.sort_by_key(|q| INDEX_TICKERS.iter().position(|t| *t == q.symbol));
    Ok(quotes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn pct_change_math_and_guards() {
        assert_eq!(pct_change(dec!(110), dec!(100)), Some(dec!(10)));
        assert_eq!(pct_change(dec!(90), dec!(100)), Some(dec!(-10)));
        assert_eq!(pct_change(dec!(5), dec!(0)), None);
    }
}

