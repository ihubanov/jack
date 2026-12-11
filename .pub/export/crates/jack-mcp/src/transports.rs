//! The **remote** MCP transports (issue #52): streamable **HTTP** and classic **SSE**.
//!
//! ## Not observed — implemented to the MCP protocol standard
//!
//! The M0 spec records only the SSE/HTTP **config shapes** and their *failed* status; a live
//! SSE/HTTP session was **not exercised** (`docs/spec/mcp/mcp-client.md` §7). So — unlike
//! [`StdioTransport`](crate::stdio::StdioTransport), which reproduces observed framing — these
//! implement the **MCP transport standard** and are marked *standard-based, not observed*:
//!
//! - **streamable HTTP** — `POST` a JSON-RPC frame to the endpoint; the response is
//!   `application/json` (or an SSE stream carrying the reply).
//! - **classic SSE** — `GET` the SSE endpoint; its first event is `endpoint` giving the message
//!   URL; JSON-RPC is `POST`ed there and replies arrive as `message` events on the open stream.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::stdio::StdioTransport;
use crate::{McpError, McpTransport, RemoteKind, TransportConfig};

/// A `text/event-stream` frame: its `event:` name and joined `data:` payload.
fn parse_frame(frame: &str) -> (Option<String>, String) {
    let mut event = None;
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    (event, data)
}

/// Pull every complete (`\n\n`-terminated) frame out of `buf`, leaving the remainder.
fn drain_frames(buf: &mut String) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    while let Some(idx) = buf.find("\n\n") {
        let frame: String = buf.drain(..idx + 2).collect();
        out.push(parse_frame(&frame));
    }
    out
}

/// Turn a JSON-RPC response frame into its `result`, surfacing an `error` as [`McpError`].
fn result_of(frame: Value, method: &str) -> Result<Value, McpError> {
    if let Some(error) = frame.get("error") {
        return Err(McpError::Protocol(format!("{method}: {error}")));
    }
    Ok(frame.get("result").cloned().unwrap_or(Value::Null))
}

/// Streamable-**HTTP** MCP transport (§52): `POST` JSON-RPC, JSON or SSE reply.
pub struct HttpTransport {
    client: reqwest::Client,
    url: String,
    next_id: AtomicU64,
}

impl HttpTransport {
    /// A transport for the HTTP MCP endpoint `url`.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            url: url.into(),
            next_id: AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl McpTransport for HttpTransport {
    fn kind(&self) -> &'static str {
        "http"
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let resp = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        let status = resp.status();
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains("text/event-stream"));
        let text = resp
            .text()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(McpError::Transport(format!("HTTP {status}: {text}")));
        }
        let frame = if is_sse {
            // The reply is the `message` frame whose id matches ours.
            drain_frames(&mut (text.clone() + "\n\n"))
                .into_iter()
                .filter_map(|(_, data)| serde_json::from_str::<Value>(&data).ok())
                .find(|v| v.get("id").and_then(Value::as_u64) == Some(id))
                .ok_or_else(|| {
                    McpError::Protocol(format!("{method}: no reply frame for id {id}"))
                })?
        } else {
            serde_json::from_str(&text).map_err(|e| McpError::Protocol(e.to_string()))?
        };
        result_of(frame, method)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let resp = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(McpError::Transport(format!("HTTP {}", resp.status())))
        }
    }
}

/// Classic **SSE** MCP transport (§52): stream replies over `GET`, `POST` requests.
pub struct SseTransport {
    client: reqwest::Client,
    message_url: String,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
}

impl SseTransport {
    /// Open the SSE stream at `sse_url`, wait for its `endpoint` event, and return the transport.
    ///
    /// # Errors
    ///
    /// [`McpError`] if the stream cannot be opened or never advertises a message endpoint.
    pub async fn connect(sse_url: &str) -> Result<Self, McpError> {
        let client = reqwest::Client::new();
        let resp = client
            .get(sse_url)
            .header("accept", "text/event-stream")
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(McpError::Transport(format!("HTTP {}", resp.status())));
        }
        let base = reqwest::Url::parse(sse_url).map_err(|e| McpError::Transport(e.to_string()))?;

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
        let route = pending.clone();
        let (endpoint_tx, endpoint_rx) = oneshot::channel::<String>();
        tokio::spawn(async move {
            let mut endpoint_tx = Some(endpoint_tx);
            let mut buf = String::new();
            let mut resp = resp;
            while let Ok(Some(chunk)) = resp.chunk().await {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                for (event, data) in drain_frames(&mut buf) {
                    match event.as_deref() {
                        Some("endpoint") => {
                            if let Some(tx) = endpoint_tx.take() {
                                let _ = tx.send(data);
                            }
                        }
                        Some("message") | None => {
                            if let Ok(frame) = serde_json::from_str::<Value>(&data) {
                                if let Some(id) = frame.get("id").and_then(Value::as_u64) {
                                    if let Some(tx) = route.lock().unwrap().remove(&id) {
                                        let _ = tx.send(frame);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        });

        let endpoint = tokio::time::timeout(Duration::from_secs(10), endpoint_rx)
            .await
            .map_err(|_| McpError::Transport("SSE endpoint event timed out".into()))?
            .map_err(|_| McpError::Transport("SSE stream closed before endpoint".into()))?;
        let message_url = base
            .join(&endpoint)
            .map_err(|e| McpError::Protocol(format!("bad endpoint URL {endpoint:?}: {e}")))?
            .to_string();

        Ok(Self {
            client,
            message_url,
            pending,
            next_id: AtomicU64::new(0),
        })
    }
}

#[async_trait]
impl McpTransport for SseTransport {
    fn kind(&self) -> &'static str {
        "sse"
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.post(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        let frame = rx
            .await
            .map_err(|_| McpError::Transport("SSE stream closed before responding".into()))?;
        result_of(frame, method)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        self.post(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }
}

impl SseTransport {
    async fn post(&self, frame: &Value) -> Result<(), McpError> {
        let resp = self
            .client
            .post(&self.message_url)
            .header("content-type", "application/json")
            .json(frame)
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(McpError::Transport(format!("HTTP {}", resp.status())))
        }
    }
}

/// Build the transport a [`TransportConfig`] names — the config-driven selection (§52).
///
/// # Errors
///
/// [`McpError`] if the transport cannot be constructed (spawn failure, unreachable SSE endpoint).
pub async fn transport_from_config(
    config: &TransportConfig,
) -> Result<Arc<dyn McpTransport>, McpError> {
    match config {
        TransportConfig::Stdio { command, args, env } => Ok(Arc::new(
            StdioTransport::spawn_with_env(command, args, env)?,
        )),
        TransportConfig::Remote {
            kind: RemoteKind::Http,
            url,
        } => Ok(Arc::new(HttpTransport::new(url.clone()))),
        TransportConfig::Remote {
            kind: RemoteKind::Sse,
            url,
        } => Ok(Arc::new(SseTransport::connect(url).await?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::connect;
    use jack_tools::{Outcome, Tool, ToolContext};
    use tokio::io::AsyncBufReadExt;

    /// Spawn the HTTP+SSE probe server (ours) on an ephemeral port; return its base URL + child.
    async fn spawn_server() -> Option<(String, tokio::process::Child)> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/tools/mcp_http_probe_server.py");
        if !path.is_file() {
            eprintln!(
                "SKIP (#897): {} is absent (a publish-export tree prunes conformance/), so the \
                 HTTP+SSE transport arm cannot run; it did NOT pass vacuously",
                path.display()
            );
            return None;
        }
        let mut child = tokio::process::Command::new("python3")
            .arg(path)
            .arg("0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let port = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .ok()?
            .ok()??;
        Some((format!("http://127.0.0.1:{}", port.trim()), child))
    }

    async fn call_probe_echo(
        server: &str,
        session_name: &str,
        text: &str,
        transport: Arc<dyn McpTransport>,
    ) {
        let session = connect(session_name, transport).await.unwrap();
        let tool = session
            .tool(&format!("mcp__{session_name}__probe_echo"))
            .expect("probe_echo advertised");
        let out = tool
            .call(
                json!({ "text": text }),
                &ToolContext {
                    workspace_root: "/".into(),
                    cwd: "/".into(),
                    call_id: "tu".into(),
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
            Outcome::Ok { content, .. } => assert_eq!(content, format!("echo:{text}")),
            other => panic!("expected Ok, got {other:?} ({server})"),
        }
    }

    #[tokio::test]
    async fn http_transport_lists_and_invokes() {
        let Some((base, mut child)) = spawn_server().await else {
            return;
        };
        call_probe_echo(
            &base,
            "http",
            "h",
            Arc::new(HttpTransport::new(format!("{base}/mcp"))),
        )
        .await;
        let _ = child.kill().await;
    }

    #[tokio::test]
    async fn sse_transport_lists_and_invokes() {
        let Some((base, mut child)) = spawn_server().await else {
            return;
        };
        let transport = Arc::new(SseTransport::connect(&format!("{base}/sse")).await.unwrap());
        call_probe_echo(&base, "sse", "s", transport).await;
        let _ = child.kill().await;
    }
}
