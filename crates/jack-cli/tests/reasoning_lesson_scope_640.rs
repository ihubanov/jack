//! #640 stage 4: the lesson store a batch can actually use — a per-run directory and a per-arm
//! scope.
//!
//! ## The two gaps this closes
//!
//! **The directory.** §12.6 rule 1 has a batch mount **one** lesson directory into every trial, and
//! a trial is a fresh container with no config home of its own. Before this stage the store's root
//! was *only* `config-home/lessons`, so the mounted lessons were never read: every arm would have
//! been a cold start that looked exactly like "lessons do not help".
//!
//! **The arm.** That same mounted directory is *shared*, so the directory cannot separate the arms
//! inside it. The arm occupies the scope's `role` slot (§6.1). Without it two arms would share
//! generations and numbers in one tree, and each would be scored against the other's lessons.
//!
//! ## Why every arm needs its negative twin
//!
//! "A decision request was sent" does not show *where* the seed was read from, and "none was sent"
//! proves nothing by itself. Each claim is therefore paired with the run that must NOT consult:
//! a seed in the config home alone is **ignored** once a directory is named, and one arm's seed is
//! **invisible** to another arm. The defaults matter as much — an ordinary launch names no
//! directory and no arm, and must still read the config home exactly as before.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Text only a RECOVERY consultation sends (the domain's decision prompt).
const DECISION_MARKER: &str = "Choose which open option to take next";

/// Text only a directive (per-lesson) call sends — one per matched lesson inside `consult`.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// The lead's opening turn: a `Read` of a path that does not exist, so the call FAILS and the
/// recovery choice is raised.
const FAILING_READ: &str = "/nonexistent-640s4/absent.txt";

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

fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        let served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let consult = body.contains(DIRECTIVE_MARKER) || body.contains(DECISION_MARKER);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too and must not take the one-shot first turn. But a RECOVERY
                // CONSULT is also a `/v1/judge` call, and the reply below is chosen by body
                // marker — so a consult keeps the scripted path, and only a generic judge is
                // answered with an empty verdict here (it must still be pushed to `log`).
                if !consult && common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                let reply = if n == 0 {
                    failing_read_turn()
                } else if body.contains(DIRECTIVE_MARKER) {
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_MARKER) {
                    sse_text("A")
                } else {
                    sse_text("640-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch workspace AND config home (they are the same directory, so `project` is the
/// scratch name and the run's own config home is the default store root).
fn scratch_home(label: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-lessons-640-{}-{label}", std::process::id()));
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

/// The `(project, role)` the CLI computes. Project is the workspace directory's name; role is the
/// arm when one is named, else `actor`.
fn scope_for(home: &Path, arm: Option<&str>) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, arm.unwrap_or("actor").to_string())
}

/// Write the two-line seed (one generation, then its pointer) for `arm` into `dir`.
///
/// The name is the store's own injective `{project}~{role}~{domain}` scheme, and `role` is the arm,
/// which is exactly the separation this stage adds.
fn write_seed(dir: &Path, home: &Path, arm: Option<&str>) {
    let (project, role) = scope_for(home, arm);
    std::fs::create_dir_all(dir).expect("lessons dir");
    let generation = serde_json::json!({
        "record": "generation",
        "gen": 1,
        "lessons": [{
            "id": "l1",
            "when": "a call failed on the first ask with budget high",
            "lesson": "PREFER retry: retry once before changing approach",
            "prefer": "retry",
            "avoid": null,
            "stored_rank": 0,
        }],
        "from_failure": null,
        "trial": { "successes": 0, "tasks": 0, "matched_tasks": 0 },
    });
    let pointer = serde_json::json!({
        "record": "pointer",
        "scope": { "project": project, "role": role, "domain": "recovery" },
        "live": 1,
        "best": 1,
    });
    let body = format!(
        "{}\n{}\n",
        serde_json::to_string(&generation).unwrap(),
        serde_json::to_string(&pointer).unwrap()
    );
    std::fs::write(
        dir.join(format!("{project}~{role}~recovery.lessons.jsonl")),
        body,
    )
    .expect("write seed");
}

/// Where a run should find its seed, and the arm it should read as.
enum Seed {
    /// No seed at all — the ordinary cold start.
    None,
    /// Seed under the config home's own `lessons/` (the pre-existing location).
    ConfigHome { arm: Option<&'static str> },
    /// Seed in a directory named per run, as a batch mount would supply it.
    Mounted { arm: Option<&'static str> },
}

/// Drive one `--print` run and return `(request bodies, stderr)`.
fn drive(label: &str, gate: Option<&str>, seed: Seed) -> (Vec<String>, String) {
    let home = scratch_home(label);
    let mut mounted: Option<PathBuf> = None;
    match seed {
        Seed::None => {}
        Seed::ConfigHome { arm } => {
            write_seed(&home.join("lessons"), &home, arm);
        }
        Seed::Mounted { arm } => {
            // Deliberately OUTSIDE the config home: a store that only ever looked under the config
            // home would find nothing here, which is the whole failure this stage closes.
            let dir =
                std::env::temp_dir().join(format!("jack-mount-640-{}-{label}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            write_seed(&dir, &home, arm);
            mounted = Some(dir);
        }
    }
    let arm = match seed {
        Seed::None => None,
        Seed::ConfigHome { arm } | Seed::Mounted { arm } => arm,
    };

    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "640: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640",
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The scope must be decided by this test, not by a developer's exported lane.
        .env_remove("JACK_SAGE_ROLE");
    match gate {
        Some(value) => {
            command.env("JACK_REASONING_AGENT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_AGENT");
        }
    }
    match &mounted {
        Some(dir) => {
            command.env("JACK_LESSONS_DIR", dir);
        }
        None => {
            command.env_remove("JACK_LESSONS_DIR");
        }
    }
    match arm {
        Some(arm) => {
            command.env("JACK_REASONING_ARM", arm);
        }
        None => {
            command.env_remove("JACK_REASONING_ARM");
        }
    }
    // The workspace is the scratch home: it is the `project` in the scope and the directory the
    // `--trust-workspace` step recorded. Without this the child inherits the crate dir and the
    // workspace gate refuses the run before any request is made.
    command.current_dir(&home);
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "{label}: the run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows, stderr)
}

fn decision_requests(rows: &[String]) -> usize {
    rows.iter()
        .filter(|row| row.contains(DECISION_MARKER))
        .count()
}

/// THE POSITIVE ARM of the directory: a seed in a directory named per run is the one that is read.
///
/// Before this stage the root was fixed at `config-home/lessons`, so a mounted directory was
/// ignored and every fresh-container trial was a cold start.
#[test]
fn a_mounted_lessons_dir_is_where_the_run_reads() {
    let (rows, stderr) = drive("mounted", Some("1"), Seed::Mounted { arm: None });
    assert_eq!(
        decision_requests(&rows),
        1,
        "a seed in the directory named for this run must be found and consulted. stderr: {stderr}"
    );
    assert!(
        rows.iter().any(|row| row.contains(DIRECTIVE_MARKER)),
        "a consult spends one directive call per matched lesson before the decision"
    );
}

/// THE NEGATIVE TWIN of the directory: once a directory is named, the config home is NOT read.
///
/// This is what makes the positive arm evidence. If the run still fell back to the config home, the
/// positive arm would pass while the mount was doing nothing — the failure being fixed.
#[test]
fn a_named_dir_replaces_the_config_home_rather_than_falling_back_to_it() {
    // Seed the config home, then name an EMPTY directory: a fallback would still consult.
    let home = scratch_home("replace");
    write_seed(&home.join("lessons"), &home, None);
    let empty = std::env::temp_dir().join(format!("jack-mount-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).expect("empty mount");

    let (base_url, bodies) = serve();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "640: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640",
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_REASONING_AGENT", "1")
        .env("JACK_LESSONS_DIR", &empty)
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_ARM")
        .current_dir(&home)
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert_eq!(
        decision_requests(&rows),
        0,
        "the config home holds a seed but a DIFFERENT directory was named, so nothing is live — \
         a fallback to the config home would consult here. stderr: {stderr}"
    );
}

/// THE POSITIVE ARM of the arm: one arm's seed is what that arm reads.
#[test]
fn the_arm_reads_its_own_scope() {
    let (rows, stderr) = drive("arm-a", Some("1"), Seed::Mounted { arm: Some("arm-a") });
    assert_eq!(
        decision_requests(&rows),
        1,
        "arm-a's own seed must be live for arm-a. stderr: {stderr}"
    );
}

/// THE NEGATIVE TWIN of the arm: the same mounted directory read by a DIFFERENT arm finds nothing.
///
/// Without the arm in the scope, both arms share the file, share generations, and each is scored
/// against the other's lessons — the separation §12.6 requires.
#[test]
fn another_arm_does_not_see_this_arms_lessons() {
    // Seed for `arm-a`, then run as `arm-b` against the same directory.
    let home = scratch_home("arm-b");
    let dir = std::env::temp_dir().join(format!("jack-mount-ab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write_seed(&dir, &home, Some("arm-a"));

    let (base_url, bodies) = serve();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "640: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640",
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_REASONING_AGENT", "1")
        .env("JACK_LESSONS_DIR", &dir)
        .env("JACK_REASONING_ARM", "arm-b")
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home)
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert_eq!(
        decision_requests(&rows),
        0,
        "the only seed belongs to arm-a, so arm-b is a cold start — a shared scope would consult \
         here. stderr: {stderr}"
    );
}

/// THE DEFAULT, unchanged: naming neither a directory nor an arm still reads the config home.
///
/// This is what keeps an ordinary launch — and every existing hand-placed seed — byte-identical.
#[test]
fn the_config_home_is_still_the_default_with_no_dir_and_no_arm() {
    let (rows, stderr) = drive("default", Some("1"), Seed::ConfigHome { arm: None });
    assert_eq!(
        decision_requests(&rows),
        1,
        "with no directory and no arm named, the config home's own lessons are still read"
    );
    assert!(
        !stderr.contains("no pointer"),
        "a completed seed must not be reported as missing its pointer. stderr: {stderr}"
    );
}

/// The switch still governs: naming a directory must not arm the agent by itself.
#[test]
fn a_named_dir_does_not_arm_the_agent_on_its_own() {
    let (rows, stderr) = drive("mounted-off", None, Seed::Mounted { arm: None });
    assert_eq!(
        decision_requests(&rows),
        0,
        "the store can be told where to read without the reasoning switch being on. \
         stderr: {stderr}"
    );
}

/// THE COLD START: arming the agent with no seed anywhere consults nothing.
///
/// This is the arm that makes the mounted positive test evidence rather than coincidence — with the
/// switch ON and an empty store, zero decision requests prove the one above was caused by the seed
/// and not by the switch alone.
#[test]
fn an_armed_run_with_no_seed_consults_nothing() {
    let (rows, stderr) = drive("cold", Some("1"), Seed::None);
    assert_eq!(
        decision_requests(&rows),
        0,
        "the agent was armed but no lessons exist, so no decision call may be spent. stderr: {stderr}"
    );
}
