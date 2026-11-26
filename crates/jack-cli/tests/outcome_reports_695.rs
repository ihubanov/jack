//! #695 part B: the SHIPPED CLI tells the node what became of each recalled memory.
//!
//! Part A merged two halves that met nowhere: `jack_sage::outcome::attribute` turned a
//! `ChoiceResolution` into one verdict per recalled memory, and `HttpSageTransport::
//! report_memory_outcome` knew how to POST it. Neither had a production caller, so the node's
//! ranking never received one observation. This test drives the real binary and counts the reports
//! that leave it, so "the wiring exists" is a request a stub node actually received rather than a
//! call site read off the diff.
//!
//! ## What is real here, and what is a stub
//!
//! Real: the binary (`CARGO_BIN_EXE_jack`), the `--print` driver, the SAGE transport with its
//! signing and outcome route, and the journal replay that feeds `attribute`. Stub: the model
//! gateway (one text turn) and the node (a loopback listener that records each POST and answers).
//!
//! The node is made **provably Jack's own**, because that is the gate the transport refuses to
//! bypass: a sentinel in the scratch home records this process's pid and the stub's address, so
//! `owns_url` attaches instead of refusing.
//!
//! ## The measurement
//!
//! The journal is seeded with one **resolved** choice — a decision call picked `A` under a lesson
//! that `PREFER`red `A`, and the witness folded `progressed: true` — which `attribute` credits with
//! exactly one `helped` report for that lesson. The claims are then paired, because a count alone
//! proves nothing:
//!
//! * `JACK_SAGE_OUTCOME_RANKING=1` sends exactly one report, and it is `helped` for that lesson;
//! * the same seed with the switch unset sends **none** — the shipped default, which must stay
//!   byte-identical;
//! * a choice whose witness never resolved sends none either, so "reported" cannot be produced by
//!   a run that never found out what happened.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The lesson the seeded choice recalled, and the option it argued for.
const LESSON: &str = "l1";
const LABEL: &str = "A";

/// A fixed session id, so the journal path is known BEFORE the run and can be seeded. The CLI
/// requires a UUID; this one is well-formed and used by no other test.
const SESSION: &str = "00000000-0000-4000-8000-000000000695";

/// How long any single `jack` run may take before the test fails loudly.
const RUN_DEADLINE: Duration = Duration::from_secs(120);

// --------------------------------------------------------------------------------------------
// The model gateway stub
// --------------------------------------------------------------------------------------------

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

/// Read one whole HTTP request (headers + `Content-Length` body) off `sock`.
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

/// The request line's method and path, plus the body — enough to tell an outcome report from
/// anything else the surface sends at startup.
#[derive(Clone)]
struct Request {
    method: String,
    path: String,
    body: String,
}

fn request_of(raw: &[u8]) -> Request {
    let text = String::from_utf8_lossy(raw).to_string();
    let (head, body) = match text.find("\r\n\r\n") {
        Some(i) => (&text[..i], text[i + 4..].to_string()),
        None => (text.as_str(), String::new()),
    };
    let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
    Request {
        method: parts.next().unwrap_or_default().to_string(),
        path: parts.next().unwrap_or_default().to_string(),
        body,
    }
}

/// A loopback node: records every request, answers an outcome report with the node's counts and
/// anything else with an empty-but-well-formed recall envelope.
fn stub_node() -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
    let addr = listener.local_addr().expect("stub node addr");
    let seen: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let request = request_of(&raw);
                let is_outcome = request.path.contains("/outcome");
                log.lock().unwrap().push(request);
                let body = if is_outcome {
                    // The node's own shape: the counts it now holds for this memory.
                    r#"{"ok":true,"outcomes":{"helped":1,"hurt":0,"unused":0}}"#.to_string()
                } else {
                    // Everything else the surface may send at startup: an empty recall envelope is
                    // valid for every reader, so the run is never perturbed by the stub.
                    r#"{"memories":[],"results":[],"returned":0,"total":0}"#.to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("127.0.0.1:{}", addr.port()), seen)
}

// --------------------------------------------------------------------------------------------
// The scratch config home, the sentinel that makes the node Jack's own, and the journal seed
// --------------------------------------------------------------------------------------------

/// A per-arm scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-695b-{}-{label}", std::process::id()));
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
    // Canonical, because the run derives its project directory from `current_dir()` and the slug
    // comes from the resolved path — seeding through a symlinked path would name another dir.
    std::fs::canonicalize(&home).expect("canonical scratch home")
}

/// Record the stub as Jack's OWN node: `<home>/sage/jack-node.json`.
///
/// No `starttime` is written, which the ownership check reads as liveness-only — the pid is this
/// test process, which is alive for the whole run, and the stub answers on the recorded address.
fn write_sentinel(home: &Path, addr: &str) {
    let dir = home.join("sage");
    std::fs::create_dir_all(&dir).expect("sage home");
    let sentinel = serde_json::json!({
        "pid": std::process::id(),
        "addr": addr,
        "attachers": [],
    });
    std::fs::write(
        dir.join("jack-node.json"),
        serde_json::to_vec(&sentinel).expect("sentinel is JSON"),
    )
    .expect("write sentinel");
}

/// `<home>/projects/<slug>/<id>.graph.ndjson`, exactly as `SessionStore` derives it.
fn journal_path(home: &Path) -> PathBuf {
    let slug = home.to_string_lossy().replace('/', "-");
    home.join("projects")
        .join(slug)
        .join(format!("{SESSION}.graph.ndjson"))
}

/// The one resolved choice the run must report: a decision call picked `A`, the lesson `PREFER`red
/// it, and the witness folded `progressed`.
///
/// `with_witness: false` seeds the choice WITHOUT its outcome record — the run that never found out
/// what happened to the steer, which must report nothing rather than charge a `hurt` nobody saw.
fn write_journal(home: &Path, with_witness: bool) {
    let path = journal_path(home);
    std::fs::create_dir_all(path.parent().expect("journal dir")).expect("journal dir");
    let choice = serde_json::json!({
        "t": "choice",
        "seq": 0,
        "ts": 1,
        "domain": "recovery",
        "goal_id": "g1",
        "generation": 1,
        "options": [{"label": LABEL, "kind": "alternative", "description": "retry", "match_text": "retry the call"}],
        "completing": null,
        "prefilter": {"passed": true, "survivors": 1},
        "matched": [{"lesson_id": LESSON, "similarity": 0.91, "stored_rank": 0}],
        "directives": [{
            "label": LABEL,
            "verb": "prefer",
            "reason": "the retry is cheaper",
            "raw": "PREFER A: retry once before changing approach",
            "lesson_id": LESSON,
        }],
        "dropped": [],
        "removed": [],
        "pick": LABEL,
        "source": "decision-call",
        "fell_back": false,
        "decision_failed": false,
        "abstained": false,
        "abstain_reason": null,
        "calls": {"directive": 1, "decision": 1},
        "prompt_tokens": 10,
        "output_tokens": 2,
    });
    let mut body = format!("{}\n", serde_json::to_string(&choice).expect("choice JSON"));
    if with_witness {
        let witness = serde_json::json!({"t": "choice_outcome", "seq": 0, "progressed": true});
        body.push_str(&format!(
            "{}\n",
            serde_json::to_string(&witness).expect("witness JSON")
        ));
    }
    std::fs::write(&path, body).expect("write journal seed");
}

// --------------------------------------------------------------------------------------------
// Driving the binary
// --------------------------------------------------------------------------------------------

/// Run one `--print` turn over the stubs and return the requests the node received.
///
/// `ranking` is the `JACK_SAGE_OUTCOME_RANKING` value: `Some("1")` is the arm under test, `None` is
/// the shipped default and must be indistinguishable from "the wiring is not there".
fn drive(label: &str, ranking: Option<&str>, with_witness: bool) -> Vec<Request> {
    let home = scratch_home(label);
    let (addr, seen) = stub_node();
    write_sentinel(&home, &addr);
    write_journal(&home, with_witness);

    // The model gateway: one plain text turn, so the run ends after a single round.
    let gateway = TcpListener::bind("127.0.0.1:0").expect("bind model gateway");
    let gateway_addr = gateway.local_addr().expect("model gateway addr");
    std::thread::spawn(move || {
        for stream in gateway.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                let _ = read_full_request(&mut sock);
                let body = sse_text("695-B-ACK");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "695 part B: report the resolved choice",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-695b",
            "--max-turns",
            "1",
            "--session-id",
            SESSION,
        ])
        .env("JACK_BASE_URL", format!("http://{gateway_addr}"))
        // The stub node is Jack's own by the sentinel above; this is the only knob that names it.
        .env("JACK_SAGE_URL", format!("http://{addr}"))
        // These stubs have no judge, and the verify gate is default-on and fails closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // Neither gate belongs to this experiment; the recovery arm would add its own choices.
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_AGENT")
        .current_dir(&home);
    match ranking {
        Some(value) => {
            command.env(jack_sage::outcome::OUTCOME_RANKING_ENV, value);
        }
        None => {
            command.env_remove(jack_sage::outcome::OUTCOME_RANKING_ENV);
        }
    }

    let mut child = command.spawn().expect("spawn jack");
    let deadline = std::time::Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{label}: the run did not finish within {RUN_DEADLINE:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().expect("collect jack output");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let requests = (*seen.lock().unwrap()).clone();
    // Every arm must have actually reached the node, or "no outcome reports" would be a run that
    // never got its surface. The sentinel/enroll traffic is the proof the wire was live.
    assert!(
        !requests.is_empty(),
        "{label}: the run never reached the node, so nothing about reporting is proved. status: \
         {:?}\nstderr: {stderr}",
        out.status
    );
    assert!(
        !stderr.contains("refusing SAGE node"),
        "{label}: the stub node was refused as not Jack's own, so the arm tests nothing. \
         stderr: {stderr}"
    );
    requests
}

/// The outcome reports the node received, as `(path, body)`.
fn outcome_reports(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("POST") && r.path.contains("/outcome"))
        .map(|r| (r.path.clone(), r.body.clone()))
        .collect()
}

// --------------------------------------------------------------------------------------------
// The claims, each paired with its negative twin
// --------------------------------------------------------------------------------------------

/// The positive arm: with the switch on, a RESOLVED choice sends exactly the report `attribute`
/// computed — one `helped` for the lesson that picked the option taken.
#[test]
fn the_switch_on_sends_exactly_the_expected_outcome_report() {
    let requests = drive("on", Some("1"), true);
    let reports = outcome_reports(&requests);
    assert_eq!(
        reports.len(),
        1,
        "one resolved choice with one recalled lesson is exactly one report; got {reports:?}"
    );
    let (path, body) = &reports[0];
    assert_eq!(
        path,
        &format!("/v1/memory/{LESSON}/outcome"),
        "the report must address the recalled lesson's own memory id"
    );
    let parsed: serde_json::Value = serde_json::from_str(body).expect("report body is JSON");
    assert_eq!(
        parsed.get("outcome").and_then(|v| v.as_str()),
        Some("helped"),
        "the attempt progressed under a followed PREFER, so the picking lesson is CREDITED. \
         body: {body}"
    );
}

/// The negative arm: the shipped default sends nothing, so an ordinary launch is unchanged.
#[test]
fn the_switch_off_sends_no_outcome_report() {
    let requests = drive("off", None, true);
    let reports = outcome_reports(&requests);
    assert!(
        reports.is_empty(),
        "with JACK_SAGE_OUTCOME_RANKING unset nothing may be sent; got {reports:?}"
    );
    // A falsy value is off too: an exported `=0` must not arm it either.
    let requests_zero = drive("zero", Some("0"), true);
    assert!(
        outcome_reports(&requests_zero).is_empty(),
        "an explicit falsy switch is off"
    );
}

/// A choice whose witness never resolved reports NOTHING, even with the switch on.
///
/// This is the distinction the whole `Option` exists for: "did the steer work?" was never learned,
/// and inventing `progressed: false` would charge `hurt` to a lesson for a failure nobody observed.
#[test]
fn an_unresolved_choice_reports_nothing() {
    let requests = drive("nowitness", Some("1"), false);
    let reports = outcome_reports(&requests);
    assert!(
        reports.is_empty(),
        "a choice with no folded witness has no claim about progress, so it must be skipped; got \
         {reports:?}"
    );
}
