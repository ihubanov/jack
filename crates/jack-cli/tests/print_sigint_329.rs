//! #329: a plain `-p` run owns its own stop, and a stuck `-p` run cannot hang forever.
//!
//! Three defects, three assertions:
//!
//!   * Ctrl-C on `-p` — before this arm the process-wide `sage_node` watcher caught SIGINT, detached
//!     only the SAGE node and RE-RAISED, so the run died OF the signal: the shell-child teardown
//!     after `block_on` never ran, and no named failure was ever reported. Now the run returns,
//!     names the interruption and exits **130**.
//!   * `--timeout` — the opt-in wall-clock bound. Absent it is unarmed (R5 unchanged); set, a run
//!     whose transport never answers exits non-zero and NAMES the bound. A deadline is a failure,
//!     never an empty-but-successful answer.
//!   * the debug-log directory — a `create_dir_all` that failed was swallowed, so every later write
//!     failed with a bare ENOENT and no cause. The run still proceeds (a sink is diagnostics), but
//!     it says why.
//!
//! No gateway is needed: each test points `JACK_BASE_URL` at a loopback stub. The stub ACCEPTS the
//! request and then never answers, which is exactly the transport state the stop has to interrupt,
//! and it reports back that a request arrived — so the signal is never sent into startup.
#![cfg(unix)]
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn scratch(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Record trust the way a user does (#188), so the real opt-in path is exercised and no real store
/// is touched.
fn trusted_home(label: &str) -> PathBuf {
    let home = scratch(label);
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// Serve a gateway that accepts a request and NEVER answers.
///
/// Holding the socket open is the point: the run is parked waiting for response headers, which is
/// the state only the run's own cancel token can interrupt. The returned flag flips once a request
/// has actually ARRIVED, so a test can signal a run that is provably in flight rather than one still
/// starting up.
fn serve_silent_gateway() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent gateway");
    let addr = listener.local_addr().expect("silent gateway addr");
    let arrived = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&arrived);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).unwrap_or(0);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. This gateway NEVER answers, and `arrived` is what the test
                // waits on before sending the signal, so a judge request must not set it: doing
                // so would fire the signal while the session was still in judge, not in the model
                // request the test exists to interrupt. Answer it and do not touch `arrived`.
                if n > 0 && common::is_judge_request(&String::from_utf8_lossy(&buf[..n])) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if n > 0 {
                    seen.store(true, Ordering::SeqCst);
                }
                // Never answer, never close: park with the socket held.
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            });
        }
    });
    (format!("http://{addr}"), arrived)
}

/// Spawn a `-p` run against `base_url`, with stderr going to a FILE.
///
/// A file, not a pipe: the child can die abruptly and a pipe reader would lose the tail — and the
/// tail is the evidence these tests are graded on.
fn spawn_print_run(home: &Path, base_url: &str, extra: &[&str]) -> (Child, PathBuf) {
    let err_path = home.join("child-stderr.txt");
    let err_file = std::fs::File::create(&err_path).expect("child stderr file");
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command.args([
        "--print",
        "say hello",
        "--permission-mode",
        "bypassPermissions",
        "--model",
        "stub-329",
    ]);
    command.args(extra);
    let child = command
        .env("JACK_BASE_URL", base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack --print");
    (child, err_path)
}

fn stderr_of(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Wait for the child to exit, or kill it and fail: a run that outlives the deadline is the very
/// hang this ticket was opened with, so the test must not wait indefinitely either.
fn wait_for_exit(child: &mut Child, within: Duration, what: &str, err_path: &Path) -> i32 {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status.code().unwrap_or_else(|| {
                panic!(
                    "{what}: the run died OF a signal instead of exiting with a code ({status:?}); \
                     child stderr:\n{}",
                    stderr_of(err_path)
                )
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "{what}: the run did not exit within {within:?} — it hung; child stderr:\n{}",
                stderr_of(err_path)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn sigint_on_a_print_run_stops_it_and_exits_130() {
    // Two iterations: the token trip and the transport's abort are separate tasks, so one pass
    // proves less than two independent ones.
    for _ in 0..2 {
        let home = trusted_home("print-sigint-329");
        let (base_url, arrived) = serve_silent_gateway();
        let (mut child, err_path) = spawn_print_run(&home, &base_url, &[]);

        // Anti-vacuity: signal a run that has ACTUALLY reached the wire. Signalling during startup
        // would test the old racy path, not this arm.
        let arrived_deadline = Instant::now() + Duration::from_secs(20);
        while !arrived.load(Ordering::SeqCst) {
            if let Some(status) = child.try_wait().expect("try_wait") {
                panic!(
                    "the run exited ({status:?}) before it ever contacted the gateway; \
                     child stderr:\n{}",
                    stderr_of(&err_path)
                );
            }
            if Instant::now() >= arrived_deadline {
                let _ = child.kill();
                panic!(
                    "the run never contacted the gateway within 20s; child stderr:\n{}",
                    stderr_of(&err_path)
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
        assert_eq!(rc, 0, "kill(SIGINT) failed");

        let code = wait_for_exit(&mut child, Duration::from_secs(20), "SIGINT", &err_path);
        assert_eq!(
            code,
            130,
            "Ctrl-C must exit 130, got {code}; child stderr:\n{}",
            stderr_of(&err_path)
        );
        // The named failure is the half that a bare signal death cannot give a driven caller. It
        // also proves the run RETURNED (its own exit path) rather than dying OF the signal.
        assert!(
            stderr_of(&err_path).contains("interrupted"),
            "the interruption must be named on stderr, got:\n{}",
            stderr_of(&err_path)
        );
    }
}

#[test]
fn timeout_on_a_print_run_bounded_and_named() {
    let home = trusted_home("print-timeout-329");
    let (base_url, arrived) = serve_silent_gateway();
    let (mut child, err_path) = spawn_print_run(&home, &base_url, &["--timeout", "1"]);

    let code = wait_for_exit(&mut child, Duration::from_secs(40), "--timeout", &err_path);
    assert!(
        arrived.load(Ordering::SeqCst),
        "the run never reached the wire"
    );
    // Not 0: an elapsed deadline is a failure. The run produced no answer, so letting the ordinary
    // verdict judge the truncated transcript would let an empty turn read as success.
    assert_ne!(
        code,
        0,
        "a --timeout stop must not exit 0; child stderr:\n{}",
        stderr_of(&err_path)
    );
    assert!(
        stderr_of(&err_path).contains("--timeout bound"),
        "the bound must be named on stderr, got:\n{}",
        stderr_of(&err_path)
    );
}

#[test]
fn no_timeout_flag_leaves_the_run_unbounded() {
    // The companion of the test above, and the half that keeps R5 honest: absent the flag NOTHING
    // is armed, so a run waiting on the wire is still waiting well past the point a set bound would
    // have fired. Without this, a defect that always armed a bound would pass the timeout test.
    let home = trusted_home("print-no-timeout-329");
    let (base_url, arrived) = serve_silent_gateway();
    let (mut child, err_path) = spawn_print_run(&home, &base_url, &[]);

    let deadline = Instant::now() + Duration::from_secs(20);
    while !arrived.load(Ordering::SeqCst) {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "the run never reached the wire within 20s; child stderr:\n{}",
                stderr_of(&err_path)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Comfortably longer than the 1 s bound the sibling test proves is honoured.
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "without --timeout the run must still be waiting; it exited early with stderr:\n{}",
        stderr_of(&err_path)
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_debug_directory_that_cannot_be_created_is_reported() {
    let home = trusted_home("print-debug-dir-329");
    // `debug` is a regular FILE, so `create_dir_all(<home>/debug)` must fail: the sink's parent
    // cannot exist. Before #329 that error was discarded and the run carried on with a bare ENOENT
    // on every later write.
    std::fs::write(home.join("debug"), b"not a directory").expect("plant the file");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        // `--dump-effort` ends the run early, so this needs no gateway and no turn: the startup
        // path under test (the sink's parent) runs first.
        .args(["--debug", "--dump-effort"])
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .output()
        .expect("run jack --debug --dump-effort");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("could not create the debug-log directory"),
        "the cause must reach the user, got:\n{stderr}"
    );
}
