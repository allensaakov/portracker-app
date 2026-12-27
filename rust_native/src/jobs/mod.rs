//! Scheduled work, all in-process (no external cron needed):
//!   - every 5 minutes during market hours: refresh shared prices, snapshot portfolios
//!   - every 30 minutes: sync Plaid items that have not synced in 4 hours
//!   - once a day after the close: daily balance snapshots (net worth) and index closes
//!
//! If the service runs on more than one instance, add a Postgres advisory lock around each
//! job: they are idempotent, but they would double the Finnhub and Plaid calls.

pub mod schedule;
pub mod snapshots;

use std::time::Duration;

use chrono::{NaiveDate, Utc};
use tokio::time::{interval, MissedTickBehavior};
use uuid::Uuid;

use crate::{plaid::sync, prices::refresh, state::AppState};

pub fn spawn(state: AppState) {
    if !state.config.jobs_enabled {
        tracing::info!("background jobs disabled (ENABLE_JOBS)");
        return;
    }
    tokio::spawn(price_loop(state.clone()));
    tokio::spawn(plaid_sync_loop(state.clone()));
    tokio::spawn(daily_loop(state));
}

fn ticker(every: Duration) -> tokio::time::Interval {
    let mut t = interval(every);
    t.set_missed_tick_behavior(MissedTickBehavior::Skip);
    t
}

async fn price_loop(state: AppState) {
    let Some(client) = state.finnhub.clone() else {
        tracing::warn!("FINNHUB_API_KEY not set: price refresh is disabled");
        return;
    };
    let mut tick = ticker(Duration::from_secs(300));
    loop {
        tick.tick().await;
        let now = Utc::now();
        if !schedule::is_market_open(now) {
            continue;
        }
        match refresh::refresh_prices(&state.db, &client).await {
            Ok(s) => tracing::info!(updated = s.updated, requested = s.requested, "prices refreshed"),
            Err(e) => {
                tracing::error!(error = ?e, "price refresh failed");
                continue;
            }
        }
        match refresh::snapshot_portfolios(&state.db, now).await {
            Ok(n) => tracing::info!(accounts = n, "portfolio snapshots written"),
            Err(e) => tracing::error!(error = ?e, "portfolio snapshot failed"),
        }
    }
}

async fn plaid_sync_loop(state: AppState) {
    if state.plaid.is_none() || state.crypto.is_none() {
        tracing::warn!("plaid or token encryption not configured: periodic sync disabled");
        return;
    }
    let mut tick = ticker(Duration::from_secs(30 * 60));
    loop {
        tick.tick().await;
        let due: Result<Vec<Uuid>, _> = sqlx::query_scalar(
            "SELECT id FROM plaid_items
             WHERE removed_at IS NULL AND status = 'good'
               AND (last_synced_at IS NULL OR last_synced_at < now() - interval '4 hours')
             ORDER BY last_synced_at NULLS FIRST",
        )
        .fetch_all(&state.db)
        .await;
        let due = match due {
            Ok(ids) => ids,
            Err(e) => {
                tracing::error!(error = ?e, "listing items due for sync failed");
                continue;
            }
        };
        for id in due {
            if let Err(e) = sync::sync_item(&state, id).await {
                tracing::warn!(item_id = %id, error = ?e, "scheduled sync failed");
            }
        }
    }
}

async fn daily_loop(state: AppState) {
    let mut tick = ticker(Duration::from_secs(60));
    let mut last_balances: Option<NaiveDate> = None;
    let mut last_indices: Option<NaiveDate> = None;
    loop {
        tick.tick().await;
        let now = Utc::now();

        if let Some(day) = schedule::daily_due(now, last_balances) {
            match snapshots::snapshot_balances(&state.db, day).await {
                Ok(n) => {
                    tracing::info!(accounts = n, %day, "balance snapshots written");
                    last_balances = Some(day);
                }
                Err(e) => tracing::error!(error = ?e, "balance snapshot failed"),
            }
        }
        if let Some(day) = schedule::daily_due(now, last_indices) {
            if !schedule::is_weekend(day) {
                match refresh::record_index_closes(&state.db, day).await {
                    Ok(n) => tracing::info!(rows = n, %day, "index closes recorded"),
                    Err(e) => tracing::error!(error = ?e, "index close failed"),
                }
            }
            last_indices = Some(day);
        }
    }
}
