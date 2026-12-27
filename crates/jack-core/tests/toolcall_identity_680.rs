//! #680 witness: the `--debug` `tool-call` line carries a privacy-SAFE IDENTITY for the read-only
//! tools, and NO input at all for the rest.
//!
//! ## The blindness this closes
//!
//! #501 kept every tool's arguments out of the `tool-call` line, because a tool input can hold a
//! credential. The benchmark analysis behind #680 measured what that cost: **0 of 129 `Read` calls
//! logged any argument**, so "the same unchanged file was read twice" — the dominant waste pattern
//! in the turn counts — could not be classified from the log at all. A step-economy analysis needs
//! the FILE, not the contents.
//!
//! So the line now carries a compact identity for the read-only tools only:
//!
//! - `Read`  → `path=` plus `offset=`/`limit=` when the call bounded its window;
//! - `Grep`  → `pattern=`/`path=` plus `offset=`/`head_limit=`;
//! - `Glob`  → `pattern=`/`path=`;
//! - `Bash`  → `command=`, truncated and redacted (the #680 carve-out #501 already scoped).
//!
//! Two calls name the same file iff their `path=` matches, which is exactly the re-read predicate.
//!
//! ## What must stay OUT
//!
//! The carve-out is scoped, not a reversal. A **write** tool's input is a file BODY, not an
//! identity, so `Edit`/`Write`/`NotebookEdit` contribute no field. An **MCP** tool's schema is
//! unknown here, so none can be promised safe and it contributes none either. Both are asserted
//! below against real lines, so a change that widened the carve-out reds here rather than quietly
//! putting a body or an unknown input one step from #501's leak.
//!
//! ## Redaction, on the Bash leg
//!
//! The one shape the task named for Bash is a **token-shaped** credential — `glpat-…` — which no
//! `*KEY=` assignment rule can see, because there is no noun beside it. The line must keep the
//! legible command head (so the operator still knows what ran) and show the mask where the token
//! was. Every value on this path goes through `jack_core::redact::redact_for_log`.
//!
//! ## Nothing reaches the model
//!
//! The identity is built inside the sink guard and handed only to `jack_provider::debug::log`, so
//! this test serializes every request the stub received and asserts the log line's own field syntax
//! (` path=<p> offset=<n>`, ` command=`, ` pattern=`, `duration_ms=`, `call_id=`) appears on none
//! of them. The tool INPUTS are on the wire by design — the model wrote them and the turn echoes
//! them back as `tool_use` blocks — so the wire is grepped for the LOG's rendering, not the path.
//!
//! ## Why this is its own test binary
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS. A recorder in a shared binary
//! would race every other test that installs one, so the property can only be asserted here.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, DispatchMode, DispatchSettings};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

/// The path a `Read` names. #680 logs it ON PURPOSE: without it a re-read of an unchanged file is
/// unmeasurable, so the line carries the file's identity, never its contents.
const READ_PATH: &str = "/tmp/toolcall-680/notes.txt";

/// The `Grep` pattern and the directory it searched. Both are identities, both are logged.
const GREP_PATTERN: &str = "fn main";
const GREP_PATH: &str = "/src";

/// The `Glob` pattern. A glob carries no path here, so no `path=` may be invented for it.
const GLOB_PATTERN: &str = "**/*.rs";

/// A path belonging to a WRITE tool. It must never reach the debug file: a write's input carries
/// the file BODY, and a body is not an identity — so the whole input stays out.
const WRITE_PATH: &str = "/tmp/toolcall-680/must-not-be-logged.txt";

/// The write body itself — the thing #501 exists to keep out of the log.
const WRITE_BODY: &str = "WRITE-BODY-680";

/// A tool result body that must never reach the debug file either.
const SECRET_RESULT: &str = "SECRET-RESULT-680";

/// The mask the redactor writes in place of a scrubbed value (`redact.rs`'s `MASK`). Asserted on
/// the line so "the token is absent" cannot be satisfied by a line that dropped the whole field.
const MASK: &str = "[REDACTED]";

#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

impl LineRecorder {
    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Every line starting with `prefix`.
    fn with_prefix(&self, prefix: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|line| line.starts_with(prefix))
            .collect()
    }
}

/// The single `tool-call` line whose `call_id=` names `id`, or a panic listing what WAS logged.
fn find_line<'a>(lines: &'a [String], id: &str) -> &'a String {
    let want = format!("call_id={id}");
    lines
        .iter()
        .find(|line| line.contains(&want))
        .unwrap_or_else(|| panic!("no tool-call line for {id}; saw: {lines:#?}"))
}

/// Write a witness DIRECTLY to fd 2: libtest captures the Rust print macros and hides them for a
/// PASSING test, so a witness printed with `println!` would never reach the CI trace.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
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

/// Auto-dispatch OFF for this fixture: the question here is what the DEBUG SINK records, not which
/// calls the dispatch gate permits. Refusing a hand-off would test the gate instead.
fn dispatch_off() -> DispatchSettings {
    DispatchSettings {
        mode: DispatchMode::Off,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_tool_call_names_its_identity_and_never_its_body() {
    // The sink is process-wide and first-wins; if another test in this binary already installed
    // one, the recorder below would see nothing and the assertions would fail for the wrong
    // reason. This binary holds exactly one test that installs, so a false install IS the failure.
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test binary owns the debug sink; a second install would make every assertion below \
         unwitnessed"
    );

    // A token-shaped credential — the exact shape an assignment rule cannot see, because there is
    // no `*KEY=` noun beside it. `redact_for_log`'s `glpat-` rule masks it (body ≥ 20 chars).
    let token = format!("glpat-{}", "A".repeat(24));
    let bash_command = format!("git push https://gitlab.invalid/x.git {token}");

    // Eight tool turns, then a wrap-up. Each turn is one scripted provider round-trip. The
    // read-only three carry an identity; Bash carries a command; the write/MCP four must carry
    // nothing.
    let lead = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "call-read-680",
                "Read",
                serde_json::json!({ "file_path": READ_PATH, "offset": 1, "limit": 200 }),
            ))
            .with_script(tool_turn(
                "call-grep-680",
                "Grep",
                serde_json::json!({
                    "pattern": GREP_PATTERN,
                    "path": GREP_PATH,
                    "offset": 10,
                    "head_limit": 5,
                }),
            ))
            .with_script(tool_turn(
                "call-glob-680",
                "Glob",
                serde_json::json!({ "pattern": GLOB_PATTERN }),
            ))
            .with_script(tool_turn(
                "call-bash-680",
                "Bash",
                serde_json::json!({ "command": bash_command }),
            ))
            .with_script(tool_turn(
                "call-edit-680",
                "Edit",
                serde_json::json!({
                    "file_path": WRITE_PATH,
                    "old_string": "before",
                    "new_string": WRITE_BODY,
                }),
            ))
            .with_script(tool_turn(
                "call-write-680",
                "Write",
                serde_json::json!({ "file_path": WRITE_PATH, "content": WRITE_BODY }),
            ))
            .with_script(tool_turn(
                "call-notebook-680",
                "NotebookEdit",
                serde_json::json!({ "notebook_path": "/tmp/toolcall-680/x.ipynb" }),
            ))
            .with_script(tool_turn(
                "call-mcp-680",
                "mcp__squire__search",
                serde_json::json!({ "q": "anything" }),
            ))
            .with_script(text_turn("done")),
    );

    let agent = Agent::new(
        Box::new(lead.clone()),
        AgentConfig {
            // No system block: this test is about the SINK, and a smaller wire surface keeps the
            // "not on the request" assertion a real grep rather than a needle in a prompt.
            system: None,
            dispatch: dispatch_off(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Read"),
            tool_definition("Grep"),
            tool_definition("Glob"),
            tool_definition("Bash"),
            tool_definition("Edit"),
            tool_definition("Write"),
            tool_definition("NotebookEdit"),
            tool_definition("mcp__squire__search"),
        ],
        Box::new(StubToolRunner::returning(SECRET_RESULT)),
    );

    let result = agent
        .run_with(vec![user("survey the tree")], None)
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, jack_core::TurnOutcome::EndTurn);

    let calls = sink.with_prefix("tool-call ");
    assert!(
        !calls.is_empty(),
        "no tool-call line was emitted, so every assertion below would be vacuous"
    );

    // 1. Read names its FILE and its window — the whole point of the change.
    let read = find_line(&calls, "call-read-680");
    assert!(
        read.contains(&format!("path={READ_PATH}")),
        "the Read line must name the file it read, got: {read}"
    );
    assert!(
        read.contains("offset=1") && read.contains("limit=200"),
        "the Read line must carry the window it asked for, got: {read}"
    );
    assert!(
        !read.contains("command="),
        "a Read line names its path, never a command, got: {read}"
    );

    // 2. Grep names its PATTERN, its path, and the window it asked rg for.
    let grep = find_line(&calls, "call-grep-680");
    assert!(
        grep.contains(&format!("pattern={GREP_PATTERN}")),
        "the Grep line must name the pattern it searched, got: {grep}"
    );
    assert!(
        grep.contains(&format!("path={GREP_PATH}")),
        "the Grep line must name where it searched, got: {grep}"
    );
    assert!(
        grep.contains("offset=10") && grep.contains("head_limit=5"),
        "the Grep line must carry its bounds, got: {grep}"
    );

    // 3. Glob names its PATTERN — and nothing it did not send.
    let glob = find_line(&calls, "call-glob-680");
    assert!(
        glob.contains(&format!("pattern={GLOB_PATTERN}")),
        "the Glob line must name the pattern it matched, got: {glob}"
    );
    assert!(
        !glob.contains("path="),
        "Glob sent no path, so no path= may be invented for it, got: {glob}"
    );

    // 4. Bash names WHAT ran, legibly — and the token-shaped credential is masked, not printed.
    let bash = find_line(&calls, "call-bash-680");
    assert!(
        bash.contains("command="),
        "the Bash line must say what ran, got: {bash}"
    );
    assert!(
        bash.contains("git push") && bash.contains("gitlab.invalid/x.git"),
        "the legible part of the command must survive redaction, got: {bash}"
    );
    assert!(
        !bash.contains(&token),
        "a token-shaped credential reached the debug log: {bash}"
    );
    assert!(
        bash.contains(&format!("glpat-{MASK}")),
        "the command must show the mask where the token was, got: {bash}"
    );
    assert!(
        !bash.contains("path="),
        "a Bash line names its command, never a path, got: {bash}"
    );

    // 5. NEGATIVE — every other tool carries NO input field at all. A write's body is not an
    //    identity and an MCP schema is unknown here, so neither may contribute one. The absence is
    //    the assertion: the line ends at `agent=…`.
    for id in [
        "call-edit-680",
        "call-write-680",
        "call-notebook-680",
        "call-mcp-680",
    ] {
        let line = find_line(&calls, id);
        for field in [
            " path=",
            " pattern=",
            " command=",
            " offset=",
            " head_limit=",
        ] {
            assert!(
                !line.contains(field),
                "{id} must log no input field {field:?}, got: {line}"
            );
        }
    }

    // 6. NEGATIVE — a write's path, a write's BODY and a result's body never reach the lines
    //    #501/#680 own. They are distinctive values, so this is a real grep.
    let mine = sink
        .lines()
        .into_iter()
        .filter(|line| line.starts_with("tool-call ") || line.starts_with("subagent-end "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !mine.contains(WRITE_PATH),
        "a write tool's arguments reached the debug log: {mine}"
    );
    assert!(
        !mine.contains(WRITE_BODY),
        "a write tool's body reached the debug log: {mine}"
    );
    assert!(
        !mine.contains(SECRET_RESULT),
        "a tool's result body reached the debug log: {mine}"
    );

    // 7. The identity is a SINK write and nothing else: none of it reaches the model. The tool
    //    INPUTS are on the request by design (the model wrote them, and the turn echoes them back
    //    as `tool_use` blocks), so the check is on the LOG's own field syntax — a `path=<p>`,
    //    ` pattern=`, ` command=`, `duration_ms=`, `call_id=` — which appears nowhere on the wire.
    let wire = lead
        .requests()
        .iter()
        .map(|request| serde_json::to_string(request).expect("a request serializes"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !wire.is_empty(),
        "no request was recorded, so the no-leak-to-the-model check would be vacuous"
    );
    for log_only in [
        // The exact rendering the sink produces. If the identity were appended to a message or a
        // tool result, this substring would be ON the wire.
        format!(" path={READ_PATH}"),
        " command=".to_string(),
        " pattern=".to_string(),
        "duration_ms=".to_string(),
        "call_id=".to_string(),
    ] {
        assert!(
            !wire.contains(&log_only),
            "the debug line's field syntax reached the model request: {log_only:?}"
        );
    }

    witness(&format!(
        "WITNESS #680 identity: read_path=1 read_window=1 grep_pattern=1 glob_pattern=1 \
         bash_redacted=1 write_and_mcp_input=0 body_leak=0 model_leak=0 tool_call_lines={}",
        calls.len()
    ));
    for line in [
        find_line(&calls, "call-read-680"),
        find_line(&calls, "call-grep-680"),
        find_line(&calls, "call-glob-680"),
        find_line(&calls, "call-bash-680"),
    ] {
        witness(&format!("WITNESS #680 line: {line}"));
    }
}

/// Positive control: a recorder that was never installed receives nothing.
///
/// `install` is process-wide and first-wins, so this asserts the property the gate above relies on
/// — lines arrive ONLY through an installed sink — instead of assuming the test above runs first.
#[test]
fn a_recorder_with_no_sink_installed_sees_nothing() {
    let never_installed = Arc::new(LineRecorder::default());
    jack_provider::debug::log("control line that must not reach an uninstalled sink");
    assert!(
        never_installed.lines().is_empty(),
        "a sink that was never installed received a line: {:?}",
        never_installed.lines()
    );
    witness("WITNESS #680-control uninstalled_sink_received=0");
}
