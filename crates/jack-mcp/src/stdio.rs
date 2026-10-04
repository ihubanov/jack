//! The **stdio** MCP transport (issue #51) — spawn a server, speak newline-delimited JSON-RPC.
//!
//! Implements [`McpTransport`] over a child process's stdin/stdout, exactly as the M0 spec
//! records (`docs/spec/mcp/mcp-client.md` §2): the client spawns the server and writes/reads
//! one JSON object per line. Requests are correlated to responses by `id`; a background task
//! reads the server's stdout and routes each response to the waiting caller. Notifications
//! (frames without an `id`) are read and ignored for now (server→client requests/notifications
//! are marked *not established*, spec §7).

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::{McpError, McpTransport};

/// An [`McpTransport`] over a spawned server's stdio (§2, §3, §6).
pub struct StdioTransport {
    stdin: AsyncMutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    /// Kept so the child lives as long as the transport; dropped (killed) with it.
    _child: Child,
}

impl StdioTransport {
    /// Spawn `command args…` and speak JSON-RPC on its stdin/stdout.
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] if the process cannot be spawned or its pipes are unavailable.
    pub fn spawn(command: &str, args: &[String]) -> Result<Self, McpError> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| McpError::Transport(format!("spawn `{command}`: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Transport("child stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Transport("child stdout unavailable".into()))?;

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
        let route = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue; // a non-JSON line is ignored, not fatal
                };
                if let Some(id) = frame.get("id").and_then(Value::as_u64) {
                    if let Some(tx) = route.lock().unwrap().remove(&id) {
                        let _ = tx.send(frame);
                    }
                }
                // Frames without an id (notifications) are ignored for now (§7).
            }
        });

        Ok(Self {
            stdin: AsyncMutex::new(stdin),
            pending,
            next_id: AtomicU64::new(0),
            _child: child,
        })
    }

    /// Write one JSON-RPC frame followed by a newline (§2 framing).
    async fn write_frame(&self, frame: &Value) -> Result<(), McpError> {
        let mut line = serde_json::to_string(frame)
            .map_err(|e| McpError::Transport(format!("encode frame: {e}")))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| McpError::Transport(format!("write frame: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| McpError::Transport(format!("flush frame: {e}")))
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    fn kind(&self) -> &'static str {
        "stdio"
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.write_frame(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        )
        .await?;
        let frame = rx
            .await
            .map_err(|_| McpError::Transport("server closed before responding".into()))?;
        if let Some(error) = frame.get("error") {
            return Err(McpError::Protocol(format!("{method}: {error}")));
        }
        Ok(frame.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        self.write_frame(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }
}
