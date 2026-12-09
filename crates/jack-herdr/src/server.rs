//! The **AF_UNIX server** — serve `herdr-agent-stream/1` (spec §3–§7; issue #87).
//!
//! Binds a `SOCK_STREAM` socket (mode `0600`), accepts subscribers, and streams the session's
//! messages as seq'd [`AgentFrame`]s. A connection's first frame is the client's **`hello`**
//! (spec §10 — the client writes it immediately; there is no server greeting); the server then
//! sends **`ready`** (its `seq` is the **high-water mark**, §6), replays `seq > from_seq` if asked,
//! and streams new frames live.
//!
//! ## Scope of this slice
//!
//! The **read-only** render path (what herdr-web needs to *render a Jack pane*): `hello` →
//! `ready` → replay → live `frame`s. Client→agent frames beyond `hello` (`say`/`interrupt`/HITL
//! replies) are a follow-up slice — the server does not yet read them.
//!
//! ## Not reproduced (spec §9)
//!
//! The upstream producer is not reproduced (an upstream run served nothing); this is built to
//! herdr-web's spec + captured frames. The HITL timeout and the `error` frame remain spec-only.
//!
//! ## Socket path
//!
//! The path is **producer-internal** (§11) — the client connects to the absolute path advertised in
//! the `stream_sock` pane-metadata token, never a reconstructed one. Callers pass a path; the
//! pane-metadata advertisement (`pane report-metadata`, §2) is a follow-up.

use crate::hub::{frame_seq, Hub};
use crate::{encode, AgentFrame, ClientFrame, PROTO};
use serde_json::Value;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// The producer socket does not exist on this target yet: an explicit refusal, never a silent
/// no-op (#365).
#[cfg(windows)]
fn unsupported() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the herdr producer is an AF_UNIX socket: not available on this platform yet (#365)",
    )
}
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The publish side of the stream: assign `seq`, buffer for replay, fan out to subscribers.
///
/// Cloneable (`Arc` inside); the server holds one and hands clones to connection threads.
#[derive(Clone)]
pub struct Producer {
    inner: Arc<Inner>,
}

/// One inbound `say` delivered to the session.
///
/// The text is the plain user text: the server unwraps the frame rather than forwarding it, so the
/// session side handles a prompt and not a protocol envelope, and a future `ClientFrame` variant
/// cannot smuggle a new shape past it.
#[cfg(unix)]
pub struct SayRequest {
    /// The message text, verbatim.
    pub text: String,
    /// Who said it (advisory; the client authenticates the human, §4).
    pub author: String,
}

/// How the session answers an inbound `interrupt` (#855).
///
/// `busy` when no turn is in flight, so the client learns the difference between "stopping" and
/// "there was nothing to stop" — the whole point of the code, and a state only the SESSION can
/// know (the socket cannot see the model run).
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// A running turn was signalled to stop.
    Stopped,
    /// No turn was running; nothing to stop.
    Idle,
}

/// The channel an inbound frame reaches the session through (#855).
///
/// The server hands `say`/`interrupt` to whatever is bound; the session answers on the `Sender`,
/// which sends a fully-formed [`AgentFrame`] back down the same socket the frame arrived on.
///
/// The same type serves both kinds — a `say` answers its `result`, an `interrupt` answers `busy` or
/// nothing — because a reply is always "one frame, this connection", whichever it is.
///
/// Ungated: [`Inner`] holds an `Option` of this unconditionally, so the name has to resolve on every
/// target even though only the unix serving path ever binds one.
pub type InboundSender = Sender<InboundFrame>;

/// Where a single answer goes: back down the socket the frame arrived on.
pub type ReplySender = Sender<AgentFrame>;

/// An inbound frame plus the channel back to the connection it arrived on.
#[derive(Debug, Clone)]
pub struct InboundFrame {
    /// The client frame, already decoded (only routed kinds are ever sent).
    pub frame: ClientFrame,
    /// Where the answer goes: straight back down this connection.
    pub reply: ReplySender,
}

struct Inner {
    hub: Mutex<Hub>,
    subs: Mutex<Vec<Sender<AgentFrame>>>,
    agent: String,
    session: String,
    /// #855: the destination for routed inbound frames; `None` means read-only serving, which is
    /// what `Server::bind` gives a caller that never calls [`Producer::route_inbound`].
    ///
    /// Gated with [`Producer::route_inbound`] (its only writer) so the Windows build does not carry
    /// a field nothing there can read.
    #[cfg(unix)]
    inbound: Mutex<Option<InboundSender>>,
}

impl Producer {
    fn new(agent: String, session: String, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                hub: Mutex::new(Hub::new(capacity)),
                subs: Mutex::new(Vec::new()),
                agent,
                session,
                #[cfg(unix)]
                inbound: Mutex::new(None),
            }),
        }
    }

    /// Publish a session message (§5 `frame`): assign the next `seq`, buffer it for replay, and
    /// broadcast it to every subscriber. Returns the assigned `seq`.
    pub fn publish(&self, msg: Value, author: Option<String>) -> u64 {
        let frame = {
            let mut hub = self.inner.hub.lock().unwrap();
            let seq = hub.high_water() + 1;
            let frame = AgentFrame::Frame {
                seq,
                ts: now_ms(),
                author,
                msg,
            };
            hub.record(frame.clone());
            frame
        };
        self.inner
            .subs
            .lock()
            .unwrap()
            .retain(|tx| tx.send(frame.clone()).is_ok());
        match frame {
            AgentFrame::Frame { seq, .. } => seq,
            _ => 0, // unreachable
        }
    }

    /// The current **high-water mark** (spec §6).
    #[must_use]
    pub fn high_water(&self) -> u64 {
        self.inner.hub.lock().unwrap().high_water()
    }

    /// Route inbound frames to `session` from now on (#855).
    ///
    /// Binding is what makes a `say` a turn. A server nobody routed to keeps answering the routed
    /// kinds with `not_routed`, byte-identically to before, so a read-only embedder that wants
    /// only the render path is unaffected.
    ///
    /// Idempotent in effect: a second call replaces the destination, and frames already queued to
    /// the old one are not re-sent.
    #[cfg(unix)]
    pub fn route_inbound(&self, session: InboundSender) {
        *self.inner.inbound.lock().unwrap() = Some(session);
    }

    /// The current inbound destination, cloned. `None` = read-only serving.
    #[cfg(unix)]
    fn inbound(&self) -> Option<InboundSender> {
        self.inner.inbound.lock().unwrap().clone()
    }

    fn subscribe(&self) -> Receiver<AgentFrame> {
        let (tx, rx) = mpsc::channel();
        self.inner.subs.lock().unwrap().push(tx);
        rx
    }

    fn ready(&self, seq: u64, replay: bool) -> AgentFrame {
        AgentFrame::Ready {
            proto: PROTO,
            agent: self.inner.agent.clone(),
            session: self.inner.session.clone(),
            seq,
            replay,
            participants: Vec::new(),
            pending: Vec::new(),
        }
    }
}

/// A bound, listening server. Dropping it removes the socket file.
pub struct Server {
    producer: Producer,
    path: PathBuf,
    #[cfg(unix)]
    _accept: thread::JoinHandle<()>,
}

impl Server {
    /// Bind `path` (created mode `0600`) and start accepting subscribers in a background thread.
    #[cfg(unix)]
    pub fn bind(path: &Path, agent: &str, session: &str) -> std::io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let producer = Producer::new(agent.to_string(), session.to_string(), 1024);
        let accept_producer = producer.clone();
        let _accept = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let p = accept_producer.clone();
                thread::spawn(move || {
                    let _ = serve_connection(p, stream);
                });
            }
        });
        Ok(Self {
            producer,
            path: path.to_path_buf(),
            _accept,
        })
    }

    /// No producer socket can be bound on this target yet (#365).
    #[cfg(windows)]
    pub fn bind(_path: &Path, _agent: &str, _session: &str) -> std::io::Result<Self> {
        Err(unsupported())
    }

    /// The publish handle (clone it to publish from other threads).
    #[must_use]
    pub fn producer(&self) -> Producer {
        self.producer.clone()
    }

    /// The bound socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Serve one connection: read `hello`, send `ready` + replay, then stream live frames (§4–§6).
///
/// After the handshake the connection keeps **reading** as well as writing (§4): an inbound
/// reader thread answers `ping` with `pong` and refuses the frames this agent does not yet route
/// with a named `error`, while this thread streams live `frame`s. Both write through one mutex, so
/// no two threads can interleave halves of a line on the same socket — `try_clone` hands out a
/// second fd, which is *not* write atomicity.
#[cfg(unix)]
fn serve_connection(producer: Producer, stream: UnixStream) -> std::io::Result<()> {
    let read_half = stream.try_clone()?;
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;

    // First client frame is `hello` (§10). A non-hello first frame → `error` + close.
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(()); // client disconnected before hello
    }
    let from_seq = match serde_json::from_str::<ClientFrame>(line.trim_end()) {
        Ok(ClientFrame::Hello { from_seq, .. }) => from_seq,
        _ => {
            let err = AgentFrame::Error {
                code: "busy".into(),
                reference: None,
                message: "expected hello as the first frame".into(),
            };
            writer.write_all(encode(&err)?.as_bytes())?;
            return Ok(());
        }
    };

    // Subscribe BEFORE the `ready` snapshot. A publish landing between the snapshot and the
    // subscribe would be recorded (raising the high-water mark) yet never fanned out to this
    // connection — the client would then wait forever for a frame the server never sends.
    let rx = producer.subscribe();

    // Snapshot the high-water mark and the replay set under one lock so the two agree.
    let (high_water, replay) = {
        let hub = producer.inner.hub.lock().unwrap();
        let replay: Vec<AgentFrame> = from_seq
            .map(|from| hub.replay_from(from).into_iter().cloned().collect())
            .unwrap_or_default();
        (hub.high_water(), replay)
    };

    // `ready` first, carrying the HIGH-WATER mark; `replay` marks a catch-up connection (§6).
    // Written before the inbound reader exists, so `ready` → replay → live stays strictly ordered
    // (§6) with no response able to interleave into the catch-up window.
    let ready = producer.ready(high_water, from_seq.is_some());
    writer.write_all(encode(&ready)?.as_bytes())?;

    // Replay held frames with `seq > from_seq` (§6).
    for f in &replay {
        writer.write_all(encode(f)?.as_bytes())?;
    }

    // From here two threads write: this one streams, the reader answers. The mutex spans each
    // complete line, which is what keeps a `pong` from being spliced into the middle of a `frame`.
    let writer = Arc::new(Mutex::new(writer));
    let inbound_writer = Arc::clone(&writer);
    // Resolved once per connection, not per frame: a frame already being read belongs to the
    // destination that was bound when the connection opened.
    let inbound = producer.inbound();
    thread::spawn(move || serve_inbound(&inbound_writer, &mut reader, inbound));

    // Live: stream frames until the client disconnects. A catch-up connection subscribed
    // before the snapshot, so frames at or below the high-water mark can also arrive on the
    // channel; those were replayed above, so skip them rather than send them twice.
    for frame in rx {
        if from_seq.is_some() && frame_seq(&frame).is_some_and(|seq| seq <= high_water) {
            continue;
        }
        let mut w = lock_writer(&writer);
        if w.write_all(encode(&frame)?.as_bytes()).is_err() {
            break;
        }
        let _ = w.flush();
    }
    Ok(())
}

/// Lock the shared writer, recovering from a poisoned mutex.
///
/// This server outlives many connections on the same thread; if any in-flight reply ever panics
/// while holding the lock, an `unwrap()` here would turn that one panic into a connection that
/// can never answer again. The stream itself carries no invariant the panic could have corrupted,
/// so taking the guard back out of the poison is correct.
#[cfg(unix)]
fn lock_writer(writer: &Mutex<UnixStream>) -> std::sync::MutexGuard<'_, UnixStream> {
    writer.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write one frame through the shared writer, as a whole line (§3 newline framing).
#[cfg(unix)]
fn write_shared(writer: &Mutex<UnixStream>, frame: &AgentFrame) {
    let Ok(line) = encode(frame) else { return };
    let mut w = lock_writer(writer);
    if w.write_all(line.as_bytes()).is_err() {
        return;
    }
    let _ = w.flush();
}

/// A named `error` (§5). `code` is an open string; `ref` is echoed **only** when the offending
/// client frame carried an `id` (§4:88-89).
#[cfg(unix)]
fn error_frame(code: &str, reference: Option<String>, message: String) -> AgentFrame {
    AgentFrame::Error {
        code: code.to_string(),
        reference,
        message,
    }
}

/// The `type` values §4 defines. Used to tell "a frame this agent predates" from "a frame this
/// agent knows, sent malformed" — both fail the same enum decode, but they are different faults
/// and a client can act on the difference.
#[cfg(unix)]
const KNOWN_CLIENT_TYPES: [&str; 6] = [
    "hello",
    "say",
    "ping",
    "interrupt",
    "permission_reply",
    "question_reply",
];

/// Read client frames after `hello` until the peer goes away (§4).
///
/// `ping` is answered with `pong`. The frames this agent understands but does not yet route
/// (`say`, `interrupt`, the §7 HITL replies) are answered with a **named** `error` rather than
/// silence: a client that gets no answer cannot tell "not yet implemented" from "the session is
/// wedged", and silence is the failure mode #178 exists to remove.
#[cfg(unix)]
fn serve_inbound(
    writer: &Arc<Mutex<UnixStream>>,
    reader: &mut BufReader<UnixStream>,
    inbound: Option<InboundSender>,
) {
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return, // client closed, or the read failed: nothing left to answer
            Ok(_) => {}
        }
        let text = line.trim_end();
        if text.is_empty() {
            continue;
        }

        // Parse to a Value first so an unknown `type` and malformed JSON stay distinguishable
        // (§8 lets a client send types this agent predates; that is not a syntax error).
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => {
                write_shared(
                    writer,
                    &error_frame(
                        "bad_frame",
                        None,
                        "malformed client frame: not one JSON object per line".into(),
                    ),
                );
                continue;
            }
        };
        let id = value.get("id").and_then(Value::as_str).map(str::to_string);
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if kind.is_empty() {
            write_shared(
                writer,
                &error_frame("bad_frame", id, "client frame has no `type` field".into()),
            );
            continue;
        }

        let frame = match serde_json::from_value::<ClientFrame>(value) {
            Ok(f) => f,
            Err(_) if KNOWN_CLIENT_TYPES.contains(&kind.as_str()) => {
                write_shared(
                    writer,
                    &error_frame(
                        "bad_frame",
                        id,
                        format!("`{kind}` is a known type but this frame does not match its shape"),
                    ),
                );
                continue;
            }
            Err(_) => {
                write_shared(
                    writer,
                    &error_frame(
                        "unsupported",
                        id,
                        format!("unsupported client frame type: {kind}"),
                    ),
                );
                continue;
            }
        };

        match frame {
            // §4:83 — reply `pong`. Measured bare (`agent-stream-frames.log:9`), and bare even
            // when the ping carried an id (`:19`): `ref` is obliged only on `error`, so the id is
            // deliberately not echoed and the answer is not seq'd.
            ClientFrame::Ping { .. } => write_shared(writer, &AgentFrame::Pong),
            // `hello` is the first frame only (§4:81). A repeat is a protocol violation, not a
            // re-handshake; answering it keeps the connection usable instead of silently ignored.
            ClientFrame::Hello { .. } => write_shared(
                writer,
                &error_frame(
                    "bad_frame",
                    id,
                    "hello is only valid as the first frame".into(),
                ),
            ),
            // Understood, not yet routed. `busy` is the one code the spec establishes and it is
            // already used by the pre-`hello` path for a different condition, so this uses its own.
            //
            // #855: `say` and `interrupt` are ROUTED — an unbound agent (read-only serving) keeps
            // the old answer, so `-p` and every embedder without a session is unchanged.
            //
            // The reply channel is a fresh channel per frame, and a frame is delivered only when
            // `route_inbound` has bound a session. A `send` failing means the session went away
            // between the check and the send; the client then gets `not_routed` rather than an
            // answer that will never come.
            ClientFrame::Say { .. } | ClientFrame::Interrupt { .. } if inbound.is_some() => {
                if let Some(sink) = &inbound {
                    let (tx, rx) = mpsc::channel::<AgentFrame>();
                    if sink.send(InboundFrame { frame, reply: tx }).is_ok() {
                        // The answering thread is gone the moment it sends, so this one ends with
                        // the first frame: `recv` returning `Err` is the normal exit, and the
                        // scope is one reply, never the connection's growth.
                        let writer = Arc::clone(writer);
                        thread::spawn(move || {
                            while let Ok(frame) = rx.recv() {
                                write_shared(&writer, &frame);
                            }
                        });
                        continue;
                    }
                }
                write_shared(
                    writer,
                    &error_frame(
                        "not_routed",
                        id,
                        format!("`{kind}` had no session to route to"),
                    ),
                );
            }
            // The §7 round-trips stay here until the HITL emitter exists (#855): there is nothing
            // to answer, so claiming a route would be a promise the prompt never makes.
            ClientFrame::Say { .. }
            | ClientFrame::Interrupt { .. }
            | ClientFrame::PermissionReply { .. }
            | ClientFrame::QuestionReply { .. } => write_shared(
                writer,
                &error_frame(
                    "not_routed",
                    id,
                    format!("`{kind}` is understood but not yet routed by this agent (#178)"),
                ),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn tmp_sock(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "jack-herdr-{}-{}-{}.sock",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// A test-side client with bounded waits. A blocking `UnixStream` read on a server that
    /// never writes would hang the job until GitLab reclaims it; with a timeout it is a
    /// failing test in ~2s that names the wait.
    fn connect(path: &Path) -> UnixStream {
        let client = UnixStream::connect(path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("set write timeout");
        client
    }

    fn read_frame(r: &mut BufReader<UnixStream>) -> AgentFrame {
        let mut line = String::new();
        match r.read_line(&mut line) {
            Ok(_) => serde_json::from_str(line.trim_end()).expect("parse frame"),
            Err(e) => panic!("read frame: the server wrote nothing within the test timeout: {e}"),
        }
    }

    #[test]
    fn hello_gets_ready_then_live_frames() {
        let path = tmp_sock("live");
        let server = Server::bind(&path, "jack", "s1").expect("bind");
        let producer = server.producer();

        // A subscriber connects and says hello (live-only, no from_seq).
        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());

        // ready first; its seq is the high-water mark (0 here).
        match read_frame(&mut r) {
            AgentFrame::Ready { seq, .. } => assert_eq!(seq, 0),
            other => panic!("expected ready, got {other:?}"),
        }

        // A published message streams live.
        producer.publish(json!({"type": "assistant"}), None);
        match read_frame(&mut r) {
            AgentFrame::Frame { seq, msg, .. } => {
                assert_eq!(seq, 1);
                assert_eq!(msg["type"], "assistant");
            }
            other => panic!("expected frame, got {other:?}"),
        }
    }

    /// Regression: a publish racing the handshake must still reach the subscriber. The server
    /// used to snapshot `ready` (and the high-water mark) BEFORE subscribing, so a publish in
    /// that gap was recorded but never fanned out — and the client blocked forever on its next
    /// read. Each round publishes the instant `ready` is seen, which is exactly that gap.
    #[test]
    fn a_frame_published_right_after_ready_is_not_lost() {
        let path = tmp_sock("handshake-race");
        let server = Server::bind(&path, "jack", "s4").expect("bind");
        let producer = server.producer();
        for round in 1..=20 {
            let client = connect(&path);
            let mut w = client.try_clone().unwrap();
            w.write_all(
                encode(&ClientFrame::Hello {
                    proto: PROTO,
                    client: "herdr-web".into(),
                    from_seq: None,
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            let mut r = BufReader::new(client.try_clone().unwrap());
            match read_frame(&mut r) {
                AgentFrame::Ready { .. } => {}
                other => panic!("expected ready, got {other:?}"),
            }
            producer.publish(json!({"type": "assistant", "round": round}), None);
            match read_frame(&mut r) {
                AgentFrame::Frame { msg, .. } => assert_eq!(msg["round"], json!(round)),
                other => panic!("expected frame, got {other:?}"),
            }
        }
    }

    #[test]
    fn replay_honours_from_seq() {
        let path = tmp_sock("replay");
        let server = Server::bind(&path, "jack", "s2").expect("bind");
        let p = server.producer();
        for _ in 1..=8 {
            p.publish(json!({"type": "assistant"}), None);
        }
        assert_eq!(p.high_water(), 8);

        // A catch-up subscriber asks from_seq=6 → ready(high-water=8) then replay seq 7,8.
        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: Some(6),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());

        match read_frame(&mut r) {
            AgentFrame::Ready { seq, replay, .. } => {
                assert_eq!(seq, 8, "ready.seq is the high-water mark");
                assert!(replay, "a from_seq connection is in replay");
            }
            other => panic!("expected ready, got {other:?}"),
        }
        let mut seqs = Vec::new();
        for _ in 0..2 {
            match read_frame(&mut r) {
                AgentFrame::Frame { seq, .. } => seqs.push(seq),
                other => panic!("expected frame, got {other:?}"),
            }
        }
        assert_eq!(seqs, vec![7, 8]);
    }

    /// §4:83 + the captured fixture. A `ping` is answered with a bare `pong` while the connection
    /// stays open — the defect #178 names is that the server used to stop reading after `hello`,
    /// so a client's liveness probe was never answered at all.
    #[test]
    fn ping_gets_a_pong_while_the_connection_stays_open() {
        let path = tmp_sock("ping");
        let server = Server::bind(&path, "jack", "s5").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // A bare ping → bare pong.
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Pong => {}
            other => panic!("expected pong, got {other:?}"),
        }

        // A ping that carried `id":"c1"` gets the SAME bare pong — the id is not echoed. Measured
        // at `agent-stream-frames.log:18-19` against the bare case at `:8-9`.
        w.write_all(
            encode(&ClientFrame::Ping {
                id: Some("c1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut line = String::new();
        r.read_line(&mut line).expect("read pong line");
        assert_eq!(
            line.trim_end(),
            r#"{"type":"pong"}"#,
            "no `ref`/`id` is echoed on a pong (§4:88-89 obliges `ref` only on `error`)"
        );
    }

    /// The frames this agent understands but does not yet route are answered with a named `error`
    /// rather than silence: silence cannot be told apart from a wedged session. `ref` is echoed
    /// only when the offending frame carried an `id` (§4:88-89).
    #[test]
    fn unrouted_frames_get_a_named_error_with_their_ref() {
        let path = tmp_sock("unrouted");
        let server = Server::bind(&path, "jack", "s6").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // With an id: `ref` echoes it.
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "please re-run the migration".into(),
                id: Some("c7".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error {
                code,
                reference,
                message,
            } => {
                assert_eq!(
                    code, "not_routed",
                    "a code of its own, not the busy fallback"
                );
                assert_eq!(
                    reference.as_deref(),
                    Some("c7"),
                    "the id is echoed as `ref`"
                );
                assert!(!message.is_empty(), "an error always carries a message");
            }
            other => panic!("expected error, got {other:?}"),
        }

        // Without an id: no `ref`, and the connection is still usable.
        w.write_all(
            encode(&ClientFrame::Interrupt {
                author: "alice".into(),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { reference, .. } => {
                assert!(reference.is_none(), "no id -> no `ref` field");
            }
            other => panic!("expected error, got {other:?}"),
        }

        // Still open: a ping after two errors is answered.
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Pong => {}
            other => panic!("expected pong after errors, connection should be open: {other:?}"),
        }
    }

    /// #855: a bound producer ROUTES `say`/`interrupt` to the session instead of refusing them.
    ///
    /// The whole fix in one test: the frame reaches the session with its text intact, and the
    /// answer the session writes comes back down the same socket as a normal `frame`.
    #[test]
    fn a_bound_session_receives_say_and_replies_on_the_same_socket() {
        let path = tmp_sock("routed");
        let server = Server::bind(&path, "jack", "s8").expect("bind");
        let producer = server.producer();

        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "summarise the diff".into(),
                id: Some("c9".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();

        // The session side got the frame, unwrapped.
        let got = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the bound session receives the say");
        match &got.frame {
            ClientFrame::Say { text, author, .. } => {
                assert_eq!(text, "summarise the diff", "the text arrives verbatim");
                assert_eq!(author, "alice", "the author arrives with it");
            }
            other => panic!("expected say, got {other:?}"),
        }

        // What the session writes back reaches the CLIENT — on this socket, unwrapped.
        got.reply
            .send(AgentFrame::Error {
                code: "busy".into(),
                reference: Some("c9".into()),
                message: "a turn is already in flight".into(),
            })
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error {
                code, reference, ..
            } => {
                assert_eq!(code, "busy");
                assert_eq!(reference.as_deref(), Some("c9"));
            }
            other => panic!("expected the session's reply, got {other:?}"),
        }
    }

    /// #855: an `interrupt` is routed the same way — the server does not decide whether one is
    /// meaningful, because only the session knows if a turn is in flight.
    #[test]
    fn a_bound_session_receives_interrupt() {
        let path = tmp_sock("routedint");
        let server = Server::bind(&path, "jack", "s9").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Interrupt {
                author: "alice".into(),
                id: Some("c1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the bound session receives the interrupt")
            .frame
        {
            ClientFrame::Interrupt { author, .. } => assert_eq!(author, "alice"),
            other => panic!("expected interrupt, got {other:?}"),
        }
    }

    /// #855: an UNBOUND producer keeps the old refusal. Read-only serving (every `-p` embedder)
    /// must not start claiming a route it does not have.
    #[test]
    fn an_unbound_session_still_refuses_a_say() {
        let path = tmp_sock("unbound");
        let server = Server::bind(&path, "jack", "s10").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "hello".into(),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_routed"),
            other => panic!("expected not_routed, got {other:?}"),
        }
    }

    /// The pre-`hello` refusal keeps its own `busy` code: `ref` is `None` there because the frame
    /// was never parsed, and the reason is a different condition from a not-yet-routed frame.
    #[test]
    fn pre_hello_non_hello_frame_is_still_busy() {
        let path = tmp_sock("prehello");
        let server = Server::bind(&path, "jack", "s7").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Error {
                code,
                reference,
                message,
            } => {
                assert_eq!(code, "busy");
                assert!(reference.is_none());
                assert_eq!(message, "expected hello as the first frame");
            }
            other => panic!("expected the busy error, got {other:?}"),
        }
    }

    #[test]
    fn socket_is_0600_and_removed_on_drop() {
        let path = tmp_sock("perms");
        {
            let server = Server::bind(&path, "jack", "s3").expect("bind");
            let mode = std::fs::metadata(server.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "socket is owner-only");
        }
        assert!(!path.exists(), "socket removed on drop");
    }
}
