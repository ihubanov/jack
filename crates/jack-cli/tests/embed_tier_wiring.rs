#![cfg(unix)]
//! #227: the **binary** starts the local embedding server with its node.
//!
//! The library tests already prove tier selection and the argv. This file asserts the half that
//! was missing: `sage_node::ensure` — reached by a real `jack` process, not a unit test — spawns
//! the installed `llama-server`, records it in the node sentinel, and stops it with the node.
//!
//! Three contracts, each on its own test:
//!
//! * with no judge configured, a working local engine wins the **gpu** tier with the operator's
//!   measured argv, while an *explicitly configured remote* is never even probed — a fallback, not
//!   an override ([`the_binary_starts_the_local_server_and_stops_it_with_the_node`]);
//! * with the managed memory judge configured (the gate defaults on), the embedder is **CPU
//!   only** — it does not claim the card the judge needs (#448)
//!   ([`the_configured_judge_takes_the_gpu_so_the_embedder_runs_on_cpu`]);
//! * with no local install, the configured remote is the **third** tier
//!   ([`the_configured_remote_is_the_third_tier_from_the_binary`]).
//!
//! These are stand-ins: `sage-gui` is a python listener that binds Jack's REST port and holds
//! connections (so `jack --dump-tasks` stays alive long enough to be signalled, the same fixture
//! `sage_node_signal.rs` uses), and `llama-server` is a python HTTP server that records the argv
//! it was launched with and answers a 1536-dim OpenAI embeddings probe. No real model, no real
//! node — the point is the WIRING, which does not depend on either.

mod common;

use common::{pid_alive, write_executable};
// The gate's env NAME comes from the product, not a second literal: the generated self-map scans
// every `JACK_` string literal in `crates/**` (integration tests included), so a copied spelling
// here would drift the conformance artifact (#448).
use jack_sage::judge_server::GATE_ENV;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: bind the REST address jack chose and hold every connection open
/// WITHOUT answering, so jack's SAGE call blocks and jack stays up. The dashboard setup reads
/// (judge Ollama status, reranker status, health) are the exception: a direct 404 keeps the
/// judge/rerank reconciliation off their socket timeouts, so a gate-on run stays inside the test's
/// own deadline rather than spending ~20 s waiting out the fake (#448).
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
import os, socket
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
held = []
while True:
    c, _ = s.accept()
    try:
        head = c.recv(65536)
    except OSError:
        continue
    if b"/v1/dashboard/" in head.split(b"\r\n", 1)[0]:
        c.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        c.close()
    else:
        held.append(c)
"#;

/// A `llama-server` stand-in: record the argv the product launched, then serve the pinned model's
/// embedding width on the loopback port it was given. Jack discards the child's stdout/stderr
/// (`Stdio::null`), so the argv file is the only witness of the launch flags.
const FAKE_LLAMA: &str = r#"#!/usr/bin/env python3
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

args = sys.argv[1:]
with open(os.environ["EMBED_TEST_ARGV"], "w") as f:
    f.write(" ".join(args))
host = args[args.index("--host") + 1]
port = int(args[args.index("--port") + 1])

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

HTTPServer((host, port), Handler).serve_forever()
"#;

/// A configured "remote" embedder that WOULD answer: it records the first request it receives and
/// serves 1536 dims. Its port is published to a file so the test can build `JACK_EMBED_URL`.
const FAKE_REMOTE: &str = r#"#!/usr/bin/env python3
import json, os
from http.server import BaseHTTPRequestHandler, HTTPServer

hits = os.environ["EMBED_TEST_REMOTE_HITS"]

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
with open(os.environ["EMBED_TEST_REMOTE_PORT"], "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack227-{tag}-{}", std::process::id()));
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

/// Start the remote stub and return (child, full `/v1/embeddings` URL).
fn start_remote(dir: &Path) -> (Child, String) {
    let bin = write_executable(&dir.join("remote-embedder"), FAKE_REMOTE);
    let port_file = dir.join("remote.port");
    let mut child = Command::new(&bin)
        .env("EMBED_TEST_REMOTE_PORT", &port_file)
        .env("EMBED_TEST_REMOTE_HITS", dir.join("remote.hits"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn remote stub");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("http://127.0.0.1:{port}/v1/embeddings"));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the remote stub never published its port");
}

/// The env every spawn shares: an isolated HOME/data root and a readable 32-byte agent key, so the
/// live transport is built (`jack-sage` rejects any other seed length before dialing the node).
fn base_command(dir: &Path, node: &Path) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ));
    cmd
}

/// Wait until the sentinel records a live node with an attacher AND the `embed` record, then
/// return the parsed sentinel.
fn wait_attached_with_embed(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("embed").is_some() {
                // Give ensure() the instant it needs to set ATTACHED after writing the claim.
                std::thread::sleep(Duration::from_millis(250));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never attached its node with an embed record; jack.err:\n{log}");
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

fn signal(pid: u64, sig: libc::c_int) {
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

/// With the gate off (no judge), the local engine wins with the measured GPU argv; a configured
/// remote is never probed; the server dies with the node.
#[test]
fn the_binary_starts_the_local_server_and_stops_it_with_the_node() {
    let dir = scratch("gpu");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");
    let (mut remote, remote_url) = start_remote(&dir);

    let mut jack = base_command(&dir, &node)
        // #448: this is the control arm — with no judge configured the embedder keeps the card
        // and the shipped GPU → CPU order. The gate-on arm is the sibling test below.
        .env(GATE_ENV, "off")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("JACK_EMBED_URL", &remote_url)
        .env("EMBED_TEST_ARGV", &argv_file)
        .env("EMBED_TEST_REMOTE_HITS", dir.join("remote.hits"))
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu"),
        "the local GPU tier must win over a configured remote; sentinel:\n{snap:#}\n\
         jack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the gpu tier records the child's pid");
    let url = embed
        .get("url")
        .and_then(serde_json::Value::as_str)
        .expect("embed url");
    assert!(
        url.starts_with("http://127.0.0.1:") && url.ends_with("/v1/embeddings"),
        "{url}"
    );

    // The launch flags are the operator's measurement — a selector that dropped one would fill
    // the store with vectors incomparable with the remote tier.
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    for flag in [
        "--embedding",
        "--pooling last",
        "--override-kv qwen2.attention.causal=bool:false",
        "--host 127.0.0.1",
        "-ngl 99",
    ] {
        assert!(argv.contains(flag), "missing `{flag}` in argv: {argv}");
    }
    assert_eq!(
        argv.matches("--model").count(),
        1,
        "the GGUF must be named once: {argv}"
    );

    assert!(pid_alive(server_pid), "the embedding server must be live");
    assert!(
        !dir.join("remote.hits").exists(),
        "a configured remote must never be probed while a local tier answers"
    );

    // The last attacher's teardown stops the server WITH the node.
    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the embedding server (pid {server_pid}) outlived the node — #227 regression"
    );
    assert!(
        !sentinel(&dir).exists(),
        "the teardown must remove the node sentinel"
    );
    assert!(
        !dir.join("remote.hits").exists(),
        "the remote tier was probed at some point while the local tier was running"
    );

    let _ = remote.kill();
    let _ = remote.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// No local install: the explicitly configured remote is the THIRD tier, not an error, and no
/// local child is spawned.
#[test]
fn the_configured_remote_is_the_third_tier_from_the_binary() {
    let dir = scratch("remote");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let (mut remote, remote_url) = start_remote(&dir);

    let mut jack = base_command(&dir, &node)
        .env("JACK_EMBED_URL", &remote_url)
        .env("EMBED_TEST_ARGV", dir.join("argv"))
        .env("EMBED_TEST_REMOTE_HITS", dir.join("remote.hits"))
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("remote"),
        "the configured remote must serve as the fallback tier; sentinel:\n{snap:#}\n\
         jack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    assert!(
        embed.get("pid").is_none(),
        "the remote tier owns no child; sentinel:\n{snap:#}"
    );
    assert_eq!(
        embed.get("url").and_then(serde_json::Value::as_str),
        Some(remote_url.as_str())
    );
    assert!(
        dir.join("remote.hits").exists(),
        "the probe must have measured the remote, not assumed it"
    );
    assert!(
        !dir.join("argv").exists(),
        "no local server may be spawned when no install exists"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    let _ = remote.kill();
    let _ = remote.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #448: when the managed memory judge is configured (the gate defaults ON), the embedder must run
/// **CPU only** and must not claim the GPU tier. On the 2 GiB MX130 the GPU embedder held 1934 of
/// 2048 MiB, so SAGE's judge could not allocate and every write was held "judge unavailable".
/// This test fails on the old order: the fake server would record `-ngl 99` and the sentinel would
/// report `gpu`.
#[test]
fn the_configured_judge_takes_the_gpu_so_the_embedder_runs_on_cpu() {
    let dir = scratch("judge-cpu");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");

    let mut jack = base_command(&dir, &node)
        .env(GATE_ENV, "on")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("EMBED_TEST_ARGV", &argv_file)
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("cpu"),
        "the managed judge owns the card, so the embedder must be CPU-only; sentinel:\n{snap:#}\n\
         jack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let report = embed
        .get("report")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        report.contains("yielded to the managed memory judge"),
        "the report must name the GPU yield: {report}"
    );
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the cpu tier records the child's pid");
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    assert!(
        argv.contains("-ngl 0"),
        "the CPU tier keeps every layer on the CPU: {argv}"
    );
    assert!(
        !argv.contains("-ngl 99"),
        "the embedder must not offload to the GPU while the judge needs it: {argv}"
    );
    assert!(pid_alive(server_pid), "the embedding server must be live");

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the CPU embedding server (pid {server_pid}) outlived the node"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
