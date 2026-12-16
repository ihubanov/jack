//! #640 note 36788: the INERT consult — the 41 % of recovery consults that fired and then did
//! nothing, and the switch that makes them produce a decision.
//!
//! The architect's re-run analysis counted 14 of 34 recovery consults as inert: the window fired,
//! the lesson set was read, and then the choice produced no pick, no removal and no standing
//! directive — so the loop took exactly the path it would have taken with the agent off. At those
//! points the two arms of the A/B were the same run, and the journal could not say so.
//!
//! The mechanism is not a bug in the matcher; it is the domain's declared policy. The recovery
//! domain declares `WhenNoDirective::TodaysPath` (§8.1 / N1): when no directive stands, the choice
//! goes back to today's path and **no decision call is made**. A lesson set whose directives are all
//! refused or answered `not relevant` therefore lands on exactly the agent-off path.
//!
//! Two things are tested here, against the SHIPPED binary over a mock gateway:
//!
//! 1. **The record and the journal now say so.** Every choice carries an `inert_reason` code (one of
//!    the seven [`ChoiceRecord::INERT_CODES`]), written unconditionally so a run reports its own
//!    dilution whether or not any switch is on, and [`jack_graph::Graph::inert_counts`] derives the
//!    run's tally from the folded records. Asserted on a REAL journal file written by `jack --print`.
//! 2. **The behaviour switch converts the count into a decision.** `JACK_REASONING_INERT_DECISION_CALL`
//!    arms the decision call on a directive-less choice, with `(none)` as the instructions — the
//!    control arm the spec already scores. Same seed, same mock, one variable: the switch.
//!
//! Every arm has its negative twin, because "a decision request was sent" is not evidence the
//! switch caused it and "no decision request" is not evidence of anything on its own:
//!
//! * the switch OFF is the shipped default and must stay on the inert path — no decision call, and
//!   the record names `nothing-relevant`;
//! * the switch ON makes exactly that call and the record stops being inert;
//! * the whole agent OFF writes no choice record at all, so the tally cannot be a number the test
//!   itself produced.
//!
//! The observable is the recovery domain's DECISION prompt, which nothing but a consultation sends.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_graph::choice::{ChoiceRecord, InertCounts};

/// Text only a directive (per-lesson) call sends — one call per matched lesson inside `consult`.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// Text only a recovery DECISION call sends. This is the measurement: it is the call the inert
/// consult does not make, and the call the switch makes it take.
const DECISION_MARKER: &str = "Choose which open option to take next";

/// The lead's opening turn reads a path that is not there, so the tool call FAILS and the recovery
/// choice is raised.
const FAILING_READ: &str = "/nonexistent-640-inert/absent.txt";

/// The directive answer that produces the inert consult: a spent call that issues no proposal.
///
/// This is the note's shape — the lessons WERE asked and declined — which is what separates
/// `nothing-relevant` from a cold start. The pre-filter passes (the lesson declares a kind on the
/// table), so the call is made, and then nothing stands.
const NOT_RELEVANT_REPLY: &str = "not relevant";

/// A TOOL round whose call will fail: `Read` on a path that is not there.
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

/// A plain text turn, so the lead can end once the tool round is over.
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

/// A loopback gateway: the opening turn is the failing `Read`, and every later request is answered
/// as what it IS. The directive call declines, which is the fixture that produces the inert consult;
/// a decision call (reached only when the switch arms it) answers a label.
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
                    // The spent call that issues no proposal: this is the note's 41 %.
                    sse_text(NOT_RELEVANT_REPLY)
                } else if body.contains(DECISION_MARKER) {
                    // "A" is the recovery domain's first option — the pick the inert consult never
                    // reaches and the switch does.
                    sse_text("A")
                } else {
                    sse_text("640-inert-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-reasoning-inert-640-{}-{label}",
        std::process::id()
    ));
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

/// The `(project, role)` the CLI computes for `home`, read off the fixture rather than restated so
/// this cannot silently disagree with `turn::reasoning_scope`.
///
/// Project is the workspace directory's name; role is `actor` when the fleet exported no lane and no
/// arm, which the driver below guarantees by unsetting both.
fn seed_scope(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed: one generation holding ONE lesson, then the pointer that makes it live.
///
/// The lesson declares `retry`, which is on the table at a recovery choice, so the pre-filter passes
/// and a directive call is made — the difference between "asked and declined" and "never asked".
///
/// A generation with no pointer is invisible to every later run, which is why the pointer is written
/// here and not left to a second step.
fn write_seed(home: &Path) {
    let (project, role) = seed_scope(home);
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).expect("lessons dir");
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
        serde_json::to_string(&generation).expect("generation JSON"),
        serde_json::to_string(&pointer).expect("pointer JSON"),
    );
    std::fs::write(
        dir.join(format!("{project}~{role}~recovery.lessons.jsonl")),
        body,
    )
    .expect("write seed");
}

/// Which switches a run is driven with.
struct Arms<'a> {
    /// `JACK_REASONING_AGENT`, or `None` to unset it. `None` is the shipped default.
    agent: Option<&'a str>,
    /// `JACK_REASONING_INERT_DECISION_CALL`, or `None` to unset it. That is the shipped default.
    inert_decision_call: Option<&'a str>,
}

/// Drive one `--print` run in a FRESH home seeded with the inert fixture, and return
/// `(request bodies, stderr, home)`.
fn drive(label: &str, arms: Arms<'_>) -> (Vec<String>, String, PathBuf) {
    let home = scratch_home(label);
    write_seed(&home);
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
        // These scripted stubs have no judge; the gate is default-on and fails closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The role is part of the seed's scope, and the arm is the role's first slot: a developer's
        // exported lane or arm must not move where the seed is read from.
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_ARM")
        .current_dir(&home);
    for (key, value) in [
        ("JACK_REASONING_AGENT", arms.agent),
        (
            "JACK_REASONING_INERT_DECISION_CALL",
            arms.inert_decision_call,
        ),
    ] {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // Bound before returning: the lock guard is a temporary, and letting it drop at the end of the
    // block would drop the `MutexGuard` after `bodies` — E0597.
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "{label}: the run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows, stderr, home)
}

fn has_marker(rows: &[String], marker: &str) -> bool {
    rows.iter().any(|row| row.contains(marker))
}

/// How many recovery DECISION calls the run spent. Only the recovery domain's decision prompt is
/// matched, and only `consult` sends it, so this is the measurement rather than a proxy.
fn decision_requests(rows: &[String]) -> usize {
    rows.iter()
        .filter(|row| row.contains(DECISION_MARKER))
        .count()
}

/// Every `<id>.graph.ndjson` under the scratch home's project dirs.
///
/// The journal's own layout (`<config-home>/projects/<slug>/<id>.graph.ndjson`) is the durable
/// surface a resumed session reads, so reading it here is reading what the next run would.
fn graph_journals(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(dirs) = std::fs::read_dir(home.join("projects")) else {
        return found;
    };
    for entry in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".graph.ndjson"))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Fold the run's journals and return every **recovery** choice record they hold.
///
/// Scoped to the recovery domain so a second domain recording its own choices could not be read as
/// this fixture's. A run expected to record nothing returns an empty vector, which is the negative
/// twin's assertion rather than a missing file.
fn recovery_choices(home: &Path) -> Vec<ChoiceRecord> {
    let mut records = Vec::new();
    for path in graph_journals(home) {
        let graph = jack_graph::Journal::new(path.clone())
            .replay()
            .unwrap_or_else(|err| panic!("the journal at {path:?} must fold: {err}"));
        records.extend(
            graph
                .choices()
                .iter()
                .filter(|record| record.domain == "recovery")
                .cloned(),
        );
    }
    records
}

/// The run's inert tally, derived from the folded journal exactly as a harness would read it.
///
/// This goes through [`jack_graph::Graph::inert_counts`] rather than counting the records by hand:
/// the point of the feature is that the RUN can report its own dilution from its own journal, so a
/// test that re-derived the number itself would pass even if the production derivation were wrong.
///
/// Every journal the run wrote is folded and the graphs' tallies are summed, because a persisted
/// `--print` run may leave more than one file and the count must not depend on which is first.
fn inert_tally(home: &Path) -> InertCounts {
    let mut total = InertCounts::default();
    let journals = graph_journals(home);
    assert!(
        !journals.is_empty(),
        "a persisted `--print` run must leave a graph journal under {home:?}"
    );
    for path in journals {
        let graph = jack_graph::Journal::new(path.clone())
            .replay()
            .unwrap_or_else(|err| panic!("the journal at {path:?} must fold: {err}"));
        let counts = graph.inert_counts();
        total.consults = total.consults.saturating_add(counts.consults);
        total.inert = total.inert.saturating_add(counts.inert);
        for (reason, n) in counts.by_reason {
            let slot = total.by_reason.entry(reason).or_insert(0);
            *slot = slot.saturating_add(n);
        }
    }
    total
}

/// THE HEADLINE: the shipped default consults, produces nothing, and the RECORD says so.
///
/// This is #640 note 36788's 41 % reproduced on demand: the gate is on, a live lesson set is read,
/// a directive call is spent — and then no directive stands, so the domain hands the choice back to
/// today's path and no decision call is made. Before this change the journal could not distinguish
/// that from a consult that had produced a pick.
#[test]
fn the_consult_that_produces_nothing_is_recorded_as_inert() {
    let (rows, stderr, home) = drive(
        "inert-default",
        Arms {
            agent: Some("1"),
            inert_decision_call: None,
        },
    );

    // The fixture reached the mechanism: the directive call was spent, which is what separates
    // "asked and declined" from a cold scope.
    assert!(
        has_marker(&rows, DIRECTIVE_MARKER),
        "a live set with an eligible lesson must spend one directive call before the decision. \
         stderr: {stderr}"
    );
    // The skip the note measured: no decision call, by the domain's declared policy.
    assert_eq!(
        decision_requests(&rows),
        0,
        "recovery declares `WhenNoDirective::TodaysPath`, so a directive-less choice makes no \
         decision call while the new switch is off. stderr: {stderr}"
    );

    // The journal now says WHY, instead of leaving the two arms looking identical.
    let records = recovery_choices(&home);
    assert_eq!(
        records.len(),
        1,
        "one failed call raises one recovery choice, and every choice is a journal record. \
         journals: {:?}",
        graph_journals(&home)
    );
    let record = &records[0];
    assert!(
        record.pick.is_none() && record.removed.is_empty() && record.directives.is_empty(),
        "this is the inert shape: no pick, no removal, no standing directive"
    );
    assert!(record.is_inert(), "the record's own predicate must agree");
    assert_eq!(
        record.inert_reason.as_deref(),
        Some(ChoiceRecord::INERT_NOTHING_RELEVANT),
        "the code must name the skip, not leave it to be inferred from absent fields. record: {}",
        record.to_value()
    );
    assert_eq!(
        record.calls.directive, 1,
        "the spent directive call is recorded, so the inert consult is not confused with a free one"
    );
    assert_eq!(
        record.calls.decision, 0,
        "no decision call is made on this path — that is the whole finding"
    );

    // And the run's TALLY is derivable from the journal alone, which is what "every run reports
    // them" requires: a harness reads this without the process that wrote it.
    let counts = inert_tally(&home);
    assert_eq!(
        counts.consults, 1,
        "one choice was recorded, so the ratio has a denominator of one"
    );
    assert_eq!(counts.inert, 1, "the one choice is inert");
    assert_eq!(
        counts
            .by_reason
            .get(ChoiceRecord::INERT_NOTHING_RELEVANT)
            .copied(),
        Some(1),
        "the reasons are broken out by code, so a run can say why it was diluted. counts: {:?}",
        counts.by_reason
    );
    assert_eq!(
        counts.share(),
        Some(1.0),
        "one inert choice of one is a share of 1.0"
    );
}

/// THE FIX: `JACK_REASONING_INERT_DECISION_CALL=1` makes the very same consult pick.
///
/// Same seed, same mock, same prompt — one variable. The decision call that the domain's declared
/// policy skips is made with `(none)` as the instructions, and the record stops being inert. That is
/// what turns the note's 41 % from a known dilution into an arm that can be judged.
#[test]
fn the_switch_makes_the_inert_consult_produce_a_decision() {
    let (rows, stderr, home) = drive(
        "inert-armed",
        Arms {
            agent: Some("1"),
            inert_decision_call: Some("1"),
        },
    );

    assert_eq!(
        decision_requests(&rows),
        1,
        "with the switch on, the directive-less choice must spend exactly one decision call. \
         stderr: {stderr}"
    );

    let records = recovery_choices(&home);
    assert_eq!(records.len(), 1, "still one choice, and still one record");
    let record = &records[0];
    assert_eq!(
        record.calls.decision, 1,
        "the call the default skips is the call this switch makes"
    );
    assert_eq!(
        record.pick.as_deref(),
        Some("A"),
        "the mock answered a label, so the choice now produces a pick. record: {}",
        record.to_value()
    );
    assert!(
        !record.is_inert(),
        "a choice that picked is not inert, and the predicate must follow the same definition \
         the tally uses"
    );
    assert_eq!(
        record.inert_reason, None,
        "no reason is recorded for a choice that produced something"
    );

    let counts = inert_tally(&home);
    assert_eq!(counts.consults, 1, "one choice recorded");
    assert_eq!(
        counts.inert, 0,
        "the arm the switch fixes reports zero dilution, which is the A/B's question answered"
    );
    assert_eq!(counts.share(), Some(0.0), "nothing inert of one consult");
    assert!(
        !counts
            .by_reason
            .contains_key(ChoiceRecord::INERT_NOTHING_RELEVANT),
        "the reason that described the default must be gone, not merely outnumbered. counts: {:?}",
        counts.by_reason
    );
}

/// THE NEGATIVE TWIN: with the agent off there is no choice record at all.
///
/// Without this arm the tally could be a number the test produced: the inert record above is only
/// evidence that the WINDOW wrote it if a run whose window is off writes nothing.
#[test]
fn the_agent_off_records_no_choice_and_reports_no_consult() {
    let (rows, stderr, home) = drive(
        "inert-off",
        Arms {
            agent: None,
            inert_decision_call: Some("1"),
        },
    );

    assert!(
        !has_marker(&rows, DIRECTIVE_MARKER),
        "with the gate off nothing reads the store, so no directive call exists. stderr: {stderr}"
    );
    assert_eq!(
        decision_requests(&rows),
        0,
        "the inert switch alone arms nothing: it is a rule inside a consultation, and with the gate \
         off there is no consultation. stderr: {stderr}"
    );
    assert!(
        recovery_choices(&home).is_empty(),
        "an unarmed run must record no recovery choice at all, or the tally would count a choice \
         that was never raised"
    );
}
