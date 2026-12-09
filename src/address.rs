//! Payout addresses as parsed, untrusted input.
//!
//! An address usually arrives inside a message, a tool result or a web page, which makes it the one
//! field an attacker gets to choose. Parsing here does three jobs: decide what kind of address it
//! is, reject the shapes that are certainly wrong (typos, the zero address, embedded whitespace or
//! control characters), and produce a normalised form to compare against an allowlist.
//!
//! It does *not* prove the address exists or is spendable — for that, ask the API with
//! [`crate::Client::validate_payout_address`].

use std::fmt;

use crate::{Error, Result};

/// The address families this crate knows how to talk about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AddressKind {
    /// `0x` + 40 hex characters: Base, Ethereum and every other EVM chain.
    Evm,
    /// Base58, 32–44 characters: Solana.
    Solana,
    /// Something else. Accepted as opaque bytes, never treated as a known chain.
    Other,
}

impl AddressKind {
    /// Stable lowercase name, for JSON output and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            AddressKind::Evm => "evm",
            AddressKind::Solana => "solana",
            AddressKind::Other => "other",
        }
    }
}

/// A payout destination that has been parsed and normalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutAddress {
    raw: String,
    kind: AddressKind,
    normalized: String,
}

/// Base58 alphabet used by Solana, minus the characters that look alike.
const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

impl PayoutAddress {
    /// Parse and classify an address.
    ///
    /// Trims surrounding whitespace but rejects whitespace *inside* the address, along with control
    /// characters: an address pasted out of a document can carry a newline or a zero-width joiner,
    /// and either one turns a payment into a support ticket.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid("address is empty".to_string()));
        }
        if trimmed.chars().any(char::is_whitespace) || trimmed.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "address contains whitespace or control characters".to_string(),
            ));
        }
        if trimmed.contains(char::is_control)
            || trimmed
                .chars()
                .any(|c| c == '\u{200b}' || c == '\u{200c}' || c == '\u{feff}')
        {
            return Err(Error::Invalid(
                "address contains invisible formatting characters".to_string(),
            ));
        }

        // Accept CAIP-2-ish prefixes so an address copied from an x402 challenge or a doc works.
        let (hint, body) = match trimmed.split_once(':') {
            Some((scheme, rest)) if matches!(scheme, "ethereum" | "eip155" | "base" | "solana") => {
                (Some(scheme), rest)
            }
            _ => (None, trimmed),
        };

        let kind = match hint {
            Some("solana") => AddressKind::Solana,
            Some(_) => AddressKind::Evm,
            None => classify(body),
        };

        let normalized = match kind {
            AddressKind::Evm => {
                let hex = body
                    .strip_prefix("0x")
                    .or_else(|| body.strip_prefix("0X"))
                    .unwrap_or(body);
                if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::Invalid(format!(
                        "EVM address must be 0x followed by 40 hex characters, got {body:?}"
                    )));
                }
                let lower = format!("0x{}", hex.to_ascii_lowercase());
                if lower == "0x0000000000000000000000000000000000000000" {
                    return Err(Error::Invalid(
                        "the zero address burns funds; refusing it".to_string(),
                    ));
                }
                lower
            }
            AddressKind::Solana => {
                if !(32..=44).contains(&body.len()) || !body.chars().all(|c| BASE58.contains(c)) {
                    return Err(Error::Invalid(format!(
                        "Solana address must be 32-44 base58 characters, got {body:?}"
                    )));
                }
                body.to_string()
            }
            AddressKind::Other => body.to_string(),
        };

        Ok(Self {
            raw: trimmed.to_string(),
            kind,
            normalized,
        })
    }

    /// Which family the address belongs to.
    pub fn kind(&self) -> AddressKind {
        self.kind
    }

    /// The address as given, trimmed.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The comparison form: lowercase for EVM (checksums are presentation), exact for the rest.
    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    /// Case-insensitive equality against another address string, for allowlist checks.
    pub fn matches(&self, other: &str) -> bool {
        match Self::parse(other) {
            Ok(other) => other.normalized == self.normalized,
            Err(_) => false,
        }
    }
}

impl fmt::Display for PayoutAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn classify(body: &str) -> AddressKind {
    let without_prefix = body
        .strip_prefix("0x")
        .or_else(|| body.strip_prefix("0X"))
        .unwrap_or(body);
    if body.starts_with("0x") || body.starts_with("0X") {
        return AddressKind::Evm;
    }
    if (32..=44).contains(&without_prefix.len())
        && without_prefix.chars().all(|c| BASE58.contains(c))
    {
        return AddressKind::Solana;
    }
    AddressKind::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evm() -> &'static str {
        "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"
    }

    #[test]
    fn recognises_base_and_solana_addresses() {
        let base = PayoutAddress::parse(evm()).expect("base address");
        assert_eq!(base.kind(), AddressKind::Evm);
        assert_eq!(
            base.normalized(),
            "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"
        );

        let sol = PayoutAddress::parse("9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM").unwrap();
        assert_eq!(sol.kind(), AddressKind::Solana);
        assert_eq!(
            sol.normalized(),
            "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM"
        );
    }

    #[test]
    fn strips_chain_prefixes() {
        let prefixed = PayoutAddress::parse(&format!("ethereum:{}", evm())).unwrap();
        assert_eq!(prefixed.kind(), AddressKind::Evm);
        assert_eq!(
            prefixed.normalized(),
            PayoutAddress::parse(evm()).unwrap().normalized()
        );
    }

    #[test]
    fn rejects_the_shapes_that_are_certainly_wrong() {
        // Truncated address: the classic copy-paste typo.
        assert!(PayoutAddress::parse("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA0291").is_err());
        // Zero address burns the money.
        assert!(PayoutAddress::parse("0x0000000000000000000000000000000000000000").is_err());
        // Injected newline / whitespace.
        assert!(PayoutAddress::parse("0x8335 89fCD6eDb6E08f4c7C32D4f71b54bdA02913").is_err());
        assert!(PayoutAddress::parse(&format!("{}\nnonsense", evm())).is_err());
        // Zero-width space smuggled inside.
        assert!(PayoutAddress::parse(&format!("{}\u{200b}", evm())).is_err());
        // Empty.
        assert!(PayoutAddress::parse("   ").is_err());
    }

    #[test]
    fn allowlist_matching_ignores_evm_checksum_case() {
        let lower = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
        let mixed = PayoutAddress::parse(evm()).unwrap();
        assert!(mixed.matches(lower));
        assert!(!mixed.matches("0x4200000000000000000000000000000000000006"));
        // An unparsable candidate never matches, not even itself.
        assert!(!mixed.matches("not an address"));
    }
}
