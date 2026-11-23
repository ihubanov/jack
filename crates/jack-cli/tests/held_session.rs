//! Held-session acceptance (issue #96): the `jack` binary driven as a long-lived
//! `--print --input-format stream-json --output-format stream-json` session.
//!
//! Asserts the observed reference contract: newline-delimited `stream-json` user turns on
//! stdin, one `system`/`init` → `assistant` → `result` frame group per turn on stdout, a
//! stable session id, and a clean `exit 0` on stdin EOF — across **two** turns.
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

#[test]
fn held_session_runs_two_stdin_turns_and_emits_stream_json() {
    let base_url = serve_text_turns();
    let scratch = std::env::temp_dir().join(format!("jack-held-test-{}", std::process::id()));
    let home = ScratchHome(scratch);
    std::fs::create_dir_all(&home).expect("scratch home");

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

    // `home` is removed by its guard's `Drop` — on the panic path too, which the explicit call
    // this replaces did not cover.
}
