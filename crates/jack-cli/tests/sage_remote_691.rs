//! #691: the opt-in REMOTE managed SAGE node, measured through the shipped binary.
//!
//! The brief's acceptance set, one test each:
//!
//! * **a pinned remote passes** — the node holds the pinned key, so it is admitted and its board is
//!   read. Proof is the remote's own row reaching `<config-home>/tasks/` and the rendered output:
//!   a `Broken`/`Staging` fallback would render an EMPTY board, so a non-empty render cannot be
//!   produced without the remote answering.
//! * **an unpinned node is refused** — no pin record, `JACK_SAGE_URL` set: refused and named.
//! * **a wrong key is refused** — a pin for a different key than the node presents: refused, NAMING
//!   both keys so the operator can see the mismatch.
//! * **a replay is refused** — a captured handshake flight served back cannot satisfy a fresh
//!   exchange, even though every byte of it is genuine.
//! * **the default stays local-only** — a pin alone does NOT point Jack at the node: with
//!   `JACK_SAGE_URL` unset the pinned address is never dialled, and the local board still answers.
//!
//! Every test runs the REAL `jack` binary against a scratch `HOME`/`JACK_CONFIG_DIR` and a
//! loopback stub holding a throwaway keypair (`jack_sage::testkit`), so nothing here touches a host
//! node or the operator's brain.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A scratch config home, unique per test.
fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack-691-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch home");
    std::fs::canonicalize(&dir).expect("canonical scratch home")
}

/// Run the shipped binary with a clean environment: a developer's or CI's own `JACK_SAGE_URL`,
/// `SAGE_AGENT_KEY` or live node must never become the subject of these tests.
fn jack(home: &Path, url: Option<&str>, bin: &str) -> Output {
    jack_with_env(home, url, bin, &[])
}

/// [`jack`] with extra environment, for tests that must control the LOCAL node lifecycle.
fn jack_with_env(home: &Path, url: Option<&str>, bin: &str, extra: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("JACK_CONFIG_DIR", home)
        // No real node: these tests are about the REMOTE path, and `ensure()` must not start one.
        .env("JACK_SAGE_BIN", bin)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(url) = url {
        cmd.env("JACK_SAGE_URL", url);
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.output().expect("run jack --dump-tasks")
}

/// Pin `url` the way `jack sage remote add --yes` does: taken from the LIVE handshake.
fn pin_live(home: &Path, url: &str) -> String {
    let pin = jack_sage::remote::probe(url).expect("the stub completes a handshake");
    jack_sage::remote::write_pin(home, &pin).expect("write the pin record");
    pin.pin_sha256
}

/// One board row carrying a marker, so the render proves WHICH node answered.
const MARKER: &str = "remote-board-marker-691";

fn board() -> String {
    format!(
        r#"{{"returned":1,"total":1,"tasks":[{{"memory_id":"m-691","task_status":"open","content":"{MARKER}","domain_tag":"demo"}}]}}"#
    )
}

#[test]
fn a_pinned_remote_node_passes() {
    let home = scratch("pinned");
    let (port, _server) = jack_sage::testkit::serve_tls_http(&board()).expect("bind the TLS stub");
    let url = format!("https://127.0.0.1:{port}");
    // Provisioning is the operator's act, and it reads the key off a LIVE handshake.
    let pinned = pin_live(&home, &url);

    let out = jack(&home, Some(&url), "/bin/false");

    assert!(
        out.status.success(),
        "a pinned remote must be admitted; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("refusing remote SAGE node"),
        "the pinned node must not be refused; stderr: {stderr}"
    );
    // The remote's own row is what renders. An empty board means nobody was read, and the local
    // fallback could produce that -- so this line is the non-vacuity control for the whole test.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(MARKER),
        "the pinned node's row must reach the board; stdout: {stdout}"
    );
    assert_eq!(pinned.len(), 64, "the pin is a sha256 in hex");
}

#[test]
fn an_unpinned_remote_is_refused() {
    let home = scratch("unpinned");
    let (port, _server) = jack_sage::testkit::serve_tls_http(&board()).expect("bind the TLS stub");
    let url = format!("https://127.0.0.1:{port}");

    // No pin record at all: the operator never opted in.
    let out = jack(&home, Some(&url), "/bin/false");

    assert_eq!(
        out.status.code(),
        Some(2),
        "a refused node must fail loudly"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no pinned node identity is recorded"),
        "the refusal must name the missing pin; stderr: {stderr}"
    );
    assert!(
        stderr.contains("jack sage remote add"),
        "the refusal must name the remedy; stderr: {stderr}"
    );
}

#[test]
fn a_wrong_key_is_refused() {
    let home = scratch("wrongkey");
    let (port, _server) = jack_sage::testkit::serve_tls_http(&board()).expect("bind the TLS stub");
    let url = format!("https://127.0.0.1:{port}");
    // Pin a key the node does NOT hold: a different node at the same address, or a re-key.
    let pinned = pin_live(&home, &url);
    let wrong = if pinned != jack_sage::testkit::FIXTURE_PIN {
        jack_sage::testkit::FIXTURE_PIN.to_string()
    } else {
        // Never equal to the presented key: flip the last nibble.
        format!("{}0", &pinned[..63])
    };
    let mut record = jack_sage::remote::probe(&url).expect("probe");
    record.pin_sha256 = wrong.clone();
    jack_sage::remote::write_pin(&home, &record).expect("write the wrong pin");

    let out = jack(&home, Some(&url), "/bin/false");

    assert_eq!(out.status.code(), Some(2), "a wrong key must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("it presented key"),
        "the refusal must show what the node presented; stderr: {stderr}"
    );
    assert!(
        stderr.contains(&wrong),
        "the refusal must name the key that was pinned; stderr: {stderr}"
    );
}

#[test]
fn a_replay_is_refused() {
    let home = scratch("replay");
    // Capture a genuine handshake flight, then serve those exact bytes to a NEW connection.
    let flight = jack_sage::testkit::capture_server_flight().expect("capture a handshake");
    assert!(!flight.is_empty(), "the capture must actually record bytes");
    let (port, _server) = jack_sage::testkit::serve_replaying(flight).expect("bind the replayer");
    let url = format!("https://127.0.0.1:{port}");
    // Pin the key those genuine bytes carry: identity is right, freshness is not.
    let record = jack_sage::remote::RemotePin {
        url: url.clone(),
        pin_sha256: jack_sage::testkit::FIXTURE_PIN.to_string(),
        spki_der_hex: String::new(),
        added_at: 0,
    };
    jack_sage::remote::write_pin(&home, &record).expect("write the pin record");

    let out = jack(&home, Some(&url), "/bin/false");

    assert_eq!(out.status.code(), Some(2), "a replay must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("replayed back") || stderr.contains("could not complete a fresh handshake"),
        "the refusal must name the replay, not plain unreachability; stderr: {stderr}"
    );
}

#[test]
fn the_pin_alone_does_not_point_jack_at_the_node() {
    let home = scratch("localdefault");
    // A listener that only COUNTS: if anything dials the pinned address, the count is not zero.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind counter");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_for_thread = Arc::clone(&seen);
    let counter = std::thread::spawn(move || {
        // Bounded, so a silent run still ends: long enough for the child to have dialled it.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((_sock, _)) => {
                    seen_for_thread.fetch_add(1, Ordering::SeqCst);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return,
            }
        }
    });
    // A pin IS recorded, for this very address.
    let url = format!("https://127.0.0.1:{port}");
    let record = jack_sage::remote::RemotePin {
        url: url.clone(),
        pin_sha256: jack_sage::testkit::FIXTURE_PIN.to_string(),
        spki_der_hex: String::new(),
        added_at: 0,
    };
    jack_sage::remote::write_pin(&home, &record).expect("write the pin record");

    // JACK_SAGE_URL is deliberately UNSET: the pin alone is not the opt-in. The memory switch is
    // OFF only so the LOCAL managed node is not spawned in this test (CI must not start `sage-gui`);
    // the question asked here -- does a bare pin dial the address -- is unaffected.
    let out = jack_with_env(&home, None, "/bin/false", &[("JACK_MEMORY", "off")]);
    counter.join().expect("counter thread");

    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "a pin must not point Jack at the node: the opt-in is the pin AND JACK_SAGE_URL"
    );
    // The answer came from the LOCAL board, not from the pinned remote: the run SUCCEEDS and
    // renders Jack's own (empty) board, and nothing is refused as a remote node because nothing
    // was named as one. Read together with `a_pinned_remote_node_passes` — there the SAME pin plus
    // `JACK_SAGE_URL` does dial and admit — so the two differ only in the opt-in switch, which is
    // exactly the claim under test.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "the LOCAL board answers, so the run succeeds; stdout: {stdout} stderr: {stderr}"
    );
    assert!(
        stdout.contains("Task board"),
        "the local board must render; stdout: {stdout}"
    );
    assert!(
        !stdout.contains(MARKER),
        "the remote's row must NOT appear: nothing dialled the pinned address; stdout: {stdout}"
    );
    assert!(
        !stderr.contains("refusing remote SAGE node"),
        "nothing was named as a remote node, so nothing may be refused as one; stderr: {stderr}"
    );
}
