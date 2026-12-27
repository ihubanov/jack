//! #680 witness: turning the debug sink ON changes the model request by **nothing**.
//!
//! ## The claim this proves
//!
//! #680 put a file's identity (`path=`, `pattern=`, `offset=`/`limit=`) on the `tool-call` debug
//! line. The point of that change is that it is a SINK write: it must be invisible to the model, so
//! a run with `--debug` on and a run with it off must ask the model for the SAME thing. The
//! existing binaries assert the weaker, cheaper half — that the log line's field syntax does not
//! appear in a serialized request. That is a grep for a rendering: it cannot see an indirect effect
//! (an extra message, a reordered block, a changed prompt) and it would pass just as well if the
//! identity rode along in a shape the grep does not spell.
//!
//! This binary is the differential. It drives the SAME scripted turn **twice, in two fresh
//! processes**, once with a debug sink installed and once without, and asserts the serialized
//! request sequences are byte-identical, request for request.
//!
//! ## Why two processes, and why BOTH are children
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS, so one process cannot hold both
//! arms: the first install wins and a second is refused. The arms are therefore separate processes,
//! re-entered through `std::env::current_exe` (the pattern
//! `team::tests::cross_process_appenders_keep_every_entry` uses for #465).
//!
//! Both arms are children of the test below, spawned the same way into the same inherited
//! environment. That symmetry is the point: comparing a long-lived suite process against a fresh
//! child would confound the debug flag with whatever earlier tests left in the parent (an env var,
//! a cwd, a global). Two fresh children differ in exactly one thing — [`ENV_ARM`].
//!
//! ## Why the child also writes its log lines
//!
//! A comparison of two empty request lists would pass vacuously, and a "debug" arm whose sink was
//! never installed would just be the plain arm twice — it would compare equal for free. Each child
//! therefore writes the lines its sink received, and the parent refuses to compare unless the
//! debug arm's lines actually carry the identity (`tool-call `, `path=`, `call_id=`) AND the plain
//! arm's carry none. The arms are proven to differ before they are compared.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, DispatchMode, DispatchSettings};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

/// Set in a child's environment: the arm to run. `debug` installs a sink, `plain` does not.
const ENV_ARM: &str = "JACK_TOOLCALL_NEUTRAL_680_ARM";

/// Set in a child's environment: the path prefix it writes its two observations to.
const ENV_OUT: &str = "JACK_TOOLCALL_NEUTRAL_680_OUT";

/// The exact name each child is re-entered with, so `--exact` runs only that test.
const CHILD_TEST: &str = "neutral_arm_writes_its_observations";

/// The path a `Read` names — the identity #680 puts on the line.
const READ_PATH: &str = "/tmp/toolcall-neutral-680/notes.txt";

/// The `Grep` pattern and directory, which the line also carries.
const GREP_PATTERN: &str = "fn main";
const GREP_PATH: &str = "/src";

/// The body of the `Bash` credential. `glpat-` plus at least twenty more characters is the shape
/// `redact_for_log` masks, so the debug arm really exercises redaction rather than a command that
/// happens to need none.
const TOKEN_BODY: &str = "AAAAAAAAAAAAAAAAAAAAAAAA";

/// A result body that must not reach a request as a consequence of logging (#501's promise).
const SECRET_RESULT: &str = "SECRET-RESULT-NEUTRAL-680";

/// A sink that keeps every line it is handed, so a child can prove which arm it ran.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.lines_mut().push(message.to_string());
    }
}

impl LineRecorder {
    fn lines_mut(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lines(&self) -> Vec<String> {
        self.lines_mut().clone()
    }
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some(name.into()),
            arguments_json: input.to_string(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn tool_definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

/// Auto-dispatch OFF: the question here is whether LOGGING moves the request, not which calls the
/// dispatch gate permits. A refused call would change the turn instead.
fn dispatch_off() -> DispatchSettings {
    DispatchSettings {
        mode: DispatchMode::Off,
        ..Default::default()
    }
}

/// The one scripted turn both arms run, serialized request by request.
///
/// Deterministic by construction: no system block, no session id (which would enable the dynmem
/// fold), no language anchor, a fixed model and fixed tool descriptions. The only thing that
/// varies between the two children is whether a debug sink exists.
async fn drive() -> Vec<String> {
    let command = format!("git push https://gitlab.invalid/x.git glpat-{TOKEN_BODY}");
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "call-read-neutral-680",
                "Read",
                serde_json::json!({ "file_path": READ_PATH, "offset": 1, "limit": 200 }),
            ))
            .with_script(tool_turn(
                "call-grep-neutral-680",
                "Grep",
                serde_json::json!({ "pattern": GREP_PATTERN, "path": GREP_PATH }),
            ))
            .with_script(tool_turn(
                "call-bash-neutral-680",
                "Bash",
                serde_json::json!({ "command": command }),
            ))
            .with_script(text_turn("done")),
    );

    let agent = Agent::new(
        Box::new(stub.clone()),
        AgentConfig {
            // A smaller wire surface keeps the comparison about the turn, not about the prompt.
            system: None,
            dispatch: dispatch_off(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Read"),
            tool_definition("Grep"),
            tool_definition("Bash"),
        ],
        Box::new(StubToolRunner::returning(SECRET_RESULT)),
    );

    let result = agent
        .run_with(vec![user("survey the tree")], None)
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, jack_core::TurnOutcome::EndTurn);

    stub.requests()
        .iter()
        .map(|request| serde_json::to_string(request).expect("a request serializes"))
        .collect()
}

/// One ARM, in a child process: run the turn, write what it asked and what its sink saw.
///
/// Inert unless the parent set [`ENV_OUT`], so a normal suite run just passes.
#[tokio::test]
async fn neutral_arm_writes_its_observations() {
    let Ok(out) = std::env::var(ENV_OUT) else {
        return;
    };
    let arm = std::env::var(ENV_ARM).unwrap_or_default();

    let sink = Arc::new(LineRecorder::default());
    match arm.as_str() {
        "debug" => assert!(
            jack_provider::debug::install(sink.clone()),
            "the debug arm must own the process-wide sink"
        ),
        "plain" => assert!(
            !jack_provider::debug::enabled(),
            "the plain arm must run with no debug sink installed"
        ),
        other => panic!("unknown arm {other:?}"),
    }

    let requests = drive().await;
    assert!(
        !requests.is_empty(),
        "the {arm} arm recorded no request, so the parent would compare nothing"
    );

    std::fs::write(&out, requests.join("\n")).expect("the child writes its requests");
    std::fs::write(format!("{out}.log"), sink.lines().join("\n"))
        .expect("the child writes the lines its sink received");
}

/// The parent: two fresh children, identical but for the sink, must ask the model for the same
/// bytes.
///
/// A plain `#[test]`, not a `#[tokio::test]`: the parent never drives a turn itself — it only
/// spawns the two arms and compares what they wrote — so it has nothing to await.
#[test]
fn turning_the_debug_sink_on_does_not_change_the_model_request() {
    // A child of a child: nothing to compare against.
    if std::env::var_os(ENV_OUT).is_some() {
        return;
    }

    let exe = std::env::current_exe().expect("the test binary path");
    let stem = format!("jack-toolcall-neutral-680-{}", std::process::id());
    let root = std::env::temp_dir().join(stem);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("a scratch directory");

    // Each arm: spawn, then read back the two observations. Spawned the same way, from the same
    // inherited environment, so the only variable left is `ENV_ARM`.
    let run_arm = |arm: &str| {
        let out = root.join(arm);
        let status = std::process::Command::new(&exe)
            .args(["--exact", CHILD_TEST])
            .env(ENV_ARM, arm)
            .env(ENV_OUT, out.to_string_lossy().as_ref())
            .status()
            .expect("spawn the arm process");
        assert!(status.success(), "the {arm} arm process failed: {status}");
        let requests = std::fs::read_to_string(&out)
            .unwrap_or_else(|err| panic!("the {arm} arm wrote no requests: {err}"))
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let logged = std::fs::read_to_string(log_path(&out))
            .unwrap_or_else(|err| panic!("the {arm} arm wrote no log: {err}"));
        (requests, logged)
    };

    let (plain, plain_log) = run_arm("plain");
    let (debug, debug_log) = run_arm("debug");

    // The arms are proven to DIFFER before they are compared: a debug arm whose sink never received
    // the identity would be the plain arm twice, and would compare equal for free.
    assert!(
        !plain_log.contains("tool-call "),
        "the plain arm emitted a tool-call line, so the arms do not differ: {plain_log}"
    );
    assert!(
        debug_log.contains("tool-call "),
        "the debug arm emitted no tool-call line, so it was never armed: {debug_log}"
    );
    assert!(
        debug_log.contains(&format!("path={READ_PATH}")),
        "the debug arm did not log the Read identity: {debug_log}"
    );
    assert!(
        debug_log.contains("call_id="),
        "the debug arm's line carries no call id, so it is not the #680 line: {debug_log}"
    );

    // THE CLAIM: logging is invisible to the model. Same number of calls, same bytes each.
    assert_eq!(
        plain.len(),
        debug.len(),
        "the debug sink changed how many requests the turn made: plain={} debug={}",
        plain.len(),
        debug.len()
    );
    for (index, (plain_request, debug_request)) in plain.iter().zip(debug.iter()).enumerate() {
        assert_eq!(
            plain_request, debug_request,
            "request {index} differs between a run with the debug sink on and one with it off, so \
             the log line reached the model"
        );
    }

    // And the cheap half, kept beside the differential: no request carries the log's rendering.
    let wire = plain.join("\n");
    for log_only in [
        format!("path={READ_PATH}"),
        "call_id=".to_string(),
        "duration_ms=".to_string(),
        "outcome=ok".to_string(),
    ] {
        assert!(
            !wire.contains(&log_only),
            "the debug line's field syntax reached the model request: {log_only:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);

    witness(&format!(
        "WITNESS #680-neutral requests_compared={} debug_arm_armed=1 plain_arm_silent=1 \
         identical=1",
        plain.len()
    ));
}

/// Where a child writes the lines its sink received: its request file plus `.log`.
fn log_path(out: &std::path::Path) -> std::path::PathBuf {
    let mut path = out.as_os_str().to_os_string();
    path.push(".log");
    std::path::PathBuf::from(path)
}

/// Write a witness DIRECTLY to fd 2: libtest captures the print macros and hides them for a
/// PASSING test, so a witness printed with `println!` would never reach the CI trace.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}
