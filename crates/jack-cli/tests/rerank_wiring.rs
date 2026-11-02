#![cfg(unix)]
//! #436 S1: the **binary** makes SAGE actually rerank.
//!
//! SAGE reranks hybrid-recall candidates only when it boots with `SAGE_RERANK_ENABLED` +
//! `SAGE_RERANK_URL`, and it falls back to RRF ordering **silently** when that endpoint is absent
//! or unreachable. The library tests prove the spawner and the argv; this file asserts the
//! half that was missing — the wiring reached by a real `jack` process:
//!
//! * a started local reranker is handed to `sage-gui` as `KIND=llamacpp` + its loopback URL, is
//!   recorded in the sentinel, is confirmed by the node's own `/v1/dashboard/health`, and dies
//!   with the node ([`the_binary_reranks_through_a_local_server`]);
//! * a node whose health route does not carry the reranker block is reported UNVERIFIED, never as
//!   a match ([`a_health_without_the_reranker_block_is_reported_unverified`]) — the pinned node's
//!   metrics `/health` answers only `{"status":"healthy"}`, so reading that route could never
//!   verify anything;
//! * with no reranker installed the child is told so EXPLICITLY (`SAGE_RERANK_ENABLED=0`), so a
//!   launcher's `managed` value cannot leak in, and the ordinary screen carries the loud line
//!   ([`no_local_reranker_is_loud_and_switches_the_node_off`]).
//!
//! The stand-ins are deliberate: `sage-gui` binds Jack's REST port, answers `GET
//! /v1/dashboard/health` with the reranker block SAGE reports (`GET /health` keeps the pinned
//! node's `{"status":"healthy"}` shape), records the `SAGE_RERANK_*` env it was spawned with, and
//! holds every other connection (so jack stays alive long enough to be signalled — the
//! `embed_tier_wiring` fixture). `llama-server` is a python HTTP server that records its argv and
//! answers the llama.cpp `/v1/rerank` shape. No real model, no real node: the wiring does not
//! depend on either.

mod common;

use common::{pid_alive, write_executable};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: record the rerank env, answer the DASHBOARD health route with
/// SAGE's reranker block, keep the metrics `/health` at the pinned node's `{"status":"healthy"}`
/// shape, and hold every other connection open so jack stays up.
///
/// `RERANK_TEST_HEALTH_BLOCK=0` makes both routes answer the metrics shape — the pinned node's
/// own answer — so the unverified path is exercised.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
with open(os.environ["RERANK_TEST_ENV"], "w") as f:
    for k in ("SAGE_RERANK_ENABLED", "SAGE_RERANK_KIND", "SAGE_RERANK_URL", "SAGE_RERANK_MODEL",
              "SAGE_RERANK_TIMEOUT_MS"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
block = os.environ.get("RERANK_TEST_HEALTH_BLOCK", "1") == "1"
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
held = []
while True:
    c, _ = s.accept()
    data = c.recv(4096)
    if data.startswith(b"GET /v1/dashboard/health") and block:
        body = json.dumps({"embedder": {"reranker": {
            "enabled": os.environ.get("RERANK_TEST_NODE_ENABLED", "1") == "1",
            "model": "BAAI/bge-reranker-v2-m3"}}}).encode()
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                  + b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
        c.close()
    elif data.startswith(b"GET /health") or data.startswith(b"GET /v1/dashboard/health"):
        body = b'{"status":"healthy"}'
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                  + b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
        c.close()
    else:
        held.append(c)
"#;

/// A `llama-server` stand-in: record the argv, answer the llama.cpp rerank shape.
const FAKE_LLAMA: &str = r#"#!/usr/bin/env python3
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

args = sys.argv[1:]
with open(os.environ["RERANK_TEST_ARGV"], "w") as f:
    f.write(" ".join(args))
host = args[args.index("--host") + 1]
port = int(args[args.index("--port") + 1])

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        # The pinned b11510 + bge-reranker-v2-m3-Q8_0 answer for Jack's own probe pair: raw
        # logits, not probabilities (measured; spec page §6). The probe must accept this, and
        # must order it — the first document is the one that names the probe.
        body = json.dumps({"results": [
            {"index": 0, "relevance_score": -0.08315254747867584},
            {"index": 1, "relevance_score": -10.643598556518555}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass

HTTPServer((host, port), Handler).serve_forever()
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

fn base_command(dir: &Path, node: &Path, env_file: &Path) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("RERANK_TEST_ENV", env_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ));
    cmd
}

fn wait_attached_with_rerank(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("rerank").is_some() {
                std::thread::sleep(Duration::from_millis(400));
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

fn signal(pid: u64, sig: libc::c_int) {
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

fn env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

#[test]
fn the_binary_reranks_through_a_local_server() {
    let dir = scratch("on");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("bge-reranker-v2-m3-Q8_0.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");
    let env_file = dir.join("node-env");

    let mut jack = base_command(&dir, &node, &env_file)
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_RERANK_GGUF", &gguf)
        .env("RERANK_TEST_ARGV", &argv_file)
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let rerank = snap.get("rerank").expect("rerank record");
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu"),
        "sentinel:\n{snap:#}\njack.err:\n{log}"
    );
    let url = rerank
        .get("url")
        .and_then(serde_json::Value::as_str)
        .expect("rerank url")
        .to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let server_pid = rerank
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the rerank child's pid is recorded");

    // The node was told the exact dialect + URL Jack started.
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("1"),
        "jack.err:\n{log}"
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_KIND").as_deref(),
        Some("llamacpp")
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_URL").as_deref(),
        Some(url.as_str())
    );
    // #436: a node booted with SAGE's 2000 ms default cannot finish a measured 20-candidate call,
    // so the wiring must carry the measured deadline or every hybrid recall keeps RRF silently.
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_TIMEOUT_MS").as_deref(),
        Some("30000")
    );

    // The argv carries the rank flags, and a real rerank probe (not an HTTP ping) gated the start.
    let argv = std::fs::read_to_string(&argv_file).unwrap_or_default();
    assert!(argv.contains("--rerank"), "{argv}");
    assert!(argv.contains("--pooling rank"), "{argv}");
    assert!(argv.contains("--embedding"), "{argv}");
    assert!(log.contains("reranker tier gpu"), "jack.err:\n{log}");

    // The node's own dashboard health is the witness, and it agrees with what Jack configured.
    // Reading `/health` instead would answer `{"status":"healthy"}` and land in the NEXT test's
    // "unverified" line, so this assertion pins the route.
    assert!(
        log.contains("node reports reranker enabled") || rerank.get("node").is_some(),
        "the reconcile step must record the node's measured state; \
         jack.err:\n{log}\nsentinel:\n{snap:#}"
    );

    // A SIGTERM to jack tears the node down; the reranker must not outlive it.
    let jack_pid = u64::from(jack.id());
    signal(jack_pid, libc::SIGTERM);
    let _ = jack.wait();
    assert!(
        wait_gone(server_pid, 10),
        "the rerank server (pid {server_pid}) outlived its node"
    );
}

/// The pinned node's metrics `/health` answers `{"status":"healthy"}` and carries no reranker
/// block. A node whose DASHBOARD health answers the same way (an older build, or a store without
/// `rerankerInfoProvider`) must be reported unverified — never as "matches what Jack configured".
#[test]
fn a_health_without_the_reranker_block_is_reported_unverified() {
    let dir = scratch("noblock");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("bge-reranker-v2-m3-Q8_0.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let env_file = dir.join("node-env");

    let mut jack = base_command(&dir, &node, &env_file)
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_RERANK_GGUF", &gguf)
        .env("RERANK_TEST_ARGV", dir.join("argv"))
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
        !log.contains("node reports reranker enabled"),
        "a body without the block must never read as a match; jack.err:\n{log}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
}

#[test]
fn no_local_reranker_is_loud_and_switches_the_node_off() {
    let dir = scratch("off");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = base_command(&dir, &node, &env_file)
        // A launcher-style environment: the OLD silent-failure shape. Jack must override it.
        .env("SAGE_RERANK_ENABLED", "1")
        .env("SAGE_RERANK_KIND", "managed")
        .spawn()
        .expect("spawn jack");

    // No rerank record is written on failure, so wait for the attacher alone.
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(&dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("rerank").is_some() {
                break;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never attached; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("no local reranker tier answered"),
        "the silent fallback must be loud; jack.err:\n{log}"
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("0"),
        "an inherited launcher value must not reach the node; jack.err:\n{log}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
}
