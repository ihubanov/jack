//! #329: a held session's SIGINT runs the same teardown SIGTERM does.
//!
//! Before this arm the process-wide `sage_node` handler caught SIGINT, tore down only the SAGE
//! node and re-raised; the peer socket and its `<config-home>/sessions/<pid>.json` discovery entry
//! therefore outlived the process, and a peer that dialled the published path hit a dead socket.
//!
//! Three assertions, and the deadline is the one that separates cleanup-then-exit from waiting on
//! an in-flight turn: exit within a fixed deadline, status **130** (128+SIGINT), socket **gone**.
//! The socket-exists wait before the signal is the anti-vacuity guard — a session that never bound
//! its inbox fails here rather than passing on an absence.
//!
//! No gateway is needed: `prepare` resolves the provider lazily (no request), the inbox binds
//! before the first turn, and no stdin frame is sent, so nothing ever reaches the wire.
#![cfg(unix)]
#![cfg(feature = "live-transport")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The child's own last words. A red here must say WHY it never bound, not only that it didn't:
/// the 105338 red carried no trust line and no child output, so trust, an early exit and a hung
/// bind were indistinguishable from it.
fn stderr_tail(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(s) => {
            let lines: Vec<&str> = s.lines().collect();
            lines[lines.len().saturating_sub(20)..].join("\n")
        }
        Err(e) => format!("<unreadable: {e}>"),
    }
}

#[test]
fn sigint_on_a_held_session_unlinks_the_peer_socket_and_exits_130() {
    // #329: the watcher's re-raise and the peer arm's exit race on the watcher's 50 ms tick phase,
    // so ONE pass proves nothing — p8239 msrv-floor 153302 went red on a tree whose previous
    // pipeline passed the same binary twice. Repeat so a lost race cannot escape.
    for _ in 0..16 {
        sigint_once();
    }
}

fn sigint_once() {
    let home = scratch("held-sigint-329");
    let sock = home.join("held-329.sock");

    // #188: a fresh temp directory is NOT trusted, and the trust gate REFUSES a live session there
    // by design. Opt in the way a user does — record it with the config home pointed at THIS test's
    // scratch — so the real opt-in path is exercised and no real store is touched.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    // Deliberately a File redirect, not a pipe: this file has to survive an abrupt child death.
    // A pipe reader can lose the tail when the child dies mid-write; Rust's std::io::stderr() is
    // unbuffered, so the file carries whatever the child wrote before dying with no flush risk.
    // Do not "fix" this into a pipe.
    let err_path = home.join("child-stderr.txt");
    let err_file = std::fs::File::create(&err_path).expect("child stderr file");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-329",
            "--messaging-socket-path",
        ])
        .arg(&sock)
        // A base URL is required for the provider to resolve, but is never contacted: no stdin
        // frame is sent, so the held loop is still waiting when the signal arrives.
        .env("JACK_BASE_URL", "http://127.0.0.1:1")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack");

    // The marker is SOUND only because the session arms its signal cleanup BEFORE it binds
    // (`SessionPeer::paths` → `spawn_peer_cleanup`, then `bind`): "the socket exists" therefore
    // implies "SIGINT has an armed owner". While the arm followed the bind, this poll could win a
    // microsecond race, `sage_node`'s re-raise path took the signal, and the child died OF SIGINT
    // (wait status 2) instead of exiting 130 — p6809 `feature-live-transport` 105609. Do not
    // weaken this into a sleep.
    //
    // Anti-vacuity: the gate only means something once the inbox is actually bound. Poll the child
    // as well as the path — a session that exited without a bind is a different defect from one
    // that hung before binding, and a bare path timeout cannot tell them apart. The exit arm is
    // labelled "without an observed bind", not "before binding": these two polls cannot rule out a
    // bind that happened and was unlinked between 20 ms samples.
    let bind_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if sock.exists() {
            break;
        }
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!(
                "the held session exited ({status:?}) without an observed bind of {}; child stderr:\n{}",
                sock.display(),
                stderr_tail(&err_path)
            );
        }
        if Instant::now() >= bind_deadline {
            let _ = child.kill();
            panic!(
                "the held session never bound {} within 20s; child stderr:\n{}",
                sock.display(),
                stderr_tail(&err_path)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let pid = child.id();
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0, "kill(SIGINT) failed");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("the held session did not exit within 10s of SIGINT (a wait on the hung turn)");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    assert_eq!(
        status.code(),
        Some(130),
        "SIGINT must exit 130 after teardown, got {status:?}"
    );
    assert!(!sock.exists(), "the peer socket must be unlinked on SIGINT");
    let registry = home.join("sessions").join(format!("{pid}.json"));
    assert!(
        !registry.exists(),
        "the discovery entry {} must be removed on SIGINT",
        registry.display()
    );
}
