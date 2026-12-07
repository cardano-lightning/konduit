#!/usr/bin/env bash
# Posts a null (zero) squash on both demo channels, so each server has the first
# receipt it needs before it will claim. L2 only; run once the channels are open.
set -euo pipefail

: "${CLN_DEMO_CONFIG_DIR:?}" "${KONDUIT_SERVER_GATEWAY_PORT:?}" "${KONDUIT_SERVER_MERCHANT_PORT:?}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${RUN_DIR:-./.run}/cargo-target-cli}"

squash() { # role, tag, adaptor port
  echo "null squash $2"
  KONDUIT_CLIENT_SIGNING_KEY="$(sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$1")" \
    KONDUIT_CLIENT_TAG="$(printf %s "$2" | od -An -tx1 | tr -d ' \n')" \
    KONDUIT_CLIENT_SERVER_URL="http://127.0.0.1:$3" \
    cargo run -q -p konduit-client -- -y l2 squash
}

squash consumer consumer-gateway "$KONDUIT_SERVER_GATEWAY_PORT"
squash gateway gateway-merchant "$KONDUIT_SERVER_MERCHANT_PORT"
