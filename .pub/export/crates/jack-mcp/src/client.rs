//! The MCP client handshake + discovery (issue #51) — §2/§3 of the spec.
//!
//! [`connect`] drives the observed sequence over any [`McpTransport`]: `initialize` →
//! `notifications/initialized` → `tools/list` → `prompts/list` → `resources/list`, then builds
//! the [`McpTool`] bridges for the advertised tools. The transports themselves
//! ([`StdioTransport`](crate::stdio::StdioTransport), and SSE/HTTP later) are swappable behind
//! the trait, so `connect` is wire-agnostic.

use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::{
    McpError, McpPrompt, McpResource, McpResourceContent, McpTool, McpToolDef, McpTransport,
    ServerStatus, CLIENT_NAME, PROTOCOL_VERSION,
};

/// A connected MCP server: the tools bridged to the model, plus the prompts/resources it
/// advertised and its connection status (§4).
pub struct ServerSession {
    /// The server name (used in `mcp__<server>__<tool>`).
    pub name: String,
    /// Connection status (connected once `connect` returns).
    pub status: ServerStatus,
    /// The server's tools, each already bridged behind [`jack_tools::Tool`].
    pub tools: Vec<McpTool>,
    /// Advertised prompts (§3).
    pub prompts: Vec<McpPrompt>,
    /// Advertised resources (§3).
    pub resources: Vec<McpResource>,
    /// The `instructions` string the server returned from `initialize`, else empty (P-16). This is
    /// how a connected server tells the model how to use it; only a server that actually completed
    /// the handshake has one, so it is the **connected**-server signal the prompt section renders.
    pub instructions: String,
    /// The live transport, retained so a **later** round can reach the server.
    ///
    /// Discovery consumes the tool definitions, but `resources/read` happens long after `connect`
    /// returns — and a server that advertises resources and no tools would otherwise have no
    /// reachable stream at all. Kept here rather than reconstructed, so one handshake serves the
    /// whole session.
    pub transport: Arc<dyn McpTransport>,
}

impl ServerSession {
    /// Look up a bridged tool by its model-facing `mcp__<server>__<tool>` name.
    #[must_use]
    pub fn tool(&self, wire_name: &str) -> Option<&McpTool> {
        self.tools.iter().find(|t| t.wire_name() == wire_name)
    }
}

/// Connect to a server over `transport`: run the handshake and discovery, and return the
/// session with its tools bridged.
///
/// # Errors
///
/// [`McpError`] if the handshake, any discovery call, or the discovery result shapes fail.
pub async fn connect(
    name: impl Into<String>,
    transport: Arc<dyn McpTransport>,
) -> Result<ServerSession, McpError> {
    let name = name.into();

    // §2: initialize, then the initialized notification (no id).
    let init = transport.request("initialize", initialize_params()).await?;
    transport
        .notify("notifications/initialized", json!({}))
        .await?;

    // P-16: the server's own `instructions` (a sibling of `serverInfo`/`capabilities` in the
    // initialize result) travel to the model under `# MCP Server Instructions`. Only a server that
    // completed this handshake has any, so a failed server never contributes.
    let instructions = init
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    // §3: tools/list → prompts/list → resources/list, in that order.
    //
    // #392: prompts and resources are **optional** MCP capabilities. A server that does not
    // advertise one (Squire 1.31.x advertises `tools`, `resources`, `logging`, `completions` and
    // no `prompts`) answers the corresponding list with JSON-RPC -32601, which is legal. We only
    // ask for what the server advertises, and we still treat -32601 on any list as "empty" so a
    // server whose `capabilities` slightly over-promise cannot fail the whole handshake. Only
    // `tools/list` is unconditional: every server Jack can use has tools, and a server that
    // omits `capabilities` entirely keeps the old probe-everything behaviour.
    let capabilities = init.get("capabilities");
    let tools: Vec<McpToolDef> =
        list_result(&transport, "tools/list", capabilities, "tools").await?;
    let prompts: Vec<McpPrompt> =
        list_result(&transport, "prompts/list", capabilities, "prompts").await?;
    let resources: Vec<McpResource> =
        list_result(&transport, "resources/list", capabilities, "resources").await?;

    let tools = tools
        .into_iter()
        .map(|def| McpTool::new(name.clone(), def, transport.clone()))
        .collect();

    Ok(ServerSession {
        name,
        status: ServerStatus::Connected,
        tools,
        prompts,
        resources,
        instructions,
        transport,
    })
}

/// `resources/read` — read one resource's contents from a connected server.
///
/// This is the **specification's** method, not an observed one. The pinned captures show the
/// discovery round (`resources/list`) and both resource tools being advertised, but no capture of
/// a resource being read exists; the params (`{ uri }`) and the result (`contents`, each entry
/// carrying `uri` plus `text` or `blob`, and an optional `mimeType`) are taken from the published
/// MCP specification at [`PROTOCOL_VERSION`], per the supervisor's ruling of 2026-11-02.
///
/// # Errors
///
/// [`McpError`] when the round fails, or when the result carries no `contents` array. An absent
/// `contents` is a protocol error rather than an empty read: reporting "no contents" for a
/// malformed answer would tell the model the resource itself is empty.
pub async fn read_resource(
    transport: &Arc<dyn McpTransport>,
    uri: &str,
) -> Result<Vec<McpResourceContent>, McpError> {
    let result = transport
        .request("resources/read", json!({ "uri": uri }))
        .await?;
    if result.get("contents").is_none() {
        return Err(McpError::Protocol(
            "resources/read: result carried no `contents` array".into(),
        ));
    }
    collect(result, "contents")
}

/// The session's connected servers, as the `jack-tools` resource tools need them (#431).
///
/// Implements [`jack_tools::McpResourceServers`] over the sessions `connect` produced, so the two
/// resource tools read a live server through the same handshake the bridged tools use. Listing is a
/// fresh `resources/list` per call rather than the cached `ServerSession::resources`, because a
/// server's resource set can change after the handshake and a listing tool that could never see a
/// new resource would be the stale-copy defect in tool form.
pub struct SessionServers {
    sessions: Vec<Arc<ServerSession>>,
}

impl SessionServers {
    /// A registry over `sessions`, in the order they connected.
    #[must_use]
    pub fn new(sessions: Vec<Arc<ServerSession>>) -> Self {
        Self { sessions }
    }

    /// The session with this name, or an error naming what IS connected.
    fn find(&self, server: &str) -> Result<&Arc<ServerSession>, String> {
        self.sessions
            .iter()
            .find(|s| s.name == server)
            .ok_or_else(|| {
                let names: Vec<&str> = self.sessions.iter().map(|s| s.name.as_str()).collect();
                if names.is_empty() {
                    "no MCP servers are connected".to_string()
                } else {
                    format!(
                        "no connected MCP server named `{server}`. Connected: {}",
                        names.join(", ")
                    )
                }
            })
    }
}

#[async_trait]
impl jack_tools::McpResourceServers for SessionServers {
    fn server_names(&self) -> Vec<String> {
        self.sessions.iter().map(|s| s.name.clone()).collect()
    }

    async fn list_resources(
        &self,
        server: &str,
    ) -> Result<Vec<jack_tools::McpResourceEntry>, String> {
        let session = self.find(server)?;
        let listed: Vec<McpResource> =
            match session.transport.request("resources/list", json!({})).await {
                Ok(result) => collect(result, "resources").map_err(|e| e.to_string())?,
                // A server without the capability answers -32601 — "it has none", not a failure.
                Err(err) if is_method_not_found(&err) => Vec::new(),
                Err(err) => return Err(err.to_string()),
            };
        Ok(listed
            .into_iter()
            .map(|r| jack_tools::McpResourceEntry {
                uri: r.uri,
                name: r.name,
                mime_type: r.mime_type,
                description: None,
            })
            .collect())
    }

    async fn read_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Vec<jack_tools::McpResourceContent>, String> {
        let session = self.find(server)?;
        let contents = read_resource(&session.transport, uri)
            .await
            .map_err(|e| e.to_string())?;
        Ok(contents
            .into_iter()
            .map(|c| jack_tools::McpResourceContent {
                uri: c.uri,
                mime_type: c.mime_type,
                payload: match (c.text, c.blob) {
                    (Some(text), _) => jack_tools::ResourcePayload::Text(text),
                    (None, Some(blob)) => jack_tools::ResourcePayload::Blob(blob),
                    // The spec requires one of the two; an entry with neither is reported as
                    // empty text rather than invented as a blob.
                    (None, None) => jack_tools::ResourcePayload::Text(String::new()),
                },
            })
            .collect())
    }
}

/// The `initialize` params (§2), extended with the `sampling` capability (#561).
///
/// The client-info **name** is Jack's own ([`CLIENT_NAME`]); the protocolVersion, the `roots` and
/// `elicitation` capabilities, and the ids match the observation. The `sampling` key is Jack's
/// **DESIGN**: the client we observed advertised only `roots` and `elicitation`, and the
/// issue-specific exchange that capability implies was never captured (spec §7), so this is an
/// advertisement of something Jack implements itself, not a copied frame. See
/// `docs/spec/mcp/sampling.md`.
///
/// It is advertised **unconditionally** even though a transport can be spawned with no
/// [`SamplingHandler`](crate::SamplingHandler) — a test probe, say. Advertising is what tells a
/// server it MAY ask; a server that asks a handler-less transport gets a specific JSON-RPC error
/// naming that cause rather than the silent hang the pre-#561 client produced. Refusing loudly is
/// better than either a silent drop or a capability that comes and goes with transport wiring,
/// which a server caches across the whole session.
fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "roots": {}, "elicitation": {}, "sampling": {} },
        "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") }
    })
}

/// Deserialize `result[key]` into `Vec<T>`, treating an absent key as empty.
fn collect<T: DeserializeOwned>(result: Value, key: &str) -> Result<Vec<T>, McpError> {
    match result.get(key) {
        None => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| McpError::Protocol(format!("{key}: {e}"))),
    }
}

/// Whether the server's `initialize` result advertises the `key` capability.
///
/// A server that omits `capabilities` entirely is treated as advertising everything (we probe,
/// as before); a server that sends the object is believed.
fn advertises(capabilities: Option<&Value>, key: &str) -> bool {
    match capabilities {
        None => true,
        Some(caps) => !caps.is_object() || caps.get(key).is_some(),
    }
}

/// Whether an error from a list method is JSON-RPC "method not found" (-32601).
///
/// The transport carries the error frame as text (`McpError::Protocol("<method>: {…}")`), so this
/// is a string test rather than a typed code. Both the numeric code and the standard message are
/// accepted, since servers phrase the frame differently.
fn is_method_not_found(err: &McpError) -> bool {
    match err {
        McpError::Protocol(msg) => msg.contains("-32601") || msg.contains("Method not found"),
        _ => false,
    }
}

/// One optional discovery list (`prompts/list`, `resources/list`): ask only if advertised, and
/// treat a -32601 answer as "this server has none" (#392).
async fn list_result<T: DeserializeOwned>(
    transport: &Arc<dyn McpTransport>,
    method: &str,
    capabilities: Option<&Value>,
    key: &str,
) -> Result<Vec<T>, McpError> {
    if !advertises(capabilities, key) {
        return Ok(Vec::new());
    }
    match transport.request(method, json!({})).await {
        Ok(result) => collect(result, key),
        Err(err) if is_method_not_found(&err) => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio::StdioTransport;

    /// The clean-room stdio probe server we own (`conformance/tools/mcp_probe_server.py`) — a
    /// real, separate-process MCP server that advertises `probe_echo`.
    fn probe_server() -> Option<std::path::PathBuf> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/tools/mcp_probe_server.py");
        if !path.is_file() {
            eprintln!(
                "SKIP (#897): {} is absent (a publish-export tree prunes conformance/), so the \
                 stdio handshake cannot run; it did NOT pass vacuously",
                path.display()
            );
            return None;
        }
        Some(path)
    }

    fn python_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn connects_to_a_real_stdio_server_and_calls_a_tool() {
        let Some(server) = probe_server() else {
            eprintln!("skipping: probe server not found");
            return;
        };
        if !python_available() {
            eprintln!("skipping: python3 unavailable");
            return;
        }
        let log = std::env::temp_dir().join(format!("jack-mcp-probe-{}.log", std::process::id()));
        std::env::set_var("MCP_PROBE_LOG", &log);

        let transport =
            Arc::new(StdioTransport::spawn("python3", &[server.display().to_string()]).unwrap());
        let session = connect("probe", transport).await.unwrap();

        assert_eq!(session.status, ServerStatus::Connected);
        assert_eq!(session.name, "probe");
        // P-16: the `initialize` result's `instructions` are captured for the prompt section.
        assert_eq!(
            session.instructions,
            "Use probe_echo to echo text back verbatim."
        );
        // §3/§5: the advertised tool is bridged under `mcp__<server>__<tool>`.
        let tool = session
            .tool("mcp__probe__probe_echo")
            .expect("probe_echo advertised");
        assert_eq!(tool.name(), "mcp__probe__probe_echo");
        assert!(session.prompts.iter().any(|p| p.name == "probe_prompt"));

        // §6: invoke it through the Tool trait; the result is fed back.
        use jack_tools::{Tool, ToolContext};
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
            jack_tools::Outcome::Ok { content, .. } => assert_eq!(content, "echo:hello"),
            other => panic!("expected Ok, got {other:?}"),
        }

        std::fs::remove_file(&log).ok();
    }

    /// #392: a server with the exact capability profile of Squire 1.31.x — `tools`, `resources`,
    /// `logging`, `completions`, and **no** `prompts` — must still initialise.
    ///
    /// Before the fix the handshake asked for `prompts/list` unconditionally and `?`-aborted on
    /// the -32601 that a prompts-less server legally returns, so the built-in Squire never booted
    /// and none of its tools were reachable. The stub also answers the *advertised* `resources/list`
    /// with -32601, which covers the second half of the contract: an optional list that a server
    /// over-promises is empty, not fatal.
    #[tokio::test]
    async fn connects_to_a_server_without_the_prompts_capability() {
        if !python_available() {
            eprintln!("skipping: python3 unavailable");
            return;
        }
        let dir = std::env::temp_dir().join(format!("jack-mcp-392-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("stub392.py");
        std::fs::write(&stub, STUB_392).unwrap();

        let transport =
            Arc::new(StdioTransport::spawn("python3", &[stub.display().to_string()]).unwrap());
        let session = connect("squire-stub", transport)
            .await
            .expect("a server without `prompts` must still initialise (#392)");

        assert_eq!(session.status, ServerStatus::Connected);
        assert!(session.prompts.is_empty(), "no prompts were advertised");
        assert!(
            session.tool("mcp__squire-stub__open_page").is_some(),
            "the server's tools are bridged even though it serves no prompts"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A runtime shaped like one interactive turn's: current-thread, and dropped at turn's end.
    fn turn_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build turn runtime")
    }

    /// #392, the regression the transport rewrite exists to prevent: a server started during one
    /// turn must still answer during a later turn, even though every turn has its own runtime and
    /// the previous one has been shut down.
    ///
    /// Before the fix the transport registered its reader task and its child with the *caller's*
    /// runtime, so the second write happened on a dead driver and failed with "A Tokio 1.x context
    /// was found, but it is being shutdown" — the cached session was dead for the rest of the
    /// session.
    #[test]
    fn a_started_server_survives_the_turn_runtime_that_started_it() {
        let Some(server) = probe_server() else {
            eprintln!("skipping: probe server not found");
            return;
        };
        if !python_available() {
            eprintln!("skipping: python3 unavailable");
            return;
        }

        let transport: Arc<dyn McpTransport> =
            Arc::new(StdioTransport::spawn("python3", &[server.display().to_string()]).unwrap());

        // Turn 1: handshake + discovery, exactly as `Lazy` does on the first call.
        let session = {
            let turn = turn_runtime();
            turn.block_on(async { connect("probe", transport).await.unwrap() })
        }; // turn 1's runtime is shut down here.

        // Turn 2: a brand-new runtime, and the cached server must still answer on it.
        let turn = turn_runtime();
        let outcome = turn.block_on(async {
            use jack_tools::{Tool, ToolContext};
            let tool = session
                .tool("mcp__probe__probe_echo")
                .expect("probe_echo advertised");
            tool.call(
                json!({ "text": "second turn" }),
                &ToolContext {
                    workspace_root: "/".into(),
                    cwd: "/".into(),
                    call_id: "tu_2".into(),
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
        });
        match outcome {
            jack_tools::Outcome::Ok { content, .. } => assert_eq!(content, "echo:second turn"),
            other => panic!("a cached server must answer on a later turn, got {other:?}"),
        }
    }

    /// Minimal line-delimited JSON-RPC stub: the Squire 1.31.x capability profile, one tool, and
    /// -32601 for every optional list it does not serve.
    const STUB_392: &str = r#"
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except ValueError:
        continue
    rid = req.get("id")
    if rid is None:
        continue
    method = req.get("method")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {
            "protocolVersion": req.get("params", {}).get("protocolVersion", "2024-11-05"),
            "capabilities": {"tools": {}, "resources": {}, "logging": {}, "completions": {}},
            "serverInfo": {"name": "squire-stub", "version": "1.31.2"},
        }})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": [
            {"name": "open_page", "description": "Open a page",
             "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}}}
        ]}})
    else:
        send({"jsonrpc": "2.0", "id": rid,
              "error": {"code": -32601, "message": "Method not found"}})
"#;
}
