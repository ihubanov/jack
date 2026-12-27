//! #722 item 4 witness: a `PreToolUse` hook deny leaves the deny class and the hook's name on the
//! `--debug` `tool-call` line, so a watcher can count denies from the log alone.
//!
//! ## What is pinned
//!
//! One real turn through the loop's dispatch seam, with a project-level `PreToolUse` command hook
//! that refuses the call. The `--debug` sink records the `tool-call` line and it must carry
//! `failure=hook-deny:<hook name>` — the refusal class **plus** which hook refused — so a watcher
//! can count denies, and tell one guard from another, from the log alone. The retired constant-word
//! spelling (`failure=hook-blocked`) must not appear.
//!
//! The name is the guard script's basename (`no-local-build.sh`), read from the hook's own command
//! by `jack_hooks::hook_name` — bounded and log-safe, never the whole command line.
//!
//! ## Why this is its own test binary
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS. A recorder in a shared binary
//! would race every other test that installs one, so the property could only be asserted here. The
//! binary holds exactly ONE test, so a failed install is itself the failure.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use jack_core::hooks::{CommandHookEmitter, HookTurnObserver, SubagentHookSeam};
use jack_core::hooks_agent::NoAgentTransport;
use jack_core::hooks_prompt::NoPromptTransport;
use jack_core::testing::{StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

/// The guard script's basename. `hook_name` reports the leaf of the script a `command` hook runs,
/// so this is the exact token the `failure=` field must name.
const HOOK_SCRIPT_NAME: &str = "no-local-build.sh";

/// The hook's own refusal text — the model-visible reason. Used to prove the deny really came from
/// the guard and not from some other gate.
const DENY_REASON: &str = "no-local-build: do not run a build on this machine";

const TOOL_CALL_ID: &str = "call-deny-722";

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
}

/// Write a witness DIRECTLY to fd 2: libtest captures the Rust print macros and hides them for a
/// PASSING test, so a witness printed with `println!` would never reach the CI trace.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

fn bash_tool() -> ToolDefinition {
    ToolDefinition {
        name: "Bash".into(),
        description: "Run a shell command".into(),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

fn user_message() -> Vec<Message> {
    vec![Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "Use the Bash tool to run: cargo build".into(),
        }],
        is_meta: false,
        origin: Origin::Operator,
    }]
}

/// The stub model: one `Bash` call, then a wrap-up. Identical in both arms of the #722 assertion —
/// only the source of the deny differs (main vs. the change).
fn one_bash_call() -> StubProvider {
    StubProvider::new(Quirks::VANILLA)
        .with_script(vec![
            Event::ToolCallDelta {
                id: TOOL_CALL_ID.into(),
                name: Some("Bash".into()),
                arguments_json: serde_json::json!({ "command": "cargo build" }).to_string(),
            },
            Event::MessageStop {
                stop_reason: StopReason::ToolUse,
            },
        ])
        .with_script(vec![
            Event::TextDelta {
                text: "done".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ])
}

#[tokio::test]
async fn a_pre_tool_use_deny_logs_the_deny_class_and_the_hook_name() {
    // The sink is process-wide and first-wins; this binary holds exactly one test that installs, so
    // a false install IS the failure.
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test binary owns the debug sink; a second install would make the assertion unwitnessed"
    );

    let cwd: PathBuf =
        std::env::temp_dir().join(format!("jack-722-hook-deny-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cwd);
    std::fs::create_dir_all(&cwd).expect("create the fixture dir");
    // A real guard script, run by basename: `hook_name` reports the leaf of the script a command
    // hook names, so the `failure=` field carries this exact token.
    let script = cwd.join(HOOK_SCRIPT_NAME);
    std::fs::write(
        &script,
        format!(
            "#!/bin/bash\ncat >/dev/null\nprintf '{{\"decision\":\"block\",\"reason\":\"{DENY_REASON}\"}}'\n"
        ),
    )
    .expect("write the guard script");
    let command = format!("bash '{}'", script.display());

    let config: jack_hooks::HooksConfig = serde_json::from_value(serde_json::json!({
        "PreToolUse": [ { "hooks": [
            { "type": "command", "command": command, "timeout": 20 }
        ] } ]
    }))
    .expect("the hooks config parses");
    let emitter = CommandHookEmitter::new(
        Arc::new(config),
        cwd.clone(),
        Arc::new(NoPromptTransport),
        Arc::new(NoAgentTransport),
    );
    let seam = SubagentHookSeam::new(
        Arc::new(emitter),
        "66666666-7777-4888-8999-000000000000",
        cwd.join("transcript.jsonl").to_string_lossy(),
        cwd.to_string_lossy(),
    );
    let observer = HookTurnObserver::new(seam, None);

    let agent = Agent::new(
        Box::new(one_bash_call()),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![bash_tool()],
        Box::new(StubToolRunner::returning("the tool must not run")),
    );

    let result = agent
        .run_with(user_message(), Some(&observer))
        .await
        .expect("the stub turn completes");

    // The hook really denied the call: the model-visible result carries the guard's own reason.
    let denied = result
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .any(|block| {
            matches!(
                block,
                ContentBlock::ToolResult { content, is_error: true, .. }
                    if content.as_str().is_some_and(|text| text.contains(DENY_REASON))
            )
        });
    assert!(
        denied,
        "the hook's own reason must reach the model-visible tool_result: {:?}",
        result.messages
    );

    // The witness: the `tool-call` line for this refused call.
    let lines = sink.lines();
    let call_line = lines
        .iter()
        .find(|line| line.starts_with("tool-call ") && line.contains("call_id=call-deny-722"))
        .unwrap_or_else(|| panic!("no tool-call line for the refused call; saw: {lines:#?}"));
    witness(&format!("witness tool-call line: {call_line}"));

    assert!(
        call_line.contains("outcome=error"),
        "a refused call is an error row, got: {call_line}"
    );
    // #722 item 4: the deny class AND the hook's name, on the one line a watcher counts.
    let expected = format!("failure=hook-deny:{HOOK_SCRIPT_NAME}");
    assert!(
        call_line.contains(&expected),
        "the tool-call line must carry `{expected}`, got: {call_line}"
    );
    // The retired constant-word spelling must be gone, so a watcher cannot double-count a row.
    assert!(
        !call_line.contains("failure=hook-blocked"),
        "the old constant-word class must not be emitted, got: {call_line}"
    );
}
