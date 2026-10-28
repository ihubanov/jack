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

/// Write `frame` on `stream` and read back the single reply frame.
///
/// The reply is one newline-terminated frame (`pong` for a `ping`; a `receipt` for a message or an
/// unknown frame). Taking the `UnixStream` by value keeps the call self-contained.
#[cfg(unix)]
pub fn exchange(stream: UnixStream, frame: &Frame) -> io::Result<Frame> {
    exchange_raw(stream, &frame.to_wire())
}

/// Write raw bytes (a pre-encoded frame line) and read back the reply frame.
#[cfg(unix)]
pub fn exchange_raw(stream: UnixStream, bytes: &[u8]) -> io::Result<Frame> {
    let mut writer = stream.try_clone()?;
    writer.write_all(bytes)?;
    writer.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer closed without a reply",
        ));
    }
    Frame::parse(&line).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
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
