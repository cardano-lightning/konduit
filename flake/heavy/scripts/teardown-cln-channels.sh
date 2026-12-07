#!/usr/bin/env bash
# Closes and ends both demo channels so the wallets get their ADA back, then
# shows balances. Waits out the close period.
set -euo pipefail

: "${CARDANO_NODE_SOCKET_PATH:?}" "${CARDANO_NODE_NETWORK_ID:?}" "${CLN_DEMO_CONFIG_DIR:?}" "${KUPO_UTXO_PORT:?}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${RUN_DIR:-./.run}/cargo-target-cli}"
export KONDUIT_CARDANO_BACKEND=kupo-node KONDUIT_NODE_SOCKET="$CARDANO_NODE_SOCKET_PATH"
export KONDUIT_NETWORK="$CARDANO_NODE_NETWORK_ID" KONDUIT_KUPO_URI="http://127.0.0.1:$KUPO_UTXO_PORT"

konduit_cli() { cargo run -q -p konduit-cli -- "$@"; }
KONDUIT_HOST_ADDRESS="$(konduit_cli admin show config | sed -n 's/^host_address = //p')"
: "${KONDUIT_HOST_ADDRESS:?no host address}"
export KONDUIT_HOST_ADDRESS

wallet_of() { sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$1"; }
hex() { printf %s "$1" | od -An -tx1 | tr -d ' \n'; }
# Field $3 of channel $2 in wallet $1's view; empty once the channel is gone.
field() {
  KONDUIT_WALLET="$1" konduit_cli consumer show tip --output-json \
    | jq -r --arg tag "$2" ".channels[] | select(.tag == \$tag) | .stage.$3 // empty"
}
wait_for() { # wallet, tag, label ("" = gone)
  for _ in $(seq 60); do [ "$(field "$1" "$2" label)" = "$3" ] && return; sleep 2; done
  echo "channel $2 never reached '${3:-gone}'" >&2; exit 1
}

roles=() max_elapse=0
for pair in gateway:gateway-merchant consumer:consumer-gateway; do
  role="${pair%%:*}" name="${pair#*:}"
  wallet="$(wallet_of "$role")" tag="$(hex "$name")"
  case "$(field "$wallet" "$tag" label)" in
    "") echo "$name already ended"; continue ;;
    opened) KONDUIT_WALLET="$wallet" konduit_cli consumer tx --close "$tag" > /dev/null
            wait_for "$wallet" "$tag" closed ;;
  esac
  echo "$name closed"
  roles+=("$role:$tag:$name")
  ms="$(field "$wallet" "$tag" elapse_at_ms)"
  if [ "${ms:-0}" -gt "$max_elapse" ]; then max_elapse="$ms"; fi
done

if [ "${#roles[@]}" -gt 0 ]; then
  wait_s=$(( (max_elapse - $(date +%s%3N)) / 1000 + 5 ))
  [ "$wait_s" -le 0 ] || { echo "waiting ${wait_s}s for the close period"; sleep "$wait_s"; }
  # A bare `consumer tx` ends every elapsed closed channel of that wallet.
  for r in "${roles[@]}"; do
    IFS=: read -r role tag name <<< "$r"
    KONDUIT_WALLET="$(wallet_of "$role")" konduit_cli consumer tx > /dev/null
    wait_for "$(wallet_of "$role")" "$tag" ""
    echo "$name ended"
  done
fi

"$(dirname "${BASH_SOURCE[0]}")/show-balances.sh"
