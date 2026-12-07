#!/usr/bin/env bash
# Smoke test: the consumer pays through BOTH of the gateway's outbound
# rails, over the one consumer -> gateway konduit channel, against an
# already-running `process-compose-dev-env`.
#
#   cln: consumer -> gateway -> merchant, konduit channels on the devnet.
#        Passes when the commit returns the merchant's secret: only the
#        merchant knows it, so getting it back is the merchant's receipt.
#   bln: consumer -> gateway -> gateway's Lightning node -> a separate
#        BLN payee node (Bitcoin testnet, external). Passes when the payee
#        node reports the invoice paid, with the preimage the consumer got.
#
# The bln half needs two user-owned env files, the gateway's
# ($KONDUIT_BLN_ENV_FILE, default .env.bln) and the payee's
# ($KONDUIT_BLN_PAYEE_ENV_FILE, default .env.bln.payee), both in the
# shape described in flake/heavy/README.md. Without them the bln half is
# SKIPPED, not failed, so the cln half still runs for everyone. The
# payee's credentials only need to create and look up invoices. A direct
# channel gateway node -> payee node keeps the payment off public routing.
#
# Channels: only the default tags (consumer-gateway, gateway-merchant)
# are wired into the cln rail configs, so this uses those, opening each
# one only if it is not open yet. Re-running in the same deployment pays
# again over the same channels.
#
# Output: one PASS/SKIP/FAIL line per rail on stdout, narration on
# stderr. Exits non-zero at the first failure, naming the step.
#
# Runs inside the heavy dev shell, from the repository root:
#   flake/heavy/scripts/smoke-dual-rail.sh
# or as the disabled process-compose process:
#   process-compose process start smoke-dual-rail
#
# Env knobs:
#   SMOKE_CLN_AMOUNT            lovelace paid to the merchant (default 1000)
#   SMOKE_BLN_INVOICE_MSAT      payee invoice amount (default 1000000 = 1000 sat)
#   SMOKE_BLN_INBOUND_LOVELACE  inbound ceiling for the bln payment (default
#                               2000000). Must cover the invoice after FX,
#                               and fit the channel together with the cln
#                               payment and fees.
#   SMOKE_CHANNEL_LOVELACE      size of a channel this opens (default 10000000)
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

# --- preflight ------------------------------------------------------------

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

# The bln half runs only when both nodes are configured.
bln_skip=""
if [ ! -r "$GATEWAY_BLN_ENV" ]; then
  bln_skip="no readable gateway BLN env file ($GATEWAY_BLN_ENV)"
elif [ ! -r "$PAYEE_BLN_ENV" ]; then
  bln_skip="no readable BLN payee env file ($PAYEE_BLN_ENV)"
elif ! has_rail "$gateway_rails" bln; then
  fail "$GATEWAY_BLN_ENV exists but the gateway does not register the bln rail"
fi

# bln-client, run from outside the repository so its dotenv does not pick
# up the repo's .env: CLN settings there would win over the payee's LND
# ones. Credentials come only from the env file named in $1.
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
  say "building bln-client"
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

# --- channels -------------------------------------------------------------

begin "channels"

# Funds the wallets if needed and loads the connector, wallets and tags.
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

opened_any=0
ensure_channel() {
  local name="$1" wallet="$2" tag="$3" server_url="$4"
  if channel_open "$wallet" "$tag"; then
    say "$name: already open"
    return 0
  fi
  say "$name: opening with $CHANNEL_LOVELACE lovelace"
  KONDUIT_CLIENT_SIGNING_KEY="$wallet" KONDUIT_CLIENT_TAG="$tag" KONDUIT_CLIENT_SERVER_URL="$server_url" \
    cargo run -q -p konduit-client --features bln -- -y l1 open "$CHANNEL_LOVELACE" >&2 \
    || fail "$name: open failed"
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

ensure_channel consumer-gateway "$KONDUIT_CONSUMER_WALLET" "$KONDUIT_CONSUMER_GATEWAY_TAG" "$KONDUIT_GATEWAY_URL"
ensure_channel gateway-merchant "$KONDUIT_GATEWAY_WALLET" "$KONDUIT_GATEWAY_MERCHANT_TAG" "$KONDUIT_MERCHANT_URL"

if [ "$opened_any" = 1 ]; then
  # The servers check channels against their own indexed view, which
  # polls every 10s, and refuse to pay until a first receipt exists.
  say "waiting 15s for the indexer"
  sleep 15
  "$SCRIPTS/submit-null-squash.sh" >&2 || fail "null squashes failed"
fi

# The consumer: its key, the consumer-gateway tag, the gateway's url.
consumer_config="$CLN_DEMO_CONFIG_DIR/konduit-client.toml"

# Pulls the secret out of a pay command's output: the commit outcome is
# printed as JSON, `{"Success": "<hex>"}` or `"Pending"`.
secret_of() {
  grep -o '"Success": *"[0-9a-f]\{64\}"' <<< "$1" | grep -o '[0-9a-f]\{64\}' | head -n1 || true
}

# --- cln --------------------------------------------------------------------

begin "cln: consumer -> gateway -> merchant"

cln_out="$(cargo run -q -p konduit-client --features bln -- --config "$consumer_config" -y l2 cln --payee "$MERCHANT_URL" --amount "$CLN_AMOUNT" 2>&1)" \
  || { say "$cln_out"; fail "konduit-client l2 cln failed"; }
say "$cln_out"
cln_secret="$(secret_of "$cln_out")"
if [ -z "$cln_secret" ]; then
  grep -q '"Pending"' <<< "$cln_out" \
    && fail "commit is Pending: nothing resolves pending commits yet"
  fail "no secret in the commit outcome"
fi
echo "PASS cln  $CLN_AMOUNT lovelace to merchant, secret $cln_secret"

# --- bln --------------------------------------------------------------------

begin "bln: consumer -> gateway -> BLN payee"

if [ -n "$bln_skip" ]; then
  say "skipping: $bln_skip"
  echo "SKIP bln  $bln_skip"
  exit 0
fi

invoice="$(bln_cli "$PAYEE_BLN_ENV" invoice \
  --amount-msat "$BLN_INVOICE_MSAT" \
  --description "konduit dual-rail smoke $(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  | jq -er '.bolt11')" || fail "creating the payee invoice failed"
say "payee invoice: $invoice"

status="$(bln_cli "$PAYEE_BLN_ENV" invoice-status --invoice "$invoice")" \
  || fail "looking up the fresh payee invoice failed"
[ "$(jq -r '.state' <<< "$status")" = open ] || fail "fresh invoice is not open: $status"

bln_out="$(cargo run -q -p konduit-client --features bln -- --config "$consumer_config" -y l2 bln \
  --invoice "$invoice" --amount "$BLN_INBOUND_LOVELACE" 2>&1)" \
  || { say "$bln_out"; fail "konduit-client l2 bln failed"; }
say "$bln_out"
bln_secret="$(secret_of "$bln_out")"
if [ -z "$bln_secret" ]; then
  grep -q '"Pending"' <<< "$bln_out" \
    && fail "commit is Pending: nothing resolves pending commits yet"
  fail "no secret in the commit outcome"
fi

# The payee's own word for it, not the gateway's.
status=""
for _ in $(seq 15); do
  status="$(bln_cli "$PAYEE_BLN_ENV" invoice-status --invoice "$invoice")" \
    || fail "looking up the payee invoice failed"
  [ "$(jq -r '.state' <<< "$status")" = paid ] && break
  sleep 2
done
say "payee invoice status: $status"
[ "$(jq -r '.state' <<< "$status")" = paid ] || fail "payee does not report the invoice paid"
[ "$(jq -r '.preimage // ""' <<< "$status")" = "$bln_secret" ] \
  || fail "payee preimage differs from the secret the consumer got"
received="$(jq -r '.amount_received_msat // 0' <<< "$status")"
[ "$received" -ge "$BLN_INVOICE_MSAT" ] \
  || fail "payee received $received msat, invoice was $BLN_INVOICE_MSAT"

echo "PASS bln  $received msat to payee, preimage $bln_secret"
