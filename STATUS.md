# Status

Updated: 2026-12-07, branch `subbitify` (porting subbit's ideas; plan and per-idea detail in
`docs/notes/subbit-port-scope.md`).

## Summary

The client/CLI/L1 refactor from `rails` is in, and live payments (cln and bln) passed on the
remote devnet. On top: strict ed25519, one tx crate with a sans-io queue, claims as
`konduit-claim`, layered config, version surfacing, and disciplined telemetry (logs). Server
claims, `l1 close`/`step` and the config/telemetry devnet changes are not yet live-tested.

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

2026-12-07, after server metrics and index tracing, local (the wasm check is from the earlier
run; neither change touches wasm):

- `cargo test --workspace`: pass (ignored stay ignored).
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: clean.
- `cargo check` of `konduit-wasm` and `cardano-sdk` for `wasm32-unknown-unknown`: clean.
- `cargo-machete`: clean.

Last live run, pc's devnet at `2dcdb7f` (before config-as-text and telemetry):

- `/health` on gateway and merchant; `fund-demo-wallets` funded consumer, gateway, merchant
  with 1000 ada each. No channels open.
- Earlier on the same day: `setup-remote-channels.sh` and `test-l2-remote.sh` PASS (cln and
  bln); live `l1 add` built by the queue landed.

## Remaining work

- Next session: live-test against pc (prompt in `HANDOFF.md`). pc runs this branch (needs
  everything after `2dcdb7f`); then open channels and pay
  (`setup-remote-channels.sh`, `test-l2-remote.sh`). Ask before opening channels.
- Live-test the server's claims: a sub, a respond after close, a tx that dies. Also `l1 close`,
  `l1 step`, `l1 tx`.
- Check the devnet log output on pc: text, coloured in the TUI.
- Metrics: wire `telemetry.listen` into the devnet and NixOS module; the indexer; `process_*`.
- Fake-adaptor tests for `l2::sync`, session orchestration and rail behaviour.
- Resolve or defer the wire/expiry behaviour in `docs/adrs/xx-wire.md` (expired but
  secret-known unlockeds can make the consumer's balance disagree with the adaptor's squash).
- Backlog: conformance can't check ed25519 edge cases until amaru-uplc ≥ 0.6 builds on stable.
- Backlog: rationalize admin (listeners, `admin.every`, `admin.*` events; scope doc "Backlog").

## Concerns

- **Uncommitted:** server metrics, index tracing and these doc updates. pc needs them committed
  and pushed before it can run them.
- **Saved state:** the wasm `Lockeds` format changed (now a `ChequeBook`); books saved by older
  builds won't load.
