#!/usr/bin/env bash
# Smoke test of konduit-client-cli against the remote devnet's servers, over the ssh tunnels
# (docs/notes/test-against-remote-process-compose.md). Needs the channels open
# (setup-remote-channels.sh). Pays from the consumer's client dir (.run/client), on its
# Opened channel tagged $CONSUMER_TAG; its state (stubs, cache, history) is the client dir's.
#
#   flake/heavy/scripts/test-l2-remote.sh [--no-cln] [--no-bln] [--refusals] [--recovery]
#                                         [--volume N] [--lifecycle] [--all]
#
# Baseline (always, unless --no-*): one cln payment (consumer -> gateway -> merchant) and one
# bln payment. Every payment is checked exactly: Success, sha256(secret) is a squashed lock, the
# squash moved by the quoted amount to the quoted index, nothing left held.
# Groups (opt in; --all = all of them, volume 5):
#   --refusals   payments the client or a server must refuse: state (squash, stubs) unchanged
#   --recovery   a client killed at the prompt or right after commit, the link cut at commit,
#                the cache deleted: the next command recovers, nobody is out of pocket
#   --volume N   N cln payments in a row, each checked, with timings
#   --lifecycle  a throwaway channel: open, over-capacity refusal, add, the add's capacity
#                used, close, refusal while closed, then end (or elapse) once it can. Slow (L1).
# One line per case (PASS / FAIL / NOTE) and a summary; exits 1 if any case FAILs. NOTE is
# an outcome recorded, not judged (behaviour not yet decided).
#
# Overrides: GATEWAY=http://127.0.0.1:5663 MERCHANT=http://127.0.0.1:5664, CONSUMER_DIR,
# GATEWAY_DIR (the gateway's client dir, read only: the gateway->merchant channel's squash),
# CONSUMER_TAG (default @consumer-gateway), CLN_AMOUNT (1000), BLN_SATS (300),
# BLN_AMOUNT (lovelace for the bln invoice, 1000000), PROXY_PORT (5673, for --recovery),
# LIFE_OPEN (2000000), LIFE_ADD (1000000), LIFE_PAY (2500000: over LIFE_OPEN, under the sum).
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT=$PWD
GATEWAY=${GATEWAY:-http://127.0.0.1:5663}
MERCHANT=${MERCHANT:-http://127.0.0.1:5664}
CONSUMER_DIR=${CONSUMER_DIR:-$ROOT/.run/client}
GATEWAY_DIR=${GATEWAY_DIR:-$ROOT/.run/client-gateway}
CONSUMER_TAG=${CONSUMER_TAG:-@consumer-gateway}
CLN_AMOUNT=${CLN_AMOUNT:-1000}
BLN_SATS=${BLN_SATS:-300}
BLN_AMOUNT=${BLN_AMOUNT:-1000000}
PROXY_PORT=${PROXY_PORT:-5673}
LIFE_OPEN=${LIFE_OPEN:-2000000}
LIFE_ADD=${LIFE_ADD:-1000000}
LIFE_PAY=${LIFE_PAY:-2500000}
DO_CLN=1 DO_BLN=1 DO_REFUSALS=0 DO_RECOVERY=0 VOLUME=0 DO_LIFECYCLE=0
while [ $# -gt 0 ]; do
  case $1 in
    --no-bln) DO_BLN=0 ;;
    --no-cln) DO_CLN=0 ;;
    --refusals) DO_REFUSALS=1 ;;
    --recovery) DO_RECOVERY=1 ;;
    --volume) VOLUME=${2:?--volume N}; shift ;;
    --lifecycle) DO_LIFECYCLE=1 ;;
    --all) DO_REFUSALS=1 DO_RECOVERY=1 VOLUME=5 DO_LIFECYCLE=1 ;;
    *) echo "unknown arg $1" >&2; exit 2 ;;
  esac
  shift
done

die() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*" >&2; }
for t in curl jq xxd sha256sum cargo socat setsid; do command -v "$t" >/dev/null || die "missing tool $t"; done

S=$(mktemp -d)
RESULTS=$S/results
: >"$RESULTS"
T0=$(date +%s)
# record STATUS case detail
record() {
  printf '%-4s %-28s %s\n' "$1" "$2" "$3" | tee -a "$RESULTS" >&2
}
summary() {
  echo >&2
  echo "== summary ($(($(date +%s) - T0)) s; logs in $S, client state in $CONSUMER_DIR/.konduit)" >&2
  cat "$RESULTS"
  if grep -q '^FAIL' "$RESULTS"; then echo "FAIL ($(grep -c '^FAIL' "$RESULTS") cases)"; exit 1; fi
  echo PASS
}
trap 'echo "FAIL: unexpected error at line $LINENO" >&2; summary' ERR

step "preflight: tunnels"
curl -sf -m 5 "$GATEWAY/info" >/dev/null || die "gateway $GATEWAY unreachable (ssh tunnel up?)"
curl -sf -m 5 "$MERCHANT/info" >/dev/null || die "merchant $MERCHANT unreachable"
[ -f "$CONSUMER_DIR/konduit-client.toml" ] \
  || flake/heavy/scripts/write-client-config.sh consumer "$CONSUMER_DIR"
GFEE=$(curl -sf -m 5 "$GATEWAY/info" | jq -r .tos.flat_fee)
MFEE=$(curl -sf -m 5 "$MERCHANT/info" | jq -r .tos.flat_fee)

# Make the BLN invoices BEFORE the client build: building bln-client rebuilds konduit-client
# without the bln feature and clobbers the binary (as seen in 2026-11; not rechecked).
INV= INV_REFUSE=
if [ $DO_BLN = 1 ]; then
  step "bln invoice ($BLN_SATS sat, LND node from .env)"
  INV=$(flake/heavy/scripts/demo-invoice.sh "$BLN_SATS" demo) || die "invoice creation"
  [ -n "$INV" ] || die "empty invoice"
  if [ $DO_REFUSALS = 1 ]; then
    INV_REFUSE=$(flake/heavy/scripts/demo-invoice.sh 1 smoke-refuse) || die "invoice creation"
  fi
fi

step "build client with bln"
cargo build -q -p konduit-client --features bln || die "build"
B=$ROOT/target/debug/konduit-client-cli
client() { (cd "$CONSUMER_DIR" && exec "$B" "$@"); }
client l2 --help | grep -q bln || die "built binary has no bln subcommand"

# ---- views ------------------------------------------------------------------

# $1 = tag: the consumer's channel with it, any stage (`@text`, or hex, as `status` shows it).
channel_by_tag() {
  client status | jq -c --arg t "$1" \
    'first(.channels[] | select(.key == "consumer" and .tag == $t and .l1.stage != null)) // empty'
}
# $1 = keytag: the channel's status entry, or nothing (gone).
channel_of() {
  client status | jq -c --arg k "$1" 'first(.channels[] | select(.keytag == $k)) // empty'
}
# $1 = keytag: what a refusal must leave alone, and a payment must move by its quote.
snap() {
  channel_of "$1" | jq -c '{idx: .l2.squash_index, amt: .l2.squash_amount, held: .l2.held,
    spendable: .l2.spendable, l1: .l1.amount, stage: .l1.stage}'
}
l2view() { snap "$1" | jq -c '{idx, amt, held}'; }
stub_locks() { client state dump stubs --to json | jq -r '.stubs | keys[]' | sort; }
# The gateway->merchant channel's squash amount, as the gateway's own dir sees it (read only).
merchant_sq() {
  [ -f "$GATEWAY_DIR/konduit-client.toml" ] || return 0
  (cd "$GATEWAY_DIR" && "$B" status) \
    | jq -r '[.channels[] | select(.adaptor == "merchant" and .l1.stage == "Opened")]
             | max_by(.l1.amount) | .l2.squash_amount // empty'
}
can_names() { jq -r '[.can[]? | if type == "string" then . else keys[0] end] | join(",")' <<<"$1"; }

# ---- running cases ----------------------------------------------------------

# try LABEL ARGS...: runs the client; sets RC, OUT (stdout file), ERR (stderr file), SECS.
try() {
  local label=$1; shift
  OUT=$S/$label.out ERR=$S/$label.err RC=0
  local t=$(date +%s%N)
  client "$@" >"$OUT" 2>"$ERR" || RC=$?
  SECS=$(( ($(date +%s%N) - t) / 1000000 ))ms
}
errline() { grep -v '^{' "$ERR" | tail -1 | cut -c1-160; }

# expect_refused LABEL KEYTAG PATTERN ARGS...: exits non-zero, says PATTERN (ERE, any case), and
# leaves the channel's squash and the stubs as they were.
expect_refused() {
  local label=$1 kt=$2 pat=$3; shift 3
  local before locks0 after new
  before=$(l2view "$kt") locks0=$(stub_locks)
  try "$label" "$@"
  after=$(l2view "$kt") new=$(comm -13 <(echo "$locks0") <(stub_locks))
  if [ $RC = 0 ]; then
    record FAIL "$label" "accepted, expected a refusal ($(jq -c '.outcome // .' "$OUT" | cut -c1-80))"
  elif ! grep -qiE "$pat" "$ERR"; then
    record FAIL "$label" "refused, but not with /$pat/: $(errline)"
  elif [ "$before" != "$after" ]; then
    record FAIL "$label" "refused, but the channel moved: $before -> $after"
  elif [ -n "$new" ]; then
    record FAIL "$label" "refused, but a new stub: lock ${new:0:16}… taken for nothing"
  else
    record PASS "$label" "exit $RC in $SECS: $(errline)"
  fi
}

# pay_ok LABEL KEYTAG ARGS...: pays (-y), checked exactly against its own quote.
pay_ok() {
  local label=$1 kt=$2; shift 2
  local before after sec h q_amt q_idx s_amt s_idx b_amt why=
  before=$(snap "$kt")
  try "$label" -y l2 "$@" --channel "$kt"
  after=$(snap "$kt")
  if [ $RC != 0 ]; then record FAIL "$label" "exit $RC: $(errline)"; return; fi
  sec=$(jq -r '.outcome.Success // empty' "$OUT")
  q_amt=$(jq -r .quote.amount "$OUT") q_idx=$(jq -r .quote.index "$OUT")
  s_amt=$(jq -r '.squash.amount // empty' "$OUT") s_idx=$(jq -r '.squash.index // empty' "$OUT")
  b_amt=$(jq -r '.amt // 0' <<<"$before")
  local pend=
  if [ "$(jq -r .outcome "$OUT")" = Pending ]; then
    # The commit had no answer (e.g. a slow bln payment): squash until nothing is held, then
    # the books must show the payment all the same.
    local t0=$(date +%s)
    settled() { client -y l2 squash --channel "$kt" >>"$S/$label.settle" 2>&1 || true
      [ "$(snap "$kt" | jq -r .held)" = 0 ]; }
    if wait_for 120 settled; then
      after=$(snap "$kt") s_amt=$(jq -r .amt <<<"$after") s_idx=$(jq -r .idx <<<"$after")
      pend=" (Pending, settled by squash after $(($(date +%s) - t0)) s)"
    else
      why="Pending, still held after 2 min: $(snap "$kt")"
    fi
  elif [ -z "$sec" ]; then
    why="no Success: $(jq -c .outcome "$OUT")"
  else
    h=$(printf %s "$sec" | xxd -r -p | sha256sum | cut -c1-64)
    jq -e --arg h "$h" '.squash.locks // [] | index($h) != null' "$OUT" >/dev/null \
      || why="sha256(secret) $h is not among the squashed locks"
  fi
  [ -n "$why" ] || [ "$s_idx" = "$q_idx" ] || why="squash index $s_idx, quote index $q_idx"
  [ -n "$why" ] || [ "$s_amt" = $((b_amt + q_amt)) ] \
    || why="squash $b_amt -> $s_amt, expected +$q_amt (the quote)"
  [ -n "$why" ] || [ "$(jq -r .held <<<"$after")" = 0 ] || why="held after: $after"
  [ -n "$why" ] || [ "$(jq -r .idx <<<"$after")" = "$s_idx" ] || why="status idx after: $after"
  if [ -n "$why" ]; then record FAIL "$label" "$why"; else
    record PASS "$label" "in $SECS: index $q_idx, quote $q_amt, squash $b_amt -> $s_amt$pend"
  fi
}

# Waits for `cond` (a shell function) up to $1 seconds, every 3 s; returns its last status.
wait_for() {
  local secs=$1 cond=$2 i
  for ((i = 0; i < secs; i += 3)); do "$cond" && return 0; sleep 3; done
  "$cond"
}

# ---- the consumer channel ---------------------------------------------------

step "channel $CONSUMER_TAG present?"
CH=$(channel_by_tag "$CONSUMER_TAG")
[ "$(jq -r '.l1.stage // empty' <<<"$CH")" = Opened ] \
  || die "no Opened consumer channel tagged $CONSUMER_TAG: run flake/heavy/scripts/setup-remote-channels.sh"
KEYTAG=$(jq -r .keytag <<<"$CH")
case $(jq -r .l2_status <<<"$CH") in
  fetched) ;;
  no_squash) client -y l2 squash --channel "$KEYTAG" >/dev/null || die "null squash" ;;
  not_seen) die "the gateway doesn't see channel $CONSUMER_TAG yet: wait, or run setup-remote-channels.sh" ;;
  *) die "channel $CONSUMER_TAG: $(jq -c '{l2_status, l2_error}' <<<"$CH")" ;;
esac
echo "$CONSUMER_TAG: $(snap "$KEYTAG")" >&2

# ---- baseline ---------------------------------------------------------------

if [ $DO_REFUSALS = 1 ] && [ -n "$INV_REFUSE" ]; then
  step "refusals: bln before the baseline"
  expect_refused bln-underfunded "$KEYTAG" '.' -y l2 bln --invoice "$INV_REFUSE" --amount 1 --channel "$KEYTAG"
fi

step "baseline"
[ $DO_CLN = 1 ] && pay_ok cln "$KEYTAG" cln --payee "$MERCHANT" --amount "$CLN_AMOUNT"
[ $DO_BLN = 1 ] && pay_ok bln "$KEYTAG" bln --invoice "$INV" --amount "$BLN_AMOUNT"

# ---- refusals ---------------------------------------------------------------

if [ $DO_REFUSALS = 1 ]; then
  step "refusals"
  spendable=$(snap "$KEYTAG" | jq -r '.spendable // 0')
  expect_refused cln-over-capacity "$KEYTAG" 'insufficient funds' \
    -y l2 cln --channel "$KEYTAG" --payee "$MERCHANT" --amount $((spendable + 1000000))
  expect_refused cln-payee-is-adaptor "$KEYTAG" 'no route' \
    -y l2 cln --channel "$KEYTAG" --payee "$GATEWAY" --amount "$CLN_AMOUNT"
  expect_refused cln-payee-dead "$KEYTAG" 'payee' \
    -y l2 cln --channel "$KEYTAG" --payee http://127.0.0.1:1 --amount "$CLN_AMOUNT"
  expect_refused unknown-channel "$KEYTAG" 'no channel' \
    -y l2 cln --channel @no-such-tag --payee "$MERCHANT" --amount "$CLN_AMOUNT"
  expect_refused bln-malformed "$KEYTAG" 'bolt11' \
    -y l2 bln --invoice lnbcrt1notaninvoice --amount 1000 --channel "$KEYTAG"
  [ -n "$INV" ] && expect_refused bln-paid-twice "$KEYTAG" 'already (paid|committed)' \
    -y l2 bln --invoice "$INV" --amount "$BLN_AMOUNT" --channel "$KEYTAG"
  # Not judged: whether a 0 payment (fees only) should go through is undecided.
  try cln-zero -y l2 cln --channel "$KEYTAG" --payee "$MERCHANT" --amount 0
  if [ $RC = 0 ]; then
    record NOTE cln-zero "accepted: paid $(jq -r .quote.amount "$OUT") lovelace of fees for nothing"
  else
    record NOTE cln-zero "refused: $(errline)"
  fi
fi

# ---- recovery ---------------------------------------------------------------

PROXY_PID=
proxy_up() { # logs every byte both ways to $1
  setsid socat -v TCP-LISTEN:"$PROXY_PORT",bind=127.0.0.1,reuseaddr,fork \
    TCP:"${GATEWAY#http://}" 2>"$1" &
  PROXY_PID=$!
  local i
  for i in $(seq 20); do curl -sf -m 1 "http://127.0.0.1:$PROXY_PORT/health" >/dev/null && return; sleep 0.2; done
  die "proxy on :$PROXY_PORT did not come up"
}
proxy_down() { [ -n "$PROXY_PID" ] && kill -- -"$PROXY_PID" 2>/dev/null; PROXY_PID=; true; }
trap 'proxy_down' EXIT

# cut_at_commit LABEL HOW: a cln payment through the proxy; when the commit request has gone
# through it, HOW=link kills the proxy (the client sees the link drop), HOW=client kills the
# client (-9). Then recovers with `l2 squash` and judges where the money went.
cut_at_commit() {
  local label=$1 how=$2 log=$S/$1.proxy before ms0 locks0 pid rc=0 after ms1 d dm exp
  before=$(snap "$KEYTAG") ms0=$(merchant_sq) locks0=$(stub_locks)
  proxy_up "$log"
  (cd "$CONSUMER_DIR" && KONDUIT_CLIENT_ADAPTORS__GATEWAY__URL=http://127.0.0.1:$PROXY_PORT \
    exec "$B" -y l2 cln --channel "$KEYTAG" --payee "$MERCHANT" --amount "$CLN_AMOUNT") \
    >"$S/$label.out" 2>"$S/$label.err" &
  pid=$!
  local i
  for i in $(seq 300); do grep -q 'POST /pay/cln/commit' "$log" && break; sleep 0.05; done
  if ! grep -q 'POST /pay/cln/commit' "$log"; then
    proxy_down; wait "$pid" || true
    record FAIL "$label" "no commit went through the proxy: $(tail -1 "$S/$label.err")"; return
  fi
  if [ "$how" = link ]; then proxy_down; else kill -9 "$pid" 2>/dev/null || true; fi
  wait "$pid" || rc=$?
  proxy_down
  # A cut link is the client's to report as Pending (exit 0); a killed client exits 137.
  if [ "$how" = link ]; then
    [ $rc = 0 ] && [ "$(jq -r .outcome "$S/$label.out" 2>/dev/null)" = Pending ] \
      || { record FAIL "$label" "link cut: expected exit 0, outcome Pending; got exit $rc: $(tail -1 "$S/$label.err")"; return; }
  else
    [ $rc != 0 ] || { record FAIL "$label" "the client exited 0 although it was killed"; return; }
  fi
  # The stub must be on disk before the cheque left: a lock the stubs did not hold before.
  if [ -z "$(comm -13 <(echo "$locks0") <(stub_locks))" ]; then
    record FAIL "$label" "no new stub on disk for the cheque that went out"; return
  fi
  # Recover: squash until the adaptor holds nothing (the cheque times out within ~90 s).
  after_held() { client -y l2 squash --channel "$KEYTAG" >>"$S/$label.recover" 2>&1 || true
    [ "$(snap "$KEYTAG" | jq -r .held)" = 0 ]; }
  if ! wait_for 120 after_held; then
    record FAIL "$label" "still held after 2 min: $(snap "$KEYTAG")"; return
  fi
  after=$(snap "$KEYTAG") ms1=$(merchant_sq)
  d=$(( $(jq -r .amt <<<"$after") - $(jq -r .amt <<<"$before") ))
  dm=$(( ${ms1:-0} - ${ms0:-0} ))
  exp=$((CLN_AMOUNT + GFEE + MFEE))
  if [ "$d" = "$exp" ]; then
    record PASS "$label" "client exit $rc; recovered: paid ($d), gateway->merchant +$dm"
  elif [ "$d" = 0 ] && [ "$dm" = 0 ]; then
    record PASS "$label" "client exit $rc; recovered: dropped, nobody paid"
  elif [ "$d" = 0 ]; then
    record FAIL "$label" "consumer paid nothing but gateway->merchant moved +$dm: the gateway is out of pocket"
  else
    record FAIL "$label" "consumer squash moved $d, expected $exp or 0 (gateway->merchant +$dm)"
  fi
}

if [ $DO_RECOVERY = 1 ]; then
  step "recovery"
  # Killed at the prompt (no -y; stdin held open, never written): nothing signed, lock freed.
  fifo=$S/prompt.fifo; mkfifo "$fifo"
  exec 7<>"$fifo"
  locks0=$(stub_locks) before=$(l2view "$KEYTAG")
  (cd "$CONSUMER_DIR" && exec "$B" l2 cln --channel "$KEYTAG" --payee "$MERCHANT" --amount "$CLN_AMOUNT") \
    <"$fifo" >"$S/kill-at-prompt.out" 2>"$S/kill-at-prompt.err" &
  pid=$!
  for _ in $(seq 100); do grep -q 'Pay ' "$S/kill-at-prompt.out" "$S/kill-at-prompt.err" 2>/dev/null && break; sleep 0.1; done
  if grep -q 'Pay ' "$S/kill-at-prompt.out" "$S/kill-at-prompt.err"; then
    kill -9 $pid 2>/dev/null || true; wait $pid 2>/dev/null || true; exec 7>&-
    try after-kill-lock -y l2 squash --channel "$KEYTAG"
    if grep -q 'another command is using the state' "$ERR"; then
      record FAIL kill-at-prompt "the state lock outlived the killed client"
    elif [ "$(stub_locks)" != "$locks0" ] || [ "$(l2view "$KEYTAG")" != "$before" ]; then
      record FAIL kill-at-prompt "state moved: $before -> $(l2view "$KEYTAG"), or the stubs did"
    else
      record PASS kill-at-prompt "lock freed, nothing signed (next squash exit $RC)"
    fi
  else
    kill -9 $pid 2>/dev/null || true; exec 7>&-
    record FAIL kill-at-prompt "no prompt seen: $(tail -1 "$S/kill-at-prompt.err")"
  fi

  cut_at_commit cut-link-at-commit link
  cut_at_commit kill-client-at-commit client

  # Cache deleted: rebuilt from the chain and the adaptor, the same view.
  before=$(l2view "$KEYTAG")
  mv "$CONSUMER_DIR/.konduit/cache.cbor" "$S/cache.cbor.bak"
  after=$(l2view "$KEYTAG")
  if [ "$before" = "$after" ] && [ -f "$CONSUMER_DIR/.konduit/cache.cbor" ]; then
    record PASS cache-rebuild "same view: $after"
  else
    record FAIL cache-rebuild "$before -> $after (old cache in $S/cache.cbor.bak)"
  fi
fi

# ---- volume -----------------------------------------------------------------

if [ "$VOLUME" -gt 0 ]; then
  step "volume: $VOLUME cln payments"
  t=$(date +%s%N)
  for i in $(seq "$VOLUME"); do
    pay_ok "volume-$i" "$KEYTAG" cln --payee "$MERCHANT" --amount $((CLN_AMOUNT + i))
  done
  record NOTE volume "$VOLUME payments in $(( ($(date +%s%N) - t) / 1000000 / VOLUME )) ms each, status included"
fi

# ---- lifecycle --------------------------------------------------------------

if [ $DO_LIFECYCLE = 1 ]; then
  LT=@smoke-$(date +%s)
  step "lifecycle on a throwaway channel $LT"
  # LABEL ARGS...: an L1 step, queued, then submitted until it goes. Retried: a lower time
  # bound a little ahead (backlog F3), and the node refusing an input the adaptor has just
  # spent (it subs right after a squash; our L1 view lags it). A retry is a NOTE.
  life() {
    local label=$1 tries=0; shift
    try "$label" -y l1 "$@"
    [ $RC = 0 ] || { record FAIL "$label" "queue: $(errline)"; return 1; }
    submitted() { tries=$((tries + 1)); try "$label-submit" -y l1 submit
      [ $RC = 0 ] && ! grep -q 'nothing queued can go' "$ERR" "$OUT" && return; cp "$ERR" "$S/$label-submit.refused"; false; }
    wait_for 180 submitted || { record FAIL "$label" "submit for 3 min: $(errline)"; return 1; }
    [ $tries = 1 ] || record NOTE "$label" "submitted on try $tries (last refusal in $S/$label-submit.refused)"
  }
  t=$(date +%s)
  if life life-open open --key consumer --tag "$LT" --adaptor gateway "$LIFE_OPEN"; then
    opened() { LCH=$(channel_by_tag "$LT"); [ "$(jq -r '.l1.stage // empty' <<<"$LCH")" = Opened ]; }
    seen() { LCH=$(channel_by_tag "$LT"); [ "$(jq -r .l2_status <<<"$LCH")" != not_seen ]; }
    if wait_for 120 opened && wait_for 90 seen; then
      LKT=$(jq -r .keytag <<<"$LCH")
      record PASS life-open "opened and seen by the gateway in $(($(date +%s) - t)) s"
      try life-null-squash -y l2 squash --channel "$LKT"
      [ $RC = 0 ] || record FAIL life-null-squash "$(errline)"
      expect_refused life-over-capacity "$LKT" 'insufficient funds' \
        -y l2 cln --channel "$LKT" --payee "$MERCHANT" --amount "$LIFE_PAY"
      t=$(date +%s)
      if life life-add add --channel "$LKT" "$LIFE_ADD"; then
        added() { [ "$(snap "$LKT" | jq -r '.spendable // 0')" -gt "$LIFE_PAY" ]; }
        if wait_for 180 added; then
          record PASS life-add "landed in $(($(date +%s) - t)) s: $(snap "$LKT")"
          pay_ok life-pay-added "$LKT" cln --payee "$MERCHANT" --amount "$LIFE_PAY"
        else
          record FAIL life-add "spendable still <= $LIFE_PAY after 3 min: $(snap "$LKT")"
        fi
      fi
      t=$(date +%s)
      if life life-close close --channel "$LKT"; then
        closed() { [ "$(snap "$LKT" | jq -r .stage)" != Opened ]; }
        if wait_for 120 closed; then
          record PASS life-close "$(snap "$LKT" | jq -r .stage) in $(($(date +%s) - t)) s"
          expect_refused life-pay-closed "$LKT" '.' \
            -y l2 cln --channel "$LKT" --payee "$MERCHANT" --amount "$CLN_AMOUNT"
          # The gateway responds (End), or we take it back after the close period (Elapse).
          t=$(date +%s)
          ready() { LCH=$(channel_of "$LKT"); [[ ",$(can_names "$LCH")," =~ ,(End|Elapse), ]]; }
          if wait_for 240 ready; then
            cans=$(can_names "$LCH") stage=$(jq -r .l1.stage <<<"$LCH")
            record NOTE life-after-close "$stage after $(($(date +%s) - t)) s, can: $cans"
            how=elapse; [[ ",$cans," =~ ,End, ]] && how=end
            t=$(date +%s)
            if life "life-$how" "$how" --channel "$LKT"; then
              gone() { [ -z "$(channel_of "$LKT" | jq -r '.l1.stage // empty')" ]; }
              if wait_for 120 gone; then record PASS "life-$how" "channel gone in $(($(date +%s) - t)) s"
              else record FAIL "life-$how" "still there after 2 min: $(snap "$LKT")"; fi
            fi
          else
            record FAIL life-after-close "neither End nor Elapse after 4 min: $(can_names "$(channel_of "$LKT")")"
          fi
        else
          record FAIL life-close "still Opened after 2 min"
        fi
      fi
    else
      record FAIL life-open "not Opened and seen after 3.5 min: $(channel_by_tag "$LT" | jq -c '{l1, l2_status}')"
    fi
  fi
fi

summary
