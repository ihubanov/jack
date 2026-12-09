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

/// The `sun_path` size `bind` rejects at, the NUL included — macOS carries 104 and Linux 108, so
/// the tighter number is the only safe one to measure against.
const SUN_PATH: usize = 104;

/// The socket's file name, split out so [`the_socket_path_fits_the_sun_path_budget`] measures the
/// real format rather than a stale copy of it. Keep it short: `sun_path` is the whole budget.
fn sock_name(pid: u32, seq: u64) -> String {
    format!("j329-{pid}-{seq}.sock")
}

/// A peer-inbox socket path with headroom under `sun_path`, straight off `$TMPDIR`.
///
/// The harness socket and the product's inbox are the SAME socket: `--messaging-socket-path`
/// reaches `SessionPeer::paths`, which uses the argument **verbatim in place of the per-uid
/// default**, and `PeerInbox::bind` binds exactly that node. So the flag is the only route to the
/// overrun — the product default (`<socket-dir>/<pid>.sock`, i.e. `/tmp/jack-<uid>/<pid>.sock`) is
/// short by construction, at 25 bytes for a 10-digit uid.
///
/// The `#777: scratch path … is too long for a unix socket; shortening it` line in the failing
/// child's stderr is a DIFFERENT path: it names the session **scratch** tree
/// (`crates/jack-core/src/scratch.rs::resolve`), which the product already shortens and which the
/// peer inbox never consults. Its presence in that log is incidental to this red, not its cause.
/// A `--messaging-socket-path` is separately documented as taken and NOT validated
/// (`docs/provenance/core/168-s6-flags.md`, twice), so the harness owns it here — the same
/// conclusion, for the same reason, as the sibling held arms (`deadline_steer_606_held.rs`,
/// `think_budget_661.rs`, `repeat_nudge_680.rs`). The budget test below pins both halves.
///
/// What it was: `home.join("held-329.sock")`, `home` being the per-run
/// `jack-held-sigint-329-<pid>-<nanos>` scratch dir. That fits under a short `/tmp`, but a CI
/// runner's `TMPDIR` is deep, so the measured path (115 bytes, home shortened to `/home/u` here)
/// `/home/u/Documents/gh-runner/jack-internal/tmp/jack-held-sigint-329-1874337-1796549436014597578/held-329.sock`
/// overruns `SUN_LEN`. The child died before its first bind with
/// `error: peer inbox: path must be shorter than SUN_LEN`, and the run reddened on the "exited
/// without an observed bind" arm — a harness failure wearing a product failure's clothes.
///
/// Deliberately NOT `/tmp`, unlike `cli.rs`/`tui_pty.rs`: the rest of this test's tree already lives
/// under `$TMPDIR`, and one root keeps a run's debris in one place. [`sock_name`] is what makes
/// that safe, and the process-wide counter keeps each of the sixteen iterations on its own node.
fn sock_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    sock_path_under(
        &std::env::temp_dir(),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    )
}

/// [`sock_path`] decomposed, so the budget test can measure this host's real root AND the worst
/// ids a run can produce.
fn sock_path_under(root: &Path, pid: u32, seq: u64) -> PathBuf {
    root.join(sock_name(pid, seq))
}

/// The regression guard for [`sock_path`] — and the evidence for which layer owns the fix.
///
/// Two claims, both at the WORST numbers a run can produce (a 10-digit pid, a 20-digit counter):
/// the harness path must fit under THIS host's root, and the product's own default inbox must fit
/// unaided. The second is what makes this a harness defect rather than a missing shortening in
/// `PeerInbox::bind`. Unscoped: it forks nothing.
#[test]
fn the_socket_path_fits_the_sun_path_budget() {
    let path = sock_path_under(&std::env::temp_dir(), u32::MAX, u64::MAX);
    let len = path.to_string_lossy().len();
    assert!(
        len < SUN_PATH,
        "a peer inbox must stay under the {SUN_PATH}-byte sun_path limit, but this shape is {len} \
         bytes under {} — a --messaging-socket-path is taken as given, so an over-long one kills \
         the child before its first bind: {}",
        std::env::temp_dir().display(),
        path.display()
    );

    // The product default the flag overrides, so the harness shape cannot creep back toward a path
    // the product would have shortened by itself.
    let default = Path::new("/tmp")
        .join("jack-4294967295")
        .join(format!("{}.sock", u32::MAX));
    let len = default.to_string_lossy().len();
    assert!(
        len < SUN_PATH,
        "the product's default inbox {} is {len} bytes and must fit {SUN_PATH}",
        default.display()
    );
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
    // Not inside `home`: see [`sock_path`] for the sun_path budget.
    let sock = sock_path();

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
    // as well as the paths — a session that exited without a bind is a different defect from one
    // that hung before binding, and a bare path timeout cannot tell them apart. The exit arm is
    // labelled "without an observed bind", not "before binding": these polls cannot rule out a
    // bind that happened and was unlinked between 20 ms samples.
    //
    // #329: the socket is bound BEFORE the discovery entry is written — `bind` opens the inbox
    // (`PeerInbox::bind`), then publishes `sessions/<pid>.json` (`write_entry`). Waiting on the
    // socket alone leaves a window: a SIGINT in it runs cleanup's `remove_file(<pid>.json)`
    // against a path nobody has written yet (ENOENT, swallowed), `bind` then publishes the entry,
    // and the child exits 130 with the socket gone and the entry orphaned — every assertion below
    // but the last passes on a clean tree. That is p8366 `msrv-floor` job 158916 on a tree the
    // gate itself calls correct.
    // Wait for the ENTRY TOO: `write_entry` truncates then writes, so a body that parses with THIS
    // child's pid is past the last byte `bind` ever writes, and from there only `cleanup` can
    // remove it — and `cleanup` runs on the signal below, after this loop.
    let pid = child.id();
    let registry = home.join("sessions").join(format!("{pid}.json"));
    let bind_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if sock.exists() && entry_published(&registry, pid) {
            break;
        }
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!(
                "the held session exited ({status:?}) without an observed bind of {} and entry \
                 {}; child stderr:\n{}",
                sock.display(),
                registry.display(),
                stderr_tail(&err_path)
            );
        }
        if Instant::now() >= bind_deadline {
            let _ = child.kill();
            panic!(
                "the held session never bound {} and published {} within 20s; child stderr:\n{}",
                sock.display(),
                registry.display(),
                stderr_tail(&err_path)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }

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
    assert!(
        !registry.exists(),
        "the discovery entry {} must be removed on SIGINT",
        registry.display()
    );
}

/// Whether the child has finished publishing its discovery entry (#329, msrv-floor 158916).
///
/// Existence is not completeness — `write_entry` truncates then writes — so the body must parse
/// AND carry this child's pid: only then is the write that created it complete, and no later
/// write can recreate the path after cleanup removes it.
fn entry_published(path: &Path, pid: u32) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
        .is_some_and(|entry| entry["pid"].as_u64() == Some(u64::from(pid)))
}
