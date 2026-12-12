# Changelog

All notable changes to `nowpayments-agent-cli` are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Nothing yet.

## [0.2.0] - 2026-12-12

> **The x402 payer below is experimental and must not be released as working.** Signing is verified
> against an independent implementation; settlement is not verified at all, because no facilitator
> has accepted a `PAYMENT-SIGNATURE` from this client yet. `x402::VERIFIED` is `false` and the CLI
> warns on stderr whenever it signs. The gate that clears it is in `docs/x402.md`.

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

- **`ledger::Ledger`** — the record that makes a signature accountable: JSONL, append-only, one
  line per payment keyed by `(rail, from, nonce)`, and a second line for each state change so the
  original record is never rewritten. A duplicate key is refused, which is what stops a second
  payment from reusing a nonce. Totals in flight count as spent, so a pending authorization is
  already off the budget.
- **`x402::Payer`** — an EIP-3009 x402 payer behind the `x402` feature (alloy, so a default build
  links no signer at all). Decodes a base64 `PAYMENT-REQUIRED` challenge, picks the one acceptable
  offer (same network as the policy, the known asset, scheme `exact`, method `eip3009`, matching
  EIP-712 domain name and version), runs the spend policy, then writes the ledger row and only then
  signs `transferWithAuthorization`. The nonce is 32 random bytes, `validAfter` is 0, `validBefore`
  is now plus the seller's `maxTimeoutSeconds`, and the result is the base64 `PAYMENT-SIGNATURE`
  header. The payer needs no ETH and no RPC: the seller's facilitator broadcasts and pays the gas.
- **`nowpay x402 inspect`** — decode a challenge from `--header`, `--file` or `--url`, and show each
  offer with its USD price and whether this client can pay it. Reaching `--url` stops at the `402`.
- **`nowpay x402 pay`** — dry run by default (it prints the amount and the verdict and signs
  nothing, and reads no key), `--confirm` to sign. The key comes from `$X402_PRIVATE_KEY` or
  `--key-env`, never from an argument, and is never echoed in an error.
- **`Error::Refused` / `Error::NeedsApproval`** — the two ways the policy says no, separated because
  they need different behaviour: a refusal is final, an approval request goes to a human.
- **The `onchain-transfer` method** — the second way a seller can ask to be paid, and the one
  `x402.website` uses because it runs no facilitator. `extra.assetTransferMethod` says which method an
  offer wants; `x402::TransferMethod` parses it (absent means `eip3009`, the protocol default), and a
  method this client cannot perform is refused with the method named instead of a bare "not payable".
  `Payer::transfer_request` returns the exact ERC-20 `transfer` the seller asked for — calldata,
  amount in base units, `value: 0x0`, `chain_id` — after running the same spend policy a signature
  would, so an over-cap payment is refused before anyone spends gas on it. `Payer::authorize` refuses
  an `onchain-transfer` offer rather than producing a signature nobody can use.
- **`x402::payment_signature_for_transfer` / `nowpay x402 submit`** — the second half of that method:
  present the hash of a transfer the payer broadcast. Needs no private key, because the chain is the
  proof. The envelope is the seller's, not ours: `payload.txHash` (plus `payload.from` when known) and
  the chosen terms echoed as `accepted`; it never carries `authorization` or `signature`, which
  `x402.website` refuses outright.
- **Two envelope dialects decoded, one offer list out** — `PaymentRequired::from_challenge` reads the
  canonical `accepts` array, the single-object `accepted` mirror, and a `paymentRequired` wrapper
  inside a 402 body. A bare serde `alias` was not enough: a server sending `accepts` **and** `accepted`
  died with "duplicate field", which is the worst kind of incompatibility — the seller more
  spec-compliant than the buyer. `accepts` wins and the mirror is de-duplicated.
- **Multi-network payers** — `KnownAsset` grew `usdc_mainnet` beside `usdc_base`, `Payer::with_assets`
  and `Payer::for_policy` hold a set rather than one asset, and the policy has a `networks` list. A
  payer can now buy from a Base seller and a mainnet seller under one policy, and the selector prefers
  **gasless before gas** when a seller offers both. `Payer::survey` reports every offer with the reason
  it cannot be paid, so `x402 inspect` can say "this client knows no EIP-712 domain for that token"
  instead of hiding the offer.
- **`examples/policy.two-networks.example.json`** — a policy that pays both, to copy.
- **`tests/x402_conformance.rs`** — the x402 v2 specification's own §5.1.1 and §5.2.2 documents as
  fixtures, asserting the spec's required fields rather than our structs. The point is the bug class
  above: our tests were written from the same reading of the spec as the code, so only somebody else's
  document can catch a shared misreading.

### Changed

- **`PaymentPayload.resource.url` now names the resource, not the payee.** The transfer proof used to
  send the `payTo` address in that field; the spec makes `resource.url` Required and defines it as
  "URL of the protected resource". `Offer` carries the seller's `ResourceInfo` block and the envelope
  echoes it. Nothing failed in practice because `x402.website` ignores the block — a payload bug that
  only a spec reader or a stricter seller would catch.
- **Version 0.2.0**, up from 0.1.1: the x402 rail gained a second payment method and a second network,
  which is a feature release, not a fix. `x402::VERIFIED` and `x402::ONCHAIN_TRANSFER_VERIFIED` are
  still `false` and the release gate in `docs/x402.md` still applies — the version moves, the bar does
  not.
- **`rust-version` is now 1.85**, up from 1.75, because the signer stack needs it. Nothing else
  changed for a default build: the feature is off, so a plain `cargo build` still links no signer
  and gains no new dependencies.

### Notes from signing this, not just reading the spec

- **Pointed at the two live servers, the failure was not in the protocol but in assuming one seller
  exists.** `x402.website` sends an `accepts` array and wants a broadcast transfer; our own
  `agentpay` gateway sends a 402 body with a single `accepted` and wants a signature. The first
  version of this decoder demanded a `PAYMENT-REQUIRED` header and one `accepted` object, so it could
  read neither, and the failure looked like a *server* problem. Both are now read without asking the
  caller which server it is talking to.
- **A method is not a detail.** `onchain-transfer` puts the gas on the payer. A client that treats
  every `exact` offer as signable will fail at the seller, or worse, sign for a token and chain the
  seller never named. The asset registry is what makes "sign this" a decision with a reason attached.

- **The payload had the wrong shape for a real facilitator**, and no test noticed because every
  test was written from the same reading of the spec as the code. `payload.signature` was serialised
  as a JSON array of 65 integers; the schema says `"signature": "0x2d6a…"`, a hex string, and a
  facilitator that decodes it as a string rejects an array. The header test now asserts the shape
  field by field — top-level keys, `signature` a 132-character hex string equal to the one returned,
  `nonce` a 66-character hex string, all six authorization fields present — so the next reading
  error has to argue with a test.

- The EIP-712 digest was recomputed with a different implementation (ethers v6, `TypedDataEncoder`)
  from the same challenge and the same key: byte-identical digest, and `recoverAddress` returned the
  payer. Hand-rolling `keccak256(0x1901 ‖ domainSeparator ‖ structHash)` is exactly the kind of code
  that looks right and signs the wrong thing, so it is checked against a second implementation
  rather than against itself.
- `asset` and `payTo` are kept as `String` in `PaymentRequirements`, not `Address`. A Solana
  challenge puts base58 in both fields, and a typed field turns "the seller wants a chain I do not
  pay on" into `invalid string length at line 1 column 359`. As strings, the refusal reads
  `no acceptable payment: the seller offers solana:…, this payer pays usdcbase on eip155:8453`.
- A signature has to be recorded before it exists. The ledger row is written as `pending` with the
  digest, the signature is produced, and the row is then advanced to `signed` — so a crash between
  the two leaves a row that says a signature may exist, which is recoverable, instead of a live
  authorization that nothing knows about.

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
