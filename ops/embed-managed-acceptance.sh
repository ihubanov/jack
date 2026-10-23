#!/usr/bin/env bash
# embed-managed-acceptance.sh — executed acceptance for jack issue #226.
#
# Two arms, each with the install half and the run half, plus a required
# negative control on the assertion machinery:
#
#   ARM 1 (semantic):  install with JACK_EMBED_URL naming a loopback
#       OpenAI-compatible stub.  Assert <prefix>/etc/jack/embed-managed.json
#       IS written and carries a url + model, then run the INSTALLED binary
#       and assert it reports recall_mode=semantic_only / semantic_degraded=false.
#
#   ARM 2 (keyword):   a second fresh prefix, no JACK_EMBED_URL.  Assert the
#       install writes NO embed-managed.json and prints the KEYWORD-ONLY line
#       verbatim, then run the installed binary and assert
#       recall_mode=keyword_only / semantic_degraded=true.
#
#   NEGATIVE CONTROL:  a planted record asserting semantic_only while no
#       embedder is configured MUST make assert_mode() fail (non-zero exit).
#       The same function must PASS the consistent keyword_only record.  If
#       the control does not fail, this script fails: the arms would prove
#       nothing.
#
# Usage:
#   embed-managed-acceptance.sh --tarball PATH [--scratch DIR] [--keep]
#
# Env:
#   JACK_TARBALL   release tarball (jack-<ver>-linux-x64.tar.gz) if --tarball
#                  is omitted.  CI should pass the build job's artifact.
#   JACK_226_SCRATCH  scratch dir if --scratch is omitted (default: mktemp -d).
#
# Exit: 0 all assertions passed; 1 an assertion failed (incl. a vacuous control);
#       2 usage/preflight; 3 BLOCKED — the installed binary exposes no surface
#       carrying recall_mode/semantic_degraded, so the run-half assertion cannot
#       be made.  Exit 3 is a RED gate on purpose: do not let CI report an
#       acceptance it could not measure (#217 defect class).
#
# SAFETY: every installed-jack invocation runs with `env -i` and
# JACK_JUDGE_URL pointed at the loopback stub this script owns.  It never
# contacts the operator's live judge (127.0.0.1:8791) or any live SAGE node.
# JACK_SAGE_BIN is set to a nonexistent path so jack cannot start a real node.
#
# No absolute host paths are baked in: the scratch dir, prefixes, stub and logs
# all live under $SCRATCH.

set -euo pipefail

PROG=embed-managed-acceptance
TARBALL=${JACK_TARBALL:-}
SCRATCH=${JACK_226_SCRATCH:-}
KEEP=0

say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "FAIL: $*"; exit 1; }

usage() {
    sed -n '2,45p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --tarball) TARBALL=${2:-}; shift 2 ;;
        --scratch) SCRATCH=${2:-}; shift 2 ;;
        --keep) KEEP=1; shift ;;
        -h|--help) usage ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ -n "$TARBALL" ] || { say "no tarball: pass --tarball or set JACK_TARBALL"; exit 2; }
[ -f "$TARBALL" ] || die "tarball not found: $TARBALL"
if [ -z "$SCRATCH" ]; then
    SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/jack-226.XXXXXX")
fi
mkdir -p "$SCRATCH"
SCRATCH=$(cd "$SCRATCH" && pwd)
[ "$SCRATCH" != "/" ] || die "refusing to use / as scratch"
mkdir -p "$SCRATCH/tmp"

BUNDLE="$SCRATCH/bundle"
PREFIX1="$SCRATCH/prefix-semantic"
PREFIX2="$SCRATCH/prefix-keyword"
HOME1="$SCRATCH/home-semantic"
HOME2="$SCRATCH/home-keyword"
STUB_DIR="$SCRATCH/stub"
EMBED_PID=""
NODE_PID=""
FAILED=0

cleanup() {
    local pid
    for pid in "$EMBED_PID" "$NODE_PID"; do
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    if [ "$FAILED" -ne 0 ]; then
        say "artifacts kept for the failed run at $SCRATCH"
    fi
}
trap cleanup EXIT

# ---------------------------------------------------------------- assertions

fail() { say "ASSERTION FAILED: $*"; FAILED=1; exit 1; }

# assert_mode OBSERVATION_JSON EXPECT_MODE EXPECT_DEGRADED EMBED_CONFIGURED
#
# Reads a report record and checks its declared mode against the expected
# values AND against the independently measured config predicate.  The second
# check is the negative control: a record that claims `semantic_only` while no
# embedder is configured is inconsistent, and this function MUST reject it.
assert_mode() {
    local file=$1 want_mode=$2 want_degraded=$3 embed_configured=$4
    python3 - "$file" "$want_mode" "$want_degraded" "$embed_configured" <<'PY'
import json, sys
path, want_mode, want_degraded, embed = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
rec = json.load(open(path))
# Accept the record at top level or under a tool-result `data` object.
data = rec.get("data") if isinstance(rec.get("data"), dict) else rec
mode = data.get("recall_mode", rec.get("recall_mode"))
degraded = data.get("semantic_degraded", rec.get("semantic_degraded"))
if mode is None or degraded is None:
    print(f"FAIL: record has no recall_mode/semantic_degraded: {json.dumps(rec)[:300]}")
    sys.exit(1)
embed = embed == "true"
if mode == "semantic_only" and not embed:
    print("FAIL: inconsistent record — it asserts recall_mode=semantic_only "
          "while no embedder is configured (no embed-managed.json)")
    sys.exit(1)
if mode != want_mode:
    print(f"FAIL: recall_mode={mode!r}, expected {want_mode!r}")
    sys.exit(1)
if bool(degraded) != (want_degraded == "true"):
    print(f"FAIL: semantic_degraded={degraded!r}, expected {want_degraded}")
    sys.exit(1)
print(f"PASS: recall_mode={mode} semantic_degraded={str(bool(degraded)).lower()}")
PY
}

# --------------------------------------------------------------- stub server

# start_stub NAME -> sets <NAME>_URL / <NAME>_PID.  Two independent loopback
# stubs are used so the arm difference is VISIBLE on the wire:
#   EMBED (the URL install records): GET /v1/models probe, arm 1's /v1/embed
#   NODE  (JACK_SAGE_URL):            /v1/memory/query always; /v1/embed only
#                                     when no embedder is configured (arm 2)
start_stub() {
    local name=$1
    local dir="$STUB_DIR/$name"
    mkdir -p "$dir"
    : >"$dir/requests.jsonl"
    cat >"$STUB_DIR/stub.py" <<'PY'
import json, sys, threading
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT_FILE, LOG_FILE, DIM = sys.argv[1], sys.argv[2], 1536
lock = threading.Lock()

def log(entry):
    entry["ts"] = datetime.now(timezone.utc).isoformat()
    with lock, open(LOG_FILE, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, separators=(",", ":")) + "\n")

def wire_record():
    # The top-level recall_mode/semantic_degraded are a PLANTED record: the
    # node asserts the semantic mode.  WireQueryResponse ignores unknown
    # fields, so the client must derive the mode from its own config.
    return {
        "results": [{
            "memory_id": "11111111-1111-1111-1111-111111111111",
            "submitting_agent": "aa" * 32,
            "content": "stub recall record for #226 acceptance",
            "content_hash": "bb" * 32,
            "memory_type": "fact", "domain_tag": "jack-dev",
            "confidence_score": 0.9, "initial_confidence": 0.9,
            "corroboration_count": 0, "challenge_count": 0,
            "evidence_counts_available": True, "classification": 0,
            "status": "committed", "created_at": "2026-10-22T00:00:00Z",
            "committed_at": "2026-10-22T00:00:00Z", "source_kind": "local_native",
        }],
        "total_count": 1,
        "filtered": {"by": ["confidence_floor"], "confidence_floor": 0.7,
                     "hidden_by_confidence_floor": 0},
        "recall_mode": "semantic_only",
        "semantic_degraded": False,
    }

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def _body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""
    def _send(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def _log(self, body):
        log({"method": self.command, "path": self.path,
             "headers": {k: ("<redacted>" if "authorization" in k.lower() else v)
                         for k, v in self.headers.items()},
             "body_len": len(body), "body": body.decode("utf-8", "replace")[:400]})
    def do_GET(self):
        self._log(b"")
        if self.path == "/v1/models":
            self._send(200, {"object": "list", "data": [
                {"id": "stub-embed-model", "object": "model", "owned_by": "stub"}]})
        elif self.path in ("/health", "/v1/health"):
            self._send(200, {"status": "ok"})
        else:
            self._send(404, {"error": "stub: no GET route " + self.path})
    def do_POST(self):
        body = self._body()
        self._log(body)
        if self.path == "/v1/embeddings":
            self._send(200, {"object": "list", "model": "stub-embed-model",
                             "data": [{"object": "embedding", "index": 0,
                                       "embedding": [0.01] * DIM}]})
        elif self.path == "/v1/embed":
            self._send(200, {"embedding": [0.01] * DIM, "len": DIM})
        elif self.path == "/v1/memory/query":
            self._send(200, wire_record())
        elif self.path == "/v1/memory/submit":
            self._send(200, {"memory_id": "22222222-2222-2222-2222-222222222222"})
        else:
            self._send(404, {"error": "stub: no POST route " + self.path})
    def log_message(self, *args):
        pass

srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
open(PORT_FILE, "w").write(str(srv.server_address[1]))
srv.serve_forever()
PY
    python3 "$STUB_DIR/stub.py" "$dir/port" "$dir/requests.jsonl" >"$dir/server.out" 2>&1 &
    local pid=$!
    local i
    for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
        [ -s "$dir/port" ] && break
        sleep 0.2
    done
    [ -s "$dir/port" ] || die "$name stub did not start"
    local port url
    port=$(cat "$dir/port")
    url="http://127.0.0.1:$port"
    # Refuse the operator's live judge, by construction.
    case "$url" in
        *:8791) die "stub URL is the operator's live judge port" ;;
    esac
    case "$name" in
        embed) EMBED_URL=$url; EMBED_PID=$pid ;;
        node)  NODE_URL=$url;  NODE_PID=$pid ;;
        *) die "unknown stub name: $name" ;;
    esac
}

# ------------------------------------------------------------- install arms

extract_bundle() {
    rm -rf "$BUNDLE"
    mkdir -p "$BUNDLE"
    tar -xzf "$TARBALL" -C "$BUNDLE"
    [ -x "$BUNDLE/jack" ] || die "bundle has no executable jack"
    [ -f "$BUNDLE/install.sh" ] || die "bundle has no install.sh"
}

install_prefix() {
    local prefix=$1 home=$2 embed_url=${3:-}
    local rc=0
    rm -rf "$prefix" "$home"
    mkdir -p "$home" "$SCRATCH/tmp"
    # `|| rc=$?` rather than a bare call: under `set -e` a failing install would abort before the
    # log is printed, hiding the reason it failed.
    if [ -n "$embed_url" ]; then
        env -i PATH=/usr/bin:/bin HOME="$home" \
            JACK_JUDGE_URL="$EMBED_URL" JACK_EMBED_URL="$embed_url" \
            NO_PROXY=127.0.0.1,localhost \
            TMPDIR="$SCRATCH/tmp" \
            bash "$BUNDLE/install.sh" --prefix "$prefix" \
            >"$prefix.install.log" 2>&1 || rc=$?
    else
        env -i PATH=/usr/bin:/bin HOME="$home" \
            JACK_JUDGE_URL="$NODE_URL" \
            NO_PROXY=127.0.0.1,localhost \
            TMPDIR="$SCRATCH/tmp" \
            bash "$BUNDLE/install.sh" --prefix "$prefix" \
            >"$prefix.install.log" 2>&1 || rc=$?
    fi
    [ "$rc" -eq 0 ] || { say "install failed (rc=$rc); log:"; cat "$prefix.install.log" >&2; return 1; }
    return 0
}

# Prepare a HOME whose sentinel makes Jack's ownership check accept the stub as
# "Jack's own node" (owns_url requires a live sentinel + a live address).  This
# is what lets the installed binary use the stub instead of starting sage-gui.
prepare_home() {
    local home=$1
    mkdir -p "$home/.jack/sage" "$SCRATCH/tmp"
    [ -f "$SCRATCH/agent.key" ] || head -c 32 /dev/urandom >"$SCRATCH/agent.key"
    local starttime node_port
    starttime=$(awk '{print $22}' "/proc/$NODE_PID/stat")
    node_port=${NODE_URL##*:}
    printf '{"pid":%s,"starttime":%s,"addr":"127.0.0.1:%s","attachers":[]}\n' \
        "$NODE_PID" "$starttime" "$node_port" >"$home/.jack/sage/jack-node.json"
}

run_installed() {
    local prefix=$1 home=$2 out=$3 query=$4
    env -i PATH=/usr/bin:/bin HOME="$home" \
        JACK_CONFIG_DIR="$home/.jack" \
        JACK_SAGE_URL="$NODE_URL" \
        SAGE_AGENT_KEY="$SCRATCH/agent.key" \
        JACK_JUDGE_URL="$NODE_URL" \
        JACK_SAGE_BIN=/nonexistent-jack-sage-bin \
        NO_PROXY=127.0.0.1,localhost \
        TMPDIR="$SCRATCH/tmp" \
        "$prefix/bin/jack" --sage-recall "$query" --json >"$out" 2>"$out.err"
}

# ---------------------------------------------------------------- controls

# The negative control: a record asserting semantic_only while the embedder is
# NOT configured must be rejected by assert_mode (non-zero).  Then the
# consistent keyword_only record must be accepted.  This is run before the
# arms so a vacuous assertion is caught even if the arms cannot run.
negative_control() {
    local planted="$SCRATCH/planted-semantic.json"
    local honest="$SCRATCH/control-keyword.json"
    printf '{"recall_mode":"semantic_only","semantic_degraded":false}\n' >"$planted"
    printf '{"recall_mode":"keyword_only","semantic_degraded":true}\n' >"$honest"
    say "NEGATIVE CONTROL: planted semantic_only record with NO embedder configured"
    if assert_mode "$planted" semantic_only false false; then
        die "control did not fail: a semantic_only claim passed with no embedder — assertions are vacuous"
    fi
    say "negative control FAILED AS REQUIRED (non-zero)"
    say "CONTROL: consistent keyword_only record with no embedder"
    assert_mode "$honest" keyword_only true false ||
        die "positive control did not pass"
}

# If a future binary grows a surface that carries the fields, assert them.
# Before this branch's wire.rs change, no surface carried them: --sage-recall
# --json printed only status/sentinel/content and --invoke-tool had no
# sage_recall tool.  The fields now ride on --sage-recall --json, so the arms
# below must be reachable; blocking here is a regression, not a scope note.
mode_surface_blocked() {
    local out=$1
    if grep -q '"recall_mode"' "$out" 2>/dev/null; then
        return 1   # a surface exists
    fi
    return 0
}

# ------------------------------------------------------------------- main

say "scratch: $SCRATCH"
say "tarball: $TARBALL"
start_stub embed
start_stub node
say "embed stub: $EMBED_URL (log: $STUB_DIR/embed/requests.jsonl)"
say "node stub:  $NODE_URL (log: $STUB_DIR/node/requests.jsonl)"
extract_bundle
negative_control

# ARM 1 install
if ! install_prefix "$PREFIX1" "$HOME1" "$EMBED_URL"; then
    die "arm 1 install failed"
fi
RECORD1="$PREFIX1/etc/jack/embed-managed.json"
[ -f "$RECORD1" ] || fail "arm 1: embed-managed.json was NOT written"
python3 - "$RECORD1" <<'PY' || fail "arm 1: embed-managed.json lacks url/model"
import json, sys
r = json.load(open(sys.argv[1]))
assert r.get("url"), "no url"
assert r.get("model"), "no model"
print(f"arm1 record: url={r['url']} model={r['model']}")
PY
grep -q 'SAGE recall will run semantically' "$PREFIX1.install.log" ||
    fail "arm 1: install did not say recall will run semantically"
say "ARM 1 install: PASS (record written: $(cat "$RECORD1"))"

# ARM 2 install
if ! install_prefix "$PREFIX2" "$HOME2"; then
    die "arm 2 install failed"
fi
RECORD2="$PREFIX2/etc/jack/embed-managed.json"
[ ! -e "$RECORD2" ] || fail "arm 2: embed-managed.json exists but no endpoint was named"
KEYWORD_LINE='no embedding endpoint named — SAGE recall will be KEYWORD-ONLY. Name one with JACK_EMBED_URL (an OpenAI-compatible base, e.g. http://host:9501) and re-run to enable semantic recall.'
grep -qF "$KEYWORD_LINE" "$PREFIX2.install.log" ||
    fail "arm 2: install did not print the KEYWORD-ONLY line"
say "ARM 2 install: PASS (no record; verbatim line printed)"

# ARM 1 run
prepare_home "$HOME1"
run_installed "$PREFIX1" "$HOME1" "$SCRATCH/arm1-recall.json" "probe-arm1" ||
    fail "arm 1: installed binary recall failed"
MODE1="$SCRATCH/arm1-mode.json"
python3 - "$SCRATCH/arm1-recall.json" "$MODE1" <<'PY'
import json, sys
src, dst = sys.argv[1], sys.argv[2]
rec = json.load(open(src))
data = rec.get("data") if isinstance(rec.get("data"), dict) else rec
out = {"recall_mode": data.get("recall_mode"), "semantic_degraded": data.get("semantic_degraded")}
json.dump(out, open(dst, "w"))
PY
grep -q '"sentinel":"\[\[SAGE:MEMORY\]\]"' "$SCRATCH/arm1-recall.json" ||
    fail "arm 1: the live recall did not reach the stub (no sentinel)"

# Prove the wire behaved per arm.  The two stubs are independent, so the
# recorded embedder URL vs the node URL is measurable:
#   arm 1 (record adopted): /v1/embed -> EMBED stub, /v1/memory/query -> NODE
#   arm 2 (no record):      /v1/embed -> NODE stub,  /v1/memory/query -> NODE
python3 - "$STUB_DIR/embed/requests.jsonl" "$STUB_DIR/node/requests.jsonl" arm1 <<'PY' || fail "arm 1 wire did not adopt the managed embedder URL"
import json, sys
e = [json.loads(l)["path"] for l in open(sys.argv[1]) if l.strip()]
n = [json.loads(l)["path"] for l in open(sys.argv[2]) if l.strip()]
assert e.count("/v1/models") >= 1, ("install probe missing on embed stub", e)
assert e.count("/v1/embed") == 1, ("arm1 embed not on the managed URL", e)
assert "/v1/memory/query" not in e, ("arm1 query leaked to the embed stub", e)
assert n.count("/v1/memory/query") >= 1, ("arm1 query missing on node stub", n)
assert "/v1/embed" not in n, ("arm1 embed did not use the record", n)
print("arm1 embed stub:", e)
print("arm1 node stub: ", n)
PY
EMBED_BEFORE=$(grep -c '"path":"/v1/embed"' "$STUB_DIR/embed/requests.jsonl" || true)
say "ARM 1 run: adopted the managed URL (embed -> embed stub, query -> node)"

# ARM 2 run
prepare_home "$HOME2"
run_installed "$PREFIX2" "$HOME2" "$SCRATCH/arm2-recall.json" "probe-arm2" ||
    fail "arm 2: installed binary recall failed"
MODE2="$SCRATCH/arm2-mode.json"
python3 - "$SCRATCH/arm2-recall.json" "$MODE2" <<'PY'
import json, sys
src, dst = sys.argv[1], sys.argv[2]
rec = json.load(open(src))
data = rec.get("data") if isinstance(rec.get("data"), dict) else rec
out = {"recall_mode": data.get("recall_mode"), "semantic_degraded": data.get("semantic_degraded")}
json.dump(out, open(dst, "w"))
PY
grep -q '"sentinel":"\[\[SAGE:MEMORY\]\]"' "$SCRATCH/arm2-recall.json" ||
    fail "arm 2: the live recall did not reach the stub (no sentinel)"

# Assert arm 2's fallback behaviour.
python3 - "$STUB_DIR/embed/requests.jsonl" "$STUB_DIR/node/requests.jsonl" "$EMBED_BEFORE" arm2 <<'PY' || fail "arm 2 wire did not fall back to the node endpoint"
import json, sys
e = [json.loads(l)["path"] for l in open(sys.argv[1]) if l.strip()]
n = [json.loads(l)["path"] for l in open(sys.argv[2]) if l.strip()]
assert e.count("/v1/embed") == int(sys.argv[3]), ("arm2 embed reached the embed stub", e)
assert n.count("/v1/embed") >= 1, ("arm2 embed missing on the node", n)
assert n.count("/v1/memory/query") >= 2, ("arm2 query missing on the node", n)
print("arm2 embed stub:", e)
print("arm2 node stub: ", n)
PY
say "ARM 2 run: fell back to the node endpoint (no recorded embedder)"

# The requested report surface.  On main no CLI surface carries the fields.
if mode_surface_blocked "$SCRATCH/arm1-recall.json"; then
    say "BLOCKED: the installed binary exposes NO surface carrying"
    say "  recall_mode/semantic_degraded. --sage-recall --json prints only"
    say "  status/sentinel/content, and --invoke-tool has no sage_recall tool."
    say "  The install halves are proven; the run-half report is unmeasurable."
    say "artifacts: $SCRATCH"
    FAILED=1
    exit 3
fi

# If we get here a surface exists: assert both arms.
say "report surface found; asserting modes"
assert_mode "$MODE1" semantic_only false true || fail "arm 1: wrong mode"
assert_mode "$MODE2" keyword_only true false || fail "arm 2: wrong mode"

say "PASS: both arms (install + run) and the negative control"
say "artifacts: $SCRATCH"
