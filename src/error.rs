//! One error type for every way a call can fail.

use crate::types::PaymentStatus;

/// Everything that can go wrong while talking to NOWPayments.
///
/// It is `#[non_exhaustive]`: match with a `_` arm so new variants stay non-breaking.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The API answered with a non-2xx status. `details` is the `errors` array when present.
    #[error("NOWPayments API error {status}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Best-effort human message pulled out of the response body.
        message: String,
        /// Extra validation messages, if the API sent any.
        details: Vec<String>,
    },

    /// The request never produced a usable response: DNS, TLS, connection, timeout.
    #[error("could not reach the NOWPayments API: {0}")]
    Http(#[from] reqwest::Error),

    /// The response body did not match the shape we expected.
    #[error("unexpected response from the API (HTTP {status}): {source}")]
    Decode {
        /// HTTP status code.
        status: u16,
        /// Body we failed to parse, capped at 2 KB so logs stay readable.
        body: String,
        /// The underlying serde error.
        #[source]
        source: serde_json::Error,
    },

    /// We refused the call before sending it (bad amount, empty currency, ...).
    #[error("invalid request: {0}")]
    Invalid(String),

    /// The spend policy refused the payment outright.
    #[error("spend refused by policy: {0}")]
    Refused(String),

    /// The spend policy wants a human to approve this specific payment first.
    #[error("spend needs approval: {0}")]
    NeedsApproval(String),

    /// `wait_for_payment` gave up before the payment reached a final status.
    #[error("timed out waiting for payment {payment_id}; last status was {last}")]
    WaitTimeout {
        /// The payment we were watching.
        payment_id: String,
        /// The last status we saw, useful for the next call.
        last: PaymentStatus,
    },

    /// The IPN body and the `x-nowpayments-sig` header disagree.
    #[error("IPN signature does not match the request body")]
    InvalidSignature,

    /// The IPN body was not a JSON object, so there is nothing to sign.
    #[error("IPN body is not a JSON object")]
    InvalidIpnBody,

    /// JSON (de)serialisation outside of a response body, e.g. building CLI output.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Short machine-readable name, handy for agent tool output.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Api { .. } => "api",
            Error::Http(_) => "http",
            Error::Decode { .. } => "decode",
            Error::Invalid(_) => "invalid",
            Error::Refused(_) => "refused",
            Error::NeedsApproval(_) => "needs_approval",
            Error::WaitTimeout { .. } => "wait_timeout",
            Error::InvalidSignature => "invalid_signature",
            Error::InvalidIpnBody => "invalid_ipn_body",
            Error::Json(_) => "json",
        }
    }

    /// HTTP status, when there was one.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Error::Api { status, .. } => Some(*status),
            Error::Decode { status, .. } => Some(*status),
            Error::Http(err) => err.status().map(|s| s.as_u16()),
            _ => None,
        }
    }

    /// True when sending the exact same request again is reasonable.
    ///
    /// Only network failures, 429s and 5xx qualify. Note that retrying `create_payment`
    /// is never safe by itself — check the `order_id` first so you do not bill twice.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Http(_) => true,
            Error::Api { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    /// One sentence an agent can act on.
    pub fn agent_hint(&self) -> &'static str {
        match self {
            Error::Api { status, .. } if *status == 401 || *status == 403 => {
                "The API key is missing, wrong, or lacks access. Fix credentials; do not retry."
            }
            Error::Api { status, .. } if *status == 429 => {
                "Rate limited. Back off before retrying."
            }
            Error::Api { status, .. } if *status >= 500 => {
                "The API is failing. Retry with backoff; if this was create_payment, look the order up by order_id first."
            }
            Error::Api { .. } => {
                "The API rejected the request. Fix the parameters; retrying unchanged will fail again."
            }
            Error::Http(_) => "Network problem. Retry with backoff.",
            Error::Decode { .. } => {
                "The API returned something unexpected. Check the raw body; do not assume success."
            }
            Error::Invalid(_) => "Fix the request before sending it.",
            Error::Refused(_) => {
                "The spend policy refused this payment. Do not rephrase and retry; the limit is the answer."
            }
            Error::NeedsApproval(_) => {
                "A human must approve this payment. Surface it with the reason and wait."
            }
            Error::WaitTimeout { .. } => {
                "The payment has not settled yet. Poll the status again later or hand it to a human."
            }
            Error::InvalidSignature => {
                "Treat this webhook as forged or misconfigured. Do not fulfil on it."
            }
            Error::InvalidIpnBody => "Reject this webhook; the body is not a JSON object.",
            Error::Json(_) => "Internal JSON problem; report it.",
        }
    }
}

/// Shorthand for `Result<T, Error>`.
pub type Result<T> = std::result::Result<T, Error>;
