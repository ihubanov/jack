#![cfg(unix)]
//! The memory gate is ONE judge per device (#436, operator rulings note 23930 / 23955).
//!
//! Route (a): the judge is **SAGE's own** local model, served by SAGE's **managed Ollama**. Jack
//! neither serves the model nor spawns an engine: it supplies `SAGE_LOCAL_JUDGE_MODEL`, asks the
//! node to install/start the one managed runtime at first run, and reads the gate's state back
//! from the node. The invariant this file exists for is the ruling's: **a second Jack joins the
//! node-managed judge and starts no process**, and no launch path can create a second instance.
//!
//! Asserted against the shipped binary:
//!
//! * the first Jack asks the node for the managed runtime when it is absent (`install-ollama`
//!   once, `start-ollama` once), restarts the node the single time that makes SAGE build the
//!   judge, and records the NODE's report (`judge.enabled`, never a pid);
//! * the node is booted with `SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b` and with any
//!   `SAGE_HUNCH_URL`/`_INCLUDE_DOMAINS` removed — route (b)'s judge service can never be selected;
//! * a SECOND `jack` attaching beside the first calls neither install nor start, reuses the same
//!   node pid, and adds no judge record of its own;
//! * an `ollama` and a `llama-server` seated on `PATH` are NEVER launched by either Jack: the only
//!   process Jack starts is the node. (`hunch.pyz` is Jack's own per-session dynamic-memory judge
//!   (#224), a separate mechanism the ruling carves out, so it is not part of this guard.)
//! * the last attacher removes the sentinel and stops the node. Jack never signals SAGE's managed
//!   Ollama: it is the device's, shared with every node on it, and SAGE owns its lifecycle.
//!
//! Stand-ins only: `sage-gui` is a python HTTP listener that answers the dashboard routes this
//! feature uses and HOLDS every other connection (so a `--dump-tasks` run stays attached); a
//! loopback OpenAI-compatible embedder stands in for the semantic tier, because #448 deliberately
//! skips judge/reranker provisioning when no tier answered; the route log is the witness for what
//! was asked. No model, no Ollama, no network.

mod common;

use common::{pid_alive, write_executable, StubChild};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Serialise the tests in this binary (#532).
///
/// The product picks every node port by binding `0`, dropping the listener, then handing the number
/// to a child that binds it only after its interpreter starts. Two tests running at once can pick
/// the SAME just-freed port: the loser's child dies on `EADDRINUSE`, but `node_is_jacks` still sees
/// a live child (a zombie keeps its `/proc` entry on Linux) plus *something* answering on that
/// address, so the loser's Jack reconciles against the WINNER. Measured on main (de212aeb,
/// `msrv-floor` job 197880): `an_engine_owned_by_another_instance_is_not_adopted` talked to a peer
/// test's embedder and read HTTP 501 off `/v1/dashboard/embeddings/status`. When the responder is a
/// peer test's NODE instead, the loser's install/start requests are recorded in the WINNER's route
/// ledger, so the winner's `count("start")` reads 2 instead of 1 — the reported
/// `judge_single_instance.rs:2470` red. The sibling `rerank_wiring.rs` already serialises for this
/// exact race; this file did not.
static SUITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    // A panicked test poisons the lock; each test owns a disjoint scratch dir, so recover rather
    // than cascade one red into fifteen "poisoned lock" failures.
    SUITE.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// A `sage-gui serve` stand-in. It answers the managed-Ollama status/install/start routes, the
/// dashboard health report (`memory_gate.enabled` follows the route log, so the gate only reports
/// ON after `start-ollama`), and holds everything else. It appends one line per dashboard route to
/// `JUDGE_TEST_ROUTES`, per launch of an armed judge binary to its own record, and its
/// gate-related environment to `JUDGE_TEST_NODE_ENV` once per boot. When `adopt-mode` exists in
/// the scratch dir it models an engine that was ALREADY running before this boot: `status` says
/// so, and `start-ollama` spawns the replacement with the node's own environment (as SAGE's
/// `childEnv` does). It never touches the host's 11434 — the stand-in engine's address is passed
/// in, so the test is hermetic.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
# #695: the product probes the node binary with `sage-gui version` to decide whether a start
# is an UPGRADE (and therefore needs a pre-start sage.db snapshot). Answer that one-shot read
# and exit; only the `serve` shape below binds a port. A stand-in that answered only `serve`
# hung the start path forever, which is what turned this MR's first pipeline red.
import sys
if "version" in sys.argv[1:]:
    print("sage-gui v11.25.12 (stand-in)")
    raise SystemExit(0)
import json, os, socket, subprocess, threading, time

addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
routes = os.environ["JUDGE_TEST_ROUTES"]
adopt = os.path.exists(os.path.join(os.path.dirname(routes), "adopt-mode"))
# #505: the fresh-install shape installs the runtime and starts it in THIS run. `adopt` models an
# engine that was already running before the boot; `spawn` makes `start-ollama` launch one even
# when `status` correctly said it was absent a moment earlier.
spawn = os.environ.get("JUDGE_TEST_OLLAMA_SPAWN", "") == "1"
ollama_addr = os.environ.get("JUDGE_TEST_OLLAMA_ADDR", "")
# #521: the node reports the managed endpoint on BOTH routes, so a fresh isolated install can
# decide ownership (does anything answer?) BEFORE it asks for a start.
ollama_url = ("http://%s" % ollama_addr) if ollama_addr \
    else os.environ.get("JUDGE_TEST_OLLAMA_URL", "")
ollama_pidfile = os.environ.get("JUDGE_TEST_OLLAMA_PIDFILE", "")
owner_pid = os.environ.get("JUDGE_TEST_OWNER_PID", "")
gate_on = os.environ.get("JUDGE_TEST_GATE_ON", "0") == "1"
# #524: the managed-runtime tree THIS install's SAGE home holds. SAGE's status reads that tree; the
# stand-in mirrors the layout check (`bin/ollama` + `lib/ollama/llama-server`), so a seeded runtime
# flips `ollama_engine_installed` without an install call.
managed_runtime = os.environ.get("JUDGE_TEST_MANAGED_RUNTIME", "")

# #524: SAGE embeds its `engineRelease` pin as this release URL. Jack reads it to prove a local
# runtime is the SAME pinned version. `99.99.99` is the stand-in's default so no test can seed from
# a developer machine's real ~/.jack runtime; the seed test rewrites it to 0.31.1. A sentinel must
# be a version no real runtime binary carries AS A STANDALONE TOKEN: `0.0.0` was the default until
# #626, but every Ollama binary carries `0.0.0` (Go's `%d.%d.%d` and dependency paths), so the two
# "no reusable runtime" arms seeded from the host's real runtime and went red (157 token hits
# measured in the 0.31.1 binary).
ENGINE_RELEASE_PIN = "https://github.com/ollama/ollama/releases/download/v99.99.99/"

def managed_runtime_installed():
    if not managed_runtime:
        return False
    return (os.path.isfile(os.path.join(managed_runtime, "bin", "ollama"))
            and os.path.isfile(os.path.join(managed_runtime, "lib", "ollama", "llama-server")))

# #525: the gate-off arm must report Off even though this run asked `start-ollama` (the fake's
# usual gate_on-or-asked("start") rule would otherwise flip it on).
force_off = os.environ.get("JUDGE_TEST_GATE_FORCE_OFF", "") == "1"
# #368: model the pinned node reporting a non-nil `fleet-policy-pin` gate with
# ZERO judges: `enabled: true` with `judges: 0`.
zero_judges = os.environ.get("JUDGE_TEST_GATE_ZERO_JUDGES", "") == "1"
# #368: a write the stand-in accepts, so the same-session recall can return it.
memory_store = os.environ.get("JUDGE_TEST_MEMORY_STORE", "")

with open(os.environ["JUDGE_TEST_NODE_ENV"], "a") as f:
    for k in ("SAGE_LOCAL_JUDGE_MODEL", "SAGE_HUNCH_URL", "SAGE_HUNCH_INCLUDE_DOMAINS",
              "OLLAMA_LLM_LIBRARY", "OLLAMA_KEEP_ALIVE", "LLAMA_ARG_THREADS"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
    f.write("boot\n")

# SAGE's real `start-ollama` handler waits for the engine's own `/api/tags` before it replies, so
# a successful reply PROMISES the engine serves. Model that promise exactly (#532): the engine
# writes its pid record only after it binds and listens, so a matching record is the "serves"
# event. The deadline bounds a child start (never a sleep); a throttled runner may take seconds,
# and an engine that never comes up must FAIL the route rather than let the product re-probe a
# dead port, silently fall back to the stock judge, and leave the test to red 30 s later.
SERVE_BOUND_S = 30.0

def spawn_managed_ollama():
    # SAGE's `Start` runs the engine with `childEnv()`: the node's environment (which carries the
    # CPU pin) plus OLLAMA_HOST. The replacement publishes its pid where SAGE would.
    env = dict(os.environ)
    env["OLLAMA_HOST"] = ollama_addr
    env["JUDGE_TEST_OLLAMA_ADDR"] = ollama_addr
    env["JUDGE_TEST_OLLAMA_PIDFILE"] = ollama_pidfile
    env["JUDGE_TEST_OLLAMA_RECORD"] = os.environ["JUDGE_TEST_OLLAMA_RECORD"]
    env["JUDGE_TEST_OLLAMA_SLOT"] = "replacement"
    proc = subprocess.Popen(
        [os.environ["JUDGE_TEST_OLLAMA_BIN"]], env=env, stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    deadline = time.time() + SERVE_BOUND_S
    while time.time() < deadline:
        try:
            with open(ollama_pidfile) as f:
                if int(f.read().strip()) == proc.pid:
                    return True
        except (OSError, ValueError):
            pass
        if proc.poll() is not None:
            return False
        time.sleep(0.02)
    proc.terminate()
    return False

def record(line):
    with open(routes, "a") as f:
        f.write(line + "\n")
        f.flush()

def asked(line):
    try:
        with open(routes) as f:
            return any(l.rstrip("\n") == line for l in f)
    except FileNotFoundError:
        return False

# #522: SAGE's `EnsureJudgeModel` pulls the pinned tag at node boot when its managed store lacks
# it. This stand-in models that pull as a recorded line, so a test can assert the entry was
# seeded into THIS install's store BEFORE the first boot. The check is the store layout contract:
# manifests/registry.ollama.ai/library/sage-memory-judge/v17b plus every blob it names.
def judge_model_present():
    store = os.environ.get("JUDGE_TEST_MODEL_STORE", "")
    if not store:
        return True
    manifest = os.path.join(store, "manifests", "registry.ollama.ai", "library",
                            "sage-memory-judge", "v17b")
    try:
        with open(manifest) as f:
            doc = json.load(f)
        entries = [doc.get("config") or {}] + list(doc.get("layers") or [])
        if not entries:
            return False
        for entry in entries:
            digest = entry.get("digest", "")
            if not digest.startswith("sha256:"):
                return False
            blob = os.path.join(store, "blobs", "sha256-" + digest.split(":", 1)[1])
            if not os.path.isfile(blob) or os.path.getsize(blob) != entry.get("size", -1):
                return False
        return True
    except Exception:
        return False

if not judge_model_present():
    record("judge-download")

def read_request(c):
    c.settimeout(2.0)
    data = b""
    try:
        while b"\r\n\r\n" not in data:
            chunk = c.recv(4096)
            if not chunk:
                break
            data += chunk
        head, _, body = data.partition(b"\r\n\r\n")
        length = 0
        for line in head.split(b"\r\n")[1:]:
            if line.lower().startswith(b"content-length:"):
                length = int(line.split(b":", 1)[1].strip() or 0)
        while len(body) < length:
            chunk = c.recv(4096)
            if not chunk:
                break
            body += chunk
        data = head + b"\r\n\r\n" + body
    except Exception:
        pass
    return data

def request_headers(data):
    out = {}
    for line in data.split(b"\r\n")[1:]:
        key, _, value = line.partition(b":")
        # The key must be decoded: `operator_ok` looks headers up by `str`, and a bytes key made
        # every lookup miss, so this gate answered 403 to a correctly-shaped request (#447).
        out[key.strip().lower().decode("latin1")] = \
            value.strip().decode("latin1", "replace")
    return out

# The node's REAL operator gate on its dashboard router: the browser shape ONLY. `Origin` must
# equal the request authority and `Sec-Fetch-Site` must be `same-origin`, and the request must
# carry NO agent identity: the node rejects any request with `X-Agent-Id` from its browser arm
# (`isLoopbackCEREBRUMBrowserRequest`) and 403s it in `cerebrumBrowserLocalityGate`. Measured on a
# scratch node (#447): browser-only 200, browser + X-Agent-Id 403, bare 403.
def operator_ok(data):
    h = request_headers(data)
    host = h.get("host", "")
    if h.get("x-agent-id"):
        return False
    return bool(host) and h.get("sec-fetch-site") == "same-origin" \
        and h.get("origin") == "http://" + host

# Negative control for the gate ITSELF: it must accept the canonical browser shape, reject a bare
# request, and reject the signed shape. Without the signed case, adding agent headers back to the
# call (the exact regression #447 is about) would still pass CI.
def _operator_probe(extra):
    return b"GET /probe HTTP/1.1\r\nHost: 127.0.0.1:1\r\n" + extra + b"\r\n"
if not (operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"))
        and not operator_ok(_operator_probe(b""))
        and not operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"
            b"X-Agent-Id: 00\r\n"))):
    record("SELF-CHECK FAILED: operator_ok is not discriminating")
    raise SystemExit("stand-in self-check failed: operator_ok is not discriminating")

def respond(c, body, content_type="application/json"):
    c.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: "
              + content_type.encode()
              + b"\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    c.close()

def forbid(c, path):
    record("403 " + path)
    body = b'{"error":"operator request needs Origin + Sec-Fetch-Site"}'
    c.sendall(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Type: application/json\r\n"
              b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    c.close()

def handle(c):
    data = read_request(c)
    first = data.split(b"\r\n", 1)[0].decode("latin1", "replace")
    path = first.split(" ")[1] if " " in first else ""
    # The embeddings routes are dashboard/operator routes: enforce the node's rule before any
    # answer, as the real node does.
    if path.startswith("/v1/dashboard/embeddings/"):
        if not operator_ok(data):
            forbid(c, path)
            return
        record("same-origin " + path)
    if path == "/v1/dashboard/embeddings/status":
        record("status")
        body = json.dumps({
            "ollama_engine_installed": asked("install") or adopt or managed_runtime_installed(),
            "ollama_running": adopt or asked("start"),
            "ollama_install_supported": True,
            # #521: the endpoint the ownership liveness probe must consult.
            "url": ollama_url,
        }).encode()
        respond(c, body)
    elif path == "/v1/dashboard/embeddings/install-ollama":
        record("install")
        # #505: SAGE's installer drops the managed engine at <SAGE_HOME>/ollama/lib/ollama/. Model
        # that on disk so the post-install re-probe can run its `--list-devices`.
        engine = os.environ.get("JUDGE_TEST_MANAGED_ENGINE", "")
        source = os.environ.get("JUDGE_TEST_ENGINE_SOURCE", "")
        if engine and source:
            os.makedirs(os.path.dirname(engine), exist_ok=True)
            with open(source, "rb") as f:
                payload = f.read()
            with open(engine + ".tmp-install", "wb") as f:
                f.write(payload)
            os.chmod(engine + ".tmp-install", 0o755)
            os.replace(engine + ".tmp-install", engine)
        respond(c, b"progress: 1 1\ndone: 0\n", "text/plain; charset=utf-8")
    elif path == "/v1/dashboard/embeddings/start-ollama":
        record("start")
        if adopt or spawn:
            if not spawn_managed_ollama():
                record("start-failed")
                body = b'{"error":"the managed engine was not serving within the bound"}'
                c.sendall(b"HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n"
                          b"Content-Type: application/json\r\nContent-Length: "
                          + str(len(body)).encode() + b"\r\n\r\n" + body)
                c.close()
                return
        elif ollama_pidfile and owner_pid:
            # #509: SAGE's `Manager.Start` writes `<SAGE_HOME>/ollamad.pid` for the engine it
            # SPAWNED. The engine outlives a node restart, so the stand-in nails the record to the
            # TEST process (alive for the whole test) rather than to this node.
            with open(ollama_pidfile, "w") as f:
                f.write(owner_pid)
        respond(c, json.dumps({"ok": True, "url": ollama_url}).encode())
    elif path == "/v1/dashboard/health":
        record("health")
        if zero_judges:
            gate_report = {"enabled": True, "judges": 0, "evidence_judges": 0,
                           "judge_version": "fleet-policy-pin"}
        else:
            gate_report = {"enabled": (not force_off) and (gate_on or asked("start")),
                           "judges": 1, "judge_version": "local:test"}
        body = json.dumps({"status": "healthy", "memory_gate": gate_report}).encode()
        respond(c, body)
    elif path == "/v1/memory/submit":
        body_bytes = data.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in data else b""
        try:
            req = json.loads(body_bytes.decode("utf-8"))
        except Exception:
            req = {}
        content = req.get("content", "")
        mid = "stub-368-%d" % (len(open(memory_store).read().splitlines())
                               + 1 if memory_store and os.path.isfile(memory_store) else 1)
        if memory_store:
            with open(memory_store, "a") as f:
                f.write(json.dumps({"memory_id": mid, "content": content,
                                    "memory_type": req.get("memory_type", "fact"),
                                    "status": "committed"}) + "\n")
        respond(c, json.dumps({"memory_id": mid, "status": "committed",
                               "committed": True, "ignored_fields": []}).encode())
    elif path == "/v1/memory/pre-validate":
        respond(c, json.dumps({"valid": True, "action": "accept", "reason": "ok"}).encode())
    elif path in ("/v1/memory/hybrid", "/v1/memory/query"):
        results = []
        if memory_store and os.path.isfile(memory_store):
            try:
                with open(memory_store) as f:
                    for line in f:
                        if line.strip():
                            item = json.loads(line)
                            item.setdefault("status", "committed")
                            item.setdefault("confidence_score", 0.95)
                            results.append(item)
            except Exception:
                pass
        respond(c, json.dumps({"results": results, "total_count": len(results),
                               "filtered": {}}).encode())
    elif path == "/v1/embed":
        respond(c, json.dumps({"embedding": [0.25] * 1536, "len": 1536}).encode())
    elif path == "/v1/agent/register":
        respond(c, json.dumps({"tx_hash": "stub", "nonce": 1, "committed": True,
                               "message": "ok"}).encode())
    elif path in ("/health", "/ready"):
        respond(c, b'{"status":"healthy"}')
    else:
        # The board/recall read a `--dump-tasks` run makes: hold it so jack stays attached.
        record("held " + path)
        time.sleep(3600)

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
s.bind((host, int(port)))
s.listen(16)
while True:
    c, _ = s.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
"#;

/// An armed gate engine (`ollama` or `llama-server`): one line per launch. Route (a) starts NEITHER,
/// so any line here is the "second instance" the ruling forbids.
const FAKE_JUDGE: &str = r#"#!/usr/bin/env python3
import os, sys
with open(os.environ["JUDGE_TEST_LAUNCH_RECORD"], "a") as f:
    f.write("launch\n")
sys.exit(1)
"#;

/// A remote embedding stand-in (#448). Provisioning is now skipped when the embed record says no
/// semantic tier answered, and an integration install has no local engine — so a test that
/// exercises provisioning MUST supply a tier, or it measures the keyword-only path instead. This
/// answers the 1536-dim OpenAI probe and records the hit.
const FAKE_EMBED: &str = r#"#!/usr/bin/env python3
import json, os
from http.server import BaseHTTPRequestHandler, HTTPServer

hits = os.environ["JUDGE_TEST_EMBED_HITS"]

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        with open(hits, "a") as f:
            f.write("hit\n")
        body = json.dumps({"data": [{"embedding": [0.0] * 1536}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass

server = HTTPServer(("127.0.0.1", 0), Handler)
with open(os.environ["JUDGE_TEST_EMBED_PORT"], "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
"#;

/// A `--list-devices` stand-in for the #505 placement probe. `JUDGE_TEST_DEVICE_MIB` scripts the
/// device size, so the same binary can model "the judge fits" and "the judge does not fit".
const FAKE_DEVICE: &str = r#"#!/usr/bin/env python3
import os
mib = os.environ.get("JUDGE_TEST_DEVICE_MIB", "8192")
print("ggml_cuda_init: found 1 CUDA devices:")
print("  Device 0: Fake GPU, compute capability 5.0, VMM: yes")
print("Available devices:")
print("  CUDA0: Fake GPU (%s MiB, %s MiB free)" % (mib, mib))
"#;

/// A `127.0.0.1` Ollama stand-in for the #452 adopt check. It records the runner library it was
/// launched with (its `OLLAMA_LLM_LIBRARY`, or `<unset>`), listens on the scratch address, and
/// publishes its pid where SAGE keeps the managed engine's record. The INITIAL instance is
/// spawned by the test WITHOUT the CPU pin — the defect. The replacement is spawned by the node
/// stand-in with the node's environment, exactly as SAGE's `childEnv` would.
const FAKE_OLLAMA: &str = r#"#!/usr/bin/env python3
import os, socket

addr = os.environ["JUDGE_TEST_OLLAMA_ADDR"]
slot = os.environ.get("JUDGE_TEST_OLLAMA_SLOT", "initial")
with open(os.environ["JUDGE_TEST_OLLAMA_RECORD"], "a") as f:
    f.write("%s library=%s\n" % (slot, os.environ.get("OLLAMA_LLM_LIBRARY", "<unset>")))

host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
s.bind((host, int(port)))
s.listen(16)
with open(os.environ["JUDGE_TEST_OLLAMA_PIDFILE"], "w") as f:
    f.write(str(os.getpid()))
while True:
    c, _ = s.accept()
    c.close()
"#;

/// A managed-Ollama stand-in that serves the runtime API the #505 derived-model path uses
/// (`/api/tags`, `/api/show`, `/api/create`) plus the judge probe's `/v1/chat/completions`.
///
/// It is spawned by the node's own `start-ollama` route (`JUDGE_TEST_OLLAMA_SPAWN=1`), inheriting
/// the node's environment exactly as SAGE's `childEnv` would, so the runner library the fit chose
/// is visible in the record. The created tag is remembered in a marker file beside the record:
/// `/api/tags` lists `sage-memory-judge:v17b-gpu` only after a create, and `/api/show` returns the
/// definition the fit pins. The chat answer is what makes the gate-ON banner reachable.
const FAKE_JUDGE_OLLAMA: &str = r#"#!/usr/bin/env python3
import json, os, socket, threading, time

addr = os.environ["JUDGE_TEST_OLLAMA_ADDR"]
slot = os.environ.get("JUDGE_TEST_OLLAMA_SLOT", "initial")
record = os.environ["JUDGE_TEST_OLLAMA_RECORD"]
routes = os.environ["JUDGE_TEST_ROUTES"]
pidfile = os.environ["JUDGE_TEST_OLLAMA_PIDFILE"]
created_marker = record + ".created"
tag = "sage-memory-judge:v17b-gpu"
# #525: the background warm-up is the same route as the probe, so the stand-in tells them apart by
# the prompt the PRODUCT sends (passed in by the test) and can hold it (proving the session does
# not wait) or refuse it (proving a warm failure is logged, not fatal).
warm_prompt = os.environ.get("JUDGE_TEST_WARM_PROMPT", "warm")
hold_warm = os.environ.get("JUDGE_TEST_HOLD_WARM", "") == "1"
warm_fail = os.environ.get("JUDGE_TEST_WARM_FAIL", "") == "1"

with open(record, "a") as f:
    f.write("%s library=%s\n" % (slot, os.environ.get("OLLAMA_LLM_LIBRARY", "<unset>")))

host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
s.bind((host, int(port)))
s.listen(16)
# Bind BEFORE publishing the record: the node's spawn waiter keys on the pid file, so an existing
# record is a promise the socket already answers.
with open(pidfile, "w") as f:
    f.write(str(os.getpid()))

def respond(c, body, ctype="application/json"):
    payload = body if isinstance(body, bytes) else json.dumps(body).encode()
    head = ("HTTP/1.1 200 OK\r\nContent-Type: %s\r\nContent-Length: %d\r\nConnection: close\r\n\r\n"
            % (ctype, len(payload))).encode()
    c.sendall(head + payload)
    c.close()

def handle(c):
    c.settimeout(2.0)
    data = b""
    body = b""
    try:
        while b"\r\n\r\n" not in data:
            chunk = c.recv(4096)
            if not chunk:
                break
            data += chunk
        head, _, body = data.partition(b"\r\n\r\n")
        # Drain a request body before answering: closing while the client is still writing turns
        # the probe into a write error instead of the response we mean to measure.
        length = 0
        for line in head.split(b"\r\n")[1:]:
            key, _, value = line.partition(b":")
            if key.strip().lower() == b"content-length":
                length = int(value.strip() or b"0")
        while len(body) < length:
            chunk = c.recv(4096)
            if not chunk:
                break
            body += chunk
    except Exception:
        pass
    first = data.split(b"\r\n", 1)[0].decode("latin1", "replace")
    parts = first.split(" ")
    method = parts[0] if parts else ""
    path = parts[1] if len(parts) > 1 else ""
    with open(routes, "a") as f:
        f.write("ollama %s %s\n" % (method, path))
    if path == "/api/tags":
        models = [{"name": tag}] if os.path.exists(created_marker) else []
        respond(c, {"models": models})
    elif path == "/api/create":
        with open(created_marker, "w") as f:
            f.write("1")
        respond(c, {"status": "success"})
    elif path == "/api/show":
        respond(c, {"parameters": "num_gpu 99\nnum_ctx 4096\nuse_mmap true\n"})
    elif path == "/api/ps":
        # #798: the residency read. A created model is reported loaded; this stand-in does not model
        # a cold load, so the detached-loader path is only exercised in the unit test.
        loaded = [{"name": tag, "size": 1, "size_vram": 1}] if os.path.exists(created_marker) else []
        respond(c, {"models": loaded})
    elif path == "/api/chat":
        # #798: the DETACHED load route. It is `/api/chat` and not the judge route below because
        # `/v1/chat/completions` has no `keep_alive` field to carry. Answers at once, and is
        # deliberately NOT written to `routes`: the `warm `/`probe ` counts elsewhere are exact.
        respond(c, {"choices": [{"message": {"role": "assistant", "content": "Y"}}]})
    elif path == "/v1/chat/completions":
        try:
            request = json.loads(body.decode("utf-8", "replace") or "{}")
        except Exception:
            request = {}
        messages = request.get("messages") or []
        content = messages[0].get("content") if messages and isinstance(messages[0], dict) else ""
        model = request.get("model") or ""
        if content == warm_prompt:
            with open(routes, "a") as f:
                f.write("warm model=%s\n" % model)
                f.flush()
            if hold_warm:
                # Hold the load open: the session must return while this is still in flight.
                time.sleep(3600)
                return
            if warm_fail:
                payload = b'{"error":"warm-up refused by the stand-in"}'
                c.sendall(b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\n"
                          b"Content-Length: " + str(len(payload)).encode()
                          + b"\r\nConnection: close\r\n\r\n" + payload)
                c.close()
                return
        else:
            with open(routes, "a") as f:
                f.write("probe model=%s\n" % model)
                f.flush()
        respond(c, {"choices": [{"message": {"role": "assistant", "content": "Y"}}]})
    else:
        respond(c, {"error": "not found"})

while True:
    c, _ = s.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
"#;

/// A managed-Ollama stand-in that **ANSWERS** its `/api/tags` liveness probe (#521). It binds a
/// scratch loopback port, publishes the address, and returns a complete HTTP response — the
/// ownership question is "does anything answer", not "is it a healthy Ollama" — then keeps serving
/// so every probe sees an answer. It is NOT Jack's: it models another instance's engine occupying
/// the shared port.
const FAKE_ANSWERING_OLLAMA: &str = r#"#!/usr/bin/env python3
import os, socket, threading

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
s.bind(("127.0.0.1", 0))
s.listen(16)
with open(os.environ["JUDGE_TEST_OLLAMA_PORTFILE"], "w") as f:
    f.write(str(s.getsockname()[1]))

def handle(c):
    try:
        c.settimeout(2.0)
        c.recv(4096)
        body = b'{"models":[]}'
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                  + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
    except OSError:
        pass
    finally:
        c.close()

while True:
    c, _ = s.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
"#;

/// Ports this test binary holds, kept for the life of the process (#922).
///
/// The descriptor is held here rather than at the call site so every user of [`free_port`] is
/// covered without threading a guard through: a port whose test has finished is quite dead, and
/// the process ends with the descriptors.
static HELD_PORTS: std::sync::Mutex<Vec<std::os::unix::io::RawFd>> =
    std::sync::Mutex::new(Vec::new());

/// Try to take `port` for this process: bound with `SO_REUSEPORT`, deliberately NEVER listening.
///
/// Returns whether the port was GOT. `AddrInUse` yields `false` so the caller can move to the next
/// number instead of dying: the draw and the hold are ONE step (#922), and a port somebody else
/// took between two steps is only worth the next candidate, not a failed run. Any other bind error
/// is real and still panics, naming the step.
///
/// Both halves are load-bearing. A *plain*-held port REFUSES the stub's `SO_REUSEPORT` bind with
/// `EADDRINUSE`, so the stub must set the same option; and a hold that also *listened* would
/// swallow about half the connections into a backlog nobody drains. Bound-but-not-listening hands
/// every connection to the stub while still refusing a dial, so Jack's `addr_answers` reads
/// "nothing there yet" instead of "a foreign brain".
fn hold_port(port: u16) -> bool {
    // SAFETY: ordinary socket(2)/setsockopt(2)/bind(2) on a descriptor this process then owns;
    // every error is a panic naming the step, and the descriptor is stashed (never closed early).
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        // SOCK_CLOEXEC: the hold outlives several `Jack` children in a gate — without it every
        // one of them inherits the descriptor.
        assert!(fd >= 0, "socket(2) for the port hold failed");
        let on: libc::c_int = 1;
        // `SO_REUSEPORT` ONLY: `std`'s `TcpListener::bind` also sets `SO_REUSEADDR`, and two
        // `SO_REUSEADDR` binds on a not-yet-listening socket both succeed on Linux, so the
        // stranger this hold exists to refuse would get in. Measured both ways.
        assert!(
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                std::ptr::from_ref(&on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ) == 0,
            "setsockopt(SO_REUSEPORT) on the port hold failed"
        );
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let bound = libc::bind(
            fd,
            std::ptr::from_ref(&addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) == 0;
        if !bound {
            let err = std::io::Error::last_os_error();
            // #922: only "somebody else has it" is worth the next number. A lost race is what the
            // draw-and-hold exists to survive, so it must not fail the run; every other error
            // (EACCES, EAFNOSUPPORT, a bad descriptor) is real and still stops the test here.
            if err.raw_os_error() == Some(libc::EADDRINUSE) {
                // Closed, not stashed: the caller is trying the next number, and a retained
                // descriptor per lost race would accumulate for the life of the process.
                libc::close(fd);
                return false;
            }
            panic!("bind(2) of {port} for the port hold failed: {err:?}");
        }
        // Deliberately NOT listen(2): see the doc above.
        HELD_PORTS.lock().expect("held-port registry").push(fd);
        true
    }
}

/// A loopback port this test HOLDS, drawn below the ephemeral range rather than from it (#922).
///
/// `bind(0)` draws from `ip_local_port_range` (32768-60999), the pool every other client on the
/// box draws from, and drops that draw at once, so a stranger can take the port between the pick
/// and the stub's bind — the stub then dies on `EADDRINUSE`, which is how #854 went red on public
/// CI. Below the range the two sources are disjoint by construction (the #720 rule), and
/// [`hold_port`] keeps the port reserved for the whole pick-to-bind window. The cursor is seeded
/// per process so two test binaries do not both start on the same port.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let _ = NEXT.compare_exchange(
        0,
        20000 + (std::process::id() % 2000) as u16,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(port < 32768, "ran out of ports below the ephemeral range");
        // A PLAIN probe first, and BOTH halves are needed (#922). Measured: a `SO_REUSEPORT` bind
        // over ANOTHER `SO_REUSEPORT` hold SUCCEEDS, so `hold_port` alone cannot see a number that
        // a second test binary — or a second lane on the same uid — already holds; the two holds
        // would share its connections, a silent cross-talk rather than a panic. Only a plain bind
        // (which `std` makes `SO_REUSEADDR`) is refused by such a port. The probe does leave a
        // window, and `hold_port` covering it is why the hold answers whether the number was GOT:
        // either half saying no costs a number, not the run.
        let Ok(probe) = std::net::TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        drop(probe);
        if hold_port(port) {
            return port;
        }
    }
}

/// A loopback port the OS will **not** hand out from `bind(0)` (#720).
///
/// The managed engine's address and the node's REST port must never be the same. They are chosen
/// by two independent deciders: the engine's here, and the node's by the PRODUCT
/// (`select_ports` -> `pick_port`), which binds `0` and re-checks `port_is_free`. Both draw from
/// the kernel's `ip_local_port_range` (32768-60999 on Linux), so nothing keeps the two draws
/// apart. When they coincide the node binds the port first, the engine's `bind()` fails
/// `EADDRINUSE`, and because the stand-in's output is `DEVNULL` it dies silently: `spawn_managed_ollama`
/// sees a dead child, `start-ollama` records `start-failed`, and the warm-up is never attempted.
/// The giveaway in the recorded CI trace is `held /api/tags`: the node received a request meant
/// for the engine, which only happens if the engine's address WAS the node's.
///
/// Choosing the engine's port BELOW the ephemeral range makes the two mutually exclusive by
/// construction, so there is no race to retry around. Pinning the node's port instead
/// (`JACK_NODE_ADDR`) would fix it too, but that forced port is re-verified free on every node
/// start, so a restart while the previous node still holds it would fail loudly — a new flake in
/// place of the old one. This keeps the node's own selection untouched.
///
/// A per-process start offset keeps two test binaries (this file and the others that bind stand-in
/// engines) from both landing on the first free port in the range.
fn port_outside_ephemeral_range() -> u16 {
    // Well below Linux's default `ip_local_port_range` lower bound (32768), high enough to stay
    // clear of the common service ports.
    const LOW: u16 = 20000;
    const SPAN: u16 = 12000; // 20000..=31999
    let mut offset = (std::process::id() % u32::from(SPAN)) as u16;
    for _ in 0..SPAN {
        let candidate = LOW + offset;
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", candidate)) {
            drop(listener);
            return candidate;
        }
        offset = (offset + 1) % SPAN;
    }
    panic!(
        "no free loopback port in {LOW}..{} for the engine stand-in",
        LOW + SPAN
    );
}

/// Start [`FAKE_EMBED`] and return `(child, full /v1/embeddings URL)` once it publishes its port.
fn start_remote_embedder(dir: &Path) -> (StubChild, String) {
    let bin = write_executable(&dir.join("remote-embedder"), FAKE_EMBED);
    let port_file = dir.join("embed.port");
    let mut child = StubChild::new(
        Command::new(&bin)
            .env("JUDGE_TEST_EMBED_PORT", &port_file)
            .env("JUDGE_TEST_EMBED_HITS", dir.join("embed.hits"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the remote embedder stand-in"),
    );
    let deadline = Instant::now() + stand_in_port_bound();
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("http://127.0.0.1:{port}/v1/embeddings"));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    reap(&mut child);
    panic!("the remote embedder stand-in never published its port");
}

/// Start [`FAKE_ANSWERING_OLLAMA`] and return `(child, "127.0.0.1:<port>")` once it publishes the
/// address. The stand-in ANSWERS `/api/tags`, so the #509 refusal sees another instance's engine.
fn start_answering_ollama(dir: &Path) -> (StubChild, String) {
    let bin = write_executable(&dir.join("answering-ollama"), FAKE_ANSWERING_OLLAMA);
    let port_file = dir.join("answering-ollama.port");
    let mut child = StubChild::new(
        Command::new(&bin)
            .env("JUDGE_TEST_OLLAMA_PORTFILE", &port_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the answering Ollama stand-in"),
    );
    let deadline = Instant::now() + stand_in_port_bound();
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("127.0.0.1:{port}"));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    reap(&mut child);
    panic!("the answering Ollama stand-in never published its port");
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack436-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn sentinel(dir: &Path) -> PathBuf {
    dir.join("sage").join("jack-node.json")
}

fn sentinel_json(dir: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(sentinel(dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|raw| raw.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn count(path: &Path, want: &str) -> usize {
    lines(path)
        .iter()
        .filter(|line| line.as_str() == want)
        .count()
}

/// Count route lines that START with `prefix` (the #525 warm/probe records carry the model tag).
fn count_prefix(path: &Path, prefix: &str) -> usize {
    lines(path)
        .iter()
        .filter(|line| line.starts_with(prefix))
        .count()
}

/// Wait until a stderr file contains `needle`, or fail with its contents.
fn wait_for_stderr(dir: &Path, name: &str, needle: &str, secs: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let log = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        if log.contains(needle) {
            return log;
        }
        if Instant::now() >= deadline {
            panic!("{name} never contained {needle:?}; stderr:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A `jack` invocation with a clean environment, an isolated HOME/data root and a readable 32-byte
/// agent key (the live transport rejects any other seed length before dialing the node). Mirrors
/// `embed_tier_wiring.rs` so this file measures the SAME entry path.
///
/// `embed_url` is the remote stand-in's `/v1/embeddings` endpoint: a measured semantic tier. The
/// judge is independent of that tier (#448) — what provisions it here is the explicit
/// `JACK_SAGE_MEMORY_GATE=1` opt-in below; the tier is set anyway so the keyword-only recall path
/// cannot mask this test.
fn base_command(
    dir: &Path,
    stderr_name: &str,
    routes: &Path,
    env_record: &Path,
    embed_url: &str,
) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");
    // #539: a pre-#335 home IS an existing node, so its chain is already born. Before the #539
    // migration `legacy_layout` alone suppressed the genesis bootstrap; now the companion is minted
    // and the genesis is the only marker, so without this the fixture models an UNINITIALIZED home:
    // `performs_first_init` records `bootstrap_at` and teardown takes the #364 first-setup hold,
    // deliberately leaving the node running after the last attacher — which is what these tests
    // assert cannot happen. The genesis is what makes "existing node" true.
    let genesis = dir
        .join("sage")
        .join("data")
        .join("cometbft")
        .join("config")
        .join("genesis.json");
    std::fs::create_dir_all(genesis.parent().expect("genesis parent")).expect("genesis dir");
    std::fs::write(&genesis, "{}").expect("genesis");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        // A judge binary on PATH that logs every launch: route (a) must never run one.
        .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
        .env("HOME", dir)
        .env(jack_config::CONFIG_DIR_KEYS[0], dir)
        .env("JACK_SAGE_BIN", dir.join("sage-gui"))
        // #448: a measured semantic tier, so the no-tier provisioning skip cannot mask this test.
        .env("JACK_EMBED_URL", embed_url)
        // The ruling's opt-in: the gate is on for this test only.
        .env("JACK_SAGE_MEMORY_GATE", "1")
        // A launch environment that still carries route (b)'s judge service. Jack must remove
        // both from the node it starts and must never select them.
        .env("SAGE_HUNCH_URL", "http://127.0.0.1:1")
        .env("SAGE_HUNCH_INCLUDE_DOMAINS", "test.facts")
        .env("JUDGE_TEST_ROUTES", routes)
        .env("JUDGE_TEST_NODE_ENV", env_record)
        // #716: the node stand-in defaults to the shared :8097, so two fixtures running at once
        // fight for it and the loser's Jack talks to the winner's node. A per-test port removes the
        // sharing; the stub publishes what it bound, and the sentinel records that.
        //
        // #720: this is NOT what keeps the engine's port distinct from the node's. The product's
        // `spawn_command` overwrites `REST_ADDR` on the node child with its own `ports.rest`, so the
        // value here never reaches the stand-in. The engine's address below IS drawn independently
        // and could land on the REST port the product picked; what prevents that is drawing it
        // outside the ephemeral range (`port_outside_ephemeral_range`).
        .env("REST_ADDR", format!("127.0.0.1:{}", free_port()))
        .env("JUDGE_TEST_LAUNCH_RECORD", dir.join("judge-launches.txt"))
        // #522: the stand-in records a `judge-download` at boot when THIS install's store lacks
        // the pinned manifest/blobs — SAGE's own EnsureJudgeModel pull. A seeded first start must
        // never produce that line.
        .env(
            "JUDGE_TEST_MODEL_STORE",
            dir.join("sage").join("ollama-models"),
        )
        // #509: SAGE's ownership record under THIS install's SAGE data root. The engine outlives a
        // node restart, so the stand-in writes the TEST process's pid (alive for the whole test),
        // never the node's — a node pid would read as dead after the judge restart.
        .env(
            "JUDGE_TEST_OLLAMA_PIDFILE",
            dir.join("sage").join("ollamad.pid"),
        )
        .env("JUDGE_TEST_OWNER_PID", std::process::id().to_string())
        // A scratch-loopback endpoint for the health probe: nothing listens there, so the probe is
        // refused instead of touching the host's 11434. Adopt tests override this with their engine.
        // #720: drawn OUTSIDE the ephemeral range so it can never collide with the node REST port
        // the product selects (see `port_outside_ephemeral_range`).
        .env(
            "JUDGE_TEST_OLLAMA_ADDR",
            format!("127.0.0.1:{}", port_outside_ephemeral_range()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join(stderr_name)).expect("jack stderr file"),
        ));
    // #716: Jack's node stand-in forks the managed engine, so the stub becomes its own process
    // group and the guard's teardown reaches the grandchild too (`StubChild::stop`).
    cmd.process_group(0);
    cmd
}

/// Wait until the sentinel records at least `want` live attachers, returning the parsed sentinel.
/// Used by the #525 gate-off arm, where the gate must NOT be on.
fn wait_attached(
    dir: &Path,
    jacks: &mut [&mut StubChild],
    want: usize,
    stderr_names: &[&str],
) -> serde_json::Value {
    let deadline = Instant::now() + attach_bound();
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            if attached >= want {
                // The claim above is what the sentinel counts; the product then stores ATTACHED
                // (`sage_node.rs:2369`) — a process-local `AtomicBool` with no file or log of its
                // own, so there is no event to wait on here. Scaled, and named as the one residual
                // sleep in this file, rather than dressed up as an event wait.
                std::thread::sleep(scaled(Duration::from_millis(250)));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let logs: String = stderr_names
                .iter()
                .map(|name| {
                    format!(
                        "--- {name} ---\n{}",
                        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
                    )
                })
                .collect();
            for jack in jacks.iter_mut() {
                let _ = jack.kill();
                let _ = jack.wait();
            }
            panic!("jack never attached its node; jack stderr:\n{logs}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Wait until the sentinel records at least `want` live attachers AND a judge report saying the
/// node built the gate, returning the parsed sentinel. Fails with both Jacks' stderr.
fn wait_attached_with_judge(
    dir: &Path,
    jacks: &mut [&mut StubChild],
    want: usize,
    stderr_names: &[&str],
) -> serde_json::Value {
    let deadline = Instant::now() + attach_bound();
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            let gate_on = v
                .get("judge")
                .and_then(|j| j.get("enabled"))
                .and_then(serde_json::Value::as_bool)
                .is_some_and(|on| on);
            if attached >= want && gate_on {
                // The sentinel counts the CLAIM; ATTACHED (`sage_node.rs:2369`) is a process-local
                // `AtomicBool` with no file or log of its own, so there is no product event to wait
                // on. This is the one residual sleep in the file — scaled, and named as a sleep
                // rather than passed off as a wait. Job 205713 failed HERE on a saturated runner.
                std::thread::sleep(scaled(Duration::from_millis(250)));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let logs: String = stderr_names
                .iter()
                .map(|name| {
                    format!(
                        "--- {name} ---\n{}",
                        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
                    )
                })
                .collect();
            for jack in jacks.iter_mut() {
                let _ = jack.kill();
                let _ = jack.wait();
            }
            panic!("jack never attached its node with an enabled gate; jack stderr:\n{logs}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_gone(pid: u64, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !pid_alive(pid)
}

fn wait_child_exit(child: &mut Child, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    matches!(child.try_wait(), Ok(Some(_)))
}

/// How much of this machine the product is actually getting — the factor every bound below is
/// inflated by (#554).
///
/// Every bound in this file began as a `Duration` picked on an idle laptop. That value is a
/// statement about a product event, but it is only true for the machine it was measured on: the
/// same 60 s attach budget is generous on an idle box and short on a runner running fifteen other
/// jobs. The failures this factor exists for are the saturated ones — job 204506
/// (`did not exit on SIGTERM`), job 205713 (`never attached … with an enabled gate`) — where a
/// DIFFERENT assertion red each time because the cause was the machine, not any one wait.
///
/// Two readings, both taken here rather than from config or the environment:
///
/// * `available_parallelism` — the cores this process may actually run on (cgroup-aware, so a
///   container sees its real share, not the host's), and
/// * the 1-minute load average from `/proc/loadavg` — how many threads are already competing.
///
/// The factor is `1 + load/cores`: ~1 on an idle box (the bounds stay what they were measured
/// as), rising with oversubscription. It is clamped at 8 because both directions matter — a huge
/// load average must never make a bound effectively unbounded (a wedged product still has to
/// fail), and a quiet machine must never scale a bound BELOW its idle value, which is the value
/// the baseline runs measured.
fn saturation_factor() -> f64 {
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1) as f64;
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|raw| raw.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);
    (1.0 + load / cores).clamp(1.0, 8.0)
}

/// Inflate a bound by this machine's [`saturation_factor`].
///
/// Callers pass the IDLE-machine value — the one that passed on an unloaded runner — so this can
/// only ever loosen a bound, never tighten it. That is deliberate: a tighter bound is how a
/// correct build gets failed on a busy machine, which is the bug this whole page of helpers is
/// fixing.
fn scaled(base: Duration) -> Duration {
    base.mul_f64(saturation_factor())
}

/// Bound on a copy of `jack` recording an attach, reporting a gate, or the like: 60 s idle
/// (the value these waits have always used), widened on a saturated runner.
fn attach_bound() -> Duration {
    scaled(Duration::from_secs(60))
}

/// Bound on a local stand-in publishing its chosen port: 10 s idle. Pure process startup, so it
/// is the first thing a starved runner delays.
fn stand_in_port_bound() -> Duration {
    scaled(Duration::from_secs(10))
}

/// Bound on a product step that must follow a detection (the adoption restart): 30 s idle.
fn post_detection_bound() -> Duration {
    scaled(Duration::from_secs(30))
}

/// How long a fresh install's spawned engine may take to publish its live pid record (#532).
///
/// The `start` route returns once it has SPAWNED the engine; the engine writes `ollamad.pid` from
/// inside itself only after it binds and listens, which a loaded runner can delay past the attach
/// snapshot (job 192124 read `pid=None` after the route had already been recorded). This bounds
/// that child state change, and a healthy spawn publishes it at once — it is a deadline, not a
/// sleep. The stand-in fails its own start route at `SERVE_BOUND_S` (30 s) when the engine never
/// serves; this outer wait sits ABOVE that bound, so its failure names the stand-in's
/// `start-failed` line rather than racing it.
const ENGINE_START_BOUND: Duration = Duration::from_secs(45);

/// How long the post-install judge derivation may take to restart the node onto the derived tag
/// (#532). The re-probe → create → restart runs AFTER the attach snapshot, so this is a bound on a
/// product sequence, not a fixed sleep.
const DERIVE_BOUND: Duration = Duration::from_secs(30);

/// Poll interval shared by the fresh-install event waits (#532).
const FRESH_INSTALL_POLL: Duration = Duration::from_millis(100);

/// Wait for the managed engine the `start` route spawned to publish a LIVE pid record (#532).
///
/// The `start` route returns once the node has SPAWNED the engine; the engine writes
/// `ollamad.pid` from inside itself only after it binds and listens, so a live record is the
/// product event this test grades. Reading the route log before that event is what red the free
/// port assertion at `judge_single_instance.rs:1204` on a throttled runner (the `start` line and
/// the engine were both still in flight). The attach event does NOT imply this one: a failed
/// provisioning still attaches and still reports the gate from the node's own health route, so
/// the wait must be on the engine record.
///
/// Panics at the bound with the last pid value, the route log and Jack's stderr, so a genuinely
/// missing/dead engine stays distinguishable from a slow runner.
fn wait_engine_pid(dir: &Path, pidfile: &Path, routes: &Path, stderr_name: &str) -> u64 {
    let bound = scaled(ENGINE_START_BOUND);
    let deadline = Instant::now() + bound;
    loop {
        let pid = std::fs::read_to_string(pidfile)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        if let Some(pid) = pid.filter(|pid| pid_alive(*pid)) {
            return pid;
        }
        if Instant::now() >= deadline {
            panic!(
                "the start route must leave a LIVE managed engine recorded at {} within \
                 {bound:?} (#532); last pid={pid:?}; routes:\n{}\n--- {stderr_name} ---\n{}",
                pidfile.display(),
                lines(routes).join("\n"),
                std::fs::read_to_string(dir.join(stderr_name)).unwrap_or_default()
            );
        }
        std::thread::sleep(FRESH_INSTALL_POLL);
    }
}

/// Wait for the fresh install's derivation to RESTART the node onto `derived`, returning the
/// sentinel rewritten by that restart (#532).
///
/// `wait_attached_with_judge` returns as soon as the FIRST boot reports the gate — BEFORE the
/// post-install re-probe creates the derived tag and restarts once onto it. Reading `routes`,
/// `node-env` and the sentinel at that instant races the derivation: on the throttled runner the
/// `ollama POST /api/create` line and the second boot were simply not there yet (job 191525). This
/// waits for the two product events that MEAN the derivation finished — the derived tag in a node
/// BOOT (the single restart happened) AND the sentinel rewritten to that tag (`spawn_and_wait`
/// replaces the document after the restart). Neither appearing at the bound is a FAILURE naming the
/// last observed state and elapsed time, so a genuine derivation break stays distinguishable.
fn wait_derived_judge(
    dir: &Path,
    env_record: &Path,
    routes: &Path,
    derived: &str,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let node_env = std::fs::read_to_string(env_record).unwrap_or_default();
        let boots = judge_model_boots(&node_env);
        let booted = boots
            .iter()
            .any(|line| line == &format!("SAGE_LOCAL_JUDGE_MODEL={derived}"));
        let snap = sentinel_json(dir).unwrap_or(serde_json::Value::Null);
        let recorded = snap
            .get("judge")
            .and_then(|j| j.get("model"))
            .and_then(serde_json::Value::as_str)
            == Some(derived);
        if booted && recorded {
            return snap;
        }
        let bound = scaled(DERIVE_BOUND);
        if started.elapsed() >= bound {
            panic!(
                "the post-install derivation did not restart the node onto {derived} within \
                 {bound:?} (#532): booted={booted}, sentinel_recorded={recorded} after \
                 {:?}; boots={boots:?}, sentinel.judge={}, routes:\n{}",
                started.elapsed(),
                snap.get("judge")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                lines(routes).join("\n")
            );
        }
        std::thread::sleep(FRESH_INSTALL_POLL);
    }
}

/// How long a SIGTERMed jack may take to exit: DERIVED from the product's own worst case, not
/// picked as a round number.
///
/// The signal teardown (`sage_node::detach_on_exit`) waits at most `TEARDOWN_LOCK_WAIT` (2 s) for
/// the start lock; if it is the LAST attacher it may then spend `VOTE_SETTLE` (3 s) polling the
/// node's voter and up to 3 s + 3 s per owned child in `stop_pid` (SIGTERM, then SIGKILL). That is
/// ~11 s of PRODUCT-sanctioned waiting, plus spawn/reap and a loaded-runner margin. An 8 s bound —
/// below the product's own floor — failed a correct build (job 153389: `jack A did not exit on
/// SIGTERM`), so the ceiling is that worst case, not a guess. It stays a DEADLINE, not a sleep: a
/// green run returns on the first poll that sees the exit.
const SIGTERM_EXIT_BOUND: Duration = Duration::from_secs(20);

/// What a still-running child is doing, for the failure message only: its state, per-thread
/// `wchan` (where a blocked thread is sleeping — the one fact that says WHICH wait it is stuck
/// in), and whether the node is still up. Read-only; safe before reaping.
fn stuck_report(pid: u64, node_pid: u64) -> String {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let state = status
        .lines()
        .find(|l| l.starts_with("State:"))
        .unwrap_or("State: (no /proc entry)");
    let mut threads = Vec::new();
    if let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
            // Field 3 is the state, after `(comm)`, which may itself contain spaces/parens.
            let st = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .unwrap_or("?");
            let wchan = std::fs::read_to_string(entry.path().join("wchan"))
                .unwrap_or_default()
                .trim()
                .to_string();
            threads.push(format!("tid {name}: {st} wchan={wchan}"));
        }
    }
    format!(
        "{state}; node {node_pid} alive={}; threads: {}",
        pid_alive(node_pid),
        if threads.is_empty() {
            "(none readable)".to_string()
        } else {
            threads.join(", ")
        }
    )
}

/// Reap a child we are about to stop caring about (the failure path), so a panicking test never
/// leaves an unreaped child behind (`clippy::zombie_processes`).
fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn signal(pid: u64, sig: libc::c_int) {
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

/// The ruling's test: a second Jack joins the node-managed judge and starts NO second judge.
#[test]
fn a_second_jack_joins_the_nodes_judge_and_starts_no_process() {
    let _serial = serial();
    let dir = scratch("single-judge");
    common::guard_thread(&dir);
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    for name in ["ollama", "llama-server"] {
        write_executable(&dir.join(name), FAKE_JUDGE);
    }
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let launches = dir.join("judge-launches.txt");
    // #448: a real semantic tier. Provisioning is skipped when no tier answered, so without this
    // the gate would never be built and the assertions below would be measuring the skip.
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // 1. Jack A starts the node. The managed runtime is absent on the first status read, so A asks
    //    for install + start ONCE and restarts the node (SAGE builds its judge at boot).
    let mut jack_a = {
        let mut cmd = base_command(&dir, "jack-a.err", &routes, &env_record, &embed_url);
        StubChild::new(cmd.spawn().expect("spawn jack A"))
    };
    let snap = wait_attached_with_judge(&dir, &mut [&mut jack_a], 1, &["jack-a.err"]);
    let node_pid = snap
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the node pid after the judge restart");
    let judge = snap.get("judge").expect("judge report");
    assert_eq!(
        judge.get("enabled").and_then(serde_json::Value::as_bool),
        Some(true),
        "the sentinel records the NODE's report, not an assumption; got:\n{snap:#}"
    );
    assert_eq!(
        judge.get("mode").and_then(serde_json::Value::as_str),
        Some("managed-ollama"),
        "the judge is SAGE's managed one; got:\n{snap:#}"
    );
    assert_eq!(
        judge.get("model").and_then(serde_json::Value::as_str),
        Some("sage-memory-judge:v17b")
    );
    // Route (a) owns no judge process, so there is no pid to stop with the node.
    assert!(
        judge.get("llama").is_none() && judge.get("hunch").is_none(),
        "Jack must not record a judge child it does not own; got:\n{snap:#}"
    );
    assert_eq!(
        count(&routes, "install"),
        1,
        "the first run installs SAGE's managed runtime exactly once"
    );
    assert_eq!(
        count(&routes, "start"),
        1,
        "the first run starts SAGE's managed runtime exactly once"
    );
    // #447: the stand-in enforces the node's same-origin rule, so these lines exist only because
    // Jack's signed requests ALSO carried Origin + Sec-Fetch-Site. A signature-only regression is
    // a 403 here and the install/start counts above collapse to zero.
    for path in [
        "/v1/dashboard/embeddings/status",
        "/v1/dashboard/embeddings/install-ollama",
        "/v1/dashboard/embeddings/start-ollama",
    ] {
        assert_eq!(
            count(&routes, &format!("same-origin {path}")),
            1,
            "Jack must present the node's same-origin browser shape on {path}; routes:\n{}",
            lines(&routes).join("\n")
        );
        assert_eq!(
            count(&routes, &format!("403 {path}")),
            0,
            "the node's operator rule must accept Jack's request on {path}; routes:\n{}",
            lines(&routes).join("\n")
        );
    }

    // The node was booted with SAGE's managed-judge selector and WITHOUT route (b)'s judge service.
    let node_env = std::fs::read_to_string(&env_record).unwrap_or_default();
    assert!(
        node_env
            .lines()
            .any(|l| l == "SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b"),
        "the node must be told the managed judge model; node env:\n{node_env}"
    );
    assert!(
        !node_env
            .lines()
            .any(|l| l.starts_with("SAGE_HUNCH_URL=") && l != "SAGE_HUNCH_URL="),
        "a judge SERVICE must never override the managed judge; node env:\n{node_env}"
    );
    assert!(
        !node_env
            .lines()
            .any(|l| l.starts_with("SAGE_HUNCH_INCLUDE_DOMAINS=")
                && l != "SAGE_HUNCH_INCLUDE_DOMAINS="),
        "the managed judge is unscoped; a service scope must not leak; node env:\n{node_env}"
    );
    // #474: the CPU judge's cost knobs are on the node, so SAGE's managed child inherits them.
    assert!(
        node_env.lines().any(|l| l == "OLLAMA_KEEP_ALIVE=-1"),
        "the managed judge must never be unloaded (-1); node env:\n{node_env}"
    );
    assert!(
        node_env.lines().any(|l| l == "LLAMA_ARG_THREADS=4"),
        "the managed judge's runner must be capped at four threads; node env:\n{node_env}"
    );

    // 2. Jack B attaches beside A, to the SAME node.
    let mut jack_b = {
        let mut cmd = base_command(&dir, "jack-b.err", &routes, &env_record, &embed_url);
        StubChild::new(cmd.spawn().expect("spawn jack B"))
    };
    let snap_b = wait_attached_with_judge(
        &dir,
        &mut [&mut jack_a, &mut jack_b],
        2,
        &["jack-a.err", "jack-b.err"],
    );
    assert_eq!(
        snap_b.get("pid").and_then(serde_json::Value::as_u64),
        Some(node_pid),
        "B must attach to A's node, not restart the brain"
    );
    // THE ASSERTION THIS FILE EXISTS FOR. A second install/start or a second node would move
    // these; the route log and the sentinel are launch counts, not guesses.
    assert_eq!(
        count(&routes, "install"),
        1,
        "a second Jack must not install a second managed runtime; jack-b.err:\n{}",
        std::fs::read_to_string(dir.join("jack-b.err")).unwrap_or_default()
    );
    assert_eq!(
        count(&routes, "start"),
        1,
        "a second Jack must not start a second managed runtime; jack-b.err:\n{}",
        std::fs::read_to_string(dir.join("jack-b.err")).unwrap_or_default()
    );
    assert!(
        std::fs::read_to_string(&launches)
            .unwrap_or_default()
            .is_empty(),
        "no launch path may start a gate engine: ollama/llama-server must never run"
    );

    // 3. The owner leaves; B is still attached, so the node and its judge survive. The last
    //    attacher removes the sentinel and stops the node. Jack never signals SAGE's Ollama.
    signal(u64::from(jack_a.id()), libc::SIGTERM);
    let bound_a = scaled(SIGTERM_EXIT_BOUND);
    if !wait_child_exit(&mut jack_a, bound_a.as_secs()) {
        // Distinguish "did not exit" from "exited but unreaped", and say WHERE it is stuck: the
        // thread table names the wait (a lock, a pipe, a socket) the report alone cannot.
        let report = stuck_report(u64::from(jack_a.id()), node_pid);
        let jack_err = std::fs::read_to_string(dir.join("jack-a.err")).unwrap_or_default();
        reap(&mut jack_a);
        reap(&mut jack_b);
        panic!(
            "jack A did not exit on SIGTERM within {bound_a:?} ({report}); jack-a.err:\n{jack_err}"
        );
    }
    assert!(
        sentinel(&dir).exists(),
        "the node must survive the owner's exit while B is still attached"
    );
    signal(u64::from(jack_b.id()), libc::SIGTERM);
    let bound_b = scaled(SIGTERM_EXIT_BOUND);
    if !wait_child_exit(&mut jack_b, bound_b.as_secs()) {
        let report = stuck_report(u64::from(jack_b.id()), node_pid);
        let jack_err = std::fs::read_to_string(dir.join("jack-b.err")).unwrap_or_default();
        reap(&mut jack_b);
        panic!(
            "jack B did not exit on SIGTERM within {bound_b:?} ({report}); jack-b.err:\n{jack_err}"
        );
    }
    assert!(
        wait_gone(node_pid, scaled(Duration::from_secs(8)).as_secs()),
        "the SAGE node (pid {node_pid}) outlived the last attacher"
    );
    assert!(
        !sentinel(&dir).exists(),
        "the last attacher's teardown must remove the node sentinel"
    );
    assert!(
        std::fs::read_to_string(&launches)
            .unwrap_or_default()
            .is_empty(),
        "teardown must not start a judge process either (SAGE owns the managed runtime)"
    );

    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #509 J1: the node's `ollama_running` is its probe of the DEVICE-WIDE port, so a fresh isolated
/// install sees the HOST's Ollama and used to adopt it as its judge. With no live `ollamad.pid`
/// under THIS SAGE home and a port that ANSWERS, the engine is ignored LOUDLY: no install/start
/// route, no health probe of that engine, no gate-ON banner — only the node's own report, now
/// marked unverified.
///
/// `adopt-mode` makes the stand-in report an engine that was ALREADY running before this boot, and
/// [`FAKE_ANSWERING_OLLAMA`] makes the scratch address really answer. The test deliberately leaves
/// the pid record absent: that is exactly another instance's engine. #521 added the liveness half
/// this test pins: WITHOUT an answer the same shape is this install's own absent engine and must be
/// started.
#[test]
fn an_engine_owned_by_another_instance_is_not_adopted() {
    let _serial = serial();
    let dir = scratch("foreign-judge");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    // The port answers, but it was started before this install: no record under this home.
    std::fs::write(dir.join("adopt-mode"), b"").expect("adopt mode");
    let unreachable_embed = "http://127.0.0.1:1/v1/embeddings";
    // #521: the #509 refusal now requires the port to ANSWER. This stand-in occupies a scratch
    // address and answers `/api/tags`; the pid record stays absent, so it is another instance's.
    let (mut foreign_engine, ollama_addr) = start_answering_ollama(&dir);

    let mut jack = {
        let mut cmd = base_command(
            &dir,
            "jack-foreign.err",
            &routes,
            &env_record,
            unreachable_embed,
        );
        cmd.env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr);
        // The node still builds a gate (it may even reach the foreign engine) — Jack must not
        // dress that up as this install's healthy judge.
        cmd.env("JUDGE_TEST_GATE_ON", "1");
        StubChild::new(cmd.spawn().expect("spawn jack"))
    };

    let snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-foreign.err"]);
    let log = std::fs::read_to_string(dir.join("jack-foreign.err")).unwrap_or_default();
    let seen = lines(&routes);

    assert!(
        log.contains("owned by another instance"),
        "the ignored engine must be named loudly; jack stderr:\n{log}"
    );
    assert!(
        log.contains("SAGE's managed Ollama")
            && log.contains("ollamad.pid")
            && log.contains("SAGE data root"),
        "the line must name the service and the missing ownership record; jack stderr:\n{log}"
    );
    assert_eq!(
        count(&routes, "install"),
        0,
        "an engine that already answers must not be installed; routes:\n{}",
        seen.join("\n")
    );
    assert_eq!(
        count(&routes, "start"),
        0,
        "start would adopt another instance's engine; routes:\n{}",
        seen.join("\n")
    );
    assert!(
        !log.contains("SAGE's memory judge is placed on"),
        "a foreign engine must never produce the healthy gate-ON banner; jack stderr:\n{log}"
    );
    let judge = snap.get("judge").expect("judge report");
    assert_eq!(
        judge.get("enabled").and_then(serde_json::Value::as_bool),
        Some(true),
        "the NODE's report is still carried; got:\n{snap:#}"
    );
    let runtime = judge
        .get("runtime")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        runtime.contains("owned by another instance"),
        "the sentinel must record why the judge is unverified; got: {runtime:?}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap(&mut foreign_engine);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-foreign.err")).unwrap_or_default()
        );
    }
    reap(&mut foreign_engine);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #521 (regression from !1228/#509): a FRESH isolated install has no `ollamad.pid` before its
/// first start, and the #509 rule treated "no record" ALONE as "another instance's". With the port
/// free, that refused the install's own absent engine: no start, no engine, no judge. Ownership
/// now includes liveness, so no record + nothing answering means this install owns the (absent)
/// service and must start it through SAGE's own route.
///
/// Hermetic: the node reports the scratch free port on its status route, so the liveness probe
/// never touches the host's 11434. `adopt-mode` makes `status` report installed+running (the shape
/// a fresh boot has when SAGE believes the runtime is available); nothing listens until Jack asks
/// `start`, which then spawns the stand-in engine and publishes the pid record.
#[test]
fn a_free_managed_ollama_port_is_started_by_a_fresh_install() {
    let _serial = serial();
    let dir = scratch("fresh-ollama");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let ollama_bin = write_executable(&dir.join("fake-ollama"), FAKE_OLLAMA);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let pidfile = dir.join("sage").join("ollamad.pid");
    let record = dir.join("ollama-env.txt");
    // The fresh-install shape #521 got wrong: status says installed+running, but there is NO pid
    // record and nothing listens on the scratch port.
    std::fs::write(dir.join("adopt-mode"), b"").expect("adopt mode");
    let unreachable_embed = "http://127.0.0.1:1/v1/embeddings";

    let mut jack = {
        let mut cmd = base_command(
            &dir,
            "jack-fresh.err",
            &routes,
            &env_record,
            unreachable_embed,
        );
        // The node's OWN start route spawns this stand-in when Jack asks (SAGE's `childEnv`).
        cmd.env("JUDGE_TEST_OLLAMA_BIN", &ollama_bin)
            .env("JUDGE_TEST_OLLAMA_RECORD", &record)
            .env("JUDGE_TEST_GATE_ON", "1");
        StubChild::new(cmd.spawn().expect("spawn jack"))
    };

    let snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-fresh.err"]);
    // #532: the attach event is NOT the start event. A failed provisioning still attaches and
    // still reports the gate from the node's own health route, so reading `routes` here graded a
    // request that had not necessarily been made (the old free-port red at :1204). Wait for the
    // ENGINE's live pid record — written only after the engine binds and listens — and only then
    // read the route log this test asserts on. A missing engine now fails HERE, naming the last
    // pid value, routes and stderr, instead of as a misleading `count(start) == 0`.
    let engine_pid = wait_engine_pid(&dir, &pidfile, &routes, "jack-fresh.err");
    let log = std::fs::read_to_string(dir.join("jack-fresh.err")).unwrap_or_default();
    let seen = lines(&routes);

    // THE ASSERTIONS THIS TEST EXISTS FOR: the free port belongs to this install, so it starts
    // the engine instead of refusing it as another instance's.
    assert_eq!(
        count(&routes, "start"),
        1,
        "a free port with no pid record must be started by this install exactly once; routes:\n{}",
        seen.join("\n")
    );
    assert!(
        !log.contains("owned by another instance"),
        "a FREE port owned by nobody must never be reported as another instance's; jack stderr:\n{log}"
    );
    let judge = snap.get("judge").expect("judge report");
    assert_eq!(
        judge.get("enabled").and_then(serde_json::Value::as_bool),
        Some(true),
        "the node's report is still the witness; got:\n{snap:#}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        signal(engine_pid, libc::SIGKILL);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-fresh.err")).unwrap_or_default()
        );
    }
    // Jack never signals SAGE's managed engine; the test owns this stand-in.
    signal(engine_pid, libc::SIGKILL);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Spawn a `jack` whose PLAN-TIME device probe can see nothing: the managed engine does not exist
/// under the scratch SAGE home and no other engine path is supplied. The node stand-in's
/// `install-ollama` route then drops the scripted `--list-devices` engine at
/// `<SAGE_HOME>/ollama/lib/ollama/llama-server`, so only the post-install re-probe can find it.
///
/// Returns `(jack, managed-engine path)`. The Ollama stand-in is spawned by the node's own
/// `start-ollama` route (`JUDGE_TEST_OLLAMA_SPAWN=1`) with the node's environment; it answers the
/// runtime API the derivative needs and the judge probe.
fn spawn_fresh_install_jack(
    dir: &Path,
    stderr_name: &str,
    routes: &Path,
    env_record: &Path,
    embed_url: &str,
    device_mib: &str,
) -> (StubChild, PathBuf) {
    spawn_fresh_install_jack_with(
        dir,
        stderr_name,
        routes,
        env_record,
        embed_url,
        device_mib,
        &[],
    )
}

/// [`spawn_fresh_install_jack`] plus extra environment for the #525 warm-up arms.
fn spawn_fresh_install_jack_with(
    dir: &Path,
    stderr_name: &str,
    routes: &Path,
    env_record: &Path,
    embed_url: &str,
    device_mib: &str,
    extra_env: &[(&str, String)],
) -> (StubChild, PathBuf) {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    // The script the installer copies. Kept at a different path so "the engine exists" is decided
    // solely by the post-install copy, never by this source.
    let engine_source = write_executable(&dir.join("device-probe"), FAKE_DEVICE);
    let engine = dir
        .join("sage")
        .join("ollama")
        .join("lib")
        .join("ollama")
        .join("llama-server");
    let ollama_bin = write_executable(&dir.join("fake-judge-ollama"), FAKE_JUDGE_OLLAMA);
    let mut cmd = base_command(dir, stderr_name, routes, env_record, embed_url);
    cmd.env("JUDGE_TEST_OLLAMA_BIN", &ollama_bin)
        .env("JUDGE_TEST_OLLAMA_SPAWN", "1")
        .env("JUDGE_TEST_OLLAMA_RECORD", dir.join("ollama-env.txt"))
        .env("JUDGE_TEST_MANAGED_ENGINE", &engine)
        .env("JUDGE_TEST_ENGINE_SOURCE", &engine_source)
        .env("JUDGE_TEST_DEVICE_MIB", device_mib);
    for (key, value) in extra_env {
        cmd.env(*key, value);
    }
    // The plan-time probe must run before the engine exists. Checked HERE, before the child that
    // installs it starts, so the assertion cannot race the node's install route.
    assert!(
        !engine.exists(),
        "the plan-time device probe must see no managed engine"
    );
    let child = StubChild::new(cmd.spawn().expect("spawn jack"));
    (child, engine)
}

/// Kill the managed-Ollama stand-in (SAGE's engine is not Jack's to stop) and the remote embedder.
fn reap_fresh_install(dir: &Path, embedder: &mut StubChild) {
    if let Some(pid) = std::fs::read_to_string(dir.join("sage").join("ollamad.pid"))
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        signal(pid, libc::SIGKILL);
        for _ in 0..20 {
            if !pid_alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    reap(embedder);
}

/// The `SAGE_LOCAL_JUDGE_MODEL` each node boot recorded, in boot order.
fn judge_model_boots(node_env: &str) -> Vec<String> {
    node_env
        .lines()
        .filter(|line| line.starts_with("SAGE_LOCAL_JUDGE_MODEL="))
        .map(str::to_string)
        .collect()
}

/// #505 note 27465: on a FRESH install the fit ran BEFORE SAGE installed its managed Ollama, so
/// the plan-time inventory was `Unavailable` and the node booted the stock tag even on a GPU
/// machine. The engine only appears when the node's own `install-ollama` route drops it, so the
/// derived path must re-probe at that point, create `sage-memory-judge:v17b-gpu`, and restart the
/// node once onto it.
///
/// Hermetic: the install route copies the scripted `--list-devices` engine into this install's
/// SAGE home, the managed-Ollama stand-in serves the runtime API on a scratch loopback port, and
/// the node is a stand-in. No GPU, model, or network is used.
#[test]
fn a_fresh_install_derives_the_gpu_judge_after_the_engine_is_installed() {
    let _serial = serial();
    let dir = scratch("fresh-derive-gpu");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, engine) = spawn_fresh_install_jack(
        &dir,
        "jack-fresh-derive.err",
        &routes,
        &env_record,
        &embed_url,
        "2048",
    );

    // #532: attach + gate first, then the DERIVATION event. The post-install re-probe creates the
    // derived tag and restarts the node once, and that runs AFTER the attach snapshot — reading
    // routes/env/sentinel before the restart races it (job 191525 saw no `ollama POST /api/create`).
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-fresh-derive.err"]);
    let snap = wait_derived_judge(&dir, &env_record, &routes, "sage-memory-judge:v17b-gpu");
    let log = std::fs::read_to_string(dir.join("jack-fresh-derive.err")).unwrap_or_default();
    let node_env = std::fs::read_to_string(&env_record).unwrap_or_default();
    let seen = lines(&routes);

    assert_eq!(count(&routes, "install"), 1, "routes:\n{}", seen.join("\n"));
    assert_eq!(count(&routes, "start"), 1, "routes:\n{}", seen.join("\n"));
    assert!(
        engine.exists(),
        "the install route must leave the managed engine on disk"
    );
    assert!(
        seen.iter().any(|line| line == "ollama POST /api/create"),
        "the post-install re-probe must create the derived tag; routes:\n{}",
        seen.join("\n")
    );

    // THE ASSERTION THIS TEST EXISTS FOR: the FIRST boot is stock; the single restart carries the
    // derivative. The stand-in records the node's environment on every boot.
    assert_eq!(
        judge_model_boots(&node_env),
        vec![
            "SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b".to_string(),
            "SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b-gpu".to_string(),
        ],
        "the derived tag must be applied by the one restart; boot env:\n{node_env}"
    );
    // The restarted node carries the RE-PROBED fit: compute 5.0 selects the CUDA 12 runner.
    assert!(
        node_env
            .lines()
            .any(|line| line == "OLLAMA_LLM_LIBRARY=cuda_v12"),
        "the restarted node must carry the re-probed GPU runner; boot env:\n{node_env}"
    );
    let judge = snap.get("judge").expect("judge report");
    assert_eq!(
        judge.get("model").and_then(serde_json::Value::as_str),
        Some("sage-memory-judge:v17b-gpu"),
        "the sentinel carries the tag the node was actually booted with; got:\n{snap:#}"
    );
    // #526: the sentinel must name the placement actually used, not the plan-time assumption. The
    // plan-time probe saw no engine, so Jack pinned nothing; the re-probe pinned the CUDA 12
    // runner and the restart applied it. The record must follow the restart.
    assert_eq!(
        judge.get("device").and_then(serde_json::Value::as_str),
        Some("gpu"),
        "the re-probed GPU runner must not be recorded as cpu; got:\n{snap:#}"
    );
    let placement = judge
        .get("placement")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        placement.contains("OLLAMA_LLM_LIBRARY=cuda_v12"),
        "the sentinel must name the runner the node was restarted with; got: {placement:?}"
    );
    assert!(
        judge
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .contains("places the judge on the GPU"),
        "the sentinel must carry the fit reason for the derived tag; got:\n{snap:#}"
    );

    // Requirement (2): the decision and reason are on the NORMAL stream (no --debug needed).
    assert!(
        log.contains("created the GPU-first judge model sage-memory-judge:v17b-gpu"),
        "the normal stream must name the created derived tag; stderr:\n{log}"
    );
    assert!(
        log.contains("SAGE's memory judge is placed on the GPU"),
        "the gate-ON line must report the re-probed GPU placement; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-fresh-derive.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 requirement (3), negative arm: the same fresh-install shape on a machine whose re-probed
/// device genuinely does NOT fit the 942 MiB judge. Stock must stay, no derived tag may be
/// created, and the NORMAL line must carry the computed CPU-fit reason.
#[test]
fn a_fresh_install_with_a_cpu_fit_keeps_the_stock_judge_and_says_why() {
    let _serial = serial();
    let dir = scratch("fresh-derive-cpu");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, engine) = spawn_fresh_install_jack(
        &dir,
        "jack-fresh-cpu.err",
        &routes,
        &env_record,
        &embed_url,
        "128",
    );

    let snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-fresh-cpu.err"]);
    let log = std::fs::read_to_string(dir.join("jack-fresh-cpu.err")).unwrap_or_default();
    let node_env = std::fs::read_to_string(&env_record).unwrap_or_default();
    let seen = lines(&routes);

    assert_eq!(count(&routes, "install"), 1, "routes:\n{}", seen.join("\n"));
    assert_eq!(count(&routes, "start"), 1, "routes:\n{}", seen.join("\n"));
    assert!(
        engine.exists(),
        "the install route must leave the managed engine on disk"
    );
    // The re-probe ran and said CPU: no derived tag may be attempted.
    assert!(
        !seen.iter().any(|line| line == "ollama POST /api/create"),
        "a CPU fit must not create the GPU-first tag; routes:\n{}",
        seen.join("\n")
    );
    let boots = judge_model_boots(&node_env);
    assert!(
        !boots.is_empty(),
        "the node boot must be recorded:\n{node_env}"
    );
    assert!(
        boots
            .iter()
            .all(|line| line == "SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b"),
        "every boot must stay on the stock tag; boot env:\n{node_env}"
    );

    // Requirement (2): the normal line names the effective tag AND the computed reason.
    assert!(
        log.contains("keeps the stock tag sage-memory-judge:v17b"),
        "the normal stream must name the effective stock tag; stderr:\n{log}"
    );
    assert!(
        log.contains("does not fit") && log.contains("942 MiB needed"),
        "the normal line must carry the COMPUTED CPU-fit reason; stderr:\n{log}"
    );
    assert!(
        log.contains("is placed on the CPU (OLLAMA_LLM_LIBRARY=cpu)"),
        "the gate-ON line must report the re-probed CPU placement; stderr:\n{log}"
    );
    // #526: a judge that REALLY is on the CPU must still say so — the honest arm.
    let judge = snap.get("judge").expect("judge report");
    assert_eq!(
        judge.get("device").and_then(serde_json::Value::as_str),
        Some("cpu"),
        "the re-probed CPU fit must record cpu; got:\n{snap:#}"
    );
    assert!(
        judge
            .get("placement")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .contains("OLLAMA_LLM_LIBRARY=cpu"),
        "the sentinel must record the CPU pin it applied; got:\n{snap:#}"
    );
    assert!(
        judge
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .contains("does not fit"),
        "the sentinel must carry the CPU-fit reason; got:\n{snap:#}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-fresh-cpu.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #452/#505: an engine whose backend differs from the PLACEMENT is restarted; one that matches
/// is adopted.
///
/// The defect: SAGE's managed Ollama was an orphan from an earlier boot with a different runner
/// library than the plan. SAGE's `status` says installed+running, so `judge_prep` is `Nothing` and
/// the engine is adopted; on a device where the judge does NOT fit, an unpinned/GPU engine takes
/// VRAM the plan reserved elsewhere, `cudaMalloc` fails, and SAGE reports "judge UNAVAILABLE". The
/// fix verifies the ADOPTED process's own environment and, on a mismatch, restarts it through the
/// node's `start-ollama` route, whose replacement inherits the node's planned library.
///
/// The scripted device is 128 MiB, so the #505 fit calculation places the judge on the CPU: the
/// GPU engine is the mismatch and must be corrected.
///
/// Hermetic: the engine listens on a scratch port and its pid record is under the scratch SAGE
/// home, so nothing here depends on (or touches) whatever answers on the host's 11434.
#[test]
fn an_adopted_engine_is_restarted_when_the_judge_does_not_fit_the_gpu() {
    let _serial = serial();
    let dir = scratch("adopt-ollama");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let device_probe = write_executable(&dir.join("device-probe"), FAKE_DEVICE);
    let ollama_bin = write_executable(&dir.join("fake-ollama"), FAKE_OLLAMA);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let pidfile = dir.join("sage").join("ollamad.pid");
    let record = dir.join("ollama-env.txt");
    // ADOPT mode: `status` reports the engine as already running, and `start-ollama` spawns the
    // replacement with the node's environment (SAGE's `childEnv`).
    std::fs::write(dir.join("adopt-mode"), b"").expect("adopt mode");
    // #448: a measured semantic tier; the judge's provisioning is independent of it, but the
    // explicit gate opt-in below is kept company by a tier so the skip path cannot mask this.
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // THE ORPHAN: a managed engine (SAGE's `childEnv` sets OLLAMA_HOST) launched with a GPU
    // runner the CPU plan does not contain. It carries the #474 cost knobs so the only mismatch
    // measured here is the backend, not the knobs.
    let ollama_addr = format!("127.0.0.1:{}", free_port());
    let mut orphan = StubChild::new(
        Command::new(&ollama_bin)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr)
            .env("JUDGE_TEST_OLLAMA_PIDFILE", &pidfile)
            .env("JUDGE_TEST_OLLAMA_RECORD", &record)
            .env("JUDGE_TEST_OLLAMA_SLOT", "orphan")
            .env("OLLAMA_HOST", &ollama_addr)
            .env("OLLAMA_LLM_LIBRARY", "cuda_v12")
            .env("OLLAMA_KEEP_ALIVE", "-1")
            .env("LLAMA_ARG_THREADS", "4")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the GPU-mode Ollama stand-in"),
    );
    let orphan_pid = u64::from(orphan.id());
    // A killed process stays visible as a zombie until its PARENT reaps it, and the product's
    // liveness probe is `/proc/<pid>` on Linux. In production the orphan's parent is dead (init
    // reaps it), so this test must not be its parent while Jack waits for it to disappear: a
    // thread owns the `wait`, reaping the instant Jack stops the engine.
    let orphan_reaper = std::thread::spawn(move || {
        let _ = orphan.wait();
    });
    // Wait until the orphan has written SAGE's pid record and is listening.
    let deadline = Instant::now() + stand_in_port_bound();
    while Instant::now() < deadline {
        let recorded = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        if recorded == Some(orphan_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut jack = {
        let mut cmd = base_command(&dir, "jack-adopt.err", &routes, &env_record, &embed_url);
        cmd.env("JUDGE_TEST_OLLAMA_BIN", &ollama_bin)
            .env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr)
            .env("JUDGE_TEST_OLLAMA_PIDFILE", &pidfile)
            .env("JUDGE_TEST_OLLAMA_RECORD", &record)
            // #505: a scripted 128 MiB device means the judge does not fit the GPU.
            // The name comes from the product: the self-map scans every `JACK_*` literal in
            // `crates/**` (integration tests included), so a copied name here would drift it.
            .env(jack_sage::embed_server::BIN_ENV, &device_probe)
            .env("JUDGE_TEST_DEVICE_MIB", "128");
        StubChild::new(cmd.spawn().expect("spawn jack"))
    };

    // The restart is the observable: the replacement records the library it inherited. Wait for
    // it explicitly so a missing detection fails on the route log, not in a 60 s attach timeout.
    let deadline = Instant::now() + post_detection_bound();
    while Instant::now() < deadline
        && !lines(&record)
            .iter()
            .any(|line| line.starts_with("replacement "))
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    if !lines(&record)
        .iter()
        .any(|line| line.starts_with("replacement "))
    {
        let jack_err = std::fs::read_to_string(dir.join("jack-adopt.err")).unwrap_or_default();
        reap(&mut jack);
        signal(orphan_pid, libc::SIGKILL);
        let _ = orphan_reaper.join();
        reap(&mut embedder);
        panic!(
            "jack never restarted the adopted GPU-mode engine; routes:\n{}\nengine env:\n{}\n\
             jack stderr:\n{jack_err}",
            lines(&routes).join("\n"),
            lines(&record).join("\n")
        );
    }

    let snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-adopt.err"]);
    assert_eq!(
        snap.get("judge")
            .and_then(|judge| judge.get("enabled"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "the node's report is still the witness; got:\n{snap:#}"
    );
    // #509: the scratch home is an ISOLATED install, and this engine's pid record IS under it, so
    // the engine is provably ours — it must never be reported as another instance's.
    assert!(
        !std::fs::read_to_string(dir.join("jack-adopt.err"))
            .unwrap_or_default()
            .contains("owned by another instance"),
        "an engine recorded under this isolated home must be adopted, not refused"
    );

    // THE ASSERTIONS THIS TEST EXISTS FOR.
    let engine_env = lines(&record);
    assert!(
        engine_env
            .iter()
            .any(|line| line == "orphan library=cuda_v12"),
        "the stand-in must model the defect (a GPU engine where the plan is CPU); got:\n{}",
        engine_env.join("\n")
    );
    assert!(
        engine_env
            .iter()
            .any(|line| line == "replacement library=cpu"),
        "the restarted engine must inherit the node's planned CPU library; got:\n{}",
        engine_env.join("\n")
    );
    assert!(
        !pid_alive(orphan_pid),
        "the GPU-mode engine (pid {orphan_pid}) must be stopped, not adopted"
    );
    assert_eq!(
        count(&routes, "start"),
        1,
        "the restart must go through SAGE's own start route exactly once; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert_eq!(
        count(&routes, "install"),
        0,
        "the engine was installed already; the restart must not download it again; routes:\n{}",
        lines(&routes).join("\n")
    );
    let node_env = std::fs::read_to_string(&env_record).unwrap_or_default();
    assert!(
        node_env
            .lines()
            .any(|line| line == "OLLAMA_LLM_LIBRARY=cpu"),
        "the plan the replacement inherits is the fit calculation's CPU fallback; node env:\n{node_env}"
    );

    // Teardown. The node's engine is SAGE's and Jack deliberately leaves it running, so the test
    // owns the stand-in: kill both the node (through jack) and the replacement.
    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-adopt.err")).unwrap_or_default()
        );
    }
    signal(orphan_pid, libc::SIGKILL);
    let _ = orphan_reaper.join();
    if let Some(replacement) = std::fs::read_to_string(&pidfile)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        signal(replacement, libc::SIGKILL);
        for _ in 0..20 {
            if !pid_alive(replacement) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505: a GPU engine is ADOPTED when the fit calculation also places the judge on the GPU.
///
/// This is the arm that used to fight the ruling: the #452 check compared the adopted engine
/// against a fixed `cpu` pin, so a correct GPU engine was stopped and restarted towards the CPU on
/// every boot. Here the scripted device is 2048 MiB (compute 5.0, so `cuda_v12`), the judge fits,
/// and an adopted engine launched with `cuda_v12` and the #474 knobs IS the plan: no `start`
/// route, no replacement, the engine keeps running.
#[test]
fn an_adopted_gpu_engine_is_left_alone_when_the_plan_is_gpu() {
    let _serial = serial();
    let dir = scratch("adopt-gpu-plan");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let device_probe = write_executable(&dir.join("device-probe"), FAKE_DEVICE);
    let ollama_bin = write_executable(&dir.join("fake-ollama"), FAKE_OLLAMA);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let pidfile = dir.join("sage").join("ollamad.pid");
    let record = dir.join("ollama-env.txt");
    std::fs::write(dir.join("adopt-mode"), b"").expect("adopt mode");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // THE MATCHING ENGINE: the GPU runner the 2048 MiB / compute-5.0 plan selects, plus the #474
    // cost knobs. It is already serving, so SAGE adopts it.
    let ollama_addr = format!("127.0.0.1:{}", free_port());
    let mut orphan = StubChild::new(
        Command::new(&ollama_bin)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr)
            .env("JUDGE_TEST_OLLAMA_PIDFILE", &pidfile)
            .env("JUDGE_TEST_OLLAMA_RECORD", &record)
            .env("JUDGE_TEST_OLLAMA_SLOT", "orphan")
            .env("OLLAMA_HOST", &ollama_addr)
            .env("OLLAMA_LLM_LIBRARY", "cuda_v12")
            .env("OLLAMA_KEEP_ALIVE", "-1")
            .env("LLAMA_ARG_THREADS", "4")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the GPU-mode Ollama stand-in"),
    );
    let orphan_pid = u64::from(orphan.id());
    let orphan_reaper = std::thread::spawn(move || {
        let _ = orphan.wait();
    });
    let deadline = Instant::now() + stand_in_port_bound();
    while Instant::now() < deadline {
        let recorded = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        if recorded == Some(orphan_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut jack = {
        let mut cmd = base_command(&dir, "jack-adopt-gpu.err", &routes, &env_record, &embed_url);
        cmd.env("JUDGE_TEST_OLLAMA_BIN", &ollama_bin)
            .env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr)
            .env("JUDGE_TEST_OLLAMA_PIDFILE", &pidfile)
            .env("JUDGE_TEST_OLLAMA_RECORD", &record)
            // #505: 2048 MiB at compute 5.0 => the judge fits and the plan says cuda_v12.
            // The name comes from the product: the self-map scans every `JACK_*` literal in
            // `crates/**` (integration tests included), so a copied name here would drift it.
            .env(jack_sage::embed_server::BIN_ENV, &device_probe)
            .env("JUDGE_TEST_DEVICE_MIB", "2048");
        StubChild::new(cmd.spawn().expect("spawn jack"))
    };

    // Wait for the attacher record (NOT for a gate-ON report: the fixture ties that to a `start`
    // route, and this arm's whole point is that no start happens).
    let deadline = Instant::now() + attach_bound();
    let attached = loop {
        if let Some(v) = sentinel_json(&dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            if attached >= 1 {
                break v;
            }
        }
        if Instant::now() >= deadline {
            let err = std::fs::read_to_string(dir.join("jack-adopt-gpu.err")).unwrap_or_default();
            reap(&mut jack);
            signal(orphan_pid, libc::SIGKILL);
            let _ = orphan_reaper.join();
            reap(&mut embedder);
            panic!(
                "jack never attached; routes:\n{}\nstderr:\n{err}",
                lines(&routes).join("\n")
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = attached;
    // Same residual as `wait_attached_with_judge`: the sentinel counts the CLAIM, and ATTACHED is
    // process-local with no observable. Scaled, and named as a sleep rather than a wait.
    std::thread::sleep(scaled(Duration::from_millis(250)));

    // #509: this ISOLATED scratch home holds the engine's pid record, so adoption is permitted.
    assert!(
        !std::fs::read_to_string(dir.join("jack-adopt-gpu.err"))
            .unwrap_or_default()
            .contains("owned by another instance"),
        "an engine recorded under this isolated home must be adopted, not refused"
    );

    let engine_env = lines(&record);
    assert!(
        engine_env
            .iter()
            .any(|line| line == "orphan library=cuda_v12"),
        "the engine under test must be the GPU runner; got:\n{}",
        engine_env.join("\n")
    );
    assert!(
        !engine_env
            .iter()
            .any(|line| line.starts_with("replacement ")),
        "a matching GPU engine must NOT be restarted (#505); got:\n{}",
        engine_env.join("\n")
    );
    assert_eq!(
        count(&routes, "start"),
        0,
        "no start route may run for a matching engine; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert!(
        pid_alive(orphan_pid),
        "the adopted GPU engine must keep running (pid {orphan_pid})"
    );
    let node_env = std::fs::read_to_string(&env_record).unwrap_or_default();
    assert!(
        node_env
            .lines()
            .any(|line| line == "OLLAMA_LLM_LIBRARY=cuda_v12"),
        "the node environment must carry the planned GPU runner; node env:\n{node_env}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    let _ = wait_child_exit(&mut jack, scaled(Duration::from_secs(8)).as_secs());
    signal(orphan_pid, libc::SIGKILL);
    let _ = orphan_reaper.join();
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

// --- #525: the judge is warmed in the background at node start --------------------------------

/// Wait until the fake managed-Ollama recorded its `warm ` line (the warm thread races the probe).
fn warm_up_recorded(routes: &Path, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if count_prefix(routes, "warm ") > 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    count_prefix(routes, "warm ") > 0
}

/// #525: at node start the owner sends ONE background `/v1/chat/completions` warm-up for the tag
/// the node was actually booted with (the derived GPU tag here), and the session attaches WITHOUT
/// waiting for it: the stand-in HOLDS the warm request open.
#[test]
fn a_started_node_warms_the_judge_in_the_background() {
    let _serial = serial();
    let dir = scratch("judge-warm-background");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, _engine) = spawn_fresh_install_jack_with(
        &dir,
        "jack-warm.err",
        &routes,
        &env_record,
        &embed_url,
        "2048",
        &[
            (
                "JUDGE_TEST_WARM_PROMPT",
                jack_sage::judge_server::JUDGE_WARM_PROMPT.to_string(),
            ),
            ("JUDGE_TEST_HOLD_WARM", "1".to_string()),
        ],
    );

    // THE ASSERTION THIS TEST EXISTS FOR: `ensure()` returns (the attacher is recorded) while the
    // warm request is still held open by the stand-in.
    let _snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-warm.err"]);

    assert!(
        warm_up_recorded(&routes, 10),
        "the node start must send the warm-up; routes:\n{}",
        lines(&routes).join("\n")
    );
    let seen = lines(&routes);
    assert_eq!(
        count_prefix(&routes, "warm "),
        1,
        "exactly one warm-up must be sent per process; routes:\n{}",
        seen.join("\n")
    );
    assert!(
        seen.iter()
            .any(|line| line == "warm model=sage-memory-judge:v17b-gpu"),
        "the warm-up must carry the derived tag the node was booted with; routes:\n{}",
        seen.join("\n")
    );
    // The request is still held, so its completion line cannot exist yet: the session attached
    // BEFORE the warm-up completed, which is the whole point of doing it in the background.
    let log = std::fs::read_to_string(dir.join("jack-warm.err")).unwrap_or_default();
    assert!(
        !log.contains("warmed in"),
        "the session must not wait for the warm-up; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-warm.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #525: a gate the node did not build is never warmed (and is not even probed). The stand-in
/// reports the gate OFF although this run asked `start-ollama`, so the fake's usual
/// `gate_on or asked("start")` rule would otherwise flip it ON.
#[test]
fn a_gate_off_node_is_not_warmed() {
    let _serial = serial();
    let dir = scratch("judge-warm-gate-off");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, _engine) = spawn_fresh_install_jack_with(
        &dir,
        "jack-warm-off.err",
        &routes,
        &env_record,
        &embed_url,
        "2048",
        &[("JUDGE_TEST_GATE_FORCE_OFF", "1".to_string())],
    );

    let snap = wait_attached(&dir, &mut [&mut jack], 1, &["jack-warm-off.err"]);
    // Give a wrong implementation the same window the warm-up would need to arrive.
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        count_prefix(&routes, "warm "),
        0,
        "a gate that is OFF must never receive a warm-up; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert_eq!(
        count_prefix(&routes, "probe "),
        0,
        "an OFF gate is not probed either; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-warm-off.err")).unwrap_or_default();
    assert!(
        !log.contains("warmed in") && !log.contains("is still loading"),
        "no warm-up may run for an OFF gate; stderr:\n{log}"
    );
    assert_eq!(
        snap.get("judge")
            .and_then(|judge| judge.get("enabled"))
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "the sentinel must carry the node's OFF report; got:\n{snap:#}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-warm-off.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #368: the pinned v11.26.1 node reports a non-nil `fleet-policy-pin` gate with ZERO judges
/// even when `JACK_SAGE_MEMORY_GATE=off` removed every judge env var. The node reports
/// `enabled: true, judges: 0` and Jack must read that report as OFF (no judge, no gate), must
/// not warm or probe a judge, and a write made in this session must be COMMITTED (not held) and
/// recallable.
///
/// Real-node truth this stand-in reproduces (observed on the pinned v11.26.1 binary, 2026-12-16):
/// the zero-judge gate does NOT judge and does NOT hold — the submit is accepted and the node's
/// own auto-voter quorum-commits it (status `proposed` -> `committed`; recall returns it as
/// `status: "committed"`, `memory_gate_verdicts` stays empty). The stand-in answers the submit
/// as committed at once, so the assertion below is the COMMITTED claim (never `proposed`/held)
/// the real node settles to.
///
/// Gated on `live-transport`: the write half of this test drives `--invoke-tool-commit`, which a
/// default-feature build refuses ("this build has no live-transport feature, so nothing can be
/// committed"). It therefore runs in the `feature-gates` job's `live-transport` leg, not in the
/// default-feature `test` job.
#[cfg(feature = "live-transport")]
#[test]
fn a_gate_off_node_reports_off_and_stores_a_write() {
    let _serial = serial();
    let dir = scratch("gate-off-zero-judges-368");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let memory_store = dir.join("memory-store.jsonl");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, _engine) = spawn_fresh_install_jack_with(
        &dir,
        "jack-368.err",
        &routes,
        &env_record,
        &embed_url,
        "2048",
        &[
            ("JACK_SAGE_MEMORY_GATE", "off".to_string()),
            ("JUDGE_TEST_GATE_ZERO_JUDGES", "1".to_string()),
            (
                "JUDGE_TEST_MEMORY_STORE",
                memory_store.display().to_string(),
            ),
        ],
    );

    let snap = wait_attached(&dir, &mut [&mut jack], 1, &["jack-368.err"]);
    // Give a wrong implementation the same window the warm-up would need to arrive.
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        snap.get("judge")
            .and_then(|judge| judge.get("enabled"))
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "a zero-judge gate holds nothing, so `active` stays false and no held lane is \
         surfaced (#411 — the report itself is `Unjudged`, never `Off`); got:\n{snap:#}"
    );
    assert_eq!(
        count_prefix(&routes, "warm "),
        0,
        "a zero-judge gate must never receive a warm-up; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert_eq!(
        count_prefix(&routes, "probe "),
        0,
        "a zero-judge gate is not probed either; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-368.err")).unwrap_or_default();
    assert!(
        !log.contains("warmed in") && !log.contains("is still loading"),
        "no warm-up may run when the gate has zero judges; stderr:\n{log}"
    );

    let addr = snap
        .get("addr")
        .and_then(serde_json::Value::as_str)
        .expect("the sentinel records the node address");
    let url = if addr.starts_with("http") {
        addr.to_string()
    } else {
        format!("http://{addr}")
    };

    // A memory write through the real tool path, with the SAME gate-off env and the node.
    let fact = "The #368 gate-off write is stored and recallable.";
    let write = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--invoke-tool")
        .arg("remember_fact")
        .arg("--input")
        .arg(serde_json::json!({ "fact": fact }).to_string())
        .arg("--invoke-tool-commit")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env(jack_config::CONFIG_DIR_KEYS[0], &dir)
        .env("JACK_SAGE_URL", &url)
        .env("JACK_SAGE_MEMORY_GATE", "off")
        .env("JACK_EMBED_URL", &embed_url)
        .stdin(Stdio::null())
        .output()
        .expect("run the memory write");
    let write_out = String::from_utf8_lossy(&write.stdout);
    let write_err = String::from_utf8_lossy(&write.stderr);
    assert!(
        write.status.success(),
        "the write must commit against a gate-off node; stdout:\n{write_out}\nstderr:\n{write_err}"
    );
    let write_json: serde_json::Value =
        serde_json::from_str(write_out.trim()).unwrap_or_else(|_| serde_json::json!({}));
    assert_eq!(
        write_json
            .get("turn_end")
            .and_then(|t| t.get("status"))
            .and_then(serde_json::Value::as_str),
        Some("ok"),
        "the turn-end commit must succeed on a gate-off node; stdout:\n{write_out}"
    );
    assert_eq!(
        write_json
            .get("turn_end")
            .and_then(|t| t.get("committed"))
            .and_then(serde_json::Value::as_u64),
        Some(1),
        "the write must be reported COMMITTED, not held; stdout:\n{write_out}"
    );
    assert_eq!(
        write_json
            .get("turn_end")
            .and_then(|t| t.get("held"))
            .and_then(serde_json::Value::as_u64),
        Some(0),
        "nothing may be held on a gate-off node; stdout:\n{write_out}"
    );
    let stored = std::fs::read_to_string(&memory_store).unwrap_or_default();
    assert!(
        stored.contains(fact),
        "the node stand-in must have stored the write; store:\n{stored}\nstdout:\n{write_out}"
    );
    assert!(
        !stored.contains("\"status\": \"proposed\"") && !stored.contains("\"status\":\"proposed\""),
        "the stored record must not be left proposed (held); store:\n{stored}"
    );
    assert!(
        stored
            .lines()
            .filter(|line| !line.trim().is_empty())
            .any(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .map(|row| {
                        row.get("content").and_then(serde_json::Value::as_str) == Some(fact)
                            && row.get("status").and_then(serde_json::Value::as_str)
                                == Some("committed")
                    })
                    .unwrap_or(false)
            }),
        "the stored record must carry status committed, not proposed; store:\n{stored}"
    );

    // Recall it from the same node, in this same session's env.
    let recall = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--sage-recall")
        .arg(fact)
        .arg("--json")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env(jack_config::CONFIG_DIR_KEYS[0], &dir)
        .env("JACK_SAGE_URL", &url)
        .env("JACK_SAGE_MEMORY_GATE", "off")
        .env("JACK_EMBED_URL", &embed_url)
        .stdin(Stdio::null())
        .output()
        .expect("run the recall");
    let recall_out = String::from_utf8_lossy(&recall.stdout);
    let recall_err = String::from_utf8_lossy(&recall.stderr);
    assert!(
        recall.status.success(),
        "the recall must succeed; stdout:\n{recall_out}\nstderr:\n{recall_err}"
    );
    assert!(
        recall_out.contains(fact),
        "the stored write must be recallable; stdout:\n{recall_out}\nstderr:\n{recall_err}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-368.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #525: a warm-up failure is a NORMAL line ("warm-up failed"), never a failed session: the node
/// stays up, the gate report stands, and the process exits on its own SIGTERM.
#[test]
fn a_failed_warm_up_is_logged_and_does_not_fail_the_session() {
    let _serial = serial();
    let dir = scratch("judge-warm-failed");
    common::guard_thread(&dir);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let (mut jack, _engine) = spawn_fresh_install_jack_with(
        &dir,
        "jack-warm-fail.err",
        &routes,
        &env_record,
        &embed_url,
        "2048",
        &[
            (
                "JUDGE_TEST_WARM_PROMPT",
                jack_sage::judge_server::JUDGE_WARM_PROMPT.to_string(),
            ),
            ("JUDGE_TEST_WARM_FAIL", "1".to_string()),
        ],
    );

    let snap = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-warm-fail.err"]);
    assert!(
        warm_up_recorded(&routes, 10),
        "the warm-up must be attempted; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = wait_for_stderr(&dir, "jack-warm-fail.err", "warm-up failed", 20);
    assert!(
        log.contains("warm-up failed"),
        "the failure is a normal line; stderr:\n{log}"
    );
    assert!(
        !log.contains("warmed in"),
        "a refused warm-up must never read as warmed; stderr:\n{log}"
    );
    assert_eq!(
        snap.get("judge")
            .and_then(|judge| judge.get("enabled"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "the warm failure must not fail the session; got:\n{snap:#}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        reap_fresh_install(&dir, &mut embedder);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-warm-fail.err")).unwrap_or_default()
        );
    }
    reap_fresh_install(&dir, &mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

// --- #522: the pinned judge model is seeded before the first boot ------------------------------

const JUDGE_FAKE_CONFIG: &[u8] = b"fake judge config blob";
const JUDGE_FAKE_CONFIG_SHA: &str =
    "19b34153a39501dce904e626b91a0c819a120ca3ee38f0df6cb97c7c9a9bb3ed";
const JUDGE_FAKE_MODEL: &[u8] = b"fake judge model blob";
const JUDGE_FAKE_MODEL_SHA: &str =
    "c61b7e4c753ae3b62357b22fe4a6081fcdbcdddabbd2db84ed294e17936f0abc";

/// Write a complete pinned `sage-memory-judge:v17b` entry into an Ollama model store, following
/// the shipped layout (`manifests/registry.ollama.ai/library/<name>/<tag>` + `blobs/sha256-<hex>`).
/// `note` makes the manifest bytes differ while every referenced blob stays valid and identical.
fn write_judge_store(store: &Path, note: Option<&str>) -> PathBuf {
    write_judge_store_tag(store, "v17b", note)
}

/// [`write_judge_store`] for an arbitrary tag: an in-place upgrade test needs the PREVIOUS pin's
/// entry (a tag this binary no longer builds) beside the new one.
fn write_judge_store_tag(store: &Path, tag: &str, note: Option<&str>) -> PathBuf {
    let blobs = store.join("blobs");
    std::fs::create_dir_all(&blobs).expect("blobs dir");
    std::fs::write(
        blobs.join(format!("sha256-{JUDGE_FAKE_CONFIG_SHA}")),
        JUDGE_FAKE_CONFIG,
    )
    .expect("config blob");
    std::fs::write(
        blobs.join(format!("sha256-{JUDGE_FAKE_MODEL_SHA}")),
        JUDGE_FAKE_MODEL,
    )
    .expect("model blob");
    let mut manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.docker.distribution.manifest.v2+json",
        "config": {
            "mediaType": "application/vnd.docker.container.image.v1+json",
            "digest": format!("sha256:{JUDGE_FAKE_CONFIG_SHA}"),
            "size": JUDGE_FAKE_CONFIG.len(),
        },
        "layers": [{
            "mediaType": "application/vnd.ollama.image.model",
            "digest": format!("sha256:{JUDGE_FAKE_MODEL_SHA}"),
            "size": JUDGE_FAKE_MODEL.len(),
        }],
    });
    if let Some(note) = note {
        manifest["note"] = serde_json::json!(note);
    }
    let path = store
        .join("manifests")
        .join("registry.ollama.ai")
        .join("library")
        .join("sage-memory-judge")
        .join(tag);
    std::fs::create_dir_all(path.parent().expect("manifest parent")).expect("manifest dir");
    std::fs::write(&path, serde_json::to_vec(&manifest).expect("serialise")).expect("manifest");
    path
}

/// #522: a fresh install with the pinned model in a local source store must place it in THIS
/// install's managed store BEFORE the node's first boot, so SAGE's boot-time `EnsureJudgeModel`
/// never starts the 833 MB pull that a turn's end cancels.
#[test]
fn a_fresh_install_seeds_the_pinned_judge_model_before_the_first_boot() {
    let _serial = serial();
    let dir = scratch("seed-judge-model");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // The operator/shared store under the scratch `$HOME`. `JACK_CONFIG_DIR` is the install's own
    // home, so `<dir>/.jack/sage/ollama-models` is a SOURCE, not the install store
    // (`<dir>/sage/ollama-models`).
    let source = dir.join(".jack").join("sage").join("ollama-models");
    let source_manifest = write_judge_store(&source, None);
    let source_bytes = std::fs::read(&source_manifest).expect("source manifest");

    let mut jack = StubChild::new(
        base_command(&dir, "jack-seed.err", &routes, &env_record, &embed_url)
            .spawn()
            .expect("spawn jack"),
    );
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-seed.err"]);

    let install = dir.join("sage").join("ollama-models");
    let installed = install
        .join("manifests")
        .join("registry.ollama.ai")
        .join("library")
        .join("sage-memory-judge")
        .join("v17b");
    assert_eq!(
        std::fs::read(&installed).expect("seeded manifest"),
        source_bytes,
        "the pinned manifest must be in THIS install's store"
    );
    for (sha, bytes) in [
        (JUDGE_FAKE_CONFIG_SHA, JUDGE_FAKE_CONFIG),
        (JUDGE_FAKE_MODEL_SHA, JUDGE_FAKE_MODEL),
    ] {
        let blob = install.join("blobs").join(format!("sha256-{sha}"));
        assert_eq!(
            std::fs::read(&blob).expect("seeded blob"),
            bytes,
            "every referenced blob must be seeded"
        );
    }
    // The source store is READ ONLY: its manifest is byte-identical after the seed.
    assert_eq!(
        std::fs::read(&source_manifest).expect("source manifest after"),
        source_bytes
    );
    // THE ASSERTION THIS TEST EXISTS FOR: the node's boot-time pull never ran.
    assert_eq!(
        count(&routes, "judge-download"),
        0,
        "the first boot must not attempt a network pull; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-seed.err")).unwrap_or_default();
    assert!(
        log.contains("seeded SAGE's managed judge model sage-memory-judge:v17b"),
        "the seed must be named on the normal stream; stderr:\n{log}"
    );
    assert!(
        log.contains(&install.display().to_string()),
        "the line must name THIS install's store; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-seed.err")).unwrap_or_default()
        );
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #522: an already-complete install store is a no-op. A DIFFERENT valid source entry for the
/// same tag proves the seed path did not run: re-seeding would replace the manifest bytes.
#[test]
fn an_already_seeded_judge_store_is_not_reseeded() {
    let _serial = serial();
    let dir = scratch("seed-judge-noop");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    let install = dir.join("sage").join("ollama-models");
    let installed = write_judge_store(&install, None);
    let before = std::fs::read(&installed).expect("pre-seeded manifest");

    let source = dir.join(".jack").join("sage").join("ollama-models");
    write_judge_store(&source, Some("a different store must not overwrite this"));

    let mut jack = StubChild::new(
        base_command(&dir, "jack-seed-noop.err", &routes, &env_record, &embed_url)
            .spawn()
            .expect("spawn jack"),
    );
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-seed-noop.err"]);

    assert_eq!(
        std::fs::read(&installed).expect("manifest after"),
        before,
        "an already-complete store must be a no-op"
    );
    assert_eq!(
        count(&routes, "judge-download"),
        0,
        "a complete store needs no pull; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-seed-noop.err")).unwrap_or_default();
    assert!(
        !log.contains("seeded SAGE's managed judge model"),
        "no seed line for an already-present entry; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-seed-noop.err")).unwrap_or_default()
        );
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #503: an IN-PLACE UPGRADE attaches to the node the previous release left running. The new
/// binary's pin must be seeded into THIS install's store on that attach — before the replacement
/// node boots — so the upgrade's first start on the new pin finds it already present instead of
/// holding every gated write behind a network fetch. A second upgrade with the SAME pin is a no-op:
/// a different valid source must not replace the seeded bytes.
#[test]
fn an_in_place_upgrade_seeds_the_new_pinned_model_before_the_replacement_boots() {
    let _serial = serial();
    let dir = scratch("upgrade-seed-judge-model");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // The PREVIOUS release's store: a complete entry for the old pin (`v16`). This binary's pin
    // (`v17b`) is absent — exactly the upgrade shape.
    let install = dir.join("sage").join("ollama-models");
    let old = write_judge_store_tag(&install, "v16", None);
    let old_bytes = std::fs::read(&old).expect("old manifest");

    // 1. The old release's node is up (its process runs with the gate off, so it seeded nothing).
    let mut old_jack = StubChild::new(
        base_command(
            &dir,
            "jack-upgrade-old.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .env("JACK_SAGE_MEMORY_GATE", "off")
        .spawn()
        .expect("spawn the pre-upgrade jack"),
    );
    let _ = wait_attached(&dir, &mut [&mut old_jack], 1, &["jack-upgrade-old.err"]);
    let downloads_before = count(&routes, "judge-download");

    // 2. The upgrade is visible: a local store now holds the NEW pin (the operator's shared store,
    //    or another install that already fetched it). The upgraded binary attaches to the old node.
    let source = dir.join(".jack").join("sage").join("ollama-models");
    let source_manifest = write_judge_store(&source, None);
    let new_bytes = std::fs::read(&source_manifest).expect("source manifest");

    let mut new_jack = StubChild::new(
        base_command(
            &dir,
            "jack-upgrade-new.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .spawn()
        .expect("spawn the upgraded jack"),
    );
    let snap = wait_attached(
        &dir,
        &mut [&mut old_jack, &mut new_jack],
        2,
        &["jack-upgrade-old.err", "jack-upgrade-new.err"],
    );
    let node_pid = snap
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the running node's pid");

    // THE ORDERING WITNESS: the attach seeded the new pin into this install's store. Step 3 is
    // graded from the store itself at boot, so a seed that had not landed first would fetch there.
    let installed = install
        .join("manifests")
        .join("registry.ollama.ai")
        .join("library")
        .join("sage-memory-judge")
        .join("v17b");
    assert_eq!(
        std::fs::read(&installed).expect("seeded manifest"),
        new_bytes,
        "the attach must seed the new pinned entry before the replacement boots"
    );
    assert_eq!(
        std::fs::read(&old).expect("old manifest after"),
        old_bytes,
        "the previous release's entry is not this pin's business"
    );
    for (sha, bytes) in [
        (JUDGE_FAKE_CONFIG_SHA, JUDGE_FAKE_CONFIG),
        (JUDGE_FAKE_MODEL_SHA, JUDGE_FAKE_MODEL),
    ] {
        assert_eq!(
            std::fs::read(install.join("blobs").join(format!("sha256-{sha}")))
                .expect("seeded blob"),
            bytes,
            "every referenced blob must be seeded by the upgrade attach"
        );
    }
    let log = std::fs::read_to_string(dir.join("jack-upgrade-new.err")).unwrap_or_default();
    assert!(
        log.contains("seeded SAGE's managed judge model sage-memory-judge:v17b"),
        "the upgrade's seed must be named on the normal stream; stderr:\n{log}"
    );

    // 3. The old node goes; the upgraded binary cold-starts the replacement. Its boot must find the
    //    seeded entry (no new fetch), and a DIFFERENT valid source for the same pin must not
    //    replace the seeded bytes — the second-upgrade, unchanged-pin no-op arm.
    for (jack, name) in [
        (&mut old_jack, "jack-upgrade-old.err"),
        (&mut new_jack, "jack-upgrade-new.err"),
    ] {
        signal(u64::from(jack.id()), libc::SIGTERM);
        if !wait_child_exit(jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
            reap(jack);
            panic!(
                "{name} did not exit on SIGTERM; stderr:\n{}",
                std::fs::read_to_string(dir.join(name)).unwrap_or_default()
            );
        }
    }
    assert!(
        wait_gone(node_pid, scaled(Duration::from_secs(8)).as_secs()),
        "the old node outlived its last attacher"
    );

    write_judge_store(
        &source,
        Some("a second upgrade with an unchanged pin must not reseed"),
    );
    let mut replacement = StubChild::new(
        base_command(
            &dir,
            "jack-upgrade-replacement.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .spawn()
        .expect("spawn the replacement jack"),
    );
    let _ = wait_attached_with_judge(
        &dir,
        &mut [&mut replacement],
        1,
        &["jack-upgrade-replacement.err"],
    );

    assert_eq!(
        count(&routes, "judge-download"),
        downloads_before,
        "the replacement's boot must find the seeded model and fetch nothing; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert_eq!(
        std::fs::read(&installed).expect("manifest after the second upgrade"),
        new_bytes,
        "an unchanged pin is a no-op: a different source must not replace the seeded bytes"
    );
    let log = std::fs::read_to_string(dir.join("jack-upgrade-replacement.err")).unwrap_or_default();
    assert!(
        !log.contains("seeded SAGE's managed judge model"),
        "the second upgrade must not reseed; stderr:\n{log}"
    );

    signal(u64::from(replacement.id()), libc::SIGTERM);
    let _ = wait_child_exit(&mut replacement, scaled(SIGTERM_EXIT_BOUND).as_secs());
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

// --- #524: the pinned managed-Ollama RUNTIME is seeded before the first boot ---------------------

/// The fake node's embedded `engineRelease` pin, rewritten to the version a scratch source carries
/// (#524). The default (`99.99.99`) is deliberately a version no real runtime carries, so a test
/// can never seed from a developer machine's `~/.jack` runtime. See [`ENGINE_RELEASE_PIN`] for why
/// the sentinel cannot be `0.0.0`.
fn fake_node_pinned(version: &str) -> String {
    FAKE_NODE.replace(
        "releases/download/v99.99.99/",
        &format!("releases/download/v{version}/"),
    )
}

/// Write a minimal but COMPLETE managed-Ollama runtime tree that carries `version` (#524): the
/// client binary and the runner SAGE spawns, plus a library and a relative symlink so placement
/// exercises every entry kind.
fn write_managed_runtime(root: &Path, version: &str) {
    let bin = root.join("bin").join("ollama");
    write_executable(
        &bin,
        &format!("#!/bin/sh\n# ollama client version {version}\nexit 0\n"),
    );
    write_executable(
        &root.join("lib").join("ollama").join("llama-server"),
        "#!/bin/sh\nexit 0\n",
    );
    let library = root.join("lib").join("ollama").join("libggml.so.1.0.0");
    std::fs::write(&library, b"fake runner library").expect("runtime library");
    std::os::unix::fs::symlink(
        "libggml.so.1.0.0",
        root.join("lib").join("ollama").join("libggml.so.1"),
    )
    .expect("runtime symlink");
}

/// #524: a fresh install whose machine already holds the SAME pinned runtime must place it in THIS
/// install's SAGE home BEFORE the node boots, so SAGE's status reads `ollama_engine_installed` and
/// its `install-ollama` route never starts the 1.4 GB download.
#[test]
fn a_fresh_install_seeds_the_pinned_ollama_runtime_before_the_first_boot() {
    let _serial = serial();
    let dir = scratch("seed-ollama-runtime");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    // The SAGE binary pins 0.31.1; the scratch source carries the same version.
    write_executable(&dir.join("sage-gui"), &fake_node_pinned("0.31.1"));
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);

    // `<dir>/.jack/sage/ollama` is a SOURCE (the config home under the scratch $HOME);
    // `<dir>/sage/ollama` is this install's own tree.
    let source = dir.join(".jack").join("sage").join("ollama");
    write_managed_runtime(&source, "0.31.1");
    let source_bin = std::fs::read(source.join("bin").join("ollama")).expect("source binary");
    let install = dir.join("sage").join("ollama");

    let mut jack = StubChild::new(
        base_command(
            &dir,
            "jack-seed-runtime.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .env("JUDGE_TEST_MANAGED_RUNTIME", &install)
        .spawn()
        .expect("spawn jack"),
    );
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-seed-runtime.err"]);

    assert_eq!(
        std::fs::read(install.join("bin").join("ollama")).expect("seeded binary"),
        source_bin,
        "the pinned runtime binary must be in THIS install's SAGE home"
    );
    assert!(
        install
            .join("lib")
            .join("ollama")
            .join("llama-server")
            .is_file(),
        "the runner must be seeded too"
    );
    assert_eq!(
        std::fs::read_link(install.join("lib").join("ollama").join("libggml.so.1"))
            .expect("seeded symlink"),
        PathBuf::from("libggml.so.1.0.0"),
        "the relative symlink must be recreated, not followed"
    );
    // The source is READ ONLY.
    assert_eq!(
        std::fs::read(source.join("bin").join("ollama")).expect("source after"),
        source_bin
    );

    // THE ASSERTIONS THIS TEST EXISTS FOR: the install route never ran, so no download happened.
    assert_eq!(
        count(&routes, "install"),
        0,
        "a seeded pinned runtime must not be downloaded again; routes:\n{}",
        lines(&routes).join("\n")
    );
    assert_eq!(
        count(&routes, "start"),
        1,
        "the seeded runtime is started through SAGE's own route; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-seed-runtime.err")).unwrap_or_default();
    assert!(
        log.contains("seeded SAGE's managed Ollama runtime 0.31.1"),
        "the seed must be named with the version on the normal stream; stderr:\n{log}"
    );
    assert!(
        log.contains(&source.display().to_string()),
        "the line must name the source it was reused from; stderr:\n{log}"
    );
    assert!(
        log.contains(&install.display().to_string()),
        "the line must name THIS install's SAGE home; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-seed-runtime.err")).unwrap_or_default()
        );
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #524: with no local runtime at all, the download route is the fallback and the normal line says
/// so. The fake pin is the stand-in default (99.99.99), which no real runtime carries, so the
/// result is independent of a developer machine's `~/.jack`.
#[test]
fn a_fresh_install_without_a_local_runtime_downloads_it() {
    let _serial = serial();
    let dir = scratch("seed-ollama-nosource");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);
    let install = dir.join("sage").join("ollama");

    let mut jack = StubChild::new(
        base_command(
            &dir,
            "jack-seed-nosource.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .env("JUDGE_TEST_MANAGED_RUNTIME", &install)
        .spawn()
        .expect("spawn jack"),
    );
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-seed-nosource.err"]);

    assert_eq!(
        count(&routes, "install"),
        1,
        "no reusable runtime means the download route runs; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-seed-nosource.err")).unwrap_or_default();
    // The fallback line is shared by both refusal arms (`NoSource` and `Unusable`); the strict
    // `NoSource` wording is the unit test `no_local_runtime_is_the_download_fallback`, which cannot
    // see a developer machine's real `~/.jack`. Here the route log is the witness that the download
    // fallback ran.
    assert!(
        log.contains("downloading:"),
        "the normal line must say the download is the fallback; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-seed-nosource.err")).unwrap_or_default()
        );
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #524: a COMPLETE local runtime of another version must never be reused — the mismatch is named
/// and the download fallback runs. This is the "do not reuse a mismatched runtime" arm; the fake pin
/// (99.99.99) cannot match any real runtime, so the arm is deterministic on any host.
#[test]
fn a_complete_local_runtime_of_another_version_is_not_reused() {
    let _serial = serial();
    let dir = scratch("seed-ollama-mismatch");
    common::guard_thread(&dir);
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let routes = dir.join("routes.txt");
    let env_record = dir.join("node-env.txt");
    let (mut embedder, embed_url) = start_remote_embedder(&dir);
    let install = dir.join("sage").join("ollama");

    // A complete runtime of a DIFFERENT release under the scratch source store.
    let source = dir.join(".jack").join("sage").join("ollama");
    write_managed_runtime(&source, "0.34.4");

    let mut jack = StubChild::new(
        base_command(
            &dir,
            "jack-seed-mismatch.err",
            &routes,
            &env_record,
            &embed_url,
        )
        .env("JUDGE_TEST_MANAGED_RUNTIME", &install)
        .spawn()
        .expect("spawn jack"),
    );
    let _ = wait_attached_with_judge(&dir, &mut [&mut jack], 1, &["jack-seed-mismatch.err"]);

    assert!(
        !install.join("bin").join("ollama").exists(),
        "a runtime of another pinned version must not be placed"
    );
    assert_eq!(
        count(&routes, "install"),
        1,
        "the download route is the fallback for a mismatched runtime; routes:\n{}",
        lines(&routes).join("\n")
    );
    let log = std::fs::read_to_string(dir.join("jack-seed-mismatch.err")).unwrap_or_default();
    assert!(
        log.contains("is not reusable") && log.contains(&source.display().to_string()),
        "the refusal must name the source on the normal stream; stderr:\n{log}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, scaled(SIGTERM_EXIT_BOUND).as_secs()) {
        reap(&mut jack);
        panic!(
            "jack did not exit on SIGTERM; stderr:\n{}",
            std::fs::read_to_string(dir.join("jack-seed-mismatch.err")).unwrap_or_default()
        );
    }
    reap(&mut embedder);
    let _ = std::fs::remove_dir_all(&dir);
}
