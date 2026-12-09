# Funding an x402 agent from XMR/LTC via NOWPayments

Design report, 2026-12-09. Three `deepseek-flash` subagents (protocol analyst, NOWPayments API
auditor, devil's advocate) over three rounds, $0.74 of research, scored against live API calls and
the x402 specs. Verdict, evidence, debate record, diagrams, and an implementation plan for
`nowpayments-agent-cli`.

Premise accepted by the user: **$0.05 per x402 request** (peak 1 rps, average 0.1 rps).

---

## 0. Verdict in one paragraph

You cannot swap crypto at payment time. x402 requires a *fresh* signature minted after the 402
challenge, and the challenge's `maxTimeoutSeconds` is 30–60 s while an XMR→USDC swap needs 20–60 min
to reach `finished`. So the two loops must be **decoupled**: a slow, async *funding* loop keeps USDC
parked on the agent's own signing key, and a fast, synchronous *spending* loop signs EIP-3009
authorizations against that balance. The swap is a treasury operation, never part of an HTTP
request. On this account the funding loop is forced through NOWPayments **Custody**
(`/v1/payment` → `/v1/conversion` → `/v1/payout`, JWT + whitelisted IP + whitelisted address + TOTP),
because `POST /v1/payment` with `payout_address` returns
`400 You can not specify payout_address when Custody is enabled`. That custody path costs ~2,000
lines and four secrets; a custody-off merchant account would collapse it to one call and one key.
**Therefore step 0 of the plan is a $5 probe, not a sprint.**

---

## 1. Findings

### 1.1 Protocol facts (verified against the specs, not memory)

| Fact | Value |
|---|---|
| v2 headers | `PAYMENT-REQUIRED` (402), `PAYMENT-SIGNATURE` (request), `PAYMENT-RESPONSE` (result), all base64-encoded JSON |
| v1 header | `X-PAYMENT` (still accepted; do not build new code on it) |
| Network ids | CAIP-2: `eip155:8453` (Base), `solana:<genesisHash>` — **not** v1 slugs like `base` |
| EVM `exact` scheme | EIP-3009 `transferWithAuthorization(from,to,value,validAfter,validBefore,nonce)` — typed data, one-time random 32-byte nonce, `validBefore = now + maxTimeoutSeconds` |
| Who pays gas | The **facilitator** (the seller's side). Our signer needs 0 ETH and 0 RPC calls for EVM signing |
| Alternatives | Permit2 (universal ERC-20 fallback) and ERC-7710 (smart accounts) exist; non-default methods must be echoed in `accepted.extra` |
| Solana `exact` | Client builds a partially-signed v0 transaction, sponsor is `feePayer`, needs a recent blockhash (RPC), destination ATA, memo |
| Settlement | `PAYMENT-RESPONSE.success` plus a tx hash; `settlement_pending` = indeterminate, never a retry trigger |
| Replay | Same payload resend is safe and idempotent; a *second* signature over the same nonce is rejected (`nonce_already_used`) |

**No shipped x402 scheme accepts "here is a transfer someone else already broadcast."** The value
must be authorized by, and debited from, the paying key. That single sentence kills every variant of
"let NOWPayments pay the seller directly."

### 1.2 NOWPayments facts (measured live on this account today)

| Probe | Result |
|---|---|
| `GET /v1/currencies` | 181 tickers, includes `xmr`, `ltc`, `usdc`, `usdcbase`, `usdcsol`, `usdcarb` |
| `POST /v1/payment` + `payout_address` | **400** `BAD_CREATE_PAYMENT_REQUEST` — custody enabled, auto-forward unavailable |
| min-amount xmr→usdcbase | 0.0121148 XMR ≈ **$4.27** (floating); ltc→usdcbase ≈ $0.41 |
| min-amount xmr→usdcsol | 0.0153682 XMR ≈ $5.41 |
| fixed-rate floor (`/currencies?fixed_rate=true`) | `usdcbase` **$6.7776524**, `usdcsol` $6.9373836, `usdc` $9.9998409 |
| `/v1/min-amount?...&is_fixed_rate=true` | works with a fiat `currency_from`; usd→usdcbase = **$17.9453**; the crypto→crypto form still rejects the flag |
| `usdcbase` asset record | network `base`, contract `0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913`, 6 dp, payout enabled — **the same USDC x402 settles in**, EIP-712 domain `("USD Coin","2")` |
| `POST /v1/payout/validate-address` | works with `x-api-key` alone; `200` + plain text `OK` for Base and Solana, `400 BAD_ADDRESS_VALIDATION_REQUEST` for a truncated or wrong-chain address. **Format only**: `0x…0001` validates |
| `POST /v1/auth` → JWT | 5-minute TTL, needs account **email + password** |
| `POST /v1/payout` | JWT + whitelisted source IP + whitelisted destination address + **TOTP 2FA verify** per batch |
| fixed vs floating, same asset | floating `valid_until` = created + **20 min**; fixed = created + **10 min**. `price_amount: 8 usd` cost **8.478439 USDC** fixed (6.0 % over spot) vs **7.178079 USDC** floating at 7 (2.5 %) — the fixed rate is a spread, not only a lock |
| Fees | 1 % deposit published, 0 % payout service fee, network fee passed through; conversion fee **UNCONFIRMED** |
| Crate bug | `CreatePayment` serialises `fixed_rate`; the API field is **`is_fixed_rate`** (16 occurrences in the official collection, `fixed_rate` only as a min-amount query param). `tests/api.rs` mocks the wrong body, so CI enshrines the bug. |

### 1.2b Contract-level constraint (flagged late by the Phase-1 audit)

NOWPayments' merchant terms (cl. 15.1, current revision) state the services "are not rendered to
residents or citizens of the European Union, the United Kingdom, the United States of America, the
United Arab Emirates, the Russian Federation, or any jurisdiction where the use of cryptocurrency
services is restricted or prohibited" — the counterparty is FD Transfers LLC (St. Vincent and the
Grenadines), and cl. 13.5 reserves the right to introduce mandatory KYC for individual partners.
This does not block a Canadian-operated deployment, but it is the reason two design choices stay in
place: **never park more than one week of burn in the account** (custodial + jurisdictional risk on
the float), and **assume KYC can be demanded later** (which would collapse the XMR privacy premise
entirely — the funding asset is then just latency and fees).

### 1.3 Why the naive swap-per-402 design fails — six independent reasons

1. **The clock.** `maxTimeoutSeconds` is 30–60 s. XMR p95 to `finished` is ~1,885 s (10 confirmations
   × 2-min blocks, ~5× the block count needed for the "3-block" comfort). Poisson gives a **100 %
   failure rate** for XMR-10 inside 60 s and 99.97 % inside 300 s. That is a 30–120× miss, not a
   slow path.
2. **The ordering is inverted.** x402 verifies `balanceOf(from)` and the signature *before* any
   settlement exists. The money must already be there. A design that swaps *because* a 402 arrived
   is asking the chain to run backwards.
3. **The minimum is an order of magnitude above the price.** A $4.27 floor against a $0.05 request is
   85×. You cannot buy $0.05 of USDC — you buy $4.27 and spend it over 85 requests. Which is a
   float. The "JIT" design is a float with extra latency.
4. **Rate limits.** `POST /v1/payment` is 3 RPS and `/v1/estimate` 7 RPS. A per-request create puts
   the payment API inside your request path at 3 req/s *account-wide*, retries included.
5. **No refunds, and correct payments go short.** `partially_paid` can arrive on a correctly sent
   payment (float-rate drift), and refunds are a human, video-validated support flow. Per-request
   funding manufactures thousands of unrecoverable micro-payments a day.
6. **The deadlock is one bad hour away.** Float sized to expected burn hits zero during a traffic
   spike; with no USDC and XMR below the $4.27 minimum, the agent cannot buy the thing it needs to
   buy — and cannot buy $1 of it. Out-of-band human top-up is the only exit.

### 1.4 What the funding loop is actually buying

Not a swap service. It buys **liveness**: a USDC balance on a key that can sign in 2 ms, refilled
before it empties, with the refill cost amortized across thousands of requests.

At $0.05 and 1,500 requests/day that is $75/day of spend against a 1.5 % funding fee + ~$0.10 payout
≈ **$1.22/day**, i.e. 1.6 % of turnover — which is the honest headline number, and the reason the
price band matters more than any other design choice.

---

## 2. The debate record

$0.74 total: research round $0.194, two debate rounds $0.544.

### Round 1 — independent research (`/tmp/x402-debate/r1-*.md`, 100 KB)

Each agent produced a stand-alone report: x402 constraint analysis (32 KB), NOWPayments API audit
(41 KB, built by parsing the official Postman collection rather than the blog), economics attack
(27 KB). **Divergence found immediately**: the economist's core number ("minimum is $10–20, so a
$0.01 request is 1,000–2,000× below it") was wrong by 2–3×, and the API auditor's central claim
("`payout_address` works with an API key alone — no JWT, no TOTP, this is what the crate implements")
was false on this account. Both were corrected by live measurement, which is why the ground-truth
block was injected into every later prompt.

### Round 2 — mutual attack (`r2-critique-*.md`, 1,681 lines; chair summary `r2-summary.md`)

The economist attacked the protocol analyst's client spec, the analyst attacked the auditor's
custody recommendation, the auditor attacked both on mechanics. Nine live disagreements were
recorded; the sharpest were:

- **Custodian**: turn custody off and fund with one `POST /v1/payment` + `payout_address` (auditor)
  vs. accept that today's account forces `/v1/payout` (analyst + economist). *Settled by* the 400.
- **Retry safety**: "retry = resend identical bytes" (analyst) vs. "even one automatic re-broadcast
  is money-losing because `validBefore` is checked at inclusion, not broadcast" (economist).
  *Settled by* a resend gate: `now + 12 < validBefore`, fatal once a hash exists.
- **Price band**: $0.01 vs $1.00. Nobody could win it with evidence because it is a product choice —
  hence the one question put to the user.
- **Autonomy**: password + TOTP seed on the traffic host (fully autonomous) vs. never (hybrid).
  *Settled* as a dollar trade: full autonomy makes one stolen host worth the whole float; hybrid
  makes it worth only the hot-wallet balance.

The chair's corrections table overturned **25 claims** from Round 1, including three of the
economist's own arithmetic results and the protocol analyst's retracted belief that a signature must
be minted after the challenge (it must, but the *payload* may be prepared earlier).

### Round 3 — forced convergence (`r3-pos-*.md`, 1,110 lines; `r3-consensus.md`)

All three answered eleven decision questions in a fixed one-line format and were required to price
every surviving objection. Result: **8 of 11 unanimous, 3 split 2–1**, and 25 *literal*
contradictions between the three position papers, which the chair refused to smooth over (two values
for the float, two for the client timeout, two incompatible `policy.rs`, `u128` vs `f64` money,
`_atomic` vs `_micro`, whether `--fixed-rate` may survive). Most were cosmetic or resolved by the
price-band answer; the ones that are not are listed as UNCONFIRMED below.

**Unanimous:** build both funding paths behind an `AccountMode`; ban JIT structurally (no
NOWPayments client linked into the 402 binary); integer money end to end; the payout destination must
*be* the signing key; ledger-before-signing for idempotency; whitelist edits are human-only; gate the
whole thing on one real $5 movement.

**2–1:** Base-only vs a verified-rails table (auditor's dissent is correct in principle — keep the
table, return `Err` for unverified rows); fixed rate banned vs allowed-when-lock-exceeds-p95 (the
ban wins on this account); $0.05 vs $1.00 (user decided).

**The dissent that survived into the design:** one stolen traffic host is worth the hot wallet, not
the account — *provided* the password and TOTP seed are not on it. That is why the adopted mode is
hybrid: automated reads, automated preflights, human-approved payouts.

### Still UNCONFIRMED (do not print these as numbers)

1. xmr→usdcbase **conversion fee** (range 0.5–1.5 %) — needs one real conversion receipt.
2. **Payout fee** `F` — `GET /v1/payout/fee?currency=usdcbase&amount=...` returns it read-only; nobody ran it.
3. Fixed-rate **pair** minimum for xmr→usdcbase — *partly* closed: usd→usdcbase returns $17.9453, but a fixed-rate `usd` 8 payment was accepted at $8, so the query's `currency_from` semantics do not match the create call. Treat the number as a bound, not an answer.
4. Confirmation counts NOWPayments actually requires per asset — inferred from p95 timings only.
   (Both the 10-minute fixed-rate lock and the 20-minute floating window were measured; only the
   10-minute one is shorter than an XMR confirmation, which is why fixed rate is banned in code.)
5. `usdcsol` payout availability and whether the destination ATA is created for you.
6. Whether whitelist changes are self-service in the dashboard or need support (1 vs 2 vs 5 business days).
7. Base settlement gas at the chosen price — irrelevant to *our* P&L (the seller's facilitator pays it) but decisive for whether $0.001-class requests are viable at all.

---

## 3. Architecture

Two loops, one ledger, one address.

### 3.1 Funding loop — asynchronous, minutes to an hour, human-gated

```
  operator      NOWPayments API                        Base (eip155:8453)              agent hot key
     |                |                                        |                              |
     |  (1) scheduler: hot balance <= REFILL_TRIGGER          |                              |
     |-------------------------------->|                      |    (0) balanceOf/signer     |
     |                                 |<-------------------------------- eth_call balanceOf --|
     |  (2) POST /v1/payment           |                      |                              |
     |      price_amount=180, price_currency=usd              |                              |
     |      pay_currency=xmr, is_fixed_rate=false             |                              |
     |<---- pay_address, payment_id, expiration_estimate_date |                              |
     |                                 |                      |                              |
     |  (3) human sends XMR  ------> Monero network           |                              |
     |      poll GET /v1/payment/{id}  |                      |                              |
     |      waiting > confirming > confirmed > finished       |                              |
     |      (IPN is an optimisation only; poll is truth)      |                              |
     |                                 |                      |                              |
     |  (4) POST /v1/conversion  {from_currency, to_currency, amount}  [JWT]                 |
     |      WAITING > PROCESSING > FINISHED   -> custody USDC balance                         |
     |                                 |                      |                              |
     |  (5) POST /v1/payout  withdrawals[{address: PINNED, currency: usdcbase, amount}]  [JWT]|
     |      POST /v1/payout/{batch_id}/verify {verification_code: TOTP}    <-- human approves  |
     |      creating > waiting > processing > sending > finished                              |
     |                                 |                      |                              |
     |                                 |---- USDC transfer -->|---- +180.000000 USDC ------->|
     |  (6) ledger: deposit finished, float = HIGH; clear inflight flag                       |
```

Mode A (custody off — one support ticket away): steps 4 and 5 collapse. `POST /v1/payment` carries
`payout_address` + `payout_currency: "usdcbase"` and NOWPayments forwards directly to the hot key.
One call, one secret, no JWT, no TOTP, no custody balance. **This is the design we want; the account
we have cannot do it today.**

Failure branches are all terminal-and-quarantine, never retry-in-place: `partially_paid` → hold, do
not convert, alert; `expired` → new payment id, never reuse the address; `failed` → operator; a
second inbound tx to a used deposit address → `re-deposit` quarantine.

### 3.2 Spending loop — synchronous, milliseconds, no network calls beyond the request itself

```
 agent tool        x402 seller                     facilitator              Base
     |                  |                               |                    |
     |-- GET /resource ------------------------------> |                    |
     |<- 402 PAYMENT-REQUIRED: {accepts:[{scheme:exact,|                    |
     |     network:eip155:8453,                       |                    |
     |     asset:0x8335..2913, payTo:0xSeller,        |                    |
     |     amount:"50000", maxTimeoutSeconds:60,      |                    |
     |     extra:{name:"USD Coin",version:"2"}}]}     |                    |
     |                                                |                    |
     | (1) validate: scheme, network, asset==pinned row,                             |
     |     payTo in allowlist, amount <= per-request cap, T <= 60, resource==URL     |
     | (2) ledger.write(challenged)  -> nonce = 32 CSPRNG bytes                      |
     | (3) validBefore = now + min(T,60);  EIP-712 TransferWithAuthorization         |
     |     domain {name,version,chainId:8453,verifyingContract:0x8335..2913}         |
     |     sign with k256 (OFFLINE — no RPC, no gas, no ETH needed)                  |
     | (4) ledger.write(signed, header_bytes)   BEFORE the network write             |
     |-- GET /resource  PAYMENT-SIGNATURE: <base64 payload> -----------------------> |
     |                                                |-- verify --sign-> |           |
     |                                                |            transferWithAuthorization
     |<- 200 + PAYMENT-RESPONSE {success:true, transaction:0x..} --|                  |
     | (5) ledger.write(settled, tx_hash)                                            |
     |-- GET /resource  PAYMENT-SIGNATURE: <identical bytes> (retry) --------------> |
     |                                                |  (idempotent: same nonce)     |
```

Rules that are load-bearing, not style:

- **Retry = resend identical bytes**, gated on `now + 12 < validBefore`. A fresh signature is legal
  only when `validBefore` expired *and* the nonce is unconsumed; it is fatal once a tx hash exists or
  the facilitator answers `invalid_exact_evm_nonce_already_used`.
- `200` with a missing/garbled `PAYMENT-RESPONSE` is **indeterminate**, not failure. Do not re-sign;
  reconcile with `eth_call authorizationState(from, nonce)` on the USDC contract (the only place RPC
  is needed at all, and only in the reconcile path).
- The ledger is written **before** signing and has `UNIQUE(network, from_addr, nonce)`.

### 3.3 The two-address invariant

> The NOWPayments payout destination must be the address derived from the x402 signing key. They are
> the same address or the system cannot work.

Enforced at startup, before any request: `assert_eq!(signer.address(), policy.payout_address)` and
`ledger.distinct_from().len() == 1`. A custody *balance* cannot satisfy a 402 — it has no key — so a
deployment that pays out to a treasury address instead of the hot key fails at the first purchase,
not at configuration. Because payout addresses can only be whitelisted by a human (no whitelist API),
**key rotation is a treasury operation with a multi-day lead time**, not a code change.

---

## 4. Policy numbers (at $0.05/request)

| Constant | Value | Why |
|---|---|---|
| Peak burn | $180/h (1 rps × $0.05) | design point |
| Average burn | $18/h (0.1 rps) | gives ~30 h of float |
| Refill p99 | 60 min end-to-end | 1,885 s confirmations + ~10 min custody credit + human payout approval |
| Float `R` | **$540** = burn × p99 × 3 | ~10,800 requests; the max extractable value of one prompt injection |
| Refill trigger | ≤ $270 (50 % of R) | one hour of peak burn remains |
| Fail-closed (402, don't serve) | ≤ $90 | 30 min of peak burn; still 21× the $4.27 floor |
| Deadlock guard | never below $90; $90 ≫ min-amount | the floor, not the burn, is the real edge |
| Refill size `T` | **$180** = max(3 × min_amount, R/3) | 3,600 requests; fee 1.5 % + $0.10 ≈ **1.55 %** |
| Daily cap | $540 | equals `R`; a separate operator kill switch |
| Fixed rate | **banned in code** | 600 s lock vs 1,885 s p95 → guaranteed `expired`/`partially_paid` on XMR; also raises the floor $4.27→$6.78 |
| Request timeout | `max(min(T,60) + 60, 120)` s | stops listening *after* `validBefore`, never before |
| Money type | integer micro-USD (`u64`) and atomic (`u128`); `f64` only inside `api::wire` structs | 4.27 → `4270000`; 0.05 → `50000` |

---

## 5. Implementation plan for `nowpayments-agent-cli`

### 5.1 Fix first (independent of x402, ships today)

1. **`is_fixed_rate` bug** — rename the request field, add a serde round-trip test against a real 201
   response, and a regression test asserting the outgoing body contains `is_fixed_rate` and never
   `fixed_rate`. Keep `--fixed-rate` on the CLI (users may want it for LTC/BTC), but make
   `CreatePayment::fixed_rate(true)` document the 600 s lock.
2. **`update_merchant_estimate`** — `POST /v1/payment/{id}/update-merchant-estimate`, returns
   `{id, token_id, pay_amount, expiration_estimate_date}`. This is the only sanctioned re-quote.
3. **`validate_payout_address`** — `POST /v1/payout/validate-address`, key-only, cheap enough to run
   at startup (it is the only preflight that works without a JWT).
4. **`balance`** and **`payout_fee`** — key-only reads; they are the funding loop's sensors.
5. **`auth`** — `POST /v1/auth`, cache the JWT in memory with a 300 s TTL and a single-flight
   refresh; never persist it.

### 5.2 New surface (behind `--features x402` / `--features custody`)

| Area | Additions |
|---|---|
| Types | `MicroUsd(u64)`, `Atomic(u128)`, `Rail { caip2, ticker, asset: [u8;20], decimals, eip712_name, eip712_version, verified: bool }`, `TopUp { payment_id, pay_address, state }`, `Withdrawal`, `Batch`, `Conversion`, `PaymentState` (9 statuses + monotonic ranking) |
| Client methods | `create_topup`, `payment_estimate_refresh`, `conversion_create/get`, `payout_create/verify/get/fee/min_amount`, `balance`, `validate_payout_address` |
| Rails table | `eip155:8453 ↔ usdcbase` (verified, asset + domain pinned); `solana:5eykt… ↔ usdcsol` (**`verified: false` → returns `Err`**); funding: `xmr`, `ltc` |
| Errors | `WrongAccountMode`, `FixedRateNotHonoured { requested, echoed }`, `AddressNotWhitelisted`, `JwtExpired`, `TotpRequired`, `FloatBelowFloor`, `ChallengeNotAllowed(String)`, `NonceConsumed` |
| CLI | `nowpay auth`, `nowpay balance`, `nowpay convert --from --to --amount`, `nowpay payout create --address --currency --amount`, `nowpay payout verify --batch --code`, `nowpay payout status --id`, `nowpay payout fee --currency --amount`, `nowpay address validate --address --currency`, `nowpay topup --amount --pay-currency --payout-address` |
| Crate | separate `x402-buyer` binary/library: `k256` (ecdsa, no OpenSSL), `sha3`, `getrandom`, `base64`, `rusqlite` (bundled, ledger) — all behind the feature flag so a default build cannot link the payer |

### 5.3 PR sequence (each independently green under existing CI)

| PR | Contents | Proof |
|---|---|---|
| 1 | `is_fixed_rate` + round-trip tests | `cargo test --all-features`; a mock asserting the outgoing body |
| 2 | `balance`, `payout/fee`, `validate-address`, `update-merchant-estimate` | wiremock tests, live smoke behind `--ignored` |
| 3 | `auth` + JWT cache | unit test: expiring token refreshes once under 10 concurrent calls |
| 4 | `conversion` + `payout` (+ `verify`) types and methods | mock asserts the `withdrawals` envelope and 6-dp amounts |
| 5 | `rails.rs` table + CAIP-2↔ticker resolution | table test: every row round-trips; `verified:false` rows error |
| 6 | `MicroUsd`/`Atomic` + `api::wire` f64 quarantine | proptest: no f64 survives past the boundary |
| 7 | 402 client: challenge validation → sign → header (offline) | golden-vector test against a known EIP-712 digest; no network |
| 8 | ledger + retry gate + settlement state machine | simulate 402 → 200 → replay; assert single nonce, identical bytes |
| 9 | funding loop CLI (`topup`, poll, convert, payout) + runbook | one real $5 end-to-end run |

Estimated 1,500–2,000 lines total, of which PRs 1–2 (~250) are useful with no x402 at all.

---

## 6. Verification gates

1. **$5 probe (before any code).** One real xmr→usdcbase movement to the pinned hot-key address with
   per-hop timestamps and a tx hash. $5 is above the $4.27 floating floor and below the $6.78 fixed
   floor, so it also proves which mode ran.
2. **Custody-off ticket, in parallel.** Ask NOWPayments whether a second merchant account can run
   custody-off; if yes, PR 9 shrinks to a `payout_address` flag and three secrets disappear.
3. **Whitelist canary.** `GET /v1/payout-withdrawal/min-amount/usdcbase`, then one payout of exactly
   that amount to the pinned address, followed to `finished`. A false-green whitelist is the only
   failure that looks identical to success until the float is empty.
4. **Gas sanity.** `eth_feeHistory` on Base plus one real `transferWithAuthorization` receipt: if
   settlement gas exceeds ~2 % of the request price, the $0.05 band is wrong, not the code.
5. **Kill switch.** A documented one-liner that sets the float cap to 0 and makes the buyer return
   402 without signing; tested once.

---

## 7. What this architecture cannot do

It cannot buy privacy, and it cannot make a request cheaper than the float that funds it. XMR goes
in, gets KYC'd at a regulated processor, and comes out as fully transparent USDC on Base — the
privacy property the funding asset was chosen for is destroyed at the boundary, while the latency
and the minimum survive. And because the floor is $4.27 per top-up while a request is $0.05, every
deployment carries a prepaid balance that is, by construction, the maximum a single compromise can
steal. Funding is a treasury problem wearing a payment problem's clothes.
