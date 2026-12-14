//! #715/#124 acceptance: a plugin hook whose command **quotes** its plugin-root variable works, and
//! a hook that **cannot run at all** is reported rather than a silent pass — without stopping the
//! tool call (#124).
//!
//! Both arms drive the shipped binary through a scripted `-p` turn, so this is the wiring a user
//! gets rather than the library called directly:
//!
//! 1. **A quoted root runs the guard.** A command that double-quotes its plugin-root variable
//!    refuses the tool call, and the refusal reaches the transcript. Before #715 the expansion
//!    emitted a single-quoted path *inside* the author's own quotes, the shell found no such file,
//!    exited `127`, and the guard silently did nothing — the tool ran.
//! 2. **A guard whose script is gone warns and the call still runs.** The same shape pointed at a
//!    script that was never written must name the missing path on stderr — but it no longer refuses
//!    the call (#124): a guard that could not execute has given no opinion, and #715 read that as a
//!    refusal, which let one broken plugin stop every tool call in the session.
//!
//! Each arm proves the tool did not run by the **marker file** its `Bash` call would create, not
//! only by the text of a frame: a run that says "denied" while still executing the command would
//! pass a frame-only assertion.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// One `Bash` call that would leave `tool-ran-715.marker` behind if it were allowed to run.
const ONE_CALL: &str = include_str!("fixtures/715/one-bash-call.sse");

/// The closing assistant turn, for every request after the first.
const DONE: &str = include_str!("fixtures/715/done.sse");

/// The marker the guarded `Bash` call writes — the observable proof the guard was enforced.
const MARKER: &str = "tool-ran-715.marker";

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

/// A judge answer. The judge parses the body as JSON, so `{}` is a well-formed empty verdict.
const JUDGE_JSON: &str = "{}";

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A loopback gateway: the first request is answered with [`ONE_CALL`], every later one with
/// [`DONE`].
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        let served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. `n == 0` is the one-shot `ONE_CALL` turn; a judge taking it
                // would hand the arm under test to the judge. Answer it as JSON, take no index.
                if common::is_judge_request(&text) {
                    respond(&mut sock, JUDGE_JSON);
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                respond(&mut sock, if n == 0 { ONE_CALL } else { DONE });
            });
        }
    });
    format!("http://{addr}")
}

/// A per-test scratch directory, removed when the test ends — on the panic path too, so a failing
/// or killed test leaves nothing behind (#644).
struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch(label: &str) -> Scratch {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("jack-715-{}-{label}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    // Record workspace trust up front: the run below is non-interactive, so an untrusted cwd would
    // stop it before any hook fired.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &path)
        .env("HOME", &path)
        .current_dir(&path)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    Scratch { path }
}

/// Write a plugin root whose `hooks/hooks.json` configures ONE `PreToolUse` hook on `Bash` using the
/// **quoted** plugin-root form, plus the script itself when `script` is `Some`.
///
/// The command is spelled exactly as the issue reports it — the shell is named and the path is
/// double-quoted — because that is the shape the expansion has to get right.
fn plugin_with_quoted_guard(root: &Path, script_name: &str, script: Option<&str>) {
    let hooks = root.join("hooks");
    std::fs::create_dir_all(&hooks).expect("plugin hooks dir");
    if let Some(body) = script {
        std::fs::write(hooks.join(script_name), body).expect("hook script");
    }
    // The variable name comes from the product's own constant, so this fixture is not a second
    // definition of it. The QUOTING around it is the contract under test and is spelled here.
    let var = jack_core::hooks::PLUGIN_ROOT_ENVS[0];
    let command = format!("bash \"${{{var}}}/hooks/{script_name}\"");
    let config = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                { "matcher": "Bash", "hooks": [ { "type": "command", "command": command } ] }
            ]
        }
    });
    std::fs::write(
        hooks.join("hooks.json"),
        serde_json::to_string_pretty(&config).expect("serialize hooks.json"),
    )
    .expect("hooks.json");
}

/// Drive one scripted `stream-json` turn against `plugin_root` and return its stdout.
/// The run's `(home, stdout, stderr)`. `stderr` matters: a gate *notice* is user-facing prose and
/// reaches stderr on `-p` (the `-p` transcript carries no UI), so a warning is not in the frames.
fn drive(label: &str, plugin_root: &Path) -> (Scratch, String, String) {
    let home = scratch(label);
    let base_url = serve();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "run the probe",
            "--output-format",
            "stream-json",
            "--session-id",
            "71571571-5715-4715-8715-715715715715",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-715",
            "--max-turns",
            "4",
            "--plugin-dir",
        ])
        .arg(plugin_root)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // This scripted stub has no judge, so the gate's shipped default would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(&home.path)
        .output()
        .expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (home, stdout, stderr)
}

fn frames(stdout: &str) -> Vec<serde_json::Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter(|v| v.get("type").and_then(serde_json::Value::as_str).is_some())
        .collect()
}

/// Every `tool_result` frame's `output`, joined — the text the model was told.
fn tool_result_text(all: &[serde_json::Value]) -> String {
    all.iter()
        .filter(|f| f.get("type").and_then(serde_json::Value::as_str) == Some("tool_result"))
        .filter_map(|f| f.get("output").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_quoted_plugin_root_runs_the_guard_and_the_deny_is_honoured() {
    let plugin = scratch("quoted-plugin");
    plugin_with_quoted_guard(
        &plugin.path,
        "deny.sh",
        Some("#!/bin/sh\ncat >/dev/null\nprintf '{\"decision\":\"block\",\"reason\":\"715: guard refused the call\"}'\n"),
    );

    let (home, stdout, _stderr) = drive("quoted", &plugin.path);
    let all = frames(&stdout);
    let text = tool_result_text(&all);

    // The guard's own words, so this cannot pass on a generic failure message.
    assert!(
        text.contains("715: guard refused the call"),
        "the guard must have run and its reason reached the transcript. tool_result text was:\n{text}\n---\nstdout:\n{stdout}"
    );
    // And the enforcement half: the command the guard refused did not execute.
    assert!(
        !home.path.join(MARKER).exists(),
        "the guarded command ran anyway — the deny was reported but not enforced. stdout:\n{stdout}"
    );
}

/// `#124`: a guard whose script is missing is a BROKEN guard, not a verdict. #715 refused the
/// call; that stopped the session instead of the guard, so one vanished plugin script cost every
/// tool call. The call must now run, and the reason must still reach the operator.
#[test]
fn a_guard_whose_script_is_missing_warns_and_lets_the_call_run() {
    let plugin = scratch("missing-plugin");
    // The script is deliberately NOT written.
    plugin_with_quoted_guard(&plugin.path, "gone.sh", None);

    let (home, stdout, stderr) = drive("missing", &plugin.path);

    assert!(
        home.path.join(MARKER).exists(),
        "the guarded command did not run — a broken guard must not stop the call. stdout:\n{stdout}"
    );
    // The warning still names the cause and the path, so the defect is not silent.
    assert!(
        stderr.contains("could not run"),
        "a guard that cannot run must still be reported in its own words. stderr was:\n{stderr}\n---\nstdout:\n{stdout}"
    );
    assert!(
        stderr.contains("gone.sh"),
        "the warning must name the path that is missing. stderr was:\n{stderr}"
    );
}
