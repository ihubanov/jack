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

struct Inner {
    hub: Mutex<Hub>,
    subs: Mutex<Vec<Sender<AgentFrame>>>,
    agent: String,
    session: String,
}

impl Producer {
    fn new(agent: String, session: String, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                hub: Mutex::new(Hub::new(capacity)),
                subs: Mutex::new(Vec::new()),
                agent,
                session,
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
    let ready = producer.ready(high_water, from_seq.is_some());
    writer.write_all(encode(&ready)?.as_bytes())?;

    // Replay held frames with `seq > from_seq` (§6).
    for f in &replay {
        writer.write_all(encode(f)?.as_bytes())?;
    }

    // Live: stream frames until the client disconnects. A catch-up connection subscribed
    // before the snapshot, so frames at or below the high-water mark can also arrive on the
    // channel; those were replayed above, so skip them rather than send them twice.
    for frame in rx {
        if from_seq.is_some() && frame_seq(&frame).is_some_and(|seq| seq <= high_water) {
            continue;
        }
        if writer.write_all(encode(&frame)?.as_bytes()).is_err() {
            break;
        }
        let _ = writer.flush();
    }
    Ok(())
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
