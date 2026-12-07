#!/usr/bin/env bash
# Opens the two demo channels (consumer -> gateway, gateway -> merchant) on the
# remote devnet from the client machine, over the ssh tunnels, and gives each a
# first null squash. After this, test-l2-remote.sh can run.
#
# Does what smoke-dual-rail.sh does on the dev host, minus funding: there is no
# faucet key or cardano-cli here, so the three demo wallets must already hold
# funds (the dev host funds them when it starts). Idempotent: an open channel is
# left alone. See docs/notes/test-against-remote-process-compose.md.
#
#   flake/heavy/scripts/setup-remote-channels.sh
#
# Overrides: GATEWAY, MERCHANT, KUPO (urls), NODE_SOCKET, CONFIGS (dir holding
# .env.{consumer,gateway} from the dev host), CHANNEL_LOVELACE (default 10000000).
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
KUPO=${KUPO:-http://127.0.0.1:1443}
NODE_SOCKET=${NODE_SOCKET:-$ROOT/.run/testnet/state-cluster9/bft1.socket}
CONFIGS=${CONFIGS:-$ROOT/.run/configs}
CHANNEL_LOVELACE=${CHANNEL_LOVELACE:-10000000}

fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }
for t in curl jq od cargo; do command -v "$t" >/dev/null || fail "missing tool $t"; done

step "preflight"
curl -sf -m 5 "$GATEWAY/info" >/dev/null || fail "gateway $GATEWAY unreachable (tunnel up? servers running?)"
curl -sf -m 5 "$MERCHANT/info" >/dev/null || fail "merchant $MERCHANT unreachable"
curl -sf -m 5 "$KUPO/health" >/dev/null || fail "kupo $KUPO unreachable"
[ -S "$NODE_SOCKET" ] || fail "no node socket at $NODE_SOCKET (forward it there: the session's /tmp is private)"
for r in consumer gateway; do [ -f "$CONFIGS/.env.$r" ] || fail "$CONFIGS/.env.$r missing"; done

cargo build -q -p konduit-client --features node,bln || fail "build"
B=$ROOT/target/debug/konduit-client-cli

# Run from a scratch dir (no konduit-client.toml there), the config all env. The
# host address comes from the adaptor's /info.
S=$(mktemp -d)
cd "$S"
unset KONDUIT_CLIENT_REF_SCRIPT_HOST KONDUIT_CLIENT_WALLET_KEY
export KONDUIT_CLIENT_CARDANO__BACKEND=kupo-node KONDUIT_CLIENT_CARDANO__KUPO_URI=$KUPO
export KONDUIT_CLIENT_CARDANO__SOCKET=$NODE_SOCKET KONDUIT_CLIENT_CARDANO__NETWORK_MAGIC=42
export KONDUIT_CLIENT_STORE__CONFIG=$S/config.cbor KONDUIT_CLIENT_STORE__CACHE=$S/cache.cbor
export KONDUIT_CLIENT_STORE__CHEQUE_BOOK=$S/book.cbor

key_of() { sed -n 's/^KONDUIT_WALLET=//p' "$CONFIGS/.env.$1"; }
hex() { printf %s "$1" | od -An -tx1 | tr -d ' \n'; }

# $1 = role, $2 = tag (ascii), $3 = adaptor url, rest = command
as() { KONDUIT_CLIENT_SIGNING_KEY=$(key_of "$1") KONDUIT_CLIENT_TAG=$(hex "$2") KONDUIT_CLIENT_SERVER_URL=$3 "${@:4}"; }
opened() { as "$1" "$2" "$3" "$B" -y l1 channels | jq -e 'any(.[]; .stage == "Opened")' >/dev/null; }

ensure() {
  local role=$1 tag=$2 url=$3
  step "$tag"
  # Known adaptor first, so `l1 channels` can match the channel to it.
  as "$role" "$tag" "$url" "$B" -y config add "$url" >/dev/null 2>&1 || true
  if opened "$role" "$tag" "$url"; then
    echo "already open"
  else
    as "$role" "$tag" "$url" "$B" -y l1 open "$CHANNEL_LOVELACE" || fail "$tag: open failed"
    for _ in $(seq 60); do opened "$role" "$tag" "$url" && break; sleep 2; done
    opened "$role" "$tag" "$url" || fail "$tag: open not on chain after 2 min"
    echo "opened; waiting 15s for the adaptor's indexer"
    sleep 15
  fi
  # Null squash: harmless if there is already a receipt.
  as "$role" "$tag" "$url" "$B" -y l2 squash >/dev/null || fail "$tag: squash failed"
  echo "squashed"
}

ensure consumer consumer-gateway "$GATEWAY"
ensure gateway gateway-merchant "$MERCHANT"
echo "OK: channels ready; run flake/heavy/scripts/test-l2-remote.sh"
