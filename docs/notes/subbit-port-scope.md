# Scope: porting subbit's shape into konduit

Status: scoping, plus idea A done (`ae3f7d0`, 2026-12-07). See "Progress" at the end.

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

| #   | idea                                                                                                                                                                      | size | depends on                     |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---- | ------------------------------ |
| A   | ~~Strict ed25519 verify in `konduit-core` (finding 5)~~ done; conformance test blocked, see "Progress"                                                                    | S    | none                           |
| B   | Shared config layering (`_file` secrets, env prefix) for server and client CLI                                                                                            | S    | none                           |
| C   | Shared telemetry crate: one `init_tracing`, health/metrics on the server                                                                                                  | S    | none                           |
| D   | Prune: drop crates nothing live uses (candidates in Q3)                                                                                                                   | S    | Q3                             |
| E   | A konduit chain seam shaped like Floe's operations: live search, search since a point, `sight`, submit → `Rejection`, parameters from config. First impl over kupo + node | M    | Q1, Q2                         |
| F   | Floe impl of E (`floe-client` + a small `konduit-floe` for DTO conversion and channel parsing); dependency pins (finding 6)                                               | M    | E, Q1                          |
| G   | Retire `cardano-connector*`, `connector-server`, and `kupo-client` if E's devnet impl doesn't need it                                                                     | S    | E, F, Q1                       |
| H   | One tx crate: finish moving `konduit-tx` users to `tx2`, then grow `tx2`'s `StagedTx` into a `Queue`                                                                      | L    | none (easier after D)          |
| I   | Sans-io `Lifecycle` + `drive` loop; `Classify` on wallet errors; drop `cardano-session`'s `Waiter`                                                                        | L    | E (for `sight`/`Rejection`), H |
| J   | Channel lineage + incremental follower: replace `server/index.rs` scan and the client's rescan; backing at `finality_depth`; decide `konduit-indexer`'s fate              | L    | E (search since)               |
| K   | Claim out of process: `admin/service.rs` becomes a binary that drives `Lifecycle`                                                                                         | M    | I, J                           |
| L   | One client engine: `konduit-client` `Session` as the only logic; CLI and wasm as skins; retire the duplicate CLIs                                                         | L    | H, I, J, Q4                    |
| M   | Server write buffer with explicit durability on redb                                                                                                                      | M    | none (measure first)           |
| N   | Canary-style lifecycle harness: add close/settle/end to the remote scripts (STATUS.md lists `l1 close`/`l1 step` as unverified)                                           | M    | I helps, not required          |

Not porting: `cost`, `gate-dto`/`gate-client`, x402, `stamp`'s dialects (protocol-specific);
actix → axum (no gain on its own; revisit only if C's routers or B make it cheap).

## 3. Proposed order

Each step lands on its own with `cargo test --workspace`, the wasm check, and the two remote
scripts green.

1. ~~**A: strict verify.**~~ Done 2026-12-07.
2. **D: prune**, once Q3 is answered. Less to move in every later step.
3. **B, C: config and telemetry.** Independent, low risk, and every later binary uses them.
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
3. **What can be deleted?** Candidates: `konduit-cli` (vs `konduit-client-cli`), `konduit-prompt`,
   `konduit-session`, `cardano-session`, `konduit-indexer`, `cardano-connector-utxorpc`,
   `-direct` (Blockfrost), `-client` + `connector-server` once wasm reaches Floe over http-json,
   `konduit-tx` once H is done. Which of these does anyone outside this repo use?
4. **One engine, which skins?** Is the CLI plus `konduit-wasm` the full set, or is a web app
   (like subbit's `packages/app`) in scope? `packages/integration` depends on
   `@konduit/konduit-consumer`: who owns that?
5. **`cardano-sdk` and `main`.** Subbit and its Floe conversion follow konduit `main`'s
   `cardano-sdk`. Do `rails`' sdk changes merge to `main` before this work, and does a
   Floe ↔ `cardano-sdk` conversion belong in konduit (which owns the sdk) rather than in each
   consumer? (Not merging code across repos: deciding where konduit's own copy lives.)
6. **Claim as its own process (K)?** Subbit splits it so settlement survives gate restarts and
   stays off the hot path. Konduit's admin also handles unlocks/secrets with rails: same split?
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

## 6. Backlog

- **amaru-uplc ≥ 0.6 for conformance** (2026-12-07). Stay on 0.3.0. Bump once amaru-uplc builds on
  stable, e.g. if amaru puts bumpalo's `allocator_api` behind a feature. Until then conformance can't
  check the ed25519 edge cases (see "Progress", A).
