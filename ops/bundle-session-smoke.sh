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
# THREE ARMS, and only the third is a gate about the INSTALL. Arms 1-2 run the turn under judge env
# (`JACK_JUDGE_MODE=library`, `JACK_JUDGE_CHILD=<prefix>/bin/jack-hunch`); that proves the pieces
# COMPOSE, not that an installed jack reaches them on its own. Arm 3 drops EVERY judge PATH/MODE
# knob (`JACK_JUDGE_MODE`/`HUNCH_MODE`, `_CHILD`, `_MANAGED_CONFIG`, `_MANIFEST`, `_URL`, `_MODEL`,
# `_API_KEY` — crates/jack-config/src/lib.rs:191-215, judge.rs:42) and keeps only the user-config
# model wire, with the judge's backend endpoint in the managed config FILE. The turn must still land
# a `JUDGED` line at the stub. It REDS today, by design, and that red is #272's remaining gap
# (install-time default wiring), never a flake: do not restore env to green it.
#
# Usage:
#   ops/bundle-session-smoke.sh <artifact.tar.gz> [--keep]
#
# Env: JACK_BUNDLE_ARTIFACT (alternative to the positional argument)
# Exit: 0 PASS, 1 FAIL (named component), 2 usage, 3 REFUSED (a LIVE service on the default judge
#       port — arm 3 must not fire at it; run that arm in CI).

set -euo pipefail

PROG=bundle-session-smoke
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

# Usage is the header above the code, so it cannot drift out of range when the header grows.
usage() { sed -n '/^set -euo pipefail$/q;2,$p' "$0" | sed 's/^# \{0,1\}//'; }

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --keep)    KEEP=1; shift ;;
        -h|--help) usage; exit 0 ;;
        -*)        die "usage error: unknown option '$1'" 2 ;;
        *)         [ -z "$ART" ] || die "usage error: more than one artifact given" 2; ART=$1; shift ;;
    esac
done
[ -n "$ART" ] || { usage; exit 2; }
[ -f "$ART" ] || die "artifact not found: $ART — this smoke installs a REAL tarball, it builds nothing" 2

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
say "artifact  $ART"
say "sandbox   $SB"

# --- 1. unpack + install from the artifact alone -------------------------------------------
tar -xzf "$ART" -C "$UNPACK" || die "unpack failed: $ART"
[ -f "$UNPACK/install.sh" ] || die "artifact carries no install.sh — not a bundle artifact"
for f in jack sage-gui hunch.pyz bundle.lock; do
    [ -e "$UNPACK/$f" ] || die "artifact is missing $f — not a full bundle (see #269 A1)"
done
command -v python3 >/dev/null 2>&1 || die "python3 not on PATH — the bundled judge cannot run"

if ! env -i HOME="$HOME_DIR" PATH="$MIN_PATH" TMPDIR="$TMPDIR_SB" \
        sh "$UNPACK/install.sh" --prefix "$PREFIX"; then
    die "install.sh FAILED from the artifact alone (see its message above for the component)"
fi
for f in "$PREFIX/bin/jack" "$PREFIX/bin/sage-gui" "$PREFIX/bin/jack-hunch" "$PREFIX/lib/jack/hunch.pyz"; do
    [ -e "$f" ] || die "missing component: $f"
done
say "installed jack + sage-gui + hunch.pyz + jack-hunch from the artifact"

# --- 2. loopback stubs: the model wire and the judge's OpenAI backend ------------------------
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
judge_stub() {
    # $1 = log file; a fresh stub per arm so a negative control cannot read the positive arm's log.
    local log=$1 port_file="$1.port"
    rm -f "$port_file" "$log"
    python3 "$STUBS/judge_stub.py" "$port_file" "$log" 0.9 &
    PIDS+=($!)
    wait_port "$port_file"
    printf 'http://127.0.0.1:%s' "$(cat "$port_file")"
}
wait_port() {
    local tries=0
    while [ ! -s "$1" ]; do
        tries=$((tries + 1))
        [ "$tries" -lt 100 ] || die "a loopback stub did not start within 10s"
        sleep 0.1
    done
}

# Pure local read of the kernel's listening-socket table: no packet is sent, so asking this cannot
# touch a service. It matters because the DEFAULT judge endpoint with no env is
# http://127.0.0.1:8791 (crates/jack-dynmem/src/judge.rs:36), and on the operator's machine that
# port is a LIVE hunch — arm 3 must refuse rather than fire at somebody else's judge.
port_is_listening() {
    local hex
    hex="$(printf '%04X' "$1")"
    awk -v port=":$hex" '
        FNR > 1 && $2 ~ port "$" && $4 == "0A" { found = 1 }
        END { exit(found ? 0 : 1) }
    ' /proc/net/tcp /proc/net/tcp6 2>/dev/null
}

rm -f "$MODEL_PORT_FILE" "$MODEL_ROUNDS"
python3 "$STUBS/model_stub.py" "$MODEL_PORT_FILE" "$MODEL_ROUNDS" 3 &
PIDS+=($!)
wait_port "$MODEL_PORT_FILE"
MODEL_URL="http://127.0.0.1:$(cat "$MODEL_PORT_FILE")"
say "stubs     model $MODEL_URL, judge backends allocated loopback-only"

# The managed config is the #224 contract: paths in env, behaviour in the file. `base_url` and
# `mode` survive jack's own rewrite (crates/jack-dynmem/src/judge_child.rs:140-171 only touches
# `model`/`ref`), and hunch.pyz reads both from it (ops/hunch-zipapp-main.py:291-297, :301-303).
write_managed() {
    cat > "$1" <<JSON
{"model": "smoke-model", "ref": "smoke", "mode": "one_token", "base_url": "$2"}
JSON
}

# --- 3. one session, run exactly as a user would --------------------------------------------
run_turn() {
    # $1 = judge backend URL, $2 = judge child path, $3 = stdout file
    local judge_url=$1 child=$2 out=$3 managed="$SB/managed.json"
    write_managed "$managed" "$judge_url"
    env -i \
        HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        JACK_BASE_URL="$MODEL_URL" JACK_MODEL="smoke-model" JACK_API_KEY="smoke" \
        JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        JACK_JUDGE_MODE="library" JACK_JUDGE_CHILD="$child" \
        JACK_JUDGE_MANAGED_CONFIG="$managed" JACK_JUDGE_MODEL="smoke-model" \
        "$PREFIX/bin/jack" --print --output-format json \
        "Use the sage_turn tool for the topic 'bundle session smoke'." \
        >"$out" 2>"$out.err"
}

# #188: the trust gate refuses a non-TTY run in a fresh directory by design; record it first, with
# the SAME config home the turn will use.
if ! env -i HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        sh -c 'cd "$1" && "$2" --trust-workspace' _ "$WORK" "$PREFIX/bin/jack" \
        >/dev/null 2>&1; then
    die "could not record workspace trust for $WORK"
fi

JUDGE_URL="$(judge_stub "$SB/judge-positive.log")"
say "session   one jack turn through the shipped binary"
if ! run_turn "$JUDGE_URL" "$PREFIX/bin/jack-hunch" "$SB/turn.json"; then
    sed 's/^/  /' "$SB/turn.json.err" >&2 || true
    die "the shipped jack turn FAILED (its stderr is above)"
fi
TRANSCRIPT="$(cat "$SB/turn.json")"

# --- 4. SAGE: observed IN the transcript ----------------------------------------------------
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
if ! env -i HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        "$PREFIX/bin/jack" --sage-recall "bundle session smoke" \
        >"$SB/recall.out" 2>"$SB/recall.err"; then
    sed 's/^/  /' "$SB/recall.err" >&2 || true
    die "SAGE: --sage-recall failed against the bundled node (recall BROKEN)"
fi
RECALL="$(cat "$SB/recall.out")"
case "$RECALL" in
    *"[[SAGE:MEMORY]]"*|*"no memories matched this query"*) ;;
    *) die "SAGE: --sage-recall answered with neither records nor the explicit no-match line" ;;
esac
say "sage      --sage-recall answered (records or the explicit no-match line)"

# --- 5. JUDGE: asserted at the stub, plus the negative control that makes it discriminating ---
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
NEG_URL="$(judge_stub "$SB/judge-negative.log")"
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

# --- 6. DEFAULTS: the INSTALL's own judge wiring, every judge knob unset (#272 gap) ------------
# Arms 1-2 above prove the pieces COMPOSE under env the product does not ship. This arm is the gate
# about the INSTALL: no `JACK_JUDGE_*` / `HUNCH_MODE` at all. The judge's backend endpoint is USER
# config, so it lives in the managed config FILE the installer must provide — never in the env.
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

# Guardrail (non-negotiable): with no judge env the compiled default is Http to
# DEFAULT_JUDGE_URL. If anything is already LISTENING on that port, a fall-through to Http would
# fire at a service we do not own — refuse instead of guessing. A CI runner has nothing there, so
# the arm still runs where it has to.
if port_is_listening 8791; then
    die "defaults: REFUSED to run the no-env arm — something is LISTENING on 127.0.0.1:8791, and a fall-through to the Http default would fire at it. Run this arm in CI (clean runner)." 3
fi

# User config only: the backend endpoint and the child's calibration mode, in the FILE (the #224
# contract — paths in env, behaviour in the file). jack's rewrite preserves both keys; it only
# touches `model`/`ref` (crates/jack-dynmem/src/judge_child.rs:140-171).
DEFAULT_URL="$(judge_stub "$SB/judge-defaults.log")"
cat > "$INSTALLED_MANAGED" <<JSON
{"mode": "one_token", "base_url": "$DEFAULT_URL"}
JSON

defaults_turn() {
    # Identical to run_turn MINUS every judge knob, and without setting a managed-config path.
    local out=$1
    env -i \
        HOME="$HOME_DIR" JACK_CONFIG_DIR="$HOME_DIR/.jack" TMPDIR="$TMPDIR_SB" \
        PATH="$PREFIX/bin:$MIN_PATH" \
        JACK_BASE_URL="$MODEL_URL" JACK_MODEL="smoke-model" JACK_API_KEY="smoke" \
        JACK_SAGE_BIN="$PREFIX/bin/sage-gui" \
        "$PREFIX/bin/jack" --print --output-format json \
        "Use the sage_turn tool for the topic 'bundle session smoke'." \
        >"$out" 2>"$out.err"
}
say "defaults  no judge env at all; backend endpoint only in the installed managed config"
if ! defaults_turn "$SB/turn-defaults.json"; then
    sed 's/^/  /' "$SB/turn-defaults.json.err" >&2 || true
fi

deadline=$((SECONDS + 60))
until judge_answered "$SB/judge-defaults.log"; do
    [ "$SECONDS" -lt "$deadline" ] || break
    sleep 0.5
done
judge_answered "$SB/judge-defaults.log" ||
    die "defaults: no JUDGED line at the stub with every judge knob unset. The two installed files ARE present ($PREFIX/bin/jack-hunch and $INSTALLED_MANAGED), so the install-only links are not the break — the break is inside jack's default resolution: with no env it either did not resolve <exe_dir>/jack-hunch + <exe_dir>/../etc/jack/judge-managed.json, or the mode fell through to Http and dialled 127.0.0.1:8791 (fail-open, silent). That is #272's remaining gap, RED by design — not a flake, and not fixable from this script's env"
say "defaults  the install's own defaults REACHED and ANSWERED at the judge backend (no JACK_JUDGE_* env)"

say "PASS: session smoke green — the shipped jack drove the bundled SAGE node and the bundled judge answered, from the artifact alone, and its own installed defaults reached the judge with no judge env"
