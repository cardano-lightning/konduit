#!/usr/bin/env bash
# Tops up the demo wallets (consumer, gateway, merchant) from the faucet, in one
# tx. Only wallets below WALLET_MIN_LOVELACE are funded, with WALLET_FUNDS each.
# Keys are KONDUIT_WALLET in $CLN_DEMO_CONFIG_DIR/.env.<role>; addresses are the
# keys' enterprise addresses.
set -euo pipefail

: "${CARDANO_NODE_SOCKET_PATH:?}" "${CARDANO_NODE_NETWORK_ID:?}"
: "${FAUCET_ADDR_FILE:?}" "${FAUCET_SKEY_FILE:?}" "${CLN_DEMO_CONFIG_DIR:?}"
WALLET_MIN_LOVELACE="${WALLET_MIN_LOVELACE:-15000000}"
WALLET_FUNDS="${WALLET_FUNDS:-1000000000}"

magic=(--testnet-magic "$CARDANO_NODE_NETWORK_ID")
net=("${magic[@]}" --socket-path "$CARDANO_NODE_SOCKET_PATH")
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

utxos() { cardano-cli conway query utxo "${net[@]}" --output-json "$@"; }

address_of() {
  local key
  key="$(sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$1")"
  : "${key:?no KONDUIT_WALLET for $1}"
  (umask 077; jq -n --arg k "5820$key" \
    '{type: "PaymentSigningKeyShelley_ed25519", description: "", cborHex: $k}' > "$work/$1.skey")
  cardano-cli conway key verification-key --signing-key-file "$work/$1.skey" --verification-key-file "$work/$1.vkey"
  cardano-cli conway address build --payment-verification-key-file "$work/$1.vkey" "${magic[@]}"
}

outs=()
for role in consumer gateway merchant; do
  address="$(address_of "$role")"
  balance="$(utxos --address "$address" | jq '[.[].value.lovelace] | add // 0')"
  echo "$role $address $balance"
  [ "$balance" -ge "$WALLET_MIN_LOVELACE" ] || outs+=(--tx-out "$address+$WALLET_FUNDS")
done
[ "${#outs[@]}" -gt 0 ] || { echo "all funded"; exit 0; }

faucet="$(cat "$FAUCET_ADDR_FILE")"
txin="$(utxos --address "$faucet" | jq -r 'to_entries | max_by(.value.value.lovelace) | .key // empty')"
: "${txin:?faucet $faucet has no utxo}"

cardano-cli conway transaction build "${net[@]}" --tx-in "$txin" "${outs[@]}" \
  --change-address "$faucet" --out-file "$work/tx.body" > /dev/null
cardano-cli conway transaction sign "${magic[@]}" --tx-body-file "$work/tx.body" \
  --signing-key-file "$FAUCET_SKEY_FILE" --out-file "$work/tx.signed"
cardano-cli conway transaction submit "${net[@]}" --tx-file "$work/tx.signed" > /dev/null

# Confirmed once the faucet input is spent.
for _ in $(seq 60); do
  utxos --tx-in "$txin" | jq -e 'length == 0' > /dev/null && { echo "funded $(( ${#outs[@]} / 2 ))"; exit 0; }
  sleep 2
done
echo "funding tx not confirmed" >&2
exit 1
