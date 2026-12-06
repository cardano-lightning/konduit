#!/usr/bin/env bash
# Consented BLN payment through the gateway: mints an invoice on the BLN
# payee node ($KONDUIT_BLN_PAYEE_ENV_FILE) and pays it with `l2 bln`
# WITHOUT --yes, so the quoted fee, maximum debit and timeout are shown
# for approval. The gateway's own node ($KONDUIT_BLN_ENV_FILE) pays.
#
# For the automated check of both rails, see smoke-dual-rail.sh.
set -euo pipefail

: "${KONDUIT_BLN_PAYEE_ENV_FILE:?Set KONDUIT_BLN_PAYEE_ENV_FILE to the BLN payee env file}"
: "${CLN_DEMO_CONFIG_DIR:?Start the heavy development shell first}"
: "${RUN_DIR:?}"
[ -r "$KONDUIT_BLN_PAYEE_ENV_FILE" ] || { echo "BLN payee env file is not readable" >&2; exit 1; }

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$RUN_DIR/cargo-target-cli}"
cargo build -q -p bln-client --features cli

# Payee credentials only, and run from outside the repository so
# bln-client's dotenv cannot mix in the repo's .env.
invoice_json="$(
  set -a
  # shellcheck disable=SC1090
  source "$KONDUIT_BLN_PAYEE_ENV_FILE"
  set +a
  case "${KONDUIT_BLN_BACKEND:-}" in
    lnd)
      : "${KONDUIT_BLN_URL:?}"
      : "${KONDUIT_BLN_MACAROON:?}"
      export LND_BASE_URL="$KONDUIT_BLN_URL" LND_MACAROON="$KONDUIT_BLN_MACAROON"
      unset CLN_BASE_URL CLN_RUNE
      ;;
    cln)
      : "${KONDUIT_BLN_URL:?}"
      : "${KONDUIT_BLN_RUNE:?}"
      export CLN_BASE_URL="$KONDUIT_BLN_URL" CLN_RUNE="$KONDUIT_BLN_RUNE"
      unset LND_BASE_URL LND_MACAROON
      ;;
    *) echo "KONDUIT_BLN_BACKEND must be lnd or cln" >&2; exit 1 ;;
  esac
  bin="$CARGO_TARGET_DIR/debug/bln-cli"
  cd "$(mktemp -d)"
  "$bin" invoice \
    --amount-msat "${KONDUIT_BLN_INVOICE_AMOUNT_MSAT:-1000000}" \
    --description "Konduit local BLN demo"
)"
invoice="$(jq -er '.bolt11' <<< "$invoice_json")"
echo "Invoice created on the BLN payee node. Starting consented payment."
set -a
# shellcheck disable=SC1091
source "$CLN_DEMO_CONFIG_DIR/consumer.env"
set +a
cargo run -q -p konduit-client --features bln -- l2 bln \
  --invoice "$invoice" --amount "${KONDUIT_BLN_INBOUND_AMOUNT_LOVELACE:-2000000}"
