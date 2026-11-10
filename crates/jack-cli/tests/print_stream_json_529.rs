//! #529 acceptance — the plain `-p` stream-json path emits the documented FRAME GROUP, not one
//! `result` line.
//!
//! The defect: `jack -p --output-format stream-json --verbose "say OK"` printed ONE line, the
//! `result` record, exactly like `--output-format json`. A consumer reading the stream to learn
//! `tools`/`model`/`slash_commands` from `system`/`init`, or to observe the `assistant` frame, got
//! neither — and because a lone `result` is still valid JSONL, the truncation was invisible.
//!
//! The contract is Jack's own, documented twice:
//!
//! * `docs/spec/tui/stream-json.md` §2/§3 — one JSON object per line, `system`/`init` →
//!   `assistant` → `result`/`success`;
//! * `conformance/fixtures/tui/stream-json.jsonl` — the capture of that 3-line sequence (read-only
//!   here; this test never edits a capture).
//!
//! The held-session path (`--input-format stream-json`) already emitted the group; this pins the
//! PLAIN `-p` path to the same sequence, through the same emitter. The provider is a loopback
//! scripted gateway, so the suite needs no egress and no live model.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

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
            let _ = sock.read(&mut request);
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

/// A scratch config home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate (the same opt-in path the shipped binary gives a user).
fn scratch_home() -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-print-stream-529-{}", std::process::id()));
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

#[test]
fn plain_print_stream_json_emits_the_documented_frame_group() {
    let base_url = serve_one_answer("OK");
    let home = scratch_home();

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "say OK",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "99999999-9999-4999-8999-999999999999",
            "--model",
            "stub-529",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-529")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print --output-format stream-json");

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&home);
    assert!(out.status.success(), "jack failed: stderr={stderr}");

    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    // THE discriminator: before #529 this was 1 (the `result` line alone). Asserting the COUNT
    // first makes the truncation legible instead of letting the per-frame checks below pass on a
    // stream that merely happens to end with `result`.
    assert_eq!(
        lines.len(),
        3,
        "a plain `-p --output-format stream-json` run must emit the documented 3-line group \
         (`docs/spec/tui/stream-json.md` §2/§3) — system/init, assistant, result. Got:\n{stdout}"
    );

    let frames: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("line is not JSON ({e}): {l}")))
        .collect();
    let types: Vec<&str> = frames
        .iter()
        .map(|f| f["type"].as_str().unwrap_or("<missing>"))
        .collect();
    assert_eq!(
        types,
        vec!["system", "assistant", "result"],
        "the frame ORDER is the contract (`stream-json.jsonl`): system/init leads, result is \
         terminal. Got: {stdout}"
    );

    // 1. `system`/`init` — the preamble a consumer reads to learn the session's capabilities.
    let init = &frames[0];
    assert_eq!(
        init["subtype"], "init",
        "the system frame is the init preamble"
    );
    assert!(
        init["tools"].is_array(),
        "init must carry the advertised tool list: {init}"
    );
    assert_eq!(
        init["session_id"], "99999999-9999-4999-8999-999999999999",
        "init carries the session id the other frames repeat: {init}"
    );

    // 2. `assistant` — the model turn's content-block array.
    let assistant = &frames[1];
    assert_eq!(
        assistant["message"]["role"], "assistant",
        "the assistant frame carries a message: {assistant}"
    );
    assert_eq!(
        assistant["message"]["content"][0]["text"], "OK",
        "the assistant frame carries the turn's text: {assistant}"
    );

    // 3. `result`/`success` — the terminal summary, echoing the same text.
    let result = &frames[2];
    assert_eq!(result["subtype"], "success", "a real answer is a success");
    assert_eq!(
        result["is_error"].as_bool(),
        Some(false),
        "a success is not an error: {result}"
    );
    assert_eq!(
        result["result"], "OK",
        "result echoes the final assistant text: {result}"
    );
    assert_eq!(
        result["session_id"], init["session_id"],
        "all three frames name the same session"
    );
}
