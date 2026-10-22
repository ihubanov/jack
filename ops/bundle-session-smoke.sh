#!/usr/bin/env bash
# Bundle SESSION smoke (#272) — one session where the shipped `jack` drives the shipped components.
#
# bundle-smoke.sh proves the artifact INSTALLS and every component answers in isolation. This one
# proves they are JOINED: a single `jack -p` turn, run from the artifact's own install, that
#   (1) recalls/stores through the bundled SAGE node (`sage_turn`, observed IN the transcript), and
#   (2) makes the bundled Hunch judge answer (`jack-hunch` -> hunch.pyz -> a loopback backend stub,
#       observed AT the stub because jack's verdict is deliberately not printed).
#
# Layout of the turn, and why it is two model rounds: jack judges the user turn at the END of an
# iteration, fire-and-forget on a detached thread (crates/jack-core/src/agent.rs:1205-1221). With
# one round the process can exit before the child spawns. The stub model therefore asks for
# `sage_turn` on round 1 (which ends the iteration and starts the judge) and answers text on round
# 2 after a deliberate pause, so the judge gets a deterministic window before exit.
#
# WHAT THIS DOES NOT PROVE, stated so no one reads it as more: jack does not print the judge's
# verdict at all (`log_pins(None, ...)`, agent.rs:1219), and an unprovisioned judge is fail-open by
# design (`NoTransport`, crates/jack-dynmem/src/thread_judge.rs:237-252, selected at :390-393) with
# no warning line. So "the judge ANSWERED from the artifact" is asserted at the backend stub; the
# NEGATIVE control below is the script's own verdict going red when the child is removed.
#
# Everything is loopback and sandboxed: a fresh HOME, a fresh SAGE_HOME under it, ports allocated
# by the stubs (bind :0), no inherited environment (env -i). Nothing off-host is reachable — which
# is also the CI shape (`before_script: []`), so an accidental egress shows up as a loud failure.
#
# SIX NUMBERED SECTIONS, and only the last is a gate about the INSTALL. Sections 3-5 run the turn
# under judge env (`JACK_JUDGE_MODE=library`, `JACK_JUDGE_CHILD=<prefix>/bin/jack-hunch`); that
# proves the pieces COMPOSE, not that an installed jack reaches them on its own. Section 6 drops
# EVERY judge PATH/MODE knob (`JACK_JUDGE_MODE`/`HUNCH_MODE`, `_CHILD`, `_MANAGED_CONFIG`,
# `_MANIFEST`, `_URL`, `_MODEL`, `_API_KEY` — crates/jack-config/src/lib.rs:191-215, judge.rs:42)
# and keeps only the user-config model wire, with the judge's backend endpoint in the managed config
# FILE. The turn must still land a `JUDGED` line at the stub.
#
# The token `SMOKE ARM <n>` names the SECTION, not a claim: a red then says which stage failed.
#
# Usage:
#   ops/bundle-session-smoke.sh <artifact.tar.gz> [--keep]
#
# Env: JACK_BUNDLE_ARTIFACT   alternative to the positional argument
#      SMOKE_TOKEN_LOG        token log (default ${CI_PROJECT_DIR:-/tmp}/smoke-tokens.log)
# Exit: 0 PASS, 1 FAIL (an arm ran and its assertion did not hold), 2 usage, 3 PREFLIGHT REFUSED
#       (environment/invocation, before any arm — no verdict), 4 DECLINED (an arm could not run
#       here — e.g. a LIVE service on the default judge port, a missing python3, a filesystem too
#       small for the archive). The exit code is secondary: the LAST `SMOKE` line is the verdict.

set -euo pipefail

PROG=bundle-session-smoke
# ONE STREAM: every line this script prints — tokens and prose — goes to stderr via `say()`.
# Do NOT add stdout prose. The CI block classifies from the token log and aligns it against a
# `2>&1` capture; splitting the streams makes that alignment stop being ordered.
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }

# --- output contract: ONE TOKEN per terminating path; nothing is inferred from rc ------------
# A CI block cannot classify a red from the exit code alone ("3 = host / 1 = link broken" is a
# convention it would inherit, not verify), and a non-zero with no token is indistinguishable from
# a runner kill. Every terminating path therefore ends on exactly one of:
#   SMOKE PREFLIGHT REFUSED <reason>  before any arm — environment/invocation, no verdict (rc 3)
#   SMOKE ARM <n> FAIL <text>         arm n ran and its assertion did not hold — PRODUCT (rc 1)
#   SMOKE ARM <n> REFUSED <reason>    arm n never ran — host/environment declined it (rc 4)
#   SMOKE ARM <n> PASS                 per-arm progress, so the log names the arm that ran
#   SMOKE PASS                         terminal success
#
# These five are the whole vocabulary. The CI classifier (`.gitlab-ci.yml`, `bundle-session-smoke:`)
# has one arm for each token above and NO arm for a token this script does not emit: a token named
# here but never emitted would be a contract neither side honours.
# Tokens bypass `say()` so `^SMOKE` anchors. Each is appended to $SMOKE_TOKEN_LOG FIRST and written
# to stderr SECOND: a kill between the two leaves the oracle, not only the trace. The append is
# best-effort — the log is a witness, never a dependency of the run (a `set -e` abort inside the
# emitter would kill the assertion that was about to report its own result).
TOKEN_LOG="${SMOKE_TOKEN_LOG:-${CI_PROJECT_DIR:-/tmp}/smoke-tokens.log}"
tok() {
    local line="SMOKE $*"
    { printf '%s\n' "$line" >>"$TOKEN_LOG"; } 2>/dev/null || true
    printf '%s\n' "$line" >&2
}
# Truncate BEFORE the first token so a run cannot classify against a previous run's file. The
# caller's *verified* `rm -f` is the guarantee (anti-laundering); this is the belt for a hand run, a
# second invocation in one job, or a caller that drops its rm. Neither is redundant.
# An unwritable log is an ENVIRONMENT refusal, not an abort: under `set -e` a bare redirect would
# die before the preflight token, and the row would read "interrupted" — the misclassification the
# tokens exist to remove.
if ! : >"$TOKEN_LOG" 2>/dev/null; then
    printf 'SMOKE PREFLIGHT REFUSED token log not writable: %s\n' "$TOKEN_LOG" >&2
    exit 3
fi

ARM=0
start_arm() { ARM=$1; }
pass_arm() { tok "ARM $ARM PASS"; }
die() { tok "ARM $ARM FAIL $1"; exit "${2:-1}"; }
pre_refuse() { tok "PREFLIGHT REFUSED $1"; exit "${2:-3}"; }
# An ARM that declines to run is not a preflight refusal and not a product red: the arm never made
# its assertion, because the host could not supply what it needs. rc 4 keeps `3 ⇒ preflight` true.
refuse() { tok "ARM $ARM REFUSED $1"; exit "${2:-4}"; }

# Usage is the header above the code, so it cannot drift out of range when the header grows.
usage() { sed -n '/^set -euo pipefail$/q;2,$p' "$0" | sed 's/^# \{0,1\}//'; }

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --keep)    KEEP=1; shift ;;
        -h|--help) usage; exit 0 ;;   # humans only: the CI block never passes it (rc 0 iff PASS)
        -*)        pre_refuse "usage error: unknown option '$1'" 2 ;;
        *)         [ -z "$ART" ] || pre_refuse "usage error: more than one artifact given" 2
                   ART=$1; shift ;;
    esac
done
[ -n "$ART" ] || { usage; pre_refuse "no artifact given (usage: <artifact.tar.gz>)" 2; }
[ -f "$ART" ] || pre_refuse "artifact not found: $ART — this smoke installs a REAL tarball, it builds nothing" 2

# PREFLIGHT, not an arm: the 8791 guard is host state, independent of the artifact, so it must
# refuse in milliseconds instead of after a session, a SAGE turn and a judge round-trip. With no
# judge env the compiled default is http://127.0.0.1:8791 (judge.rs:36); a fall-through would fire
# at a service we do not own. A CI runner has nothing there, so the defaults arm still runs where
# it must. Pure local read of the kernel's listening-socket table: no packet is sent.
port_is_listening() {
    local hex
    hex="$(printf '%04X' "$1")"
    awk -v port=":$hex" '
        FNR > 1 && $2 ~ port "$" && $4 == "0A" { found = 1 }
        END { exit(found ? 0 : 1) }
    ' /proc/net/tcp /proc/net/tcp6 2>/dev/null
}
if port_is_listening 8791; then
    pre_refuse "something is LISTENING on 127.0.0.1:8791; the no-env arm would fall through to the Http default and fire at it. Run this arm in CI (clean runner)." 3
fi

SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-session-smoke.XXXXXX")"
PIDS=()
cleanup() {
    for pid in "${PIDS[@]:-}"; do kill "$pid" 2>/dev/null || true; done
    # Jack's `ensure()` starts the bundled node as a detached sentinel-managed daemon; the path is
    # unique to this sandbox, so this can only reap OUR node.
    pkill -f -- "$SB/prefix/bin/sage-gui" 2>/dev/null || true
    if [ "$KEEP" = 1 ]; then say "sandbox kept at $SB"; else rm -rf "$SB"; fi
}
trap cleanup EXIT

HOME_DIR="$SB/home"
PREFIX="$SB/prefix"
TMPDIR_SB="$SB/tmp"
UNPACK="$SB/artifact"
WORK="$SB/work"
STUBS="$SB/stubs"
mkdir -p "$HOME_DIR" "$TMPDIR_SB" "$UNPACK" "$WORK" "$STUBS"

MIN_PATH="/usr/local/bin:/usr/bin:/bin"
# Every invocation of the SHIPPED binary in an arm is bounded. Without it a turn that never
# returns ends on the 60-minute job timeout, and a killed job never reaches the classifier — the
# row is lost instead of becoming a RED that carries its own bound. `--kill-after` covers a binary
# that ignores TERM. The bound is an INSTRUMENT, not a verdict: rc 124 is a FAIL whose text names
# the number, and a kill nobody here caused (rc 128+n) is an ARM REFUSED, never a product red.
TURN_BOUND=300
say "artifact  $ART"
say "sandbox   $SB"

# --- 1. unpack + install from the artifact alone -------------------------------------------
start_arm 1
if ! tar -xzf "$ART" -C "$UNPACK" 2>"$SB/unpack.err"; then
    sed 's/^/  /' "$SB/unpack.err" >&2 || true
    # Disk-full is the environment declining, not the artifact failing: the same bytes extract on a
    # runner with space. Discriminate with two facts rather than tar's message — the archive still
    # LISTS (so it is readable, not corrupt), and what is free under $UNPACK is smaller than the
    # member total (so it could not have fit). A corrupt archive fails the listing and stays a red.
    need="$( { tar -tvzf "$ART" 2>/dev/null || true; } | awk '{ s += $3 } END { print s + 0 }')"
    avail="$(df -Pk "$UNPACK" 2>/dev/null | awk 'NR == 2 { print $4 * 1024 }')"
    if [ "${need:-0}" -gt 0 ] && [ "${avail:-0}" -gt 0 ] && [ "$avail" -lt "$need" ]; then
        refuse "unpack: $ART lists fine but needs $need bytes with only $avail free under $UNPACK"
    fi
    die "unpack failed: $ART"
fi
[ -f "$UNPACK/install.sh" ] || die "artifact carries no install.sh — not a bundle artifact"
for f in jack sage-gui hunch.pyz bundle.lock; do
    [ -e "$UNPACK/$f" ] || die "artifact is missing $f — not a full bundle (see #269 A1)"
done
command -v python3 >/dev/null 2>&1 ||
    refuse "python3 not on PATH — the bundled judge cannot run, so this arm asserts nothing here"
# The bound below is only real if the binary that enforces it is on the SAME PATH the arms use.
PATH="$MIN_PATH" command -v timeout >/dev/null 2>&1 ||
    refuse "coreutils timeout is not on the runner's PATH — the shipped binary cannot be bounded, so a hang would consume the job instead of emitting a token"

if ! env -i HOME="$HOME_DIR" PATH="$MIN_PATH" TMPDIR="$TMPDIR_SB" \
        sh "$UNPACK/install.sh" --prefix "$PREFIX"; then
    die "install.sh FAILED from the artifact alone (see its message above for the component)"
fi
for f in "$PREFIX/bin/jack" "$PREFIX/bin/sage-gui" "$PREFIX/bin/jack-hunch" "$PREFIX/lib/jack/hunch.pyz"; do
    [ -e "$f" ] || die "missing component: $f"
done
say "installed jack + sage-gui + hunch.pyz + jack-hunch from the artifact"
pass_arm

# --- 2. loopback stubs: the model wire and the judge's OpenAI backend ------------------------
start_arm 2
# Model stub: a turn's FIRST request asks for `sage_turn`; its follow-up answers text after a pause.
cat > "$STUBS/model_stub.py" <<'PY'
import json, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file, rounds_file, pause = sys.argv[1], sys.argv[2], float(sys.argv[3])
rounds = 0

def tool_turn():
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "msg-1", "type": "message",
            "role": "assistant", "content": [], "model": "smoke-model", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_sage", "name": "sage_turn", "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta",
                      "partial_json": json.dumps({"topic": "bundle session smoke"})}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join("event: %s\ndata: %s\n\n" % (n, json.dumps(d)) for n, d in events)

def text_turn():
    events = [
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
    ]
    return "".join("event: %s\ndata: %s\n\n" % (n, json.dumps(d)) for n, d in events)

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_a): pass
    def do_POST(self):  # noqa: N802
        global rounds
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        rounds += 1
        with open(rounds_file, "a", encoding="utf-8") as fh:
            fh.write("ROUND %d\n" % rounds)
        # Stateless per REQUEST, not per server, so every arm gets the same first round. A follow-up
        # request already carries the assistant's tool_use turn; a turn's first request has only
        # user messages.
        try:
            msgs = json.loads(body or b"{}").get("messages") or []
        except ValueError:
            msgs = []
        if any(m.get("role") == "assistant" for m in msgs):
            # The pause is not a race workaround: it makes the judge's window deterministic.
            time.sleep(pause)
            payload = text_turn()
        else:
            payload = tool_turn()
        raw = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()

server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(port_file, "w", encoding="utf-8") as fh:
    fh.write(str(server.server_address[1]))
server.serve_forever()
PY

# Judge backend stub: OpenAI-compatible. Only a constrained Y/N call counts as an ANSWER (hunch's
# mode="auto" probe is unconstrained and gets a 400, exactly as ops/hunch-child-contract-test.py).
cat > "$STUBS/judge_stub.py" <<'PY'
import json, math, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file, log_file, yes = sys.argv[1], sys.argv[2], float(sys.argv[3])

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_a): pass
    def _send(self, code, body):
        raw = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def do_POST(self):  # noqa: N802
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if self.path != "/v1/chat/completions":
            self._send(404, {"error": self.path}); return
        if (body.get("structured_outputs") or {}).get("choice") != ["Y", "N"]:
            self._send(400, {"error": "not a constrained Y/N call"}); return
        with open(log_file, "a", encoding="utf-8") as fh:
            fh.write("JUDGED %s\n" % json.dumps({"model": body.get("model")}))
        self._send(200, {
            "id": "stub", "model": body.get("model"),
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "Y"},
                         "finish_reason": "stop",
                         "logprobs": {"content": [{"token": "Y", "logprob": math.log(yes),
                            "top_logprobs": [{"token": "Y", "logprob": math.log(yes)},
                                             {"token": "N", "logprob": math.log(1 - yes)}]}]}}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 1},
        })

server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(port_file, "w", encoding="utf-8") as fh:
    fh.write(str(server.server_address[1]))
server.serve_forever()
PY

MODEL_PORT_FILE="$SB/model.port"
JUDGE_PORT_FILE="$SB/judge.port"
MODEL_ROUNDS="$SB/model.rounds"
# Sets JUDGE_STUB_URL in the CALLER's shell; it must NOT echo its URL. Called as
# `$(judge_stub …)` the backgrounded stub inherits the substitution's stdout and holds it open for
# its whole lifetime, so the substitution never sees EOF, the URL is never assigned, and `jack` is
# never launched — the 72598/72650 deadlock (11.5 and 28 minutes, unblocked only by a cancel that
# killed the stub). No run of this script ever produced a verdict on its own; both verdicts in the
# record were cancel-manufactured, and arms 1 and 2 are the only arms ever observed by anyone.
# Running in the caller's shell also keeps `PIDS+=($!)` real: inside a substitution it appends to
# a subshell copy, so `cleanup` could not reap the stub either.
judge_stub() {
    # $1 = log file; a fresh stub per arm so a negative control cannot read the positive arm's log.
    local log=$1 port_file="$1.port"
    rm -f "$port_file" "$log"
    python3 "$STUBS/judge_stub.py" "$port_file" "$log" 0.9 </dev/null >/dev/null &
    PIDS+=($!)
    wait_port "$port_file"
    JUDGE_STUB_URL="http://127.0.0.1:$(cat "$port_file")"
}
wait_port() {
    local tries=0
    while [ ! -s "$1" ]; do
        tries=$((tries + 1))
        [ "$tries" -lt 100 ] ||
            refuse "a loopback stub did not start within 10s — the host could not run this arm"
        sleep 0.1
    done
}

rm -f "$MODEL_PORT_FILE" "$MODEL_ROUNDS"
python3 "$STUBS/model_stub.py" "$MODEL_PORT_FILE" "$MODEL_ROUNDS" 3 </dev/null >/dev/null &
PIDS+=($!)
wait_port "$MODEL_PORT_FILE"
MODEL_URL="http://127.0.0.1:$(cat "$MODEL_PORT_FILE")"
say "stubs     model $MODEL_URL, judge backends allocated loopback-only"
pass_arm

# The managed config is the #224 contract: paths in env, behaviour in the file. `base_url` and
# `mode` survive jack's own rewrite (crates/jack-dynmem/src/judge_child.rs:140-171 only touches
# `model`/`ref`), and hunch.pyz reads both from it (ops/hunch-zipapp-main.py:291-297, :301-303).
write_managed() {
    cat > "$1" <<JSON
{"model": "smoke-model", "ref": "smoke", "mode": "one_token", "base_url": "$2"}
JSON
}

# --- 3. one session, run exactly as a user would --------------------------------------------
start_arm 3
run_turn() {
    # $1 = judge backend URL, $2 = judge child path, $3 = stdout file
    local judge_url=$1 child=$2 out=$3 managed="$SB/managed.json"
    write_managed "$managed" "$judge_url"
    # The turn MUST run in $WORK: that is the directory :369 recorded trust for, and the #188 gate
    # refuses any other. Without this cd the turn inherits the CI checkout (never trusted) and arms
    # 3-6 fail deterministically — a harness bug, not a product red.
    ( cd "$WORK" && env -i \
        HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        JACK_BASE_URL="$MODEL_URL" JACK_MODEL="smoke-model" JACK_API_KEY="smoke" \
        JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        JACK_JUDGE_MODE="library" JACK_JUDGE_CHILD="$child" \
        JACK_JUDGE_MANAGED_CONFIG="$managed" JACK_JUDGE_MODEL="smoke-model" \
        timeout --signal=TERM --kill-after=10 "$TURN_BOUND" \
        "$PREFIX/bin/jack" --print --output-format json \
        "Use the sage_turn tool for the topic 'bundle session smoke'." \
        >"$out" 2>"$out.err" )
}

# #188: the trust gate refuses a non-TTY run in a fresh directory by design; record it first, with
# the SAME config home the turn will use.
env -i HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        timeout --signal=TERM --kill-after=10 "$TURN_BOUND" \
        sh -c 'cd "$1" && "$2" --trust-workspace' _ "$WORK" "$PREFIX/bin/jack" \
        >/dev/null 2>&1; rc=$?
if [ "$rc" -ne 0 ]; then
    # A timeout HERE is environmental by construction: this is the trust gate, not the turn, so
    # expiry is an ARM REFUSED and never a product verdict.
    if [ "$rc" -eq 124 ]; then
        refuse "could not record workspace trust for $WORK within ${TURN_BOUND}s (timeout) — a host problem, so the turn cannot be run here"
    fi
    refuse "could not record workspace trust for $WORK — a non-TTY fresh directory (#188), so the turn cannot be run here"
fi

judge_stub "$SB/judge-positive.log"; JUDGE_URL=$JUDGE_STUB_URL
# An empty URL stops the arm HERE. Launching a turn against one is exactly how the deadlock above
# once surfaced as a product-looking transport error instead of a harness refusal.
[ -n "$JUDGE_URL" ] ||
    refuse "the judge stub published no URL — the harness could not stand its backend up, so this turn asserts nothing"

say "session   one jack turn through the shipped binary"
run_turn "$JUDGE_URL" "$PREFIX/bin/jack-hunch" "$SB/turn.json"; rc=$?
if [ "$rc" -ne 0 ]; then
    sed 's/^/  /' "$SB/turn.json.err" >&2 || true
    # The stubs' own logs are the liveness witness: an EMPTY model round log means the turn never
    # reached its wire, which is a different break from a request that was sent and failed. Say
    # EMPTY explicitly so "no request" and "no file" cannot read as the same thing.
    if [ -s "$MODEL_ROUNDS" ]; then sed 's/^/  rounds: /' "$MODEL_ROUNDS" >&2
    else say "stubs     model round log is EMPTY — no request reached the model stub"; fi
    if [ -s "$SB/judge-positive.log" ]; then sed 's/^/  judge: /' "$SB/judge-positive.log" >&2
    else say "stubs     judge stub log is EMPTY — no verdict request reached the backend"; fi
    if [ "$rc" -eq 124 ]; then
        die "the shipped jack turn did not return within ${TURN_BOUND}s (timeout; stderr above)"
    fi
    if [ "$rc" -ge 128 ]; then
        refuse "the turn was killed by signal $((rc - 128)) — external teardown, so it never made its assertion (stderr above)"
    fi
    die "the shipped jack turn FAILED (its stderr is above)"
fi
TRANSCRIPT="$(cat "$SB/turn.json")"
pass_arm

# --- 4. SAGE: observed IN the transcript ----------------------------------------------------
start_arm 4
case "$TRANSCRIPT" in
    *sage_turn*) ;;
    *) die "SAGE: the turn never advertised/dispatched the sage_turn tool" ;;
esac
case "$TRANSCRIPT" in
    *"SAGE turn recorded for topic: bundle session smoke"*) ;;
    *) die "SAGE: the shipped jack did not complete a SAGE turn through the bundled node" ;;
esac
say "sage      the shipped jack completed a sage_turn against the bundled node"

# The recall surface is separately observable (and needs no provider), so it is a second, cheaper
# witness that the node itself answered rather than the tool form merely parsing.
env -i HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        timeout --signal=TERM --kill-after=10 "$TURN_BOUND" \
        "$PREFIX/bin/jack" --sage-recall "bundle session smoke" \
        >"$SB/recall.out" 2>"$SB/recall.err"; rc=$?
if [ "$rc" -ne 0 ]; then
    sed 's/^/  /' "$SB/recall.err" >&2 || true
    if [ "$rc" -eq 124 ]; then
        die "SAGE: --sage-recall did not return within ${TURN_BOUND}s (timeout; stderr above)"
    fi
    if [ "$rc" -ge 128 ]; then
        refuse "SAGE: --sage-recall was killed by signal $((rc - 128)) — external teardown, no verdict"
    fi
    die "SAGE: --sage-recall failed against the bundled node (recall BROKEN)"
fi
RECALL="$(cat "$SB/recall.out")"
case "$RECALL" in
    *"[[SAGE:MEMORY]]"*|*"no memories matched this query"*) ;;
    *) die "SAGE: --sage-recall answered with neither records nor the explicit no-match line" ;;
esac
say "sage      --sage-recall answered (records or the explicit no-match line)"
pass_arm

# --- 5. JUDGE: asserted at the stub, plus the negative control that makes it discriminating ---
start_arm 5
judge_answered() { grep -q '^JUDGED ' "$1" 2>/dev/null; }

deadline=$((SECONDS + 60))
until judge_answered "$SB/judge-positive.log"; do
    [ "$SECONDS" -lt "$deadline" ] || break
    sleep 0.5
done
judge_answered "$SB/judge-positive.log" ||
    die "judge: the bundled jack-hunch never reached the backend stub (jack's judge is fail-open and silent; the missing child is the named component)"

# NEGATIVE CONTROL — the acceptance. With the child removed the same turn MUST leave the stub
# untouched. If it does not, the positive assertion above proves nothing and this script says so.
judge_stub "$SB/judge-negative.log"; NEG_URL=$JUDGE_STUB_URL
[ -n "$NEG_URL" ] ||
    refuse "the negative-control stub published no URL — the control cannot run here, so this arm asserts nothing"
if run_turn "$NEG_URL" "$SB/absent/jack-hunch" "$SB/turn-negative.json" 2>/dev/null; then
    sleep 2  # give a wrongly-provisioned child the same window the positive arm had
    if judge_answered "$SB/judge-negative.log"; then
        die "judge: NEGATIVE CONTROL FAILED — a turn with no judge child still reached the backend, so the positive assertion is not discriminating"
    fi
    say "judge     negative control: no child, no verdict — the positive assertion discriminates"
else
    # A failing turn without a judge is acceptable too, as long as no verdict was produced.
    judge_answered "$SB/judge-negative.log" &&
        die "judge: NEGATIVE CONTROL FAILED — a turn with no judge child still reached the backend"
    say "judge     negative control: no child, turn refused/failed, no verdict"
fi
pass_arm

# --- 6. DEFAULTS: the INSTALL's own judge wiring, every judge knob unset (#272 gap) ------------
start_arm 6
# Sections 3-5 prove the pieces COMPOSE under env the product does not ship. This one is the gate
# about the INSTALL: no `JACK_JUDGE_*` / `HUNCH_MODE` at all. The judge's backend endpoint is USER
# config, so it lives in the managed config FILE the installer must provide — never in the env.
# The 8791 guardrail is NOT here: it is host state, so it fires in the preflight before section 1.
INSTALLED_MANAGED="$PREFIX/etc/jack/judge-managed.json"

# The installer's half of the wiring (#272, jack-tools' contract): install.sh writes this file. If
# it is absent, the run must stop HERE — launching a turn whose default is Http to 8791 is exactly
# what the guardrail forbids, and the missing file is already the named break.
if [ ! -f "$INSTALLED_MANAGED" ]; then
    die "defaults: the installed product ships no $INSTALLED_MANAGED — no install-time judge wiring, so an installed jack never learns its own judge child. Break: link 2 (no managed config resolved; install.sh must write '{}' there). #272's remaining gap, RED by design"
fi
if [ ! -x "$PREFIX/bin/jack-hunch" ]; then
    die "defaults: no executable child at $PREFIX/bin/jack-hunch. Break: link 1 (no default judge child in the prefix)"
fi

# User config only: the backend endpoint and the child's calibration mode, in the FILE (the #224
# contract — paths in env, behaviour in the file). jack's rewrite preserves both keys; it only
# touches `model`/`ref` (crates/jack-dynmem/src/judge_child.rs:140-171).
judge_stub "$SB/judge-defaults.log"; DEFAULT_URL=$JUDGE_STUB_URL
[ -n "$DEFAULT_URL" ] ||
    refuse "the defaults stub published no URL — the harness could not stand its backend up, so this arm asserts nothing"
cat > "$INSTALLED_MANAGED" <<JSON
{"mode": "one_token", "base_url": "$DEFAULT_URL"}
JSON

defaults_turn() {
    # Identical to run_turn MINUS every judge knob, and without setting a managed-config path.
    local out=$1
    ( cd "$WORK" && env -i \
        HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        JACK_BASE_URL="$MODEL_URL" JACK_MODEL="smoke-model" JACK_API_KEY="smoke" \
        JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        timeout --signal=TERM --kill-after=10 "$TURN_BOUND" \
        "$PREFIX/bin/jack" --print --output-format json \
        "Use the sage_turn tool for the topic 'bundle session smoke'." \
        >"$out" 2>"$out.err" )
}
say "defaults  no judge env at all; backend endpoint only in the installed managed config"
defaults_turn "$SB/turn-defaults.json"; rc=$?
if [ "$rc" -ne 0 ]; then
    sed 's/^/  /' "$SB/turn-defaults.json.err" >&2 || true
    if [ "$rc" -eq 124 ]; then
        die "defaults: the shipped jack turn did not return within ${TURN_BOUND}s (timeout; stderr above)"
    fi
    if [ "$rc" -ge 128 ]; then
        refuse "defaults: the turn was killed by signal $((rc - 128)) — external teardown, no verdict"
    fi
fi

deadline=$((SECONDS + 60))
until judge_answered "$SB/judge-defaults.log"; do
    [ "$SECONDS" -lt "$deadline" ] || break
    sleep 0.5
done
judge_answered "$SB/judge-defaults.log" ||
    die "defaults: no JUDGED line at the stub with every judge knob unset. The two installed files ARE present ($PREFIX/bin/jack-hunch and $INSTALLED_MANAGED), so the install-only links are not the break — the break is inside jack's default resolution: with no env it either did not resolve <exe_dir>/jack-hunch + <exe_dir>/../etc/jack/judge-managed.json, or the mode fell through to Http and dialled 127.0.0.1:8791 (fail-open, silent). That is #272's remaining gap, RED by design — not a flake, and not fixable from this script's env"
say "defaults  the install's own defaults REACHED and ANSWERED at the judge backend (no JACK_JUDGE_* env)"
pass_arm

say "PASS: session smoke green — the shipped jack drove the bundled SAGE node and the bundled judge answered, from the artifact alone, and its own installed defaults reached the judge with no judge env"
tok PASS
