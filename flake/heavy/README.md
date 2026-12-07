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
`KONDUIT_BLN_RUNE`. Optional settings are `KONDUIT_BLN_BLOCK_TIME` and the
helper amounts `KONDUIT_BLN_INVOICE_AMOUNT_MSAT` (default 1000000) and
`KONDUIT_BLN_INBOUND_AMOUNT_LOVELACE` (default 2000000). Override the file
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
shape as `.env.bln`. No konduit process reads it; only the helpers below do,
so its credentials need only create and look up invoices (an invoice-only
rune or macaroon). Open a direct channel from the gateway's node to the payee
node, with outbound liquidity on the gateway's side, so payments do not depend
on public testnet routing.

After funding/opening the consumer-to-gateway channel and submitting initial
squashes as described below, run the separate consented helper. It creates a
fresh invoice on the payee node and invokes `l2 bln` without `--yes`, showing
the quoted fee, maximum debit, and timeout for approval:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/submit-bln-payment.sh
```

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

To make a single CLN payment by hand instead:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'cargo run -q -p konduit-client -- --config "$CLN_DEMO_CONFIG_DIR/konduit-client.toml" -y l2 cln --payee "http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT" --amount 1000'
```

## Reproduce the CLN-backed channel lifecycle

The `fund-demo-wallets` process funds the three demo wallets on start (any
wallet below 15 ada gets 1000); top them up again with
`process-compose process start fund-demo-wallets`. Generate the channel
parameters (this also funds, if needed):

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'eval "$(flake/heavy/scripts/fund-cln-wallets.sh)"'
```

Open the consumer-to-gateway and gateway-to-merchant channels with
`konduit-client`:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'source "$KONDUIT_CONFIGS_DIR/cln-channels.env"; KONDUIT_CLIENT_SIGNING_KEY="$KONDUIT_CONSUMER_WALLET" KONDUIT_CLIENT_TAG="$KONDUIT_CONSUMER_GATEWAY_TAG" KONDUIT_CLIENT_SERVER_URL="$KONDUIT_GATEWAY_URL" cargo run -q -p konduit-client -- -y l1 open 10000000'
```

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'source "$KONDUIT_CONFIGS_DIR/cln-channels.env"; KONDUIT_CLIENT_SIGNING_KEY="$KONDUIT_GATEWAY_WALLET" KONDUIT_CLIENT_TAG="$KONDUIT_GATEWAY_MERCHANT_TAG" KONDUIT_CLIENT_SERVER_URL="$KONDUIT_MERCHANT_URL" cargo run -q -p konduit-client -- -y l1 open 10000000'
```

Wait 15 seconds for the indexer to catch up, then submit the initial null
squashes required by the servers and make one CLN-rail payment from consumer to
merchant through the gateway:

```sh
sleep 15
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/submit-null-squash.sh
```

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'cargo run -q -p konduit-client -- --config "$CLN_DEMO_CONFIG_DIR/konduit-client.toml" -y l2 cln --payee "http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT" --amount 1000'
```

Inspect the channels and balances:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/show-balances.sh
```

Close and end both channels. Run the teardown helper first. In this run, it
closed gateway-to-merchant, but timed out waiting for `closed`: the channel
had moved directly to `responded` with no pending amount. It exits at that
point, so continue with `l1 step` for that channel, then close and step
consumer-to-gateway:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/teardown-cln-channels.sh
```

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'source "$KONDUIT_CONFIGS_DIR/cln-channels.env"; KONDUIT_CLIENT_SIGNING_KEY="$KONDUIT_GATEWAY_WALLET" KONDUIT_CLIENT_TAG="$KONDUIT_GATEWAY_MERCHANT_TAG" KONDUIT_CLIENT_SERVER_URL="$KONDUIT_MERCHANT_URL" cargo run -q -p konduit-client -- -y l1 step'
```

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'source "$KONDUIT_CONFIGS_DIR/cln-channels.env"; KONDUIT_CLIENT_SIGNING_KEY="$KONDUIT_CONSUMER_WALLET" KONDUIT_CLIENT_TAG="$KONDUIT_CONSUMER_GATEWAY_TAG" KONDUIT_CLIENT_SERVER_URL="$KONDUIT_GATEWAY_URL" cargo run -q -p konduit-client -- -y l1 close'
```

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command bash -c 'source "$KONDUIT_CONFIGS_DIR/cln-channels.env"; KONDUIT_CLIENT_SIGNING_KEY="$KONDUIT_CONSUMER_WALLET" KONDUIT_CLIENT_TAG="$KONDUIT_CONSUMER_GATEWAY_TAG" KONDUIT_CLIENT_SERVER_URL="$KONDUIT_GATEWAY_URL" cargo run -q -p konduit-client -- -y l1 step'
```

Confirm both channel lists are empty:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command flake/heavy/scripts/show-balances.sh
```

The demo environment remains running until stopped with:

```sh
nix --extra-experimental-features 'nix-command flakes fetch-closure' --accept-flake-config develop path:./flake/heavy --command process-compose down
```

The CLN demo helpers live in [`scripts/`](scripts/):
[`fund-cln-wallets.sh`](scripts/fund-cln-wallets.sh),
[`submit-null-squash.sh`](scripts/submit-null-squash.sh),
[`show-balances.sh`](scripts/show-balances.sh),
[`teardown-cln-channels.sh`](scripts/teardown-cln-channels.sh), and
[`smoke-dual-rail.sh`](scripts/smoke-dual-rail.sh).

For details on the preprod guest, see
[`nixos/README.md`](nixos/README.md).
