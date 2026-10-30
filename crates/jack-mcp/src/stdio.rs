//! The **stdio** MCP transport (issue #51) — spawn a server, speak newline-delimited JSON-RPC.
//!
//! Implements [`McpTransport`] over a child process's stdin/stdout, exactly as the M0 spec
//! records (`docs/spec/mcp/mcp-client.md` §2): the client spawns the server and writes/reads
//! one JSON object per line. Requests are correlated to responses by `id`; a background task
//! reads the server's stdout and routes each response to the waiting caller. Notifications
//! (frames without an `id`) are read and ignored for now (server→client requests/notifications
//! are marked *not established*, spec §7).
//!
//! # The transport owns its runtime (#392)
//!
//! The child process and every byte of its I/O belong to a **dedicated runtime** that this
//! transport creates, moves onto its own OS thread, and keeps for its whole lifetime. Nothing
//! here borrows the caller's runtime.
//!
//! That is load-bearing, not tidiness. The interactive session builds a *fresh current-thread
//! runtime per turn* and drops it when the turn ends, while a built-in server's session is
//! cached for the whole session. When this transport registered its reader task and its child
//! with the caller's per-turn runtime, the end of turn N shut that driver down and the first
//! write of turn N+1 failed at this exact line with
//!
//! ```text
//! write frame: A Tokio 1.x context was found, but it is being shutdown
//! ```
//!
//! — the cached session was unusable for the rest of the session. Running the child, its reader,
//! and its writes on a runtime that outlives every turn is what makes a cached server survive.
//! Only the request/response hand-overs cross the boundary, and a `oneshot` is runtime-agnostic,
//! so a caller may create and destroy as many runtimes as it likes under us.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use crate::{McpError, McpTransport};

/// One unit of work handed to the transport's own runtime thread.
enum Job {
    /// Write one already-encoded frame; `done` carries the write outcome back to the caller.
    Write {
        line: String,
        done: oneshot::Sender<Result<(), McpError>>,
    },
}

/// An [`McpTransport`] over a spawned server's stdio (§2, §3, §6).
pub struct StdioTransport {
    /// Work queue for [`serve`], which owns the child and its pipes on its own runtime.
    jobs: mpsc::UnboundedSender<Job>,
    /// Requests awaiting a response, keyed by JSON-RPC id. Shared with the reader, which lives
    /// on the transport's runtime but resolves the caller's `oneshot` directly.
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    /// The thread running the child; kept so the lifetime is explicit rather than detached.
    _thread: std::thread::JoinHandle<()>,
}

impl StdioTransport {
    /// Spawn `command args…` and speak JSON-RPC on its stdin/stdout.
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] if the process cannot be spawned or its pipes are unavailable.
    pub fn spawn(command: &str, args: &[String]) -> Result<Self, McpError> {
        // Built here — on the caller's thread — so a failure to spawn the child is reported
        // *synchronously*, as callers expect ("a missing `npx` reads as such"). It is then moved
        // to the transport's own thread, where it stays for the transport's whole life.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| McpError::Transport(format!("transport runtime: {e}")))?;

        // Every fallible step after the runtime exists must *shut it down*, never let it drop
        // here: callers call `spawn` from inside their own async runtime, and dropping a
        // `Runtime` in that context panics ("Cannot drop a runtime in a context where blocking
        // is not allowed") — turning a named start failure into a crash (#392).
        let (child, stdin, stdout) = match spawn_child(&runtime, command, args) {
            Ok(parts) => parts,
            Err(err) => {
                runtime.shutdown_background();
                return Err(err);
            }
        };

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
        let (jobs, incoming) = mpsc::unbounded_channel();
        let routed = pending.clone();

        // Hand the runtime to the thread rather than capturing it in the closure: if the OS
        // refuses the thread, std drops the closure right here, in the caller's async context —
        // which is exactly the plain-runtime-drop panic this function must never raise.
        let runtime_slot = Arc::new(Mutex::new(Some(runtime)));
        let handoff = runtime_slot.clone();
        let thread = std::thread::Builder::new()
            .name("jack-mcp-stdio".to_string())
            .spawn(move || {
                let runtime = handoff
                    .lock()
                    .expect("runtime hand-off lock")
                    .take()
                    .expect("runtime handed to exactly one thread");
                serve(runtime, child, stdin, stdout, incoming, routed);
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(e) => {
                if let Some(runtime) = runtime_slot.lock().expect("runtime hand-off lock").take() {
                    runtime.shutdown_background();
                }
                return Err(McpError::Transport(format!("transport thread: {e}")));
            }
        };

        Ok(Self {
            jobs,
            pending,
            next_id: AtomicU64::new(0),
            _thread: thread,
        })
    }

    /// Write one JSON-RPC frame followed by a newline (§2 framing), on the transport's runtime.
    async fn write_frame(&self, frame: &Value) -> Result<(), McpError> {
        let mut line = serde_json::to_string(frame)
            .map_err(|e| McpError::Transport(format!("encode frame: {e}")))?;
        line.push('\n');
        let (done, waited) = oneshot::channel();
        self.jobs
            .send(Job::Write { line, done })
            .map_err(|_| McpError::Transport("transport thread has stopped".into()))?;
        waited
            .await
            .map_err(|_| McpError::Transport("transport thread has stopped".into()))?
    }
}

/// Spawn the child with its standard streams registered on the transport's own runtime.
///
/// Kept separate from [`StdioTransport::spawn`] so every error returns to the caller *before*
/// the runtime is ever dropped; the caller decides how to shut it down.
fn spawn_child(
    runtime: &tokio::runtime::Runtime,
    command: &str,
    args: &[String],
) -> Result<(Child, ChildStdin, ChildStdout), McpError> {
    // Entering the dedicated runtime is what registers the child (and its signal handling)
    // with *this* runtime rather than with whatever the caller is inside.
    let _entered = runtime.enter();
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
    Ok((child, stdin, stdout))
}

/// The transport's runtime thread: own the child, read its stdout, and serve write jobs.
///
/// Everything that touches the pipes runs inside `runtime.block_on`, so the I/O driver that
/// serves them is this runtime — never a caller's turn.
fn serve(
    runtime: tokio::runtime::Runtime,
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
) {
    runtime.block_on(async move {
        // Held for the whole loop: dropping it would end the server the transport speaks to.
        let _child = child;

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue; // a non-JSON line is ignored, not fatal
                };
                if let Some(id) = frame.get("id").and_then(Value::as_u64) {
                    if let Some(tx) = pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(frame);
                    }
                }
                // Frames without an id (notifications) are ignored for now (§7).
            }
        });

        let stdin = AsyncMutex::new(stdin);
        while let Some(job) = jobs.recv().await {
            match job {
                Job::Write { line, done } => {
                    let mut pipe = stdin.lock().await;
                    let written = async {
                        pipe.write_all(line.as_bytes()).await?;
                        pipe.flush().await
                    }
                    .await;
                    let _ = done.send(
                        written.map_err(|e| McpError::Transport(format!("write frame: {e}"))),
                    );
                }
            }
        }
    });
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
