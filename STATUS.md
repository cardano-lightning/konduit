# Status

Assessment date: 2026-12-03

## Summary

Substantial implementation is in progress on branch `rails`, but the changes are
not yet ready to consider complete or fully integration-tested. The working tree
contains a broad, uncommitted client, CLI, L1, and protocol refactor.

## Done

- Split the `konduit-client` library from its CLI wrapper and added JSON-by-default
  CLI output with offline output-contract tests.
- Added cheque-book tracking and persistence hooks to prevent reuse of a payment
  lock for a different cheque.
- Decoupled the L1 channel owner from the wallet paying fees and supplying
  collateral.
- Added a tx2-based L1 `add` path and shortened transaction validity windows.
- Renamed the payment endpoint from `/pay` to `/commit` across the client and
  server.
- Added basic tests for L2 squash decisions and transaction payer/collateral
  behavior.
- 2026-12-07: cheque/squash signature verification now rejects what the chain
  (libsodium) rejects: small-order `R` or key, non-canonical key. The server skips
  channels whose consumer key no signature could verify under. Details and the
  remaining conformance gap: `docs/notes/subbit-port-scope.md`, "Progress".
- 2026-12-07: claims moved into `konduit-claim` (a lib the server runs): pure decision, a queue
  kept across ticks that tracks sent txs until they land or die, and a respond that waits while
  the channel still backs the server, up to `admin.panic_respond` (default 1 h) before the
  close period is up.
- 2026-12-07: config rationalized (idea B): `konduit-config` (TOML layers, then env under each
  binary's prefix, secrets by `<name>_file`) for the server, client cli and indexer; old env names
  and dotenv gone. `konduit-build-info` gives every binary `--version` with the git hash. Hard-coded
  tx constants became config with defaults. Details: scope doc, "Progress", B.
- 2026-12-07: version surfaced (`-v`, server `GET /health`, wasm `version()`). Config env values
  stay text (an all-digit hex tag no longer breaks); bytes are hex or `@text`. Devnet scripts
  simplified, unused ones removed; the funding oneshot fixed (cardano-cli 11 prints txids as JSON).

## Verification performed

2026-12-06, after porting `konduit-wasm` to the `book_keeper`/`Signer`/fee-wallet APIs:

- `cargo test --workspace --exclude konduit-wasm`: passed, 528 tests.
- `cargo clippy --workspace --all-targets`: clean.
- `cargo clippy -p konduit-wasm --target wasm32-unknown-unknown`: clean.
- `cargo fmt --all --check`: clean.

2026-12-06, after merging `del/rails-mod-pc` (pc's rail-API rationalisation, `l2-dto::pay` ->
`commit`), against the live remote devnet:

- `cargo test --workspace`, wasm check and clippy: clean.
- `setup-remote-channels.sh`: both channels opened from the client machine (`l1 open`).
- `test-l2-remote.sh`: PASS for cln and bln.
- `l1 add`: succeeded, so the validator runs on the devnet after the cost-model update.

The unit checks above do not cover the live integration paths. The wasm `Lockeds` JSON/bytes
format changed (now a `ChequeBook`), so books saved by older builds won't load.

2026-12-07, after strict ed25519 verify, and again after moving every live tx path onto the
`tx2` queue (client L1, wasm, server claims; `konduit-prompt` became `konduit-client-cli l1 tx`):

- `cargo test --workspace --exclude konduit-wasm`: 543 passed. Clippy (workspace and wasm): clean.
- `setup-remote-channels.sh` and `test-l2-remote.sh`: PASS (cln and bln), both times.
- Live `l1 add` of 1 ADA built by the queue: landed (10 → 11 ADA).
- Not exercised live: the server's queue-built claims (pc runs its own server build), `l1 tx`
  (interactive), `l1 close`/`step`.

2026-12-07, after `konduit-claim`: `cargo test --workspace --exclude konduit-wasm` 548 passed;
clippy (workspace `-D warnings`, wasm) clean; machete clean. Not live-tested.

2026-12-07, after config (B): tests of every touched crate pass (config, tx2, claim, server,
client, fx-client, cln-rail, indexer); clippy and machete clean. Server and client load layered
configs from the generated devnet files up to connecting the node. Not run against a live devnet:
process-compose, NixOS modules and the remote scripts are changed, untested.

2026-12-07, against pc's devnet running `2dcdb7f` (the config change came after: pc has not run it):

- `/health` on gateway and merchant: `{"version":"0.0.0 (2dcdb7f)"}`.
- `fund-demo-wallets`: one faucet tx, 1000 ada at each of consumer, gateway, merchant (kupo,
  by payment credential). No channels open yet.
- After the config change (client only, from here): tags `6161`, `0097`, `@consumer-gateway`
  parse as intended; `l1 channels` with `network_magic` from env works. Config crates' tests,
  clippy clean.

## Remaining work

- Add fake-adaptor tests for `l2::sync`, session orchestration and rail behavior.
  The main async orchestration paths are not currently covered.
- Resolve or explicitly defer the wire/expiry behavior in
  `docs/adrs/xx-wire.md`. `l2::sync` still documents a limitation where
  expired-but-secret-known unlockeds can make the consumer's reported balance
  disagree with the adaptor's squash.
- Verify `l1 close` and `l1 step` against the remote devnet (`open` and `add` work).
- Exercise the server's claims (now `konduit-claim`) on the devnet once pc runs this branch:
  a sub, a respond after close (waits for the index to drop the backing), and a tx that dies.
- Todo: `konduit-telemetry`, like `subbit-telemetry` but with disciplined content (see the scope
  doc backlog).
- pc runs this branch (at `2dcdb7f`); open the channels and pay: `setup-remote-channels.sh`,
  then `test-l2-remote.sh`. pc needs the commits after `2dcdb7f` first (config: env as text).
- Backlog: conformance can't check ed25519 edge cases until amaru-uplc ≥ 0.6 builds on stable.

## Concerns

- **Reviewability:** many cross-crate changes are uncommitted. Establishing a
  reviewable baseline before further changes would reduce risk.
- **Untracked local configuration:** several untracked TOML files and backups
  appear environment-specific. Review them for credentials and machine-specific
  values before staging or sharing.
- **Integration coverage:** live payments (cln and bln), `l1 open` and `l1 add` are
  verified. `l1 close` and `l1 step` are not.
- **Breaking endpoint change:** `/pay` → `/commit` requires client/server
  version alignment; stale servers or clients may fail at runtime.
