| L1 commands (`l1 open` / `add` / `close` / `elapse` / `end` / `expire` / `queue` / `submit` / `tx`) and the L1 half of `status` |# Testing konduit-client against a remote process-compose-dev-env

Run `process-compose-dev-env` on one machine (the dev host) and `konduit-client-cli` on another,
over SSH tunnels. Nothing from the dev env needs to run on the client machine.

**TL;DR (as of 2026-12-08):** tunnels up (5663, 5664, 1443, node socket forwarded to
`.run/testnet/state-cluster9/bft1.socket`), the dev host's demo configs (`.env.consumer`,
`.env.gateway`) copied to `.run/configs/`, then:

```sh
flake/heavy/scripts/setup-remote-channels.sh   # opens gateway->merchant and consumer->gateway if missing, consumer null squash
flake/heavy/scripts/test-l2-remote.sh          # one cln + one bln payment, checked
```

or walk through the demo by hand (below, "Demo walkthrough").

The dev host only has to be running with its wallets funded (it does that on start). No smoke run
is needed. After the dev host restarts or recreates the chain, run setup again. If
5663/5664 reset the connection while kupo answers, the servers on the dev host are down (for
example while it waits for new protocol params), not the tunnel.

## Tunnel

On the client machine, from the repo root (the scripts expect the socket in the repo; a
Claude Code session can't see the user's `/tmp`):

```sh
mkdir -p .run/testnet/state-cluster9
ssh -N -o StreamLocalBindUnlink=yes \
  -L 5663:127.0.0.1:5663 \
  -L 5664:127.0.0.1:5664 \
  -L 1443:127.0.0.1:1443 \
  -L $PWD/.run/testnet/state-cluster9/bft1.socket:/home/waalge/kompact/cardano-lightning/konduit/.run/testnet/state-cluster9/bft1.socket \
  user@devhost
```

| Forward                          | Needed for                                                                                                                                                     |
| -------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **5663** gateway konduit-server  | all L2 commands on the consumer channel (`l2 cln`, `l2 bln`, `l2 squash`), `status`, plus `l1 open`'s adaptor lookup                                           |
| **5664** merchant konduit-server | `l2 cln --payee http://127.0.0.1:5664`: the client fetches the invoice from the merchant directly, not through the gateway; the gateway->merchant channel's L2 |
| **1443** kupo (UTxO instance)    | L1 commands (`l1 open` / `add` / `close` / `step` / `tx`) and the L1 half of `status`                                                                          |
| **node socket** (Unix socket)    | the same. The `kupo-node` backend needs it as well as kupo: with kupo up and the socket missing, L1 fails with "failed to connect Kupo + node backend"         |

Without 1443 and the socket, `status` falls back to the cached L1 state (`l1_source: "cache"`)
and L2 payments on open channels still work.

Not needed: 1442 (the indexer's kupo) and 8100 (process-compose control API).

Notes:

- **Socket path:** assumed to be `bft1.socket`. Check on the dev host with
  `echo $CARDANO_NODE_SOCKET_PATH` inside the heavy dev shell.
- **`StreamLocalBindUnlink=yes`** deletes a leftover local socket file from a previous session, so ssh can
  bind again when you reconnect.
- **bln invoices** are not tunnelled: `flake/heavy/scripts/demo-invoice.sh <sats>` asks the LND
  node named in the repo `.env` (`LND_BASE_URL`, `LND_MACAROON`, quoted or not; never printed)
  over the internet and prints only the bolt11.

## Client config

`konduit-client-cli` reads `konduit-client.toml` from its working directory (or `--config`),
and env `KONDUIT_CLIENT_*` (`__` between nested keys) as per-setting overrides. It reads no
`.env` file. One dir per party, written by a script from the dev host's `.env.<role>`:

```sh
flake/heavy/scripts/write-client-config.sh            # consumer: .run/client
flake/heavy/scripts/write-client-config.sh gateway    # gateway:  .run/client-gateway
flake/heavy/scripts/write-client-config.sh [--force] [consumer|gateway] [dir]
```

Each dir gets `secrets/<role>.sk` (0600) and a `konduit-client.toml`: `wallet_key_file` (pays for
L1 txs; the same key, named explicitly), `[keys] <role>_file`, the adaptors (consumer: `gateway`
on :5663 and `merchant` on :5664; gateway: `merchant` only), `[cardano]` for kupo-node with
magic 42 and the absolute socket path, and `[state]`. It refuses to overwrite without
`--force`. Overrides: `GATEWAY`, `MERCHANT`, `KUPO`, `NODE_SOCKET`, `CONFIGS`.

- The demo keys are fixed, fake keys (`consumer_gateway_merchant` example): harmless, but the
  scripts still never print them.
- Where the validator is deployed comes from the adaptor's `/info`; `ref_script_host` overrides
  it (rarely needed; it changes whenever the devnet is recreated).
- The paying key needs an ada-only UTxO worth about 4.5 ADA (or up to three that add up to it)
  for collateral. The dev host funds the demo wallets on start.
- `cln` and `node` are on by default; `l2 bln` needs the client built with `--features bln`.

## State the client keeps

Under `.konduit/` in the client dir (paths in `[state]`; `.json` / `.toml` paths are written in
that format, anything else CBOR):

| File                              | Holds                                               | If you delete it                                     |
| --------------------------------- | --------------------------------------------------- | ---------------------------------------------------- |
| `cheque-book.cbor` (+ `.journal`) | the cheques we have signed, by lock                 | the client could sign a lock it already signed       |
| `cache.cbor`                      | adaptor infos, one snapshot per channel (L1 and L2) | nothing lost: `adaptor info` and `status` refetch it |
| `history.cbor`                    | events (submitted txs, observed stages, payments)   | the record is gone; nothing else depends on it       |

`state dump <cheque-book|cache|history> --to json|toml|cbor` prints one to stdout.

**Recreating the devnet** changes adaptor keys, the host address and which channels exist.
Delete the cache before the next run.

## Demo walkthrough

Starts from no consumer channel. The gateway->merchant channel must exist for `l2 cln` (the
gateway routes the payment over it; without it the merchant answers `503 rail-unavailable ...
No channel`, relayed by the gateway). Open it, and only it, with:

```sh
flake/heavy/scripts/setup-remote-channels.sh --gateway-only
```

Build once, before the demo (`demo-invoice.sh` uses `$BLN_CLI` if set, else builds bln-cli):

```sh
cargo build -p bln-client --features cli
cargo build -p konduit-client --features bln
export BLN_CLI=$PWD/target/debug/bln-cli
K=$PWD/target/debug/konduit-client-cli
INVOICE=$PWD/flake/heavy/scripts/demo-invoice.sh
flake/heavy/scripts/write-client-config.sh     # once; .run/client
cd .run/client
```

Then, from `.run/client` (add `--fmt text` to any command for a person; json is the default;
without `-y` each submit and payment asks to confirm):

```sh
$K info                                                    # key names, verification keys, wallet address
$K status                                                  # wallet balance, adaptors, our channels (none yet)
$K l1 open --key consumer --tag @demo --adaptor gateway 10000000   # queues the open: nothing signed yet
$K l1 queue                                                # what's queued
$K l1 submit                                               # build, show, ask, sign, submit what's queued
$K status       # repeat until the channel shows l1.stage "Opened" and l2_status no_squash or fetched
                # (not_seen: the gateway's indexer hasn't seen it yet, ~10 s)
$K l2 cln --payee http://127.0.0.1:5664 --amount 1000     # pay the merchant through the gateway
$K l2 bln --invoice "$($INVOICE 300)" --amount 1000000    # pay a 300 sat Lightning invoice
$K status                                                  # squash amount and spendable moved
$K l1 close --channel tag:@demo && $K l1 submit
$K status       # step.action / step.ready / step.after_ms: which step comes next, and when (an estimate)
$K l1 end --channel tag:@demo && $K l1 submit           # Responded: end; Closed: `l1 elapse` once the period is up
```

- `l2 bln --amount` is the principal in lovelace before fees, and is required: too little is
  unroutable, too much overpays the gateway. 1000000 for a 300 sat invoice worked at the
  devnet's FX (2026-12-08); use the invoice's value at the gateway's rate plus a little
  headroom.
- L1 is two-phase: `l1 open|add|close|elapse|end|expire` each queue one step on one channel
  (checked against its stage on chain, signing nothing); `l1 submit` puts what can go in a tx now
  into one, and nothing else: no other channel is stepped. What can't go in yet (a close period not
  up, a tx of ours still in flight on it) stays queued and is listed. `l1 queue` shows the queue and
  the submitted txs not yet seen landing; `l1 unqueue --channel|--all|--txid` drops from it.
  The queue is `[state] queue` (`.konduit/queue.cbor`).
- The gateway responds to a close at once (seen live: `Responded` right after `l1 close`), so
  the next step is usually `l1 end`, not `l1 elapse`.
- More than one open channel (say `@consumer-gateway` from a full setup run) means L2 commands
  and `l1 close` need `--channel tag:@demo`, or `--channel <keytag prefix>`. `tag:` matches
  closed channels too, so a second demo on the same key wants a new tag (`@demo2`).

### Nothing implicit: prompts, `-y` and `[policy]`

The CLI does only what a command says. Anything else a command needs first is an error naming
it, unless `-y` or a `[policy]` setting allows it. Errors are one line, exit 1 (bad flags: exit
2), and carry no hints: this section is the help.

- **`squash required: it holds none from us yet`** (from `l2 cln|bln|quote`): the adaptor takes
  no quote on a channel until it holds a squash from us (on a fresh channel, the null squash; it
  also applies when ours is out of date). Send it with `l2 squash`, or let the payment do it:
  `-y`, or `[policy] squash = "auto"`.
- **`-y`** answers yes to every prompt of that one command: pay the quote, sign the squash or
  squash proposal, submit the L1 tx. Without it, each is asked on stderr (`Pay 0.003882 ada?
[y/N]`); a no fails with `declined: nothing was paid|signed|submitted`.
- **`[policy]`** in `konduit-client.toml` decides some of those without asking, without `-y`:

  ```toml
  [policy]
  max_fee = 5000      # lovelace: a quote whose fee is at most this is paid unasked
  squash = "auto"     # "manual" (default): a payment needing a squash fails; "auto": it
                      # squashes first, and squash proposals are signed unasked
  ```

- **`quote failed: no route found`**: the adaptor can't pay onward to that payee (for cln: the
  gateway has no Opened channel with the merchant). The gateway's log has the detail
  (`cln.quote_failed`).

### Commands that went

| was                              | now                                                        |
| -------------------------------- | ---------------------------------------------------------- |
| `sync`, `l2 info`                | `adaptor info [name]`                                      |
| `cache show`, `cache log`        | `state dump cache\|history --to json`                      |
| `cache gc`                       | `state prune --older-than-days N`                          |
| `l1 channels`                    | `status` (lists our channels; `select` settles an adaptor) |
| `l2 pay`                         | `l2 cln` / `l2 bln`                                        |
| `l1 step`                        | `l1 elapse\|end\|expire --channel …`, then `l1 submit`     |
| `l1 open\|add\|close` submitting | they queue; `l1 submit` sends (`l1 queue` to look first)   |

The cache is recoverable, the rest is not:

```sh
rm .konduit/cache.cbor
$K adaptor info  # every named adaptor's /info
$K status        # same channels, stages and squashes as before, from chain and adaptors
$K state dump history --to json
```

## Rerunning the L2 tests

From anywhere in the repo, with the tunnels up and the channels open (`setup-remote-channels.sh`
without `--gateway-only` opens the consumer's `@consumer-gateway` too):

```sh
flake/heavy/scripts/test-l2-remote.sh            # one cln + one bln payment
flake/heavy/scripts/test-l2-remote.sh --no-bln   # skip bln (no LND in .env, or to save budget)
flake/heavy/scripts/test-l2-remote.sh --no-cln
```

It pays from `.run/client` (written if missing), on the Opened consumer channel tagged
`$CONSUMER_TAG` (default `@consumer-gateway`), with that dir's state. It sends a null squash if
the gateway has none yet, makes a 300 sat invoice with `demo-invoice.sh`, pays both, checks
`sha256(secret) == lock` against the `Committed` events in the history (`state dump history`), and checks that the
channel's squash amount (from `status`) moved by at least the expected debit (amount plus each
hop's `/info` flat fee: cln pays two hops, bln one). It prints `PASS` and exits 0, or prints
`FAIL: <reason>` and exits non-zero. Each full run spends about 1.0 ADA of the ~10 ADA channel.
It does not check the gateway->merchant total or LND settlement, and it does not touch L1.
Overrides: `CONSUMER_DIR`, `CONSUMER_TAG`, `CLN_AMOUNT`, `BLN_SATS`, `BLN_AMOUNT`, `GATEWAY`,
`MERCHANT`.

**Build order.** Older notes say building `bln-client` rebuilds `konduit-client` without `bln`
and drops the `l2 bln` subcommand (`unrecognized subcommand 'bln'`); not rechecked. The script
makes the invoice first and builds the client last; by hand, build `bln-client` first.

**Checking by hand**

- Each payment prints `{"channel": ..., "ask": ..., "quote": ..., "outcome": {"Success": "<secret>"}, "squash": ...}`.
  `sha256(secret)` (hex-decoded) equals the lock: `$K state dump history --to json` lists each `Committed`
  event with its `lock`.
- `status` shows each channel's `l2.squash_amount` and `squash_index`. A cln payment of 1000
  debits 1000 plus both hops' flat fee (1441 each on the devnet now: 3,882) on
  consumer->gateway; a bln payment debits its principal plus the gateway's fee. The
  gateway->merchant channel's numbers: `status` from `.run/client-gateway`.

**Pitfalls seen**

- The route is `POST /pay/{rail}/commit`. `/pay/{rail}/pay` no longer exists, and a client
  built before that rename gets a `404` with an empty body.
- Never `cat` or print `.env` or `.run/configs/.env.*`: `.env` holds LND macaroons. Extract only
  the values you need.
- Someone else may be driving the same devnet: the adaptors can already be ahead of a null
  squash, in which case it settles 0 cheques. That is fine.
- A BLN invoice is single use. Make a new one for each payment.
- `l1 open` on a tag that already has a channel makes a second channel with the same keytag;
  `--channel` can't tell them apart. `setup-remote-channels.sh` checks `status` first.

### Last checked

A dated log, kept as written: entries before 2026-12-08 use the old client config (`KONDUIT_*`
env, `.konduit-*.cbor` in the working dir, `.run/cln-demo/`), which is gone.

On 2026-11-23, from the machine the Claude Code session runs on:

- Reachable: gateway `127.0.0.1:5663` (rails `bln` and `cln`, flat fee 10000, close period 30 s),
  merchant `127.0.0.1:5664` (rail `cln`), kupo `127.0.0.1:1443`.
- Working against those live adaptors: `config add`, `sync`, `select`, `cache show`.
- **Blocked, L1:** `/tmp/konduit-node.socket` does not exist, so `l1 channels` fails to connect
  kupo + node.
- **Blocked, L2 payments:** no consumer key and tag for an open channel are available on this
  machine (no `.run/` directory here, and no `KONDUIT_*` variables set).
- **The repo's `.env*` files are not for this devnet.** `.env` is a preprod konduit-server setup
  (`KONDUIT_NETWORK=preprod`, a Blockfrost project id, LND test nodes, a preprod
  `KONDUIT_HOST_ADDRESS`), and `.env.consumer` holds a different key with tag `abcd`. Asked
  with that key and tag, the live gateway answers `No channel`, and its `/info` host address
  differs from the one in `.env`. `cln-channels.env` is not on this machine at all (it lives in
  `.run/` on the dev host).
- **2026-11-23, later:** `consumer.env` and `cln-channels.env` are now at the repo root (untracked).
  With them: the gateway answers `No channel` for the demo consumer key and tag; kupo shows no
  unspent outputs at the validator (`6e972cef…`) and none at `KONDUIT_CONSUMER_ADDRESS`; the node
  socket is still missing. So no channel is open yet, and this machine can't open one without the
  node socket.
- **What is still needed:** the channel opened and given its first null squash (run
  `flake/heavy/scripts/smoke-dual-rail.sh` on the dev host), or the node-socket forward so
  `l1 open` can be run from here. The host address is not needed: the gateway's `/info` supplies it.
- **`.run/` here is config only.** It now holds `cln-channels.env`, `cln-demo/` (`consumer.env`,
  `.env.{consumer,gateway,merchant}`, `gateway.toml`, `merchant.toml`, an empty
  `commits.gateway.json`) and `cargo-target-cln-demo/`. There is no `.run/testnet/` (the node's
  state, and so no `bft1.socket`): the chain itself runs on the dev host. The gateway still
  answers `No channel` and kupo still shows nothing at the validator.
- **2026-11-23, tested end to end (L2 only):** both channels were open by then. `submit-null-squash.sh`
  ran clean from here (it only needs `.run/cln-demo/` and ports 5663/5664). `l2 cln --payee
http://127.0.0.1:5664 --amount 1000` first got a `404` on `POST /pay/cln/pay`: the running servers
  serve `POST /pay/{rail}/commit`, and `/pay/{rail}/pay` is gone. The checkout now uses
  `/commit` (client, server, the cln rail's outbound call, and the plan docs). Retried:
  `Success`, consumer→gateway 2,031,000 → 2,052,000 (index 3), gateway→merchant 11,000 → 22,000
  (index 2). L1 (open, close, balances, teardown) remains untested from here: no node socket,
  no `cardano-cli`, no faucet key.
- **2026-11-23, later: full L2 run, both rails.** After the smoke run had funded and opened both
  channels: `l2 bln` for 1,000,000 lovelace (invoice of 300,000 msat from the `.env` LND node;
  quote fee 10,000, max debit 1,010,000) returned `Success`, and then three rounds of one cln
  (1000) plus one bln (1,000,000) payment each, six in all, every one `Success` with
  `sha256(secret)` equal to its lock. consumer→gateway ended at 6,155,000 (index 10) and
  gateway→merchant at 55,000 (index 5), matching the debits above. Not confirmed: that the LND
  node shows the invoices as settled. Still untested from here: L1 (open, close, balances,
  teardown), for want of the node socket, `cardano-cli` and the faucet key.
- **2026-11-24: `test-l2-remote.sh` written and passing.** Three runs; the last one was a full
  PASS (cln + bln, both locks matched). consumer→gateway went 3,146,000 → 4,177,000, so about 4.18 ADA of the ~10 ADA is used and about 5.8 ADA
  remains, which is about five more runs. L1 still untested: no node socket.

- **2026-12-06: L1 driven from the client machine, then full PASS.** The dev host had enacted
  a new PlutusV3 cost model (`enact-plutusv3-cost-model.sh`) on a fresh chain, so there were no
  channels. The demo wallets were already funded (50 ADA each). From here: `l1 open` 10 ADA on
  both channels, null squash on both, `test-l2-remote.sh` PASS (cln and bln), then
  **`l1 add 1000000` succeeded** (consumer→gateway 10 → 11 ADA). That is the first validator
  run on this devnet, so the cost-model blocker below is resolved. Those steps are now
  `setup-remote-channels.sh`. Configs now come from `.run/configs/` (keys unchanged from
  `.run/cln-demo/`, which the scripts fall back to). Still untested from here: `l1 close` and
  `l1 step`.

- **2026-12-07: everything after `2dcdb7f` live, at `f1b0da0`.** setup + `test-l2-remote.sh`
  PASS. Server subs failed until the servers were restarted: they had cached the genesis
  cost model (251 entries) from before `enact-plutusv3-cost-model` finished; the devnet now
  starts them after it. Then subs, respond after `l1 close`, `l1 step`, `l1 add` and `l1 tx`
  (Open, Close, Elapse) all landed. `l1 tx` is driven under a pty (`script -qec`), with
  keystrokes timed; both key prompts list the known keys first. Both demo channels were
  ended afterwards: run setup again. Detail: `docs/notes/subbit-port-scope.md`, "Progress".

### L1 `add` from the client machine: blocked on the devnet's cost model (2026-11-24). RESOLVED 2026-12-06, see above

Goal was `l1 add` on consumer→gateway and gateway→merchant, built the tx2 way (`StagedTx` +
`Want::Add`, no interactive prompt). **Not achieved; nothing was submitted, no funds moved.**

Setup that works, for next time:

- The tunnel's Unix socket must be somewhere the Claude Code session can see. Its `/tmp` is
  private, so a socket in the user's `/tmp` is invisible. The forward landed at
  `.run/testnet/state-cluster9/bft1.socket` in the repo, which works:
  `KONDUIT_NODE_SOCKET=$PWD/.run/testnet/state-cluster9/bft1.socket`.
- With `KONDUIT_CARDANO_BACKEND=kupo-node`, `KONDUIT_NETWORK=42`, `l1 channels` works (consumer
  channel Opened, 10 ADA).
- Run from a scratch directory, not the repo root: the repo's `.env` is preprod and sets a stale
  `KONDUIT_HOST_ADDRESS` ("no konduit reference script at addr_test1vrq0…").
- Build with `--features node,bln`.

What blocks it, in order of discovery:

1. `uplc 1.1.22` could not decode the validator (`Default Function not found - 99`; builtin 99 is
   `UnValueData`). Fixed by bumping `uplc` to 1.1.24 (workspace `Cargo.toml`) and `bitvec` to
   1.1.1 (`Cargo.lock`).
2. The node rejected a 5-minute validity window with `PastHorizon` (devnet horizon is about a
   minute ahead of the tip). Fixed: `l1::window()` is now ±30 s.
3. **Open.** The node rejects the script as overspending its budget. The devnet's PlutusV3 cost
   model has **251 entries**; `uplc` expects 350, and the extra ones price the newer builtins.
   The node's own error shows a next-step cost near `i64::MAX`, which looks like the "no price"
   placeholder. With the node's real cost model, local evaluation reproduces this
   (`OutOfExError`). So the validator, which uses builtin 99, cannot run on this devnet. This is
   inferred, not confirmed on the node.

To unblock, either (a) give the devnet a Conway genesis (or protocol version) whose PlutusV3
cost model includes the newer builtins (that config is not in this repo's `flake`; it is made on
the dev host), or (b) recompile the validator without that builtin and redeploy the devnet.
Then rerun `l1 add 5000000` (consumer key, `--server-url http://127.0.0.1:5663`) and the same
with the gateway key and tag `gateway-merchant` against :5664.

Uncommitted changes from this attempt (all build with `--features node,bln`; the whole workspace,
including wasm, was not rebuilt after the `uplc` bump):

- `packages/konduit/client/src/l1.rs`: new `Client::add` (tx2-based) and `window()`;
  `session.rs` `add` calls it; `konduit-tx2` added to the client's `Cargo.toml`.
- `packages/cardano/sdk/src/cardano/transaction/builder.rs`: a locally failing script now fails
  the build with its error and traces (it was ignored), and evaluation uses the node's PlutusV3
  cost model instead of the evaluator's default.
- `Cargo.toml` / `Cargo.lock`: `uplc` 1.1.24, `bitvec` 1.1.1.
- Also noted: `tx2`'s `StagedTx::build` maps every builder error to `BuildError::Balancing`
  and drops the cause; worth keeping the cause so errors like the above show up. Fixed
  2026-12-06: now `BuildError::Build(String)` with the full chain, script traces included.
