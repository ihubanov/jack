//! The MCP client handshake + discovery (issue #51) — §2/§3 of the spec.
//!
//! [`connect`] drives the observed sequence over any [`McpTransport`]: `initialize` →
//! `notifications/initialized` → `tools/list` → `prompts/list` → `resources/list`, then builds
//! the [`McpTool`] bridges for the advertised tools. The transports themselves
//! ([`StdioTransport`](crate::stdio::StdioTransport), and SSE/HTTP later) are swappable behind
//! the trait, so `connect` is wire-agnostic.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::{
    McpError, McpPrompt, McpResource, McpTool, McpToolDef, McpTransport, ServerStatus, CLIENT_NAME,
    PROTOCOL_VERSION,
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
    let tools: Vec<McpToolDef> =
        collect(transport.request("tools/list", json!({})).await?, "tools")?;
    let prompts: Vec<McpPrompt> = collect(
        transport.request("prompts/list", json!({})).await?,
        "prompts",
    )?;
    let resources: Vec<McpResource> = collect(
        transport.request("resources/list", json!({})).await?,
        "resources",
    )?;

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
    })
}

/// The observed `initialize` params (§2). The client-info **name** is Jack's own
/// ([`CLIENT_NAME`]); the protocolVersion, capabilities, and ids match the observation.
fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "roots": {}, "elicitation": {} },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio::StdioTransport;

    /// The clean-room stdio probe server we own (`conformance/tools/mcp_probe_server.py`) — a
    /// real, separate-process MCP server that advertises `probe_echo`.
    fn probe_server() -> Option<std::path::PathBuf> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/tools/mcp_probe_server.py");
        path.is_file().then_some(path)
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
                },
            )
            .await;
        match out {
            jack_tools::Outcome::Ok { content, .. } => assert_eq!(content, "echo:hello"),
            other => panic!("expected Ok, got {other:?}"),
        }

        std::fs::remove_file(&log).ok();
    }
}
