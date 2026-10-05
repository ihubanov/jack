//! The live `-p` turn (M1 acceptance, issue #33).
//!
//! Wires the three seams into one run: the live `anthropic-wire` provider
//! ([`AnthropicWire::live_from_env`], talking to `ANTHROPIC_BASE_URL`), the agent loop
//! (jack-core), and the real built-in tools run through jack-tools' permission-gated
//! [`ToolRuntime`]. The turn's transcript is emitted on stdout.
//!
//! Compiled only under the `live-transport` feature (it needs `reqwest`); the fleet's
//! rustc-1.87 default build stays green without it.

use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use jack_core::session::{Session, SessionPlan, SessionStore};
use jack_core::{
    send_message_tool_definition, Agent, AgentConfig, RunResult, SendMessageRunner, TeammateBus,
    ToolOutput, ToolRunner, TurnOutcome, DEFAULT_SENDER, DEFAULT_TEAM,
};
use jack_mcp::{
    connect, McpError, McpServerConfig, McpTransport, ServerSession, StdioTransport,
    TransportConfig,
};
use jack_perm::{Decision, PermissionEngine, PermissionRule, RulesEngine, Ruleset, WorkspaceTrust};
use jack_provider::{AnthropicWire, ContentBlock, Message, Role, ToolDefinition};
use jack_tools::{Tool as _, ToolContext};
use jack_tui::stream_json::{AssistantEvent, ResultEvent, SessionInit};
use jack_tui::{stream_json, RunUsage, StopReason};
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
    skip_permissions: bool,
) -> ExitCode {
    let mut prep = match prepare(model, mcp_config, plan, skip_permissions).await {
        Ok(prep) => prep,
        Err(code) => return code,
    };

    let history = match prep.session.as_ref() {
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

    if let Some(session) = prep.session.as_mut() {
        if let Err(err) = session.record_prompt(prompt) {
            eprintln!("error: session: {err}");
            return ExitCode::from(1);
        }
    }

    match prep.agent.run(messages).await {
        Ok(result) => {
            if let Some(session) = prep.session.as_mut() {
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
            emit(&result, format, &prep.session_id);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: provider: {err}");
            ExitCode::from(1)
        }
    }
}

/// Run a **held session** (#96): read newline-delimited `stream-json` user turns from stdin,
/// run each as a turn, emit the reference `stream-json` events on stdout, and stay alive until
/// stdin reaches EOF.
///
/// The per-turn frame group reproduces what was observed from the reference
/// (`docs/spec/core/cli-surface.md` §3, `docs/spec/tui/stream-json.md`): one `system`/`init`,
/// one `assistant`, one terminal `result` per turn; the session id is stable across turns.
/// The observed stdin frame is
/// `{"type":"user","message":{"role":"user","content":[{"type":"text","text":"…"}]}}`.
pub async fn run_held(
    format: &str,
    model: Option<&str>,
    mcp_config: Option<&str>,
    permission_mode: Option<&str>,
    plan: &SessionPlan,
    skip_permissions: bool,
) -> ExitCode {
    // Held framing is only reached with `--output-format stream-json` (validated in `main`).
    let _ = format;
    let mut prep = match prepare(model, mcp_config, plan, skip_permissions).await {
        Ok(prep) => prep,
        Err(code) => return code,
    };

    // M6 peer gate precondition (C2, #82): a held session binds a unix-socket inbox and
    // publishes `<config-home>/sessions/<pid>.json` for as long as it runs. The socket is taken
    // from the observed per-uid dir and served for the process lifetime (#85).
    //
    // C3 (#104): every inbound `message` frame is journaled to this session's transcript as the
    // observed `<peer-message …>` user record. The peer thread needs its own append handle
    // (the turn loop is blocked on stdin while a message arrives), so clone the session writer.
    let peer_journal = match prep.session.as_ref() {
        Some(session) => match session.peer_writer() {
            Ok(writer) => Some(writer),
            Err(err) => {
                eprintln!("error: peer journal: cannot open transcript for writing: {err}");
                None
            }
        },
        None => {
            eprintln!("warning: peer messages will not be journaled (session persistence is off)");
            None
        }
    };
    let peer = match crate::peer::SessionPeer::bind(
        &prep.config_home,
        &prep.session_id,
        &prep.cwd,
        move |frame| {
            let jack_peer::Frame::Message {
                from,
                text,
                reply_to,
                ..
            } = frame
            else {
                return;
            };
            match &peer_journal {
                Some(journal) => {
                    if let Err(err) = journal.record_peer_message(&from, &text, &reply_to) {
                        // The transport still acked; surface why the transcript is empty.
                        eprintln!("error: peer journal: {err}");
                    }
                }
                None => eprintln!("error: peer journal: no transcript to write the message to"),
            }
        },
    ) {
        Ok(peer) => peer,
        Err(err) => {
            eprintln!("error: peer inbox: {err}");
            return ExitCode::from(1);
        }
    };
    // Resolve this session's peering identity now that the inbox is bound, so outbound
    // `SendMessage to:"uds:…"` frames carry our name and our `replyTo` (#104, C4).
    let _ = prep.peer_identity.set(crate::peer::PeerIdentity {
        name: peer_name(&prep.cwd, &prep.session_id),
        socket_path: peer.socket_path().to_path_buf(),
    });
    spawn_peer_cleanup(peer.clone());

    let mut messages = match prep.session.as_ref() {
        Some(session) => match session.history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };

    let permission = permission_mode.unwrap_or("default").to_string();
    let stdin = std::io::stdin();
    let mut seq: u64 = 0;

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                eprintln!("error: stdin: {err}");
                return ExitCode::from(1);
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(err) => {
                eprintln!(
                    "error: --input-format stream-json expects one JSON object per line: {err}"
                );
                return ExitCode::from(1);
            }
        };
        let text = match user_text(&value) {
            Some(text) => text,
            None => {
                eprintln!(
                    "error: --input-format stream-json expects a user frame: \
                     {{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\
                     [{{\"type\":\"text\",\"text\":\"…\"}}]}}}}"
                );
                return ExitCode::from(1);
            }
        };

        let initial_len = messages.len();
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.clone() }],
        });
        if let Some(session) = prep.session.as_mut() {
            if let Err(err) = session.record_prompt(&text) {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        }

        let started = Instant::now();
        match prep.agent.run(messages).await {
            Ok(result) => {
                if let Some(session) = prep.session.as_mut() {
                    for message in &result.messages[initial_len..] {
                        if let Err(err) = session.record_message(message) {
                            eprintln!("error: session: {err}");
                            return ExitCode::from(1);
                        }
                    }
                    if let Err(err) = session.record_last_prompt(&text) {
                        eprintln!("error: session: {err}");
                        return ExitCode::from(1);
                    }
                }
                let final_text = final_text(&result.messages);
                emit_turn(
                    &prep,
                    &result,
                    &final_text,
                    &permission,
                    started.elapsed().as_millis() as u64,
                    &mut seq,
                );
                messages = result.messages;
            }
            Err(err) => {
                eprintln!("error: provider: {err}");
                return ExitCode::from(1);
            }
        }
    }

    // Normal exit (stdin EOF): unlink the socket + registry entry (the reference unlinks on exit).
    peer.cleanup();
    ExitCode::SUCCESS
}

/// Unlink the peer socket and registry entry on `SIGTERM`, reproducing the reference's observed
/// exit behavior — the M6 gate's teardown asserts each bound socket path is gone after the child
/// is terminated (`docs/gates/m6-peer-gate.md` §3). A terminating signal does not run destructors,
/// so the cleanup must be explicit.
#[cfg(unix)]
fn spawn_peer_cleanup(peer: crate::peer::SessionPeer) {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
        return;
    };
    tokio::spawn(async move {
        sigterm.recv().await;
        peer.cleanup();
        std::process::exit(0);
    });
}

/// Non-unix builds have no `SIGTERM`; the socket lifecycle is unix-only (`m6-peer-gate.md` §6).
#[cfg(not(unix))]
fn spawn_peer_cleanup(_peer: crate::peer::SessionPeer) {}

/// Everything a session needs, wired once and reused across its turns.
struct Prepared {
    agent: Agent,
    session: Option<Session>,
    cwd: PathBuf,
    config_home: PathBuf,
    model: String,
    session_id: String,
    tool_names: Vec<String>,
    /// This session's peering identity, set once the inbox binds (run_held); read by the
    /// outbound `SendMessage to:"uds:…"` transport.
    peer_identity: Arc<OnceLock<crate::peer::PeerIdentity>>,
}

/// Build the live provider, tools and session for a run. Shared by the single `-p` turn and the
/// held session so both wire identically.
async fn prepare(
    model: Option<&str>,
    mcp_config: Option<&str>,
    plan: &SessionPlan,
    skip_permissions: bool,
) -> Result<Prepared, ExitCode> {
    let provider = AnthropicWire::live_from_env().map_err(|err| {
        eprintln!("error: {err}");
        ExitCode::from(1)
    })?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // The config home is resolved before the tool runners because the teammate bus
    // (`SendMessage`) writes under it (the file inbox, `peering.md` §4).
    let store = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    let config_home = store.home().to_path_buf();

    // The real built-in tools, gated by the permission engine before they run. The beast/SAGE
    // `remember_fact` record tool (#103) joins them, so the model can stage a fact and the
    // observed staging result appears in the transcript.
    let mut set = jack_tools::default_set();
    crate::sage::register(&mut set);
    let mut tools: Vec<ToolDefinition> = set
        .names()
        .filter_map(|name| set.get(name))
        .map(|tool| ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.schema(),
        })
        .collect();
    // `SendMessage` is not a jack-tools built-in; it is the teammate/peer tool (#104) and is
    // advertised here so the model can address a peer with `to: "uds:<path>"`.
    tools.push(send_message_tool_definition());
    let engine: Arc<dyn PermissionEngine> = Arc::new(engine_from_env(skip_permissions));
    let runtime = jack_tools::ToolRuntime::new(set, engine, cwd.clone(), WorkspaceTrust::Trusted);
    let permitted = PermittedRunner {
        runtime,
        cwd: cwd.clone(),
    };

    // MCP servers from `--mcp-config` (the M3 gate, #55): connect, then advertise their tools.
    let (mcp_tools, mcp_defs) = match mcp_config {
        None => (Vec::new(), Vec::new()),
        Some(cfg) => connect_mcp_servers(cfg).await.map_err(|msg| {
            eprintln!("error: --mcp-config: {msg}");
            ExitCode::from(1)
        })?,
    };
    tools.extend(mcp_defs);
    let tool_names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();

    // The `uds:` transport is resolved after the inbox binds (run_held fills `peer_identity`),
    // so the runner is built with an empty OnceLock here.
    let peer_identity: Arc<OnceLock<crate::peer::PeerIdentity>> = Arc::new(OnceLock::new());
    let bus = TeammateBus::new(config_home.clone(), DEFAULT_SENDER, DEFAULT_TEAM)
        .with_uds_transport(Arc::new(crate::peer::SessionUdsTransport::new(
            peer_identity.clone(),
        )));
    let inner = McpRunner {
        permitted,
        mcp: mcp_tools,
    };
    let runner = SendMessageRunner::new(bus).with_inner(Box::new(inner));

    let model = model
        .map(str::to_string)
        .or_else(|| std::env::var("ANTHROPIC_MODEL").ok())
        .unwrap_or_default();
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: model.clone(),
            max_turns: 8,
            ..Default::default()
        },
    )
    .with_tools(tools, Box::new(runner));

    // Open (or copy, or create) the transcript before the model call, so the user turn is on
    // disk even if this process is killed mid-turn (§5, §6).
    let session: Option<Session> = if plan.persist {
        let opened = match &plan.resume_from {
            Some(parent) if plan.fork => store.fork(parent, &plan.id),
            Some(parent) => store.resume(parent),
            None => store.create(&plan.id),
        };
        Some(opened.map_err(|err| {
            eprintln!("error: session: {err}");
            ExitCode::from(1)
        })?)
    } else {
        None
    };

    Ok(Prepared {
        agent,
        session,
        cwd,
        config_home,
        model,
        session_id: plan.id.clone(),
        tool_names,
        peer_identity,
    })
}

/// The sender name this session puts on the wire when it has no `--name`: the observed
/// cwd-basename + 2-char-suffix form (`peerC-yj` for cwd `/tmp/peerC`,
/// `peer-message-frame.md` §2). The exact suffix rule is **held** (spec §5); Jack derives a
/// stable, session-unique 2-hex suffix so two sessions in one cwd do not collide.
fn peer_name(cwd: &std::path::Path, session_id: &str) -> String {
    let base = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("jack");
    let suffix: String = session_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(2)
        .collect();
    format!("{base}-{suffix}")
}

/// The final assistant text of a transcript (the run's answer).
fn final_text(messages: &[Message]) -> String {
    messages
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
        .unwrap_or_default()
}

/// Extract the user text from one observed `stream-json` input frame:
/// `{"type":"user","message":{"role":"user","content":[{"type":"text","text":"…"}]}}`.
fn user_text(value: &Value) -> Option<String> {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let blocks = value.get("message")?.get("content")?.as_array()?;
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            out.push_str(block.get("text").and_then(Value::as_str)?);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A monotonic per-event id, so a consumer can distinguish frames (deterministic, like the
/// renderer's).
fn next_event_id(seq: &mut u64) -> String {
    *seq += 1;
    format!("jack-{:08x}", *seq)
}

/// Emit one held-session turn's `stream-json` frame group: `system`/`init`, `assistant`, `result`
/// (the observed reference order; the `system`/`init` preamble leads every turn).
fn emit_turn(
    prep: &Prepared,
    result: &RunResult,
    final_text: &str,
    permission_mode: &str,
    duration_ms: u64,
    seq: &mut u64,
) {
    let mut init = SessionInit::new(
        prep.cwd.display().to_string(),
        prep.session_id.clone(),
        prep.model.clone(),
    );
    init.tools = prep.tool_names.clone();
    init.permission_mode = permission_mode.to_string();
    init.uuid = next_event_id(seq);
    if let Ok(line) = stream_json::system_init(&init) {
        println!("{line}");
    }

    let assistant = AssistantEvent::text(
        final_text.to_string(),
        prep.model.clone(),
        prep.session_id.clone(),
        next_event_id(seq),
    );
    if let Ok(line) = serde_json::to_string(&assistant) {
        println!("{line}");
    }

    let stop_reason = match result.outcome {
        TurnOutcome::EndTurn => StopReason::EndTurn,
        TurnOutcome::Aborted => StopReason::Interrupted,
        TurnOutcome::MaxTurns | TurnOutcome::StopCondition(_) => StopReason::Error,
    };
    let terminal = ResultEvent::from_run(
        prep.session_id.clone(),
        final_text.to_string(),
        stop_reason,
        result.turns,
        duration_ms,
        RunUsage {
            input_tokens: 0,
            output_tokens: 0,
        },
        next_event_id(seq),
    );
    if let Ok(line) = serde_json::to_string(&terminal) {
        println!("{line}");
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

/// Map a jack-tools [`Outcome`](jack_tools::Outcome) onto the loop's [`ToolOutput`].
///
/// The plain-string cases are unchanged; an `Ok` whose `data` is a Read content block forwards
/// that block as the `tool_result` content array (#94, the vision/document seam).
pub(crate) fn tool_output(outcome: jack_tools::Outcome) -> ToolOutput {
    match outcome {
        jack_tools::Outcome::Ok { content, data } => ToolOutput {
            content,
            blocks: content_blocks(data),
            is_error: false,
        },
        jack_tools::Outcome::Error { message } => ToolOutput {
            content: message,
            blocks: None,
            is_error: true,
        },
        jack_tools::Outcome::Denied { reason } => ToolOutput {
            content: reason,
            blocks: None,
            is_error: true,
        },
    }
}

/// The `tool_result` content **array** for a Read result whose `data` is a content block, else
/// `None` (#94).
///
/// jack-bridge's Read path puts a send-site block in `Outcome.data`: the as-is
/// `{"type":"image","source":{…}}` block for a PNG/JPEG, or the transcript
/// `{"type":"pdf","file":{…}}` shape for a document. The Anthropic wire wants
/// `tool_result.content` to be an array of content blocks, so a single block is wrapped in one.
/// The block **type is not hard-coded** -- whatever `data` carries is passed through. A structured
/// digest with no `type` (Read's text result `{"file":{…}}`) is not a content block and is left
/// off the wire -- the string `content` is used instead.
pub(crate) fn content_blocks(data: Option<Value>) -> Option<Value> {
    match data {
        // Already a block array: pass it through unchanged.
        Some(blocks @ Value::Array(_)) => Some(blocks),
        // A single content block is identified by its `type` string (image, pdf, ...).
        Some(block @ Value::Object(_)) if block.get("type").and_then(Value::as_str).is_some() => {
            Some(Value::Array(vec![block]))
        }
        _ => None,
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
            return tool_output(mcp.call(input.clone(), &ctx).await);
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
    println!("{}", final_text(&result.messages));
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
        tool_output(self.runtime.invoke(tool, input.clone(), &ctx).await)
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
///
/// `skip_permissions` (`--dangerously-skip-permissions`, §3) short-circuits to allow-all.
pub(crate) fn engine_from_env(skip_permissions: bool) -> RulesEngine {
    // `--dangerously-skip-permissions` bypasses every check, including `JACK_PERM_DENY`
    // (docs/spec/core/cli-surface.md §3: "Bypass all permission checks").
    if skip_permissions {
        return RulesEngine::allow_all();
    }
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

#[cfg(test)]
mod engine_tests {
    use super::*;
    use jack_perm::{PermissionContext, PermissionRequest};
    use serde_json::json;
    use std::path::PathBuf;

    fn request(tool: &str) -> PermissionRequest {
        PermissionRequest {
            tool: tool.into(),
            input: json!({}),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: WorkspaceTrust::Trusted,
        }
    }

    /// `--dangerously-skip-permissions` is allow-all, overriding `JACK_PERM_DENY` (§3: "Bypass
    /// all permission checks"). Without the flag, the deny from the environment is in force.
    #[tokio::test]
    async fn skip_permissions_overrides_jack_perm_deny() {
        std::env::set_var("JACK_PERM_DENY", "Bash");
        assert!(
            matches!(
                engine_from_env(false)
                    .evaluate(&request("Bash"), &ctx())
                    .await,
                Decision::Deny { .. }
            ),
            "JACK_PERM_DENY must deny Bash when the flag is absent"
        );
        assert_eq!(
            engine_from_env(true)
                .evaluate(&request("Bash"), &ctx())
                .await,
            Decision::Allow,
            "the bypass flag must allow every check"
        );
        std::env::remove_var("JACK_PERM_DENY");
    }
}

#[cfg(test)]
mod tool_result_tests {
    use super::*;
    use serde_json::json;

    fn image() -> Value {
        json!({
            "type": "image",
            "source": { "type": "base64", "data": "AAAA", "media_type": "image/png" }
        })
    }

    fn pdf() -> Value {
        json!({ "type": "pdf", "file": { "filePath": "/w/doc.pdf", "base64": "AAAA" } })
    }

    /// A Read content-block `data` becomes a one-block content array -- generically, whatever
    /// type it carries (image OR pdf) -- while a structured digest with no `type` stays off the
    /// wire (#94).
    #[test]
    fn data_block_wraps_into_an_array_while_a_digest_does_not() {
        assert_eq!(
            content_blocks(Some(image())),
            Some(json!([image()])),
            "an image block must be wrapped in the content array"
        );
        assert_eq!(
            content_blocks(Some(pdf())),
            Some(json!([pdf()])),
            "a pdf block must be wrapped too -- the type is not hard-coded"
        );
        assert_eq!(
            content_blocks(Some(json!({ "file": { "totalLines": 1 } }))),
            None,
            "a typed-less structured payload must not become tool-result content"
        );
        assert_eq!(content_blocks(None), None);
    }

    /// `tool_output` forwards an image or pdf `data` on `Ok`, and leaves every string case with
    /// no blocks.
    #[test]
    fn outcome_maps_blocks_and_leaves_text_with_none() {
        let ok = tool_output(jack_tools::Outcome::Ok {
            content: "image file read".into(),
            data: Some(image()),
        });
        assert_eq!(ok.blocks, Some(json!([image()])));
        assert_eq!(ok.content, "image file read");
        assert!(!ok.is_error);

        let doc = tool_output(jack_tools::Outcome::Ok {
            content: "PDF file read: /w/doc.pdf (595 bytes)".into(),
            data: Some(pdf()),
        });
        assert_eq!(doc.blocks, Some(json!([pdf()])));
        assert_eq!(doc.content, "PDF file read: /w/doc.pdf (595 bytes)");

        let text = tool_output(jack_tools::Outcome::ok("plain"));
        assert_eq!(text.blocks, None);
        assert_eq!(text.content, "plain");

        let err = tool_output(jack_tools::Outcome::error("boom"));
        assert!(err.is_error);
        assert!(err.blocks.is_none());
    }
}
