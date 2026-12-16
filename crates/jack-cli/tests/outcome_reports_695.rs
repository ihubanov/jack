//! #695: the SHIPPED CLI tells the node what became of each recalled memory, under the credit mode
//! it was configured with.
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
//! signing and outcome route, and the journal replay that feeds `attribute_in`. Stub: the model
//! gateway (one text turn) and the node (a loopback listener that records each POST and answers).
//!
//! The node is made **provably Jack's own**, because that is the gate the transport refuses to
//! bypass: a sentinel in the scratch home records this process's pid and the stub's address, so
//! `owns_url` attaches instead of refusing.
//!
//! ## The measurement, and why the seed carries TWO lessons
//!
//! The journal is seeded with one **resolved** choice in which two lessons were recalled and both
//! issued a directive that STOOD — `DECISIVE` `PREFER`red `A`, `OTHER` `PREFER`red `B` — a decision call
//! picked `A`, and the witness folded `progressed: true`.
//!
//! A single-lesson seed would make the two credit modes agree, and a test where both arms produce
//! the same output proves nothing about the switch: it would pass just as well if the switch were
//! ignored entirely. The second, obeyed-but-not-decisive lesson is what makes the modes observably
//! different on the wire:
//!
//! | mode | `DECISIVE` (picked A) | `OTHER` (preferred B, not taken) |
//! |------|-----------------------|---------------------------------|
//! | `attempt` (default) | `helped` — obeyed in a progressing attempt | `helped` — also obeyed |
//! | `choice` | `helped` — it picked the option taken | `unused` — it did not decide the path |
//!
//! So `attempt` sends two `helped` reports and `choice` sends one `helped` plus one `unused`.
//!
//! The claims are then paired, because a count alone proves nothing:
//!
//! * ranking on, credit unset (default `attempt`) — exactly two reports: `helped` to BOTH lessons;
//! * ranking on, credit `choice` — exactly two reports: `helped` to `DECISIVE` and `unused` to
//!   `OTHER`;
//! * ranking unset — **none**, whatever the credit switch says, so the shipped default stays
//!   byte-identical;
//! * a choice whose witness never resolved reports none either, in either mode, so "reported"
//!   cannot be produced by a run that never found out what happened.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The two lessons the seeded choice recalled, and the options they argued for.
///
/// The ids are SAGE-shaped, not Jack's local file-store labels (`l0`, `l1`, ...): #369 skips local
/// labels before any POST, so a fixture using those would send nothing and prove nothing about the
/// credit modes here.
const DECISIVE: &str = "mem-695-decisive";
const DECISIVE_LABEL: &str = "A";
const OTHER: &str = "mem-695-other";
const OTHER_LABEL: &str = "B";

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
    /// The HTTP status the stub answered — #369 asserts a local-only report is never sent, so no
    /// request may carry the 404 the real node gave `l0`.
    status: u16,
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
        status: 0,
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
                let mut request = request_of(&raw);
                let is_outcome = request.path.contains("/outcome");
                // The real node answered 404 for a local file-store label (`POST
                // /v1/memory/l0/outcome`); answer the same way when a bug lets one through, so the
                // #369 test can prove no such POST ever got made.
                let memory_id = request
                    .path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .nth(1)
                    .unwrap_or_default();
                let local_only = memory_id
                    .strip_prefix('l')
                    .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()));
                let (status, reason, body) = if is_outcome && local_only {
                    (
                        404,
                        "Not Found",
                        r#"{"detail":"memory not found"}"#.to_string(),
                    )
                } else if is_outcome {
                    // The node's own shape: the counts it now holds for this memory.
                    (
                        200,
                        "OK",
                        r#"{"ok":true,"outcomes":{"helped":1,"hurt":0,"unused":0}}"#.to_string(),
                    )
                } else {
                    // Everything else the surface may send at startup: an empty recall envelope is
                    // valid for every reader, so the run is never perturbed by the stub.
                    (
                        200,
                        "OK",
                        r#"{"memories":[],"results":[],"returned":0,"total":0}"#.to_string(),
                    )
                };
                request.status = status;
                log.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

/// The per-arm scratch config home path, before creation (and without deleting it again).
fn scratch_home_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("jack-695b-{}-{label}", std::process::id()))
}

/// The canonical path of a scratch home a previous arm created.
fn canonical_scratch_home(label: &str) -> PathBuf {
    std::fs::canonicalize(scratch_home_path(label)).expect("scratch home exists")
}

/// A per-arm scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = scratch_home_path(label);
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

/// The `starttime` (field 22) of `/proc/<pid>/stat`, read the way the CLI reads it.
///
/// Fields are taken after the LAST `)`, because `comm` may itself contain spaces and parens.
fn proc_starttime(pid: u32) -> u64 {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read stat");
    let rest = raw.rsplit_once(')').expect("stat has a comm field").1;
    rest.split_whitespace()
        .nth(19)
        .and_then(|f| f.parse().ok())
        .expect("starttime is field 22")
}

/// Record the stub as Jack's OWN node: `<home>/sage/jack-node.json`, naming a STAND-IN process.
///
/// The pid must NOT be this test process (#920). On teardown the CLI stops "the node" by the pid the
/// sentinel records, and the record used to carry `std::process::id()` with no `starttime` and no
/// `comm`. Liveness alone matched, so the SIGTERM landed on the harness itself: the run reported all
/// four ACKs and then died `signal: 15`, which CI read as a test failure.
///
/// So a real `sleep` stands in for the node and carries the full identity a real sentinel has —
/// pid, start time and name. The node is then genuinely a different process from the harness, and
/// the teardown signals it instead. The `Child` is returned for the caller to stop.
fn write_sentinel(home: &Path, addr: &str) -> Child {
    let stand_in = Command::new("sleep")
        .arg("300")
        .spawn()
        .expect("spawn a stand-in node process");
    let pid = stand_in.id();
    let dir = home.join("sage");
    std::fs::create_dir_all(&dir).expect("sage home");
    let sentinel = serde_json::json!({
        "pid": pid,
        "starttime": proc_starttime(pid),
        // `/proc/<pid>/comm` is what `ps`/`top` show, truncated to 15 bytes by the kernel. `sleep`
        // fits, so the CLI's recorded-name comparison matches it as-is.
        "comm": "sleep",
        "addr": addr,
        "attachers": [],
    });
    std::fs::write(
        dir.join("jack-node.json"),
        serde_json::to_vec(&sentinel).expect("sentinel is JSON"),
    )
    .expect("write sentinel");
    stand_in
}

/// `<home>/projects/<slug>/<id>.graph.ndjson`, exactly as `SessionStore` derives it.
fn journal_path(home: &Path) -> PathBuf {
    let slug = home.to_string_lossy().replace('/', "-");
    home.join("projects")
        .join(slug)
        .join(format!("{SESSION}.graph.ndjson"))
}

/// The one resolved choice the run must report, with a SECOND obeyed lesson that did not decide it.
///
/// Two lessons are recalled and both issue a directive that stands: `DECISIVE` PREFERs `A`,
/// `OTHER` PREFERs `B`. A decision call then picks `A`. That asymmetry is what makes the credit
/// modes distinguishable on the wire — under `attempt` both weren't just recalled, both were
/// OBEYED, so both are `helped`; under `choice` only `DECISIVE` picked the option taken, so
/// `OTHER` is `unused`. See the module docs.
///
/// `with_witness: false` seeds the choice WITHOUT its outcome record — the run that never found out
/// what happened to the steer, which must report nothing rather than charge a `hurt` nobody saw.
///
/// The ids are explicit so a test can drive a local-only label (`l0`) through the same real-binary
/// path as a SAGE memory id (#369).
fn write_journal_ids(home: &Path, with_witness: bool, decisive: &str, other: &str) {
    let path = journal_path(home);
    std::fs::create_dir_all(path.parent().expect("journal dir")).expect("journal dir");
    let choice = serde_json::json!({
        "t": "choice",
        "seq": 0,
        "ts": 1,
        "domain": "recovery",
        "goal_id": "g1",
        "generation": 1,
        "options": [
            {"label": DECISIVE_LABEL, "kind": "alternative", "description": "retry", "match_text": "retry the call"},
            {"label": OTHER_LABEL, "kind": "alternative", "description": "rewrite", "match_text": "rewrite the call"},
        ],
        "completing": null,
        "prefilter": {"passed": true, "survivors": 2},
        "matched": [
            {"lesson_id": decisive, "similarity": 0.91, "stored_rank": 0},
            {"lesson_id": other, "similarity": 0.74, "stored_rank": 1},
        ],
        "directives": [
            {
                "label": DECISIVE_LABEL,
                "verb": "prefer",
                "reason": "the retry is cheaper",
                "raw": "PREFER A: retry once before changing approach",
                "lesson_id": decisive,
            },
            {
                "label": OTHER_LABEL,
                "verb": "prefer",
                "reason": "the rewrite is safer",
                "raw": "PREFER B: rewrite the call rather than retry it",
                "lesson_id": other,
            },
        ],
        "dropped": [],
        "removed": [],
        "pick": DECISIVE_LABEL,
        "source": "decision-call",
        "fell_back": false,
        "decision_failed": false,
        "abstained": false,
        "abstain_reason": null,
        "calls": {"directive": 2, "decision": 1},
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
/// `ranking` is the `JACK_SAGE_OUTCOME_RANKING` value: `Some("1")` is the arm under test and a falsy
/// spelling is the off arm — since #76 the switch is ON when the variable is absent, so the off arm
/// names `"0"` rather than omitting it.
///
/// `credit` is the `JACK_SAGE_OUTCOME_CREDIT` value: `None` leaves the switch unset, which must mean
/// the shipped default `attempt`.
fn drive(
    label: &str,
    ranking: Option<&str>,
    credit: Option<&str>,
    with_witness: bool,
) -> Vec<Request> {
    drive_with_ids(label, ranking, credit, with_witness, DECISIVE, OTHER)
}

fn drive_with_ids(
    label: &str,
    ranking: Option<&str>,
    credit: Option<&str>,
    with_witness: bool,
    decisive: &str,
    other: &str,
) -> Vec<Request> {
    let home = scratch_home(label);
    let (addr, seen) = stub_node();
    // The stand-in the sentinel names, so the teardown has something other than the harness to
    // signal. Reaped at the end of this arm either way.
    let mut stand_in = write_sentinel(&home, &addr);
    write_journal_ids(&home, with_witness, decisive, other);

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
    match credit {
        Some(value) => {
            command.env(jack_sage::outcome::OUTCOME_CREDIT_ENV, value);
        }
        None => {
            command.env_remove(jack_sage::outcome::OUTCOME_CREDIT_ENV);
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
    // Reap the stand-in: `wait` also proves the CLI left it alone, since a stopped stand-in returns
    // its SIGTERM status here rather than needing the `kill` below.
    if matches!(stand_in.try_wait(), Ok(None)) {
        let _ = stand_in.kill();
    }
    let _ = stand_in.wait();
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

/// The outcome reports the node received, as `(memory id, outcome)` pairs.
///
/// The pair is what the claims are stated in: a count alone cannot tell a `helped` to the wrong
/// lesson from the right one, and the whole point of the switch is WHICH lesson gets the credit.
/// Each pair is read out of the request path (`/v1/memory/<id>/outcome`) and its JSON body, so an
/// assertion on it is an assertion on the wire.
fn outcome_reports(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("POST") && r.path.contains("/outcome"))
        .map(|r| {
            // `/v1/memory/{memory_id}/outcome` — the id is the segment before the last.
            let memory = r
                .path
                .trim_end_matches('/')
                .rsplit('/')
                .nth(1)
                .unwrap_or_default()
                .to_string();
            let body: serde_json::Value =
                serde_json::from_str(&r.body).unwrap_or_else(|_| serde_json::json!({}));
            let outcome = body
                .get("outcome")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            (memory, outcome)
        })
        .collect()
}

/// The reports as a sorted `(memory, outcome)` list, so an assertion is order-independent and an
/// extra or missing report is always visible rather than masked by a positional compare.
fn sorted_pairs(requests: &[Request]) -> Vec<(String, String)> {
    let mut pairs = outcome_reports(requests);
    pairs.sort();
    pairs
}

// --------------------------------------------------------------------------------------------
// The claims, each paired with its negative twin
// --------------------------------------------------------------------------------------------

/// **Attempt mode is the default.** With the ranking switch on and the credit switch UNSET, the
/// resolved choice reports a verdict for BOTH obeyed lessons — that is what "attempt-level" means,
/// and it is the reading a launch that never heard of `JACK_SAGE_OUTCOME_CREDIT` must get.
///
/// Both assertions can fail independently: an implementation that stayed on the merged choice rule
/// sends `unused` for `OTHER` and fails the first; one that reports nobody fails both; one that reports
/// some other lesson fails on the id.
#[test]
fn the_default_credit_mode_is_attempt_and_credits_both_obeyed_lessons() {
    let requests = drive("attempt", Some("1"), None, true);
    assert_eq!(
        sorted_pairs(&requests),
        vec![
            (DECISIVE.to_string(), "helped".to_string()),
            (OTHER.to_string(), "helped".to_string()),
        ],
        "with the credit switch unset the default is attempt mode: both OBEYED lessons are credited \
         with the progressing attempt. reports: {:?}",
        outcome_reports(&requests)
    );
}

/// **Choice mode is still reachable, and behaves as the merged rule did.** Same seed, same resolved
/// witness, `JACK_SAGE_OUTCOME_CREDIT=choice`: only the lesson that PICKED the option taken is
/// credited, and the lesson that was obeyed but argued for another option is `unused`.
///
/// This is the assertion that makes the arm above a measurement rather than a coincidence: the two
/// arms feed identical journals and differ ONLY in the switch, and `OTHER`'s outcome flips from
/// `helped` to `unused` between them.
#[test]
fn choice_credit_mode_credits_only_the_lesson_that_picked() {
    let requests = drive("choice", Some("1"), Some("choice"), true);
    assert_eq!(
        sorted_pairs(&requests),
        vec![
            (DECISIVE.to_string(), "helped".to_string()),
            (OTHER.to_string(), "unused".to_string()),
        ],
        "choice mode credits only the lesson whose PREFER picked the option taken; the other obeyed \
         lesson is `unused`, never `helped`. reports: {:?}",
        outcome_reports(&requests)
    );
}

/// The negative arm: the switch explicitly off sends nothing, in EITHER credit mode. Since #76 the
/// switch is ON when the variable is absent, so an unset arm would be the treatment arm.
#[test]
fn the_switch_off_sends_no_outcome_report_in_either_credit_mode() {
    for credit in [None, Some("attempt"), Some("choice")] {
        let requests = drive(
            &format!("off-{}", credit.unwrap_or("unset")),
            Some("0"),
            credit,
            true,
        );
        let reports = outcome_reports(&requests);
        assert!(
            reports.is_empty(),
            "with JACK_SAGE_OUTCOME_RANKING=0 nothing may be sent (credit={credit:?}); got \
             {reports:?}"
        );
    }
    // A falsy value is off too: an exported `=0` must not arm it either.
    let requests_zero = drive("zero", Some("0"), None, true);
    assert!(
        outcome_reports(&requests_zero).is_empty(),
        "an explicit falsy switch is off"
    );
}

/// A choice whose witness never resolved reports NOTHING, even with the switch on — in BOTH credit
/// modes.
///
/// This is the distinction the whole `Option` exists for: "did the steer work?" was never learned,
/// and inventing `progressed: false` would charge `hurt` to a lesson for a failure nobody observed.
/// Attempt mode is the arm that matters here: it credits by the attempt's result, so a mode that
/// defaulted the missing witness to `false` would blame both lessons — and this test would catch it.
#[test]
fn an_unresolved_choice_reports_nothing_in_either_credit_mode() {
    for credit in [None, Some("choice")] {
        let requests = drive(
            &format!("nowitness-{}", credit.unwrap_or("unset")),
            Some("1"),
            credit,
            false,
        );
        let reports = outcome_reports(&requests);
        assert!(
            reports.is_empty(),
            "a choice with no folded witness has no claim about progress, so it must be skipped \
             (credit={credit:?}); got {reports:?}"
        );
    }
}

/// #369: a recalled lesson whose id is Jack's own local file-store label (`l0`, `l3`, ...) is not a
/// SAGE memory id. Sending one produced 20/20 404s (`POST /v1/memory/l0/outcome`). The shipped CLI
/// must skip such labels: no POST leaves, no 404 comes back, and the tally records the skips for
/// the `jack vitals` row.
#[test]
fn local_only_lesson_ids_are_skipped_with_zero_posts_and_no_404() {
    let label = "local-only";
    let requests = drive_with_ids(label, Some("1"), None, true, "l0", "l3");
    let outcome_posts = outcome_reports(&requests);
    assert!(
        outcome_posts.is_empty(),
        "local-only lesson ids must never be POSTed to the node: {outcome_posts:?}"
    );
    let not_found: Vec<_> = requests
        .iter()
        .filter(|r| r.status == 404)
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert!(
        not_found.is_empty(),
        "no local-only outcome report may provoke a 404: {not_found:?}"
    );
    let tally_path = canonical_scratch_home(label).join("outcome-tally.json");
    let tally: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&tally_path).expect("the local-only arm must persist a tally"),
    )
    .expect("tally is JSON");
    assert_eq!(tally["accepted"], serde_json::json!(0));
    assert_eq!(tally["refused"], serde_json::json!(0));
    assert_eq!(
        tally["skipped_no_memory_id"],
        serde_json::json!(2),
        "two local-only lessons recalled means two skips, not two sends: {tally}"
    );
}
