# nowpayments-agent-cli (Rust)

[![CI](https://github.com/LimitlessCode/nowpayments-agent-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/LimitlessCode/nowpayments-agent-cli/actions/workflows/ci.yml)

<p align="center">
  <img src="assets/banner.png" width="760"
       alt="nowpayments-agent-cli — a Rust client and CLI for the NOWPayments crypto payment API, built for agents">
</p>

Async Rust client for the [NOWPayments](https://nowpayments.io) API, built for
agent-driven payments: list currencies, price a payment, create it, poll until it settles,
and verify the IPN webhook that tells you it happened.

Two things ship here:

- **`nowpayments-agent-cli`** — the library (import it as `nowpayments_agent_cli`). Typed
  requests, typed responses, a status enum that keeps unknown statuses instead of guessing,
  and `next_action()` for agents.
- **`nowpay`** — a CLI that prints JSON, so an agent (or a shell script) can call the API
  without writing Rust.

Nothing is wrapped that shouldn't be: creating payments is not idempotent, statuses are
not simple, and the crate says so instead of hiding it.

## Create an account

Payments need a NOWPayments merchant account:
<https://account.nowpayments.io/create-account?link_id=2454732239>

That link is an affiliate link for this repository's author. It costs you nothing extra
and supports maintenance of the crate. The sandbox is a separate account and the right
place for every call in this README.

## Install

```toml
[dependencies]
nowpayments-agent-cli = { git = "https://github.com/LimitlessCode/nowpayments-agent-cli" }
```

Library only, without the CLI's clap dependency:

```toml
nowpayments-agent-cli = { git = "https://github.com/LimitlessCode/nowpayments-agent-cli", default-features = false }
```

The CLI (`nowpay`):

```sh
cargo install --git https://github.com/LimitlessCode/nowpayments-agent-cli
nowpay --help
```

## Library quickstart

```rust,no_run
use nowpayments_agent_cli::{Client, CreatePayment, MinAmountRequest, WaitOptions};

# async fn run() -> Result<(), nowpayments_agent_cli::Error> {
let client = Client::new(std::env::var("NOWPAYMENTS_API_KEY").unwrap())?;

// 1. What can be paid, and how little is allowed?
let currencies = client.currencies().await?;
assert!(currencies.contains("btc"));
let min = client.min_amount(&MinAmountRequest::new("btc", "usd")).await?;

// 2. Create. order_id is your idempotency handle — keep it.
let payment = client
    .create_payment(
        &CreatePayment::new(50.0, "usd", "btc")
            .order_id("order-42")
            .order_description("Pro plan")
            .ipn_callback_url("https://example.com/webhooks/nowpayments"),
    )
    .await?;

println!("{}", payment.summary());
// payment 5077125051 is waiting — send 0.0008 btc to bc1q... for 50 usd (order order-42).
// Next: show the payer the address and amount, then poll again in ~30s.

// 3. Poll (or skip this and rely on IPNs).
let settled = client
    .wait_for_payment(&payment.payment_id, WaitOptions::default())
    .await?;
if settled.is_paid_in_full() {
    // deliver
}
# Ok(())
# }
```

### Endpoints covered

| Client method | NOWPayments endpoint |
| --- | --- |
| `api_status()` | `GET /status` |
| `currencies()` / `currencies_with_fixed_rate()` | `GET /currencies` |
| `full_currencies()` | `GET /full-currencies` |
| `merchant_coins()` | `GET /merchant/coins` |
| `min_amount(&MinAmountRequest)` | `GET /min-amount` |
| `estimate(&EstimateRequest)` | `GET /estimate` |
| `create_payment(&CreatePayment)` | `POST /payment` |
| `payment(id)` | `GET /payment/{payment_id}` |
| `wait_for_payment(id, WaitOptions)` | polling loop over `/payment/{id}` |
| `validate_payout_address(&ValidateAddressRequest)` | `POST /payout/validate-address` |

Invoices per se are not modelled: create a payment and hand the payer the address, or add
`/invoice` yourself from the same types. Balances, subscription plans and the JWT-authenticated
payout endpoints are out of scope; address validation is in scope because it needs only the API key.

## Money, addresses and caps

Three types carry the decisions that a `f64` and a raw `String` would lose. They are the shared core
of both payment rails (see [`docs/rails.md`](docs/rails.md)).

```rust
use nowpayments_agent_cli::address::PayoutAddress;
use nowpayments_agent_cli::money::MicroUsd;
use nowpayments_agent_cli::policy::{Rail, SpendPolicy, Verdict};

let policy = SpendPolicy::load("examples/policy.example.json")?;
let payee = PayoutAddress::parse("ethereum:0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913")?;
let amount = MicroUsd::parse("0.05")?; // exact, no float

match policy.check(Rail::X402, &payee, amount, MicroUsd::ZERO) {
    Verdict::Allow => { /* sign and send */ }
    Verdict::NeedsApproval { reason } => { /* ask a human, record the answer */ }
    Verdict::Deny { reason } => { /* log and stop */ }
}
```

- `PayoutAddress` rejects the zero address, truncated EVM addresses, malformed base58, embedded
  whitespace and invisible characters, and strips `ethereum:` / `solana:` prefixes.
- `MicroUsd` parses `"0.05"` to `50_000` and refuses anything that cannot be represented exactly.
- `SpendPolicy` holds the per-payment cap, daily cap, per-address daily cap, new-address cap and
  allowlist. It is loaded once with `deny_unknown_fields`, so a mistyped cap is an error instead of a
  missing limit, and it refuses to load an incoherent policy.

One caveat measured on the live API: `validate_payout_address` checks the **format**, not ownership.
`0x0000000000000000000000000000000000000001` validates for `usdcbase`. It catches a truncated paste
or a wrong-chain paste; only the allowlist catches a wrong payee.

## Built for agents

### `Payment::next_action()`

No model should have to remember that `partially_paid` is not `finished`. Every payment
maps to one of five actions:

| Status | `next_action` | Meaning |
| --- | --- | --- |
| `waiting` | `await_transfer` | Show address and amount, poll again later |
| `confirming`, `confirmed`, `sending` | `monitor` | Funds seen; do not deliver yet |
| `partially_paid` | `collect_shortfall` | Ask for the rest (`amount_due()`) |
| `finished` | `fulfil` | Settled; deliver |
| `failed`, `refunded`, `expired`, unknown | `do_not_fulfil` / `monitor` | Do not deliver |

`Payment::brief()` returns the ten fields a model actually needs, and `summary()` gives a
one-line sentence for a chat reply or a log.

### Tool definitions

`agent::tool_definitions()` returns four function-calling schemas named like NOWPayments'
own MCP server (`get_full_currencies`, `get_min_amount`, `create_payment`,
`get_payment_status`). `agent::AGENT_GUIDE` is a short set of operating rules. Both are
also available from the CLI:

```sh
nowpay tools
nowpay guide
```

## CLI

Every command prints compact JSON on stdout. Errors go to stderr as JSON with a `hint`
and a `retryable` flag, and the exit code tells you what happened: `0` ok, `1` API/network
error, `2` bad invocation, `124` wait timeout.

```sh
export NOWPAYMENTS_API_KEY=...

nowpay status
nowpay currencies
nowpay min --from btc --to usd --fiat usd
nowpay create --price 50 --pay btc --order-id order-42 --description "Pro plan"
nowpay get 5077125051
nowpay brief 5077125051
nowpay wait 5077125051 --interval 15 --timeout 1800

# Before paying an address that arrived in a message: is it even the right shape?
nowpay address validate 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913 --currency usdcbase
# {"address":"0x8335...","currency":"usdcbase","kind":"evm","message":"OK","valid":true}

# Would the spend policy allow it? Sends nothing, needs no API key.
nowpay policy check --policy examples/policy.example.json \
  --to 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913 --amount 0.05 --rail x402
# {"allow":true,"verdict":"allow","per_payment_cap_usd":"0.25",...}

# x402 is experimental: no facilitator has accepted a payload from this client yet.
# What is this 402 asking for, which offer can this client pay, and what would it cost?
nowpay x402 inspect --url https://x402.website/api --pretty

# Gasless offer (extra.assetTransferMethod: "eip3009"): the dry run checks the policy first.
nowpay x402 pay --url https://pay.example.com/x402/lnk_123 \
  --policy examples/policy.two-networks.example.json --ledger ledger.jsonl
# --confirm signs; the key is read from $X402_PRIVATE_KEY, never from an argument.

# Broadcast offer (extra.assetTransferMethod: "onchain-transfer", what x402.website sells):
# --confirm prints the exact ERC-20 transfer to send and stops, because this client holds no gas.
nowpay x402 pay --url https://x402.website/api --confirm \
  --policy examples/policy.two-networks.example.json --ledger ledger.jsonl
# {"signed":false,"action_required":true,"transaction":{"chain_id":8453,"to":"0x8335…2913",
#  "data":"0xa9059cbb…c350","value":"0x0"},"next":"broadcast it, then run x402 submit …"}

# After broadcasting it with your own wallet, present the hash. Needs no key: the chain is the proof.
nowpay x402 submit --url https://x402.website/api --tx-hash 0xabc…def \
  --policy examples/policy.two-networks.example.json --ledger ledger.jsonl
# {"submitted":true,"status":200,"paid":true,"receipt":{…},"ledger":"…"}
```

Exit codes: `0` ok (**including** `action_required: true`, which means "a transaction is yours to
broadcast"), `1` API/network error, `2` bad invocation, `124` wait timeout.

## x402 payments (rail A)

> **Experimental.** The signing side is proven against an independent implementation; the settlement
> side has never been exercised, because no facilitator has yet accepted a `PAYMENT-SIGNATURE` from
> this client. Treat it as reviewable, not as working, and read
> [`docs/x402.md`](docs/x402.md#status-the-payer-works-up-to-the-wire-and-no-further) before pointing
> it at money. The binary warns you when it signs anything.

`x402` sellers answer `402` with an offer, and there are **two ways to satisfy one**. Both are
`scheme: "exact"`; `extra.assetTransferMethod` says which:

| Method | Who broadcasts | Who pays gas | What this client does | Seen at |
| --- | --- | --- | --- | --- |
| `eip3009` | the seller's facilitator | the seller | signs a `transferWithAuthorization`, returns `PAYMENT-SIGNATURE` | `pay.artificia.cc` (agentpay) |
| `onchain-transfer` | **you** | **you** | prints the exact ERC-20 transfer, then submits the hash once you broadcast it | `x402.website` |

Both envelopes are read too, because the deployed servers disagree and a client should not care:
the canonical `accepts` array, the single `accepted` object, and a `paymentRequired` wrapper inside a
JSON body are all decoded by `PaymentRequired::from_challenge(header, body)`. A server that sends
`accepts` *and* `accepted` (ours does, as a one-release alias) is read once, not twice.

Selection is deliberate: the policy's networks first, then **gasless before gas** — a payer with no
ETH cannot broadcast — then the seller's own ordering, then the cheapest. Two networks are known out
of the box (USDC on Base `eip155:8453` and USDC on mainnet `eip155:1`, each with its own EIP-712
domain), and a policy may allow both:

```json
{ "network": "eip155:8453", "networks": ["eip155:8453", "eip155:1"], "asset": "usdcbase",
  "per_payment_cap": "5.00", "daily_cap": "100.00", "…": "…" }
```

The prepared transfer is checkable without a chain: `0xa9059cbb` + padded payee + padded amount, and
`needs_gas: true` because the payer, not the seller, has to broadcast it.

Everything here is behind the `x402` feature, so a plain build links no signer:

```sh
cargo build --features x402
```

```rust,no_run
use nowpayments_agent_cli::ledger::Ledger;
use nowpayments_agent_cli::policy::SpendPolicy;
use nowpayments_agent_cli::x402::{KnownAsset, Payer, PaymentRequired};

# fn run() -> Result<(), nowpayments_agent_cli::Error> {
let required = PaymentRequired::from_header(&std::env::var("PAYMENT_REQUIRED").unwrap())?;
let signer = nowpayments_agent_cli::x402::signer_from_env("X402_PRIVATE_KEY")?;
let policy = SpendPolicy::load("examples/policy.example.json")?;
let mut ledger = Ledger::open("ledger.jsonl")?;

let payer = Payer::new(&signer, &policy, KnownAsset::usdc_base());
let prepared = payer.authorize(&required, &mut ledger)?;
println!("{}: {}", nowpayments_agent_cli::x402::PAYMENT_SIGNATURE_HEADER, prepared.header);
# Ok(())
# }
```

Three properties worth knowing before pointing this at money:

- **The ledger row is written before the signature.** The row is keyed by `(rail, from, nonce)` and
  a duplicate is refused, so a crash cannot leave a live authorization that nothing knows about.
- **A signature is a spend.** Whoever holds the header can put it on chain until `validBefore`, so
  the policy runs first and `NeedsApproval` stops short of signing.
- **Only `eip155:8453` and `usdcbase` are accepted**, with the token's own EIP-712 domain
  (`("USD Coin", "2")`). A challenge for another chain, another token, or a different domain name is
  refused rather than best-effort signed.

Use `--sandbox` for `api.sandbox.nowpayments.io`, `--base-url` to point anywhere else, and
`--pretty` when a human is reading.

Failed webhook check, with the raw body on stdin:

```sh
nowpay ipn-verify --sig "$SIG" < body.json
# {"error":{"kind":"invalid_signature","message":"IPN signature does not match the request body",...}}
```

## IPN verification

NOWPayments signs webhooks with HMAC-SHA512 over a key-sorted JSON string. The crate
rebuilds that string from the raw body:

```rust,no_run
# fn handler(raw_body: &[u8], signature: &str, secret: &str) -> Result<(), nowpayments_agent_cli::Error> {
nowpayments_agent_cli::ipn::verify(raw_body, signature, secret)?;
// ... only now trust the payload
# Ok(())
# }
```

Two rules that matter more than the code:

1. Verify the **raw bytes**, before any framework parses and re-serialises the body.
2. A failed check means the payment failed, not that you should retry.

The canonicalisation matches the JS recipe exactly for flat bodies, which is what
NOWPayments sends. If a nested object ever appears and signatures stop matching, compare
against a captured sample — the caveat is documented in `src/ipn.rs`.

## Sandbox

```rust
let client = Client::sandbox(std::env::var("NOWPAYMENTS_SANDBOX_KEY")?)?;
```

The sandbox has its own account and keys; production keys do not work there. Payments in
the sandbox follow the same status flow, which makes it the right place to exercise the
`wait_for_payment` loop and your IPN handler.

## Design notes

The long-form ones live in [`docs/x402.md`](docs/x402.md) (funding and spending an agent's x402
payments, and why a swap per request cannot work) and [`docs/rails.md`](docs/rails.md) (the two
rails and the policy they share).

- **Forgiving parsing.** Amounts arrive as numbers or numeric strings depending on the
  endpoint; `"null"` shows up as a string. The crate accepts both. Unknown fields land in
  `.extra`, so a new API field cannot break a build.
- **Unknown statuses are kept.** `PaymentStatus::Other("...")` is not terminal and never
  counts as success. Forward-compatible without being unsafe.
- **No hidden retries.** Retrying `POST /payment` can bill twice. `Error::is_retryable()`
  tells you when a retry is safe; look the order up by `order_id` otherwise.
- **Keys stay out of Debug.** `Client` redacts the key, and the CLI never echoes it.
- **Fail before the network.** Obvious mistakes (zero amount, empty ticker, payout address
  without currency, path tricks in IDs) return `Error::Invalid`.

## Tests

```sh
cargo test                 # unit + mock-server tests, no network
cargo clippy --all-targets
```

HTTP tests use `wiremock` and check the outgoing body, query string and headers, so a
regression in the request shape fails before it reaches the real API. The IPN tests use a
signature generated by Node with the reference recipe, which pins our canonical JSON to
theirs — float formatting included.

## License

MIT.

The banner uses the Monero mark from the Monero press kit and coin icons from
[spothq/cryptocurrency-icons](https://github.com/spothq/cryptocurrency-icons) (MIT);
all marks belong to their owners and are used only to show which assets NOWPayments
accepts.
