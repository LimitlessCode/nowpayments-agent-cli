#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! # nowpayments-agent-cli
//!
//! The crate is `nowpayments-agent-cli`; import it as `nowpayments_agent_cli`. The `nowpay`
//! binary (feature `cli`, on by default) is the same client on a command line.
//!
//! A small async client for the [NOWPayments](https://nowpayments.io) API, shaped for
//! agent-driven payments: list currencies, price a payment, create it, then poll until
//! it settles.
//!
//! No API key yet? [Create a NOWPayments account](https://account.nowpayments.io/create-account?link_id=2454732239).
//! That is this crate author's affiliate link: it costs you nothing extra.
//!
//! ```no_run
//! use nowpayments_agent_cli::{Client, CreatePayment, MinAmountRequest, WaitOptions};
//!
//! # async fn run() -> Result<(), nowpayments_agent_cli::Error> {
//! let client = Client::new(std::env::var("NOWPAYMENTS_API_KEY").unwrap())?;
//!
//! // 1. What can the payer send, and how little is allowed?
//! let currencies = client.currencies().await?;
//! assert!(currencies.contains("btc"));
//! let min = client.min_amount(&MinAmountRequest::new("btc", "usd")).await?;
//! assert!(min.min_amount > 0.0);
//!
//! // 2. Ask for 50 USD worth of BTC. order_id is our own idempotency handle.
//! let payment = client
//!     .create_payment(&CreatePayment::new(50.0, "usd", "btc").order_id("order-42"))
//!     .await?;
//!
//! // 3. Poll until finished/failed/expired, or the timeout fires.
//! let settled = client
//!     .wait_for_payment(&payment.payment_id, WaitOptions::default())
//!     .await?;
//! # let _ = settled;
//! # Ok(())
//! # }
//! ```
//!
//! Money still moves on the blockchain, so the client stays honest about that: statuses
//! are a real enum, unknown ones are preserved, and [`Payment::next_action`] tells an
//! agent what to do next without guessing.

pub mod address;
pub mod agent;
pub mod client;
pub mod error;
pub mod ipn;
pub mod ledger;
pub mod money;
pub mod policy;
pub mod types;
#[cfg(feature = "x402")]
pub mod x402;

pub use client::{Client, ClientBuilder, WaitOptions, PRODUCTION_BASE_URL, SANDBOX_BASE_URL};
pub use error::{Error, Result};
pub use types::*;

/// Signup page for a NOWPayments account.
///
/// An affiliate link for the crate author, at no extra cost to the user. Kept here so
/// binaries can point people at the right page without copying the URL around.
pub const SIGNUP_URL: &str = "https://account.nowpayments.io/create-account?link_id=2454732239";
