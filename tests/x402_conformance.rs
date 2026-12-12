//! Conformance against somebody else's parser, using the spec's own documents as the vectors.
//!
//! `docs/x402.md` opens with the reason this file exists: every test in `src/x402.rs` was written
//! from the same reading of the spec as the code, so when `payload.signature` spent a release being
//! serialised as a byte array instead of a hex string, our tests agreed with our bug. A fixture that
//! we typed by hand from our own head cannot catch that. These fixtures are pasted verbatim from
//! `x402-foundation/x402`, `specs/x402-specification-v2.md` §5.1.1 and §5.2.2, and the assertions
//! are about the *spec's* required fields rather than about our structs:
//!
//!   1. we can decode what the spec says a seller sends, including the keys we do not model
//!      (`iconUrl`, `extensions`) — a parser that fails on a field it does not care about is not a
//!      liberal parser, it is a strict one wearing a disguise;
//!   2. what we emit is a valid `PaymentPayload`: `resource.url` names the resource (Required, and
//!      it must not be the payee), `accepted` carries all seven required `PaymentRequirements`
//!      fields with their spec'd JSON types, and `payload.signature` is a hex **string**;
//!   3. decoding stays liberal while *selecting* stays strict — the spec's testnet example decodes
//!      and is then refused as unpayable, because the client has no domain for that token.
//!
//! Refresh the fixtures with:
//!   gh api repos/x402-foundation/x402/contents/specs/x402-specification-v2.md --jq .content | base64 -d

#![cfg(feature = "x402")]

use nowpayments_agent_cli::ledger::Ledger;
use nowpayments_agent_cli::policy::SpendPolicy;
use nowpayments_agent_cli::x402::{decode_base64_json, payment_signature_for_transfer, Payer};
use nowpayments_agent_cli::x402::{signer_from_hex, PaymentRequired, TransferMethod};

/// §5.1.1, verbatim: `PaymentRequired`, with the optional `iconUrl` on the resource and the
/// optional `extensions` map — neither of which this crate models.
const SPEC_PAYMENT_REQUIRED: &str = r#"{
  "x402Version": 2,
  "error": "PAYMENT-SIGNATURE header is required",
  "resource": {
    "url": "https://api.example.com/premium-data",
    "description": "Access to premium market data",
    "mimeType": "application/json",
    "serviceName": "Example Market Data",
    "tags": ["market-data", "finance"],
    "iconUrl": "https://api.example.com/icon.png"
  },
  "accepts": [
    {
      "scheme": "exact",
      "network": "eip155:84532",
      "amount": "10000",
      "asset": "0x036CbD53842c5426634e7929541eC2318f3dCF7e",
      "payTo": "0x209693Bc6afc0C5328bA36FaF03C514EF312287C",
      "maxTimeoutSeconds": 60,
      "extra": {
        "name": "USDC",
        "version": "2"
      }
    }
  ],
  "extensions": {}
}"#;

/// §5.2.2, verbatim: the canonical `PaymentPayload` for the `exact` EVM scheme. This is the document
/// shape the crate has never actually been checked against.
const SPEC_PAYMENT_PAYLOAD: &str = r#"{
  "x402Version": 2,
  "resource": {
    "url": "https://api.example.com/premium-data",
    "description": "Access to premium market data",
    "mimeType": "application/json"
  },
  "accepted": {
    "scheme": "exact",
    "network": "eip155:84532",
    "amount": "10000",
    "asset": "0x036CbD53842c5426634e7929541eC2318f3dCF7e",
    "payTo": "0x209693Bc6afc0C5328bA36FaF03C514EF312287C",
    "maxTimeoutSeconds": 60,
    "extra": {
      "name": "USDC",
      "version": "2"
    }
  },
  "payload": {
    "signature": "0x2d6a7588d6acca505cbf0d9a4a227e0c52c6c34008c8e8986a1283259764173608a2ce6496642e377d6da8dbbf5836e9bd15092f9ecab05ded3d6293af148b571c",
    "authorization": {
      "from": "0x857b06519E91e3A54538791bDbb0E22373e36b66",
      "to": "0x209693Bc6afc0C5328bA36FaF03C514EF312287C",
      "value": "10000",
      "validAfter": "1740672089",
      "validBefore": "1740672154",
      "nonce": "0xf3746613c2d920b5fdabc0856f2aeb2d4f88ee6037b8cc5d04a71a4462f13480"
    }
  },
  "extensions": {}
}"#;

/// The same shape as the spec example, moved onto an asset this client actually knows: Base mainnet
/// USDC (`eip155:8453`, domain `("USD Coin", "2")`). Used for the emit-side assertions.
const PAYABLE_CHALLENGE: &str = r#"{
  "x402Version": 2,
  "resource": {
    "url": "https://api.example.com/premium-data",
    "description": "Access to premium market data",
    "mimeType": "application/json",
    "serviceName": "Example Market Data",
    "tags": ["market-data", "finance"]
  },
  "accepts": [
    {
      "scheme": "exact",
      "network": "eip155:8453",
      "amount": "20000",
      "asset": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
      "payTo": "0x209693Bc6afc0C5328bA36FaF03C514EF312287C",
      "maxTimeoutSeconds": 60,
      "extra": { "name": "USD Coin", "version": "2" }
    }
  ]
}"#;

/// The same terms, asking for the method that needs a broadcast: `extra.assetTransferMethod`.
/// Absent the key the mechanism default is `eip3009`, which is why the eip3009 test can use
/// `PAYABLE_CHALLENGE` unchanged.
const TRANSFER_CHALLENGE: &str = r#"{
  "x402Version": 2,
  "resource": {
    "url": "https://api.example.com/premium-data",
    "description": "Access to premium market data",
    "mimeType": "application/json",
    "serviceName": "Example Market Data",
    "tags": ["market-data", "finance"]
  },
  "accepts": [
    {
      "scheme": "exact",
      "network": "eip155:8453",
      "amount": "20000",
      "asset": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
      "payTo": "0x209693Bc6afc0C5328bA36FaF03C514EF312287C",
      "maxTimeoutSeconds": 60,
      "extra": { "name": "USD Coin", "version": "2", "assetTransferMethod": "onchain-transfer" }
    }
  ]
}"#;

const PAYER_KEY: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";

fn policy() -> SpendPolicy {
    SpendPolicy::from_json(
        r#"{
          "network": "eip155:8453",
          "networks": ["eip155:8453"],
          "asset": "usdcbase",
          "per_payment_cap": "1.00",
          "per_address_daily_cap": "5.00",
          "daily_cap": "10.00",
          "new_address_cap": "0.25",
          "allowed_payees": ["0x209693Bc6afc0C5328bA36FaF03C514EF312287C"],
          "deny_unlisted": false
        }"#,
    )
    .expect("policy")
}

/// A ledger file per test, so a leftover row from a previous run cannot make one pass for the wrong
/// reason.
fn temp_ledger(tag: &str) -> Ledger {
    let path = std::env::temp_dir().join(format!(
        "nowpay-conformance-{}-{}.jsonl",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    Ledger::open(&path).expect("ledger")
}

fn decode(header: &str) -> serde_json::Value {
    decode_base64_json(header).expect("base64 JSON")
}

#[test]
fn decodes_the_spec_payment_required_including_fields_we_do_not_model() {
    let required = PaymentRequired::from_json(SPEC_PAYMENT_REQUIRED).expect("spec example decodes");
    assert_eq!(required.x402_version, 2);
    assert_eq!(
        required.error.as_deref(),
        Some("PAYMENT-SIGNATURE header is required")
    );
    assert_eq!(
        required.resource.url,
        "https://api.example.com/premium-data"
    );
    assert_eq!(
        required.resource.service_name.as_deref(),
        Some("Example Market Data")
    );
    assert_eq!(required.resource.tags, vec!["market-data", "finance"]);
    // `iconUrl` and `extensions` are in the document and are not in our struct: tolerance means
    // they were ignored, not that the parse failed.
    assert!(SPEC_PAYMENT_REQUIRED.contains("\"iconUrl\""));
    assert!(SPEC_PAYMENT_REQUIRED.contains("\"extensions\""));

    let offer = &required.accepts[0];
    assert_eq!(offer.scheme, "exact");
    assert_eq!(offer.network, "eip155:84532");
    assert_eq!(
        offer.amount, "10000",
        "amount is a string of atomic units, never a float"
    );
    assert_eq!(offer.pay_to, "0x209693Bc6afc0C5328bA36FaF03C514EF312287C");
    assert_eq!(offer.max_timeout_seconds, 60);
    assert_eq!(offer.extra.name.as_deref(), Some("USDC"));
    assert_eq!(offer.extra.version.as_deref(), Some("2"));
}

#[test]
fn decoding_is_liberal_and_selecting_is_strict() {
    // The spec's own example is base-sepolia USDC. We can read it, and we must refuse to pay it:
    // no EIP-712 domain for that token, so a signature over it would be a signature for a token the
    // seller never named. That is a decision, not a parse failure, and only one of the two is a bug.
    let required = PaymentRequired::from_json(SPEC_PAYMENT_REQUIRED).expect("decode");
    let signer = signer_from_hex(PAYER_KEY).expect("signer");
    let policy = policy();
    let payer = Payer::for_policy(&signer, &policy);
    assert!(
        payer.select_offer(&required).is_none(),
        "an unknown asset must be refused, politely"
    );
    let surveyed = payer.survey(&required);
    assert_eq!(surveyed.len(), 1, "the offer is reported, not hidden");
    assert!(!surveyed[0].chosen);
    assert!(
        surveyed[0].refusal.is_some(),
        "a refusal without a reason is indistinguishable from a bug"
    );
}

#[test]
fn the_spec_payment_payload_signature_is_a_hex_string_not_a_byte_array() {
    // The bug this file was written for. `payload.signature` is `"0x…"` in the spec; an array of
    // 65 integers is what a `Vec<u8>` serde derive emits, and a facilitator decoding it as a string
    // rejects the whole payment.
    let payload: serde_json::Value = serde_json::from_str(SPEC_PAYMENT_PAYLOAD).expect("json");
    let signature = payload["payload"]["signature"]
        .as_str()
        .expect("signature must be a string on the wire");
    assert!(signature.starts_with("0x"), "{signature}");
    assert_eq!(signature.len(), 2 + 130, "0x + 65 bytes of hex");
    // And the authorization's time bounds are decimal strings, not numbers.
    assert!(payload["payload"]["authorization"]["validAfter"].is_string());
    assert!(payload["payload"]["authorization"]["validBefore"].is_string());
}

#[test]
fn our_eip3009_payment_is_a_valid_spec_payment_payload() {
    let required = PaymentRequired::from_json(PAYABLE_CHALLENGE).expect("decode");
    let signer = signer_from_hex(PAYER_KEY).expect("signer");
    let policy = policy();
    let payer = Payer::for_policy(&signer, &policy);
    let mut ledger = temp_ledger("eip3009");
    let prepared = payer
        .authorize(&required, &mut ledger)
        .expect("a known asset under a permissive-enough policy signs");
    let envelope = decode(&prepared.header);

    assert_eq!(envelope["x402Version"], 2);
    // `yield` the resource block: url is Required whenever the block is present, and it is the
    // resource, not the payee.
    assert_eq!(
        envelope["resource"]["url"],
        "https://api.example.com/premium-data"
    );
    assert_ne!(envelope["resource"]["url"], envelope["accepted"]["payTo"]);

    let accepted = &envelope["accepted"];
    for field in [
        "scheme",
        "network",
        "amount",
        "asset",
        "payTo",
        "maxTimeoutSeconds",
        "extra",
    ] {
        assert!(
            accepted.get(field).is_some(),
            "accepted is missing required field {field}"
        );
    }
    assert_eq!(accepted["amount"], "20000");
    assert_eq!(accepted["network"], "eip155:8453");
    assert!(
        accepted["maxTimeoutSeconds"].is_number(),
        "seconds is a number, not a string"
    );

    let payload = &envelope["payload"];
    let signature = payload["signature"].as_str().expect("hex string");
    assert_eq!(signature.len(), 2 + 130);
    let authorization = &payload["authorization"];
    let keys: Vec<&str> = authorization
        .as_object()
        .expect("authorization object")
        .keys()
        .map(String::as_str)
        .collect();
    for field in ["from", "to", "value", "validAfter", "validBefore", "nonce"] {
        assert!(
            keys.contains(&field),
            "authorization is missing {field}: {keys:?}"
        );
    }
    assert_eq!(
        keys.len(),
        6,
        "the spec names six fields, no more: {keys:?}"
    );

    let _ = std::fs::remove_file(ledger.path());
}

#[test]
fn our_transfer_proof_names_the_resource_and_never_the_payee() {
    // Regression: this envelope used to send `{"url": payTo}` — an address where the spec requires
    // the protected resource's URL. `x402.website` ignores the block, so nothing failed, which is
    // the point of asserting it here rather than discovering it at a seller that does check.
    let required = PaymentRequired::from_json(TRANSFER_CHALLENGE).expect("decode");
    let signer = signer_from_hex(PAYER_KEY).expect("signer");
    let ledger = temp_ledger("transfer");
    let policy = policy();
    let payer = Payer::for_policy(&signer, &policy);
    assert_eq!(
        payer.select_offer(&required).map(|offer| offer.method),
        Some(TransferMethod::OnchainTransfer),
        "extra.assetTransferMethod says onchain-transfer, so no signature may be produced"
    );
    let (_, offer, _) = payer
        .transfer_request(&required, &ledger)
        .expect("transfer request");
    let hash = format!("0x{}", "9a".repeat(32));
    let header = payment_signature_for_transfer(&offer, &hash, None).expect("proof");
    let envelope = decode(&header);

    assert_eq!(
        envelope["resource"]["url"],
        "https://api.example.com/premium-data"
    );
    assert_eq!(envelope["resource"]["serviceName"], "Example Market Data");
    assert_eq!(envelope["payload"]["txHash"], hash);
    assert!(
        envelope["payload"].get("signature").is_none(),
        "the other method's proof"
    );
    assert!(envelope["payload"].get("authorization").is_none());
    assert_eq!(envelope["accepted"]["amount"], "20000");

    let _ = std::fs::remove_file(ledger.path());
}

#[test]
fn a_document_the_spec_does_not_allow_is_still_refused() {
    // Conformance cuts both ways: tolerance is for fields we ignore, not for a missing required one.
    for broken in [
        // no resource at all
        r#"{"x402Version":2,"accepts":[]}"#,
        // accepts is required
        r#"{"x402Version":2,"resource":{"url":"https://a.example/x"}}"#,
        // amount is a required string; a number is not the same document
        r#"{"x402Version":2,"resource":{"url":"https://a.example/x"},"accepts":[{"scheme":"exact","network":"eip155:8453","amount":20000,"asset":"0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913","payTo":"0x209693Bc6afc0C5328bA36FaF03C514EF312287C","maxTimeoutSeconds":60}]}"#,
    ] {
        assert!(
            PaymentRequired::from_json(broken).is_err(),
            "should not decode: {broken}"
        );
    }
}
