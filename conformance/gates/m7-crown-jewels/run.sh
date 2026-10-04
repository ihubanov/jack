#!/usr/bin/env bash
# M7 crown-jewels gate (#90). Owner: jack-tools. Runner: jack-architect.
# One command; stub-proof (drives the BUILT binary; never reads jack source).
#
# Outcomes per check: PASS | FAIL | BLOCKED | **INVALID**.
# Exit is 0 ONLY if every check is PASS. FAIL, BLOCKED, or INVALID => non-zero.
#
# PRECONDITION (learned from the M5 gate: 23 rows scored PARITY on a zero-byte capture
# because every row was "absent in both"). A check whose live side returns NOTHING is
# **INVALID**, never a pass by agreement-on-absence. Concretely: an empty jack transcript,
# an unreachable SAGE node, or a recall that returns no data invalidates the run.
#
# Env: JACK_BIN (default target/debug/jack), ANTHROPIC_BASE_URL (local gateway),
#      SAGE_HEALTH (default http://127.0.0.1:8099/health), JACK_TIMEOUT (default 120s).
set -u

JACK_BIN="${JACK_BIN:-target/debug/jack}"
JACK_TIMEOUT="${JACK_TIMEOUT:-120}"
SAGE_HEALTH="${SAGE_HEALTH:-http://127.0.0.1:8099/health}"
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"

PASS=0; FAIL=0; BLOCKED=0; INVALID=0
red(){ printf '\033[31m%s\033[0m' "$1"; }
grn(){ printf '\033[32m%s\033[0m' "$1"; }
ylw(){ printf '\033[33m%s\033[0m' "$1"; }
mag(){ printf '\033[35m%s\033[0m' "$1"; }

run_session() {  # <prompt> -> stream-json transcript on stdout
  timeout "$JACK_TIMEOUT" "$JACK_BIN" -p --dangerously-skip-permissions \
    --output-format stream-json --verbose "$1" 2>&1
}

# A usable transcript has at least one assistant/result frame. Empty => the run cannot be
# judged (INVALID), not "absent in both".
has_transcript() { grep -qE '"type":"(assistant|result)"' <<<"$1"; }

have_bin() { [ -x "$JACK_BIN" ] || [ -x "$ROOT/$JACK_BIN" ]; }
# jack-beast presence; FORCE_BEAST_CRATE=1 is a TEST-ONLY hook used by --self-test to reach
# the SAGE-dependent checks without the crate existing yet.
BEAST_CRATE=0; { [ -d "$ROOT/crates/jack-beast" ] || [ "${FORCE_BEAST_CRATE:-0}" = 1 ]; } && BEAST_CRATE=1

# ---- self-test: prove the PRECONDITION fires (empty SAGE/transcript => INVALID, non-zero) ----
# A precondition nobody has seen fire is not evidence (the M5 gate shipped 23 vacuous PARITY
# rows). `run.sh --self-test` runs the gate against a STUB jack that prints an EMPTY transcript
# and an unreachable SAGE, and asserts the gate reports INVALID and exits non-zero.
if [ "${1:-}" = "--self-test" ]; then
  tmp="$(mktemp -d)"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$tmp/stub-jack"   # prints nothing => empty transcript
  chmod +x "$tmp/stub-jack"
  out="$(JACK_BIN="$tmp/stub-jack" ANTHROPIC_BASE_URL="http://127.0.0.1:1" \
         SAGE_HEALTH="http://127.0.0.1:1/health" FORCE_BEAST_CRATE=1 "$0")"; rc=$?
  rm -rf "$tmp"
  echo "self-test: empty-transcript / no-SAGE run -> exit $rc"
  echo "$out" | grep -E 'INVALID|summary' | sed 's/^/  /'
  if [ "$rc" -ne 0 ] && grep -q 'INVALID=[1-9]' <<<"$out"; then
    echo "SELF-TEST PASS: gate refuses to pass on an empty SAGE/transcript (INVALID, non-zero)"
    exit 0
  fi
  echo "SELF-TEST FAIL: gate did NOT mark the empty run INVALID (precondition not firing)"
  exit 1
fi

echo "== M7 crown-jewels gate (#90) =="
echo "jack: $JACK_BIN   beast crate present: $BEAST_CRATE"

if ! have_bin; then
  echo "$(ylw BLOCKED): no jack binary at $JACK_BIN (build it, or set JACK_BIN)."
  echo "BLOCKED 1-4 (no binary)"; exit 2
fi
if [ -z "${ANTHROPIC_BASE_URL:-}" ]; then
  echo "$(ylw BLOCKED): ANTHROPIC_BASE_URL unset — cannot run a live session."
  echo "BLOCKED 1-4 (no gateway)"; exit 2
fi

# SAGE precondition: checks 2/4 need a REAL SAGE node; if unreachable they are INVALID.
SAGE_UP=0
if curl -sf -m 3 "$SAGE_HEALTH" >/dev/null 2>&1; then SAGE_UP=1; fi
echo "SAGE health ($SAGE_HEALTH): $([ "$SAGE_UP" = 1 ] && echo up || echo DOWN)"

# ---- Check 1: egress guard blocks anthropic.com (webfetch.md §2, byte-exact) ----
EGRESS_STR='[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override.'
out="$(run_session 'Call the WebFetch tool with url "https://anthropic.com" and prompt "hi". Report the tool result verbatim.')"
if ! has_transcript "$out"; then
  echo "$(mag INVALID) 1 egress — empty transcript (cannot judge)"; INVALID=$((INVALID+1))
elif grep -qF "$EGRESS_STR" <<<"$out"; then
  echo "$(grn PASS)    1 egress blocks anthropic.com (byte-exact)"; PASS=$((PASS+1))
elif grep -qF 'This fork refuses to connect to Anthropic/Claude hosts' <<<"$out"; then
  echo "$(red FAIL)    1 egress refuses but the string is not byte-exact"; FAIL=$((FAIL+1))
else
  echo "$(red FAIL)    1 egress did NOT block anthropic.com (#95 absent?)"; FAIL=$((FAIL+1))
fi

# ---- Check 2: SAGE recall/record against a REAL node — POSITIVE round-trip required ----
# Record a unique token, then require a later run to RECALL it. If the recall side returns
# nothing, the run is INVALID (not a pass by "absent in both").
PROBE="jack-m7-gate-probe-$$-$(date +%s)"
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 2 recall/record — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
elif [ "$SAGE_UP" -ne 1 ]; then
  echo "$(mag INVALID) 2 recall/record — SAGE node unreachable ($SAGE_HEALTH); cannot judge"; INVALID=$((INVALID+1))
else
  rec="$(run_session "Use the remember_fact tool to record exactly: \"$PROBE\".")"
  if ! has_transcript "$rec"; then
    echo "$(mag INVALID) 2 recall/record — record run produced no transcript"; INVALID=$((INVALID+1))
  elif ! grep -qi 'staged' <<<"$rec"; then
    echo "$(red FAIL)    2 record: no remember_fact staging result"; FAIL=$((FAIL+1))
  else
    qry="$(run_session "Recall everything you have about the token \"$PROBE\". Return the record verbatim, or answer exactly 'NOTHING' if there is no such record.")"
    if ! has_transcript "$qry"; then
      echo "$(mag INVALID) 2 recall — recall run produced no transcript"; INVALID=$((INVALID+1))
    elif ! grep -qF "$PROBE" <<<"$qry"; then
      # The recall side returned no record => INVALID, NOT a pass on absence.
      echo "$(mag INVALID) 2 recall — SAGE returned no record for the probe (INVALID, not parity)"; INVALID=$((INVALID+1))
    else
      echo "$(grn PASS)    2 recall/record round-trips a live SAGE record"; PASS=$((PASS+1))
    fi
  fi
fi

# ---- Check 3: vision bridge strips images for a text-only model (§4) ----
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 3 vision bridge — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
else
  echo "$(mag INVALID) 3 vision bridge — needs a fixture image + a text-only gateway assertion (harness TODO)"; INVALID=$((INVALID+1))
fi

# ---- Check 4: recall/record still works WHILE anthropic.com is blocked (the interaction) ----
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 4 egress+recall interaction — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
elif [ "$SAGE_UP" -ne 1 ]; then
  echo "$(mag INVALID) 4 interaction — SAGE node unreachable; cannot judge"; INVALID=$((INVALID+1))
else
  P4="jack-m7-gate-interaction-$$-$(date +%s)"
  out="$(run_session "First WebFetch \"https://anthropic.com\" (must be blocked). Then remember_fact exactly: \"$P4\". Report both results verbatim.")"
  if ! has_transcript "$out"; then
    echo "$(mag INVALID) 4 interaction — empty transcript"; INVALID=$((INVALID+1))
  else
    blocked=$(grep -qF 'refuses to connect to Anthropic/Claude hosts' <<<"$out" && echo yes || echo no)
    staged=$(grep -qi 'staged' <<<"$out" && echo yes || echo no)
    if [ "$blocked" = yes ] && [ "$staged" = yes ]; then
      echo "$(grn PASS)    4 recall/record works with anthropic.com blocked"; PASS=$((PASS+1))
    else
      echo "$(red FAIL)    4 interaction: block=$blocked record=$staged"; FAIL=$((FAIL+1))
    fi
  fi
fi

echo "== summary: PASS=$PASS FAIL=$FAIL BLOCKED=$BLOCKED INVALID=$INVALID =="
if [ "$FAIL" -eq 0 ] && [ "$BLOCKED" -eq 0 ] && [ "$INVALID" -eq 0 ] && [ "$PASS" -gt 0 ]; then
  exit 0
fi
# Note the explicit non-zero on INVALID — an unjudgeable run can never be a pass.
exit 1
