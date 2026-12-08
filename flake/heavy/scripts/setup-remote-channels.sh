#!/usr/bin/env bash
# Opens the demo channels on the remote devnet from the client machine, over the ssh
# tunnels, with konduit-client-cli and configs from write-client-config.sh:
#
#   gateway -> merchant   from .run/client-gateway, tag from the gateway's server config
#                         (gateway.toml, [[outbound.channels]] tag; `@gateway-merchant` today).
#                         The cln rail routes over it: `l2 cln` fails without it.
#   consumer -> gateway   from .run/client, tag $CONSUMER_TAG (default @consumer-gateway),
#                         what test-l2-remote.sh pays from. Skipped with --gateway-only (the
#                         demo walkthrough opens its own consumer channel).
#
# Each gets a first null squash once its adaptor sees it (the server wants a receipt before
# it claims). After this, test-l2-remote.sh can run.
#
# Does what smoke-dual-rail.sh does on the dev host, minus funding: there is no faucet key
# or cardano-cli here, so the demo wallets must already hold funds (the dev host funds them
# when it starts). Idempotent-ish: a channel that `status` shows Opened, for the same key
# and tag, is left alone. See docs/notes/test-against-remote-process-compose.md.
#
#   flake/heavy/scripts/setup-remote-channels.sh [--gateway-only]
#
# Overrides: GATEWAY, MERCHANT, KUPO (urls), NODE_SOCKET, CONFIGS (dir holding
# .env.{consumer,gateway} and gateway.toml from the dev host), GATEWAY_TOML,
# CONSUMER_DIR, GATEWAY_DIR (client dirs), CONSUMER_TAG, GATEWAY_TAG (hex or @text; default
# read from gateway.toml), CHANNEL_LOVELACE (default 10000000).
set -euo pipefail

GATEWAY_ONLY=
for a in "$@"; do
  case $a in
    --gateway-only) GATEWAY_ONLY=1 ;;
    *) echo "usage: $(basename "$0") [--gateway-only]" >&2; exit 2 ;;
  esac
done

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
KUPO=${KUPO:-http://127.0.0.1:1443}
NODE_SOCKET=${NODE_SOCKET:-$ROOT/.run/testnet/state-cluster9/bft1.socket}
CONFIGS=${CONFIGS:-$ROOT/.run/configs}
GATEWAY_TOML=${GATEWAY_TOML:-$CONFIGS/gateway.toml}
CONSUMER_DIR=${CONSUMER_DIR:-$ROOT/.run/client}
GATEWAY_DIR=${GATEWAY_DIR:-$ROOT/.run/client-gateway}
CONSUMER_TAG=${CONSUMER_TAG:-@consumer-gateway}
CHANNEL_LOVELACE=${CHANNEL_LOVELACE:-10000000}
export GATEWAY MERCHANT KUPO NODE_SOCKET CONFIGS

fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }
for t in curl jq xxd cargo; do command -v "$t" >/dev/null || fail "missing tool $t"; done

step "preflight"
curl -sf -m 5 "$GATEWAY/info" >/dev/null || fail "gateway $GATEWAY unreachable (tunnel up? servers running?)"
curl -sf -m 5 "$MERCHANT/info" >/dev/null || fail "merchant $MERCHANT unreachable"
curl -sf -m 5 "$KUPO/health" >/dev/null || fail "kupo $KUPO unreachable"
[ -S "$NODE_SOCKET" ] || fail "no node socket at $NODE_SOCKET (forward it there: the session's /tmp is private)"

# The gateway's outbound cln channel: the first `tag = "<hex>"` under
# [[cln.outbound.channels]] (the current dev host's layer) or [[outbound.channels]] (older
# copies). The server only routes over a channel with exactly this tag: read it, don't guess.
if [ -z "${GATEWAY_TAG:-}" ]; then
  [ -f "$GATEWAY_TOML" ] || fail "$GATEWAY_TOML missing (copy it from the dev host, or set GATEWAY_TAG)"
  GATEWAY_TAG=$(awk '
    /^[[:space:]]*\[/ { in_ch = ($0 ~ /^[[:space:]]*\[\[(cln\.)?outbound\.channels\]\]/) }
    in_ch && /^[[:space:]]*tag[[:space:]]*=/ {
      sub(/^[^=]*=[[:space:]]*"/, ""); sub(/".*/, ""); print; exit
    }' "$GATEWAY_TOML")
  [[ $GATEWAY_TAG =~ ^([0-9a-fA-F]{2})+$ ]] || fail "no hex tag under [[outbound.channels]] in $GATEWAY_TOML"
fi

cargo build -q -p konduit-client --features bln || fail "build"
B=$ROOT/target/debug/konduit-client-cli

# $1 = dir, rest = command; run from the client dir (it reads konduit-client.toml there).
cli() { (cd "$1" && "$B" -y "${@:2}"); }
# Tag as the hex `status` shows: @text is the text's bytes, hex is lowercased.
tag_hex() {
  case $1 in
    @*) printf %s "${1#@}" | xxd -p | tr -d '\n' ;;
    *) printf %s "$1" | tr 'A-F' 'a-f' ;;
  esac
}
# $1 = dir, $2 = key name, $3 = tag hex: the Opened channel's status entry, or nothing.
channel() {
  cli "$1" status | jq -c --arg k "$2" --arg t "$3" \
    'first(.channels[] | select(.key == $k and .tag == $t and .l1.stage == "Opened")) // empty'
}

ensure() { # role, client dir, tag, adaptor name
  local role=$1 dir=$2 tag=$3 adaptor=$4 hex ch st
  hex=$(tag_hex "$tag")
  step "$role -> $adaptor, tag $tag"
  [ -f "$dir/konduit-client.toml" ] || flake/heavy/scripts/write-client-config.sh "$role" "$dir"
  ch=$(channel "$dir" "$role" "$hex")
  if [ -n "$ch" ]; then
    echo "already open"
  else
    cli "$dir" l1 open --key "$role" --tag "$tag" --adaptor "$adaptor" "$CHANNEL_LOVELACE" \
      || fail "$tag: queueing the open failed"
    cli "$dir" l1 submit || fail "$tag: open failed"
    for _ in $(seq 60); do
      ch=$(channel "$dir" "$role" "$hex")
      [ -n "$ch" ] && break
      sleep 2
    done
    [ -n "$ch" ] || fail "$tag: open not on chain after 2 min"
    echo "opened"
  fi
  # Wait for the adaptor's indexer to see it.
  for _ in $(seq 30); do
    st=$(jq -r .l2_status <<<"$ch")
    [ "$st" != not_seen ] && break
    sleep 2
    ch=$(channel "$dir" "$role" "$hex")
  done
  case $st in
    no_squash)
      # By keytag: `tag:` would also match a closed channel with the same tag.
      cli "$dir" l2 squash --channel "$(jq -r .keytag <<<"$ch")" >/dev/null \
        || fail "$tag: null squash failed"
      echo "null squash sent"
      ;;
    fetched) echo "adaptor has a squash already" ;;
    not_seen) fail "$tag: $adaptor still doesn't see the channel after 1 min" ;;
    *) fail "$tag: l2_status $st ($(jq -r '.l2_error // empty' <<<"$ch"))" ;;
  esac
}

ensure gateway "$GATEWAY_DIR" "$GATEWAY_TAG" merchant
[ -n "$GATEWAY_ONLY" ] || ensure consumer "$CONSUMER_DIR" "$CONSUMER_TAG" gateway
echo "OK: channels ready; run flake/heavy/scripts/test-l2-remote.sh"
