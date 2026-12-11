#!/usr/bin/env bash
# macOS bundle SESSION smoke (#357, final step) — one agent turn through the installed darwin
# artifact, which starts Jack's OWN SAGE node and answers a `sage_recall` call through it.
#
# Why this exists, and why it is not `scripts/bundle-smoke-darwin.sh` widened:
#   * `bundle-smoke-darwin.sh` proves the ARTIFACT (Mach-O, installs from itself, `--version`,
#     the shipped pin check). It never runs a turn, so it cannot see the three things the
#     operator's acceptance names: a turn, Jack's own node, and recall.
#   * `scripts/bundle-session-smoke.sh` proves all three on Linux, but it is host-bound: it reads
#     `/proc/net/tcp` for its 8791 preflight (no procfs on darwin) and bounds every shipped-binary
#     invocation with coreutils `timeout` (absent on macOS — job 112471, rc=127). It also asserts
#     the hunch/judge shape, and the darwin artifact is deliberately judge-less (install.sh refuses
#     python3 < 3.10, and macOS system python3 is 3.9 — #269 A2).
#
# What this asserts, in the order a failure would surface:
#   1. SHAPE — the artifact is the step-1 darwin bundle (jack + sage-gui + lock + pin check; no
#      hunch.pyz, no bundle.lock), installs under `env -i` with its OWN installer, and both binaries
#      are Mach-O arm64.
#   2. SESSION — the installed `jack --print` runs ONE turn against a loopback model stub that asks
#      for `sage_recall`. During that turn Jack's node sentinel appears under its own config home
#      (the node was started by the first attach), the `sage_recall` tool call is DISPATCHED, and
#      its result is not a transport error (an empty brain answering "no memories matched" is a
#      PASS — a payload-shape assertion would red on a good install). After the last attacher
#      exits, the sentinel is gone: the node was torn down with the turn, not leaked.
#
# The judge is absent BY DESIGN and its absence is not a hole here: every judge failure returns
# `None` and the turn path treats that as "don't act" (jack-dynmem/src/judge.rs:18-20). This smoke
# asserts the turn, not a judge verdict.
#
# Hermetic: every run gets a fresh HOME/config/TMPDIR under one mktemp sandbox; nothing reads or
# writes the caller's Jack state. The node's port is whatever Jack allocates (recorded in its own
# sentinel), so no port is hardcoded and nothing on the runner's 8791 is touched.
#
# Usage:
#   scripts/bundle-darwin-session-smoke.sh <artifact.tar.gz> [--keep]
#   scripts/bundle-darwin-session-smoke.sh --self-test      # fabricated shapes; no bundle, no run
# Env: JACK_BUNDLE_ARTIFACT instead of the positional argument.
# Exit: 0 PASS, 1 FAIL (named arm), 2 usage, 3 PREFLIGHT REFUSED, 4 ARM REFUSED.
#
# Token vocabulary is shared with scripts/bundle-session-smoke.sh so one CI classifier serves both:
#   SMOKE PREFLIGHT REFUSED <reason>   before any arm — environment/invocation, no verdict (rc 3)
#   SMOKE ARM <n> FAIL <text>          arm n ran and its assertion did not hold — PRODUCT (rc 1)
#   SMOKE ARM <n> REFUSED <reason>     arm n never ran — host declined it (rc 4)
#   SMOKE ARM <n> PASS                 per-arm progress
#   SMOKE PASS                         terminal success

set -euo pipefail

PROG=bundle-darwin-session-smoke
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }

TOKEN_LOG="${SMOKE_TOKEN_LOG:-${CI_PROJECT_DIR:-/tmp}/smoke-tokens.log}"
tok() {
    local line="SMOKE $*"
    { printf '%s\n' "$line" >>"$TOKEN_LOG"; } 2>/dev/null || true
    printf '%s\n' "$line" >&2
}
if ! : >"$TOKEN_LOG" 2>/dev/null; then
    printf 'SMOKE PREFLIGHT REFUSED token log not writable: %s\n' "$TOKEN_LOG" >&2
    exit 3
fi

ARM=0
start_arm() { ARM=$1; }
pass_arm() { tok "ARM $ARM PASS"; }
die() { tok "ARM $ARM FAIL $1"; exit "${2:-1}"; }
pre_refuse() { tok "PREFLIGHT REFUSED $1"; exit "${2:-3}"; }
refuse() { tok "ARM $ARM REFUSED $1"; exit "${2:-4}"; }

usage() { sed -n '/^set -euo pipefail$/q;2,$p' "$0" | sed 's/^# \{0,1\}//'; }

# sh/tar/install/mktemp/file/python3 live in these. Stated, never inherited: the smoke runs the
# product under `env -i`, and an inherited PATH would make a green depend on the runner's shell.
MIN_PATH="/usr/local/bin:/usr/bin:/bin"

# ---------------------------------------------------------------------------------------------
# portable helpers
# ---------------------------------------------------------------------------------------------

# bounded <secs> <cmd...> — a portable `timeout` for hosts that ship none. The watchdog polls once
# a second and exits when the child dies, so it never orphans a `sleep` that would hold the job open
# after cargo/jack already returned (the failure mode measured in job 112498). On expiry it kills
# the child with -9 and returns 137, the same code a `timeout --kill` run reports.
bounded() {
    local bound="$1"
    shift
    "$@" &
    local child=$! wd
    (
        i=0
        while kill -0 "$child" 2>/dev/null; do
            i=$((i + 1))
            if [ "$i" -ge "$bound" ]; then
                kill -9 "$child" 2>/dev/null
                exit 1
            fi
            sleep 1
        done
    ) &
    wd=$!
    # ONE wait, captured: a second `wait` on the same pid would re-report a cached status, and a
    # bare `wait` under `set -e` would abort the arm that was about to report its own result.
    local rc=0
    wait "$child" || rc=$?
    kill "$wd" 2>/dev/null || true
    wait "$wd" 2>/dev/null || true
    return "$rc"
}

# listen_ports — the ports in LISTEN state, one per line, sorted. macOS ships `lsof` in /usr/sbin,
# which MIN_PATH does not carry, so the binary is resolved rather than assumed on PATH. An empty
# result is MEANINGFUL here (a quiet runner), so a missing `lsof` must be refused by the caller and
# never read as "nothing is listening".
LSOF_BIN="$(command -v lsof 2>/dev/null || true)"
[ -n "$LSOF_BIN" ] || LSOF_BIN=/usr/sbin/lsof
listen_ports() {
    "$LSOF_BIN" -nP -iTCP -sTCP:LISTEN 2>/dev/null |
        awk 'NR > 1 { print $9 }' | sed 's/.*://' | grep -E '^[0-9]+$' | sort -u || true
}

# node_port_from_sentinel <captured sentinel> — the REST port from the `addr` Jack recorded. The
# sentinel is written by `sage_node.rs` as compact JSON: {"pid":…,"addr":"127.0.0.1:<port>",…}.
node_port_from_sentinel() {
    sed -n 's/.*"addr"[[:space:]]*:[[:space:]]*"[^"]*:\([0-9][0-9]*\)".*/\1/p' "$1" | head -1
}

# host_guard — the assertions below are claims about THIS platform, so a run elsewhere is a usage
# error, never a verdict.
host_guard() {
    [ "$(uname -s)" = Darwin ] ||
        pre_refuse "this smoke asserts macOS behaviour and must run on the macos-arm64 runner (uname -s = $(uname -s))" 2
    [ "$(uname -m)" = arm64 ] ||
        pre_refuse "runner is $(uname -m); the artifact under test is arm64" 2
    command -v file >/dev/null 2>&1 ||
        pre_refuse "no 'file' on this host — the Mach-O assertion cannot run" 2
    command -v python3 >/dev/null 2>&1 ||
        pre_refuse "no python3 on this host — the model stub and the transcript classifier cannot run (the PRODUCT does not need it; the harness does)" 2
}

# require_members <unpacked-dir> — the step-1 darwin member set, asserted in BOTH directions.
require_members() {
    local d="$1" f
    [ -f "$d/install.sh" ] || die "artifact carries no install.sh — not a bundle artifact"
    for f in jack sage-gui sage-version.lock ops/sage-pin-check.sh; do
        [ -e "$d/$f" ] || die "artifact is missing $f — not the #357 darwin bundle"
    done
    for f in hunch.pyz bundle.lock; do
        if [ -e "$d/$f" ]; then
            die "artifact carries $f, but this smoke asserts the JUDGE-LESS darwin shape; widen these assertions in the change that adds the judge (#357)"
        fi
    done
    return 0
}

# assert_macho <bin> <label>
assert_macho() {
    local bin="$1" what="$2" out
    out="$(file "$bin")"
    case "$out" in
        *Mach-O*arm64*) say "shape     $what: Mach-O arm64" ;;
        *) die "$what is not a Mach-O arm64 image: $out" ;;
    esac
}

# classify_transcript <transcript.json> — exit 0 iff the turn dispatched `sage_recall` AND the
# result came back without a transport error. Prints one line per finding. Python 3.9-safe on
# purpose: the runner's system interpreter is 3.9 and this file must not need the 3.10 the bundled
# judge would.
classify_transcript() {
    python3 - "$1" <<'PY'
import json
import sys

path = sys.argv[1]
try:
    doc = json.load(open(path, encoding="utf-8"))
except Exception as exc:  # noqa: BLE001 - an unreadable transcript is a FINDING, not a crash
    print("transcript unreadable: %s" % exc)
    raise SystemExit(1)

uses = {}
results = {}
for msg in doc.get("messages", []):
    for part in msg.get("content", []):
        use = part.get("ToolUse")
        if use:
            uses[use.get("id")] = use.get("name")
            print("tool call: %s (%s)" % (use.get("name"), use.get("id")))
        res = part.get("ToolResult")
        if res:
            results[res.get("tool_use_id")] = res
            text = json.dumps(res.get("content"))
            print("tool result (%s): is_error=%s %s" % (
                res.get("tool_use_id"), res.get("is_error"), text[:300]))

recall_ids = [i for i, n in uses.items() if n == "sage_recall"]
if not recall_ids:
    print("no sage_recall tool call in the transcript (calls: %s)" % sorted(uses.values()))
    raise SystemExit(1)

bad = []
for tid in recall_ids:
    res = results.get(tid)
    if res is None:
        bad.append("no result for %s" % tid)
        continue
    if res.get("is_error"):
        bad.append("result for %s is an ERROR" % tid)
    text = json.dumps(res.get("content")).lower()
    if "transport error" in text:
        bad.append("result for %s carries a SAGE transport error" % tid)

if bad:
    for b in bad:
        print("FAIL: %s" % b)
    raise SystemExit(1)
print("sage_recall dispatched and answered by a live node")
PY
}

# ---------------------------------------------------------------------------------------------
# the model stub — one tool step, then text. Written from the script so the artifact under test is
# the only input and the stub cannot drift from the classifier beside it.
# ---------------------------------------------------------------------------------------------
write_model_stub() {
    local dest="$1"
    cat >"$dest" <<'PY'
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file, rounds_file = sys.argv[1], sys.argv[2]
rounds = 0


def sse(events):
    return "".join("event: %s\ndata: %s\n\n" % (n, json.dumps(d)) for n, d in events)


def tool_turn():
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-1", "type": "message",
            "role": "assistant", "content": [], "model": "smoke-model", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_recall", "name": "sage_recall",
                              "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta",
                      "partial_json": json.dumps({"query": "bundle session smoke"})}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])


def text_turn():
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-2", "type": "message",
            "role": "assistant", "content": [], "model": "smoke-model", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "smoke turn complete"}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 3}}),
        ("message_stop", {"type": "message_stop"}),
    ])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_a):
        pass

    def do_POST(self):  # noqa: N802
        global rounds
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        rounds += 1
        try:
            msgs = json.loads(body or b"{}").get("messages") or []
        except ValueError:
            msgs = []
        # Stateless per REQUEST: the turn's first request asks for the recall tool, its follow-up
        # answers text. One single-step turn, so no arm depends on a multi-step sequence.
        payload = text_turn() if any(m.get("role") == "assistant" for m in msgs) else tool_turn()
        raw = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()
        with open(rounds_file, "a", encoding="utf-8") as fh:
            fh.write("ROUND %d SENT %d\n" % (rounds, len(raw)))


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(port_file, "w", encoding="utf-8") as fh:
    fh.write(str(server.server_address[1]))
server.serve_forever()
PY
}

# ---------------------------------------------------------------------------------------------
# the bind witness — is the port Jack RECORDED ever reachable, asked every 20 ms
# ---------------------------------------------------------------------------------------------
# Why this exists, and why `lsof` alone cannot carry the claim. `lsof -iTCP` costs 0.14–0.32 s per
# snapshot on the runner, so a ~1.5 s turn yields ~4 samples with gaps of a third of a second. Job
# 123032 fell into a gap: 62275 was absent at 14:23:14.428, the turn exited at ~14:23:14.9, and the
# SAME turn's `sage_recall` came back answered — which `sage_node::ensure` cannot do unless
# `addr_answers` (a `TcpStream::connect_timeout` to REST) succeeded. "Never in LISTEN" was true of
# the four samples and false of the node. This witness asks the only question that settles it — can
# we CONNECT to the recorded port, the same probe the product's own readiness gate uses — and it
# does so every 20 ms for the whole turn, so "never" becomes a claim a row can support.
#
# It also RE-READS the sentinel each poll. A `start_locked` retry spawns a NEW child on FRESH ports
# and rewrites the sentinel; probing the first addr forever would then measure a port nobody holds
# and report the wrong node as never-bound (job 123032 shows the two comet ports present for one
# sample and gone the next, which is the shape of a restart the old gate could not see).
#
# Output is one machine-readable line per state change, flushed as it happens, so an interrupted
# run still leaves evidence:
#   sentinel <ts> pid=<pid> addr=<addr>     sentinel-rewritten <ts> pid= addr=
#   connect-up <ts> addr=… pid=…            connect-down <ts> addr=…
#   sentinel-gone <ts>                      end <ts> addr=… up=<ts|none>
write_port_witness() {
    local dest="$1"
    cat >"$dest" <<'PY'
import json
import socket
import sys
import time

sentinel, out_path, budget = sys.argv[1], sys.argv[2], float(sys.argv[3])


def stamp():
    now = time.time()
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(now)) + ".%03dZ" % int(now * 1000 % 1000)


fh = open(out_path, "a", encoding="utf-8", buffering=1)


def emit(kind, **kv):
    parts = [kind, stamp()] + ["%s=%s" % (k, v) for k, v in kv.items()]
    fh.write(" ".join(parts) + "\n")


def addr_of(rec):
    raw = (rec.get("addr") or "").strip()
    host, sep, port = raw.rpartition(":")
    if not sep or not port.isdigit():
        return None
    return (host or "127.0.0.1", int(port), rec.get("pid"))


deadline = time.time() + budget
rec = None
while time.time() < deadline:
    try:
        with open(sentinel, encoding="utf-8") as f:
            rec = json.load(f)
        break
    except Exception:  # noqa: BLE001 - absent/half-written sentinel is the normal pre-spawn state
        time.sleep(0.02)
if rec is None:
    emit("no-sentinel", budget="%gs" % budget)
    raise SystemExit(0)

emit("sentinel", pid=rec.get("pid"), addr=rec.get("addr"))
tgt = addr_of(rec)
if tgt is None:
    emit("bad-addr", addr=rec.get("addr"))
    raise SystemExit(0)

host, port, pid = tgt
state = None
up_at = None
missing_since = None
while time.time() < deadline:
    try:
        with open(sentinel, encoding="utf-8") as f:
            rec = json.load(f)
        missing_since = None
        new = addr_of(rec)
        if new is not None and new[:2] != (host, port):
            emit("sentinel-rewritten", pid=rec.get("pid"), addr=rec.get("addr"))
            host, port, pid = new
            state = None
    except Exception:  # noqa: BLE001 - teardown removes the file while the node is still draining
        if missing_since is None:
            missing_since = time.time()
        elif time.time() - missing_since > 0.5:
            emit("sentinel-gone")
            break
    try:
        conn = socket.create_connection((host, port), timeout=0.05)
        conn.close()
        now_up = True
    except Exception:  # noqa: BLE001 - refused/absent is the measurement, not an error
        now_up = False
    if now_up != state:
        state = now_up
        if now_up:
            up_at = stamp()
            emit("connect-up", addr="%s:%d" % (host, port), pid=pid)
        else:
            emit("connect-down", addr="%s:%d" % (host, port))
    time.sleep(0.02)
emit("end", addr="%s:%d" % (host, port), up=up_at or "none")
PY
}

# witness_up_at <witness-file> <port> — when a CONNECT to that port first succeeded, else empty.
# Matched on the exact `:<port>` suffix so port 6227 does not match 62275's line.
witness_up_at() {
    [ -s "$1" ] || return 0
    awk -v port=":$2" '$1 == "connect-up" && index($3, port) == length($3) - length(port) + 1 { print $2; exit }' "$1"
}

# bind_verdict <witness-file> <port> — the ONE decision the arm makes, so the self-test can prove
# each branch is reachable instead of only that the parser parses:
#   present:<ts>  a TCP connect to that exact port succeeded at <ts>
#   rewritten     a start retry moved the node to fresh ports; the captured addr is STALE, not absent
#   absent        nothing connected for the whole witness run — the only shape that may say "never"
bind_verdict() {
    local at
    at=$(witness_up_at "$1" "$2")
    if [ -n "$at" ]; then
        printf 'present:%s\n' "$at"
        return 0
    fi
    if [ -s "$1" ] && grep -q '^sentinel-rewritten' "$1"; then
        printf 'rewritten\n'
        return 0
    fi
    printf 'absent\n'
}

# teardown_verdict <sentinel> [<now-epoch>] — the ONE decision the teardown arm makes, so the
# self-test can prove BOTH directions are reachable:
#   removed                the sentinel is gone: the invariant for every node that is NOT in
#                          first-time setup
#   held:<state>:<age>s    the sentinel survives AND the node itself reports a first-time setup
#                          inside the bounded window — #364 leaves such a node running on purpose
#   leaked:<why>           the sentinel survives and the node does NOT report a legitimate hold
#
# "The sentinel survived" alone may never be accepted: a legitimate #364 hold and a node that
# pins itself forever are the SAME observable (`attachers: []`, live pid). The discriminator is
# the node's OWN `/ready` verdict plus `bootstrap_at`, mirroring `sage_node::first_setup_pending`
# field for field (same cap, same "a body with no verdict is Unknown, never Waiting" rule).
teardown_verdict() {
    python3 - "$1" "${2:-$(date +%s)}" <<'PY'
import json, os, sys, urllib.error, urllib.request
path, now = sys.argv[1], int(sys.argv[2])
CAP = 30 * 60   # SETUP_CAP_SECS (sage_node.rs)
try:
    with open(path, encoding="utf-8") as fh:
        rec = json.load(fh)
except FileNotFoundError:
    print("removed"); raise SystemExit(0)
except Exception as e:  # noqa: BLE001 - an unreadable sentinel is a shape, not a crash
    print("leaked:unreadable-sentinel:%s" % type(e).__name__); raise SystemExit(0)

pid = rec.get("pid")
if not isinstance(pid, int):
    print("leaked:no-pid"); raise SystemExit(0)
try:
    os.kill(pid, 0); alive = True
except ProcessLookupError:
    alive = False
except PermissionError:
    alive = True
if not alive:
    print("leaked:pid-dead"); raise SystemExit(0)

at = rec.get("bootstrap_at")
if not isinstance(at, int):
    print("leaked:no-bootstrap_at"); raise SystemExit(0)
age = max(0, now - at)
if age >= CAP:
    print("leaked:past-cap:%ds" % age); raise SystemExit(0)

addr = rec.get("addr")
if not isinstance(addr, str) or ":" not in addr:
    print("leaked:no-addr"); raise SystemExit(0)
try:
    with urllib.request.urlopen("http://%s/ready" % addr, timeout=2) as r:
        raw = r.read()
except urllib.error.HTTPError as e:
    # The node answers 503 while it is NOT ready, and its BODY is the verdict. Read it. (The
    # activation gate's python probe swallows that body and REFUSES — job 124354; the Rust
    # http_get_json reads it. Do not "fix" that probe by matching this one to the broken shape.)
    raw = e.read()
except Exception as e:  # noqa: BLE001 - unobservable is a RED here, never a silent pass
    print("leaked:unobservable:%s" % type(e).__name__); raise SystemExit(0)
try:
    body = json.loads(raw.decode("utf-8", "replace"))
except Exception:  # noqa: BLE001
    body = None
if not isinstance(body, dict):
    print("leaked:unobservable:not-json"); raise SystemExit(0)

# mirror of sage_node::parse_ready — a body with no first-time-setup verdict is Unknown.
v = body.get("vendored_agent")
v = v if isinstance(v, dict) else {}
required = v.get("required") is True
state = v.get("state") if isinstance(v.get("state"), str) else ""
if required:
    if state == "ready":
        print("leaked:state:ready"); raise SystemExit(0)
    if state == "blocked":
        print("leaked:state:blocked"); raise SystemExit(0)
    word = state                      # "waiting_for_app_v24"/"checking"/… = not admitted yet
else:
    st = body.get("status")
    if st in ("ready", "degraded"):
        print("leaked:state:%s" % st); raise SystemExit(0)
    if not isinstance(st, str):
        # No verdict at all (a foreign/legacy responder): UNOBSERVABLE, never Waiting.
        print("leaked:unobservable:no-verdict"); raise SystemExit(0)
    word = st

att = rec.get("attachers")
n = len(att) if isinstance(att, list) else -1
if n != 0:
    # #364 writes `attachers: []` on the held path; any live claim means this is not that write.
    print("leaked:attachers:%d" % n); raise SystemExit(0)
print("held:%s:%ds" % (word, age))
PY
}

# write_ready_stub <dest> — a loopback /ready stand-in for the self-test. It answers 503 on
# purpose: that is the node's own code while it is not ready, so every fixture also proves the
# classifier reads the body THROUGH a non-2xx instead of treating it as unobservable.
write_ready_stub() {
    local dest="$1"
    cat >"$dest" <<'PY'
import json, socket, sys
portfile, body = sys.argv[1], sys.argv[2].encode()
srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
srv.listen(16)
with open(portfile, "w", encoding="utf-8") as fh:
    fh.write(str(srv.getsockname()[1]))
head = ("HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n"
        "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body)).encode()
while True:
    conn, _ = srv.accept()
    try:
        conn.recv(65536)
        conn.sendall(head + body)
    except Exception:  # noqa: BLE001
        pass
    finally:
        conn.close()
PY
}

# ---------------------------------------------------------------------------------------------
# the live arm
# ---------------------------------------------------------------------------------------------
TURN_BOUND=300

# run_session <artifact> <sandbox-root>
run_session() {
    local art="$1" sb="$2"
    local home="$sb/home" prefix="$sb/prefix" tdsb="$sb/tmp" unpack="$sb/artifact"
    local work="$sb/work" stub="$sb/stub"
    mkdir -p "$home" "$tdsb" "$unpack" "$work" "$stub"

    # ---- arm 1: shape + install -------------------------------------------------------------
    start_arm 1
    tar -xzf "$art" -C "$unpack" || die "unpack failed: $art"
    require_members "$unpack"
    say "unpacked  jack, sage-gui, sage-version.lock, ops/sage-pin-check.sh (no judge — darwin shape)"

    env -i HOME="$home" PATH="$MIN_PATH" TMPDIR="$tdsb" \
        sh "$unpack/install.sh" --prefix "$prefix" ||
        die "install.sh FAILED from the artifact alone (see its message above for the component)"
    say "installed via the artifact's own install.sh"
    [ -x "$prefix/bin/jack" ] || die "missing component: $prefix/bin/jack"
    [ -x "$prefix/bin/sage-gui" ] || die "missing component: $prefix/bin/sage-gui"
    assert_macho "$prefix/bin/jack" jack
    assert_macho "$prefix/bin/sage-gui" sage-gui
    pass_arm

    # ---- arm 2: one turn, Jack's own node, recall -------------------------------------------
    start_arm 2
    write_model_stub "$stub/model_stub.py"

    local rounds="$sb/model.rounds" port_file="$sb/model.port" model_url sentinel node_port=
    : >"$rounds"
    python3 "$stub/model_stub.py" "$port_file" "$rounds" >"$sb/model.log" 2>&1 &
    local model_pid=$!
    local i=0
    while [ ! -s "$port_file" ]; do
        i=$((i + 1))
        if [ "$i" -ge 50 ] || ! kill -0 "$model_pid" 2>/dev/null; then
            sed 's/^/  /' "$sb/model.log" >&2 || true
            refuse "the model stub never published a port — the harness could not stand its backend up, so this turn asserts nothing"
        fi
        sleep 0.1
    done
    model_url="http://127.0.0.1:$(cat "$port_file")"
    say "stub      model endpoint $model_url"

    sentinel="$home/.jack/sage/jack-node.json"

    # #188: the trust gate refuses a non-TTY run in a fresh directory BY DESIGN. Record trust first,
    # with the SAME config home the turn will use, so the turn is not refused for a harness reason.
    local trust_rc=0
    bounded 120 env -i HOME="$home" JACK_CONFIG_DIR="$home/.jack" TMPDIR="$tdsb" \
        PATH="$prefix/bin:$MIN_PATH" \
        sh -c 'cd "$1" && "$2" --trust-workspace' _ "$work" "$prefix/bin/jack" \
        >"$sb/trust.log" 2>&1 || trust_rc=$?
    if [ "$trust_rc" -ne 0 ]; then
        sed 's/^/  /' "$sb/trust.log" >&2 || true
        refuse "could not record workspace trust for $work (rc=$trust_rc) — the #188 gate, so the turn cannot be run here"
    fi
    say "trust     $work recorded"

    # ---- listener witness, pre-turn ---------------------------------------------------------
    # A recall answered by an AMBIENT node would green the session arm while Jack started nothing
    # (`sage_node.rs` has a fallback address, `JACK_NODE_ADDR`). So the port Jack records in its own
    # sentinel must be ABSENT from the listener set sampled before the turn and PRESENT in the set
    # sampled while it runs. Without the pre-turn set, "the recall was answered" is not "Jack's node
    # answered", and the session arm degenerates into the transcript arm.
    [ -x "$LSOF_BIN" ] ||
        refuse "no lsof at $LSOF_BIN — the listener witnesses cannot be taken, so the node that answered cannot be shown to be Jack's own"
    listen_ports >"$sb/listen.before"
    say "listen    $(wc -l <"$sb/listen.before" | tr -d ' ') port(s) listening before the turn"

    say "session   one jack turn through the shipped binary (starts Jack's own node)"
    local out="$sb/turn.json"
    # Armed BEFORE the turn so it catches the sentinel the instant `spawn_and_wait` writes it; see
    # `write_port_witness` for why the lsof union alone is not enough to say "never bound".
    write_port_witness "$stub/port_witness.py"
    python3 "$stub/port_witness.py" "$sentinel" "$sb/port.witness" "$TURN_BOUND" \
        >"$sb/port.witness.log" 2>&1 &
    local witness_pid=$!
    # #445: the turn-end verification gate is ON by default in an install, but this SSE-only model
    # stub has no judge — the fail-closed gate would block the final turn and force a non-streaming
    # retry the stub cannot serve. This arm measures the bundled node, so switch the gate off.
    (
        cd "$work" && exec env -i \
            HOME="$home" JACK_CONFIG_DIR="$home/.jack" TMPDIR="$tdsb" \
            PATH="$prefix/bin:$MIN_PATH" \
            JACK_BASE_URL="$model_url" JACK_MODEL="smoke-model" JACK_API_KEY="smoke" \
            JACK_SAGE_BIN="$prefix/bin/sage-gui" \
            JACK_VERIFY_GATE=0 \
            "$prefix/bin/jack" --print --output-format json \
            "Recall anything you know about the bundle session smoke."
    ) >"$out" 2>"$out.err" &
    local turn_pid=$!

    # The watchdog AND the node witness in one loop: the sentinel must APPEAR while the turn runs
    # (the first attach started the node), and the loop is also the bound, so no `timeout` binary
    # is required on this host.
    #
    # Cadence is 0.1s, not 1s. The sentinel's whole life is the turn, and teardown removes it at
    # exit: job 115488 measured the whole turn at ~1.06s, so a 1s sample can fall either side of a
    # node that started AND was torn down between samples — that reads as "no own node" when a
    # node did start. The content is captured the moment it appears, because the file is gone by
    # the time this loop ends; a captured pid/port is direct proof of a Jack-started node, which
    # a transient `-f` is not.
    local seen_node=0 timed_out=0
    # The three clocks a "port never appeared" red needs (spec, on 116993): when the sentinel was
    # seen, when the LAST sample was taken, and when the turn exited (the answered `sage_recall`
    # completed by then). Without them the same red is read as undecidable a second time.
    local sent_at="" first_hit_at="" last_sample_at="" turn_end_at=""
    local t0=$SECONDS
    while kill -0 "$turn_pid" 2>/dev/null; do
        if [ "$seen_node" = 0 ] && [ -f "$sentinel" ]; then
            seen_node=1
            sent_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
            say "node      sentinel appeared at $sent_at: $sentinel"
            if cp "$sentinel" "$sb/node-sentinel.captured" 2>/dev/null; then
                sed 's/^/node      sentinel: /' "$sb/node-sentinel.captured" >&2 || true
            fi
            node_port=$(node_port_from_sentinel "$sb/node-sentinel.captured")
            # `sage_node.rs::spawn_and_wait` writes the sentinel right after SPAWNING the child and
            # before any `wait_ready` — so the recorded ports are the ones Jack CHOSE and verified
            # free, and the node may not have bound them yet. Sample REPEATEDLY for as long as the
            # turn runs and keep every sample: on 116993 one snapshot taken a moment after the
            # sentinel appeared read "port absent" while the same turn answered `sage_recall` on
            # that very port, and a single snapshot cannot tell "never bound" from "not yet bound".
            # The arm asserts on the union of the samples and names the first one that carried the
            # port, so a red is decidable from the trace alone.
            #
            # A port captured ONCE is evidence of one ATTEMPT, not of the node that finally serves
            # the turn: `start_locked` retries a failed start with a FRESHLY selected set
            # (`for _ in 0..START_ATTEMPTS { select_ports()?; spawn_and_wait(..) }`, START_ATTEMPTS
            # = 3 with START_TIMEOUT 30s each, so worst case 90s < TURN_BOUND) and every attempt
            # REWRITES the sentinel. So re-read the LIVE sentinel
            # on each sample and match the port it carries NOW — otherwise a retry leaves the whole
            # budget watching a port the node already abandoned.
            local k=0 first_hit="" first_port="" ports_seen=""
            while [ -n "$node_port" ] && kill -0 "$turn_pid" 2>/dev/null \
                  && [ $((SECONDS - t0)) -lt "$TURN_BOUND" ]; do
                k=$((k + 1))
                local live_port
                live_port=$(node_port_from_sentinel "$sentinel" 2>/dev/null || true)
                if [ -n "$live_port" ] && [ "$live_port" != "$node_port" ]; then
                    say "node      sentinel re-written: port $node_port -> $live_port before sample $k (a start retry selects fresh ports)"
                    cp "$sentinel" "$sb/node-sentinel.captured.$k" 2>/dev/null || :
                    node_port=$live_port
                fi
                case " $ports_seen " in
                    *" $node_port "*) : ;;
                    *) ports_seen="${ports_seen:+$ports_seen }$node_port" ;;
                esac
                local snap="$sb/listen.sample.$k"
                listen_ports >"$snap"
                last_sample_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
                if grep -qx "$node_port" "$snap"; then
                    first_hit=$k
                    first_port=$node_port
                    first_hit_at=$last_sample_at
                    say "listen    sample $k at $last_sample_at: port $node_port PRESENT ($(wc -l <"$snap" | tr -d ' ') listening)"
                    break
                fi
                say "listen    sample $k at $last_sample_at: port $node_port absent ($(wc -l <"$snap" | tr -d ' ') listening)"
                sleep 0.1
            done
            if find "$sb" -maxdepth 1 -name 'listen.sample.*' | grep -q .; then
                cat "$sb"/listen.sample.* 2>/dev/null | sort -un >"$sb/listen.during" || :
            else
                : >"$sb/listen.during"
            fi
            say "listen    port(s) ${ports_seen:-${node_port:-?}} sampled during the turn ($k sample(s), first hit ${first_hit:-none} on ${first_port:-none} at ${first_hit_at:-none}, last at ${last_sample_at:-none}, $(wc -l <"$sb/listen.during" | tr -d ' ') distinct listening)"
        fi
        if [ $((SECONDS - t0)) -ge "$TURN_BOUND" ]; then
            kill -9 "$turn_pid" 2>/dev/null || true
            timed_out=1
            break
        fi
        sleep 0.1
    done
    local turn_rc=0
    wait "$turn_pid" 2>/dev/null || turn_rc=$?
    turn_end_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    # The witness measures the turn's own window: `detach_on_exit` tears the node down inside the
    # turn process, so past this point there is nothing left to observe. Give it the moment to
    # notice the sentinel is gone and write its `end` line, then stop it either way.
    local wg=0
    while [ "$wg" -lt 40 ] && kill -0 "$witness_pid" 2>/dev/null; do
        wg=$((wg + 1))
        sleep 0.01
    done
    kill "$witness_pid" 2>/dev/null || true
    wait "$witness_pid" 2>/dev/null || true
    if [ -s "$sb/port.witness" ]; then
        while IFS= read -r line; do say "witness   $line"; done <"$sb/port.witness"
    else
        say "witness   EMPTY — the bind witness wrote nothing ($sb/port.witness.log)"
        sed 's/^/  /' "$sb/port.witness.log" >&2 || true
    fi
    kill "$model_pid" 2>/dev/null || true

    if [ "$timed_out" = 1 ]; then
        sed 's/^/  /' "$out.err" >&2 || true
        die "the shipped jack turn did not return within ${TURN_BOUND}s (killed; stderr above)"
    fi
    if [ "$turn_rc" -ge 128 ]; then
        sed 's/^/  /' "$out.err" >&2 || true
        refuse "the turn was killed by signal $((turn_rc - 128)) — external teardown, so it never made its assertion"
    fi
    if [ "$turn_rc" -ne 0 ]; then
        sed 's/^/  /' "$out.err" >&2 || true
        if [ -s "$rounds" ]; then sed 's/^/  rounds: /' "$rounds" >&2
        else say "stubs     model round log is EMPTY — no request reached the model stub"
        fi
        die "the shipped jack turn FAILED (rc=$turn_rc; its stderr is above)"
    fi

    say "turn      exit 0; transcript $out"
    classify_transcript "$out" || die "the turn's transcript did not carry a dispatched, answered sage_recall (findings above)"

    # The gate reads the CAPTURED COPY, never the live path. Teardown removes the live sentinel when
    # the last attacher exits, so a `-f "$sentinel"` test after the turn could never pass; this
    # asserts "we observed it at least once", which teardown cannot beat. The teardown arm below is
    # the one place that reads the live path, and it does so on purpose: its claim IS the removal.
    if [ "$seen_node" = 0 ] || [ ! -s "$sb/node-sentinel.captured" ]; then
        # The answered recall above says A Jack-owned node served the call; it does NOT say the
        # sentinel file was written. Those are separate bootstrap steps, so this path must leave
        # the evidence that tells them apart: does the config home exist, is it empty, and what
        # did the turn itself write to stderr?
        #
        # A third shape is an AMBIENT node: `sage_node.rs` falls back to its compiled-in address
        # (`JACK_NODE_ADDR`, 127.0.0.1:8097; :71) when no sentinel exists, so a node already
        # listening there would answer the recall and leave no sentinel of Jack's. Say whether
        # that port was LISTENing before the turn, so this red is decidable in one run.
        if [ -f "$sb/listen.before" ] && grep -qx '8097' "$sb/listen.before"; then
            say "node      FALLBACK: port 8097 (sage_node.rs JACK_NODE_ADDR) was LISTENING before the turn — the recall may have been answered by an AMBIENT node, not Jack's own"
        fi
        say "node      no sentinel observed at $sentinel while the turn ran — evidence follows"
        ls -la "$home/.jack" >&2 2>/dev/null || say "node      $home/.jack does not exist"
        ls -la "$home/.jack/sage" >&2 2>/dev/null || say "node      $home/.jack/sage does not exist"
        sed 's/^/  /' "$out.err" >&2 || true
        if [ -s "$rounds" ]; then sed 's/^/  rounds: /' "$rounds" >&2
        else say "stubs     model round log is EMPTY — no request reached the model stub"
        fi
        die "Jack's node sentinel never appeared at $sentinel — the turn ran without starting its own node"
    fi

    # ---- the answering node is Jack's OWN: tie it to a port, not to a file that existed ----------
    [ -n "$node_port" ] ||
        die "the captured sentinel records no addr, so the answering node cannot be tied to a port ($sb/node-sentinel.captured)"
    if grep -qx "$node_port" "$sb/listen.before"; then
        sed 's/^/  before: /' "$sb/listen.before" >&2 || true
        die "port $node_port (Jack's recorded addr) was ALREADY listening before the turn — the recall may have been answered by an ambient node, not Jack's own"
    fi
    if grep -qx "$node_port" "$sb/listen.during"; then
        say "node      port $node_port: absent before the turn, LISTENing during it (Jack's own node)"
    else
        # The lsof union is sparse (0.14–0.32 s per snapshot on a ~1.5 s turn), so its silence is
        # not a negative result. Ask the witness, which CONNECTED to the recorded port every 20 ms —
        # the same probe `sage_node::ensure` uses before it will answer a recall at all.
        local verdict
        verdict=$(bind_verdict "$sb/port.witness" "$node_port")
        case "$verdict" in
        present:*)
            say "node      port $node_port: absent before the turn, CONNECTABLE at ${verdict#present:} (Jack's own node) — the lsof union missed the bind between snapshots, the TCP witness did not"
            ;;
        rewritten)
            # A start RETRY rewrites the sentinel on FRESH ports. That is the one shape where the
            # captured addr really is absent while the node is fine, and it must not be reported as
            # "never bound" — the earlier gate could not tell them apart (job 123032).
            sed 's/^/  witness: /' "$sb/port.witness" >&2 || true
            die "port $node_port (Jack's first recorded addr) was never connectable, but the sentinel was REWRITTEN mid-turn — a start retry moved the node to fresh ports; the recorded addr is STALE, not absent"
            ;;
        *)
            # Nothing connected at 20 ms resolution for the whole turn, and the turn still got its
            # recall answered — that combination has no benign reading, so keep every set and clock.
            sed 's/^/  before: /' "$sb/listen.before" >&2 || true
            sed 's/^/  during: /' "$sb/listen.during" >&2 || true
            if [ -s "$sb/port.witness" ]; then
                sed 's/^/  witness: /' "$sb/port.witness" >&2 || true
            fi
            say "window    sentinel seen ${sent_at:-?} | last sample ${last_sample_at:-?} (${k:-0} taken, first hit ${first_hit_at:-none}) | turn exit ${turn_end_at:-?}"
            die "port $node_port (Jack's recorded addr) was not connectable at any 20 ms probe from the sentinel appearing (${sent_at:-?}) to the turn exiting (${turn_end_at:-?}), and not present in any of the ${k:-0} lsof sample(s) — the node never bound its recorded REST port while Jack's own pid was alive"
            ;;
        esac
    fi

    # Teardown: the LAST attacher's exit either stops the node and removes the sentinel, or — for a
    # node still in first-time setup (#364) — deliberately leaves it running with `attachers: []`
    # for up to SETUP_CAP (30 min). Both end with a sentinel that may still exist at the same
    # instant, so "the sentinel survived" is NOT a verdict. Give the detach a short bounded grace
    # (the process may be mid-exit), then ask the NODE which of the two this is; the held branch is
    # bounded by the cap itself (an age past it is a stuck install, and `teardown_verdict` reds it).
    local gone=0 g=0 verdict=""
    while [ "$g" -lt 15 ]; do
        if [ ! -f "$sentinel" ]; then
            gone=1
            break
        fi
        g=$((g + 1))
        sleep 1
    done
    if [ "$gone" = 1 ]; then
        say "node      torn down with the last attacher (sentinel removed)"
    else
        verdict=$(teardown_verdict "$sentinel") || verdict="leaked:classifier-failed"
        case "$verdict" in
        held:*)
            # POSITIVE assertion, not a skip: the node answered /ready through its 503, still names
            # a live pid, holds an EMPTY attacher list, and its bootstrap is inside the cap — all
            # four checked by the classifier. A hold past the cap reds there, so a node that pins
            # itself forever cannot take this branch.
            cp "$sentinel" "$sb/node-sentinel.held" 2>/dev/null || true
            say "node      HELD by design (#364): sentinel survived ${g}s, node reports '${verdict#held:}' with a live pid and attachers: [] inside the 30-min cap — first-time setup may outlive its last attacher; not a leak"
            ;;
        *)
            sed 's/^/  sentinel: /' "$sentinel" >&2 2>/dev/null || true
            die "the node sentinel survived ${g}s after the last attacher exited, and the node does not report a legitimate first-time-setup hold ($verdict) — the node leaked ($sentinel)"
            ;;
        esac
    fi
    pass_arm

    say "PASS: the darwin artifact installs, runs a turn, starts its own node, and recall works"
    tok "PASS"
}

# ---------------------------------------------------------------------------------------------
# self-test — prove the gates can go RED. No bundle, no turn, no darwin.
# ---------------------------------------------------------------------------------------------
self_test() {
    local fails=0
    ST_TMP="$(mktemp -d)"
    trap 'rm -rf "${ST_TMP:-}"' EXIT
    mkdir -p "$ST_TMP/missing" "$ST_TMP/full"
    printf '#!/bin/sh\necho stub install\n' >"$ST_TMP/missing/install.sh"
    chmod +x "$ST_TMP/missing/install.sh"
    cp "$ST_TMP/missing/install.sh" "$ST_TMP/full/install.sh"
    printf 'stub\n' >"$ST_TMP/full/hunch.pyz"

    local tmp="$ST_TMP"
    if ( require_members "$tmp/missing" ) >/dev/null 2>&1; then
        echo "FAIL: an incomplete member set was accepted"; fails=$((fails + 1))
    else
        echo "ok:   RED — incomplete member set refused"
    fi
    if ( require_members "$tmp/full" ) >/dev/null 2>&1; then
        echo "FAIL: a judge-bearing artifact was accepted by the darwin assertions"; fails=$((fails + 1))
    else
        echo "ok:   RED — judge-bearing shape refused"
    fi

    # Classifier fixtures: the assertion that can silently never run is the one worth a control.
    cat >"$ST_TMP/good.json" <<'JSON'
{"messages":[{"content":[{"ToolUse":{"id":"t1","name":"sage_recall","input":{"query":"q"}}}]},
             {"content":[{"ToolResult":{"tool_use_id":"t1","is_error":false,
                                        "content":"no memories matched this query"}}]}]}
JSON
    cat >"$ST_TMP/notool.json" <<'JSON'
{"messages":[{"content":[{"ToolUse":{"id":"t1","name":"sage_backlog","input":{}}}]},
             {"content":[{"ToolResult":{"tool_use_id":"t1","is_error":false,"content":"[]"}}]}]}
JSON
    cat >"$ST_TMP/err.json" <<'JSON'
{"messages":[{"content":[{"ToolUse":{"id":"t1","name":"sage_recall","input":{"query":"q"}}}]},
             {"content":[{"ToolResult":{"tool_use_id":"t1","is_error":true,
                                        "content":"SAGE transport error: connection refused"}}]}]}
JSON
    cat >"$ST_TMP/none.json" <<'JSON'
{"messages":[{"content":[{"ToolUse":{"id":"t1","name":"sage_recall","input":{"query":"q"}}}]}]}
JSON

    if ( classify_transcript "$tmp/good.json" ) >/dev/null 2>&1; then
        echo "ok:   GREEN — an answered sage_recall is accepted (empty brain is not a failure)"
    else
        echo "FAIL: a healthy transcript was rejected"; fails=$((fails + 1))
    fi
    if ( classify_transcript "$tmp/notool.json" ) >/dev/null 2>&1; then
        echo "FAIL: a transcript WITHOUT sage_recall was accepted"; fails=$((fails + 1))
    else
        echo "ok:   RED — missing sage_recall refused"
    fi
    if ( classify_transcript "$tmp/err.json" ) >/dev/null 2>&1; then
        echo "FAIL: a transport-error result was accepted"; fails=$((fails + 1))
    else
        echo "ok:   RED — transport error refused"
    fi
    if ( classify_transcript "$tmp/none.json" ) >/dev/null 2>&1; then
        echo "FAIL: a tool call with NO result was accepted"; fails=$((fails + 1))
    else
        echo "ok:   RED — unanswered tool call refused"
    fi

    # The bind witness's reader: a suffix match that is off by one digit would silently read a
    # different node's port as "connected", so both directions get a control.
    cat >"$ST_TMP/witness" <<'WIT'
sentinel 2026-10-29T14:23:13.794Z pid=10231 addr=127.0.0.1:62275
connect-down 2026-10-29T14:23:13.795Z addr=127.0.0.1:62275
connect-up 2026-10-29T14:23:14.500Z addr=127.0.0.1:62275 pid=10231
connect-down 2026-10-29T14:23:14.900Z addr=127.0.0.1:62275
end 2026-10-29T14:23:15.000Z addr=127.0.0.1:62275 up=2026-10-29T14:23:14.500Z
WIT
    [ "$(witness_up_at "$tmp/witness" 62275)" = "2026-10-29T14:23:14.500Z" ] &&
        echo "ok:   GREEN — a recorded connect is read back with its timestamp" ||
        { echo "FAIL: the bind witness's connect was not read (got '$(witness_up_at "$tmp/witness" 62275)')"; fails=$((fails + 1)); }
    [ -z "$(witness_up_at "$tmp/witness" 6227)" ] &&
        echo "ok:   RED — a shorter port does not match a longer one" ||
        { echo "FAIL: port 6227 matched 62275's connect line"; fails=$((fails + 1)); }

    # The DECISION, not just the parser: every branch the arm can take must be reachable from a
    # fixture, or "never bound" is a line nobody has ever seen execute.
    [ "$(bind_verdict "$tmp/witness" 62275)" = "present:2026-10-29T14:23:14.500Z" ] &&
        echo "ok:   GREEN — bind_verdict reports present with the connect time" ||
        { echo "FAIL: bind_verdict did not report present for a recorded connect"; fails=$((fails + 1)); }
    [ "$(bind_verdict "$tmp/witness" 62277)" = "absent" ] &&
        echo "ok:   RED — a port with no connect line is the ABSENT branch (the arm dies here)" ||
        { echo "FAIL: a port with no connect line did not reach the absent branch"; fails=$((fails + 1)); }
    printf 'sentinel 2026-10-29T14:23:13.794Z pid=1 addr=127.0.0.1:62275\nsentinel-rewritten 2026-10-29T14:23:14.100Z pid=2 addr=127.0.0.1:63001\n' \
        >"$tmp/witness.rewritten"
    [ "$(bind_verdict "$tmp/witness.rewritten" 62275)" = "rewritten" ] &&
        echo "ok:   RED — a rewritten sentinel is its own branch, never 'never bound'" ||
        { echo "FAIL: a rewritten sentinel fell through to absent"; fails=$((fails + 1)); }

    # And the PROBE itself must be fail-capable, not a rubber stamp: run the real witness against a
    # port nothing holds and require that it reports down and never invents an up.
    if command -v python3 >/dev/null 2>&1; then
        closed="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
        printf '{"pid":1,"addr":"127.0.0.1:%s"}\n' "$closed" >"$tmp/sentinel.closed"
        write_port_witness "$tmp/port_witness.py"
        python3 "$tmp/port_witness.py" "$tmp/sentinel.closed" "$tmp/witness.closed" 0.6 >/dev/null 2>&1 || true
        if grep -q '^connect-up' "$tmp/witness.closed" 2>/dev/null; then
            echo "FAIL: the witness invented a connect on port $closed, which nothing listens on"; fails=$((fails + 1))
        elif grep -q '^connect-down' "$tmp/witness.closed" 2>/dev/null &&
             [ "$(bind_verdict "$tmp/witness.closed" "$closed")" = "absent" ]; then
            echo "ok:   RED — the witness reports down on a closed port and the arm's verdict is absent"
        else
            echo "FAIL: the witness wrote no down line for closed port $closed ($(cat "$tmp/witness.closed" 2>/dev/null | tr '\n' ';'))"; fails=$((fails + 1))
        fi
    fi

    # The TEARDOWN classifier: a legitimate #364 hold and a node that pins itself forever are the
    # same observable (`attachers: []`, live pid), so the arm must be reachable in BOTH directions
    # from fixtures. Every stub answers 503, the node's own code while it is not ready, so the
    # held control also proves the body is read THROUGH a non-2xx — the exact shape that REFUSED
    # the activation gate (job 124354) and that must not be "fixed" by matching the Rust probe to
    # the broken python one.
    if command -v python3 >/dev/null 2>&1; then
        write_ready_stub "$tmp/ready_stub.py"
        now=$(date +%s)
        ST_PORT=""
        ST_SERVER=""
        st_serve() { # <portfile> <json body> -> ST_PORT, ST_SERVER
            local pf="$1" i=0
            rm -f "$pf"
            python3 "$tmp/ready_stub.py" "$pf" "$2" >"$pf.log" 2>&1 &
            ST_SERVER=$!
            while [ ! -s "$pf" ] && [ "$i" -lt 50 ]; do i=$((i + 1)); sleep 0.1; done
            ST_PORT=$(cat "$pf" 2>/dev/null || true)
        }
        st_sentinel() { # <path> <port> <pid> <bootstrap_at> <attachers-json>
            printf '{"pid":%s,"starttime":1,"addr":"127.0.0.1:%s","ports":{"rest":%s,"tls":1,"cmt_rpc":2,"cmt_p2p":3},"attachers":%s,"bootstrap_at":%s}\n' \
                "$3" "$2" "$2" "$5" "$4" >"$1"
        }

        # 1. HELD: the node says it is still climbing, inside the cap, attachers empty.
        st_serve "$tmp/held.port" '{"vendored_agent":{"required":true,"state":"waiting_for_app_v24"}}'
        [ -n "$ST_PORT" ] || { echo "FAIL: the 503 /ready stub published no port ($(cat "$tmp/held.port.log" 2>/dev/null | tr '\n' ';'))"; fails=$((fails + 1)); }
        st_sentinel "$tmp/held.json" "$ST_PORT" "$ST_SERVER" "$((now - 60))" '[]'
        v=$(teardown_verdict "$tmp/held.json")
        case "$v" in
        held:waiting_for_app_v24:*)
            echo "ok:   GREEN — $v: a first-time setup inside the cap is the HELD branch (verdict read through the node's 503)"
            ;;
        *)
            echo "FAIL: the held shape did not reach the held branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 2. LEAKED, the architect's required control: same sentinel, node reports Active.
        st_serve "$tmp/active.port" '{"vendored_agent":{"required":true,"state":"ready"}}'
        st_sentinel "$tmp/active.json" "$ST_PORT" "$ST_SERVER" "$((now - 60))" '[]'
        v=$(teardown_verdict "$tmp/active.json")
        case "$v" in
        leaked:state:ready)
            echo "ok:   RED — attachers: [] + Active + sentinel present is a LEAK (the arm dies here)"
            ;;
        *)
            echo "FAIL: an Active node with a surviving sentinel did not reach the leak branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 3. LEAKED, past the cap: the same Waiting verdict, but a bootstrap no longer plausible.
        st_sentinel "$tmp/pastcap.json" "$ST_PORT" "$ST_SERVER" "$((now - 1801))" '[]'
        v=$(teardown_verdict "$tmp/pastcap.json")
        case "$v" in
        leaked:past-cap:*)
            echo "ok:   RED — Waiting past the 30-min cap is a stuck install, not a hold (the arm dies here)"
            ;;
        *)
            echo "FAIL: a Waiting node past the cap did not reach the leak branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 4. LEAKED, a body with no first-time-setup verdict: Unknown, never Waiting.
        st_serve "$tmp/noverdict.port" '{"tasks":[]}'
        st_sentinel "$tmp/noverdict.json" "$ST_PORT" "$ST_SERVER" "$((now - 60))" '[]'
        v=$(teardown_verdict "$tmp/noverdict.json")
        case "$v" in
        leaked:unobservable:no-verdict)
            echo "ok:   RED — a body with no verdict is UNOBSERVABLE, never a hold (the arm dies here)"
            ;;
        *)
            echo "FAIL: a verdict-less body did not reach the unobservable branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 5. LEAKED, a live claim still in the sentinel: not the #364 write.
        st_serve "$tmp/att.port" '{"vendored_agent":{"required":true,"state":"waiting_for_app_v24"}}'
        st_sentinel "$tmp/att.json" "$ST_PORT" "$ST_SERVER" "$((now - 60))" '[{"pid":1,"starttime":1}]'
        v=$(teardown_verdict "$tmp/att.json")
        case "$v" in
        leaked:attachers:1)
            echo "ok:   RED — a non-empty attacher list is not the held write (the arm dies here)"
            ;;
        *)
            echo "FAIL: a live attacher claim did not reach the leak branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac
        kill "$ST_SERVER" 2>/dev/null || true

        # 6. LEAKED, a dead pid: a stale sentinel is not a running node.
        # The background job INHERITS this function's EXIT trap, so a plain `sleep 30 &` fires
        # `rm -rf "$ST_TMP"` when it is reaped and deletes the fixtures mid-run — measured here.
        # Reset the trap around the fork; restore it after the reaping.
        trap - EXIT
        sleep 30 &
        dead=$!
        kill "$dead" 2>/dev/null || true
        wait "$dead" 2>/dev/null || true
        trap 'rm -rf "${ST_TMP:-}"' EXIT
        st_sentinel "$tmp/dead.json" 65535 "$dead" "$((now - 60))" '[]'
        v=$(teardown_verdict "$tmp/dead.json")
        case "$v" in
        leaked:pid-dead)
            echo "ok:   RED — a sentinel naming a dead pid is a stale sentinel, not a hold (the arm dies here)"
            ;;
        *)
            echo "FAIL: a dead-pid sentinel did not reach the leak branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 7. LEAKED, no answer at all: a live pid whose port is closed. Unobservable is a red.
        closed="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
        st_sentinel "$tmp/closed.json" "$closed" "$$" "$((now - 60))" '[]'
        v=$(teardown_verdict "$tmp/closed.json")
        case "$v" in
        leaked:unobservable:*)
            echo "ok:   RED — a node that does not answer /ready is unobservable, never a hold (the arm dies here)"
            ;;
        *)
            echo "FAIL: an unanswerable address did not reach the unobservable branch (got '$v')"; fails=$((fails + 1))
            ;;
        esac

        # 8. REMOVED: the pre-#364 invariant, still the answer for every non-setup node.
        v=$(teardown_verdict "$tmp/no-such-sentinel.json")
        [ "$v" = "removed" ] &&
            echo "ok:   GREEN — an absent sentinel is the REMOVED branch (teardown as before)" ||
            { echo "FAIL: an absent sentinel did not read as removed (got '$v')"; fails=$((fails + 1)); }
    fi

    if [ "$fails" -eq 0 ]; then
        echo "SELF-TEST PASS: member set (both directions), every transcript gate, the bind witness (reader, every verdict branch, and the probe against a closed port), and the teardown classifier (held / Active-leak / past-cap / no-verdict / live-claim / dead-pid / unobservable / removed) are load-bearing"
        return 0
    fi
    echo "SELF-TEST FAIL: $fails case(s)"
    return 1
}

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --self-test) self_test; exit $? ;;
        --keep)      KEEP=1; shift ;;
        -h | --help) usage; exit 0 ;;
        -*)          pre_refuse "usage error: unknown option '$1'" 2 ;;
        *)           [ -z "$ART" ] || pre_refuse "usage error: more than one artifact given" 2
                     ART=$1; shift ;;
    esac
done
[ -n "$ART" ] || { usage; pre_refuse "no artifact given (usage: <artifact.tar.gz>)"; }
[ -f "$ART" ] || pre_refuse "artifact not found: $ART — this smoke installs a REAL tarball, it builds nothing" 2

host_guard

SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-darwin-session.XXXXXX")"
# The sandbox HOME, held as its own value so the cleanup probe below never spells a
# home-shaped literal (publish-gate's internal-class scan reads `/h`+`ome/<name>/` as a
# real local path; this path is CONSTRUCTED under $SB and belongs to no user).
SBHOME="$SB/home"
cleanup() {
    # Best-effort teardown so a red arm cannot leave a node running on the operator's machine.
    if [ -x "${SB:-}/prefix/bin/jack" ] && [ -f "${SBHOME:-}/.jack/sage/jack-node.json" ]; then
        env -i HOME="$SBHOME" JACK_CONFIG_DIR="$SBHOME/.jack" PATH="$SB/prefix/bin:$MIN_PATH" \
            TMPDIR="$SB/tmp" "$SB/prefix/bin/jack" sage stop >/dev/null 2>&1 || true
    fi
    if [ "$KEEP" = 1 ]; then say "sandbox kept at $SB"; else rm -rf "$SB"; fi
}
trap cleanup EXIT

say "artifact  $ART"
say "host      $(uname -s) $(uname -m)"
run_session "$ART" "$SB"
