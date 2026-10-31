//! #239/#218/#260: what a signal does to the SAGE node, on both paths.
//!
//! The operator's report: `timeout`, a killed tmux pane, or a closed tab terminates jack, whose
//! DEFAULT disposition ran no cleanup — `sage_node::detach_on_exit` never fired, so the node jack
//! started kept running (15 leaked nodes were the load-39 cause). The node's lifetime is owned by
//! the ATTACHER SET, not by the process that spawned it (#260): a later session of the same identity
//! may still be reading the brain when the first one exits, so no mechanism may tie the node's life
//! to one attacher. Two contracts are asserted, each on its own test:
//!
//! * a graceful `SIGTERM` runs the SAME teardown a clean exit does — when it is the last attacher,
//!   the node is stopped AND the sentinel removed ([`sigterm_runs_the_teardown`]);
//! * a `SIGKILL` runs NO handler, so its claim simply stays in the sentinel and is AGED OUT by the
//!   next attacher; the node keeps running until that attacher's own exit stops it as the last one
//!   ([`sigkill_leaves_the_node_for_the_next_attacher`]). The reclaim is asserted within a bound
//!   measured from the attach, not "eventually": a claim that never ages out is an orphan node
//!   plus a sentinel the gates reading `jack-node.json` after jack exits would call healthy. The
//!   bound is [`RECLAIM_BOUND`], derived from the product's own attach deadline rather than picked
//!   as a round number — see the constant's comment for the derivation.
//!
//! `PR_SET_PDEATHSIG` used to be the SIGKILL backstop and is deliberately GONE (#260): the kernel
//! delivers that signal when the parent *thread* terminates for **any** reason — a clean exit
//! included — so it killed the node under a live second attacher and contradicted the lease. Do not
//! re-add it without first changing #218's attacher-set semantics; the two cannot both be true.
//!
//! The node is a fake `sage-gui`: a python listener that binds jack's chosen REST port and HOLDS
//! every connection open without answering, so jack's SAGE call blocks (it has a long read timeout)
//! and jack stays alive, with a live node, long enough to be signalled. No real SAGE node is needed,
//! and no provider/trust is involved — `--dump-tasks` attaches a node before either.
//!
//! Unix-only: every arm delivers a POSIX signal (`libc::kill` with SIGTERM/SIGKILL/SIGINT), and
//! the socket-inbox teardown has no MSVC counterpart. Declared rather than left to a CI filter so
//! the Windows test-target compile (#376) builds every target it claims to build; a Job-object
//! arm for Windows is a later change.
#![cfg(unix)]

mod common;

use common::write_executable;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: bind the REST address jack chose and hold every connection open
/// WITHOUT answering, so jack's SAGE call blocks and jack stays up.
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
    held.append(c)  # keep it open, never respond -> the client waits
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack239-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_fake_node(dir: &Path) -> PathBuf {
    write_executable(&dir.join("sage-gui"), FAKE_NODE)
}

fn sentinel(dir: &Path) -> PathBuf {
    dir.join("sage").join("jack-node.json")
}

/// Spawn `jack --dump-tasks` (which starts/attaches Jack's node) and wait until the sentinel records
/// a live node with THIS jack registered as an attacher — i.e. jack is attached and about to block
/// on the SAGE call. Returns the child and the node's pid.
// The spawned `Child` is either returned to the caller (which waits on it) or reaped on the
// deadline path below; clippy's lint cannot see the handoff across the function boundary.
#[allow(clippy::zombie_processes)]
fn spawn_attached(dir: &Path, node: &Path) -> (Child, u64) {
    // A readable agent key so the live HTTP transport is built (jack points SAGE_AGENT_KEY here).
    // It MUST be exactly 32 bytes: `jack-sage`'s `read_agent_seed` rejects any other length as a
    // config error, which makes `SageSurface::for_session` build a `Broken`
    // transport whose `backlog` errors WITHOUT dialing the node — jack then exits at once and
    // `detach_on_exit` tears the node down before the test can signal it. A 32-byte seed is all the
    // transport needs (`Ed25519KeyPair::from_seed_unchecked`); its value is irrelevant here.
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ))
        .spawn()
        .expect("spawn jack");

    // This session's own claim is the identity of "the attach" the module doc measures from: a
    // stale claim left by a SIGKILLed predecessor also makes `attachers` non-empty, so waiting for
    // merely a non-empty list would start the reclaim clock before this jack had attached at all.
    let child_pid = u64::from(child.id());
    let path = sentinel(dir);
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                let pid = v.get("pid").and_then(serde_json::Value::as_u64);
                let attached = v
                    .get("attachers")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| a.iter().any(|a| a.get("pid").and_then(serde_json::Value::as_u64) == Some(child_pid)));
                if let (Some(pid), true) = (pid, attached) {
                    // Give ensure() the instant it needs to set ATTACHED after writing the claim.
                    std::thread::sleep(Duration::from_millis(250));
                    return (child, pid);
                }
            }
        }
        if Instant::now() >= deadline {
            // Reap on the failure path so no `Child` is dropped unwaited
            // (clippy::zombie_processes).
            let _ = child.kill();
            let _ = child.wait();
            panic!("jack never attached its node (no live sentinel with an attacher)");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A pid is alive — procfs where the host has it, `kill(pid, 0)` where it does not (#357 S3,
/// macOS). Delegates to the shared probe so the harness asks the same question the product's
/// `is_alive` does.
fn alive(pid: u64) -> bool {
    common::pid_alive(pid)
}

/// Poll until `pid` is gone, or the deadline passes. Returns whether it is gone.
///
/// Only correct for a pid that is NOT our `Child` (e.g. the node, whose real parent is jack): an
/// exited-but-UNREAPED child is a zombie that still reads as alive (a `/proc/<pid>` entry where
/// procfs exists; a successful `kill(pid, 0)` everywhere), so this would call it alive for the
/// whole window. Use [`wait_child_exit`] to test a direct child's exit.
fn wait_gone(pid: u64, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !alive(pid)
}

/// Wait for a direct `Child` to EXIT, REAPING it via `try_wait`, up to `secs`. Returns whether it
/// exited.
///
/// [`wait_gone`] cannot be used for this: a child that exited but has not been reaped is a zombie
/// that still reads as alive (a `/proc/<pid>` entry on Linux, a successful `kill(pid, 0)` on
/// Darwin), so it would read as "alive" for the entire deadline —
/// failing the test against a jack that exited perfectly. `try_wait` reaps on exit, so a `false`
/// here means jack genuinely did not exit.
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

#[test]
fn sigterm_runs_the_teardown() {
    let dir = scratch("term");
    let node = write_fake_node(&dir);
    let (mut child, node_pid) = spawn_attached(&dir, &node);
    let jack_pid = u64::from(child.id());

    // The node must be up first, or "gone after" would prove nothing.
    assert!(alive(node_pid), "precondition: the node should be running");

    signal(jack_pid, libc::SIGTERM);
    if !wait_child_exit(&mut child, 8) {
        // Distinguish "did not exit" from "exited but unreaped": report jack's process state and
        // whether the node + sentinel survived — BEFORE reaping, or the state would be moot.
        let status =
            std::fs::read_to_string(format!("/proc/{jack_pid}/status")).unwrap_or_default();
        let state = status
            .lines()
            .find(|l| l.starts_with("State:"))
            .unwrap_or("State: (no /proc entry)");
        let node_alive = alive(node_pid);
        let sentinel_left = sentinel(&dir).exists();
        // Reap before failing so no `Child` is dropped unwaited (clippy::zombie_processes).
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "jack did not exit on SIGTERM ({state}; node alive={node_alive}; sentinel={sentinel_left})"
        );
    }

    let jack_err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        wait_gone(node_pid, 5),
        "SIGTERMed jack left its SAGE node (pid {node_pid}) running — #239 regression; jack.err:\n{jack_err}"
    );
    let sentinel_now = std::fs::read_to_string(sentinel(&dir)).unwrap_or_default();
    assert!(
        !sentinel(&dir).exists(),
        "the teardown must also remove the node sentinel (detach_on_exit did not run); \
         sentinel:\n{sentinel_now}\njack.err:\n{jack_err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pids recorded in the sentinel's `attachers` list.
fn attacher_pids(dir: &Path) -> Vec<u64> {
    std::fs::read_to_string(sentinel(dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("attachers").cloned())
        .and_then(|a| a.as_array().cloned())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("pid").and_then(serde_json::Value::as_u64))
                .collect()
        })
        .unwrap_or_default()
}

/// Poll the sentinel until `present` is recorded as an attacher and `absent` is not.
fn wait_attachers(dir: &Path, present: u64, absent: u64, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let pids = attacher_pids(dir);
        if pids.contains(&present) && !pids.contains(&absent) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A `SIGKILL`ed jack runs no hook: its claim is left in the sentinel and AGES OUT. The node must
/// NOT die with it — a later session of the same identity may still be using the brain (#260) —
/// and the next attacher takes the SAME node and stops it on its own exit as the last one (#218).
#[test]
fn sigkill_leaves_the_node_for_the_next_attacher() {
    let dir = scratch("kill");
    let node = write_fake_node(&dir);
    let (mut first, node_pid) = spawn_attached(&dir, &node);
    let first_pid = u64::from(first.id());

    assert!(alive(node_pid), "precondition: the node should be running");

    // SIGKILL runs NO handler at all: the node must survive it.
    signal(first_pid, libc::SIGKILL);
    assert!(
        wait_child_exit(&mut first, 5),
        "jack did not die on SIGKILL"
    );

    // Two seconds is the discriminating window: a `PR_SET_PDEATHSIG` backstop fired within
    // milliseconds, and #260 removed it because it also fired on a CLEAN exit, killing the node
    // under a live second attacher.
    assert!(
        !wait_gone(node_pid, 2),
        "the node (pid {node_pid}) must NOT die with one attacher — a later session of the same \
         identity may still be using it (#260); do not re-add PR_SET_PDEATHSIG without first \
         changing #218's attacher-set lease"
    );

    // The next attacher reclaims the SAME node and the SIGKILLed claim ages out of the sentinel.
    // BOUNDED, not "eventually": a claim that never ages out would leave an orphan node plus a
    // live sentinel that the gates reading `jack-node.json` after jack exits (kanban-e2e,
    // sage-url-ownership) would accept as healthy. The reclaim must complete within this bound
    // MEASURED FROM THE ATTACH; the test fails if it does not.
    // Derivation, not a round number (#418). The reclaim itself is INSTANT: `live_attachers` in
// `sage_node.rs` drops any claim whose pid is gone the moment the next attacher reads the
// sentinel, and `register_attacher` writes the pruned list under the start lock. There is no
// aging timer whose period could dominate a 10 s window. The only slow term is the NEXT
// attacher's own attach, and the product bounds that by `START_TIMEOUT` (30 s, `sage_node.rs`)
// — the deadline after which `ensure` is supposed to fail with a named error instead of
// hanging. So the assertion's ceiling is that product deadline plus a straggler margin for a
// loaded runner; it costs nothing on a green run because this is a DEADLINE, not a sleep —
// the poll returns as soon as the claim is reclaimed.
const RECLAIM_BOUND: Duration = Duration::from_secs(35);
    let (mut second, same_node_pid) = spawn_attached(&dir, &node);
    let second_pid = u64::from(second.id());
    assert!(
        wait_attachers(&dir, second_pid, first_pid, RECLAIM_BOUND.as_secs()),
        "the dead claim must be reclaimed within {RECLAIM_BOUND:?} of the next attach \
         (recorded = new attacher present, dead one absent); sentinel attachers: {:?}",
        attacher_pids(&dir)
    );
    assert_eq!(
        same_node_pid, node_pid,
        "the later attacher must join the running node, not restart the brain"
    );

    // It exits as the LAST attacher, so now — and only now — the node goes (#218).
    signal(second_pid, libc::SIGTERM);
    assert!(
        wait_child_exit(&mut second, 8),
        "the second jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(node_pid, 5),
        "the last attacher's teardown must stop the node (pid {node_pid})"
    );
    assert!(
        !sentinel(&dir).exists(),
        "the last attacher must also remove the sentinel"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
