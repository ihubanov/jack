//! #640 follow-up: the two witnesses the `ab640` arms did not have.
//!
//! The scored run made four failed calls and recorded **zero** Choice events while the reasoning
//! agent was meant to be on, and nothing in the output said the lesson store had not loaded. Both
//! facts were invisible, so the run read as a null result. These tests pin the two things that make
//! the same breakage impossible to miss, against the **shipped binary** (`CARGO_BIN_EXE_jack`):
//!
//! 1. **A Choice event is really recorded.** With the agent on, a live seeded store and a failing
//!    tool, the run's own journal holds a `recovery` choice record — and the seeded lesson was
//!    actually read, which the spent directive call proves. The agent-off arm is the negative twin:
//!    it must record no choice at all, or the "event" could be one the test made up.
//! 2. **A broken store is reported, by name.** With the agent on and a store that cannot load, the
//!    `vitals` check FAILs and its evidence names the lesson-store failure. The healthy-store arm is
//!    the negative twin: the same check must not FAIL when the store is fine, or the report would be
//!    noise an operator learns to ignore.
//!
//! # Why the journal, and not a log line
//!
//! `reasoning.rs` emits no log lines at all (the `jack-reasoning-*` strings are thread names), so a
//! grep of a debug log for "a decision was made" can only ever come back empty — the same trap the
//! `ab640` smoke hit. The durable surface is the graph journal (`<config-home>/projects/<slug>/
//! <id>.graph.ndjson`), which is what a resumed session and a harness both read. These tests fold
//! it exactly as those do.
//!
//! # Wiring note
//!
//! The first group needs only the shipped `--print` driver and the stage-4/5 lesson wiring. The
//! second group needs the reasoning check in `crates/jack-cli/src/vitals.rs` (the checkpoint that
//! turns "the store did not load" into a FAIL). Until that check lands, its test fails with "no
//! vitals check names the lesson store" — the correct signal, not something to work around: a run
//! whose store silently failed to load is precisely the state that must not be able to look green.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_graph::choice::ChoiceRecord;
use serde_json::Value;

/// Text only a directive (per-lesson) call sends — one call per matched lesson inside `consult`.
///
/// This is the witness that the **seeded store was read**. A Choice record alone does not prove it:
/// the choice is raised by the failing tool, and an empty store would still produce an (inert)
/// record. A spent directive call can only happen when a live lesson passed the pre-filter.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// Text only a recovery DECISION call sends — the short thinking-off pick.
const DECISION_MARKER: &str = "Choose which open option to take next";

/// The lead's opening turn reads a path that is not there, so the tool call FAILS and the recovery
/// choice is raised. This is the `ab640` shape: a real failing tool inside the loop.
const FAILING_READ: &str = "/nonexistent-640choice/absent.txt";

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

/// A mock gateway that scripts the failing-tool round, then answers a directive call and a decision
/// call by their prompts.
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
                    // A directive that STANDS, so the seed's effect is observable end to end.
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_MARKER) {
                    // The recovery domain's first option — a real pick, not a fallback.
                    sse_text("A")
                } else {
                    sse_text("640-choice-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch workspace AND config home (the same directory, so `project` is the scratch
/// name and the run's own config home is the default store root), trusted once so the workspace
/// gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-choice-event-640-{}-{label}",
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
/// arm, which the drivers below guarantee by unsetting both.
fn seed_scope(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// One lesson generation, the shape the store reads.
fn generation_record() -> Value {
    serde_json::json!({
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
    })
}

/// The pointer that makes generation 1 live for this scope.
fn pointer_record(home: &Path) -> Value {
    let (project, role) = seed_scope(home);
    serde_json::json!({
        "record": "pointer",
        "scope": { "project": project, "role": role, "domain": "recovery" },
        "live": 1,
        "best": 1,
    })
}

/// The store's own injective file name for a scope.
fn scope_file(home: &Path) -> PathBuf {
    let (project, role) = seed_scope(home);
    home.join("lessons")
        .join(format!("{project}~{role}~recovery.lessons.jsonl"))
}

/// Write the two-line seed: one generation holding ONE lesson, then the pointer that makes it live.
///
/// The lesson declares `retry`, which is on the table at a recovery choice, so the pre-filter passes
/// and a directive call is made — the difference between "asked and declined" and "the store was
/// never read".
fn write_seed(home: &Path) {
    let path = scope_file(home);
    std::fs::create_dir_all(path.parent().expect("lessons dir")).expect("lessons dir");
    let body = format!(
        "{}\n{}\n",
        serde_json::to_string(&generation_record()).expect("generation JSON"),
        serde_json::to_string(&pointer_record(home)).expect("pointer JSON"),
    );
    std::fs::write(path, body).expect("write seed");
}

/// Write the BROKEN seed the report must catch: a generation line with **no** pointer.
///
/// This is the hand-installed-seed failure #640 refuses loudly — the store holds a generation, but
/// nothing makes it live, so a reader that only checks "did the read succeed" sees success and an
/// empty set. Left unrefused, the run spends zero calls and reads as "no effect", which is exactly
/// how the `ab640` arms could fail silently.
fn write_broken_seed(home: &Path) {
    let path = scope_file(home);
    std::fs::create_dir_all(path.parent().expect("lessons dir")).expect("lessons dir");
    let body = format!(
        "{}\n",
        serde_json::to_string(&generation_record()).expect("generation JSON"),
    );
    std::fs::write(path, body).expect("write broken seed");
}

/// Write a seed whose pointer names a generation the store does not hold.
///
/// This is the fixture the RUN path can actually fail on, and picking it is the whole test. The run
/// loads through `LessonSet::load_at_session_start`, which calls `Self::load` and **not**
/// `load_seeded` — so a generation-with-no-pointer (`write_broken_seed` above) is not an error
/// there: `load` reads no pointer as an ordinary cold start and answers the empty set. That case is
/// refused elsewhere, by `seed_problem` at launch, and it is announced on `main` too.
///
/// `load` DOES fail when the pointer is present and names a generation the store has not stored
/// (`StoreError::MissingGeneration`), because honouring it would invent a live set. A directory
/// holding only the pointer line is therefore the minimal seed that reaches `consult_recovery`'s
/// error arm — the arm this branch made print instead of swallowing.
fn write_dangling_pointer_seed(home: &Path) {
    let path = scope_file(home);
    std::fs::create_dir_all(path.parent().expect("lessons dir")).expect("lessons dir");
    let body = format!(
        "{}\n",
        serde_json::to_string(&pointer_record(home)).expect("pointer JSON"),
    );
    std::fs::write(path, body).expect("write dangling-pointer seed");
}

/// Every `<id>.graph.ndjson` under the scratch home's project dirs.
///
/// The journal's own layout (`<config-home>/projects/<slug>/<id>.graph.ndjson`) is the durable
/// surface a resumed session and a harness both read, so folding it here is reading what the next
/// run would.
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

/// Drive one `--print` run over the mock gateway and return `(request bodies, stderr, home)`.
///
/// `agent` is `JACK_REASONING_AGENT`, or `None` to unset it — `None` is the shipped default and the
/// negative twin's arm. `seed` writes the store the run is given: [`write_seed`] for a live set,
/// [`write_dangling_pointer_seed`] for one the run path genuinely cannot load.
fn drive(label: &str, agent: Option<&str>, seed: fn(&Path)) -> (Vec<String>, String, PathBuf) {
    let home = scratch_home(label);
    seed(&home);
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
        // The role is part of the seed's scope: a developer's exported lane or arm must not move
        // where the seed is read from. `JACK_LESSONS_DIR` outranks the config home in
        // `run_lessons_root`'s precedence, so a lane that exports it would point this run at a
        // directory the test never seeded — a cold start that looks like the store failed.
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_ARM")
        .env_remove("JACK_LESSONS_DIR")
        .current_dir(&home);
    match agent {
        Some(value) => {
            command.env("JACK_REASONING_AGENT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_AGENT");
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

// ---------------------------------------------------------------------------------------------
// 1. The Choice event is really recorded.
// ---------------------------------------------------------------------------------------------

/// THE HEADLINE: agent on, live seeded store, failing tool — and the run's journal says a choice
/// was made.
///
/// This is the `ab640` failure inverted. That run made four failed calls and recorded no Choice
/// event at all, so "the agent did nothing" and "the agent was never consulted" could not be told
/// apart. Here the record exists, and the spent directive call proves the seeded lesson was the
/// thing that produced it rather than the gate merely being on.
#[test]
fn an_agent_on_run_with_a_seeded_store_records_a_choice_event() {
    let (rows, stderr, home) = drive("choice-on", Some("1"), write_seed);

    // The fixture reached the mechanism: the seeded lesson passed the pre-filter, so one directive
    // call was spent. Without this the record below could be an empty-store consult.
    assert!(
        has_marker(&rows, DIRECTIVE_MARKER),
        "a live seeded set with an eligible lesson must spend one directive call before the \
         decision. stderr: {stderr}"
    );

    let records = recovery_choices(&home);
    assert_eq!(
        records.len(),
        1,
        "one failed call raises exactly one recovery choice, and every choice is a journal record. \
         journals: {:?}. stderr: {stderr}",
        graph_journals(&home)
    );
    let record = &records[0];
    // The store's witness is `matched`, NOT `generation`: `build_record` writes `generation: None`
    // on every arm (that half is handed the lesson set and deliberately does not own the pointer),
    // so asserting on it would fail on a perfectly correct run. `matched` names the lessons the
    // matcher selected out of the live set, which can only be non-empty if the seed was loaded.
    assert!(
        !record.matched.is_empty(),
        "the seeded lesson must appear among the matched lessons, or the choice was raised against \
         an empty set and the store was never read. record: {}",
        record.to_value()
    );
    assert!(
        record.matched.iter().any(|m| m.lesson_id == "l1"),
        "the specific seeded lesson (id `l1`) must be the one matched. record: {}",
        record.to_value()
    );
    assert_eq!(
        record.calls.directive,
        1,
        "the seeded lesson was ASKED — the call count is the store's witness. record: {}",
        record.to_value()
    );
    // The choice produced something rather than going inert. `is_inert` is the shipped predicate
    // for exactly this (pick absent, nothing removed, no directive stood), so asserting it here
    // reads the same fact a harness would.
    //
    // Deliberately NOT asserting `!abstained`: an abstention is derived from the choice's latency
    // budget, so a loaded CI machine could overrun it and fail this test with the feature intact.
    // A pick is the claim that matters; whether the run also stood the choice down is not.
    assert!(
        !record.is_inert(),
        "this choice has a standing directive and a pick, so it is not one of the inert consults. \
         record: {}",
        record.to_value()
    );
    assert!(
        record.pick.is_some(),
        "the directive reply names a label, so the choice produces a pick. record: {}",
        record.to_value()
    );
}

/// THE NEGATIVE TWIN: with the agent off the same run records no choice at all.
///
/// Without this arm the record above could be a number the test made up — it is only evidence that
/// the reasoning window wrote it if a run whose window is off writes nothing.
#[test]
fn the_agent_off_records_no_choice_event() {
    let (rows, stderr, home) = drive("choice-off", None, write_seed);

    assert!(
        !has_marker(&rows, DIRECTIVE_MARKER),
        "with the gate off nothing reads the store, so no directive call exists. stderr: {stderr}"
    );
    assert!(
        recovery_choices(&home).is_empty(),
        "an unarmed run must record no recovery choice at all, or a harness counting Choice events \
         would count one that was never raised. journals: {:?}. stderr: {stderr}",
        graph_journals(&home)
    );
}

/// THE SILENCE THAT BROKE `ab640`: a store that cannot load says so, on the run's own stderr.
///
/// This is the arm the other two cannot be: it is the only one that would FAIL on `main`. The two
/// above pass there — `run_turn` already wrote task-end lessons, so a healthy seeded `--print` run
/// recorded its choice before this branch existed — which makes them regression guards for the
/// reachability of the write, not witnesses that the *failure* was ever made loud.
///
/// `main` was silent here for a specific reason worth writing down, because it is what a first
/// attempt at this test got wrong: the run loads through `load_at_session_start` → `Self::load`, and
/// `load` treats "a generation with no pointer" as an ordinary cold start rather than an error. That
/// case is refused at launch by `seed_problem`, which main already printed. The error
/// `load_at_session_start` really can raise is `MissingGeneration` — a pointer naming a generation
/// the store does not hold — and `seed_problem` swallows it (`Err(_) => None`), while
/// `consult_recovery` dropped it through `.ok()`. So the dangling-pointer seed is the ONE fixture
/// that reaches the arm this branch changed, and the line asserted below exists nowhere on `main`.
///
/// Keyed on the stderr TEXT rather than on the choice count because the count is the symptom and the
/// line is the fix. A run can legitimately record no recovery choice (no goal was at risk); it can
/// never legitimately swallow a store load failure.
#[test]
fn a_broken_store_makes_the_run_say_so_on_stderr() {
    let (_rows, stderr, home) = drive("choice-broken", Some("1"), write_dangling_pointer_seed);

    assert!(
        stderr.contains("jack: reasoning: the lesson store for"),
        "a store that cannot be loaded must name itself on the run's stderr, or an unseeded arm is \
         indistinguishable from an arm whose lessons had nothing to say. This is the whole bug: on \
         main the error left through `.ok()` and nothing was printed. journals: {:?}. stderr: \
         {stderr}",
        graph_journals(&home)
    );
    assert!(
        stderr.contains("failed to load"),
        "the line must say WHAT went wrong, not just which store. stderr: {stderr}"
    );
    // The loader's own specificity, carried through to the operator rather than flattened to
    // "store broken": `MissingGeneration` renders as "the pointer for <scope> names generation <n>,
    // which is not stored".
    assert!(
        stderr.contains("which is not stored"),
        "the cause must keep the loader's own sentence (the pointer names a generation the store \
         does not hold), so the operator can act on it without reading the store by hand. stderr: \
         {stderr}"
    );
}

// ---------------------------------------------------------------------------------------------
// 2. A broken store is reported by name.
// ---------------------------------------------------------------------------------------------

/// Run `jack vitals --json` in `home` and return the parsed report.
///
/// The environment is set per CHILD (`Command::env`), never with `std::env::set_var`: tests share one
/// process and run in parallel, so mutating the harness's own environment would race the other
/// tests in this file. `HOME` is set as well as `JACK_CONFIG_DIR`, because the vitals registry
/// resolves its config home from `HOME`.
fn run_vitals_json(home: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["vitals", "--json"])
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env("JACK_REASONING_AGENT", "on")
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_ARM")
        .current_dir(home)
        .output()
        .expect("run jack vitals --json");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // A build without the `vitals` subcommand answers clap's "unrecognized subcommand" instead of a
    // report, and that must read as the dependency it is rather than as a JSON parse error. The
    // check itself is a different checkpoint's to land; this test is what proves it once it has.
    let combined = format!("{stdout}{stderr}").to_lowercase();
    if combined.contains("unrecognized subcommand") || combined.contains("unexpected argument") {
        panic!(
            "this binary has no `vitals` subcommand, so the reasoning check cannot be reported on \
             yet. That is the dependency, not a test bug: the store-not-loaded check has to land \
             before this arm can pass.\nstdout: {stdout}\nstderr: {stderr}"
        );
    }
    serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(|err| {
        panic!(
            "`jack vitals --json` must print one JSON object. parse error: {err}\n\
             stdout: {stdout}\nstderr: {stderr}"
        )
    })
}

/// The FAIL whose evidence names the lesson store, if the report has one.
///
/// Keyed on the EVIDENCE rather than a fixed check id on purpose: the id is the registry's to name,
/// and a test that hard-coded one would fail on the day someone renames it (a false failure) while
/// passing on the day the check stops naming the cause (a false pass). What the test cares about is
/// the operator-visible claim — "a FAIL says the lesson store is the broken thing".
fn lesson_store_failure(report: &Value) -> Option<&Value> {
    report
        .get("checks")
        .and_then(Value::as_array)
        .and_then(|checks| {
            checks.iter().find(|check| {
                let level = check
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let evidence = check
                    .get("evidence")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_lowercase();
                level == "FAIL" && evidence.contains("lesson")
            })
        })
}

/// THE FIX: agent on with a store that cannot load makes `vitals` FAIL, and the FAIL names it.
///
/// Before this, a lane whose lesson store did not load ran the whole batch as a silent cold start:
/// the arms looked identical, and the only way anyone found out was by reading the store by hand.
#[test]
fn a_broken_store_makes_vitals_fail_naming_it() {
    let home = scratch_home("vitals-broken");
    write_broken_seed(&home);

    let report = run_vitals_json(&home);
    let failed = report
        .get("failed")
        .and_then(Value::as_u64)
        .expect("the report counts its failures");
    assert!(
        failed > 0,
        "a store that holds a generation but no pointer cannot be loaded, and the agent is on — \
         something must FAIL. report: {report}"
    );

    let check = lesson_store_failure(&report).unwrap_or_else(|| {
        panic!(
            "no FAIL names the lesson store, so an operator reading this report cannot tell that \
             the agent's store did not load. Every check: {}",
            report.get("checks").cloned().unwrap_or(Value::Null)
        )
    });
    let evidence = check
        .get("evidence")
        .and_then(Value::as_str)
        .expect("a FAIL carries its evidence");
    let (project, role) = seed_scope(&home);
    // `StoreError::SeedWithoutPointer` renders as "the lesson seed for
    // jack-lessons/<project>/<role>/recovery holds a generation but no pointer, so nothing would be
    // live and the run would spend zero calls; add the pointer line" — so the scope's `lesson_domain`
    // form (slashes, not the `~` of the FILE name) and the word `pointer` are both real substrings.
    assert!(
        evidence.contains(&format!("jack-lessons/{project}/{role}/recovery"))
            || evidence.contains("pointer"),
        "the evidence must name the failure specifically enough to act on — the scope it failed to \
         load or the pointer it could not find — not just say `lesson store broken`. evidence: \
         {evidence}"
    );
}

/// THE NEGATIVE TWIN: a healthy store does not make that check FAIL.
///
/// A check that fails on a good store is noise, and noise is what an operator learns to skip — which
/// would put us back where the silent cold start started. Same switches, same home, one line
/// different: the pointer.
#[test]
fn a_healthy_store_does_not_make_vitals_fail() {
    let home = scratch_home("vitals-healthy");
    write_seed(&home);

    let report = run_vitals_json(&home);
    assert!(
        lesson_store_failure(&report).is_none(),
        "the store loads, so no FAIL may name it. report: {report}"
    );
}
