//! `nowpay` — a thin command line around the library, made for shell-calling agents.
//!
//! JSON goes to stdout, errors go to stderr as JSON with an actionable hint, so a tool
//! loop can parse either side without screen-scraping.

use std::io::Read;
use std::path::PathBuf;
#[cfg(feature = "x402")]
use std::str::FromStr;
use std::time::Duration;

use clap::{Parser, Subcommand};
use nowpayments_agent_cli::address::PayoutAddress;
use nowpayments_agent_cli::agent;
#[cfg(feature = "x402")]
use nowpayments_agent_cli::ledger::Ledger;
use nowpayments_agent_cli::money::MicroUsd;
#[cfg(feature = "x402")]
use nowpayments_agent_cli::policy::Verdict;
use nowpayments_agent_cli::policy::{Rail, SpendPolicy};
#[cfg(feature = "x402")]
use nowpayments_agent_cli::x402::{
    decode_base64_json, is_transaction_hash, Payer, PaymentRequired, TransferMethod,
    PAYMENT_RESPONSE_HEADER,
};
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

    /// Present the hash of a transfer you broadcast, and collect the resource.
    ///
    /// The second half of `extra.assetTransferMethod: "onchain-transfer"`, which is how
    /// x402.website sells: it runs no facilitator, so the buyer broadcasts and shows the hash.
    Submit {
        /// The paid resource URL.
        #[arg(long)]
        url: String,
        /// The transaction hash that carried the payment (0x + 64 hex).
        #[arg(long)]
        tx_hash: String,
        /// Spend policy file. The same caps apply to a hash you already broadcast.
        #[arg(long)]
        policy: PathBuf,
        /// Append-only ledger file. Created if missing.
        #[arg(long)]
        ledger: PathBuf,
        /// Payer address to report. Optional: the chain already knows who paid.
        #[arg(long)]
        from: Option<String>,
        /// Print the response body (truncated) as well as the status and receipt.
        #[arg(long)]
        body: bool,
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
/// A policy wide enough to explain every offer, used by `inspect`.
///
/// `inspect` answers "what would this cost and can this client pay it", which is a question about the
/// client's capabilities, not about a spend. Caps are deliberately huge and the payee list empty so
/// that a policy refusal cannot be mistaken for an unsupported offer; `pay` still uses the real file.
#[cfg(feature = "x402")]
fn inspect_policy(required: &PaymentRequired) -> SpendPolicy {
    let mut networks: Vec<String> = Vec::new();
    for offer in &required.accepts {
        if !networks.iter().any(|known| known == &offer.network) {
            networks.push(offer.network.clone());
        }
    }
    let network = networks
        .first()
        .cloned()
        .unwrap_or_else(|| "eip155:8453".to_string());
    let document = json!({
        "network": network,
        "networks": networks,
        "asset": "usdcbase",
        "per_payment_cap": "1000000",
        "per_address_daily_cap": "1000000",
        "daily_cap": "1000000",
        "new_address_cap": "1000000",
        "allowed_payees": [],
        "deny_unlisted": false,
    });
    SpendPolicy::from_json(&document.to_string())
        .expect("the inspect policy is valid by construction")
}

#[cfg(feature = "x402")]
async fn load_challenge(source: &ChallengeSource) -> Result<PaymentRequired, Error> {
    if let Some(header) = &source.header {
        return PaymentRequired::from_header(header);
    }
    if let Some(path) = &source.file {
        let text = std::fs::read_to_string(path)
            .map_err(|error| Error::Invalid(format!("could not read {path:?}: {error}")))?;
        let trimmed = text.trim();
        // A file may hold the header value, a bare challenge, or a captured 402 body
        // (`{"error":…,"paymentRequired":{…}}`). All three are what a developer actually saves
        // from curl, so all three are read.
        return if trimmed.starts_with('{') {
            PaymentRequired::from_challenge(None, Some(trimmed))
        } else {
            PaymentRequired::from_header(trimmed)
        };
    }
    if let Some(url) = &source.url {
        let response = fetch_402(url).await?;
        return Ok(response.challenge);
    }
    Err(Error::Invalid(
        "give one of --header, --file or --url".to_string(),
    ))
}

#[cfg(feature = "x402")]
const PAYMENT_REQUIRED_HEADER: &str = "PAYMENT-REQUIRED";

/// A 402, kept whole: the challenge, and the parts of the response a caller may want to show.
#[cfg(feature = "x402")]
struct Challenge402 {
    challenge: PaymentRequired,
}

/// Fetch a URL and read its 402 the way a live server presents it.
///
/// Either source is enough — the `PAYMENT-REQUIRED` header (spec-canonical, what x402.website sends)
/// or a JSON body carrying `paymentRequired` (what the agentpay gateway sends next to `error` and
/// `message`). Being strict about the header alone locked this client out of its own gateway.
#[cfg(feature = "x402")]
async fn fetch_402(url: &str) -> Result<Challenge402, Error> {
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .map_err(|error| Error::Invalid(format!("could not reach {url}: {error}")))?;
    let status = response.status().as_u16();
    if status != 402 {
        return Err(Error::Invalid(format!(
            "{url} answered {status}, not 402: there is no x402 challenge to pay"
        )));
    }
    let header = response
        .headers()
        .get(PAYMENT_REQUIRED_HEADER.to_ascii_lowercase())
        // The v1-era spelling some gateways still send; same value, different case.
        .or_else(|| response.headers().get("payments-required"))
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response.text().await.ok();
    let challenge = PaymentRequired::from_challenge(header.as_deref(), body.as_deref())?;
    Ok(Challenge402 { challenge })
}

#[cfg(feature = "x402")]
async fn x402_command(action: X402Action) -> Result<Value, Error> {
    match action {
        X402Action::Inspect { source } => {
            let required = load_challenge(&source).await?;
            // A throwaway key: `inspect` never signs, but `Payer` needs an address to speak for.
            let viewer = nowpayments_agent_cli::x402::signer_from_hex(
                "0000000000000000000000000000000000000000000000000000000000000001",
            )?;
            let permissive = inspect_policy(&required);
            let policy_less = Payer::for_policy(&viewer, &permissive);
            let offers: Vec<Value> = policy_less
                .survey(&required)
                .into_iter()
                .map(|surveyed| {
                    let requirements = surveyed.requirements.clone();
                    let reason = surveyed.refusal.clone();
                    let asset = nowpayments_agent_cli::x402::KnownAsset::find(
                        &requirements.network,
                        &requirements.asset,
                    );
                    json!({
                        "scheme": requirements.scheme,
                        "network": requirements.network,
                        "amount_base_units": requirements.amount,
                        "amount_usd": asset
                            .and_then(|asset| asset.amount_to_usd(&requirements.amount).ok())
                            .map(|usd| usd.to_string()),
                        "asset": requirements.asset,
                        "asset_ticker": asset.map(|asset| asset.ticker),
                        "pay_to": requirements.pay_to,
                        "max_timeout_seconds": requirements.max_timeout_seconds,
                        "transfer_method": requirements.extra.method(),
                        "gasless": !requirements.extra.transfer_method().payee_needs_eth(),
                        "domain_name": requirements.extra.name,
                        "domain_version": requirements.extra.version,
                        "proof": requirements.extra.proof,
                        "payable_by_this_client": reason.is_none(),
                        "chosen": surveyed.chosen,
                        "refusal": reason,
                    })
                })
                .collect();
            let chosen = policy_less.select_offer(&required);
            Ok(json!({
                "x402_version": required.x402_version,
                "error": required.error,
                "resource": required.resource,
                "offers": offers,
                "chosen": chosen.as_ref().map(|offer| json!({
                    "network": offer.requirements.network,
                    "asset": offer.asset.ticker,
                    "transfer_method": offer.method.as_str(),
                    "amount_usd": offer.asset.amount_to_usd(&offer.requirements.amount).map(|usd| usd.to_string()).ok(),
                })),
                "note": "Pick the offer with payable_by_this_client: true. eip3009 is gasless (nowpay x402 pay); onchain-transfer needs your own broadcast (nowpay x402 pay, then submit).",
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
            let mut ledger = Ledger::open(&ledger)?;

            if !confirm {
                // Dry run: same checks, same numbers, no key read and no signature.
                let placeholder = nowpayments_agent_cli::x402::signer_from_hex(
                    "0000000000000000000000000000000000000000000000000000000000000001",
                )?;
                let payer = Payer::for_policy(&placeholder, &policy);
                let (offer, amount, verdict) = payer.plan(&required, &ledger)?;
                let gasless = offer.method == TransferMethod::Eip3009;
                let mut value = json!({
                    "dry_run": true,
                    "resource": required.resource.url,
                    "pay_to": offer.requirements.pay_to,
                    "amount_usd": amount.to_string(),
                    "network": offer.requirements.network,
                    "asset": offer.asset.ticker,
                    "transfer_method": offer.method.as_str(),
                    "valid_seconds": offer.requirements.max_timeout_seconds,
                    "verdict": verdict.as_str(),
                    "would_sign": gasless && verdict.is_allow(),
                    "would_prepare_transfer": !gasless && verdict.is_allow(),
                    "next": if !verdict.is_allow() {
                        "a human must approve this spend"
                    } else if gasless {
                        "pass --confirm to sign"
                    } else {
                        "pass --confirm to get the transaction to broadcast, then run x402 submit"
                    },
                });
                if !gasless {
                    let (request, _, _) = payer.transfer_request(&required, &ledger)?;
                    value["transaction"] = request.to_json();
                }
                return Ok(value);
            }

            let signer = nowpayments_agent_cli::x402::signer_from_env(&key_env)?;
            let payer = Payer::for_policy(&signer, &policy);
            let (offer, amount, verdict) = payer.plan(&required, &ledger)?;
            if !verdict.is_allow() {
                return Err(match verdict {
                    Verdict::NeedsApproval { reason } => Error::NeedsApproval(reason),
                    Verdict::Deny { reason } => Error::Refused(reason),
                    Verdict::Allow => Error::Invalid("verdict changed between reads".to_string()),
                });
            }

            if offer.method == TransferMethod::OnchainTransfer {
                // The seller wants a broadcast transfer. Say exactly what to send and stop: this
                // client holds no RPC endpoint and no gas, and pretending otherwise would produce a
                // payment nobody can settle.
                let (request, _, _) = payer.transfer_request(&required, &ledger)?;
                let now = nowpayments_agent_cli::ledger::now();
                ledger.append(nowpayments_agent_cli::ledger::Entry {
                    rail: Rail::X402,
                    network: request.network.clone(),
                    asset: request.ticker.to_string(),
                    from: signer.address().to_string(),
                    to: request.pay_to.to_string(),
                    nonce: format!("prepare-{now}"),
                    amount,
                    at: now,
                    state: nowpayments_agent_cli::ledger::EntryState::Pending,
                    detail: Some(format!(
                        "prepared transfer, {} needs broadcast",
                        request.data
                    )),
                })?;
                return Ok(json!({
                    "signed": false,
                    "action_required": true,
                    "verified": nowpayments_agent_cli::x402::ONCHAIN_TRANSFER_VERIFIED,
                    "reason": "this seller settles onchain-transfer: the buyer broadcasts the transfer and presents the hash",
                    "transaction": request.to_json(),
                    "resource": required.resource.url,
                    "amount_usd": amount.to_string(),
                    "ledger": ledger.path().display().to_string(),
                    "next": "broadcast that ERC-20 transfer with your wallet, then run: nowpay x402 submit --url <resource> --tx-hash <hash> --policy <policy> --ledger <ledger>",
                }));
            }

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
                "transfer_method": TransferMethod::Eip3009.as_str(),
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

        X402Action::Submit {
            url,
            tx_hash,
            policy,
            ledger,
            from,
            body,
        } => {
            if !is_transaction_hash(&tx_hash) {
                return Err(Error::Invalid(format!(
                    "{tx_hash:?} is not a transaction hash: expected 0x and 64 hex characters"
                )));
            }
            let policy = SpendPolicy::load(&policy)?;
            let mut ledger = Ledger::open(&ledger)?;
            // No signer: the transfer is already on chain, so presenting it is not a spend this
            // client authorises — it is a receipt it delivers. The policy still applies, because a
            // hash can be for any amount and the caps are what say whether this one was expected.
            let viewer = nowpayments_agent_cli::x402::signer_from_hex(
                "0000000000000000000000000000000000000000000000000000000000000001",
            )?;
            let payer = Payer::for_policy(&viewer, &policy);

            // Read the challenge again, so the terms we echo are the current ones and the policy is
            // checked against them rather than against what the caller remembers.
            let first = fetch_402(&url).await?;
            let (offer, amount, verdict) = payer.plan(&first.challenge, &ledger)?;
            if offer.method != TransferMethod::OnchainTransfer {
                return Err(Error::Invalid(format!(
                    "{url} offers {:?}, which needs a signature, not a transfer hash: use `x402 pay --confirm`",
                    offer.method.as_str()
                )));
            }
            if !verdict.is_allow() {
                return Err(match verdict {
                    Verdict::NeedsApproval { reason } => Error::NeedsApproval(reason),
                    Verdict::Deny { reason } => Error::Refused(reason),
                    Verdict::Allow => Error::Invalid("verdict changed between reads".to_string()),
                });
            }
            let payer_address = match from.as_deref() {
                Some(text) => Some(
                    alloy_primitives::Address::from_str(text)
                        .map_err(|_| Error::Invalid(format!("{text:?} is not an EVM address")))?,
                ),
                None => None,
            };
            let header = nowpayments_agent_cli::x402::payment_signature_for_transfer(
                &offer,
                &tx_hash,
                payer_address,
            )?;

            let now = nowpayments_agent_cli::ledger::now();
            let from_text = payer_address
                .map(|address| address.to_string())
                .unwrap_or_default();
            ledger.append(nowpayments_agent_cli::ledger::Entry {
                rail: Rail::X402,
                network: offer.requirements.network.clone(),
                asset: offer.asset.ticker.to_string(),
                from: from_text.clone(),
                to: offer.requirements.pay_to.clone(),
                nonce: tx_hash.to_lowercase(),
                amount,
                at: now,
                state: nowpayments_agent_cli::ledger::EntryState::Signed,
                detail: Some(format!("broadcast {}", tx_hash.to_lowercase())),
            })?;

            let response = reqwest::Client::new()
                .get(&url)
                .header("PAYMENT-SIGNATURE", &header)
                .send()
                .await
                .map_err(|error| Error::Invalid(format!("could not reach {url}: {error}")))?;
            let status = response.status().as_u16();
            let receipt = response
                .headers()
                .get(PAYMENT_RESPONSE_HEADER.to_ascii_lowercase())
                .and_then(|value| value.to_str().ok())
                .and_then(|value| decode_base64_json(value).ok());
            let text = response.text().await.unwrap_or_default();
            let paid = status == 200;
            ledger.resolve(
                Rail::X402,
                &from_text,
                &tx_hash.to_lowercase(),
                if paid {
                    nowpayments_agent_cli::ledger::EntryState::Settled
                } else {
                    nowpayments_agent_cli::ledger::EntryState::Failed
                },
                Some(format!("HTTP {status}")),
            )?;

            let mut value = json!({
                "submitted": true,
                "status": status,
                "paid": paid,
                "tx_hash": tx_hash.to_lowercase(),
                "network": offer.requirements.network,
                "amount_usd": amount.to_string(),
                "pay_to": offer.requirements.pay_to,
                "receipt": receipt,
                "ledger": ledger.path().display().to_string(),
                "verified": nowpayments_agent_cli::x402::ONCHAIN_TRANSFER_VERIFIED,
                "next": if paid {
                    "the resource is delivered; the ledger row is Settled"
                } else {
                    "the seller refused the hash: read the receipt/body, do not resend the same hash"
                },
            });
            if body {
                let mut preview = text;
                preview.truncate(2000);
                value["body"] = Value::String(preview);
            }
            Ok(value)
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
