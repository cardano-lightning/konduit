# Light Konduit devnet (Amaru)

This is the Linux x86-64 alternative to `flake/heavy`. It uses
[Subbit's `bump-stack`](https://github.com/kompact-io/subbit-xyz/tree/3627eb355ee5ba82a1e20a3536954f5e884db9bc/stack)
versions of Amaru, amaru-seed and Floe. It needs no Haskell node, Cardonnay,
Kupo or `cardano-cli`. Floe indexes the chain and forwards submissions to
Amaru. The servers use their own on-chain channel discovery; the separate
Kupo-backed Konduit indexer is not part of this stack.

## Run the smoke test

From the repository root with the project's Rust toolchain (1.98 or newer)
available on `PATH`:

```sh
nix --extra-experimental-features 'nix-command flakes' develop path:./flake/light
process-compose-dev-env
```

The launcher builds the Konduit binaries from the current checkout before
starting process-compose (Cargo output goes to `target/light` by default).
It opens the dashboard in a terminal even if `PC_DISABLE_TUI` was set in
your environment. Use `-D` to run in the background, or `--tui=false` for
foreground logs without the dashboard.

Wait for `konduit-bootstrap` to complete and for both Konduit servers to
be `Ready`. In another terminal, enter the same light shell and run:

```sh
bash flake/light/scripts/smoke.sh
process-compose down
```

You can also start `smoke-dual-rail` from process-compose. The smoke test
confirms both channel opens in Floe and requires the consumer to receive
the merchant's payment secret through the gateway. It exits non-zero if
that does not happen.

BLN is opt-in. For the team CLN test pair, set this in the light shell
**before** starting the stack, and in the shell where you run `smoke.sh`:

```sh
export KONDUIT_LIGHT_BLN_CONFIG="$PWD/bln_server_configs.toml"
```

The gateway pays from `cln-test (colo1)` to an invoice issued by
`cln-test (colo2)`. Both must be on the same Lightning test network with
a funded route from colo1 to colo2. Use HTTPS with trusted certificates.
Keep the local TOML private (`chmod 600 bln_server_configs.toml`). Only
its path is passed in the environment: the gateway receives its rune in
an anonymous in-memory config file, and the smoke helper reads the
payee rune directly. Neither rune is copied into the Nix store or `.run`.

For other node pairs, use `KONDUIT_BLN_ENV_FILE` and
`KONDUIT_BLN_PAYEE_ENV_FILE` instead, with absolute paths and the
[same env file format as heavy](../heavy/README.md#optional-external-bln-node).
The test checks the payee's settled invoice amount and preimage. Without
a configured pair it prints `SKIP bln`. The amount knobs are `SMOKE_CLN_AMOUNT`,
`SMOKE_CHANNEL_LOVELACE`, `SMOKE_BLN_INVOICE_MSAT`, and
`SMOKE_BLN_INBOUND_LOVELACE`.

## Smoke-test the x402 resource

Start light with a **funded BLN test pair** configured as above. After the
gateway and merchant are ready, run (or start `merchant-resources` and then
`smoke-x402` from the process-compose dashboard):

```sh
process-compose process start merchant-resources
bash flake/light/scripts/x402.sh smoke
```

The loopback merchant resource on `5675` offers two private x402 v2 `exact`
mechanisms on each HTTP 402: [native CLN](../../packages/cln/x402.md) and BLN.
The test uses one consumer to make two purchases on
each rail (`cln`, `bln`, `cln`, `bln`), checks that replay returns
`duplicate_settlement` without another payment, and independently checks the
two BLN invoices at the receiver. Both rails are required; this smoke never
skips BLN. No gateway changes are needed.

`SMOKE_X402_BLN_MSAT` defaults to `100000` (100 sats per BLN purchase).
`SMOKE_X402_MAX_DEBIT` caps the total lovelace debit including fees per purchase.
Set `SMOKE_X402_BITCOIN_NETWORK` to `signet` or `regtest` if appropriate (default
`testnet`). The team Core Lightning pair uses plain-description BOLT11 invoices;
this demo does **not** advertise upstream `lnbtc` support or L402.

Light builds the client with `x402,bln`. For a standalone build, use
`cargo build -p konduit-client --features x402` for native CLN only, or add
`bln` for the Lightning option. The client command is
`konduit-client-cli l2 fetch URL --rail cln|bln
--max-debit LOVELACE`; BLN also takes `--max-msat` and `--bln-principal`.
It won't automatically pay again if delivery or payment status is uncertain.

## State and diagnostics

The default state directory is `.run/light` (override with
`KONDUIT_LIGHT_RUN_DIR`). Every launch seeds a new magic-42 chain and moves
the old `current` directory into `previous.*`. Demo keys are for local use
only. Process-compose listens on `8101`; Amaru and Floe use `18420–18424`;
gateway and merchant use `5673` and `5674`. The listeners are loopback only.

Use `process-compose process logs <name>` for service output. The
orchestrator log is in `$RUN_DIR/process-compose.log`. The generated
profile, TOMLs, wallet files and databases are under `$RUN_DIR/current`.
The `floe-devnet` connector uses the profile's initial protocol parameters
and time anchor, and checks that Floe can see that profile's genesis
output. It is only for fresh local devnets, not for public networks or
chains with changing protocol parameters.
