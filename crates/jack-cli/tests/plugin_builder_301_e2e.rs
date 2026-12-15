#![cfg(feature = "live-transport")]
//! #301 (PR3) — the `plugin-builder` agent is REACHABLE end to end.
//!
//! Split out of `plugin_builder_301.rs`, whose registration and `/plugin-builder` door cases need no
//! feature and run in a default build. This half drives the SHIPPED BINARY through one scripted turn
//! against a loopback gateway, so it needs `live-transport` — and the `test` job compiles with
//! `--features jack-tui/tui` only (which does NOT enable `jack-cli/tui`, nor `live-transport`). In
//! the same file the gated module left the binary reporting `running 2 tests` while the gate
//! demanded the third: the false-red shape `tests/tui_pty.rs` already records, and the reason the
//! integrity gate recognises a whole-file `#![cfg(...)]` as the convention to use here.
//!
//! The stub calls the `Agent` tool with `subagent_type="plugin-builder"`, and the assertions are on
//! what the run did about that call. A refusal would be visible as the general-purpose fallback
//! running instead, so the case fails if the type is not registered rather than passing on a
//! well-formed sentence.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

/// A scratch directory removed on drop, so a failing assertion does not leak a tree.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-301-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const CALL: &str = include_str!("fixtures/301/agent-call.sse");
const DONE: &str = include_str!("fixtures/301/done.sse");

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    use std::io::Write;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A loopback gateway that answers the first request with the `Agent` call and the rest with
/// the closing turn, recording every request body so the test can read back what the child was
/// sent. A judge request is answered as JSON so it cannot consume the call.
fn serve(bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind gateway");
    let addr = listener.local_addr().expect("gateway addr");
    std::thread::spawn(move || {
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let served = std::sync::Arc::clone(&served);
            let bodies = std::sync::Arc::clone(&bodies);
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                use std::io::Read;
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    let text = String::from_utf8_lossy(&buf);
                    match text.find("\r\n\r\n") {
                        Some(sep) => {
                            let head = text[..sep].to_lowercase();
                            let need = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if buf.len() >= sep + 4 + need {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                // The judge rides `JACK_BASE_URL`, so it lands on this stub too and must not take
                // a lead index: that shifts every later answer, and with the call turn moved off
                // index 0 the Agent call is never answered and the child is never spawned at all.
                // #278 moved the judge off `POST /v1/judge` onto the main route, so the body's
                // forced `answer_checks` tool — not the path — is what routes it. Answered with
                // the verdict JSON it reads out of `tool_use.input`; anything else and it waits
                // out its timeout and reports the reply unusable.
                if let Some(reply) = common::judge_reply_for(&text) {
                    let _ = sock.write_all(reply.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                bodies.lock().expect("bodies").push(text);
                let n = served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                respond(&mut sock, if n == 0 { CALL } else { DONE });
            });
        }
    });
    format!("http://{addr}")
}

/// Record workspace trust, then run one scripted turn that asks for the builder.
fn trust_then_drive(home: &Path, bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .status()
        .expect("trust step");
    assert!(status.success(), "recording trust must succeed");

    let base_url = serve(bodies);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "build me a plugin for the deploy notes",
            "--output-format",
            "stream-json",
            "--session-id",
            "30130130-1301-4130-8130-130130130130",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-301",
            "--max-turns",
            "4",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        // The scripted stub has no judge, so the shipped default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(home)
        .output()
        .expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// The whole point: the `Agent` call with `subagent_type="plugin-builder"` is RUN, and the
/// child is sent the builder's own prompt rather than the general fallback.
///
/// The parent's transcript is not enough — a refused spawn also streams a turn. The proof is on
/// the wire: a later request whose body carries the builder's prompt text. Its absence would
/// mean the fallback answered, which is exactly the regression this case exists for.
#[test]
fn a_plugin_builder_agent_call_runs_the_builder() {
    let home = Scratch::new("e2e");
    let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stdout = trust_then_drive(&home.path, std::sync::Arc::clone(&bodies));

    assert!(
        !stdout.contains("is not an agent type Jack registers"),
        "the type must resolve, not be refused: {stdout}"
    );

    // One parent request, then the child's own — the second is the spawn.
    let bodies = bodies.lock().expect("bodies");
    assert!(
        bodies.len() >= 2,
        "the Agent call was not spawned ({} request(s) seen): {stdout}",
        bodies.len()
    );
    // The builder's prompt opens with this sentence and the fallback's does not.
    let child = bodies
        .iter()
        .skip(1)
        .find(|body| body.contains("You are a plugin builder"))
        .unwrap_or_else(|| {
            panic!(
                "the child was sent neither the builder prompt nor anything distinct; \
                 bodies: {:?}",
                bodies.iter().map(|b| b.len()).collect::<Vec<_>>()
            )
        });
    // And the ask survived the spawn verbatim.
    assert!(
        child.contains("packages the deploy notes workflow"),
        "the child must receive the ask, not a generic brief"
    );
}
