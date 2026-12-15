#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "${ROOT_DIR:?Enter the light dev shell first}"

# shellcheck source=flake/light/scripts/common.sh
source flake/light/scripts/common.sh

case ${1:-} in
  build)
    cargo build --locked -p konduit-cli -p konduit-client -p konduit-server -p bln-client \
      --features konduit-client/x402,konduit-client/bln,konduit-client/floe-devnet,konduit-server/floe-devnet,bln-client/cli
    cargo build --locked -p cln-rail --example consumer_gateway_merchant
    ;;
  bootstrap)
    mkdir -p "$configs"
    CLN_GATEWAY_URL=${gateway#http://} CLN_MERCHANT_URL=${merchant#http://} \
      CLN_EXAMPLE_CONFIG_DIR=$configs CLN_EXAMPLE_STATE_DIR=$configs \
      "$bin/examples/consumer_gateway_merchant"

    export KONDUIT_CARDANO_BACKEND=floe-devnet KONDUIT_NETWORK=42
    export KONDUIT_FLOE_URI="http://$LIGHT_HTTP" KONDUIT_FLOE_PROFILE="$profile"
    KONDUIT_HOST_ADDRESS="$(< "$state/devnet/faucet.addr")"
    export KONDUIT_HOST_ADDRESS
    # Avoid loading any repository .env files (especially real wallets).
    cd "$configs"
    recipients=()
    for role in consumer gateway merchant; do
      address=$(KONDUIT_WALLET="$(< "$configs/secrets/$role.key")" \
        "$bin/konduit-cli" consumer show address --output-json | jq -er .address)
      recipients+=(--to "$address,1000")
    done
    KONDUIT_WALLET="$(< "$state/devnet/faucet.key")"
    export KONDUIT_WALLET
    tx=$("$bin/konduit-cli" admin tx send --output-json "${recipients[@]}" | jq -er .tx_id)
    wait_tx "$tx"
    echo "funded consumer, gateway and merchant in $tx"
    tx=$("$bin/konduit-cli" admin tx deploy --output-json | jq -er .tx_id)
    wait_tx "$tx"
    echo "published Konduit reference script in $tx"

    for role in consumer gateway; do
      mkdir -p "$state/client-$role"
      cat > "$state/client-$role/konduit-client.toml" <<TOML
wallet_key_file = "../configs/secrets/$role.key"
ref_script_host = "$KONDUIT_HOST_ADDRESS"
[keys]
${role}_file = "../configs/secrets/$role.key"
[adaptors.gateway]
url = "$gateway"
[adaptors.merchant]
url = "$merchant"
$(cardano_config)
TOML
    done
    ;;
  serve)
    role=${2:?missing role}
    url=$(role_url "$role")
    cd "$configs"
    host=$(< "$state/devnet/faucet.addr")
    cat > "server-$role.toml" <<TOML
signing_key_file = "secrets/$role.key"
host_address = "$host"
listen = "${url#http://}"
[terms]
close_period = "30s"
fee = 1441
[admin]
every = "2s"
min_single = 1
min_total = 1
[db]
path = "$role.db"
$(cardano_config)
[fx]
source = "fixed"
bitcoin = 60000
ada = 0.5
TOML
    export LOG_FORMAT=${LOG_FORMAT:-text}
    if [[ $role == gateway && -n ${KONDUIT_LIGHT_BLN_CONFIG:-} ]]; then
      [[ -z ${KONDUIT_BLN_ENV_FILE:-}${KONDUIT_BLN_PAYEE_ENV_FILE:-} ]] ||
        die "choose either KONDUIT_LIGHT_BLN_CONFIG or the BLN env files"
      exec python3 "$ROOT_DIR/flake/light/scripts/bln-fixture.py" "$KONDUIT_LIGHT_BLN_CONFIG" \
        serve "$bin/konduit-server" --config "$role.toml" --config "server-$role.toml"
    fi
    if [[ $role == gateway && -n ${KONDUIT_BLN_ENV_FILE:-} ]]; then
      load_bln "$KONDUIT_BLN_ENV_FILE"
      export KONDUIT_SERVER_BLN__BACKEND="$KONDUIT_BLN_BACKEND"
      export KONDUIT_SERVER_BLN__URL="$KONDUIT_BLN_URL"
      if [[ $KONDUIT_BLN_BACKEND == lnd ]]; then
        export KONDUIT_SERVER_BLN__MACAROON="$KONDUIT_BLN_MACAROON"
        if [[ -n ${KONDUIT_BLN_TLS:-} ]]; then
          export KONDUIT_SERVER_BLN__TLS_CERTIFICATE_FILE="$KONDUIT_BLN_TLS"
        fi
      else
        export KONDUIT_SERVER_BLN__RUNE="$KONDUIT_BLN_RUNE"
      fi
      if [[ -n ${KONDUIT_BLN_BLOCK_TIME:-} ]]; then
        export KONDUIT_SERVER_BLN__BLOCK_TIME="$KONDUIT_BLN_BLOCK_TIME"
      fi
    fi
    exec "$bin/konduit-server" --config "$role.toml" --config "server-$role.toml" serve
    ;;
  ready)
    curl --noproxy '*' -fsS --max-time 3 "$(role_url "${2:?missing role}")/health" >/dev/null
    ;;
  *) die "expected build, bootstrap, serve or ready" ;;
esac
