#!/usr/bin/env bash
# Funds the three demo wallets (consumer, gateway, merchant) from this
# testnet's faucet, in one tx. Run by the `fund-demo-wallets` process; fire it
# again with `process-compose process start fund-demo-wallets`.
#
# Only wallets holding less than WALLET_MIN_LOVELACE are funded, so a re-fire
# tops up the wallets that ran low and leaves the rest alone. Merchant opens no
# channel, but its server signs claim/respond txs with the same key, so it
# needs fee money too.
#
# Each wallet's key is the `KONDUIT_WALLET` of the `.env.<role>` that
# cln-demo-configs wrote; its address is the enterprise address of that key,
# as konduit derives it.
#
# WARNING: unverified. The address is derived with cardano-cli from the raw
# 32-byte key (cborHex "5820" + key) and is assumed to equal konduit's
# `to_verification_key().to_address(network)` (an enterprise address). If the
# first run funds the wrong addresses, compare with `konduit-cli consumer show
# address` (as fund-cln-wallets.sh's address_of does).
#
# Env knobs:
#   WALLET_MIN_LOVELACE (default 15000000)  fund a wallet holding less
#   WALLET_FUNDS        (default 1000000000) lovelace sent when funding
set -euo pipefail

: "${CARDANO_NODE_SOCKET_PATH:?}"
: "${CARDANO_NODE_NETWORK_ID:?}"
: "${FAUCET_ADDR_FILE:?}"
: "${FAUCET_SKEY_FILE:?}"
: "${CLN_DEMO_CONFIG_DIR:?}"

WALLET_MIN_LOVELACE="${WALLET_MIN_LOVELACE:-15000000}"
WALLET_FUNDS="${WALLET_FUNDS:-1000000000}"

say() { echo "$@" >&2; }

net=(--testnet-magic "$CARDANO_NODE_NETWORK_ID" --socket-path "$CARDANO_NODE_SOCKET_PATH")

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

address_of() {
  local role="$1" key
  key="$(sed -n 's/^KONDUIT_WALLET=//p' "$CLN_DEMO_CONFIG_DIR/.env.$role")"
  : "${key:?no KONDUIT_WALLET in $CLN_DEMO_CONFIG_DIR/.env.$role}"
  (
    umask 077
    jq -n --arg k "5820$key" \
      '{type: "PaymentSigningKeyShelley_ed25519", description: "", cborHex: $k}' \
      > "$work/$role.skey"
  )
  cardano-cli conway key verification-key \
    --signing-key-file "$work/$role.skey" \
    --verification-key-file "$work/$role.vkey"
  cardano-cli conway address build \
    --payment-verification-key-file "$work/$role.vkey" \
    --testnet-magic "$CARDANO_NODE_NETWORK_ID"
}

balance_of() {
  cardano-cli conway query utxo --address "$1" "${net[@]}" --output-json \
    | jq '[.[] | .value.lovelace] | add // 0'
}

declare -A address
outs=()
for role in consumer gateway merchant; do
  address[$role]="$(address_of "$role")"
  balance="$(balance_of "${address[$role]}")"
  if [ "$balance" -ge "$WALLET_MIN_LOVELACE" ]; then
    say "$role ${address[$role]}: $balance lovelace, already funded"
  else
    say "$role ${address[$role]}: $balance lovelace, funding $WALLET_FUNDS"
    outs+=(--tx-out "${address[$role]}+$WALLET_FUNDS")
  fi
done

if [ "${#outs[@]}" -eq 0 ]; then
  say "nothing to fund"
  exit 0
fi

faucet_address="$(cat "$FAUCET_ADDR_FILE")"
# The faucet's largest utxo pays for all of them.
faucet_utxo="$(cardano-cli conway query utxo --address "$faucet_address" "${net[@]}" --output-json \
  | jq -r 'to_entries | max_by(.value.value.lovelace) | .key // empty')"
if [ -z "$faucet_utxo" ]; then
  say "the faucet $faucet_address has no utxo"
  exit 1
fi

cardano-cli conway transaction build "${net[@]}" \
  --tx-in "$faucet_utxo" \
  "${outs[@]}" \
  --change-address "$faucet_address" \
  --out-file "$work/tx.body" \
  > /dev/null
cardano-cli conway transaction sign \
  --tx-body-file "$work/tx.body" \
  --signing-key-file "$FAUCET_SKEY_FILE" \
  --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
  --out-file "$work/tx.signed"
tx_hash="$(cardano-cli conway transaction txid --tx-file "$work/tx.signed")"
cardano-cli conway transaction submit "${net[@]}" --tx-file "$work/tx.signed" > /dev/null
say "funding tx $tx_hash submitted"

# Done once the funding tx's first output is on chain.
for _ in $(seq 60); do
  if cardano-cli conway query utxo --tx-in "$tx_hash#0" "${net[@]}" --output-json \
    | jq -e 'length > 0' > /dev/null; then
    say "funding tx $tx_hash confirmed"
    exit 0
  fi
  sleep 2
done
say "funding tx $tx_hash did not confirm"
exit 1
