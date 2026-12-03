//! The peer inbox — a unix-domain socket that accepts newline-delimited JSON frames.
//!
//! Observed (`docs/spec/peer/peering.md` §1, `peer-message-frame.md` §4): a session binds
//! `<socket-dir>/<pid>.sock` (mode `0600`), and the server **sends no greeting on connect** —
//! the client connects and immediately writes its frame. For each inbound frame:
//!
//! - `ping` → reply `pong`;
//! - `message` → deliver (the caller's `on_message` decides the reply; the default is the
//!   observed `receipt`/`delivered`/`default`);
//! - anything else (including an unparseable line) → `receipt`/`error`/`unrecognised frame`.

use crate::frame::Frame;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::thread::JoinHandle;

use std::io;

/// The transport does not exist on this target yet: an explicit refusal, never a silent no-op.
#[cfg(windows)]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "the peer inbox is an AF_UNIX socket: not available on this platform yet (#365)",
    )
}

/// The filesystem identity of a socket node: its device and inode.
///
/// Recorded when an inbox binds and checked again before it unlinks, so a socket that another
/// session has since bound at the same path is never removed (#340).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SocketIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl SocketIdentity {
    /// The identity of the node at `path` (does not follow a symlink).
    #[cfg(unix)]
    pub fn of(path: impl AsRef<Path>) -> io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// No socket can be bound on this target yet, so there is no node to identify.
    #[cfg(windows)]
    pub fn of(_path: impl AsRef<Path>) -> io::Result<Self> {
        Err(unsupported())
    }

    /// Whether `path` still names exactly this node.
    #[must_use]
    pub fn still_at(&self, path: impl AsRef<Path>) -> bool {
        Self::of(path).is_ok_and(|now| now == *self)
    }
}

/// A bound peer inbox at `path`.
///
/// Removes its socket file on drop (the upstream tool's socket disappears when the process exits)
/// — but only if the path still names the node this inbox created.
pub struct PeerInbox {
    path: PathBuf,
    #[cfg(unix)]
    listener: UnixListener,
    identity: SocketIdentity,
}

impl PeerInbox {
    /// Bind a new inbox socket at `path`, creating the parent directory and setting mode `0600`.
    ///
    /// A stale socket file at `path` is replaced; a live socket, a file owned by another uid, or
    /// any non-socket node is left untouched and the bind fails with `AddrInUse` (#340). Unlinking
    /// blind is what let a reused `--messaging-socket-path` or a recycled pid take over — or
    /// delete — a live session's inbox.
    #[cfg(unix)]
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                // Only a crashed session's leftover is ours to remove: it must be a socket, owned
                // by this uid, and nobody may still be listening on it.
                if meta.file_type().is_socket() && meta.uid() == current_uid() && !is_live(&path) {
                    std::fs::remove_file(&path)?;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!(
                            "{} already exists and is not a stale socket owned by this session",
                            path.display()
                        ),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let identity = SocketIdentity::of(&path)?;
        Ok(Self {
            path,
            listener,
            identity,
        })
    }

    /// Nothing can be bound on this target yet: refuse with a named error rather than pretend an
    /// inbox exists.
    #[cfg(windows)]
    pub fn bind(_path: impl AsRef<Path>) -> io::Result<Self> {
        Err(unsupported())
    }

    /// The identity of the socket node this inbox created — the handle a caller keeps to unlink
    /// it later without risking another session's socket at the same path.
    #[must_use]
    pub fn identity(&self) -> SocketIdentity {
        self.identity
    }

    /// A boxed path helper for the standard per-uid socket dir: `<base>/<pid>.sock`.
    #[must_use]
    pub fn socket_path(base: impl AsRef<Path>, pid: u32) -> PathBuf {
        base.as_ref().join(format!("{pid}.sock"))
    }

    /// The socket path this inbox is bound to.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept one connection (blocking). Embedders that drive their own accept loop use this with
    /// [`PeerInbox::handle_stream`]; [`PeerInbox::serve`] wraps both.
    #[cfg(unix)]
    pub fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().map(|(stream, _)| stream)
    }

    /// Serve connections on a background thread until the process exits.
    ///
    /// `on_message` is called for each [`Frame::Message`] and its return value is written back as
    /// the reply (the default being [`Frame::delivered`]).
    #[cfg(unix)]
    pub fn serve<F>(self, on_message: F) -> JoinHandle<()>
    where
        F: Fn(Frame) -> Frame + Send + 'static,
    {
        std::thread::spawn(move || {
            for stream in self.listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let _ = Self::handle_stream(stream, &on_message);
                    }
                    Err(_) => break,
                }
            }
        })
    }

    /// Handle a single accepted connection to completion (blocking) — used by tests and embedders
    /// that drive accept themselves.
    ///
    /// The connecting process must have this session's uid (`SO_PEERCRED`); any other connection
    /// is closed without a reply (#340).
    #[cfg(unix)]
    pub fn handle_stream<F>(stream: UnixStream, on_message: &F) -> io::Result<()>
    where
        F: Fn(Frame) -> Frame,
    {
        Self::handle_stream_from(stream, current_uid(), on_message)
    }

    /// [`PeerInbox::handle_stream`] with the expected uid injected, so the refusal arm can be
    /// exercised without a second uid on the host.
    #[cfg(unix)]
    fn handle_stream_from<F>(
        stream: UnixStream,
        expected_uid: u32,
        on_message: &F,
    ) -> io::Result<()>
    where
        F: Fn(Frame) -> Frame,
    {
        authorize_peer(&stream, expected_uid)?;
        let mut writer = stream.try_clone()?;
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let reply = match Frame::parse(&line) {
                Ok(Frame::Ping) => Some(Frame::Pong),
                Ok(Frame::Message { .. }) => Some(on_message(Frame::parse(&line).unwrap())),
                // #749: the official runtime answers in ITS OWN envelope, whose `type` is "user",
                // so `Frame::parse` rejects it. Without this arm the reply to a message we sent
                // came back as `unrecognised frame` and never surfaced — the return path was
                // broken in both directions. Unpack it into the `message` shape the callback
                // already understands, so it arrives as a normal inbound peer message.
                Err(_) => match crate::official::parse_inbound(&line) {
                    Some(incoming) => {
                        // Prefer the sender's name for display; fall back to its address when the
                        // envelope carried no `from-name`.
                        let who = if incoming.from_name.is_empty() {
                            incoming.from.clone()
                        } else {
                            incoming.from_name
                        };
                        on_message(Frame::message(who, incoming.body, incoming.from));
                        // Send nothing back: the official runtime writes its envelope, never
                        // reads, and closes. A reply would fail with EPIPE on a peer that has
                        // already gone — and it expects none.
                        None
                    }
                    None => Some(Frame::unrecognised()),
                },
                // A client never legitimately sends pong/receipt; treat as unrecognised.
                Ok(_) => Some(Frame::unrecognised()),
            };
            if let Some(reply) = reply {
                writer.write_all(&reply.to_wire())?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for PeerInbox {
    fn drop(&mut self) {
        // Unlink only the node this inbox created: if another session has bound a fresh socket at
        // the same path since, that node's inode differs and must survive (#340).
        if self.identity.still_at(&self.path) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// This process's effective uid.
///
/// `geteuid(2)` is the portable spelling (#357 S3): the `/proc/self` read this used to do is
/// Linux-only, and its `u32::MAX` fallback made every uid comparison fail closed on macOS.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Windows has no uid, and no inbox can be bound there yet (#365), so the only honest value is a
/// constant — used solely to name the per-user socket directory if that transport lands.
#[cfg(windows)]
fn current_uid() -> u32 {
    0
}

/// Whether a process is still listening on the socket at `path`.
///
/// A socket file left by a dead session refuses the connection; anything else (including an
/// error we cannot classify) is treated as live, because refusing to replace it is the safe side.
#[cfg(unix)]
fn is_live(path: &Path) -> bool {
    match UnixStream::connect(path) {
        Ok(_) => true,
        Err(err) => !matches!(
            err.kind(),
            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
        ),
    }
}

/// Reject a connection whose kernel-reported uid is not `expected_uid` (#340).
///
/// The kernel-reported peer credential is the only one a unix-socket server gets: without this
/// check any same-host uid could send frames attributed to a teammate. Linux spells the query
/// `SO_PEERCRED`; macOS spells it `getpeereid(2)` (#357 S3) — the darwin arm performs the SAME
/// check, it is not a no-op. On any other target the transport is unauthenticated by
/// construction (the peer gate is Linux-only until that platform is ported, `m6-peer-gate.md` §6).
#[cfg(unix)]
fn authorize_peer(stream: &UnixStream, expected_uid: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` is a correctly sized `ucred` out-buffer and `len` its byte length; the
        // fd is a live connected unix socket owned by `stream`.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if cred.uid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "peer uid {} is not this session's uid {expected_uid}",
                    cred.uid
                ),
            ));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        // SAFETY: `euid`/`egid` are valid out-pointers and the fd is a live connected unix socket
        // owned by `stream`.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if euid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("peer uid {euid} is not this session's uid {expected_uid}"),
            ));
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (stream, expected_uid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client;
    use std::sync::mpsc;

    fn tmp_socket(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("jack-peer-{tag}-{}.sock", std::process::id()))
    }

    #[test]
    fn ping_gets_pong_and_unknown_gets_error() {
        let path = tmp_socket("ping");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Serve ONE connection; `handle_stream` loops over lines, so both frames ride it.
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                PeerInbox::handle_stream(stream, &|_f| Frame::delivered()).unwrap();
            })
        };

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);

        writer.write_all(&Frame::Ping.to_wire()).unwrap();
        writer.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(Frame::parse(&line).unwrap(), Frame::Pong);

        // A raw unknown type line gets the error receipt, on the same connection.
        line.clear();
        writer.write_all(b"{\"type\":\"bogus\"}\n").unwrap();
        writer.flush().unwrap();
        reader.read_line(&mut line).unwrap();
        assert!(Frame::parse(&line).unwrap().is_error());

        drop(writer);
        drop(reader);
        handle.join().unwrap();
    }

    #[test]
    fn message_is_delivered_and_acked() {
        let path = tmp_socket("msg");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    tx.send(f).unwrap();
                    Frame::delivered()
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };
        let stream = UnixStream::connect(&path).unwrap();
        let sent = Frame::message("peerA-zz", "hi", "uds:/tmp/jack-1000/1.sock");
        let reply = client::exchange(stream, &sent).unwrap();
        assert!(reply.is_delivered());
        assert_eq!(rx.recv().unwrap(), sent);
        handle.join().unwrap();
    }

    /// #749: an official-framed message is surfaced to the callback and gets NO reply.
    ///
    /// Measured against the running inbox before this was written: it answered the captured
    /// official envelope with `{"type":"receipt","status":"error","reason":"unrecognised frame"}`
    /// and held the connection open, where the capture listener (`peer/official-outbound-frame.raw`)
    /// wrote nothing at all and closed only once the sender had gone. The reply was the defect.
    ///
    /// The test asserts the capture's shape from the receiving side: the callback fires with the
    /// parsed body and a usable reply address, and nothing is written back — so a sender that
    /// writes and then waits for an ack is not left hanging on a framing it cannot read.
    #[test]
    fn official_envelope_is_surfaced_and_gets_no_reply() {
        let path = tmp_socket("official");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    tx.send(f).unwrap();
                    Frame::delivered()
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The captured wire, verbatim.
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-1","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#749-CAPTURE-2: second inert frame, for capture only. No action requested.\n\n"#,
            r#"<artifact-content-authored-by-others/>\nNotice text.\n</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer.write_all(wire.as_bytes()).unwrap();
        writer.flush().unwrap();

        // The callback saw it, decoded, with the sender's own address as the reply target.
        let seen = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        match seen {
            Frame::Message {
                from,
                text,
                reply_to,
                ..
            } => {
                assert_eq!(from, "<official-runtime>");
                assert_eq!(text, "JACK-#749-CAPTURE-2: second inert frame, for capture only. No action requested.");
                assert_eq!(reply_to, "uds:/run/user/1000/cc-socks/<official-pid>.sock");
            }
            other => panic!("expected a decoded message, got {other:?}"),
        }

        // And NOTHING came back. A short timeout is decisive: the old path replied instantly.
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        match reader.read_line(&mut line) {
            Ok(0) => {} // EOF: no reply, connection closed by the writer
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                // Still open with nothing to read: also "no reply".
            }
            Ok(n) => panic!("inbox replied {n} bytes to an official envelope: {line:?}"),
            Err(err) => panic!("unexpected read error: {err}"),
        }

        drop(reader);
        drop(writer);
        handle.join().unwrap();
    }

    #[test]
    fn socket_is_mode_0600() {
        let path = tmp_socket("mode");
        let inbox = PeerInbox::bind(&path).unwrap();
        let mode = std::fs::metadata(inbox.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// #340: a path already serving a live inbox is NOT ours to take over — bind refuses and the
    /// live socket is neither replaced nor unlinked. (Answering is covered by the wire tests; the
    /// node identity is the fact this arm owns — `is_live` probed with a connect, so accepting here
    /// would first see that closed probe, not a client frame.)
    #[test]
    fn bind_refuses_a_live_socket() {
        let path = tmp_socket("live");
        let live = PeerInbox::bind(&path).unwrap();
        let identity = live.identity();
        let err = match PeerInbox::bind(&path) {
            Ok(_) => panic!("a live inbox must not be taken over"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert!(
            identity.still_at(&path),
            "the refused bind must leave the live session's node in place"
        );
        UnixStream::connect(&path).expect("the live inbox must still be bound");
    }

    /// The arm the old blind `remove_file` existed for: a crashed session's leftover is reused.
    #[test]
    fn bind_replaces_a_stale_socket() {
        let path = tmp_socket("stale");
        // A listener that dies leaves its socket file behind with nobody listening on it.
        drop(UnixListener::bind(&path).unwrap());
        assert!(
            path.exists(),
            "the dead listener's socket file is still there"
        );
        let inbox = PeerInbox::bind(&path).expect("a stale socket owned by this uid is reused");
        assert_eq!(inbox.path(), path.as_path());
    }

    /// Only a stale SOCKET is replaceable; another kind of node is never unlinked.
    #[test]
    fn bind_refuses_a_non_socket_file() {
        let path = tmp_socket("regular");
        std::fs::write(&path, b"not a socket").unwrap();
        let err = match PeerInbox::bind(&path) {
            Ok(_) => panic!("a regular file must not be clobbered"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket".to_vec());
        std::fs::remove_file(&path).unwrap();
    }

    /// #340 takeover-by-path: another session binds the same path after ours is removed. Our
    /// `Drop` must not unlink ITS socket — while a check that never fired would fail the control
    /// arm at the end (the node we DID create is still removed).
    #[test]
    fn drop_keeps_a_socket_another_session_bound_at_the_same_path() {
        let path = tmp_socket("takeover");
        let first = PeerInbox::bind(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let second = PeerInbox::bind(&path).unwrap();

        drop(first);
        UnixStream::connect(&path).expect("the second session's socket must survive");

        drop(second);
        assert!(!path.exists(), "the owner's own drop still unlinks");
    }

    /// #340: `SO_PEERCRED` is checked. The kernel always reports this process's real uid, so the
    /// expectation is perturbed to exercise the refusal: the peer is closed without a reply.
    #[test]
    fn a_connection_from_another_uid_is_refused() {
        let path = tmp_socket("cred");
        let inbox = PeerInbox::bind(&path).unwrap();
        let listener = inbox.listener.try_clone().unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            PeerInbox::handle_stream_from(stream, current_uid().wrapping_add(1), &|_f: Frame| {
                Frame::delivered()
            })
        });

        let mut stream = UnixStream::connect(&path).unwrap();
        // The refusal closes the socket before reading, so it races this write: if the close lands
        // first, `write_all` gets EPIPE; if the write lands first, the close discards the queued
        // bytes and the read below gets ECONNRESET rather than EOF. Both shapes ARE the refusal —
        // the only outcome that must never happen is an answer.
        let wrote = stream.write_all(&Frame::Ping.to_wire());
        let _ = stream.flush();
        let mut line = String::new();
        match BufReader::new(stream).read_line(&mut line) {
            Ok(0) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("a refused peer must not be answered: write={wrote:?} read={other:?}"),
        }
        assert!(line.is_empty(), "a refused peer got a reply: {line:?}");

        let err = handle
            .join()
            .unwrap()
            .expect_err("a foreign uid must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
