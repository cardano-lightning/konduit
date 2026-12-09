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
- `status` channels: `keytag`, `tag` (`@text` or hex), `key`, `adaptor`, `l1` (always), `l2`,
  `l2_status`, `l2_error`, `step`. `tag_text` is gone. The `Step` error names the channel by
  tag only.
- Cache files from before drop themselves (the cache is forgiving): `Snapshot.adaptor` gone,
  `Snapshot.l1` required.

Not done:

- No live run yet. Before the demo: `setup-remote-channels.sh` and `test-l2-remote.sh` on
  pc's devnet, and the T14 flow by hand with `--fmt text`.
- Considered and left: `status::step` vs tx2 `Can` (Can has no window margin or expire/end
  times; Wave 9 reworks it). `Keyring::add_with` (it is what `add` is built on).
- `rail::{bln,cln}::commit` have no callers (wasm and the session call `l2::Client::commit`).
- Next candidates by size: the held items above; `session.rs` `pick_queued` (~100 lines of
  `Held` bookkeeping); `run.rs` queue views.
