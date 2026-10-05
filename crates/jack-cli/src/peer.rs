//! Held-session peer bootstrap: bind the unix-socket inbox and publish the registry entry.
//!
//! The held session (`--input-format stream-json`, #96) is the mode that keeps a peer inbox
//! bound for the session's lifetime (`docs/spec/peer/peering.md` §1). This module is the
//! launch wiring jack-cli owns; the transport itself is `jack-peer` (#85). It reproduces the
//! two observed artifacts of that lifetime:
//!
//! - **the socket** `<socket-dir>/<pid>.sock`, mode `0600`, served with `ping` → `pong`, the
//!   #83 `message` frame (acked `receipt`/`delivered`/`default`), and
//!   `receipt`/`error`/`unrecognised frame` for anything else (`peering.md` §3,
//!   `peer-message-frame.md` §2–§3);
//! - **the discovery entry** `<config-home>/sessions/<pid>.json` carrying
//!   `messagingSocketPath` (§2). Only the observed fields are written; `name`/`agentId` are
//!   present only on *established-home* entries and no name is available at launch, so they
//!   are omitted (not invented).
//!
//! Wire contract: `docs/spec/peer/peering.md` (#9) + `docs/spec/peer/peer-message-frame.md`
//! (#83).

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use jack_peer::registry::write_entry;
use jack_peer::{default_socket_dir, Frame, PeerInbox, RegistryEntry};

use std::io;

/// A held session's bound peer inbox plus the registry entry that points at it.
///
/// The socket is served on a background thread for the process lifetime; [`SessionPeer::cleanup`]
/// unlinks both the socket and the registry entry (the reference unlinks on exit).
#[derive(Clone)]
pub struct SessionPeer {
    socket_path: PathBuf,
    registry_path: PathBuf,
}

impl SessionPeer {
    /// Bind the inbox at `<socket-dir>/<pid>.sock`, start serving it, and write
    /// `<config-home>/sessions/<pid>.json`.
    ///
    /// `session_id` is the session UUID (`RegistryEntry.sessionId`); `cwd` is the launch working
    /// directory. The socket dir is the observed per-uid `/tmp/claude-local-<uid>`.
    pub fn bind(config_home: &Path, session_id: &str, cwd: &Path) -> io::Result<Self> {
        let pid = std::process::id();
        let socket_path = PeerInbox::socket_path(default_socket_dir(current_uid()), pid);
        let inbox = PeerInbox::bind(&socket_path)?;

        let entry = RegistryEntry {
            pid,
            session_id: session_id.to_owned(),
            cwd: cwd.display().to_string(),
            started_at: now_ms(),
            kind: "interactive".to_owned(),
            entrypoint: "cli".to_owned(),
            messaging_socket_path: socket_path.display().to_string(),
            name: None,
            agent_id: None,
        };
        let registry_path = write_entry(config_home, &entry)?;

        // Serve for the process lifetime. The returned handle is dropped: the thread detaches and
        // keeps the listener (and its socket file) alive; `cleanup` removes the name on exit.
        inbox.serve(|_message| Frame::delivered());

        Ok(Self {
            socket_path,
            registry_path,
        })
    }

    /// Unlink the socket and the registry entry (the observed exit behavior).
    pub fn cleanup(&self) {
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.registry_path);
    }
}

/// The current process's uid, for the observed per-uid socket dir `/tmp/claude-local-<uid>`.
///
/// Read from `/proc/self` (owned by the effective uid) rather than pulling in `libc`; the gate
/// design pins Linux/unix-socket (`docs/gates/m6-peer-gate.md` §6).
fn current_uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(0)
}

/// Epoch-milliseconds (`RegistryEntry.startedAt`).
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
