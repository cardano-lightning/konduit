# Proposal: iterating on `konduit-client`

Status: draft, 2026-11-24. Branch `rails`.

## Goal

Make `konduit-client` safe to change quickly. Today the only end-to-end check is a manual,
budget-limited run against a remote devnet. The proposal is to put tests under the library at
several layers, so most changes never need the devnet, and to spend the remaining effort on the
known gaps in `l2.rs` and on L1.

## Where we are

- `packages/konduit/client` is about 3,700 lines: the library (`session`, `book_keeper`, `cache`,
  `keyring`, `signer`, `config`, `adaptor`, `l1`, `l2`, `rail/{cln,bln}`) and a thin
  `konduit-client-cli` wrapper (`src/bin/konduit-client-cli/`, about 1,200 lines including its
  connector and store).
- 27 unit tests, all in `book_keeper`, `keyring` and `cache`. `session.rs` (614 lines, the
  orchestration layer) has none. `l2.rs`, `adaptor.rs` and the rails have none. There is no
  `tests/` directory.
- End-to-end: `flake/heavy/scripts/test-l2-remote.sh` drives the CLI against the tunnelled dev
  host: null squash, one cln and one bln payment, `sha256(secret) == lock`, and a check on the
  consumer→gateway total. It passes (2026-11-24). It is the acceptance test, and it is the only
  thing exercising the client against a real server.
- Limits of that script: each run costs about 1.03 ADA of a ~10 ADA channel, so it runs a handful
  of times between remote smoke runs; it needs a human-maintained tunnel and `.env`; it does not
  cover L1, the gateway→merchant total, LND settlement, or any failure path.
- Known gaps in the code (all in `l2.rs`):
  - `sync` carries `FIXME :: this function needs review!! Server now defaults to saying
incomplete regardless`. The client is meant to decide completeness itself.
  - The timeout handling for expired-but-secret-known unlockeds is marked `FIXME :: This is just
wrong but WILL NOT be fixed on this branch. see konduit-wire`.
  - `adaptor.rs` has a FIXME about a former CBOR encoding.
- L1 (`open`, `add`, `close`, `step`, `channels`) has never been run from the client machine: no
  node socket, no `cardano-cli`, no faucet key there. `docs/adrs/xx-cli-batch.md` already
  proposes a `konduit-l1-tests` harness for this.

## Proposal

Six iterations, in order. Each is independently useful and ends with the e2e script still green.

### 1. JSON on stdout, everything else on stderr

Make every `konduit-client-cli` command emit JSON on stdout, always (decided, pretty-printed), so any command pipes into
`jq` and a script never has to scrape text. Today it is mixed. Inventory of
`src/bin/konduit-client-cli/cli.rs` stdout (`println!`):

| Where                      | Command                                                                                 | Today                                                                        | Problem                                                                                      |
| -------------------------- | --------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `Cmd::Info`                | `info`                                                                                  | two bare lines: verification key, then keytag                                | not JSON. `test-l2-remote.sh` and the note do `info \| tail -1` to get the keytag            |
| `run_sync`                 | `sync`                                                                                  | `<url>` line, then pretty JSON, per adaptor                                  | url line breaks `jq`                                                                         |
| `CacheCmd::Gc`             | `cache gc`                                                                              | `dropped N log entries`                                                      | not JSON                                                                                     |
| `run_l1`                   | `l1 open/add/close/step`                                                                | `println!("{tx}")`                                                           | the tx's `Display`; unclear if JSON                                                          |
| `L2Cmd::Pay`, `L2Cmd::Cln` | `l2 pay`, `l2 cln`                                                                      | `quote = {:?}` (Rust `Debug`), then the JSON outcome                         | the `Debug` line precedes the JSON, which is why the test script can't pipe straight to `jq` |
| `L2Cmd::Bln`               | `l2 bln`                                                                                | five human lines (principal, fee, max debit, timeout), then the JSON outcome | same                                                                                         |
| `L2Cmd::Squash`            | `l2 squash`                                                                             | nothing                                                                      | caller can't see what was squashed                                                           |
| declined prompt            | `l2 pay/cln/bln`                                                                        | exits `Ok` with no output                                                    | indistinguishable from success for a script                                                  |
| already JSON               | `config list`, `cache show`, `cache log`, `l1 channels`, `l2 info`, `l2 quote`, outcome | pretty JSON                                                                  | fine                                                                                         |

Prompts, the `adding <url> to the config` notices and the `could not reach` warnings already go
to stderr (`eprint!`/`eprintln!`), and `env_logger` writes to stderr. So the change is mostly the
stdout lines above.

Proposed rules:

1. **One JSON document per invocation on stdout**, nothing else. Commands that report several
   things (`sync` over several adaptors, `l2 cln` with its quote and outcome) emit one object
   with named fields, for example `{"quote": {...}, "outcome": {"Success": "..."}}`, not several
   documents. (`cache log` stays an array.)
2. **Everything meant for a person goes to stderr**: the quote summary (replacing the
   `Debug` line and the five bln lines), prompts, notices, warnings, logs.
3. **Declining a prompt exits non-zero** (decided), message on stderr, so a script that asked for a payment cannot mistake "nothing happened" for success.
4. **Failure**: non-zero exit code, message on stderr, nothing on stdout (decided). No `{"error": ...}` on stdout.
5. **`l2 squash` reports its result** (the squash applied, or "nothing to squash").
6. `--fmt json|text` (env `KONDUIT_FMT`), default json. Text is for a person; json is the contract. Prompts, notices and warnings go to stderr in both. `jq -r` extracts raw values (`info | jq -r .keytag`). `cbor` is deferred until `konduit-l2-dto` supports it.
7. Keep the existing externally tagged outcome shape (`{"Success": "<secret>"}`) so what scripts
   already parse still works; new fields wrap it, they don't rename it.

This is a breaking change to `info` and to the `l2` payment commands' stdout, so the same change
updates `test-l2-remote.sh` (the `info | tail -1` keytag lookup becomes `info | jq -r .keytag`,
and the `sed` that skips the `quote =` line becomes `jq -r '.outcome.Success'`) and the note. The
script is the compatibility test: if it passes unchanged apart from those two lines, the change
is safe.

Tests (no devnet, so this can land before iteration 2's fake adaptor, using the offline
commands): `info`, `config list`, `cache show` and a declined `l2 cln` (against a canned server)
each have stdout that parses as exactly one JSON value; a CLI test spawns the binary and runs
`serde_json::from_slice` on stdout. Add a check that no `println!` remains outside a single
`emit()` helper, so a later stray `println!` fails review instead of corrupting the output.

Implementation (done): each command returns a `Report` (`output.rs`); `render(fmt, &report)` is the only write to stdout. `Report` is `Serialize` plus a local `Text` trait, because the dto types have no `Display` (orphan rule; upstreaming `Display` and cbor is possible later). `tests/cli_output.rs` checks the offline commands, the empty-stdout-on-failure rule and that nothing else prints to stdout.

Exit criterion: `konduit-client-cli <any command> | jq .` succeeds for every command, with the
payment commands, and `test-l2-remote.sh` passes.

### 2. A fake adaptor, and tests for `l2` and `session`

The cheapest large win. Write an in-process stub adaptor (axum or a canned `http_client`
transport) that serves `/info`, `/pay/konduit/squash` and `/pay/{rail}/commit` and can be told to
misbehave. Then test, without a network or devnet:

- `l2::sync` accepts a correct proposal and rejects: a bad current-squash signature, an unlocked
  at or below the current index (replay), an unlocked the cheque book never signed, and an amount
  mismatch.
- `session`: `select` refuses a url whose key no longer matches the channel; state survives a
  save and reload; the cheque book journal is replayed after a crash between commit and save.
- Rails: the cln route is `/commit`, not `/pay` (the 404 seen on 2026-11-23 would have been
  caught here), and a bln quote's max debit is `amount + flat_fee`.

Exit criterion: `cargo test -p konduit-client` covers every branch in `l2::sync`, with no
network.

### 3. Resolve the `l2::sync` FIXMEs

With iteration 2 in place, make the client decide completeness itself rather than trusting the
server's `Incomplete`, and write down the expiry behaviour for late secrets. The second FIXME
points at `docs/adrs/xx-wire.md` and may belong to that decision rather than this crate; the
first step is to read it and either fix here or record the dependency. Tests from iteration 2
become the specification.

### 4. Harden the e2e script into a suite

Keep `test-l2-remote.sh` as is, and add scenarios to the same shape (surface failure, exit
non-zero, scratch state):

- failure paths: wrong key or tag (`No channel`), a stale cache after a devnet reset, a bln
  invoice reused, an amount over the channel balance, a killed run followed by a rerun to check
  the cheque book recovers;
- both channels' totals (it currently reads consumer→gateway only);
- idempotence: running the null squash twice;
- a `--budget` check that reads the channel total first and refuses to run when the remaining
  funds are below the cost of a run, so a depleted channel reads as "needs smoke run" and not as
  a payment failure.

Each scenario needs a cost estimate, since the channel is the scarce resource. Failure-path
scenarios mostly cost nothing because they fail before a commit.

### 5. L1 from the client machine

Two options, and I'd do the first:

1. Run the L1 commands from the dev host, where the socket, `cardano-cli` and the faucet key
   exist, by extending the dev host's smoke script with `open → add → close → step` and its
   assertions. This is cheap and covers the code path.
2. Forward the node socket (the note already shows the ssh line) and run `l1` from here. This
   tests the client's `kupo-node` connector and the wallet-key handling, which option 1 does not.

Then do option 2 once the L1 flow is stable. `xx-cli-batch.md`'s multi-consumer, retry-on-failure
harness is the longer-term home for this; this proposal doesn't change it.

### 6. Split the library from the wrapper

The wrapper holds logic that belongs in the library and is currently only reachable through
`clap`: `prompt_if_incomplete`, `use_server_url`, `run_channels`, and the `Sess`/store handling
(`cli.rs` is 768 lines). Move those behind library functions and keep the CLI to argument parsing
and printing. Benefits: the wasm and other consumers get the same behaviour, and iteration 1's
tests can reach it. Do it after tests exist, not before.

## Order and cost

| Iteration                     | Needs devnet      | Rough effort         | Unblocks                        |
| ----------------------------- | ----------------- | -------------------- | ------------------------------- |
| 1 JSON stdout                 | no                | about a day          | scripting, `jq`, the e2e script |
| 2 fake adaptor and unit tests | no                | few days             | everything below                |
| 3 `sync` FIXMEs               | no                | depends on `xx-wire` | correctness                     |
| 4 e2e suite                   | yes, a little ADA | a day or two         | regression coverage             |
| 5 L1                          | yes               | open-ended           | L1 confidence                   |
| 6 library/wrapper split       | no                | few days             | reuse (wasm, other callers)     |

The effort figures are guesses and not based on measurement.

## Risks

- Iteration 2's fake adaptor can drift from the real server and give false confidence. Mitigation:
  generate its responses from the same `konduit-l2-dto` types, and keep the e2e script as the
  check that the two agree.
- The e2e suite is bounded by channel funds. Fresh smoke runs on the dev host are a prerequisite
  that the client machine can't satisfy itself.
- The working tree has many uncommitted changes on `rails` (`cli.rs`, `connector.rs`, `main.rs`
  deleted, the new `bin/` and `session.rs` untracked). Committing a baseline before iteration 1
  makes later diffs reviewable.

## Open questions

- Is the `xx-wire` change (which the second FIXME defers to) planned for this branch or after it?
- Should the e2e script live in `flake/heavy/scripts/` (where it is now, next to the dev-env
  scripts) or move into the crate as a test?
- Is it acceptable for tests to depend on a live LND node (`.env`), or should the bln path be
  covered by the fake adaptor alone and the live run kept as an optional extra?
- Decided for iteration 1: JSON by default, with `--fmt text` as well (`cbor` later); pretty-printed; failure is a non-zero exit
  with the message on stderr and an empty stdout.
- Decided for iteration 1: a declined prompt exits non-zero.
