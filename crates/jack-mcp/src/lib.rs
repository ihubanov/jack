//! # jack-mcp — the MCP client seam
//!
//! MCP is Jack's **extension boundary** (plan §4/§5): every MCP tool must be indistinguishable
//! from a built-in once it reaches the model. This crate owns that seam — the [`McpTransport`]
//! contract a wire format implements, the discovery types a server returns, and the [`McpTool`]
//! bridge that makes a remote MCP tool satisfy the same [`Tool`](jack_tools::Tool) trait as a
//! built-in.
//!
//! ## Contract-first (issue #50)
//!
//! This is a **skeleton**: it fixes the *shape* of the seam — traits and types only. It
//! implements no wire behavior of its own: the stdio transport (first) and the SSE/HTTP
//! transports (later) are implementations behind [`McpTransport`], and the *observed* behavior
//! they must reproduce is pinned by `docs/spec/mcp/mcp-client.md` (issue #7) — the config
//! shapes, the handshake, the discovery calls, and the model↔MCP call translation — with
//! fixtures under `conformance/fixtures/mcp/`.
//!
//! ## Clean-room note
//!
//! The shapes here reproduce **observed** behavior of an MCP client (never
//! its source); see the spec page and `docs/provenance/mcp.md`. The bridge translation (§6 of
//! the spec) is implemented from those fixtures. Bits the spec marks **not established**
//! (`params._meta.progressToken`, non-text result content, `resources/templates/list`) are
//! called out where they appear.

#![deny(missing_docs)]

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use jack_tools::{Outcome, Tool, ToolContext};

pub mod client;
// #561: the server→client `sampling/createMessage` contract. `jack-mcp` owns the *seam*
// (`SamplingHandler`) and the wire shapes; the caller that holds a provider implements it.
pub mod sampling;
pub mod stdio;
// The remote (SSE/HTTP) transports are the only reqwest users; gated off by default so a plain
// build does not pull reqwest's rustc-≥1.88 tree (icu_*), keeping the DEFAULT 1.87 workspace
// build green (#89). See the `remote-transport` feature in Cargo.toml.
#[cfg(feature = "remote-transport")]
pub mod transports;

pub use client::{connect, read_resource, ServerSession, SessionServers};
pub use sampling::{
    install, installed, result_frame, vision_override_from_env, vision_support,
    vision_support_from_env, vision_support_with, NoProbe, ProbeCache, SamplingContent,
    SamplingError, SamplingHandler, SamplingMessage, SamplingRequest, SamplingResult, SamplingRole,
    VisionKey, VisionProbe, VisionSupport, RED_SQUARE_ANSWER, RED_SQUARE_PNG_B64,
    RED_SQUARE_QUESTION, SAMPLING_METHOD,
};
pub use stdio::StdioTransport;
#[cfg(feature = "remote-transport")]
pub use transports::{transport_from_config, HttpTransport, SseTransport};

/// The MCP protocol version the client advertises (`docs/spec/mcp/mcp-client.md` §2).
pub const PROTOCOL_VERSION: &str = "2025-11-25";

/// The client name Jack identifies itself as in `initialize` (§2).
///
/// **Design, not observed:** the upstream tool sends its own product name; Jack's own client-info
/// branding is a decision (the spec leaves it to the Architect). The **protocolVersion**, the
/// capability set, the ids, and the list order are the observed parts and are reproduced as such.
pub const CLIENT_NAME: &str = "jack";

/// The tool-name prefix for an MCP tool bridged to the model: `mcp__<server>__<tool>` (§5).
pub const TOOL_PREFIX: &str = "mcp";

/// A failure talking to an MCP server.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// The transport failed (spawn, pipe, TLS, timeout).
    #[error("mcp transport error: {0}")]
    Transport(String),
    /// The server sent something the client could not interpret.
    #[error("mcp protocol error: {0}")]
    Protocol(String),
    /// The server could not be reached or is not connected.
    #[error("mcp server unavailable: {0}")]
    Unavailable(String),
}

/// How an MCP server is reached, per the observed config shapes (§1).
///
/// Deserialized from the `mcpServers` object: a **stdio** server is `{command, args}` (no
/// `type`); **sse**/**http** servers carry `{"type": "sse"|"http", "url": …}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TransportConfig {
    /// A child process speaking newline-delimited JSON-RPC 2.0 over stdin/stdout.
    Stdio {
        /// The executable to spawn.
        command: String,
        /// Arguments passed to it.
        #[serde(default)]
        args: Vec<String>,
        /// Extra environment for the CHILD only, on top of the inherited process environment.
        ///
        /// An MCP child is affected by `PATH`/`HOME`, and a test cannot set those with
        /// `std::env::set_var` without racing every other test in a shared binary. Carrying the
        /// overrides here lets the caller hand them to `Command::envs` instead (#842).
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        env: std::collections::BTreeMap<String, String>,
    },
    /// A remote endpoint (SSE or streamable HTTP).
    Remote {
        /// Which remote transport.
        #[serde(rename = "type")]
        kind: RemoteKind,
        /// The endpoint URL.
        url: String,
    },
}

/// The remote transport kinds (§1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteKind {
    /// Server-Sent Events.
    Sse,
    /// Streamable HTTP.
    Http,
}

/// A named MCP server: a name and how to reach it (the `mcpServers` entry shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// The server name (used in `mcp__<server>__<tool>` naming and status reporting).
    pub name: String,
    /// How to reach the server.
    #[serde(flatten)]
    pub transport: TransportConfig,
}

/// The JSON-RPC seam every MCP wire format implements.
///
/// Object-safe: the client holds an `Arc<dyn McpTransport>` and never knows which wire is in
/// play. A transport owns the connection; the client drives the protocol on top of it.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// A stable label for diagnostics (`"stdio"`, `"sse"`, `"http"`).
    fn kind(&self) -> &'static str;

    /// Send a JSON-RPC **request** and await its result (§2 handshake, §3 discovery, §6 call).
    ///
    /// # Errors
    ///
    /// [`McpError`] on a transport failure or a JSON-RPC error response.
    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError>;

    /// Send a JSON-RPC **notification** (no response expected) — e.g. `notifications/initialized` (§2).
    ///
    /// # Errors
    ///
    /// [`McpError`] if the notification cannot be written.
    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError>;
}

/// A tool a server advertises via `tools/list` (§3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolDef {
    /// The tool name, as the server knows it (without the `mcp__…` prefix).
    pub name: String,
    /// Human/model-readable description.
    #[serde(default)]
    pub description: String,
    /// The tool's input schema (`inputSchema` on the wire).
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// A prompt a server advertises via `prompts/list` (§3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPrompt {
    /// The prompt name.
    pub name: String,
    /// Optional description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A resource a server advertises via `resources/list` (§3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResource {
    /// The resource URI.
    pub uri: String,
    /// Human-readable name.
    #[serde(default)]
    pub name: String,
    /// The resource MIME type (`mimeType` on the wire).
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// One entry of a `resources/read` result (MCP spec `ResourceContents`).
///
/// The spec makes the payload a union: a `text` chunk carries `text`, a binary chunk carries
/// `blob` (base64). Both are modelled, so a binary resource is reported rather than silently
/// dropped. This is the **specification's** shape, not a captured one — see
/// [`client::read_resource`](crate::client::read_resource).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceContent {
    /// The URI this chunk came from (the spec echoes it per contents entry).
    pub uri: String,
    /// The chunk's MIME type, when stated.
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// The text payload, for a text chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The base64 payload, for a binary chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// A server's connection status, as reported in the `init` stream record (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerStatus {
    /// The server completed its handshake.
    Connected,
    /// The server could not be reached.
    Failed,
}

/// One entry of the `mcp_servers` status array (§4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// The server name.
    pub name: String,
    /// Its status.
    pub status: ServerStatus,
}

/// The bridge: an MCP tool presented to the model as an ordinary [`Tool`](jack_tools::Tool).
///
/// The name it reports is `mcp__<server>__<tool>` (§5); its schema is the server's
/// `inputSchema`; and [`Tool::call`] forwards the invocation to `tools/call` with the prefix
/// stripped (§6).
///
/// `Clone` is a shallow copy: the transport behind it is an `Arc`, so a clone speaks over the
/// **same** connection. That is what lets a session hold its servers (for the resource tools, #431)
/// while the launch also owns one `Arc<McpTool>` per bridged tool.
#[derive(Clone)]
pub struct McpTool {
    server: String,
    def: McpToolDef,
    wire_name: String,
    transport: Arc<dyn McpTransport>,
}

impl McpTool {
    /// Bridge `def`, advertised by `server`, over `transport`.
    #[must_use]
    pub fn new(
        server: impl Into<String>,
        def: McpToolDef,
        transport: Arc<dyn McpTransport>,
    ) -> Self {
        let server = server.into();
        let wire_name = format!("{TOOL_PREFIX}__{server}__{}", def.name);
        Self {
            server,
            def,
            wire_name,
            transport,
        }
    }

    /// The `mcp__<server>__<tool>` name this tool is exposed to the model under (§5).
    #[must_use]
    pub fn wire_name(&self) -> &str {
        &self.wire_name
    }

    /// The server that advertises this tool.
    #[must_use]
    pub fn server(&self) -> &str {
        &self.server
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.wire_name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn schema(&self) -> Value {
        self.def.input_schema.clone()
    }

    /// Forward a model tool call to the server (§6): `tools/call` with the prefix stripped.
    ///
    /// The server's `content` array is joined into text and returned as the outcome, with the
    /// raw result as structured data. Non-text content (`image`/`resource` blocks) is **not
    /// established** (§7) and is currently passed through only in `data`.
    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        // #853: a browser `create_session` inside a herdr pane attaches to that pane's shared
        // View instead of launching a headless browser of its own, and a `delete_session` hands
        // the input lock back. Both are no-ops outside a pane, so the ordinary path is unchanged
        // and a pane with no View open behaves exactly as it did before.
        let mut input = input;
        let mut shared_note = None;
        let shared_env = jack_herdr::shared_view::Env::from_process();
        if let Value::Object(map) = &mut input {
            shared_note = jack_herdr::shared_view::intercept(&self.wire_name, map, &shared_env);
        }
        // §6: params.name = the server-side tool name; params.arguments = the model input;
        // params._meta carries the tool-use id. (`progressToken` is marked *not established*.)
        let params = json!({
            "name": self.def.name,
            "arguments": input,
            "_meta": { "jack/toolUseId": ctx.call_id }
        });
        match self.transport.request("tools/call", params).await {
            Ok(result) => {
                // The browser is down now, so a lock this process held is given back after the
                // server has torn the session down, never before it.
                jack_herdr::shared_view::session_ended(&self.wire_name, &shared_env);
                let mut content = join_text_content(&result);
                // The shared-view note leads the server's own text: it says what the browser the
                // model is now driving IS, and that has to be read before it acts.
                if let Some(note) = shared_note {
                    content = if content.is_empty() {
                        note
                    } else {
                        format!("{note}\n\n{content}")
                    };
                }
                // #682: per the MCP spec a tool-EXECUTION error is reported in-result with
                // `isError`, not as a JSON-RPC error. Reading only the JSON-RPC layer made every
                // such failure look like a success: the model was told the call worked and
                // stream-json carried `is_error: false` over text that said it had failed.
                // The server's own text is handed back as the message (it names the real cause);
                // a message is synthesised only when the server sent no text at all.
                if result
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return Outcome::error(if content.is_empty() {
                        format!("MCP tool `{}` reported an error", self.wire_name)
                    } else {
                        content
                    });
                }
                Outcome::Ok {
                    content,
                    data: Some(result),
                }
            }
            Err(err) => {
                jack_herdr::shared_view::session_ended(&self.wire_name, &shared_env);
                Outcome::error(format!("MCP tool `{}`: {err}", self.wire_name))
            }
        }
    }
}

/// Join the `text` of a `tools/call` result's `content` array (§6 — result passed back verbatim).
fn join_text_content(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn transport_configs_deserialize_the_observed_shapes() {
        let stdio: TransportConfig =
            serde_json::from_value(json!({ "command": "python3", "args": ["s.py"] })).unwrap();
        assert_eq!(
            stdio,
            TransportConfig::Stdio {
                command: "python3".into(),
                args: vec!["s.py".into()],
                env: Default::default()
            }
        );
        let sse: TransportConfig =
            serde_json::from_value(json!({ "type": "sse", "url": "http://h/sse" })).unwrap();
        assert_eq!(
            sse,
            TransportConfig::Remote {
                kind: RemoteKind::Sse,
                url: "http://h/sse".into()
            }
        );
        let http: TransportConfig =
            serde_json::from_value(json!({ "type": "http", "url": "http://h/mcp" })).unwrap();
        assert_eq!(
            http,
            TransportConfig::Remote {
                kind: RemoteKind::Http,
                url: "http://h/mcp".into()
            }
        );
    }

    #[test]
    fn tool_def_uses_the_wire_key_input_schema() {
        let def: McpToolDef = serde_json::from_value(json!({
            "name": "probe_echo", "description": "echo",
            "inputSchema": { "type": "object" }
        }))
        .unwrap();
        assert_eq!(def.input_schema["type"], "object");
    }

    /// A transport that returns a scripted `tools/call` result and records the request it saw.
    struct StubTransport {
        seen: Mutex<Option<(String, Value)>>,
        result: Value,
    }

    #[async_trait]
    impl McpTransport for StubTransport {
        fn kind(&self) -> &'static str {
            "stub"
        }
        async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
            *self.seen.lock().unwrap() = Some((method.to_string(), params));
            Ok(self.result.clone())
        }
        async fn notify(&self, _method: &str, _params: Value) -> Result<(), McpError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn bridge_names_and_forwards_a_call_stripped_of_the_prefix() {
        let transport = Arc::new(StubTransport {
            seen: Mutex::new(None),
            result: json!({ "content": [{ "type": "text", "text": "echo:hello" }] }),
        });
        let def = McpToolDef {
            name: "probe_echo".into(),
            description: "echo".into(),
            input_schema: json!({ "type": "object" }),
        };
        let tool = McpTool::new("probe", def, transport.clone());

        // §5: the model-facing name is `mcp__<server>__<tool>`.
        assert_eq!(tool.name(), "mcp__probe__probe_echo");

        let out = tool
            .call(
                json!({ "text": "hello" }),
                &ToolContext {
                    workspace_root: "/".into(),
                    cwd: "/".into(),
                    call_id: "tu_1".into(),
                    allowed_roots: Vec::new(),
                    output: None,
                    background: None,
                    interviewer: None,
                    cancelled: None,
                    scratch_tmpdir: None,
                    shim_path: None,
                },
            )
            .await;

        match out {
            Outcome::Ok { content, .. } => assert_eq!(content, "echo:hello"),
            other => panic!("expected Ok, got {other:?}"),
        }

        // §6: `tools/call` with the server-side name and the model input as `arguments`.
        let (method, params) = transport.seen.lock().unwrap().clone().unwrap();
        assert_eq!(method, "tools/call");
        assert_eq!(params["name"], "probe_echo");
        assert_eq!(params["arguments"]["text"], "hello");
        assert_eq!(params["_meta"]["jack/toolUseId"], "tu_1");
    }

    #[tokio::test]
    async fn transport_error_becomes_a_failed_tool_outcome() {
        struct Failing;
        #[async_trait]
        impl McpTransport for Failing {
            fn kind(&self) -> &'static str {
                "failing"
            }
            async fn request(&self, _m: &str, _p: Value) -> Result<Value, McpError> {
                Err(McpError::Unavailable("server died".into()))
            }
            async fn notify(&self, _m: &str, _p: Value) -> Result<(), McpError> {
                Ok(())
            }
        }
        let tool = McpTool::new(
            "probe",
            McpToolDef {
                name: "t".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            Arc::new(Failing),
        );
        let out = tool
            .call(
                json!({}),
                &ToolContext {
                    workspace_root: "/".into(),
                    cwd: "/".into(),
                    call_id: "c".into(),
                    allowed_roots: Vec::new(),
                    output: None,
                    background: None,
                    interviewer: None,
                    cancelled: None,
                    scratch_tmpdir: None,
                    shim_path: None,
                },
            )
            .await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    /// Run one `tools/call` through a stub transport that answers `result`.
    async fn call_against(result: Value) -> Outcome {
        let transport = Arc::new(StubTransport {
            seen: Mutex::new(None),
            result,
        });
        let tool = McpTool::new(
            "probe",
            McpToolDef {
                name: "probe_squire".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            transport,
        );
        tool.call(
            json!({}),
            &ToolContext {
                workspace_root: "/".into(),
                cwd: "/".into(),
                call_id: "tu_682".into(),
                allowed_roots: Vec::new(),
                output: None,
                background: None,
                interviewer: None,
                cancelled: None,
                scratch_tmpdir: None,
                shim_path: None,
            },
        )
        .await
    }

    /// #682: a tool-EXECUTION error is an in-result `isError`, not a JSON-RPC error. The model must
    /// be handed a failure carrying the server's own text, so stream-json emits `is_error: true`.
    #[tokio::test]
    async fn is_error_true_becomes_a_failed_outcome_carrying_the_server_text() {
        let out = call_against(json!({
            "isError": true,
            "content": [{
                "type": "text",
                "text": "Error executing tool browse: Connection refused"
            }]
        }))
        .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(
                message, "Error executing tool browse: Connection refused",
                "#682: the server's text names the real cause and must not be replaced"
            ),
            other => panic!("#682: isError:true must map to Error, got {other:?}"),
        }
    }

    /// #682: a server that flags the error but sends no text still yields a failure, never `Ok`.
    #[tokio::test]
    async fn is_error_true_without_text_still_fails() {
        let out = call_against(json!({ "isError": true, "content": [] })).await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("reported an error"), "got {message:?}");
            }
            other => panic!("#682: isError:true must map to Error, got {other:?}"),
        }
    }

    /// #682: `isError: false` and an absent `isError` are the unchanged success path.
    #[tokio::test]
    async fn is_error_false_or_absent_stays_a_success() {
        for result in [
            json!({ "isError": false, "content": [{ "type": "text", "text": "pages: 2" }] }),
            json!({ "content": [{ "type": "text", "text": "pages: 2" }] }),
        ] {
            match call_against(result.clone()).await {
                Outcome::Ok { content, .. } => assert_eq!(
                    content, "pages: 2",
                    "#682: {result} must stay a success with its content intact"
                ),
                other => panic!("#682: {result} must stay Ok, got {other:?}"),
            }
        }
    }

    #[test]
    fn server_status_roundtrips_lowercase() {
        let info = McpServerInfo {
            name: "probe".into(),
            status: ServerStatus::Connected,
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["status"], "connected");
    }
}
