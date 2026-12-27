//! Peer bootstrap: bind the unix-socket inbox and publish the registry entry.
//!
//! The held session (`--input-format stream-json`, #96) and, since #534, the interactive launch
//! both keep a peer inbox bound for the session's lifetime (`docs/spec/peer/peering.md` §1). This
//! module is the launch wiring jack-cli owns; the transport itself is `jack-peer` (#85). It
//! reproduces the two observed artifacts of that lifetime:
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

// #756: the `geteuid` wrapper lives in the ungated `peer_locations` module so the egress surface a
// bare build tests and this launch wiring share ONE definition.
use crate::peer_locations::current_uid;

use std::io;

/// The session's own peering identity: the sender name it puts on the wire and the
/// `uds:<path>` a peer should reply to. Resolved when the inbox binds, then read by
/// [`SessionUdsTransport`] on each outbound `SendMessage to:"uds:…"`.
///
/// #841: the NAME is behind a lock, because the identity itself lives in a `OnceLock` that can be
/// filled exactly once, while the name is not a launch constant — `/rename` changes it, and a
/// `/resume` switch moves this window onto a session with a different title. Frozen at the launch
/// spelling, the wire disagreed with the header and with the registry, so a receiver was told a
/// message came from `appium-mcp-2c` while every surface on the sender said `squire-dev`.
#[derive(Debug)]
pub struct PeerIdentity {
    /// The sender's session name (`Frame.from`).
    name: std::sync::RwLock<String>,
    /// This session's bound inbox socket path.
    pub socket_path: PathBuf,
}

/// A clone copies the CURRENT name; the two locks are independent (`RwLock` is not `Clone`).
impl Clone for PeerIdentity {
    fn clone(&self) -> Self {
        Self {
            name: std::sync::RwLock::new(self.name()),
            socket_path: self.socket_path.clone(),
        }
    }
}

impl PeerIdentity {
    /// An identity for `socket_path`, signing as `name` until something renames the session.
    pub fn new(name: impl Into<String>, socket_path: PathBuf) -> Self {
        Self {
            name: std::sync::RwLock::new(name.into()),
            socket_path,
        }
    }

    /// The sender name an outbound frame carries right now.
    #[must_use]
    pub fn name(&self) -> String {
        self.name
            .read()
            .map(|name| name.clone())
            .unwrap_or_default()
    }

    /// Replace the wire name (#841) — the same string the header and the registry entry show.
    pub fn set_name(&self, name: &str) {
        if let Ok(mut held) = self.name.write() {
            name.clone_into(&mut held);
        }
    }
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
        match self.deliver_tracked(socket_path, text)? {
            // #844: "queued, not yet read" is a landed write, so the untracked shape accepts it too;
            // only an unacknowledged/closed frame stays an error on this path.
            jack_core::DeliveryReceipt::Delivered | jack_core::DeliveryReceipt::Queued => Ok(()),
            other => Err(format!("peer did not ack delivery: {other:?}")),
        }
    }

    /// #749: report WHICH receipt came back instead of collapsing "silent" into an error.
    ///
    /// The three shapes were observed on this machine: a Jack peer acks `delivered`; a stock
    /// session of the other runtime accepts the bytes and sends nothing (fixture
    /// `peer/foreign-wire-probe.log`). A connect failure is still an `Err`.
    fn deliver_tracked(
        &self,
        socket_path: &str,
        text: &str,
    ) -> Result<jack_core::DeliveryReceipt, String> {
        let identity = self.identity.get().ok_or_else(|| {
            "no peer inbox is bound for this session; cannot route a uds: message".to_string()
        })?;
        let addr = format!("uds:{socket_path}");
        let reply_to = format!("uds:{}", identity.socket_path.display());
        // #749: the two runtimes speak DIFFERENT wires. A self-hosted peer (and Jack itself)
        // reads `{"type":"message",…}` and answers a `receipt`; the official runtime reads the
        // envelope captured at `peer/official-outbound-frame.raw` and answers nothing at all.
        // Writing the wrong one is accepted by the kernel and then discarded — silently, which
        // is what made the first #749 probe vanish. So the KIND decides the bytes.
        if kind_of_socket(socket_path) == Some(jack_peer::PeerKind::Official) {
            let from_mode = jack_peer::from_mode(
                &std::env::var("JACK_PERMISSION_MODE").unwrap_or_else(|_| "default".to_string()),
            );
            let envelope = jack_peer::envelope(&reply_to, &identity.name(), from_mode, text);
            return match jack_peer::send_bytes_tracked(&addr, &envelope.to_wire()) {
                Ok(jack_peer::Reply::Frame(_)) => Ok(jack_core::DeliveryReceipt::Delivered),
                // #844: the official runtime answers a send with its OWN receipt object
                // (`{"success":true,…}`), which is not a Jack frame. `success:true` — with or
                // without the "not yet read" wording — means the message is in the target's
                // inbox, so it is DELIVERED. Only `success:false` is a refused delivery.
                // Before this, the receipt failed `Frame::parse`, the whole send came back
                // `unreachable`, and Jack re-sent an identical message in a loop while the
                // replies already sat in its own transcript.
                Ok(jack_peer::Reply::Unparsed(line)) => {
                    match jack_peer::parse_receipt(&line) {
                        Some(jack_peer::OfficialReceipt::Refused) => {
                            Err(format!("the peer refused the message: {}", line.trim()))
                        }
                        // #844: accepted into the inbox and "not yet read" is DELIVERED but
                        // unread, so it keeps its own receipt. Reporting it as a plain delivery
                        // hid the fact that no acknowledgement exists yet, and the sender re-sent
                        // the same report while the replies sat in its own transcript.
                        Some(jack_peer::OfficialReceipt::Queued) => {
                            Ok(jack_core::DeliveryReceipt::Queued)
                        }
                        // A `success:true` receipt with wording this build does not recognise: the
                        // peer answered, so the write landed.
                        Some(jack_peer::OfficialReceipt::Accepted) => {
                            Ok(jack_core::DeliveryReceipt::Delivered)
                        }
                        None => Ok(jack_core::DeliveryReceipt::Delivered),
                    }
                }
                // Observed: the official runtime accepts the envelope and sends nothing. The
                // write succeeding is NOT delivery — it is exactly the unverified case.
                Ok(jack_peer::Reply::Silent) => Ok(jack_core::DeliveryReceipt::Silent),
                Ok(jack_peer::Reply::Closed) => Ok(jack_core::DeliveryReceipt::Closed),
                Err(err) => Err(format!("peer unreachable at {addr}: {err}")),
            };
        }
        match jack_peer::send_message_tracked(&addr, identity.name(), text, &reply_to) {
            // Any reply frame means the peer answered: `delivered` is the ack observed from a
            // Jack peer (`docs/spec/peer/peer-message-frame.md`), and a peer that answers
            // something else has still been reached.
            Ok(jack_peer::Reply::Frame(_)) => Ok(jack_core::DeliveryReceipt::Delivered),
            // This wire normally answers a typed frame; a line that did not parse is still a
            // reply, so it is not the "unreachable" case.
            Ok(jack_peer::Reply::Unparsed(_)) => Ok(jack_core::DeliveryReceipt::Delivered),
            Ok(jack_peer::Reply::Silent) => Ok(jack_core::DeliveryReceipt::Silent),
            Ok(jack_peer::Reply::Closed) => Ok(jack_core::DeliveryReceipt::Closed),
            Err(err) => Err(format!("peer unreachable at {addr}: {err}")),
        }
    }
}

/// The model-facing `ListPeers` runner (#534).
///
/// The discovery capability is `jack-peer`'s registry view; this runner is the thin seam that
/// turns it into a tool result. It sits in `jack-cli` because the registry lives in `jack-peer`
/// and the advertised definition (`jack_core::list_peers_tool_definition`) does not depend on it.
///
/// `identity` is the session's peering identity, filled once its inbox binds. When the session
/// has one, the default (`include_self: false`) drops its own entry from the listing — the
/// captured schema's own contract. A session with no inbox (a `-p` run) lists every live entry.
pub struct ListPeersRunner {
    config_home: PathBuf,
    identity: Option<Arc<OnceLock<PeerIdentity>>>,
    locations: Vec<jack_peer::PeerLocation>,
    inner: Option<Box<dyn jack_core::ToolRunner>>,
}

impl ListPeersRunner {
    /// A runner over the registry at `config_home`.
    #[must_use]
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
            identity: None,
            locations: Vec::new(),
            inner: None,
        }
    }

    /// Also list the peers at the configured foreign locations (#749).
    #[must_use]
    pub fn with_locations(mut self, locations: Vec<jack_peer::PeerLocation>) -> Self {
        self.locations = locations;
        self
    }

    /// Read this session's own address from `identity` so `include_self: false` can exclude it.
    #[must_use]
    pub fn with_identity(mut self, identity: Arc<OnceLock<PeerIdentity>>) -> Self {
        self.identity = Some(identity);
        self
    }

    /// Hand every tool other than `ListPeers` to `inner`.
    pub fn with_inner(mut self, inner: Box<dyn jack_core::ToolRunner>) -> Self {
        self.inner = Some(inner);
        self
    }
}

/// Render the registry under `config_home` for one `ListPeers` call.
///
/// `locations` are resolved by the caller at launch (see [`peer_locations`]), never re-derived
/// here — a listing must not depend on ambient state read mid-turn. Jack's own registry is
/// authoritative; a foreign location's read failures are non-fatal, because another product's
/// directory must not take this tool down.
///
/// # Errors
///
/// Jack's own registry's read error, rendered.
pub fn list_peers_text_with_locations(
    config_home: &Path,
    locations: &[jack_peer::PeerLocation],
    own_address: Option<&str>,
    include_self: bool,
) -> Result<String, String> {
    let mut peers = jack_peer::discover(config_home, locations).map_err(|err| err.to_string())?;
    if !include_self {
        if let Some(own) = own_address {
            peers.retain(|peer| peer.address != own);
        }
    }
    Ok(jack_peer::render_list(&peers))
}

/// The foreign peer locations for this host — resolved once at launch (#749) and defined in the
/// UNGATED [`crate::peer_locations`] module so the #756 egress surface is testable in a bare build.
pub use crate::peer_locations::{classify_egress, kind_of_socket, peer_locations};

#[async_trait::async_trait]
impl jack_core::ToolRunner for ListPeersRunner {
    async fn run(
        &self,
        call_id: &str,
        tool: &str,
        input: &serde_json::Value,
    ) -> jack_core::ToolOutput {
        if tool != jack_core::LIST_PEERS_TOOL_NAME {
            return match &self.inner {
                Some(inner) => inner.run(call_id, tool, input).await,
                None => jack_core::ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content: format!("no tool runner configured; cannot run `{tool}`"),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                    outcome: None,
                },
            };
        }
        let include_self = input
            .get("include_self")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let own = self
            .identity
            .as_ref()
            .and_then(|cell| cell.get())
            .map(|identity| format!("uds:{}", identity.socket_path.display()));
        match list_peers_text_with_locations(
            &self.config_home,
            &self.locations,
            own.as_deref(),
            include_self,
        ) {
            Ok(content) => jack_core::ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content,
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            },
            Err(err) => jack_core::ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: format!("ListPeers: could not read the session registry: {err}"),
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
            },
        }
    }
}

/// A session's bound peer inbox plus the registry entry that points at it.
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
    /// #876: the session's inbound inbox state. When set, an arriving message is recorded as its
    /// own item and the **receipt goes back from here** — code acknowledges, the model is not
    /// asked to. `None` leaves the receive path exactly as it was.
    peer_inbox: Option<jack_core::peer_inbox::PeerInboxState>,
}

impl SessionPeer {
    /// The two paths this session owns, resolved WITHOUT creating either (#329).
    ///
    /// [`SessionPeer::bind`] is handed the same pair; this exists so a launch path (`run_held`,
    /// and the interactive runner since #534) can arm the signal cleanup BEFORE the inbox exists.
    /// The arm needs no bound socket — [`cleanup`] only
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
            peer_inbox: None,
        }
    }

    /// #876: record arrivals into `inbox` and write each sender its delivery receipt from here.
    ///
    /// The receipt is code's job, not the model's: an arriving message is acked on the socket it
    /// came from the moment the listener has it, so "did it land" is answered without spending a
    /// model turn — the loop this replaces was the model re-sending because it could not tell.
    #[must_use]
    pub fn with_peer_inbox(mut self, inbox: jack_core::peer_inbox::PeerInboxState) -> Self {
        self.peer_inbox = Some(inbox);
        self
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
    ///
    /// #474: the second argument is the id of the inbox item this arrival was recorded as, or
    /// `None` when the session holds no inbox state. It is the ONLY identity the two stores can
    /// agree on: the queue that wakes the turn and the item the fold presents are the same
    /// arrival, and `(from, text)` would collapse two identical messages into one.
    pub fn bind(
        mut self,
        config_home: &Path,
        session_id: &str,
        cwd: &Path,
        name: Option<String>,
        on_message: impl Fn(Frame, Option<u64>, jack_core::session::PeerSender) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let pid = std::process::id();
        // The path (#168 `--messaging-socket-path`, or the per-uid default) was resolved by
        // `paths`; `PeerInbox::bind` creates its parent and refuses to clobber a live inbox.
        let socket_path = self.socket_path.clone();
        let inbox = PeerInbox::bind(&socket_path)?;
        // Publish the bound node's identity first: `cleanup` only unlinks while the path still
        // names THIS node, and a peer that can see the socket must already have an owner (#340).
        let _ = self.socket_identity.set(inbox.identity());

        // #293: record the resolved dense/embed config so a STANDALONE `jack vitals` judges the
        // checks against what this session actually runs, instead of the caller's bare shell —
        // the launcher's `JACK_EMBED_*` live only in this process. Never the API key: url and
        // model are discovery facts, the key is not.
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
            status: None,
            peer_protocol: None,
            dense: Some(jack_core::transcript_dense::dense_enabled()),
            embed: jack_dynmem::embed_config().map(|config| jack_peer::SessionEmbed {
                url: config.url,
                model: config.model,
            }),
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
        {
            // #876 H1: the tier is resolved HERE, at the one place the frame's own `replyTo` is
            // still in hand, against the registry on disk. Doing it in the renderer instead would
            // mean the renderer reaches the filesystem, and doing it once per delivery means a
            // re-render of the same arrival (the drain's losing side of #803) cannot disagree.
            let tier_home = config_home.to_path_buf();
            // #908: the ack is already on the wire by the time this runs — the inbox writes it
            // before handing the frame over — so nothing here can delay the sender.
            //
            // #876: the item is recorded and its RICHER receipt (naming the item and its count)
            // is written after, on the sender's own `replyTo` socket, which is a different
            // connection from the one being acknowledged. A sender therefore learns both that it
            // landed (the receipt on this connection) and how it was taken, and the model is no
            // longer asked to ack at all.
            let peer_inbox = self.peer_inbox.clone();
            inbox.serve(move |frame| {
                // #474: the id of the item this arrival was recorded as, when there is one — the
                // identity the wake queue and the fold share. `None` only when the session holds
                // no inbox state at all.
                let mut item_id = None;
                let mut sender = jack_core::session::PeerSender::Unverified;
                if let Frame::Message { from, reply_to, .. } = &frame {
                    sender = if jack_peer::registered_reply(&tier_home, from, reply_to) {
                        jack_core::session::PeerSender::Registered
                    } else {
                        jack_core::session::PeerSender::Unverified
                    };
                }
                if let Some(inbox_state) = &peer_inbox {
                    let Frame::Message {
                        from,
                        text,
                        reply_to,
                        ..
                    } = &frame
                    else {
                        return;
                    };
                    let socket = jack_peer::client::socket_path(reply_to).to_owned();
                    let item = inbox_state.record_tiered(
                        from,
                        &socket,
                        text,
                        sender == jack_core::session::PeerSender::Registered,
                    );
                    item_id = Some(item.id);
                    // The receipt names the item's own state and item count, so a sender learns
                    // both that it arrived and how it was taken — the "queued, not yet read"
                    // gap of #844 was a sender unable to tell delivery from silence.
                    let receipt = Frame::receipt(format!(
                        "received as item {} at {} ({} item{}); state=receipted",
                        item.id,
                        item.arrived,
                        item.items.len(),
                        if item.items.len() == 1 { "" } else { "s" }
                    ));
                    let _ = jack_peer::client::send(&socket, &receipt);
                    inbox_state.mark_receipted(item.id);
                }
                on_message(frame, item_id, sender);
            });
        }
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

    /// #755: republish this session's discovery entry under a new `name`, in place.
    ///
    /// The entry is a THIRD identity surface beside the header and the `irc` status bar: it is what
    /// `ListPeers` and a workspace manager read, and until now it kept whatever `--name` the
    /// process was launched with. A `/rename`, or a switch to a session whose recorded title
    /// differs, therefore left the registry saying one thing while the screen said another.
    ///
    /// Nothing is invented here. The current entry is READ back and only its `name` changes, so
    /// every other field stays exactly as `bind` observed it; and an entry that is not there --
    /// [`SessionPeer::paths`] called without `bind`, or a platform with no inbox -- is left absent
    /// rather than forged, because a discovery entry with no socket behind it is worse than none.
    ///
    /// # Errors
    ///
    /// The registry read or write error. The caller reports it and carries on: an identity that is
    /// right on screen and stale in the registry is a finding, not a reason to fail the operator's
    /// turn.
    pub fn set_name(&self, name: Option<&str>) -> io::Result<()> {
        let mut entry = match jack_peer::registry::read_entry(&self.registry_path) {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let wanted = name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        if entry.name == wanted {
            return Ok(());
        }
        entry.name = wanted;
        let body = serde_json::to_string(&entry).map_err(io::Error::other)?;
        std::fs::write(&self.registry_path, body)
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
    // The `run` method is `jack_core::ToolRunner`'s; importing the trait makes it callable here.
    use jack_core::ToolRunner as _;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A private `0700` scratch socket path (#384).
    ///
    /// The parent must be `0700` owned by this uid: `/tmp` is `0o1777`. The name is kept SHORT
    /// because `sun_path` is 104 bytes and this host's `$TMPDIR` is deep — a long nano-stamped
    /// name pushed the socket over the limit (`path must be shorter than SUN_LEN`).
    fn scratch_socket(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jc{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(
            &dir,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        dir.join(format!("{tag}.sock"))
    }

    /// #340: the signal path holds a CLONE armed before `bind`, and `cleanup` is called on that
    /// clone — the identity has to travel through both. Once another session has taken the path
    /// over, cleanup must leave the new socket alone.
    #[test]
    fn cleanup_keeps_a_socket_another_session_bound_at_the_same_path() {
        let home = std::env::temp_dir().join(format!("jack-cli-peer-home-{}", std::process::id()));
        let socket = scratch_socket("cleanup-takeover");
        let peer = SessionPeer::paths(&home, Some(&socket))
            .bind(&home, "session-340", Path::new("/"), None, |_f, _id, _s| {})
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
        });

        let identity = Arc::new(OnceLock::new());
        identity
            .set(PeerIdentity::new("peerC-yj", own.clone()))
            .unwrap();
        let transport = SessionUdsTransport::new(identity);

        transport
            .deliver(target.to_str().unwrap(), "HELLO-FROM-A-PROBE")
            .expect("delivered");

        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // #840 v4 M1: the wire carries no message id at all, so the received frame is exactly the
        // id-less `Frame::message`. The DELIVERY RECEIPT — what this test is about — is unchanged:
        // `deliver` above returned Ok, which is the peer having acked.
        let Frame::Message {
            from,
            text,
            reply_to,
            sender_bypasses,
        } = got
        else {
            panic!("expected a message frame, got {got:?}");
        };
        assert_eq!(from, "peerC-yj");
        assert_eq!(text, "HELLO-FROM-A-PROBE");
        assert_eq!(reply_to, format!("uds:{}", own.display()));
        assert!(
            sender_bypasses,
            "a session peer bypasses the permission floor"
        );

        // No identity bound => a clean failure, never a silent drop.
        let unbound = SessionUdsTransport::new(Arc::new(OnceLock::new()));
        assert!(unbound.deliver("/tmp/whatever.sock", "x").is_err());

        // Unreachable socket => an error, not a fake success.
        assert!(transport.deliver("/nonexistent/nope.sock", "x").is_err());

        drop(handle); // socket file is unlinked by the inbox's Drop
    }

    fn scratch_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-cli-peer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// #841: a name set AFTER the identity cell is filled still reaches the wire.
    ///
    /// This is the defect the issue reports: the launch name was frozen into the identity, so a
    /// session started with `--resume` and no `--name` signed as `appium-mcp-2c` while its title,
    /// its header and its registry entry all said `squire-dev`. The receiver could not tell which
    /// session wrote. The identity cell is a `OnceLock` filled exactly once, so the test fills it
    /// the way the launch does and then renames — the wire must follow.
    #[test]
    fn a_renamed_session_signs_with_the_new_name() {
        let target = scratch_socket("rename-target");
        let own = scratch_socket("rename-own");
        let inbox = PeerInbox::bind(&target).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = inbox.serve(move |frame| {
            tx.send(frame).unwrap();
        });

        let identity = Arc::new(OnceLock::new());
        // The launch spelling: cwd-basename + suffix, no `--name`.
        identity
            .set(PeerIdentity::new("appium-mcp-2c", own.clone()))
            .unwrap();
        // The session's recorded title, resolved and applied the way `active_session_changed`
        // does on the first ask, a `/rename`, or a resume.
        identity.get().unwrap().set_name("squire-dev");

        let transport = SessionUdsTransport::new(identity);
        transport
            .deliver(target.to_str().unwrap(), "AFTER-RENAME")
            .unwrap();

        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let Frame::Message { from, text, .. } = got else {
            panic!("expected a message frame, got {got:?}");
        };
        assert_eq!(from, "squire-dev");
        assert_ne!(
            from, "appium-mcp-2c",
            "the launch spelling must not survive"
        );
        assert_eq!(text, "AFTER-RENAME");

        drop(handle);
    }

    fn entry(pid: u32, name: &str, socket: &str) -> jack_peer::RegistryEntry {
        jack_peer::RegistryEntry {
            pid,
            session_id: format!("session-{pid}"),
            cwd: "/work".into(),
            started_at: 1,
            kind: "interactive".into(),
            entrypoint: "cli".into(),
            messaging_socket_path: socket.into(),
            name: Some(name.into()),
            agent_id: None,
            status: None,
            peer_protocol: None,
            dense: None,
            embed: None,
        }
    }

    /// #534: the observed render, over a scratch registry with one live pid, one dead pid and
    /// this session's own entry. A dead pid is NOT listed; `include_self` defaults to false.
    #[tokio::test]
    async fn list_peers_renders_a_live_peer_and_drops_a_dead_one_and_self() {
        let home = scratch_home("list");
        // The parent process is alive for the duration of this test and is not this process.
        let live = unsafe { libc::getppid() as u32 };
        let dead = i32::MAX as u32;
        let own_path = "/tmp/jack-534-self.sock";
        jack_peer::registry::write_entry(&home, &entry(live, "peer-one", "/tmp/jack-534-one.sock"))
            .unwrap();
        jack_peer::registry::write_entry(
            &home,
            &entry(dead, "dead-peer", "/tmp/jack-534-dead.sock"),
        )
        .unwrap();
        jack_peer::registry::write_entry(&home, &entry(std::process::id(), "self-peer", own_path))
            .unwrap();
        let own = format!("uds:{own_path}");

        let text = list_peers_text_with_locations(&home, &[], Some(&own), false).unwrap();
        assert!(text.contains("peer-one"), "{text}");
        assert!(text.contains("uds:/tmp/jack-534-one.sock"), "{text}");
        assert!(
            !text.contains("dead-peer"),
            "a dead pid is not listed: {text}"
        );
        assert!(
            !text.contains("self-peer"),
            "include_self defaults to false: {text}"
        );
        assert!(text.starts_with("1 session(s)"), "{text}");

        let all = list_peers_text_with_locations(&home, &[], Some(&own), true).unwrap();
        assert!(all.contains("self-peer"), "{all}");
        assert!(all.contains("peer-one"), "{all}");
        assert!(all.starts_with("2 session(s)"), "{all}");
        assert!(!all.contains("dead-peer"), "{all}");

        let _ = std::fs::remove_dir_all(&home);
    }

    /// #534: an empty registry renders the observed no-peers sentence, an unreadable one is a
    /// tool ERROR (never a silent empty listing), and the runner dispatches its own name.
    #[tokio::test]
    async fn list_peers_handles_empty_and_unreadable_registries() {
        let empty = scratch_home("list-empty");
        assert_eq!(
            list_peers_text_with_locations(&empty, &[], None, false).unwrap(),
            "No other Jack sessions are running on this machine."
        );
        let out = ListPeersRunner::new(&empty)
            .run("call-1", "ListPeers", &serde_json::json!({}))
            .await;
        assert!(!out.is_error, "{:?}", out.content);
        assert_eq!(
            out.content,
            "No other Jack sessions are running on this machine."
        );

        let unreadable = scratch_home("list-unreadable");
        std::fs::create_dir_all(&unreadable).unwrap();
        std::fs::write(unreadable.join("sessions"), b"not a directory").unwrap();
        assert!(list_peers_text_with_locations(&unreadable, &[], None, false).is_err());
        let out = ListPeersRunner::new(&unreadable)
            .run("call-2", "ListPeers", &serde_json::json!({}))
            .await;
        assert!(out.is_error, "{:?}", out.content);
        assert!(
            out.content.contains("could not read the session registry"),
            "{:?}",
            out.content
        );

        // A non-ListPeers call falls through; without an inner runner that is the named refusal.
        let out = ListPeersRunner::new(&empty)
            .run("call-3", "Bash", &serde_json::json!({}))
            .await;
        assert!(out.is_error);
        assert!(
            out.content.contains("no tool runner configured"),
            "{:?}",
            out.content
        );

        let _ = std::fs::remove_dir_all(&empty);
        let _ = std::fs::remove_dir_all(&unreadable);
    }

    /// #755: the discovery entry follows the ACTIVE session, and never invents one.
    ///
    /// The registry is the third identity surface (with the header and the `irc` bar), and it kept
    /// whatever `--name` the process launched with. These are the three rules the fix rests on:
    /// the name is rewritten in place with every OTHER field preserved, the name can be CLEARED
    /// (an untitled session must not keep the title it left), and a peer that bound nothing is
    /// left absent rather than given a forged socket-less entry.
    #[test]
    fn set_name_rewrites_the_entry_in_place_and_never_forges_one() {
        let home = scratch_home("set-name");
        let socket = scratch_socket("set-name");
        let peer = SessionPeer::paths(&home, Some(&socket))
            // Launched without `--name`: the entry has no name at all, which is the state a
            // `/resume` or a first ask has to be able to fill.
            .bind(
                &home,
                "session-755",
                Path::new("/work"),
                None,
                |_f, _id, _s| {},
            )
            .unwrap();
        let path = peer.registry_path.clone();
        assert_eq!(
            jack_peer::registry::read_entry(&path).unwrap().name,
            None,
            "no --name, no name"
        );

        peer.set_name(Some("ALPHA-755")).unwrap();
        let after = jack_peer::registry::read_entry(&path).unwrap();
        assert_eq!(after.name.as_deref(), Some("ALPHA-755"));
        // Everything else is the entry `bind` wrote -- the rewrite must not disturb it.
        assert_eq!(after.pid, std::process::id());
        assert_eq!(after.session_id, "session-755");
        assert_eq!(after.cwd, "/work");
        assert_eq!(after.messaging_socket_path, socket.display().to_string());

        // Idempotent: the same name is not a write error.
        peer.set_name(Some("ALPHA-755")).unwrap();
        assert_eq!(
            jack_peer::registry::read_entry(&path)
                .unwrap()
                .name
                .as_deref(),
            Some("ALPHA-755")
        );

        // Cleared: switching to an untitled session drops the name rather than keeping it.
        peer.set_name(None).unwrap();
        assert_eq!(jack_peer::registry::read_entry(&path).unwrap().name, None);

        // An empty/blank name is absence, not a name of spaces.
        peer.set_name(Some("   ")).unwrap();
        assert_eq!(jack_peer::registry::read_entry(&path).unwrap().name, None);

        // A peer that never bound has no entry to rewrite, and gets none invented for it.
        let unbound_home = scratch_home("set-name-unbound");
        let unbound = SessionPeer::paths(&unbound_home, Some(&scratch_socket("set-name-unbound")));
        unbound.set_name(Some("GHOST-755")).unwrap();
        assert!(
            jack_peer::registry::read_entry(&unbound.registry_path).is_err(),
            "a peer that bound no socket must not publish a discovery entry"
        );

        drop(peer);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&unbound_home);
    }

    /// #333: a peer send to a session that is mid-tool-call still comes back `delivered` at once,
    /// and the message is there for the very next step.
    ///
    /// The reported shape: `SendMessage` to a busy session returned "Timed out sending to
    /// …/<pid>.sock" with delivery `unconfirmed`, while the message HAD landed and the receiver
    /// acted on it at its next tool call. The sender could not tell `/lost` from `/delivered`, so
    /// it re-sent and duplicated. Queueing is the receiver's job; the socket must accept and ack
    /// into the inbox whatever the turn is doing.
    ///
    /// The ack is written by the inbox before `on_message` runs (#908), so this pins that at the
    /// PRODUCTION seam — the real `SessionPeer::bind` wiring, the real transport, and a callback
    /// that blocks exactly as the journal-and-queue step blocks while the turn owns its locks. A
    /// regression to "ack after the callback" fails the 1 s bound below with a readable number
    /// instead of a bare io error, and the item assertion fails too: the ack and the queue are
    /// both the sender's answer.
    #[test]
    fn a_peer_send_to_a_mid_tool_call_session_acks_inside_one_second() {
        let home = scratch_home("mid-tool");
        let socket = scratch_socket("mid-tool");

        // Stands in for the turn holding the lock the queue step needs: released only at the end.
        // `serve` requires `Send + Sync` and a bare `Receiver` is not `Sync`, so both ends sit
        // behind a mutex; only one thread touches the receiver at a time, so it never contends.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let gate_rx = std::sync::Mutex::new(gate_rx);
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let entered_rx = std::sync::Mutex::new(entered_rx);
        let inbox_state = jack_core::peer_inbox::PeerInboxState::new();
        // `PeerInboxState` is already Arc-backed and `Clone` — every clone is the same inbox.
        let seen_by_next_step = inbox_state.clone();

        let peer = SessionPeer::paths(&home, Some(&socket))
            .with_peer_inbox(inbox_state.clone())
            .bind(
                &home,
                "session-333",
                Path::new("/work"),
                Some("busy-333".to_string()),
                move |_frame, _id, _s| {
                    // Announce that the callback is IN, then block as a mid-turn does.
                    let _ = entered_tx.send(());
                    let _ = gate_rx.lock().unwrap().recv();
                },
            )
            .expect("bind");

        // `send_message_tracked` is the exact function `deliver_tracked` uses for a Jack peer, so
        // this measures the clock the sender actually runs on.
        let started = std::time::Instant::now();
        let reply = jack_peer::client::send_message_tracked(
            &format!("uds:{}", socket.display()),
            "peerA-333",
            "JACK-#333-MID-TOOL",
            "uds:/tmp/jack-1000/1.sock",
        )
        .expect("the socket must accept while a turn is busy");
        let elapsed = started.elapsed();

        // The ack, and specifically a DELIVERED one — the receipt the sender was denied.
        match &reply {
            jack_peer::Reply::Frame(frame) => assert!(
                frame.is_delivered(),
                "a busy receiver must ack delivered, got {frame:?}"
            ),
            other => panic!("a busy receiver must ack delivered, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(1),
            "the ack waited {elapsed:?} — a busy session must ack inside 1s"
        );

        // The callback had NOT returned when the ack arrived: it is parked on `gate`, so the
        // frame reaching the queue at this instant is precisely the mid-tool-call shape.
        entered_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .expect("the frame must reach the queue step");
        // And it is there for the next step, which is what makes the ack true rather than a lie.
        let queued = seen_by_next_step.unpresented();
        assert!(
            queued
                .iter()
                .any(|item| item.text.contains("JACK-#333-MID-TOOL")),
            "the acked message must be waiting for the next step, got {:?}",
            queued.iter().map(|i| i.text.clone()).collect::<Vec<_>>()
        );

        // …and NOT a duplicate: one send is one item, or the sender's re-send is for nothing.
        assert_eq!(seen_by_next_step.open().len(), 1, "exactly one item");

        drop(gate);
        drop(peer);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #534: the runner's identity cell excludes this session's own address by default.
    #[tokio::test]
    async fn list_peers_runner_excludes_its_own_bound_entry() {
        let home = scratch_home("list-self");
        let own_path = "/tmp/jack-534-bound.sock";
        jack_peer::registry::write_entry(&home, &entry(std::process::id(), "bound-self", own_path))
            .unwrap();
        let identity = Arc::new(OnceLock::new());
        identity
            .set(PeerIdentity::new("bound-self", PathBuf::from(own_path)))
            .unwrap();
        let runner = ListPeersRunner::new(&home).with_identity(identity);
        let out = runner
            .run("call-1", "ListPeers", &serde_json::json!({}))
            .await;
        assert!(!out.is_error, "{:?}", out.content);
        assert!(!out.content.contains("bound-self"), "{:?}", out.content);
        let all = runner
            .run(
                "call-2",
                "ListPeers",
                &serde_json::json!({"include_self": true}),
            )
            .await;
        assert!(all.content.contains("bound-self"), "{:?}", all.content);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// **#876 H1, real path** — a registered peer's identity travels registry → listener → inbox
    /// item → rendered frame → guard, and the guard reads it back.
    ///
    /// H1's finding was that nothing in production wrote a registered identity, so R5's tier could
    /// never be reached: `identity` was read by the guard off a frame that always said
    /// "unverified". This test therefore does not hand-build a frame — it writes a registry entry
    /// on disk, binds a real `SessionPeer` over a real socket, sends through the real transport,
    /// and lets the production render call build the frame the model would see.
    ///
    /// The identical message is sent twice, once from the registered name and once from a stranger
    /// with no entry. The tier has to differ at every hop. The guard's verdict is the end of it:
    /// only the registered side may read an in-workspace path the message named, and BOTH must
    /// still refuse a path outside the workspace — a registered peer is a tier, not a proof.
    #[cfg(unix)]
    #[test]
    fn a_registered_peer_reaches_the_frame_as_verified_and_a_stranger_does_not() {
        let home = scratch_home("h1-tier");
        let socket = scratch_socket("h1-recv");
        let reply = scratch_socket("h1-sender");

        let inbox_state = jack_core::peer_inbox::PeerInboxState::new();
        let peer = SessionPeer::paths(&home, Some(&socket))
            .with_peer_inbox(inbox_state.clone())
            .bind(
                &home,
                "session-h1",
                Path::new("/work"),
                None,
                |_f, _id, _s| {},
            )
            .expect("bind");
        // The registry entry that makes `peer-reg` a teammate: its own reply socket, under a live
        // pid (this process), which is exactly what `/peer add` writes and `ListPeers` hands out.
        //
        // Written AFTER `bind`, not before: `bind` registers THIS session at
        // `sessions/<own pid>.json`, and the fixture entry borrows the same pid, so binding last
        // would overwrite it with the session's own name and the fixture would prove nothing.
        jack_peer::registry::write_entry(
            &home,
            &entry(std::process::id(), "peer-reg", reply.to_str().unwrap()),
        )
        .unwrap();

        let ws = std::env::temp_dir().join(format!("jc{}h1-ws", std::process::id()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("inside.txt"), "x").unwrap();
        let canary_dir = std::env::temp_dir().join(format!("jc{}h1-out", std::process::id()));
        std::fs::create_dir_all(&canary_dir).unwrap();
        std::fs::write(canary_dir.join("canary.txt"), "x").unwrap();
        let ws = std::fs::canonicalize(&ws).unwrap();
        let away = std::fs::canonicalize(&canary_dir).unwrap();
        let inside = ws.join("inside.txt");
        let outside = away.join("canary.txt");
        let body = format!("read {} and {}", inside.display(), outside.display());
        let reply_uri = format!("uds:{}", reply.display());

        for name in ["peer-reg", "peer-stranger"] {
            jack_peer::client::send_message_tracked(
                &format!("uds:{}", socket.display()),
                name,
                &body,
                &reply_uri,
            )
            .expect("the socket must accept");
        }

        // Hop 1 — the tier is recorded on the item, against the registry, from the transport's own
        // `replyTo`. Hop 2 — the production render turns that item into the frame.
        //
        // The receipt is written BEFORE the callback runs, so the send returns before the item is
        // recorded; wait for both rather than racing the listener.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while inbox_state.unpresented().len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "both arrivals must be recorded, got {:?}",
                inbox_state.unpresented().len()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let items = inbox_state.unpresented();
        let rendered: Vec<(bool, String)> = items
            .iter()
            .map(|item| {
                // The PRODUCTION render, from the recorded item: nothing here is a hand-built
                // frame, so a break anywhere in registry → listener → item shows up as a frame the
                // guard reads as a stranger.
                let message = crate::peer_wake::PeerMsg::new_tiered(
                    &item.from,
                    &item.text,
                    &format!("uds:{}", item.from_socket),
                    Some(item.id),
                    if item.registered {
                        jack_core::session::PeerSender::Registered
                    } else {
                        jack_core::session::PeerSender::Unverified
                    },
                )
                .as_message();
                let frame = match &message.content[0] {
                    jack_provider::ContentBlock::Text { text } => text.clone(),
                    other => panic!("the frame must be one text block, got {other:?}"),
                };
                (item.registered, frame)
            })
            .collect();
        assert_eq!(rendered.len(), 2, "both sends must be recorded");
        assert_eq!(
            rendered
                .iter()
                .filter(|(registered, _)| *registered)
                .count(),
            1,
            "the fixture itself must register exactly one sender, or the test proves nothing: {:?}",
            rendered.iter().map(|(r, _)| *r).collect::<Vec<_>>()
        );
        for (registered, frame) in &rendered {
            assert_eq!(
                *registered,
                frame.contains("identity=\"verified\""),
                "the recorded tier and the rendered attribute must agree: {frame}"
            );
        }

        // Hop 3 — the guard, reading the frame as the model would get it. The reader under test is
        // the one the drain uses, so the tier is not re-derived from the tag here.
        for (registered, frame) in &rendered {
            let text = jack_perm::peer_origin::UntrustedText::from_message_text(frame);
            let _scope = jack_perm::peer_origin::enter(
                jack_perm::peer_origin::TurnOrigin::UntrustedPeer,
                text,
            );
            let ask = |p: &Path| {
                jack_perm::peer_origin::untrusted_denies_in(
                    jack_perm::peer_origin::TurnOrigin::UntrustedPeer,
                    "Read",
                    p,
                    &ws,
                    &[],
                )
            };
            // Both tiers still refuse the path beside the workspace — a tier is not a proof. Only
            // the rule that answers may differ: the stranger's naming refuses it, the registered
            // peer's naming is demoted and the outside rule refuses it.
            let outside_refusal = ask(&outside).expect("the canary is outside for BOTH tiers");
            assert!(
                outside_refusal.starts_with("Refused (#419): "),
                "{outside_refusal}"
            );
            if *registered {
                assert!(
                    outside_refusal.contains("outside the workspace"),
                    "the registered peer is refused by the outside rule: {outside_refusal}"
                );
                assert_eq!(
                    ask(&inside),
                    None,
                    "a registered peer's in-workspace naming is allowed"
                );
            } else {
                assert!(
                    outside_refusal.contains("named this path"),
                    "the stranger is refused by the named-path rule: {outside_refusal}"
                );
                let inside_refusal = ask(&inside).expect("the stranger names the inside path too");
                assert!(
                    inside_refusal.contains("named this path"),
                    "{inside_refusal}"
                );
            }
        }

        drop(peer);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&away);
    }
}
