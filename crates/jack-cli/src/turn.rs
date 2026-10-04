//! The live `-p` turn (M1 acceptance, issue #33).
//!
//! Wires the three seams into one run: the live `anthropic-wire` provider
//! ([`AnthropicWire::live_from_env`], talking to `ANTHROPIC_BASE_URL`), the agent loop
//! (jack-core), and the real built-in tools run through jack-tools' permission-gated
//! [`ToolRuntime`]. The turn's transcript is emitted on stdout.
//!
//! Compiled only under the `live-transport` feature (it needs `reqwest`); the fleet's
//! rustc-1.87 default build stays green without it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use async_trait::async_trait;
use jack_core::{Agent, AgentConfig, RunResult, ToolOutput, ToolRunner, TurnOutcome};
use jack_perm::{
    DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest,
    WorkspaceTrust,
};
use jack_provider::{AnthropicWire, ContentBlock, Message, Role, ToolDefinition};

/// Run one turn against the live gateway, printing its transcript.
pub async fn run_turn(prompt: &str, format: &str, model: Option<&str>) -> ExitCode {
    let provider = match AnthropicWire::live_from_env() {
        Ok(provider) => provider,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // The real built-in tools, gated by the permission engine before they run.
    let set = jack_tools::default_set();
    let tools: Vec<ToolDefinition> = set
        .names()
        .filter_map(|name| set.get(name))
        .map(|tool| ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.schema(),
        })
        .collect();
    let engine: Arc<dyn PermissionEngine> = Arc::new(AllowAll);
    let runtime = jack_tools::ToolRuntime::new(set, engine, cwd.clone(), WorkspaceTrust::Trusted);
    let runner = PermittedRunner { runtime, cwd };

    let model = model
        .map(str::to_string)
        .or_else(|| std::env::var("ANTHROPIC_MODEL").ok())
        .unwrap_or_default();
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            model,
            max_turns: 8,
            ..Default::default()
        },
    )
    .with_tools(tools, Box::new(runner));

    let messages = vec![Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: prompt.to_string(),
        }],
    }];

    match agent.run(messages).await {
        Ok(result) => {
            emit(&result, format);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: provider: {err}");
            ExitCode::from(1)
        }
    }
}

/// Print the turn's transcript in the requested format.
fn emit(result: &RunResult, format: &str) {
    if format == "json" || format == "stream-json" {
        let success = matches!(result.outcome, TurnOutcome::EndTurn);
        let record = serde_json::json!({
            "type": "result",
            "subtype": if success { "success" } else { "error" },
            "num_turns": result.turns,
            "outcome": format!("{:?}", result.outcome),
            "messages": result.messages,
        });
        println!("{record}");
        return;
    }
    // text: the final assistant text.
    let text = result
        .messages
        .iter()
        .rev()
        .find_map(|message| {
            if message.role != Role::Assistant {
                return None;
            }
            let joined: String = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            (!joined.is_empty()).then_some(joined)
        })
        .unwrap_or_default();
    println!("{text}");
}

/// A `jack-core` [`ToolRunner`] over jack-tools' permission-gated runtime.
struct PermittedRunner {
    runtime: jack_tools::ToolRuntime,
    cwd: PathBuf,
}

#[async_trait]
impl ToolRunner for PermittedRunner {
    async fn run(&self, tool: &str, input: &serde_json::Value) -> ToolOutput {
        let ctx = jack_tools::ToolContext {
            workspace_root: self.cwd.clone(),
            cwd: self.cwd.clone(),
            call_id: String::new(),
        };
        match self.runtime.invoke(tool, input.clone(), &ctx).await {
            jack_tools::Outcome::Ok { content, .. } => ToolOutput {
                content,
                is_error: false,
            },
            jack_tools::Outcome::Error { message } => ToolOutput {
                content: message,
                is_error: true,
            },
            jack_tools::Outcome::Denied { reason } => ToolOutput {
                content: reason,
                is_error: true,
            },
        }
    }
}

/// M1 permission engine: stands the gate in place (every call is consulted) but never denies.
/// A rule-based engine lands at M2 (`docs/spec/perm/permission-model.md`).
struct AllowAll;

#[async_trait]
impl PermissionEngine for AllowAll {
    async fn evaluate(&self, _request: &PermissionRequest, _ctx: &PermissionContext) -> Decision {
        Decision::Allow
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        &[]
    }
}
