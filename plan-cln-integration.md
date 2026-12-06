---
title: "cln-server as Konduit's outbound payment backend (replacing bln-client)"
author: "@you"
date: 2026-10-25
tags:
  - optional
---

## Context

"BLN" (Bitcoin Lightning Network) and "CLN" (Cardano Lightning Network) are easy to
confuse in this repo and refer to unrelated things. `packages/bln/client` ("bln-client")
is a REST client for a real LND node, implementing a `quote`/`pay`/`reveal` trait
(`bln_client::Api`) that Konduit's Adaptor uses today to pay out Bitcoin Lightning
invoices. `packages/cln/server` ("cln-server") has nothing to do with Core Lightning —
it is a from-scratch implementation of a cheque/receipt payment-channel protocol,
native to Cardano. `docs/adrs/xx-cln.md` (status: Proposed) already specifies swapping
Adaptor's outbound leg from `bln-client` to an "analogous service" speaking a new
`payme`/`quote`/`commit` wire protocol, and `cln-server` already implements that exact
protocol (`/ch/x/cln/payme`, `/ch/x/cln/quote`, `/ch/x/cln/commit`). What has not been
done is the actual wiring into `konduit-server`.

This document is an assessment of what that wiring requires — not an implementation.
It supersedes `docs/adrs/xx-cln.md` on one concrete point (see "Wire-shape divergence"
below) and should be read alongside it.

## Current state: how `bln-client` is wired in today

- `packages/konduit/server/src/server/data.rs::Data` holds
  `bln: Arc<dyn bln_client::Api + Send + Sync>`.
  - `Data::quote()` → `bln_quote()` → `bln().quote(QuoteRequest{amount_msat, payee: [u8;33], route_hints})`.
  - `Data::pay()` takes `PayBody { locked: Locked, invoice: bln_client::types::Invoice }`,
    validates via `align_commitments` (checks `invoice.payment_hash == locked.lock().0`,
    computes `fee_limit` from `invoice.amount_msat`), then `bln_pay()` →
    `bln().pay(PayRequest{fee_limit, relative_timeout, invoice})`.
- `packages/konduit/server/src/admin/service.rs::Service` also holds the same
  `Arc<dyn bln_client::Api>` and uses it in exactly one other place, `get_secrets()`,
  called from a cron-style `unlocks()` routine:
  `bln.reveal(RevealRequest{lock}) -> RevealResponse{secret: Option<[u8;32]>}`.
  This polls for preimages that resolve _after_ the original `pay()` call returned
  pending — a deferred/async settlement path.
- `packages/konduit/server/src/main.rs` builds the backend once —
  `bln_client::cli::Config::from_args(args.bln)...build()?` — and threads the same
  `Arc` into both `server::Data::new(...)` and `admin::Service::new(...)`.
- `args.bln: bln_client::cli::Args` is a single-endpoint config (one LND node) — BLN
  routes network-wide, so there's no per-payee concept.
- The public, invoice-carrying wire type is `konduit_tmp::PayBody`
  (`packages/konduit/tmp/src/pay_body.rs`): `{cheque_body, signature, invoice: bln_sdk::types::Invoice}`.
  It already has **commented-out flat fields** (`payee: [u8;33]`, `amount_msat`,
  `payment_secret`, `final_cltv_delta`) — a strong hint the authors anticipated this swap.
  `konduit_tmp::QuoteBody::payee() -> [u8; 33]` (`quote_body.rs`) is likewise fixed to
  secp256k1-sized BLN payee keys.
- Consumers of this wire type: `konduit-client::adaptor::Adaptor::quote/pay` builds
  `QuoteBody::Bolt11(invoice)` / `PayBody{..., invoice}` from a `bln_sdk::types::Invoice`;
  `konduit-wasm::wasm::invoice::Invoice::tryParse(bolt11_str)` parses a pasted/scanned
  BOLT11 string client-side and exposes `.lock` (= `payment_hash`) to JS.

## Target state: what `cln-server` offers, and the mapping

- `cln_server::Channel` (`packages/cln/server/src/channel.rs`) is a ready-made
  single-outbound-peer HTTP client:
  `async fn quote(&wire::quote::Request) -> wire::quote::Response`,
  `async fn commit(&wire::commit::Request) -> wire::commit::Response`, plus
  `apply_locked`/`apply_squash`/`apply_secret`/`apply_timeout`/`apply_sync` on its own
  `Receipt` — using the _same_ `konduit_data::{Locked, Secret, Squash}` types already
  used by `konduit-server`'s Consumer-facing `db`/`channel` module.
- `cln_server::Channels` (`channels.rs`) is `BTreeMap<VerifyingKey, Arc<Channel>>` keyed
  by payee pubkey — directly analogous to what Adaptor needs for routing to known
  Merchants, in place of BLN's single network-wide endpoint.
- There is no BOLT11-invoice concept in cln. Instead the payee side exposes a public
  `payme` endpoint: `POST <payee-base>/ch/x/cln/payme` with
  `Request{amount} -> Response{payee: VerifyingKey, amount, lock: Lock, timeout: Duration}`.
  A payer obtains `{payee, amount, lock, timeout}` from this call instead of parsing an
  invoice string.

Mapping table:

| bln (today)                                        | cln (target)                                                                               |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `bln::Api::quote(amount_msat, payee, route_hints)` | `Channels::get(payee)?.quote(&wire::quote::Request{payee, amount})`                        |
| BOLT11 `Invoice` string, parsed client-side        | `payme` HTTP call to Merchant, returns `{payee, amount, lock, timeout}`                    |
| `bln::Api::pay(invoice, fee_limit, rel_timeout)`   | build+sign `ChequeBody`, `channel.commit(&wire::commit::Request{inbound, outbound: None})` |
| `bln::Api::reveal(lock)` (async settlement)        | **no equivalent — see Risks**                                                              |

### Wire-shape divergence from `docs/adrs/xx-cln.md`

The ADR specifies `commit::Request{cheque: Locked, payee: VerifyingKey, amount: u64}`.
The actual implementation, `packages/cln/server/src/wire/commit.rs`, is
`Request{inbound: Locked, outbound: Option<Outbound{key: VerifyingKey, amount: u64}>}`.
This is a real semantic divergence, not cosmetic: `Option<Outbound>` is what
distinguishes a terminal reveal (`None` — "you, my channel peer, are the payee") from a
one-hop forward (`Some(...)` — "forward this on to `key`"). The ADR text alone would
mislead an implementer into always populating payee/amount (`Some`), which is actually
relay semantics. **Any integration code must target the implemented shape**, and for
Konduit's stated one-hop model (Consumer → Adaptor → Merchant, where Adaptor's channel
peer generally _is_ the final payee) should pass `outbound: None`. `quote` and `payme`
wire shapes match the ADR exactly — no divergence there.

### No single reusable "pay this payee" function exists yet

- `Ctx::commit` (`packages/cln/server/src/ctx.rs`) is entangled with verifying an
  _inbound_ request from an upstream peer (timeout checks, dedup via `Commits`) and has
  private fields — not callable piecemeal as "just go pay this payee."
- `standalone::client::Client` (`packages/cln/server/src/standalone/client.rs`, feature
  `"client"`) is the closest existing helper: calls `payme`, then `quote`, builds+signs
  a `ChequeBody`, `apply_locked`, calls `commit`. But it wraps exactly **one** `Channel`
  (field `gateway`, not a `Channels` map) and unconditionally sends
  `outbound: Some(...)` — correct for its own 2-hop client→gateway→merchant demo, wrong
  for Adaptor's direct one-hop case.
- **New code is required** in konduit-server (~30-50 lines, modeled closely on
  `standalone::client::Client::pay`): given a `Channels` map and a target payee key,
  look up the channel, quote, build/sign the cheque, `apply_locked`, call
  `channel.commit(&Request{inbound, outbound: None})`, `apply_secret` on success.

## Required changes (file by file)

**`packages/cln/server`** (only if closing the async-settlement gap below):

- `src/commits.rs`, `src/ctx.rs` — add retry/poll support for pending commits
  (`todos.md` already flags this: "a lock used once can never be retried").

**`packages/konduit/server`:**

- `Cargo.toml` — add `cln-server = { workspace = true, default-features = false, features = ["client"] }`.
  `Channel`/`Channels`/`wire::*`/`Signer`/`Receipt`/`Commits`/`Paymes` are feature-gate-free;
  feature `"client"` pulls in `standalone` (clap/toml/anyhow/env_logger/log/tokio — mostly
  already deps here) plus `reqwest`. The `"server"` feature (actix-web) must **not** be
  enabled — konduit-server has its own actix app.
- `src/args.rs` — author a new cln-equivalent `Args`/`Config` (no existing analog to
  `bln_client::cli`); needs signer key config + a list of `channel::Config` (one per
  known Merchant/payee).
- `src/server/data.rs` — replace `bln: Arc<dyn bln_client::Api>` with a signer +
  `Arc<cln_server::Channels>`; rewrite `bln_quote`/`bln_pay`/`align_commitments`; change
  `PayBody` to `{locked, payee: VerifyingKey, amount: u64, lock: Lock, timeout: Duration}`.
- `src/server/handlers.rs::pay()` — update to unpack the new `PayBody` shape.
- `src/admin/service.rs` — replace the `bln` field; `get_secrets()` has **no direct
  replacement** until the async-settlement gap is closed.
- `src/main.rs` — replace the `bln = bln_client::cli::Config::from_args(...)` block with
  construction of the cln signer/channels; update both `Data::new(...)` and
  `admin::Service::new(...)` call sites.

**`packages/konduit/tmp`:**

- `src/pay_body.rs` — replace `invoice: bln_sdk::types::Invoice` with the already-stubbed
  flat fields (`payee`, `amount`, lock, timeout), using `konduit_data` types.
- `src/quote_body.rs` — add a `Cln`/generalized variant; `payee()`'s `[u8; 33]` return
  type can't be shared across BLN/cln (different key type — see Risks).

**`packages/konduit/client`:**

- `src/adaptor.rs::quote/pay` — build the new `QuoteBody`/`PayBody` variants from
  `{payee, amount, lock, timeout}` instead of a `bln_sdk::types::Invoice`.

**`packages/konduit/wasm`:**

- `src/wasm/invoice.rs` — replace `Invoice::tryParse(bolt11_str)` with an HTTP call to
  the Merchant's public `payme` endpoint, plus new wasm-exposed types for
  `VerifyingKey`/`Duration` (the existing wasm `Lock` type may already be reusable, since
  cln's `Lock` is `konduit_data::Lock` — the same type Konduit's own cheques use).

## Non-code / deployment changes

- Per `docs/adrs/xx-cln.md`'s "Design" section, Merchant must run the same
  `konduit-server`/`cln-server` stack as Adaptor, with inbound `payme` exposed publicly.
  This is a deployment/config concern for whoever runs Merchant nodes, not a code change
  on Adaptor's side.
- Adaptor needs its own cln signing key (distinct from any key used on the Consumer-facing
  side) and a provisioned `channel::Config` (peer key, base URL, media type) per known
  Merchant — operational setup, not automatic discovery (cln has no network-wide routing
  like BLN/LND).

## Risks / gaps

1. **No async settlement path in cln-server (biggest blocker).** `Channel`'s wire
   surface is only `quote`/`commit`/`sync`; `Ctx::commit` records a lock in `Commits` on
   first attempt and hard-fails (`Error::NoRetries`) on any retry. A pending cln `commit`
   is currently unrecoverable — there is nothing analogous to `admin::Service::unlocks()`'s
   polling-for-late-preimage behavior. Needs either new cln-server protocol work (retry
   metadata + a reveal-by-lock lookup) or an explicit accepted regression vs. BLN.
2. **Scope ambiguity.** The ADR's own "Design" section implies Adaptor should expose
   `/ch/x/cln/quote`/`/commit` publicly end-to-end (a full protocol swap on the
   Consumer-facing side too), vs. the narrower reading used in this document ("just
   replace the outbound payment backend, keep Konduit's own existing wire protocol
   towards Consumers"). Needs explicit scope sign-off before implementation starts.
3. **Key type mismatch.** BLN payees are secp256k1 `[u8; 33]`; cln payees are
   `konduit_data::VerifyingKey` (Ed25519). Any `QuoteBody`/`PayBody` enum carrying both
   needs genuinely parallel code paths, not a shared accessor.
4. **Multi-merchant vs. single-gateway shape.** The reusable pay-helper must be written
   against `Channels` (multi-peer map), not `standalone::client::Client` (single-peer) —
   easy to introduce a routing bug (`outbound: None` vs `Some`) if copied too literally
   from the existing demo code.
5. **Collateral/backing not enforced.** `packages/cln/server/todos.md` flags
   `Inbound.backing` as configured but never enforced on the receiving side. If Merchant
   also runs cln-server, Konduit's outbound exposure to that Merchant is currently
   unbounded on the Merchant's own books — a cross-cutting risk if both ends of this
   integration are rolled out together.
6. **No existing CLI/config plumbing for cln** (naming conventions, env vars analogous to
   `BLN_MOCK`/`LND_BASE_URL`) — must be authored from scratch.

## Status

Proposed (assessment only — no code written as part of this document).

## Open questions

- Is the async-settlement gap (#1 above) a hard blocker for production use, or is an
  initial rollout acceptable with pending-forever as a known limitation?
- Which scope (#2 above) is this integration actually targeting — backend-only swap, or
  the ADR's fuller end-to-end protocol replacement?
- Who owns provisioning/rotation of Adaptor's cln signing key and per-Merchant channel
  config in deployment?
