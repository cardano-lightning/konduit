#!/usr/bin/env bash
# Each demo wallet's address and ADA, then the channels it owns on chain.
set -euo pipefail

: "${CARDANO_NODE_SOCKET_PATH:?}" "${CARDANO_NODE_NETWORK_ID:?}" "${CLN_DEMO_CONFIG_DIR:?}" "${KUPO_UTXO_PORT:?}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${RUN_DIR:-./.run}/cargo-target-cli}"
export KONDUIT_CARDANO_BACKEND=kupo-node KONDUIT_NODE_SOCKET="$CARDANO_NODE_SOCKET_PATH"
export KONDUIT_NETWORK="$CARDANO_NODE_NETWORK_ID" KONDUIT_KUPO_URI="http://127.0.0.1:$KUPO_UTXO_PORT"

konduit_cli() { cargo run -q -p konduit-cli -- "$@"; }
KONDUIT_HOST_ADDRESS="$(konduit_cli admin show config | sed -n 's/^host_address = //p')"
: "${KONDUIT_HOST_ADDRESS:?no host address}"
export KONDUIT_HOST_ADDRESS

now_ms="$(date +%s%3N)"
for role in consumer gateway merchant; do
  export KONDUIT_WALLET
  KONDUIT_WALLET="$(sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$role")"
  address="$(konduit_cli consumer show address)"
  cardano-cli conway query utxo --address "$address" --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
    --socket-path "$CARDANO_NODE_SOCKET_PATH" --output-json \
    | jq -r --arg role "$role" --arg a "$address" '"\($role) \($a) \(([.[].value.lovelace] | add // 0) / 1e6) ADA"'
  konduit_cli consumer show tip --output-json | jq -r --argjson now "$now_ms" '
    def ada: . / 1e6 | tostring + " ADA";
    def ascii: [ascii_downcase | scan("..") | . as $b | "0123456789abcdef" | index($b[0:1]) * 16 + index($b[1:2])] | if all(. >= 32 and . <= 126) then implode else empty end;
    .channels // [] | .[] | .stage as $s
    | "  \(.tag | ascii // .) \($s.label) locked=\(.amount_lovelace | ada)"
      + if $s.label == "opened" then " used=\($s.subbed | ada)"
        elif $s.label == "closed" then " used=\($s.subbed | ada) "
          + if $s.elapse_at_ms > $now then "elapses in \((($s.elapse_at_ms - $now) / 1000) | floor)s" else "ready to end" end
        elif $s.label == "responded" then " pending=\($s.pendings_amount | ada)"
        else "" end'
done
