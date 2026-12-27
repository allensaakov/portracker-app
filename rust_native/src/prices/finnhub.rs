use std::time::Duration;

use rust_decimal::{prelude::FromPrimitive, Decimal};
use serde::Deserialize;

const DEFAULT_BASE: &str = "https://finnhub.io/api/v1";

#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    pub price: Decimal,
    pub prev_close: Decimal,
}

pub struct FinnhubClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    delay: Duration,
}

#[derive(Deserialize)]
struct RawQuote {
    c: Option<f64>,
    pc: Option<f64>,
}

impl FinnhubClient {
    pub fn new(api_key: &str, base_url: Option<&str>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("build http client"),
            base_url: base_url.unwrap_or(DEFAULT_BASE).trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            delay: Duration::from_millis(1100),
        }
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Pause to call between quotes so a refresh stays under the free-tier limit.
    pub async fn pace(&self) {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
    }

    /// `Ok(None)` means Finnhub has no price for this symbol (it answers with zeros).
    pub async fn quote(&self, ticker: &str) -> anyhow::Result<Option<Quote>> {
        for attempt in 0..3u32 {
            // The key goes in a header so it never appears in logged URLs or errors.
            let resp = self
                .http
                .get(format!("{}/quote", self.base_url))
                .query(&[("symbol", ticker)])
                .header("X-Finnhub-Token", &self.api_key)
                .send()
                .await
                .map_err(|e| anyhow::anyhow!("finnhub request failed: {}", e.without_url()))?;

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                tokio::time::sleep(Duration::from_secs(2u64.pow(attempt + 1))).await;
                continue;
            }
            if !resp.status().is_success() {
                anyhow::bail!("finnhub returned HTTP {} for {ticker}", resp.status());
            }
            let raw: RawQuote = resp.json().await?;
            return Ok(parse_quote(raw));
        }
        anyhow::bail!("finnhub rate limit persisted for {ticker}")
    }
}

fn parse_quote(raw: RawQuote) -> Option<Quote> {
    let price = Decimal::from_f64(raw.c?).filter(|p| *p > Decimal::ZERO)?;
    let prev_close = raw
        .pc
        .and_then(Decimal::from_f64)
        .filter(|p| *p > Decimal::ZERO)
        .unwrap_or(price);
    Some(Quote { price, prev_close })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn zero_price_means_unknown_symbol() {
        assert_eq!(parse_quote(RawQuote { c: Some(0.0), pc: Some(0.0) }), None);
        assert_eq!(parse_quote(RawQuote { c: None, pc: None }), None);
    }

    #[test]
    fn missing_previous_close_falls_back_to_price() {
        let q = parse_quote(RawQuote { c: Some(210.5), pc: None }).unwrap();
        assert_eq!(q, Quote { price: dec!(210.5), prev_close: dec!(210.5) });
    }

    #[test]
    fn normal_quote() {
        let q = parse_quote(RawQuote { c: Some(210.0), pc: Some(200.0) }).unwrap();
        assert_eq!((q.price, q.prev_close), (dec!(210), dec!(200)));
    }
}

