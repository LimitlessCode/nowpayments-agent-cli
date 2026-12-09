//! Payout-address validation: the one preflight that works with an API key alone.

use serde::Serialize;

use crate::types::validate::check_code;
use crate::{Error, Result};

/// Request body for `POST /v1/payout/validate-address`.
///
/// This endpoint answers a single question — "can this address receive this currency?" — and it is
/// reachable with `x-api-key` only, unlike the payout endpoints that need a JWT. That makes it the
/// right check to run when an address arrives from an untrusted message.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ValidateAddressRequest {
    /// The candidate address, exactly as it will be paid.
    pub address: String,
    /// Ticker the address would receive, e.g. `usdcbase`.
    pub currency: String,
    /// Memo/tag, for chains that need one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_id: Option<String>,
}

impl ValidateAddressRequest {
    /// A check for `address` receiving `currency`.
    pub fn new(address: impl Into<String>, currency: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            currency: currency.into(),
            extra_id: None,
        }
    }

    /// Attach a memo/tag.
    pub fn extra_id(mut self, extra_id: impl Into<String>) -> Self {
        self.extra_id = Some(extra_id.into());
        self
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let address = self.address.trim();
        if address.is_empty() {
            return Err(Error::Invalid("address is empty".to_string()));
        }
        if address.chars().any(char::is_whitespace) || address.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "address contains whitespace or control characters".to_string(),
            ));
        }
        check_code("currency", &self.currency).map_err(Error::Invalid)
    }
}

/// What the API said about an address.
///
/// A valid address answers `200` with the plain text body `OK`, not JSON, so the message is kept as
/// the raw text rather than parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAddress {
    /// The address that was checked, as submitted.
    pub address: String,
    /// The currency it was checked for.
    pub currency: String,
    /// The API's own words. `"OK"` on success.
    pub message: String,
}

impl ValidatedAddress {
    /// Whether the address is payable.
    ///
    /// Only a successful call produces this type at all — an invalid address is an
    /// [`Error::Api`] with the API's explanation — so this is always `true`. It exists so callers
    /// can read intent from the value rather than from the absence of an error.
    pub fn is_valid(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_addresses_that_could_inject_into_a_request() {
        assert!(ValidateAddressRequest::new("", "usdcbase")
            .validate()
            .is_err());
        assert!(ValidateAddressRequest::new("0x12\n34", "usdcbase")
            .validate()
            .is_err());
        assert!(ValidateAddressRequest::new("0x1234", "")
            .validate()
            .is_err());
        assert!(ValidateAddressRequest::new("0x1234", "usdc base")
            .validate()
            .is_err());
        assert!(ValidateAddressRequest::new("0x1234", "usdcbase")
            .validate()
            .is_ok());
    }
}
