#!/usr/bin/env bash
# Based on kompact-io/subbit-xyz bump-stack at 3627eb3, stack/bin/devnet.sh.
set -euo pipefail
umask 077

state=${RUN_DIR:?}/current
network=testnet_42
pool=$state/devnet/pool
chain=$state/devnet

die() { echo "light devnet: $*" >&2; exit 1; }

case ${1:-} in
  seed)
    # Keep prior runs for diagnostics; none of their keys or databases belong
    # on the new chain. Never recursively remove a caller-supplied directory.
    if [[ -e $state || -L $state ]]; then
      archive=$(mktemp -d "$RUN_DIR/previous.XXXXXX")
      mv "$state" "$archive/"
    fi
    mkdir -p "$pool"
    amaru pool create --network "$network" --cold-signing-key "$pool/cold.skey" \
      --cold-verification-key "$pool/cold.vkey" --counter "$pool/opcert.counter" \
      --stake-signing-key "$pool/stake.skey" --stake-verification-key "$pool/stake.vkey" >/dev/null
    amaru pool kes create --signing-key "$pool/kes.skey" --verification-key "$pool/kes.vkey" >/dev/null
    amaru pool vrf create --signing-key "$pool/vrf.skey" --verification-key "$pool/vrf.vkey" >/dev/null
    amaru pool cert create --cert "$pool/opcert.cert" --cold-signing-key "$pool/cold.skey" \
      --counter "$pool/opcert.counter" --kes-period 0 --kes-verification-key "$pool/kes.vkey" >/dev/null
    amaru pool create --network "$network" --cold-signing-key "$chain/faucet-cold.skey" \
      --cold-verification-key "$chain/faucet-cold.vkey" --counter "$chain/faucet.counter" \
      --payment-signing-key "$chain/faucet.skey" --payment-verification-key "$chain/faucet.vkey" |
      jq -er .payment_address > "$chain/faucet.addr"
    od -An -v -tx1 "$chain/faucet.skey" | tr -d ' \n' > "$chain/faucet.key"
    amaru-seed --pool "$pool" --out "$chain" --address "$(< "$chain/faucet.addr")" \
      --lovelace 2000000000000000 --protocol-version 12
    ;;
  amaru)
    params=$(jq -er --arg network "$network" '
      select(.network == $network) | .global_parameters
      | [.consensus_security_param, .active_slot_coeff_inverse, .epoch_length_scale_factor,
         .system_start, .max_lovelace_supply, .slots_per_kes_period, .max_kes_evolution]
      | map(numbers) | select(length == 7) | @tsv
    ' "$chain/profile.json")
    IFS=$'\t' read -r k f_inv scale system_start max_supply kes_period max_kes <<< "$params"
    unset AMARU_PEERS_SNAPSHOT AMARU_LOG_OTLP
    exec amaru node run --network "$network" --era-history "$chain/era-history.json" \
      --db-chain "$chain/amaru-chain" --db-ledger "$chain/amaru-ledger" --tui=false \
      --consensus-security-param "$k" --active-slot-coeff-inverse "$f_inv" \
      --epoch-length-scale-factor "$scale" --system-start "$system_start" \
      --max-lovelace-supply "$max_supply" --slots-per-kes-period "$kes_period" \
      --max-kes-evolution "$max_kes" --peer --peers-max-upstream 0 --peers-sharing=false \
      --peers-listen-on "$LIGHT_PEER" --submit-api-listen-on "$LIGHT_SUBMIT" \
      --operator-cert "$pool/opcert.cert" --operator-kes "$pool/kes.skey" \
      --operator-vrf "$pool/vrf.skey"
    ;;
  amaru-ready)
    slot=$(jq -er '.anchor.slot | numbers' "$chain/profile.json")
    amaru peer probe "$LIGHT_PEER" --network "$network" --tip --timeout 2s --json |
      jq -e --argjson slot "$slot" '.tip.slot > $slot' >/dev/null
    status=$(curl --noproxy '*' -sS --max-time 2 -o /dev/null -w '%{http_code}' "http://$LIGHT_SUBMIT/api/submit/tx")
    [[ $status == 405 ]]
    ;;
  floe)
    shopt -s nullglob
    snapshots=("$chain/snapshots/$network/"*.tar.zst)
    ((${#snapshots[@]} > 0)) || die "no snapshot archive"
    archive=$(printf '%s\n' "${snapshots[@]##*/}" | sort -t. -k1,1n | tail -1)
    export NO_PROXY=127.0.0.1 no_proxy=127.0.0.1
    exec floe run --magic 42 --db "$chain/floe.sqlite" \
      --seed "$chain/snapshots/$network/$archive" --peer "$LIGHT_PEER" \
      --amaru-submit-api "$LIGHT_SUBMIT" --grpc "$LIGHT_GRPC" --http "$LIGHT_HTTP" \
      --http-json --http-cbor --metrics "$LIGHT_METRICS"
    ;;
  floe-ready)
    curl --noproxy '*' -fsS --max-time 3 -H 'Accept: application/json' "http://$LIGHT_METRICS/health" |
      jq -e '.run.phase == "volatile" and (.run.peer_tip_block_no - .run.block_no) <= 2' >/dev/null
    ;;
  *) die "expected seed, amaru, amaru-ready, floe or floe-ready" ;;
esac
