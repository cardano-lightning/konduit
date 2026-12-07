# Testing konduit-client against a remote process-compose-dev-env

Run `process-compose-dev-env` on one machine (the dev host) and `konduit-client-cli` on another,
over SSH tunnels. Nothing from the dev env needs to run on the client machine.

**TL;DR (as of 2026-12-07):** tunnels up (5663, 5664, 1443, node socket forwarded to
`.run/testnet/state-cluster9/bft1.socket`), demo configs copied to `.run/configs/`, then:

```sh
flake/heavy/scripts/setup-remote-channels.sh   # opens both channels if missing (L1), null squashes
flake/heavy/scripts/test-l2-remote.sh          # one cln + one bln payment, checked
```

The dev host only has to be running with its wallets funded (it does that on start). No smoke run
is needed. After the dev host restarts or recreates the chain, run setup again. If
5663/5664 reset the connection while kupo answers, the servers on the dev host are down (for
example while it waits for new protocol params), not the tunnel.

## Tunnel

On the client machine:

```sh
ssh -N -o StreamLocalBindUnlink=yes \
  -L 5663:127.0.0.1:5663 \
  -L 5664:127.0.0.1:5664 \
  -L 1443:127.0.0.1:1443 \
  -L /tmp/konduit-node.socket:/home/waalge/kompact/cardano-lightning/konduit/.run/testnet/state-cluster9/bft1.socket \
  user@devhost
```

| Forward                          | Needed for                                                                                                                                                                    |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **5663** gateway konduit-server  | all L2 commands (`l2 cln`, `l2 bln`, `l2 squash`), plus `l1 open`'s adaptor lookup                                                                                            |
| **5664** merchant konduit-server | `l2 cln --payee http://127.0.0.1:5664`: the client fetches the invoice from the merchant directly, not through the gateway                                                    |
| **1443** kupo (UTxO instance)    | only for L1 commands (`l1 channels` / `open` / `add` / `close` / `step`)                                                                                                      |
| **node socket** (Unix socket)    | only for L1 commands. The `kupo-node` backend needs it as well as kupo: with kupo up and the socket missing, `l1 channels` fails with "failed to connect Kupo + node backend" |

If you only test L2 payments over channels that are already open, 5663 and 5664 are enough.

Not needed: 1442 (the indexer's kupo) and 8100 (process-compose control API).

Notes:

- **Socket path:** assumed to be `bft1.socket`. Check on the dev host with
  `echo $CARDANO_NODE_SOCKET_PATH` inside the heavy dev shell.
- **`StreamLocalBindUnlink=yes`** deletes a leftover local socket file from a previous session, so ssh can
  bind again when you reconnect.
- **bln invoices** are not tunnelled. Create them on the BLN payee node directly with `bln-cli`
  and `.env.bln.payee` (see `flake/heavy/README.md`). That goes over the internet, not through the
  tunnel.

## Client environment

```sh
# Copy these two lines from .run/cln-demo/consumer.env on the dev host
export KONDUIT_SIGNING_KEY=<from consumer.env>
export KONDUIT_TAG=636f6e73756d65722d67617465776179   # "consumer-gateway"
export KONDUIT_SERVER_URL=http://127.0.0.1:5663

# Only needed for L1 commands
export KONDUIT_CARDANO_BACKEND=kupo-node
export KONDUIT_KUPO_URI=http://127.0.0.1:1443
export KONDUIT_NODE_SOCKET=/tmp/konduit-node.socket
export KONDUIT_NETWORK=42                              # CARDANO_NODE_NETWORK_ID
```

- The signing key is a fixed, fake demo key (`consumer_gateway_merchant` example), so copying it is harmless.
- `KONDUIT_HOST_ADDRESS` is no longer needed: with `--server-url` the client reads where the
  validator is deployed from the adaptor's `/info` (`tx_help.host_address`). Set it
  (from `.run/cln-channels.env`) only to override that. It changes whenever the devnet is
  recreated.
- `KONDUIT_WALLET_KEY` (new, optional) is the key that pays for L1 transactions. It defaults to
  the signing key. The paying key needs an ada-only UTxO worth about 4.5 ADA (or up to three
  that add up to it) for collateral.
- The `kupo-node` / `node` backends need the client built with the `node` feature. Otherwise
  only Blockfrost is available, and that can't see the local devnet.
- The client loads `.env.consumer` and then `.env` from the **current directory**, if present.
  Values there are used silently, and shown by `--help`. Run from a directory without them (or
  set the variables explicitly) so you know which key and server you're using.

## State the client keeps

Each run reads and writes files in the current directory, so use a scratch directory per scenario
(or override the paths with `--config`, `--cache`, `--cheque-book`):

| File                                       | Holds                                                                             | If you delete it                                              |
| ------------------------------------------ | --------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| `.konduit-config.cbor`                     | the adaptor urls we know                                                          | `config add` them again (`--server-url` adds its url for you) |
| `.konduit-cache.cbor`                      | adaptor info, channels the chain showed, which adaptor serves each, activity logs | nothing lost; refetched with `sync` and `l1 channels`         |
| `.konduit-cheque-book.cbor` (+ `.journal`) | the cheques we have signed, by lock                                               | the client could sign a lock it already signed                |

**Recreating the devnet** changes adaptor keys, the host address and which channels exist.
Delete the cache (and the config, if the urls changed) before the next run, or `select` will
refuse a url whose key no longer matches the channel.

## Examples

Channels must be open and have a first (null) squash. On the dev host,
the remote's smoke test run does both (see "What a Claude Code session needs").

```sh
B="cargo run -q -p konduit-client --features node,bln --"

# who the gateway is, and remember it
$B -y sync

# cln: pay the merchant through the gateway
$B -y l2 cln --payee http://127.0.0.1:5664 --amount 1000

# bln: pay an invoice created on the BLN payee node
$B -y l2 bln --invoice <bolt11> --amount 2000000

# squash
$B -y l2 squash

# L1: find our channels and the adaptor serving each (needs the node socket forward)
$B -y l1 channels
```

Drop `-y` to see the quote and confirm interactively. The binary is `konduit-client-cli`.

## What a Claude Code session needs to test against it

Everything below must be true on the machine the session runs on. Nothing here is a secret
(the demo keys are fake), so none of it needs to go through the chat; set it in the shell or in
a file the session can read.

1. **The tunnels are up on that machine.** Check:
   ```sh
   curl -s -m 5 http://127.0.0.1:5663/info | head -c 100   # gateway
   curl -s -m 5 http://127.0.0.1:5664/info | head -c 100   # merchant
   curl -s -m 5 http://127.0.0.1:1443/health | head -3     # kupo (L1 only)
   ls -l /tmp/konduit-node.socket                          # node socket (L1 only)
   ```
2. **Channels are open.** _Since 2026-12-06 `setup-remote-channels.sh` does this from the
   client machine, over the node socket forward. Only funding still needs the dev host. The
   rest of this item is the older route._ The remote has done a smoke test run first. This is what funds the wallets and opens the
   channels, and nothing on the client machine can: the faucet key, `cardano-cli` and the node
   socket are on the dev host. The run must have (a) funded the consumer, gateway and merchant
   wallets, and (b) opened both channels, consumer→gateway (`consumer-gateway`) and
   gateway→merchant (`gateway-merchant`), about 10 ADA each. (The dev host's script is
   `smoke-dual-rail.sh`. It is not in this checkout's `flake/heavy/scripts/`, which has
   `fund-cln-wallets.sh` and the manual `l1 open` steps in the README.) A client-only session
   can do the first null squash afterwards, with `submit-null-squash.sh`. Without a smoke run
   the gateway answers `No channel`, and only the keyless commands (`config`, `sync`,
   `select`, `cache`) can be tried.
   Also needed: the consumer key and tag, from `.run/cln-demo/consumer.env` (synced here).
3. **A build with `--features node,bln`** (`cln` is on by default).
4. **A scratch working directory** with no stray `.env` / `.env.consumer`, and fresh state files
   (see above), so a run starts from a known state. Keep the same directory across the steps of
   one scenario, so the cheque book remembers what was signed.
5. **For `l2 bln`: a BOLT11 invoice** from the BLN payee node, handed to the session. It can't
   be made through the tunnel.
6. **For L1 commands:** the node socket forward, `KONDUIT_NETWORK=42`, and a paying key with
   funds (the signing key by default, or `KONDUIT_WALLET_KEY`).

## Rerunning the L2 tests

**Quick start: run the script.** From anywhere in the repo, with the tunnels up (5663, 5664) and
the smoke run done:

```sh
flake/heavy/scripts/test-l2-remote.sh            # one cln + one bln payment
flake/heavy/scripts/test-l2-remote.sh --no-bln   # skip bln (no LND in .env, or to save budget)
flake/heavy/scripts/test-l2-remote.sh --no-cln
```

It uses a fresh scratch state dir, reads the demo key from `.run/cln-demo/consumer.env` and the
LND values from `.env` (never printed), and does everything below: preflight, null squash, an
invoice, both payments, `sha256(secret) == lock`, and a check that the consumer→gateway total
moved by at least the expected debit (amount plus each hop's `/info` flat fee: cln pays two hops, bln one). It prints `PASS` and exits 0,
or prints `FAIL: <reason>` and exits non-zero (`No channel` means the remote needs a smoke run;
an unreachable gateway/merchant means the tunnel is down). Each full run spends about 1.03 ADA
of the ~10 ADA channel. It does not check the gateway→merchant total or LND settlement, and it
does not touch L1.

**Build order matters.** `cargo run -p bln-client` and `submit-null-squash.sh` both rebuild
`konduit-client` without `bln`, which silently drops the `l2 bln` subcommand
(`unrecognized subcommand 'bln'`). The script builds with `--features bln` last. If you run the
steps by hand, do the same, just before the payments.

The client prints a non-JSON `quote = ...` line before the JSON result, so don't pipe its stdout
straight into `jq`.

The manual steps follow, for when you need to deviate. Everything runs from the repo root against
the tunnelled gateway and merchant. Use a scratch state directory so the cheque book, config and
cache start empty, and reuse it for every step of one run.

```sh
# 0. Is a channel there? (GET only.) "no receipt: submit a null squash first" or a squash
#    object means yes. "No channel" means the smoke run hasn't happened.
set -a; . .run/cln-demo/consumer.env; set +a
KT=$(target/debug/konduit-client-cli info | tail -1)
curl -s -H "KONDUIT: $KT" http://127.0.0.1:5663/pay/konduit/squash

# 1. Build WITH bln. A plain `cargo build -p konduit-client` drops the bln subcommand.
cargo build -p konduit-client --features bln

# 2. Scratch state, and the demo consumer's key and tag.
S=$(mktemp -d)
export KONDUIT_CONFIG=$S/config.cbor KONDUIT_CACHE=$S/cache.cbor KONDUIT_CHEQUE_BOOK=$S/book.cbor
set -a; . .run/cln-demo/consumer.env; set +a      # KONDUIT_SIGNING_KEY, KONDUIT_TAG, KONDUIT_SERVER_URL
B=target/debug/konduit-client-cli

# 3. First null squash on both channels (pure L2). Reuse the existing build.
CLN_DEMO_CONFIG_DIR=$PWD/.run/cln-demo KONDUIT_SERVER_GATEWAY_PORT=5663 KONDUIT_SERVER_MERCHANT_PORT=5664 \
  CARGO_TARGET_DIR=$PWD/target flake/heavy/scripts/submit-null-squash.sh

# 4. cln payment, consumer -> gateway -> merchant.
RUST_LOG=info $B -y l2 cln --payee http://127.0.0.1:5664 --amount 1000

# 5. bln payment. Make an invoice on the LND node in .env (about 1 ADA = 300,000 msat at the
#    FX_* rates there), then pay it. Read the two values without echoing .env: it holds
#    macaroons.
export LND_BASE_URL=$(sed -nE 's/^LND_BASE_URL[[:space:]]*=[[:space:]]*"(.*)"[[:space:]]*$/\1/p' .env | head -1)
export LND_MACAROON=$(sed -nE 's/^LND_MACAROON[[:space:]]*=[[:space:]]*"(.*)"[[:space:]]*$/\1/p' .env | head -1)
INV=$(cargo run -q -p bln-client --features cli -- invoice --amount-msat 300000 --description "demo" | jq -r .bolt11)
$B -y l2 bln --invoice "$INV" --amount 1000000       # drop -y to see the quote first
```

**Checking the result**

- Each payment prints `Success` and the secret. `sha256(secret)` (hex-decoded) should equal the
  lock: `$B cache log l2 | jq` shows each `Commit` with its `lock`.
- The channel totals move by the debit: a cln payment of 1000 debits 21,000 lovelace on
  consumer→gateway and 11,000 on gateway→merchant (a flat fee of 10,000 at each hop then; the devnet now charges 1441, so 3,882 and 2,441); a bln payment
  of 1,000,000 debits 1,010,000 on consumer→gateway only. Read them with the GET in step 0
  (`"current":{"body":{"amount":…,"index":…}}`), using the gateway's key and tag
  `gateway-merchant` against :5664 for the second channel.

**Budget.** Each channel holds about 10 ADA. A round of one cln plus one bln payment uses about
1.03 ADA on consumer→gateway. At the last check about 6.16 ADA was used and about 3.84 ADA was
left, so one more round of three fits, and then the remote needs a fresh smoke test run.

**Pitfalls seen**

- The route is `POST /pay/{rail}/commit`. `/pay/{rail}/pay` no longer exists, and a client
  built before that rename gets a `404` with an empty body.
- Never `cat` or print `.env`: it holds LND macaroons. Extract only the values you need.
- `--help` prints the current values of `KONDUIT_*` environment variables, including the
  signing key.
- The repo's `.env` and `.env.consumer` are for a different (preprod) setup. Use
  `.run/cln-demo/consumer.env`.
- Someone else may be driving the same devnet: the adaptors can already be ahead of a null
  squash, in which case it settles 0 cheques. That is fine.
- A BLN invoice is single use. Make a new one for each payment.

### Last checked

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
