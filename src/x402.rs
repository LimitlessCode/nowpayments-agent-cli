//! The x402 payer: read a `402`, satisfy its offer, hand back a header.
//!
//! This is rail A of `docs/rails.md`. A seller may ask to be paid in one of two ways, and both are
//! `scheme: "exact"`; they differ only in `extra.assetTransferMethod`:
//!
//! - **`eip3009`** (gasless): the payer signs a `transferWithAuthorization` and the **seller's**
//!   facilitator broadcasts it and pays the gas. No ETH, no RPC, no chain nonce: the nonce is 32
//!   random bytes chosen here, and the signature is the whole payment. This client pays these by
//!   itself — see [`Payer::authorize`].
//! - **`onchain-transfer`** (the payer broadcasts): the payer sends an ERC-20 `transfer` and presents
//!   the hash. `x402.website` sells this way because it runs no facilitator. This client prepares the
//!   exact transaction and then submits the hash — see [`Payer::transfer_request`] and
//!   [`Payer::payment_signature_for_transfer`]. It cannot broadcast: that needs an RPC endpoint and
//!   gas the payer holds, and both belong to the operator's wallet, not to this crate.
//!
//! Both dialects of the envelope are accepted, because the deployed servers disagree: `accepts` is the
//! v2 array every SDK emits (`x402.website`), and the `agentpay` gateway ships a single-`accepted`
//! object plus a `paymentRequired` wrapper in the body. [`PaymentRequired::from_challenge`] reads
//! either without asking the caller which one it got.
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

/// Whether the *on-chain transfer* method has ever been settled end to end.
///
/// Kept separate from [`VERIFIED`] because the two methods fail in different places and a caller
/// deserves to know which one it is about to use. The transfer request itself is checkable without a
/// chain (the calldata and the amount are arithmetic), which is why the prep half is tested; what is
/// unproven is somebody else's server reading our `PAYMENT-SIGNATURE` and confirming the receipt.
pub const ONCHAIN_TRANSFER_VERIFIED: bool = false;

/// The transfer method a seller is asking for, in `extra.assetTransferMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMethod {
    /// Signed authorisation; the seller's facilitator broadcasts and pays the gas.
    Eip3009,
    /// The payer broadcasts an ERC-20 `transfer` and presents the hash.
    OnchainTransfer,
    /// Something this client does not speak.
    Unsupported,
}

impl TransferMethod {
    /// Parse the wire value. An absent value is `eip3009`, the protocol default.
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or("eip3009") {
            "eip3009" | "eip-3009" | "authorization" => Self::Eip3009,
            "onchain-transfer" | "onchain_transfer" | "transfer" => Self::OnchainTransfer,
            _ => Self::Unsupported,
        }
    }

    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Eip3009 => "eip3009",
            Self::OnchainTransfer => "onchain-transfer",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether this client can satisfy the method on its own.
    pub fn payee_needs_eth(self) -> bool {
        matches!(self, Self::OnchainTransfer)
    }

    /// Whether a real payment has ever been settled with this method from this client.
    pub fn verified(self) -> bool {
        match self {
            Self::Eip3009 => VERIFIED,
            Self::OnchainTransfer => ONCHAIN_TRANSFER_VERIFIED,
            Self::Unsupported => false,
        }
    }
}

/// What the seller wants, decoded from the `PAYMENT-REQUIRED` header.
///
/// `Deserialize` is implemented by hand below, because the two deployed dialects disagree about the
/// name and shape of the offers array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    ///
    /// Canonical v2 name is `accepts` (an array). The `agentpay` gateway also emits a single-object
    /// `accepted` alongside it for one release, and older payloads echo one object back, so both
    /// spellings and both shapes land in this one field. A client should never have to know which
    /// server it is talking to — and must not fail on a server that sends both, which is what a bare
    /// serde `alias` does ("duplicate field"), so the wire form is decoded explicitly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts: Vec<PaymentRequirements>,
}

/// One requirement or an array of them: both shapes appear in the wild.
///
/// The single case is boxed because a `PaymentRequirements` is ~248 bytes against a `Vec`'s 24, and
/// this enum is only ever produced once per response — no reason to make every copy pay for it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    Many(Vec<PaymentRequirements>),
    One(Box<PaymentRequirements>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<PaymentRequirements> {
        match self {
            Self::Many(list) => list,
            Self::One(one) => vec![*one],
        }
    }
}

/// The wire form of a challenge, before the two spellings are merged into one list.
#[derive(Debug, Deserialize)]
struct PaymentRequiredWire {
    #[serde(rename = "x402Version")]
    x402_version: u8,
    #[serde(default)]
    error: Option<String>,
    resource: Resource,
    #[serde(default)]
    accepts: Option<OneOrMany>,
    #[serde(default)]
    accepted: Option<OneOrMany>,
}

impl From<PaymentRequiredWire> for PaymentRequired {
    fn from(wire: PaymentRequiredWire) -> Self {
        // `accepts` is authoritative; `accepted` is the legacy mirror. When a server sends both,
        // they describe the same offers, so de-duplicating them keeps the survey honest.
        let mut accepts = wire
            .accepts
            .map(OneOrMany::into_vec)
            .or_else(|| wire.accepted.map(OneOrMany::into_vec))
            .unwrap_or_default();
        accepts.dedup_by(|a, b| a == b);
        Self {
            x402_version: wire.x402_version,
            error: wire.error,
            resource: wire.resource,
            accepts,
        }
    }
}

impl<'de> Deserialize<'de> for PaymentRequired {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        PaymentRequiredWire::deserialize(deserializer).map(Self::from)
    }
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
    /// Service the resource belongs to. `x402.website` sends one; keep it so a buyer can tell two
    /// shops apart before paying.
    #[serde(
        default,
        rename = "serviceName",
        skip_serializing_if = "Option::is_none"
    )]
    pub service_name: Option<String>,
    /// Free-form tags the seller attached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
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
    /// What the seller expects inside `payload` when the buyer retries, when it says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
}

/// A seller's own description of the proof it will accept.
///
/// `x402.website` sends `{"header":"PAYMENT-SIGNATURE","fields":["txHash","from"]}`, which is how a
/// client learns the flow is a broadcast transfer before it signs anything it cannot retract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    /// Header the proof travels in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Field names the seller reads out of `payload`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

impl Extra {
    /// The transfer method, with the protocol default applied.
    pub fn method(&self) -> &str {
        self.asset_transfer_method.as_deref().unwrap_or("eip3009")
    }

    /// The transfer method, parsed.
    pub fn transfer_method(&self) -> TransferMethod {
        TransferMethod::parse(self.asset_transfer_method.as_deref())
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
            let reason = required.error.as_deref().unwrap_or("it names no reason");
            return Err(Error::Invalid(format!(
                "PAYMENT-REQUIRED offers no way to pay ({reason})"
            )));
        }
        Ok(required)
    }

    /// Decode a challenge from whatever a live server actually sent.
    ///
    /// Three spellings exist in the wild and all three are read here, in order: the
    /// `PAYMENT-REQUIRED` header (`x402.website`, spec-canonical); a JSON body with the object under
    /// `paymentRequired` next to an `error`/`message` pair (the `agentpay` gateway); and a bare JSON
    /// body that *is* the `PaymentRequired` object. `None` for both is an error with the reason, not a
    /// silent empty challenge.
    pub fn from_challenge(header: Option<&str>, body: Option<&str>) -> Result<Self> {
        if let Some(value) = header.map(str::trim).filter(|value| !value.is_empty()) {
            return Self::from_header(value);
        }
        let body = body
            .map(str::trim)
            .filter(|body| !body.is_empty())
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "the server answered 402 with neither a {PAYMENT_REQUIRED_HEADER} header nor a body"
                ))
            })?;
        let parsed: serde_json::Value = serde_json::from_str(body)
            .map_err(|error| Error::Invalid(format!("the 402 body is not JSON: {error}")))?;
        if let Some(inner) = parsed.get("paymentRequired") {
            return Self::from_json(&inner.to_string());
        }
        Self::from_json(body)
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
    /// CAIP-2 network the contract lives on, e.g. `eip155:8453`.
    pub network: &'static str,
    /// Chain id, the same fact in the form EIP-712 needs.
    pub chain_id: u64,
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
            network: "eip155:8453",
            chain_id: 8453,
            address: alloy_primitives::address!("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
            decimals: 6,
            domain_name: "USD Coin",
            domain_version: "2",
        }
    }

    /// USDC on Ethereum mainnet (`eip155:1`).
    ///
    /// Kept because the `agentpay` gateway sells on mainnet today and a payer that only knows Base
    /// cannot buy from it. Same domain (`USD Coin` / `2`), different contract — which is exactly the
    /// difference that must never be papered over, since a signature over the wrong contract address
    /// is a signature for a token that is not the one the seller named.
    pub const fn usdc_mainnet() -> Self {
        Self {
            ticker: "usdc",
            network: "eip155:1",
            chain_id: 1,
            address: alloy_primitives::address!("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"),
            decimals: 6,
            domain_name: "USD Coin",
            domain_version: "2",
        }
    }

    /// Every asset this client knows an EIP-712 domain for.
    pub const ALL: [Self; 2] = [Self::usdc_base(), Self::usdc_mainnet()];

    /// Find a known asset by network and contract address. Case-insensitive on the address.
    pub fn find(network: &str, asset: &str) -> Option<Self> {
        let wanted = Address::from_str(asset).ok()?;
        Self::ALL
            .iter()
            .copied()
            .find(|known| known.network == network && known.address == wanted)
    }

    /// Find a known asset by ticker (`usdcbase`, `usdc`).
    pub fn by_ticker(ticker: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|known| known.ticker.eq_ignore_ascii_case(ticker))
    }

    /// Whether this asset is the one a requirement names, on the network it names.
    pub fn is_offer(&self, requirements: &PaymentRequirements) -> bool {
        requirements.network == self.network
            && Address::from_str(&requirements.asset)
                .map(|asset| asset == self.address)
                .unwrap_or(false)
    }

    /// Whether a requirement is payable in this asset, on its network, with its domain.
    pub fn accepts(&self, requirements: &PaymentRequirements) -> Result<()> {
        self.check_offer(requirements).map(|_| ())
    }

    /// The same checks as [`KnownAsset::accepts`], but saying *how* the payment would be made.
    ///
    /// A method this client cannot perform is still an error here; the difference from a mismatch is
    /// that the caller is told which method, so `nowpay x402 pay` can say "this seller wants a
    /// broadcast transfer, run `transfer` then `submit`" instead of "not payable".
    pub fn check_offer(&self, requirements: &PaymentRequirements) -> Result<TransferMethod> {
        if requirements.scheme != "exact" {
            return Err(Error::Invalid(format!(
                "scheme {:?} is not supported; only \"exact\" is",
                requirements.scheme
            )));
        }
        if requirements.network != self.network {
            return Err(Error::Invalid(format!(
                "network {} is not {} ({}); this asset lives on {} only",
                requirements.network, self.network, self.ticker, self.network
            )));
        }
        let method = requirements.extra.transfer_method();
        if method == TransferMethod::Unsupported {
            return Err(Error::Invalid(format!(
                "transfer method {:?} is not supported; this client speaks eip3009 and onchain-transfer",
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
        Ok(method)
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

/// One offer from a challenge, resolved against an asset this client knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer<'r> {
    /// The seller's terms, verbatim: this is what must be echoed back as `accepted`.
    pub requirements: &'r PaymentRequirements,
    /// The resource being bought, also verbatim. `PaymentPayload.resource` is optional in the spec
    /// but `resource.url` is **required** whenever the block is sent, and it must be the URL of the
    /// protected resource — not the payee. Echoing the seller's own block is the only way to get
    /// that right without inventing a field the seller never sent.
    pub resource: &'r Resource,
    /// The asset the terms resolve to.
    pub asset: KnownAsset,
    /// How the money would move.
    pub method: TransferMethod,
}

impl Offer<'_> {
    /// A one-line reason this offer cannot be paid, or `None` when it can.
    pub fn refusal(&self) -> Option<String> {
        if self.method == TransferMethod::Unsupported {
            return Some(format!(
                "transfer method {:?} is not supported",
                self.requirements.extra.method()
            ));
        }
        None
    }
}

/// One offer as `inspect` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurveyedOffer {
    /// The seller's terms.
    pub requirements: PaymentRequirements,
    /// Why this client cannot pay it, or `None` when it can.
    pub refusal: Option<String>,
    /// Whether this is the offer [`Payer::authorize`] would use.
    pub chosen: bool,
}

/// Signs x402 payments under a spend policy.
///
/// Holds the set of assets the payer can settle in, not a single one: the same policy covers Base and
/// mainnet, and the seller's offer decides which. A payer built with [`Payer::new`] still pays exactly
/// one asset — that constructor is kept because it is what the docs and the tests use, and because
/// "one asset, one domain" is the safe default for a caller who knows what it is buying.
#[derive(Debug)]
pub struct Payer<'a> {
    signer: &'a PrivateKeySigner,
    policy: &'a SpendPolicy,
    assets: Vec<KnownAsset>,
}

impl<'a> Payer<'a> {
    /// Build a payer for one signer, one policy and one asset.
    pub fn new(signer: &'a PrivateKeySigner, policy: &'a SpendPolicy, asset: KnownAsset) -> Self {
        Self {
            signer,
            policy,
            assets: vec![asset],
        }
    }

    /// Build a payer that can settle in several assets, in the order given.
    pub fn with_assets(
        signer: &'a PrivateKeySigner,
        policy: &'a SpendPolicy,
        assets: Vec<KnownAsset>,
    ) -> Self {
        Self {
            signer,
            policy,
            assets,
        }
    }

    /// Build a payer from the registry, filtered to the networks the policy allows.
    ///
    /// This is what a CLI wants: no asset pinned by hand, and a policy that still decides which chains
    /// may be paid.
    pub fn for_policy(signer: &'a PrivateKeySigner, policy: &'a SpendPolicy) -> Self {
        let assets: Vec<KnownAsset> = KnownAsset::ALL
            .iter()
            .copied()
            .filter(|asset| policy.pays_network_id(asset.network))
            .collect();
        Self {
            signer,
            policy,
            assets: if assets.is_empty() {
                // A policy on a chain this client has no token for: keep the registry so the error
                // names the mismatch instead of claiming there is nothing to pay with.
                KnownAsset::ALL.to_vec()
            } else {
                assets
            },
        }
    }

    /// The address that will pay.
    pub fn address(&self) -> Address {
        self.signer.address()
    }

    /// The assets this payer can settle in.
    pub fn assets(&self) -> &[KnownAsset] {
        &self.assets
    }

    /// The best offer this payer would accept, if any.
    ///
    /// Decisions, in order: the network must be one the policy allows; the asset must be one this
    /// client knows the EIP-712 domain of; then **gasless before gas**, because a payer that holds no
    /// ETH cannot broadcast a transfer; then the seller's own ordering; then the cheapest.
    ///
    /// The gasless-first rule is a deliberate departure from "seller order is preference": a seller
    /// that offers both methods is telling us it can settle either, and the one that does not spend
    /// the payer's gas is the one that fits an autonomous agent. It never overrides the policy.
    pub fn select_offer<'r>(&self, required: &'r PaymentRequired) -> Option<Offer<'r>> {
        let mut best: Option<(u8, usize, u64, Offer<'r>)> = None;
        for (index, requirements) in required.accepts.iter().enumerate() {
            if !self.policy.pays_network_id(&requirements.network) {
                continue;
            }
            let Some(asset) = self
                .assets
                .iter()
                .copied()
                .find(|asset| asset.is_offer(requirements))
            else {
                continue;
            };
            let Ok(method) = asset.check_offer(requirements) else {
                continue;
            };
            let Ok(amount) = asset.amount_to_usd(&requirements.amount) else {
                continue;
            };
            let class = match method {
                TransferMethod::Eip3009 => 0,
                TransferMethod::OnchainTransfer => 1,
                TransferMethod::Unsupported => continue,
            };
            let rank = (class, index, amount.micros());
            let better = match &best {
                None => true,
                Some((best_class, best_index, best_amount, _)) => {
                    (class, index, amount.micros()) < (*best_class, *best_index, *best_amount)
                }
            };
            let _ = rank;
            if better {
                best = Some((
                    class,
                    index,
                    amount.micros(),
                    Offer {
                        requirements,
                        resource: &required.resource,
                        asset,
                        method,
                    },
                ));
            }
        }
        best.map(|(_, _, _, offer)| offer)
    }

    /// The requirement this payer would accept, if any. See [`Payer::select_offer`] for the rule.
    pub fn select<'r>(&self, required: &'r PaymentRequired) -> Option<&'r PaymentRequirements> {
        self.select_offer(required).map(|offer| offer.requirements)
    }

    /// Every offer, with the reason it is not payable and whether it is the one that was chosen.
    ///
    /// `refusal` answers "could this client pay this at all"; `chosen` answers "is this the one
    /// `authorize` would use". Two offers can both be payable and only one be chosen, which is exactly
    /// the case a seller offering `eip3009` and `onchain-transfer` creates.
    pub fn survey(&self, required: &PaymentRequired) -> Vec<SurveyedOffer> {
        let chosen = self
            .select_offer(required)
            .map(|offer| offer.requirements.clone());
        required
            .accepts
            .iter()
            .map(|requirements| {
                let picked = Some(requirements) == chosen.as_ref();
                let reason = if !self.policy.pays_network_id(&requirements.network) {
                    Some(format!(
                        "network {} is not allowed by the policy",
                        requirements.network
                    ))
                } else if let Some(asset) = self
                    .assets
                    .iter()
                    .copied()
                    .find(|asset| asset.is_offer(requirements))
                {
                    asset
                        .check_offer(requirements)
                        .err()
                        .map(|error| error.to_string())
                } else {
                    Some(format!(
                        "asset {} on {} is not one this client knows the EIP-712 domain of",
                        requirements.asset, requirements.network
                    ))
                };
                SurveyedOffer {
                    requirements: requirements.clone(),
                    refusal: reason,
                    chosen: picked,
                }
            })
            .collect()
    }

    /// Check a challenge against the policy without signing anything.
    pub fn check(
        &self,
        required: &PaymentRequired,
        ledger: &Ledger,
    ) -> Result<(PaymentRequirements, MicroUsd, Verdict)> {
        let (offer, amount, verdict) = self.plan(required, ledger)?;
        Ok((offer.requirements.clone(), amount, verdict))
    }

    /// Check a challenge and return the resolved offer, without signing anything.
    pub fn plan<'r>(
        &self,
        required: &'r PaymentRequired,
        ledger: &Ledger,
    ) -> Result<(Offer<'r>, MicroUsd, Verdict)> {
        let offer = self.select_offer(required).ok_or_else(|| {
            let offered = required
                .accepts
                .iter()
                .map(|accept| format!("{}/{} ({})", accept.network, accept.asset, accept.extra.method()))
                .collect::<Vec<_>>()
                .join(", ");
            let payable = self
                .assets
                .iter()
                .map(|asset| format!("{} on {}", asset.ticker, asset.network))
                .collect::<Vec<_>>()
                .join(", ");
            Error::Invalid(format!(
                "no acceptable payment: the seller offers [{offered}], this payer settles [{payable}] under scheme \"exact\" (policy networks: {})",
                self.policy.networks().join(", ")
            ))
        })?;
        if let Some(reason) = offer.refusal() {
            return Err(Error::Invalid(reason));
        }
        let amount = offer.asset.amount_to_usd(&offer.requirements.amount)?;
        let payee = PayoutAddress::parse(&offer.requirements.pay_to)?;
        let now = now();
        let verdict = self.policy.check_with_payee_total(
            Rail::X402,
            &payee,
            amount,
            ledger.spent_today(now),
            ledger.spent_to_payee_today(now, &payee),
        );
        Ok((offer, amount, verdict))
    }

    /// Check, record, then sign.
    ///
    /// The order is the safety property: the ledger row exists before the signature does, so a crash
    /// cannot produce a live authorization that nothing knows about.
    ///
    /// Refuses an offer whose method is `onchain-transfer`: that one needs a broadcast this crate
    /// cannot make (no RPC, no gas), and the caller is pointed at [`Payer::transfer_request`] rather
    /// than left with a signature nobody can use.
    pub fn authorize(&self, required: &PaymentRequired, ledger: &mut Ledger) -> Result<Prepared> {
        let (offer, amount, verdict) = self.plan(required, ledger)?;
        let requirements = offer.requirements.clone();
        let asset = offer.asset;
        if offer.method != TransferMethod::Eip3009 {
            return Err(Error::Invalid(format!(
                "{} asks for extra.assetTransferMethod \"{}\" and this client signs eip3009 only: \
                 prepare the transfer it wants, broadcast it, then submit the hash",
                requirements.network,
                requirements.extra.method()
            )));
        }
        match verdict {
            Verdict::Allow => {}
            Verdict::NeedsApproval { reason } => {
                return Err(Error::NeedsApproval(reason));
            }
            Verdict::Deny { reason } => return Err(Error::Refused(reason)),
        }

        let domain = Domain::for_requirement(&requirements, asset)?;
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
            asset: asset.ticker.to_string(),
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

/// The transaction a seller wanting `onchain-transfer` is asking for.
///
/// Deliberately *not* signed here: every field is arithmetic the payer can check, and the one thing
/// this struct cannot supply is a nonce and a gas price, which only the chain knows. Print it, let a
/// wallet broadcast it, then submit the hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRequest {
    /// CAIP-2 network the transfer must be broadcast on.
    pub network: String,
    /// Chain id, for the wallet's own sanity check.
    pub chain_id: u64,
    /// The token contract (the transaction's `to`).
    pub asset: Address,
    /// Asset ticker, for logs.
    pub ticker: &'static str,
    /// Recipient of the transfer.
    pub pay_to: Address,
    /// Amount in the asset's base units, decimal string, exactly as the seller stated it.
    pub amount: String,
    /// `transfer(address,uint256)` calldata, hex.
    pub data: String,
    /// Native value to attach: zero. This is an ERC-20 call, never a value transfer.
    pub value: String,
    /// What it costs, in USD.
    pub amount_usd: MicroUsd,
    /// ETH the payer must hold to broadcast it, as the seller's own docs warn.
    pub needs_gas: bool,
}

impl TransferRequest {
    /// The JSON an agent reads: everything needed to build the transaction, nothing else.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "network": self.network,
            "chain_id": self.chain_id,
            "to": self.asset.to_string(),
            "data": self.data,
            "value": self.value,
            "pay_to": self.pay_to.to_string(),
            "amount_base_units": self.amount,
            "amount_usd": self.amount_usd.to_string(),
            "asset": self.ticker,
            "needs_gas": self.needs_gas,
            "note": "broadcast this ERC-20 transfer with your own wallet, then run `nowpay x402 submit --url <resource> --tx-hash <hash>`",
        })
    }
}

impl<'a> Payer<'a> {
    /// Build the ERC-20 transfer a `onchain-transfer` offer wants, without sending it.
    ///
    /// Applies the same policy check as a signature would, so an over-cap payment is refused here
    /// rather than after the payer has spent gas on it.
    pub fn transfer_request<'r>(
        &self,
        required: &'r PaymentRequired,
        ledger: &Ledger,
    ) -> Result<(TransferRequest, Offer<'r>, Verdict)> {
        let (offer, amount, verdict) = self.plan(required, ledger)?;
        if offer.method != TransferMethod::OnchainTransfer {
            return Err(Error::Invalid(format!(
                "{} wants {:?}, not a broadcast transfer: sign it with `authorize` instead",
                offer.requirements.network,
                offer.method.as_str()
            )));
        }
        let pay_to = Address::from_str(&offer.requirements.pay_to).map_err(|_| {
            Error::Invalid(format!(
                "payTo {:?} is not an EVM address",
                offer.requirements.pay_to
            ))
        })?;
        let amount_units = U256::from_str(&offer.requirements.amount).map_err(|_| {
            Error::Invalid(format!(
                "amount {:?} is not a uint256 in base units",
                offer.requirements.amount
            ))
        })?;
        // transfer(address,uint256)
        let mut calldata = Vec::with_capacity(68);
        calldata.extend_from_slice(&[0xa9, 0x05, 0x9c, 0xbb]);
        calldata.extend_from_slice(&address_word(pay_to));
        calldata.extend_from_slice(&u256_word(amount_units));
        Ok((
            TransferRequest {
                network: offer.requirements.network.clone(),
                chain_id: offer.asset.chain_id,
                asset: offer.asset.address,
                ticker: offer.asset.ticker,
                pay_to,
                amount: offer.requirements.amount.clone(),
                data: hex::encode_prefixed(&calldata),
                value: "0x0".to_string(),
                amount_usd: amount,
                needs_gas: true,
            },
            offer,
            verdict,
        ))
    }

    /// The `PAYMENT-SIGNATURE` header for a transfer that has already been broadcast.
    ///
    /// Uses this payer's address as `from` when none is given. Prefer
    /// [`payment_signature_for_transfer`] when the wallet that broadcast is not the signing key —
    /// presenting a hash needs no key at all, and this method is only a convenience.
    pub fn payment_signature_for_transfer(
        &self,
        offer: &Offer<'_>,
        tx_hash: &str,
        from: Option<Address>,
    ) -> Result<String> {
        payment_signature_for_transfer(offer, tx_hash, from.or(Some(self.signer.address())))
    }
}

/// The `PAYMENT-SIGNATURE` header for a transfer that has already been broadcast.
///
/// Shape is the seller's, not ours: `payload.txHash` (and `payload.from` when the payer is known) is
/// what `x402.website` reads, and it refuses a payload carrying an `authorization` or a `signature`
/// outright. The chosen terms are echoed back as `accepted`, because the `agentpay` gateway compares
/// that object and a seller that ignores it loses nothing.
///
/// `resource` echoes the seller's own ResourceInfo block. The spec makes `PaymentPayload.resource`
/// optional but its `url` **required** when present, and this used to send the `payTo` address there:
/// a field the seller can read and would be right to reject as not-a-URL. `x402.website` ignores the
/// block, so nothing failed at the time — which is exactly how a payload bug survives its own tests.
///
/// Needs no private key: the transaction exists on chain and the hash *is* the proof. `from` is
/// optional for the same reason the seller treats it as optional — the chain already knows who paid.
pub fn payment_signature_for_transfer(
    offer: &Offer<'_>,
    tx_hash: &str,
    from: Option<Address>,
) -> Result<String> {
    let hash = tx_hash.trim();
    if !is_transaction_hash(hash) {
        return Err(Error::Invalid(format!(
            "tx hash {hash:?} is not a 32-byte transaction hash (0x + 64 hex characters)"
        )));
    }
    let mut payload = serde_json::json!({
        "txHash": hash.to_lowercase(),
        "network": offer.requirements.network,
    });
    if let Some(from) = from {
        payload["from"] = serde_json::Value::String(from.to_string());
    }
    let envelope = serde_json::json!({
        "x402Version": X402_VERSION,
        "resource": offer.resource,
        "accepted": offer.requirements,
        "payload": payload,
    });
    Ok(BASE64.encode(serde_json::to_vec(&envelope)?))
}

/// Whether `value` is `0x` + 64 hex characters.
pub fn is_transaction_hash(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("0x") else {
        return false;
    };
    rest.len() == 64 && rest.chars().all(|c| c.is_ascii_hexdigit())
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

/// Decode a base64 header value into JSON, for callers that want the raw object.
///
/// The `PAYMENT-RESPONSE` receipt is the reason this is public: it is a base64 JSON blob with no
/// typed shape in this crate, and a payer that cannot read it cannot tell a settlement from a refusal.
pub fn decode_base64_json(value: &str) -> Result<serde_json::Value> {
    let bytes = decode_base64(value)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| Error::Invalid(format!("header is not JSON: {error}")))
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
                proof: None,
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
                service_name: None,
                tags: Vec::new(),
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
    // ---------------------------------------------------------------------------------------------
    // Interop tests. The two fixtures below are not invented: they were produced by running the
    // sellers' own code, so a passing test means this client reads what those servers actually emit.
    //
    //   x402.website  (Base, onchain-transfer, `accepts` array, proof descriptor)
    //     cd ~/x402-engine && esbuild src/server/x402.ts --bundle --format=esm --platform=node \
    //       --outfile=/tmp/x402bundle.mjs && node /tmp/gen_engine.mjs     # paymentRequiredHeader()
    //
    //   agentpay gateway (mainnet, eip3009, single `accepted`, `paymentRequired` body wrapper)
    //     cd ~/agentpay && esbuild src/x402.ts --bundle --format=esm --platform=node \
    //       --outfile=/tmp/agentpayx402.mjs && node /tmp/gen_agentpay.mjs # emit402() body
    // ---------------------------------------------------------------------------------------------

    /// `PAYMENT-REQUIRED` from x402.website's `paymentRequiredHeader()`.
    const X402_WEBSITE_HEADER: &str = "eyJ4NDAyVmVyc2lvbiI6MiwicmVzb3VyY2UiOnsidXJsIjoiaHR0cHM6Ly94NDAyLndlYnNpdGUvYXBpL2hhbmRsZXMvYXJ0aWZpY2lhL3F1b3RlIiwiZGVzY3JpcHRpb24iOiJNYXJrZXRwbGFjZSBxdW90ZSBmb3IgQGFydGlmaWNpYSIsIm1pbWVUeXBlIjoiYXBwbGljYXRpb24vanNvbiIsInNlcnZpY2VOYW1lIjoieDQwMi53ZWJzaXRlIiwidGFncyI6WyJxdW90ZSIsIm1hcmtldHBsYWNlIl19LCJhY2NlcHRzIjpbeyJzY2hlbWUiOiJleGFjdCIsIm5ldHdvcmsiOiJlaXAxNTU6ODQ1MyIsImFzc2V0IjoiMHg4MzM1ODlmY2Q2ZWRiNmUwOGY0YzdjMzJkNGY3MWI1NGJkYTAyOTEzIiwiYW1vdW50IjoiNTAwMDAiLCJwYXlUbyI6IjB4MjA5NjkzQmM2YWZjMEM1MzI4YkEzNkZhRjAzQzUxNEVGMzEyMjg3QyIsIm1heFRpbWVvdXRTZWNvbmRzIjo5MDAsImV4dHJhIjp7Im5hbWUiOiJVU0QgQ29pbiIsInZlcnNpb24iOiIyIiwiYXNzZXRUcmFuc2Zlck1ldGhvZCI6Im9uY2hhaW4tdHJhbnNmZXIiLCJwcm9vZiI6eyJoZWFkZXIiOiJQQVlNRU5ULVNJR05BVFVSRSIsImZpZWxkcyI6WyJ0eEhhc2giLCJmcm9tIl19fX1dfQ==";

    /// The 402 **body** from the agentpay gateway *before* it aligned: one `accepted` object, no
    /// `accepts` array, no `error` — the dialect that used to break this client's decoder.
    const AGENTPAY_BODY_LEGACY: &str = r#"{"error":"payment_required","message":"This resource requires payment. Send a PAYMENT-SIGNATURE header with your x402 payment payload.","paymentRequired":{"x402Version":2,"resource":{"url":"https://pay.artificia.cc/x402/lnk_demo123","description":"Pro plan","mimeType":"application/json"},"accepted":{"scheme":"exact","network":"eip155:1","amount":"5000000","asset":"0xA0b86991c6218b36c1d19d4a2e9eb0ce3606eb48","payTo":"0x209693Bc6afc0C5328bA36FaF03C514EF312287C","maxTimeoutSeconds":300,"extra":{"assetTransferMethod":"eip3009","name":"USD Coin","version":"2","usd_equiv":"5.00"}}}}"#;

    /// The gateway's **current** output, generated from `emit402()`: `accepts` array plus the
    /// one-release `accepted` mirror, `error`, and a `resource` block with `serviceName`.
    const AGENTPAY_BODY: &str = r#"{"error":"payment_required","message":"This resource requires payment. Send a PAYMENT-SIGNATURE header with your x402 payment payload.","paymentRequired":{"x402Version":2,"error":"payment_required","resource":{"url":"https://pay.artificia.cc/x402/lnk_demo123","description":"Pro plan","mimeType":"application/json","serviceName":"artificia.cc","tags":["agentpay","x402"]},"accepts":[{"scheme":"exact","network":"eip155:1","amount":"5000000","asset":"0xA0b86991c6218b36c1d19d4a2e9eb0ce3606eb48","payTo":"0x209693Bc6afc0C5328bA36FaF03C514EF312287C","maxTimeoutSeconds":300,"extra":{"assetTransferMethod":"eip3009","name":"USD Coin","version":"2","proof":{"header":"PAYMENT-SIGNATURE","fields":["signature","authorization"]},"usd_equiv":"5.00","chain_id":1,"ticker":"usdc"}}],"accepted":{"scheme":"exact","network":"eip155:1","amount":"5000000","asset":"0xA0b86991c6218b36c1d19d4a2e9eb0ce3606eb48","payTo":"0x209693Bc6afc0C5328bA36FaF03C514EF312287C","maxTimeoutSeconds":300,"extra":{"assetTransferMethod":"eip3009","name":"USD Coin","version":"2","proof":{"header":"PAYMENT-SIGNATURE","fields":["signature","authorization"]},"usd_equiv":"5.00","chain_id":1,"ticker":"usdc"}}}}"#;

    fn policy_over(networks: &[&str]) -> SpendPolicy {
        let networks: Vec<String> = networks.iter().map(|network| network.to_string()).collect();
        let document = serde_json::json!({
            "network": networks.first().cloned().unwrap_or_else(|| "eip155:8453".to_string()),
            "networks": networks,
            "asset": "usdcbase",
            "per_payment_cap": "1.00",
            "per_address_daily_cap": "5.00",
            "daily_cap": "10.00",
            "new_address_cap": "0.25",
            "allowed_payees": ["0x209693Bc6afc0C5328bA36FaF03C514EF312287C"],
            "deny_unlisted": false,
        });
        SpendPolicy::from_json(&document.to_string()).expect("policy")
    }

    #[test]
    fn reads_the_challenge_x402_website_actually_sends() {
        let required = PaymentRequired::from_header(X402_WEBSITE_HEADER).expect("decode");
        assert_eq!(required.x402_version, 2);
        assert_eq!(required.accepts.len(), 1);
        let offer = &required.accepts[0];
        assert_eq!(offer.network, "eip155:8453");
        assert_eq!(offer.amount, "50000");
        assert_eq!(
            offer.extra.transfer_method(),
            TransferMethod::OnchainTransfer
        );
        assert_eq!(offer.extra.name.as_deref(), Some("USD Coin"));
        // The proof descriptor is how a client learns the flow before signing anything.
        let proof = offer.extra.proof.as_ref().expect("proof descriptor");
        assert_eq!(proof.header.as_deref(), Some("PAYMENT-SIGNATURE"));
        assert_eq!(proof.fields, vec!["txHash".to_string(), "from".to_string()]);
        // Resource metadata survives, so a buyer can tell which shop it is paying.
        assert_eq!(
            required.resource.service_name.as_deref(),
            Some("x402.website")
        );
        assert_eq!(
            required.resource.tags,
            vec!["quote".to_string(), "marketplace".to_string()]
        );
    }

    #[test]
    fn reads_the_challenge_our_own_gateway_sends() {
        // The single-object `accepted` under a `paymentRequired` wrapper: the dialect that used to
        // fail to deserialize at all, which is why the CLI could not pay its own paywall.
        let required =
            PaymentRequired::from_challenge(None, Some(AGENTPAY_BODY_LEGACY)).expect("decode");
        assert_eq!(required.accepts.len(), 1);
        let offer = &required.accepts[0];
        assert_eq!(offer.network, "eip155:1");
        assert_eq!(offer.amount, "5000000");
        assert_eq!(offer.extra.transfer_method(), TransferMethod::Eip3009);
        assert_eq!(
            required.accepts[0].asset.to_lowercase(),
            "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
        );
        // A header wins over a body, as it does in every spec-compliant server.
        let from_header =
            PaymentRequired::from_challenge(Some(X402_WEBSITE_HEADER), Some(AGENTPAY_BODY))
                .expect("decode");
        assert_eq!(from_header.accepts[0].network, "eip155:8453");
        // Neither source is an error that says why.
        let error = PaymentRequired::from_challenge(None, None).unwrap_err();
        assert!(error.to_string().contains("PAYMENT-REQUIRED"), "{error}");
    }

    #[test]
    fn a_server_that_sends_accepts_and_accepted_both_is_read_not_rejected() {
        // Found by pointing this client at our own gateway after it started emitting the canonical
        // `accepts` array while keeping `accepted` as a one-release alias: a bare serde alias made
        // that a hard parse error ("duplicate field `accepts`"), which is the worst kind of
        // incompatibility — the seller is more spec-compliant than the buyer.
        // AGENTPAY_BODY is the gateway's current output: an `accepts` array *and* the mirror.
        let required = PaymentRequired::from_challenge(None, Some(AGENTPAY_BODY)).expect("decode");
        assert_eq!(
            required.accepts.len(),
            1,
            "the mirror must not become a second offer"
        );
        assert_eq!(required.accepts[0].network, "eip155:1");
        assert_eq!(required.error.as_deref(), Some("payment_required"));
        assert_eq!(
            required.resource.service_name.as_deref(),
            Some("artificia.cc"),
            "the resource block survives, so a buyer can see which gateway it is paying"
        );
    }

    #[test]
    fn a_policy_over_two_networks_can_pay_both_sellers() {
        let signer = signer();
        let policy = policy_over(&["eip155:8453", "eip155:1"]);
        assert!(policy.pays_network_id("eip155:8453"));
        assert!(policy.pays_network_id("eip155:1"));
        assert!(!policy.pays_network_id("eip155:137"));

        let website = PaymentRequired::from_header(X402_WEBSITE_HEADER).unwrap();
        let gateway = PaymentRequired::from_challenge(None, Some(AGENTPAY_BODY)).unwrap();
        let payer = Payer::for_policy(&signer, &policy);
        assert_eq!(
            payer.select_offer(&website).map(|offer| offer.method),
            Some(TransferMethod::OnchainTransfer)
        );
        assert_eq!(
            payer.select_offer(&gateway).map(|offer| offer.method),
            Some(TransferMethod::Eip3009)
        );

        // A policy that only allows mainnet must refuse the Base seller rather than pay it blind.
        let mainnet_only = policy_over(&["eip155:1"]);
        let payer = Payer::for_policy(&signer, &mainnet_only);
        assert!(payer.select_offer(&website).is_none());
        assert!(payer.select_offer(&gateway).is_some());
    }

    #[test]
    fn gasless_is_preferred_when_a_seller_offers_both() {
        let signer = signer();
        let policy = policy_over(&["eip155:8453"]);
        let payer = Payer::for_policy(&signer, &policy);
        let mut required = PaymentRequired::from_header(X402_WEBSITE_HEADER).unwrap();
        // Same seller, same resource, now offering the gasless method second.
        let mut gasless = required.accepts[0].clone();
        gasless.extra.asset_transfer_method = Some("eip3009".to_string());
        required.accepts.push(gasless);

        let chosen = payer.select_offer(&required).expect("an offer");
        assert_eq!(chosen.method, TransferMethod::Eip3009);
        // ...but the seller's order still wins inside one class, and the survey says why the other
        // offer was not chosen.
        let survey = payer.survey(&required);
        assert_eq!(survey.len(), 2);
        // Both are payable; exactly one is the offer the payer would use.
        assert_eq!(
            survey
                .iter()
                .filter(|offer| offer.refusal.is_none())
                .count(),
            2
        );
        assert_eq!(survey.iter().filter(|offer| offer.chosen).count(), 1);
        assert_eq!(
            survey
                .iter()
                .find(|offer| offer.chosen)
                .map(|offer| offer.requirements.extra.method()),
            Some("eip3009")
        );
    }

    #[test]
    fn the_transfer_request_is_the_transaction_the_seller_asked_for() {
        let signer = signer();
        let policy = policy_over(&["eip155:8453"]);
        let ledger = Ledger::open(temp_ledger("transfer")).unwrap();
        let payer = Payer::for_policy(&signer, &policy);
        let required = PaymentRequired::from_header(X402_WEBSITE_HEADER).unwrap();
        let (request, offer, verdict) = payer
            .transfer_request(&required, &ledger)
            .expect("prepared");

        assert!(verdict.is_allow());
        assert_eq!(offer.method, TransferMethod::OnchainTransfer);
        assert_eq!(request.chain_id, 8453);
        assert_eq!(request.network, "eip155:8453");
        assert_eq!(
            request.asset.to_string().to_lowercase(),
            "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"
        );
        // transfer(address,uint256) = 0xa9059cbb + payee word + amount word
        assert!(request.data.starts_with("0xa9059cbb"), "{}", request.data);
        assert_eq!(request.data.len(), 2 + 8 + 64 + 64);
        assert!(request
            .data
            .to_lowercase()
            .contains("209693bc6afc0c5328ba36faf03c514ef312287c"));
        assert!(request.data.ends_with(&format!("{:064x}", 50_000u64)));
        assert_eq!(
            request.value, "0x0",
            "an ERC-20 call never carries native value"
        );
        assert_eq!(request.amount, "50000");
        assert_eq!(request.amount_usd, MicroUsd::parse("0.05").unwrap());
        assert!(request.needs_gas, "the payer must hold ETH for this method");

        // The same challenge through `authorize` is refused, with the reason and the way forward.
        let mut ledger = Ledger::open(temp_ledger("transfer-refuse")).unwrap();
        let error = payer.authorize(&required, &mut ledger).unwrap_err();
        assert!(error.to_string().contains("onchain-transfer"), "{error}");
        assert!(ledger.entries().is_empty(), "nothing was signed");

        let _ = std::fs::remove_file(ledger.path());
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn the_submitted_proof_is_a_tx_hash_and_nothing_else() {
        let signer = signer();
        let policy = policy_over(&["eip155:8453"]);
        let ledger = Ledger::open(temp_ledger("proof")).unwrap();
        let payer = Payer::for_policy(&signer, &policy);
        let required = PaymentRequired::from_header(X402_WEBSITE_HEADER).unwrap();
        let (_, offer, _) = payer.transfer_request(&required, &ledger).unwrap();

        let hash = format!("0x{}", "9a".repeat(32));
        let header = payer
            .payment_signature_for_transfer(&offer, &hash, None)
            .expect("proof");
        let envelope: serde_json::Value =
            serde_json::from_slice(&BASE64.decode(&header).unwrap()).unwrap();
        assert_eq!(envelope["x402Version"], 2);
        assert_eq!(envelope["payload"]["txHash"], hash);
        assert!(envelope["payload"]["from"]
            .as_str()
            .unwrap()
            .starts_with("0x"));
        // x402.website refuses a payload carrying any of these: they are the other method.
        assert!(envelope["payload"].get("signature").is_none());
        assert!(envelope["payload"].get("authorization").is_none());
        // The chosen terms are echoed, because the other seller compares them.
        assert_eq!(envelope["accepted"]["amount"], "50000");
        assert_eq!(envelope["accepted"]["network"], "eip155:8453");

        // A hash that is not a hash is refused before it reaches a server.
        for bad in ["", "0x123", "not-a-hash", &"0x".to_string().repeat(33)] {
            assert!(
                payer
                    .payment_signature_for_transfer(&offer, bad, None)
                    .is_err(),
                "{bad:?} should not be submitted"
            );
        }
        assert!(is_transaction_hash(&hash));
        assert_eq!(hash.len(), 66, "0x + 64 hex");
        assert!(!is_transaction_hash(&hash[..65]), "one hex character short");
        assert!(!is_transaction_hash(&format!("{hash}00")), "one too many");
        assert!(!is_transaction_hash("sig:0xdead"));
    }

    #[test]
    fn an_over_cap_transfer_is_refused_before_any_gas_is_spent() {
        let signer = signer();
        let mut policy = policy_over(&["eip155:8453"]);
        policy.per_payment_cap = MicroUsd::parse("0.01").unwrap();
        policy.new_address_cap = MicroUsd::parse("0.01").unwrap();
        let ledger = Ledger::open(temp_ledger("transfer-cap")).unwrap();
        let payer = Payer::for_policy(&signer, &policy);
        let required = PaymentRequired::from_header(X402_WEBSITE_HEADER).unwrap();
        let (_, _, verdict) = payer.transfer_request(&required, &ledger).expect("plan");
        assert!(!verdict.is_allow());
        let _ = std::fs::remove_file(ledger.path());
    }
}
