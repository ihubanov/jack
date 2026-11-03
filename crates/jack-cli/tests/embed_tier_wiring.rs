#![cfg(unix)]
//! #227: the **binary** starts the local embedding server with its node.
//!
//! The library tests already prove tier selection and the argv. This file asserts the half that
//! was missing: `sage_node::ensure` — reached by a real `jack` process, not a unit test — spawns
//! the installed `llama-server`, records it in the node sentinel, and stops it with the node.
//!
//! Five contracts, each on its own test:
//!
//! * with no judge configured, a working local engine wins the **gpu** tier with the operator's
//!   measured argv, while an *explicitly configured remote* is never even probed — a fallback, not
//!   an override ([`the_binary_starts_the_local_server_and_stops_it_with_the_node`]);
//! * the embedder is **CPU only** exactly when the managed memory judge is **configured and
//!   installed** under this device's SAGE home — the gate defaults on, so the switch alone is not
//!   enough (#448) ([`the_embedder_yields_the_card_when_the_managed_judge_is_installed`], and its
//!   absence twin [`the_embedder_keeps_the_card_when_no_managed_judge_is_installed`]);
//! * with no semantic tier at all (the darwin bundle shape), the node-start path reaches the turn
//!   on keyword recall: it never enters SAGE's judge provisioning and never starts the reranker's
//!   first-time downloads — the repro of job 155484's 300 s kill
//!   ([`a_keyword_only_install_skips_memory_stack_provisioning`] and
//!   [`a_keyword_only_install_never_starts_the_reranker_downloads`]);
//! * but the judge is SAGE's and independent of the embed tier: an explicit gate opt-in on the
//!   same keyword-only shape DOES ask the node for it, and only the download routes are withheld
//!   ([`an_explicit_gate_opt_in_asks_for_the_judge_with_no_embedding_tier`]);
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
///
/// Every request line is appended to `EMBED_TEST_NODE_LEDGER` when that names a file, so a test
/// can assert which routes Jack never called (the provisioning routes, #448).
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
ledger = os.environ.get("EMBED_TEST_NODE_LEDGER")
# `EMBED_TEST_RERANKER=down` answers the managed-reranker status as a build that HAS the
# reranker but has neither installed its engine nor downloaded its model, with nothing running.
# That is the shape whose guided setup would stream a 15-minute install plus a 636 MB model.
reranker_down = os.environ.get("EMBED_TEST_RERANKER") == "down"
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
    line = head.split(b"\r\n", 1)[0]
    if ledger:
        with open(ledger, "a", encoding="utf-8") as f:
            f.write(line.decode("utf-8", "replace").split(" ", 1)[-1] + "\n")
    if reranker_down and b"/v1/dashboard/reranker/setup/status" in line:
        body = json.dumps({
            "available": True, "os": "linux", "binary_found": False,
            "engine_installed": False, "install_supported": True, "engine_bytes": 0,
            "model_name": "bge-reranker-v2-m3 (Q8_0)", "model_bytes": 0,
            "model_ready": False, "downloading": False, "installing": False,
            "running": False, "managed": False, "url": "http://%s" % addr,
        }).encode()
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                  + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
        c.close()
    elif b"/v1/dashboard/" in line:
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

/// Serialise the tests in this binary.
///
/// The product picks every server port by binding `0`, dropping the listener, then handing the
/// number to the child — a measurement it documents as a readiness failure, not a silent wrong
/// endpoint. Two of these tests running at once can therefore race for the same just-freed port:
/// one child binds it and the other exits before answering, so an arm that pins a tier would fall
/// back to CPU by luck (p8299 msrv-floor job 155937: `gpu: the server exited before answering the
/// probe (exit status: 1)` with nothing on the judge probe). The tests are the only process group
/// in this container, so making them take turns removes the race without a retry or a sleep.
static SUITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SUITE.lock().unwrap_or_else(|poison| poison.into_inner())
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
        .env("EMBED_TEST_NODE_LEDGER", dir.join("node.ledger"))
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
    let _serial = serial();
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
    // the store with vectors incomparable with the remote tier. The context/batch budget is
    // pinned too (#448): the tier above is `gpu` only because the stand-in answered a 1536-dim
    // probe, and the server must not be handed a larger window/batch than this budget.
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    for flag in [
        "--embedding",
        "--pooling last",
        "--override-kv qwen2.attention.causal=bool:false",
        "--host 127.0.0.1",
        "-ngl 99",
        "-c 512",
        "-b 512",
        "-ub 512",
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
    let _serial = serial();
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

/// #448: the embedder yields the card **only** when the managed memory judge is configured AND
/// installed. The gate defaults ON, so the switch alone is not evidence — on the darwin bundle it
/// claimed "gpu: yielded to the managed memory judge" on a machine that ships no judge (job
/// 155484).
///
/// The measurement is SAGE's own on-disk record under **this test's scratch home** — nothing the
/// CI host happens to listen on. The old arm read `127.0.0.1:11434` host-globally, which on a
/// fresh start the product could never see either (Jack starts the node, and SAGE's Ollama, AFTER
/// the embedder) and which made this test's expectation depend on the runner (p8299 msrv-floor
/// job 155937). Each arm writes (or refuses to write) the engine + pinned model into its own
/// home, so the expectation is per-device and deterministic.
#[test]
fn the_embedder_keeps_the_card_when_no_managed_judge_is_installed() {
    run_judge_arm(false);
}

#[test]
fn the_embedder_yields_the_card_when_the_managed_judge_is_installed() {
    run_judge_arm(true);
}

/// SAGE's installed-managed-judge record under this scratch home: the engine binary and the
/// pinned model's manifest (`<home>/ollama/bin/ollama`, `<home>/ollama-models/manifests/…/<name>/<tag>`).
/// This is the layout the operator's install has; the product's predicate is what must recognise
/// it, so a drift here fails the test loudly.
fn install_managed_judge(dir: &Path) {
    let home = dir.join("sage");
    let engine = home.join("ollama").join("bin").join("ollama");
    std::fs::create_dir_all(engine.parent().expect("engine dir")).expect("create the engine dir");
    std::fs::write(&engine, b"stub").expect("engine stub");

    let (name, tag) = jack_sage::judge_server::JUDGE_MODEL
        .split_once(':')
        .expect("JUDGE_MODEL names a tag");
    let manifest = home
        .join("ollama-models")
        .join("manifests")
        .join("test-registry")
        .join("library")
        .join(name)
        .join(tag);
    std::fs::create_dir_all(manifest.parent().expect("manifest dir"))
        .expect("create the manifest dir");
    std::fs::write(manifest, b"stub").expect("manifest stub");
}

fn run_judge_arm(installed: bool) {
    let _serial = serial();
    let dir = scratch(if installed {
        "judge-installed"
    } else {
        "judge-absent"
    });
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");
    if installed {
        install_managed_judge(&dir);
    }

    let mut jack = base_command(&dir, &node)
        .env(GATE_ENV, "on")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("EMBED_TEST_ARGV", &argv_file)
        .spawn()
        .expect("spawn jack");

    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    let tier = embed.get("tier").and_then(serde_json::Value::as_str);
    let report = embed
        .get("report")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    if installed {
        assert_eq!(
            tier,
            Some("cpu"),
            "an installed judge owns the card, so the embedder must be CPU-only; sentinel:\n\
             {snap:#}\njack.err:\n{err}"
        );
        assert!(
            report.contains("yielded to the managed memory judge"),
            "the report must name the GPU yield: {report}"
        );
        assert!(
            argv.contains("-ngl 0") && !argv.contains("-ngl 99"),
            "the CPU tier keeps every layer on the CPU: {argv}"
        );
    } else {
        assert_eq!(
            tier,
            Some("gpu"),
            "no judge is installed, so the shipped GPU → CPU order must be unchanged; sentinel:\n\
             {snap:#}\njack.err:\n{err}"
        );
        assert!(
            !report.contains("yielded to the managed memory judge"),
            "no judge is installed, so a yield claim is false: {report}"
        );
        assert!(
            argv.contains("-ngl 99"),
            "the shipped GPU tier offloads as it always did: {argv}"
        );
    }
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("a local tier records the child's pid");
    assert!(pid_alive(server_pid), "the embedding server must be live");

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the local embedding server (pid {server_pid}) outlived the node"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #448, the darwin shape: no local engine, no remote, and the gate at its default (ON) — exactly
/// the bundle that hung job 155484 to its 300 s kill. With no semantic tier the node-start path
/// must reach the turn on keyword recall. SAGE's provisioning is deliberately not attempted: the
/// judge's routes stream a 900 s Ollama install (which a *default-on* switch does not license; an
/// explicit opt-in does — see the sibling test) and the reranker's stream a 15-minute
/// engine/model download a keyword-only install can never use. The ledger proves the routes were
/// never called (the old code called them the moment the dashboard answered), and the
/// sentinel/`jack.err` pair proves no yield claim is made for a scratch home that installs no
/// judge.
#[test]
fn a_keyword_only_install_skips_memory_stack_provisioning() {
    let _serial = serial();
    let dir = scratch("keyword-only");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let mut jack = base_command(&dir, &node).spawn().expect("spawn jack");
    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("none"),
        "no engine and no remote is the measured no-tier shape; sentinel:\n{snap:#}\njack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let report = embed
        .get("report")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        !report.contains("yielded to the managed memory judge"),
        "the gate defaults on but this scratch home installs no judge, so a yield claim is \
         false: {report}"
    );

    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    // #448: only the LONG streams are withheld. The reranker's status read (and the adoption of a
    // sidecar that is already running) is how the session tells the truth about the node, so it
    // is not tier-gated; its first-time engine/model downloads are.
    for forbidden in [
        "/v1/dashboard/embeddings/",
        "/v1/dashboard/reranker/setup/install-engine",
        "/v1/dashboard/reranker/setup/download",
    ] {
        assert!(
            !ledger.contains(forbidden),
            "a keyword-only install must not enter SAGE provisioning ({forbidden}); ledger:\n{ledger}"
        );
    }
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        err.contains("skipped this run"),
        "the skip must be named, not silent; jack.err:\n{err}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #448: a keyword-only install must not START the reranker's first-time downloads. The status
/// read is allowed — it is how Jack reports what the node serves — but with `tier: "none"` the
/// `install-engine` (up to 15 minutes) and `download` (a 636 MB model) streams can never be used
/// by anything, and on the darwin bundle that is the hold the 300 s kill was made of. The node
/// here HAS the reranker and reports it down with nothing installed, so the refusal can only come
/// from the tier gate; the ledger proves no stream was entered and the line names the skip.
#[test]
fn a_keyword_only_install_never_starts_the_reranker_downloads() {
    let _serial = serial();
    let dir = scratch("keyword-rerank");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let mut jack = base_command(&dir, &node)
        .env("EMBED_TEST_RERANKER", "down")
        .spawn()
        .expect("spawn jack");
    let snap = wait_attached_with_embed(&dir, &mut jack);
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert_eq!(
        snap.get("embed")
            .and_then(|e| e.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("none"),
        "the fixture has no engine and no remote; sentinel:\n{snap:#}\njack.err:\n{err}"
    );

    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    assert!(
        ledger.contains("/v1/dashboard/reranker/setup/status"),
        "the status read is how the session reports what the node serves; ledger:\n{ledger}"
    );
    for forbidden in [
        "/v1/dashboard/reranker/setup/install-engine",
        "/v1/dashboard/reranker/setup/download",
        "/v1/dashboard/reranker/setup/start",
    ] {
        assert!(
            !ledger.contains(forbidden),
            "a keyword-only install must not enter the reranker's setup stream ({forbidden}); \
             ledger:\n{ledger}"
        );
    }
    assert!(
        err.contains("there is no semantic embedding tier to rerank") && err.contains("skipped"),
        "the skip must be loud and name the reason; jack.err:\n{err}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #448: the judge belongs to SAGE and is INDEPENDENT of Jack's embedding tier. The skip above is
/// not "a keyword-only install may never have a judge"; it is "a *default-on* switch must not spend
/// a 900 s runtime download on a device that never asked". The same keyword-only shape with the
/// switch set explicitly must still ask the node — this is the shape `judge_single_instance` runs,
/// and the seam it asserts. The fake node 404s the dashboard routes, so the ask is visible in the
/// ledger and the refusal is loud, without any download or hold.
#[test]
fn an_explicit_gate_opt_in_asks_for_the_judge_with_no_embedding_tier() {
    let _serial = serial();
    let dir = scratch("keyword-opt-in");
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let mut jack = base_command(&dir, &node)
        .env(GATE_ENV, "on")
        .spawn()
        .expect("spawn jack");
    let snap = wait_attached_with_embed(&dir, &mut jack);
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("none"),
        "the tier is measured, not implied by the opt-in; sentinel:\n{snap:#}\njack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );

    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    assert!(
        ledger.contains(jack_sage::judge_server::EMBEDDINGS_STATUS_PATH),
        "an explicit opt-in must ask the node for its managed runtime even with no embed \
         tier; ledger:\n{ledger}"
    );
    assert!(
        !ledger.contains(jack_sage::judge_server::OLLAMA_INSTALL_PATH),
        "the 404 status must stop the provisioning before any install stream; ledger:\n{ledger}"
    );
    assert!(
        !ledger.contains("/v1/dashboard/reranker/setup/install-engine")
            && !ledger.contains("/v1/dashboard/reranker/setup/download"),
        "the reranker's first-time downloads need a semantic tier; ledger:\n{ledger}"
    );

    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        err.contains("could not be prepared"),
        "a refused setup must be loud, never silent (#447); jack.err:\n{err}"
    );
    assert!(
        !err.contains("yielded to the managed memory judge"),
        "the opt-in is not a presence measurement, so no yield may be claimed; jack.err:\n{err}"
    );

    signal(u64::from(jack.id()), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut jack, 8),
        "jack did not exit on SIGTERM"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
