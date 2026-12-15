#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "${ROOT_DIR:?Enter the light dev shell first}"
source flake/light/scripts/common.sh

origin="http://127.0.0.1:${KONDUIT_LIGHT_RESOURCE_PORT:-5675}"
url=$origin/resource
msat=${SMOKE_X402_BLN_MSAT:-100000}

host() (
  local action=$1
  shift
  local config=${KONDUIT_LIGHT_BLN_CONFIG:-}
  unset LND_BASE_URL LND_MACAROON LND_TLS CLN_BASE_URL CLN_RUNE BLN_BLOCK_TIME
  if [[ -n $config ]]; then
    [[ -z ${KONDUIT_BLN_ENV_FILE:-}${KONDUIT_BLN_PAYEE_ENV_FILE:-} ]] ||
      die "choose either KONDUIT_LIGHT_BLN_CONFIG or both BLN env files"
    config=$(realpath "$config")
  else
    [[ -n ${KONDUIT_BLN_ENV_FILE:-} && -n ${KONDUIT_BLN_PAYEE_ENV_FILE:-} ]] ||
      die "x402 needs a funded BLN test pair (team TOML or both BLN env files)"
    load_bln "$KONDUIT_BLN_PAYEE_ENV_FILE"
    if [[ $KONDUIT_BLN_BACKEND == lnd ]]; then
      export LND_BASE_URL="$KONDUIT_BLN_URL" LND_MACAROON="$KONDUIT_BLN_MACAROON"
      if [[ -n ${KONDUIT_BLN_TLS:-} ]]; then export LND_TLS="$KONDUIT_BLN_TLS"; fi
    else
      export CLN_BASE_URL="$KONDUIT_BLN_URL" CLN_RUNE="$KONDUIT_BLN_RUNE"
    fi
    if [[ -n ${KONDUIT_BLN_BLOCK_TIME:-} ]]; then export BLN_BLOCK_TIME="$KONDUIT_BLN_BLOCK_TIME"; fi
  fi
  # Keep bln-cli away from the repository's .env and out of its implicit defaults.
  cd "$configs"
  exec python3 -B "$ROOT_DIR/flake/light/scripts/resources.py" "$action" \
    "$state/x402.sqlite3" "$origin" "$merchant" "$bin" "${SMOKE_CLN_AMOUNT:-1000}" \
    "$msat" "$config" "$@"
)

case ${1:-} in
  serve) host serve ;;
  ready) curl --noproxy '*' -fsS --max-time 3 "$origin/health" >/dev/null ;;
  smoke)
    curl --noproxy '*' -fsS --max-time 5 "$gateway/info" |
      jq -e '(.tos.rails | index("cln")) != null and (.tos.rails | index("bln")) != null' >/dev/null ||
      die "gateway must advertise both native rails"
    bash flake/light/scripts/x402.sh ready
    bash flake/light/scripts/smoke.sh --channels-only
    consumer() { (cd "$state/client-consumer" && "$bin/konduit-client-cli" "$@"); }
    start=$(consumer state dump history --to json | jq -er '.next_seq')
    hashes=()
    for rail in cln bln cln bln; do
      flags=()
      if [[ $rail == bln ]]; then
        flags=(--max-msat "$msat" --bln-principal "${SMOKE_BLN_INBOUND_LOVELACE:-2000000}"
          --bitcoin-test-network "${SMOKE_X402_BITCOIN_NETWORK:-testnet}")
      fi
      result=$(consumer -y l2 fetch "$url" \
        --channel @consumer-gateway --rail "$rail" --check-replay \
        --max-debit "${SMOKE_X402_MAX_DEBIT:-3000000}" "${flags[@]}")
      hash=$(jq -er --arg rail "$rail" '
        select(.rail == $rail and .replayRejected and
          (.body | fromjson | .resource) == "hello from the Konduit merchant")
        | .transaction | select(test("^[a-f0-9]{64}$"))
      ' <<<"$result")
      hashes+=("$hash")
      echo "PASS $rail purchase, replay rejected"
    done
    expected=$(jq -cn '$ARGS.positional' --args "${hashes[@]}")
    consumer state dump history --to json | jq -e --argjson start "$start" --argjson expected "$expected" '
      [.entries[] | select(.seq >= $start) | .event.Committed // empty]
      | (map(.rail) == ["cln", "bln", "cln", "bln"]) and (map(.lock) == $expected)
    ' >/dev/null || die "expected exactly four new payment commits matching the receipts"
    host verify "${hashes[@]}"
    echo "PASS x402: 2 CLN and 2 BLN purchases"
    ;;
  *) die "usage: x402.sh serve|ready|smoke" ;;
esac
