use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{bad_request, AppResult},
    returns::{self, Flow, Mode},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/investments/performance", get(performance))
}

#[derive(Deserialize)]
struct PerfQuery {
    mode: Option<String>,
}

#[derive(Serialize)]
struct Point {
    t: DateTime<Utc>,
    /// daily: price-only % vs prior close. monthly/ytd: cumulative flow-adjusted %.
    #[serde(with = "rust_decimal::serde::float")]
    pct: Decimal,
    /// daily: account value. monthly/ytd: value with external flows removed.
    #[serde(with = "rust_decimal::serde::float")]
    value: Decimal,
}

#[derive(Serialize)]
struct AccountPerf {
    account_id: Uuid,
    name: String,
    #[serde(with = "rust_decimal::serde::float_option")]
    pct: Option<Decimal>,
    /// Dollar gain over the window, excluding deposits and withdrawals.
    #[serde(with = "rust_decimal::serde::float_option")]
    gain: Option<Decimal>,
    points: Vec<Point>,
}

#[derive(Serialize)]
struct Perf {
    mode: String,
    accounts: Vec<AccountPerf>,
}

type Snap = (DateTime<Utc>, Decimal, Option<Decimal>, Option<Decimal>);

async fn performance(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<PerfQuery>,
) -> AppResult<Json<Perf>> {
    let mode_name = q.mode.unwrap_or_else(|| "daily".into());
    let mode: Mode = mode_name.parse().map_err(bad_request)?;
    let start = returns::window_start(mode, Utc::now());

    let accounts: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT a.id, COALESCE(a.display_name, a.name)
         FROM accounts a
         JOIN plaid_items i ON i.id = a.item_id AND i.removed_at IS NULL
         WHERE a.user_id = $1 AND a.is_active AND a.tab = 'investment'
         ORDER BY a.name, a.id",
    )
    .bind(user.user_id)
    .fetch_all(&state.db)
    .await?;

    let mut out = Vec::with_capacity(accounts.len());
    for (account_id, name) in accounts {
        let snaps: Vec<Snap> = sqlx::query_as(
            "SELECT snapshot_at, dollar_value, day_pct, day_gain
             FROM portfolio_history
             WHERE account_id = $1 AND snapshot_at >= $2
             ORDER BY snapshot_at",
        )
        .bind(account_id)
        .bind(start)
        .fetch_all(&state.db)
        .await?;

        let perf = match mode {
            Mode::Daily => daily(account_id, name, &snaps),
            Mode::Monthly | Mode::Ytd => windowed(&state, account_id, name, &snaps).await?,
        };
        out.push(perf);
    }
    Ok(Json(Perf { mode: mode_name, accounts: out }))
}

/// Price-only: each snapshot already stores its % versus the prior close, so purchases and
/// deposits made during the day cannot show up as performance.
fn daily(account_id: Uuid, name: String, snaps: &[Snap]) -> AccountPerf {
    let points: Vec<Point> = snaps
        .iter()
        .filter_map(|(t, value, pct, _)| pct.map(|pct| Point { t: *t, pct, value: *value }))
        .collect();
    AccountPerf {
        account_id,
        name,
        pct: snaps.iter().rev().find_map(|s| s.2),
        gain: snaps.last().and_then(|s| s.3),
        points,
    }
}

/// Flow-adjusted: last snapshot per market day, external flows placed on the day the
/// balance actually moved, then chained into a time-weighted return.
async fn windowed(
    state: &AppState,
    account_id: Uuid,
    name: String,
    snaps: &[Snap],
) -> AppResult<AccountPerf> {
    let series: Vec<(DateTime<Utc>, Decimal)> = snaps.iter().map(|s| (s.0, s.1)).collect();
    let days = returns::downsample_daily(&series);

    // Backfilled history is today's holdings at old prices, so it contains none of the
    // deposits and withdrawals made earlier. Only count flows after live tracking began.
    let live_start: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(snapshot_at) FROM portfolio_history WHERE account_id = $1 AND source = 'live'",
    )
    .bind(account_id)
    .fetch_one(&state.db)
    .await?;

    let flows: Vec<Flow> = match live_start {
        Some(ls) => {
            let rows: Vec<(chrono::NaiveDate, Decimal)> = sqlx::query_as(
                "SELECT flow_date, flow_in FROM external_flows
                 WHERE account_id = $1 AND flow_date > $2",
            )
            .bind(account_id)
            .bind(returns::market_day(ls))
            .fetch_all(&state.db)
            .await?;
            rows.into_iter().map(|(date, amount)| Flow { date, amount }).collect()
        }
        None => Vec::new(),
    };

    let placed = returns::assign_flows(&flows, &days);
    let series = returns::flow_adjusted_series(&days, &placed);

    let pct = series.last().map(|p| p.cum_pct);
    let gain = match (series.first(), series.last()) {
        (Some(first), Some(last)) => Some(last.adjusted_value - first.adjusted_value),
        _ => None,
    };
    let points = series
        .into_iter()
        .map(|p| Point { t: p.ts, pct: p.cum_pct, value: p.adjusted_value })
        .collect();
    Ok(AccountPerf { account_id, name, pct, gain, points })
}

