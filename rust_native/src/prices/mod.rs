//! Step 3. Finnhub quotes into the global `live_prices` table (cost scales with distinct
//! tickers, not users), per-account value snapshots into `portfolio_history`, and daily
//! index closes into `index_daily` (which replaces yfinance for the 30d/YTD index change).

pub mod finnhub;
pub mod refresh;
pub mod routes;