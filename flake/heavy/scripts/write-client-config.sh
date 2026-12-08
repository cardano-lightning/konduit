#!/usr/bin/env bash
# Writes a konduit-client-cli config for the demo consumer on the remote devnet, from the
# dev host's .env.consumer: <dir>/secrets/consumer.sk (0600) and <dir>/konduit-client.toml.
# .env.consumer stays as input only; the client reads the TOML. Run the client from <dir>
# (it reads konduit-client.toml from the working directory; state lands in <dir>/.konduit).
#
#   flake/heavy/scripts/write-client-config.sh [--force] [dir]
#
# dir defaults to .run/client (gitignored). Refuses to overwrite an existing TOML or key
# file unless --force. Never prints the key.
#
# Overrides: GATEWAY, MERCHANT, KUPO (urls), NODE_SOCKET, CONFIGS (dir holding
# .env.consumer from the dev host).
set -euo pipefail

usage() { echo "usage: $(basename "$0") [--force] [dir]" >&2; exit 2; }
fail() { echo "FAIL: $*" >&2; exit 1; }

FORCE=
DIR=
for a in "$@"; do
  case $a in
    --force) FORCE=1 ;;
    -*) usage ;;
    *) [ -z "$DIR" ] || usage; DIR=$a ;;
  esac
done

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
KUPO=${KUPO:-http://127.0.0.1:1443}
# Absolute: the client takes the socket path from its working directory, not the TOML's.
NODE_SOCKET=${NODE_SOCKET:-$ROOT/.run/testnet/state-cluster9/bft1.socket}
CONFIGS=${CONFIGS:-$ROOT/.run/configs}
DIR=${DIR:-$ROOT/.run/client}

ENV_FILE=$CONFIGS/.env.consumer
TOML=$DIR/konduit-client.toml
KEY=$DIR/secrets/consumer.sk

[ -f "$ENV_FILE" ] || fail "$ENV_FILE missing (copy it from the dev host)"
if [ -z "$FORCE" ]; then
  for f in "$TOML" "$KEY"; do [ ! -e "$f" ] || fail "$f exists (--force to overwrite)"; done
fi

# Same read as setup-remote-channels.sh: KONDUIT_WALLET=<hex>, unquoted. Not sourced.
key=$(sed -n 's/^KONDUIT_WALLET=//p' "$ENV_FILE" | head -1)
# The client wants a 32-byte ed25519 secret key, hex (konduit-config trims the file).
[[ $key =~ ^[0-9a-fA-F]{64}$ ]] || fail "no 64-hex-digit KONDUIT_WALLET in $ENV_FILE"

mkdir -p "$DIR/secrets"
chmod 700 "$DIR/secrets"
(
  umask 077
  rm -f "$KEY"
  printf '%s\n' "$key" >"$KEY"
)
chmod 600 "$KEY"
unset key

cat >"$TOML" <<EOF
# konduit-client-cli config for the demo consumer on the remote devnet, written by
# flake/heavy/scripts/write-client-config.sh from $ENV_FILE.
# \`<name>_file\` paths are relative to this file; state paths to the working directory.

# Pays for L1 txs. The consumer's own key, named explicitly.
wallet_key_file = "secrets/consumer.sk"

[keys]
consumer_file = "secrets/consumer.sk"

[adaptors.gateway]
url = "$GATEWAY"

[adaptors.merchant]
url = "$MERCHANT"

[cardano]
backend = "kupo-node"
kupo_uri = "$KUPO"
socket = "$NODE_SOCKET"
network_magic = 42

[state]
cheque_book = ".konduit/cheque-book.cbor" # unrecoverable: back it up
cache = ".konduit/cache.cbor"             # recoverable: delete any time
history = ".konduit/history.cbor"         # unrecoverable, not critical
EOF

echo "wrote $TOML and $KEY"
echo "next: cd $DIR && konduit-client-cli info"
