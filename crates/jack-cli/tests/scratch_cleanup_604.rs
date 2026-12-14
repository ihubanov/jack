//! #604 stage 4 acceptance, `-p` driver: a finished session removes its own scratch directory.
//!
//! The ruling is that this is CODE, not an instruction: a session that creates a scratch tree must
//! remove it when it ends. This gate proves the property end to end on the headless driver — not by
//! reading the implementation, but by making the child session REPORT its live `TMPDIR`, then
//! looking at the filesystem after the child exits:
//!
//!   1. the shell that ran inside the session saw a `TMPDIR` under the temp root this gate chose,
//!      and that directory EXISTED while the session was live (`[ -d "$TMPDIR" ]`);
//!   2. after `jack --print` returned, that exact path is gone.
//!
//! Step 1 is why the sentinels are assembled at run time (`m=TMPDIR; printf 'SCRATCH-%s=…'`). The
//! command text is echoed back inside every request's `tool_use` block, so a command that spelled
//! `SCRATCH-TMPDIR=` literally would satisfy the parse from the command text alone and grade
//! nothing. Here only the shell's real output can produce `SCRATCH-TMPDIR=<path>`.
//!
//! A default build has no live provider transport, so the shipped binary refuses before a turn; the
//! behaviour lives only in a live build. Gated as its #431/#467 counterparts are.
#![cfg(all(feature = "live-transport", unix))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

mod common;

/// A canonical session id, so the leaf this gate looks for is unambiguous.
const SESSION: &str = "60460460-4604-4604-8604-604604604604";
/// The dispatch turn's answer (the session ends on it).
const ANSWER: &str = "SCRATCH-604: the shell reported TMPDIR.";
/// Report the session's `TMPDIR` and whether it exists — sentinels assembled at run time (see the
/// module docs): the command text carries `%s` and `$m`, never the literal marker.
const COMMAND: &str = "m=TMPDIR; printf 'SCRATCH-%s=%s\\n' \"$m\" \"$TMPDIR\"; \
                       if [ -d \"$TMPDIR\" ]; then echo \"SCRATCH-$m-EXISTS\"; fi";
/// The marker the shell's real output produces, and the one the command text cannot.
const MARK_PATH: &str = "SCRATCH-TMPDIR=/";
/// The marker proving the directory existed while the session was live.
const MARK_EXISTS: &str = "SCRATCH-TMPDIR-EXISTS";

fn text_turn(reply: &str) -> String {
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

/// A turn that calls `Bash` with [`COMMAND`].
fn bash_turn() -> String {
    let input = serde_json::json!({
        "command": COMMAND,
        "description": "report the session's TMPDIR",
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"bash-604\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// Serve the scripted gateway on loopback, recording each lead request body in order.
fn serve_gateway() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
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
                // #838/#278: the sufficiency judge rides this stub's own base URL when no judge URL
                // is named, so its request arrives here too. Answer it as JSON and leave the script
                // cursor alone — a counted judge body becomes row 0 and the model is handed the
                // text arm instead of the dispatch turn, so the tool never runs.
                //
                // The judge is a WRAPPER over the main route since #278, so its path is
                // `/v1/messages`; only the body's `answer_checks` marks it. This has to sit ABOVE
                // the `rows.push` below, or the body is counted as a model turn.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push(body.clone());
                    rows.len() - 1
                };
                let body_sse = match index {
                    0 => bash_turn(),
                    _ => text_turn(ANSWER),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_sse.len(),
                    body_sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), leads)
}

/// A scratch config home for this gate, with the workspace trusted.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-scratch-604-{}-{label}", std::process::id()));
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

/// The live scratch path the shell reported, parsed out of a recorded request body.
///
/// The body is on-wire JSON, so the path is followed by `\n` (as the two characters `\` `n`) or by
/// the closing quote of the JSON string; either ends the value.
fn live_scratch_path(body: &str) -> Option<String> {
    let start = body.find(MARK_PATH)? + MARK_PATH.len() - 1;
    let rest = &body[start..];
    let end = rest.find(['"', '\\', ' ', '\n']).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// GATE: the `-p` driver removes the session scratch dir when the session ends.
///
/// Fail-first: without the drop guard the tree is still on disk after `jack --print` returns, so
/// the final assertion fails. The middle assertions are the proof that the directory being removed
/// is the one the session actually used, not a path this test invented.
#[test]
fn the_print_driver_removes_the_session_scratch_dir() {
    let (base_url, leads) = serve_gateway();
    let home = scratch_home("print");
    // A temp root this gate owns, so "the scratch tree is gone" cannot be confused with anything
    // else on the machine's shared /tmp.
    let tmp_root = home.join("tmproot");
    std::fs::create_dir_all(&tmp_root).expect("the gate's temp root");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "report the session's TMPDIR",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-604",
            "--session-id",
            SESSION,
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The temp root the session resolves its scratch dir under.
        .env("TMPDIR", &tmp_root)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print");

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );

    let rows = leads.lock().unwrap().clone();
    // The FIRST request is the dispatch; the tool result arrives on a later one. Search them all,
    // newest first, so a marker echoed back from the command text can never satisfy the parse.
    let body = rows
        .iter()
        .rev()
        .find(|b| b.contains(MARK_PATH))
        .unwrap_or_else(|| {
            panic!(
                "no recorded request carried the shell's TMPDIR report, so the tool never ran:\n\
                 requests: {}\nstdout: {stdout}\nstderr: {stderr}",
                rows.len()
            )
        });
    assert!(
        body.contains(MARK_EXISTS),
        "the session's TMPDIR did not EXIST while the session was live, so there was no scratch \
         tree to remove and this gate would be vacuous:\n{body}"
    );
    let leaf = live_scratch_path(body).expect("the reported path parses");
    // The leaf must be exactly the one THIS gate's temp root resolves to — asked of the resolver
    // rather than restated, so the layout (including the #777 `/tmp` shortening, and the 4-hex root
    // token it carries) cannot drift away from this check.
    //
    // `p7198` reddened here with `/tmp/jack-1000/s/4d8ca5fb99c4` against a `tmproot` under this
    // worktree: a runner's `TMPDIR` is deep enough that the resolver shortens, so a
    // `starts_with(tmp_root)` test alone refuses the product working as designed. The uid is this
    // process's own because the child runs as the same user, and the project is `home` because the
    // child's cwd is `home`.
    let uid = jack_core::scratch::current_uid(&tmp_root);
    let expected = jack_core::scratch::resolve(&tmp_root, &uid, &home, SESSION);
    assert_eq!(
        std::path::Path::new(&leaf),
        expected,
        "the session's TMPDIR `{leaf}` must be where this gate's temp root `{}` resolves — \
         otherwise the dir being removed is not the one the session used",
        tmp_root.display()
    );

    // The claim this stage makes: gone once the session has ended.
    assert!(
        !std::path::Path::new(&leaf).exists(),
        "the session scratch dir `{leaf}` survived the session — the #604 cleanup did not run"
    );

    // The two levels above the leaf are deliberately NOT removed: another live session may share
    // them. Their absence would mean the cleanup reached too far up the layout.
    let _ = std::fs::remove_dir_all(&home);
}
