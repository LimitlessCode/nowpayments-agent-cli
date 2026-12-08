//! Currency listings. Three endpoints share these shapes: `/currencies`,
//! `/full-currencies` and `/merchant/coins`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One entry in a currency list. The API returns bare tickers by default, and full
/// objects from `/full-currencies`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CurrencyEntry {
    /// Just a ticker, e.g. `"btc"`.
    Ticker(String),
    /// A full record.
    Detailed(CurrencyInfo),
}

impl CurrencyEntry {
    /// Ticker for either shape.
    pub fn ticker(&self) -> Option<&str> {
        match self {
            CurrencyEntry::Ticker(t) => Some(t),
            CurrencyEntry::Detailed(info) => info.ticker.as_deref().or(info.code.as_deref()),
        }
    }
}

/// Answer from `GET /currencies`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Currencies {
    /// Everything a payer can send with your current wallet setup.
    #[serde(default)]
    pub currencies: Vec<CurrencyEntry>,
    /// Extra top-level fields the API may add.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

impl Currencies {
    /// Just the tickers, in API order.
    pub fn tickers(&self) -> Vec<&str> {
        self.currencies
            .iter()
            .filter_map(CurrencyEntry::ticker)
            .collect()
    }

    /// Case-insensitive check, so `"BTC"` finds `"btc"`.
    pub fn contains(&self, ticker: &str) -> bool {
        self.tickers()
            .iter()
            .any(|t| t.eq_ignore_ascii_case(ticker.trim()))
    }

    /// Full records, when the endpoint returned them.
    pub fn detailed(&self) -> impl Iterator<Item = &CurrencyInfo> {
        self.currencies.iter().filter_map(|entry| match entry {
            CurrencyEntry::Detailed(info) => Some(info),
            CurrencyEntry::Ticker(_) => None,
        })
    }
}

/// One currency record from `GET /full-currencies`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CurrencyInfo {
    /// Numeric ID.
    #[serde(default)]
    pub id: Option<u64>,
    /// Display name, e.g. `"Bitcoin"`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub name: Option<String>,
    /// Ticker, e.g. `"btc"`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub ticker: Option<String>,
    /// Code, sometimes uppercase, e.g. `"BTC"`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub code: Option<String>,
    /// Network the coin lives on, e.g. `"trx"`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub network: Option<String>,
    /// Decimals the network supports.
    #[serde(default)]
    pub network_precision: Option<i64>,
    /// Decimals the API uses when quoting amounts.
    #[serde(default)]
    pub precision: Option<i64>,
    /// Whether a memo/tag is needed to pay.
    #[serde(default, deserialize_with = "crate::types::de_opt_bool")]
    pub is_extra_id_supported: Option<bool>,
    /// Icon URL, when provided.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub logo_url: Option<String>,
    /// Everything else the API sends.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

/// Answer from `GET /full-currencies`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FullCurrencies {
    /// Detailed records for every supported coin.
    #[serde(default)]
    pub currencies: Vec<CurrencyInfo>,
    /// Extra top-level fields.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

/// Answer from `GET /merchant/coins`: the coins you enabled in the dashboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MerchantCoins {
    /// Coins you ticked in dashboard settings.
    #[serde(default, rename = "selectedCurrencies", alias = "selected_currencies")]
    pub selected_currencies: Vec<String>,
    /// Everything available to the account.
    #[serde(default)]
    pub currencies: Vec<CurrencyEntry>,
    /// Extra top-level fields.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

impl MerchantCoins {
    /// Tickers of everything available to the account.
    pub fn tickers(&self) -> Vec<&str> {
        self.currencies
            .iter()
            .filter_map(CurrencyEntry::ticker)
            .collect()
    }

    /// True when this coin is enabled for payments.
    pub fn is_selected(&self, ticker: &str) -> bool {
        self.selected_currencies
            .iter()
            .any(|t| t.eq_ignore_ascii_case(ticker.trim()))
    }
}
