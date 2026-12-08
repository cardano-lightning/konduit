#!/usr/bin/env bash
# Posts a null (zero) squash on the consumer's demo channel, so the gateway has the first
# receipt it needs before it will claim. L2 only; run once the channel is open. The
# gateway->merchant channel's comes from the gateway server, which adopts it on chain.
#
# Client configs come from write-client-config.sh, one dir per party:
# $RUN_DIR/client (consumer) and $RUN_DIR/client-gateway (gateway), written if missing
# from $CLN_DEMO_CONFIG_DIR/.env.<role> and the dev host's ports. Untested on the dev host
# since the switch to them (2026-12-08).
set -euo pipefail

: "${CLN_DEMO_CONFIG_DIR:?}" "${KONDUIT_SERVER_GATEWAY_PORT:?}" "${KONDUIT_SERVER_MERCHANT_PORT:?}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${RUN_DIR:-./.run}/cargo-target-cli}"

cd "$(dirname "$0")/../../.."
ROOT=$PWD
mkdir -p "${RUN_DIR:-./.run}"
RUN=$(cd "${RUN_DIR:-./.run}" && pwd)
export CONFIGS=$CLN_DEMO_CONFIG_DIR
export GATEWAY="http://127.0.0.1:$KONDUIT_SERVER_GATEWAY_PORT"
export MERCHANT="http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT"
# Only written into the TOML; `l2 squash` doesn't dial the chain.
[ -z "${KUPO_UTXO_PORT:-}" ] || export KUPO="http://127.0.0.1:$KUPO_UTXO_PORT"
[ -z "${CARDANO_NODE_SOCKET_PATH:-}" ] || export NODE_SOCKET=$CARDANO_NODE_SOCKET_PATH

cargo build -q -p konduit-client --features bln
B=${CARGO_TARGET_DIR%/}/debug/konduit-client-cli
case $B in /*) ;; *) B=$ROOT/$B ;; esac

squash() { # role, client dir, tag
  echo "null squash @$3"
  [ -f "$2/konduit-client.toml" ] || flake/heavy/scripts/write-client-config.sh "$1" "$2"
  # tag: matches any of our channels with that tag; ambiguous if an older one was closed.
  (cd "$2" && "$B" -y l2 squash --channel "tag:@$3")
}

squash consumer "$RUN/client" consumer-gateway
