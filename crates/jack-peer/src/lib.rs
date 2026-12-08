//! # jack-peer — the peer transport (wire-compatible unix-socket messaging)
//!
//! Issue #85 (M6). Jack's sessions speak the **same** unix-domain-socket wire as the upstream
//! peer tool, byte-for-byte, so a Jack session and an upstream session can message
//! each other (the M6 gate, #82).
//!
//! ## What this reproduces (observed)
//!
//! From `docs/spec/peer/peer-message-frame.md` (sender-side capture) and
//! `docs/spec/peer/peering.md` §1–§3 (transport/registry):
//!
//! - **Inbox**: a session binds `<socket-dir>/<pid>.sock`, mode `0600` ([`inbox::PeerInbox`]).
//! - **Framing**: newline-delimited JSON, one object per line, with a `type` field ([`frame::Frame`]).
//! - **Message**: `{"type":"message","from","text","replyTo","senderBypasses"}`; ack
//!   `{"type":"receipt","status":"delivered","reason":"default"}`.
//! - **Ping**: `{"type":"ping"}` → `{"type":"pong"}`; unknown type → `receipt`/`error`/
//!   `unrecognised frame`.
//! - **No handshake**: connect, then write immediately ([`client`]).
//!
//! ## What is held (NOT reproduced — `peer-message-frame.md` §5)
//!
//! The meaning of `senderBypasses`, the reply frame, the `--name` name-derivation, and the
//! cross-provider (`official`) `peering/export-log.jsonl` path. Held rather than guessed; a
//! guess belongs in the spec as an open question, not in this crate.
//!
//! ## Layers
//!
//! This crate is the **raw socket transport** and its **discovery** ([`registry`], #86). The
//! teammate **file inbox** (`<config-home>/teams/<team>/inboxes/<name>.json`) and `SendMessage`
//! addressing live in `jack-core` (`team.rs`); `uds:<path>` addresses are the one input that
//! routes *here*. Discovery (`sessions/<pid>.json`, `ListPeers`) is PID-liveness gated — see
//! [`registry::list_peers`].

#![deny(missing_docs)]

pub mod client;
pub mod frame;
pub mod inbox;
pub mod official;
pub mod registry;

pub use client::{
    send, send_bytes_tracked, send_message, send_message_tracked, socket_path, Reply,
    RECEIPT_TIMEOUT,
};
pub use frame::Frame;
pub use inbox::{PeerInbox, SocketIdentity};
pub use official::{
    envelope, from_mode, parse_receipt, OfficialEnvelope, OfficialMessage, OfficialReceipt,
    RELAY_NOTICE,
};
pub use registry::{
    clearance_of, discover, list_peers, official_registry_home, official_socket_dir,
    parse_locations, render_list, Clearance, Peer, PeerKind, PeerLocation, RegistryEntry,
    OFFICIAL_REGISTRY_DIR_NAMES, OFFICIAL_SOCKET_DIR_NAME, PEER_SOCKET_DIRS_KEYS,
};

/// The per-uid directory Jack binds its peer sockets under: `/tmp/jack-<uid>`. The socket is
/// `<dir>/<pid>.sock`. Jack's own namespace (#153 class 3) — it does NOT share the other runtime's
/// own per-uid socket directory, so the two runtimes bind distinct paths. Discovery still reads
/// that runtime's registry (#749): the paths differ, the address is the entry's own
/// `messagingSocketPath`, and the wire is the one protocol both speak.
#[must_use]
pub fn default_socket_dir(uid: u32) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/jack-{uid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end over a real bound socket: bind an inbox, connect as a client, send a message,
    /// receive the delivered receipt, and confirm the inbox saw exactly the frame that was sent.
    #[test]
    fn message_round_trips_over_a_real_socket() {
        use std::sync::mpsc;

        let path = default_socket_dir(std::process::id())
            .join(format!("jack-peer-e2e-{}.sock", std::process::id()));
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let addr = format!("uds:{}", path.display());

        std::thread::scope(|s| {
            s.spawn(|| {
                let stream = inbox.accept().unwrap();
                let on_message = move |f: Frame| {
                    tx.send(f).unwrap();
                    Frame::delivered()
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            });
            let reply =
                send_message(&addr, "peerA-zz", "HELLO-E2E", "uds:/tmp/jack-1000/1.sock").unwrap();
            assert!(reply.is_delivered(), "got {reply:?}");
        });

        assert_eq!(
            rx.recv().unwrap(),
            Frame::message("peerA-zz", "HELLO-E2E", "uds:/tmp/jack-1000/1.sock")
        );
    }
}
