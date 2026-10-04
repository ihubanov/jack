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
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use std::io;

/// A bound peer inbox at `path`.
///
/// Removes its socket file on drop (the reference's socket disappears when the process exits).
pub struct PeerInbox {
    path: PathBuf,
    listener: UnixListener,
}

impl PeerInbox {
    /// Bind a new inbox socket at `path`, creating the parent directory and setting mode `0600`.
    ///
    /// A stale socket file at `path` is removed first.
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // A leftover file from a crashed session would make bind() fail.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self { path, listener })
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
    pub fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().map(|(stream, _)| stream)
    }

    /// Serve connections on a background thread until the process exits.
    ///
    /// `on_message` is called for each [`Frame::Message`] and its return value is written back as
    /// the reply (the default being [`Frame::delivered`]).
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
    pub fn handle_stream<F>(stream: UnixStream, on_message: &F) -> io::Result<()>
    where
        F: Fn(Frame) -> Frame,
    {
        let mut writer = stream.try_clone()?;
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let reply = match Frame::parse(&line) {
                Ok(Frame::Ping) => Frame::Pong,
                Ok(Frame::Message { .. }) => on_message(Frame::parse(&line).unwrap()),
                // A client never legitimately sends pong/receipt; treat as unrecognised.
                Ok(_) | Err(_) => Frame::unrecognised(),
            };
            writer.write_all(&reply.to_wire())?;
            writer.flush()?;
        }
        Ok(())
    }
}

impl Drop for PeerInbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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
        let sent = Frame::message("peerA-zz", "hi", "uds:/tmp/claude-local-1000/1.sock");
        let reply = client::exchange(stream, &sent).unwrap();
        assert!(reply.is_delivered());
        assert_eq!(rx.recv().unwrap(), sent);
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
}
