//! The x402 payer: read a `402`, sign one authorization, hand back a header.
//!
//! This is rail A of `docs/rails.md`, and it is the cheapest rail that exists: the payer signs an
//! EIP-3009 `transferWithAuthorization` and the **seller's** facilitator broadcasts it and pays the
//! gas. The payer therefore needs no ETH, no RPC endpoint and no nonce from the chain — the nonce is
//! 32 random bytes chosen here, and the signature is the whole payment.
//!
//! **This module is experimental**: see [`VERIFIED`]. Signing is proven against an independent
//! implementation, but no facilitator has accepted a payload from this client yet, so nothing here
//! should be treated as a working payment path.
//!
//! What that means for safety: a signature *is* a spend. Whoever holds the header can put it on
//! chain until `validBefore`, so [`Payer::authorize`] writes the ledger row first, checks the policy
//! before that, and never retries a request whose outcome is unknown.
//!
//! ```no_run
//! use nowpayments_agent_cli::ledger::Ledger;
//! use nowpayments_agent_cli::policy::SpendPolicy;
//! use nowpayments_agent_cli::x402::{KnownAsset, Payer, PaymentRequired};
//!
//! # fn run() -> Result<(), nowpayments_agent_cli::Error> {
//! let header = std::env::var("PAYMENT_REQUIRED").unwrap();
//! let required = PaymentRequired::from_header(&header)?;
//!
//! let signer = nowpayments_agent_cli::x402::signer_from_env("X402_PRIVATE_KEY")?;
//! let policy = SpendPolicy::load("examples/policy.example.json")?;
//! let mut ledger = Ledger::open("ledger.jsonl")?;
//!
//! let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());
//! let prepared = payer.authorize(&required, &mut ledger)?;
//!
//! // Send the same request again, with this header added.
//! println!("PAYMENT-SIGNATURE: {}", prepared.header);
//! # Ok(())
//! # }
//! ```

use std::str::FromStr;

use alloy_primitives::{keccak256, Address, B256, U256};
use alloy_signer::SignerSync;
pub use alloy_signer_local::PrivateKeySigner;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::address::PayoutAddress;
use crate::ledger::{now, Entry, EntryState, Ledger};
use crate::money::MicroUsd;
use crate::policy::{Rail, SpendPolicy, Verdict};
use crate::{Error, Result};

/// Response header carrying the `PaymentRequired` object (x402 v2).
pub const PAYMENT_REQUIRED_HEADER: &str = "PAYMENT-REQUIRED";
/// Request header carrying the signed payment (x402 v2).
pub const PAYMENT_SIGNATURE_HEADER: &str = "PAYMENT-SIGNATURE";
/// Response header carrying the settlement outcome (x402 v2).
pub const PAYMENT_RESPONSE_HEADER: &str = "PAYMENT-RESPONSE";
/// The x402 version this module speaks.
pub const X402_VERSION: u8 = 2;

/// Whether a real facilitator has ever accepted and settled a payment from this client.
///
/// **Currently `false`, and it stays `false` until one payment goes end to end.** What is proven
/// below that line: the EIP-712 digest (recomputed longhand in tests and cross-checked against
/// ethers v6), signature recovery, challenge filtering, and the ledger. What is not: anyone else's
/// parser accepting the payload. That distinction is not academic — `payload.signature` was
/// serialised as a byte array against a schema that says hex string, and every test agreed with the
/// bug because the tests were written from the same reading of the spec as the code.
///
/// To flip this to `true`, run one real payment (about a dollar of USDC on Base is enough) and record
/// five things in `docs/x402.md`: the `402` decoded, the header accepted, `PAYMENT-RESPONSE.success`,
/// the tx hash, and the ledger row reaching `settled`. Then replace the `false` and put the tx hash
/// in this comment, because the next reader is going to want it.
pub const VERIFIED: bool = false;

/// What the seller wants, decoded from the `PAYMENT-REQUIRED` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentRequired {
    /// Protocol version the seller speaks. Only 2 is understood.
    #[serde(rename = "x402Version")]
    pub x402_version: u8,
    /// Why the first request was refused, if the seller said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The resource being paid for.
    pub resource: Resource,
    /// Acceptable ways to pay, best first by the seller's own ordering.
    pub accepts: Vec<PaymentRequirements>,
}

/// The resource a 402 challenge describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    /// URL of the resource.
    pub url: String,
    /// Human description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Expected media type.
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// One acceptable way to pay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentRequirements {
    /// Scheme name. Only `exact` is understood.
    pub scheme: String,
    /// CAIP-2 network identifier, e.g. `eip155:8453`.
    pub network: String,
    /// Amount in the asset's base units, as a decimal string.
    pub amount: String,
    /// Token contract address, kept as a string: a Solana challenge puts base58 here, and a
    /// decode error should say "wrong chain", not "invalid string length".
    pub asset: String,
    /// Who gets paid.
    #[serde(rename = "payTo")]
    pub pay_to: String,
    /// How long the authorization may stay valid.
    #[serde(rename = "maxTimeoutSeconds")]
    pub max_timeout_seconds: u64,
    /// Token and method details.
    #[serde(default)]
    pub extra: Extra,
}

/// Asset details that the signature depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    /// Transfer method. `eip3009` when absent, which is the protocol default.
    #[serde(
        default,
        rename = "assetTransferMethod",
        skip_serializing_if = "Option::is_none"
    )]
    pub asset_transfer_method: Option<String>,
    /// EIP-712 domain name of the token contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// EIP-712 domain version of the token contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl Extra {
    /// The transfer method, with the protocol default applied.
    pub fn method(&self) -> &str {
        self.asset_transfer_method.as_deref().unwrap_or("eip3009")
    }
}

impl PaymentRequired {
    /// Decode a base64 `PAYMENT-REQUIRED` header value.
    ///
    /// Accepts standard and URL-safe base64, with or without padding, because all three shapes
    /// appear in the wild.
    pub fn from_header(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        let bytes = decode_base64(trimmed)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| Error::Invalid("PAYMENT-REQUIRED header is not UTF-8".to_string()))?;
        Self::from_json(&text)
    }

    /// Parse the JSON body of a challenge.
    pub fn from_json(text: &str) -> Result<Self> {
        let required: Self = serde_json::from_str(text)
            .map_err(|error| Error::Invalid(format!("PAYMENT-REQUIRED is not valid: {error}")))?;
        if required.x402_version != X402_VERSION {
            return Err(Error::Invalid(format!(
                "x402 version {} is not supported; this client speaks version {X402_VERSION}",
                required.x402_version
            )));
        }
        if required.accepts.is_empty() {
            return Err(Error::Invalid(
                "PAYMENT-REQUIRED offers no way to pay".to_string(),
            ));
        }
        Ok(required)
    }

    /// The chain id of a requirement's CAIP-2 network, when it is an EVM network.
    pub fn chain_id(network: &str) -> Result<u64> {
        let id = network
            .strip_prefix("eip155:")
            .ok_or_else(|| Error::Invalid(format!("{network} is not an eip155 network")))?;
        id.parse()
            .map_err(|_| Error::Invalid(format!("{network} has no numeric chain id")))
    }
}

/// An asset this client knows the EIP-712 domain of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownAsset {
    /// NOWPayments-style ticker.
    pub ticker: &'static str,
    /// Contract address.
    pub address: Address,
    /// Decimals, used to turn base units into money.
    pub decimals: u8,
    /// EIP-712 domain name.
    pub domain_name: &'static str,
    /// EIP-712 domain version.
    pub domain_version: &'static str,
}

impl KnownAsset {
    /// USDC on Base (`eip155:8453`), the asset x402 settles in.
    ///
    /// The domain `("USD Coin", "2")` is the contract's own; a challenge that claims a different
    /// one is asking for a signature over a different domain, which is refused rather than signed.
    pub const fn usdc_base() -> Self {
        Self {
            ticker: "usdcbase",
            address: alloy_primitives::address!("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
            decimals: 6,
            domain_name: "USD Coin",
            domain_version: "2",
        }
    }

    /// Whether a requirement is payable in this asset, on its network, with its domain.
    pub fn accepts(&self, requirements: &PaymentRequirements) -> Result<()> {
        if requirements.scheme != "exact" {
            return Err(Error::Invalid(format!(
                "scheme {:?} is not supported; only \"exact\" is",
                requirements.scheme
            )));
        }
        if requirements.extra.method() != "eip3009" {
            return Err(Error::Invalid(format!(
                "transfer method {:?} is not supported; only \"eip3009\" is",
                requirements.extra.method()
            )));
        }
        let asset = Address::from_str(&requirements.asset).map_err(|_| {
            Error::Invalid(format!(
                "asset {:?} is not an EVM address; this client signs eip155 payments only",
                requirements.asset
            ))
        })?;
        if asset != self.address {
            return Err(Error::Invalid(format!(
                "asset {} is not {} ({}); refusing to sign an authorization for an unknown token",
                requirements.asset, self.ticker, self.address
            )));
        }
        Address::from_str(&requirements.pay_to).map_err(|_| {
            Error::Invalid(format!(
                "payTo {:?} is not an EVM address; this client signs eip155 payments only",
                requirements.pay_to
            ))
        })?;
        let name = requirements
            .extra
            .name
            .as_deref()
            .unwrap_or(self.domain_name);
        if name != self.domain_name {
            return Err(Error::Invalid(format!(
                "challenge claims EIP-712 domain name {name:?}, but {} uses {:?}",
                self.ticker, self.domain_name
            )));
        }
        let version = requirements
            .extra
            .version
            .as_deref()
            .unwrap_or(self.domain_version);
        if version != self.domain_version {
            return Err(Error::Invalid(format!(
                "challenge claims EIP-712 domain version {version:?}, but {} uses {:?}",
                self.ticker, self.domain_version
            )));
        }
        Ok(())
    }

    /// Convert an amount in base units to USD.
    ///
    /// Valid because this asset is a dollar stablecoin with six decimals, so one base unit is one
    /// micro-dollar. A non-pegged asset would need a price feed, and is deliberately not expressible
    /// through this type.
    pub fn amount_to_usd(&self, amount: &str) -> Result<MicroUsd> {
        if self.decimals != 6 {
            return Err(Error::Invalid(format!(
                "{} has {} decimals; policy caps are in micro-USD and this conversion assumes 6",
                self.ticker, self.decimals
            )));
        }
        let units: u64 = amount
            .parse()
            .map_err(|_| Error::Invalid(format!("amount {amount:?} is not a base-unit integer")))?;
        Ok(MicroUsd::from_micros(units))
    }
}

/// EIP-712 domain of the token contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Domain {
    /// Domain name, e.g. `USD Coin`.
    pub name: String,
    /// Domain version, e.g. `2`.
    pub version: String,
    /// Chain id.
    pub chain_id: u64,
    /// Token contract address.
    pub verifying_contract: Address,
}

impl Domain {
    /// Build the domain for a requirement in a known asset.
    pub fn for_requirement(requirements: &PaymentRequirements, asset: KnownAsset) -> Result<Self> {
        Ok(Self {
            name: requirements
                .extra
                .name
                .clone()
                .unwrap_or_else(|| asset.domain_name.to_string()),
            version: requirements
                .extra
                .version
                .clone()
                .unwrap_or_else(|| asset.domain_version.to_string()),
            chain_id: PaymentRequired::chain_id(&requirements.network)?,
            verifying_contract: Address::from_str(&requirements.asset).map_err(|_| {
                Error::Invalid(format!("asset {:?} is not an address", requirements.asset))
            })?,
        })
    }

    /// `EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)`.
    pub fn type_hash() -> B256 {
        keccak256(
            b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
        )
    }

    /// The domain separator.
    pub fn separator(&self) -> B256 {
        let mut encoded = Vec::with_capacity(5 * 32);
        encoded.extend_from_slice(Self::type_hash().as_slice());
        encoded.extend_from_slice(keccak256(self.name.as_bytes()).as_slice());
        encoded.extend_from_slice(keccak256(self.version.as_bytes()).as_slice());
        encoded.extend_from_slice(&u256_word(U256::from(self.chain_id)));
        encoded.extend_from_slice(&address_word(self.verifying_contract));
        keccak256(&encoded)
    }
}

/// The authorization the payer signs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Authorization {
    /// Payer.
    pub from: Address,
    /// Payee, the seller's `payTo`.
    pub to: Address,
    /// Amount in the asset's base units.
    pub value: U256,
    /// Not valid before this unix timestamp.
    pub valid_after: U256,
    /// Not valid at or after this unix timestamp.
    pub valid_before: U256,
    /// Single-use 32-byte nonce.
    pub nonce: B256,
}

impl Authorization {
    /// `TransferWithAuthorization(address from,address to,uint256 value,uint256 validAfter,uint256 validBefore,bytes32 nonce)`.
    pub fn type_hash() -> B256 {
        keccak256(
            b"TransferWithAuthorization(address from,address to,uint256 value,uint256 validAfter,uint256 validBefore,bytes32 nonce)",
        )
    }

    /// The EIP-712 struct hash.
    pub fn struct_hash(&self) -> B256 {
        let mut encoded = Vec::with_capacity(7 * 32);
        encoded.extend_from_slice(Self::type_hash().as_slice());
        encoded.extend_from_slice(&address_word(self.from));
        encoded.extend_from_slice(&address_word(self.to));
        encoded.extend_from_slice(&u256_word(self.value));
        encoded.extend_from_slice(&u256_word(self.valid_after));
        encoded.extend_from_slice(&u256_word(self.valid_before));
        encoded.extend_from_slice(self.nonce.as_slice());
        keccak256(&encoded)
    }

    /// The digest to sign: `keccak256(0x1901 ‖ separator ‖ structHash)`.
    pub fn digest(&self, domain: &Domain) -> B256 {
        let mut encoded = Vec::with_capacity(2 + 64);
        encoded.extend_from_slice(&[0x19, 0x01]);
        encoded.extend_from_slice(domain.separator().as_slice());
        encoded.extend_from_slice(self.struct_hash().as_slice());
        keccak256(&encoded)
    }

    /// The JSON shape the facilitator expects.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "from": self.from.to_string(),
            "to": self.to.to_string(),
            "value": self.value.to_string(),
            "validAfter": self.valid_after.to_string(),
            "validBefore": self.valid_before.to_string(),
            "nonce": format!("{}", self.nonce),
        })
    }
}

/// A signed payment, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// Value of the `PAYMENT-SIGNATURE` header to add to the retried request.
    pub header: String,
    /// The signed authorization.
    pub authorization: Authorization,
    /// The 65-byte signature, hex encoded.
    pub signature: String,
    /// What it will cost, in USD.
    pub amount: MicroUsd,
    /// The requirement that was accepted.
    pub accepted: PaymentRequirements,
}

/// Signs x402 payments under a spend policy.
#[derive(Debug)]
pub struct Payer<'a> {
    signer: &'a PrivateKeySigner,
    policy: &'a SpendPolicy,
    asset: KnownAsset,
}

impl<'a> Payer<'a> {
    /// Build a payer for one signer, one policy and one asset.
    pub fn new(signer: &'a PrivateKeySigner, policy: &'a SpendPolicy, asset: KnownAsset) -> Self {
        Self {
            signer,
            policy,
            asset,
        }
    }

    /// The address that will pay.
    pub fn address(&self) -> Address {
        self.signer.address()
    }

    /// The requirement this payer would accept, if any.
    ///
    /// The first acceptable entry wins, in the seller's order, filtered to the policy's network and
    /// the known asset. A challenge offering only Solana or only an unknown token yields `None`
    /// rather than a best-effort guess.
    pub fn select<'r>(&self, required: &'r PaymentRequired) -> Option<&'r PaymentRequirements> {
        required.accepts.iter().find(|requirements| {
            requirements.network == self.policy.network
                && self.asset.accepts(requirements).is_ok()
                && self.asset.amount_to_usd(&requirements.amount).is_ok()
        })
    }

    /// Check a challenge against the policy without signing anything.
    pub fn check(
        &self,
        required: &PaymentRequired,
        ledger: &Ledger,
    ) -> Result<(PaymentRequirements, MicroUsd, Verdict)> {
        let requirements = self.select(required).ok_or_else(|| {
            Error::Invalid(format!(
                "no acceptable payment: the seller offers {}, this payer pays {} on {} with scheme \"exact\"/eip3009",
                required
                    .accepts
                    .iter()
                    .map(|accept| format!("{}/{}", accept.network, accept.asset))
                    .collect::<Vec<_>>()
                    .join(", "),
                self.asset.ticker,
                self.policy.network
            ))
        })?;
        self.asset.accepts(requirements)?;
        let amount = self.asset.amount_to_usd(&requirements.amount)?;
        let payee = PayoutAddress::parse(&requirements.pay_to)?;
        let now = now();
        let verdict = self.policy.check_with_payee_total(
            Rail::X402,
            &payee,
            amount,
            ledger.spent_today(now),
            ledger.spent_to_payee_today(now, &payee),
        );
        Ok((requirements.clone(), amount, verdict))
    }

    /// Check, record, then sign.
    ///
    /// The order is the safety property: the ledger row exists before the signature does, so a crash
    /// cannot produce a live authorization that nothing knows about.
    pub fn authorize(&self, required: &PaymentRequired, ledger: &mut Ledger) -> Result<Prepared> {
        let (requirements, amount, verdict) = self.check(required, ledger)?;
        match verdict {
            Verdict::Allow => {}
            Verdict::NeedsApproval { reason } => {
                return Err(Error::NeedsApproval(reason));
            }
            Verdict::Deny { reason } => return Err(Error::Refused(reason)),
        }

        let domain = Domain::for_requirement(&requirements, self.asset)?;
        let now = now();
        let nonce = random_nonce()?;
        let authorization = Authorization {
            from: self.signer.address(),
            to: Address::from_str(&requirements.pay_to).map_err(|_| {
                Error::Invalid(format!("payTo {:?} is not an address", requirements.pay_to))
            })?,
            value: U256::from_str(&requirements.amount).map_err(|_| {
                Error::Invalid(format!("amount {:?} is not a uint256", requirements.amount))
            })?,
            valid_after: U256::ZERO,
            valid_before: U256::from(now.saturating_add(requirements.max_timeout_seconds)),
            nonce,
        };
        let digest = authorization.digest(&domain);

        let from = self.signer.address().to_string();
        let nonce_text = authorization.nonce.to_string();
        ledger.append(Entry {
            rail: Rail::X402,
            network: requirements.network.clone(),
            asset: self.asset.ticker.to_string(),
            from: from.clone(),
            to: requirements.pay_to.clone(),
            nonce: nonce_text.clone(),
            amount,
            at: now,
            state: EntryState::Pending,
            detail: Some(format!("digest {}", digest)),
        })?;

        let signature = match self.signer.sign_hash_sync(&digest) {
            Ok(signature) => signature,
            Err(error) => {
                ledger.resolve(
                    Rail::X402,
                    &from,
                    &nonce_text,
                    EntryState::Failed,
                    Some(format!("signing failed: {error}")),
                )?;
                return Err(Error::Invalid(format!("could not sign: {error}")));
            }
        };

        // `signature` is a hex string, not a byte array: the spec's payload schema is
        // `"signature": "0x2d6a…"`, and a facilitator decoding it as a string rejects an array.
        let signature_hex = hex::encode_prefixed(&signature.as_bytes());
        let payload = serde_json::json!({
            "x402Version": X402_VERSION,
            "resource": required.resource,
            "accepted": requirements,
            "payload": {
                "signature": signature_hex,
                "authorization": authorization.to_json(),
            }
        });
        let header = BASE64.encode(serde_json::to_vec(&payload)?);

        ledger.resolve(
            Rail::X402,
            &from,
            &nonce_text,
            EntryState::Signed,
            Some(format!("digest {}", digest)),
        )?;

        Ok(Prepared {
            header,
            authorization,
            signature: signature_hex,
            amount,
            accepted: requirements,
        })
    }
}

/// Load a signer from a hex private key held in `variable`.
///
/// The key is read from the environment rather than an argument: a private key on a command line is
/// in the process list and in shell history.
pub fn signer_from_env(variable: &str) -> Result<PrivateKeySigner> {
    let value = std::env::var(variable).map_err(|_| {
        Error::Invalid(format!(
            "{variable} is not set: put a hex private key for the payer account in it"
        ))
    })?;
    signer_from_hex(value.trim())
}

/// Load a signer from a hex private key string.
pub fn signer_from_hex(value: &str) -> Result<PrivateKeySigner> {
    if value.is_empty() {
        return Err(Error::Invalid("private key is empty".to_string()));
    }
    PrivateKeySigner::from_str(value).map_err(|error| {
        // Never echo the key back, not even in an error message.
        Error::Invalid(format!("private key is not a valid secp256k1 key: {error}"))
    })
}

fn random_nonce() -> Result<B256> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| Error::Invalid(format!("no system randomness available: {error}")))?;
    Ok(B256::from(bytes))
}

/// Decode base64, tolerating missing padding and the URL-safe alphabet.
fn decode_base64(value: &str) -> Result<Vec<u8>> {
    let cleaned: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let standard = cleaned.replace('-', "+").replace('_', "/");
    let padded = match standard.len() % 4 {
        0 => standard,
        2 => format!("{standard}=="),
        3 => format!("{standard}="),
        _ => return Err(Error::Invalid("base64 header has a bad length".to_string())),
    };
    BASE64
        .decode(padded)
        .map_err(|error| Error::Invalid(format!("header is not base64: {error}")))
}

fn u256_word(value: U256) -> [u8; 32] {
    value.to_be_bytes::<32>()
}

fn address_word(address: Address) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(address.as_slice());
    word
}

/// Hex helpers, so this module does not depend on the `hex` crate's API shape.
mod hex {
    pub fn encode_prefixed(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(2 + bytes.len() * 2);
        text.push_str("0x");
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed key, so signatures are reproducible in tests.
    ///
    /// This key is in a public repository and its address is
    /// `0x32894F116d847a2F39733196bE4f8EC5Fc60EF4e`. **Never send anything to it.** It exists so the
    /// digest and recovery tests are deterministic; treat it as known-compromised by definition.
    const TEST_KEY: &str = "4c0883a69102937d6231471b5dbb6204fe512961708279f2e3e8a5d4b8e3e6c9";

    fn signer() -> PrivateKeySigner {
        signer_from_hex(TEST_KEY).expect("test key")
    }

    fn requirements() -> PaymentRequirements {
        PaymentRequirements {
            scheme: "exact".to_string(),
            network: "eip155:8453".to_string(),
            amount: "50000".to_string(),
            asset: KnownAsset::usdc_base().address.to_string(),
            pay_to: "0x209693Bc6afc0C5328bA36FaF03C514EF312287C".to_string(),
            max_timeout_seconds: 60,
            extra: Extra {
                asset_transfer_method: None,
                name: Some("USD Coin".to_string()),
                version: Some("2".to_string()),
            },
        }
    }

    fn challenge() -> PaymentRequired {
        PaymentRequired {
            x402_version: 2,
            error: None,
            resource: Resource {
                url: "https://api.example.com/premium-data".to_string(),
                description: Some("premium data".to_string()),
                mime_type: Some("application/json".to_string()),
            },
            accepts: vec![requirements()],
        }
    }

    fn policy() -> SpendPolicy {
        SpendPolicy::from_json(
            r#"{
                "network": "eip155:8453",
                "asset": "usdcbase",
                "per_payment_cap": "1.00",
                "per_address_daily_cap": "5.00",
                "daily_cap": "50.00",
                "new_address_cap": "0.05",
                "allowed_payees": ["0x209693bc6afc0c5328ba36faf03c514ef312287c"],
                "deny_unlisted": false
            }"#,
        )
        .unwrap()
    }

    fn temp_ledger(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("nowpay-x402-{name}-{}.jsonl", now()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn the_domain_separator_matches_a_hand_computation() {
        // Independent recomputation of the same encoding, written out longhand.
        let domain = Domain {
            name: "USD Coin".to_string(),
            version: "2".to_string(),
            chain_id: 8453,
            verifying_contract: KnownAsset::usdc_base().address,
        };

        let mut encoded = Vec::new();
        encoded.extend_from_slice(
            keccak256(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)").as_slice(),
        );
        encoded.extend_from_slice(keccak256(b"USD Coin").as_slice());
        encoded.extend_from_slice(keccak256(b"2").as_slice());
        let mut chain_word = [0u8; 32];
        chain_word[30..].copy_from_slice(&8453u16.to_be_bytes());
        encoded.extend_from_slice(&chain_word);
        let mut contract_word = [0u8; 32];
        contract_word[12..].copy_from_slice(KnownAsset::usdc_base().address.as_slice());
        encoded.extend_from_slice(&contract_word);

        assert_eq!(domain.separator(), keccak256(&encoded));
    }

    #[test]
    fn the_struct_hash_encodes_every_field_in_order() {
        let authorization = Authorization {
            from: Address::from_str("0x857b06519E91e3A54538791bDbb0E22373e36b66").unwrap(),
            to: Address::from_str("0x209693Bc6afc0C5328bA36FaF03C514EF312287C").unwrap(),
            value: U256::from(10_000u64),
            valid_after: U256::from(1_740_672_089u64),
            valid_before: U256::from(1_740_672_154u64),
            nonce: B256::from_str(
                "0xf3746613c2d920b5fdabc0856f2aeb2d4f88ee6037b8cc5d04a71a4462f13480",
            )
            .unwrap(),
        };

        let mut encoded = Vec::new();
        encoded.extend_from_slice(Authorization::type_hash().as_slice());
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(authorization.from.as_slice());
        encoded.extend_from_slice(&word);
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(authorization.to.as_slice());
        encoded.extend_from_slice(&word);
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&10_000u64.to_be_bytes());
        encoded.extend_from_slice(&word);
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&1_740_672_089u64.to_be_bytes());
        encoded.extend_from_slice(&word);
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&1_740_672_154u64.to_be_bytes());
        encoded.extend_from_slice(&word);
        encoded.extend_from_slice(authorization.nonce.as_slice());

        assert_eq!(authorization.struct_hash(), keccak256(&encoded));
    }

    #[test]
    fn a_signature_recovers_to_the_payer() {
        let signer = signer();
        let domain = Domain::for_requirement(&requirements(), KnownAsset::usdc_base()).unwrap();
        let authorization = Authorization {
            from: signer.address(),
            to: Address::from_str(&requirements().pay_to).unwrap(),
            value: U256::from(50_000u64),
            valid_after: U256::ZERO,
            valid_before: U256::from(1_800_000_000u64),
            nonce: B256::from([7u8; 32]),
        };
        let digest = authorization.digest(&domain);
        let signature = signer.sign_hash_sync(&digest).unwrap();

        let recovered = signature
            .recover_address_from_prehash(&digest)
            .expect("recovery");
        assert_eq!(recovered, signer.address());
    }

    #[test]
    fn a_payment_needs_a_policy_that_allows_it() {
        let signer = signer();
        let policy = policy();
        let mut ledger = Ledger::open(temp_ledger("policy")).unwrap();
        let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());

        // 50_000 base units is 0.05 USD: allowed.
        let prepared = payer.authorize(&challenge(), &mut ledger).expect("allowed");
        assert_eq!(prepared.amount, MicroUsd::parse("0.05").unwrap());
        assert_eq!(
            prepared.authorization.to.to_string().to_lowercase(),
            requirements().pay_to.to_lowercase()
        );
        assert_eq!(prepared.accepted.amount, "50000");

        // The same challenge again is a *new* nonce, so it is a new payment, not a replay.
        let second = payer.authorize(&challenge(), &mut ledger).expect("allowed");
        assert_ne!(second.authorization.nonce, prepared.authorization.nonce);

        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn an_amount_over_the_cap_is_refused_before_anything_is_signed() {
        let signer = signer();
        let policy = policy();
        let mut ledger = Ledger::open(temp_ledger("cap")).unwrap();
        let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());

        let mut expensive = challenge();
        expensive.accepts[0].amount = "2000000".to_string(); // 2.00 USD
        let error = payer.authorize(&expensive, &mut ledger).unwrap_err();
        assert!(matches!(error, Error::Refused(_)), "{error:?}");
        assert!(ledger.entries().is_empty(), "nothing may be recorded");

        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn a_stranger_above_the_new_address_cap_needs_a_human() {
        let signer = signer();
        let mut policy = policy();
        policy.allowed_payees.clear();
        policy.new_address_cap = MicroUsd::parse("0.01").unwrap();
        let mut ledger = Ledger::open(temp_ledger("approval")).unwrap();
        let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());

        let error = payer.authorize(&challenge(), &mut ledger).unwrap_err();
        assert!(matches!(error, Error::NeedsApproval(_)), "{error:?}");
        assert!(ledger.entries().is_empty());

        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn a_challenge_for_another_network_or_asset_is_not_signed() {
        let signer = signer();
        let policy = policy();
        let mut ledger = Ledger::open(temp_ledger("mismatch")).unwrap();
        let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());

        let mut solana = challenge();
        solana.accepts[0].network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".to_string();
        assert!(payer.authorize(&solana, &mut ledger).is_err());

        let mut other_token = challenge();
        other_token.accepts[0].asset = "0x036CbD53842c5426634e7929541eC2318f3dCF7e".to_string();
        assert!(payer.authorize(&other_token, &mut ledger).is_err());

        // A challenge claiming the wrong EIP-712 domain is refused, not signed.
        let mut wrong_domain = challenge();
        wrong_domain.accepts[0].extra.name = Some("USDC".to_string());
        assert!(payer.authorize(&wrong_domain, &mut ledger).is_err());

        assert!(ledger.entries().is_empty());

        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn a_header_round_trips_through_base64() {
        let json = serde_json::to_vec(&challenge()).unwrap();
        let header = BASE64.encode(&json);

        let decoded = PaymentRequired::from_header(&header).unwrap();
        assert_eq!(decoded, challenge());
        // Unpadded and URL-safe forms decode too.
        let unpadded = header.trim_end_matches('=');
        assert_eq!(PaymentRequired::from_header(unpadded).unwrap(), challenge());

        assert!(PaymentRequired::from_header("not base64 !!").is_err());
    }

    #[test]
    fn the_prepared_header_carries_the_signature_and_authorization() {
        let signer = signer();
        let policy = policy();
        let mut ledger = Ledger::open(temp_ledger("header")).unwrap();
        let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());
        let prepared = payer.authorize(&challenge(), &mut ledger).unwrap();

        let bytes = BASE64.decode(&prepared.header).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["x402Version"], 2);
        assert_eq!(value["accepted"]["scheme"], "exact");
        assert_eq!(value["accepted"]["network"], "eip155:8453");
        assert_eq!(value["payload"]["authorization"]["value"], "50000");

        // The shape a facilitator actually decodes, checked field by field against the spec:
        // every top-level key present, `signature` a hex string, `nonce` a 32-byte hex string.
        for key in ["x402Version", "resource", "accepted", "payload"] {
            assert!(value.get(key).is_some(), "payload is missing {key}");
        }
        let signature = value["payload"]["signature"]
            .as_str()
            .expect("signature must be a hex string, not a byte array");
        assert_eq!(signature, prepared.signature);
        assert_eq!(signature.len(), 132);
        assert!(signature.starts_with("0x"));
        let nonce = value["payload"]["authorization"]["nonce"]
            .as_str()
            .expect("nonce must be a hex string");
        assert_eq!(nonce.len(), 66);
        for key in ["from", "to", "value", "validAfter", "validBefore", "nonce"] {
            assert!(
                value["payload"]["authorization"].get(key).is_some(),
                "authorization is missing {key}"
            );
        }
        assert!(prepared.signature.starts_with("0x"));
        assert_eq!(prepared.signature.len(), 132, "65 bytes hex encoded");

        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn an_unknown_key_is_an_error_that_does_not_leak_it() {
        let secret = "not-a-real-key-but-still-secret";
        let error = signer_from_hex(secret).unwrap_err();
        assert!(!error.to_string().contains(secret), "{error}");
    }
}
