//! Pricing calls: the smallest payment the API will accept, and a crypto estimate.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::types::validate::{check_amount, check_code, problems};

/// Query for `GET /min-amount`: how little can the payer send for this pair?
#[derive(Debug, Clone, PartialEq)]
pub struct MinAmountRequest {
    /// Currency the payer sends, e.g. `btc`.
    pub currency_from: String,
    /// Currency you receive (or a fiat code when `is_fixed_rate` is on), e.g. `usd`.
    pub currency_to: String,
    /// Also return the minimum expressed in this fiat currency.
    pub fiat_equivalent: Option<String>,
    /// Check the fixed-rate minimum instead of the floating-rate one.
    pub is_fixed_rate: Option<bool>,
    /// Account for the fee being paid by the payer.
    pub is_fee_paid_by_user: Option<bool>,
}

impl MinAmountRequest {
    /// Minimum for a plain from/to pair, floating rate.
    pub fn new(currency_from: impl Into<String>, currency_to: impl Into<String>) -> Self {
        Self {
            currency_from: currency_from.into(),
            currency_to: currency_to.into(),
            fiat_equivalent: None,
            is_fixed_rate: None,
            is_fee_paid_by_user: None,
        }
    }

    /// Add a fiat equivalent to the answer.
    pub fn fiat_equivalent(mut self, currency: impl Into<String>) -> Self {
        self.fiat_equivalent = Some(currency.into());
        self
    }

    /// Ask about the fixed-rate minimum.
    pub fn fixed_rate(mut self, yes: bool) -> Self {
        self.is_fixed_rate = Some(yes);
        self
    }

    /// Ask about the minimum when the payer covers the fee.
    pub fn fee_paid_by_user(mut self, yes: bool) -> Self {
        self.is_fee_paid_by_user = Some(yes);
        self
    }

    /// Reject nonsense before it becomes a 400 from the API.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        issues.extend(check_code("currency_from", &self.currency_from).err());
        issues.extend(check_code("currency_to", &self.currency_to).err());
        if let Some(fiat) = &self.fiat_equivalent {
            issues.extend(check_code("fiat_equivalent", fiat).err());
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid(problems(issues)))
        }
    }

    /// The endpoint's query string, with optional flags only when set.
    pub(crate) fn to_query(&self) -> Vec<(&'static str, String)> {
        let mut query = vec![
            ("currency_from", self.currency_from.clone()),
            ("currency_to", self.currency_to.clone()),
        ];
        if let Some(fiat) = &self.fiat_equivalent {
            query.push(("fiat_equivalent", fiat.clone()));
        }
        if let Some(flag) = self.is_fixed_rate {
            query.push(("is_fixed_rate", flag.to_string()));
        }
        if let Some(flag) = self.is_fee_paid_by_user {
            query.push(("is_fee_paid_by_user", flag.to_string()));
        }
        query
    }
}

/// Answer from `GET /min-amount`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinAmount {
    /// Pair the API priced, echoed back.
    pub currency_from: String,
    /// Pair the API priced, echoed back.
    pub currency_to: String,
    /// The smallest amount that will be accepted, in `currency_from`.
    #[serde(deserialize_with = "crate::types::de_f64")]
    pub min_amount: f64,
    /// The same minimum in fiat, when `fiat_equivalent` was requested.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub fiat_equivalent: Option<f64>,
    /// Anything new the API starts returning, kept without breaking the parse.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

/// Query for `GET /estimate`: how much crypto a given amount is worth right now.
#[derive(Debug, Clone, PartialEq)]
pub struct EstimateRequest {
    /// Amount in `currency_from`.
    pub amount: f64,
    /// Currency you are converting from, e.g. `usd`.
    pub currency_from: String,
    /// Currency you are converting to, e.g. `btc`.
    pub currency_to: String,
}

impl EstimateRequest {
    /// A plain conversion query.
    pub fn new(
        amount: f64,
        currency_from: impl Into<String>,
        currency_to: impl Into<String>,
    ) -> Self {
        Self {
            amount,
            currency_from: currency_from.into(),
            currency_to: currency_to.into(),
        }
    }

    /// Reject nonsense before it becomes a 400 from the API.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        issues.extend(check_amount("amount", self.amount).err());
        issues.extend(check_code("currency_from", &self.currency_from).err());
        issues.extend(check_code("currency_to", &self.currency_to).err());
        if issues.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid(problems(issues)))
        }
    }

    /// The endpoint's query string.
    pub(crate) fn to_query(&self) -> Vec<(&'static str, String)> {
        vec![
            ("amount", self.amount.to_string()),
            ("currency_from", self.currency_from.clone()),
            ("currency_to", self.currency_to.clone()),
        ]
    }
}

/// Answer from `GET /estimate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Estimate {
    /// Currency that was converted from, echoed back.
    pub currency_from: String,
    /// Amount that was converted from, echoed back.
    #[serde(deserialize_with = "crate::types::de_f64")]
    pub amount_from: f64,
    /// Currency that was converted to, echoed back.
    pub currency_to: String,
    /// What you would get, before fees.
    #[serde(deserialize_with = "crate::types::de_f64")]
    pub estimated_amount: f64,
    /// Anything new the API starts returning.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}
