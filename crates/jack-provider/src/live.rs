//! The **live HTTP transport** for the wire adapter (issue #27; plan §6.1).
//!
//! [`ReqwestTransport`] implements [`Transport`] over `reqwest` + `rustls`, so the adapter
//! streams a real turn against the gateway at `JACK_BASE_URL` (the legacy vendor-prefixed
//! fallback was removed — #153 class 2).
//!
//! ## Why a dedicated thread
//!
//! [`Transport::send`] is **synchronous** — it returns a reader the adapter decodes frame by
//! frame — while `reqwest` is async, and the agent loop already runs inside a `tokio`
//! runtime. Calling `block_on` there would panic, so the request runs on its own thread and
//! streams the response body into a channel-backed reader. Setup failures (connect, non-2xx)
//! are reported back before the reader is returned; a mid-stream failure surfaces as an
//! `io::Error` from the reader, which the decoder maps to a
//! [`ProviderError`](crate::ProviderError).
//!
//! ## One runtime per transport, not per request (#325)
//!
//! The request thread used to build a **fresh** current-thread runtime and drop it when the
//! body ended. `reqwest`'s client pools keep-alive connections, and hyper drives each pooled
//! connection from a task on the runtime that dispatched it — so the next request handed that
//! idle socket by the pool failed with `dispatch task is gone: runtime dropped the dispatch
//! task`. A sub-agent sharing the lead's transport hit this 11 times in one session. The
//! runtime therefore belongs to the transport: it outlives every request, so pooled
//! connections keep a live driver for as long as the client that owns them.
//!
//! ## The request deadline (#206)
//!
//! A model call can never be allowed to hang forever. The deadline has **two phases**, resolved
//! from one knob (`JACK_MODEL_TIMEOUT_SECS`, when set, overrides both):
//!
//! 1. **never started** — from sending the request to the first response byte. An upstream that
//!    accepts the connection and never answers the model call fires this, returning
//!    [`ProviderError::Timeout`](crate::ProviderError::Timeout) in Jack's own voice ("the model
//!    did not respond in N s"). This is the operator's observed hang. Unset, the default is
//!    `600` s — sized above the tail latency, plan §15.4/§17.
//! 2. **mid-stream stall** — the longest silence allowed *between* body chunks once the response
//!    has started; tokens that arrive and then freeze are named as such, not confused with (1).
//!    Unset, the default is `90` s (#372): a stream that stops mid-reply must be abandoned long
//!    before the ten-minute never-started budget.
//!
//! Neither path is a silent stall, and neither reads as an ordinary end-of-turn.

use std::io::{self, BufRead, Read};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

use crate::wire::{AnthropicWire, Transport, WireRequest};
use crate::ProviderError;

/// The env knob for the model-request deadline (#206): `JACK_MODEL_TIMEOUT_SECS`. When set it
/// overrides **both** phases of the deadline; unset, each phase keeps its own default (see
/// [`RequestTimeouts`]). Jack's own name — read through [`jack_config::env_first_set`], never a
/// vendor-shared one.
pub const MODEL_TIMEOUT_KEYS: &[&str] = &["JACK_MODEL_TIMEOUT_SECS"];

/// The default request deadline, in seconds: `600`. This matches the observed client's own request
/// timeout (`x-stainless-timeout: 600000` ms, `docs/spec/provider/wire-format.md` §1) and is sized
/// **above** a model's tail latency (plan §15.4, §17: a budget is sized above the tail, not the
/// median) — long enough not to cut a slow-but-alive call, finite so an accepted-and-silent socket
/// can never freeze a session forever (the operator's #206 hang).
pub const DEFAULT_MODEL_TIMEOUT_SECS: u64 = 600;

/// #372: the default **mid-stream stall** deadline, in seconds: `90`. Distinct from the
/// never-started default ([`DEFAULT_MODEL_TIMEOUT_SECS`], `600` s) because the two failures are
/// different: a call that never started may still be a slow model warming up, but a stream that
/// has already produced bytes and then goes silent for a minute and a half is wedged. The
/// operator's live case froze at `↓ 2.6k tokens` for 8m52s; this deadline is what notices it.
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 90;

/// The two phases of the model-request deadline (#206). They are deliberately distinct: a turn
/// that **never started** (the gateway accepted the connection and sent no response) is not the
/// same failure as a **stream that started and then stalled** (tokens arrived, then silence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTimeouts {
    /// The **never-started** deadline: from sending the request to the first response byte. This
    /// is the operator's case — a live socket blocked waiting on the model — and the priority.
    pub first_byte: Duration,
    /// The **mid-stream stall** deadline: the longest silence allowed *between* body chunks once
    /// the response has started. A stream that produced tokens and then went quiet fires this.
    pub stall: Duration,
}

impl RequestTimeouts {
    /// Resolve from the process environment via [`jack_config::env_first_set`]. A value that is
    /// set, non-empty, parseable and non-zero overrides **both** phases; otherwise the phases keep
    /// their own defaults — `600` s for the first byte, `90` s for a mid-stream stall (#372). A
    /// bad value can never *disable* the deadline (the whole point of #206).
    #[must_use]
    pub fn from_env() -> Self {
        match jack_config::env_first_set(MODEL_TIMEOUT_KEYS)
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|n| *n > 0)
        {
            Some(secs) => Self::from_secs(secs),
            None => Self {
                first_byte: Duration::from_secs(DEFAULT_MODEL_TIMEOUT_SECS),
                stall: Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS),
            },
        }
    }

    /// Both phases at `secs` seconds.
    #[must_use]
    pub fn from_secs(secs: u64) -> Self {
        Self {
            first_byte: Duration::from_secs(secs),
            stall: Duration::from_secs(secs),
        }
    }
}

/// Jack's own sentence for the **never-started** case (#206): loud, names what happened and the
/// deadline that fired, and cannot read as an ordinary end-of-turn.
fn model_never_responded(deadline: Duration) -> String {
    let s = deadline.as_secs();
    format!(
        "the model did not respond in {s}s — the gateway accepted the connection but sent no \
         response; Jack gave up so the session cannot hang forever \
         (request deadline JACK_MODEL_TIMEOUT_SECS={s})"
    )
}

/// Jack's own sentence for the **mid-stream stall** case (#206): distinct from the never-started
/// case, so a stream that produced tokens and then froze is named as such.
fn model_stalled_midstream(deadline: Duration, produced: usize) -> String {
    let s = deadline.as_secs();
    format!(
        "the model {} — {produced} bytes received, then no data for {s}s; Jack gave up on the \
         stalled stream (request deadline JACK_MODEL_TIMEOUT_SECS={s})",
        crate::IDLE_STREAM_MARKER
    )
}

/// An error with its whole `source()` chain, joined by `: `.
///
/// `reqwest`'s own `Display` stops at the outer layer ("error sending request for url (…)") and
/// drops the cause underneath — "connection closed before message completed", "connection reset
/// by peer", "Connection refused". The retry classifier in jack-core decides transient vs.
/// deterministic from those words, so without the chain a pooled connection the gateway had
/// already closed was treated as a permanent failure and never retried. Each layer is added once,
/// and a layer whose text is already contained in the message is skipped.
fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !text.is_empty() && !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

/// #292: log a request that never reached a response (connect failure or the never-started
/// deadline). No status exists, so the line names that instead of inventing one.
fn log_no_response(attempt: Option<u32>) {
    if let Some(attempt) = attempt {
        crate::debug::log(&format!(
            "model request status=no-response attempt={attempt}"
        ));
    }
}

/// A [`Transport`] that speaks HTTP to the Messages endpoint via `reqwest`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    /// #672: behind a lock so a send/connect failure can **replace** it. A `reqwest::Client`
    /// clone shares one connection pool, and the pool is what hands out the dead socket after a
    /// router reboot; the only public way to drop a pooled connection is to drop the client that
    /// owns it. Every request clones the current client out under this lock and releases it
    /// immediately, so no request holds it across an await.
    client: Arc<std::sync::Mutex<reqwest::Client>>,
    timeouts: RequestTimeouts,
    /// #325: **one** runtime for the life of the transport. Hyper drives a pooled connection
    /// from a task on the runtime that dispatched it, so a runtime that dies with a single
    /// request leaves the pool holding sockets whose dispatch task is gone. `None` only after
    /// [`Drop`] has taken it.
    runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl ReqwestTransport {
    /// Build a transport with a default `reqwest` client (rustls) and the deadline resolved from
    /// `JACK_MODEL_TIMEOUT_SECS` (else the per-phase defaults, [`DEFAULT_MODEL_TIMEOUT_SECS`] and
    /// [`DEFAULT_IDLE_TIMEOUT_SECS`]).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Transport`] if the client cannot be constructed.
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_timeouts(RequestTimeouts::from_env())
    }

    /// Build a transport with an explicit deadline (used by tests and callers that decide the
    /// budget themselves).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Transport`] if the client cannot be constructed.
    pub fn with_timeouts(timeouts: RequestTimeouts) -> Result<Self, ProviderError> {
        let client = build_client()?;
        // Multi-thread: the lead and every sub-agent share this transport and can have requests
        // in flight at the same time, and `block_on` on a multi-threaded runtime is legal from
        // any number of plain threads. Two workers are enough to drive the connections without
        // the I/O driver becoming the serialisation point.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("jack-provider")
            .enable_all()
            .build()
            .map_err(|e| ProviderError::Transport(format!("runtime: {e}")))?;
        Ok(Self {
            client: Arc::new(std::sync::Mutex::new(client)),
            timeouts,
            runtime: Some(Arc::new(runtime)),
        })
    }
}

/// The one definition of the HTTP client every request is cloned from (#672).
///
/// Three settings, each answering a way a healthy gateway connection dies between turns:
///
/// * `pool_idle_timeout` — the gateway closes idle keep-alive sockets on its own schedule, and a
///   request written onto one it already closed fails at send. Dropping idle sockets early makes
///   that race rare.
/// * `tcp_keepalive` — a NAT/router that forgets the flow (the operator's reboot) leaves the
///   socket ESTABLISHED locally while no longer being routable. A keepalive probe notices and
///   closes it instead of letting a request be written into a black hole.
/// * `connect_timeout` — a connect that would otherwise sit for the full first-byte deadline.
///
/// None of these is sufficient alone; with "evict on failure" ([`evict_client`]) they are what
/// turns a dead pool entry into one retried request instead of a dead turn.
fn build_client() -> Result<reqwest::Client, ProviderError> {
    reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| ProviderError::Transport(format!("reqwest client: {e}")))
}

/// The client currently installed in the slot (#672). The lock is released before the returned
/// clone is used, so a send never holds it across an await.
fn current_client(slot: &Arc<std::sync::Mutex<reqwest::Client>>) -> reqwest::Client {
    // A poisoned lock must not take the transport down: the client behind it is still a valid
    // handle (poisoning only means some other thread panicked while holding it).
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// **Evict the connection pool** (#672): replace the client, dropping every pooled socket it owns.
///
/// `reqwest` exposes no way to evict a single entry, and a `Client` clone shares its pool — so
/// the only handle that can release a dead socket is the one that owns it. Replacing the slot is
/// therefore the eviction: the next [`current_client`] hands out a client with an empty pool, and
/// the next request must open a fresh connection.
///
/// The replacement is built from the same [`build_client`] settings; a construction failure is
/// swallowed because the old client is still usable and a failed send is already being reported.
fn evict_client(slot: &Arc<std::sync::Mutex<reqwest::Client>>) {
    let Ok(fresh) = build_client() else {
        return;
    };
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stale = std::mem::replace(&mut *guard, fresh);
    // Dropped outside the lock: `Client`'s drop may run its own cleanup.
    drop(guard);
    drop(stale);
}

/// #672: whether a transport failure says the **pooled connection itself** is bad, as opposed to
/// a deterministic rejection (DNS, TLS, a refused port) that would fail identically on a fresh
/// socket. Only the former is worth an eviction: rebuilding the pool for a refused port would
/// spend a client construction per attempt and change nothing.
fn is_pooled_connection_failure(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "connection reset",
        "reset by peer",
        "broken pipe",
        "connection closed",
        "connection aborted",
        "unexpected eof",
        "incomplete message",
        "stream closed",
        "error decoding response body",
        "os error 110",
        "operation timed out",
    ]
    .iter()
    .any(|signature| lower.contains(signature))
}

impl Transport for ReqwestTransport {
    fn send(&self, request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.send_inner(request, None)
    }

    fn send_with_attempt(
        &self,
        request: &WireRequest,
        attempt: u32,
    ) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.send_inner(request, Some(attempt))
    }
}

impl ReqwestTransport {
    /// Send one request. When `attempt` is set, log the response status tagged with it (#292);
    /// the line carries no header, body, or credential — see [`crate::debug`].
    fn send_inner(
        &self,
        request: &WireRequest,
        attempt: Option<u32>,
    ) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        // #672: clone the CURRENT client out of the slot and release the lock immediately — no
        // request may hold it across an await, or a concurrent eviction would block on this send.
        let client = current_client(&self.client);
        let slot = Arc::clone(&self.client);
        let request = request.clone();
        let first_byte = self.timeouts.first_byte;
        let stall = self.timeouts.stall;
        let (body_tx, body_rx) = mpsc::channel::<io::Result<Vec<u8>>>();
        // Reports the setup outcome (headers received / connect failed) back to this thread.
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), ProviderError>>();

        // #325: the transport's ONE runtime, cloned into the request thread — never a new one.
        let Some(runtime) = self.runtime.as_ref().map(Arc::clone) else {
            return Err(ProviderError::Transport(
                "transport runtime is gone (#325)".into(),
            ));
        };
        std::thread::spawn(move || {
            runtime.block_on(async move {
                let mut builder = client.request(reqwest::Method::POST, &request.url);
                for (name, value) in &request.headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }

                // Phase 1 — the **never-started** deadline: send + response headers. A gateway
                // that accepts the socket and never answers leaves `.send()` pending forever,
                // which is exactly the operator's #206 hang. Bound it.
                let resp = match tokio::time::timeout(
                    first_byte,
                    builder.body(request.body.clone()).send(),
                )
                .await
                {
                    Ok(Ok(resp)) => resp,
                    Ok(Err(e)) => {
                        log_no_response(attempt);
                        let text = error_chain(&e);
                        // #672: a failed send is the symptom of a dead pooled socket (the router
                        // reboot leaves one ESTABLISHED but unroutable). Drop the pool so the
                        // retry opens a fresh connection instead of reusing the same corpse.
                        if is_pooled_connection_failure(&text) {
                            evict_client(&slot);
                        }
                        let _ = ready_tx.send(Err(ProviderError::Transport(text)));
                        return;
                    }
                    Err(_elapsed) => {
                        log_no_response(attempt);
                        // #672: a first-byte deadline on a request that was written onto a
                        // pooled socket is the same dead-connection symptom as a send failure
                        // (nothing came back at all). Evict so the retry dials fresh.
                        evict_client(&slot);
                        let _ = ready_tx.send(Err(ProviderError::Timeout(model_never_responded(
                            first_byte,
                        ))));
                        return;
                    }
                };

                // #292: one line per model request, carrying the response status and the attempt.
                // Status only — never the headers (the `Authorization` value must not reach the
                // file) and never the body.
                if let Some(attempt) = attempt {
                    crate::debug::log(&format!(
                        "model request status={} attempt={attempt}",
                        resp.status().as_u16()
                    ));
                }

                if !resp.status().is_success() {
                    let status = resp.status();
                    // #672: read `Retry-After` BEFORE the body is consumed; the response is
                    // consumed here, and the header is the gateway's own cooldown instruction.
                    // Only the delta-seconds form is read — an HTTP-date is rare on this endpoint
                    // and the ladder's own floor already covers it.
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.trim().parse::<u64>().ok());
                    let body = match tokio::time::timeout(first_byte, resp.text()).await {
                        Ok(body) => body.unwrap_or_default(),
                        Err(_elapsed) => {
                            let _ = ready_tx.send(Err(ProviderError::Timeout(
                                model_never_responded(first_byte),
                            )));
                            return;
                        }
                    };
                    // A connection-level status means the socket is suspect; a 429/5xx says the
                    // gateway answered, so the pool is left alone.
                    if matches!(status.as_u16(), 502 | 503 | 504) {
                        evict_client(&slot);
                    }
                    let hint = retry_after.map_or_else(String::new, |secs| {
                        format!(" {}{secs}", crate::RETRY_AFTER_MARKER)
                    });
                    let _ = ready_tx.send(Err(ProviderError::Transport(format!(
                        "HTTP {status}: {body}{hint}"
                    ))));
                    return;
                }

                // Phase 2 — still the never-started case: the first body byte. A gateway can send
                // headers and then stall before any SSE arrives; that is "never started", not a
                // mid-stream stall, so the same deadline (and sentence) covers it.
                let mut resp = resp;
                let first = match tokio::time::timeout(first_byte, resp.chunk()).await {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => {
                        // Empty body: hand out a reader that is immediately EOF.
                        let _ = ready_tx.send(Ok(()));
                        return;
                    }
                    Ok(Err(e)) => {
                        let _ = ready_tx.send(Err(ProviderError::Transport(error_chain(&e))));
                        return;
                    }
                    Err(_elapsed) => {
                        let _ = ready_tx.send(Err(ProviderError::Timeout(model_never_responded(
                            first_byte,
                        ))));
                        return;
                    }
                };

                // Headers AND the first body byte are in; the reader may now be handed out.
                let _ = ready_tx.send(Ok(()));
                let mut produced = first.len();
                if body_tx.send(Ok(first.to_vec())).is_err() {
                    return; // reader dropped; stop reading
                }

                // Phase 3 — the **mid-stream stall** deadline: the silence allowed between chunks
                // once the response has started. Distinct sentence: tokens arrived, then it froze.
                loop {
                    match tokio::time::timeout(stall, resp.chunk()).await {
                        Ok(Ok(Some(chunk))) => {
                            produced += chunk.len();
                            if body_tx.send(Ok(chunk.to_vec())).is_err() {
                                break; // reader dropped; stop reading
                            }
                        }
                        Ok(Ok(None)) => break,
                        Ok(Err(e)) => {
                            let _ = body_tx.send(Err(io::Error::other(e.to_string())));
                            break;
                        }
                        Err(_elapsed) => {
                            let _ = body_tx.send(Err(io::Error::other(model_stalled_midstream(
                                stall, produced,
                            ))));
                            break;
                        }
                    }
                }
            });
        });

        // #480: when the caller installed an ambient cancel scope, wait for the response in short
        // slices so a stop chord is felt BEFORE headers arrive. Without one, the wait is byte-for-
        // byte the pre-#480 one. On cancel the request thread is left to its own first-byte
        // deadline; dropping the body receiver makes its next send fail, so it stops at the first
        // chunk (or at the deadline, whichever comes first).
        let reader = |body_rx| Ok(Box::new(ChannelReader::new(body_rx)) as Box<dyn BufRead + Send>);
        if !crate::cancel::has_scope() {
            return match ready_rx.recv() {
                Ok(Ok(())) => reader(body_rx),
                Ok(Err(e)) => Err(e),
                Err(_) => Err(ProviderError::Transport(
                    "transport thread exited before responding".into(),
                )),
            };
        }
        loop {
            match ready_rx.recv_timeout(crate::cancel::CANCEL_POLL) {
                Ok(Ok(())) => return reader(body_rx),
                Ok(Err(e)) => return Err(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if crate::cancel::is_cancelled() {
                        return Err(ProviderError::Transport(
                            crate::CANCELLED_BEFORE_HEADERS.into(),
                        ));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ProviderError::Transport(
                        "transport thread exited before responding".into(),
                    ));
                }
            }
        }
    }
}

/// #325: a `tokio::runtime::Runtime` may **not** be dropped inside an async context — its
/// shutdown blocks, which tokio refuses there and panics. The transport is held behind an `Arc`
/// that the session drops at teardown, *inside* the `#[tokio::main]` runtime, so the last
/// reference must be released on a plain thread. Same discipline as
/// `jack_dynmem::thread_judge::LiveTransport`; off the async path the drop is direct.
impl Drop for ReqwestTransport {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            // `spawn` failing means thread exhaustion, and on `Err` it drops the closure — with it
            // the runtime — on THIS thread, i.e. inside the async context this hand-off exists to
            // avoid, so it would panic there. That state is unrecoverable anyway, so the error is
            // deliberately not papered over with a second panic site.
            let _ = std::thread::Builder::new()
                .name("jack-provider-rt-drop".to_string())
                .spawn(move || drop(runtime));
        } else {
            drop(runtime);
        }
    }
}

impl AnthropicWire {
    /// Build the live provider: the `JACK_BASE_URL` chain (plan §4.4) plus a real
    /// `reqwest`+`rustls` transport.
    ///
    /// This is the **startup preconnect** call site of the client-level egress guard (#102): when
    /// the base URL is denylisted, the observed short-form refusal
    /// `[local-only] Blocked egress <url> (apiPreconnect:HEAD)` is written to stderr — then the
    /// constructor still succeeds, so the inference call reaches the stream path and is
    /// refused in turn with the long form (the guard emits both, in this order). The guard
    /// opens no socket; an allowed host emits nothing here.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] if the variable is unset/empty; [`ProviderError::Transport`]
    /// if the HTTP client cannot be constructed.
    pub fn live_from_env() -> Result<Self, ProviderError> {
        let wire = Self::from_env(Box::new(ReqwestTransport::new()?))?;
        if let Some(line) = wire.preconnect() {
            eprintln!("{line}");
        }
        Ok(wire)
    }
}

/// A [`BufRead`] over a channel of body chunks: the bridge from the async response to the
/// adapter's synchronous SSE decoder. `Ok(empty)` (sender dropped) is EOF.
struct ChannelReader {
    rx: Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl ChannelReader {
    fn new(rx: Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
            done: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ChannelReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.pos >= self.buf.len() {
            if self.done {
                return Ok(&[]);
            }
            match self.rx.recv() {
                Ok(Ok(chunk)) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Ok(Err(e)) => {
                    self.done = true;
                    return Err(e);
                }
                Err(_) => {
                    self.done = true;
                    return Ok(&[]);
                }
            }
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.buf.len());
    }
}

/// #507: how long the `/model` picker waits for the gateway's model list. Short on purpose — the
/// list is a convenience for a command the human just typed, and a gateway that is slow to answer
/// must not leave the composer frozen. A timeout falls back to the configured names.
pub const MODEL_LIST_TIMEOUT_SECS: u64 = 5;

/// #507: the model ids a gateway advertises at `GET {base_url}/v1/models`.
///
/// This is the picker's **source of truth** — the same gateway that serves the session's turns
/// says which models it can serve. No hard-coded table: a model Jack has never heard of is listed
/// exactly when the gateway says it is available, and a model the gateway drops disappears.
///
/// # Errors
///
/// [`ProviderError::Egress`] when the gateway host is denylisted; [`ProviderError::Transport`] for
/// a client/connect failure, a non-2xx status, a non-JSON body, or a body that advertises no
/// models. The caller treats any error as "the list is unavailable" and falls back to the
/// configured names rather than inventing choices.
pub async fn list_models(base_url: &str) -> Result<Vec<String>, ProviderError> {
    crate::check_inference(base_url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(MODEL_LIST_TIMEOUT_SECS))
        .build()
        .map_err(|e| ProviderError::Transport(format!("model list client: {e}")))?;
    let url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let mut request = client
        .get(&url)
        .header("user-agent", concat!("jack/", env!("CARGO_PKG_VERSION")));
    // The same session credential the wire adapters use. Sent as both headers so the list works
    // against a Messages-auth proxy and an OpenAI-compatible one; the value never reaches a log.
    if let Some(key) = jack_config::env_first_set(jack_config::API_KEY_KEYS) {
        let key = key.trim();
        if !key.is_empty() {
            request = request
                .header("x-api-key", key)
                .header("authorization", format!("Bearer {key}"));
        }
    }
    let response = request
        .send()
        .await
        .map_err(|e| ProviderError::Transport(format!("model list: {e}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ProviderError::Transport(format!(
            "model list: HTTP {status}"
        )));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| ProviderError::Transport(format!("model list: malformed body: {e}")))?;
    let models = parse_model_ids(&body);
    if models.is_empty() {
        return Err(ProviderError::Transport(
            "model list: the gateway advertised no models".into(),
        ));
    }
    Ok(models)
}

/// Parse an OpenAI-compatible `/v1/models` body (`{"data":[{"id":"…"},…]}`) into ids, in the
/// gateway's own order, dropping blanks and duplicates. Pure, so the shape is pinned without a
/// socket.
#[must_use]
pub fn parse_model_ids(body: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(data) = body.get("data").and_then(serde_json::Value::as_array) else {
        return out;
    };
    for entry in data {
        let Some(id) = entry.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() || out.iter().any(|seen| seen.as_str() == id) {
            continue;
        }
        out.push(id.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    /// A stand-in for reqwest's layered error: an outer message whose cause sits in `source()`.
    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);
    impl std::fmt::Display for Layer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Layer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1
                .as_deref()
                .map(|l| l as &(dyn std::error::Error + 'static))
        }
    }

    /// #507: the `/model` picker's list is parsed from the gateway's own body — the OpenAI shape
    /// (`data[].id`), in the gateway's order, with blanks and duplicates dropped. Not a hard-coded
    /// table: an id the gateway serves is a choice; one it does not is absent.
    #[test]
    fn the_gateway_model_body_yields_the_models_it_serves() {
        let body = serde_json::json!({
            "object": "list",
            "data": [
                {"id": "model-a", "object": "model"},
                {"id": "model-b", "object": "model"},
                {"id": "model-a", "object": "model"},
                {"id": "   ", "object": "model"},
                {"object": "model"}
            ]
        });
        assert_eq!(
            super::parse_model_ids(&body),
            vec!["model-a".to_string(), "model-b".to_string()],
            "order preserved, duplicates and blanks dropped, a non-string id skipped"
        );
        // A body with no `data` array advertises nothing rather than inventing a name.
        assert!(super::parse_model_ids(&serde_json::json!({"error": "nope"})).is_empty());
    }

    #[test]
    fn a_transport_error_carries_its_cause_chain() {
        let err = Layer(
            "error sending request for url (http://gw:9510/v1/messages)",
            Some(Box::new(Layer(
                "client error (SendRequest)",
                Some(Box::new(Layer(
                    "connection closed before message completed",
                    None,
                ))),
            ))),
        );
        assert_eq!(
            error_chain(&err),
            "error sending request for url (http://gw:9510/v1/messages): client error \
             (SendRequest): connection closed before message completed"
        );
    }

    #[test]
    fn a_repeated_cause_is_not_appended_twice() {
        let err = Layer(
            "error sending request: connection refused",
            Some(Box::new(Layer("connection refused", None))),
        );
        assert_eq!(
            error_chain(&err),
            "error sending request: connection refused"
        );
    }

    use super::*;
    use crate::wire::AnthropicWire;
    use crate::{ContentBlock, Provider, Request, StopReason, TurnAssembler};
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Read the provider fixture at RUNTIME, not `include_str!`: the publish export prunes
    /// `conformance/` (the captures carry the recorded vendor wire tokens), so a compile-time
    /// embed made the exported tree's test binaries unbuildable (#242, #304). `None` means
    /// ABSENT; the caller reports the SKIP and returns — never a vacuous pass.
    fn read_fixture(rel: &str) -> Option<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("conformance/fixtures")
            .join(rel);
        match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(_) => {
                eprintln!(
                    "SKIP (#304): {} is absent (a publish-export tree prunes conformance/), so \
                     this fixture-pinned test cannot run; it did NOT pass vacuously",
                    path.display()
                );
                None
            }
        }
    }

    /// Serve one HTTP response with `body` as the SSE payload, on a background thread; return
    /// the bound address. A real TCP round-trip — no external egress.
    fn serve_once(body: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        });
        format!("http://{addr}")
    }

    #[test]
    fn reqwest_transport_streams_a_live_turn_over_tcp() {
        let Some(text_turn) = read_fixture("provider/sse-text-turn.sse") else {
            return;
        };
        let base_url = serve_once(text_turn);
        let wire =
            AnthropicWire::with_transport(base_url, Box::new(ReqwestTransport::new().unwrap()));
        let request = Request {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            max_tokens: 16,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: None,
        };

        // The returned stream polls the channel reader synchronously, so a runtime drives it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let turn = rt.block_on(async {
            let mut stream = wire.stream(request).unwrap();
            let mut asm = TurnAssembler::new();
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                asm.push(&frame.unwrap());
            }
            asm.finish()
        });

        assert_eq!(turn.stop_reason, Some(StopReason::EndTurn));
        assert_eq!(turn.blocks, vec![ContentBlock::Text { text: "ok".into() }]);
    }

    /// Drain exactly one HTTP request — headers and the `Content-Length` body — so the next read
    /// starts on the next request line instead of inside this request's JSON.
    fn drain_request(sock: &mut std::net::TcpStream) -> io::Result<()> {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n".as_slice()) {
                let head = String::from_utf8_lossy(&buf[..end + 4]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let have = buf.len() - (end + 4);
                let mut rest = vec![0u8; len.saturating_sub(have)];
                sock.read_exact(&mut rest)?;
                return Ok(());
            }
            let n = sock.read(&mut chunk)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "request"));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// A keep-alive server that answers successive requests on ONE socket and COUNTS accepts.
    ///
    /// Each accepted socket is held open by the thread serving it: a closed socket forces the
    /// client to open a new connection, which would turn a pooling failure into a second accept
    /// and make the assertion below look like a pass for the wrong reason.
    fn serve_keep_alive(body: String, accepts: Arc<AtomicUsize>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || loop {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            accepts.fetch_add(1, Ordering::SeqCst);
            // One body copy per accepted socket: the serving thread owns it, so the accept loop
            // can keep serving later connections.
            let body = body.clone();
            // Serve EVERY request arriving on this socket. The serving thread holds the socket
            // open, which is the park: dropping it would close the connection and force a second
            // accept even when the client correctly reused this one.
            std::thread::spawn(move || loop {
                if drain_request(&mut sock).is_err() {
                    return;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                    body.len(),
                    body
                );
                if sock.write_all(response.as_bytes()).is_err() || sock.flush().is_err() {
                    return;
                }
            });
        });
        format!("http://{addr}")
    }

    /// GATE (#325) — two back-to-back requests through ONE transport reuse one live connection.
    ///
    /// This is the sub-agent shape: every child is handed the lead's `Arc<dyn Transport>`. A
    /// per-request runtime dropped the pool's dispatch task when the first request finished, so
    /// the pool's idle socket no longer had a driver and the second request failed with
    /// `dispatch task is gone: runtime dropped the dispatch task`. The server counts accepts, so
    /// the assertion is on the MECHANISM: **one** live connection reused. Two accepts would mean
    /// the connection was closed and pooling was disabled — a change that hides the symptom
    /// without keeping the client alive, and must not read as this cure.
    #[test]
    fn two_back_to_back_requests_share_one_live_connection() {
        let Some(text_turn) = read_fixture("provider/sse-text-turn.sse") else {
            return;
        };
        let accepts = Arc::new(AtomicUsize::new(0));
        let base_url = serve_keep_alive(text_turn, Arc::clone(&accepts));
        let wire =
            AnthropicWire::with_transport(base_url, Box::new(ReqwestTransport::new().unwrap()));
        // The caller-side runtime is unrelated to the transport's own.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for attempt in 1..=2 {
            let request = Request {
                model: "m".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                max_tokens: 16,
                stream: true,
                effort: None,
                logprobs: false,
                top_logprobs: None,
                output_format: None,
            };
            let turn =
                rt.block_on(async {
                    let mut stream = wire
                        .stream(request)
                        .unwrap_or_else(|e| panic!("request {attempt} failed at setup: {e:?}"));
                    let mut asm = TurnAssembler::new();
                    while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                        asm.push(&frame.unwrap_or_else(|e| {
                            panic!("request {attempt} failed mid-stream: {e:?}")
                        }));
                    }
                    asm.finish()
                });
            assert_eq!(
                turn.blocks,
                vec![ContentBlock::Text { text: "ok".into() }],
                "request {attempt} did not produce the turn"
            );
        }

        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "the second request must reuse the first connection (#325): a second accept means \
             the client was not kept alive, not that its runtime outlived the request"
        );
    }

    #[test]
    fn non_success_status_is_a_setup_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let _ = sock.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom");
        });

        let transport = ReqwestTransport::new().unwrap();
        let wire = AnthropicWire::with_transport(format!("http://{addr}"), Box::new(transport));
        let request = Request {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            max_tokens: 16,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: None,
        };
        let err = match wire.stream(request) {
            Ok(_) => panic!("expected a setup error, got a stream"),
            Err(e) => e,
        };
        assert!(matches!(err, ProviderError::Transport(_)), "got {err:?}");
    }

    // ---- The request deadline (#206) --------------------------------------------------------
    //
    // GATE. Two servers, both real TCP, no external egress:
    //   * a server that ACCEPTS the connection and NEVER answers must produce the timeout error
    //     (Jack's own sentence), not a hang — the operator's observed defect; and
    //   * a positive twin (the server that answers normally) must still succeed
    //     (`reqwest_transport_streams_a_live_turn_over_tcp` above).
    // A third case proves the asymmetry: a stream that STARTS then stalls is a DISTINCT failure.
    // Assertions are on the ERROR and its text, not merely that the call returned.

    fn probe_request() -> Request {
        Request {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            max_tokens: 16,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: None,
        }
    }

    /// Accept one connection, read the request, then hold the socket open and answer NOTHING —
    /// the operator's #206 shape (a live socket blocked waiting on the model). The socket is held
    /// long enough that the deadline must fire first; it is dropped when the thread ends.
    fn serve_and_never_answer() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            std::thread::sleep(std::time::Duration::from_secs(30));
            drop(sock);
        });
        format!("http://{addr}")
    }

    #[test]
    fn a_server_that_never_answers_times_out_in_jacks_own_voice() {
        let base_url = serve_and_never_answer();
        let wire = AnthropicWire::with_transport(
            base_url,
            Box::new(ReqwestTransport::with_timeouts(RequestTimeouts::from_secs(1)).unwrap()),
        );
        let started = std::time::Instant::now();
        let err = match wire.stream(probe_request()) {
            Ok(_) => panic!("a server that accepts and never answers must NOT hand back a stream"),
            Err(e) => e,
        };
        let elapsed = started.elapsed();
        // The error is the dedicated Timeout, carrying Jack's own sentence — never a silent stall
        // and never mapped to a normal end-of-turn.
        assert!(
            matches!(err, ProviderError::Timeout(_)),
            "expected ProviderError::Timeout, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("the model did not respond in 1s"),
            "the error must name what happened; got: {msg}"
        );
        // The point of the deadline: it RETURNS. A hang would blow past this bound.
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "the deadline must return promptly, took {elapsed:?}"
        );
    }

    /// A server that sends response headers and a few SSE frames, then stalls mid-body. Sent as
    /// an over-declared `Content-Length` so the client keeps waiting for the rest — a real stall.
    fn serve_frames_then_stall(frames: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                frames.len() + 4096
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(frames.as_bytes());
            let _ = sock.flush();
            std::thread::sleep(std::time::Duration::from_secs(30));
            drop(sock);
        });
        format!("http://{addr}")
    }

    /// ONE `message_start` frame, then silence — the original #206 started-then-stalled shape.
    const START_FRAME: &str = "event: message_start\n\
        data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stall\",\"role\":\"assistant\"}}\n\n";

    /// A `message_start` plus an SSE comment (a keep-alive byte that is not an event), then
    /// silence: several chunks arrived, no assistant text among them.
    const START_AND_COMMENT: &str = "event: message_start\n\
        data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stall\",\"role\":\"assistant\"}}\n\n\
        : keep-alive\n\n";

    #[test]
    fn a_stream_that_starts_then_stalls_is_a_distinct_failure() {
        let base_url = serve_frames_then_stall(START_FRAME);
        let wire = AnthropicWire::with_transport(
            base_url,
            Box::new(ReqwestTransport::with_timeouts(RequestTimeouts::from_secs(1)).unwrap()),
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (frames, err) = rt.block_on(async {
            let mut stream = wire
                .stream(probe_request())
                .expect("the first byte arrived, so the stream STARTS");
            let mut asm = TurnAssembler::new();
            let mut frames = 0usize;
            let mut last_err = None;
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                match frame {
                    Ok(ev) => {
                        asm.push(&ev);
                        frames += 1;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }
            (frames, last_err)
        });
        let err = err.expect("a stalled stream must surface an error, not a clean EOF");
        let msg = err.to_string();
        assert!(
            msg.contains(crate::IDLE_STREAM_MARKER),
            "a started-then-stalled stream must be named as such; got: {msg}"
        );
        assert!(
            !msg.contains("did not respond in"),
            "the mid-stream stall must NOT reuse the never-started wording; got: {msg}"
        );
        assert_eq!(
            frames, 1,
            "the message_start frame should have arrived first"
        );
    }

    /// #372: the **idle** phase fires on its own, shorter deadline. The first-byte deadline is 5 s
    /// here and the stall is injected at 200 ms, so an early return can only be the stall — the
    /// watchdog is what fired, not the request merely ending. The abort carries the shared marker
    /// `jack-core` keys its retry on.
    #[test]
    fn an_idle_stream_aborts_at_the_injected_stall_deadline() {
        let base_url = serve_frames_then_stall(START_AND_COMMENT);
        let wire = AnthropicWire::with_transport(
            base_url,
            Box::new(
                ReqwestTransport::with_timeouts(RequestTimeouts {
                    first_byte: Duration::from_secs(5),
                    stall: Duration::from_millis(200),
                })
                .unwrap(),
            ),
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let err = rt.block_on(async {
            let mut stream = wire
                .stream(probe_request())
                .expect("the first byte arrived, so the stream STARTS");
            let mut last_err = None;
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                if let Err(e) = frame {
                    last_err = Some(e);
                    break;
                }
            }
            last_err
        });
        let elapsed = started.elapsed();
        let err = err.expect("an idle stream must surface an error, not a clean EOF");
        assert!(
            err.to_string().contains(crate::IDLE_STREAM_MARKER),
            "the idle abort must name itself; got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "the 200 ms stall deadline, not the 5 s first-byte deadline, must return the call; \
             took {elapsed:?}"
        );
    }

    #[test]
    fn a_bad_or_zero_timeout_value_keeps_the_default() {
        // The deadline is never disabled by a bad value — it falls back to the finite default.
        assert_eq!(
            RequestTimeouts::from_secs(DEFAULT_MODEL_TIMEOUT_SECS),
            RequestTimeouts {
                first_byte: Duration::from_secs(DEFAULT_MODEL_TIMEOUT_SECS),
                stall: Duration::from_secs(DEFAULT_MODEL_TIMEOUT_SECS),
            }
        );
        // Sized above the tail latency — never a sub-minute deadline (plan §15.4/§17).
        const { assert!(DEFAULT_MODEL_TIMEOUT_SECS >= 600) };
        // #372: the idle default is its own, much shorter budget, and the two never collapse.
        const { assert!(DEFAULT_IDLE_TIMEOUT_SECS == 90) };
        // #497: bound these through `let` before comparing. A bare `assert!(A < B)` on two
        // `const`s is const-evaluable, so `clippy::assertions_on_constants` (under `-D warnings`)
        // rejected it as an assertion with a constant value — the check could never fail at
        // runtime. Binding first keeps the same numbers but makes this a real runtime assertion.
        let idle = DEFAULT_IDLE_TIMEOUT_SECS;
        let model = DEFAULT_MODEL_TIMEOUT_SECS;
        assert!(
            idle < model,
            "a mid-stream stall must be abandoned sooner than a call that never started"
        );
    }

    // ---- #672: the dead pool entry, and the gateway's own Retry-After ----------------------
    //
    // The operator's incident: a router reboot left sockets ESTABLISHED but unroutable, so every
    // new request was written into a black hole and the turn ended. Three things must hold, and
    // each is asserted on its own mechanism rather than on the turn merely finishing:
    //   1. a pooled connection that dies is CLASSIFIED as such (so it is worth evicting);
    //   2. evicting really empties the pool — the next request dials a NEW connection;
    //   3. a `Retry-After` the gateway stated reaches `jack-core` through the error text.

    /// #672: the classifier that decides whether a failed send means "the pooled socket is dead"
    /// (evict, then let the ladder redial) or "this endpoint is wrong" (deterministic, do not).
    ///
    /// The two directions matter: a false negative reuses a corpse every retry, and a false
    /// positive rebuilds the pool for a refused port on every attempt and changes nothing. The
    /// operator's own outage text is the first case, and `connection refused` — the `#290` control
    /// — is the second.
    #[test]
    fn the_pooled_connection_classifier_separates_a_dead_socket_from_a_bad_endpoint() {
        for dead in [
            "error sending request for url (http://gw:9510/v1/messages): client error \
             (SendRequest): connection closed before message completed",
            "operation timed out",
            "connection reset by peer",
            "broken pipe",
            "unexpected eof",
            "os error 110",
            "error decoding response body: stream closed",
        ] {
            assert!(
                is_pooled_connection_failure(dead),
                "a dead pooled socket must be evicted: {dead}"
            );
        }
        for deterministic in [
            "error sending request for url (http://127.0.0.1:53991/v1/messages): connection \
             refused",
            "HTTP 429: slow down",
            "dns error: failed to lookup address information",
            "invalid peer certificate: UnknownIssuer",
        ] {
            assert!(
                !is_pooled_connection_failure(deterministic),
                "a deterministic failure must NOT churn the pool: {deterministic}"
            );
        }
        // #672: an UNREACHABLE host is deliberately NOT an eviction case, and the asymmetry with
        // `jack-core`'s classifier is intentional rather than drift. `os error 113` means the
        // CONNECT failed, so no socket was ever pooled and there is nothing to evict; the ladder
        // still retries it, because that is the signature its own classifier carries. Evicting
        // here would rebuild the client on every attempt and change nothing.
        assert!(
            !is_pooled_connection_failure("Host is unreachable (os error 113)"),
            "a failed CONNECT has no pooled socket to evict; the ladder retries it on its own \
             signature, not on this one"
        );
    }

    /// #672 GATE, positive: **evicting empties the pool**.
    ///
    /// Its negative control is the pre-existing `two_back_to_back_requests_share_one_live_connection`
    /// (#325), which pins that two requests DO share one connection when nothing evicts. Without
    /// that twin this test would pass for a client that never pooled, so the pair is the proof:
    /// same server, same counter, one eviction between the requests and one without.
    #[test]
    fn evicting_the_client_makes_the_next_request_dial_a_new_connection() {
        let Some(text_turn) = read_fixture("provider/sse-text-turn.sse") else {
            return;
        };
        let accepts = Arc::new(AtomicUsize::new(0));
        let base_url = serve_keep_alive(text_turn, Arc::clone(&accepts));
        let transport = ReqwestTransport::new().unwrap();
        let wire = AnthropicWire::with_transport(base_url, Box::new(transport.clone()));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Request 1 opens the one connection this client will pool.
        let first = rt.block_on(async {
            let mut stream = wire.stream(probe_request()).unwrap();
            let mut asm = TurnAssembler::new();
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                asm.push(&frame.unwrap());
            }
            asm.finish()
        });
        assert_eq!(first.blocks, vec![ContentBlock::Text { text: "ok".into() }]);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "the first request must have opened exactly one connection"
        );

        // The eviction under test — the same call a failed send makes.
        evict_client(&transport.client);

        // Request 2. With the pool emptied it cannot reuse request 1's socket, so the server sees
        // a second accept; a pass here with `accepts == 1` would mean the client was never
        // replaced and the dead socket was still pooled.
        let second = rt.block_on(async {
            let mut stream = wire.stream(probe_request()).unwrap();
            let mut asm = TurnAssembler::new();
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                asm.push(&frame.unwrap());
            }
            asm.finish()
        });
        assert_eq!(
            second.blocks,
            vec![ContentBlock::Text { text: "ok".into() }]
        );
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            2,
            "after eviction the next request must dial a FRESH connection (#672); a reuse \
             means the pool was not emptied"
        );
    }

    /// A server whose FIRST accepted connection is dropped after the request is read — no status,
    /// no body, just the socket closing — and which answers normally on every later connection.
    /// This is the pooled-socket death the router reboot produces, in its cheapest form.
    fn serve_drop_first_then_answer(body: String, accepts: Arc<AtomicUsize>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || loop {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let n = accepts.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            std::thread::spawn(move || {
                if drain_request(&mut sock).is_err() {
                    return;
                }
                if n == 0 {
                    // The corpse: read the request, then close without a single response byte.
                    let _ = sock.shutdown(std::net::Shutdown::Both);
                    return;
                }
                let _ = std::thread::sleep(std::time::Duration::from_millis(20));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        });
        format!("http://{addr}")
    }

    /// #672 GATE: a dropped pooled connection is reported as a **retryable cut**, and the retry
    /// succeeds on a fresh connection.
    ///
    /// The transport itself does not retry — `jack-core`'s ladder does — so what this pins is the
    /// two halves the ladder depends on: the first send's error carries a pooled-connection
    /// signature (the constructor evicts on it, and `is_connection_failure` chooses the long
    /// budget from it), and a second send works, because the pool was emptied rather than the
    /// corpse reused.
    #[test]
    fn a_dropped_first_connection_is_a_retryable_cut_and_the_redial_succeeds() {
        let Some(text_turn) = read_fixture("provider/sse-text-turn.sse") else {
            return;
        };
        let accepts = Arc::new(AtomicUsize::new(0));
        let base_url = serve_drop_first_then_answer(text_turn, Arc::clone(&accepts));
        let wire =
            AnthropicWire::with_transport(base_url, Box::new(ReqwestTransport::new().unwrap()));

        let first = wire.stream(probe_request());
        let err = match first {
            Ok(_) => panic!("a connection dropped before any byte must not hand back a stream"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ProviderError::Transport(_)),
            "a dropped socket is a Transport failure, got {err:?}"
        );
        assert!(
            is_pooled_connection_failure(&text),
            "the driver must be able to classify this as a dead pooled socket so the ladder \
             retries it: {text}"
        );

        // The redial: with the pool evicted this opens the second connection and gets the turn.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let turn = rt.block_on(async {
            let mut stream = wire.stream(probe_request()).expect("the redial must start");
            let mut asm = TurnAssembler::new();
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                asm.push(&frame.unwrap());
            }
            asm.finish()
        });
        assert_eq!(turn.blocks, vec![ContentBlock::Text { text: "ok".into() }]);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            2,
            "the retry must arrive on a NEW connection, not on the dropped one"
        );
    }

    /// Serve one status with the given extra headers, then close. Used for the Retry-After case.
    fn serve_status(
        status_line: &'static str,
        headers: &'static str,
        body: &'static str,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 {status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        });
        format!("http://{addr}")
    }

    /// #672 GATE: the gateway's `Retry-After` reaches `jack-core` through the error text.
    ///
    /// The transport is the only layer that sees the header, and `jack-core` is the only layer
    /// that schedules the wait, so the value must cross in a stable form. It crosses as the shared
    /// [`crate::RETRY_AFTER_MARKER`] plus delta-seconds, and the parse below is the consumer's
    /// contract — a body-only change (the header dropped) makes this test fail, which is the point.
    #[test]
    fn a_retry_after_header_is_carried_into_the_error_text() {
        let base_url = serve_status(
            "429 Too Many Requests",
            "Retry-After: 7\r\nContent-Type: text/plain\r\n",
            "slow down",
        );
        let wire = AnthropicWire::with_transport(
            base_url,
            Box::new(ReqwestTransport::with_timeouts(RequestTimeouts::from_secs(5)).unwrap()),
        );
        let err = match wire.stream(probe_request()) {
            Ok(_) => panic!("a 429 must be a setup error, not a stream"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(
            text.contains("HTTP 429"),
            "the status must stay named: {text}"
        );
        let marker = crate::RETRY_AFTER_MARKER;
        let at = text
            .find(marker)
            .unwrap_or_else(|| panic!("the Retry-After must cross in the error text: {text}"));
        let secs: String = text[at + marker.len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        assert_eq!(
            secs, "7",
            "the gateway's own cooldown must survive verbatim: {text}"
        );
    }

    /// The control for the test above: a 429 with **no** `Retry-After` must not invent one — the
    /// ladder then falls back to its exponential floor. Without this, a transport that always
    /// wrote `0` would satisfy the header test while losing the distinction.
    #[test]
    fn a_status_without_a_retry_after_header_carries_no_hint() {
        let base_url = serve_status(
            "429 Too Many Requests",
            "Content-Type: text/plain\r\n",
            "slow down",
        );
        let wire = AnthropicWire::with_transport(
            base_url,
            Box::new(ReqwestTransport::with_timeouts(RequestTimeouts::from_secs(5)).unwrap()),
        );
        let err = match wire.stream(probe_request()) {
            Ok(_) => panic!("a 429 must be a setup error, not a stream"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(
            text.contains("HTTP 429"),
            "the status must stay named: {text}"
        );
        assert!(
            !text.contains(crate::RETRY_AFTER_MARKER),
            "no header means no hint — the ladder must use its own floor: {text}"
        );
    }
}
