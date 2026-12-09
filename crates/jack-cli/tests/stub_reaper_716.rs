//! #716: a stand-in spawned through [`common::StubChild`] must not outlive the scope that owns it,
//! on the PASSING path or on a PANIC.
//!
//! The leak this pins was measured on the fleet host: 29 python stand-ins from #436 fixture runs,
//! reparented to init, nine to ten hours old, each still holding its port. Their tests returned a
//! bare `Child` in a local, so nothing tied the stub to a teardown path — and on a panic not even
//! the rest of the test body ran. The guard's `Drop` is what covers the second case, because
//! unwinding drops locals; these two tests are the proof that it does, in both directions.
//!
//! The assertion is deliberately the PID's liveness rather than a directory or a file: a pid is
//! the thing that actually leaked (it held the port). `common::pid_alive` is the product's own
//! probe, so this measures the same liveness `sage_node::is_alive` does.

mod common;

use common::{pid_alive, write_executable, StubChild};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A stand-in that writes a marker file, then sleeps far longer than the test.
///
/// The marker proves the script actually RAN (a stub that died on `execve` would leave a dead pid
/// for the wrong reason); the sleep is what makes an un-reaped child still visible afterwards.
const LONG_LIVED_STUB: &str = r#"#!/usr/bin/env python3
import os, sys, time
open(os.environ["REAPER716_MARKER"], "w").write(str(os.getpid()))
time.sleep(300)
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack716-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Spawn the stub under a guard and return `(guard, pid)` once the script is provably running.
///
/// Waits on the MARKER, not on a sleep: the guard must be handed a genuinely live child, or the
/// liveness assertion after the drop would pass vacuously.
fn spawn_long_lived(dir: &std::path::Path, tag: &str) -> (StubChild, u64) {
    let bin = write_executable(&dir.join(format!("stub-{tag}")), LONG_LIVED_STUB);
    let marker = dir.join(format!("marker-{tag}"));
    let guard = StubChild::new(
        Command::new(&bin)
            .env("REAPER716_MARKER", &marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the long-lived stub"),
    );
    let pid = guard.pid();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if marker.exists() {
            return (guard, pid);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the stub never wrote its marker; pid {pid}");
}

/// Wait for the pid to disappear, or fail. `Drop` kills AND waits, so the reap is synchronous and
/// this only absorbs scheduler latency between the `wait` and the procfs entry going away.
fn assert_gone(pid: u64, context: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("stub pid {pid} outlived its guard ({context})");
}

/// The PASSING path: falling out of scope reaps the stub.
#[test]
fn a_stub_does_not_outlive_its_guard() {
    let dir = scratch("normal");
    let pid = {
        let (_guard, pid) = spawn_long_lived(&dir, "normal");
        pid
    };
    assert_gone(pid, "normal scope exit");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The PANIC path: unwinding drops the guard's local, so a failing test still reaps its stub.
///
/// `catch_unwind` stands in for a test body that panics — the same unwinding Drop runs, without
/// turning this into a `#[should_panic]` test that could not make the post-panic assertion.
#[test]
fn a_stub_does_not_outlive_a_panicking_test() {
    let dir = scratch("panic");
    // A `Cell` because the closure cannot hand a value back out — it panics.
    let seen = std::cell::Cell::new(0u64);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (_guard, child_pid) = spawn_long_lived(&dir, "panic");
        seen.set(child_pid);
        panic!("the test body fails here");
    }));
    assert!(outcome.is_err(), "the inner body must have panicked");
    let pid = seen.get();
    assert_ne!(pid, 0, "the stub must have started before the panic");
    assert_gone(pid, "panic unwind");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `stop()` is idempotent with `Drop`: an explicit stop followed by the drop must not error, and
/// the pid must still be gone. This is the shape a passing fixture uses (stop early, drop later).
#[test]
fn an_explicit_stop_and_the_drop_that_follows_are_both_safe() {
    let dir = scratch("double");
    let (mut guard, pid) = spawn_long_lived(&dir, "double");
    guard.stop();
    assert_gone(pid, "explicit stop");
    drop(guard);
    assert_gone(pid, "drop after stop");
    let _ = std::fs::remove_dir_all(&dir);
}
