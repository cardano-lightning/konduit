# Client R3: fewer representations, not fewer features

Started 2026-12-09, branch `subbitify`. Resume from here: read this file, then `git log`.

## Why

`konduit-client` grew to 10.3k lines (7.2k code, 2.8k tests; CLI binary 3.9k code for ~20
commands). The bloat is not the feature count: each concept is written down several times,
with hand-written conversions between the copies.

- Channel state has 4–5 shapes: datum → `Stage` → cache `Snapshot` → `status::{Channel, L1,
L2, ..}` → hand-written text, then `readable()` rewrites the JSON afterwards.
- Text output is a second API: ~25 `Output` structs, each with its own prose in a `Display`
  match, plus helpers (a hand-rolled calendar).
- `Session` mirrors the CLI: five squash entry points, two adaptor resolvers (the lib's
  `url_of` + `Resolution`, and the CLI's `serving` + `Resolver`).
- Process: waves landed +1k–2.5k lines/day through parallel agent lanes, each spec additive,
  nothing obliged to consolidate.

## Rules for this work

- Net negative. Every commit removes more than it adds (tests included), or says why not.
- No new features, flags, config or output fields. A field may be dropped or merged.
- The demo flow is unchanged: `l1 open|add|close|elapse|end|expire|queue|unqueue|submit`,
  `l2 squash|cln|bln`, `status`, `info`, `adaptor info`, `state dump|prune`.
- Standing decisions hold (CLI as API, nothing implicit, two layers, History stays, state
  formats stay (D5)).
- Serial, by hand, in the main tree: the work is one coupled crate, and parallel lanes on
  shared types are how the bloat came in. One independent piece (Connector dedup, R3f) goes
  to a subagent in a worktree.
- After each step: `cargo test -p konduit-client --all-features`, `cargo clippy -p
konduit-client --all-features --all-targets -- -D warnings`, commit (title only).

## Steps

Each: status in brackets.

- **R3a Adaptor by key** (was R1d) [done, `ecfdbd0`]. A channel's adaptor is the named adaptor whose
  `/info` key matches the chain's. Two names with one key: an error. Session takes
  `name → url`. Gone: lib `config::Config`, `Resolution`, `Snapshot.adaptor`,
  `Cache::{providers, resolve, forget}`, `Session::select`, the `select` command, CLI
  `serving`.
- **R3b Config writes, small CLI cuts** (was R1e, R1f) [done, `ecfdbd0`]. Gone: `init`, `adaptor list`,
  `adaptor add`, `adaptor del`, `edit.rs`, `toml_edit`; `l2 quote`; `--channel` by keytag
  prefix (`--channel` takes a tag, `@text` or hex, or a whole keytag: one matcher, shared
  with `unqueue`); `adaptor_by`'s url form.
- **R3c One renderer** [done, `ecfdbd0`]. Commands return typed `Serialize` values; `render` normalises
  once (`readable`) and prints json, or text by one generic walk of the value (field
  conventions: lovelace fields as ada, `*_at_ms` as UTC, other `*_ms` as spans). Gone: every
  `Display` on outputs, `Status::text_at`, `step_text`, `Preview`'s Display, `quote_text`,
  `offer`, `squash_offer` (prompts render the same value). The `Output` enum becomes a value.
- **R3d One channel shape in outputs** [done, `ecfdbd0`]. `status::Channel` = `ChannelRef` (flattened) +
  l1/l2/step; `tag_text` and the second tag go.
- **R3e Narrow `Session`** [done, `d452152`]. L2: `quote`, `commit`, `squash_status` (also records what
  it saw), `squash(keytag, null_first, confirm)`. Gone: pub `squash(body)`, `null_squash`,
  `apply_squash`, `observe_l2`, `drain_history`, unused accessors. The CLI's
  `squash`/`settle`/`confirm_squash` fold into one.
- **R3f Connector dedup** (was R2) [done, `0d7bc21`, merged]. One chain-backend `Connector` enum +
  config for server, client-cli, konduit-cli.
- **R3g Scripts and docs** [done, `e5aac9d`; unverified live]. `flake/heavy/scripts` and docs follow removed commands and
  fields; `bash -n` only (the devnet is remote).

Held (explicit earlier decisions; reopen only if asked): R1b one state format (−400), History.

After R3 (2026-12-09):

- **Lock and channel fixes** [done, `b14e89a`]. `pay` refuses a lock already used (on another
  channel, or squashed) before quoting; `l2` reads the chain when `--channel` misses the
  cache; "no channel" says when the channel is opening or queued.
- **Stubs** [done, uncommitted; `proposal-stubs.md`]. `book_keeper.rs` → `stubs.rs`:
  `ChequeBook` → `Stubs`, `BookChange` → `StubChange`, `BookKeeper` gone (`Stubs::commit(change,
save)`; the session holds `save`). wasm `Lockeds` → `Stubs`. `[state] cheque_book` →
  `stubs` (`.konduit/stubs.cbor`, `state dump stubs`); old files moved by hand, bytes unchanged.
  `lock_taken` → `lock_used`. Net −32.
- **Wave 9 T24 + T26** [done, uncommitted]. tx2 `Can` carries the chain's deadlines:
  `Expire { after }` (first pending timeout), `End { after: Option }` (none with nothing
  pending, else the last timeout), `Unlock { before }` (last timeout); Elapse/Respond as
  before. Nothing pending: only `End`. `Channel::can` → `Can::of(stage, amount)` (all it
  reads), so status uses it on the snapshot; `l1::consumer_can(stage, amount)`. Only
  konduit-client reads `Can` (not wasm, server or konduit-cli). `status` per channel:
  `can: [Can]` (the consumer's steps) replaces `step`; `queued` (step or open) and `in_flight`
  (txid). A channel that's opening (queued or sent, not on chain yet) shows too, without
  `l1`/`l2_status`. `status::step` (its window margin, `ready`, `estimate`) is gone: the user
  sees the chain's deadlines and queues what they want, and `l1 submit` takes it when the window
  allows. Renderer: `after_ms`/`before_ms` show as UTC times, and a variant with no fields
  (`{"End": {}}`) by its name. Net −17. (The brief's `session.rs::not_now` didn't exist: the
  time logic was all in `status::step`.)

## R4: one `Ctx`, thin UIs (designed 2026-12-09/10; awaiting go-ahead)

### Why

R3 looked for duplicate _data_ shapes and missed duplicate _contexts_: one command goes
through three bundles of the same config, state and I/O. The CLI's `Ctx` (`run.rs`) builds a
`Kept` (`kept.rs`: a `Session` plus save-on-drop, deref'd), which holds `Session`
(`session.rs`). Sorted into config / state / I/O, `Session` has nothing of its own:

| `Session` field                                      | Kind                                             |
| ---------------------------------------------------- | ------------------------------------------------ |
| named adaptors, keyring, `l1_tuning`, `host_address` | config                                           |
| cache, history, queue (`saved`), stubs + `save` hook | state                                            |
| connector, wallet, http                              | I/O                                              |
| `live` (adaptor clients by url)                      | a memo of `/info`, which the cache already holds |

`Session` is generic over the chain, which is why `Offline` (a stand-in connector) and the
seven `self.session(..)` calls exist. Meanwhile the CLI does core logic a TUI or GUI would
have to write again: `status_of` (`run.rs`), the pay sequence (`pay`), squash, submit, channel
lookup (`resolve.rs`), `policy.rs`.

### Principle (user, 2026-12-09)

One logical core, very thin UIs (cli, tui, gui) that act the same. A UI knows nothing. It
brings only: **user input, logging, persistence, output, error handling.** Sequences, policy
verdicts, status assembly and channel lookup are core.

### Design

**Lib: one `Ctx` holding everything** (`ctx.rs` defines `Ctx`; replaces `session.rs`). Built
from parts so methods can borrow fields separately:

```rust
pub struct Ctx<C, W, T, A> {
    pub config: Config,   // named adaptors (name → url), keyring, policy, tuning, host address
    pub state: State,     // cache, history, queue (`Saved`), stubs; plain data
    pub io: Io<C, W, T, A>, // chain: Option<C>, wallet: Option<W>, http, ask: A, stubs' save hook
}
```

(Names of `Config`/`State`/`Io` to be settled when written; reuse existing types.)

- **Operations are `Ctx` methods, one per user action**: `status`, `sync`, `queue_open`,
  `queue_step`, `unqueue`, `submit`, `pay` (cln/bln), `squash`, `adaptor_info`, channel lookup
  by tag. Each runs the whole sequence (e.g. pay: squash first if policy allows, else the
  error; quote; policy; ask; commit; record).
- **Borrowing rule**: `Ctx` methods are the user actions; they destructure `self`
  (`let Ctx { state, io, config } = self;`) and everything they call works on the parts
  (methods on `State`, `Io`, free functions). No `Ctx` method calls another while holding a
  part. (Splitting borrows: idiomatic; method calls don't split, hence the rule.)
- **Chain and wallet are `Option`.** No chain: `None`; L1 operations say so, `status` falls back
  to the cache with the reason. `Offline` goes. `W: cardano_wallet::Wallet`: `Embedded` (CLI) or
  `Cip30` (browser); both exist. Generic, not dyn (`Wallet` and `CardanoConnector` are not
  dyn-compatible; not fixed now: cardano-connector is to be replaced).
- **Policy is the lib's** (`policy.rs` moves). Its default already asks about everything
  (no `max_fee`, squash manual): that is "strict" for a JS caller, nothing new.
- **Asking is a UI hook the core calls.** `ask(offer) -> bool`, async (a GUI dialog is). Offers:
  the submit preview, a pay quote (today's `output::Offer`), a squash proposal
  (`SquashOffer`); these types move to the lib. CLI: shows the offer on stderr and reads a line
  (`prompt.rs`). A squash a payment needs stays an error unless policy (or `-y`) allows it
  (nothing implicit), not a question. `-y`: the CLI's hook answers yes, and squash is auto for
  the run. `squash`'s `confirm` callback goes into the hook.
- **No `live`**: an adaptor client is built from the cached `/info` (a fetch-free constructor on
  `Adaptor`); `l2_for` goes.

**CLI: input, logging, persistence, output, errors.** No `Ctx` of its own; `Kept` goes.

```
let cli = Cli::parse();                     // input
konduit_telemetry::init(..);                // logging
let (paths, parts) = config::load(&cli)?;   // config → the lib's parts, and the state paths
let lock = StateFiles::lock(&paths)?;       // fails at once if another command holds it
let mut ctx = Ctx::new(parts, lock.load()?, io);
let out = run(&mut ctx, &cli.cmd).await;    // one user action
lock.save(&ctx.state)?;                     // also after an error; not after a panic
render(fmt, out?)                           // output; errors: one line, exit 1
```

- **Persistence**: cache (forgiving), history, queue (strict) loaded at start, saved at the end
  if changed (atomic). Stubs as now: journaled per change, before it applies (the core says
  when, the CLI's hook says how). Saved after an error (a sync's cache must survive a later
  failure), not after a panic: an explicit save in `main`, not `Drop`.
- **Lock** (new behaviour, approved): a lock file in the state dir held for the command; a
  second command fails at once ("another command is using the state"). Today two overlapping
  commands both save and the last wins: a queued step, or an in-flight txid, is lost.
- What stays in the binary: clap args → typed requests (including parsing `--channel` text;
  the lookup is core), `prompt.rs`, `StateFiles` (from `kept::Snapshot` + `store.rs`),
  `render`/`output.rs`, `errors.rs`.
- T25 (`l1 tx`) becomes a thin loop over the same operations: show `status`, take a choice,
  call the operation; the hook asks.

### Decisions (2026-12-09/10)

- One `Ctx` with everything (the ldk-node `Node` / rust-analyzer `GlobalState` shape), not
  `(&Ctx, &mut State)`; name `Ctx`. (`Client` would clash with `l1::Client`/`l2::Client`.)
- Policy and wallet in the lib; `cardano-connector-any` stays as is (not consented to when made;
  don't extend it).
- Lock: fail fast. Save after an error, not after a panic.
- Later, maybe: a pure (sans-io, Elm/quinn-proto style) core, operation by operation, if a
  second UI shows it's worth it. Not now.

### Steps (serial, main tree; each: tests, clippy, then commit by the user)

- **R4a `Ctx` replaces `Session`.** `session.rs` → `ctx.rs`, fields grouped config/state/io;
  chain and wallet `Option`, generics off `Session`'s callers; `live` → `Adaptor` from cached
  info. CLI: `Kept`, `Offline`, `Ctx::session` go; `main` loads, locks, saves. May not be net
  negative alone (the lock is new): say by how much.
  [done 2026-12-10, uncommitted, not run live; +85]. Lib: `Ctx { config, state, io }` in
  `ctx.rs`; parts `Config` (`config.rs`: adaptors, keyring, `l1_tuning`, `host_address`; name
  lookup, `channel_ref`, `queue_view`; `NoAdaptor`, `normalize`), `State` (`state.rs`: cache,
  history, `queue`, stubs; `log`, `record_l2`, `lock_used`, `is_squashed`), `Io` (`io.rs`:
  `chain: Option<C>`, `wallet: Option<W>`, http, the stubs' `save`; the steps operations share:
  `sync_info`, `sync_unheard`, `queue`, `serving`, `adaptor_for`, `squash_status`). Each `Ctx`
  method takes `self` apart and calls only part methods. `live`, `l2_for`, `with_*`/`set_*`
  and the accessors are gone; an adaptor client is `Adaptor::with_info` from the cached
  `/info`, so an L2 command no longer re-fetches `/info` once per run. Missing chain or
  wallet: "no chain backend" / "no wallet". CLI: `kept.rs` → `files.rs` (`Files::open` takes
  `<stubs>.lock` with `File::try_lock`, "another command is using the state", then loads;
  `Files::save(state, out)` saves after an error too, and a failed save now fails a command
  that didn't, instead of a warning); `run.rs`'s `Ctx` → `Run` (`-y`, policy, `[cardano]`,
  wallet key, names); `main` runs config → `Run` + lib `Config`, then `info` and `state dump`
  without the state, else lock, load, one command, save, render. The chain is dialled only when
  needed, as before: `l1` (not `unqueue`) at once, `status` (a failure is the reason), `l2`
  on a cache miss. `cli_output` tests get a dir each (they run at once, and the lock is
  real). Delta: the lock and its two tests +77, three new modules' headers and imports ≈+45,
  the rest −37.
- **R4b Policy and asking in the lib.** `policy.rs`, `Offer`, `SquashOffer`, the ask hook;
  `pay`, `squash`, `submit` as whole operations; `run.rs`'s flows shrink to calls.
  [done 2026-12-10 (`508d871`, `4bc57d1`); +133 lines, passed live: cln + bln with `-y`, the pay and
  submit prompts declining on EOF]. Lib: `policy.rs` (`Squash` and `Verdict` folded into one
  `Consent { Ask, Auto }`; config words `"ask"` | `"auto"`, was `"manual"`), `confirm.rs`
  (`Confirm` hook, `Offer { Submit, Pay, Squash }`, typed `confirm::Error { Declined,
Unasked }`, `agree`), `pay.rs` (`Ask`, `Payment`, `Paid`, `LockUsed`), `rail::{cln,bln}::payment`
  (unused `rail::*::commit` gone). `Ctx::{pay, squash, submit}` are whole operations; their steps
  (`quote`, `commit`, `squash`, `pick`, `send`) are `Io` methods. `Io` gains `confirm: A`. CLI:
  `Prompt` implements `Confirm` (`-y` = yes, and squash `Auto` for the run); `Run` loses `yes`
  and `policy`; `run.rs` builds a `Payment` and calls `ctx.pay`. Changed: `squash_error` is the
  lib's text. The +133: the hook and its typed error, moved types' docs, and explicit
  `anyhow::Result` (no shadowed `Result`).
- **R4c Status and lookup in the lib.** `status_of` + `status.rs` → lib `status.rs`
  (`Status`); `resolve.rs`'s channel lookup and its errors → lib; the CLI keeps text parsing.
  [done 2026-12-10, uncommitted; +14 lines, not yet run live]. Lib: `resolve.rs` (`ChannelSel`,
  `Candidate` without its duplicate `keytag`, `Opening`, `Known`, `channel`, `named` returning
  owned, `Error`), `status.rs` (the types, feature `serde`; `Channel::opening`), `cause.rs`
  (`Cause`, from the CLI's `errors.rs`). `Config::{key, adaptor, candidates, on_queue,
opening}`; `Keyring::named`. `Ctx::{channel, queued, status}`; `sync_l1`'s body → `Io` (so
  `status` keeps the borrowing rule). `cached` in `NoChannel` is now "no chain reached"
  (`io.chain.is_none()`), the same in every path the CLI shows. CLI: `Resolver` gone (it
  duplicated the config: `Run` keeps only the wallet key and `[cardano]`; `info` reads names
  off the keyring); `run.rs` 596 → 370; status's contract tests → `output.rs`. Changed:
  `wallet.address` and `lovelace` come from the wallet (`io.wallet`: change address and utxos),
  so without a chain neither shows (`info` still gives the address offline).
- **R4d Tidy.** Leftover `run.rs`, docs, `flake/heavy/scripts` (`bash -n` only).
- **R4e Typed errors in the lib** (user, 2026-12-10: no `anyhow` in libs, `thiserror`; no shadowed
  `Result`). konduit-client's ~80 `anyhow` uses become `thiserror` enums; what the
  `CardanoConnector`/`Wallet` traits return (anyhow) maps to a string variant, e.g.
  `Connector(String)`. The CLI then matches types instead of downcasting.

Baseline 2026-12-10 (with T24/T26, uncommitted): crate 8,226 lines (`src` + `tests`), CLI
binary 3,451 (`session.rs` 1,466; `run.rs` 819; `resolve.rs` 335; `kept.rs` 163;
`policy.rs` 84).

## Progress

Baseline 2026-12-09 (HEAD `053d542`): crate 10,288 lines; code 7,166, tests 2,840 (+279 in
`tests/`).

Done 2026-12-09 (HEAD `e5aac9d`): crate 8,383 lines; code 5,867, tests 2,516 (`tests/`
included). CLI binary 3,591 (was 5.9k). R3f outside the crate: −175 net (new
`cardano-connector-any`; server, client-cli and konduit-cli's runtime enum use it).

What changed for a user:

- Gone: `init`, `adaptor list|add|del`, `select`, `l2 quote`. `--channel` takes a tag
  (`@text` or hex) or a whole keytag; no `tag:` prefix, no keytag prefixes.
- A channel's adaptor is the named adaptor with its key; two names with one key is an error.
- `--fmt text` is the json, walked: `key: value` lines, keys sorted, lovelace in ada, times
  and spans readable. Prompts show the same rendering. No per-command prose.
- `status` channels: `keytag`, `tag` (`@text` or hex), `key`, `adaptor`, `l1` (on chain), `l2`,
  `l2_status`, `l2_error`, `can`, `queued`, `in_flight` (Wave 9; was `step`). `tag_text` is gone. The `Step` error names the channel by
  tag only.
- Cache files from before drop themselves (the cache is forgiving): `Snapshot.adaptor` gone,
  `Snapshot.l1` required.

Not done:

- Live run done 2026-12-10 at `38affdd` (R3 through R4a): scripts, the T14 flow in
  `--fmt text`, R4a's promises and the L1 queue all pass (`readiness-2026-12-10.md`). Left:
  a `y` typed by hand at a prompt (the run used `-y`); F2b (a dead tx stays in flight) and F3
  (elapse window vs `can`), both in the report.
- Considered and left: `Keyring::add_with` (it is what `add` is built on).
- `rail::{bln,cln}::commit` have no callers (wasm and the session call `l2::Client::commit`).
- Next: R4b (above). R4 replaces the earlier candidates (`pick_queued`, `run.rs` queue views).

R4a 2026-12-10 (on `a798609`, uncommitted): crate 8,193 lines (was 8,108 at `a798609`), +85.
Lib `ctx.rs` 1,087 (494 code, 593 tests; `session.rs` was 1,466: 881 code, 585 tests) +
`config.rs` 197 + `io.rs` 184 + `state.rs` 67. CLI: `run.rs` 742 (was 819), `files.rs` 200
(50 tests; `kept.rs` was 163), `main.rs` 61 (was 34). Tests: lib 49, CLI 31 (+2: the lock,
save after an error), `cli_output` 9; tx2 26; wasm builds.
