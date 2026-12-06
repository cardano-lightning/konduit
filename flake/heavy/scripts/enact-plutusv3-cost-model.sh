#!/usr/bin/env bash
# Raises the devnet's PlutusV3 cost model to its full length through a
# governance parameter-change action, and waits until it is enacted.
#
# Why: at genesis the ledger only accepts the 251 PlutusV3 parameters V3 had
# when it was introduced, so cardonnay truncates the model to that. Builtins
# added later (the Value builtins, e.g. 99 unValueData, which Aiken 1.1.24
# emits) then have no price, the ledger fills their costs with maxBound, and
# any script using them fails with an absurd OutOfExError. The full model is
# in cardonnay's own genesis.conway.spec.json; this proposes it, votes it in
# with every CC member and DRep cardonnay registered, and waits for the
# enactment (two epoch boundaries, ~7 min on local_fast).
#
# Idempotent: exits at once if the model is already that long. Pays from the
# second genesis UTxO key, which nothing else spends, so it does not race
# other processes for faucet UTxOs.
set -euo pipefail

: "${TESTNET_DIR:?}"
: "${CARDONNAY_TESTNET_ID:?}"
: "${CARDANO_NODE_NETWORK_ID:?}"
: "${CARDANO_NODE_SOCKET_PATH:?}"

STATE="$TESTNET_DIR/state-cluster$CARDONNAY_TESTNET_ID"
GOV="$STATE/governance_data"
SPEC="$(echo "$TESTNET_DIR"/cluster"$CARDONNAY_TESTNET_ID"_*/genesis.conway.spec.json)"
WORK="$STATE/plutusv3-cost-model"
PAY_ADDR="$(cat "$STATE/shelley/genesis-utxo2.addr")"
PAY_SKEY="$STATE/shelley/genesis-utxo2.skey"
TIMEOUT_SECS="${COST_MODEL_TIMEOUT_SECS:-1200}"

net=(--testnet-magic "$CARDANO_NODE_NETWORK_ID" --socket-path "$CARDANO_NODE_SOCKET_PATH")

v3_len() {
  cardano-cli conway query protocol-parameters "${net[@]}" | jq '.costModels.PlutusV3 | length'
}

target="$(jq '.plutusV3CostModel | length' "$SPEC")"
current="$(v3_len)"
echo "PlutusV3 cost model: $current parameters on chain, $target in $SPEC"
if [ "$current" -ge "$target" ]; then
  echo "Already enacted"
  exit 0
fi

mkdir -p "$WORK"
jq '{PlutusV3: .plutusV3CostModel}' "$SPEC" > "$WORK/cost-models.json"

# Submits a tx paid by the genesis-utxo2 key, locking SPEND lovelace beyond
# the fee (the proposal deposit); extra args go to `build-raw`, extra signing
# keys come from the SIGNERS array. `build-raw` with a generous fixed fee,
# because `build` insists on downloading and checking the proposal anchor.
FEE=2000000
submit() {
  local name="$1" spend="$2"; shift 2
  local utxo txin amount
  utxo="$(cardano-cli conway query utxo --address "$PAY_ADDR" "${net[@]}" --output-json \
    | jq -c 'to_entries | max_by(.value.value.lovelace)')"
  txin="$(jq -r '.key' <<< "$utxo")"
  amount="$(jq -r '.value.value.lovelace' <<< "$utxo")"
  cardano-cli conway transaction build-raw \
    --tx-in "$txin" --tx-out "$PAY_ADDR+$((amount - FEE - spend))" --fee "$FEE" "$@" \
    --out-file "$WORK/$name.txbody"
  local -a sign=(--signing-key-file "$PAY_SKEY")
  local k
  for k in "${SIGNERS[@]}"; do sign+=(--signing-key-file "$k"); done
  cardano-cli conway transaction sign --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
    --tx-body-file "$WORK/$name.txbody" "${sign[@]}" --out-file "$WORK/$name.tx"
  cardano-cli conway transaction submit "${net[@]}" --tx-file "$WORK/$name.tx"
  # Wait for the input to be spent, so the next tx sees the change.
  local i
  for i in $(seq 60); do
    cardano-cli conway query utxo --tx-in "$txin" "${net[@]}" --output-json | jq -e 'length == 0' >/dev/null && return 0
    sleep 2
  done
  echo "Tx $name was not included" >&2
  return 1
}

deposit="$(cardano-cli conway query protocol-parameters "${net[@]}" | jq '.govActionDeposit')"
cardano-cli conway governance action create-protocol-parameters-update --testnet \
  --governance-action-deposit "$deposit" \
  --deposit-return-stake-verification-key-file "$STATE/nodes/node-pool1/reward.vkey" \
  --anchor-url "https://konduit.invalid/plutusv3-cost-model" \
  --anchor-data-hash "$(printf '%064d' 0)" \
  --cost-model-file "$WORK/cost-models.json" \
  --out-file "$WORK/proposal.action"

SIGNERS=()
submit proposal "$deposit" --proposal-file "$WORK/proposal.action"
action_txid="$(cardano-cli conway transaction txid --tx-body-file "$WORK/proposal.txbody" --output-text 2>/dev/null \
  || cardano-cli conway transaction txid --tx-body-file "$WORK/proposal.txbody")"
action_txid="$(tr -d '"{} ' <<< "$action_txid" | sed 's/.*://')"
echo "Proposal submitted: $action_txid#0"

# Cost models are a technical-group parameter: DReps and the CC vote, SPOs
# cannot.
votes=()
for vkey in "$GOV"/default_drep_*_drep.vkey; do
  out="$WORK/vote-$(basename "$vkey" .vkey).vote"
  cardano-cli conway governance vote create --yes \
    --governance-action-tx-id "$action_txid" --governance-action-index 0 \
    --drep-verification-key-file "$vkey" --out-file "$out"
  votes+=(--vote-file "$out"); SIGNERS+=("${vkey%.vkey}.skey")
done
for vkey in "$GOV"/cc_member*_committee_hot.vkey; do
  out="$WORK/vote-$(basename "$vkey" .vkey).vote"
  cardano-cli conway governance vote create --yes \
    --governance-action-tx-id "$action_txid" --governance-action-index 0 \
    --cc-hot-verification-key-file "$vkey" --out-file "$out"
  votes+=(--vote-file "$out"); SIGNERS+=("${vkey%.vkey}.skey")
done
submit votes 0 "${votes[@]}"
echo "Votes submitted: ${#SIGNERS[@]}"

echo "Waiting for enactment (up to ${TIMEOUT_SECS}s)"
deadline=$((SECONDS + TIMEOUT_SECS))
while [ "$SECONDS" -lt "$deadline" ]; do
  current="$(v3_len)"
  if [ "$current" -ge "$target" ]; then
    echo "Enacted: PlutusV3 cost model now has $current parameters"
    exit 0
  fi
  sleep 10
done
echo "PlutusV3 cost model still has $current parameters after ${TIMEOUT_SECS}s" >&2
exit 1
