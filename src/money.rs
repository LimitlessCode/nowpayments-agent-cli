//! Integer money types.
//!
//! NOWPayments speaks `f64` on the wire and the chain speaks base units. Neither belongs in a
//! spending decision, so every amount crossing a policy check or a ledger row is one of these two
//! types. `f64` stays inside [`crate::types`] where the API dictates it.
//!
//! ```
//! use nowpayments_agent_cli::money::{Atomic, MicroUsd};
//!
//! // A price is micro-USD: 4.27 USD is 4_270_000.
//! assert_eq!(MicroUsd::parse("4.27").unwrap().micros(), 4_270_000);
//! assert_eq!(MicroUsd::parse("0.05").unwrap().to_string(), "0.05");
//!
//! // A token amount is base units: 12.5 USDC at 6 decimals is 12_500_000.
//! assert_eq!(Atomic::parse("12.5", 6).unwrap().units(), 12_500_000);
//! ```

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Error, Result};

/// Micro-USD per USD. One micro-USD is one millionth of a dollar.
pub const MICROS_PER_USD: u64 = 1_000_000;

/// A USD amount in millionths of a dollar.
///
/// Parsed from a decimal string with at most six places, so `"0.05"` is exact and there is no
/// rounding step anywhere between the policy check and the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct MicroUsd(u64);

impl MicroUsd {
    /// Zero USD.
    pub const ZERO: Self = Self(0);

    /// Wrap a raw micro-USD count.
    pub const fn from_micros(micros: u64) -> Self {
        Self(micros)
    }

    /// The raw micro-USD count.
    pub const fn micros(self) -> u64 {
        self.0
    }

    /// Addition that reports overflow instead of wrapping. A cap check must never wrap.
    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    /// Subtraction that reports underflow instead of wrapping.
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        self.0.checked_sub(other.0).map(Self)
    }

    /// Parse a decimal USD string: `"4.27"`, `".5"`, `"7"`, `"0.000001"`.
    ///
    /// Rejects signs, exponents, thousands separators and more than six decimal places, because
    /// each of those is a silent rounding bug waiting to happen.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid("amount is empty".to_string()));
        }
        let (int_part, frac_part) = match trimmed.split_once('.') {
            Some((int_part, frac_part)) => (int_part, frac_part),
            None => (trimmed, ""),
        };
        let digits_only = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !digits_only(int_part) || !digits_only(frac_part) {
            return Err(Error::Invalid(format!(
                "amount {trimmed:?} is not a plain decimal number"
            )));
        }
        if int_part.is_empty() && frac_part.is_empty() {
            return Err(Error::Invalid(format!("amount {trimmed:?} has no digits")));
        }
        if frac_part.len() > 6 {
            return Err(Error::Invalid(format!(
                "amount {trimmed:?} has more than six decimal places"
            )));
        }

        let units: u64 = if int_part.is_empty() {
            0
        } else {
            int_part
                .parse()
                .map_err(|_| Error::Invalid(format!("amount {trimmed:?} is too large")))?
        };
        let mut frac = frac_part.to_string();
        while frac.len() < 6 {
            frac.push('0');
        }
        let micros: u64 = if frac.is_empty() {
            0
        } else {
            frac.parse()
                .map_err(|_| Error::Invalid(format!("amount {trimmed:?} is too large")))?
        };

        units
            .checked_mul(MICROS_PER_USD)
            .and_then(|whole| whole.checked_add(micros))
            .map(Self)
            .ok_or_else(|| Error::Invalid(format!("amount {trimmed:?} is too large")))
    }
}

impl FromStr for MicroUsd {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Self::parse(text)
    }
}

impl fmt::Display for MicroUsd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let whole = self.0 / MICROS_PER_USD;
        let frac = self.0 % MICROS_PER_USD;
        if frac == 0 {
            return write!(f, "{whole}");
        }
        let mut digits = format!("{frac:06}");
        while digits.ends_with('0') {
            digits.pop();
        }
        write!(f, "{whole}.{digits}")
    }
}

/// Serialise as a decimal string, so a ledger line reads `"amount": "0.05"` and never a float.
impl Serialize for MicroUsd {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MicroUsd {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct MicroUsdVisitor;

        impl Visitor<'_> for MicroUsdVisitor {
            type Value = MicroUsd;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a decimal USD amount such as \"0.05\"")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<MicroUsd, E> {
                MicroUsd::parse(value).map_err(|error| E::custom(error.to_string()))
            }
        }

        deserializer.deserialize_str(MicroUsdVisitor)
    }
}

/// A token amount in base units, e.g. USDC's 6-decimal atomic amount.
///
/// USDC on Base has 6 decimals, so `"0.05"` USDC is `50000` and `"4.27"` is `4270000`. Keeping the
/// decimals next to the type is what stops a 6-decimal and an 18-decimal asset from being mixed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Atomic(u128);

impl Atomic {
    /// Zero base units.
    pub const ZERO: Self = Self(0);

    /// Wrap a raw base-unit count.
    pub const fn from_units(units: u128) -> Self {
        Self(units)
    }

    /// The raw base-unit count.
    pub const fn units(self) -> u128 {
        self.0
    }

    /// Parse a decimal token string into base units at `decimals` places.
    pub fn parse(text: &str, decimals: u8) -> Result<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid("amount is empty".to_string()));
        }
        let (int_part, frac_part) = match trimmed.split_once('.') {
            Some((int_part, frac_part)) => (int_part, frac_part),
            None => (trimmed, ""),
        };
        let digits_only = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !digits_only(int_part) || !digits_only(frac_part) {
            return Err(Error::Invalid(format!(
                "amount {trimmed:?} is not a plain decimal number"
            )));
        }
        if frac_part.len() > usize::from(decimals) {
            return Err(Error::Invalid(format!(
                "amount {trimmed:?} has more than {decimals} decimal places"
            )));
        }

        let scale = 10u128
            .checked_pow(u32::from(decimals))
            .ok_or_else(|| Error::Invalid(format!("{decimals} decimals is out of range")))?;
        let units: u128 = if int_part.is_empty() {
            0
        } else {
            int_part
                .parse()
                .map_err(|_| Error::Invalid(format!("amount {trimmed:?} is too large")))?
        };
        let mut frac = frac_part.to_string();
        while frac.len() < usize::from(decimals) {
            frac.push('0');
        }
        let frac_units: u128 = if frac.is_empty() {
            0
        } else {
            frac.parse()
                .map_err(|_| Error::Invalid(format!("amount {trimmed:?} is too large")))?
        };

        units
            .checked_mul(scale)
            .and_then(|whole| whole.checked_add(frac_units))
            .map(Self)
            .ok_or_else(|| Error::Invalid(format!("amount {trimmed:?} is too large")))
    }

    /// Render base units back to a decimal string at `decimals` places.
    pub fn to_decimal_string(self, decimals: u8) -> String {
        let scale = 10u128.pow(u32::from(decimals));
        let whole = self.0 / scale;
        let frac = self.0 % scale;
        if frac == 0 {
            return whole.to_string();
        }
        let mut digits = format!("{frac:0width$}", width = usize::from(decimals));
        while digits.ends_with('0') {
            digits.pop();
        }
        format!("{whole}.{digits}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn micro_usd_parses_and_prints_exactly() {
        for (text, micros) in [
            ("0.05", 50_000u64),
            ("4.27", 4_270_000),
            ("7", 7_000_000),
            (".5", 500_000),
            ("0.000001", 1),
            ("10800.00", 10_800_000_000),
        ] {
            let parsed = MicroUsd::parse(text).expect(text);
            assert_eq!(parsed.micros(), micros, "{text}");
        }
        assert_eq!(MicroUsd::parse("4.27").unwrap().to_string(), "4.27");
        assert_eq!(MicroUsd::parse("7.00").unwrap().to_string(), "7");
        assert_eq!(MicroUsd::parse("0.000001").unwrap().to_string(), "0.000001");
    }

    #[test]
    fn micro_usd_rejects_anything_that_would_round() {
        for bad in [
            "",
            " ",
            "abc",
            "1.2.3",
            "-1",
            "+1",
            "1e3",
            "1,000",
            "0.0000001",
        ] {
            assert!(MicroUsd::parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn micro_usd_caps_never_wrap() {
        let big = MicroUsd::from_micros(u64::MAX);
        assert!(big.checked_add(MicroUsd::from_micros(1)).is_none());
        assert!(MicroUsd::ZERO
            .checked_sub(MicroUsd::from_micros(1))
            .is_none());
    }

    #[test]
    fn atomic_round_trips_at_six_decimals() {
        assert_eq!(Atomic::parse("0.05", 6).unwrap().units(), 50_000);
        assert_eq!(Atomic::parse("4.27", 6).unwrap().units(), 4_270_000);
        assert_eq!(
            Atomic::parse("12.5", 6).unwrap().to_decimal_string(6),
            "12.5"
        );
        assert_eq!(Atomic::parse("1", 6).unwrap().to_decimal_string(6), "1");
        assert!(Atomic::parse("0.0000001", 6).is_err());
    }
}
