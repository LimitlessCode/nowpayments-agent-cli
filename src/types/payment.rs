//! Payments: the request builder, the response, its status enum, and the compact
//! "what should the agent do now" view.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::error::Error;
use crate::types::validate::{check_amount, check_code, check_http_url, problems};
use crate::types::Id;

/// Where a payment is in its lifecycle.
///
/// Anything the API introduces later is kept in [`PaymentStatus::Other`] instead of
/// failing the parse, so a new status can never silently read as "paid".
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PaymentStatus {
    /// Created, waiting for the payer to send funds.
    Waiting,
    /// Funds seen on chain, collecting confirmations.
    Confirming,
    /// Enough confirmations; NOWPayments is clearing it.
    Confirmed,
    /// Funds are being sent to your wallet.
    Sending,
    /// The payer sent less than the asked amount.
    PartiallyPaid,
    /// Settled. This is the only status that means "deliver".
    Finished,
    /// Something broke. Do not deliver.
    Failed,
    /// Funds were returned to the payer. Do not deliver.
    Refunded,
    /// The payment window closed without full payment.
    Expired,
    /// A status this crate does not know yet. Keep the raw text.
    Other(String),
}

impl PaymentStatus {
    /// The API's own spelling, e.g. `"partially_paid"`.
    pub fn as_str(&self) -> &str {
        match self {
            PaymentStatus::Waiting => "waiting",
            PaymentStatus::Confirming => "confirming",
            PaymentStatus::Confirmed => "confirmed",
            PaymentStatus::Sending => "sending",
            PaymentStatus::PartiallyPaid => "partially_paid",
            PaymentStatus::Finished => "finished",
            PaymentStatus::Failed => "failed",
            PaymentStatus::Refunded => "refunded",
            PaymentStatus::Expired => "expired",
            PaymentStatus::Other(raw) => raw,
        }
    }

    /// True when no further status change is expected.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            PaymentStatus::Finished
                | PaymentStatus::Failed
                | PaymentStatus::Refunded
                | PaymentStatus::Expired
        )
    }

    /// True only for `finished`.
    pub fn is_success(&self) -> bool {
        matches!(self, PaymentStatus::Finished)
    }

    /// Terminal, but not successful.
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            PaymentStatus::Failed | PaymentStatus::Refunded | PaymentStatus::Expired
        )
    }

    /// Still moving.
    pub fn is_pending(&self) -> bool {
        !self.is_terminal()
    }

    /// What an agent should do while in this status.
    pub fn next_action(&self) -> NextAction {
        match self {
            PaymentStatus::Waiting => NextAction::AwaitTransfer,
            PaymentStatus::Confirming
            | PaymentStatus::Confirmed
            | PaymentStatus::Sending
            | PaymentStatus::Other(_) => NextAction::Monitor,
            PaymentStatus::PartiallyPaid => NextAction::CollectShortfall,
            PaymentStatus::Finished => NextAction::Fulfil,
            PaymentStatus::Failed | PaymentStatus::Refunded | PaymentStatus::Expired => {
                NextAction::DoNotFulfil
            }
        }
    }
}

impl fmt::Display for PaymentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PaymentStatus {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim() {
            "waiting" => PaymentStatus::Waiting,
            "confirming" => PaymentStatus::Confirming,
            "confirmed" => PaymentStatus::Confirmed,
            "sending" => PaymentStatus::Sending,
            "partially_paid" => PaymentStatus::PartiallyPaid,
            "finished" => PaymentStatus::Finished,
            "failed" => PaymentStatus::Failed,
            "refunded" => PaymentStatus::Refunded,
            "expired" => PaymentStatus::Expired,
            other => PaymentStatus::Other(other.to_string()),
        })
    }
}

impl Serialize for PaymentStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PaymentStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StatusVisitor;

        impl Visitor<'_> for StatusVisitor {
            type Value = PaymentStatus;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a payment status such as \"waiting\" or \"finished\"")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<PaymentStatus, E> {
                Ok(PaymentStatus::from_str(v).unwrap())
            }
        }

        // `deserialize_str` rather than `deserialize_any`: status is always a string,
        // and this gives a clear error when it is not.
        deserializer.deserialize_str(StatusVisitor)
    }
}

/// The one thing an agent should do next. Kept separate from the status so callers can
/// branch on intent without mapping nine strings themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextAction {
    /// Show the address and amount, then come back and poll.
    AwaitTransfer,
    /// Funds are on the way. Poll, but do not deliver yet.
    Monitor,
    /// Underpaid. Ask for the shortfall or wait for a top-up.
    CollectShortfall,
    /// Settled. Deliver the goods or service.
    Fulfil,
    /// Money will not arrive. Do not deliver.
    DoNotFulfil,
}

impl NextAction {
    /// Stable machine name.
    pub fn as_str(&self) -> &'static str {
        match self {
            NextAction::AwaitTransfer => "await_transfer",
            NextAction::Monitor => "monitor",
            NextAction::CollectShortfall => "collect_shortfall",
            NextAction::Fulfil => "fulfil",
            NextAction::DoNotFulfil => "do_not_fulfil",
        }
    }

    /// One short sentence for a model or a log line.
    pub fn advice(&self) -> &'static str {
        match self {
            NextAction::AwaitTransfer => {
                "show the payer the address and amount, then poll again in ~30s"
            }
            NextAction::Monitor => "funds spotted on chain; keep polling, do not fulfil yet",
            NextAction::CollectShortfall => {
                "underpaid; ask for the remaining amount or wait for a top-up"
            }
            NextAction::Fulfil => "settled; deliver the goods or service",
            NextAction::DoNotFulfil => {
                "do not deliver; create a new payment if the order is still wanted"
            }
        }
    }
}

impl fmt::Display for NextAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request body for `POST /payment`.
///
/// Build it with [`CreatePayment::new`] and the chained setters. `order_id` is your
/// reconciliation handle — set it, store it, and look orders up by it before retrying a
/// create call that may have succeeded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePayment {
    /// Fiat amount to charge, e.g. `50.0`.
    pub price_amount: f64,
    /// Currency of `price_amount`, e.g. `"usd"`.
    pub price_currency: String,
    /// Currency the payer sends, e.g. `"btc"`.
    pub pay_currency: String,
    /// Override the converted crypto amount. Usually leave this out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pay_amount: Option<f64>,
    /// Webhook URL for status updates. Needed if you want IPNs instead of polling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipn_callback_url: Option<String>,
    /// Your order identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Human-readable description shown to the payer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_description: Option<String>,
    /// Extra payment against an existing purchase (for topping up an underpayment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase_id: Option<String>,
    /// Send the funds somewhere other than your dashboard wallet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_address: Option<String>,
    /// Required whenever `payout_address` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_currency: Option<String>,
    /// Memo/tag for the payout address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_extra_id: Option<String>,
    /// Lock the rate for ten minutes instead of using the live rate.
    ///
    /// Serialised as `is_fixed_rate`; the API ignores a bare `fixed_rate` field, which silently
    /// downgrades the payment to a floating-rate quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fixed_rate: Option<bool>,
    /// Bill the exchange fee to the payer rather than absorbing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fee_paid_by_user: Option<bool>,
}

impl CreatePayment {
    /// A payment for `price_amount` in `price_currency`, paid in `pay_currency`.
    pub fn new(
        price_amount: f64,
        price_currency: impl Into<String>,
        pay_currency: impl Into<String>,
    ) -> Self {
        Self {
            price_amount,
            price_currency: price_currency.into(),
            pay_currency: pay_currency.into(),
            pay_amount: None,
            ipn_callback_url: None,
            order_id: None,
            order_description: None,
            purchase_id: None,
            payout_address: None,
            payout_currency: None,
            payout_extra_id: None,
            is_fixed_rate: None,
            is_fee_paid_by_user: None,
        }
    }

    /// Attach your order identifier.
    pub fn order_id(mut self, order_id: impl Into<String>) -> Self {
        self.order_id = Some(order_id.into());
        self
    }

    /// Describe the order for the payer.
    pub fn order_description(mut self, description: impl Into<String>) -> Self {
        self.order_description = Some(description.into());
        self
    }

    /// Receive status updates at this URL.
    pub fn ipn_callback_url(mut self, url: impl Into<String>) -> Self {
        self.ipn_callback_url = Some(url.into());
        self
    }

    /// Top up an existing purchase instead of starting a new one.
    pub fn purchase_id(mut self, purchase_id: impl Into<String>) -> Self {
        self.purchase_id = Some(purchase_id.into());
        self
    }

    /// Pay out to a custom address; `payout_currency` must be set too.
    pub fn payout(mut self, address: impl Into<String>, currency: impl Into<String>) -> Self {
        self.payout_address = Some(address.into());
        self.payout_currency = Some(currency.into());
        self
    }

    /// Memo/tag for the payout address.
    pub fn payout_extra_id(mut self, extra_id: impl Into<String>) -> Self {
        self.payout_extra_id = Some(extra_id.into());
        self
    }

    /// Lock the exchange rate for ten minutes (sent as `is_fixed_rate`).
    ///
    /// The lock is shorter than a Monero confirmation window, so a fixed-rate XMR payment can expire
    /// before it is confirmed. Prefer the floating rate unless the payer is fast and the amount is
    /// small.
    pub fn fixed_rate(mut self, yes: bool) -> Self {
        self.is_fixed_rate = Some(yes);
        self
    }

    /// Charge the fee to the payer.
    pub fn fee_paid_by_user(mut self, yes: bool) -> Self {
        self.is_fee_paid_by_user = Some(yes);
        self
    }

    /// Override the crypto amount instead of letting the API convert `price_amount`.
    pub fn pay_amount(mut self, amount: f64) -> Self {
        self.pay_amount = Some(amount);
        self
    }

    /// Catch the mistakes that would otherwise be a 400 round trip.
    pub fn validate(&self) -> crate::error::Result<()> {
        let mut issues = Vec::new();
        issues.extend(check_amount("price_amount", self.price_amount).err());
        issues.extend(check_code("price_currency", &self.price_currency).err());
        issues.extend(check_code("pay_currency", &self.pay_currency).err());
        if let Some(amount) = self.pay_amount {
            issues.extend(check_amount("pay_amount", amount).err());
        }
        if let Some(url) = &self.ipn_callback_url {
            issues.extend(check_http_url("ipn_callback_url", url).err());
        }
        // The API requires the two together; catching it here saves a confusing 400.
        if self.payout_address.is_some() && self.payout_currency.is_none() {
            issues.push("payout_currency is required when payout_address is set".to_string());
        }
        if self.payout_currency.is_some() && self.payout_address.is_none() {
            issues.push("payout_address is required when payout_currency is set".to_string());
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid(problems(issues)))
        }
    }
}

/// A payment as the API reports it, from create or status.
///
/// Optional fields stay optional: create and status responses differ slightly, and the
/// API adds fields over time. Unknown fields land in [`Payment::extra`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Payment {
    /// The payment's own ID. Use it for status checks.
    pub payment_id: Id,
    /// Current lifecycle status.
    pub payment_status: PaymentStatus,

    /// Address the payer must send funds to.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub pay_address: Option<String>,
    /// Memo/tag the payment needs on chains that support them.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub payin_extra_id: Option<String>,
    /// What you asked for, in fiat.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub price_amount: Option<f64>,
    /// Currency of `price_amount`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub price_currency: Option<String>,
    /// What the payer owes, in crypto.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub pay_amount: Option<f64>,
    /// What has actually arrived so far.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub actually_paid: Option<f64>,
    /// What has arrived, valued in fiat.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub actually_paid_at_fiat: Option<f64>,
    /// Currency the payer sends.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub pay_currency: Option<String>,
    /// Your order identifier, echoed back.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub order_id: Option<String>,
    /// Description you supplied.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub order_description: Option<String>,
    /// Purchase this payment belongs to.
    #[serde(default)]
    pub purchase_id: Option<Id>,
    /// What lands in your wallet after conversion.
    #[serde(default, deserialize_with = "crate::types::de_opt_f64")]
    pub outcome_amount: Option<f64>,
    /// Currency of `outcome_amount`.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub outcome_currency: Option<String>,
    /// On-chain hash of the payout to you.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub payout_hash: Option<String>,
    /// On-chain hash of the payer's deposit.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub payin_hash: Option<String>,
    /// When the payment was created (ISO 8601).
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub created_at: Option<String>,
    /// When it last changed (ISO 8601).
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub updated_at: Option<String>,
    /// When the payment window is expected to close.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub expiration_estimate_date: Option<String>,
    /// Hard deadline for fixed-rate payments.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub valid_until: Option<String>,
    /// Whether the rate was locked.
    #[serde(default, deserialize_with = "crate::types::de_opt_bool")]
    pub is_fixed_rate: Option<bool>,
    /// Whether the payer covered the fee.
    #[serde(default, deserialize_with = "crate::types::de_opt_bool")]
    pub is_fee_paid_by_user: Option<bool>,
    /// Network the coin lives on.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub network: Option<String>,
    /// Contract address for token payments.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub smart_contract: Option<String>,
    /// Original payment, for a repeated deposit.
    #[serde(default)]
    pub parent_payment_id: Option<Id>,
    /// Invoice this payment was created from, if any.
    #[serde(default)]
    pub invoice_id: Option<Id>,
    /// Internal extra deposit IDs.
    #[serde(default)]
    pub payment_extra_ids: Option<Vec<Id>>,
    /// Fee breakdown, shape varies by payment type.
    #[serde(default)]
    pub fee: Option<Value>,
    /// Payment type, e.g. `"crypto2crypto"`.
    #[serde(
        default,
        rename = "type",
        deserialize_with = "crate::types::de_opt_string"
    )]
    pub kind: Option<String>,
    /// Everything we do not model.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

impl Payment {
    /// Convenience: the status enum.
    pub fn status(&self) -> &PaymentStatus {
        &self.payment_status
    }

    /// What to do next, derived from the status.
    pub fn next_action(&self) -> NextAction {
        self.payment_status.next_action()
    }

    /// How much of `pay_amount` is still missing, clamped at zero.
    pub fn amount_due(&self) -> Option<f64> {
        let owed = self.pay_amount?;
        let paid = self.actually_paid.unwrap_or(0.0);
        Some((owed - paid).max(0.0))
    }

    /// True when the payer sent more than the quoted amount.
    pub fn overpaid_by(&self) -> Option<f64> {
        let owed = self.pay_amount?;
        let paid = self.actually_paid.unwrap_or(0.0);
        Some((paid - owed).max(0.0))
    }

    /// Only `finished` counts as fully paid. `partially_paid` is not good enough.
    pub fn is_paid_in_full(&self) -> bool {
        self.payment_status.is_success()
    }

    /// Deadline the payer has to hit, if the API gave one.
    pub fn expires_at(&self) -> Option<&str> {
        self.valid_until
            .as_deref()
            .or(self.expiration_estimate_date.as_deref())
    }

    /// A small, token-friendly view for an LLM: the few fields a payment needs.
    pub fn brief(&self) -> PaymentBrief {
        PaymentBrief {
            payment_id: self.payment_id.to_string(),
            status: self.payment_status.as_str().to_string(),
            pay_address: self.pay_address.clone(),
            pay_amount: self.pay_amount,
            pay_currency: self.pay_currency.clone(),
            price_amount: self.price_amount,
            price_currency: self.price_currency.clone(),
            actually_paid: self.actually_paid,
            amount_due: self.amount_due(),
            order_id: self.order_id.clone(),
            expires_at: self.expires_at().map(str::to_string),
            next_action: self.next_action().as_str().to_string(),
        }
    }

    /// One sentence that works in a chat reply or an agent trace.
    pub fn summary(&self) -> String {
        let mut out = format!("payment {} is {}", self.payment_id, self.payment_status);
        if let Some(address) = &self.pay_address {
            match (self.pay_amount, &self.pay_currency) {
                (Some(amount), Some(currency)) => {
                    out.push_str(&format!(" — send {amount} {currency} to {address}"))
                }
                _ => out.push_str(&format!(" — send funds to {address}")),
            }
        }
        if let (Some(amount), Some(currency)) = (self.price_amount, &self.price_currency) {
            out.push_str(&format!(" for {amount} {currency}"));
        }
        if let Some(order) = &self.order_id {
            out.push_str(&format!(" (order {order})"));
        }
        out.push_str(&format!(". Next: {}.", self.next_action().advice()));
        out
    }
}

/// The compact view of a [`Payment`], safe to hand to a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaymentBrief {
    /// Payment ID.
    pub payment_id: String,
    /// Raw status string, e.g. `"waiting"`.
    pub status: String,
    /// Where to send funds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_address: Option<String>,
    /// How much to send, in crypto.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_amount: Option<f64>,
    /// Crypto currency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_currency: Option<String>,
    /// Fiat amount requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_amount: Option<f64>,
    /// Fiat currency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_currency: Option<String>,
    /// Received so far.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actually_paid: Option<f64>,
    /// Still outstanding, clamped at zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_due: Option<f64>,
    /// Your order ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// Deadline, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// One of `await_transfer`, `monitor`, `collect_shortfall`, `fulfil`, `do_not_fulfil`.
    pub next_action: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(status: &str) -> Payment {
        serde_json::from_value(json!({
            "payment_id": 1,
            "payment_status": status,
            "pay_address": "bc1qtestaddress",
            "pay_amount": 0.002,
            "actually_paid": 0.001,
            "pay_currency": "btc",
            "price_amount": 100,
            "price_currency": "usd",
            "order_id": "abc"
        }))
        .expect("sample payment")
    }

    #[test]
    fn only_finished_counts_as_paid() {
        assert!(sample("finished").is_paid_in_full());
        // Settled-looking but underpaid: still not deliverable.
        assert!(!sample("partially_paid").is_paid_in_full());
        assert!(!sample("failed").is_paid_in_full());
        assert!(!sample("on_hold").is_paid_in_full());
    }

    #[test]
    fn brief_carries_the_next_action() {
        let brief = sample("waiting").brief();
        assert_eq!(brief.next_action, "await_transfer");
        assert_eq!(brief.payment_id, "1");
        // Still owed: 0.002 - 0.001.
        assert!((brief.amount_due.unwrap() - 0.001).abs() < 1e-12);
    }

    #[test]
    fn unknown_status_is_kept_and_treated_as_pending() {
        let payment = sample("on_hold");
        assert_eq!(
            payment.payment_status,
            PaymentStatus::Other("on_hold".into())
        );
        assert!(!payment.payment_status.is_terminal());
        assert_eq!(payment.next_action(), NextAction::Monitor);
    }

    #[test]
    fn summary_reads_like_a_sentence() {
        let summary = sample("waiting").summary();
        assert!(summary.contains("payment 1 is waiting"));
        assert!(summary.contains("send 0.002 btc to bc1qtestaddress"));
        assert!(summary.contains("Next:"));
    }

    #[test]
    fn create_payment_catches_mismatched_payout_fields() {
        let request = CreatePayment::new(10.0, "usd", "btc").payout("address", "eth");
        assert!(request.validate().is_ok());

        let mut broken = CreatePayment::new(10.0, "usd", "btc");
        broken.payout_address = Some("address".into());
        assert!(broken.validate().is_err());
    }
}
