//! Held-session acceptance (issue #96): the `jack` binary driven as a long-lived
//! `--print --input-format stream-json --output-format stream-json` session.
//!
//! Asserts the observed reference contract: newline-delimited `stream-json` user turns on
//! stdin, one `system`/`init` → `assistant` → `result` frame group per turn on stdout, a
//! stable session id, and a clean `exit 0` on stdin EOF — across **two** turns.
//!
//! #856: the stdin reader TOLERATES a line it cannot answer. A plain-text line (what
//! `herdr pane send-text` and `herdr-web`'s `/api/reply` both write) used to end the session with
//! `expects one JSON object per line` and `exit 1`; it is now reported exactly once — one stderr
//! line and one `error` stream event carrying `code: "stdin_skipped"` — and skipped, and the next
//! valid frame still runs its turn. A clean session stays byte-identical, because a skip writes
//! nothing when there is nothing to skip.
//!
//! The provider is a local mock gateway (`TcpListener`) that replays the captured
//! `sse-text-turn.sse` fixture on every request, so this runs in CI without egress. The live
//! HTTP transport is feature-gated, so the whole file compiles out of the default build.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

const TEXT_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

/// Serve the captured SSE text turn on every connection until the test process exits.
/// Returns the `http://host:port` base URL. A real TCP round-trip — no external egress.
fn serve_text_turns() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                TEXT_TURN.len(),
                TEXT_TURN
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

fn user_line(text: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] },
    })
    .to_string()
}

/// The test's scratch config home, removed when the test ends — on the panic path too, so a
/// failing or killed test leaves nothing behind (#644: nothing of ours accumulates on the root
/// disk). `Deref`/`AsRef` keep the call sites reading as a plain path, including the
/// `Command::env`/`current_dir` arguments, which take `&home` and so need the real `AsRef` impls
/// rather than auto-deref.
struct ScratchHome(std::path::PathBuf);

impl std::ops::Deref for ScratchHome {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::path::Path> for ScratchHome {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for ScratchHome {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A scratch config home unique to THIS test fn.
///
/// `process::id()` alone is not enough: libtest runs a file's test fns as threads of one process,
/// so a pid-only name would have two live sessions share (and drop) one home. The caller passes
/// its own name.
fn scratch_home(test: &str) -> ScratchHome {
    let dir = std::env::temp_dir().join(format!("jack-held-test-{}-{test}", std::process::id()));
    let home = ScratchHome(dir);
    std::fs::create_dir_all(&home).expect("scratch home");
    home
}

/// Run one held session to EOF over the given raw stdin lines, and hand back what it said.
///
/// `lines` are written VERBATIM — the caller supplies its own newlines, because the whole point of
/// the #856 rows is a line with no JSON in it at all. The home is created, trusted (the real
/// opt-in path, since a fresh temp dir is not trusted by design, #188), used and dropped here.
fn run_held_with_stdin(test: &str, lines: &[&str]) -> (String, String, bool) {
    let base_url = serve_text_turns();
    let home = scratch_home(test);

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
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "99999999-9999-4999-8999-999999999999",
            "--model",
            "nvidia/DeepSeek-V4.1-Flash-NVFP4",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for line in lines {
            stdin.write_all(line.as_bytes()).unwrap();
        }
    }
    drop(child.stdin.take());

    let out = child.wait_with_output().expect("wait for jack");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

/// The count of a substring in a text — the shape a "reported exactly once" claim is made in.
fn count_of(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn held_session_runs_two_stdin_turns_and_emits_stream_json() {
    let base_url = serve_text_turns();
    let home = scratch_home("two-turns");

    // #188: a fresh temp directory is NOT trusted, and the trust gate REFUSES a live session there
    // by design. OPT IN the way a user does — record it with the config home pointed at THIS test's
    // scratch — so the real opt-in path is exercised and no real store is touched. There is no
    // test-only bypass: the shipped binary is driven exactly as a user drives it.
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
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "99999999-9999-4999-8999-999999999999",
            "--model",
            "nvidia/DeepSeek-V4.1-Flash-NVFP4",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        // Newline-delimited: one JSON object per line, exactly as the gate writes them.
        stdin
            .write_all(format!("{}\n", user_line("say ALPHA")).as_bytes())
            .unwrap();
        stdin
            .write_all(format!("{}\n", user_line("say BETA")).as_bytes())
            .unwrap();
    }
    drop(child.stdin.take());

    let out = child.wait_with_output().expect("wait for jack");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "jack exited {:?}\nstderr: {stderr}",
        out.status
    );

    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    let results: Vec<serde_json::Value> = lines
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|v: &serde_json::Value| v["type"] == "result")
        .collect();
    assert_eq!(results.len(), 2, "one result frame per turn:\n{stdout}");

    // Both turns belong to the same held session.
    let sid = &results[0]["session_id"];
    assert_eq!(
        sid, &results[1]["session_id"],
        "session id stable across turns"
    );

    // Each turn's frame group leads with system/init and carries an assistant frame.
    let inits = lines
        .iter()
        .filter(|l| l.contains("\"subtype\":\"init\""))
        .count();
    let assistants = lines
        .iter()
        .filter(|l| l.contains("\"type\":\"assistant\""))
        .count();
    assert_eq!(inits, 2, "system/init leads every turn:\n{stdout}");
    assert_eq!(assistants, 2, "one assistant frame per turn:\n{stdout}");

    // #856 pin: nothing was skipped on a clean run, so the tolerance writes NOTHING. Without this
    // the suite would still pass if the skip path fired on every line.
    assert_eq!(
        count_of(&stdout, "\"type\":\"error\""),
        0,
        "a clean session emits no skip event:\n{stdout}"
    );
    assert_eq!(
        count_of(&stderr, "expects "),
        0,
        "a clean session reports nothing on stderr:\n{stderr}"
    );

    // `home` is removed by its guard's `Drop` — on the panic path too, which the explicit call
    // this replaces did not cover.
}

/// #856, the issue's own reproduction: `hello` — not JSON at all — then a valid user frame.
///
/// Before the fix the session died on the bare word: stderr carried
/// `error: --input-format stream-json expects one JSON object per line: expected value at line 1
/// column 1` and the process exited 1, so the valid frame behind it never ran. The three claims
/// here map one-to-one onto the issue's ask — survives, reported ONCE, answers the valid frame:
///
/// * exit success, and the `result` for `say ALPHA` present (the session survived and answered);
/// * the stderr report appears exactly once (not once per loop entry, not echoed per turn);
/// * the `error` event appears exactly once on the stream, with its `code` — so a MACHINE
///   consumer, which has no stderr, is told the same single time. `input` names the line, so the
///   report is actionable rather than merely true.
#[test]
fn held_session_skips_a_non_json_stdin_line_and_carries_on() {
    let user = user_line("say ALPHA");
    let (stdout, stderr, success) =
        run_held_with_stdin("skip-plain-text", &["hello\n", &format!("{user}\n")]);

    assert!(
        success,
        "a plain-text line must not end the session\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Reported once on stderr — the human half.
    assert_eq!(
        count_of(&stderr, "expects one JSON object per line"),
        1,
        "the skip is reported exactly once on stderr:\n{stderr}"
    );

    // …and once on the stream, with a code and the offending line — the machine half.
    let errors: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "error")
        .collect();
    assert_eq!(
        errors.len(),
        1,
        "one skip event, exactly:\n{stdout}\nstderr: {stderr}"
    );
    assert_eq!(errors[0]["code"], "stdin_skipped", "the skip names itself");
    assert_eq!(errors[0]["input"], "hello", "the event carries the line");
    assert!(
        errors[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("expects one JSON object per line")),
        "the event repeats the stderr wording: {}",
        errors[0]["message"]
    );

    // The valid frame behind the garbage still ran its turn.
    let results = count_of(&stdout, "\"type\":\"result\"");
    assert_eq!(results, 1, "the valid frame's turn still ran:\n{stdout}");
    assert!(
        !stdout.contains("\"subtype\":\"error\""),
        "the run itself succeeded:\n{stdout}"
    );
    // A skip is not a turn: nothing gained an `assistant` frame it did not earn.
    assert_eq!(
        count_of(&stdout, "\"type\":\"assistant\""),
        1,
        "one turn, one assistant frame:\n{stdout}"
    );
}

/// #856, the other half of the same decision: a line that IS JSON but not a user frame is skipped
/// too, and for the same reasons — a replayed `assistant`/`result` echo, a herdr control object or
/// a bare `{}` is the same class of stray input, and herdr's own write path is a real source of it.
///
/// Tolerating one shape while refusing the other would leave half the hazard in place for no gain:
/// the report is equally informative either way, so the only question is whether it also kills the
/// session. A `{"type":"assistant"}` line, a `{}`, then a valid frame therefore costs two skips and
/// still answers.
#[test]
fn held_session_skips_json_that_is_not_a_user_frame_and_carries_on() {
    let user = user_line("say ALPHA");
    let (stdout, stderr, success) = run_held_with_stdin(
        "skip-not-a-user-frame",
        &["{\"type\":\"assistant\"}\n", "{}\n", &format!("{user}\n")],
    );

    assert!(
        success,
        "a non-user JSON line must not end the session\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        count_of(&stderr, "expects a user frame"),
        2,
        "one report per bad line:\n{stderr}"
    );
    assert_eq!(
        count_of(&stdout, "\"code\":\"stdin_skipped\""),
        2,
        "one event per bad line:\n{stdout}"
    );
    assert_eq!(
        count_of(&stdout, "\"type\":\"result\""),
        1,
        "the valid frame's turn still ran:\n{stdout}"
    );
    assert!(
        !stdout.contains("\"subtype\":\"error\""),
        "the run itself succeeded:\n{stdout}"
    );
}
