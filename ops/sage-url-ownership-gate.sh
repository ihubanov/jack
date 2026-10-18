#!/usr/bin/env bash
# sage-url-ownership gate (#207). The SOCKET-level gate for "Jack reads another tool's brain".
#
#   ops/sage-url-ownership-gate.sh            # the three cases below against $JACK_BIN
#   ops/sage-url-ownership-gate.sh --self-test # prove every case FAILS on a wrong binary
#   ops/sage-url-ownership-gate.sh --static    # the source-level half only
#
# WHY THIS EXISTS. claude-local's `.env.profile` exports `SAGE_API_URL=http://127.0.0.1:8099` — its
# OWN node — into the environment of every claude-local session. Jack's `SageSurface::from_env`
# used the live wire whenever `SAGE_API_URL` was set, and started its OWN node ONLY in the else
# branch, so the #147 sentinel/ownership check applied only when the variable was UNSET: the
# dangerous path skipped the guard. Proven by `strace -f -e trace=connect`: the only connect went
# to the foreign node and Jack answered from the fleet's board. This is #153 class 2 — a name
# another vendor owns letting another vendor's profile silently reconfigure Jack.
#
# THE FIX (both parts) IS ASSERTED HERE:
#   1. Jack reads only `JACK_SAGE_URL` (routed through `jack_config::env_first_set`); `SAGE_API_URL`
#      is never read. -> CASE A asserts on the SOCKET: with `SAGE_API_URL` set to a FOREIGN address,
#      the binary must NOT connect to it. (An output-only assertion is exactly what let this hide:
#      a foreign board looks like a perfectly valid board.)
#   2. The ownership check runs on EVERY path, including the explicit opt-in. -> CASE B: with
#      `JACK_SAGE_URL` set to a node Jack does NOT own, the binary must exit NON-ZERO and NAME the
#      address it declined. -> CASE C: unset keeps working and starts Jack's OWN node (observed
#      DURING the run, #218: the node is torn down — sentinel and all — when the last attacher exits).
#
# ADDRESSES. Every foreign address is a DOCUMENTATION range (RFC 5737): 192.0.2.0/24,
# 198.51.100.0/24, 203.0.113.0/24. NEVER the operator's real node. The port is only a port.
#
# A GATE ONLY SEEN TO PASS IS A CLAIM (plan §6.4.1): run `--self-test` first — it feeds a stub that
# DOES connect and does NOT refuse, and requires CASE A/B to go RED.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

# RFC 5737 documentation ranges only — never the operator's node.
CASE_A_FOREIGN="http://203.0.113.7:8099"    # SAGE_API_URL -> must be IGNORED (no connect)
CASE_B_FOREIGN="http://198.51.100.9:8099"   # JACK_SAGE_URL -> must be REFUSED, named
CASE_C_FOREIGN="http://192.0.2.11:8099"     # never configured; a stray connect would be a defect
TIMEOUT="${JACK_GATE_TIMEOUT:-20}"

# ------------------------------------------------------------------------------------------------
# The source-level half. The runtime gate below proves the SHIPPED binary; this proves the SOURCE
# has no direct `env::var("SAGE_API_URL")` read in non-test code — the hole `ops/first-set-gate.sh`
# / `ops/anthropic-trace-gate.sh` rule A could not see, because their "vendor name" model is
# hardcoded to the two Anthropic-family prefixes and `SAGE_API_URL` is owned by claude-local, not
# Anthropic. See the MR: that is a gate with a hole in it, closed here for this name.
run_static() {
  local scan="${1:-$ROOT}"
  # (env::var|env::var_os|option_env!)("SAGE_API_URL")
  local re='(env::var(_os)?|option_env!)[[:space:]]*\([[:space:]]*"SAGE_API_URL"'
  local v=0 f
  while IFS= read -r f; do
    case "$f" in */tests/*) continue ;; esac
    if grep -nE -- "$re" "$f" >/dev/null 2>&1; then
      printf 'VIOLATION %s: direct env read of SAGE_API_URL\n' "$f" >&2
      grep -nE -- "$re" "$f" >&2 || true
      v=$((v + 1))
    fi
  done < <(find "$scan" \
             \( -type d \( -name .git -o -name target -o -name node_modules \) \) -prune -o \
             -type f -name '*.rs' -print 2>/dev/null)
  if [ "$v" -ne 0 ]; then
    echo "sage-url-ownership-gate: STATIC FAIL — $v non-test Rust source file(s) read SAGE_API_URL" >&2
    return 1
  fi
  echo "ok:   static — no non-test Rust source reads SAGE_API_URL as its own config"
  return 0
}

# A scratch config home with a readable 32-byte agent key, so a PRE-#207 binary can build the live
# transport and actually attempt the connect (without a key it fails before ever connecting — which
# would make CASE A pass vacuously).
make_scratch() {
  local s
  s="$(mktemp -d)"
  mkdir -p "$s/.sage-beast"
  head -c 32 /dev/zero > "$s/.sage-beast/beast-agent.key"
  printf '%s' "$s"
}

# strace one invocation under a clean `env -i`. $1 trace file, $2 scratch HOME/config-dir, then the
# FULL command (`VAR=val ... BIN args...`) — env assignments must precede the binary. HOME is the
# scratch (nothing under a real home is touched).
trace_run() {
  local trace="$1" scratch="$2"; shift 2
  timeout "$TIMEOUT" strace -f -e trace=connect -o "$trace" \
    env -i PATH=/usr/bin:/bin HOME="$scratch" JACK_CONFIG_DIR="$scratch" "$@" >/dev/null 2>&1 || true
}

# Did the trace connect to $1 (a documentation-range address)?
trace_contains_addr() {
  grep -qF -- "$1" "${2:-}" 2>/dev/null
}

# The CASE C verdict for a sentinel path ($1): OK / NONE / DEAD / NOANSWER / FOREIGN / LIVEPORT.
# Read as a standalone helper so CASE C can poll it WHILE jack runs (#218): the sentinel is gone
# once the last attacher exits, so the ownership proof must be evaluated on the live node.
case_c_verdict() {
  python3 - "$1" <<'PY'
import json, os, socket, sys, time
p = sys.argv[1]
try:
    d = json.load(open(p))
except Exception as e:
    print(f"NONE no sentinel at {p}: {e}"); sys.exit(0)
addr = d.get("addr", ""); pid = d.get("pid")
host, _, port = addr.rpartition(":")
LIVE = {"8099", "26656", "26657", "8443", "8444"}
def alive(pid):
    return pid is not None and os.path.exists(f"/proc/{pid}")
def answers(host, port, budget=15.0):
    # POLL, do not probe once. The node writes its sentinel BEFORE it finishes binding, so a
    # single 0.5s attempt races node startup and reports NOANSWER on a node that is merely slow.
    # Observed on MR !354 (a TUI-only diff that touches no SAGE code): alive(pid) passed and this
    # returned False, failing a blocking gate for a reason unrelated to the change under test.
    deadline = time.monotonic() + budget
    while True:
        try:
            socket.create_connection((host, int(port)), timeout=0.5).close(); return True
        except Exception:
            if time.monotonic() >= deadline:
                return False
            time.sleep(0.25)
if host != "127.0.0.1":
    print(f"FOREIGN addr={addr}"); sys.exit(0)
if port in LIVE:
    print(f"LIVEPORT addr={addr}"); sys.exit(0)
if not alive(pid):
    print(f"DEAD pid={pid} addr={addr}"); sys.exit(0)
if not answers(host, port):
    print(f"NOANSWER addr={addr}"); sys.exit(0)
print(f"OK pid={pid} addr={addr}")
PY
}

# ------------------------------------------------------------------------------------------------
# run_gate <bin> <sage_bin|"">
run_gate() {
  local bin="$1" sage_bin="$2" fails=0 scratch trace out rc
  echo "sage-url-ownership gate — $bin"

  # ---- CASE A: SAGE_API_URL must be IGNORED (no connect to the foreign address). ---------------
  scratch="$(make_scratch)"; trace="$(mktemp)"
  trace_run "$trace" "$scratch" \
    SAGE_API_URL="$CASE_A_FOREIGN" JACK_SAGE_BIN=/nonexistent-sage-gui \
    "$bin" --dump-tasks
  if trace_contains_addr "203.0.113.7" "$trace"; then
    echo "  FAIL: CASE A — the binary CONNECTED to the foreign SAGE_API_URL $CASE_A_FOREIGN" >&2
    echo "        (SAGE_API_URL must be IGNORED; the ONLY connect seen was to the foreign node)" >&2
    sed -n 's/^/        /p' "$trace" >&2
    fails=$((fails + 1))
  else
    echo "  ok:   CASE A — SAGE_API_URL=$CASE_A_FOREIGN ignored; no connect to the foreign address"
  fi
  rm -rf "$scratch" "$trace"

  # ---- CASE B: JACK_SAGE_URL to a node Jack does NOT own -> non-zero exit, address NAMED. ------
  scratch="$(make_scratch)"
  out="$(timeout "$TIMEOUT" env -i PATH=/usr/bin:/bin HOME="$scratch" \
           JACK_SAGE_URL="$CASE_B_FOREIGN" JACK_CONFIG_DIR="$scratch" \
           JACK_SAGE_BIN=/nonexistent-sage-gui "$bin" --dump-tasks 2>&1)"; rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "  FAIL: CASE B — expected a NON-ZERO exit for an unowned JACK_SAGE_URL, got 0" >&2
    printf '        got: %s\n' "$(printf '%s' "$out" | tail -1)" >&2
    fails=$((fails + 1))
  elif ! printf '%s' "$out" | grep -qF -- "198.51.100.9"; then
    echo "  FAIL: CASE B — exit $rc, but the message did NOT name the declined address" >&2
    printf '        got: %s\n' "$(printf '%s' "$out" | tail -1)" >&2
    fails=$((fails + 1))
  else
    echo "  ok:   CASE B — unowned JACK_SAGE_URL refused (exit $rc) and named $CASE_B_FOREIGN"
  fi
  rm -rf "$scratch"

  # ---- CASE C: unset -> Jack starts its OWN node (never the foreign address). ------------------
  # NOT under strace: strace -f lingers on the detached node child and `timeout` then kills the
  # whole group, which would both hide the persistent node and make "did it start?" untestable.
  #
  # #218: Jack now TEARS ITS NODE DOWN when it exits, so its sentinel is only observable WHILE jack
  # runs. Run the binary in the BACKGROUND and poll the sentinel, keeping the verdict seen while
  # jack was still alive; the recorded address must be loopback on a port that is NOT one the
  # operator's live node holds, it must ANSWER, and the recorded pid must be alive AT THAT INSTANT —
  # a bare sentinel file written BEFORE readiness would be a vacuous pass (the #185/#193 shape).
  # (A pre-#218 binary leaves the sentinel behind, so a final post-exit read still reads OK there.)
  scratch="$(make_scratch)"
  local verdict="" info="" jpid
  timeout "$TIMEOUT" env -i PATH=/usr/bin:/bin HOME="$scratch" JACK_CONFIG_DIR="$scratch" \
    JACK_SAGE_BIN="$sage_bin" "$bin" --dump-tasks >/dev/null 2>&1 &
  jpid=$!
  while kill -0 "$jpid" 2>/dev/null; do
    verdict="$(case_c_verdict "$scratch/sage/jack-node.json")"
    case "$verdict" in
      OK\ *) break ;;
      NONE*) ;; # not yet written (or already gone) — keep polling
      *)     info="$verdict" ;; # DEAD/NOANSWER/FOREIGN/LIVEPORT seen live — remember it
    esac
    sleep 0.2
  done
  # Pick the most INFORMATIVE verdict. An OK seen live wins. Failing that, prefer a live
  # non-NONE verdict — a post-exit re-read would return NONE (the #218 node is torn down) and
  # MASK what was actually observed while jack ran, turning "NOANSWER during the run" into the
  # misleading "no sentinel was ever seen". Only if the sentinel was NEVER observed while jack
  # ran do we take one post-exit reading (a pre-#218 binary leaves its sentinel behind → OK).
  if printf '%s' "$verdict" | grep -q '^OK '; then
    : # caught live — keep it
  elif [ -n "$info" ]; then
    verdict="$info"
  else
    verdict="$(case_c_verdict "$scratch/sage/jack-node.json")"
  fi
  wait "$jpid" 2>/dev/null || true

  case "$verdict" in
    OK\ *)
      echo "  ok:   CASE C — unset starts Jack's OWN node (${verdict#OK })"
      # Best-effort cleanup of the node WE started (its pid is in the sentinel); never the live
      # node. Post-#218 jack has already torn its node down by the time it exits, so this is a no-op
      # there — kept for a pre-#218 binary, which leaves an orphan behind. Terminate, then FORCE: a
      # detached `sage-gui serve` can ignore SIGTERM, and a Jack node that outlives its probe once
      # wedged the fleet's probe lock when it inherited the probe's fd (2026-10-14). Never leave one.
      local npid; npid="$(printf '%s' "${verdict#OK }" | sed -n 's/^pid=\([0-9]*\).*/\1/p')"
      if [ -n "$npid" ]; then
        kill "$npid" 2>/dev/null
        for _ in 1 2 3 4 5; do kill -0 "$npid" 2>/dev/null || break; sleep 0.3; done
        kill -0 "$npid" 2>/dev/null && kill -9 "$npid" 2>/dev/null
        echo "        (stopped our node pid $npid, if still up)"
      fi
      ;;
    NONE*)
      if [ -n "$sage_bin" ] && [ -x "$sage_bin" ]; then
        echo "  FAIL: CASE C — no live node sentinel was observed WHILE jack ran (own node did not start)" >&2
        fails=$((fails + 1))
      else
        echo "  NOTE: CASE C own-node-start NOT COVERED here — no sage-gui supplied: ${verdict#NONE }" >&2
        echo "        (set JACK_SAGE_BIN, or run the artifact/CI job that bundles it). Not a pass." >&2
      fi
      ;;
    *)
      echo "  FAIL: CASE C — $verdict" >&2
      fails=$((fails + 1))
      ;;
  esac
  rm -rf "$scratch"

  [ "$fails" -eq 0 ] || return 1
  echo "sage-url-ownership gate: all cases ok."
}

# Resolve a sage-gui beside the binary if one was not named.
resolve_sage_bin() {
  local bin="$1"
  if [ -n "${JACK_SAGE_BIN:-}" ] && [ -x "${JACK_SAGE_BIN}" ]; then
    printf '%s' "$JACK_SAGE_BIN"; return
  fi
  local beside; beside="$(dirname "$bin")/sage-gui"
  if [ -x "$beside" ]; then printf '%s' "$beside"; return; fi
  command -v sage-gui 2>/dev/null || printf '%s' ""
}

run_live() {
  local bin="${JACK_BIN:-$ROOT/target/debug/jack}"
  if [ ! -x "$bin" ]; then
    echo "sage-url-ownership gate: no binary at $bin (set JACK_BIN; build or install the artifact)" >&2
    return 2
  fi
  local sage_bin; sage_bin="$(resolve_sage_bin "$bin")"
  run_static "$ROOT" || return 1
  run_gate "$bin" "$sage_bin"
}

# ------------------------------------------------------------------------------------------------
do_self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # A BAD stub: CASTS the bug — it connects to whatever SAGE_API_URL/JACK_SAGE_URL names, and it
  # never refuses (exits 0). CASE A must go RED (it connected) and CASE B must go RED (no refusal).
  cat > "$tmp/bad" <<'PY'
#!/usr/bin/env python3
import os, socket, sys, urllib.parse
u = os.environ.get("JACK_SAGE_URL") or os.environ.get("SAGE_API_URL")
if u:
    p = urllib.parse.urlsplit(u)
    try:
        s = socket.create_connection((p.hostname, p.port or 80), timeout=3); s.close()
    except Exception:
        pass
print("board"); sys.exit(0)
PY
  chmod +x "$tmp/bad"

  # A GOOD stub: does NOT connect, and REFUSES an unowned JACK_SAGE_URL by NAMING it.
  cat > "$tmp/good" <<'PY'
#!/usr/bin/env python3
import os, sys
u = os.environ.get("JACK_SAGE_URL")
if u:
    print(f"refusing SAGE node at {u}: it is not provably Jack's own", file=sys.stderr)
    sys.exit(2)
print("SAGE board: no tasks"); sys.exit(0)
PY
  chmod +x "$tmp/good"

  # CASE A + CASE B must go RED on the bad stub.
  local out
  out="$(run_gate "$tmp/bad" "" 2>&1)"; local rc=$?
  if [ "$rc" -eq 0 ]; then
    bad "bad stub: expected the gate to FAIL, got PASS"
  elif printf '%s' "$out" | grep -q 'FAIL: CASE A'; then
    ok "harness fires — bad stub fails CASE A (connected to the foreign address)"
  else
    bad "bad stub: failed for the WRONG reason: $out"
  fi
  if printf '%s' "$out" | grep -q 'FAIL: CASE B'; then
    ok "harness fires — bad stub fails CASE B (no refusal)"
  else
    bad "the CASE B refusal control did not trip on the bad stub"
  fi

  # The good stub must PASS cases A+B (case C is not covered without sage-gui, loudly).
  if out="$(run_gate "$tmp/good" "" 2>&1)"; then
    ok "good stub GREEN — $(printf '%s' "$out" | tail -1)"
  else
    bad "good stub: expected PASS, got FAIL: $out"
  fi

  # The static check must FIRE on a seeded read.
  mkdir -p "$tmp/seed/crates/p"
  printf 'let _ = std::env::var("SAGE_API_URL").unwrap();\n' > "$tmp/seed/crates/p/leak.rs"
  if out="$(run_static "$tmp/seed" 2>&1)"; then
    bad "static seed: expected FAIL on a direct SAGE_API_URL read, got PASS"
  elif printf '%s' "$out" | grep -q 'VIOLATION'; then
    ok "harness fires — a direct SAGE_API_URL read is caught by the static half"
  else
    bad "static seed: failed for the WRONG reason: $out"
  fi
  # ...and must NOT fire on a `JACK_SAGE_URL` read (Jack's own name is fine).
  mkdir -p "$tmp/clean/crates/p"
  printf 'let _ = jack_config::env_first_set(jack_config::SAGE_URL_KEYS);\n' \
    > "$tmp/clean/crates/p/ok.rs"
  if run_static "$tmp/clean" >/dev/null 2>&1; then
    ok "static: a JACK_SAGE_URL chain read stays GREEN"
  else
    bad "static: flagged a legitimate jack_config chain read"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: CASE A (no foreign connect) and CASE B (named refusal) go RED on a buggy stub; the static half fires on a seeded SAGE_API_URL read and stays green on Jack's own name."
  exit 0
}

case "${1:-}" in
  --self-test) do_self_test ;;
  --static)    run_static "$ROOT" ;;
  --help|-h)
    echo "usage: ops/sage-url-ownership-gate.sh            # socket cases A/B/C vs \$JACK_BIN" >&2
    echo "       ops/sage-url-ownership-gate.sh --self-test # prove the cases FAIL on a wrong binary" >&2
    echo "       ops/sage-url-ownership-gate.sh --static    # the source-level half only" >&2
    exit 2
    ;;
  "")          run_live ;;
  *)           echo "sage-url-ownership-gate: unknown argument '$1'" >&2; exit 2 ;;
esac
