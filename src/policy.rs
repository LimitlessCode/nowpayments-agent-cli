//! The spend policy: the only thing standing between a prompt and a payment.
//!
//! One policy, two rails (see `docs/rails.md`). The policy is loaded once at startup from JSON and
//! then held immutably: there is deliberately no setter a tool call could reach, because a limit a
//! model can raise is not a limit. Every payment — an x402 authorization or a plain address
//! transfer — asks the same four questions.
//!
//! ```
//! use nowpayments_agent_cli::address::PayoutAddress;
//! use nowpayments_agent_cli::money::MicroUsd;
//! use nowpayments_agent_cli::policy::{Rail, SpendPolicy, Verdict};
//!
//! let policy = SpendPolicy::from_json(r#"{
//!     "network": "eip155:8453",
//!     "asset": "usdcbase",
//!     "per_payment_cap": "1.00",
//!     "per_address_daily_cap": "5.00",
//!     "daily_cap": "50.00",
//!     "new_address_cap": "0.25",
//!     "allowed_payees": ["0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"],
//!     "deny_unlisted": false
//! }"#).unwrap();
//!
//! let known = PayoutAddress::parse("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913").unwrap();
//! let spend = MicroUsd::parse("0.90").unwrap();
//!
//! // A known payee within the per-payment cap goes through.
//! assert_eq!(policy.check(Rail::X402, &known, spend, MicroUsd::ZERO), Verdict::Allow);
//!
//! // A stranger above the new-address cap needs a human.
//! let stranger = PayoutAddress::parse("0x4200000000000000000000000000000000000006").unwrap();
//! assert!(matches!(
//!     policy.check(Rail::Address, &stranger, MicroUsd::parse("0.50").unwrap(), MicroUsd::ZERO),
//!     Verdict::NeedsApproval { .. }
//! ));
//! ```

use std::path::Path;

use serde::Deserialize;

use crate::address::{AddressKind, PayoutAddress};
use crate::money::MicroUsd;
use crate::{Error, Result};

/// Which of the two payment rails a spend would use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rail {
    /// An x402 payment: the seller's 402 challenge chose the asset, amount and deadline.
    X402,
    /// A direct transfer to an address that arrived out of band.
    Address,
}

impl Rail {
    /// Stable lowercase name, for JSON output and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Rail::X402 => "x402",
            Rail::Address => "address",
        }
    }
}

/// What the policy decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Sign and send.
    Allow,
    /// Nothing is signed until a human approves this specific spend.
    NeedsApproval {
        /// Why approval is needed, in one clause.
        reason: String,
    },
    /// Refuse, and say which limit refused it.
    Deny {
        /// Which limit refused the spend.
        reason: String,
    },
}

impl Verdict {
    /// Whether the spend may proceed without a human.
    pub fn is_allow(&self) -> bool {
        matches!(self, Verdict::Allow)
    }

    /// One-line form for a dry run or a log line.
    pub fn as_str(&self) -> String {
        match self {
            Verdict::Allow => "allow".to_string(),
            Verdict::NeedsApproval { reason } => format!("needs_approval: {reason}"),
            Verdict::Deny { reason } => format!("deny: {reason}"),
        }
    }
}

/// Spending limits for one asset on one network.
///
/// Amounts are micro-USD because every cap here is a dollar cap; the on-chain amount is converted
/// once, at the edge, from the asset's own decimals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendPolicy {
    /// CAIP-2 network this policy applies to, e.g. `eip155:8453`.
    ///
    /// The primary network: every policy must name one. `networks` adds the others.
    pub network: String,
    /// Every CAIP-2 network this policy may pay on, primary first.
    ///
    /// One network per policy was too strict once the client talked to two sellers that settle on two
    /// chains (`x402.website` on Base, the `agentpay` gateway on mainnet). Caps stay global, so a
    /// policy spread over two chains still cannot exceed `daily_cap` in total.
    pub networks: Vec<String>,
    /// Ticker the agent pays in, e.g. `usdcbase`.
    pub asset: String,
    /// Largest single payment.
    pub per_payment_cap: MicroUsd,
    /// Largest total to one address per day.
    pub per_address_daily_cap: MicroUsd,
    /// Largest total per day across all payees.
    pub daily_cap: MicroUsd,
    /// Largest payment to an address that is not on the allowlist.
    pub new_address_cap: MicroUsd,
    /// Allowlisted payees, compared in normalised form.
    pub allowed_payees: Vec<String>,
    /// Refuse first-time payees outright instead of requiring approval.
    pub deny_unlisted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    network: String,
    /// Additional networks. Optional, so existing policies keep loading unchanged.
    #[serde(default)]
    networks: Vec<String>,
    asset: String,
    per_payment_cap: String,
    per_address_daily_cap: String,
    daily_cap: String,
    new_address_cap: String,
    #[serde(default)]
    allowed_payees: Vec<String>,
    #[serde(default)]
    deny_unlisted: bool,
}

impl SpendPolicy {
    /// Load from a JSON file. Read once at startup; there is no reload path by design.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|error| {
            Error::Invalid(format!("could not read policy {}: {error}", path.display()))
        })?;
        Self::from_json(&text)
    }

    /// Parse from a JSON document. Unknown keys are an error, so a typo in a cap cannot be ignored.
    pub fn from_json(text: &str) -> Result<Self> {
        let raw: RawPolicy = serde_json::from_str(text)
            .map_err(|error| Error::Invalid(format!("policy is not valid: {error}")))?;
        let mut networks: Vec<String> = Vec::with_capacity(raw.networks.len() + 1);
        networks.push(raw.network.clone());
        for network in raw.networks {
            if !networks.iter().any(|known| known == &network) {
                networks.push(network);
            }
        }
        let policy = Self {
            network: raw.network,
            networks,
            asset: raw.asset,
            per_payment_cap: MicroUsd::parse(&raw.per_payment_cap)?,
            per_address_daily_cap: MicroUsd::parse(&raw.per_address_daily_cap)?,
            daily_cap: MicroUsd::parse(&raw.daily_cap)?,
            new_address_cap: MicroUsd::parse(&raw.new_address_cap)?,
            allowed_payees: raw
                .allowed_payees
                .iter()
                .map(|payee| {
                    PayoutAddress::parse(payee)
                        .map(|address| address.normalized().to_string())
                        .map_err(|error| {
                            Error::Invalid(format!("allowed_payees entry {payee:?}: {error}"))
                        })
                })
                .collect::<Result<Vec<_>>>()?,
            deny_unlisted: raw.deny_unlisted,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Check the policy's own consistency. A policy that cannot be satisfied is a bug, not a state.
    fn validate(&self) -> Result<()> {
        if self.network.trim().is_empty() {
            return Err(Error::Invalid("policy network is empty".to_string()));
        }
        if self.asset.trim().is_empty() {
            return Err(Error::Invalid("policy asset is empty".to_string()));
        }
        for network in &self.networks {
            if network.trim().is_empty() {
                return Err(Error::Invalid(
                    "policy networks contains an empty entry".to_string(),
                ));
            }
        }
        if self.per_payment_cap > self.daily_cap {
            return Err(Error::Invalid(format!(
                "per_payment_cap {} exceeds daily_cap {}",
                self.per_payment_cap, self.daily_cap
            )));
        }
        if self.new_address_cap > self.per_payment_cap {
            return Err(Error::Invalid(format!(
                "new_address_cap {} exceeds per_payment_cap {}",
                self.new_address_cap, self.per_payment_cap
            )));
        }
        if self.per_address_daily_cap > self.daily_cap {
            return Err(Error::Invalid(format!(
                "per_address_daily_cap {} exceeds daily_cap {}",
                self.per_address_daily_cap, self.daily_cap
            )));
        }
        if self.daily_cap == MicroUsd::ZERO {
            return Err(Error::Invalid(
                "daily_cap is zero: the policy would pay for nothing".to_string(),
            ));
        }
        if let Some(expected) = self.expected_kind() {
            for payee in &self.allowed_payees {
                let parsed = PayoutAddress::parse(payee)?;
                if parsed.kind() != expected {
                    return Err(Error::Invalid(format!(
                        "allowed_payees entry {payee} is a {} address but the policy pays on {} ({})",
                        parsed.kind().as_str(),
                        self.network,
                        expected.as_str()
                    )));
                }
            }
        }
        Ok(())
    }

    /// The address family this policy pins, read off its CAIP-2 network.
    ///
    /// A policy pays on exactly one network, so an address of the wrong family is a mistake — a
    /// Solana address on a Base policy would burn the money — and never a spend to consider.
    pub fn expected_kind(&self) -> Option<AddressKind> {
        if self.network.starts_with("eip155:") {
            Some(AddressKind::Evm)
        } else if self.network.starts_with("solana:") {
            Some(AddressKind::Solana)
        } else {
            None
        }
    }

    /// Every network this policy may pay on, primary first.
    pub fn networks(&self) -> Vec<String> {
        if self.networks.is_empty() {
            vec![self.network.clone()]
        } else {
            self.networks.clone()
        }
    }

    /// Whether this policy permits payments on `network` (CAIP-2).
    pub fn pays_network_id(&self, network: &str) -> bool {
        self.networks().iter().any(|allowed| allowed == network)
    }

    /// Whether `address` is of the family this policy pays to.
    pub fn pays_network(&self, address: &PayoutAddress) -> bool {
        match self.expected_kind() {
            Some(expected) => address.kind() == expected,
            None => true,
        }
    }

    /// Whether `address` is on the allowlist.
    pub fn is_allowed_payee(&self, address: &PayoutAddress) -> bool {
        self.allowed_payees
            .iter()
            .any(|payee| payee == address.normalized())
    }

    /// Decide a spend.
    ///
    /// `spent_today` is today's total across all payees for this asset, and
    /// `spent_to_payee_today` is today's total to this one payee. The caller owns the ledger that
    /// answers those two questions; the policy only judges.
    pub fn check(
        &self,
        _rail: Rail,
        payee: &PayoutAddress,
        amount: MicroUsd,
        spent_today: MicroUsd,
    ) -> Verdict {
        self.check_with_payee_total(_rail, payee, amount, spent_today, MicroUsd::ZERO)
    }

    /// Full form of [`SpendPolicy::check`], including the per-payee daily total.
    pub fn check_with_payee_total(
        &self,
        _rail: Rail,
        payee: &PayoutAddress,
        amount: MicroUsd,
        spent_today: MicroUsd,
        spent_to_payee_today: MicroUsd,
    ) -> Verdict {
        if amount == MicroUsd::ZERO {
            return Verdict::Deny {
                reason: "amount is zero".to_string(),
            };
        }
        if !self.pays_network(payee) {
            return Verdict::Deny {
                reason: format!(
                    "{payee} is a {} address but the policy pays on {}",
                    payee.kind().as_str(),
                    self.network
                ),
            };
        }
        if amount > self.per_payment_cap {
            return Verdict::Deny {
                reason: format!(
                    "{} exceeds the per-payment cap {}",
                    amount, self.per_payment_cap
                ),
            };
        }
        let after_payment = spent_today
            .checked_add(amount)
            .map(|total| total > self.daily_cap)
            .unwrap_or(true);
        if after_payment {
            return Verdict::Deny {
                reason: format!(
                    "{} would exceed the daily cap {} (already spent {})",
                    amount, self.daily_cap, spent_today
                ),
            };
        }

        let allowed = self.is_allowed_payee(payee);
        let payee_after = spent_to_payee_today
            .checked_add(amount)
            .map(|total| total > self.per_address_daily_cap)
            .unwrap_or(true);
        if payee_after {
            return Verdict::Deny {
                reason: format!(
                    "{} would exceed the per-address daily cap {} for {}",
                    amount, self.per_address_daily_cap, payee
                ),
            };
        }

        if allowed {
            return Verdict::Allow;
        }
        if self.deny_unlisted {
            return Verdict::Deny {
                reason: format!("{payee} is not on the allowlist and deny_unlisted is set"),
            };
        }
        if amount > self.new_address_cap {
            return Verdict::NeedsApproval {
                reason: format!(
                    "{} is a first-time payee and {} exceeds the new-address cap {}",
                    payee, amount, self.new_address_cap
                ),
            };
        }
        Verdict::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: &str = r#"{
        "network": "eip155:8453",
        "asset": "usdcbase",
        "per_payment_cap": "1.00",
        "per_address_daily_cap": "5.00",
        "daily_cap": "50.00",
        "new_address_cap": "0.25",
        "allowed_payees": ["0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"],
        "deny_unlisted": false
    }"#;

    fn policy() -> SpendPolicy {
        SpendPolicy::from_json(POLICY).expect("policy parses")
    }

    fn known() -> PayoutAddress {
        PayoutAddress::parse("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913").unwrap()
    }

    fn stranger() -> PayoutAddress {
        PayoutAddress::parse("0x4200000000000000000000000000000000000006").unwrap()
    }

    fn usd(text: &str) -> MicroUsd {
        MicroUsd::parse(text).unwrap()
    }

    #[test]
    fn allows_a_known_payee_under_the_caps() {
        assert_eq!(
            policy().check(Rail::X402, &known(), usd("0.05"), usd("1.00")),
            Verdict::Allow
        );
    }

    #[test]
    fn denies_above_the_per_payment_cap() {
        let verdict = policy().check(Rail::X402, &known(), usd("1.01"), MicroUsd::ZERO);
        assert!(!verdict.is_allow());
        assert!(matches!(verdict, Verdict::Deny { .. }));
    }

    #[test]
    fn denies_when_the_daily_cap_would_be_exceeded() {
        let verdict = policy().check(Rail::X402, &known(), usd("1.00"), usd("49.50"));
        assert!(
            verdict.as_str().contains("daily cap"),
            "{}",
            verdict.as_str()
        );
    }

    #[test]
    fn a_first_time_payee_above_the_new_address_cap_needs_a_human() {
        let verdict = policy().check(Rail::Address, &stranger(), usd("0.50"), MicroUsd::ZERO);
        assert!(
            matches!(verdict, Verdict::NeedsApproval { .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn a_first_time_payee_below_the_new_address_cap_is_allowed() {
        assert_eq!(
            policy().check(Rail::Address, &stranger(), usd("0.25"), MicroUsd::ZERO),
            Verdict::Allow
        );
    }

    #[test]
    fn a_wrong_family_address_is_denied_outright() {
        let solana = PayoutAddress::parse("9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM").unwrap();
        let verdict = policy().check(Rail::Address, &solana, usd("0.01"), MicroUsd::ZERO);
        assert!(matches!(verdict, Verdict::Deny { .. }), "{verdict:?}");
        assert!(
            verdict.as_str().contains("solana address"),
            "{}",
            verdict.as_str()
        );
    }

    #[test]
    fn deny_unlisted_overrides_the_new_address_cap() {
        let strict = SpendPolicy::from_json(&POLICY.replace("false", "true")).unwrap();
        let verdict = strict.check(Rail::Address, &stranger(), usd("0.01"), MicroUsd::ZERO);
        assert!(matches!(verdict, Verdict::Deny { .. }), "{verdict:?}");
    }

    #[test]
    fn per_address_daily_cap_applies_even_to_a_known_payee() {
        let verdict = policy().check_with_payee_total(
            Rail::X402,
            &known(),
            usd("1.00"),
            MicroUsd::ZERO,
            usd("4.50"),
        );
        assert!(
            verdict.as_str().contains("per-address daily cap"),
            "{}",
            verdict.as_str()
        );
    }

    #[test]
    fn an_incoherent_policy_is_refused_before_it_can_spend() {
        // per_payment_cap above daily_cap.
        let bad = POLICY.replace("\"daily_cap\": \"50.00\"", "\"daily_cap\": \"0.50\"");
        assert!(SpendPolicy::from_json(&bad).is_err());
        // A typo in a key must not silently drop a cap.
        let typo = POLICY.replace("daily_cap", "daily_capp");
        assert!(SpendPolicy::from_json(&typo).is_err());
        // An unparsable allowlist entry.
        let bad_payee = POLICY.replace(
            "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
            "not-an-address",
        );
        assert!(SpendPolicy::from_json(&bad_payee).is_err());
    }
}
