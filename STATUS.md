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

## Verification performed

2026-12-06, after porting `konduit-wasm` to the `book_keeper`/`Signer`/fee-wallet APIs:

- `cargo test --workspace --exclude konduit-wasm`: passed, 528 tests.
- `cargo clippy --workspace --all-targets`: clean.
- `cargo clippy -p konduit-wasm --target wasm32-unknown-unknown`: clean.
- `cargo fmt --all --check`: clean.

These checks do not cover the live integration paths. The wasm `Lockeds` JSON/bytes
format changed (now a `ChequeBook`), so books saved by older builds won't load.

## Remaining work

- Add fake-adaptor tests for `l2::sync`, session orchestration and rail behavior.
  The main async orchestration paths are not currently covered.
- Resolve or explicitly defer the wire/expiry behavior in
  `docs/adrs/xx-wire.md`. `l2::sync` still documents a limitation where
  expired-but-secret-known unlockeds can make the consumer's reported balance
  disagree with the adaptor's squash.
- Re-run the remote L2 smoke test against the current code. The passing result
  recorded in the testing notes predates these changes.
- Unblock and verify L1 transactions. The testing notes say the attempted
  `l1 add` was not submitted because the devnet's Plutus V3 cost model appears
  incompatible with the validator.

## Concerns

- **Reviewability:** many cross-crate changes are uncommitted. Establishing a
  reviewable baseline before further changes would reduce risk.
- **Untracked local configuration:** several untracked TOML files and backups
  appear environment-specific. Review them for credentials and machine-specific
  values before staging or sharing.
- **Integration coverage:** unit tests pass, but the changed payment flow has
  not been revalidated against a live server, and the new L1 path has not been
  verified against a compatible ledger setup.
- **Breaking endpoint change:** `/pay` → `/commit` requires client/server
  version alignment; stale servers or clients may fail at runtime.
