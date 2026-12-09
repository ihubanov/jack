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
use std::os::unix::net::UnixStream;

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
        let stream = UnixStream::connect(socket_path(addr))?;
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
        let stream = UnixStream::connect(socket_path(addr))?;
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
        let stream = UnixStream::connect(socket_path(addr))?;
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
        let stream = UnixStream::connect(socket_path(addr))?;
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
}
