//! The peer client: connect to a `uds:<path>` peer and exchange one frame.
//!
//! Observed (`docs/spec/peer/peer-message-frame.md` §1, §4): the wire address is the
//! **`uds:<socket-path>`** form that `ListPeers` returns (a bare name is *not* a wire address —
//! it goes to the file teammate inbox instead). The client connects and immediately writes the
//! frame; there is **no handshake**.

use crate::frame::Frame;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;

use std::io;

/// The transport does not exist on this target yet: an explicit refusal, never a silent no-op.
#[cfg(windows)]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "the peer transport is an AF_UNIX socket: not available on this platform yet (#365)",
    )
}

/// The socket path of a wire address: `uds:/path` → `/path`; a bare path is returned unchanged.
#[must_use]
pub fn socket_path(addr: &str) -> &str {
    addr.strip_prefix("uds:").unwrap_or(addr)
}

/// Whether `meta` describes a socket node this session may send to (#587).
///
/// Split out as a pure function so the foreign-owner refusal is testable without root: the test
/// perturbs the expected `uid`, as `inbox.rs`'s `parent_is_acceptable` tests do for the bind side.
///
/// The node must be a SOCKET (a symlink is refused — `symlink_metadata` does not follow it, so a
/// link aimed at another user's socket is caught here rather than redirecting the send), and it
/// must be owned by this session's uid. The owner check is what closes the `/tmp` hole the parent
/// check alone leaves: a root-owned sticky directory is an acceptable parent, so without this a
/// foreign socket planted in `/tmp` would pass the parent arm.
#[cfg(unix)]
pub fn node_is_acceptable(meta: &std::fs::Metadata, uid: u32, path: &Path) -> Result<(), String> {
    if !meta.file_type().is_socket() {
        return Err(format!(
            "{} is not a socket; refusing to send a peer message to it",
            path.display()
        ));
    }
    if meta.uid() != uid {
        return Err(format!(
            "{} is owned by uid {}, not this session's uid {uid}",
            path.display(),
            meta.uid()
        ));
    }
    Ok(())
}

/// Connect to the peer socket at `addr` after checking who owns it (#587).
///
/// The accept side authenticates every connecting peer by its kernel-reported uid (#340); this is
/// the mirror for the SEND direction. An address reaches the client from the model's `ListPeers`
/// output or a `uds:` path in a tool call, so a different local uid that can write the containing
/// directory could bind — or replace — the socket at that path and receive the operator's text and
/// the session's claimed `from` name. The server-side uid check does not help: it protects the
/// receiver from a foreign sender, not the sender from a foreign receiver.
///
/// So before a byte is written to the peer:
///
/// 1. the node at the path must be a **socket owned by this uid** ([`node_is_acceptable`]);
/// 2. its **parent directory** must be acceptable ([`crate::inbox::parent_is_acceptable`]) — owned
///    by this uid and not group/other writable, or a sticky dir owned by root or self;
/// 3. after connect, the **listener** must have this session's uid, as the kernel reports it for
///    this connection (`SO_PEERCRED` on Linux, `getpeereid(2)` on macOS) — refused with
///    [`io::ErrorKind::PermissionDenied`] otherwise.
#[cfg(unix)]
pub fn connect_peer(addr: &str) -> io::Result<UnixStream> {
    use crate::inbox::{authorize_peer, current_uid, parent_is_acceptable};

    let path = Path::new(socket_path(addr));
    let uid = current_uid();

    let meta = std::fs::symlink_metadata(path)?;
    node_is_acceptable(&meta, uid, path).map_err(|reason| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to send: {reason}"),
        )
    })?;

    // A bare relative name has an empty parent; treat it as the current directory so the check is
    // still made rather than skipped.
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let parent_meta = std::fs::symlink_metadata(parent)?;
    parent_is_acceptable(&parent_meta, uid, parent).map_err(|reason| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to send to {}: {reason}", path.display()),
        )
    })?;

    let stream = UnixStream::connect(path)?;
    // Post-connect: the credential of the process listening on the other end is the one the kernel
    // reports for this connection. A socket that changed hands between the stat and the connect is
    // caught here.
    authorize_peer(&stream, uid)?;
    Ok(stream)
}

/// The default wait for a peer's receipt reply (#749).
///
/// A peer that acknowledges a `message` does so with a `receipt` **in the same read**: it answers
/// as soon as it has seen the frame, so the reply never needs to wait. A stock session of the
/// official runtime was observed to accept the frame and reply with **nothing** (#749 probe,
/// fixture `peer/foreign-wire-probe.log`: no bytes in 30 s), and the pre-#749 reader had no
/// timeout, so such a send blocked the caller forever. This bound turns "it will never answer"
/// into a reported outcome instead of a hang.
pub const RECEIPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Write `frame` on `stream` and read back the single reply frame, giving up after
/// [`RECEIPT_TIMEOUT`].
///
/// The reply is one newline-terminated frame (`pong` for a `ping`; a `receipt` for a message or an
/// unknown frame). A peer that never answers yields [`io::ErrorKind::TimedOut`] — distinct from a
/// closed connection, because "accepted and silent" is a different fact from "not there".
#[cfg(unix)]
pub fn exchange(stream: UnixStream, frame: &Frame) -> io::Result<Frame> {
    exchange_raw(stream, &frame.to_wire())
}

/// Write raw bytes (a pre-encoded frame line) and read back the reply frame, bounded by
/// [`RECEIPT_TIMEOUT`] on the read.
#[cfg(unix)]
pub fn exchange_raw(stream: UnixStream, bytes: &[u8]) -> io::Result<Frame> {
    let line = exchange_line(stream, bytes)?;
    Frame::parse(&line).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Write raw bytes and return the reply LINE unparsed, bounded by [`RECEIPT_TIMEOUT`] on the read.
///
/// Split out for the official runtime (#844): it replies with its own receipt object, which is not
/// a [`Frame`], so parsing here would discard a perfectly good acknowledgement.
#[cfg(unix)]
pub fn exchange_line(stream: UnixStream, bytes: &[u8]) -> io::Result<String> {
    let mut writer = stream.try_clone()?;
    writer.write_all(bytes)?;
    writer.flush()?;

    // The bound applies to the READ only: a write that the peer accepted must not be reported as
    // a failure just because the acknowledgement did not arrive.
    stream.set_read_timeout(Some(RECEIPT_TIMEOUT))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer closed without a reply",
        ));
    }
    Ok(line)
}

/// What came back after a frame was written to a peer (#749).
///
/// Three outcomes were **observed** on this machine, and they are deliberately distinct facts:
///
/// - [`Reply::Frame`] — the peer answered (Jack→Jack, and a self-hosted runtime's sockets: a
///   `{"type":"receipt","status":"delivered"}` line, or `pong` for a ping).
/// - [`Reply::Silent`] — the peer **accepted** the bytes and sent nothing before the deadline.
///   Observed against a stock session of the official runtime (#749 probe: no bytes in 30 s),
///   which its own `ListPeers` description predicts ("expect no read receipt, because official
///   sessions do not acknowledge"). Delivery is therefore **unverified**, not failed.
/// - [`Reply::Closed`] — the peer accepted the bytes and closed without replying.
/// - [`Reply::Unparsed`] — the peer replied, but not with a Jack [`Frame`] (#844). The official
///   runtime's `{"success":true,…}` send receipt is exactly this: a real, positive reply that
///   [`Frame::parse`] rejects because it carries no `type`. Folding it into an `Err` (as the
///   shared path does) is what made a successful send read as an unreachable peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The peer's reply frame.
    Frame(Frame),
    /// The peer replied with a line that is not a Jack frame; the raw text is kept for the caller
    /// that knows its own wire.
    Unparsed(String),
    /// The bytes were written; no reply arrived within [`RECEIPT_TIMEOUT`].
    Silent,
    /// The bytes were written; the peer closed the connection without a reply.
    Closed,
}

/// Connect to `addr`, send a message, and report what came back — including "nothing".
///
/// This is [`send_message`] with the absence of a receipt preserved instead of collapsed into an
/// error: a refusal to connect is still an `Err`, because that is a different fact again.
pub fn send_message_tracked(
    addr: &str,
    from: impl Into<String>,
    text: impl Into<String>,
    reply_to: impl Into<String>,
) -> io::Result<Reply> {
    #[cfg(unix)]
    {
        let stream = connect_peer(addr)?;
        tracked_exchange(stream, &Frame::message(from, text, reply_to))
    }
    #[cfg(windows)]
    {
        let _ = (addr, from, text, reply_to);
        Err(unsupported())
    }
}

/// Write `frame` and read its reply, mapping the two no-reply shapes to [`Reply`].
#[cfg(unix)]
pub fn tracked_exchange(stream: UnixStream, frame: &Frame) -> io::Result<Reply> {
    tracked_exchange_bytes(stream, &frame.to_wire())
}

/// Write pre-encoded wire bytes and read the reply, mapping the two no-reply shapes to [`Reply`].
///
/// This is the seam the **official** runtime needs (#749): its envelope is not a [`Frame`], so the
/// bytes are built by [`crate::official`] and handed over already encoded.
///
/// #844: a reply that does not parse as a [`Frame`] is [`Reply::Unparsed`], not an `Err`. The
/// official runtime's `{"success":true,…}` receipt is exactly that, and treating it as an error
/// made a delivered message look unreachable.
#[cfg(unix)]
pub fn tracked_exchange_bytes(stream: UnixStream, bytes: &[u8]) -> io::Result<Reply> {
    match exchange_line(stream, bytes) {
        Ok(line) => Ok(match Frame::parse(&line) {
            Ok(frame) => Reply::Frame(frame),
            Err(_) => Reply::Unparsed(line),
        }),
        Err(err)
            if err.kind() == io::ErrorKind::TimedOut || err.kind() == io::ErrorKind::WouldBlock =>
        {
            Ok(Reply::Silent)
        }
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(Reply::Closed),
        Err(err) => Err(err),
    }
}

/// Connect to `addr`, write pre-encoded bytes, and report what came back (#749).
pub fn send_bytes_tracked(addr: &str, bytes: &[u8]) -> io::Result<Reply> {
    #[cfg(unix)]
    {
        let stream = connect_peer(addr)?;
        tracked_exchange_bytes(stream, bytes)
    }
    #[cfg(windows)]
    {
        let _ = (addr, bytes);
        Err(unsupported())
    }
}

/// Connect to `addr` and send a message, returning the peer's reply (expected: a `receipt`).
pub fn send_message(
    addr: &str,
    from: impl Into<String>,
    text: impl Into<String>,
    reply_to: impl Into<String>,
) -> io::Result<Frame> {
    #[cfg(unix)]
    {
        let stream = connect_peer(addr)?;
        exchange(stream, &Frame::message(from, text, reply_to))
    }
    #[cfg(windows)]
    {
        let _ = (addr, from, text, reply_to);
        Err(unsupported())
    }
}

/// Connect to `addr`, write a frame, and read the reply.
pub fn send(addr: &str, frame: &Frame) -> io::Result<Frame> {
    #[cfg(unix)]
    {
        let stream = connect_peer(addr)?;
        exchange(stream, frame)
    }
    #[cfg(windows)]
    {
        let _ = (addr, frame);
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uds_prefix_is_stripped() {
        assert_eq!(socket_path("uds:/tmp/x/1.sock"), "/tmp/x/1.sock");
        assert_eq!(socket_path("/tmp/x/1.sock"), "/tmp/x/1.sock");
    }

    /// A fresh private `0700` directory owned by this uid — the parent shape #384/#587 requires.
    /// The name is kept SHORT: `sun_path` is 104 bytes and a deep `$TMPDIR` plus a long tag pushes
    /// the socket over the limit.
    #[cfg(unix)]
    fn private_dir(tag: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jc{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// #587 RED: a socket owned by another uid must be refused by the CLIENT before a byte is
    /// written. Fed through the pure seam (`node_is_acceptable`) with a perturbed expected uid,
    /// the same trick `inbox.rs` uses for the bind-side owner check — the kernel always reports
    /// this process's real uid, so the expectation is what is moved.
    #[test]
    #[cfg(unix)]
    fn a_foreign_owned_socket_is_refused() {
        let dir = private_dir("foreign");
        let path = dir.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let other = crate::inbox::current_uid().wrapping_add(1);

        let reason = node_is_acceptable(&meta, other, &path)
            .expect_err("a socket owned by another uid must be refused");
        assert!(
            reason.contains("owned by uid") && reason.contains(&other.to_string()),
            "the refusal must name the owner, got {reason:?}"
        );

        // The control arm: with this session's real uid the very same node is acceptable.
        node_is_acceptable(&meta, crate::inbox::current_uid(), &path)
            .expect("our own socket is acceptable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A socket bound inside a group/world-writable parent is refused before connecting: another
    /// local user can swap the node there. The listener is bound directly (not through
    /// `PeerInbox::bind`, which would refuse the same parent on the bind side).
    #[test]
    #[cfg(unix)]
    fn connect_refuses_a_socket_in_a_writable_parent() {
        use std::os::unix::fs::PermissionsExt;
        let parent = private_dir("shared");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = parent.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();

        let err = connect_peer(&format!("uds:{}", path.display()))
            .expect_err("a writable parent must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "got {err:?}");
        let message = err.to_string();
        assert!(
            message.contains(&parent.display().to_string()),
            "the refusal must name the parent, got {message:?}"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// A symlink at the address is refused rather than followed: following it would silently
    /// redirect the send to whatever socket it points at.
    #[test]
    #[cfg(unix)]
    fn connect_refuses_a_symlink() {
        let dir = private_dir("link");
        let real = dir.join("real.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&real).unwrap();
        let link = dir.join("link.sock");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = connect_peer(&format!("uds:{}", link.display()))
            .expect_err("a symlink must not be followed");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "got {err:?}");
        assert!(err.to_string().contains("not a socket"), "got {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plain file at the address is refused with a message naming the path.
    #[test]
    #[cfg(unix)]
    fn connect_refuses_a_regular_file() {
        let dir = private_dir("file");
        let path = dir.join("not.sock");
        std::fs::write(&path, b"not a socket").unwrap();

        let err = connect_peer(&format!("uds:{}", path.display()))
            .expect_err("a regular file must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "got {err:?}");
        assert!(err.to_string().contains("not a socket"), "got {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The control arm #587 needs: a real inbox socket owned by this uid under a `0700` parent is
    /// still connectable, and `SO_PEERCRED`/`getpeereid` accepts the listener. A check that
    /// refused everything would pass the four refusals above and break every send.
    #[test]
    #[cfg(unix)]
    fn connect_accepts_our_own_inbox_socket() {
        use std::sync::mpsc;
        let dir = private_dir("ok");
        let path = dir.join("ok.sock");
        let inbox = crate::inbox::PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();

        std::thread::scope(|s| {
            s.spawn(|| {
                let stream = inbox.accept().unwrap();
                let on_message = move |f: Frame| tx.send(f).unwrap();
                crate::inbox::PeerInbox::handle_stream(stream, &on_message).unwrap();
            });
            let reply = send_message(
                &format!("uds:{}", path.display()),
                "peerB-zz",
                "HELLO-587",
                "uds:/tmp/jack-1000/9.sock",
            )
            .expect("our own inbox must be reachable");
            assert!(reply.is_delivered(), "got {reply:?}");
        });

        assert_eq!(
            rx.recv().unwrap(),
            Frame::message("peerB-zz", "HELLO-587", "uds:/tmp/jack-1000/9.sock")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #840 v4 M1 RED: two identical sends through the real sender are BOTH delivered, and the
    /// production wire carries no id.
    ///
    /// The decision on M1 is to remove the content-derived dedupe: two real sends of the same text
    /// ("yes", a repeated status) must never be collapsed, and the 120 s window decided it
    /// invisibly — both copies came back `Delivered`, so nothing could tell one had been swallowed.
    /// The duplicates #775 chased came from the false timeout, and #840 fixed that timeout; no
    /// transport retry re-presents an id, so nothing is left to match on.
    #[test]
    #[cfg(unix)]
    fn two_identical_sends_through_the_real_sender_are_both_delivered() {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::mpsc;
        let dir = private_dir("resend");

        // PHASE A: a raw listener records what the REAL sender puts on the wire, so the assertion
        // is about production and not about a fixture.
        let raw = dir.join("raw.sock");
        let listener = std::os::unix::net::UnixListener::bind(&raw).unwrap();
        let (wire_tx, wire_rx) = mpsc::channel();
        let raw_handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                wire_tx.send(line).unwrap();
                writer.write_all(&Frame::delivered().to_wire()).unwrap();
                writer.flush().unwrap();
            }
        });

        let addr = format!("uds:{}", raw.display());
        for _ in 0..2 {
            assert!(
                matches!(
                    send_message_tracked(
                        &addr,
                        "peerB-zz",
                        "DUPE-840",
                        "uds:/tmp/jack-1000/9.sock"
                    )
                    .unwrap(),
                    Reply::Frame(_)
                ),
                "each send must be receipted"
            );
        }
        raw_handle.join().unwrap();

        // The wire is byte-identical to the observed capture: no `msgId` at all.
        for _ in 0..2 {
            let line = wire_rx.recv().unwrap();
            assert!(
                !line.contains("msgId"),
                "the production send must carry no id, got {line:?}"
            );
            assert!(
                matches!(Frame::parse(&line).unwrap(), Frame::Message { .. }),
                "still a message frame, got {line:?}"
            );
        }

        // PHASE B: both identical sends against a real inbox are DELIVERED — the point of M1.
        let path = dir.join("in.sock");
        let inbox = crate::inbox::PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        inbox.serve(move |f: Frame| {
            let _ = tx.send(f);
        });

        let addr = format!("uds:{}", path.display());
        for _ in 0..2 {
            assert!(
                matches!(
                    send_message_tracked(&addr, "peerB-zz", "DUPE-840", "uds:/tmp/jack-1000/9.sock")
                        .unwrap(),
                    Reply::Frame(frame) if frame.is_delivered()
                ),
                "the resend must still be receipted, or the sender keeps retrying"
            );
        }

        for i in 0..2 {
            match rx.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(Frame::Message { text, .. }) => {
                    assert_eq!(text, "DUPE-840", "copy {i} must carry the body");
                }
                other => panic!("identical copy {i} must be delivered, got {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
