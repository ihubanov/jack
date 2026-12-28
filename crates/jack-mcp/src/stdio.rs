//! The **stdio** MCP transport (issue #51) — spawn a server, speak newline-delimited JSON-RPC.
//!
//! Implements [`McpTransport`] over a child process's stdin/stdout, exactly as the M0 spec
//! records (`docs/spec/mcp/mcp-client.md` §2): the client spawns the server and writes/reads
//! one JSON object per line. Requests are correlated to responses by `id`; a background task
//! reads the server's stdout and routes each response to the waiting caller.
//!
//! # Inbound requests (#561): the server asks the client
//!
//! Until #561 this was a **caller only**: a frame with an `id` the client never registered was
//! dropped, and a frame without one was ignored, so a server→client request
//! (`{"jsonrpc":"2.0","id":<n>,"method":"sampling/createMessage","params":{…}}`) was silently
//! swallowed and the server waited forever. The reader now classifies every frame:
//!
//! | `method` | `id` | what it is | action |
//! |---|---|---|---|
//! | absent | present | a **response** to one of our requests | route to the waiting caller |
//! | present | present | a **request from the server** | dispatch (see below), answer on this transport |
//! | present | absent | a notification | ignored (§7's other cases remain unestablished) |
//! | absent | absent | malformed | ignored, not fatal |
//!
//! The only server→client request Jack answers is **`sampling/createMessage`** (#561), through the
//! caller-supplied [`SamplingHandler`]. This is Jack **DESIGN**, not an observation: the sampled
//! exchange was never captured in either direction (`docs/spec/mcp/mcp-client.md` §7). An unknown
//! method answers JSON-RPC `-32601`, so a server that asks for `roots/list` or `elicitation/create`
//! learns Jack does not serve it instead of hanging.
//!
//! The dispatch runs as a **separate task on this transport's own runtime**, never inline in the
//! read loop: a model call takes seconds, and the same connection must keep routing the responses
//! for the tool calls already in flight. The answer is written through the same `jobs` queue as
//! every other frame, so there is one writer and no interleaving.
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
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify};

use crate::sampling::{result_frame, SamplingError, SamplingHandler, SamplingRequest};
use crate::{McpError, McpTransport};

/// One unit of work handed to the transport's own runtime thread.
enum Job {
    /// Write one already-encoded frame; `done` carries the write outcome back to the caller.
    Write {
        line: String,
        done: oneshot::Sender<Result<(), McpError>>,
    },
}

/// The correlator's whole state: the in-flight requests, and whether the child still answers.
///
/// `closed` is what makes a dead child fail **fast**, and it is the reason this is one lock rather
/// than a bare map. Clearing the map on end-of-stream is not enough on its own: the reader can
/// reach EOF before a caller has inserted its sender at all, and a sender inserted after that
/// clear would wait out the caller's entire timeout for a reply nothing can ever send. Both
/// transitions happen under this one lock, so a caller either registers before the close — and is
/// failed by the clear — or observes `closed` and fails immediately. There is no third window.
#[derive(Default)]
struct Pending {
    /// In-flight requests, keyed by JSON-RPC id, completed by the reader when their response lands.
    waiting: HashMap<u64, oneshot::Sender<Value>>,
    /// Set once the child's stdout has ended; no request registered after this can be answered.
    closed: bool,
    /// What the child last said on stderr (#282).
    ///
    /// A server that refuses to start normally says WHY on stderr — a missing config, a stack root
    /// it cannot find. Discarding that pipe left the operator with "transport error" and no cause.
    /// Kept here because the correlator is already the one lock the failing call path reads.
    stderr: String,
    /// Fires once the stderr drain has ended (pipe EOF), so an error path can quote a COMPLETE
    /// reason instead of whatever happened to have landed (#282).
    ///
    /// This is the race in one field. When the write path loses to a fast child it holds `EPIPE`
    /// at a moment when the drain may not have been scheduled yet, and reading `stderr` right then
    /// finds it empty — "Broken pipe" and nothing else, for exactly the case #282 exists to fix.
    /// The error paths therefore [`wait`](Notify::notified) on this before building the message.
    /// The drain is already running on the transport's own runtime and ends when the pipe closes,
    /// so this is bounded by the child's exit and is not a sleep.
    settled: Arc<Notify>,
    /// Set when the stderr drain has ended. Paired with `settled`: the flag closes the
    /// check-then-wait window, the `Notify` avoids polling it.
    drained: bool,
}

/// How much child stderr is kept. A server that logs per request must not grow this without bound;
/// the tail is what names a start failure, so old bytes are dropped.
const STDERR_TAIL: usize = 4096;

/// How much of the child's last line is quoted. Long enough for a real message with a fix hint,
/// short enough that a server dumping a whole config blob cannot flood the transcript.
const REASON_CAP: usize = 300;

/// The child's last non-empty stderr line, redacted and capped — or `None` if it said nothing (#282).
///
/// Three properties, in order:
/// - **last NON-EMPTY line**, because a server signs off with its cause and often leaves blank
///   lines or trailing frames after it;
/// - **redacted**, through the shared scrubber, because a start failure is exactly where a server
///   prints the environment it could not resolve — including keys;
/// - **capped at [`REASON_CAP`]** on a char boundary, so the message stays one readable line.
fn reason_of(stderr: &str) -> Option<String> {
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let redacted = jack_core::redact_secrets(line);
    let redacted = redacted.trim();
    if redacted.len() <= REASON_CAP {
        return Some(redacted.to_string());
    }
    let cut = (0..=REASON_CAP)
        .rev()
        .find(|i| redacted.is_char_boundary(*i))
        .unwrap_or(0);
    Some(format!("{}…", &redacted[..cut]))
}

/// The transport-failure error, carrying what the child said on stderr if it said anything (#282).
///
/// The bare sentence stays first and unchanged, so it still reads as it did; the child's own last
/// words follow when it left any. That reason is the whole point: "server closed before responding"
/// told the operator nothing they could act on, while the server itself usually says what it wanted
/// ("no stack root … run decepticon onboard").
fn closed_error(stderr: &str) -> McpError {
    match reason_of(stderr) {
        Some(reason) => McpError::Transport(format!("server closed before responding: {reason}")),
        None => McpError::Transport("server closed before responding".into()),
    }
}

/// How long an error path waits for the stderr drain to finish (#282).
///
/// The write can fail with EPIPE before the drain has read the child's dying words, so quoting the
/// tail immediately raced the two and often attached nothing. The wait is bounded because the drain
/// only ends on EOF: a child that holds stderr open but is already unreachable must not hang the
/// error. A quarter second is far more than a pipe drain of a few KB needs.
const DRAIN_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait until the stderr drain has ended, or [`DRAIN_SETTLE`] passes, then take what it collected.
///
/// Check the flag and register for the wake IN THE SAME LOCK HOLD: `notify_waiters` only wakes
/// waiters already registered, so an unconditional check-then-await can sleep through a notify that
/// lands between them and block for the full budget on a drain that already finished.
async fn stderr_settled(pending: &Mutex<Pending>) -> String {
    let settled = pending.lock().unwrap().settled.clone();
    let waited = async {
        loop {
            // Register, check the flag, and only then release the lock: a notify that lands after
            // the check cannot slip past the wait, and one that landed before it is already visible
            // as `drained`. The guard is scoped to the block so it is never held across the await —
            // a std guard is `!Send`, which would make every caller's future `!Send`.
            let notified = {
                let held = pending.lock().unwrap();
                if held.drained {
                    return held.stderr.clone();
                }
                settled.notified()
            };
            notified.await;
        }
    };
    match tokio::time::timeout(DRAIN_SETTLE, waited).await {
        Ok(said) => said,
        // Out of budget: quote whatever has arrived rather than nothing.
        Err(_) => pending.lock().unwrap().stderr.clone(),
    }
}

/// Attach the child's last stderr line to `err`, when it left one (#282).
///
/// The write path fails with its own wording ("write frame: Broken pipe"), which is accurate but
/// names no cause. Re-wrapping it here rather than re-phrasing it keeps the original text — the
/// operator still sees WHY the write failed — and appends what the child said, if anything.
fn with_reason(err: McpError, stderr: &str) -> McpError {
    let Some(reason) = reason_of(stderr) else {
        return err;
    };
    match err {
        McpError::Transport(said) => McpError::Transport(format!("{said}: {reason}")),
        other => other,
    }
}

/// An [`McpTransport`] over a spawned server's stdio (§2, §3, §6).
pub struct StdioTransport {
    /// Work queue for [`serve`], which owns the child and its pipes on its own runtime.
    jobs: mpsc::UnboundedSender<Job>,
    /// Requests awaiting a response, keyed by JSON-RPC id. Shared with the reader, which lives
    /// on the transport's runtime but resolves the caller's `oneshot` directly.
    pending: Arc<Mutex<Pending>>,
    next_id: AtomicU64,
    /// The thread running the child; kept so the lifetime is explicit rather than detached.
    _thread: std::thread::JoinHandle<()>,
}

impl StdioTransport {
    /// Spawn `command args…` and speak JSON-RPC on its stdin/stdout.
    ///
    /// Answers `sampling/createMessage` through the **process-wide** handler installed by
    /// [`crate::sampling::install`] (#561), if any. A session installs it once at startup, so every
    /// server it later spawns — from `--mcp-config`, a built-in, or a plugin manifest — answers
    /// sampling without the connect path threading an extra parameter through its callers. With
    /// none installed a server that asks is **refused by name** rather than left waiting.
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] if the process cannot be spawned or its pipes are unavailable.
    pub fn spawn(command: &str, args: &[String]) -> Result<Self, McpError> {
        Self::spawn_with_handler(command, args, crate::sampling::installed())
    }

    /// [`spawn`](Self::spawn) with extra environment for the child alone (#842).
    ///
    /// The overrides are layered onto the inherited environment by `Command`; keys not named here
    /// are inherited exactly as before, so this changes nothing for a caller that passes none.
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] as [`spawn`](Self::spawn).
    pub fn spawn_with_env(
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self, McpError> {
        Self::spawn_with_handler_env(command, args, env, crate::sampling::installed())
    }

    /// Spawn `command args…` and answer its `sampling/createMessage` through `handler` (#561).
    ///
    /// The handler is resolved **once, at spawn** and passed by handle, exactly as the judge path
    /// resolves its transport: `jack-mcp` never learns what a model is, so the caller that owns a
    /// provider supplies the answer here.
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] if the process cannot be spawned or its pipes are unavailable.
    pub fn spawn_with_handler(
        command: &str,
        args: &[String],
        handler: Option<Arc<dyn SamplingHandler>>,
    ) -> Result<Self, McpError> {
        Self::spawn_with_handler_env(command, args, &Default::default(), handler)
    }

    /// [`spawn_with_handler`](Self::spawn_with_handler) with extra environment for the child (#842).
    ///
    /// # Errors
    ///
    /// [`McpError::Transport`] if the process cannot be spawned or its pipes are unavailable.
    pub fn spawn_with_handler_env(
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
        handler: Option<Arc<dyn SamplingHandler>>,
    ) -> Result<Self, McpError> {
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
        let (child, stdin, stdout, stderr) = match spawn_child(&runtime, command, args, env) {
            Ok(parts) => parts,
            Err(err) => {
                runtime.shutdown_background();
                return Err(err);
            }
        };

        let pending: Arc<Mutex<Pending>> = Arc::default();
        let (jobs, incoming) = mpsc::unbounded_channel();
        let routed = pending.clone();
        // The reader needs its own sender: a sampling answer is produced by the reader's own task
        // and written back through the one writer, so it is queued exactly like any other frame.
        let writer = jobs.clone();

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
                serve(
                    runtime,
                    child,
                    Wire {
                        inbox: incoming,
                        stdin,
                        stdout,
                        stderr,
                        pending: routed,
                        writer,
                    },
                    handler,
                );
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
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(Child, ChildStdin, ChildStdout, tokio::process::ChildStderr), McpError> {
    // Entering the dedicated runtime is what registers the child (and its signal handling)
    // with *this* runtime rather than with whatever the caller is inside.
    let _entered = runtime.enter();
    // Keep the program name for the error message: the `Command` value below shadows the `&str`
    // parameter and is not `Display`, so `format!("spawn `{program}`: {e}")` is what names it.
    let program = command;
    let mut command = Command::new(program);
    // #385: an MCP server is a child like any other, so the secret-bearing variables the session
    // holds are NOT inherited. Applied before the config's own `env` below, so a credential the
    // operator declared for this server is still set: that value is config, not an inherited
    // leak. One matcher for tool children and MCP children alike (`jack_tools::child_env`), so
    // the two cannot disagree about what a secret is.
    for name in jack_tools::child_env::child_env_scrub_names() {
        command.env_remove(name);
    }
    // #1042: a server is a child too, so it is demoted in the OOM ranking; a server that grows
    // takes the kernel's attention before Jack does. `as_std_mut` because the hook is a
    // between-fork-and-exec function on the STD command tokio wraps, not a tokio setting.
    jack_tools::child_oom::apply_oom_adj(command.as_std_mut());
    command
        .args(args)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // #282: piped, not null — a server that will not start says why here.
        .stderr(Stdio::piped());
    // #363: an MCP server must not hold Jack's controlling terminal. Piped stdio alone does not
    // stop a child opening `/dev/tty` and taking the alternate screen or the line discipline away
    // from the TUI, so start it in its own session (`setsid`). Async-signal-safe, child-only.
    #[cfg(unix)]
    {
        // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command
        .spawn()
        .map_err(|e| McpError::Transport(format!("spawn `{program}`: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| McpError::Transport("child stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| McpError::Transport("child stdout unavailable".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| McpError::Transport("child stderr unavailable".into()))?;
    Ok((child, stdin, stdout, stderr))
}

/// The transport's runtime thread: own the child, read its stdout, and serve write jobs.
///
/// Everything that touches the pipes runs inside `runtime.block_on`, so the I/O driver that
/// serves them is this runtime — never a caller's turn.
///
/// # The inbound side (#561)
///
/// The reader classifies each frame rather than assuming it is a response:
///
/// - **no `method`** → a response to one of our requests; route it to the waiting `oneshot`. An
///   unknown id is dropped (it is a response to a request we already abandoned).
/// - **`method` + `id`** → a **request from the server**. `sampling/createMessage` is dispatched to
///   the handler on a task of its own and answered through the same `jobs` writer; every other
///   method answers `-32601` so a server asking for `roots/list` or `elicitation/create` learns
///   Jack does not serve it instead of waiting forever.
/// - **`method`, no `id`** → a notification; ignored (the other §7 cases stay unestablished).
///
/// Dispatch is a separate task on **this** runtime, not inline in the loop: a model call takes
/// seconds, and the same connection must keep correlating the tool-call responses that are in
/// flight while the server waits on its sampling answer.
/// The five handles that make up one transport's wire, grouped so [`serve`] takes them as one
/// argument rather than five adjacent ones (#561).
///
/// They always travel together and are meaningless apart: the receiver of queued writes, the two
/// pipes, the response correlator every writer must be able to fill, and the sender the reader
/// uses to queue its own frames. Passing them bundled also documents the invariant that there is
/// **one** writer for this transport — `writer` is a cloned handle to the sender `inbox` is drained from.
struct Wire {
    /// Writes queued by this transport's callers, drained on the runtime in `serve`.
    inbox: mpsc::UnboundedReceiver<Job>,
    /// The child's stdin, written under an async lock by the single writer loop.
    stdin: ChildStdin,
    /// The child's stdout, read by the reader task.
    stdout: ChildStdout,
    /// In-flight requests, keyed by id, completed by the reader when their response arrives.
    pending: Arc<Mutex<Pending>>,
    /// A sender for the same queue `inbox` drains, held by the reader so a sampling answer is
    /// written through the one writer instead of racing a second one onto the pipe.
    writer: mpsc::UnboundedSender<Job>,
    /// The child's stderr, drained into `pending.stderr` so a start failure can name its cause.
    stderr: tokio::process::ChildStderr,
}

fn serve(
    runtime: tokio::runtime::Runtime,
    child: Child,
    wire: Wire,
    handler: Option<Arc<dyn SamplingHandler>>,
) {
    let Wire {
        mut inbox,
        stdin,
        stdout,
        pending,
        writer,
        stderr,
    } = wire;
    runtime.block_on(async move {
        // #911: the child must be REAPED, not merely held. Binding it to a `_child` kept the
        // handle alive but never waited, so a server that exited left `<defunct>` in the tree for
        // the transport's whole life; a session that relaunched a browser MCP accumulated them.
        // Waiting here reaps the moment the process exits, and does not shorten the transport:
        // only the pipes bind its life, which is why the loop below is keyed on stdin, not on this.
        //
        // `stdin` was already taken out of the child at spawn, so `wait` dropping it cannot close
        // the pipe the writer still owns. The reader task only watches stdout and never waits, so
        // the two cannot race for the exit status.
        let mut child = child;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });

        // #282: drain stderr for the transport's whole life. Last-wins into a bounded tail, so a
        // server that will not start leaves its reason where a failing call can quote it. Reading
        // it is also what keeps a chatty child from filling the pipe and blocking on write.
        let said = pending.clone();
        let drained = pending.lock().unwrap().settled.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut held = said.lock().unwrap();
                if held.stderr.len() + line.len() + 1 > STDERR_TAIL {
                    let keep = STDERR_TAIL.saturating_sub(line.len() + 1);
                    let cut = held.stderr.len().saturating_sub(keep);
                    let at = held
                        .stderr
                        .char_indices()
                        .map(|(i, _)| i)
                        .find(|i| *i >= cut)
                        .unwrap_or(held.stderr.len());
                    held.stderr.drain(..at);
                }
                if !held.stderr.is_empty() {
                    held.stderr.push('\n');
                }
                held.stderr.push_str(&line);
            }
            // EOF, closed pipe or read error — the child has nothing further to say. Flag it FIRST
            // under the same lock, so a waiter that re-checks after the notify cannot miss it, then
            // wake whoever is waiting to quote it.
            said.lock().unwrap().drained = true;
            drained.notify_waiters();
        });

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue; // a non-JSON line is ignored, not fatal
                };
                let id = frame.get("id");
                match (frame.get("method").and_then(Value::as_str), id) {
                    // A request FROM the server (#561).
                    (Some(method), Some(id)) => {
                        let id = id.clone();
                        let method = method.to_string();
                        let params = frame.get("params").cloned().unwrap_or(Value::Null);
                        let writer = writer.clone();
                        let handler = handler.clone();
                        tokio::spawn(async move {
                            let reply = answer_request(&method, params, handler).await;
                            let body = match reply {
                                Reply::Ok(result) => json!({ "result": result }),
                                Reply::Err(error) => json!({ "error": error }),
                            };
                            let mut object = serde_json::Map::new();
                            object.insert("jsonrpc".into(), Value::String("2.0".into()));
                            object.insert("id".into(), id);
                            for (k, v) in body.as_object().cloned().unwrap_or_default() {
                                object.insert(k, v);
                            }
                            let mut line = serde_json::to_string(&Value::Object(object))
                                .unwrap_or_else(|e| {
                                    // An answer that cannot be encoded must still let the server
                                    // stop waiting: say so on the same id.
                                    format!(
                                        "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32603,\"message\":\"encode sampling answer: {e}\"}}}}"
                                    )
                                });
                            line.push('\n');
                            let (done, _waited) = oneshot::channel();
                            let _ = writer.send(Job::Write { line, done });
                        });
                    }
                    // A notification (no id): ignored.
                    (Some(_), None) => {}
                    // A response to one of our requests.
                    (None, Some(id)) => {
                        let Some(id) = id.as_u64() else { continue };
                        if let Some(tx) = pending.lock().unwrap().waiting.remove(&id) {
                            let _ = tx.send(frame);
                        }
                    }
                    // Neither a method nor an id: malformed, not fatal.
                    (None, None) => {}
                }
            }

            // The child's stdout closed: it exited, or the pipe broke. No response can arrive
            // any more, so fail every in-flight waiter NOW instead of letting it sit out the
            // caller's whole `FIRST_CALL_TIMEOUT`. A launch whose child died in milliseconds
            // must read as "it exited", not as "a cold `npx` install is still running" — that
            // misdiagnosis sent the reader after the network for a process that was already
            // gone (#309). Dropping the senders is what turns `rx.await` in `request` into an
            // immediate `RecvError`, which surfaces as "server closed before responding".
            //
            // `closed` is set under the same lock, so a caller that registers a moment later
            // cannot slip past this clear and wait out the timeout for a reply nobody can send.
            let mut held = pending.lock().unwrap();
            held.closed = true;
            held.waiting.clear();
        });

        let stdin = AsyncMutex::new(stdin);
        while let Some(job) = inbox.recv().await {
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

/// The framed outcome of answering one server→client request (#561).
///
/// Kept as a two-armed type rather than a bare `Value` so the caller builds a **correct** JSON-RPC
/// frame: a success populates `result`, a failure populates `error`, and neither can be mistaken
/// for the other.
enum Reply {
    /// A successful answer: the `result` payload.
    Ok(Value),
    /// A failure: the `error` object (`code` + `message`).
    Err(Value),
}

/// Answer one server→client request (#561).
///
/// `sampling/createMessage` is the only method Jack serves. Everything else answers JSON-RPC
/// `-32601`, so a server that asks for `roots/list` or `elicitation/create` learns Jack does not
/// serve it instead of waiting forever on a request nobody will answer.
///
/// The handler is **synchronous** (a model call is blocking work) and is run on tokio's blocking
/// pool, so the reader task and the response correlator keep running while the model answers.
async fn answer_request(
    method: &str,
    params: Value,
    handler: Option<Arc<dyn SamplingHandler>>,
) -> Reply {
    if method != crate::sampling::SAMPLING_METHOD {
        return Reply::Err(json!({
            "code": -32601,
            "message": format!(
                "jack does not serve `{method}`; it answers only `{}`",
                crate::sampling::SAMPLING_METHOD
            ),
        }));
    }
    let Some(handler) = handler else {
        return Reply::Err(
            SamplingError::Refused(
                "this transport was started without a sampling handler, so no model is available \
                 to answer"
                    .into(),
            )
            .to_rpc_error(),
        );
    };
    let request = match SamplingRequest::parse(&params) {
        Ok(request) => request,
        Err(why) => return Reply::Err(SamplingError::Refused(why).to_rpc_error()),
    };
    let answered = tokio::task::spawn_blocking(move || handler.sample(request)).await;
    match answered {
        Ok(Ok(result)) => Reply::Ok(result_frame(&result)),
        Ok(Err(err)) => Reply::Err(err.to_rpc_error()),
        // The blocking task panicked (a bug in the handler, not in the request). Say so on the
        // server's id rather than leaving it waiting.
        Err(join) => Reply::Err(
            SamplingError::Failed(format!("the sampling handler panicked: {join}")).to_rpc_error(),
        ),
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
        // One lock scope, so the guard is released before any await below: it is a std mutex and
        // holding it across `stderr_settled` would both deadlock and make this future `!Send`.
        let closed = {
            let mut held = self.pending.lock().unwrap();
            if held.closed {
                true
            } else {
                held.waiting.insert(id, tx);
                false
            }
        };
        // The child is already gone, so this frame can be neither delivered nor answered.
        // Returning now is the difference between a named failure and a full-timeout wait.
        if closed {
            let said = stderr_settled(&self.pending).await;
            return Err(closed_error(&said));
        }
        // A failed write is the OTHER way a dead child surfaces, and it usually wins the race: the
        // pipe breaks before the read loop has drained stderr and closed the correlator. The child's
        // own reason is attached here too, or the operator is left with "Broken pipe" — true, and
        // useless — for exactly the case #282 is about.
        if let Err(err) = self
            .write_frame(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await
        {
            // Wait for the drain rather than reading the tail now: on a fast child the EPIPE beats
            // the drain, and quoting the empty tail here is exactly the failure that remained.
            let said = stderr_settled(&self.pending).await;
            return Err(with_reason(err, &said));
        }
        let frame = match rx.await {
            Ok(frame) => frame,
            Err(_) => {
                let said = stderr_settled(&self.pending).await;
                return Err(closed_error(&said));
            }
        };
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A child that exits at once must fail the request **immediately**, not hold it for the
    /// caller's whole `FIRST_CALL_TIMEOUT` (#309).
    ///
    /// The regression this pins: a launch whose process dies in milliseconds used to hang until
    /// the 300 s timeout expired and then report a cold `npx` install, sending the reader after
    /// the network for a process that was already gone.
    ///
    /// `sh -c exit 0` closes stdout without ever answering, which is the exact shape of the real
    /// failure (`@latest` exits 1). The 30 s budget is far above the work involved — a passing run
    /// fails in milliseconds — and far below the 300 s the bug would burn, so this is a genuine
    /// assertion rather than a race against a slow machine.
    #[tokio::test]
    async fn a_child_that_exits_at_once_fails_the_request_instead_of_hanging() {
        let transport = StdioTransport::spawn("sh", &["-c".to_string(), "exit 0".to_string()])
            .expect("spawn sh");
        let answered = tokio::time::timeout(
            Duration::from_secs(30),
            transport.request("initialize", json!({})),
        )
        .await;
        let result = answered.expect(
            "the request outlived the child: a dead server must fail fast, not sit out \
             FIRST_CALL_TIMEOUT",
        );
        assert!(
            result.is_err(),
            "a child that exited without answering must report an error, got {result:?}"
        );
    }

    /// #282: when a server exits without answering, the failure must carry the server's OWN reason.
    ///
    /// The reported case: a user-wide plugin whose MCP needs the project's docker stack root exits
    /// with "no stack root … run decepticon onboard" on stderr. Discarding that pipe left the
    /// operator with a bare "transport error" they could not act on, in every session. The child
    /// here says the same thing on stderr and dies, and the error must quote it.
    #[tokio::test]
    async fn a_child_that_exits_before_answering_reports_its_own_stderr_reason() {
        let transport = StdioTransport::spawn(
            "sh",
            &[
                "-c".to_string(),
                "echo 'no stack root here — run decepticon onboard' >&2; exit 1".to_string(),
            ],
        )
        .expect("spawn sh");
        let answered = tokio::time::timeout(
            Duration::from_secs(30),
            transport.request("initialize", json!({})),
        )
        .await
        .expect("the request outlived the child");
        let err = answered.expect_err("a child that never answered must fail the request");
        let said = err.to_string();
        assert!(
            said.contains("no stack root"),
            "the child's own stderr reason must reach the caller, got: {said}"
        );
        assert!(
            said.contains("decepticon onboard"),
            "the fix hint in the child's message must survive too, got: {said}"
        );
    }

    /// #282: the reason is CAPPED, so a server that dumps a config blob cannot flood the transcript.
    /// The cut is on a char boundary — a multi-byte character split at 300 would panic on the slice.
    #[test]
    fn an_endless_reason_is_capped_on_a_char_boundary() {
        // `é` is two bytes, so 400 of them put a boundary mid-char at every odd offset.
        let long = "é".repeat(400);
        let reason = reason_of(&long).expect("a line is a reason");
        assert!(
            reason.chars().count() <= REASON_CAP + 1,
            "capped to ~{REASON_CAP} chars, got {}",
            reason.chars().count()
        );
        assert!(
            reason.ends_with('…'),
            "a cut reason is marked, got: {reason}"
        );
        assert!(!reason.contains('\u{FFFD}'), "no char was split: {reason}");
    }

    /// #282: the reason is REDACTED before it reaches the caller — a start failure is exactly where
    /// a server prints the environment it could not resolve, keys included.
    #[test]
    fn a_token_in_the_reason_is_redacted() {
        let said = "starting with GITLAB_TOKEN=glpat-abcdefghij0123456789 failed";
        let reason = reason_of(said).expect("a line is a reason");
        assert!(
            !reason.contains("glpat-abcdefghij0123456789"),
            "the token must not survive, got: {reason}"
        );
        assert!(
            reason.contains("starting with"),
            "the surrounding words stay, got: {reason}"
        );
    }

    /// #282 control: a blank tail after the cause does not erase the reason, and a child that said
    /// only whitespace has none at all.
    #[test]
    fn the_last_non_empty_line_wins_and_whitespace_alone_is_no_reason() {
        assert_eq!(
            reason_of("the real cause\n\n   \n").as_deref(),
            Some("the real cause")
        );
        assert_eq!(reason_of("  \n\t\n"), None);
    }

    /// #282: a child that says NOTHING on stderr gains no empty reason suffix.
    ///
    /// Two wordings are legitimate here and which one wins is a race the test must not depend on:
    /// the request either observes the closed child ("server closed before responding") or loses to
    /// the write that hits the broken pipe ("write frame: Broken pipe"). The assertion is therefore
    /// the property the change is about — a transport error whose sentence has no dangling colon and
    /// no reason attached.
    #[tokio::test]
    async fn a_silent_child_does_not_gain_an_empty_reason_suffix() {
        let transport = StdioTransport::spawn("sh", &["-c".to_string(), "exit 0".to_string()])
            .expect("spawn sh");
        let answered = tokio::time::timeout(
            Duration::from_secs(30),
            transport.request("initialize", json!({})),
        )
        .await
        .expect("the request outlived the child");
        let err = answered.expect_err("a child that never answered must fail the request");
        let said = err.to_string();
        assert!(
            said.contains("mcp transport error: "),
            "a silent child must still read as a transport error, got: {said}"
        );
        assert!(
            said.starts_with("mcp transport error: server closed before responding")
                || said.starts_with("mcp transport error: write frame:"),
            "the failure must be one of the two real wordings, got: {said}"
        );
        assert!(
            !said.trim_end().ends_with(':'),
            "a silent child must not leave a dangling separator, got: {said}"
        );
    }

    /// #385: an MCP server is a child like any other — the session's secret-bearing variables are
    /// NOT inherited, while a value the server's OWN config `env` sets is still present.
    ///
    /// The same name is used on both sides on purpose: the inherited `JACK_API_KEY` must lose to
    /// nothing (absent or replaced), and the config-declared one must be the value the child sees.
    /// That distinguishes "scrubbed the inherited environment" from "scrubbed the config env too".
    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_inherits_no_secret_but_keeps_its_own_config_env() {
        let dir = std::env::temp_dir().join(format!("jack-385-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("env.txt");
        std::env::set_var("JACK_API_KEY", "inherited-secret-value");
        std::env::set_var("SAGE_AGENT_KEY", "sage-secret-value");
        std::env::remove_var("JACK_CHILD_ENV_ALLOW");

        let mut env = std::collections::BTreeMap::new();
        env.insert(
            "MCP_CONFIG_API_KEY".to_string(),
            "config-api-key-value".to_string(),
        );
        env.insert("JACK_API_KEY".to_string(), "config-jack-key".to_string());

        let script = format!("env > '{}'; exit 0", out.display());
        let transport = StdioTransport::spawn_with_env("sh", &["-c".to_string(), script], &env)
            .expect("spawn sh");
        let _ = tokio::time::timeout(
            Duration::from_secs(30),
            transport.request("initialize", json!({})),
        )
        .await;

        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let content = loop {
            if let Ok(text) = std::fs::read_to_string(&out) {
                if !text.is_empty() {
                    break text;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the server never wrote its environment to {}",
                out.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        assert!(
            !content.contains("SAGE_AGENT_KEY"),
            "an inherited secret reached the MCP server:\n{content}"
        );
        assert!(
            !content.contains("inherited-secret-value"),
            "the inherited value reached the MCP server:\n{content}"
        );
        assert!(
            content.contains("JACK_API_KEY=config-jack-key"),
            "the server's own config env must survive the scrub:\n{content}"
        );
        assert!(
            content.contains("MCP_CONFIG_API_KEY=config-api-key-value"),
            "the server's own config env must survive the scrub:\n{content}"
        );

        std::env::remove_var("JACK_API_KEY");
        std::env::remove_var("SAGE_AGENT_KEY");
    }

    /// #385: the shared matcher, exercised through the MCP path: a `HERDR_*` auth secret is
    /// stripped too, not just the `JACK_*`/`*_API_KEY` shapes.
    #[test]
    fn the_child_env_scrub_names_the_inherited_secrets_and_not_a_config_value() {
        std::env::set_var("HERDR_AUTH_TOKEN", "herdr-secret");
        let names = jack_tools::child_env::child_env_scrub_names();
        std::env::remove_var("HERDR_AUTH_TOKEN");
        assert!(
            names.iter().any(|n| n == "HERDR_AUTH_TOKEN"),
            "the herdr auth secret must be in the scrub list: {names:?}"
        );
        assert!(jack_tools::child_env::is_secret_bearing("JACK_API_KEY"));
    }

    /// Pids of this process's own children that are `<defunct>` (state `Z`), read from `/proc`.
    ///
    /// `comm` is parenthesised and may itself contain spaces and parens, so the split is on the
    /// LAST `)` — a `split_whitespace` over the whole line mis-parses any child named with one.
    #[cfg(unix)]
    fn defunct_children_of_self() -> Vec<u32> {
        let me = std::process::id();
        let mut found = Vec::new();
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return found;
        };
        for entry in dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(close) = stat.rfind(')') else {
                continue;
            };
            let mut rest = stat[close + 1..].split_whitespace();
            let (Some(state), Some(ppid)) = (rest.next(), rest.next()) else {
                continue;
            };
            if state == "Z" && ppid.parse::<u32>() == Ok(me) {
                found.push(pid);
            }
        }
        found
    }

    /// **The #911 acceptance.** A server that exits must be REAPED, not left `<defunct>`.
    ///
    /// The report: a session up about nine hours carried `[Xvfb] <defunct>` and `[npm exec ...]
    /// <defunct>` beside the live replacements, from an MCP server relaunched earlier. `serve` held
    /// the child and never waited, so the pid stayed defunct until the transport was dropped — and
    /// a session that relaunches servers accumulates them.
    ///
    /// Asserting on `/proc` rather than on the handle is deliberate: it is the process tree the
    /// operator sees, and it is what the issue asks for. The request first proves the child has
    /// actually EXITED (otherwise an empty scan would pass vacuously), then the loop gives the
    /// reaper task its grace.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_exited_child_is_reaped_instead_of_left_defunct() {
        let transport = StdioTransport::spawn("sh", &["-c".to_string(), "exit 0".to_string()])
            .expect("spawn sh");
        // The child exits without answering, which is the signal it is gone (the #309 shape).
        let _ = tokio::time::timeout(
            Duration::from_secs(30),
            transport.request("initialize", json!({})),
        )
        .await
        .expect("the child exited promptly");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let defunct = defunct_children_of_self();
            if defunct.is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the exited child was never reaped — still defunct: {defunct:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}
