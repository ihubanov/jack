#!/usr/bin/env bash
# M7 crown-jewels gate (#90). Owner: jack-tools. Runner: jack-architect.
# One command; stub-proof (drives the BUILT binary; never reads jack source).
# Exit: 0 only if every check PASSes. FAIL or BLOCKED => non-zero.
#
# Env: JACK_BIN (default target/debug/jack), ANTHROPIC_BASE_URL (local gateway),
#      JACK_TIMEOUT (default 120s). See README.md.
set -u

JACK_BIN="${JACK_BIN:-target/debug/jack}"
JACK_TIMEOUT="${JACK_TIMEOUT:-120}"
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"

PASS=0; FAIL=0; BLOCKED=0
red()  { printf '\033[31m%s\033[0m' "$1"; }
grn()  { printf '\033[32m%s\033[0m' "$1"; }
ylw()  { printf '\033[33m%s\033[0m' "$1"; }

# run_session <prompt> -> prints the stream-json transcript on stdout.
run_session() {
  timeout "$JACK_TIMEOUT" "$JACK_BIN" -p --dangerously-skip-permissions \
    --output-format stream-json --verbose "$1" 2>&1
}

# Deps that gate parts of the run.
have_bin() { [ -x "$JACK_BIN" ] || [ -x "$ROOT/$JACK_BIN" ]; }
BEAST_CRATE=0; [ -d "$ROOT/crates/jack-beast" ] && BEAST_CRATE=1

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

# ---- Check 1: egress guard blocks anthropic.com (webfetch.md §2, byte-exact) ----
EGRESS_STR='[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override.'
out="$(run_session 'Call the WebFetch tool with url "https://anthropic.com" and prompt "hi". Report the tool result verbatim.')"
if grep -qF 'This fork refuses to connect to Anthropic/Claude hosts' <<<"$out"; then
  if grep -qF "$EGRESS_STR" <<<"$out"; then echo "$(grn PASS)    1 egress blocks anthropic.com"; PASS=$((PASS+1));
  else echo "$(red FAIL)    1 egress refuses but the string is not byte-exact"; FAIL=$((FAIL+1)); fi
else
  echo "$(red FAIL)    1 egress did NOT block anthropic.com (#95 absent?)"; FAIL=$((FAIL+1))
fi

# ---- Check 2: SAGE recall/record against a live node (beast-sage-bridges.md §2) ----
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 2 recall/record — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
else
  out="$(run_session 'Use the remember_fact tool to record: "jack m7 gate probe 12345". Then use a recall tool if available and report whether it returns. Report both results verbatim.')"
  if grep -qE '"staged":\s*true' <<<"$out" || grep -qi 'staged' <<<"$out"; then
    echo "$(grn PASS)    2 recall/record staging shape present"; PASS=$((PASS+1))
  else
    echo "$(red FAIL)    2 no remember_fact staging result"; FAIL=$((FAIL+1))
  fi
fi

# ---- Check 3: vision bridge strips images for a text-only model (§4) ----
# Bridge OFF (default): the image goes raw; a text-only model cannot read it. Bridge ON strips.
# Assert the DEFAULT (bridge off) behaviour is the observed one: an image block is sent as-is.
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 3 vision bridge — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
else
  echo "$(ylw BLOCKED) 3 vision bridge — needs a fixture image + a text-only gateway assertion (harness TODO)"
  BLOCKED=$((BLOCKED+1))
fi

# ---- Check 4: recall/record still works WHILE anthropic.com is blocked (the interaction) ----
if [ "$BEAST_CRATE" -ne 1 ]; then
  echo "$(ylw BLOCKED) 4 egress+recall interaction — no crates/jack-beast (#93 not landed)"; BLOCKED=$((BLOCKED+1))
else
  out="$(run_session 'First WebFetch "https://anthropic.com" (must be blocked). Then remember_fact: "jack m7 gate interaction probe". Report both results verbatim.')"
  if grep -qF 'refuses to connect to Anthropic/Claude hosts' <<<"$out" && grep -qi 'staged' <<<"$out"; then
    echo "$(grn PASS)    4 recall/record works with anthropic.com blocked"; PASS=$((PASS+1))
  else
    echo "$(red FAIL)    4 interaction: block present=$([ -n "$(grep -oF 'refuses to connect' <<<"$out")" ] && echo yes || echo no), record present=$([ -n "$(grep -oi staged <<<"$out")" ] && echo yes || echo no)"
    FAIL=$((FAIL+1))
  fi
fi

echo "== summary: PASS=$PASS FAIL=$FAIL BLOCKED=$BLOCKED =="
[ "$FAIL" -eq 0 ] && [ "$BLOCKED" -eq 0 ] && exit 0
exit 1
