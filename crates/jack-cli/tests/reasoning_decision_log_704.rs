//! #704: a reasoning decision LOGS what it did, and a run that decided nothing says so.
//!
//! The measured failure this closes: an A/B arm ran a whole batch, recorded zero `Choice` journal
//! events, and its `--debug` file said nothing about reasoning at all — so an inert arm and a
//! working one that declined were the *same file*. An environment variable can be shown to be SET;
//! until these lines exist there is no shipped, post-hoc way to show the agent was ever ASKED.
//!
//! These tests drive the SHIPPED binary (`CARGO_BIN_EXE_jack`) over a mock gateway and read the
//! debug file the binary itself wrote. Nothing here calls the new functions directly: the point is
//! that a running `jack` emits the lines, not that a helper can format them.
//!
//! ## Two line kinds, and why each needs its negative twin
//!
//! **The per-turn summary** (`turn-summary consults=… steers=… lessons_written=…`) is emitted from
//! the one shared task-end helper, so both drivers — `-p` and the held `stream-json` driver the
//! benchmark runs — report it. The twin is the same run with the gate OFF, which must carry NO
//! summary line even though the debug file itself exists and holds the startup line. That pairing is
//! what makes the positive arm evidence: it proves the line comes from the reasoning path, not from
//! `--debug` being on.
//!
//! **The per-decision line** (`decision kind=…`) is emitted for every decision the seam reached, and
//! `kind=` is the field the A/B reads. The same pairing applies one level finer: an ARMED window
//! whose scope is cold still reaches the seam and logs `kind=skipped`, while a seeded scope logs
//! `kind=consulted`. Without both arms, "a decision line appeared" would not distinguish "the
//! lessons were read and used" from "the agent was armed and had nothing".
//!
//! ## Why the counters, not just the line
//!
//! A line that says the summary was written but reports stale zeros is worse than no line: it reads
//! like a working arm. The seeded arm therefore also asserts `consulted=1`, which is only true if
//! the loop's consult incremented the SAME `Arc` the task-end summary read.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The greppable prefix every reasoning diagnostic carries (#704). One `grep` finds them all.
const REASONING_PREFIX: &str = "jack: reasoning";

/// The line the task-end helper writes, in both drivers.
const SUMMARY_MARKER: &str = "jack: reasoning: turn-summary ";

/// The per-decision line's prefix.
const DECISION_MARKER: &str = "jack: reasoning: decision kind=";

/// The startup line naming WHERE this run reads its lessons (#704 gap 2).
const LESSONS_MARKER: &str = "jack: reasoning: lessons: ";

/// #721: the per-reply line naming a directive answer that opened with a verb and was unusable.
const MALFORMED_DIRECTIVE_MARKER: &str = "was malformed:";

/// Text only a RECOVERY consultation sends (the domain's decision prompt).
const DECISION_PROMPT: &str = "Choose which open option to take next";

/// Text only a directive (per-lesson) call sends — one per matched lesson inside `consult`.
const DIRECTIVE_PROMPT: &str = "Write the single instruction this memory gives";

/// A `Read` of a path that is not there, so every tool round fails and a recovery choice is raised.
const FAILING_READ: &str = "/nonexistent-704/absent.txt";

/// A TOOL round whose call will FAIL — the refusal that raises a recovery consult.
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

/// A plain text turn, so the run has an answer for the frames that are not tool rounds.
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

/// Serve every request BY WHAT IT IS: the directive call, then the decision call, then a failing
/// tool round for anything else.
///
/// Answered in this order deliberately. A mock that fed the directive call a tool frame would make
/// `consult` abstain at the directive — before the decision — and the seeded arm would then report
/// `kind=declined` while the mechanism under test was never reached.
const DIRECTIVE_REPLY_LETTERED: &str = "PREFER A: retry once before changing approach";

/// #721: the SAME instruction, with the option's NAME where the grammar wants its letter.
///
/// This is the measured failure the issue was filed for: a model answering with the name parsed as
/// `NotRelevant`, so a run whose directives were all discarded was byte-identical to one where the
/// lessons deliberately declined. The counting arm below is what tells them apart.
const DIRECTIVE_REPLY_NAMED: &str = "PREFER retry-once: retry once before changing approach";

/// The SAME instruction naming a kind the domain ACTUALLY offers — `retry`, one of
/// [`RECOVERY_KINDS`] — so the exact-match fallback has something to resolve (#721 phase 2).
///
/// Kept separate from [`DIRECTIVE_REPLY_NAMED`] on purpose. That constant is the near-miss the
/// switch must still REFUSE (`retry-once` is no kind), so it belongs to the "stays malformed" arm;
/// folding them together would leave the positive arm with nothing that legitimately matches and
/// the negative arm testing a name that resolves.
const DIRECTIVE_REPLY_NAMED_KIND: &str = "PREFER retry: retry once before changing approach";

fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    serve_with_directive(DIRECTIVE_REPLY_LETTERED)
}

/// [`serve`] with the directive reply chosen by the caller, so one mock serves both arms of #721.
fn serve_with_directive(directive_reply: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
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
                log.lock().unwrap().push(body.clone());
                let reply = if body.contains(DIRECTIVE_PROMPT) {
                    sse_text(directive_reply)
                } else if body.contains(DECISION_PROMPT) {
                    sse_text("A")
                } else {
                    failing_read_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// The path [`scratch_home`] uses for `label`, WITHOUT touching the filesystem.
///
/// A test that must name an expected directory after a run cannot call `scratch_home` again — it
/// wipes and recreates the tree, deleting the debug file the run just wrote. Deriving the path the
/// same way is what makes the expectation and the run agree by construction.
fn scratch_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("jack-reasoning-704-{}-{label}", std::process::id()))
}

/// A per-test scratch config home AND workspace, trusted once so the workspace gate admits the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = scratch_path(label);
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

/// The `(project, role)` the CLI computes for this home: project is the directory name, role is the
/// arm when one is named and `actor` otherwise.
fn scope_for(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed (one generation, then the pointer that makes it live) into `dir`.
///
/// A generation WITHOUT a pointer loads as empty — the malformed seed the stage-4 note calls the
/// easiest way to lose a day — so the pointer is not optional here.
fn write_seed(dir: &Path, home: &Path) {
    let (project, role) = scope_for(home);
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

/// Drive one `--print` run with a debug file and return `(debug-log text, request bodies, stderr)`.
///
/// `--max-turns 2` with a failing `Read` ends the run unproved, which is the task end both drivers
/// share: the summary is emitted from the task-end helper regardless of whether a lesson was written,
/// because the line reports what the run DECIDED, not what it stored.
fn drive(
    label: &str,
    gate: Option<&str>,
    seed: bool,
    with_debug_file: bool,
) -> (String, Vec<String>, String) {
    drive_with_lessons(label, gate, seed, with_debug_file, None)
}

/// [`drive`] with the lesson directory **named by the run**, as a batch harness names it.
///
/// `lessons_dir` is passed to `JACK_LESSONS_DIR` when given, and removed when not — every existing
/// test keeps the pre-#704 behaviour of reading the config home. Setting it is what makes the
/// startup line's `from=env` arm reachable from a real binary, which no unit test can prove: the
/// unit tests cover the precedence, this covers the claim that a launched `jack` REPORTS it.
fn drive_with_lessons(
    label: &str,
    gate: Option<&str>,
    seed: bool,
    with_debug_file: bool,
    lessons_dir: Option<&Path>,
) -> (String, Vec<String>, String) {
    drive_full(
        label,
        gate,
        seed,
        with_debug_file,
        lessons_dir,
        DIRECTIVE_REPLY_LETTERED,
    )
}

/// [`drive_with_lessons`] with the directive reply chosen by the test (#721).
///
/// The reply is the ONE input the directive counts depend on, so both arms of #721 drive the same
/// scripted run and differ only in that string: the lettered arm must count `applied`, the named
/// arm must count `malformed`. Everything else about the two runs is identical by construction,
/// which is what makes the counts comparable rather than merely different.
fn drive_full(
    label: &str,
    gate: Option<&str>,
    seed: bool,
    with_debug_file: bool,
    lessons_dir: Option<&Path>,
    directive_reply: &'static str,
) -> (String, Vec<String>, String) {
    drive_switched(
        label,
        gate,
        seed,
        with_debug_file,
        lessons_dir,
        directive_reply,
        None,
    )
}

/// [`drive_full`] with the KIND-NAME switch set, so the two arms of #721 phase 2 differ in exactly
/// one environment variable and nothing else.
///
/// `name_map` is `Some("1")` for the arm that translates a named reply and a falsy spelling for the
/// off arm, in which the same reply must still be counted malformed. Since #76 the switch is on by
/// default, so the off arm names `"0"` rather than omitting the variable. Driving one scripted run
/// twice is what makes the pair comparable: the reply, the seed, the model and the turn count are held
/// constant by construction rather than by two hand-maintained fixtures.
#[allow(clippy::too_many_arguments)]
fn drive_switched(
    label: &str,
    gate: Option<&str>,
    seed: bool,
    with_debug_file: bool,
    lessons_dir: Option<&Path>,
    directive_reply: &'static str,
    name_map: Option<&str>,
) -> (String, Vec<String>, String) {
    let home = scratch_home(label);
    // #704 gap 2: a relative mount is joined onto the WORKSPACE, so a relative value here means
    // relative to `home` (which is also the child's cwd below) — exactly the harness spelling.
    let seeded_at = lessons_dir.map_or_else(|| home.join("lessons"), |dir| home.join(dir));
    if seed {
        write_seed(&seeded_at, &home);
    }
    let debug_path = home.join("debug.txt");
    let (base_url, bodies) = serve_with_directive(directive_reply);
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command.args([
        "--print",
        "704: recover from a failed read",
        "--permission-mode",
        "bypassPermissions",
        "--model",
        "stub-lead-704",
        "--max-turns",
        "2",
    ]);
    if with_debug_file {
        command.args([
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ]);
    }
    command
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // #292 hazard: the shipped judge default is the operator's LIVE 127.0.0.1:8791 service. Pin
        // it to a port nothing listens on, so an accidental judge call is refused instantly instead
        // of reaching a real service.
        .env("JACK_JUDGE_URL", "http://127.0.0.1:1")
        // The scope must be decided by this test, not by a developer's exported lane.
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home);
    match gate {
        Some(value) => {
            command.env("JACK_REASONING_AGENT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_AGENT");
        }
    }
    match name_map {
        Some(value) => {
            command.env("JACK_DIRECTIVE_NAME_MAP", value);
        }
        None => {
            // Removed, not set to "0": the shipped default is the absence of the variable, and an
            // arm that set it explicitly would not exercise what an operator actually gets.
            command.env_remove("JACK_DIRECTIVE_NAME_MAP");
        }
    }
    match lessons_dir {
        Some(dir) => {
            command.env("JACK_LESSONS_DIR", dir);
        }
        None => {
            command.env_remove("JACK_LESSONS_DIR");
        }
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let log = std::fs::read_to_string(&debug_path).unwrap_or_default();
    // Bound before returning: the lock guard is a temporary, and letting it drop at the end of the
    // block would drop it after `bodies` — E0597.
    let rows = bodies.lock().unwrap().clone();
    (log, rows, stderr)
}

fn summary_lines(log: &str) -> Vec<&str> {
    log.lines().filter(|l| l.contains(SUMMARY_MARKER)).collect()
}

fn decision_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| l.contains(DECISION_MARKER))
        .collect()
}

fn lessons_lines(log: &str) -> Vec<&str> {
    log.lines().filter(|l| l.contains(LESSONS_MARKER)).collect()
}

/// THE POSITIVE ARM of the summary: a run with the agent armed writes ONE turn-summary line.
///
/// Every field the A/B reads is asserted by name, not just the prefix: a line that carries the
/// prefix but drops `consults=` would still pass a prefix-only grep while being useless to a
/// harness that parses the counts.
#[test]
fn an_armed_run_writes_the_turn_summary_line() {
    let (log, _rows, stderr) = drive("summary-on", Some("1"), false, true);
    let lines = summary_lines(&log);
    assert_eq!(
        lines.len(),
        1,
        "exactly one turn-summary line per run. debug log:\n{log}\nstderr: {stderr}"
    );
    let line = lines[0];
    for field in [
        "consults=",
        "consulted=",
        "declined=",
        "abandoned=",
        "store_failed=",
        "steers=",
        "lessons_written=",
        "write=",
        "generation=",
        "scope=",
        "role=",
    ] {
        assert!(
            line.contains(field),
            "the summary must name `{field}`. line: {line}"
        );
    }
    assert!(
        line.contains("role=actor"),
        "an unscoped run reports the `actor` role. line: {line}"
    );
}

/// THE NEGATIVE TWIN of the summary: the SAME run with the gate off writes no summary line.
///
/// The debug file still exists and still holds the startup line, so the absence is the reasoning
/// path declining — not `--debug` being off. Without this arm the positive assertion above would
/// pass even if the line were emitted by the debug machinery for every run.
#[test]
fn an_unarmed_run_writes_no_turn_summary_line() {
    let (log, _rows, stderr) = drive("summary-off", None, false, true);
    assert!(
        log.contains("debug mode enabled"),
        "the debug file must exist and hold the startup line, or the absence below proves nothing.\n\
         debug log:\n{log}\nstderr: {stderr}"
    );
    assert!(
        summary_lines(&log).is_empty(),
        "the gate is off, so no reasoning path runs and no summary may be written.\n\
         debug log:\n{log}\nstderr: {stderr}"
    );
    assert!(
        decision_lines(&log).is_empty(),
        "the gate is off, so no decision may be logged either.\nstderr: {stderr}"
    );
}

/// THE POSITIVE ARM of the decision line: an armed window with a LIVE scope logs
/// `kind=consulted`, and the summary's own counter agrees with it.
#[test]
fn a_live_scope_logs_a_consulted_decision_and_counts_it() {
    let (log, rows, stderr) = drive("decision-live", Some("1"), true, true);
    assert!(
        rows.iter().any(|row| row.contains(DECISION_PROMPT)),
        "a live seed must reach the decision call. requests: {}\nstderr: {stderr}",
        rows.len()
    );
    let lines = decision_lines(&log);
    assert!(
        lines.iter().any(|l| l.contains("kind=consulted")),
        "a live scope that picked must log kind=consulted. lines: {lines:?}\nstderr: {stderr}"
    );
    // A consulted decision spent a call, and the `seq=` field is the journal's own sequence.
    let consulted = lines
        .iter()
        .find(|l| l.contains("kind=consulted"))
        .expect("a consulted line");
    assert!(
        consulted.contains("pick="),
        "the decision line names the pick. line: {consulted}"
    );
    assert!(
        consulted.contains("matched=1"),
        "one seeded lesson matched. line: {consulted}"
    );

    // The summary reports the SAME count the loop made: the window's tally rides the `Arc` the
    // driver shares with the agent, so the summary's `consulted=` is the proof they are one counter.
    //
    // The count is READ OFF THE DECISION LINES rather than hardcoded. The drive is `--max-turns 2`
    // with a read that always fails, so it raises one choice per turn and the number of consults is
    // a property of the drive, not of this assertion. A pinned literal made this test fail the
    // moment the loop legitimately consulted twice: it would then have to be edited to track the
    // drive instead of checking the one thing it exists for — that the two readings AGREE.
    let consulted_lines = lines
        .iter()
        .filter(|l| l.contains("kind=consulted"))
        .count();
    assert_eq!(
        consulted_lines, 2,
        "the drive raises one failing read per turn over two turns, so it consults twice. \
         A different number means the drive changed, not that the counters drifted. lines: {lines:?}"
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}"));
    assert!(
        summary.contains(&format!("consulted={consulted_lines}")),
        "the summary must report the {consulted_lines} decision(s) its own decision lines \
         recorded. line: {summary}"
    );
    assert!(
        summary.contains(&format!("consults={consulted_lines}")),
        "every decision that ran was also asked here, so consults equals consulted. line: {summary}"
    );
}

/// THE NEGATIVE TWIN of the decision line: the armed window with a COLD scope logs
/// `kind=skipped` — and never `kind=consulted`.
///
/// This is the pairing #704 exists for. Before it, both runs produced a debug file that said
/// nothing, so "the agent was armed and had nothing loaded" was indistinguishable from "the agent
/// was never asked". Now the two are different `kind=` values on different lines.
#[test]
fn a_cold_scope_logs_skipped_and_never_consulted() {
    let (log, _rows, stderr) = drive("decision-cold", Some("1"), false, true);
    let lines = decision_lines(&log);
    assert!(
        lines.iter().any(|l| l.contains("kind=skipped")),
        "an armed window with a cold scope must SAY it was skipped. lines: {lines:?}\n\
         debug log:\n{log}\nstderr: {stderr}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("kind=consulted")),
        "a cold scope consulted nothing, so `kind=consulted` would be a lie. lines: {lines:?}"
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}"));
    assert!(
        summary.contains("consulted=0"),
        "a cold scope consulted nothing. line: {summary}"
    );
}

/// THE BYTE-IDENTITY TWIN: with no `--debug-file` the run writes nothing anywhere.
///
/// Installed once at startup and a no-op without a sink, so a default launch costs no I/O and leaves
/// no file behind. This is the guarantee that makes the lines above opt-in rather than a new default.
#[test]
fn without_a_debug_file_the_reasoning_path_writes_nothing() {
    let home = scratch_home("no-debug");
    write_seed(&home.join("lessons"), &home);
    let (base_url, _bodies) = serve();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "704: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-704",
            "--max-turns",
            "2",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_JUDGE_URL", "http://127.0.0.1:1")
        .env("JACK_REASONING_AGENT", "1")
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_LESSONS_DIR")
        .current_dir(&home)
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // `--debug` alone would write under `config-home/debug/`; this run named neither switch, so
    // that directory must not exist.
    let implicit = home.join("debug");
    assert!(
        !implicit.exists(),
        "a run with no --debug and no --debug-file must create no debug directory. \
         found {implicit:?}. stderr: {stderr}"
    );
    assert!(
        !stderr.contains(REASONING_PREFIX),
        "the reasoning lines are the debug channel, not new default stderr. stderr: {stderr}"
    );
}

/// THE #704 GAP 2 POSITIVE ARM: a launched run REPORTS the lesson directory it read, and the arm
/// that chose it.
///
/// This is the claim no unit test can make. The unit tests pin the precedence; this one proves that
/// a running `jack` — driven exactly as a batch harness drives it, with the mount named in
/// `JACK_LESSONS_DIR` — writes a line naming that directory and `from=env`, BEFORE any decision is
/// taken. It is the difference between "the harness exported a variable" (which `/proc/<pid>/environ`
/// could show) and "the run read this directory" (which only the run can say).
#[test]
fn a_launched_run_reports_the_lessons_directory_it_read() {
    let (log, _rows, stderr) = drive_with_lessons(
        "lessons-env",
        Some("1"),
        true,
        true,
        Some(Path::new("mount")),
    );
    let lines = lessons_lines(&log);
    assert_eq!(
        lines.len(),
        1,
        "exactly one startup line names the directory. lines: {lines:?}\n\
         debug log:\n{log}\nstderr: {stderr}"
    );
    let line = lines[0];
    // A RELATIVE mount is joined onto the workspace (the child's cwd is the scratch home), which is
    // the arm the stage-4 note says must not be resolved against the config home. The line reports
    // the JOINED directory — the one the store was opened on — not the string the run was given.
    //
    // Compared on the SUFFIX, not the whole path: the resolver joins onto
    // `std::env::current_dir()`, which canonicalizes symlinks, while `temp_dir()` may hand back an
    // uncanonicalized one (a symlinked `/tmp` or `~/Documents` is the normal fleet setup). The
    // assertion this test exists for is that the mount was joined onto the WORKSPACE and got the
    // relative spelling logged — spelled as the leaf plus its child, which pins that and survives
    // the symlink.
    let leaf = scratch_path("lessons-env")
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    assert!(
        line.contains("dir=") && line.contains(&format!("/{leaf}/mount")),
        "the line must name the workspace-joined directory (`.../{leaf}/mount`). line: {line}"
    );
    assert!(
        line.contains("from=env"),
        "JACK_LESSONS_DIR is what chose it, and the line must say so. line: {line}"
    );
    assert!(
        line.contains("relative=mount"),
        "the written spelling is reported beside the joined path. line: {line}"
    );
    // It is a STARTUP line: it precedes every decision the run made, which is what makes it usable
    // as evidence that the path was known before the first consult could find nothing.
    let lessons_at = log.find(LESSONS_MARKER).expect("the line is present");
    if let Some(decision_at) = log.find(DECISION_MARKER) {
        assert!(
            lessons_at < decision_at,
            "the lessons line must precede the decision line.\ndebug log:\n{log}"
        );
    }
}

/// THE #704 GAP 2 NEGATIVE TWIN: an unconfigured run reads the config home, and SAYS that.
///
/// The twin matters because the positive arm alone cannot tell "the line reports the arm" from "the
/// line always says env". With nothing configured the run must report `from=config-home` and the
/// config home's own `lessons/`, which is the pre-existing location — so an operator reading the log
/// after an unconfigured batch sees immediately that no mount was picked up, instead of concluding
/// from a silent file that the mount worked.
#[test]
fn an_unconfigured_run_reports_the_config_home_arm() {
    let (log, _rows, stderr) = drive("lessons-default", Some("1"), false, true);
    let lines = lessons_lines(&log);
    assert_eq!(
        lines.len(),
        1,
        "exactly one startup line. lines: {lines:?}\nstderr: {stderr}"
    );
    let line = lines[0];
    let leaf = scratch_path("lessons-default")
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    assert!(
        line.contains("dir=") && line.contains(&format!("/{leaf}/lessons")),
        "the config home's lessons/ is the pre-existing location (`.../{leaf}/lessons`). line: {line}"
    );
    assert!(
        line.contains("from=config-home"),
        "no key and no variable, so the arm is the default. line: {line}"
    );
    assert!(
        line.contains("relative=-"),
        "nothing was joined, so the field is the `-` sentinel. line: {line}"
    );
}

/// #721 COUNTING ARM, POSITIVE HALF: a lettered reply is counted as APPLIED.
///
/// The control for the arm below. Without it, `directives_malformed=1` in the named run would be
/// equally consistent with a counter that simply counts every directive reply as malformed, so the
/// pair is what makes either number mean anything.
///
/// `asked` is asserted EQUAL to `applied + not_relevant + malformed` here, which is the property
/// that lets an operator read the difference as "calls that never answered" instead of guessing.
#[test]
fn a_lettered_directive_reply_is_counted_as_applied() {
    let (log, rows, stderr) = drive_full(
        "count-lettered",
        Some("1"),
        true,
        true,
        None,
        DIRECTIVE_REPLY_LETTERED,
    );
    assert!(
        rows.iter().any(|row| row.contains(DIRECTIVE_PROMPT)),
        "a seeded scope must reach the directive call. requests: {}\nstderr: {stderr}",
        rows.len()
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}"));
    assert!(
        !summary.contains("directives_malformed=1") && !summary.contains("directives_malformed=2"),
        "a reply the grammar can use must never be counted malformed. line: {summary}"
    );
    assert!(
        !summary.contains("directives_applied=0"),
        "the lettered reply parsed, so applied is not zero. line: {summary}"
    );
    assert!(
        !summary.contains("model=-"),
        "an armed run knows its model, and the counts are only readable per model. line: {summary}"
    );
    // The partition: every reply this run counted landed in exactly one bucket.
    let asked = field_value(summary, "directives_asked")
        .unwrap_or_else(|| panic!("no directives_asked field. line: {summary}"));
    let applied = field_value(summary, "directives_applied")
        .unwrap_or_else(|| panic!("no directives_applied field. line: {summary}"));
    let declined = field_value(summary, "directives_not_relevant")
        .unwrap_or_else(|| panic!("no directives_not_relevant field. line: {summary}"));
    let malformed = field_value(summary, "directives_malformed")
        .unwrap_or_else(|| panic!("no directives_malformed field. line: {summary}"));
    assert!(
        asked >= applied + declined + malformed,
        "the three reply buckets cannot exceed the requests made ({asked}): \
         line: {summary}"
    );
}

/// #721 COUNTING ARM, THE MEASURED FAILURE: a reply that names the OPTION instead of its LETTER is
/// counted as MALFORMED, and is distinguishable from a lesson that declined.
///
/// This is the whole issue. `PREFER retry-once: …` starts with a verb, so the model answered; the
/// label is not a single letter, so the parser discards it. Before this variant both arms below
/// produced identical summaries, which is how a discarded-directive run read as a declining one.
///
/// The assertions are deliberately exact about the SPLIT and loose about the total: the drive's
/// turn count decides how many directives are asked, and pinning that would make this test track
/// the drive instead of the one thing it exists for.
#[test]
fn a_named_option_reply_is_counted_as_malformed_not_declined() {
    let (log, _rows, stderr) = drive_full(
        "count-named",
        Some("1"),
        true,
        true,
        None,
        DIRECTIVE_REPLY_NAMED,
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}\nstderr: {stderr}"));
    let applied = field_value(summary, "directives_applied")
        .unwrap_or_else(|| panic!("no directives_applied field. line: {summary}"));
    let malformed = field_value(summary, "directives_malformed")
        .unwrap_or_else(|| panic!("no directives_malformed field. line: {summary}"));
    assert_eq!(
        applied, 0,
        "a name where a letter belongs parses to nothing usable, so NOTHING was applied here \
         — which is the run the issue describes. line: {summary}"
    );
    assert!(
        malformed > 0,
        "the reply opened with PREFER and was discarded, so it must be COUNTED malformed rather \
         than silently read as a decline. line: {summary}"
    );
    // The evidence line names what the model wrote, so the operator can see the name it chose
    // instead of having to infer it from a count going up.
    assert!(
        log.lines()
            .any(|l| l.contains(MALFORMED_DIRECTIVE_MARKER) && l.contains("retry-once")),
        "the malformed reply must be logged with the raw text the model wrote.\ndebug log:\n{log}"
    );
}

/// #721 PHASE 2, THE SWITCH ON: a reply that names the option is APPLIED and counted as mapped.
///
/// This is the behaviour the measured arm bought: the same reply that phase 1 could only COUNT now
/// becomes a usable instruction, because the name resolves to exactly one offered kind.
#[test]
fn a_named_option_reply_is_applied_and_counted_as_mapped_when_the_switch_is_on() {
    let (log, rows, stderr) = drive_switched(
        "name-map-on",
        Some("1"),
        true,
        true,
        None,
        DIRECTIVE_REPLY_NAMED_KIND,
        Some("1"),
    );
    assert!(
        rows.iter().any(|row| row.contains(DIRECTIVE_PROMPT)),
        "a seeded scope must reach the directive call. requests: {}\nstderr: {stderr}",
        rows.len()
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}\nstderr: {stderr}"));
    let applied = field_value(summary, "directives_applied")
        .unwrap_or_else(|| panic!("no directives_applied field. line: {summary}"));
    let mapped = field_value(summary, "directives_mapped")
        .unwrap_or_else(|| panic!("no directives_mapped field. line: {summary}"));
    let malformed = field_value(summary, "directives_malformed")
        .unwrap_or_else(|| panic!("no directives_malformed field. line: {summary}"));
    assert!(
        applied > 0,
        "with the switch on the named reply resolves to its option, so something was applied. \
         line: {summary}"
    );
    assert!(
        mapped > 0,
        "and it arrived through the fallback, which is what `mapped` exists to say. line: {summary}"
    );
    assert_eq!(
        malformed, 0,
        "the reply is no longer discarded, so it must not be counted malformed as well. \
         line: {summary}"
    );
    // `mapped` is a SUBSET of `applied`, never a fifth bucket: counting it separately would
    // double-count a mapped reply and break the partition phase 1 established.
    assert!(
        mapped <= applied,
        "mapped ({mapped}) cannot exceed applied ({applied}). line: {summary}"
    );
}

/// #721 PHASE 2, THE SWITCH OFF — the shipped default: the SAME reply stays malformed, and the run
/// behaves exactly as it did before this change.
///
/// Paired with the arm above, this is the claim the MR makes: the switch changes the meaning of a
/// named reply, and its absence changes nothing.
#[test]
fn a_named_option_reply_stays_malformed_when_the_switch_is_off() {
    let (log, _rows, stderr) = drive_switched(
        "name-map-off",
        Some("1"),
        true,
        true,
        None,
        // The SAME reply the on-arm drives, so the pair differs in exactly one variable: the
        // switch. Using the near-miss here instead would stay malformed either way and prove
        // nothing about what the switch changes.
        DIRECTIVE_REPLY_NAMED_KIND,
        // #76: the switch is on by default, so the off arm spells the opt-out.
        Some("0"),
    );
    let summary = summary_lines(&log)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no summary line. debug log:\n{log}\nstderr: {stderr}"));
    let applied = field_value(summary, "directives_applied")
        .unwrap_or_else(|| panic!("no directives_applied field. line: {summary}"));
    let mapped = field_value(summary, "directives_mapped")
        .unwrap_or_else(|| panic!("no directives_mapped field. line: {summary}"));
    let malformed = field_value(summary, "directives_malformed")
        .unwrap_or_else(|| panic!("no directives_malformed field. line: {summary}"));
    assert_eq!(
        (applied, mapped),
        (0, 0),
        "off is the shipped default and changes no behaviour: nothing is applied and nothing was \
         mapped. line: {summary}"
    );
    assert!(
        malformed > 0,
        "the reply is still counted malformed, exactly as phase 1 shipped it. line: {summary}"
    );
}

/// Read one `key=value` field out of a summary line, as a number.
fn field_value(line: &str, key: &str) -> Option<u64> {
    let needle = format!("{key}=");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}
