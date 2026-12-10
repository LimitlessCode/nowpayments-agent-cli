# ADR 001 — Two payment rails, one spend policy

Status: accepted, 2026-12-09. Supersedes nothing. Companion to `docs/x402.md`.

## Context

The agent needs to move money in two structurally different situations:

1. **It is told what to pay by a machine.** A service returns `402 Payment Required` with a machine
   readable `PaymentRequirements`. The counterparty chose the protocol, the asset, the network, the
   amount and the deadline.
2. **It is told what to pay by a human or another agent, in prose.** A Base address and an amount
   pasted into a chat, an email, or a tool result: "send 12.50 to 0xabc…". There is no 402, no
   `maxTimeoutSeconds`, no `payTo` allowlist, and no settlement signal other than the chain.

These are not the same problem and must not share a code path. They do share three things: the unit
of money, the spending limits, and the ledger. Those become the shared core.

## Decision

**One policy engine, two rails. The rail is chosen by the counterparty's capability, never by the
amount, the urgency, or a model's preference.**

| | Rail A — x402 | Rail B — address |
|---|---|---|
| Trigger | `402` + `PaymentRequirements` | an address + amount from text |
| Authorization | EIP-3009 `transferWithAuthorization`, fresh nonce per challenge | ERC-20 `transfer` transaction |
| Who pays gas | the seller's facilitator | **us** (≈ $0.001 on Base) |
| Needs ETH in the hot wallet | no | **yes** |
| Needs RPC | only to reconcile an indeterminate settle | yes — nonce, fees, broadcast, receipt |
| Budget | per-request cap, daily cap | per-tx cap, daily cap, first-time-address cap |
| Validation of the counterparty | `payTo` ∈ allowlist, `network`/`asset` pinned | EIP-55 checksum + allowlist + optional human approval |
| Funding | a pre-positioned USDC float sized to the refill latency | the same float, minus the ETH gas reserve |

Rail B is the one that makes "pay this address someone gave me" work at all; rail A is the one that
makes the agent autonomous against machine counterparties. Neither substitutes for the other: x402
cannot pay an arbitrary address (no scheme accepts a transfer you already broadcast), and an address
transfer cannot satisfy a 402 (no signature over the challenge).

## Shared core (`src/policy.rs`, `src/money.rs`, `src/ledger.rs`)

- `MicroUsd(u64)` — 1e-6 USD, integer. `Atomic(u128)` — on-chain units (USDC 6 dp). `f64` exists only
  inside `api::wire` structs.
- `SpendPolicy` — loaded once at startup from TOML (`deny_unknown_fields`), held in an `Arc` with no
  setter reachable from a tool call: `per_request_cap`, `per_address_daily_cap`, `daily_cap`,
  `new_address_cap`, `rail_a_allowlist`, `rail_b_allowlist`, `daily_cap <= R`.
- `Ledger` — append-only, written **before** signing, `UNIQUE(rail, from, nonce_or_tx_seq)`. A retry
  reads the stored bytes; it never re-signs.
- `--dry-run` on every money command, printing the resolved intent (rail, asset, amount, destination,
  policy verdict) and signing nothing.

## Consequences

- The hot wallet holds **two** assets: USDC (spendable) and a small ETH gas reserve. A gas guard
  refuses rail-B payments when the ETH reserve falls below ~3× a transfer's cost, and alerts before
  it empties — otherwise the agent can hold $500 of USDC and be unable to move one cent.
- Rail B needs a nonce owner. One process, one key, one nonce sequence, enforced by the ledger's
  unique constraint plus an in-process mutex; a second concurrent `nowpay send` waits, it does not
  race.
- An address from a message is **untrusted input**. The checksum catches typos; the allowlist catches
  injection (an attacker edits "send 12.50 to our usual address" into their own address). A
  first-time address above `new_address_cap` requires explicit operator approval, and the approval is
  recorded in the ledger with the message hash that produced the address.
- Rail C (paying a *human* by having them pay us — invoices) and any Solana rail are out of scope
  until the Base rail is measured end to end.

## Implementation status

Landed so far (`main` has the policy core; `feat/x402-eip3009` adds the ledger and rail A):

| Piece | State |
| --- | --- |
| `src/money.rs` — `MicroUsd`, `Atomic` | done, tested |
| `src/address.rs` — `PayoutAddress`, classification, normalisation | done, tested |
| `src/policy.rs` — `SpendPolicy`, `Verdict` | done, tested |
| `Client::validate_payout_address`, `nowpay address validate` | done, tested against the live API |
| `nowpay policy check` — dry-run a spend | done, tested |
| `src/ledger.rs` — append-only ledger, unique `(rail, from, nonce)` | done, tested |
| Rail A signing (EIP-3009 `transferWithAuthorization`) | done behind `--features x402`; digest cross-checked with ethers v6. **Never accepted by a real facilitator yet** — see the status section of `docs/x402.md` |
| `nowpay x402 inspect` / `x402 pay` (dry run, `--confirm`) | done; `PAYMENT-SIGNATURE` header emitted |
| Reading `PAYMENT-RESPONSE` and reconciling settlement | **not yet** — the ledger can record `settled`/`failed`, nothing fills it in |
| Rail B signing (ERC-20 `transfer`) + gas guard | **not yet** — needs an RPC client |
| Human approval flow for `NeedsApproval` | **not yet** — the verdict exists, nothing collects a yes |

The two rails share everything above the signer, which is the point: the spend decision is
testable today, before any key exists on the host.

Two measurements from building this that change how the rails are described:

- The API's address check is **format-only**. `0x0000000000000000000000000000000000000001`
  validates as a `usdcbase` payout address. So `validate_payout_address` catches typos and
  wrong-chain pastes, and it never substitutes for the allowlist: an attacker's address is
  well formed.
- A pasted address often arrives with its chain prefix (`ethereum:0x…`, as an x402 `payTo` or a
  wallet UI shows it). That prefixed string is rejected by the API, so normalisation is not
  cosmetic — the raw form cannot be sent.

## Rejected alternatives

- **One command that picks the rail automatically.** It makes the 402 handler the arbiter of a
  transfer, which is exactly the JIT design the funding report kills.
- **Rail B via NOWPayments custody payout.** It moves the money but needs a JWT, a whitelisted IP, a
  whitelisted destination and a TOTP code per batch — unusable for an arbitrary pasted address, and
  the destination cannot be whitelisted days in advance.
- **Rail B via EIP-3009 self-relay to stay gasless.** Someone must still broadcast and pay gas; a
  relayer we do not control is an availability dependency for the spending path.
- **Trusting the model to enforce caps.** Caps live in `SpendPolicy`, loaded once, with no tool-call
  reachable mutator. The model proposes; the policy disposes.
