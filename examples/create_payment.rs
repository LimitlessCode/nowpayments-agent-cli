//! Create a payment, show the payer what they need, then wait for settlement.
//!
//! ```sh
//! NOWPAYMENTS_API_KEY=... cargo run --example create_payment
//! ```
//!
//! This spends real money in production mode. Use a sandbox key and `Client::sandbox`.

use nowpayments_agent_cli::{Client, CreatePayment, WaitOptions};

#[tokio::main]
async fn main() -> Result<(), nowpayments_agent_cli::Error> {
    let key = std::env::var("NOWPAYMENTS_API_KEY").map_err(|_| {
        nowpayments_agent_cli::Error::Invalid("set NOWPAYMENTS_API_KEY first".to_string())
    })?;

    // Swap this for `Client::sandbox(key)?` while testing.
    let client = Client::new(key)?;

    // A unique order_id is what lets you recover if this call times out.
    let order_id = format!("demo-{}", std::process::id());
    let request = CreatePayment::new(25.0, "usd", "btc").order_id(&order_id);

    let payment = client.create_payment(&request).await?;
    println!("{}", payment.summary());

    // The brief is the token-cheap view: address, amount, deadline, next action.
    println!("{}", serde_json::to_string_pretty(&payment.brief())?);

    // Poll until finished / failed / expired, at most for the default 30 minutes.
    let settled = client
        .wait_for_payment(&payment.payment_id, WaitOptions::default())
        .await?;

    println!("{}", settled.summary());
    if settled.is_paid_in_full() {
        println!("deliver order {order_id}");
    } else {
        println!("do not deliver order {order_id}");
    }

    Ok(())
}
