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

use common::{pid_alive, write_executable};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
import json, os, socket, subprocess, threading, time

addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
routes = os.environ["JUDGE_TEST_ROUTES"]
adopt = os.path.exists(os.path.join(os.path.dirname(routes), "adopt-mode"))
ollama_addr = os.environ.get("JUDGE_TEST_OLLAMA_ADDR", "")
ollama_pidfile = os.environ.get("JUDGE_TEST_OLLAMA_PIDFILE", "")

with open(os.environ["JUDGE_TEST_NODE_ENV"], "a") as f:
    for k in ("SAGE_LOCAL_JUDGE_MODEL", "SAGE_HUNCH_URL", "SAGE_HUNCH_INCLUDE_DOMAINS",
              "OLLAMA_LLM_LIBRARY", "OLLAMA_KEEP_ALIVE", "LLAMA_ARG_THREADS"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
    f.write("boot\n")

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
    deadline = time.time() + 10
    while time.time() < deadline:
        try:
            with open(ollama_pidfile) as f:
                if int(f.read().strip()) == proc.pid:
                    return
        except (OSError, ValueError):
            pass
        time.sleep(0.02)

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

def read_request(c):
    c.settimeout(2.0)
    data = b""
    try:
        while b"\r\n\r\n" not in data:
            chunk = c.recv(4096)
            if not chunk:
                break
            data += chunk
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
            "ollama_engine_installed": asked("install") or adopt,
            "ollama_running": adopt or asked("start"),
            "ollama_install_supported": True,
        }).encode()
        respond(c, body)
    elif path == "/v1/dashboard/embeddings/install-ollama":
        record("install")
        respond(c, b"progress: 1 1\ndone: 0\n", "text/plain; charset=utf-8")
    elif path == "/v1/dashboard/embeddings/start-ollama":
        record("start")
        if adopt:
            spawn_managed_ollama()
        respond(c, b'{"ok":true,"url":"http://127.0.0.1:11434"}')
    elif path == "/v1/dashboard/health":
        record("health")
        body = json.dumps({
            "status": "healthy",
            "memory_gate": {"enabled": asked("start"), "judges": 1,
                            "judge_version": "local:test"},
        }).encode()
        respond(c, body)
    elif path in ("/health", "/ready"):
        respond(c, b'{"status":"healthy"}')
    else:
        # The board/recall read a `--dump-tasks` run makes: hold it so jack stays attached.
        record("held " + path)
        time.sleep(3600)

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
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
s.bind((host, int(port)))
s.listen(16)
with open(os.environ["JUDGE_TEST_OLLAMA_PIDFILE"], "w") as f:
    f.write(str(os.getpid()))
while True:
    c, _ = s.accept()
    c.close()
"#;

/// A loopback port the OS says is free right now (the same probe-then-drop rule the node's own
/// port selection uses).
fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .expect("bind a loopback port")
        .local_addr()
        .expect("loopback address")
        .port()
}

/// Start [`FAKE_EMBED`] and return `(child, full /v1/embeddings URL)` once it publishes its port.
fn start_remote_embedder(dir: &Path) -> (Child, String) {
    let bin = write_executable(&dir.join("remote-embedder"), FAKE_EMBED);
    let port_file = dir.join("embed.port");
    let mut child = Command::new(&bin)
        .env("JUDGE_TEST_EMBED_PORT", &port_file)
        .env("JUDGE_TEST_EMBED_HITS", dir.join("embed.hits"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the remote embedder stand-in");
    let deadline = Instant::now() + Duration::from_secs(10);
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
        .env("JUDGE_TEST_LAUNCH_RECORD", dir.join("judge-launches.txt"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join(stderr_name)).expect("jack stderr file"),
        ));
    cmd
}

/// Wait until the sentinel records at least `want` live attachers AND a judge report saying the
/// node built the gate, returning the parsed sentinel. Fails with both Jacks' stderr.
fn wait_attached_with_judge(
    dir: &Path,
    jacks: &mut [&mut Child],
    want: usize,
    stderr_names: &[&str],
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(60);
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
                // Give `ensure()` the instant it needs to set ATTACHED after writing the claim.
                std::thread::sleep(Duration::from_millis(250));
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
    let dir = scratch("single-judge");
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
        cmd.spawn().expect("spawn jack A")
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
        node_env.lines().any(|l| l == "OLLAMA_KEEP_ALIVE=30m"),
        "the managed judge must keep its model resident for 30m; node env:\n{node_env}"
    );
    assert!(
        node_env.lines().any(|l| l == "LLAMA_ARG_THREADS=4"),
        "the managed judge's runner must be capped at four threads; node env:\n{node_env}"
    );

    // 2. Jack B attaches beside A, to the SAME node.
    let mut jack_b = {
        let mut cmd = base_command(&dir, "jack-b.err", &routes, &env_record, &embed_url);
        cmd.spawn().expect("spawn jack B")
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
    if !wait_child_exit(&mut jack_a, SIGTERM_EXIT_BOUND.as_secs()) {
        // Distinguish "did not exit" from "exited but unreaped", and say WHERE it is stuck: the
        // thread table names the wait (a lock, a pipe, a socket) the report alone cannot.
        let report = stuck_report(u64::from(jack_a.id()), node_pid);
        let jack_err = std::fs::read_to_string(dir.join("jack-a.err")).unwrap_or_default();
        reap(&mut jack_a);
        reap(&mut jack_b);
        panic!(
            "jack A did not exit on SIGTERM within {:?} ({report}); jack-a.err:\n{jack_err}",
            SIGTERM_EXIT_BOUND
        );
    }
    assert!(
        sentinel(&dir).exists(),
        "the node must survive the owner's exit while B is still attached"
    );
    signal(u64::from(jack_b.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack_b, SIGTERM_EXIT_BOUND.as_secs()) {
        let report = stuck_report(u64::from(jack_b.id()), node_pid);
        let jack_err = std::fs::read_to_string(dir.join("jack-b.err")).unwrap_or_default();
        reap(&mut jack_b);
        panic!(
            "jack B did not exit on SIGTERM within {:?} ({report}); jack-b.err:\n{jack_err}",
            SIGTERM_EXIT_BOUND
        );
    }
    assert!(
        wait_gone(node_pid, 8),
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

/// #452: an engine SAGE already had running is ADOPTED only when it carries the CPU pin.
///
/// The defect: SAGE's managed Ollama was an orphan from an earlier boot without
/// `OLLAMA_LLM_LIBRARY=cpu`. SAGE's `status` says installed+running, so `judge_prep` is `Nothing`
/// and the engine is adopted; the judge then loads on CUDA, `cudaMalloc` fails, and SAGE reports
/// "judge UNAVAILABLE". The fix verifies the ADOPTED process's own environment and, on a
/// mismatch, restarts it through the node's `start-ollama` route, whose replacement inherits the
/// node's CPU pin.
///
/// Hermetic: the engine listens on a scratch port and its pid record is under the scratch SAGE
/// home, so nothing here depends on (or touches) whatever answers on the host's 11434.
#[test]
fn an_adopted_gpu_ollama_is_restarted_with_the_planned_cpu_backend() {
    let dir = scratch("adopt-ollama");
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    write_executable(&dir.join("sage-gui"), FAKE_NODE);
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

    // THE ORPHAN: a managed engine (SAGE's `childEnv` sets OLLAMA_HOST) launched WITHOUT the CPU
    // pin. It is the process the defect adopted.
    let ollama_addr = format!("127.0.0.1:{}", free_port());
    let mut orphan = Command::new(&ollama_bin)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("JUDGE_TEST_OLLAMA_ADDR", &ollama_addr)
        .env("JUDGE_TEST_OLLAMA_PIDFILE", &pidfile)
        .env("JUDGE_TEST_OLLAMA_RECORD", &record)
        .env("JUDGE_TEST_OLLAMA_SLOT", "orphan")
        .env("OLLAMA_HOST", &ollama_addr)
        .env_remove("OLLAMA_LLM_LIBRARY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the GPU-mode Ollama stand-in");
    let orphan_pid = u64::from(orphan.id());
    // A killed process stays visible as a zombie until its PARENT reaps it, and the product's
    // liveness probe is `/proc/<pid>` on Linux. In production the orphan's parent is dead (init
    // reaps it), so this test must not be its parent while Jack waits for it to disappear: a
    // thread owns the `wait`, reaping the instant Jack stops the engine.
    let orphan_reaper = std::thread::spawn(move || {
        let _ = orphan.wait();
    });
    // Wait until the orphan has written SAGE's pid record and is listening.
    let deadline = Instant::now() + Duration::from_secs(10);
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
            .env("JUDGE_TEST_OLLAMA_RECORD", &record);
        cmd.spawn().expect("spawn jack")
    };

    // The restart is the observable: the replacement records the library it inherited. Wait for
    // it explicitly so a missing detection fails on the route log, not in a 60 s attach timeout.
    let deadline = Instant::now() + Duration::from_secs(30);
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

    // THE ASSERTIONS THIS TEST EXISTS FOR.
    let engine_env = lines(&record);
    assert!(
        engine_env
            .iter()
            .any(|line| line == "orphan library=<unset>"),
        "the stand-in must model the defect (no CPU pin); got:\n{}",
        engine_env.join("\n")
    );
    assert!(
        engine_env
            .iter()
            .any(|line| line == "replacement library=cpu"),
        "the restarted engine must inherit the node's CPU pin; got:\n{}",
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
        "the plan the replacement inherits is the node's CPU pin; node env:\n{node_env}"
    );

    // Teardown. The node's engine is SAGE's and Jack deliberately leaves it running, so the test
    // owns the stand-in: kill both the node (through jack) and the replacement.
    signal(u64::from(jack.id()), libc::SIGTERM);
    if !wait_child_exit(&mut jack, SIGTERM_EXIT_BOUND.as_secs()) {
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
