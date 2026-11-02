#![cfg(unix)]
//! #436 S1: the **binary** uses SAGE's own managed reranker.
//!
//! SAGE owns the reranker: `rerankd` starts one llama.cpp sidecar on loopback 8082, adopts a
//! healthy one across restarts, and re-starts a managed sidecar at each boot. Jack must NOT spawn
//! its own and must NOT set `SAGE_RERANK_*`; it asks the node's setup routes instead
//! (`status → install-engine/download → start`) and calls `start` again when the node's own probe
//! says the sidecar is down. The stand-in node implements those routes and answers
//! `POST /v1/rerank` itself, so the whole wiring is exercised without a model or a real node.
//!
//! What each test pins:
//!
//! * a sidecar the node reports down is started through `POST …/setup/start`, then Jack's own real
//!   rerank probe (not an HTTP ping) is the evidence, and the sentinel names the managed tier, the
//!   sidecar log, and the measured 10-document cost
//!   ([`a_down_sidecar_is_started_through_the_nodes_setup_route`]);
//! * a healthy, already-managed sidecar is ADOPTED — `start` is never called, so an operator's
//!   running reranker is not disturbed ([`an_adopted_sidecar_is_not_started_again`]);
//! * a running sidecar with no managed preference is started once so SAGE will bring it back at
//!   the next boot ([`a_running_unmanaged_sidecar_is_marked_managed`]);
//! * a node without the managed reranker is reported LOUDLY and recall falls back to RRF
//!   ([`no_managed_reranker_is_loud`]);
//! * a dashboard health body without `embedder.reranker` is reported unverified
//!   ([`a_health_without_the_reranker_block_is_reported_unverified`]).
//!
//! Every test also asserts the child environment carries NO `SAGE_RERANK_*`: a launcher's value
//! must not override SAGE's stored managed preference.

mod common;

use common::write_executable;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in implementing the managed-reranker setup routes.
///
/// State is per-process: `RERANK_TEST_RUNNING` seeds the sidecar as up/down, `RERANK_TEST_MANAGED`
/// seeds the persisted preference, `RERANK_TEST_AVAILABLE=0` makes the node a build with no
/// rerankd manager, and `RERANK_TEST_HEALTH_BLOCK=0` makes the dashboard health answer the metrics
/// shape. Every request line is appended to `RERANK_TEST_CALLS`.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
url = "http://%s" % addr
calls_path = os.environ.get("RERANK_TEST_CALLS", "")
with open(os.environ["RERANK_TEST_ENV"], "w") as f:
    for k in ("SAGE_RERANK_ENABLED", "SAGE_RERANK_KIND", "SAGE_RERANK_URL", "SAGE_RERANK_MODEL",
              "SAGE_RERANK_TIMEOUT_MS"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
available = os.environ.get("RERANK_TEST_AVAILABLE", "1") == "1"
running = os.environ.get("RERANK_TEST_RUNNING", "0") == "1"
managed = os.environ.get("RERANK_TEST_MANAGED", "0") == "1"
health_block = os.environ.get("RERANK_TEST_HEALTH_BLOCK", "1") == "1"

def record(method, path):
    if calls_path:
        with open(calls_path, "a") as f:
            f.write("%s %s\n" % (method, path))

def respond(c, status, body, ctype="application/json"):
    c.sendall(("HTTP/1.1 %d OK\r\nContent-Type: %s\r\nContent-Length: %d\r\nConnection: close\r\n\r\n"
               % (status, ctype, len(body))).encode() + body)
    # The header promises `Connection: close`, so the stand-in must actually close: a peer that
    # writes a complete sized body and then keeps the socket open made a close-delimited reader
    # sit on its read timeout and throw the answer away (job 152318 red).
    c.close()

def full_body(c, head, rest):
    length = 0
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        if k.strip().lower() == b"content-length":
            length = int(v.strip() or 0)
    body = rest
    while len(body) < length:
        chunk = c.recv(length - len(body))
        if not chunk:
            break
        body += chunk
    return body

def request_headers(head):
    out = {}
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        # The key must be decoded: `operator_ok` looks headers up by `str`, and a bytes key made
        # every lookup miss, so this gate answered 403 to a correctly-shaped request (#447).
        out[k.strip().lower().decode("latin-1")] = v.strip().decode("latin-1", "replace")
    return out

# The node's REAL operator gate on the guided-setup wizard: the browser shape ONLY. `Origin` must
# equal the request authority and `Sec-Fetch-Site` must be `same-origin`, and the request must
# carry NO agent identity: the node rejects any request with `X-Agent-Id` from its browser arm
# (`isLoopbackCEREBRUMBrowserRequest`) and 403s it in `cerebrumBrowserLocalityGate`. Measured on a
# scratch node (#447): browser-only 200, browser + X-Agent-Id 403, bare 403.
def operator_ok(head):
    h = request_headers(head)
    host = h.get("host", "")
    if h.get("x-agent-id"):
        return False
    return bool(host) and h.get("sec-fetch-site") == "same-origin" \
        and h.get("origin") == "http://" + host

# Negative control for the gate ITSELF: accept the canonical browser shape, reject a bare request
# and the signed shape. Without the signed case, adding agent headers back to the call (the exact
# regression #447 is about) would still pass CI.
def _operator_probe(extra):
    return b"GET /probe HTTP/1.1\r\nHost: 127.0.0.1:1\r\n" + extra + b"\r\n"
if not (operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"))
        and not operator_ok(_operator_probe(b""))
        and not operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"
            b"X-Agent-Id: 00\r\n"))):
    record("SELF-CHECK", "operator_ok is not discriminating")
    raise SystemExit("stand-in self-check failed: operator_ok is not discriminating")

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
held = []
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    if not data:
        c.close()
        continue
    head, _, rest = data.partition(b"\r\n\r\n")
    parts = head.split(b"\r\n")[0].decode("latin-1").split(" ")
    if len(parts) < 2:
        c.close()
        continue
    method, path = parts[0], parts[1]
    record(method, path)
    body = full_body(c, head, rest)
    if path.startswith("/v1/dashboard/reranker/setup/"):
        if not operator_ok(head):
            # `record` takes (method, path); a one-arg call raised TypeError at the accept
            # decision and killed this single-threaded stand-in before it replied (#447).
            record("403", method + " " + path)
            respond(c, 403, b'{"error":"operator request needs Origin + Sec-Fetch-Site"}')
            continue
        record("same-origin", method + " " + path)
    if path == "/v1/dashboard/reranker/setup/status":
        payload = {"available": available}
        if available:
            payload.update({"os": "linux", "binary_found": True, "binary_path": "/bin/llama-server",
                            "engine_installed": True, "install_supported": True, "engine_bytes": 1,
                            "model_name": "bge-reranker-v2-m3 (Q8_0)", "model_bytes": 1,
                            "model_ready": True, "downloading": False, "installing": False,
                            "running": running, "url": url, "managed": managed})
        respond(c, 200, json.dumps(payload).encode())
    elif path in ("/v1/dashboard/reranker/setup/install-engine",
                  "/v1/dashboard/reranker/setup/download"):
        respond(c, 200, b"done: 0\n", "text/plain; charset=utf-8")
    elif path == "/v1/dashboard/reranker/setup/start":
        running = True
        managed = True
        respond(c, 200, json.dumps({"ok": True, "url": url}).encode())
    elif path == "/v1/dashboard/health" and health_block:
        respond(c, 200, json.dumps({"embedder": {"reranker": {
            "enabled": running, "model": "bge-reranker-v2-m3 (Q8_0)"}}}).encode())
    elif path == "/v1/dashboard/health":
        respond(c, 200, json.dumps({"status": "healthy"}).encode())
    elif path == "/v1/rerank":
        count = 2
        try:
            count = len(json.loads(body.decode("utf-8")).get("documents", []))
        except Exception:
            pass
        scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
                  for i in range(count)]
        respond(c, 200, json.dumps({"results": scores}).encode())
    elif path in ("/health", "/ready"):
        respond(c, 200, json.dumps({"status": "healthy"}).encode())
    else:
        held.append(c)
"#;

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

/// A loopback OpenAI-compatible embedder (#448). The reranker is part of SEMANTIC recall, so a
/// keyword-only install (`tier: "none"`) deliberately skips its setup; these tests exercise that
/// setup, so they must first measure a semantic tier. Killing the child with the guard keeps a
/// panicking test from leaking a stub.
const FAKE_EMBED: &str = r#"#!/usr/bin/env python3
import json, os
from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        body = json.dumps({"data": [{"embedding": [0.0] * 1536}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass

server = HTTPServer(("127.0.0.1", 0), Handler)
with open(os.environ["RERANK_TEST_EMBED_PORT"], "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
"#;

struct Embedder {
    child: Child,
    url: String,
}

impl Drop for Embedder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start [`FAKE_EMBED`] and return the guard plus its full `/v1/embeddings` endpoint.
fn start_embedder(dir: &Path) -> Embedder {
    let bin = write_executable(&dir.join("embedder"), FAKE_EMBED);
    let port_file = dir.join("embed.port");
    let mut child = Command::new(&bin)
        .env("RERANK_TEST_EMBED_PORT", &port_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the embedder stand-in");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return Embedder {
                    child,
                    url: format!("http://127.0.0.1:{port}/v1/embeddings"),
                };
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the embedder stand-in never published its port");
}

fn base_command(dir: &Path, node: &Path, env_file: &Path, embed_url: &str) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        // #448: a measured semantic tier, or the reranker setup below is deliberately skipped.
        .env("JACK_EMBED_URL", embed_url)
        .env("RERANK_TEST_ENV", env_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ));
    cmd
}

/// Wait for an attached sentinel carrying a `rerank` record.
fn wait_attached_with_rerank(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("rerank").is_some() {
                std::thread::sleep(Duration::from_millis(300));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never attached with a rerank record; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

fn assert_no_rerank_environment(env_file: &Path, log: &str) {
    for key in [
        "SAGE_RERANK_ENABLED",
        "SAGE_RERANK_KIND",
        "SAGE_RERANK_URL",
        "SAGE_RERANK_MODEL",
    ] {
        assert_eq!(
            env_file_value(env_file, key).as_deref(),
            Some(""),
            "{key} must be left to SAGE's managed preference; jack.err:\n{log}"
        );
    }
}

#[test]
fn a_down_sidecar_is_started_through_the_nodes_setup_route() {
    let dir = scratch("start");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");
    let embedder = start_embedder(&dir);

    let mut jack = base_command(&dir, &node, &env_file, &embedder.url)
        .env("RERANK_TEST_CALLS", dir.join("calls"))
        .env("RERANK_TEST_RUNNING", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    // The node's own probe said "down", so Jack ran the guided setup.
    let seen = calls(&dir);
    assert!(
        seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "a down sidecar must be started through the node's route; saw:\n{seen:?}"
    );
    // #447: the stand-in enforces the node's same-origin gate, so this line is the witness that
    // Jack's signed request ALSO carried Origin + Sec-Fetch-Site. Without them the route 403s and
    // the start above never happens.
    assert!(
        seen.contains(&"same-origin GET /v1/dashboard/reranker/setup/status".to_string()),
        "the status probe must present the node's same-origin browser shape; saw:\n{seen:?}"
    );
    assert!(
        seen.iter().all(|line| !line.starts_with("403 ")),
        "no setup route may be refused by the node's operator rule; saw:\n{seen:?}"
    );
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("managed"),
        "sentinel:\n{snap:#}\njack.err:\n{log}"
    );
    let url = rerank
        .get("url")
        .and_then(serde_json::Value::as_str)
        .expect("rerank url");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(
        rerank
            .get("log")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.ends_with("rerankd.log")),
        "the sentinel must name SAGE's sidecar log; sentinel:\n{snap:#}"
    );

    // Jack's OWN probe is the evidence, and it reports the steady-state cost against the budget.
    assert!(log.contains("managed reranker at"), "jack.err:\n{log}");
    assert!(log.contains("10-doc probe"), "jack.err:\n{log}");
    assert!(log.contains("SAGE_RERANK_TIMEOUT_MS="), "jack.err:\n{log}");
    assert!(
        log.contains("node reports its managed reranker enabled"),
        "jack.err:\n{log}"
    );
    assert_no_rerank_environment(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// An operator's (or a previous boot's) healthy sidecar is already on 8082 and already managed:
/// Jack must adopt it and must NOT call `start` again.
#[test]
fn an_adopted_sidecar_is_not_started_again() {
    let dir = scratch("adopt");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");
    let embedder = start_embedder(&dir);

    let mut jack = base_command(&dir, &node, &env_file, &embedder.url)
        .env("RERANK_TEST_CALLS", dir.join("calls"))
        .env("RERANK_TEST_RUNNING", "1")
        .env("RERANK_TEST_MANAGED", "1")
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);
    assert!(
        seen.contains(&"GET /v1/dashboard/reranker/setup/status".to_string()),
        "the health check must probe the node; saw:\n{seen:?}"
    );
    assert!(
        !seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "a healthy managed sidecar must be adopted, never restarted; saw:\n{seen:?}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("managed"),
        "jack.err:\n{log}"
    );
    assert_no_rerank_environment(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// A running sidecar with no managed preference will NOT survive the next node boot. `start`
/// adopts it and persists `reranker_managed=1`; it does not disturb the process.
#[test]
fn a_running_unmanaged_sidecar_is_marked_managed() {
    let dir = scratch("persist");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");
    let embedder = start_embedder(&dir);

    let mut jack = base_command(&dir, &node, &env_file, &embedder.url)
        .env("RERANK_TEST_CALLS", dir.join("calls"))
        .env("RERANK_TEST_RUNNING", "1")
        .env("RERANK_TEST_MANAGED", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);
    assert!(
        seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "start is what persists the managed preference; saw:\n{seen:?}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("managed"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "jack.err:\n{log}"
    );
    assert_no_rerank_environment(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

#[test]
fn no_managed_reranker_is_loud() {
    let dir = scratch("unavailable");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");
    let embedder = start_embedder(&dir);

    let mut jack = base_command(&dir, &node, &env_file, &embedder.url)
        .env("RERANK_TEST_AVAILABLE", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("does not expose the managed reranker"),
        "the silent fallback must be loud; jack.err:\n{log}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("none"),
        "jack.err:\n{log}"
    );
    assert_no_rerank_environment(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// The pinned node's metrics `/health` carries no reranker block. A dashboard health that answers
/// the same way must be reported unverified — never as "the reranker is on".
#[test]
fn a_health_without_the_reranker_block_is_reported_unverified() {
    let dir = scratch("noblock");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");
    let embedder = start_embedder(&dir);

    let mut jack = base_command(&dir, &node, &env_file, &embedder.url)
        .env("RERANK_TEST_HEALTH_BLOCK", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("carries no embedder.reranker block"),
        "the unverified path must name the missing block; \
         jack.err:\n{log}\nsentinel:\n{snap:#}"
    );
    assert!(
        !log.contains("node reports its managed reranker enabled"),
        "a body without the block must never read as a match; jack.err:\n{log}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
}
