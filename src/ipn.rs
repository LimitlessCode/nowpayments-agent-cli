//! IPN (webhook) verification.
//!
//! NOWPayments signs the body with HMAC-SHA512 over a JSON string with its keys sorted:
//! `JSON.stringify(params, Object.keys(params).sort())`. We rebuild that string from the
//! raw request body, then compare in constant time.
//!
//! One honest caveat: the JS recipe sorts top-level keys and, because the second argument
//! to `JSON.stringify` is also a key allow-list, filters nested objects to those same
//! names. NOWPayments sends flat bodies today (plus arrays), which round-trips exactly.
//! If a nested object ever shows up and signatures stop matching, compare against a
//! captured sample before assuming the client is wrong.
//!
//! Always verify the *raw* bytes. A framework that parses and re-serialises the body can
//! change the number formatting and break a perfectly valid signature.

use std::collections::BTreeMap;

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha512;

use crate::error::{Error, Result};

type HmacSha512 = Hmac<Sha512>;

/// Rebuild the canonical string NOWPayments signs: one JSON object, keys sorted.
pub fn canonical_body(raw_body: &[u8]) -> Result<String> {
    let value: Value = serde_json::from_slice(raw_body).map_err(|_| Error::InvalidIpnBody)?;
    let map = match value {
        Value::Object(map) => map,
        _ => return Err(Error::InvalidIpnBody),
    };

    // BTreeMap sorts by key; serde_json::Map keeps insertion order.
    let sorted: BTreeMap<String, Value> = map.into_iter().collect();
    Ok(serde_json::to_string(&sorted)?)
}

/// HMAC-SHA512 of the canonical body, lowercase hex.
///
/// Useful for tests and for replaying a request against a local endpoint.
pub fn sign(raw_body: &[u8], ipn_secret: &str) -> Result<String> {
    let canonical = canonical_body(raw_body)?;
    let mut mac = HmacSha512::new_from_slice(ipn_secret.as_bytes())
        .map_err(|_| Error::Invalid("IPN secret is not usable as a key".to_string()))?;
    mac.update(canonical.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Check an `x-nowpayments-sig` header against the body you received.
///
/// `Ok(())` means the signature matches. Anything else means: do not fulfil.
pub fn verify(raw_body: &[u8], signature_hex: &str, ipn_secret: &str) -> Result<()> {
    let canonical = canonical_body(raw_body)?;

    let provided = hex::decode(signature_hex.trim()).map_err(|_| Error::InvalidSignature)?;
    let mut mac = HmacSha512::new_from_slice(ipn_secret.as_bytes())
        .map_err(|_| Error::Invalid("IPN secret is not usable as a key".to_string()))?;
    mac.update(canonical.as_bytes());

    // verify_slice is constant-time, so a timing attack learns nothing.
    mac.verify_slice(&provided)
        .map_err(|_| Error::InvalidSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A payload shaped like the docs' example, with a signature computed by Node:
    // JSON.stringify(body, Object.keys(body).sort()) then HMAC-SHA512.
    // Keeping a real vector here proves our canonical JSON matches the JS one, floats
    // and all.
    const BODY: &str = r#"{"payment_id":5077125051,"payment_status":"finished","pay_address":"0xd1cDE08A07cD25adEbEd35c3867a59228C09B606","price_amount":170,"price_currency":"usd","pay_amount":155.38559757,"actually_paid":155.38559757,"pay_currency":"mana","order_id":"2","order_description":"Apple Macbook Pro 2019 x 1","purchase_id":"6084744717","created_at":"2021-04-12T14:22:54.942Z","updated_at":"2021-04-12T14:23:06.244Z","outcome_amount":1131.7812095,"outcome_currency":"trx"}"#;
    const SECRET: &str = "test-ipn-secret";
    const SIG: &str = "40236af6da0e16ba14a15ccabd85f8af6f705c02c7be1f4db83f5acce6d70dc127b9d26f23e3775d38ca07b31ce8e920c8dce235233c76a3086ea36168ae7da2";

    #[test]
    fn matches_a_signature_produced_by_the_reference_recipe() {
        verify(BODY.as_bytes(), SIG, SECRET).expect("signature should match");
    }

    #[test]
    fn rejects_a_tampered_body() {
        let tampered = BODY.replace("\"price_amount\":170", "\"price_amount\":1700");
        assert!(matches!(
            verify(tampered.as_bytes(), SIG, SECRET),
            Err(Error::InvalidSignature)
        ));
    }

    #[test]
    fn rejects_a_tampered_signature() {
        let wrong = SIG.replacen('4', "9", 1);
        assert!(matches!(
            verify(BODY.as_bytes(), &wrong, SECRET),
            Err(Error::InvalidSignature)
        ));
    }

    #[test]
    fn canonical_body_sorts_keys() {
        let canonical = canonical_body(br#"{"b":1,"a":2}"#).expect("valid json");
        assert_eq!(canonical, r#"{"a":2,"b":1}"#);
    }

    #[test]
    fn non_objects_are_not_signable() {
        assert!(matches!(
            canonical_body(b"[1,2]"),
            Err(Error::InvalidIpnBody)
        ));
        assert!(matches!(
            canonical_body(b"not json"),
            Err(Error::InvalidIpnBody)
        ));
    }
}
