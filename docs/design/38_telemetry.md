# Telemetry: logs, health, metrics

Status (2026-12-07): conventions agreed; plan steps 1 to 3 done (metrics on the server; the
indexer not yet). Idea C of `docs/notes/subbit-port-scope.md`.

## Why not just port subbit's

Subbit's `subbit-telemetry` plumbing is sound: one `init_tracing`, a JSON line or a line for
people, `Line` counters, a Prometheus renderer, health/metrics routers. Its content is what
went wrong:

- **The message is prose and it's also the event's name.** `type` in the JSON is the message,
  so `"claim batch refused by the node; its claims are dropped"` is the name you group by. Prose
  drifts (`"tick failed, will retry next tick"` vs `"index tick failed"`), and some messages
  hold values, so they can't be grouped at all.
- **JSON inside strings.** `event = %event.log()` renders a `serde_json::Value` with Display,
  and the formatter guesses: a string that starts with `{` or `[` is parsed back into JSON.
  `record_debug` makes the same guess. That gives two encodings and a heuristic, and any value
  that happens to start with `[` gets reshaped.
- **No field vocabulary.** The same thing is called `error`, `message` and `why`, and `%id` is
  sometimes a tx id and sometimes a batch id.

Konduit was worse in its own ways (fixed in step 2): `log` and `tracing` mixed, values
interpolated into messages, `?Debug` dumps, and a secret logged in clear (the revealed preimage,
`server/data.rs`).

## Conventions

### 1. The message is a fixed event name

```rust
tracing::info!(tx = %id, claims = n, "claim.tx_submitted");
```

- It matches `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$`: `<area>.<what>`, lower snake case, a
  string literal, never formatted. Past tense for things that happened (`claim.tx_landed`,
  `index.synced`), noun for state reports (`claim.tick`).
- One name means one thing everywhere, so it is safe to grep, alert on, or count.
- Areas so far: `server`, `index`, `claim`, `unlock`, `fx`, `cln`, `bln`, `cardano`, `l2`
  (client), `l1` (client), `store` (client), `config`.

### 2. Fields are typed, flat, and from one vocabulary

- Values are numbers, bools, or `%Display`. **Never `?Debug`.** If a type has no good Display,
  give it one or log its parts.
- **Flat.** No JSON in a string and no nested objects. If an event needs structure, it has
  too much in it: split it into several events, or log the parts as fields. The formatter
  guesses nothing.
- **Option**: `x.map(tracing::field::display)`. A `None` field is left out.
- **Names** come from this table. A new name goes into the table in the same change.

| field              | value                                                         |
| ------------------ | ------------------------------------------------------------- |
| `keytag`           | channel keytag, hex                                           |
| `tag`              | channel tag, hex                                              |
| `tx`               | tx id, hex                                                    |
| `input`            | utxo ref, `<tx>#<ix>`                                         |
| `lock`             | htlc lock (hash), hex                                         |
| `index`            | squash/cheque index                                           |
| `squash_index`     | the current squash index, beside an `index` it is compared to |
| `amount`           | lovelace, number                                              |
| `owed`             | lovelace owed, number                                         |
| `ceiling`          | the most an amount may be, number                             |
| `gain`             | claim gain net of fees, number, may be negative               |
| `min_total`        | claim threshold, lovelace, number (as the config key)         |
| `n`                | a count, when the event name says what of                     |
| `<noun>s`          | a count of a named thing: `channels`, `locks`, `receipts`     |
| `pending_txs`      | count of submitted txs not yet landed or dropped              |
| `waiting_receipts` | count of receipts waiting to be claimed                       |
| `timeout`          | htlc timeout                                                  |
| `peer`             | rail peer id                                                  |
| `addr`             | listen or remote socket address                               |
| `path`             | filesystem path                                               |
| `content`          | file content, as written (e.g. a tx dump, hex)                |
| `method`           | HTTP method                                                   |
| `status`           | HTTP status code, number                                      |
| `elapsed_ms`       | duration, milliseconds, number                                |
| `error`            | the error, `{:#}` (the whole anyhow chain)                    |
| `version`          | `konduit_build_info::version!()`                              |

### 3. Errors are logged once, where they are handled

An error that is returned with `?` is not logged; the code that stops propagating it logs it,
as `error = %format_args!("{e:#}")`. A `warn!` and a returned `Err` for the same failure
is a bug.

### 4. Levels say whose fault it is

| level | meaning                                         | konduit examples                                    |
| ----- | ----------------------------------------------- | --------------------------------------------------- |
| error | this process is broken or losing data           | db write failed, commits not persisted, bind failed |
| warn  | a dependency or peer misbehaved; we go on       | node unreachable, claim tx dropped, CLN sync failed |
| info  | lifecycle and batch progress, at a bounded rate | started, claim submitted/landed, invoice created    |
| debug | per request, per item                           | one channel skipped, one squash decision            |
| trace | internals                                       | queue picks, size back-off                          |

A consumer sending a stale squash is not a warning: it is `debug`, and later a counter.

### 5. Secrets never appear

No keys, preimages, macaroons, runes, mnemonics, config values marked as secrets
(`*_file`), or receipt/channel dumps that might carry any of these. Log the `lock`, not the
secret. A secret type has no Display, and its Debug prints `<redacted>`.

### 6. Spans mark units of work; events carry only what is new

- A span per request (`server.request`: method, path, keytag), per tick (`index.sync`,
  `claim.tick`, `unlock.tick`, `fx.sync`, `cln.sync`), and per client command
  (`l1.open`, `l2.pay`, ...). Span names follow rule 1.
- Fields known when the span starts go on the span. Events inside don't repeat them.
- `#[instrument(skip_all, fields(..))]`; never the default, which Debug-prints every argument.

### 7. Who writes where

- Libraries emit `tracing` events only. They never install a subscriber and never print.
- Binaries call `konduit_telemetry::init(default_filter)` first thing. Output goes to stderr
  (stdout belongs to the client CLI's JSON output), one JSON object per event:
  `{"timestamp","level","target","event","fields","spans"}`. On a tty it is rendered for
  people instead: `<time> <LEVEL> <event> k=v k=v`, coloured. `LOG_FORMAT=json|text`
  overrides; colour follows `NO_COLOR`/`FORCE_COLOR`. `RUST_LOG` filters.
- wasm keeps `console_log`. The lib's `tracing` events reach it through tracing's `log`
  feature, enabled in `konduit-wasm` only.
- No actix access `Logger`. The `server.request` span plus one `server.responded` event at
  debug (`status`, `elapsed_ms`) replace it. A failed request is logged once: 5xx at error
  (`server.request_failed`), 4xx at debug (`server.request_rejected`).
- Devnet: process-compose gives the servers a pipe, so their wrapper sets `LOG_FORMAT=text`,
  and `FORCE_COLOR=1` when the TUI runs (the launcher exports `KONDUIT_PC_TUI`). Request
  logs are debug: `RUST_LOG=konduit_server=debug` to see them.
- cardano-sdk's tx dump (at info): native debug builds write files to `TX_DUMP_DIR` (default
  the working directory); wasm and release emit `cardano.tx_dump` (`path`, `content`).

## Health and metrics

- `GET /health` stays as it is (`{"version"}`, live). The devnet's readiness probe uses it.
- No `/health/ready` for now (dropped 2026-12-07): `/health` and the counters are enough.
- `GET /metrics` on its own optional listener (`telemetry.listen`; when unset, no listener).
  Prometheus text. Counters are not written by hand: `konduit_telemetry::metrics` counts
  every event whose message is an event name (rule 1), so a counter can't drift from its
  event: `claim.tx_landed` → `konduit_server_claim_tx_landed_total`. A counter appears once
  its event has fired. The counting layer has its own filter (the server: its crates down to
  debug), so `RUST_LOG` doesn't change what is counted. Bridged `log` records are not counted.
  Plus `konduit_server_build_info{version} 1` and `process_start_time_seconds`. No
  per-channel series. Not yet: the other `process_*` series (cpu, memory, fds).

## Plan

1. ~~`packages/util/telemetry` (`konduit-telemetry`)~~ done: `init`, the JSON and text
   formatter (flat, typed fields in written order, no guessing). Generic, like
   `konduit-config`: nothing konduit in it.
2. ~~Move every call site to these conventions~~ done: server, cln-rail, client, client-cli,
   wasm, cardano-sdk. No `log` left in our crates except wasm's `console_log` bridge. Leaks
   fixed: the revealed preimage, and `SigningKey`'s Debug (now `<redacted>`).
3. ~~Metrics on the server~~ done (`/metrics`, counters from events). The indexer: not yet.
