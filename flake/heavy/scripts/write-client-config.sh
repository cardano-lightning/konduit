#!/usr/bin/env bash
# Writes a konduit-client-cli config for one demo party on the remote devnet, from the dev
# host's .env.<role>: <dir>/secrets/<role>.sk (0600) and <dir>/konduit-client.toml.
# .env.<role> stays as input only; the client reads the TOML. Run the client from <dir>
# (it reads konduit-client.toml from the working directory; state lands in <dir>/.konduit).
#
#   flake/heavy/scripts/write-client-config.sh [--force] [role] [dir]
#
# role: consumer (default) or gateway.
#   consumer  .env.consumer, key `consumer`, adaptors gateway and merchant, dir .run/client
#   gateway   .env.gateway,  key `gateway`,  adaptor merchant only (the gateway pays the
#             merchant: it opens the gateway->merchant channel the cln rail routes over),
#             dir .run/client-gateway
# dir overrides the role's default. A lone argument that is not a role is taken as dir
# (the older `write-client-config.sh [dir]` form, for the consumer).
# Refuses to overwrite an existing TOML or key file unless --force. Never prints the key.
#
# Overrides: GATEWAY, MERCHANT, KUPO (urls), NODE_SOCKET, CONFIGS (dir holding
# .env.<role> from the dev host).
set -euo pipefail

usage() { echo "usage: $(basename "$0") [--force] [consumer|gateway] [dir]" >&2; exit 2; }
fail() { echo "FAIL: $*" >&2; exit 1; }

FORCE=
ROLE=
DIR=
for a in "$@"; do
  case $a in
    --force) FORCE=1 ;;
    -*) usage ;;
    consumer | gateway)
      [ -z "$ROLE" ] && [ -z "$DIR" ] || usage
      ROLE=$a
      ;;
    *)
      [ -z "$DIR" ] || usage
      DIR=$a
      ;;
  esac
done
ROLE=${ROLE:-consumer}

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
KUPO=${KUPO:-http://127.0.0.1:1443}
# Absolute: the client takes the socket path from its working directory, not the TOML's.
NODE_SOCKET=${NODE_SOCKET:-$ROOT/.run/testnet/state-cluster9/bft1.socket}
CONFIGS=${CONFIGS:-$ROOT/.run/configs}
case $ROLE in
  consumer) DIR=${DIR:-$ROOT/.run/client} ;;
  gateway) DIR=${DIR:-$ROOT/.run/client-gateway} ;;
esac

ENV_FILE=$CONFIGS/.env.$ROLE
TOML=$DIR/konduit-client.toml
KEY=$DIR/secrets/$ROLE.sk

[ -f "$ENV_FILE" ] || fail "$ENV_FILE missing (copy it from the dev host)"
if [ -z "$FORCE" ]; then
  for f in "$TOML" "$KEY"; do [ ! -e "$f" ] || fail "$f exists (--force to overwrite)"; done
fi

# KONDUIT_WALLET=<hex>, unquoted, as the dev host writes it (cln-rail example
# consumer_gateway_merchant; its KONDUIT_SIGNING_KEY line holds the same key). Not sourced.
# One key per party: its channel key and its wallet.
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

case $ROLE in
  consumer)
    ADAPTORS="[adaptors.gateway]
url = \"$GATEWAY\"

[adaptors.merchant]
url = \"$MERCHANT\""
    ;;
  gateway)
    ADAPTORS="[adaptors.merchant]
url = \"$MERCHANT\""
    ;;
esac

cat >"$TOML" <<EOF
# konduit-client-cli config for the demo $ROLE on the remote devnet, written by
# flake/heavy/scripts/write-client-config.sh from $ENV_FILE.
# \`<name>_file\` paths are relative to this file; state paths to the working directory.

# Pays for L1 txs. The $ROLE's own key, named explicitly.
wallet_key_file = "secrets/$ROLE.sk"

[keys]
${ROLE}_file = "secrets/$ROLE.sk"

$ADAPTORS

[cardano]
backend = "kupo-node"
kupo_uri = "$KUPO"
socket = "$NODE_SOCKET"
network_magic = 42

[state]
cheque_book = ".konduit/cheque-book.cbor" # unrecoverable: back it up
cache = ".konduit/cache.cbor"             # recoverable: delete any time
history = ".konduit/history.cbor"         # unrecoverable, not critical
queue = ".konduit/queue.cbor"             # what `l1 submit` sends: your intent
EOF

echo "wrote $TOML and $KEY"
echo "next: cd $DIR && konduit-client-cli info"
