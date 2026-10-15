#!/usr/bin/env bash
# Provider request-deadline gate (#206) — a model call must NEVER hang forever.
#
#   ops/provider-deadline-gate.sh --live <jack-binary>   # the real gate, against a shipped binary
#   ops/provider-deadline-gate.sh --self-test            # prove the gate can go RED (no binary)
#
# WHY. On 2026-10-15 the operator's session HUNG and had to be killed (pid 3017032: state S,
# wchan=futex_do_wait, one ESTABLISHED socket to the gateway's inference port :9510 — blocked
# waiting on the model, while the control plane answered /v1/models 200 at the same moment, #208's
# recorded asymmetry). There was NO timeout on the model call, so an upstream that accepts the
# connection and never answers froze the session indefinitely. This gate asks the SHIPPED BINARY
# the question only the deadline can answer: against a server that accepts and never answers, does
# it FAIL LOUDLY (Jack's own "the model did not respond in N s") — or does it HANG?
#
# A gate only ever seen to pass is a claim (§6.4.1). `--self-test` proves the assertion logic goes
# RED on a non-timing-out answer AND on a hang, and GREEN on the timeout sentence. Assertions are
# on the ERROR / exit code, never merely that the call returned.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition (never a silent pass).
set -euo pipefail
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
ROOT="$(cd "$(dirname "$SELF")/.." && pwd)"
FIXTURE="$ROOT/conformance/fixtures/provider/sse-text-turn.sse"
WALL=30        # hard wall bound: past this the call HUNG — the defect we are gating
DEADLINE=2     # JACK_MODEL_TIMEOUT_SECS the gate sets
SENTINEL="the model did not respond in"

usage() {
  cat >&2 <<EOF
usage: $(basename "$0") --live <jack-binary>   # run the real gate against the binary
       $(basename "$0") --self-test            # prove the gate can go RED (no binary needed)
EOF
  exit 2
}

# evaluate <expect:timeout|ok> <rc> <output>  -> prints a verdict, returns 0 GREEN / 1 RED.
# This is the whole decision; --self-test drives it with synthetic inputs so both branches fire.
evaluate() {
  local expect="$1" rc="$2" out="$3"
  if [ "$expect" = "timeout" ]; then
    # A hang is the defect: the `timeout(1)` wrapper kills at WALL and returns 124.
    if [ "$rc" -eq 124 ]; then
      echo "  RED: the call HUNG (no response within ${WALL}s) — no deadline fired" >&2
      return 1
    fi
    if [ "$rc" -eq 0 ]; then
      echo "  RED: a server that never answers produced exit 0 — read as a normal end-of-turn" >&2
      return 1
    fi
    if ! printf '%s' "$out" | grep -qF -- "$SENTINEL"; then
      echo "  RED: non-zero exit, but the error does not name the deadline" >&2
      echo "       want: \"$SENTINEL\"" >&2
      echo "       got:  $(printf '%s' "$out" | tail -1)" >&2
      return 1
    fi
    echo "  GREEN: the never-started server produced the deadline error, non-zero exit ($rc)"
    return 0
  fi
  # expect == ok (the positive twin)
  if [ "$rc" -eq 0 ]; then
    echo "  GREEN: the answering server completed normally (exit 0)"
    return 0
  fi
  echo "  RED: a server that answers normally did NOT succeed (exit $rc)" >&2
  printf '    got: %s\n' "$(printf '%s' "$out" | tail -1)" >&2
  return 1
}

# A one-connection TCP server written to a temp file. mode=stall accepts and never answers;
# mode=answer serves the canned SSE text turn. Writes its port to the portfile, then serves.
write_server() {
  cat > "$1" <<'PY'
import socket, sys, time
mode, fixture, portfile = sys.argv[1], sys.argv[2], sys.argv[3]
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0)); s.listen(1)
open(portfile, "w").write(str(s.getsockname()[1]))
c, _ = s.accept()
try:
    c.recv(65536)                       # read the request, best-effort
    if mode == "stall":
        time.sleep(60)                  # accept the connection, NEVER answer  <- the #206 shape
    else:
        body = open(fixture, "rb").read()
        head = (b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body))
        c.sendall(head + body)
finally:
    c.close()
PY
}

run_case() {  # <mode> <expect>
  local mode="$1" expect="$2"
  local tmp; tmp="$(mktemp -d)"
  write_server "$tmp/server.py"
  python3 "$tmp/server.py" "$mode" "$FIXTURE" "$tmp/port" & local srv=$!
  local i port=""
  for i in $(seq 1 50); do [ -s "$tmp/port" ] && { port="$(cat "$tmp/port")"; break; }; sleep 0.1; done
  [ -n "$port" ] || { kill "$srv" 2>/dev/null || true; echo "RED: server never reported a port" >&2; return 1; }

  local out rc
  # Run from a throwaway cwd. A #188 build refuses an untrusted workspace before any provider is
  # built, which must not masquerade as the deadline failure this gate measures — so if the first
  # run is refused on trust, retry with the explicit flag. A pre-#188 build has no such gate and
  # the first run already reaches the provider.
  local env_args=(JACK_BASE_URL="http://127.0.0.1:$port" JACK_MODEL="${JACK_MODEL:-probe}"
                  JACK_MODEL_TIMEOUT_SECS="$DEADLINE" JACK_CONFIG_DIR="$tmp/cfg" HOME="$tmp")
  out="$(cd "$tmp" && env "${env_args[@]}" timeout "$WALL" "$BIN" -p "provider-deadline-gate probe" 2>&1)" && rc=0 || rc=$?
  if printf '%s' "$out" | grep -qiF 'trusted'; then
    out="$(cd "$tmp" && env "${env_args[@]}" timeout "$WALL" "$BIN" -p "provider-deadline-gate probe" --trust-workspace 2>&1)" && rc=0 || rc=$?
  fi
  kill "$srv" 2>/dev/null || true
  rm -rf "$tmp"

  echo "  case: server=$mode want=$expect rc=$rc"
  evaluate "$expect" "$rc" "$out"
}

do_self_test() {
  local fails=0
  check() {  # <label> <want:GREEN|RED> <expect> <rc> <out>
    local label="$1" want="$2" got
    if evaluate "$3" "$4" "$5" >/dev/null 2>&1; then got=GREEN; else got=RED; fi
    if [ "$got" = "$want" ]; then echo "  ok:   $label ($got)"; else echo "  FAIL: $label — want $want, got $got" >&2; fails=$((fails + 1)); fi
  }
  echo "provider-deadline-gate --self-test (the decision must be able to go RED):"
  # The defect: a non-answering server read as a clean exit.
  check "never-answered server read as exit 0" RED timeout 0 "jack said: hi"
  # The defect: a HANG (the timeout wrapper kills it).
  check "never-answered server HANGS (rc 124)" RED timeout 124 ""
  # The fix: the deadline fires, non-zero, in Jack's own voice.
  check "deadline error present, non-zero exit" GREEN timeout 1 "error: provider: the model did not respond in 2s — the gateway accepted the connection but sent no response"
  # The positive twin still succeeds.
  check "answering server succeeds" GREEN ok 0 ""
  # ... and a different failure must NOT be scored as the timeout.
  check "an unrelated error is not the deadline" RED timeout 1 "error: provider: provider transport error: connection refused"
  # ... and a positive twin that fails must go RED.
  check "answering server failing must be RED" RED ok 1 "boom"
  if [ "$fails" -eq 0 ]; then echo "provider-deadline-gate: self-test PASS — RED is reachable on both defects."; return 0; fi
  echo "provider-deadline-gate: self-test FAIL — $fails check(s) failed." >&2
  return 1
}

case "${1:-}" in
  --self-test) do_self_test ;;
  --live)
    BIN="${2:-}"; [ -n "$BIN" ] && [ -x "$BIN" ] || { echo "provider-deadline-gate: --live needs an executable binary" >&2; exit 2; }
    [ -r "$FIXTURE" ] || { echo "provider-deadline-gate: fixture missing: $FIXTURE" >&2; exit 2; }
    echo "provider-deadline-gate --live bin=$BIN deadline=${DEADLINE}s wall=${WALL}s"
    fails=0
    run_case stall  timeout || fails=$((fails + 1))
    run_case answer ok      || fails=$((fails + 1))
    [ "$fails" -eq 0 ] && { echo "provider-deadline-gate: GREEN."; exit 0; }
    echo "provider-deadline-gate: RED — the model call did not honour the deadline." >&2
    exit 1 ;;
  *) usage ;;
esac
