# Status

Updated: 2026-12-08, branch `subbitify`. Focus now: a demo-ready `konduit-client` (plan,
progress and decisions in `proposal-client-demo.md`, untracked). Porting subbit's ideas: plan
and per-idea detail in `docs/notes/subbit-port-scope.md`.

**Client demo, waves 1–4, T15 and T20 merged:**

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
- Wave 5: T14 demo run passed live on pc's devnet (Verification).
- Wave 6 (merge `d5ef510` T15): `l2 cln|bln|pay` send the null squash before quoting when
  the adaptor has none from us; `l2 squash` says "null squash accepted"; "no receipt" gets a
  hint. Tests 40 + 48 + 11 pass, clippy and workspace check clean; not run live. T16/T18
  became an audit (inventories in the proposal), not schemes.
- Wave 7 (merge `64bd0a5` T20, design in the proposal "T20 design"): the CLI as an API.
  Commands are typed endpoints (clap fields hold parsed values; `--key`/`--adaptor`/
  `--channel` resolved in `resolve.rs`), one `Output` per command rendered by
  `render(fmt, &out)` (json = `Serialize`, text = `Display`), one `thiserror` `Error`
  written as one line, exit 1. Gone: `sync` and `l2 info` (→ `adaptor info [name]`), the
  `cache` group (→ `state dump` / `state prune`), `l1 channels` (→ `status`), `l2 pay`,
  `Report::Doc`, ad hoc stderr, error hints. Lib: typed `adaptor::Error` (bare-text 400s
  classified once), `SquashOutcome` (no null-squash case), L1 calls return `Submission`;
  http-client stops repeating the reqwest cause. Prompts behind `[policy] max_fee`. Tests
  45 + 48 + 11 pass, clippy (all features and default) and workspace check clean; not run
  live yet.
- T19 passed live (Verification). Follow-ups: pc's gateway config must name `@gateway-merchant-2`;
  L1 txs step other channels implicitly; relayed rail errors untidy.
- Wave 8, T21 (`4d1f680`, first cut, not run live): L1 steps are queued, not submitted.
  `l1 open|add|close|elapse|end|expire` each queue one step on one channel (checked against
  its stage), `l1 submit` sends what can go in a tx now and nothing else (no channel stepped
  unasked), `l1 queue` / `l1 unqueue`; `l1 step` gone. Queue in `[state] queue`; a submitted tx
  stays in flight until a sync sees it land. Tests 53 + 51 + 11, clippy and workspace check clean.
- Wave 8, T22 + outbound (`f961ccf`, `6c562eb`, not run live): a cln quote with no onward
  channel reads `quote failed: no route found` (the peer's answer goes to the gateway's log,
  `cln.quote_failed`; `detail` no longer repeats the slug). The cln rail finds its outbound
  channels on chain: each index sync adopts the richest Opened channel from its key to each
  known peer (null squash, or the peer's receipt) and drops one that ended
  (`cln.channel_adopted` / `cln.channel_dropped`); `outbound.channels` is gone, and a config
  naming it is refused at start. T23 (`704472a`): the how-to explains `squash required`, `-y`,
  `[policy]`, and lists the removed commands.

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

2026-12-08, Wave 8 live run of the merged client (`6393100`, `--features bln`; both servers
report `6393100`, fresh chain, `gateway.toml` without `[[outbound.channels]]`), by hand with the
CLI, `--fmt text`. Gateway→merchant from `.run/client-gateway`: `l1 open --key gateway --tag
@gateway-merchant --adaptor merchant 10000000` queued; `l1 submit` without `-y`, no tty:
`Sign and submit? [y/N] error: declined: nothing was submitted`, exit 1; `-y l1 submit` landed;
the first `status` showed it Opened with the merchant holding a null squash at index 0 (the
gateway server adopted it from the chain; `cln.channel_adopted` is in pc's log, not seen from
here). Consumer from `.run/client`: `l1 open --key consumer --tag @w8 --adaptor gateway
10000000`, `l1 elapse` before submit: `no channel has tag @w8: none known for our keys`;
`l1 queue`, `-y l1 submit`, Opened, "adaptor sees it, but has no squash from us yet". `l2 cln`
without `-y`: `error: adaptor gateway on @w8: squash required: it holds none from us yet`,
exit 1; `-y l2 cln` to merchant, 1000 (0.003882, fee 0.002882, squash index 1). `l2 bln` 300
sat, `--amount 1000000`, without `-y`: `Pay 1.001441 ada? [y/N] error: declined: nothing was
paid`; with `-y` paid (1.001441, fee 0.001441, squash 1.005323 at index 2). On the Opened
channel `l1 elapse|end|expire`: `channel @w8 (…): can't elapse: it is Opened; can: add, close`
(json the same one line), exit 1. `l1 close --channel tag:@w8`, `-y l1 submit`: Responded at
once (`step can end now`; elapse now says `can: expire, end`); `l1 end`, `-y l1 submit`;
`l1 queue` right after showed the end tx in flight, the next `status` found the channel gone
and `l1 queue` then said `nothing queued`. The open and close txs had already settled by the
next `l1 queue` (the devnet is fast). Code read found one bug: an in-flight open settled on
the first sync, since a channel not on chain yet looked "gone"; fixed (an open waits for its
utxo, a step still settles on gone) with a session test. Then (user OK) `@gateway-merchant`
closed and submitted from `.run/client-gateway`; a new consumer `@w8b` opened with the fixed
client: `l1 queue` right after submit showed the open in flight while `status` had no channel,
and it settled once Opened. `-y l2 cln` on `@w8b` (null squash sent first): `error: adaptor
gateway on @w8b: quote failed: no route found`, exit 1; json the same. The merchant
responded; `l1 elapse` refused (`can: expire, end`), `l1 end` + submit ended it.

2026-12-08, T19 live re-run of the T20 CLI (`9a3fe00`, `--features bln`) on pc's devnet, from
`.run/client`, `--fmt text`: `info`, `status`; `l1 open --key consumer --tag @t19 --adaptor
gateway 10000000` (output names the channel); fresh channel, `l2 cln` without `-y`: `error:
adaptor gateway on @t19: squash required: it holds none from us yet`, exit 1 (no implicit
squash, user decision); `-y l2 cln` to merchant, 1000 (squashed first, paid 0.003882, fee
0.002882; squash at index 1); `-y l2 bln` 300 sat, `--amount 1000000` (1.001441, fee
0.001441; squash 1.005323 at index 2). `@gateway-merchant` closed from `.run/client-gateway`:
cln then fails in one line, `adaptor gateway on @t19: refused: rail-unavailable: rail
unavailable: transport: status 400 Bad Request: Some("data: channel : no backing: channel not
funded on-chain")` (the merchant had responded, so "no backing", not "No channel"; the rail's
relayed text isn't tidied). New `@gateway-merchant-2` opened (the gateway's `gateway.toml`
still names `@gateway-merchant`: cln needs that changed on pc). That open tx also ended the
responded `@gateway-merchant` (the queue steps what it can: an implicit step, see proposal).
`l1 close @t19` (Responded at once, "`l1 step` ends it now"), `l1 step` (ended). Cache
deleted, `adaptor info`, `status` json identical; history has 16 `@t19` entries.

2026-12-08, T14 demo run of the merged client (`e9c5a72`, `--features bln`) on pc's devnet,
from `.run/client`, `--fmt text`: `l1 step` ended `@smoke`; `info`, `status`; `l1 open --key
consumer --tag @demo --adaptor gateway 10000000` (status: "adaptor sees it, but has no squash
from us yet"); `l2 cln` to merchant, 1000 (0.003882 ada, fee 0.002882; needed `l2 squash`
first, see proposal "T14 run"); `l2 bln` 300 sat via `demo-invoice.sh`, `--amount 1000000`
(1.001441 ada, fee 0.001441); `status` (squash 1.005323 at index 2, the gateway's sub already
on L1: 8.994677); `l1 close` (Responded at once, "`l1 step` ends it now"); `l1 step` (ended).
Cache deleted, `sync`, `status` json identical; `state dump history --to json`: 30 entries,
all txs and payments of both runs. Channel-selection errors are one line with our channels
listed; the cln "No channel" hint still not seen live (needs `@gateway-merchant` gone).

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

- Next: Wave 8 passed live (Verification), no-route quote and in-flight open included. Not
  seen: the gateway log lines `cln.channel_adopted` / `cln.channel_dropped` (pc's log).
- Devnet output in one line shape (scope doc "Backlog"; plan agreed; waits behind the demo).
- Backlog: replace `l1 step` with explicit per-step commands plus helpers on top (scope doc
  "Backlog"). `Session::give_up` (records `Dead`) has no caller until something uses `Waiter`.
- Backlog: times as plain integer ms in json/toml at the `Duration` type, no `_ms` suffix (a
  time number is ms unless stated); undo T10's `_ms` rename then (scope doc "Backlog").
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

- **Devnet on pc** (2026-12-08, after the Wave 8 run, chain recreated at `6393100`): no
  gateway→merchant channel (`@gateway-merchant` ended), so cln quotes fail with no route
  until one is opened; consumer `@w8b` Opened (null squash at index 0), `@w8` ended.
- **Saved state:** the wasm `Lockeds` format changed (now a `ChequeBook`); books saved by older
  builds won't load.
