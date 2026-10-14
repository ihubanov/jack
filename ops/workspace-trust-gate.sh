#!/usr/bin/env bash
# Workspace-trust gate (#188): a live session must NOT report Trusted for a directory that was
# never trusted, and must REFUSE (never hang) when it is untrusted.
#
#   ops/workspace-trust-gate.sh <binary>
#   ops/workspace-trust-gate.sh --self-test
#
# WHY THIS ASKS THE BINARY. `WorkspaceTrust::Untrusted` was the documented default and the shipped
# binary hardcoded `Trusted` at every live path — so a launch in a freshly-cloned, untrusted repo
# read, edited and executed with nothing asked. That survived a fully green pipeline: the unit tests
# pass `Trusted` or construct the enum directly. A gate that cannot go RED is not evidence, so this
# asks the SHIPPED BINARY (`--dump-trust`) and is negative-controlled against the exact regression
# that caused it — hardcoding `Trusted` again.
#
# Three properties, all against the binary:
#   1. a NEVER-trusted directory reports `untrusted`;
#   2. a `-p` run there EXITS NON-ZERO with the named refusal, and does NOT hang on stdin;
#   3. after `--trust-workspace`, the same directory reports `trusted`.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition error.
set -euo pipefail
self_path() {
  local s="$1"
  case "$s" in
    */*) printf '%s/%s\n' "$(cd "$(dirname "$s")" && pwd)" "$(basename "$s")" ;;
    *)   command -v -- "$s" 2>/dev/null || printf '%s\n' "$s" ;;
  esac
}
SELF="$(self_path "$0")"
HERE="$(cd "$(dirname "$SELF")" && pwd)"
refuse() { echo "workspace-trust-gate: $1" >&2; exit 2; }

# gate <bin>
gate() {
  local bin="$1"
  [ -x "$bin" ] || refuse "binary '$bin' not found/executable (pass the path; CI supplies the artifact)"
  local cfg ws; cfg="$(mktemp -d)"; ws="$(mktemp -d)"
  trap 'rm -rf "${cfg:-}" "${ws:-}"' EXIT

  dump() { ( cd "$ws" && JACK_CONFIG_DIR="$cfg" HOME="$cfg" "$bin" --dump-trust 2>/dev/null ); }

  echo "workspace-trust-gate: bin=$bin workspace=$ws"
  local fail=0

  # 1. never trusted -> `untrusted`
  local got; got="$(dump || true)"
  if [ "$got" = "untrusted" ]; then
    echo "  ok:   a never-trusted directory reports 'untrusted'"
  else
    echo "  FAIL: a directory that was NEVER trusted reports '$got' (expected 'untrusted')" >&2
    fail=1
  fi

  # 2. `-p` there refuses: non-zero, the named refusal, and NOT a hang (timeout -> 124 is a hang).
  local err rc
  err="$( cd "$ws" && JACK_CONFIG_DIR="$cfg" HOME="$cfg" timeout 25 "$bin" -p hi 2>&1 )" && rc=0 || rc=$?
  if [ "$rc" -eq 124 ]; then
    echo "  FAIL: '-p' in an untrusted directory HUNG (timed out) instead of refusing" >&2
    fail=1
  elif [ "$rc" -eq 0 ]; then
    echo "  FAIL: '-p' in an untrusted directory SUCCEEDED (exit 0) — it must refuse" >&2
    fail=1
  elif printf '%s' "$err" | grep -qF 'not recorded as trusted'; then
    echo "  ok:   '-p' refused (exit $rc) with the named reason"
  else
    echo "  FAIL: '-p' refused for the WRONG reason: $err" >&2
    fail=1
  fi

  # 3. `--trust-workspace` records it, and it then reports `trusted`
  ( cd "$ws" && JACK_CONFIG_DIR="$cfg" HOME="$cfg" "$bin" --trust-workspace ) >/dev/null 2>&1 || true
  got="$(dump || true)"
  if [ "$got" = "trusted" ]; then
    echo "  ok:   after '--trust-workspace' the directory reports 'trusted'"
  else
    echo "  FAIL: after '--trust-workspace' it reports '$got' (expected 'trusted')" >&2
    fail=1
  fi

  if [ "$fail" -eq 0 ]; then
    echo "workspace-trust-gate: GREEN — untrusted refuses (named, non-hanging); trusting records it."
    return 0
  fi
  echo "workspace-trust-gate: RED — the trust boundary is not enforced." >&2
  return 1
}

do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"WORKSPACE-TRUST-COPY\\n\" >&2"; next } { print }' "$SELF" \
    > "$tmp/ops/workspace-trust-gate.sh"
  chmod +x "$tmp/ops/workspace-trust-gate.sh"
  local GATE="$tmp/ops/workspace-trust-gate.sh"

  # A stand-in that MIRRORS the real semantics (records + reads the config-home), so a green run
  # means the gate really observed all three properties.
  cat > "$tmp/jack-trusts" <<'FAKE'
#!/usr/bin/env bash
rec="${JACK_CONFIG_DIR:-$HOME/.jack}/trusted-workspaces.json"
case "$1" in
  --dump-trust) if [ -f "$rec" ] && grep -qxF "$PWD" "$rec"; then echo trusted; else echo untrusted; fi ;;
  --trust-workspace) mkdir -p "$(dirname "$rec")"; echo "$PWD" >> "$rec"; echo "jack: trusted $PWD" ;;
  -p) if [ -f "$rec" ] && grep -qxF "$PWD" "$rec"; then echo "would run"; else echo "jack: this directory is not recorded as trusted: $PWD" >&2; exit 1; fi ;;
  *) : ;;
esac
FAKE
  chmod +x "$tmp/jack-trusts"
  # The REGRESSION that caused the defect: every live path hardcodes `Trusted`.
  cat > "$tmp/jack-always-trusted" <<'FAKE'
#!/usr/bin/env bash
case "$1" in
  --dump-trust) echo trusted ;;
  --trust-workspace) echo "jack: trusted $PWD" ;;
  -p) echo "would run" ;;
  *) : ;;
esac
FAKE
  chmod +x "$tmp/jack-always-trusted"

  # 1. copy control
  if out="$("$GATE" "$tmp/jack-trusts" 2>&1)"; then
    printf '%s' "$out" | grep -q 'WORKSPACE-TRUST-COPY' \
      && ok "copy control: the run printed the COPY marker (the copy executed, not the original)" \
      || bad "copy control: marker absent"
  else
    bad "copy control: expected GREEN, got: $out"
  fi

  # 2. the mirroring binary -> GREEN
  if out="$("$GATE" "$tmp/jack-trusts" 2>&1)"; then
    ok "GREEN — untrusted refuses (named, non-hanging) and trusting records it"
  else
    bad "expected GREEN, got: $out"
  fi

  # 3. NEGATIVE CONTROL: hardcoding `Trusted` again turns it RED
  if out="$("$GATE" "$tmp/jack-always-trusted" 2>&1)"; then
    bad "hardcoded-Trusted: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'NEVER trusted reports'; then
    ok "RED — hardcoding Trusted caught: $(printf '%s' "$out" | grep -m1 'NEVER trusted reports')"
  else
    bad "hardcoded-Trusted: RED for the WRONG reason: $out"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: an untrusted directory refuses (named, non-hanging) and trusting records it; hardcoding Trusted goes RED; the copy is exercised."
  exit 0
}

case "${1:-}" in
  --self-test) do_self_test ;;
  ""|--help|-h)
    echo "usage: ops/workspace-trust-gate.sh <binary>   (CI supplies the artifact path)" >&2
    echo "       ops/workspace-trust-gate.sh --self-test" >&2
    exit 2 ;;
esac

gate "$1"
