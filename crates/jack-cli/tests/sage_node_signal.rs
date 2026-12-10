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
//!   ([`sigkill_leaves_the_node_for_the_next_attacher`]). The reclaim is asserted within
//!   [`RECLAIM_BOUND`], not "eventually": a claim that never ages out is an orphan node plus a
//!   sentinel the gates reading `jack-node.json` after jack exits would call healthy. That bound is
//!   measured from THIS session's attach, which [`spawn_attached`] waits for — waiting merely
//!   for a non-empty `attachers` list let a predecessor's stale claim start the clock before the
//!   attach it is meant to bound (#418).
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
//! **Scope — this suite pins the WATCHER route, not every route to the same teardown.** Every arm
//! here spawns `jack --dump-tasks`, which never enters `turn::run_turn`, so on these invocations
//! SIGTERM reaches `sage_node::install_shutdown_teardown`'s watcher exactly as #239 describes, and
//! the contracts above are unchanged. Since #621 a plain `-p` run is different: it arms its own
//! SIGTERM listener and hands the watcher down (`yield_sigterm_to_print_driver`), so the run RETURNS
//! through the driver, `main`'s epilogue runs this same `detach_on_exit`, and the process exits 143
//! instead of dying of the signal. That route is asserted in `print_stream_json_529`
//! (`a_sigtermed_run_still_reports_its_graph_counts`) — **not** here, and deliberately so: a `-p`
//! run attaches no node (the attach at `sage.rs:884` is inside the sage tool's `call`), so a node
//! teardown assertion written against `-p` in this file could only pass vacuously. Read the two
//! together when changing signal ownership: this file guards the node, that one guards the report.
//!
//! Unix-only: every arm delivers a POSIX signal (`libc::kill` with SIGTERM/SIGKILL/SIGINT), and
//! the socket-inbox teardown has no MSVC counterpart. Declared rather than left to a CI filter so
//! the Windows test-target compile (#376) builds every target it claims to build; a Job-object
//! arm for Windows is a later change.
#![cfg(unix)]

mod common;

use common::write_executable;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: bind the REST address jack chose and hold every connection open
/// WITHOUT answering, so jack's SAGE call blocks and jack stays up.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
# #695: the product probes the node binary with `sage-gui version` to decide whether a start
# is an UPGRADE (and therefore needs a pre-start sage.db snapshot). Answer that one-shot read
# and exit; only the `serve` shape below binds a port. A stand-in that answered only `serve`
# hung the start path forever, which is what turned this MR's first pipeline red.
import sys
if "version" in sys.argv[1:]:
    print("sage-gui v11.25.12 (stand-in)")
    raise SystemExit(0)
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

/// How long a spawned jack may take to START or ATTACH and record its own claim in the sentinel.
///
/// Derived from the product's own worst case, not picked as a round number. The FIRST spawn in
/// [`sigkill_leaves_the_node_for_the_next_attacher`] is on the START path: `start_locked` retries
/// `START_ATTEMPTS` (3) times, and each attempt waits up to `START_TIMEOUT` (30 s) for readiness
/// (`sage_node.rs`), so a loaded runner that recovers on its third attempt legitimately takes 90 s
/// before `register_attacher` runs at all. Sizing this below that would fail the test on a product
/// behaving exactly as specified — the same red-CI-no-bug class this issue is about — so the
/// ceiling is that product worst case (3 x 30 s) plus margin for spawn, the agent-key read, and
/// the embed tier. Later spawns only ATTACH and are far inside it. It is a DEADLINE, not a sleep:
/// a green run returns on the first poll that sees the claim, so the ceiling costs nothing.
const ATTACH_DEADLINE: Duration = Duration::from_secs(120);

/// How long the sentinel may take to show the dead claim gone, once the next attacher's own claim
/// is recorded.
///
/// Short by design (#418). `register_attacher` prunes with `live_attachers` — which drops every
/// claim whose process is gone — and writes that pruned list back in the SAME write that adds the
/// new claim, so when [`spawn_attached`] returns, the dead claim is already gone and this bound
/// covers a re-read, not a wait. The load-tolerant ceiling belongs on [`ATTACH_DEADLINE`]. Putting
/// a long one here instead would make a product that STOPPED pruning sit silent for that long
/// before failing, and a claim that never ages out is precisely the bug this test exists to catch
/// — so the failure must stay prompt as well as real.
const RECLAIM_BOUND: Duration = Duration::from_secs(5);

/// How long the LAST attacher may take to exit on SIGTERM, DERIVED from the product's own worst
/// case (`sage_node::detach`) rather than picked as a round number.
///
/// `detach` may spend `TEARDOWN_LOCK_WAIT` (2 s) on the start lock, two `SETUP_PROBE_TIMEOUT`
/// (400 ms) probes in `setup_progress`, `VOTE_SETTLE` (3 s) in `hold_for_votes`, and
/// `stop_pid`'s SIGTERM-then-SIGKILL ladder (20 × 150 ms each way, ~6 s) — ~11.8 s — plus two
/// things the inner sum does not count: each `pending_votes` read blocks up to `SETUP_PROBE_TIMEOUT`
/// on this silent fixture BEFORE its 250 ms sleep, overshooting the `VOTE_SETTLE` deadline by up to
/// ~650 ms; and after the node dies `main` still runs `kill_live_children()` and
/// `runtime.shutdown_timeout(2 s)`. An honest ceiling is ~14 s, so 20 s holds with margin for a
/// loaded runner.
///
/// `VOTE_SETTLE` is UNAVOIDABLE on this fixture: [`FAKE_NODE`] never answers `/ready`, so
/// `pending_votes` is `None` and the poll runs to its deadline on EVERY run — which is why the
/// ceiling is nowhere near the ~4.3 s floor (see `embed_tier_wiring`'s `vote_settle >= 2_500`
/// assertion on the same node). The previous 8 s literal sat inside that range and failed a correct
/// build (job 202753, branch build 9404) — the same class as job 153389, fixed the same way by
/// `SIGTERM_EXIT_BOUND` in `judge_single_instance`.
///
/// A DEADLINE, not a sleep: a green run returns on the first poll that observes the exit.
const LAST_ATTACHER_EXIT_BOUND: Duration = Duration::from_secs(20);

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

/// The sentinel's node `pid` and its `attachers` pids, from ONE read: the file is rewritten by two
/// processes, so parsing it twice could pair a fresh `pid` with a stale attacher list.
fn sentinel_state(dir: &Path) -> (Option<u64>, Vec<u64>) {
    let Ok(raw) = std::fs::read_to_string(sentinel(dir)) else {
        return (None, Vec::new());
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (None, Vec::new());
    };
    let pid = v.get("pid").and_then(serde_json::Value::as_u64);
    let pids = v
        .get("attachers")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("pid").and_then(serde_json::Value::as_u64))
                .collect()
        })
        .unwrap_or_default();
    (pid, pids)
}

/// The pids recorded in the sentinel's `attachers` list.
fn attacher_pids(dir: &Path) -> Vec<u64> {
    sentinel_state(dir).1
}

/// Spawn `jack --dump-tasks` (which starts/attaches Jack's node) and wait until the sentinel
/// records a live node with THIS jack registered as an attacher — i.e. jack is attached and about to
/// block on the SAGE call. Returns the child and the node's pid.
///
/// The wait is for **this child's own pid**, not merely for a non-empty `attachers` list (#418): a
/// predecessor's stale claim also makes the list non-empty, so "any attacher" returned before the
/// new jack had attached at all — and started [`RECLAIM_BOUND`]'s clock before the attach it is
/// meant to bound. Bounded by [`ATTACH_DEADLINE`].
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

    let child_pid = u64::from(child.id());
    let deadline = Instant::now() + ATTACH_DEADLINE;
    loop {
        let (node_pid, pids) = sentinel_state(dir);
        if let (Some(pid), true) = (node_pid, pids.contains(&child_pid)) {
            // Give ensure() the instant it needs to set ATTACHED after writing the claim.
            std::thread::sleep(Duration::from_millis(250));
            return (child, pid);
        }
        if Instant::now() >= deadline {
            // Reap on the failure path so no `Child` is dropped unwaited
            // (clippy::zombie_processes).
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "jack (pid {child_pid}) did not record its own claim within {ATTACH_DEADLINE:?} \
                 (sentinel attachers: {pids:?})"
            );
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
    wait_child_status(child, Duration::from_secs(secs)).is_some()
}

/// As [`wait_child_exit`], but returns the observed [`ExitStatus`] instead of a bare bool, so a
/// caller that must explain a failure can NAME how the child left (signal vs code) rather than only
/// that it did not. `None` means still running at the deadline — the single meaning `try_wait`
/// gives a `false`, since it reports `Ok(Some(_))` for a signal death too.
fn wait_child_status(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + bound;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn signal(pid: u64, sig: libc::c_int) {
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

/// Poll `cond` every 100 ms until it holds, or `bound` elapses. Returns whether it held.
///
/// The one poll primitive behind the sentinel waits, kept separate so the contract that matters —
/// "the bound is a REAL failure, not a hang and not a pass" — is testable in milliseconds by
/// [`poll_until_reports_a_deadline_and_a_late_success`] instead of by waiting out a real bound.
fn poll_until(bound: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + bound;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The never-reclaimed path of [`sigkill_leaves_the_node_for_the_next_attacher`] must still FAIL,
/// not merely take longer (#418). A condition that never holds returns `false` at the deadline; one
/// that starts holding on a later poll still returns `true` — so [`poll_until`] is a real poll and
/// not a disguised one-shot check.
#[test]
fn poll_until_reports_a_deadline_and_a_late_success() {
    let start = Instant::now();
    assert!(
        !poll_until(Duration::from_millis(150), || false),
        "a condition that never holds must report failure at the deadline"
    );
    assert!(
        start.elapsed() >= Duration::from_millis(150),
        "the deadline must actually be waited out, not skipped"
    );

    let mut calls = 0;
    assert!(
        poll_until(Duration::from_secs(2), || {
            calls += 1;
            calls > 1
        }),
        "a condition that holds on a later poll must succeed"
    );
}

/// Poll the sentinel until `present` is recorded as an attacher and `absent` is not.
fn wait_attachers(dir: &Path, present: u64, absent: u64, bound: Duration) -> bool {
    poll_until(bound, || {
        let pids = attacher_pids(dir);
        pids.contains(&present) && !pids.contains(&absent)
    })
}

/// The state of the reclaim, for the failure message only: the sentinel's attachers, whether the
/// node is alive, whether the second jack is, and the tail of jack's stderr. Evaluated inside
/// `panic!`'s argument list, so its `try_wait` reap can never affect a passing run.
fn reclaim_report(dir: &Path, second: &mut Child, dead: u64, node_pid: u64) -> String {
    let second_state = match second.try_wait() {
        Ok(Some(status)) => format!("exited ({status})"),
        Ok(None) => "still running".to_string(),
        Err(e) => format!("try_wait failed: {e}"),
    };
    let jack_err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let lines: Vec<&str> = jack_err.lines().collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    format!(
        "sentinel attachers: {:?} (dead claim {dead}, node {node_pid} alive={}); \
         second jack: {second_state}; jack.err (last 8 lines):\n{tail}",
        attacher_pids(dir),
        alive(node_pid)
    )
}

/// The state of jack at the exit deadline, for the failure message only: how it left (signal vs
/// code), or that it is still running, plus the product's own `teardown:` timing marker (#505) —
/// which names the step that ate the time — the sentinel, and jack's stderr tail. Called only on
/// the failing path, after the deadline, so its `try_wait` cannot affect a passing run.
fn exit_state_report(dir: &Path, child: &mut Child, node_pid: u64) -> String {
    let state = match child.try_wait() {
        Ok(Some(status)) => match status.signal() {
            Some(sig) => format!("exited with signal {sig} ({status})"),
            None => format!(
                "exited with code {} ({status})",
                status.code().unwrap_or(-1)
            ),
        },
        Ok(None) => format!("still running after {LAST_ATTACHER_EXIT_BOUND:?}"),
        Err(e) => format!("try_wait failed: {e}"),
    };
    let jack_err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let marker = jack_err
        .lines()
        .find(|l| l.contains("teardown:"))
        .unwrap_or("(no teardown marker — detach_on_exit did not run)");
    let lines: Vec<&str> = jack_err.lines().collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    format!(
        "jack: {state}; sentinel attachers: {:?} (node {node_pid} alive={}); \
         teardown marker: {marker}; jack.err (last 8 lines):\n{tail}",
        attacher_pids(dir),
        alive(node_pid)
    )
}

#[test]
fn sigterm_runs_the_teardown() {
    let dir = scratch("term");
    common::guard_thread(&dir);
    let node = write_fake_node(&dir);
    let (mut child, node_pid) = spawn_attached(&dir, &node);
    let jack_pid = u64::from(child.id());

    // The node must be up first, or "gone after" would prove nothing.
    assert!(alive(node_pid), "precondition: the node should be running");

    signal(jack_pid, libc::SIGTERM);
    if wait_child_status(&mut child, LAST_ATTACHER_EXIT_BOUND).is_none() {
        // Name the LAST STATE observed — "still running after Ns" or "exited with signal N" — plus
        // the product's own `teardown:` timing marker (#505) and stderr tail, exactly as the sigkill
        // arm does. Nothing has reaped `child` yet, so `exit_state_report`'s `try_wait` is its first.
        let report = exit_state_report(&dir, &mut child, node_pid);
        // Reap before failing so no `Child` is dropped unwaited (clippy::zombie_processes).
        let _ = child.kill();
        let _ = child.wait();
        panic!("jack did not exit on SIGTERM within {LAST_ATTACHER_EXIT_BOUND:?}: {report}");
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

/// A `SIGKILL`ed jack runs no hook: its claim is left in the sentinel and AGES OUT. The node must
/// NOT die with it — a later session of the same identity may still be using the brain (#260) —
/// and the next attacher takes the SAME node and stops it on its own exit as the last one (#218).
#[test]
fn sigkill_leaves_the_node_for_the_next_attacher() {
    let dir = scratch("kill");
    common::guard_thread(&dir);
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
    // sage-url-ownership) would accept as healthy. MEASURED FROM THE ATTACH — `spawn_attached`
    // below returns only once THIS jack's own claim is recorded (#418; before that it accepted a
    // predecessor's stale claim as "attached" and started the clock early on a loaded runner).
    let (mut second, same_node_pid) = spawn_attached(&dir, &node);
    let second_pid = u64::from(second.id());
    assert!(
        wait_attachers(&dir, second_pid, first_pid, RECLAIM_BOUND),
        "the dead claim was not reclaimed within {RECLAIM_BOUND:?} of the next attach (expected: \
         new attacher present, dead one absent) — a claim that never ages out orphans the node \
         behind a sentinel the gates would call healthy; {}",
        reclaim_report(&dir, &mut second, first_pid, node_pid)
    );
    assert_eq!(
        same_node_pid, node_pid,
        "the later attacher must join the running node, not restart the brain"
    );

    // It exits as the LAST attacher, so now — and only now — the node goes (#218).
    signal(second_pid, libc::SIGTERM);
    if wait_child_status(&mut second, LAST_ATTACHER_EXIT_BOUND).is_none() {
        // Name the LAST STATE observed — "still running after Ns" / "exited with signal N" — not
        // merely "did not exit", so a real regression and a starved runner are distinguishable.
        let report = exit_state_report(&dir, &mut second, node_pid);
        // Reap before failing, so no `Child` is dropped unwaited.
        let _ = second.kill();
        let _ = second.wait();
        panic!(
            "the second jack did not exit on SIGTERM within {LAST_ATTACHER_EXIT_BOUND:?}: {report}"
        );
    }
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

/// The node's base URL from the sentinel it was started with. The sentinel's `addr` is a bare
/// `host:port`; the `http://` prefix is what `owns_url` compares against, so it must be added here
/// or the joined session's own-address test refuses the node it just attached to.
fn node_url(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(sentinel(dir)).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    v.get("addr")
        .and_then(serde_json::Value::as_str)
        .map(|a| format!("http://{a}"))
}

/// Spawn a jack that JOINS the running node through `JACK_SAGE_URL` — the explicit-URL branch of
/// `SageSurface::from_env`, which attaches WITHOUT ever calling `ensure` — and wait until the
/// sentinel records THIS child's own claim (#920). Returns the child.
// Same shape as [`spawn_attached`] above, and the same reason for the lint arm: the spawned `Child`
// is either returned to the caller (which signals it, then waits) or reaped on the deadline path
// below, so no path drops it unwaited — clippy's lint cannot see the handoff across the function
// boundary.
#[allow(clippy::zombie_processes)]
fn spawn_joined(dir: &Path, node: &Path, url: &str) -> Child {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("JACK_SAGE_URL", url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("join.err")).expect("join stderr file"),
        ))
        .spawn()
        .expect("spawn joined jack");

    let child_pid = u64::from(child.id());
    let deadline = Instant::now() + ATTACH_DEADLINE;
    loop {
        if attacher_pids(dir).contains(&child_pid) {
            std::thread::sleep(Duration::from_millis(250));
            return child;
        }
        if Instant::now() >= deadline {
            let err = std::fs::read_to_string(dir.join("join.err")).unwrap_or_default();
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "jack joined via JACK_SAGE_URL (pid {child_pid}) recorded NO claim within \
                 {ATTACH_DEADLINE:?} — the spawner's exit would take itself for the last attacher \
                 and stop the node under it (#920); attachers: {:?}; join.err:\n{err}",
                attacher_pids(dir)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// **#920**: a session that joins through `JACK_SAGE_URL` — the branch Jack's own children inherit
/// — must COUNT as an attacher, so the spawner's exit does not stop the node under it.
///
/// `ensure` is the only other claim site and this path never runs it, so before the fix a joined
/// session used the node invisibly: the owner's `detach_on_exit` saw no live claim besides its own,
/// took itself for the LAST attacher and stopped the brain while the joined session went on reading
/// it (recall degrading to `keyword_only` for the rest of its life).
#[test]
fn a_jack_joined_through_jack_sage_url_is_a_counted_attacher() {
    let dir = scratch("urljoin");
    common::guard_thread(&dir);
    let node = write_fake_node(&dir);
    let (mut owner, node_pid) = spawn_attached(&dir, &node);
    let owner_pid = u64::from(owner.id());
    let url = node_url(&dir).expect("the sentinel must record the node address");

    // Precondition: the node is up before anyone joins it.
    assert!(alive(node_pid), "precondition: the node should be running");

    // The joined session must be recorded BEFORE the owner is signalled, or the owner's teardown
    // legitimately has no reason to spare the node.
    let mut joined = spawn_joined(&dir, &node, &url);
    let joined_pid = u64::from(joined.id());

    // The owner leaves. The joined session still needs the brain, so the node must survive.
    signal(owner_pid, libc::SIGTERM);
    assert!(
        wait_child_status(&mut owner, LAST_ATTACHER_EXIT_BOUND).is_some(),
        "the owner jack did not exit on SIGTERM within {LAST_ATTACHER_EXIT_BOUND:?}"
    );
    assert!(
        !wait_gone(node_pid, 5),
        "the node (pid {node_pid}) was stopped while a session attached through JACK_SAGE_URL was \
         still using it — the joined claim was never recorded (#920); attachers: {:?}; \
         join.err:\n{}",
        attacher_pids(&dir),
        std::fs::read_to_string(dir.join("join.err")).unwrap_or_default()
    );
    assert!(
        sentinel(&dir).exists(),
        "the sentinel must survive the NON-last attacher's exit"
    );

    // The joined session is now the LAST attacher, so its exit stops the node (#218).
    signal(joined_pid, libc::SIGTERM);
    if wait_child_status(&mut joined, LAST_ATTACHER_EXIT_BOUND).is_none() {
        let report = exit_state_report(&dir, &mut joined, node_pid);
        let _ = joined.kill();
        let _ = joined.wait();
        panic!(
            "the joined jack did not exit on SIGTERM within {LAST_ATTACHER_EXIT_BOUND:?}: {report}"
        );
    }
    assert!(
        wait_gone(node_pid, 5),
        "the LAST attacher's exit must stop the node (pid {node_pid})"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #920: a sentinel that names a pid which is no longer ours must not take a signal.
///
/// The recorded pid alone cannot answer that. `starttime` is absent from every sentinel written
/// before #218 (and from any host that could not read one), so `process_matches` fell back to plain
/// LIVENESS: a pid recycled onto an unrelated process read as the node and was signalled. The name
/// now recorded into the sentinel makes the check positive, so the recorded pid cannot be answered
/// by anything else that merely happens to own the number.
///
/// This is the CI shape from pipeline 14082, where `outcome_reports_695` died of SIGTERM right after
/// `node_reattach_733` passed: the recycled pid was the TEST HARNESS (the plain parent), so the
/// signal landed on the binary running every other test. The stand-in plain process here is a
/// `sleep` — one no part of this tree started.
#[test]
fn a_recycled_pid_is_not_signalled() {
    let dir = scratch("recycled");
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    let mut plain = Command::new("sleep")
        .arg("300")
        .spawn()
        .expect("spawn a plain process");
    let pid = u64::from(plain.id());

    // A sentinel naming that pid, with NO starttime — exactly the shape liveness alone accepted —
    // and a `comm` that is not the plain process's own (`sage-gui`).
    let write = |comm: &str| {
        std::fs::write(
            sentinel(&dir),
            serde_json::json!({
                "pid": pid,
                "comm": comm,
                "addr": "127.0.0.1:9",
                "ports": {},
                "attachers": [],
            })
            .to_string(),
        )
        .expect("write sentinel");
    };
    let stop = || {
        Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(["sage", "stop"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("JACK_CONFIG_DIR", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run jack sage stop")
    };

    // (1) Wrong name: the pid is alive but is NOT the recorded node, so it must be spared.
    write("sage-gui");
    let first = stop();
    assert!(
        first.success(),
        "`sage stop` must succeed on a stale sentinel ({first})"
    );
    assert!(
        matches!(plain.try_wait(), Ok(None)),
        "the plain process (pid {pid}) was signalled although the sentinel named a different \
         process — a bare-liveness match, which in CI is the test harness (#920)"
    );

    // (2) The same pid WITH the matching name IS ours, so it must be stopped — otherwise the arm
    // above would pass on a check that never matches anything.
    write("sleep");
    let second = stop();
    assert!(
        second.success(),
        "`sage stop` must succeed on a matching sentinel ({second})"
    );
    // `plain` is OUR direct child, so its exit must be read with `wait_child_status` and NOT
    // `wait_gone`: an exited-but-unreaped child is a zombie that `wait_gone` sees as alive for the
    // whole bound, which is exactly how this arm first failed. `try_wait` reaps on exit.
    let gone = wait_child_status(&mut plain, Duration::from_secs(5)).is_some();
    if !gone {
        let _ = plain.kill();
        let _ = plain.wait();
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        gone,
        "the plain process (pid {pid}) matched the recorded name and must have been stopped"
    );
}
