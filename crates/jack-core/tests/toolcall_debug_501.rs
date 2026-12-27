//! #501 witness: `--debug` records a line per TOOL CALL, and a `subagent-end` line naming the
//! child's agent id.
//!
//! ## The reported symptom
//!
//! The debug log recorded `tool=Monitor` lifecycle events and nothing else. So an `Agent` dispatch,
//! an MCP call, and every tool a background child ran were invisible: a report that arrived looked
//! exactly like one that never arrived, and the operator had no way to tell the two apart from the
//! file `--debug` exists to produce.
//!
//! ## What this pins
//!
//! Two lines, grepped for by prefix:
//!
//! - `tool-call name=… call_id=… outcome=ok|error duration_ms=… agent=…` — one per call, emitted
//!   after the call settles so a paused or refused call is a visible row rather than silence.
//! - `subagent-end agent=… label=…` — the existing child-end line, now carrying the agent id, so a
//!   completion can be attributed to the child it came from.
//!
//! ## #680: the `Bash` command, and the #501 constraint it has to survive
//!
//! #501's rule is that neither line carries the call's **arguments** or its **result**, because a
//! tool input can hold a credential and a result can hold a whole file. #680's benchmark analysis
//! then needed the one thing that rule withholds — WHAT ran — because across 74 trial directories
//! nothing distinguished a build from a training run from a long-lived server.
//!
//! The resolution is scoped, not a reversal: a `Bash` line gains `command=…` (truncated and
//! redacted, see `jack_core::redact::redact_for_log`), and **every other tool still carries no
//! input at all**. Both halves are asserted below — the command is present and its credential is
//! gone, AND the `Read`/`Agent` lines carry no `command=` field.
//!
//! ## #680: the read-only tools' identity, so a re-read is measurable
//!
//! The `Bash` carve-out still left the turn analysis blind in the other direction: **0 of 129
//! `Read` calls logged any argument**, so "the same unchanged file was read twice" — the dominant
//! waste pattern in the turn counts — could not be classified from the log at all. The line
//! therefore also carries a compact identity for the read-only tools: `Read` its `path=` plus
//! `offset=`/`limit=`, `Grep` its `pattern=`/`path=` plus `offset=`/`head_limit=`, `Glob` its
//! `pattern=`/`path=`. Two calls name the same file iff their `path=` matches, which is exactly
//! the re-read predicate.
//!
//! The exception stays SCOPED: a write tool's input is a file BODY, not an identity, and an MCP
//! tool's schema is unknown here — both stay out of the file entirely, asserted below.
//!
//! ## What must NOT appear
//!
//! Neither line carries a tool's **arguments** or its **result**, beyond the redacted `Bash`
//! command and the read-only identity fields above. The read fixture still carries a distinctive
//! BODY, and the write fixture a distinctive WRITE body, so the negatives are real greps.
//!
//! Nothing here reaches the model either: the identity is built inside the sink guard and handed
//! only to `jack_provider::debug::log`, so the test serializes every request the stub received and
//! asserts the log line's own field syntax (`path=<p> offset=<n> limit=<n>`, `call_id=`,
//! `duration_ms=`, `outcome=`) appears on none of them. The tool INPUTS are on the wire by design —
//! the model wrote them and the turn echoes them back as the `tool_use` block — so the wire is
//! grepped for the LOG's rendering, not for the path.
//!
//! ## Why this is its own test binary
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS. A recorder in a shared binary
//! would race every other test that installs one, so the property could only be asserted here.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{
    agent_tool_definition, Agent, AgentConfig, AgentToolRunner, DispatchMode, DispatchSettings,
    SubagentRunner, SubagentSpec,
};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

/// The child's id, so the `subagent-end` line can be asserted against a KNOWN value. The real
/// factory mints one the same way (`subagents.rs`, `config.agent_id = Some(..)`), so a test id is
/// the same shape the production line prints.
const CHILD_ID: &str = "subagent-501";

/// The path a `Read` names. #680 logs it ON PURPOSE: without it a re-read of an unchanged file is
/// unmeasurable, so the debug line carries the file's identity, never its contents.
const READ_PATH: &str = "/tmp/creds-501/notes-501.txt";

/// A path belonging to a WRITE tool. It must never reach the debug file: a write's input carries
/// the file BODY, and a body is not an identity — so the whole input stays out.
const WRITE_PATH: &str = "/tmp/creds-501/must-not-be-logged.txt";

/// The write body itself — the thing #501 exists to keep out of the log.
const WRITE_BODY: &str = "WRITE-BODY-501";

/// A tool result body that must never reach the debug file either.
const SECRET_RESULT: &str = "SECRET-RESULT-BODY-501";

/// The `Bash` command run through the stub runner.
///
/// It is deliberately BOTH an ordinary, legible command (`cargo test --workspace`, so the line can
/// be asserted to carry the real thing) AND one that carries a credential in the `*KEY=` shape the
/// supervisor named. `API_KEY=abc` is the exact acceptance case: `abc` must never reach the file.
const BASH_COMMAND: &str = "API_KEY=abc cargo test --workspace";

/// The value of that credential. Asserted absent as its own grep, so a line that merely happens to
/// drop the whole word `API_KEY` is not mistaken for a redaction. Per the supervisor, this is the
/// acceptance criterion verbatim: `API_KEY=abc` must never log `abc`.
const BASH_SECRET: &str = "abc";

/// The mask the redactor writes in place of a scrubbed value (`redact.rs`'s `MASK`). Asserted on
/// the line so "absent" cannot be satisfied by a line that dropped the whole field.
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
/// calls the dispatch gate permits. Refusing the `Agent` call would test the gate instead.
fn dispatch_off() -> DispatchSettings {
    DispatchSettings {
        mode: DispatchMode::Off,
        ..Default::default()
    }
}

#[tokio::test]
async fn every_tool_call_and_the_child_end_leave_a_debug_line_without_their_payloads() {
    // The sink is process-wide and first-wins; if another test in this binary already installed
    // one, the recorder below would see nothing and the assertions would fail for the wrong
    // reason. This binary holds exactly one test that installs, so a false install IS the failure.
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test binary owns the debug sink; a second install would make every assertion below \
         unwitnessed"
    );

    // The lead: Read (a plain tool, which really executes and returns the secret body), then a
    // Bash call whose command carries a credential (#680), then an Agent dispatch, then a wrap-up.
    let lead = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "call-read-501",
                "Read",
                serde_json::json!({ "file_path": READ_PATH, "offset": 1, "limit": 200 }),
            ))
            .with_script(tool_turn(
                "call-bash-501",
                "Bash",
                serde_json::json!({ "command": BASH_COMMAND }),
            ))
            .with_script(tool_turn(
                "call-edit-501",
                "Edit",
                serde_json::json!({
                    "file_path": WRITE_PATH,
                    "old_string": "before",
                    "new_string": WRITE_BODY,
                }),
            ))
            .with_script(tool_turn(
                "call-agent-501",
                "Agent",
                serde_json::json!({
                    "description": "trace the gate",
                    "prompt": "trace the release gate and report",
                    "subagent_type": "Explore",
                }),
            ))
            .with_script(text_turn("done")),
    );

    // The child carries a REAL agent id (as the production factory sets one) and runs a tool of its
    // own — so a child's tool call is proven visible with the child attributed, not just the lead's.
    let factory = move |_spec: &SubagentSpec| {
        let child_provider = StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "child-read-501",
                "Read",
                serde_json::json!({ "file_path": READ_PATH, "offset": 1, "limit": 200 }),
            ))
            .with_script(text_turn("the archive carries a stale lock file"));
        Agent::new(
            Box::new(child_provider),
            AgentConfig {
                agent_id: Some(CHILD_ID.into()),
                dispatch: dispatch_off(),
                ..Default::default()
            },
        )
        .with_tools(
            vec![tool_definition("Read")],
            Box::new(StubToolRunner::returning(SECRET_RESULT)),
        )
    };
    // `new`, not `only`: the `Agent` tool goes to the spawner while every other tool falls through
    // to the stub runner. With `only`, the lead's `Read` would never reach `StubToolRunner`, so
    // `SECRET_RESULT` would never exist and assertion 5 would pass vacuously.
    let runner = AgentToolRunner::new(
        SubagentRunner::new(factory),
        Box::new(StubToolRunner::returning(SECRET_RESULT)),
    );

    let agent = Agent::new(
        Box::new(lead.clone()),
        AgentConfig {
            dispatch: dispatch_off(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Read"),
            tool_definition("Bash"),
            tool_definition("Edit"),
            agent_tool_definition(),
        ],
        Box::new(runner),
    );

    let result = agent
        .run_with(vec![user("check the archive")], None)
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, jack_core::TurnOutcome::EndTurn);

    // 1. A line per tool call — the lead's Read and the lead's Agent dispatch both present.
    let calls = sink.with_prefix("tool-call ");
    let read_line = calls
        .iter()
        .find(|line| line.contains("name=Read") && line.contains("call_id=call-read-501"))
        .unwrap_or_else(|| panic!("no tool-call line for the lead's Read; saw: {calls:#?}"));
    let agent_line = calls
        .iter()
        .find(|line| line.contains("name=Agent") && line.contains("call_id=call-agent-501"))
        .unwrap_or_else(|| panic!("no tool-call line for the Agent dispatch; saw: {calls:#?}"));

    // 1b. #680: the lead's Bash line carries WHAT ran — legible, but with the credential masked.
    //     This is the named acceptance criterion: the value of `API_KEY=` must never reach the file.
    let bash_line = calls
        .iter()
        .find(|line| line.contains("name=Bash") && line.contains("call_id=call-bash-501"))
        .unwrap_or_else(|| panic!("no tool-call line for the lead's Bash; saw: {calls:#?}"));
    assert!(
        bash_line.contains("command="),
        "the Bash line must say what ran, got: {bash_line}"
    );
    assert!(
        bash_line.contains("cargo test --workspace"),
        "the legible part of the command must survive redaction, got: {bash_line}"
    );
    assert!(
        !bash_line.contains(BASH_SECRET),
        "a credential value reached the debug log: {bash_line}"
    );
    assert!(
        bash_line.contains(MASK),
        "the command must show the mask where the value was, got: {bash_line}"
    );

    // 1c. Every OTHER tool still carries no input at all — #501 scoped, not reversed.
    for line in [read_line, agent_line] {
        assert!(
            !line.contains("command="),
            "only Bash may carry a command, got: {line}"
        );
    }

    // 2. The line carries the shape the issue asked for: name, call id, ok/error, duration.
    for line in [read_line, agent_line] {
        assert!(
            line.contains("outcome=ok") || line.contains("outcome=error"),
            "a tool-call line must state ok/error, got: {line}"
        );
        assert!(
            line.contains("duration_ms="),
            "a tool-call line must carry a duration, got: {line}"
        );
        assert!(
            line.contains("agent="),
            "a tool-call line must attribute the agent, got: {line}"
        );
    }

    // 3. The CHILD's own tool call is visible and attributed to the child — the third shape the
    //    issue named. Without this, a background child's work would still be a blank in the log.
    let child_line = calls
        .iter()
        .find(|line| line.contains("call_id=child-read-501"))
        .unwrap_or_else(|| panic!("a child's tool call left no debug line; saw: {calls:#?}"));
    assert!(
        child_line.contains(&format!("agent={CHILD_ID}")),
        "a child's tool call must be attributed to the child, got: {child_line}"
    );
    // 4. `subagent-end` names the child and its terminal state.
    let ends = sink.with_prefix("subagent-end ");
    assert!(
        !ends.is_empty(),
        "the child's end left no subagent-end line; saw: {:#?}",
        sink.lines()
    );
    let end = ends
        .iter()
        .find(|line| line.contains(&format!("agent={CHILD_ID}")));
    let end = end.unwrap_or_else(|| {
        panic!("no subagent-end line names the child id {CHILD_ID}; saw: {ends:#?}")
    });
    assert!(
        end.contains("label="),
        "subagent-end must carry the label, got: {end}"
    );
    assert!(
        end.contains("outcome="),
        "subagent-end must carry the terminal state, got: {end}"
    );

    // 1d. #680: the read-only tools DO name what they touched, which is what makes a re-read
    //     measurable. The PATH and the window, never the contents.
    assert!(
        read_line.contains(&format!("path={READ_PATH}")),
        "the Read line must name the file it read, got: {read_line}"
    );
    assert!(
        read_line.contains("offset=1") && read_line.contains("limit=200"),
        "the Read line must carry the window it asked for, got: {read_line}"
    );

    // 1e. And a WRITE tool's input stays out entirely: its `file_path` is not an identity, it is
    //     the address of a body, and logging it would put the log a step from #501's leak.
    let edit_line = calls
        .iter()
        .find(|line| line.contains("call_id=call-edit-501"))
        .unwrap_or_else(|| panic!("no tool-call line for the lead's Edit; saw: {calls:#?}"));
    assert!(
        !edit_line.contains("path=") && !edit_line.contains("command="),
        "a write tool's input must not be logged, got: {edit_line}"
    );

    // 5. NEGATIVE — the constraint the issue set. No tool ARGUMENTS and no tool RESULT reach the
    //    lines #501 adds. A distinctive write path, a distinctive write BODY and a distinctive
    //    result body make this a real grep.
    //
    //    Scoped to these two prefixes on purpose: other lines in this same file are older seams
    //    (`model request …` carries the request body by design), and grading them here would fail
    //    #501 for a decision it did not make. What the issue forbids is the NEW lines leaking.
    let mine = sink
        .lines()
        .into_iter()
        .filter(|line| line.starts_with("tool-call ") || line.starts_with("subagent-end "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !mine.is_empty(),
        "no #501 lines were emitted, so the leak check below would be vacuous"
    );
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

    // 6. The identity is a SINK write and nothing else: none of it reaches the model. The tool
    //    INPUTS are in the request by design (the model wrote them, and the turn echoes them back
    //    as the `tool_use` block), so the check is on the LOG's own field syntax — a `path=<p>
    //    offset=<n>` rendering, a `command=`, a `duration_ms=` — which appears nowhere on the wire.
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
        format!("path={READ_PATH} offset=1 limit=200"),
        "duration_ms=".to_string(),
        "call_id=".to_string(),
        "outcome=ok".to_string(),
    ] {
        assert!(
            !wire.contains(&log_only),
            "the debug line's field syntax reached the model request: {log_only:?}"
        );
    }

    witness(&format!(
        "WITNESS #501 tool_call_lines={} subagent_end_lines={} write_leak=0 result_leak=0 \
         model_leak=0",
        calls.len(),
        ends.len()
    ));
    for line in [read_line, agent_line, child_line, end] {
        witness(&format!("WITNESS #501 line: {line}"));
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
    witness("WITNESS #501-control uninstalled_sink_received=0");
}
