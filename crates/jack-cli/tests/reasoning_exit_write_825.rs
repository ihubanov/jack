//! #825 follow-up (1): a lesson is WRITTEN when a LIVE session ends with `^D`.
//!
//! The stage-5 write landed for the batch drivers (!2021) and, in the same change, at the live
//! host's tail — but the tail's `last_ending` was assigned ONLY by the success arm of the turn
//! loop, so the exits an operator actually uses dropped it and the write never ran. The measured
//! shape: a real lane session consulted 38 recovery choices, ended via `^D`, and left its lessons
//! directory untouched at three rows. This gate drives the shipped binary through a real pty to
//! that exact exit and asserts the row.
//!
//! ## The harness
//!
//! Copied from [`tui_pty.rs`](../tui_pty.rs), reduced to what one gate needs: `forkpty`, the exec
//! of the shipped binary, a byte reader, and a mock gateway. The carrier is deliberately crates /
//! `libc` only, like the original — a cargo dev-dependency added here would have to be justified
//! for one file.
//!
//! Run with `cargo test -p jack-cli --features tui --test reasoning_exit_write_825`.
//!
//! ## Why every arm needs its negative twin
//!
//! "A store file exists" does not show WHICH exit path wrote it, and a store left by a previous
//! run proves nothing either. Each arm therefore uses its own scratch home, and the same `^D` exit
//! with the switch OFF must leave no store at all — the shipped default and the byte-identity
//! guarantee.
#![cfg(all(feature = "tui", unix))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::raw::c_int;
// `OsStringExt::into_vec` is a trait method, so the trait must be in scope to build the envp.
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Text only the RECOVERY REWRITE call sends (`DomainPrompts::rewrite`). Present in the positive
/// arm's request log, absent from the negative twin's.
const REWRITE_MARKER: &str = "rewrite your COMPLETE set of lessons";

/// A `Read` of a path that is not there, so the call FAILS and the turn has something to recover
/// from.
const FAILING_READ: &str = "/nonexistent-825/absent.txt";

/// The lead's one tool round: a `Read` of a missing path.
fn failing_read_turn() -> String {
    let input = format!(
        "{{\"file_path\":{}}}",
        serde_json::to_string(FAILING_READ).unwrap()
    );
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"read-a\",\"name\":\"Read\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// A plain text turn, so the lead's turn settles on its own and the pane returns to the composer.
fn sse_text(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                break;
            }
        } else {
            break;
        }
    }
    buf
}

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A set the domain accepts strictly: one instruction, one declared kind from the closed four.
const REWRITE_REPLY: &str = r#"[{"when":"a call failed on the first ask","lesson":"PREFER retry: retry before changing approach","prefer":"retry","avoid":null}]"#;

/// Serve ONE failing tool round and then text forever: an interactive session has no `--max-turns`,
/// so a mock that kept failing would loop, and a mock that answered text at once would never reach
/// the recovery path. The rewrite call gets a valid set; anything else after the first turn is text.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().unwrap().push(body.clone());
                // Every ordinary turn is the FAILING tool round, and the run is capped (see the
                // `--max-turns 2` in `Session::start`), so it ends on a WALL rather than settling
                // cleanly. That distinction is the whole premise: the recovery trigger is
                // failed-only, so a clean, verified ending teaches nothing by design and the write
                // is skipped as `trigger-silent` (measured: `verified=true`, `write=trigger-silent`,
                // store empty). Answering the second turn with plain text was the bug — the run
                // completed and the rewrite was never asked for.
                let reply = if body.contains(REWRITE_MARKER) {
                    sse_text(REWRITE_REPLY)
                } else {
                    failing_read_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-reasoning-825-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// The store path the CLI writes for `home`, using the store's own injective file scheme.
fn store_path(home: &Path) -> PathBuf {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name");
    home.join("lessons")
        .join(format!("{project}~actor~recovery.lessons.jsonl"))
}

/// A forked interactive `jack`, driven through a pty. `master` is the pty; `pid` the child.
struct Session {
    master: c_int,
    pid: libc::pid_t,
    raw: Arc<Mutex<Vec<u8>>>,
}

impl Session {
    /// Fork the shipped `jack` (no `-p`) in `home` with a mock gateway, and start draining the pty
    /// into `raw`. The child does `exec` only — env and argv are built in the parent (#442).
    fn start(base_url: &str, home: &Path, reasoning: Option<&str>) -> Self {
        let mut overrides: Vec<(String, String)> = vec![
            ("TERM".into(), "xterm-256color".into()),
            ("JACK_BASE_URL".into(), base_url.into()),
            ("JACK_MODEL".into(), "stub-lead-825".into()),
            ("JACK_API_KEY".into(), "placeholder".into()),
            ("JACK_CONFIG_DIR".into(), home.display().to_string()),
            ("HOME".into(), home.display().to_string()),
            ("JACK_RETRY_WAIT_CAP_MS".into(), "1".into()),
            // No judge answers these stubs, so a fail-closed unproved turn must not block the
            // prompt. The run then ends `EndTurn` unverified, which is the F1/F2 wall.
            ("JACK_VERIFY_GATE".into(), "0".into()),
            ("JACK_THEME".into(), "dark".into()),
        ];
        if let Some(value) = reasoning {
            overrides.push(("JACK_REASONING_AGENT".into(), value.into()));
        }
        let merged: Vec<(std::ffi::OsString, std::ffi::OsString)> = overrides
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        let mut child_vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| !merged.iter().any(|(own, _)| own == k))
            .collect();
        child_vars.extend(merged);
        let envp: Vec<std::ffi::CString> = child_vars
            .into_iter()
            .map(|(k, v)| {
                let mut entry = k;
                entry.push("=");
                entry.push(v);
                std::ffi::CString::new(entry.into_vec()).expect("an env entry carries a NUL")
            })
            .collect();
        let mut envp_ptrs: Vec<*const std::os::raw::c_char> =
            envp.iter().map(|c| c.as_ptr()).collect();
        envp_ptrs.push(std::ptr::null());
        let argv: Vec<std::ffi::CString> = vec![
            std::ffi::CString::new("/bin/sh").unwrap(),
            std::ffi::CString::new("-c").unwrap(),
            // `cd` FIRST: `scratch_home` records trust for the home directory, and `forkpty`
            // otherwise leaves the child on the test runner's cwd (the crate dir), which is
            // untrusted — the run then blocks on the trust dialog, answers nothing, and every arm
            // fails on `request count 0`. Starting the child IN the trusted dir is what makes the
            // gate's premise true, and it also makes the store's project segment the home's.
            std::ffi::CString::new(format!(
                "cd '{}' && exec '{}' --permission-mode bypassPermissions --debug --max-turns 2",
                home.display(),
                env!("CARGO_BIN_EXE_jack")
            ))
            .unwrap(),
        ];
        let mut argv_ptrs: Vec<*const std::os::raw::c_char> =
            argv.iter().map(|c| c.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());

        let mut master: c_int = 0;
        let mut ws = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut ws as *mut libc::winsize,
            )
        };
        assert!(pid >= 0, "forkpty failed");
        if pid == 0 {
            // Post-fork: syscalls only — no allocation, no Rust lock (#442).
            unsafe {
                libc::execve(
                    argv_ptrs[0],
                    argv_ptrs.as_ptr() as *const *const std::os::raw::c_char,
                    envp_ptrs.as_ptr() as *const *const std::os::raw::c_char,
                );
                libc::_exit(127);
            }
        }

        let raw = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&raw);
        let read_fd = master;
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                let n = unsafe { libc::read(read_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
                if n <= 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&chunk[..n as usize]);
            }
        });
        Self { master, pid, raw }
    }

    fn send(&self, bytes: &[u8]) {
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(self.master, bytes[off..].as_ptr().cast(), bytes.len() - off)
            };
            if n <= 0 {
                break;
            }
            off += n as usize;
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).to_string()
    }

    /// Whether the session's input LOOP is live, as opposed to a painted composer (#653).
    ///
    /// The boot paints the `❯` glyph and echoes typed bytes long before the main loop starts
    /// SELECTING, so neither the glyph nor the echo is proof: text typed in that window is dropped,
    /// and a `\r` sent there never starts a turn (measured here as `request count 0` with the
    /// prompt left sitting in the composer). The idle key-hint row (`^D exit`) is only drawn once
    /// the composer is armed, and the product's `starting…` status row is only present before
    /// that — so readiness is "a hint row rendered AFTER the last boot row", compared by position
    /// in the byte stream rather than by presence, because the buffer keeps every past frame.
    fn input_live(&self) -> bool {
        let text = self.text();
        match (text.rfind("^D exit"), text.rfind("starting…")) {
            (Some(hint), Some(boot)) => hint > boot,
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// Wait up to `secs` for `pred` over the pty bytes.
    fn wait_until<F: FnMut(&str) -> bool>(&self, secs: u64, mut pred: F) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if pred(&self.text()) {
                return true;
            }
            if Instant::now() >= deadline {
                return pred(&self.text());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Wait for the child to exit, reaping it, and return its status.
    fn wait_exit(&self, secs: u64) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let mut status = 0;
            let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if r == self.pid {
                return Some(if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    -1
                });
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
    }
}

/// Drive one interactive session to a `^D` exit, and return the request bodies it made.
///
/// The `^D` is pressed only after the turn's reply has rendered, so the exit lands on the IDLE
/// composer — the arm the supervisor's report takes. A `^D` that arrives mid-turn also reaches the
/// write (it breaks the turn arm), but the idle one is what the defect measured.
fn drive_to_ctrl_d(home: &Path, reasoning: Option<&str>) -> Vec<String> {
    let (base_url, bodies) = serve();
    let sess = Session::start(&base_url, home, reasoning);

    // Readiness on this surface is a boot race, and two different things get thrown away by it: the
    // typed bytes (queued in the tty's canonical buffer, then discarded when the TUI switches the
    // pty to raw mode) and the `\r` itself. Waiting on a painted frame does not settle it — the
    // `❯` glyph, the hints row and even echoed text all exist on frames painted before the reader
    // selects, so a match on them can fire while the very next `\r` is still being discarded.
    //
    // So PROVE it against ground truth the mock already provides: type and submit, and repeat until
    // the gateway actually sees a request. One loop covers both hazards because a round whose text
    // was flushed simply types it again, and a round whose `\r` was swallowed is submitted again.
    // The cost is that a partial or duplicated prompt can survive into the composer — harmless,
    // since the mock keys off the rewrite marker and turn order, not the prompt text.
    let _ = sess.wait_until(45, |_| sess.input_live());
    let prompt = "825: recover from a failed read";
    let mut asked = false;
    for _ in 0..20 {
        sess.send(prompt.as_bytes());
        sess.send(b"\r");
        for _ in 0..10 {
            if !bodies.lock().unwrap().is_empty() {
                asked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if asked {
            break;
        }
    }
    assert!(
        asked,
        "the submitted prompt never reached the gateway; bytes:\n{}",
        sess.text()
    );

    // The turn now ends on a WALL (capped at two failing rounds), and a walling turn carries no
    // reply text, so the settle signal is not a marker on screen: it is the second request having
    // been made, then the idle key hints, which the driver paints only after `TurnSettled`.
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && bodies.lock().unwrap().len() < 2 {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        bodies.lock().unwrap().len() >= 2,
        "the run never spent its second (wall) round; request count {}. bytes:\n{}",
        bodies.lock().unwrap().len(),
        sess.text()
    );
    assert!(
        sess.wait_until(30, |t| t.contains("^D exit")),
        "the session never returned to the idle composer; bytes:\n{}",
        sess.text()
    );

    // The operator's exit key, `^D`, on the empty composer (§9.5). It must not be swallowed.
    sess.send(&[0x04]);
    assert!(
        sess.wait_exit(30).is_some(),
        "^D did not end the session; bytes:\n{}",
        sess.text()
    );
    let rows = bodies.lock().unwrap().clone();
    rows
}

fn has_marker(rows: &[String], marker: &str) -> bool {
    rows.iter().any(|row| row.contains(marker))
}

/// THE DEFECT: a session that failed a task and ended with `^D` leaves a lesson row.
///
/// Before the fix the `^D` exit left `last_ending` at `None` and the tail's write was skipped, so
/// the store never appeared — the pre-fix failure this gate is the proof for.
#[test]
fn a_ctrl_d_exit_writes_a_lesson_row() {
    let home = scratch_home("ctrl-d-writes");
    let rows = drive_to_ctrl_d(&home, Some("1"));

    // The run really reached the recovery path: the rewrite is requested only after a failed,
    // unproved turn, so a green here cannot come from a session that never failed.
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the run failed a call with the switch on, so the rewrite must have been spent. \
         requests made: {}",
        rows.len()
    );

    let path = store_path(&home);
    let body = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "the ^D exit wrote no lesson store at {path:?}: {err} — the session end must be a \
             lesson write"
        )
    });
    assert!(
        body.contains("\"record\":\"generation\"") || body.contains("\"record\": \"generation\""),
        "the write must number a generation. store: {body}"
    );
    assert!(
        body.contains("\"record\":\"pointer\"") || body.contains("\"record\": \"pointer\""),
        "a generation with no pointer is invisible to every later run. store: {body}"
    );
}

/// THE NEGATIVE TWIN: the same `^D` exit with the switch OFF writes nothing at all.
///
/// This is the shipped default. Asserted on the absence of the store FILE, because an ordinary
/// launch must not create the directory, read the pointer or spend a rewrite.
#[test]
fn a_ctrl_d_exit_with_the_switch_off_writes_no_store() {
    let home = scratch_home("ctrl-d-off");
    let rows = drive_to_ctrl_d(&home, None);
    assert!(
        !has_marker(&rows, REWRITE_MARKER),
        "with the switch off no rewrite may be spent. requests made: {}",
        rows.len()
    );
    assert!(
        !store_path(&home).exists(),
        "an ordinary launch must not create a lesson store at all"
    );
}
