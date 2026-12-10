# Changelog

All notable changes to `nowpayments-agent-cli` are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **`address::PayoutAddress`** — parses and classifies a payout destination before it is used as
  one. Rejects the zero address, embedded whitespace and invisible formatting characters, truncated
  EVM addresses and malformed base58, and produces a normalised form (lowercase for EVM, so a
  checksum-cased address and a lowercase one compare equal on an allowlist). Strips `ethereum:`,
  `eip155:`, `base:` and `solana:` prefixes.
- **`money::MicroUsd` / `money::Atomic`** — integer money. `MicroUsd` parses `"4.27"` to `4_270_000`
  and refuses anything that cannot be represented exactly (more than six decimals, signs,
  exponents, separators); `Atomic` parses token amounts at a given number of decimals. Neither uses
  `f64`, which stays inside the API wire types.
- **`policy::SpendPolicy`** — the caps that stand between a prompt and a payment: per-payment cap,
  daily cap, per-address daily cap, new-address cap, allowlist, and `deny_unlisted`. Loaded once
  from JSON with `deny_unknown_fields`, so a typo in a cap name is an error rather than a silently
  dropped limit. Refuses an incoherent policy at load (a per-payment cap above the daily cap, a
  zero daily cap, an allowlist entry from the wrong address family). Verdicts are `Allow`,
  `NeedsApproval` or `Deny`, each with the reason.
- **`Client::validate_payout_address`** — `POST /v1/payout/validate-address`, the one payout
  preflight that needs an API key and not a JWT. The endpoint answers `200` with the plain text
  `OK`, which the client handles instead of assuming JSON.
- **`nowpay address validate <address> --currency <ticker>`** — runs the local parse first (a typo
  never costs a round trip), then asks the API. JSON out, including the detected family and the
  normalised form.
- **`nowpay policy check --policy <file> --to <address> --amount <usd>`** — dry-runs a spend against
  a policy and prints the verdict. Sends nothing, needs no API key.
- **`examples/policy.example.json`** — a working policy file to copy.

### Notes from measuring these endpoints against the live API

- A well-formed EVM address that belongs to nobody still validates: `0x000…0001` returns `OK`. The
  endpoint checks format for the chain, not ownership, so it catches a truncated paste or a
  wrong-chain paste (`Invalid payout address: USDCSOL 0x8335…`) but not a wrong payee. That is what
  the allowlist is for.
- Sending the `ethereum:0x…` prefixed form straight to the API fails with `400 Invalid payout
  address`; the prefix must be stripped first, which `PayoutAddress` does.

## [0.1.1] - 2026-12-09

### Fixed

- **`CreatePayment` sent the wrong field name for fixed-rate payments.** The builder serialised
  `fixed_rate`, but `POST /v1/payment` reads `is_fixed_rate` (the only place `fixed_rate` appears in
  the official API collection is as a `GET /v1/min-amount` query parameter). The API silently
  ignored the unknown field, so every "fixed rate" payment was created on the **floating** rate and
  looked correct. The crate now sends `is_fixed_rate`, and the request-struct field is named
  `is_fixed_rate` to match the wire contract.

  Symptom this caused: a payment quoted at a fixed rate for ten minutes ran on a floating quote
  instead, so a payer who sent the quoted amount could land in `partially_paid`, and a slow payer
  could find the payment `expired` with nothing recoverable. Nothing in the response distinguished
  the two cases unless you compared the quote to `actually_paid` by hand.

  If you called `.fixed_rate(true)` before this release, **the flag never took effect.** No account
  state needs repairing; simply re-run the quote.

### Changed

- `CreatePayment::fixed_rate` is unchanged as a builder method (and `--fixed-rate` is unchanged on
  the CLI), but it now documents that the lock is shorter than a Monero confirmation window, so a
  fixed-rate XMR payment can expire before it confirms. Prefer the floating rate for XMR.

### Added

- Regression tests: the serialised body must contain `is_fixed_rate` and must never contain
  `fixed_rate`; the create response must read the echoed flag back as `Some(true)` / `Some(false)`
  rather than `None`.
- `docs/x402.md` — protocol notes and the two-loop architecture for paying x402 sellers from a
  crypto balance held at a processor: the x402 v2 surface, why a swap per request cannot work, the
  async funding loop and the synchronous spending loop, the ledger-before-signing rule, and what is
  still unmeasured. The design report it replaces carried treasury sizing and a contract-level
  review; those stay out of a public repository.
- `docs/rails.md` — ADR 001: one spend policy, two rails (x402 + direct address transfers).

## [0.1.0] - 2026-12-09

- Renamed the crate to `nowpayments-agent-cli` (library path `nowpayments_agent_cli`, binary
  `nowpay` unchanged).
- Rust client and `nowpay` CLI for the NOWPayments API: status, currencies, full currencies,
  merchant coins, min-amount, estimate, create payment, payment status, wait-for-settlement, IPN
  HMAC-SHA512 verification, and a machine-readable `tools`/`guide` pair for agent runtimes.
