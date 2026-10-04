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
use jack_core::session::{Session, SessionPlan, SessionStore};
use jack_core::{Agent, AgentConfig, RunResult, ToolOutput, ToolRunner, TurnOutcome};
use jack_mcp::{
    connect, McpError, McpServerConfig, McpTransport, ServerSession, StdioTransport,
    TransportConfig,
};
use jack_perm::{Decision, PermissionEngine, PermissionRule, RulesEngine, Ruleset, WorkspaceTrust};
use jack_provider::{AnthropicWire, ContentBlock, Message, Role, ToolDefinition};
use jack_tools::{Tool as _, ToolContext};
use serde_json::Value;

/// Run one turn against the live gateway, printing its transcript.
///
/// When `mcp_config` is given (`--mcp-config`), its `mcpServers` are connected (stdio, #55) and
/// their tools are advertised to the model and dispatched through the same loop as built-ins.
///
/// The `plan` decides the session: a new transcript, an in-place `--resume`, or a `--fork-session`
/// copy. On resume the prior messages are loaded and sent as context, so the model continues the
/// same conversation; each record is `fsync`ed as it is written, so the transcript survives an
/// abrupt process death (spec `docs/spec/session/session-store.md`; issue #65/#69).
pub async fn run_turn(
    prompt: &str,
    format: &str,
    model: Option<&str>,
    mcp_config: Option<&str>,
    plan: &SessionPlan,
) -> ExitCode {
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
    let mut tools: Vec<ToolDefinition> = set
        .names()
        .filter_map(|name| set.get(name))
        .map(|tool| ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.schema(),
        })
        .collect();
    let engine: Arc<dyn PermissionEngine> = Arc::new(engine_from_env());
    let runtime = jack_tools::ToolRuntime::new(set, engine, cwd.clone(), WorkspaceTrust::Trusted);
    let permitted = PermittedRunner {
        runtime,
        cwd: cwd.clone(),
    };

    // MCP servers from `--mcp-config` (the M3 gate, #55): connect, then advertise their tools.
    let (mcp_tools, mcp_defs) = match mcp_config {
        None => (Vec::new(), Vec::new()),
        Some(cfg) => match connect_mcp_servers(cfg).await {
            Ok(pair) => pair,
            Err(msg) => {
                eprintln!("error: --mcp-config: {msg}");
                return ExitCode::from(1);
            }
        },
    };
    tools.extend(mcp_defs);

    let runner = McpRunner {
        permitted,
        mcp: mcp_tools,
    };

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

    // Open (or copy, or create) the transcript before the model call, so the user turn is on
    // disk even if this process is killed mid-turn (§5, §6).
    let store = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    let mut session: Option<Session> = if plan.persist {
        let opened = match &plan.resume_from {
            Some(parent) if plan.fork => store.fork(parent, &plan.id),
            Some(parent) => store.resume(parent),
            None => store.create(&plan.id),
        };
        match opened {
            Ok(session) => Some(session),
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };

    let history = match session.as_ref() {
        Some(session) => match session.history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };

    let mut messages = history;
    messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: prompt.to_string(),
        }],
    });
    let initial_len = messages.len();

    if let Some(session) = session.as_mut() {
        if let Err(err) = session.record_prompt(prompt) {
            eprintln!("error: session: {err}");
            return ExitCode::from(1);
        }
    }

    match agent.run(messages).await {
        Ok(result) => {
            if let Some(session) = session.as_mut() {
                for message in &result.messages[initial_len..] {
                    if let Err(err) = session.record_message(message) {
                        eprintln!("error: session: {err}");
                        return ExitCode::from(1);
                    }
                }
                if let Err(err) = session.record_last_prompt(prompt) {
                    eprintln!("error: session: {err}");
                    return ExitCode::from(1);
                }
            }
            emit(&result, format, &plan.id);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: provider: {err}");
            ExitCode::from(1)
        }
    }
}

/// MCP tools bridged into the loop, held for dispatch by name.
pub(crate) type McpTools = Vec<Arc<jack_mcp::McpTool>>;

/// Connect every server in the `--mcp-config` value and collect their bridged tools + defs.
///
/// The value is a JSON object (or a path to one) with an `mcpServers` map. A server that fails
/// to connect is warned about and skipped (it does not abort the run), matching §4's per-server
/// `failed` status.
pub(crate) async fn connect_mcp_servers(
    cfg: &str,
) -> Result<(McpTools, Vec<ToolDefinition>), String> {
    let servers = load_mcp_servers(cfg)?;
    let mut tools: McpTools = Vec::new();
    let mut defs: Vec<ToolDefinition> = Vec::new();
    for server in servers {
        match spawn_and_connect(&server).await {
            Ok(session) => {
                for tool in session.tools {
                    defs.push(ToolDefinition {
                        name: tool.name().to_string(),
                        description: tool.description().to_string(),
                        input_schema: tool.schema(),
                    });
                    tools.push(Arc::new(tool));
                }
            }
            Err(err) => eprintln!("warning: MCP server `{}` unavailable: {err}", server.name),
        }
    }
    Ok((tools, defs))
}

/// Parse the `mcpServers` map and map each `name → entry` to a [`McpServerConfig`] (#55 —
/// the caller-side mapping jack-tools' dep-light `jack-config` loader leaves to us).
fn load_mcp_servers(cfg: &str) -> Result<Vec<McpServerConfig>, String> {
    let raw = if cfg.trim_start().starts_with('{') {
        cfg.to_string()
    } else {
        std::fs::read_to_string(cfg).map_err(|e| format!("reading `{cfg}`: {e}"))?
    };
    let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let map = value
        .get("mcpServers")
        .and_then(Value::as_object)
        .ok_or("no `mcpServers` object in the config")?;
    let mut out = Vec::new();
    for (name, entry) in map {
        let mut obj = entry
            .as_object()
            .cloned()
            .ok_or_else(|| format!("server `{name}` is not an object"))?;
        obj.insert("name".to_string(), Value::String(name.clone()));
        let config: McpServerConfig = serde_json::from_value(Value::Object(obj))
            .map_err(|e| format!("server `{name}`: {e}"))?;
        out.push(config);
    }
    Ok(out)
}

/// Spawn a stdio server and run the handshake/discovery. (SSE/HTTP land with #52.)
async fn spawn_and_connect(server: &McpServerConfig) -> Result<ServerSession, McpError> {
    match &server.transport {
        TransportConfig::Stdio { command, args } => {
            let transport: Arc<dyn McpTransport> = Arc::new(StdioTransport::spawn(command, args)?);
            connect(server.name.clone(), transport).await
        }
        _ => Err(McpError::Unavailable(
            "only the stdio transport is wired at M3 (#52 adds SSE/HTTP)".into(),
        )),
    }
}

/// A [`ToolRunner`] that dispatches a bridged MCP tool by its `mcp__…` name, and falls through
/// to the built-in permission-gated runtime otherwise.
struct McpRunner {
    permitted: PermittedRunner,
    mcp: McpTools,
}

#[async_trait]
impl ToolRunner for McpRunner {
    async fn run(&self, tool: &str, input: &Value) -> ToolOutput {
        if let Some(mcp) = self.mcp.iter().find(|t| t.name() == tool) {
            let ctx = ToolContext {
                workspace_root: self.permitted.cwd.clone(),
                cwd: self.permitted.cwd.clone(),
                call_id: String::new(),
            };
            return match mcp.call(input.clone(), &ctx).await {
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
            };
        }
        self.permitted.run(tool, input).await
    }
}

/// Print the turn's transcript in the requested format.
///
/// `session_id` is included in the JSON result so the turn is resumable by id (spec
/// session-store §5).
fn emit(result: &RunResult, format: &str, session_id: &str) {
    if format == "json" || format == "stream-json" {
        let success = matches!(result.outcome, TurnOutcome::EndTurn);
        let record = serde_json::json!({
            "type": "result",
            "subtype": if success { "success" } else { "error" },
            "session_id": session_id,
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

/// The permission engine for this run — a [`RulesEngine`] whose deny rules come from the
/// `JACK_PERM_DENY` environment variable: a comma-separated list of tool names, e.g.
/// `JACK_PERM_DENY=Bash,Write`. Each name becomes a `Deny` rule (first match wins); when the
/// variable is unset or empty the engine is allow-all — the permissive M1 posture.
///
/// A denied tool is refused by the runtime **before** it runs
/// (`docs/spec/perm/permission-model.md`): the call surfaces as a `tool_result` with
/// `is_error: true`, and the tool never executes.
pub(crate) fn engine_from_env() -> RulesEngine {
    let rules: Vec<PermissionRule> = std::env::var("JACK_PERM_DENY")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| PermissionRule {
            tool: name.to_string(),
            action: Decision::Deny {
                reason: format!("Permission to use {name} has been denied (JACK_PERM_DENY)."),
            },
            note: None,
        })
        .collect();
    if rules.is_empty() {
        RulesEngine::allow_all()
    } else {
        RulesEngine::new(Ruleset { rules })
    }
}
