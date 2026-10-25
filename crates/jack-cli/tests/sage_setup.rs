//! #259 (§148 §5.1): zero-question SAGE setup, measured.
//!
//! The contract (`docs/spec/sage/sage-setup.md` §2/§5): a fresh state reaches a working brain with
//! **no input beyond `jack`**, and the count of questions asked is asserted ZERO. Until this file
//! existed the runner only listed a `pending` fixture, so a regression that reintroduced a prompt
//! would go green.
//!
//! ## How "no prompt" is measured (not by grepping for a string we control)
//!
//! stdin is a **pipe held open and never written**: not a TTY, and never EOF. Any `read` on it
//! blocks forever. The run must therefore FINISH within a bounded deadline — a prompt would hang —
//! and the artifacts setup owes must appear while it runs:
//!
//! * the ownership sentinel (`sage/jack-node.json`) recording a LIVE node pid and THIS jack as an
//!   attacher — setup started/attached Jack's own node;
//! * the minted identity (`sage/agent.key`, exactly a 32-byte Ed25519 seed) — the wire cannot sign
//!   without it, so a "working brain" needs it to exist;
//! * exit 0 with the empty board rendered, proving the LIVE transport answered (not the loud
//!   `Broken` fallback that a missing identity or node would select).
//!
//! The node is a stand-in `sage-gui`: it binds the REST port Jack chooses and answers the board
//! READ (`GET /v1/memory/tasks`) with an empty envelope. It NEVER touches a host node — its own
//! scratch `HOME`/`JACK_CONFIG_DIR` and dynamically chosen ports, so a live host node is not even
//! addressed. What this does NOT prove: that the real bundled `sage-gui` serves the rest of
//! the wire (declared non-coverage, not a claim).
//!
//! The `held_open_stdin_would_block_a_prompt` test is the harness's negative control: if the pipe
//! ever delivered EOF, the zero-question assertion above would be vacuous.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in. Bind the REST address Jack chose; answer the board read with an
/// empty `{tasks:[]}` envelope. A short delay before binding widens the window in which the test
/// can observe the sentinel/attacher/identity that setup writes — evidence, not latency hiding.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
import os, socket, time
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
time.sleep(0.8)  # let the test observe setup's artifacts before the node is ready
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
body = b'{"returned":0,"total":0,"scan_capped":false,"tasks":[]}'
while True:
    c, _ = s.accept()
    try:
        c.settimeout(2)
        req = b""
        while b"\r\n\r\n" not in req:
            chunk = c.recv(4096)
            if not chunk:
                break
            req += chunk
        if req.startswith(b"GET "):
            time.sleep(0.6)  # hold the board read so the test can observe setup's attacher claim
        resp = (b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
        c.sendall(resp)
    except Exception:
        pass
    finally:
        c.close()
"#;

/// Bounded window for jack to complete setup. Generous for a loaded CI runner; a prompt would
/// still block forever, so this only bounds a genuine hang.
const SETUP_DEADLINE: Duration = Duration::from_secs(60);

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack259-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Install `body` at `path` as an executable without ever holding a write fd for the inode this
/// process execs (#301, uniform installer shape). The write, chmod and rename run in a short-lived
/// `sh` child that has exited before this returns, so no concurrent `fork()` can inherit a write fd
/// and poison a child's `execve` with ETXTBSY. No hazard is live at this call site — the fd was
/// already dropped before any spawn — the point is that the ETXTBSY-safe shape is the only
/// installer here. See `sage_wipe_empties.rs::write_executable` for the measurements behind it.
fn write_executable(path: &Path, body: &str) -> PathBuf {
    let staging = path.with_extension("tmp-install");
    // Paths and body travel as positional args, never interpolated into the script.
    let status = Command::new("sh")
        .arg("-c")
        .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
        .arg("sh")
        .arg(&staging)
        .arg(body)
        .arg(path)
        .status()
        .expect("install fake node");
    assert!(status.success(), "the fake node installer failed: {status}");
    path.to_path_buf()
}

fn write_fake_node(dir: &Path) -> PathBuf {
    write_executable(&dir.join("sage-gui"), FAKE_NODE)
}

fn sage_dir(dir: &Path) -> PathBuf {
    dir.join("sage")
}

/// `(node pid, is THIS jack recorded as an attacher)` from the ownership sentinel, if present.
fn sentinel_state(dir: &Path, jack_pid: u64) -> Option<(u64, bool)> {
    let raw = std::fs::read_to_string(sage_dir(dir).join("jack-node.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pid = v.get("pid")?.as_u64()?;
    let is_me =
        |e: &serde_json::Value| e.get("pid").and_then(serde_json::Value::as_u64) == Some(jack_pid);
    let attached = v
        .get("attachers")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|a| a.iter().any(is_me));
    Some((pid, attached))
}

/// The zero-question setup assertion. See the module docs for why each observable is load-bearing.
#[test]
fn fresh_setup_completes_with_zero_questions() {
    let dir = scratch("setup");
    let node = write_fake_node(&dir);

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--dump-tasks")
        // A clean environment: a developer's (or CI's) JACK_SAGE_URL / SAGE_AGENT_KEY / live node
        // must not become the subject of the test.
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("JACK_CONFIG_DIR", &dir)
        .env("JACK_SAGE_BIN", &node)
        // NOT a TTY, and NOT EOF: the write end below stays open for the whole run.
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack");
    // Hold the pipe open. Dropping it would deliver EOF and a prompt would not block.
    let _stdin = child.stdin.take().expect("piped stdin");

    let jack_pid = u64::from(child.id());
    let mut sentinel_seen = false;
    let mut node_alive_seen = false;
    let mut attacher_seen = false;
    let mut key_seen = false;
    let mut key_len = 0usize;

    let deadline = Instant::now() + SETUP_DEADLINE;
    loop {
        if let Some((node_pid, attached)) = sentinel_state(&dir, jack_pid) {
            sentinel_seen = true;
            node_alive_seen |= Path::new(&format!("/proc/{node_pid}")).exists();
            attacher_seen |= attached;
        }
        if let Ok(bytes) = std::fs::read(sage_dir(&dir).join("agent.key")) {
            key_seen = true;
            key_len = bytes.len();
        }

        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            panic!(
                "jack did not complete setup within {SETUP_DEADLINE:?} while stdin was held open \
                 and empty — a setup PROMPT would block forever (§5.1 zero-question contract)"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let out = child.wait_with_output().expect("collect jack output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // The minted identity is the one setup artifact that PERSISTS: score it from disk rather than
    // relying only on the poll window (the mint precedes the last request, which can be fast).
    let key_after = std::fs::read(sage_dir(&dir).join("agent.key")).ok();
    if let Some(bytes) = &key_after {
        key_seen = true;
        key_len = bytes.len();
    }

    assert_eq!(
        out.status.code(),
        Some(0),
        "zero-question setup must complete successfully; stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Artifacts setup owes, observed WHILE it ran (the sentinel is removed on teardown).
    assert!(
        sentinel_seen,
        "setup wrote no ownership sentinel (`sage/jack-node.json`) — no node was started/attached; \
         stderr:\n{stderr}"
    );
    assert!(
        node_alive_seen,
        "the sentinel's node pid was never a live process — the recorded node did not come up"
    );
    assert!(
        attacher_seen,
        "this jack never recorded itself as an attacher of its node; stderr:\n{stderr}"
    );
    assert!(
        key_seen,
        "no agent identity was minted (`sage/agent.key`) — a fresh state cannot sign a request, so \
         setup did not reach a working brain; stderr:\n{stderr}"
    );
    assert_eq!(
        key_len, 32,
        "the minted identity must be a 32-byte Ed25519 seed"
    );

    // The LIVE transport answered: the empty board rendered (not the loud Broken fallback).
    assert!(
        stdout.contains("SAGE board: no tasks"),
        "the empty board must be rendered through a live transport; stdout:\n{stdout}"
    );
    let broken =
        stderr.contains("SAGE node unavailable") || stderr.contains("SAGE configuration error");
    assert!(
        !broken,
        "setup reported a broken/absent brain instead of completing: stderr:\n{stderr}"
    );

    // The identity PERSISTS after exit, and teardown removed the node sentinel.
    assert_eq!(
        key_after.expect("identity survives exit").len(),
        32,
        "the minted identity must persist after setup exits"
    );
    assert!(
        !sage_dir(&dir).join("jack-node.json").exists(),
        "the last attacher's exit must stop the node and remove its sentinel (#218)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Negative control for the harness itself: with the SAME stdin construction (pipe held open, no
/// writer), a process that reads stdin must BLOCK rather than see EOF. If this ever starts passing
/// through to `blocked == false`, the zero-question assertion above is vacuous.
#[test]
fn held_open_stdin_would_block_a_prompt() {
    let mut probe = Command::new("sh")
        .arg("-c")
        .arg("read answer; echo \"got:$answer\"")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stdin probe");
    let _stdin = probe.stdin.take().expect("piped stdin");

    let deadline = Instant::now() + Duration::from_millis(800);
    let mut blocked = true;
    while Instant::now() < deadline {
        if probe.try_wait().expect("poll probe").is_some() {
            blocked = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = probe.kill();
    let _ = probe.wait();

    assert!(
        blocked,
        "an open, empty stdin pipe delivered EOF — the zero-question assertion would be vacuous"
    );
}
