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
//!   `messagingSocketPath` (§2). Only the observed fields are written; `agentId` is omitted (no
//!   agent id is available at launch — not invented), and `name` is present only when the session
//!   was launched with `--name <n>` (#142), which is exactly the identity a workspace manager and
//!   the board address it by.
//!
//! Wire contract: `docs/spec/peer/peering.md` (#9) + `docs/spec/peer/peer-message-frame.md`
//! (#83).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use jack_core::UdsTransport;
use jack_peer::registry::{entry_path, write_entry};
use jack_peer::{default_socket_dir, Frame, PeerInbox, RegistryEntry, SocketIdentity};

use std::io;

/// The held session's own peering identity: the sender name it puts on the wire and the
/// `uds:<path>` a peer should reply to. Resolved when the inbox binds, then read by
/// [`SessionUdsTransport`] on each outbound `SendMessage to:"uds:…"`.
#[derive(Clone, Debug)]
pub struct PeerIdentity {
    /// The sender's session name (`Frame.from`).
    pub name: String,
    /// This session's bound inbox socket path.
    pub socket_path: PathBuf,
}

/// The `uds:<path>` transport for `SendMessage`, backed by [`jack_peer`] (#85).
///
/// Holds the [`PeerIdentity`] in a [`OnceLock`] because the runner is built before the inbox
/// binds; after binding, every outbound message uses this session's own name and `replyTo`.
pub struct SessionUdsTransport {
    identity: Arc<OnceLock<PeerIdentity>>,
}

impl SessionUdsTransport {
    /// A transport that reads its identity from `identity` once the inbox has bound.
    pub fn new(identity: Arc<OnceLock<PeerIdentity>>) -> Self {
        Self { identity }
    }
}

impl UdsTransport for SessionUdsTransport {
    fn deliver(&self, socket_path: &str, text: &str) -> Result<(), String> {
        let identity = self.identity.get().ok_or_else(|| {
            "no peer inbox is bound for this session; cannot route a uds: message".to_string()
        })?;
        let addr = format!("uds:{socket_path}");
        let reply_to = format!("uds:{}", identity.socket_path.display());
        // The #83 message frame, written immediately; wait for the single receipt reply.
        match jack_peer::send_message(&addr, &identity.name, text, &reply_to) {
            Ok(reply) if reply.is_delivered() => Ok(()),
            Ok(reply) => Err(format!("peer did not ack delivery: {reply:?}")),
            Err(err) => Err(format!("peer unreachable at {addr}: {err}")),
        }
    }
}

/// A held session's bound peer inbox plus the registry entry that points at it.
///
/// The socket is served on a background thread for the process lifetime; [`SessionPeer::cleanup`]
/// unlinks both the socket and the registry entry on exit — the socket only while the path still
/// names the node this session created (#340).
#[derive(Clone)]
pub struct SessionPeer {
    socket_path: PathBuf,
    registry_path: PathBuf,
    /// The socket node this session bound, shared with every clone: the signal path arms a clone
    /// BEFORE `bind` (#329), so the inode has to be published through a cell all clones see.
    socket_identity: Arc<OnceLock<SocketIdentity>>,
}

impl SessionPeer {
    /// The two paths this session owns, resolved WITHOUT creating either (#329).
    ///
    /// [`SessionPeer::bind`] is handed the same pair; this exists so `run_held` can arm the
    /// signal cleanup BEFORE the inbox exists. The arm needs no bound socket — [`cleanup`] only
    /// unlinks, and unlinking a file that was never created is a no-op — so ordering it first
    /// makes the peer-visible invariant true: a socket or discovery entry that exists always has
    /// an armed owner that unlinks it. Armed after the bind instead, a Ctrl-C in the startup
    /// window was owned by the `sage_node` re-raise path, which left both behind.
    ///
    /// [`cleanup`]: SessionPeer::cleanup
    #[must_use]
    pub fn paths(config_home: &Path, socket_path: Option<&Path>) -> Self {
        let pid = std::process::id();
        Self {
            socket_path: socket_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PeerInbox::socket_path(default_socket_dir(current_uid()), pid)),
            registry_path: entry_path(config_home, pid),
            socket_identity: Arc::new(OnceLock::new()),
        }
    }

    /// Bind the inbox at [`SessionPeer::paths`]'s socket path, start serving it, and write
    /// `<config-home>/sessions/<pid>.json`.
    ///
    /// Consuming `self` is what keeps the #329 ordering safe: the signal arm is cloned from the
    /// SAME value before `bind`, and the bound node's identity is published into the cell both
    /// clones share, so a Ctrl-C after the socket exists still unlinks it.
    ///
    /// `session_id` is the session UUID (`RegistryEntry.sessionId`); `cwd` is the launch working
    /// directory; `name` is the session's `--name` identity (#142), or `None` when not given.
    ///
    /// `on_message` is called for every inbound `message` frame after the transport ack — the
    /// observed receive path acknowledges `delivered` **and** journals the frame as a
    /// `<peer-message …>` user record. The ack is written regardless, so a journaling failure is
    /// reported by `on_message` (to stderr) rather than silently masquerading as a lost peer.
    pub fn bind(
        mut self,
        config_home: &Path,
        session_id: &str,
        cwd: &Path,
        name: Option<String>,
        on_message: impl Fn(Frame) + Send + 'static,
    ) -> io::Result<Self> {
        let pid = std::process::id();
        // The path (#168 `--messaging-socket-path`, or the per-uid default) was resolved by
        // `paths`; `PeerInbox::bind` creates its parent and refuses to clobber a live inbox.
        let socket_path = self.socket_path.clone();
        let inbox = PeerInbox::bind(&socket_path)?;
        // Publish the bound node's identity first: `cleanup` only unlinks while the path still
        // names THIS node, and a peer that can see the socket must already have an owner (#340).
        let _ = self.socket_identity.set(inbox.identity());

        let entry = RegistryEntry {
            pid,
            session_id: session_id.to_owned(),
            cwd: cwd.display().to_string(),
            started_at: now_ms(),
            kind: "interactive".to_owned(),
            entrypoint: "cli".to_owned(),
            messaging_socket_path: socket_path.display().to_string(),
            // `--name <n>` (#142) is the session's reported identity: written into the discovery
            // entry so a workspace manager and the board can address the session by name. Absent
            // without it (`None`), as a no-name launch is.
            name,
            agent_id: None,
        };
        self.registry_path = write_entry(config_home, &entry)?;

        // Serve for the process lifetime. The returned handle is dropped: the thread detaches and
        // keeps the listener (and its socket file) alive; `cleanup` removes the name on exit.
        // Only `message` frames reach `on_message` (the inbox answers ping/unknown itself).
        //
        // Unix only, matching the `PeerInbox::serve` it calls: the inbox is an AF_UNIX socket, so
        // on any other target `PeerInbox::bind` above has already refused with `Unsupported`
        // (#365) and there is no listener to serve. Gating the CALL — rather than adding a
        // Windows `serve` that returns without serving — is what keeps that refusal honest: a
        // stub would report a served inbox on a host where none can exist.
        #[cfg(unix)]
        inbox.serve(move |frame| {
            on_message(frame);
            Frame::delivered()
        });
        // No serve call consumes the callback on the refusing targets. The `?` above returns
        // before this point at runtime; this keeps the parameter used so `-D warnings` stays
        // clean.
        #[cfg(not(unix))]
        let _ = on_message;

        Ok(self)
    }

    /// This session's bound inbox socket path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Unlink the socket and the registry entry (the observed exit behavior).
    ///
    /// The socket is unlinked only while the path still names the node this session bound: if
    /// another session has since taken the path over, its socket must survive (#340). Armed
    /// before `bind` (#329), the cell is empty and there is no node to own yet.
    pub fn cleanup(&self) {
        if self
            .socket_identity
            .get()
            .is_some_and(|identity| identity.still_at(&self.socket_path))
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let _ = std::fs::remove_file(&self.registry_path);
    }
}

/// The current process's effective uid, for Jack's per-uid socket dir `/tmp/jack-<uid>`.
///
/// `geteuid(2)` works on every unix (#357 S3). The `/proc/self` read this used to do is
/// Linux-only and fell back to `0` elsewhere, which put every macOS session in `/tmp/jack-0`.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Windows has no uid. The per-uid socket dir is a unix convention and the peer inbox is not
/// available on Windows yet (#365); this only keeps the path computation total.
#[cfg(windows)]
fn current_uid() -> u32 {
    0
}

/// Epoch-milliseconds (`RegistryEntry.startedAt`).
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn scratch_socket(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("jack-cli-peer-{tag}-{}.sock", std::process::id()))
    }

    /// #340: the signal path holds a CLONE armed before `bind`, and `cleanup` is called on that
    /// clone — the identity has to travel through both. Once another session has taken the path
    /// over, cleanup must leave the new socket alone.
    #[test]
    fn cleanup_keeps_a_socket_another_session_bound_at_the_same_path() {
        let home = std::env::temp_dir().join(format!("jack-cli-peer-home-{}", std::process::id()));
        let socket = scratch_socket("cleanup-takeover");
        let peer = SessionPeer::paths(&home, Some(&socket))
            .bind(&home, "session-340", Path::new("/"), None, |_f| {})
            .unwrap();
        // The armed signal clone is what exits; the bound value is only one of the clones.
        let armed = peer.clone();
        assert!(socket.exists(), "bind created the socket");

        // Takeover: our node is removed and another session binds the same path.
        std::fs::remove_file(&socket).unwrap();
        let other = PeerInbox::bind(&socket).unwrap();

        armed.cleanup();
        std::os::unix::net::UnixStream::connect(&socket)
            .expect("cleanup must not unlink a socket this session did not create");

        drop(other);
        drop(peer);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn uds_transport_sends_the_frame_and_requires_the_delivered_receipt() {
        let target = scratch_socket("target");
        let own = scratch_socket("own");
        let inbox = PeerInbox::bind(&target).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = inbox.serve(move |frame| {
            tx.send(frame).unwrap();
            Frame::delivered()
        });

        let identity = Arc::new(OnceLock::new());
        identity
            .set(PeerIdentity {
                name: "peerC-yj".into(),
                socket_path: own.clone(),
            })
            .unwrap();
        let transport = SessionUdsTransport::new(identity);

        transport
            .deliver(target.to_str().unwrap(), "HELLO-FROM-A-PROBE")
            .expect("delivered");

        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            got,
            Frame::message(
                "peerC-yj",
                "HELLO-FROM-A-PROBE",
                &format!("uds:{}", own.display())
            )
        );

        // No identity bound => a clean failure, never a silent drop.
        let unbound = SessionUdsTransport::new(Arc::new(OnceLock::new()));
        assert!(unbound.deliver("/tmp/whatever.sock", "x").is_err());

        // Unreachable socket => an error, not a fake success.
        assert!(transport.deliver("/nonexistent/nope.sock", "x").is_err());

        drop(handle); // socket file is unlinked by the inbox's Drop
    }
}
