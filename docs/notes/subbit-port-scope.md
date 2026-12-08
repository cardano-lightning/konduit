# Scope: porting subbit's shape into konduit

Status (2026-12-07): A and B done, H mostly, K and C in part. See "Progress".

**Decisions (2026-12-06):** konduit takes no dependency on any subbit crate. Floe integration
is postponed: ideas F and G, finding 6, Q1, and the conversion part of Q5 are parked. Which subbit aspects to port is still to be chosen; sections 2–3 are a menu, not a
plan.

Reference: `kompact-io/subbit-xyz`, branch `version-bumps` at `e7e4b7a` (public, cloned over https).
Paths prefixed `subbit:` are in that repo. Unprefixed paths are in konduit, branch `subbitify`
(= `rails` at `0fc63fb`). We port ideas, not code (see the `subbit-port` memory).

## 0. Findings that shape everything else

1. **Floe can't run on our devnet yet.** The remote devnet runs cardano-node plus kupo
   (`flake/heavy/testnet-processes.nix`, `flake/heavy/process-compose.nix:448-473`). Floe
   needs an amaru bootstrap snapshot to seed from, and submits only through amaru's submit API
   (floe `crates/server/src/main.rs`: `--seed`, `--amaru-submit-api` is required). Subbit runs
   against Kompact's hosted preprod Floe (`subbit:packages/floe/src/lib.rs`,
   `public_endpoint`), and its e2e uses preprod (`subbit:docs/design/canary.md`). So "replace
   cardano-connector with Floe" and "keep the remote devnet tests green" conflict, unless one of
   the options in Q1 is chosen.
2. **Floe serves no protocol parameters** (floe `README.md`, "TODO: Protocol params"). Subbit
   hardcodes them per network (`subbit:packages/tx/src/network_parameters.rs`,
   `ProtocolParameters::from(network)`). Our devnet changes its parameters at runtime
   (`flake/heavy/scripts/enact-plutusv3-cost-model.sh`), so konduit needs parameters from a file
   or config, not only a hardcoded table.
3. **Much of `note-floe-client-improvements.md` has already landed upstream.** `subbit-floe` is
   now 601 lines and its description says "Searching, sighting and typed rejections are
   floe-client's" (`subbit:packages/floe/Cargo.toml`, `subbit:packages/floe/src/lib.rs`).
   What's left in it: DTO → `cardano_sdk` conversion, rejection wording from non-Floe sources
   (CIP-30 wallets), channel parsing. Konduit's Floe helper would be about that size.
4. **Subbit depends on konduit's `cardano-sdk`** (`subbit:Cargo.toml:63`, git, `branch = "main"`).
   `rails` has changed `packages/cardano/sdk` (+746/−63 vs `origin/main`). Merging `rails` to
   `main` moves subbit's dependency too.
5. **Signature check is laxer than the chain's.** `konduit-core` verifies with cryptoxide
   (`packages/konduit/core/src/crypto.rs:20`). Subbit found that cryptoxide accepts signatures
   (e.g. `R` = identity) that Plutus's libsodium-style check rejects, so a provider can accept
   an IOU it can never claim. Subbit uses dalek `verify_strict` plus a canonical-key check
   (`subbit:docs/design/gate.md`, "Signature verification"). The same applies to an adaptor
   accepting cheques/squashes. Small fix, real funds at stake: do it first.
   **Done 2026-12-07** (`ae3f7d0`), but on cryptoxide rather than dalek; see "Progress".
6. **Dependency alignment for `floe-client`.** Floe pins `wasm-bindgen` exactly (subbit pins
   `=0.2.130` to match, `subbit:Cargo.toml:93-95`; konduit has `"0.2"`, `Cargo.toml:134`), uses
   `minicbor` 2.x (konduit 0.25; subbit bridges with a `minicbor_old`,
   `subbit:packages/tx/src/lib.rs`), and uses git `amaru-kernel` (konduit has crates.io
   `amaru-uplc = "0.3.0"`; subbit notes that mixing the two gives distinct types,
   `subbit:Cargo.toml:51-56`). Adding Floe means taking all three pins.

## 1. Concept map

| subbit                                                                                               | konduit counterpart                                                                                                                                                                                                                                                              | where subbit is ahead                                                                                                                                  |
| ---------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `floe-client` + `subbit-floe` (`packages/floe`)                                                      | `cardano-connector` trait (`packages/cardano/connector/src/connector.rs`) and 5 impls: `-client`, `-direct`, `-node`, `-kupo-node`, `-utxorpc`; plus `util/kupo-client`, `cardano/connector-server` (TS worker); server enum dispatch (`packages/konduit/server/src/cardano.rs`) | Deltas (`search_since`) not full snapshots; `sight` gives depth and spent-by; typed `Rejection`; one backend, with a wasm transport                    |
| `subbit-tx`: `Queue`, `Lifecycle`, `step`, `ops`, `accounting`                                       | `konduit-tx` (old) and `konduit-tx2` (`Want`/`Will`/`StagedTx`, `packages/konduit/tx2/src/staged_tx.rs`)                                                                                                                                                                         | One crate, not two; a sans-io `Lifecycle` owning every tx from staged to final (`subbit:docs/design/submit-lifecycle.md`); size back-off on `Oversize` |
| `subbit-wallet`: `Wallet` + `Classify`, `Embedded`, `Mule`, `drive`, `Store`                         | `cardano-wallet` (`Wallet`, `Embedded`, `Cip30`, `packages/cardano/wallet/src/wallet.rs`), `cardano-session` (`Waiter`, `Tip`, `SubmitVia`), `konduit-session`                                                                                                                   | Wallet errors classify as rejections; one `drive` loop with `Until::Idle`/`Deadline`. Konduit is ahead on CIP-30 and collateral                        |
| `subbit-index` (in-memory lineage over Floe, reorg margin, 503 rather than guess)                    | `packages/konduit/server/src/index.rs` (follows tip naively, `focuses` FIXME, no depth); `konduit-indexer` (kupo + sqlite, systemd timer, `flake/heavy/nixos/konduit-indexer.nix`, no workspace dependents)                                                                      | Lineage and mimics, rollbacks, finality depth, failure stance written down (`subbit:docs/design/index.md`)                                             |
| `subbit-index-client` (`Follower`), `index-dto-http`                                                 | none: the client rescans `utxos_at` (`packages/konduit/client/src/l1.rs`, `channels`)                                                                                                                                                                                            | Incremental sync with chain-sync style intersect; same follower native and wasm                                                                        |
| `subbit-console` `Ctx`: one engine, skins `ui::cli` and `ui::wasm` (`subbit:docs/design/console.md`) | `konduit-client` `Session` (`packages/konduit/client/src/session.rs`, already "fat context, thin methods") + `konduit-client-cli`; also `konduit-cli`, `konduit-prompt`, `konduit-session` CLI, `cardano-session` CLI, `cardano-wallet` CLI; `konduit-wasm`                      | One engine, so skins can't drift; wasm no-re-entrancy pattern (`*Begin` then async); sync in a Web Worker; persisted sync state                        |
| `packages/app` (Vue PWA, headless e2e)                                                               | `konduit-wasm` pkg, `packages/integration` (TS, vitest)                                                                                                                                                                                                                          | A real UI with an e2e against a mock Floe                                                                                                              |
| `subbit-stamp` (client-side L2, wasm, `StampSetup`)                                                  | `konduit-client` `l2.rs`, `book_keeper.rs`; `konduit-wasm` adaptor bindings                                                                                                                                                                                                      | Different protocol (IOU vs cheque/commit over rails). Idea worth taking: hand a key+tag to a client without handing it the wallet                      |
| `subbit-gate` (axum, redb with write-behind buffer, backing at `finality_depth`, `safe_to_settle`)   | `konduit-server` (actix, `db.rs` redb, `channel.rs`, `server/handlers.rs`, `server/data.rs`)                                                                                                                                                                                     | Backing chosen at finality depth from lineage; write buffer with explicit durability; inline spend path measured                                       |
| `gate-dto`, `gate-client`, `cost`                                                                    | `konduit-rail` (`packages/konduit/rail/src/lib.rs`), `bln-rail`, `cln-rail`, `server/margins.rs`                                                                                                                                                                                 | Different boundary (gated app vs payment rail). Nothing to port                                                                                        |
| `subbit-claim` (own process, `decide.rs`, metrics, drives `Lifecycle` with `Until::Deadline`)        | `server/admin/service.rs` (`claim`, `unlocks`, in-process `cron.rs`, fire-and-forget `submit` at line 238)                                                                                                                                                                       | Settlement runs apart from the hot path, and follows its txs to final                                                                                  |
| `subbit-config` (figment: TOML layers, env prefix, `<key>_file` secrets)                             | per-binary clap+env (`server/src/args.rs`, `server/src/cardano/args.rs` 388 lines, `cli/src/config`, `cli/src/env`)                                                                                                                                                              | One layering rule for every binary; secrets out of committed configs                                                                                   |
| `subbit-telemetry` (`init_tracing`, health/metrics routers), `build-info`                            | ad hoc `tracing_subscriber` in each `main.rs` (server, client-cli, session, prompt, wallet, cardano-session)                                                                                                                                                                     | Shared, JSON off-tty, `/health` and `/metrics`                                                                                                         |
| `subbit-conformance` (Aiken vs Rust)                                                                 | `konduit-conformance`                                                                                                                                                                                                                                                            | About level                                                                                                                                            |
| `canary` + `stack/` (base + scenario configs, preprod, VictoriaMetrics)                              | `flake/heavy` process-compose devnet, `scripts/setup-remote-channels.sh`, `scripts/test-l2-remote.sh`, `smoke-dual-rail.sh`                                                                                                                                                      | Lifecycle coverage incl. close/settle/end, load numbers (`subbit:results.md`). Konduit's devnet is ahead on being local and self-funding               |
| `deploy/`, `nix/nixos`, `subbit-gate-setup check`                                                    | `flake/heavy/nixos`, `Dockerfile`, `fly.toml`                                                                                                                                                                                                                                    | Config checking before start; one deploy path                                                                                                          |
| `examples/echo`                                                                                      | none                                                                                                                                                                                                                                                                             | A minimal integration to point people at                                                                                                               |
| `docs/` (ADRs, design, glossary, backlog)                                                            | `docs/` (ADRs, design, glossary, roadmap)                                                                                                                                                                                                                                        | Parity. `docs/design/33_cardano_connector.md` and `docs/adrs/03-cardano-connector-unification.md` go stale after step 4                                |

## 2. Ideas worth porting

| #   | idea                                                                                                                                                                                             | size | depends on                     |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---- | ------------------------------ |
| A   | ~~Strict ed25519 verify in `konduit-core` (finding 5)~~ done; conformance test blocked, see "Progress"                                                                                           | S    | none                           |
| B   | ~~Shared config layering (`_file` secrets, env prefix)~~ done, see "Progress"                                                                                                                    | S    | none                           |
| C   | Shared telemetry crate: logs done (see "Progress"); health/metrics on the server next                                                                                                            | S    | none                           |
| D   | Prune: drop crates nothing live uses (candidates in Q3)                                                                                                                                          | S    | Q3                             |
| E   | A konduit chain seam shaped like Floe's operations: live search, search since a point, `sight`, submit → `Rejection`, parameters from config. First impl over kupo + node                        | M    | Q1, Q2                         |
| F   | Floe impl of E (`floe-client` + a small `konduit-floe` for DTO conversion and channel parsing); dependency pins (finding 6)                                                                      | M    | E, Q1                          |
| G   | Retire `cardano-connector*`, `connector-server`, and `kupo-client` if E's devnet impl doesn't need it                                                                                            | S    | E, F, Q1                       |
| H   | ~~One tx crate~~ mostly done: `tx2` has a sans-io `Queue`; every live user moved off `konduit-tx` (only the abandoned `konduit-cli` keeps it). See "Progress"                                    | L    | none                           |
| I   | Sans-io `Lifecycle` in `tx2`; `drive` loop in `konduit-client` (the io side), with `Waiter` (kept over subbit's `Mule`); `Classify` on wallet errors                                             | L    | E (for `sight`/`Rejection`), H |
| J   | Channel lineage + incremental follower: replace `server/index.rs` scan and the client's rescan; backing at `finality_depth`; decide `konduit-indexer`'s fate                                     | L    | E (search since)               |
| K   | Claim out of process: `admin/service.rs` becomes a binary that drives `Lifecycle`                                                                                                                | M    | I, J                           |
| L   | One client engine: `konduit-client` `Session` as the only logic; CLI and wasm as skins. Consumer and adaptor alike: what's offered follows from the keys held. Retire `konduit-cli` once covered | L    | H, I, J, Q4                    |
| M   | Server write buffer with explicit durability on redb                                                                                                                                             | M    | none (measure first)           |
| N   | Canary-style lifecycle harness: add close/settle/end to the remote scripts (STATUS.md lists `l1 close`/`l1 step` as unverified)                                                                  | M    | I helps, not required          |

**Constraints (2026-12-07).** `tx2` is sans-io: no clock, no chain, no network; callers pass
`now` (as an `Interval`) and what they saw. The io loop (`drive`) is not in the wallet (subbit's
mistake) and not in the tx builder either: it lives with the io owners, `konduit-client` (and the
server's claims, later its own process). The `*-session` crates were a failed experiment, now
deleted.

Not porting: `cost`, `gate-dto`/`gate-client`, x402, `stamp`'s dialects (protocol-specific);
actix → axum (no gain on its own; revisit only if C's routers or B make it cheap).

## 3. Proposed order

Each step lands on its own with `cargo test --workspace`, the wasm check, and the two remote
scripts green.

1. ~~**A: strict verify.**~~ Done 2026-12-07.
2. **D: prune**, once Q3 is answered. Less to move in every later step.
3. **B, C: config and telemetry.** B done; C: logs done, health and metrics next.
4. **E: the chain seam, devnet impl first.** Move the kupo + node code behind a Floe-shaped
   interface; server, client, CLI and wasm switch to it. Remote tests stay on the devnet impl.
5. **F: Floe impl**, validated where Floe runs (Q1). Then **G**: delete the connectors.
6. **H: one tx crate.**
7. **I: Lifecycle and drive.** Client L1 ops and server claims follow txs to final.
8. **J: lineage and follower.** Server backings at depth; client sync becomes a delta.
9. **K: claim out of the server**, and **N: lifecycle harness** (close/settle/end on devnet).
10. **L: one client engine.** Last because it rests on H, I and J.
11. **M** whenever a server benchmark says it matters.

**Floe early and load-bearing: partly agree.** The _shape_ should come early: lineage (J),
the lifecycle (I) and claim (K) are all built on `search_since`, `sight` and `Rejection`, so
nothing else should be ported against the current `utxos_at` + `submit -> ()` trait. But Floe
_as the only backend_ can't come early while the green bar is a cardano-node + kupo devnet
(finding 1) that changes parameters at runtime (finding 2). Hence step 4 before step 5: a seam
with a devnet impl, then Floe behind it. This matches keeping some abstraction for a non-amaru
backend (memory `subbit-port`), but makes it Floe's shape rather than today's connector.

## 4. Open questions and decisions for you

1. **Where does Floe run for testing?** (a) Add amaru + Floe to the devnet (does amaru follow
   a custom-magic devnet, and can Floe seed without a snapshot, including genesis utxos?);
   (b) keep a devnet backend behind the seam indefinitely and test Floe on preprod;
   (c) move the green bar to preprod with hosted Floe and keep the devnet only for LN rails.
   Step 5 depends on this.
2. **Protocol parameters.** Hardcoded per network like subbit, plus a file override for the
   devnet? Or ask the Floe team for a pparams endpoint?
3. **What can be deleted?** Done: `konduit-prompt`, `konduit-session`, `cardano-session`
   (2026-12-07). Abandoned, kept until `konduit-client` covers them: `konduit-cli`, `konduit-tx`.
   Candidates: `konduit-indexer`, `cardano-connector-utxorpc`,
   `-direct` (Blockfrost), `-client` + `connector-server` once wasm reaches Floe over http-json,
   Which of these does anyone outside this repo use?
4. **One engine, which skins?** Is the CLI plus `konduit-wasm` the full set, or is a web app
   (like subbit's `packages/app`) in scope? `packages/integration` depends on
   `@konduit/konduit-consumer`: who owns that?
5. **`cardano-sdk` and `main`.** Subbit and its Floe conversion follow konduit `main`'s
   `cardano-sdk`. Do `rails`' sdk changes merge to `main` before this work, and does a
   Floe ↔ `cardano-sdk` conversion belong in konduit (which owns the sdk) rather than in each
   consumer? (Not merging code across repos: deciding where konduit's own copy lives.)
6. **Claim as its own process (K)?** Subbit splits it so settlement survives gate restarts and
   stays off the hot path. Konduit's admin also handles unlocks/secrets with rails: same split?
   Decided 2026-12-07: claims are a lib (`konduit-claim`) the server runs for now, its own process
   later. Unlocks are a separate process too, in a later pass.
7. **Separate index service or in-process?** Subbit runs `subbit-index` as a service the gate
   and console pull from, or in-process in Floe mode. Konduit has one server plus an unused
   indexer. Pick one before J.
8. **Finality depth** for backings and for "final": subbit defaults to 1. What does an adaptor
   accept, given cheques are exposure?

## 5. Progress

### A: strict ed25519 verify (2026-12-07, `ae3f7d0`)

**The gap, reproduced.** A consumer who knows their secret scalar `a` forges
`sig = (R = identity, s = H(R‖A‖M)·a)`. A small-order key `A = identity` with `(R = identity, s = 0)`
verifies for every message. Verifier results (seed `0x42`×32, msg `konduit`; standalone check, not kept):

| verifier                                                  | honest | forged R | small-order A |
| --------------------------------------------------------- | ------ | -------- | ------------- |
| cryptoxide 0.4.4 (pallas, amaru-uplc 0.3)                 | accept | accept   | accept        |
| cryptoxide 0.5.1 (old `konduit-core`)                     | accept | accept   | accept        |
| amaru-uplc 0.3.0 `verifyEd25519Signature`                 | accept | accept   | accept        |
| ed25519-dalek 3 `verify`                                  | accept | accept   | accept        |
| ed25519-dalek 3 `verify_strict`                           | accept | reject   | reject        |
| libsodium 1.0.22 `crypto_sign_verify_detached` (the node) | accept | reject   | reject        |

cryptoxide 0.5.1 already rejects a non-canonical `s`.

**The fix: stay on cryptoxide, not dalek.** Unlike subbit (`subbit:packages/core/src/crypto.rs`, dalek
`verify_strict` + canonical-key check). Reasons: cryptoxide stays in every binary anyway (via
`cardano-sdk`: pallas 0.4.4, uplc 0.6.8), so dalek would add a crate rather than replace one. And
libsodium's extra checks are byte-level, so they can be copied directly. `VerifyingKey::verify`
(`packages/konduit/core/src/crypto.rs`) runs libsodium's pre-checks (`sign/ed25519/ref10/open.c`),
then `cryptoxide::ed25519::verify`:

- `R` is not small order (`ge25519_has_small_order`, its 7-encoding blacklist, sign bit ignored);
- the key is canonical (`ge25519_is_canonical`, y < p) and not small order.

`VerifyingKey::is_sound()` checks once per channel. The server skips backings whose consumer key is
not sound (`packages/konduit/server/src/index.rs`, `backings`). Tests in `crypto.rs` pin the vectors
above.

**Conformance blind spot (open).** `konduit-conformance` evaluates the Aiken code with amaru-uplc 0.3.0,
whose ed25519 builtin is cryptoxide 0.4.4. That's as lax as the old `konduit-core`, so conformance
can't show agreement with the chain on these cases. amaru-uplc 0.6.0 fixes it (dalek `verify_strict`,
`src/machine/runtime.rs`, plus a regression test). But it is published from `pragma-org/amaru`, which
builds on nightly, and it unconditionally enables bumpalo's `allocator_api`, so it fails on our
stable toolchain. `pragma-org/uplc` main is 0.4.0, still on cryptoxide. There is no 0.5. Options:
(1) move conformance out of the workspace onto amaru's nightly; (2) ask amaru to put
`allocator_api` behind a feature, then bump; (3) stay on 0.3.0 meanwhile. Backlogged 2026-12-07 (see "Backlog").

### Tooling (2026-12-07, `8e56100`)

- treefmt formats only (aiken, alejandra, prettier, rustfmt, taplo); clippy is not a treefmt program.
- clippy is a git-hooks.nix hook, using `config.rust-project.toolchain` for cargo and clippy via
  `packageOverrides` (replaces the old `my-clippy`). The flake is the source of truth. CI's clippy
  flags (`--workspace --all-targets -D warnings`) differ from the hook's (`--all-features`), knowingly.
- CI cargo-machete bumped v0.7.0 → v0.9.2 to match nixpkgs. The machete hook fires on `.rs` and `.toml`
  changes (`e7367ef`). git-hooks.nix has no built-in machete hook (checked the pin and master), so
  it stays custom.
- `nix build .#checks.x86_64-linux.treefmt` fails on 3 `.ts` files and 1 `.md` file prettier would
  reformat. This predates the change.

### H: one tx crate, sans-io queue (2026-12-07, `2a0cfbe`..`81b5981`)

- **`tx2` is clock-free** (`2a0cfbe`). `Interval::n_mins` read the wall clock; now
  `Interval::around(now, before, after)`, and the caller reads the clock. `web-time` is gone from
  `tx2`. Its `serde` feature now enables serde in `konduit-core` and `cardano-sdk`: it didn't build
  on its own before.
- **`tx2::Queue`** (`70f396a`), ideas from subbit's queue, not its code: a replaceable chain view;
  wants staged by utxo or by keytag (`Ref`), checked at once except for time bounds; `pick` under an
  `Interval` in priority order (respond and unlock first: their deadlines are the adaptor's money)
  until the size budget is full; `build` checks the real signed size and backs off; built batches
  in flight until `finalize` or `rollback`. Left out for now: fuel top-ups, ExUnits shrinking, the
  `Lifecycle` (idea I). `tx2::claim` was the adaptor's claim policy (min single, min total, a
  respond always goes; now `konduit-claim::decide`); `tx2::plain` deploys the reference script and sends value. Tests build an
  `Add` and a claimed `Sub` against the real validator.
- **Moved onto the queue** (`0d9afa8`): the client's L1 (open, add, close, step), wasm, the
  server's claims and channel index, the connector-node live test. The client reads the clock with
  `web-time`, so the browser build doesn't panic. `konduit-core` gained `Signature`/`SigningKey`
  conversions to and from `cardano-sdk`, replacing `konduit-tx`'s helpers.
- **`konduit-prompt` is now `konduit-client-cli l1 tx`** (`81b5981`): stage interactively on any
  channel a keyring key is party to, as consumer or adaptor; only steps whose signer we hold are
  offered; keys by label; receipts from a file. On the library side: `Session::stage` (a queue over
  our channels) and `Session::submit` (build, sign with wallet and keyring, submit). `Waiter` moved
  to `konduit-client::waiter`. Deleted: `konduit-prompt`, `konduit-session`, `cardano-session`,
  `StagedTx`.
- **Abandoned, kept:** `konduit-cli` (still runs the devnet bootstrap: `admin show config`,
  `admin tx deploy`, `admin show tip`) and `konduit-tx`, its only user. Delete both once
  `konduit-client` covers those.
- Validity windows: client and server claims both use ±30 s (the devnet's ledger horizon). The old
  `execute` used ±300 slots. See the backlog on hard-coded constants.

### K, first part: `konduit-claim` (2026-12-07, `adef74d`)

Ideas from `subbit-claim`, not its code. A lib the server runs; its own process later. Unlocks
stay in the server's admin until their own pass (also a separate process).

- **`decide`** (pure): `tx2::claim` moved here. A `Respond` is mandatory, but waits while the
  channel is still `live` (it backs the server, so the receipt may still grow) until less than
  `panic_respond` is left of the close period. That's subbit's `panic_settle`, keyed on konduit's
  own signal: the server's db drops a channel's backing once the index sees it closed, and then
  the respond goes at once. Economic claims (`Sub`, `Unlock`) need `min_single` each and
  `min_total` together, but ride along whenever a respond goes anyway (unlike subbit: the fee is
  paid). Returns a `Decision` (claims, `held` below the total, responds `waiting`), not an error.
- **`state::State`** (sans-io): the queue kept across ticks. Each tick reconciles sent txs
  (all inputs gone from view: landed, `finalize`; still in view past the window plus `grace`:
  dead, `rollback`), then runs `decide` over channels no sent tx spends, replacing what was
  staged (the decision is fresh every tick), then picks, skipping inputs and fuel of sent txs,
  and builds. `rejected` rolls back a tx whose submit failed.
- **`claimer::Claimer<C: CardanoConnector>`** (io): finds the reference script at the host
  address, reads the validator's utxos, the wallet's and the clock, ticks, signs, submits.
  Receipts and liveness come from the caller (the server's db).
- **Server**: `admin::Service` holds the `Claimer` behind a mutex and logs the tick's report;
  the `InsufficientTotalGain` downcast in `main.rs` is gone. New setting `admin.panic_respond`
  (default 1 h; the default close period is 24 h, the admin tick 10 min).
- `tx2` exposes its test fixtures behind a `fixtures` feature, for `konduit-claim`'s tests.
- Not live-tested: pc runs its own server build. Left for later: metrics, in-flight across
  restarts (lost on restart: the next view shows what landed, so at worst a tick decides again),
  sighting by tx rather than by inputs (needs Floe), its own process.

### B: config, and build info (2026-12-07, `f4afec9`..`081410c`)

Ideas from `subbit-config` and `subbit-build-info`, written fresh. A clean break: every old env
name is gone (`KONDUIT_SIGNING_KEY`, `ADMIN_EVERY`, `FX_*`, `KONDUIT_CLN_CONFIG_PATH`, ...),
and so are `dotenvy` and the clap `env =` args (whose cascade never worked).

- **`konduit-config`** (`packages/util/config`): `Sources { files, env_prefix }`; TOML layers in
  order, then env under the binary's prefix, `__` between nested keys. Any `<name>_file` key, at
  any depth, in any layer, is read into `<name>` (relative to its TOML, or the cwd for env; both
  in one layer is an error). `template` (secrets as `_file` refs), `key` (feature `keygen`: 0600
  hex key files), clap `Args` (repeatable `--config`, a default file used if present), and a
  humantime `duration` serde helper (konduit's own addition). Since `b2e0a25`: env values stay
  text (figment's `Env` read `0097` as 97); fields wanting numbers or bools get them via
  `extract_lossy`, and numbers inside internally tagged enums (`network_magic`, BLN `min_cltv`,
  `max_cache_size`, fixed fx rates) use `konduit_config::num`. Bytes (`konduit_config::bytes`,
  the client `tag`) are hex, or UTF-8 text after `@`: `tag = "@consumer-gateway"`. The crate
  is generic: nothing konduit in it (`edbeba2`); fx-client takes it only with feature `config`.
- **`konduit-build-info`** (`packages/util/build-info`): `emit()` for `build.rs` sets
  `GIT_HASH` (env, else `git describe --dirty`); `version!()` = `<version> (<hash>)`, every
  binary's `--version`. The flake passes `GIT_HASH = self.shortRev or dirtyShortRev`.
- **konduit-server**: `konduit-server [--config F]... serve`, `KONDUIT_SERVER_`, default
  `konduit-server.toml`. One serde `Config` (`server/src/config.rs`): `signing_key`,
  `host_address`, `listen`, `terms`, `cardano` (tagged by `backend`), `db`, `admin`, `tx`,
  `fx` (tagged by `source`), optional `cln` (the rail config, inline: its `signer.key_file`
  works) and `bln` (tagged by `backend`; `macaroon_file`, `tls_certificate_file`, `rune_file`).
  `args.rs`, `env.rs`, `common`, every per-module `Args` deleted; backend checks became serde.
- **konduit-client-cli**: `KONDUIT_CLIENT_`, default `konduit-client.toml`: keys, `tag`,
  `server_url`, `ref_script_host`, `cardano` (as the server's; `network_magic` for node
  backends), `store`, `l1.window`, `tx`. Flags left: `--config`, `--yes`, `--fmt`.
- **konduit-indexer**: `KONDUIT_INDEXER_`: `kupo_url`, `db.{path,in_memory}`, `max_retries`.
- **Constants** (the backlog item): `tx2::BuildConfig { max_tx_size, fee_buffer, retries }` is
  serde with defaults and takes the protocol `max_tx_size` (the pick budget is
  `BuildConfig::budget`); `FEE_BUFFER`, `MAX_TX_SIZE`, claim's `DEFAULT_WINDOW`/`GRACE` and the
  client's `WINDOW_SECS` are gone: defaults live in the config types (server `admin.window`,
  `admin.grace`, `tx`; client `l1.window`, `tx`; lib `l1::Tuning`). BLN's `min_cltv` (84) and
  cache size (1000) became `bln` fields. Left: `MIN_ADA_BUFFER` (the min-utxo rule, not config);
  reading `max_tx_size` from the chain (`ProtocolParameters` lacks it; connector change).
- **Devnet**: `cln-demo-configs` writes `secrets/<role>.key`, each server's `<role>.toml` as a
  `[cln]` layer (signer by `key_file`), and `konduit-client.toml` (not `consumer.env`);
  `publish-reference-script` writes a `konduit-host.toml` layer; each server writes its own
  layer (it no longer reads the repo `.env`: fee 1441 and min 1/1 are kept explicitly). BLN from
  `.env.bln` maps onto `KONDUIT_SERVER_BLN__*`. Scripts use `--config` or `KONDUIT_CLIENT_*`;
  `test-l2-remote.sh` still accepts an older `consumer.env`. NixOS: `services.konduit-server`
  takes `settings` (a TOML layer), `configFiles`, `environmentFile`; Dockerfile and `fly.toml`
  follow.
- Removed the `build.rs` rust-analyzer feature trick (bln-client, konduit-client): it never worked.
- Not done, as subbit has: a setup binary (walkthrough writing base configs and keys, `check`
  across services). Not live-tested.

### Version, devnet funding (2026-12-07, `420349b`..`11e6a3e`)

- `<version> (<git hash>)` from `konduit-build-info` is `--version`, `-v`, `-V` in the server,
  indexer and client-cli, `GET /health` on the server (`{"version"}`; the devnet readiness probe
  uses it), and wasm `version()`. The abandoned `konduit-cli` and the util CLIs are left as
  they are.
- `fund-demo-wallets` (devnet oneshot, after `publish-reference-script`; re-fire with
  `process-compose process start fund-demo-wallets`): one faucet tx tops up every wallet below
  `WALLET_MIN_LOVELACE`. Live-verified on pc: 1000 ada each to consumer, gateway, merchant.

### C, first part: telemetry conventions and `konduit-telemetry` (2026-12-07)

Conventions and field vocabulary: `docs/design/38_telemetry.md`.

- **`konduit-telemetry`** (`packages/util/telemetry`, generic): `init(default_filter)` to
  stderr; JSON off a tty, text on one, `LOG_FORMAT` overrides; colour by tty or `FORCE_COLOR`,
  never with `NO_COLOR`. Fields typed, in written order; nothing parsed back out of strings.
  `log` records from dependencies keep their target.
- **Call sites**: server, cln-rail, client lib, client-cli, wasm, cardano-sdk. Messages are
  event names; spans per request, tick and command; `#[instrument(skip_all)]`. The server's
  actix `Logger` is replaced by a `server.request` span and a debug `server.responded`; failed
  requests logged once (5xx error, 4xx debug). `env_logger` gone from the workspace.
- **Leaks fixed**: the revealed preimage (`server/data.rs`); `SigningKey` Debug is `<redacted>`.
- cardano-sdk's tx dump goes to `TX_DUMP_DIR` (default the working directory).
- Devnet servers log text, coloured under the process-compose TUI.
- No lint script: a convention checker was written, then dropped as overkill.
- **Metrics** (step 3): `konduit_telemetry::metrics` counts events by name under its own
  filter; the server serves `GET /metrics` on `telemetry.listen` (unset: off). No
  `/health/ready` (dropped). Not done: devnet/NixOS wiring, the indexer, `process_*` beyond
  start time. Devnet change not run on pc.
- **Index tracing**: `index.sync` span and `index.synced` (`utxos`, `channels`, `backings`)
  are the index's own; info `index.backing_gained`/`_lost`, debug `_changed`, `mimics_seen`,
  and why one of our channels is no backing (`unsound_key`, `short_close_period`, `long_tag`).

### Live test on pc's devnet (2026-12-07, at `f1b0da0`)

Client here over the tunnels; servers on pc. Every step passed except as noted.

- `/health` on both: `0.0.0 (f1b0da0)`. Devnet logs: text, coloured in the TUI (checked on pc).
- `setup-remote-channels.sh`: both channels opened, null squashed. `test-l2-remote.sh` PASS
  (cln 1000 → 3,882 debited, bln 1,000,000 → 1,001,441; locks match). Fix: its expected
  debit now reads each hop's fee from `/info` (it assumed 10,000; the devnet charges 1441).
- **Server claims failed first**: every sub `OutOfExError` at ~1.8e11 mem. The servers start
  before `enact-plutusv3-cost-model` finishes and `Claimer::new` reads the protocol
  parameters once, so they evaluated with the 251-entry genesis model (uplc prices missing
  builtins at 3e10). The chain's parameters were fine (350-entry model, mainnet ex-unit
  limits). A server restart fixed it; the devnet now starts servers after the enactment, and
  re-reading parameters is in "Backlog".
- After the restart: gateway and merchant subs landed for the exact receipt amounts, and a
  later payment was subbed within 15 s. `l1 close` (consumer) → gateway responded within
  ~10 s → `l1 step` ended the channel. Same on gateway→merchant (gateway closes, merchant
  responds, gateway steps). `l1 add` landed.
- `l1 tx` (driven under a pty): Open, Close, Elapse on a scratch channel, all landed. Elapse
  is buildable only ~close_period + 2×30 s after the close (close upper bound + window lower).
- Not reached: a claim tx that dies (the node refuses conflicts at submit, as everything
  submits through bft1); `/metrics` (`telemetry.listen` not set in the devnet).
- Found: `GET /admin/show` is `todo!()` (panics a worker); a direct cln payment to the
  merchant is `422 unroutable: not a peer` (a server's own invoice is reached via a peer);
  the builder `eprintln!`s around telemetry. In "Backlog".

## 6. Backlog

- **Times as plain ms in json** (2026-12-08, user: the `{secs, nanos}` quirk was a
  mistake; not fixing now). `core::Duration`'s serde writes `{secs, nanos}` (std's derive), so
  `close_period`, `time_margin` and every other `Duration` reach json/toml that way: server
  `/info` (via `l2-dto`), the client's cached `/info`, history `at`, snapshot `seen_at`.
  Convention: a time number is ms unless stated otherwise, so a `Duration` serializes as a
  plain integer ms with **no** `_ms` suffix. Fix at the type (one serde impl, CBOR is already
  ms), not per field; it changes the server wire (ask then). Undo the half-baked T10 rename in
  `konduit-client-cli` `output.rs` (`<name>_ms`, `relative_timeout_ms`) at the same time; a
  `_ms` name may still make sense at some boundary, decide then.
- **amaru-uplc ≥ 0.6 for conformance** (2026-12-07). Stay on 0.3.0. Bump once amaru-uplc builds on
  stable, e.g. if amaru puts bumpalo's `allocator_api` behind a feature. Until then conformance can't
  check the ed25519 edge cases (see "Progress", A).
- **`max_tx_size` from the chain** (2026-12-07). Config with a default since B; `cardano-sdk`'s
  `ProtocolParameters` doesn't expose it, and reading it means touching every connector.
- **Rationalize admin** (2026-12-07). Inconsistencies found while adding metrics:
  `/admin/show` is on the public listener (under a "trusted sources only" comment) while
  `/metrics` has its own (`telemetry.listen`), so the two probably belong on one private
  `admin` listener; top-level `listen` vs `telemetry.listen`; `admin.every` drives both the
  index sync and the admin tick; the `admin.*` events use an area the design doc doesn't
  list, and the admin loop has no span; `claim.tick`/`unlock.tick` spans are info, other tick
  spans debug; `cln.sync_failed` and `claim.refused` log errors without `{:#}`. Also
  `GET /admin/show` is a `todo!()`: a request panics a worker (seen live 2026-12-07).
- **`cardano-sdk` builder writes to stderr** (2026-12-07, seen live). On a failed evaluation
  `builder.rs` `eprintln!`s the error (which the caller then logs again, as
  `admin.tick_failed`) and "Dump tx skipped. Set RUST_LOG=info to enable", outside telemetry.
  Should be a `tracing` event, or nothing (the error is returned).
- **(Re)source protocol parameters mid-lifecycle** (2026-12-07, accepted; confirmed live: a
  server restart fixed it). Anything long-lived that holds them should refresh. `Claimer::new` reads them
  once; a cost-model change on chain (governance, or the devnet's enactment ~7 min after
  start) leaves the server evaluating with the old model: every sub went `OutOfExError` at
  ~1.8e11 mem (uplc's placeholder price for builtins the model lacks). The devnet now starts
  the servers after `enact-plutusv3-cost-model`; the real fix is a re-read per tick or epoch.
- **kupo-indexer output not pretty on pc** (2026-12-07). In pc's process-compose TUI the
  `kupo-indexer` process is raw kupo JSON at Debug, hard to read beside our text logs. The
  plan below only drops it to Info and leaves the JSON; making it readable (filter or
  reformat) is open.
- **Devnet output, one line shape** (2026-12-07, next up). The process-compose processes print
  four shapes beside our `HH:MM:SS.mmm LEVEL event k=v`: cargo build output (every server
  start, and every 10s from the scheduled `cargo run` indexer), `set -x` traces, kupo JSON
  (`kupo-indexer` at Debug), and ad-hoc script prose. Plan: (1) one `build-konduit` oneshot
  into one target dir (replaces `cargo-target-{server,indexer,cli,cln-demo}`), processes run
  the binaries; (2) top-level `log_configuration` `no_metadata`, `no_color`,
  `flush_each_line`, so `.run/*.log` match the TUI (check the field names against pc's
  process-compose); (3) a shared shell `log` helper emitting our shape (colour under
  `KONDUIT_PC_TUI`), `set -x` only with `DEVNET_TRACE=1`, `cardano-cli` output silenced in
  favour of a logged txid; needs approval of a `devnet.*` area (e.g. `devnet.wallet_funded`,
  `devnet.script_published`, `devnet.cost_model_enacted`, `devnet.tx_submitted`) and the
  design doc's table; (4) `kupo-indexer` to Info, its JSON left alone; (5) later, code: the
  indexer as a daemon (`index --every`) on `konduit-telemetry` with `index.*` events.
- **Replace the esoteric `l1 step`** (2026-12-08). `konduit-client-cli l1 step` (and
  `Session::step`) "settles whatever the chain already allows" on every channel of one key:
  the user can't see or choose what it will do, it takes no `--key`/`--channel` (errors with
  several keys), and `l1 open|add|close` also step everything else as a side effect. Instead:
  explicit commands, one per step the consumer can take (e.g. after `close`, the step that
  takes funds back once the close period ends), each on `--channel`, doing only that; then
  ergonomic helpers on top (e.g. a `settle`/"do what's due" that lists what it will run, or a
  `status` hint naming the next command). Decide whether open/add/close keep the piggy-back
  stepping. Name the commands after the protocol steps in `konduit_tx2::Channel` (not
  invented here); CLI surface needs the user's sign-off.
- **Server uses one configured channel per rail** (2026-12-08, seen live). The gateway's cln
  rail pays the merchant only over the channel whose tag is in its config
  (`tag = "gateway-merchant"`). Any other channel the gateway's key holds at that adaptor (a
  wrong tag, a second channel) is ignored: never paid from, topped up, closed or reported, so
  its funds sit idle until someone closes it by hand with the client. Seen with a stray `@gw`
  channel on pc's devnet (still open). Fix: the server finds its channels at the payee's
  adaptor by key, picks one with room, and reports (or closes) the rest; or at least logs
  channels it ignores. Server behaviour: needs the user's sign-off.
