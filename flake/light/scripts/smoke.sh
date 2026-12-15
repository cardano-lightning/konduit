#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "${ROOT_DIR:?Enter the light dev shell first}"

# shellcheck source=flake/light/scripts/common.sh
source flake/light/scripts/common.sh

step=channels
trap 'echo "FAIL $step (line $LINENO)" >&2' ERR

client() {
  local role=$1
  shift
  (cd "$state/client-$role" && "$bin/konduit-client-cli" -y "$@")
}

open_channel() {
  local role=$1 adaptor=$2 tag=$3 tx marker=$state/client-$1/open-tx
  if [[ -s $marker ]]; then
    tx=$(< "$marker")
  else
    client "$role" l1 open --key "$role" --tag "@$tag" --adaptor "$adaptor" \
      "${SMOKE_CHANNEL_LOVELACE:-10000000}" >&2
    tx=$(client "$role" l1 submit | jq -er .txid)
    printf '%s\n' "$tx" > "$marker"
  fi
  wait_tx "$tx"
  echo "confirmed $tag in $tx" >&2
}

wait_channel() {
  local role=$1 tag=$2 attempt
  for ((attempt = 0; attempt < 30; attempt++)); do
    if client "$role" status | jq -e --arg tag "@$tag" '
      .l1_source == "chain" and any(.channels[]?;
        .tag == $tag and .l1.stage == "Opened"
        and (.l2_status == "no_squash" or .l2_status == "fetched"))
    ' >/dev/null; then
      return 0
    fi
    sleep 1
  done
  die "FAIL channels: adaptor did not adopt $tag"
}

pay() {
  local result
  result=$(client consumer l2 "$@" --channel '@consumer-gateway') || return
  jq -er '.. | objects | .Success? | strings | select(test("^[0-9a-f]{64}$"))' <<< "$result"
}

curl --noproxy '*' -fsS --max-time 5 "$gateway/health" >/dev/null
curl --noproxy '*' -fsS --max-time 5 "$merchant/health" >/dev/null
open_channel consumer gateway consumer-gateway
open_channel gateway merchant gateway-merchant
wait_channel consumer consumer-gateway
wait_channel gateway gateway-merchant

if [[ ${1:-} == --channels-only ]]; then
  exit 0
fi

step=cln
amount=${SMOKE_CLN_AMOUNT:-1000}
secret=$(pay cln --payee "$merchant" --amount "$amount")
echo "PASS cln $amount lovelace to merchant, secret $secret"

step=bln
msat=${SMOKE_BLN_INVOICE_MSAT:-1000000}
if [[ -n ${KONDUIT_LIGHT_BLN_CONFIG:-} ]]; then
  [[ -z ${KONDUIT_BLN_ENV_FILE:-}${KONDUIT_BLN_PAYEE_ENV_FILE:-} ]] ||
    die "choose either KONDUIT_LIGHT_BLN_CONFIG or the BLN env files"
  curl --noproxy '*' -fsS --max-time 5 "$gateway/info" |
    jq -e '.tos.rails | index("bln") != null' >/dev/null ||
    die "restart the light stack with KONDUIT_LIGHT_BLN_CONFIG to enable the BLN rail"
  fixture=(python3 "$ROOT_DIR/flake/light/scripts/bln-fixture.py" "$KONDUIT_LIGHT_BLN_CONFIG")
  created=$("${fixture[@]}" invoice "$msat")
  invoice=$(jq -er .bolt11 <<< "$created")
  label=$(jq -er .label <<< "$created")
  secret=$(pay bln --invoice "$invoice" --amount "${SMOKE_BLN_INBOUND_LOVELACE:-2000000}")
  "${fixture[@]}" settled "$label" "$msat" <<< "$secret"
  echo "PASS bln $msat msat to cln-test (colo2)"
  exit 0
fi

gateway_env=${KONDUIT_BLN_ENV_FILE:-}
payee_env=${KONDUIT_BLN_PAYEE_ENV_FILE:-}
if [[ -z $gateway_env || -z $payee_env ]]; then
  echo "SKIP bln: set KONDUIT_LIGHT_BLN_CONFIG or both BLN env files"
  exit 0
fi

bln_cli() (
  local file=$1
  shift
  load_bln "$file"
  unset LND_BASE_URL LND_MACAROON LND_TLS CLN_BASE_URL CLN_RUNE BLN_BLOCK_TIME
  if [[ $KONDUIT_BLN_BACKEND == lnd ]]; then
    export LND_BASE_URL="$KONDUIT_BLN_URL" LND_MACAROON="$KONDUIT_BLN_MACAROON"
    if [[ -n ${KONDUIT_BLN_TLS:-} ]]; then export LND_TLS="$KONDUIT_BLN_TLS"; fi
  else
    export CLN_BASE_URL="$KONDUIT_BLN_URL" CLN_RUNE="$KONDUIT_BLN_RUNE"
  fi
  if [[ -n ${KONDUIT_BLN_BLOCK_TIME:-} ]]; then export BLN_BLOCK_TIME="$KONDUIT_BLN_BLOCK_TIME"; fi
  cd "$configs"
  "$bin/bln-cli" "$@"
)

bln_cli "$gateway_env" health >/dev/null
bln_cli "$payee_env" health >/dev/null
invoice=$(bln_cli "$payee_env" invoice --amount-msat "$msat" --description "Konduit light smoke" |
  jq -er .bolt11)
secret=$(pay bln --invoice "$invoice" --amount "${SMOKE_BLN_INBOUND_LOVELACE:-2000000}")
for _ in $(seq 15); do
  status=$(bln_cli "$payee_env" invoice-status --invoice "$invoice")
  if jq -e --arg secret "$secret" --argjson msat "$msat" \
    '.state == "paid" and .preimage == $secret and .amount_received_msat >= $msat' <<< "$status" >/dev/null; then
    echo "PASS bln $msat msat to payee"
    exit 0
  fi
  sleep 2
done
echo "FAIL bln: payee did not confirm the amount and preimage" >&2
exit 1
