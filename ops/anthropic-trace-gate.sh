#!/usr/bin/env bash
# Enforce the Anthropic-trace KEEP-LIST (#130; #127 required-item 4; wired by #131).
#
#   ops/anthropic-trace-gate.sh [path]        # scan a tree (default: this repo root)
#   ops/anthropic-trace-gate.sh --self-test   # prove the gate FAILS on a seeded trace
#
# WHY THIS EXISTS.  "Remove all Anthropic traces" is half wrong. Some of those names ARE the wire
# protocol — `anthropic-version` / `anthropic-beta`, the `/v1/messages` path, the `anthropic-wire`
# adapter name, everything in jack-provider/egress.rs (which exists to REFUSE Anthropic hosts), and
# the NOTICE interop sentence. Rename them and no turn completes. The defect is not the NAME; it is
# Jack CONSUMING a vendor name as its own configuration.
#
# THE DISCRIMINABLE CLASS is therefore: a DIRECT read of a vendor env var as Jack's config —
# `env::var("ANTHROPIC_*")` / `env::var("CLAUDE_*")` (and the `_os` / `option_env!` spellings) in
# NON-TEST Rust source. That is #127's required-item 4, verbatim. The wire-protocol names above are
# NOT env reads, so this rule can never flag them; the keep-list below still records them, so a
# reviewer sees the keep/remove line was drawn on purpose (#131 publishes the full triage).
#
# RATCHET.  Every keep-list entry must match at least one LIVE line. When the config issue (#127)
# lands — routing these reads through `jack_config::first_set` — the keep entries go STALE and this
# gate FAILS until they are deleted, so the exemption list can only shrink. A check you can only
# ever see pass is a claim, not a gate (JACK_REWRITE_PLAN.md §6.4.1).
#
# SELF-REFERENCE (the publish-push.sh trap).  ops/publish-push.sh --self-test re-invokes
# `"$HERE/publish-push.sh"` — a reconstructed path — so a copy's self-test silently tests the
# ORIGINAL. This script resolves its own path from `$0` into `$SELF` and re-invokes `"$SELF"`, and
# its `--self-test` runs a RENAMED COPY against fixtures, never the original by absolute path.
#
# NON-COVERAGE (state this in the MR).  A grep gate catches *new* traces in the paths it scans. It
# does not prove the existing tree is clean, and it cannot see traces in a binary or in generated
# output.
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

# A direct vendor env-read in code. `env::var("ANTHROPIC_x")`, `env::var_os("CLAUDE_y")`,
# `option_env!("ANTHROPIC_z")` all match. The wire-protocol strings do not: they are header values
# and path literals, not env names.
VIOLATION_RE='(env::var(_os)?|option_env!)[[:space:]]*\([[:space:]]*"(ANTHROPIC_|CLAUDE_)'

# --- keep-list: "path-suffix|line-regex|note"; a candidate is exempt iff BOTH match -------------
# These six are the live direct reads on main today. They are LEGACY: each is scheduled to be
# routed through `jack_config::first_set` by #127. The stale-ratchet above forces their removal
# from this list once that lands. (The wire-protocol names the issue protects are NOT listed here
# because they are not env reads — the rule cannot see them; that IS the distinction #130 asks for.)
KEEP=(
  'crates/jack-provider/src/wire.rs|env::var\("ANTHROPIC_BASE_URL"\)|LEGACY(#127): base-url resolver — route through jack_config::first_set'
  'crates/jack-provider/src/wire.rs|env::var\("ANTHROPIC_API_KEY"\)|LEGACY(#127): api-key read — route through jack_config::first_set'
  'crates/jack-cli/src/turn.rs|env::var\("ANTHROPIC_MODEL"\)|LEGACY(#127): model resolver — route through jack_config::first_set'
  'crates/jack-cli/src/interactive.rs|env::var\("ANTHROPIC_MODEL"\)|LEGACY(#127): model resolver — route through jack_config::first_set'
  'crates/jack-cli/src/dump.rs|env::var\("CLAUDE_CONFIG_DIR"\)|LEGACY(#127): config-dir read — route through jack_config::first_set'
  'crates/jack-core/src/session.rs|env::var\("CLAUDE_CONFIG_DIR"\)|LEGACY(#127): config-dir read — route through jack_config::first_set'
)

# run_gate <scan-dir> <stale-check 0|1> ; returns non-zero iff a violation or a stale keep entry.
run_gate() {
  local scan="$1" stale_check="$2"
  local -a matched=()
  local i f ln text covered
  for i in "${!KEEP[@]}"; do matched[$i]=0; done
  local viol=0 nkeep=0

  while IFS= read -r f; do
    case "$f" in */tests/*) continue ;; esac          # Rust test code: excluded (#127 says non-test)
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
  fi

  local verdict="PASS"
  [ $((viol + stale)) -eq 0 ] || verdict="FAIL"
  printf 'anthropic-trace-gate: %s — %d unexempted vendor env-read(s), %d keep-listed line(s), %d stale keep-entry(ies)\n' \
    "$verdict" "$viol" "$nkeep" "$stale"
  [ $((viol + stale)) -eq 0 ]
}

# ---------------------------------------------------------------------------------------------
do_self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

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
  # GOOD: the protected wire-protocol names are NOT env reads; a first_set fallback array is fine.
  {
    printf 'pub const V: &str = "anthropic-version";\n'
    printf 'pub const A: &str = "/v1/messages?beta=true";\n'
    printf 'let _ = first_set(get, &["JACK_BASE_URL", "CLAUDE_BASE_URL", "ANTHROPIC_BASE_URL"]);\n'
  } > "$tmp/good/crates/p/ok.rs"

  # 0) the COPY is what executes (marker present) — the anti-trap control.
  local out
  if out="$("$tmp/gate-copy.sh" "$tmp/good" 2>&1)"; then
    if printf '%s' "$out" | grep -q 'COPY-EXERCISED'; then
      ok "copy exercises itself — marker present (the original, re-invoked by an absolute path, would not print it)"
    else
      bad "copy control: marker absent — the run did not execute the copy"
    fi
  else
    bad "copy control: expected the copy to PASS the good fixture: $out"
  fi

  # 1) a seeded violation is caught (plan §6.4.1: the gate must be shown to FAIL).
  if out="$("$tmp/gate-copy.sh" "$tmp/bad" 2>&1)"; then
    bad "seeded violation: expected FAIL, got PASS"
  elif printf '%s' "$out" | grep -q 'VIOLATION .*new\.rs'; then
    ok "seeded violation RED — $(printf '%s' "$out" | grep -m1 'VIOLATION')"
  else
    bad "seeded violation: failed for the WRONG reason: $out"
  fi
  # 1b) the read under tests/ must NOT be reported.
  if printf '%s' "$out" | grep -q 'tests/it\.rs'; then
    bad "test-code exclusion: reported a read under tests/"
  else
    ok "test-code exclusion — reads under tests/ are ignored"
  fi

  # 2) keep-listed protocol names + a first_set fallback array stay GREEN.
  if out="$("$tmp/gate-copy.sh" "$tmp/good" 2>&1)"; then
    ok "keep-listed names GREEN — $(printf '%s' "$out" | grep -m1 'anthropic-trace-gate')"
  else
    bad "keep-listed names: expected PASS, got FAIL: $out"
  fi

  # 3) the ratchet: a keep entry that matches nothing FAILS (forced on for a synthetic tree).
  if out="$(ANTHROPIC_TRACE_STALE_CHECK=1 "$tmp/gate-copy.sh" "$tmp/good" 2>&1)"; then
    bad "stale-ratchet: expected FAIL, got PASS"
  elif printf '%s' "$out" | grep -q 'STALE keep entry'; then
    ok "stale-ratchet RED — $(printf '%s' "$out" | grep -m1 'STALE')"
  else
    bad "stale-ratchet: failed for the WRONG reason: $out"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: seeded violation + stale ratchet RED; keep-listed names + tests/ exclusion GREEN; the copy exercises itself."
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
