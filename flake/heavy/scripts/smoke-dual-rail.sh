#!/usr/bin/env bash
# Smoke test of both gateway rails over the consumer -> gateway channel:
#   cln: consumer -> gateway -> merchant; passes when the merchant's secret comes back.
#   bln: consumer -> gateway -> external BLN payee; passes when the payee reports
#        the invoice paid with the consumer's preimage. SKIPPED without
#        $KONDUIT_BLN_ENV_FILE (.env.bln) and $KONDUIT_BLN_PAYEE_ENV_FILE (.env.bln.payee).
# Opens the default-tag channels if needed. One PASS/SKIP/FAIL line per rail on stdout.
#
# Knobs: SMOKE_CLN_AMOUNT (1000), SMOKE_BLN_INVOICE_MSAT (1000000),
# SMOKE_BLN_INBOUND_LOVELACE (2000000), SMOKE_CHANNEL_LOVELACE (10000000).
set -euo pipefail

: "${ROOT_DIR:?Start the heavy development shell first}"
: "${RUN_DIR:?}"
: "${CLN_DEMO_CONFIG_DIR:?}"
: "${KONDUIT_SERVER_GATEWAY_PORT:?}"
: "${KONDUIT_SERVER_MERCHANT_PORT:?}"

SCRIPTS="$ROOT_DIR/flake/heavy/scripts"
GATEWAY_URL="http://127.0.0.1:$KONDUIT_SERVER_GATEWAY_PORT"
MERCHANT_URL="http://127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT"
CLN_AMOUNT="${SMOKE_CLN_AMOUNT:-1000}"
BLN_INVOICE_MSAT="${SMOKE_BLN_INVOICE_MSAT:-1000000}"
BLN_INBOUND_LOVELACE="${SMOKE_BLN_INBOUND_LOVELACE:-2000000}"
CHANNEL_LOVELACE="${SMOKE_CHANNEL_LOVELACE:-10000000}"
GATEWAY_BLN_ENV="${KONDUIT_BLN_ENV_FILE:-$ROOT_DIR/.env.bln}"
PAYEE_BLN_ENV="${KONDUIT_BLN_PAYEE_ENV_FILE:-$ROOT_DIR/.env.bln.payee}"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$RUN_DIR/cargo-target-cli}"
mkdir -p "$CARGO_TARGET_DIR"
cd "$ROOT_DIR"

say() { echo "$@" >&2; }
step=""
begin() {
  step="$1"
  say
  say "== $step"
}
fail() {
  say "FAIL [$step]: $*"
  echo "FAIL $step"
  exit 1
}

begin "preflight"

rails_of() {
  curl --fail --silent --show-error "$1/info" | jq -c '.tos.rails // []'
}

has_rail() {
  jq -e --arg rail "$2" 'index($rail) != null' <<< "$1" > /dev/null
}

gateway_rails="$(rails_of "$GATEWAY_URL")" || fail "gateway $GATEWAY_URL/info unreachable"
merchant_rails="$(rails_of "$MERCHANT_URL")" || fail "merchant $MERCHANT_URL/info unreachable"
say "gateway rails: $gateway_rails"
say "merchant rails: $merchant_rails"
has_rail "$gateway_rails" cln || fail "gateway does not register the cln rail"
has_rail "$merchant_rails" cln || fail "merchant does not register the cln rail"

bln_skip=""
if [ ! -r "$GATEWAY_BLN_ENV" ]; then
  bln_skip="no readable gateway BLN env file ($GATEWAY_BLN_ENV)"
elif [ ! -r "$PAYEE_BLN_ENV" ]; then
  bln_skip="no readable BLN payee env file ($PAYEE_BLN_ENV)"
elif ! has_rail "$gateway_rails" bln; then
  fail "$GATEWAY_BLN_ENV exists but the gateway does not register the bln rail"
fi

# bln-client with only the env file $1's credentials, run outside the repo so
# its dotenv does not read the repo .env.
bln_client_bin="$CARGO_TARGET_DIR/debug/bln-cli"
bln_client_dir=""
bln_cli() {
  local env_file="$1"
  shift
  (
    set -a
    # shellcheck disable=SC1090
    source "$env_file"
    set +a
    case "${KONDUIT_BLN_BACKEND:-}" in
      lnd)
        : "${KONDUIT_BLN_URL:?KONDUIT_BLN_URL missing in $env_file}"
        : "${KONDUIT_BLN_MACAROON:?KONDUIT_BLN_MACAROON missing in $env_file}"
        export LND_BASE_URL="$KONDUIT_BLN_URL" LND_MACAROON="$KONDUIT_BLN_MACAROON"
        unset CLN_BASE_URL CLN_RUNE
        ;;
      cln)
        : "${KONDUIT_BLN_URL:?KONDUIT_BLN_URL missing in $env_file}"
        : "${KONDUIT_BLN_RUNE:?KONDUIT_BLN_RUNE missing in $env_file}"
        export CLN_BASE_URL="$KONDUIT_BLN_URL" CLN_RUNE="$KONDUIT_BLN_RUNE"
        unset LND_BASE_URL LND_MACAROON
        ;;
      *) echo "KONDUIT_BLN_BACKEND must be lnd or cln in $env_file" >&2; exit 1 ;;
    esac
    if [ -n "${KONDUIT_BLN_BLOCK_TIME:-}" ]; then
      export BLN_BLOCK_TIME="$KONDUIT_BLN_BLOCK_TIME"
    fi
    cd "$bln_client_dir"
    "$bln_client_bin" "$@"
  )
}

if [ -z "$bln_skip" ]; then
  cargo build -q -p bln-client --features cli
  bln_client_dir="$(mktemp -d)"
  trap 'rm -rf "$bln_client_dir"' EXIT
  for role in gateway payee; do
    env_file="$GATEWAY_BLN_ENV"
    [ "$role" = payee ] && env_file="$PAYEE_BLN_ENV"
    health="$(bln_cli "$env_file" health)" || fail "$role BLN node health check failed"
    say "$role BLN node: $(jq -c '{backend, alias, network, num_active_channels}' <<< "$health")"
  done
fi

begin "channels"

wallet_env="$("$SCRIPTS/fund-cln-wallets.sh")" || fail "funding the demo wallets failed"
eval "$wallet_env"

konduit_cli() {
  cargo run -q -p konduit-cli -- "$@"
}

channel_open() {
  local wallet="$1" tag="$2"
  KONDUIT_WALLET="$wallet" konduit_cli consumer show tip --output-json \
    | jq -e --arg tag "$tag" \
      '[.channels // [] | .[] | select(.tag == $tag and .stage.label == "opened")] | length > 0' \
      > /dev/null
}

# konduit-client-cli runs from one dir per party, configs from write-client-config.sh
# (written if missing, from $CLN_DEMO_CONFIG_DIR/.env.<role> and this host's ports):
# $RUN_DIR/client (consumer, adaptors gateway and merchant), $RUN_DIR/client-gateway
# (gateway, adaptor merchant). Untested on the dev host since the switch (2026-12-08).
cargo build -q -p konduit-client --features bln
client_bin="$CARGO_TARGET_DIR/debug/konduit-client-cli"
case "$client_bin" in /*) ;; *) client_bin="$ROOT_DIR/$client_bin" ;; esac
client() { # role, args
  local role="$1" dir="$RUN_DIR/client"
  shift
  [ "$role" = gateway ] && dir="$RUN_DIR/client-gateway"
  if [ ! -f "$dir/konduit-client.toml" ]; then
    CONFIGS="$CLN_DEMO_CONFIG_DIR" GATEWAY="$GATEWAY_URL" MERCHANT="$MERCHANT_URL" \
      KUPO="http://127.0.0.1:$KUPO_UTXO_PORT" NODE_SOCKET="$CARDANO_NODE_SOCKET_PATH" \
      "$SCRIPTS/write-client-config.sh" "$role" "$dir" >&2
  fi
  (cd "$dir" && "$client_bin" "$@")
}

opened_any=0
ensure_channel() { # name, role, wallet, tag (hex), adaptor name
  local name="$1" role="$2" wallet="$3" tag="$4" adaptor="$5"
  if channel_open "$wallet" "$tag"; then
    say "$name: already open"
    return 0
  fi
  say "$name: opening with $CHANNEL_LOVELACE lovelace"
  client "$role" l1 open --key "$role" --tag "$tag" --adaptor "$adaptor" "$CHANNEL_LOVELACE" >&2 \
    || fail "$name: queueing the open failed"
  client "$role" -y l1 submit >&2 || fail "$name: open failed"
  for _ in $(seq 60); do
    if channel_open "$wallet" "$tag"; then
      say "$name: open on chain"
      opened_any=1
      return 0
    fi
    sleep 2
  done
  fail "$name: open did not show up on chain"
}

ensure_channel consumer-gateway consumer "$KONDUIT_CONSUMER_WALLET" "$KONDUIT_CONSUMER_GATEWAY_TAG" gateway
ensure_channel gateway-merchant gateway "$KONDUIT_GATEWAY_WALLET" "$KONDUIT_GATEWAY_MERCHANT_TAG" merchant

if [ "$opened_any" = 1 ]; then
  # Servers need their indexer (10s poll) to see the channels, and a first receipt.
  say "waiting 15s for the indexer"
  sleep 15
  "$SCRIPTS/submit-null-squash.sh" >&2 || fail "null squashes failed"
fi

# Pays with `l2 "$@"` and sets $secret from the commit outcome
# ({"Success": "<hex>"} or "Pending").
pay() {
  local out
  # tag: matches any consumer channel with that tag; ambiguous if an older one was closed.
  out="$(client consumer -y l2 "$@" --channel "tag:$KONDUIT_CONSUMER_GATEWAY_TAG" 2>&1)" \
    || { say "$out"; fail "konduit-client l2 $1 failed"; }
  say "$out"
  secret="$(grep -o '"Success": *"[0-9a-f]\{64\}"' <<< "$out" | grep -o '[0-9a-f]\{64\}' | head -n1 || true)"
  [ -n "$secret" ] && return
  grep -q '"Pending"' <<< "$out" && fail "commit is Pending: nothing resolves pending commits yet"
  fail "no secret in the commit outcome"
}

begin "cln: consumer -> gateway -> merchant"
pay cln --payee "$MERCHANT_URL" --amount "$CLN_AMOUNT"
echo "PASS cln  $CLN_AMOUNT lovelace to merchant, secret $secret"

begin "bln: consumer -> gateway -> BLN payee"
if [ -n "$bln_skip" ]; then
  echo "SKIP bln  $bln_skip"
  exit 0
fi

invoice="$(bln_cli "$PAYEE_BLN_ENV" invoice --amount-msat "$BLN_INVOICE_MSAT" \
  --description "konduit dual-rail smoke $(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  | jq -er '.bolt11')" || fail "creating the payee invoice failed"
state() { bln_cli "$PAYEE_BLN_ENV" invoice-status --invoice "$invoice"; }
status="$(state)" || fail "invoice lookup failed"
[ "$(jq -r .state <<< "$status")" = open ] || fail "fresh invoice is not open: $status"

pay bln --invoice "$invoice" --amount "$BLN_INBOUND_LOVELACE"

for _ in $(seq 15); do
  status="$(state)" || fail "invoice lookup failed"
  [ "$(jq -r .state <<< "$status")" = paid ] && break
  sleep 2
done
say "payee invoice status: $status"
[ "$(jq -r .state <<< "$status")" = paid ] || fail "payee does not report the invoice paid"
[ "$(jq -r '.preimage // ""' <<< "$status")" = "$secret" ] || fail "payee preimage differs from the consumer's secret"
received="$(jq -r '.amount_received_msat // 0' <<< "$status")"
[ "$received" -ge "$BLN_INVOICE_MSAT" ] || fail "payee received $received msat, invoice was $BLN_INVOICE_MSAT"
echo "PASS bln  $received msat to payee, preimage $secret"
