# Changelog

All notable changes to `nowpayments-agent-cli` are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
- `docs/x402-funding-design.md` — design report for funding an x402-paying agent from XMR/LTC through
  NOWPayments: why a swap-per-402 cannot work, the measured latency/minimum/fee numbers, the async
  funding loop and the synchronous spending loop, and the policy constants.
- `docs/rails.md` — ADR 001: one spend policy, two rails (x402 + direct address transfers).

## [0.1.0] - 2026-12-09

- Renamed the crate to `nowpayments-agent-cli` (library path `nowpayments_agent_cli`, binary
  `nowpay` unchanged).
- Rust client and `nowpay` CLI for the NOWPayments API: status, currencies, full currencies,
  merchant coins, min-amount, estimate, create payment, payment status, wait-for-settlement, IPN
  HMAC-SHA512 verification, and a machine-readable `tools`/`guide` pair for agent runtimes.
