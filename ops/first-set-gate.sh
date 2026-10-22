#!/usr/bin/env bash
# first-set gate (#127, required items 1–3) — the RUNTIME resolution gate.
#
#   ops/first-set-gate.sh [--live]     dead-port probes against the REAL `jack` binary
#   ops/first-set-gate.sh --self-test  prove the probes FAIL on a wrong binary (harness control)
#
# WHY THIS EXISTS. `jack_config::first_set` resolves Jack's own env names (plan §4.4). The static
# half — "no direct vendor env read in non-test src" — is enforced by `ops/anthropic-trace-gate.sh`
# (#130). THIS script covers the runtime half: does the shipped binary, given only `JACK_BASE_URL`,
# actually target it — and NOT a legacy vendor name? A gate only seen to pass is a claim (plan
# §6.4.1), so every probe below must be shown FAILING first (see --self-test and the MR evidence).
#
# HOW. No gateway is needed. Point the resolved base URL at a dead port; the real transport fails
# and its error NAMES the URL, so the observed port proves which name the binary resolved.
#   (1) only JACK_BASE_URL         → the name is targeted;
#   (2) only ANTHROPIC_BASE_URL    → NOT resolved (#153 class 2 removed the legacy fallback); the
#                                    binary reports "no base URL set" and names NEITHER port;
#   (3) both, JACK wins            → the failure control: if the binary ignored JACK, it would name
#                                    the ANTHROPIC port instead, and probe 3 forbids it;
#   (4) none set                   → the unset error names JACK_BASE_URL.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

# $1 label, $2 required substring, $3 forbidden substring ("" = skip), $4.. = `env` args
probe() {
  local label="$1" want="$2" forbid="$3"; shift 3
  local out rc
  out="$(env "$@" JACK_CONFIG_DIR="${SCRATCH:-}" "$BIN" -p first-set-gate-probe 2>&1)" && rc=0 || rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "  FAIL: $label — expected a transport failure, got exit 0" >&2
    return 1
  fi
  if ! printf '%s' "$out" | grep -qF -- "$want"; then
    echo "  FAIL: $label — error did not name '$want'" >&2
    printf '    got: %s\n' "$(printf '%s' "$out" | tail -1)" >&2
    return 1
  fi
  if [ -n "$forbid" ] && printf '%s' "$out" | grep -qF -- "$forbid"; then
    echo "  FAIL: $label — error named '$forbid', which must NOT be the resolved URL" >&2
    return 1
  fi
  echo "  ok:   $label"
}

run_live() {
  BIN="${JACK_BIN:-$ROOT/target/debug/jack}"
  if [ ! -x "$BIN" ]; then
    echo "first-set gate: no live binary at $BIN (build: cargo +1.96.1 build -p jack-cli --features live-transport)" >&2
    return 2
  fi
  echo "first-set gate --live ($BIN): dead-port resolution probes (no gateway needed)"
  # #188: a live `-p` turn in an untrusted directory is REFUSED before any provider is built, so
  # these probes would see the trust refusal instead of the resolution error they measure. Opt in
  # the way a user does — a scratch config home and record this cwd in it. No bypass: the probes
  # still drive the shipped binary's real `-p` path.
  SCRATCH="$(mktemp -d)"; trap 'rm -rf "${SCRATCH:-}"' EXIT
  JACK_CONFIG_DIR="$SCRATCH" HOME="$SCRATCH" "$BIN" --trust-workspace >/dev/null 2>&1 || true
  local fails=0
  # The MODEL is held constant across every probe (#193). This gate measures ONE axis — which
  # environment variable supplies the base URL — and #193 added an earlier refusal for an unset
  # model, which fires as soon as a base URL resolves. Leaving the model unset made probes 1 and 3
  # report "no model set" instead of naming the dead port, so the gate was measuring the refusal
  # order rather than endpoint resolution. A probe that does not hold its other inputs constant
  # stops testing what it is named after. The value is never requested: every port below is dead.
  local M=JACK_MODEL=first-set-gate-probe-model
  probe "only JACK_BASE_URL → targets it" \
    ":53991/v1/messages" "" \
    -u ANTHROPIC_BASE_URL -u CLAUDE_BASE_URL "$M" JACK_BASE_URL=http://127.0.0.1:53991 || fails=$((fails+1))
  probe "only ANTHROPIC_BASE_URL → NOT resolved (legacy removed)" \
    "no base URL set" ":53992/" \
    -u JACK_BASE_URL -u CLAUDE_BASE_URL "$M" ANTHROPIC_BASE_URL=http://127.0.0.1:53992 || fails=$((fails+1))
  probe "JACK_BASE_URL wins over ANTHROPIC_BASE_URL" \
    ":53993/v1/messages" ":53994/" \
    -u CLAUDE_BASE_URL "$M" JACK_BASE_URL=http://127.0.0.1:53993 ANTHROPIC_BASE_URL=http://127.0.0.1:53994 || fails=$((fails+1))
  probe "none set → names JACK_BASE_URL" \
    "no base URL set" "" \
    -u JACK_BASE_URL -u CLAUDE_BASE_URL -u ANTHROPIC_BASE_URL "$M" || fails=$((fails+1))
  [ "$fails" -eq 0 ] || return 1
  echo "first-set gate --live: all probes ok."
}

case "${1:-}" in
  --self-test)
    # HARNESS CONTROL: the probes must FIRE on a wrong binary, or a PASS on the real one proves
    # nothing. Two stubs: one that exits 0 (no failure at all), one that reproduces the PRE-#127
    # behaviour (vendor-only — ignores JACK_BASE_URL). Both are fed to the SAME probe harness.
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    ok()  { echo "  ok:   $1"; }
    bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }
    fails=0

    printf '#!/bin/sh\necho "error: unsupported by provider: ANTHROPIC_BASE_URL is not set" >&2\nexit 1\n' > "$tmp/pre127"
    chmod +x "$tmp/pre127"
    printf '#!/bin/sh\nexit 0\n' > "$tmp/always-ok"
    chmod +x "$tmp/always-ok"

    # The pre-#127 binary must make probe 1 (only JACK_BASE_URL) and probe 3 (JACK wins) FAIL.
    if out="$(JACK_BIN="$tmp/pre127" run_live 2>&1)"; then
      bad "pre-#127 stub: expected the live gate to FAIL, got PASS"
    elif printf '%s' "$out" | grep -q 'FAIL: only JACK_BASE_URL'; then
      ok "harness fires — pre-#127 stub fails 'only JACK_BASE_URL' ($(printf '%s' "$out" | grep -m1 'FAIL: only JACK_BASE_URL'))"
    else
      bad "pre-#127 stub: failed for the WRONG reason: $out"
    fi
    if printf '%s' "$out" | grep -q 'FAIL: JACK_BASE_URL wins'; then
      ok "harness fires — the JACK-wins failure control trips on the stub"
    else
      bad "the 'JACK wins' control did not trip on the pre-#127 stub"
    fi

    # A binary that never fails must trip the "expected a transport failure, got exit 0" branch.
    if out="$(JACK_BIN="$tmp/always-ok" run_live 2>&1)"; then
      bad "always-ok stub: expected FAIL, got PASS"
    elif printf '%s' "$out" | grep -q 'got exit 0'; then
      ok "harness fires — an always-succeeding binary is caught"
    else
      bad "always-ok stub: failed for the WRONG reason: $out"
    fi

    # Probe 3 has TWO failure branches and the pre-#127 stub above only reaches the first: it names
    # neither port, so it reds on "error did not name" and never exercises the forbid check. The
    # fixture greps only the label prefix, so deleting the forbid branch leaves the suite green.
    # This stub resolves JACK correctly AND still echoes the ANTHROPIC URL — the shape the forbid
    # branch exists for — so probe 3 reaches that branch and only that branch.
    cat > "$tmp/names-both" <<'STUB'
#!/bin/sh
if [ -n "${JACK_BASE_URL:-}" ] && [ -n "${ANTHROPIC_BASE_URL:-}" ]; then
  echo "transport error: ${JACK_BASE_URL}/v1/messages (also saw ${ANTHROPIC_BASE_URL}/v1/messages)" >&2
elif [ -n "${JACK_BASE_URL:-}" ]; then
  echo "transport error: ${JACK_BASE_URL}/v1/messages" >&2
else
  echo "error: no base URL set" >&2
fi
exit 1
STUB
    chmod +x "$tmp/names-both"
    if out="$(JACK_BIN="$tmp/names-both" run_live 2>&1)"; then
      bad "names-both stub: expected FAIL, got PASS"
    elif ! printf '%s' "$out" | grep -qF "error named ':53994/', which must NOT be the resolved URL"; then
      bad "names-both stub: probe 3 did not trip the forbid branch: $out"
    elif printf '%s' "$out" | grep -qF "error did not name"; then
      bad "names-both stub: probe 3 failed for the WRONG reason (want-check rotted): $out"
    else
      ok "harness fires — a JACK-resolving binary that still names the vendor URL trips the forbid branch"
    fi

    [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1; }
    echo "SELF-TEST PASS: the probes fire on a pre-#127 binary and on an always-succeeding one."
    exit 0
    ;;
  --live|"")
    run_live
    ;;
  --help|-h)
    echo "usage: ops/first-set-gate.sh [--live]     dead-port resolution probes vs the real binary" >&2
    echo "       ops/first-set-gate.sh --self-test  prove the probes FIRE on a wrong binary" >&2
    exit 2
    ;;
  *)
    echo "first-set-gate: unknown argument '$1'" >&2; exit 2
    ;;
esac
