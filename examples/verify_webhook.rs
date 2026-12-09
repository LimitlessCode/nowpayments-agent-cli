//! Verify an IPN webhook body against its `x-nowpayments-sig` header.
//!
//! ```sh
//! NOWPAYMENTS_IPN_SECRET=... cargo run --example verify_webhook -- body.json <signature>
//! ```
//!
//! In a real handler, read the body as bytes before any framework parses it.

use nowpayments_agent_cli::ipn;

#[tokio::main]
async fn main() -> Result<(), nowpayments_agent_cli::Error> {
    let secret = std::env::var("NOWPAYMENTS_IPN_SECRET").map_err(|_| {
        nowpayments_agent_cli::Error::Invalid("set NOWPAYMENTS_IPN_SECRET first".to_string())
    })?;

    let mut args = std::env::args().skip(1);
    let body_path = args.next().ok_or_else(|| {
        nowpayments_agent_cli::Error::Invalid("usage: verify_webhook <body-file> <sig>".to_string())
    })?;
    let signature = args.next().ok_or_else(|| {
        nowpayments_agent_cli::Error::Invalid("missing signature argument".to_string())
    })?;

    // Raw bytes, not a re-serialised struct: signature checks depend on exact text.
    let raw = std::fs::read(&body_path).map_err(|err| {
        nowpayments_agent_cli::Error::Invalid(format!("could not read {body_path}: {err}"))
    })?;

    ipn::verify(&raw, &signature, &secret)?;
    println!("signature ok");
    Ok(())
}
