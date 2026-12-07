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

## Remaining work

- Add fake-adaptor tests for `l2::sync`, session orchestration and rail behavior.
  The main async orchestration paths are not currently covered.
- Resolve or explicitly defer the wire/expiry behavior in
  `docs/adrs/xx-wire.md`. `l2::sync` still documents a limitation where
  expired-but-secret-known unlockeds can make the consumer's reported balance
  disagree with the adaptor's squash.
- Verify `l1 close` and `l1 step` against the remote devnet (`open` and `add` work).
- Re-run the remote devnet scripts after the 2026-12-07 signature tightening (not yet run).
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
