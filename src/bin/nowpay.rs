//! `nowpay` — a thin command line around the library, made for shell-calling agents.
//!
//! JSON goes to stdout, errors go to stderr as JSON with an actionable hint, so a tool
//! loop can parse either side without screen-scraping.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use nowpayments_agent_cli::address::PayoutAddress;
use nowpayments_agent_cli::agent;
#[cfg(feature = "x402")]
use nowpayments_agent_cli::ledger::Ledger;
use nowpayments_agent_cli::money::MicroUsd;
use nowpayments_agent_cli::policy::{Rail, SpendPolicy};
#[cfg(feature = "x402")]
use nowpayments_agent_cli::x402::{KnownAsset, Payer, PaymentRequired};
use nowpayments_agent_cli::{
    Client, ClientBuilder, CreatePayment, Error, EstimateRequest, MinAmountRequest,
    ValidateAddressRequest, WaitOptions,
};
use serde_json::{json, Value};

#[derive(Debug, Parser)]
#[command(
    name = "nowpay",
    version,
    about = "NOWPayments API client for agent-driven payments",
    after_help = "API key: --api-key or NOWPAYMENTS_API_KEY. Use --sandbox for test mode.\nNo account yet? https://account.nowpayments.io/create-account?link_id=2454732239"
)]
struct Cli {
    /// NOWPayments API key.
    #[arg(
        long,
        env = "NOWPAYMENTS_API_KEY",
        global = true,
        hide_env_values = true
    )]
    api_key: Option<String>,

    /// Base URL override (production by default).
    #[arg(long, env = "NOWPAYMENTS_API_BASE", global = true)]
    base_url: Option<String>,

    /// Talk to the sandbox instead of production.
    #[arg(long, global = true)]
    sandbox: bool,

    /// Indent the JSON output.
    #[arg(long, global = true)]
    pretty: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check that the API is reachable.
    Status,

    /// List tickers you can be paid in.
    Currencies {
        /// Include fixed-rate currencies with their min/max limits.
        #[arg(long)]
        fixed_rate: bool,
    },

    /// List currencies with names, networks and precision.
    FullCurrencies,

    /// List the coins enabled in your dashboard.
    MerchantCoins,

    /// Minimum payment amount for a pair.
    Min {
        /// Currency the payer sends, e.g. btc.
        #[arg(long)]
        from: String,
        /// Currency you receive, e.g. usd or btc.
        #[arg(long)]
        to: String,
        /// Also show the minimum in this fiat currency.
        #[arg(long)]
        fiat: Option<String>,
        /// Quote the fixed-rate minimum.
        #[arg(long)]
        fixed_rate: bool,
        /// Assume the payer covers the fee.
        #[arg(long)]
        fee_paid_by_user: bool,
    },

    /// Convert an amount at the current rate.
    Estimate {
        /// Amount in --from currency.
        #[arg(long)]
        amount: f64,
        /// Currency to convert from.
        #[arg(long)]
        from: String,
        /// Currency to convert to.
        #[arg(long)]
        to: String,
    },

    /// Create a payment and print its deposit details.
    Create {
        /// Amount to charge in --price-currency.
        #[arg(long)]
        price: f64,
        /// Fiat currency of --price.
        #[arg(long, default_value = "usd")]
        price_currency: String,
        /// Crypto the payer sends.
        #[arg(long)]
        pay: String,
        /// Your unique order ID.
        #[arg(long)]
        order_id: Option<String>,
        /// Description shown to the payer.
        #[arg(long)]
        description: Option<String>,
        /// Webhook URL for status updates.
        #[arg(long)]
        ipn_url: Option<String>,
        /// Lock the rate for ten minutes.
        #[arg(long)]
        fixed_rate: bool,
        /// Charge the exchange fee to the payer.
        #[arg(long)]
        fee_paid_by_user: bool,
    },

    /// Fetch a payment by ID.
    Get {
        /// The payment_id returned by create.
        payment_id: String,
    },

    /// Poll until the payment settles, or the timeout fires.
    Wait {
        /// The payment_id to watch.
        payment_id: String,
        /// Seconds between polls.
        #[arg(long, default_value_t = 15)]
        interval: u64,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 1800)]
        timeout: u64,
    },

    /// Fetch a payment and print the compact agent view.
    Brief {
        /// The payment_id to fetch.
        payment_id: String,
    },

    /// Verify an IPN signature. Body comes from stdin unless --body is given.
    IpnVerify {
        /// IPN secret key from the dashboard.
        #[arg(long, env = "NOWPAYMENTS_IPN_SECRET", hide_env_values = true)]
        secret: String,
        /// Value of the x-nowpayments-sig header.
        #[arg(long)]
        sig: String,
        /// File containing the raw request body.
        #[arg(long)]
        body: Option<PathBuf>,
    },

    /// Check an address before paying it.
    Address {
        #[command(subcommand)]
        action: AddressAction,
    },

    /// Dry-run the spend policy without paying anything.
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },

    /// x402: read a challenge, sign a payment, never touch a chain directly.
    ///
    /// Needs the `x402` build feature: `cargo install --features x402`.
    X402 {
        #[command(subcommand)]
        action: X402Action,
    },

    /// Print tool definitions for an LLM function-calling loop.
    Tools,

    /// Print the operating rules for an agent.
    Guide,
}

/// Address subcommands.
#[derive(Debug, Subcommand)]
enum AddressAction {
    /// Ask the API whether an address can receive a currency.
    Validate {
        /// The address, exactly as it would be paid.
        address: String,
        /// Currency ticker it would receive, e.g. usdcbase.
        #[arg(long)]
        currency: String,
        /// Memo/tag for chains that need one.
        #[arg(long)]
        extra_id: Option<String>,
    },
}

/// Policy subcommands.
#[derive(Debug, Subcommand)]
enum PolicyAction {
    /// Decide a spend against a policy file. Sends nothing.
    Check {
        /// Path to the policy JSON.
        #[arg(long)]
        policy: PathBuf,
        /// Payee address.
        #[arg(long)]
        to: String,
        /// Amount in USD, six decimals at most.
        #[arg(long)]
        amount: String,
        /// Which rail the spend would use.
        #[arg(long, default_value = "address")]
        rail: String,
        /// Already spent today, all payees, in USD.
        #[arg(long)]
        spent_today: Option<String>,
        /// Already spent today to this payee, in USD.
        #[arg(long)]
        spent_to_payee_today: Option<String>,
    },
}

/// Where the challenge comes from.
#[derive(Debug, clap::Args, Clone)]
struct ChallengeSource {
    /// The base64 PAYMENT-REQUIRED header value.
    #[arg(long, group = "source")]
    header: Option<String>,
    /// A file holding the header value or the JSON challenge.
    #[arg(long, group = "source")]
    file: Option<PathBuf>,
    /// Fetch the URL and read its 402 challenge.
    #[arg(long, group = "source")]
    url: Option<String>,
}

/// x402 subcommands.
#[derive(Debug, Subcommand)]
enum X402Action {
    /// Decode a challenge and say what it would cost.
    Inspect {
        #[command(flatten)]
        source: ChallengeSource,
    },

    /// Sign a payment for a challenge. Dry run unless --confirm is given.
    Pay {
        #[command(flatten)]
        source: ChallengeSource,
        /// Spend policy file.
        #[arg(long)]
        policy: PathBuf,
        /// Append-only ledger file. Created if missing.
        #[arg(long)]
        ledger: PathBuf,
        /// Environment variable holding the payer's hex private key.
        #[arg(long, default_value = "X402_PRIVATE_KEY")]
        key_env: String,
        /// Actually sign. Without this, nothing is signed and nothing is spent.
        #[arg(long)]
        confirm: bool,
    },
}

impl Command {
    /// Everything except status, tools, guide and signature checks needs a key.
    fn needs_auth(&self) -> bool {
        !matches!(
            self,
            Command::Status
                | Command::Tools
                | Command::Guide
                | Command::IpnVerify { .. }
                | Command::Policy { .. }
                | Command::X402 { .. }
        )
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let pretty = cli.pretty;

    match run(cli).await {
        Ok(value) => println!("{}", render(&value, pretty)),
        Err(error) => {
            emit_error(&error);
            std::process::exit(exit_code(&error));
        }
    }
}

async fn run(cli: Cli) -> Result<Value, Error> {
    if cli.command.needs_auth() && cli.api_key.is_none() {
        return Err(Error::Invalid(format!(
            "missing API key: pass --api-key or set NOWPAYMENTS_API_KEY. No account yet? {}",
            nowpayments_agent_cli::SIGNUP_URL
        )));
    }

    let client = build_client(&cli)?;

    let value = match cli.command {
        Command::Status => serde_json::to_value(client.api_status().await?)?,

        Command::Currencies { fixed_rate } => {
            if fixed_rate {
                // The fixed-rate response carries per-pair limits, so keep it whole.
                serde_json::to_value(client.currencies_with_fixed_rate(Some(true)).await?)?
            } else {
                json!(client.currencies().await?.tickers())
            }
        }

        Command::FullCurrencies => serde_json::to_value(client.full_currencies().await?)?,

        Command::MerchantCoins => serde_json::to_value(client.merchant_coins(None).await?)?,

        Command::Min {
            from,
            to,
            fiat,
            fixed_rate,
            fee_paid_by_user,
        } => {
            let mut request = MinAmountRequest::new(from, to);
            if let Some(fiat) = fiat {
                request = request.fiat_equivalent(fiat);
            }
            if fixed_rate {
                request = request.fixed_rate(true);
            }
            if fee_paid_by_user {
                request = request.fee_paid_by_user(true);
            }
            serde_json::to_value(client.min_amount(&request).await?)?
        }

        Command::Estimate { amount, from, to } => {
            let request = EstimateRequest::new(amount, from, to);
            serde_json::to_value(client.estimate(&request).await?)?
        }

        Command::Create {
            price,
            price_currency,
            pay,
            order_id,
            description,
            ipn_url,
            fixed_rate,
            fee_paid_by_user,
        } => {
            let mut request = CreatePayment::new(price, price_currency, pay);
            if let Some(order_id) = order_id {
                request = request.order_id(order_id);
            }
            if let Some(description) = description {
                request = request.order_description(description);
            }
            if let Some(url) = ipn_url {
                request = request.ipn_callback_url(url);
            }
            if fixed_rate {
                request = request.fixed_rate(true);
            }
            if fee_paid_by_user {
                request = request.fee_paid_by_user(true);
            }
            serde_json::to_value(client.create_payment(&request).await?)?
        }

        Command::Get { payment_id } => serde_json::to_value(client.payment(payment_id).await?)?,

        Command::Wait {
            payment_id,
            interval,
            timeout,
        } => {
            let options = WaitOptions::new(
                Duration::from_secs(interval.max(1)),
                Duration::from_secs(timeout.max(1)),
            );
            serde_json::to_value(client.wait_for_payment(payment_id, options).await?)?
        }

        Command::Brief { payment_id } => {
            json!(client.payment(payment_id).await?.brief())
        }

        Command::Address {
            action:
                AddressAction::Validate {
                    address,
                    currency,
                    extra_id,
                },
        } => {
            // Parse locally first: a truncated or whitespace-carrying address is a typo, not a
            // question for the API.
            let parsed = PayoutAddress::parse(&address)?;
            // Send the normalised form: the API rejects a `ethereum:0x...` prefix that our own
            // parser is happy to strip.
            let mut request = ValidateAddressRequest::new(parsed.normalized(), currency);
            if let Some(extra_id) = extra_id {
                request = request.extra_id(extra_id);
            }
            let validated = client.validate_payout_address(&request).await?;
            json!({
                "address": parsed.as_str(),
                "kind": parsed.kind().as_str(),
                "normalized": parsed.normalized(),
                "currency": validated.currency,
                "valid": validated.is_valid(),
                "message": validated.message,
            })
        }

        Command::Policy {
            action:
                PolicyAction::Check {
                    policy,
                    to,
                    amount,
                    rail,
                    spent_today,
                    spent_to_payee_today,
                },
        } => {
            let policy = SpendPolicy::load(&policy)?;
            let payee = PayoutAddress::parse(&to)?;
            let amount = MicroUsd::parse(&amount)?;
            let rail = match rail.as_str() {
                "x402" => Rail::X402,
                "address" => Rail::Address,
                other => {
                    return Err(Error::Invalid(format!(
                        "unknown rail {other:?}: expected \"address\" or \"x402\""
                    )))
                }
            };
            let spent = match spent_today {
                Some(text) => MicroUsd::parse(&text)?,
                None => MicroUsd::ZERO,
            };
            let spent_to_payee = match spent_to_payee_today {
                Some(text) => MicroUsd::parse(&text)?,
                None => MicroUsd::ZERO,
            };
            let verdict =
                policy.check_with_payee_total(rail, &payee, amount, spent, spent_to_payee);
            json!({
                "verdict": verdict.as_str(),
                "allow": verdict.is_allow(),
                "rail": rail.as_str(),
                "network": policy.network,
                "asset": policy.asset,
                "payee": payee.as_str(),
                "payee_allowlisted": policy.is_allowed_payee(&payee),
                "amount_usd": amount.to_string(),
                "spent_today_usd": spent.to_string(),
                "spent_to_payee_today_usd": spent_to_payee.to_string(),
                "per_payment_cap_usd": policy.per_payment_cap.to_string(),
                "daily_cap_usd": policy.daily_cap.to_string(),
                "new_address_cap_usd": policy.new_address_cap.to_string(),
            })
        }

        #[cfg(feature = "x402")]
        Command::X402 { action } => x402_command(action).await?,

        #[cfg(not(feature = "x402"))]
        Command::X402 { .. } => {
            return Err(Error::Invalid(
                "this build has no x402 support: rebuild with --features x402".to_string(),
            ))
        }

        Command::IpnVerify { secret, sig, body } => {
            let raw = match body {
                Some(path) => std::fs::read(&path)
                    .map_err(|err| Error::Invalid(format!("could not read {path:?}: {err}")))?,
                None => {
                    let mut buffer = Vec::new();
                    std::io::stdin()
                        .read_to_end(&mut buffer)
                        .map_err(|err| Error::Invalid(format!("could not read stdin: {err}")))?;
                    buffer
                }
            };
            nowpayments_agent_cli::ipn::verify(&raw, &sig, &secret)?;
            json!({"verified": true})
        }

        Command::Tools => agent::tool_definitions(),

        Command::Guide => json!(agent::AGENT_GUIDE),
    };

    Ok(value)
}

/// Read a challenge from the header, a file, or a live 402 response.
#[cfg(feature = "x402")]
async fn load_challenge(source: &ChallengeSource) -> Result<PaymentRequired, Error> {
    if let Some(header) = &source.header {
        return PaymentRequired::from_header(header);
    }
    if let Some(path) = &source.file {
        let text = std::fs::read_to_string(path)
            .map_err(|error| Error::Invalid(format!("could not read {path:?}: {error}")))?;
        let trimmed = text.trim();
        // A file may hold either the header value or the decoded JSON challenge.
        return if trimmed.starts_with('{') {
            PaymentRequired::from_json(trimmed)
        } else {
            PaymentRequired::from_header(trimmed)
        };
    }
    if let Some(url) = &source.url {
        let response = reqwest::Client::new()
            .get(url)
            .send()
            .await
            .map_err(|error| Error::Invalid(format!("could not reach {url}: {error}")))?;
        let status = response.status();
        if status.as_u16() != 402 {
            return Err(Error::Invalid(format!(
                "{url} answered {status}, not 402: there is no x402 challenge to pay"
            )));
        }
        let header = response
            .headers()
            .get(PAYMENT_REQUIRED_HEADER.to_ascii_lowercase())
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "{url} answered 402 without a {PAYMENT_REQUIRED_HEADER} header"
                ))
            })?
            .to_string();
        return PaymentRequired::from_header(&header);
    }
    Err(Error::Invalid(
        "give one of --header, --file or --url".to_string(),
    ))
}

#[cfg(feature = "x402")]
const PAYMENT_REQUIRED_HEADER: &str = "PAYMENT-REQUIRED";

#[cfg(feature = "x402")]
async fn x402_command(action: X402Action) -> Result<Value, Error> {
    match action {
        X402Action::Inspect { source } => {
            let required = load_challenge(&source).await?;
            let offers: Vec<Value> = required
                .accepts
                .iter()
                .map(|requirements| {
                    let amount = KnownAsset::usdc_base()
                        .amount_to_usd(&requirements.amount)
                        .map(|usd| usd.to_string())
                        .unwrap_or_else(|_| "not a 6-decimal USDC amount".to_string());
                    let payable = KnownAsset::usdc_base()
                        .accepts(requirements)
                        .map(|_| true)
                        .unwrap_or(false);
                    json!({
                        "scheme": requirements.scheme,
                        "network": requirements.network,
                        "amount_base_units": requirements.amount,
                        "amount_usd": amount,
                        "asset": requirements.asset,
                        "pay_to": requirements.pay_to,
                        "max_timeout_seconds": requirements.max_timeout_seconds,
                        "transfer_method": requirements.extra.method(),
                        "domain_name": requirements.extra.name,
                        "domain_version": requirements.extra.version,
                        "payable_by_this_client": payable,
                    })
                })
                .collect();

            Ok(json!({
                "x402_version": required.x402_version,
                "error": required.error,
                "resource": required.resource,
                "offers": offers,
                "note": "PAYMENT-SIGNATURE is a spend once signed: the seller's facilitator can put it on chain until validBefore.",
            }))
        }

        X402Action::Pay {
            source,
            policy,
            ledger,
            key_env,
            confirm,
        } => {
            let required = load_challenge(&source).await?;
            let policy = SpendPolicy::load(&policy)?;
            let ledger = Ledger::open(&ledger)?;

            if !confirm {
                // Dry run: same checks, same numbers, no key read and no signature.
                let key_placeholder = nowpayments_agent_cli::x402::signer_from_hex(
                    "0000000000000000000000000000000000000000000000000000000000000001",
                )?;
                let payer = Payer::new(&key_placeholder, &policy, KnownAsset::usdc_base());
                let (requirements, amount, verdict) = payer.check(&required, &ledger)?;
                return Ok(json!({
                    "dry_run": true,
                    "resource": required.resource.url,
                    "pay_to": requirements.pay_to,
                    "amount_usd": amount.to_string(),
                    "network": requirements.network,
                    "valid_seconds": requirements.max_timeout_seconds,
                    "verdict": verdict.as_str(),
                    "would_sign": verdict.is_allow(),
                    "next": if verdict.is_allow() {
                        "pass --confirm to sign"
                    } else {
                        "a human must approve this spend"
                    },
                }));
            }

            let signer = nowpayments_agent_cli::x402::signer_from_env(&key_env)?;
            let mut ledger = ledger;
            let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());
            if !nowpayments_agent_cli::x402::VERIFIED {
                eprintln!(
                    "warning: this x402 client has never settled a real payment, and a payload it \
                     signs may be rejected by the seller's facilitator. Check the response before \
                     assuming the payment happened; see docs/x402.md."
                );
            }
            let prepared = payer.authorize(&required, &mut ledger)?;

            Ok(json!({
                "signed": true,
                "verified": nowpayments_agent_cli::x402::VERIFIED,
                "header_name": "PAYMENT-SIGNATURE",
                "header_value": prepared.header,
                "payer": prepared.authorization.from.to_string(),
                "pay_to": prepared.authorization.to.to_string(),
                "amount_usd": prepared.amount.to_string(),
                "nonce": format!("{}", prepared.authorization.nonce),
                "valid_before": prepared.authorization.valid_before.to_string(),
                "signature": prepared.signature,
                "ledger": ledger.path().display().to_string(),
                "next": "repeat the same request with this header added; the seller's facilitator broadcasts it and pays the gas.",
            }))
        }
    }
}

fn build_client(cli: &Cli) -> Result<Client, Error> {
    let mut builder = ClientBuilder::new();
    if let Some(key) = &cli.api_key {
        builder = builder.api_key(key.clone());
    }
    if cli.sandbox {
        builder = builder.sandbox(true);
    }
    if let Some(url) = &cli.base_url {
        builder = builder.base_url(url.clone());
    }
    builder.build()
}

fn render(value: &Value, pretty: bool) -> String {
    if pretty {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    } else {
        value.to_string()
    }
}

/// One JSON line on stderr. Agents can read the hint; humans can read the message.
fn emit_error(error: &Error) {
    let payload = json!({
        "error": {
            "kind": error.kind(),
            "message": error.to_string(),
            "status": error.status_code(),
            "retryable": error.is_retryable(),
            "hint": error.agent_hint(),
        }
    });
    eprintln!("{payload}");
}

fn exit_code(error: &Error) -> i32 {
    match error {
        // Bad invocation: same again will not help.
        Error::Invalid(_) => 2,
        // Standard timeout code, so shell retries can tell it apart from a hard failure.
        Error::WaitTimeout { .. } => 124,
        _ => 1,
    }
}
