#!/usr/bin/env bash
# Repeat the L2 tests from docs/notes/test-against-remote-process-compose.md:
# one cln payment (consumer -> gateway -> merchant) and one bln payment,
# each checked against its lock. Any failure exits non-zero with a "FAIL:" line.
#
# Run from anywhere; needs the tunnels up and the channels open
# (setup-remote-channels.sh, or the smoke run on the dev host; see the note).
#   flake/heavy/scripts/test-l2-remote.sh [--no-bln] [--no-cln]
# Overrides: GATEWAY=http://127.0.0.1:5663 MERCHANT=http://127.0.0.1:5664
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
# Demo keys from the dev host: .run/configs (current), else .run/cln-demo (older copies).
CONFIGS=${CONFIGS:-$ROOT/.run/configs}
[ -d "$CONFIGS" ] || CONFIGS=$ROOT/.run/cln-demo
DO_CLN=1 DO_BLN=1
for a in "$@"; do
  case $a in
    --no-bln) DO_BLN=0 ;;
    --no-cln) DO_CLN=0 ;;
    *) echo "unknown arg $a" >&2; exit 2 ;;
  esac
done

trap 'echo "FAIL: unexpected error at line $LINENO" >&2' ERR
fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }
for t in curl jq xxd sha256sum cargo; do command -v "$t" >/dev/null || fail "missing tool $t"; done

step "preflight: tunnels"
curl -sf -m 5 "$GATEWAY/info" >/dev/null || fail "gateway $GATEWAY unreachable (ssh tunnel up?)"
curl -sf -m 5 "$MERCHANT/info" >/dev/null || fail "merchant $MERCHANT unreachable"
# The consumer's client config (signing key, tag, server url): konduit-client.toml
# from the dev host, or, from an older dev host, consumer.env, as env.
CLIENT_CONFIG=()
if [ -f "$CONFIGS/konduit-client.toml" ]; then
  CLIENT_CONFIG=(--config "$CONFIGS/konduit-client.toml")
elif [ -f "$CONFIGS/consumer.env" ]; then
  # shellcheck disable=SC1091
  . "$CONFIGS/consumer.env"
  export KONDUIT_CLIENT_SIGNING_KEY=$KONDUIT_SIGNING_KEY KONDUIT_CLIENT_TAG=$KONDUIT_TAG
  export KONDUIT_CLIENT_SERVER_URL=$KONDUIT_SERVER_URL
else
  fail "$CONFIGS has neither konduit-client.toml nor consumer.env"
fi

# Scratch state.
S=$(mktemp -d)
export KONDUIT_CLIENT_STORE__CONFIG=$S/config.cbor KONDUIT_CLIENT_STORE__CACHE=$S/cache.cbor
export KONDUIT_CLIENT_STORE__CHEQUE_BOOK=$S/book.cbor
B=$ROOT/target/debug/konduit-client-cli
client() { "$B" "${CLIENT_CONFIG[@]}" "$@"; }
echo "state dir: $S"

# Make the BLN invoice BEFORE the final client build: `cargo run -p bln-client`
# rebuilds konduit-client without the bln feature and clobbers the binary.
INV=
if [ $DO_BLN = 1 ]; then
  step "bln invoice (LND node from .env; values read without echoing)"
  [ -f .env ] || fail ".env missing (needs LND_BASE_URL, LND_MACAROON)"
  LND_BASE_URL=$(sed -nE 's/^LND_BASE_URL[[:space:]]*=[[:space:]]*"(.*)"[[:space:]]*$/\1/p' .env | head -1)
  LND_MACAROON=$(sed -nE 's/^LND_MACAROON[[:space:]]*=[[:space:]]*"(.*)"[[:space:]]*$/\1/p' .env | head -1)
  [ -n "$LND_BASE_URL" ] && [ -n "$LND_MACAROON" ] || fail "LND_* not found in .env"
  export LND_BASE_URL LND_MACAROON
  INV=$(cargo run -q -p bln-client --features cli -- invoice --amount-msat 300000 --description "demo" | jq -r .bolt11) \
    || fail "invoice creation"
  [ -n "$INV" ] && [ "$INV" != null ] || fail "empty invoice"
fi


squash() { # $1 = url ; prints current body
  local kt; kt=$(client info | jq -r .keytag)
  # no -f: a 400 "No channel" body must reach the caller
  curl -s -m 10 -H "KONDUIT: $kt" "$1/pay/konduit/squash"
}

step "channel present?"
R=$(squash "$GATEWAY") || fail "squash GET failed"
case $R in *"No channel"*) fail "gateway says No channel: run flake/heavy/scripts/setup-remote-channels.sh" ;; esac
before=$(echo "$R" | jq -r '(.. | objects | select(has("current")) | .current.body.amount) // empty' | head -1)
echo "consumer->gateway squashed before: ${before:-?}"

step "null squash"
CLN_DEMO_CONFIG_DIR=$CONFIGS KONDUIT_SERVER_GATEWAY_PORT=${GATEWAY##*:} \
  KONDUIT_SERVER_MERCHANT_PORT=${MERCHANT##*:} CARGO_TARGET_DIR=$ROOT/target \
  flake/heavy/scripts/submit-null-squash.sh >"$S/null-squash.log" 2>&1 \
  || { cat "$S/null-squash.log" >&2; fail "submit-null-squash.sh"; }

# Build last: the bln-client run and submit-null-squash.sh both rebuild konduit-client
# without bln and clobber the binary.
step "build client with bln"
cargo build -q -p konduit-client --features bln || fail "build"
client l2 --help | grep -q bln || fail "built binary has no bln subcommand"
SECRETS=()
pay() { # $1 = label, rest = args to l2
  local label=$1; shift
  step "$label"
  local out
  out=$(RUST_LOG=info client -y l2 "$@" 2>"$S/$label.err") || { tail -20 "$S/$label.err" >&2; fail "$label command exited non-zero"; }
  jq -c . <<<"$out" >&2
  local sec; sec=$(jq -r ".outcome.Success // empty" <<<"$out")
  [ -n "$sec" ] || { tail -20 "$S/$label.err" >&2; fail "$label did not return Success"; }
  SECRETS+=("$sec")
}
[ $DO_CLN = 1 ] && pay cln cln --payee "$MERCHANT" --amount 1000
[ $DO_BLN = 1 ] && pay bln bln --invoice "$INV" --amount 1000000

step "verify sha256(secret) == lock"
LOCKS=$(client cache log l2 | jq -r '.[] | select(.event.Commit) | .event.Commit.lock')
for s in "${SECRETS[@]}"; do
  h=$(printf %s "$s" | xxd -r -p | sha256sum | cut -c1-64)
  grep -qx "$h" <<<"$LOCKS" || fail "secret $s hashes to $h, not a committed lock"
  echo "ok $h"
done

step "channel totals"
after=$(squash "$GATEWAY" | jq -r '(.. | objects | select(has("current")) | .current.body.amount) // empty' | head -1)
# Flat fee per hop from each adaptor's /info: cln pays both hops, bln only the gateway's.
gfee=$(curl -sf -m 5 "$GATEWAY/info" | jq -r .tos.flat_fee)
mfee=$(curl -sf -m 5 "$MERCHANT/info" | jq -r .tos.flat_fee)
exp=$(( DO_CLN * (1000 + gfee + mfee) + DO_BLN * (1000000 + gfee) ))
echo "consumer->gateway: $before -> $after (expected +$exp)"
if [ -n "$before" ] && [ -n "$after" ]; then
  [ $((after - before)) -ge "$exp" ] || fail "total moved by $((after - before)), expected >= $exp"
fi
echo "PASS (state in $S)"
