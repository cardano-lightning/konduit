# Heavy Cardano development flake

This flake contains the Cardano node/CLI, Kupo, Cardonnay, and process-compose
environment, as well as the NixOS preprod VM configuration. Its dependencies
are kept separate from the default repository development shell.

Run the following commands from the repository root. The first invocation may
ask you to trust the IOG binary cache configured by this flake.

## Start the local devnet

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'PC_DISABLE_TUI=true process-compose -D -f "$PROCESS_COMPOSE_YAML" -L "$RUN_DIR/process-compose-dev-env"'
```

Allow about 90 seconds for Cardonnay to start the local cluster and submit its
configuration transaction. Check readiness from another repository-root shell:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'for p in initialize-testnet kupo-utxo kupo-indexer konduit-indexer publish-reference-script konduit-server-merchant konduit-server-gateway; do process-compose process get "$p"; done'
```

Continue when `initialize-testnet`, both Kupo processes, and both servers report
`Ready`. `publish-reference-script` should report `Completed`; the indexer is a
scheduled process. Give the indexer one polling cycle after opening channels:
the schedule interval is 10 seconds, so the commands below wait 15 seconds.

## PlutusV3 cost model

Genesis can only carry the 251 PlutusV3 cost parameters V3 launched with, so
builtins added later (Aiken 1.1.24's Value builtins, e.g. `unValueData`) are
unpriced at start and scripts using them fail with an `OutOfExError`. The
`enact-plutusv3-cost-model` process votes the full model in through governance;
it completes about 4–7 minutes after the testnet is up, and nothing waits on it.
Check with `process-compose process get enact-plutusv3-cost-model`, or run
[`scripts/enact-plutusv3-cost-model.sh`](scripts/enact-plutusv3-cost-model.sh)
by hand against a running devnet (it is a no-op once enacted).

## Run configuration

Everything a run is configured with is collected in `$KONDUIT_CONFIGS_DIR`
(`.run/configs`). Files carrying secrets are owner-only (mode 600).

| File                                                         | Written by                    | Contents                                                                         |
| ------------------------------------------------------------ | ----------------------------- | -------------------------------------------------------------------------------- |
| `dev-shell.env`                                              | `dev-env-configs`             | the dev shell's exported variables (ports, dirs, paths, node socket)             |
| `repo/`                                                      | `dev-env-configs`             | snapshots of `.env`, `.env.admin`, `.env.bln`, `.env.bln.payee`                  |
| `faucet.{addr,skey,wallet}`                                  | `set-faucet-info`             | this testnet's faucet address and keys                                           |
| `.env.{consumer,gateway,merchant}`                           | `cln-demo-configs`            | wallet keys; kept across runs once written                                       |
| `{gateway,merchant}.toml`, `konduit-client.toml`, `secrets/` | `cln-demo-configs`            | Server rail config layers (`[cln]`), the consumer's client config, the demo keys |
| `konduit-host.toml`                                          | `publish-reference-script`    | server config layer: the host address the reference script is at                 |
| `konduit-server-{gateway,merchant}.toml`                     | each server                   | the server's own config layer (BLN is env, from `.env.bln`)                      |
| `cln-channels.env`                                           | `scripts/fund-cln-wallets.sh` | channel tags, URLs and wallet keys for the demo channels                         |

Wallet keys from the old `.run/cln-demo` are carried over on first start.

## Optional external BLN node

BLN is disabled unless `$KONDUIT_BLN_ENV_FILE` exists and selects a backend.
By default this is the repository-root `.env.bln`; keep that file user-owned
and out of version control. It uses shell `KEY=value` assignments. For LND:

```sh
KONDUIT_BLN_BACKEND=lnd
KONDUIT_BLN_URL=https://your-lnd-rest-host:8080
KONDUIT_BLN_MACAROON=<hex macaroon>
# Optional: KONDUIT_BLN_TLS=/path/to/tls.cert
```

For Core Lightning REST, use `KONDUIT_BLN_BACKEND=cln`, `KONDUIT_BLN_URL`, and
`KONDUIT_BLN_RUNE`, optionally `KONDUIT_BLN_BLOCK_TIME`. Override the file
location by exporting `KONDUIT_BLN_ENV_FILE` before entering the dev shell.
The gateway process maps these onto its server config's `[bln]` table, as env
(`KONDUIT_SERVER_BLN__*`).
The `validate-bln-config` process checks shape before gateway startup; it does
not probe node reachability. In a dev shell, verify credentials/reachability
with `cargo run -p bln-client --features cli -- health`, mapping the selected
server values to `LND_BASE_URL`/`LND_MACAROON` or `CLN_BASE_URL`/`CLN_RUNE`.
The gateway `/info` reporting `bln` means the rail is registered, not that the
external node is currently healthy. The merchant konduit-server is CLN-only.

### BLN payee node

A BLN payment needs somebody to pay: a second Lightning node, on the same
Bitcoin network as the gateway's, that issues the invoice. Describe it in
`.env.bln.payee` (override with `KONDUIT_BLN_PAYEE_ENV_FILE`), in the same
shape as `.env.bln`. No konduit process reads it; only `smoke-dual-rail.sh` does,
so its credentials need only create and look up invoices (an invoice-only
rune or macaroon). Open a direct channel from the gateway's node to the payee
node, with outbound liquidity on the gateway's side, so payments do not depend
on public testnet routing.

## Dual-rail smoke test

[`scripts/smoke-dual-rail.sh`](scripts/smoke-dual-rail.sh) pays through both
of the gateway's rails over the one consumer-to-gateway channel: 1000 lovelace
to the merchant over cln, then a payee-node invoice over bln. It funds the
wallets and opens the two demo channels if they are not open yet. Each rail
prints `PASS`, `SKIP` or `FAIL`; it exits non-zero at the first failure.
Without `.env.bln` and `.env.bln.payee` the bln half is skipped, not failed.

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/smoke-dual-rail.sh
```

or, inside a running deployment, `process-compose process start smoke-dual-rail`
(log in `.run/smoke-dual-rail.log`). Amounts are tunable with
`SMOKE_CLN_AMOUNT`, `SMOKE_BLN_INVOICE_MSAT`, and `SMOKE_BLN_INBOUND_LOVELACE`.

To make a single CLN payment by hand instead, from the consumer's client
directory (below):

```sh
cd .run/client && konduit-client-cli -y l2 cln --payee "http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT" --amount 1000
```

## Reproduce the CLN-backed channel lifecycle

The `fund-demo-wallets` process funds the three demo wallets on start (any
wallet below 15 ada gets 1000); top them up again with
`process-compose process start fund-demo-wallets`. Generate the channel
parameters (this also funds, if needed):

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'eval "$(flake/heavy/scripts/fund-cln-wallets.sh)"'
```

The rest runs inside the heavy shell, with `"$KONDUIT_CONFIGS_DIR/cln-channels.env"`
sourced and `konduit-client-cli` built (`cargo build -p konduit-client --features bln`,
binary in `target/debug`). The client runs from one directory per party, each
with a config written by [`write-client-config.sh`](scripts/write-client-config.sh):
`write-client-config.sh consumer` writes `.run/client`, `write-client-config.sh gateway`
writes `.run/client-gateway`.

Open the two channels. `l1 open` only queues; `l1 submit` signs and submits
(it asks first, unless `-y`):

```sh
(cd .run/client && konduit-client-cli l1 open --key consumer --tag "$KONDUIT_CONSUMER_GATEWAY_TAG" --adaptor gateway 10000000 && konduit-client-cli -y l1 submit)
(cd .run/client-gateway && konduit-client-cli l1 open --key gateway --tag "$KONDUIT_GATEWAY_MERCHANT_TAG" --adaptor merchant 10000000 && konduit-client-cli -y l1 submit)
```

The gateway server adopts gateway-to-merchant from the chain. Pay the merchant
over cln; `-y` lets it send the null squash the gateway needs first (without
`-y` it stops with `squash required`):

```sh
(cd .run/client && konduit-client-cli -y l2 cln --payee "http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT" --amount 1000)
```

Close and end each channel from its party's directory: `l1 close` and
`l1 submit`; then, once `status` shows the next step can run, `l1 elapse`,
`l1 end` or `l1 expire`, and `l1 submit`. A step the channel can't take yet
fails in one line naming what it can do (`can: …`). `l1 queue` shows what is
queued and in flight.

The demo environment remains running until stopped with:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command process-compose down
```

The helpers in [`scripts/`](scripts/): run by process-compose,
[`enact-plutusv3-cost-model.sh`](scripts/enact-plutusv3-cost-model.sh),
[`fund-demo-wallets.sh`](scripts/fund-demo-wallets.sh) and
[`smoke-dual-rail.sh`](scripts/smoke-dual-rail.sh) (which uses
[`fund-cln-wallets.sh`](scripts/fund-cln-wallets.sh) and
[`submit-null-squash.sh`](scripts/submit-null-squash.sh)); against a remote
devnet, [`setup-remote-channels.sh`](scripts/setup-remote-channels.sh),
[`test-l2-remote.sh`](scripts/test-l2-remote.sh); for the client, [`write-client-config.sh`](scripts/write-client-config.sh) and [`demo-invoice.sh`](scripts/demo-invoice.sh) (a bln invoice from the payee node).

For details on the preprod guest, see
[`nixos/README.md`](nixos/README.md).
