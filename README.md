# nowpayments (Rust)

[![CI](https://github.com/LimitlessCode/nowpayments-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/LimitlessCode/nowpayments-rust/actions/workflows/ci.yml)

```text
                           -===========-
                      -=====================-
                   -===========================-
                 -===============================-
               -===================================-
             -=======================================-
            -=====+=============================+=====-
           -======   -=======================-   ======-
          -=======     -===================-     ======-
          ========       -===============-       ========
         -========         -===========-         ========-
         =========           -=======-           =========
         =========     .       -===-       .     =========
         -========     ::.       +       .::     ========-
          ========     ::::.           .::::     ========
                       ::::::.       .::::::
                       ::::::::.   .::::::::
                       ::::::::::.::::::::::
            ...........:::::::::::::::::::::...........
             *:::::::::::::::::::::::::::::::::::::::*
               *:::::::::::::::::::::::::::::::::::*
                 *:::::::::::::::::::::::::::::::*
                   *:::::::::::::::::::::::::::*
                       *:::::::::::::::::::*
                             *********

                                                            _
 _ __   _____      ___ __   __ _ _   _ _ __ ___   ___ _ __ | |_ ___
| '_ \ / _ \ \ /\ / / '_ \ / _` | | | | '_ ` _ \ / _ \ '_ \| __/ __|
| | | | (_) \ V  V /| |_) | (_| | |_| | | | | | |  __/ | | | |_\__ \
|_| |_|\___/ \_/\_/ | .__/ \__,_|\__, |_| |_| |_|\___|_| |_|\__|___/
                    |_|          |___/
                    rust client & CLI for agents
```

Async Rust client for the [NOWPayments](https://nowpayments.io) API, built for
agent-driven payments: list currencies, price a payment, create it, poll until it settles,
and verify the IPN webhook that tells you it happened.

Two things ship here:

- **`nowpayments`** — the library. Typed requests, typed responses, a status enum that
  keeps unknown statuses instead of guessing, and `next_action()` for agents.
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
nowpayments = { git = "https://github.com/LimitlessCode/nowpayments-rust" }
```

Library only, without the CLI's clap dependency:

```toml
nowpayments = { git = "https://github.com/LimitlessCode/nowpayments-rust", default-features = false }
```

The CLI (`nowpay`):

```sh
cargo install --git https://github.com/LimitlessCode/nowpayments-rust
nowpay --help
```

## Library quickstart

```rust,no_run
use nowpayments::{Client, CreatePayment, MinAmountRequest, WaitOptions};

# async fn run() -> Result<(), nowpayments::Error> {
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

Invoices per se are not modelled: create a payment and hand the payer the address, or add
`/invoice` yourself from the same types. Payouts, balances and subscriptions are out of
scope.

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
```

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
# fn handler(raw_body: &[u8], signature: &str, secret: &str) -> Result<(), nowpayments::Error> {
nowpayments::ipn::verify(raw_body, signature, secret)?;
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
