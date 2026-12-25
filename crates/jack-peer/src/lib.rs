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

#[cfg(unix)]
pub use client::connect_peer;
pub use client::{
    send, send_bytes_tracked, send_message, send_message_tracked, socket_path, Reply,
    RECEIPT_TIMEOUT,
};
pub use frame::Frame;
#[cfg(unix)]
pub use inbox::parent_is_acceptable;
pub use inbox::{PeerInbox, SocketIdentity};
pub use official::{
    envelope, from_mode, parse_receipt, OfficialEnvelope, OfficialMessage, OfficialReceipt,
    RELAY_NOTICE,
};
pub use registry::{
    clearance_of, discover, list_peers, official_registry_home, official_socket_dir,
    parse_locations, registered_reply, render_list, Clearance, Peer, PeerKind, PeerLocation,
    RegistryEntry, SessionEmbed, OFFICIAL_REGISTRY_DIR_NAMES, OFFICIAL_SOCKET_DIR_NAME,
    PEER_SOCKET_DIRS_KEYS,
};

/// The per-uid directory Jack binds its peer sockets under (#153 class 3, #384): the socket is
/// `<dir>/<pid>.sock`.
///
/// The base is the user's private runtime directory when the host has one — `$XDG_RUNTIME_DIR`,
/// else `/run/user/<uid>` — so the default dir is never inside a shared, attacker-pre-creatable
/// location like `/tmp` (#384). Only when neither exists (a systemd-less host) does it fall back
/// to `/tmp/jack-<uid>`, which [`inbox::PeerInbox::bind`] still refuses unless the directory is
/// owned by this uid and not group/world writable.
///
/// Jack's own namespace: it does NOT share the other runtime's own per-uid socket directory, so
/// the two runtimes bind distinct paths. Discovery still reads that runtime's registry (#749):
/// the paths differ, the address is the entry's own `messagingSocketPath`, and the wire is the
/// one protocol both speak.
#[must_use]
pub fn default_socket_dir(uid: u32) -> std::path::PathBuf {
    socket_dir_for(uid, runtime_base(uid).as_deref())
}

/// The private per-user runtime directory peer sockets go under, when this host has one.
///
/// `$XDG_RUNTIME_DIR` when it is set and actually a directory, else `/run/user/<uid>` when that
/// exists. Probed HERE and not inside [`socket_dir_for`], so the path helper stays pure and its
/// tests do not depend on what the machine running them happens to have.
fn runtime_base(uid: u32) -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let path = std::path::PathBuf::from(xdg);
        if path.is_dir() {
            return Some(path);
        }
    }
    let run_user = std::path::PathBuf::from(format!("/run/user/{uid}"));
    run_user.is_dir().then_some(run_user)
}

/// Where the peer sockets for `uid` go, given an already-resolved private runtime base (#384).
///
/// Pure: `runtime_dir` is a base the caller has already established is a directory
/// ([`runtime_base`]), so the only decision made here is "a private base, else `/tmp/jack-<uid>`
/// as before". Keeping the `is_dir` probe in the caller is what makes this deterministic: the
/// test for `socket_dir_for(1000, Some(Path::new("/run/user/1000")))` passes on a host with no
/// `/run/user/1000`, and `socket_dir_for(1000, None)` passes on one that has it.
#[must_use]
pub fn socket_dir_for(uid: u32, runtime_dir: Option<&std::path::Path>) -> std::path::PathBuf {
    match runtime_dir {
        Some(base) => base.join(format!("jack-{uid}")),
        None => std::path::PathBuf::from(format!("/tmp/jack-{uid}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #384: the socket dir is derived from a PRIVATE runtime base when one is available, and
    /// only falls back to `/tmp/jack-<uid>` when it is not. The helper takes the already-resolved
    /// base so the assertion is the same on a host with `/run/user/1000` and one without.
    #[test]
    fn socket_dir_for_prefers_the_runtime_dir() {
        assert_eq!(
            socket_dir_for(1000, Some(std::path::Path::new("/run/user/1000"))),
            std::path::PathBuf::from("/run/user/1000/jack-1000")
        );
        assert_eq!(
            socket_dir_for(1000, None),
            std::path::PathBuf::from("/tmp/jack-1000")
        );
    }

    /// The env-independent half of `default_socket_dir`: whatever base the host offers, it must
    /// end in `jack-<uid>` and never be a bare shared directory.
    #[test]
    fn default_socket_dir_ends_in_the_per_uid_name() {
        let dir = default_socket_dir(4242);
        assert_eq!(dir.file_name().unwrap(), "jack-4242");
    }

    /// End-to-end over a real bound socket: bind an inbox, connect as a client, send a message,
    /// receive the delivered receipt, and confirm the inbox saw exactly the frame that was sent.
    ///
    /// #384: the parent is created `0700` owned by this uid before binding. On a host with a
    /// private runtime dir `default_socket_dir` lands there; on a systemd-less host it still
    /// falls back to `/tmp/jack-<uid>`, and `bind` requires that directory to be `0700` too.
    #[test]
    fn message_round_trips_over_a_real_socket() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;

        let dir = default_socket_dir(std::process::id());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join(format!("jack-peer-e2e-{}.sock", std::process::id()));
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let addr = format!("uds:{}", path.display());

        std::thread::scope(|s| {
            s.spawn(|| {
                let stream = inbox.accept().unwrap();
                let on_message = move |f: Frame| tx.send(f).unwrap();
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
