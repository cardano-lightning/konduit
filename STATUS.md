# Status

Updated: 2026-12-08, branch `subbitify`. Focus now: a demo-ready `konduit-client` (plan,
progress and decisions in `proposal-client-demo.md`, untracked). Porting subbit's ideas: plan
and per-idea detail in `docs/notes/subbit-port-scope.md`.

**Client demo, waves 1–4 merged:**

- Wave 1 (`14505da`): channel out-ref kept; cache split into per-channel snapshots +
  `History`; client TOML is `[keys]`, required `wallet_key`, `[adaptors.<name>]`, `[state]`
  (no `tag`, no CBOR adaptor store); `init`, `adaptor list|add|del`; `sync` syncs every
  adaptor; `l1 open --tag`; `demo-invoice.sh`.
- Wave 2 (merges `c7d55aa`, `cc65bb7`, "merge lane L"): typed history (signed-off event set,
  seq, drain, prune); `Cache`/`History` serde both ways (json, toml round trips); every key in
  the keyring, `l1 open [--key] --tag [--adaptor]`, `--channel <keytag prefix>` on
  per-channel commands, L2 commands follow the channel's adaptor, `info` shows the wallet
  address; `write-client-config.sh` (`.env.consumer` → `.run/client/konduit-client.toml` +
  `secrets/consumer.sk`).
- Wave 3 (merges `609931c` T8, "merge T9"): state files by extension (`human` feature,
  `.json`/`.toml`/`.cbor`), `state dump`; `status` (wallet, adaptors, per channel L1/L2,
  whether the adaptor sees it, step estimate); `--channel tag:<hex>|tag:@text`. Tests 37 + 37
  - 11 pass, clippy clean; `status` checked live.
- Wave 4 (merges `6251fce` T10, `92ad1b7` T13): text output in ada and spans, one-line errors
  with hints (cln "No channel" blames the adaptor's onward route); json durations as `*_ms`
  integers. Scripts and the remote how-to on the new config; `write-client-config.sh` takes a
  role (`consumer`|`gateway`); `setup-remote-channels.sh` opens `@gateway-merchant` with the
  new CLI. Tests 37 + 46 + 11 pass, clippy and workspace check clean; scripts `bash -n` only.
- Next: wave 5 (T14 live demo run).

## Summary

The client/CLI/L1 refactor from `rails` is in, and live payments (cln and bln) passed on the
remote devnet. On top: strict ed25519, one tx crate with a sans-io queue, claims as
`konduit-claim`, layered config, version surfacing, and disciplined telemetry (logs).
All of it passed a live run on pc's devnet at `f1b0da0`, server claims and `l1 tx` included.

## Done

- `konduit-client` lib split from its CLI; JSON-by-default CLI output with output-contract
  tests. Cheque book tracking, so a lock is never reused for a different cheque. L1 channel
  owner decoupled from the fee/collateral wallet. Payment endpoint is `/commit`.
- Signature checks reject what the chain (libsodium) rejects: small-order `R` or key,
  non-canonical key (scope doc, "Progress", A).
- Every live tx path builds on the `tx2` queue (client L1, wasm, server claims); `konduit-prompt`
  became `konduit-client-cli l1 tx` (H).
- Claims in `konduit-claim`, a lib the server runs: pure decision, a queue that follows sent
  txs until they land or die, respond waits while the channel still backs the server (K, part).
- Config: `konduit-config` (TOML layers, env under each binary's prefix, `<name>_file`
  secrets) for server, client-cli, indexer; env values stay text, bytes are hex or `@text`.
  Hard-coded tx constants became config with defaults (B).
- Version: `konduit-build-info` gives `--version`/`-v` with the git hash, server `GET /health`,
  wasm `version()`. Devnet funding is a oneshot process.
- Telemetry, logs: `konduit-telemetry` (JSON off a tty, text on one), every call site on the
  conventions in `docs/design/38_telemetry.md`, two secret leaks fixed. Server `/metrics` on
  `telemetry.listen`, counters derived from event names (C, part).

## Verification

2026-12-08, smoke run of the merged client (`e01de63`) on pc's devnet, from `.run/client`:
`write-client-config.sh`, `info`, `l1 open --tag @smoke --adaptor gateway 10000000`, `l2 bln`
(300 sat, `demo-invoice.sh`), `l2 cln` to merchant, `l1 close`: all landed, both rails
squashed. cln needed a gateway→merchant `@gateway-merchant` channel first (opened with the new
CLI as the gateway). Findings folded into T9, T10, T13 (proposal, "Smoke run").

2026-12-07, after server metrics and index tracing, local (the wasm check is from the earlier
run; neither change touches wasm):

- `cargo test --workspace`: pass (ignored stay ignored).
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: clean.
- `cargo check` of `konduit-wasm` and `cardano-sdk` for `wasm32-unknown-unknown`: clean.
- `cargo-machete`: clean.

Live, pc's devnet at `f1b0da0`, client over the tunnels (detail: scope doc, "Progress"):

- `/health` on both shows `f1b0da0`; devnet logs text, coloured in the TUI.
- `setup-remote-channels.sh`, `test-l2-remote.sh` PASS (cln and bln).
- Server claims: subs land (after a server restart: the claimer had cached the pre-enactment
  cost model; devnet now orders the servers after it), respond after `l1 close`, `l1 step`
  ends; both channels. `l1 add` lands. `l1 tx`: Open, Close, Elapse land.
- Not reached: a claim tx that dies; `/metrics` (devnet sets no `telemetry.listen`).

Earlier, at `2dcdb7f`:

- `/health` on gateway and merchant; `fund-demo-wallets` funded consumer, gateway, merchant
  with 1000 ada each. No channels open.
- Earlier on the same day: `setup-remote-channels.sh` and `test-l2-remote.sh` PASS (cln and
  bln); live `l1 add` built by the queue landed.

## Remaining work

- Next: the client demo (`proposal-client-demo.md`, wave 5: T14 live).
- Devnet output in one line shape (scope doc "Backlog"; plan agreed; waits behind the demo).
- Backlog: replace `l1 step` with explicit per-step commands plus helpers on top (scope doc
  "Backlog"). `Session::give_up` (records `Dead`) has no caller until something uses `Waiter`.
- Re-read protocol parameters mid-lifecycle (claimer; scope doc "Backlog"). Until then a
  cost-model change on chain needs a server restart.
- Live: a claim tx that dies (needs a second node socket to race through, or isn't worth
  staging); `/metrics` once the devnet sets `telemetry.listen`.
- Metrics: wire `telemetry.listen` into the devnet and NixOS module; the indexer; `process_*`.
- Fake-adaptor tests for `l2::sync`, session orchestration and rail behaviour.
- Resolve or defer the wire/expiry behaviour in `docs/adrs/xx-wire.md` (expired but
  secret-known unlockeds can make the consumer's balance disagree with the adaptor's squash).
- Backlog: conformance can't check ed25519 edge cases until amaru-uplc ≥ 0.6 builds on stable.
- Backlog: rationalize admin (listeners, `admin.every`, `admin.*` events, `/admin/show` is
  `todo!()`; scope doc "Backlog"). Also the builder's `eprintln!`s.

## Concerns

- **Devnet on pc** (2026-12-08): consumer `@smoke` Responded (not stepped); gateway→merchant
  `@gateway-merchant` Opened (cln works); a stray gateway→merchant `@gw` Opened, which the
  server ignores (scope doc backlog "Server uses one configured channel per rail").
- **Saved state:** the wasm `Lockeds` format changed (now a `ChequeBook`); books saved by older
  builds won't load.
