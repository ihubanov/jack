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

fn wait_for(path: &Path, deadline: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn sigint_on_a_held_session_unlinks_the_peer_socket_and_exits_130() {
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
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack");

    // Anti-vacuity: the gate only means something once the inbox is actually bound.
    assert!(
        wait_for(&sock, Duration::from_secs(20)),
        "the held session never bound {}",
        sock.display()
    );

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
