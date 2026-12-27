use std::time::Duration;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum PlaidError {
    #[error("plaid api error {code} ({kind})")]
    Api { code: String, kind: String, message: String },
    #[error("plaid transport error: {0}")]
    Transport(String),
    #[error("plaid response decode error: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// Brokerages: holdings and investment transactions.
    Investments,
    /// Banks and cards: balances and transactions.
    Banking,
}

// ---- response types: only the fields we use, tolerant of nulls and missing keys ----

#[derive(Debug, Default, Deserialize)]
pub struct Balances {
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub current: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub available: Option<Decimal>,
    #[serde(default)]
    pub iso_currency_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PlaidAccount {
    pub account_id: String,
    pub name: String,
    #[serde(default)]
    pub official_name: Option<String>,
    #[serde(default)]
    pub mask: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub balances: Balances,
}

#[derive(Debug, Deserialize)]
pub struct PlaidSecurity {
    pub security_id: String,
    #[serde(default)]
    pub ticker_symbol: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub security_type: Option<String>,
    #[serde(default)]
    pub is_cash_equivalent: Option<bool>,
    #[serde(default)]
    pub iso_currency_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PlaidHolding {
    pub account_id: String,
    pub security_id: String,
    #[serde(with = "rust_decimal::serde::float")]
    pub quantity: Decimal,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub cost_basis: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub institution_price: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub institution_value: Option<Decimal>,
    #[serde(default)]
    pub institution_price_as_of: Option<NaiveDate>,
}

#[derive(Debug, Default, Deserialize)]
pub struct HoldingsResp {
    #[serde(default)]
    pub holdings: Vec<PlaidHolding>,
    #[serde(default)]
    pub securities: Vec<PlaidSecurity>,
}

#[derive(Debug, Deserialize)]
pub struct PlaidInvTx {
    pub investment_transaction_id: String,
    pub account_id: String,
    #[serde(default)]
    pub security_id: Option<String>,
    pub date: NaiveDate,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub quantity: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub amount: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub price: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub fees: Option<Decimal>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subtype: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PersonalFinanceCategory {
    #[serde(default)]
    pub primary: Option<String>,
    #[serde(default)]
    pub detailed: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PlaidTx {
    pub transaction_id: String,
    pub account_id: String,
    #[serde(with = "rust_decimal::serde::float")]
    pub amount: Decimal,
    pub date: NaiveDate,
    #[serde(default)]
    pub authorized_date: Option<NaiveDate>,
    pub name: String,
    #[serde(default)]
    pub merchant_name: Option<String>,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub personal_finance_category: Option<PersonalFinanceCategory>,
    #[serde(default)]
    pub iso_currency_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RemovedTx {
    pub transaction_id: String,
}

#[derive(Debug, Deserialize)]
pub struct SyncPage {
    #[serde(default)]
    pub added: Vec<PlaidTx>,
    #[serde(default)]
    pub modified: Vec<PlaidTx>,
    #[serde(default)]
    pub removed: Vec<RemovedTx>,
    pub next_cursor: String,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Deserialize)]
pub struct ExchangeResp {
    pub access_token: String,
    pub item_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ItemInfo {
    pub item_id: String,
    #[serde(default)]
    pub institution_id: Option<String>,
}

#[derive(Deserialize)]
struct LinkTokenResp {
    link_token: String,
}
#[derive(Deserialize)]
struct ItemGetResp {
    item: ItemInfo,
}
#[derive(Deserialize)]
struct InstResp {
    institution: InstInfo,
}
#[derive(Deserialize)]
struct InstInfo {
    name: String,
}
#[derive(Deserialize)]
struct AccountsResp {
    accounts: Vec<PlaidAccount>,
}
#[derive(Default, Deserialize)]
struct InvTxResp {
    #[serde(default)]
    investment_transactions: Vec<PlaidInvTx>,
    #[serde(default)]
    securities: Vec<PlaidSecurity>,
    #[serde(default)]
    total_investment_transactions: i64,
}

pub struct PlaidClient {
    http: reqwest::Client,
    base_url: String,
    client_id: String,
    secret: String,
}

impl PlaidClient {
    pub fn new(base_url: &str, client_id: &str, secret: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("build http client"),
            base_url: base_url.trim_end_matches('/').to_string(),
            client_id: client_id.to_string(),
            secret: secret.to_string(),
        }
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, mut body: Value) -> Result<T, PlaidError> {
        let obj = body.as_object_mut().expect("plaid request body must be an object");
        obj.insert("client_id".into(), json!(self.client_id));
        obj.insert("secret".into(), json!(self.secret));

        let resp = self
            .http
            .post(format!("{}{}", self.base_url, path))
            .json(&body)
            .send()
            .await
            .map_err(|e| PlaidError::Transport(e.without_url().to_string()))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| PlaidError::Transport(e.without_url().to_string()))?;

        if !status.is_success() {
            #[derive(Default, Deserialize)]
            struct ApiErr {
                error_code: Option<String>,
                error_type: Option<String>,
                error_message: Option<String>,
            }
            let e: ApiErr = serde_json::from_slice(&bytes).unwrap_or_default();
            return Err(PlaidError::Api {
                code: e.error_code.unwrap_or_else(|| format!("HTTP_{}", status.as_u16())),
                kind: e.error_type.unwrap_or_default(),
                message: e.error_message.unwrap_or_default(),
            });
        }
        serde_json::from_slice(&bytes).map_err(|e| PlaidError::Decode(e.to_string()))
    }

    pub async fn link_token_create(
        &self,
        user_id: Uuid,
        kind: LinkKind,
        webhook: Option<&str>,
    ) -> Result<String, PlaidError> {
        let products = match kind {
            LinkKind::Investments => json!(["investments"]),
            LinkKind::Banking => json!(["transactions"]),
        };
        let mut body = json!({
            "user": { "client_user_id": user_id.to_string() },
            "client_name": "Portracker",
            "country_codes": ["US"],
            "language": "en",
            "products": products,
        });
        if let Some(url) = webhook {
            if let Some(object) = body.as_object_mut() {
                object.insert("webhook".to_owned(), json!(url));
            }
        }
        let resp: LinkTokenResp = self.post("/link/token/create", body).await?;
        Ok(resp.link_token)
    }

    pub async fn exchange_public_token(&self, public_token: &str) -> Result<ExchangeResp, PlaidError> {
        self.post("/item/public_token/exchange", json!({ "public_token": public_token })).await
    }

    pub async fn item_get(&self, access_token: &str) -> Result<ItemInfo, PlaidError> {
        let resp: ItemGetResp =
            self.post("/item/get", json!({ "access_token": access_token })).await?;
        Ok(resp.item)
    }

    pub async fn institution_name(&self, institution_id: &str) -> Result<String, PlaidError> {
        let resp: InstResp = self
            .post(
                "/institutions/get_by_id",
                json!({ "institution_id": institution_id, "country_codes": ["US"] }),
            )
            .await?;
        Ok(resp.institution.name)
    }

    /// Cached balances; cheaper than `/accounts/balance/get` and fine for net worth.
    pub async fn accounts_get(&self, access_token: &str) -> Result<Vec<PlaidAccount>, PlaidError> {
        let resp: AccountsResp =
            self.post("/accounts/get", json!({ "access_token": access_token })).await?;
        Ok(resp.accounts)
    }

    pub async fn investments_holdings_get(&self, access_token: &str) -> Result<HoldingsResp, PlaidError> {
        self.post("/investments/holdings/get", json!({ "access_token": access_token })).await
    }

    pub async fn investments_transactions_get(
        &self,
        access_token: &str,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<(Vec<PlaidInvTx>, Vec<PlaidSecurity>), PlaidError> {
        let mut txs: Vec<PlaidInvTx> = Vec::new();
        let mut securities: Vec<PlaidSecurity> = Vec::new();
        loop {
            let resp: InvTxResp = self
                .post(
                    "/investments/transactions/get",
                    json!({
                        "access_token": access_token,
                        "start_date": start.to_string(),
                        "end_date": end.to_string(),
                        "options": { "count": 500, "offset": txs.len() },
                    }),
                )
                .await?;
            let got = resp.investment_transactions.len();
            securities.extend(resp.securities);
            txs.extend(resp.investment_transactions);
            if got == 0 || txs.len() as i64 >= resp.total_investment_transactions {
                break;
            }
        }
        Ok((txs, securities))
    }

    pub async fn transactions_sync(
        &self,
        access_token: &str,
        cursor: Option<&str>,
    ) -> Result<SyncPage, PlaidError> {
        let mut body = json!({ "access_token": access_token, "count": 500 });
        if let Some(c) = cursor {
            if let Some(object) = body.as_object_mut() {
                object.insert("cursor".to_owned(), json!(c));
            }
        }
        self.post("/transactions/sync", body).await
    }

    pub async fn item_remove(&self, access_token: &str) -> Result<(), PlaidError> {
        let _: Value = self.post("/item/remove", json!({ "access_token": access_token })).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn decimals_survive_json_floats() {
        let tx: PlaidInvTx = serde_json::from_value(json!({
            "investment_transaction_id": "t", "account_id": "a", "date": "2026-10-30",
            "amount": -43.42, "quantity": 0.0, "price": 1.0, "type": "cash", "subtype": "dividend"
        }))
        .unwrap();
        assert_eq!(tx.amount, Some(dec!(-43.42)));
        assert_eq!(tx.fees, None);
        assert_eq!(tx.security_id, None);
    }

    #[test]
    fn account_with_null_balances_parses() {
        let a: PlaidAccount = serde_json::from_value(json!({
            "account_id": "x", "name": "Credit", "type": "credit", "subtype": "credit card",
            "balances": { "available": null, "current": 250.25, "iso_currency_code": null }
        }))
        .unwrap();
        assert_eq!(a.balances.current, Some(dec!(250.25)));
        assert_eq!(a.balances.available, None);
        assert!(a.mask.is_none());
    }

    #[test]
    fn sync_page_tolerates_missing_arrays() {
        let p: SyncPage =
            serde_json::from_value(json!({ "next_cursor": "c1", "has_more": false })).unwrap();
        assert!(p.added.is_empty() && p.removed.is_empty());
    }
}
