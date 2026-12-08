#!/usr/bin/env bash
# Enforce the Anthropic-trace KEEP-LIST (#130; #127 required-item 4; wired by #131; strings by #146).
#
#   ops/anthropic-trace-gate.sh [path]        # scan a tree (default: this repo root)
#   ops/anthropic-trace-gate.sh --self-test   # prove the gate FAILS on a seeded trace
#
# WHY THIS EXISTS.  "Remove all Anthropic traces" is half wrong. Some of those names ARE the wire
# protocol — `anthropic-version` / `anthropic-beta`, the `/v1/messages` path, the `anthropic-wire`
# adapter name, everything in jack-provider/egress.rs (which exists to REFUSE Anthropic hosts), and
# the NOTICE interop sentence. Rename them and no turn completes. The defect is not the NAME; it is
# Jack CONSUMING a vendor name as its own configuration **or saying it in its own voice**.
#
# TWO RULES.
#   A) ENV READS (#130; #127 required-item 4).  A DIRECT read of a vendor env var as Jack's config —
#      `env::var("ANTHROPIC_*")` / `env::var("CLAUDE_*")` (and the `_os` / `option_env!` spellings)
#      in NON-TEST Rust source. The wire-protocol names above are NOT env reads, so this rule can
#      never flag them.
#   B) EMITTED STRINGS (#146).  A vendor NAME — the whole word `Anthropic` or `Claude` — on a
#      non-comment Rust source line. This is what rule A could not see: the identity fix put
#      "You are not Claude and you are not made by Anthropic" into the one string Jack sends every
#      turn, and a vendor name inside a user-facing string constant (system prompt, help text, error
#      message) sailed straight past an env-read-only scan. Rule A is case-sensitive on the whole
#      word, which is why the KEPT names stay invisible to it: the protocol literals are lowercase
#      (`anthropic-version`, `/v1/messages`, `anthropic.com`), and the adapter's Rust identifier
#      `AnthropicWire` has no word boundary between `Anthropic` and `Wire`.
#
# RATCHET.  Every keep-list entry must match at least one LIVE line. When the config issue (#127)
# landed — routing the six LEGACY reads through `jack_config::first_set` — the former entries went
# STALE and this gate went RED until they were deleted, so the exemption list can only shrink. A
# check you can only ever see pass is a claim, not a gate (JACK_REWRITE_PLAN.md §6.4.1).
#
# THE STRING KEEP-LIST (#146; EMPTIED by #153).  Rule B's exemptions were names that looked like a
# byte-exact OBSERVED-REFERENCE contract Jack had to reproduce — the egress refusal, the peer
# registry's no-peers sentence, the peer-message warning. #153's operator ruling (2026-10-13)
# established the opposite: those are "this fork"/"Claude Code" strings in JACK'S OWN VOICE, and
# they are scrubbed. The byte-exact reference wording is preserved as EVIDENCE (captured fixtures +
# provenance rows), not as a string Jack emits. KEEP_STR is therefore empty; the observed-contract
# exemption class is gone, and this gate now flags such a string like any other vendor name.
#
# SELF-REFERENCE (the publish-push.sh trap).  ops/publish-push.sh --self-test re-invokes
# `"$HERE/publish-push.sh"` — a reconstructed path — so a copy's self-test silently tests the
# ORIGINAL. This script resolves its own path from `$0` into `$SELF` and re-invokes `"$SELF"`, and
# its `--self-test` runs a RENAMED COPY against fixtures, never the original by absolute path.
#
# NON-COVERAGE (state this in the MR).  A grep gate catches *new* traces in the paths it scans. It
# does not prove the existing tree is clean, and it cannot see traces in a binary or in generated
# output. Rule B is per-line and text-based: a vendor name inside a multi-line string whose opening
# quote is on an earlier line is still caught (it matches the word on its own line), but a vendor
# name in a TRAILING comment on an otherwise-code line, or one split across a line break, is not —
# and rule B keys on whole words, so a vendor name glued into an identifier or a protocol token is
# deliberately invisible.
set -euo pipefail

# --- resolve THIS script's real path from $0, so a COPY exercises ITSELF -----------------------
self_path() {
  local s="$1"
  case "$s" in
    */*) printf '%s/%s\n' "$(cd "$(dirname "$s")" && pwd)" "$(basename "$s")" ;;
    *)   command -v -- "$s" 2>/dev/null || printf '%s\n' "$s" ;;
  esac
}
SELF="$(self_path "$0")"
HERE="$(cd "$(dirname "$SELF")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

# Rule A: a direct vendor env-read in code. `env::var("ANTHROPIC_x")`, `env::var_os("CLAUDE_y")`,
# `option_env!("ANTHROPIC_z")` all match. The wire-protocol strings do not: they are header values
# and path literals, not env names.
VIOLATION_RE='(env::var(_os)?|option_env!)[[:space:]]*\([[:space:]]*"(ANTHROPIC_|CLAUDE_)'

# Rule B: a vendor NAME as a whole word in Jack's own source. Case-SENSITIVE (capital A / C): the
# wire protocol is lowercase (`anthropic-version`, `anthropic-beta`, `/v1/messages`,
# `api.anthropic.com`), and the adapter identifier `AnthropicWire` has no boundary before `Wire`,
# so neither is visible to this pattern. Only prose — a system prompt, help text, error message —
# matches.
EMITTED_RE='\b(Anthropic|Claude)\b'

# --- keep-list A: "path-suffix|line-regex|note"; a candidate is exempt iff BOTH match -----------
# EMPTY as of #127: the six LEGACY direct reads are now routed through `jack_config::first_set`, so
# the stale-ratchet went RED on their former entries and this list was emptied. The wire-protocol
# names the issue protects are NOT env reads — rule A cannot see them; that IS the distinction.
KEEP=()

# --- keep-list B: the string names that are an observed contract, not a trace (#146) -------------
# Each entry: path-suffix|line-regex|note. A rule-B candidate is exempt iff the file path ends with
# the suffix AND the line matches the regex.
#
# EMPTY as of #153 (operator ruling 2026-10-13, docs/operator-decisions.md). The five entries that
# were here — the egress refusal prose, the peer registry's no-peers sentence, and the peer-message
# warning — were all "this fork"/"Claude Code" strings in JACK'S OWN VOICE, and the ruling scrubs
# them. The BYTE-EXACT reference wording still lives where it belongs: the captured fixtures
# (conformance/fixtures/egress/*.log, mcp/bridging.json) and the observation rows
# (docs/provenance/**) — which this gate does not scan and must never pressure into edits. The
# denylisted HOSTNAMES and the wire-protocol header names stay (class 4) and are lowercase, so rule
# B (case-sensitive whole-word `Anthropic`/`Claude`) never sees them.
#
# EMPTY as of #242. The #202 entry sat here: the trust-dialog test carried a vendor literal inside a
# NEGATIVE assertion (the dialog must emit no vendor name). For the clean public export that assertion
# was rewritten to its POSITIVE form — it asserts Jack's own phrasing is present rather than naming the
# vendor to assert its absence — so the literal is gone and this keep entry, which pinned it by
# path+line, went stale. An entry that matches nothing FAILS the gate (the stale-ratchet), so it is
# removed here, in the same change that dropped the literal: removing the keep makes the GATE red, not
# the test wrong.
#
# TWO entries as of #844 — the FIRST since #153 emptied this list, and a deliberate EXTENSION of the
# exempt class rather than a walk-back. #844's `crates/jack-peer/src/official.rs` carries the official
# runtime's SEND RECEIPT as a `#[test]` wire literal, captured verbatim from a real session
# (2026-12-07). The judgement: #153 scrubbed strings in JACK'S OWN VOICE, and this is not one — it is
# a CAPTURED PAYLOAD, the vendor's own bytes, which stop being evidence the moment they are reworded.
# The doc block above the test records that ("observed in a real session") and the assertion keys on
# the receipt's phrase, so the exact bytes ARE the point. The #153 rationale still holds and is what
# keeps this narrow: the OBSERVED-REALITY class is exempt, a "this fork" paraphrase is not (#153's own
# 2c self-test arm below still proves that). One entry per line, because rule B is per-line, and the
# two clauses are distinct so neither entry can cover the other's line. Dropping the literal while
# leaving these here FAILS via the stale-ratchet, so they cannot outlive their justification silently.
# The same four lines are pinned for the export in ops/publish-voice-allow.txt: the two gates judge
# the same bytes and must move together.
KEEP_STR=(
  'crates/jack-peer/src/official.rs|another Claude session on this machine|#844 captured send-receipt literal (line 1): observed payload, byte-exact by construction'
  'crates/jack-peer/src/official.rs|not yet read by its Claude|#844 captured send-receipt literal (line 2): the queued phrase the test asserts on, kept verbatim'
)

# Self-test seam ONLY: extra "path-suffix|line-regex|note" entries (newline-separated) appended to
# keep-list A, so the stale-ratchet branch can still be exercised now the real list is empty.
if [ -n "${ANTHROPIC_TRACE_KEEP_EXTRA:-}" ]; then
  while IFS= read -r _line; do [ -n "$_line" ] && KEEP+=("$_line"); done <<< "$ANTHROPIC_TRACE_KEEP_EXTRA"
fi

# run_gate <scan-dir> <stale-check 0|1> ; returns non-zero iff a violation or a stale keep entry.
run_gate() {
  local scan="$1" stale_check="$2"
  local -a matched=() matched_str=()
  local i f ln text covered stripped
  for i in "${!KEEP[@]}"; do matched[$i]=0; done
  for i in "${!KEEP_STR[@]}"; do matched_str[$i]=0; done
  local viol=0 viol_str=0 nkeep=0 nkeep_str=0

  while IFS= read -r f; do
    case "$f" in */tests/*) continue ;; esac          # Rust test code: excluded (#127 says non-test)

    # Rule A — direct vendor env reads.
    while IFS=: read -r ln text; do
      [ -n "$ln" ] || continue
      covered=0
      for i in "${!KEEP[@]}"; do
        local kp kre _e
        IFS='|' read -r kp kre _e <<< "${KEEP[$i]}"
        case "$f" in
          *"$kp")
            if printf '%s' "$text" | grep -qE -- "$kre"; then
              covered=1; matched[$i]=1; nkeep=$((nkeep + 1))
            fi
            ;;
        esac
      done
      if [ "$covered" -eq 0 ]; then
        printf 'VIOLATION %s:%s: %s\n' "$f" "$ln" "$text" >&2
        viol=$((viol + 1))
      fi
    done < <(grep -nE -- "$VIOLATION_RE" "$f" 2>/dev/null || true)

    # Rule B — a vendor NAME in Jack's own emitted string, on a NON-COMMENT line.
    while IFS=: read -r ln text; do
      [ -n "$ln" ] || continue
      stripped="${text#"${text%%[![:space:]]*}"}"     # text with leading whitespace removed
      case "$stripped" in //*|'*'*|/\**) continue ;; esac
      covered=0
      for i in "${!KEEP_STR[@]}"; do
        local kp kre _e
        IFS='|' read -r kp kre _e <<< "${KEEP_STR[$i]}"
        case "$f" in
          *"$kp")
            if printf '%s' "$text" | grep -qE -- "$kre"; then
              covered=1; matched_str[$i]=1; nkeep_str=$((nkeep_str + 1))
            fi
            ;;
        esac
      done
      if [ "$covered" -eq 0 ]; then
        printf 'VIOLATION %s:%s: %s\n' "$f" "$ln" "$text" >&2
        viol_str=$((viol_str + 1))
      fi
    done < <(grep -nE -- "$EMITTED_RE" "$f" 2>/dev/null || true)
  done < <(find "$scan" \
             \( -type d \( -name .git -o -name target -o -name node_modules \) \) -prune -o \
             -type f -name '*.rs' -print 2>/dev/null)

  local stale=0
  if [ "$stale_check" = 1 ]; then
    for i in "${!KEEP[@]}"; do
      if [ "${matched[$i]}" -eq 0 ]; then
        printf 'STALE keep entry (matched nothing): %s\n' "${KEEP[$i]}" >&2
        stale=$((stale + 1))
      fi
    done
    for i in "${!KEEP_STR[@]}"; do
      if [ "${matched_str[$i]}" -eq 0 ]; then
        printf 'STALE string keep entry (matched nothing): %s\n' "${KEEP_STR[$i]}" >&2
        stale=$((stale + 1))
      fi
    done
  fi

  local verdict="PASS"
  [ $((viol + viol_str + stale)) -eq 0 ] || verdict="FAIL"
  printf 'anthropic-trace-gate: %s — %d unexempted vendor env-read(s), %d unexempted emitted vendor name(s), %d keep-listed line(s), %d stale keep-entry(ies)\n' \
    "$verdict" "$viol" "$viol_str" "$((nkeep + nkeep_str))" "$stale"
  [ $((viol + viol_str + stale)) -eq 0 ]
}

# ---------------------------------------------------------------------------------------------
do_self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

  # Every copy run is captured to a FILE, never into a `$( )` substitution. A substitution only
  # sees a child's fd 1 and fd 2 if both reach the substitution's pipe; on pipeline 8464 (job
  # 162987) the rule-B case captured the bare `COPY-EXERCISED` marker and the gate's own
  # `VIOLATION … You are not Claude` verdict arrived AFTERWARDS, outside `$out`, so the case was
  # scored "failed for the WRONG reason" although the violation HAD been detected. A file cannot
  # lose that: whatever the child writes to fd 1 or fd 2 lands in $OUT_FILE in order, and `bad`
  # prints the whole file — so a future red is diagnosable instead of showing one bare marker.
  OUT_FILE="$tmp/out.txt"
  run_copy() { # run_copy <scan> [VAR=VAL ...] ; sets RC, leaves the output in OUT_FILE
    local _scan="$1"; shift
    RC=0
    env "$@" "$tmp/gate-copy.sh" "$_scan" > "$OUT_FILE" 2>&1 || RC=$?
  }

  # A COPY under a NEW name, with an OBSERVABLE marker injected right after the shebang. A run of
  # the copy prints COPY-EXERCISED; a run of the ORIGINAL does not. That is how we PROVE the copy
  # (not the original, re-invoked by some reconstructed "$HERE/<x>.sh" path — the publish-push.sh
  # trap) is what executes. The rename additionally means any "$HERE/<original-name>" lookup fails.
  awk 'NR==1{ print; print "printf \"COPY-EXERCISED\\n\" >&2"; next } { print }' "$SELF" > "$tmp/gate-copy.sh"
  chmod +x "$tmp/gate-copy.sh"

  mkdir -p "$tmp/bad/crates/p" "$tmp/bad/tests" "$tmp/good/crates/p"
  # BAD: a FRESH direct vendor read at a path NOT on the keep-list, plus a test-dir read to ignore.
  printf 'fn f() { let _ = std::env::var("ANTHROPIC_BASE_URL").unwrap(); }\n' > "$tmp/bad/crates/p/new.rs"
  printf 'let _ = std::env::var("ANTHROPIC_BASE_URL");\n' > "$tmp/bad/tests/it.rs"
  # GOOD: the protected wire-protocol names are NOT env reads and NOT emitted names; a first_set
  # fallback array is fine.
  {
    printf 'pub const V: &str = "anthropic-version";\n'
    printf 'pub const A: &str = "/v1/messages?beta=true";\n'
    printf 'let _ = first_set(get, &["JACK_BASE_URL", "CLAUDE_BASE_URL", "ANTHROPIC_BASE_URL"]);\n'
  } > "$tmp/good/crates/p/ok.rs"

  # 0) the COPY is what executes (marker present) — the anti-trap control.
  run_copy "$tmp/good"
  if [ "$RC" -eq 0 ]; then
    if grep -q 'COPY-EXERCISED' "$OUT_FILE"; then
      ok "copy exercises itself — marker present (the original, re-invoked by an absolute path, would not print it)"
    else
      bad "copy control: marker absent — the run did not execute the copy"
    fi
  else
    bad "copy control: expected the copy to PASS the good fixture: $(cat "$OUT_FILE")"
  fi

  # 1) a seeded violation is caught (plan §6.4.1: the gate must be shown to FAIL).
  run_copy "$tmp/bad"
  if [ "$RC" -eq 0 ]; then
    bad "seeded violation: expected FAIL, got PASS"
  elif grep -q 'VIOLATION .*new\.rs' "$OUT_FILE"; then
    ok "seeded violation RED — $(grep -m1 'VIOLATION' "$OUT_FILE")"
  else
    bad "seeded violation: failed for the WRONG reason: $(cat "$OUT_FILE")"
  fi
  # 1b) the read under tests/ must NOT be reported.
  if grep -q 'tests/it\.rs' "$OUT_FILE"; then
    bad "test-code exclusion: reported a read under tests/"
  else
    ok "test-code exclusion — reads under tests/ are ignored"
  fi

  # 2) keep-listed protocol names + a first_set fallback array stay GREEN.
  run_copy "$tmp/good"
  if [ "$RC" -eq 0 ]; then
    ok "keep-listed names GREEN — $(grep -m1 'anthropic-trace-gate' "$OUT_FILE")"
  else
    bad "keep-listed names: expected PASS, got FAIL: $(cat "$OUT_FILE")"
  fi

  # 2b) RULE B — the EXACT old line that shipped in agent.rs (#146) must be caught. This is the
  #     fail-first seed: a real violation, not a synthetic one. Seeded at the real path so it lands
  #     exactly where the rule scans and is NOT on the string keep-list.
  mkdir -p "$tmp/emit/crates/jack-core/src"
  {
    printf 'pub const JACK_SYSTEM_PROMPT: &str = "You are Jack, a command-line coding assistant '
    printf 'written in \\\n'
    printf 'Rust — a clean-room, from-scratch reimplementation of a local-first agentic coding CLI '
    printf 'that \\\n'
    printf 'drives local LLM endpoints. You are not Claude and you are not made by Anthropic. '
    printf 'Help the user \\\n'
    printf 'with software engineering tasks.";\n'
  } > "$tmp/emit/crates/jack-core/src/agent.rs"
  run_copy "$tmp/emit"
  if [ "$RC" -eq 0 ]; then
    bad "rule-B seed: expected FAIL on the shipped old prompt, got PASS"
  elif grep -q 'VIOLATION .*agent\.rs.*You are not Claude' "$OUT_FILE"; then
    ok "rule-B seed RED on the SHIPPED line — $(grep -m1 'VIOLATION' "$OUT_FILE" | cut -c1-96)"
  else
    bad "rule-B seed: failed for the WRONG reason: $(cat "$OUT_FILE")"
  fi

  # 2b2) THE KEEP_STR EXEMPTION WORKS (#844): the captured send-receipt clauses are GREEN at their
  #      real path, but only there — the line-1 clause is still RED one directory over, which is what
  #      makes the pin narrow rather than a path glob.
  mkdir -p "$tmp/pt/crates/jack-peer/src" "$tmp/pt2/crates/jack-peer/src" "$tmp/pt2/other"
  printf 'r#"{"success":true,"message":"(another Claude session on this machine; "#,\n' \
    > "$tmp/pt/crates/jack-peer/src/official.rs"
  run_copy "$tmp/pt"
  if [ "$RC" -eq 0 ]; then
    ok "keep-listed send-receipt clause GREEN at its pinned path"
  else
    bad "keep-listed clause: expected PASS, got FAIL: $(cat "$OUT_FILE")"
  fi
  cp "$tmp/pt/crates/jack-peer/src/official.rs" "$tmp/pt2/other/official.rs"
  run_copy "$tmp/pt2"
  if [ "$RC" -eq 0 ]; then
    bad "keep-list path scope: expected FAIL away from the pinned path, got PASS"
  elif grep -q 'VIOLATION .*other/official\.rs' "$OUT_FILE"; then
    ok "the same clause is RED away from its pinned path (the pin is path-scoped)"
  else
    bad "keep-list path scope: RED for the WRONG reason: $(cat "$OUT_FILE")"
  fi

  # 2c) RULE B after the #153 scrub: the lowercase protocol and the `AnthropicWire` identifier stay
  #     GREEN, and a COMMENT line naming a vendor is not a violation (rule B sees only EMITTED
  #     strings). But a "this fork"/"Claude Code" string in Jack's own voice is now RED — the
  #     keep-list that used to exempt it is GONE.
  mkdir -p "$tmp/emitok/crates/p" "$tmp/emitred/crates/jack-sandbox/src"
  {
    printf 'pub const V: &str = "anthropic-version";\n'                    # lowercase protocol: invisible
    printf 'let w = AnthropicWire::with_transport(base);\n'               # identifier: no word boundary
    printf '/// it introduced itself as "Claude, made by Anthropic".\n'   # comment: not emitted
  } > "$tmp/emitok/crates/p/ok.rs"
  run_copy "$tmp/emitok"
  if [ "$RC" -eq 0 ]; then
    ok "rule-B non-strings GREEN — lowercase protocol, identifier and comment all pass"
  else
    bad "rule-B non-strings: expected PASS, got FAIL: $(cat "$OUT_FILE")"
  fi
  printf 'let d = "This fork refuses to connect to Anthropic/Claude hosts.";\n' \
    > "$tmp/emitred/crates/jack-sandbox/src/egress.rs"                    # NO LONGER keep-listed (#153)
  run_copy "$tmp/emitred"
  if [ "$RC" -eq 0 ]; then
    bad "rule-B scrub: expected the old 'this fork' string to be RED, got PASS"
  elif grep -q 'VIOLATION .*egress\.rs' "$OUT_FILE"; then
    ok "rule-B scrub RED — a vendor string in Jack's own voice is no longer exempt (#153)"
  else
    bad "rule-B scrub: failed for the WRONG reason: $(cat "$OUT_FILE")"
  fi

  # 3) the ratchet: a keep entry that matches nothing FAILS. The real KEEP is now EMPTY (#127
  #    routed the six LEGACY reads), so the branch is exercised via the self-test seam with a
  #    synthetic entry that matches nothing on $tmp/good.
  run_copy "$tmp/good" \
    ANTHROPIC_TRACE_STALE_CHECK=1 \
    'ANTHROPIC_TRACE_KEEP_EXTRA=crates/p/synthetic.rs|env::var\("ANTHROPIC_NOPE"\)|synthetic stale entry'
  if [ "$RC" -eq 0 ]; then
    bad "stale-ratchet: expected FAIL, got PASS"
  elif grep -q 'STALE keep entry' "$OUT_FILE"; then
    ok "stale-ratchet RED — $(grep -m1 'STALE' "$OUT_FILE")"
  else
    bad "stale-ratchet: failed for the WRONG reason: $(cat "$OUT_FILE")"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: rule-A seeded read + rule-B seeded SHIPPED prompt + rule-B scrubbed 'this fork' string + stale ratchet RED; keep-listed protocol/identifier/comment, the path-scoped #844 keep and the tests/ exclusion GREEN; the copy exercises itself."
  exit 0
}

usage() {
  echo "usage: ops/anthropic-trace-gate.sh [path]       (scan a tree; default: this repo root)" >&2
  echo "       ops/anthropic-trace-gate.sh --self-test  (prove the gate FAILS on a seeded trace)" >&2
}

case "${1:-}" in
  --self-test) do_self_test ;;
  --help|-h) usage; exit 2 ;;
esac

scan="${1:-$ROOT}"
# A nonexistent path must not PASS vacuously (the empty-vs-broken input trap).
if [ ! -e "$scan" ]; then
  echo "anthropic-trace-gate: no such path: $scan" >&2; exit 2
fi
# Stale-ratchet is a statement about THIS repo's keep-list; it applies only when scanning this
# repo. An explicit path (or the self-test seam) turns it off unless forced.
sc="$(realpath -m -- "$scan")"
if [ "${ANTHROPIC_TRACE_STALE_CHECK:-auto}" = auto ]; then
  if [ "$sc" = "$(realpath -m -- "$ROOT")" ]; then stale=1; else stale=0; fi
else
  stale="${ANTHROPIC_TRACE_STALE_CHECK}"
fi

if run_gate "$scan" "$stale"; then
  exit 0
fi
echo "anthropic-trace-gate: refusing — see VIOLATION/STALE lines above." >&2
exit 1
