//! #781 — flag ORDER must never change the mode, and a TTY-less launch must never take the screen.
//!
//! Observed live: a headless driver ran `jack -p --output-format stream-json … --debug` (and the
//! same with `--allowed-tools`) and Jack fell back to the interactive TUI — clear-screen escapes
//! and the splash onto the pipe — then died with
//! `error: terminal input: Failed to initialize input reader`, because stdin was not a TTY. With
//! `-p` moved to the END of argv the same invocation was fine.
//!
//! Root cause: `--debug [filter]` (`num_args = 0..=1`) and `--allowed-tools <tools...>`
//! (`num_args = 1..`) are GREEDY, so each swallowed the `"say ok"` prompt token that followed it.
//! The mode was decided from "is there a prompt?" and never looked at `-p` at all, so an eaten
//! prompt meant "interactive" — and the TUI started on a pipe.
//!
//! Every arm below is a real `CARGO_BIN_EXE_jack` run against a loopback scripted gateway, with
//! stdin closed: no network, no live model.
#![cfg(all(feature = "live-transport", feature = "tui"))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// The clear-screen / alternate-screen marker: the TUI's footprint on the byte stream.
const ESC: u8 = 0x1b;

/// Serve one scripted text answer on every connection until the test process exits.
fn serve_one_answer(reply: &str) -> String {
    let body = format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{reply}\"}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let n = sock.read(&mut request).unwrap_or(0);
            // #838: the judge rides this stub's own base URL when no judge URL is named, so its
            // POST arrives here too. Answer it as JSON and leave the script cursor alone.
            if String::from_utf8_lossy(&request[..n]).contains("POST /v1/judge") {
                let r = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(r.as_bytes());
                let _ = sock.flush();
                continue;
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A scratch config home with trust recorded, so a run reaches its mode decision instead of
/// stopping at the workspace gate. Unique per CALL — these tests run concurrently.
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        "jack-headless-mode-781-{}-{label}-{seq}",
        std::process::id()
    );
    let home = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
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

/// Run `jack` with `args`, stdin=/dev/null and piped stdout/stderr, in a fresh trusted home whose
/// gateway answers `OK`. Returns `(success, stdout, stderr)`.
fn jack(args: &[&str], label: &str) -> (bool, String, String) {
    let base_url = serve_one_answer("OK");
    let home = scratch_home(label);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-781")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack");
    let _ = std::fs::remove_dir_all(&home);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The stream-json frame types a run emitted, asserting every line is a JSON object.
fn frame_types(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {l}"))
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("<no type>")
                .to_string()
        })
        .collect()
}

/// The discriminator shared by every headless arm: stream-json frames on stdout, and NOT one byte
/// of the terminal control traffic a TUI would have painted first.
fn assert_headless_frames(args: &[&str], label: &str) {
    let (ok, stdout, stderr) = jack(args, label);
    assert!(
        ok,
        "jack {args:?} must succeed headless, got stderr: {stderr}"
    );
    assert!(
        !stdout.as_bytes().contains(&ESC),
        "no terminal control bytes may reach stdout on a headless run ({label}); got: {stdout:?}"
    );
    assert!(
        !stderr.contains("Failed to initialize input reader"),
        "the TUI input reader must not have been started ({label}): {stderr:?}"
    );
    assert_eq!(
        frame_types(&stdout),
        vec!["system", "assistant", "result"],
        "the documented frame group must be emitted ({label}): {stdout}"
    );
}

/// THE REPORTED SHAPE: `-p` FIRST, then `--debug`, then the prompt. `--debug` takes an optional
/// filter, so it used to eat `"say ok"` — and the mode, decided from the prompt alone, flipped to
/// interactive.
#[test]
fn print_before_debug_stays_headless() {
    assert_headless_frames(
        &["-p", "--output-format", "stream-json", "--debug", "say ok"],
        "print-before-debug",
    );
}

/// The same shape with a greedy LIST neighbour: `--allowed-tools <tools...>` (`num_args = 1..`),
/// which swallowed the prompt the same way.
#[test]
fn print_before_allowed_tools_stays_headless() {
    assert_headless_frames(
        &[
            "-p",
            "--output-format",
            "stream-json",
            "--allowed-tools",
            "Read",
            "say ok",
        ],
        "print-before-allowed-tools",
    );
}

/// The deny list is the same greedy list, so it was the same defect.
#[test]
fn print_before_disallowed_tools_stays_headless() {
    assert_headless_frames(
        &[
            "-p",
            "--output-format",
            "stream-json",
            "--disallowed-tools",
            "Bash",
            "say ok",
        ],
        "print-before-disallowed-tools",
    );
}

/// Order independence in the OTHER direction: every extra flag before `-p` was already fine, and
/// must stay fine.
#[test]
fn flags_before_print_stay_headless() {
    assert_headless_frames(
        &[
            "--output-format",
            "stream-json",
            "--debug",
            "--allowed-tools",
            "Read",
            "-p",
            "say ok",
        ],
        "flags-before-print",
    );
}

/// `-p` with NO prompt at all is still headless (it runs an empty turn). Before the fix this was
/// the TUI.
#[test]
fn print_without_a_prompt_is_headless() {
    let (ok, stdout, stderr) = jack(&["-p", "--output-format", "stream-json"], "bare-print");
    assert!(ok, "bare -p must succeed headless, got stderr: {stderr}");
    assert!(
        !stdout.as_bytes().contains(&ESC),
        "no terminal control bytes on a bare -p run: {stdout:?}"
    );
    assert_eq!(frame_types(&stdout), vec!["system", "assistant", "result"]);
}

/// The other half of the acceptance: with NO `-p` and no prompt, a non-TTY stdin/stdout gets ONE
/// clear line — not escape codes, not the input-reader crash.
#[test]
fn interactive_run_without_a_terminal_fails_in_one_line() {
    let (ok, stdout, stderr) = jack(&["--output-format", "stream-json"], "no-terminal");
    assert!(!ok, "a TUI on a pipe must fail: stdout={stdout:?}");
    assert!(
        !stdout.as_bytes().contains(&ESC),
        "no terminal control bytes before the refusal: {stdout:?}"
    );
    assert!(
        stderr.contains("error: the interactive TUI needs a terminal"),
        "the refusal must say what is wrong: {stderr:?}"
    );
    assert!(
        !stderr.contains("Failed to initialize input reader"),
        "the input reader must never be reached: {stderr:?}"
    );
    let error_lines: Vec<&str> = stderr.lines().filter(|l| l.starts_with("error:")).collect();
    assert_eq!(
        error_lines.len(),
        1,
        "exactly one error line, got {error_lines:?} (stderr: {stderr:?})"
    );
}
