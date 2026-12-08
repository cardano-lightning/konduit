#!/usr/bin/env bash
# Ask the LND node in the repo .env for a fixed-amount BOLT11 invoice, for the demo:
#   konduit-client-cli l2 bln --invoice "$(flake/heavy/scripts/demo-invoice.sh 300)" --amount <lovelace>
#
#   flake/heavy/scripts/demo-invoice.sh <sats> [description]
#
# Stdout is the bolt11 and nothing else; everything else goes to stderr.
# Reads LND_BASE_URL and LND_MACAROON from .env without echoing them (no set -x here).
# Runs bln-cli (package bln-client, feature cli): $BLN_CLI if set, else bln-cli on PATH,
# else built with cargo. test-l2-remote.sh says building bln-client clobbers a bln-featured
# konduit-client-cli build (unverified): fetch the invoice before building the client.
set -euo pipefail

usage() { echo "usage: $(basename "$0") <sats> [description]" >&2; exit 2; }
fail() { echo "demo-invoice: $*" >&2; exit 1; }

[ $# -ge 1 ] && [ $# -le 2 ] || usage
SATS=$1
DESC=${2:-demo}
[[ $SATS =~ ^[1-9][0-9]{0,11}$ ]] || usage
MSAT=$((SATS * 1000))

cd "$(dirname "$0")/../../.."
ROOT=$PWD
command -v jq >/dev/null || fail "missing tool jq"
[ -f .env ] || fail ".env missing (needs LND_BASE_URL, LND_MACAROON)"

# NAME=value, NAME = "value" or export NAME='value'; first match wins. Not sourced.
env_value() {
  sed -nE "s/^(export[[:space:]]+)?$1[[:space:]]*=[[:space:]]*(.*[^[:space:]])[[:space:]]*\$/\\2/p" .env \
    | head -1 | sed -E 's/^"(.*)"$/\1/; s/^'"'"'(.*)'"'"'$/\1/'
}
LND_BASE_URL=$(env_value LND_BASE_URL)
LND_MACAROON=$(env_value LND_MACAROON)
[ -n "$LND_BASE_URL" ] && [ -n "$LND_MACAROON" ] || fail "LND_BASE_URL / LND_MACAROON not found in .env"
export LND_BASE_URL LND_MACAROON
# bln-cli prefers CLN settings when both are present; this script means LND.
unset CLN_BASE_URL CLN_RUNE BLN_MOCK

if [ -n "${BLN_CLI:-}" ]; then
  bin=$BLN_CLI
elif command -v bln-cli >/dev/null; then
  bin=$(command -v bln-cli)
else
  cargo build -q -p bln-client --features cli >&2 || fail "building bln-cli"
  bin=${CARGO_TARGET_DIR:-$ROOT/target}/debug/bln-cli
fi
[ -x "$bin" ] || fail "no bln-cli at $bin"

# Run outside the repo so bln-cli's own dotenv does not pick up other .env settings.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
out=$(cd "$scratch" && "$bin" invoice --amount-msat "$MSAT" --description "$DESC") \
  || fail "bln-cli invoice failed"
bolt11=$(jq -er .bolt11 <<<"$out") || fail "no bolt11 in bln-cli output"
echo "invoice: $SATS sat ($MSAT msat), description: $DESC" >&2
printf '%s\n' "$bolt11"
