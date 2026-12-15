#!/usr/bin/env bash
# Sourced by the light devnet commands from the repository root.
# shellcheck disable=SC2034
state=$(realpath -m "${RUN_DIR:?}/current")
configs=$state/configs
profile=$state/devnet/profile.json
bin=$(realpath -m "${CARGO_TARGET_DIR:?}/debug")
gateway="http://127.0.0.1:$KONDUIT_SERVER_GATEWAY_PORT"
merchant="http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT"

die() { echo "light devnet: $*" >&2; exit 1; }

role_url() {
  case $1 in
    gateway) echo "$gateway" ;;
    merchant) echo "$merchant" ;;
    *) die "unknown server role: $1" ;;
  esac
}

cardano_config() {
  cat <<TOML
[cardano]
backend = "floe-devnet"
uri = "http://$LIGHT_HTTP"
profile = $(jq -n --arg p "$profile" '$p')
TOML
}

wait_tx() {
  local tx=$1 attempt
  [[ $tx =~ ^[0-9a-f]{64}$ ]] || die "expected transaction hash, got $tx"
  for ((attempt = 0; attempt < 60; attempt++)); do
    if curl --noproxy '*' -fsS --max-time 3 \
      -H 'Content-Type: application/json' -H 'Accept: application/json' \
      --data "{\"hash\":\"$tx\"}" "http://$LIGHT_HTTP/query/read-tx" 2>/dev/null |
      jq -e --arg tx "$tx" '.tx.hash == $tx' >/dev/null; then
      return 0
    fi
    sleep 1
  done
  die "Floe did not index transaction $tx"
}

load_bln() {
  local file=$1
  unset KONDUIT_BLN_BACKEND KONDUIT_BLN_URL KONDUIT_BLN_MACAROON KONDUIT_BLN_TLS \
    KONDUIT_BLN_RUNE KONDUIT_BLN_BLOCK_TIME
  [[ -r $file ]] || die "cannot read BLN env file: $file"
  # User-owned, trusted shell config.
  # shellcheck disable=SC1090
  source "$file"
  : "${KONDUIT_BLN_URL:?missing BLN URL}"
  case ${KONDUIT_BLN_BACKEND:-} in
    lnd) : "${KONDUIT_BLN_MACAROON:?missing LND macaroon}" ;;
    cln) : "${KONDUIT_BLN_RUNE:?missing CLN rune}" ;;
    *) die "KONDUIT_BLN_BACKEND must be lnd or cln" ;;
  esac
}
