# Status

Updated: 2026-12-10, branch `subbitify` (HEAD `38affdd`). Focus: a demo-ready
`konduit-client`. Plan, decisions and the next wave: `proposal-client-demo.md` (untracked).
Porting subbit's ideas: `docs/notes/subbit-port-scope.md`. How to run the client against pc's
devnet: `docs/notes/test-against-remote-process-compose.md`.

**Client R3 (2026-12-09), fewer representations: done (`docs/notes/client-r3.md`).
After it: lock/channel fixes (`b14e89a`), the cheque book renamed `Stubs` (`proposal-stubs.md`),
T24/T26 and R4a. All of it ran live on 2026-12-10: ready for R4b (`docs/notes/readiness-2026-12-10.md`).**

**The CLI works end to end** (Wave 8 live run, Verification): open, cln and bln payments,
close, end, by hand. Before a demo: open a gateway→merchant channel (Concerns), or cln quotes
fail with `no route found`.

**Client demo, by wave (all merged on `subbitify`):**

- 1–4: per-channel snapshots + typed `History`; TOML config (`[keys]`, `[adaptors.<name>]`,
  `[state]`); several keys, `--key`/`--adaptor`/`--channel`; `status`; state files by
  extension, `state dump`; text output in ada; scripts on the new config
  (`write-client-config.sh`, `setup-remote-channels.sh`, `demo-invoice.sh`).
- 5: T14 demo run passed live.
- 6–7: the CLI as an API (T20, `64bd0a5`): typed commands, one `Output` per command rendered
  by `render(fmt, &out)`, one `thiserror` `Error` as one line, exit 1; prompts behind
  `[policy]`; nothing implicit (a needed squash is an error unless `-y` or policy).
- 8: L1 steps queue, `l1 submit` sends (T21, `4d1f680`; nothing else is stepped; in-flight
  txs followed in `[state] queue`); cln quote with no onward channel is `quote failed: no route
found` (T22); the cln rail finds its outbound channels on chain, `outbound.channels` gone
  (`6c562eb`); docs (T23); an in-flight open waits for its utxo (`456d31c`). Passed live.
- Rationalization (2026-12-08, proposal "Rationalization"): R0 and R1c done (`9143afb`,
  `0a26e35`, `07b8066`, −686 net): `l1 tx` and dead code gone, typed stage in the snapshot
  (one `spendable`), one payment/l2 error path. Passed live 2026-12-10. R1d–f await a decision.
- 9: T24 + T26 done (`a798609`), passed live 2026-12-10 (`docs/notes/client-r3.md`): tx2 `Can`
  carries the chain's deadlines; `status` per channel shows `can`, `queued`, `in_flight`, and
  opening channels too (`step` gone). Still open: T25 (`l1 tx` over the saved queue) and T27
  (consumer-side in-flight). Proposal, "Wave 9 design".

## Summary

The client/CLI/L1 refactor from `rails` is in, and live payments (cln and bln) passed on the
remote devnet. On top: strict ed25519, one tx crate with a sans-io queue, claims as
`konduit-claim`, layered config, version surfacing, and disciplined telemetry (logs).
All of it passed a live run on pc's devnet at `f1b0da0`, server claims and `l1 tx` included.

## Done

- `konduit-client` lib split from its CLI; JSON-by-default CLI output with output-contract
  tests. Stubs of signed cheques, so a lock is never reused for a different cheque. L1 channel
  owner decoupled from the fee/collateral wallet. Payment endpoint is `/commit`.
- Signature checks reject what the chain (libsodium) rejects: small-order `R` or key,
  non-canonical key (scope doc, "Progress", A).
- Every live tx path builds on the `tx2` queue (client L1, wasm, server claims); `konduit-prompt`
  became `konduit-client-cli l1 tx` (H), since dropped (rationalization, `9143afb`).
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

2026-12-08, Wave 8 live run of the merged client (`6393100`, `--features bln`; both servers
report `6393100`, fresh chain, `gateway.toml` without `[[outbound.channels]]`), by hand with the
CLI, `--fmt text`. Gateway→merchant from `.run/client-gateway`: `l1 open --key gateway --tag
@gateway-merchant --adaptor merchant 10000000` queued; `l1 submit` without `-y`, no tty:
`Sign and submit? [y/N] error: declined: nothing was submitted`, exit 1; `-y l1 submit` landed;
the first `status` showed it Opened with the merchant holding a null squash at index 0 (the
gateway server adopted it from the chain). Consumer from `.run/client`: `l1 open --key consumer
--tag @w8 --adaptor gateway 10000000`, `l1 queue`, `-y l1 submit`, Opened. `l2 cln` without
`-y`: `squash required`, exit 1; `-y l2 cln` to merchant, 1000 (0.003882, fee 0.002882, squash
index 1). `l2 bln` 300 sat, `--amount 1000000`: without `-y` declined in one line; with `-y`
paid (1.001441, fee 0.001441, squash 1.005323 at index 2). On the Opened channel `l1
elapse|end|expire`: `can't elapse: it is Opened; can: add, close`, exit 1. `l1 close`, `-y l1
submit` (Responded at once); `l1 end`, `-y l1 submit`; `l1 queue` showed the end in flight, then
`nothing queued` once `status` found the channel gone. Bug found by reading the code (an
in-flight open settled on the first sync) fixed in `456d31c` and seen live: a new `@w8b` open
stayed in flight until Opened. With `@gateway-merchant` closed, `-y l2 cln` on `@w8b`: `quote
failed: no route found`, exit 1. Not seen: the gateway log lines `cln.channel_adopted` /
`cln.channel_dropped` (pc's log).

Earlier live runs (T19 and T14 on 2026-12-08; server claims, `l1 add`, the old `l1 tx` at
`f1b0da0` on 2026-12-07) passed; detail in git history. Last local check of the whole workspace
(test, clippy all features, wasm32 check, machete): 2026-12-07; each wave since ran the client's
tests and clippy.

## Remaining work

- R4a done (`38affdd`), passed live 2026-12-10 (`docs/notes/readiness-2026-12-10.md`; +85: the lock and its
  tests): lib `Ctx { config, state, io }` replaces `Session`; the CLI's `Kept`/`Offline` go;
  `main` locks `<stubs>.lock` (a second command fails at once), loads, runs, saves (also
  after an error).
- Readiness run 2026-12-10 fixes (uncommitted): `status` settles the queue; an in-flight open
  settles once its channel is in view anywhere. Open from it: a tx that never lands stays in flight
  (F2b, T27), and `can` says elapse about 30 s before submit can build it (F3, needs a decision).
- Next: R4b–d (`docs/notes/client-r3.md`: policy, asking, status and lookup in the lib), then demo prep
  (gateway→merchant channel, one more pass by hand), then Wave 9 T25/T27 (T25 becomes a thin
  loop over R4's operations).
- Devnet output in one line shape (scope doc "Backlog"; plan agreed; waits behind the demo).
- Backlog: times as plain integer ms in json/toml at the `Duration` type, no `_ms` suffix;
  undo T10's `_ms` rename then (scope doc "Backlog").
- Re-read protocol parameters mid-lifecycle (claimer; scope doc "Backlog"). Until then a
  cost-model change on chain needs a server restart.
- `Session::give_up` (records `Dead`) has no caller.
- Fake-adaptor tests for `l2::sync`, session orchestration and rail behaviour.
- e2e failure scenarios beside `test-l2-remote.sh` (wrong tag, stale cache after a devnet reset,
  reused bln invoice, amount over the balance, rerun after a killed run), each costed.
- Resolve or defer the wire/expiry behaviour in `docs/adrs/xx-wire.md` (the `l2::sync` FIXME:
  expired but secret-known unlockeds can make the consumer's balance disagree with the
  adaptor's squash).
- Live: a claim tx that dies (needs a second node socket, or isn't worth staging); `/metrics`
  once the devnet sets `telemetry.listen`.
- Metrics: wire `telemetry.listen` into the devnet and NixOS module; the indexer; `process_*`.
- Backlog: conformance can't check ed25519 edge cases until amaru-uplc ≥ 0.6 builds on stable.
- Backlog: rationalize admin (listeners, `admin.every`, `admin.*` events, `/admin/show` is
  `todo!()`; scope doc "Backlog"). Also the builder's `eprintln!`s.
- `konduit-cli` / `konduit-tx` are abandoned; delete once `konduit-client` covers the devnet
  bootstrap (`admin show config`, `admin tx deploy`, `admin show tip`).

## Concerns

- **Devnet on pc** (2026-12-08, after the Wave 8 run, chain recreated at `6393100`): no
  gateway→merchant channel (`@gateway-merchant` ended), so cln quotes fail with no route
  until one is opened; consumer `@w8b` Opened (null squash at index 0), `@w8` ended.
- **Saved state:** the wasm `Lockeds` format changed (now a `ChequeBook`); books saved by older
  builds won't load.
- **Renamed (2026-12-09):** the cheque book is now `Stubs`: wasm `Lockeds` is `Stubs` (same
  bytes), and the client's `[state] cheque_book` / `.konduit/cheque-book.cbor` /
  `state dump cheque-book` are `stubs` / `.konduit/stubs.cbor` / `state dump stubs`. Move an
  existing `cheque-book.cbor` and its `.journal` by hand; the old name is not read.
