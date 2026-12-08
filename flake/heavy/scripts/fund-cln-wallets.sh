#!/usr/bin/env bash
# Funds the demo wallets (fund-demo-wallets.sh) and prints, as `export` lines,
# what opening the demo channels needs: chain connection, wallet keys and
# addresses, server urls, tags, and ready-made --open CSVs (adaptor key and
# close period from each server's /info). Also written to
# $KONDUIT_CONFIGS_DIR/cln-channels.env. Opens nothing.
#
#   eval "$(flake/heavy/scripts/fund-cln-wallets.sh [--print-only])"
#
# Knobs: CHANNEL_ADA (10), TAG_SUFFIX (""), CONSUMER_GATEWAY_TAG_ASCII,
# GATEWAY_MERCHANT_TAG_ASCII. Only the default tags are wired into the cln rail.
set -euo pipefail

: "${CARDANO_NODE_SOCKET_PATH:?}" "${CARDANO_NODE_NETWORK_ID:?}" "${CLN_DEMO_CONFIG_DIR:?}"
: "${KONDUIT_SERVER_GATEWAY_PORT:?}" "${KONDUIT_SERVER_MERCHANT_PORT:?}" "${KUPO_UTXO_PORT:?}"

case "${1:-}" in
  --print-only) PRINT_ONLY=1 ;;
  "") PRINT_ONLY=0 ;;
  *) echo "usage: $0 [--print-only]" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${RUN_DIR:-./.run}/cargo-target-cli}"
KUPO_URI="http://127.0.0.1:$KUPO_UTXO_PORT"
export KONDUIT_CARDANO_BACKEND=kupo-node KONDUIT_NODE_SOCKET="$CARDANO_NODE_SOCKET_PATH"
export KONDUIT_NETWORK="$CARDANO_NODE_NETWORK_ID" KONDUIT_KUPO_URI="$KUPO_URI"

CHANNEL_ADA="${CHANNEL_ADA:-10}"
TAG_SUFFIX="${TAG_SUFFIX:-}"
CG_ASCII="${CONSUMER_GATEWAY_TAG_ASCII:-consumer-gateway$TAG_SUFFIX}"
GM_ASCII="${GATEWAY_MERCHANT_TAG_ASCII:-gateway-merchant$TAG_SUFFIX}"
GATEWAY_URL="http://127.0.0.1:$KONDUIT_SERVER_GATEWAY_PORT"
MERCHANT_URL="http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT"

konduit_cli() { cargo run -q -p konduit-cli -- "$@"; }
wallet_of() { sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$1"; }
address_of() { KONDUIT_WALLET="$1" konduit_cli consumer show address; }
hex() { printf %s "$1" | od -An -tx1 | tr -d ' \n'; }

# TAG,ADAPTOR_KEY,CLOSE_PERIOD,ADA from the server at $1, or empty if it is down.
open_csv() {
  local info
  info="$(curl -sf -H 'Accept: application/json' "$1/info")" \
    || { echo "warning: $1 unreachable, its open CSV is empty" >&2; return 0; }
  jq -r --arg tag "$2" --arg ada "$CHANNEL_ADA" \
    '.channel_parameters | "\($tag),\(.adaptor_key),\(.close_period.secs)s,\($ada)"' <<< "$info"
}

HOST_ADDRESS="$(konduit_cli admin show config | sed -n 's/^host_address = //p')"
: "${HOST_ADDRESS:?no host address}"

[ "$PRINT_ONLY" = 1 ] || "$(dirname "${BASH_SOURCE[0]}")/fund-demo-wallets.sh" >&2

CONSUMER_WALLET="$(wallet_of consumer)"
GATEWAY_WALLET="$(wallet_of gateway)"
MERCHANT_WALLET="$(wallet_of merchant)"
CG_TAG="$(hex "$CG_ASCII")"
GM_TAG="$(hex "$GM_ASCII")"
CONSUMER_ADDRESS="$(address_of "$CONSUMER_WALLET")"
GATEWAY_ADDRESS="$(address_of "$GATEWAY_WALLET")"
MERCHANT_ADDRESS="$(address_of "$MERCHANT_WALLET")"
CG_OPEN="$(open_csv "$GATEWAY_URL" "$CG_TAG")"
GM_OPEN="$(open_csv "$MERCHANT_URL" "$GM_TAG")"

ENV_FILE="${KONDUIT_CONFIGS_DIR:-${RUN_DIR:-./.run}/configs}/cln-channels.env"
mkdir -p "$(dirname "$ENV_FILE")"
(umask 077; : > "$ENV_FILE"); chmod 600 "$ENV_FILE" # holds wallet keys

cat << EOF | tee "$ENV_FILE"
export KONDUIT_CARDANO_BACKEND=kupo-node
export KONDUIT_NODE_SOCKET='$CARDANO_NODE_SOCKET_PATH'
export KONDUIT_NETWORK='$CARDANO_NODE_NETWORK_ID'
export KONDUIT_KUPO_URI='$KUPO_URI'
export KONDUIT_HOST_ADDRESS='$HOST_ADDRESS'
export KONDUIT_CLIENT_CARDANO__BACKEND=kupo-node
export KONDUIT_CLIENT_CARDANO__SOCKET='$CARDANO_NODE_SOCKET_PATH'
export KONDUIT_CLIENT_CARDANO__NETWORK_MAGIC='$CARDANO_NODE_NETWORK_ID'
export KONDUIT_CLIENT_CARDANO__KUPO_URI='$KUPO_URI'
export KONDUIT_CLIENT_REF_SCRIPT_HOST='$HOST_ADDRESS'
export KONDUIT_CONSUMER_WALLET='$CONSUMER_WALLET'
export KONDUIT_GATEWAY_WALLET='$GATEWAY_WALLET'
export KONDUIT_MERCHANT_WALLET='$MERCHANT_WALLET'
export KONDUIT_CONSUMER_ADDRESS='$CONSUMER_ADDRESS'
export KONDUIT_GATEWAY_ADDRESS='$GATEWAY_ADDRESS'
export KONDUIT_MERCHANT_ADDRESS='$MERCHANT_ADDRESS'
export KONDUIT_GATEWAY_URL='$GATEWAY_URL'
export KONDUIT_MERCHANT_URL='$MERCHANT_URL'
export KONDUIT_CONSUMER_GATEWAY_TAG='$CG_TAG'
export KONDUIT_GATEWAY_MERCHANT_TAG='$GM_TAG'
export KONDUIT_CONSUMER_GATEWAY_OPEN='$CG_OPEN'
export KONDUIT_GATEWAY_MERCHANT_OPEN='$GM_OPEN'
EOF

cat >&2 << 'EOF'
Open each channel once (a second open on a tag makes a second channel), from a client dir
written by flake/heavy/scripts/write-client-config.sh <consumer|gateway> <dir> (set CONFIGS,
GATEWAY, MERCHANT, KUPO, NODE_SOCKET for this host):
  cd <consumer dir> && konduit-client-cli l1 open --key consumer \
    --tag $KONDUIT_CONSUMER_GATEWAY_TAG --adaptor gateway <lovelace> && konduit-client-cli l1 submit
  cd <gateway dir> && konduit-client-cli l1 open --key gateway \
    --tag $KONDUIT_GATEWAY_MERCHANT_TAG --adaptor merchant <lovelace> && konduit-client-cli l1 submit
Or let smoke-dual-rail.sh do it.
EOF
