#!/usr/bin/env bash
# Repeat the L2 tests from docs/notes/test-against-remote-process-compose.md:
# one cln payment (consumer -> gateway -> merchant) and one bln payment,
# each checked against its lock. Any failure exits non-zero with a "FAIL:" line.
#
# Run from anywhere; needs the tunnels up and the channels open (setup-remote-channels.sh).
# Pays from the consumer's client dir (.run/client, written by write-client-config.sh if
# missing), on its Opened channel tagged $CONSUMER_TAG; its state (cheque book, cache,
# history) is the client dir's, as for a demo.
#   flake/heavy/scripts/test-l2-remote.sh [--no-bln] [--no-cln]
# Overrides: GATEWAY=http://127.0.0.1:5663 MERCHANT=http://127.0.0.1:5664,
# CONSUMER_DIR (client dir), CONSUMER_TAG (hex or @text, default @consumer-gateway),
# CLN_AMOUNT (default 1000), BLN_SATS (default 300), BLN_AMOUNT (lovelace principal for the
# bln invoice, default 1000000: enough for 300 sat at the devnet's FX, seen live 2026-12-08).
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
CONSUMER_DIR=${CONSUMER_DIR:-$ROOT/.run/client}
CONSUMER_TAG=${CONSUMER_TAG:-@consumer-gateway}
CLN_AMOUNT=${CLN_AMOUNT:-1000}
BLN_SATS=${BLN_SATS:-300}
BLN_AMOUNT=${BLN_AMOUNT:-1000000}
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
[ -f "$CONSUMER_DIR/konduit-client.toml" ] \
  || flake/heavy/scripts/write-client-config.sh consumer "$CONSUMER_DIR"

# Make the BLN invoice BEFORE the client build: building bln-client rebuilds konduit-client
# without the bln feature and clobbers the binary (as seen in 2026-11; not rechecked).
INV=
if [ $DO_BLN = 1 ]; then
  step "bln invoice ($BLN_SATS sat, LND node from .env)"
  INV=$(flake/heavy/scripts/demo-invoice.sh "$BLN_SATS" demo) || fail "invoice creation"
  [ -n "$INV" ] || fail "empty invoice"
fi

step "build client with bln"
cargo build -q -p konduit-client --features bln || fail "build"
B=$ROOT/target/debug/konduit-client-cli
client() { (cd "$CONSUMER_DIR" && "$B" "$@"); }
client l2 --help | grep -q bln || fail "built binary has no bln subcommand"

case $CONSUMER_TAG in
  @*) TAG_HEX=$(printf %s "${CONSUMER_TAG#@}" | xxd -p | tr -d '\n') ;;
  *) TAG_HEX=$(printf %s "$CONSUMER_TAG" | tr 'A-F' 'a-f') ;;
esac
channel() { # the Opened consumer channel with our tag, as `status` shows it
  client status | jq -c --arg t "$TAG_HEX" \
    'first(.channels[] | select(.key == "consumer" and .tag == $t and .l1.stage == "Opened")) // empty'
}

step "channel present?"
CH=$(channel)
[ -n "$CH" ] || fail "no Opened consumer channel tagged $CONSUMER_TAG: run flake/heavy/scripts/setup-remote-channels.sh"
KEYTAG=$(jq -r .keytag <<<"$CH")
case $(jq -r .l2_status <<<"$CH") in
  fetched) ;;
  no_squash)
    step "null squash"
    client -y l2 squash --channel "$KEYTAG" >/dev/null || fail "null squash"
    CH=$(channel)
    ;;
  not_seen) fail "the gateway doesn't see channel $CONSUMER_TAG yet: wait, or run setup-remote-channels.sh" ;;
  *) fail "channel $CONSUMER_TAG: $(jq -c '{l2_status, l2_error}' <<<"$CH")" ;;
esac
before=$(jq -r '.l2.squash_amount // empty' <<<"$CH")
echo "consumer->gateway squashed before: ${before:-?}"

SECRETS=()
S=$(mktemp -d)
pay() { # $1 = label, rest = args to l2
  local label=$1; shift
  step "$label"
  local out
  out=$(RUST_LOG=info client -y l2 "$@" --channel "$KEYTAG" 2>"$S/$label.err") \
    || { tail -20 "$S/$label.err" >&2; fail "$label command exited non-zero"; }
  jq -c . <<<"$out" >&2
  local sec; sec=$(jq -r ".outcome.Success // empty" <<<"$out")
  [ -n "$sec" ] || { tail -20 "$S/$label.err" >&2; fail "$label did not return Success"; }
  SECRETS+=("$sec")
}
# cln needs the gateway -> merchant channel too (setup-remote-channels.sh opens it).
[ $DO_CLN = 1 ] && pay cln cln --payee "$MERCHANT" --amount "$CLN_AMOUNT"
[ $DO_BLN = 1 ] && pay bln bln --invoice "$INV" --amount "$BLN_AMOUNT"

step "verify sha256(secret) == lock"
LOCKS=$(client state dump history --to json | jq -r '.entries[] | .event.Committed // empty | .lock')
for s in "${SECRETS[@]}"; do
  h=$(printf %s "$s" | xxd -r -p | sha256sum | cut -c1-64)
  grep -qx "$h" <<<"$LOCKS" || fail "secret $s hashes to $h, not a committed lock"
  echo "ok $h"
done

step "channel totals"
after=$(channel | jq -r '.l2.squash_amount // empty')
# Flat fee per hop from each adaptor's /info: cln pays both hops, bln only the gateway's.
gfee=$(curl -sf -m 5 "$GATEWAY/info" | jq -r .tos.flat_fee)
mfee=$(curl -sf -m 5 "$MERCHANT/info" | jq -r .tos.flat_fee)
exp=$((DO_CLN * (CLN_AMOUNT + gfee + mfee) + DO_BLN * (BLN_AMOUNT + gfee)))
echo "consumer->gateway: $before -> $after (expected +$exp)"
if [ -n "$before" ] && [ -n "$after" ]; then
  [ $((after - before)) -ge "$exp" ] || fail "total moved by $((after - before)), expected >= $exp"
fi
echo "PASS (logs in $S, client state in $CONSUMER_DIR/.konduit)"
