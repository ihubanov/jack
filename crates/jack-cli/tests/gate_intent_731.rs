//! #731 — the maintenance intent and the judge's own model, through the SHIPPED binary.
//!
//! ## What these rows must prove, and the trap that would fake it
//!
//! (A) A single-`Write` maintenance turn is ACCEPTED, while a single-`Write` TASK turn is still
//! REFUSED. The entire #600 execution-evidence block sits inside `Agent::stop_verify` behind
//! `if !settings.gate { return None }`, so a run with the gate OFF never consults the checks at
//! all — every "accepted" arm would pass while proving nothing. The rows below therefore leave
//! `JACK_VERIFY_GATE` ON and arm `JACK_VERIFY_DONE_CHECK=1`, and they assert on the refusal TEXT
//! the check emits rather than on the run merely finishing. The positive arm is the same write in
//! the same session; only the DECLARATION moves, so a pass cannot come from the intent firing on
//! everything.
//!
//! (B) `--model X` must not reach the judge. The judge's own model is observed where the child
//! actually reads it: the managed config file the session resolves at startup. The driver's model
//! is asserted ABSENT from it, and an explicit `JACK_JUDGE_MODEL` is asserted PRESENT, so the row
//! cannot pass by the file simply being empty.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The exact wording `EvidenceRefusal::TooFewCommands::reason` emits. Duplicated on purpose: a test
/// that imported the constant would still pass if the constant were emptied or reworded away.
const TOO_FEW_MARKER: &str = "only 1 real command(s) have executed";

const DONE_TEXT: &str = "DONE-731: the bookkeeping write is the whole turn.";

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

/// One TOOL round: `name` called with `input`, ending `tool_use`.
fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A loopback gateway serving `script` in order, then a final text for every later request, so a
/// correction turn or a child's own request never desyncs the row.
fn serve(script: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    let script = Arc::new(script);
    std::thread::spawn(move || {
        let served = Arc::new(Mutex::new(0usize));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let script = Arc::clone(&script);
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge borrows this arm's own base URL. Answered and NOT counted or
                // logged — the script is indexed by model call, so a judge that took an index
                // would serve the next model turn one reply early. Read from the request LINE, so
                // a prompt merely quoting `/v1/judge` is not mistaken for the judge.
                let is_judge = text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .is_some_and(|path| path.contains("/v1/judge"));
                if is_judge {
                    // `{}` is the fail-open "no check answered" reply — the maintenance intent is
                    // what this test measures, and a judge that answered would change it.
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().expect("request log").push(body);
                let mut n = served.lock().expect("request counter");
                let reply = script.get(*n).cloned();
                *n += 1;
                drop(n);
                let reply = reply.unwrap_or_else(|| sse_text(DONE_TEXT));
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("jack-731-{}-{label}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    ScratchHome { path: home }
}

/// One scripted single-`Write` run.
///
/// `maintenance` is the ONLY variable that decides whether the operator declares the written path.
/// The paths are given **relative to this run's own home** and resolved here, because the run's
/// workspace is the temporary directory trusted below: an absolute path from some other directory
/// is outside the trusted workspace, so the `Write` would be refused by the tool itself and the
/// terminal-error check (1) would fire before check (4) was ever reached — which is exactly how the
/// first version of this test managed to prove nothing while appearing to run.
///
/// The gate and the done-check are ON in every row: with the gate off `stop_verify` returns before
/// consulting the checks at all, so nothing measured here would mean anything.
fn drive(label: &str, maintenance: bool, declared_rel: &str, write_rel: &str) -> (String, String) {
    let home = scratch_home(label);
    let declared = home.path.join(declared_rel);
    let write_to = home.path.join(write_rel);
    if let Some(parent) = write_to.parent() {
        std::fs::create_dir_all(parent).expect("write parent");
    }
    let (base_url, _bodies) = serve(vec![tool_turn(
        "w-731",
        "Write",
        serde_json::json!({ "file_path": write_to.to_string_lossy(), "content": "resume\n" }),
    )]);
    let debug = home.path.join("jack-debug.txt");

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "Refresh the resume note.",
            "--output-format",
            "json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-731",
            "--max-turns",
            "3",
        ])
        .args(["--debug-file", &debug.to_string_lossy()])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        .current_dir(&home.path)
        // The two always-on turn systems stay out of the way; the GATE does not.
        .env("JACK_GRAPH", "0")
        .env("JACK_VERIFY_GATE", "1")
        .env("JACK_VERIFY_DONE_CHECK", "1")
        // No judge is armed: these rows measure the CODE check, not a consensus.
        .env_remove("JACK_JUDGE_MODEL")
        .env_remove("JACK_JUDGE_URL");
    if maintenance {
        command.env("JACK_VERIFY_MAINTENANCE_PATHS", &declared);
    } else {
        // Removed rather than left to the harness: an ambient value would declare every path.
        command.env_remove("JACK_VERIFY_MAINTENANCE_PATHS");
    }

    let out = command.output().expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let log = std::fs::read_to_string(&debug).unwrap_or_default();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. status: {:?}\nstderr: {}\ndebug: {log}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (stdout, log)
}

/// The `Write` must actually LAND in every arm.
///
/// Without this guard a write refused by the tool (outside the trusted workspace, missing parent,
/// bad path) makes check (1) fire, and every arm then "passes" or "fails" for a reason that has
/// nothing to do with the maintenance intent. That is precisely how the first version of this test
/// looked like it was measuring something while proving nothing.
fn assert_the_write_landed(log: &str, arm: &str) {
    let errored = log
        .lines()
        .any(|line| line.contains("name=Write") && line.contains("outcome=error"));
    assert!(
        !errored,
        "{arm}: the Write call itself errored, so the evidence checks are measuring the tool \
         failure rather than the maintenance intent. Debug log:\n{log}"
    );
}

#[test]
fn a_single_write_maintenance_turn_is_accepted_and_a_task_turn_is_refused() {
    // ARM 1 (the defect): a bookkeeping write into a DECLARED path must not be refused for
    // standing on a single action.
    let (_resume_out, resume_log) = drive("resume", true, "resume", "resume/resume.md");
    assert_the_write_landed(&resume_log, "ARM 1 (declared, maintenance)");
    assert!(
        !resume_log.contains(TOO_FEW_MARKER),
        "#731 (A): a maintenance write into a declared path must not be refused by check (4). \
         Debug log:\n{resume_log}"
    );

    // ARM 2 (the #600 protection holding): a single write into a path nobody declared is still
    // refused, so the intent did not simply exempt every single-write turn.
    let (_task_out, task_log) = drive("task", false, "resume", "src-main.rs");
    assert_the_write_landed(&task_log, "ARM 2 (undeclared task)");
    assert!(
        task_log.contains(TOO_FEW_MARKER),
        "#731 (A): a single-Write TASK turn must still be refused — the #600 bar must hold. \
         Debug log:\n{task_log}"
    );

    // ARM 3 (the declaration is what decides, not the path being convenient): the SAME write into
    // the SAME directory is refused once the operator stops declaring it, so arm 1's acceptance
    // cannot have come from anything but the declaration.
    let (_undeclared_out, undeclared_log) =
        drive("undeclared", false, "resume", "resume/resume.md");
    assert_the_write_landed(&undeclared_log, "ARM 3 (declared path, undeclared run)");
    assert!(
        undeclared_log.contains(TOO_FEW_MARKER),
        "#731 (A): without the declaration the same write is refused, so the declaration is \
         load-bearing. Debug log:\n{undeclared_log}"
    );
}

#[test]
fn the_judge_override_wins_and_an_unset_override_takes_the_session_model() {
    let home = scratch_home("judge-model");
    let (base_url, _bodies) = serve(Vec::new());
    let managed = home.path.join("judge-managed.json");
    let driver_model = "driver-model-731";

    // The library judge only resolves — and only writes its managed config — when a child is
    // installed. `JudgeProvision::is_available` requires BOTH files to exist on disk, so the
    // managed config is seeded here (the unit test does the same). Without this the transport
    // falls back to the HTTP default and NO file is ever written, so the assertions below would
    // hold for the emptiest of reasons. The child answers every line with non-JSON, so the startup
    // smoke finishes immediately and fails open; what this row reads is the file the spawn rewrites.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let child = home.path.join("jack-hunch");
        std::fs::write(
            &child,
            "#!/bin/sh\nwhile IFS= read -r line; do /bin/echo 'not-json'; done\n",
        )
        .expect("write the judge child");
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755))
            .expect("make the judge child executable");
        std::fs::write(&managed, "{}").expect("seed the managed config");
    }

    let run = |judge_model: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
        command
            .args([
                "--print",
                "Say nothing in particular.",
                "--output-format",
                "json",
                "--permission-mode",
                "bypassPermissions",
                "--model",
                driver_model,
                "--max-turns",
                "1",
            ])
            .env("JACK_BASE_URL", &base_url)
            .env("JACK_CONFIG_DIR", &home.path)
            .env("HOME", &home.path)
            .current_dir(&home.path)
            .env("JACK_GRAPH", "0")
            .env("JACK_VERIFY_GATE", "0")
            // Install the child so the LIBRARY judge resolves, and point it at the managed file
            // this row reads back.
            .env("JACK_JUDGE_CHILD", home.path.join("jack-hunch"))
            .env("JACK_JUDGE_MANAGED_CONFIG", &managed);
        match judge_model {
            Some(model) => command.env("JACK_JUDGE_MODEL", model),
            None => command.env_remove("JACK_JUDGE_MODEL"),
        };
        let out = command.output().expect("run jack");
        assert!(
            !out.stdout.is_empty(),
            "the run produced no output. stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // #731 (B) REVERTED. The proposed fix was "the judge never inherits the driver's model", on the
    // theory that a reasoning driver model was causing `judge UNAVAILABLE`. Blocking CI
    // (`bundle-session-smoke` arm 6) disproved it: #272 measured that a managed file with NO model
    // makes the child yield no constrained call at all, so blanking the file does not free the
    // judge to pick its own model — it silently disables the shipped default judge. The two
    // symptoms look identical, which is why this was confusable. What must hold instead:
    //   * no `JACK_JUDGE_MODEL` -> the managed config names the SESSION's model (#272);
    //   * an explicit `JACK_JUDGE_MODEL` -> that model, never the session's.
    // Both are unconditional: an unwritten file would make either row pass vacuously and is the
    // failure mode that let this regression reach CI.
    run(None);
    let body = std::fs::read_to_string(&managed).unwrap_or_default();
    assert!(
        !body.trim().is_empty(),
        "#731 (B): the judge's managed config was never written, so this row cannot observe the \
         model at all. That means the library transport did not resolve (no child installed?) and \
         the assertion below would hold vacuously."
    );
    assert!(
        body.contains(driver_model),
        "#731 (B): with no JACK_JUDGE_MODEL the managed config must name the session's model \
         ({driver_model}); a file with no model makes the child yield no constrained call at all \
         (#272, and the reason the (B) proposal was reverted):\n{body}"
    );

    run(Some("judge-own-731"));
    let body = std::fs::read_to_string(&managed).unwrap_or_default();
    assert!(
        body.contains("judge-own-731"),
        "#731 (B): an explicit JACK_JUDGE_MODEL must still be the judge's model. An EMPTY file \
         here means the run never resolved a library judge at all, so the row above proved \
         nothing either — that is why this assertion is unconditional rather than guarded:\n{body}"
    );
    assert!(
        !body.contains(driver_model),
        "#731 (B): an explicit JACK_JUDGE_MODEL must REPLACE the session's model, not sit beside \
         it:\n{body}"
    );
}
