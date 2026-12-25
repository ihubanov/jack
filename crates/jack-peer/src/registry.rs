//! Discovery — the session registry and `ListPeers` (issues #86, #749).
//!
//! Observed (`docs/spec/peer/peer-message-frame.md` §1, `docs/spec/peer/peering.md` §2,
//! fixture `peer/liveness.json`):
//!
//! - Jack's own sessions are described by `<config-home>/sessions/<pid>.json`, one file per
//!   session.
//! - `ListPeers` returns a peer as `uds:<messagingSocketPath>` — **only if its `pid` is a
//!   running process**. A *dead* pid with a **live** socket is **not** listed, and discovery
//!   never connects/pings the socket (`peer/liveness.{json,log}`).
//! - The listed line is `  <name>  ->  send to: <addr>  <cwd>` under an
//!   `N session(s). …` header.
//!
//! # Foreign peers (#749)
//!
//! Other local agent runtimes keep their inboxes as `<pid>.sock` under a per-user socket
//! directory, and discover each other through a session registry that carries `name`, `cwd`,
//! `messagingSocketPath`, `status` and `peerProtocol` (fixture `peer/registry.json`). Jack reads
//! those locations too, driven by an explicit list of [`PeerLocation`]s so that **no foreign
//! runtime's name or path needs to be compiled in**: the product default is the official
//! runtime's standard per-user socket directory, and anything else arrives from configuration
//! ([`PEER_SOCKET_DIRS_KEYS`]).
//!
//! **Held — not reproduced** (spec §5 discipline): the ordering of the list, the exact
//! `N session(s)` pluralisation for 0/1 vs many beyond what was observed, and what counts as a
//! "running process" beyond pid-existence.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use std::io;

/// Which runtime a peer belongs to, and so which protocol its inbox speaks (#749).
///
/// The variants are the **runtime roles**, never a vendor: the shipped default is the official
/// runtime, and any other runtime is reached only through operator configuration. Which behaviour
/// a kind has is what the probes recorded — see [`PeerKind::label`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PeerKind {
    /// Jack's own session (this build).
    Jack,
    /// The official agent runtime whose standard per-user location ships as the product default.
    Official,
    /// Any self-hosted runtime the operator configures. Its inbox was observed to answer
    /// `{"type":"ping"}` with `{"type":"pong"}` (`peer/socket-probe.log`) — the one protocol
    /// discriminator the probes established.
    SelfHosted,
}

impl PeerKind {
    /// The word the listing prints for this runtime.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Jack => "jack",
            Self::Official => "official",
            Self::SelfHosted => "self-hosted",
        }
    }

    /// Parse the `<kind>` token of a [`PEER_SOCKET_DIRS_KEYS`] entry.
    ///
    /// `official` and `self-hosted` (also `selfhosted`) are accepted; everything else is
    /// rejected so a typo refuses the entry rather than silently selecting a default.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "official" => Some(Self::Official),
            "self-hosted" | "selfhosted" => Some(Self::SelfHosted),
            _ => None,
        }
    }
}

/// Whether traffic to a peer leaves the machine (#749).
///
/// The `ListPeers` description tells the model to read this before writing: a stock session of
/// the official runtime is `uncleared-official`, "its conversation is sent to a hosted model
/// API, so anything you send it LEAVES THIS MACHINE". This is a **warning**, not a gate: the
/// operator's projects gate sends with their own `PreToolUse` hooks (issue #749 item 4, deferred
/// to a follow-up).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Clearance {
    /// Same machine, no hosted hop observed.
    Local,
    /// The peer's conversation reaches a hosted model API — what it is sent leaves the machine.
    UnclearedOfficial,
}

impl Clearance {
    /// The word the listing prints for this clearance.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::UnclearedOfficial => "uncleared-official",
        }
    }
}

/// The embedder config a live session resolved at launch (#293).
///
/// Only the non-secret half is recorded: the URL and the model name. The API key stays in the
/// session's own environment, because nothing here is written with a key's care — the record is a
/// discovery fact, not a credential store. A standalone `vitals` run judges with this instead of
/// its own (usually empty) shell environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEmbed {
    /// The endpoint URL the session resolved (`JACK_EMBED_URL`).
    pub url: String,
    /// The model name the session resolved (`JACK_EMBED_MODEL`).
    pub model: String,
}

/// One `sessions/<pid>.json` registry entry (the observed fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    /// Process id — also the socket name.
    pub pid: u32,
    /// Session UUID.
    #[serde(rename = "sessionId")]
    pub session_id: String,
    /// Working directory.
    pub cwd: String,
    /// Epoch-ms start time.
    #[serde(rename = "startedAt")]
    pub started_at: u64,
    /// Session kind (observed `"interactive"`).
    pub kind: String,
    /// Entrypoint (observed `"cli"`).
    pub entrypoint: String,
    /// The peer socket path (`/tmp/jack-<uid>/<pid>.sock`).
    #[serde(rename = "messagingSocketPath")]
    pub messaging_socket_path: String,
    /// The session's display name (present on established-home entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A 64-hex agent id (present on established-home entries).
    #[serde(rename = "agentId", default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The session's own reported state (#749): the official runtime writes `idle` / `shell`.
    /// Jack does not write this field, so its own entries carry `None` and never invent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The peer protocol generation the entry advertises (#749): the official runtime writes
    /// `1`. `None` for an entry that does not advertise one.
    #[serde(
        rename = "peerProtocol",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub peer_protocol: Option<u32>,
    /// The resolved `JACK_TRANSCRIPT_DENSE` switch this session is running with (#293).
    ///
    /// Optional so that an entry written by an older build — or by a foreign runtime — keeps the
    /// observed shape. When absent, the switch's own default (on, #76) applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dense: Option<bool>,
    /// The embedder config this session resolved, when it has one (#293).
    ///
    /// A standalone `vitals` run has no `JACK_EMBED_*` in its own environment — only the
    /// launcher exported them into the session — so the two env-dependent checks would judge the
    /// caller's empty shell instead of the session. This is what they judge instead. The API key
    /// is deliberately not recorded: url and model are discovery facts, the key is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<SessionEmbed>,
}

impl RegistryEntry {
    /// The wire address this peer is addressed by: `uds:<messagingSocketPath>`.
    #[must_use]
    pub fn address(&self) -> String {
        format!("uds:{}", self.messaging_socket_path)
    }
}

/// `<config-home>/sessions`.
#[must_use]
pub fn sessions_dir(config_home: impl AsRef<Path>) -> PathBuf {
    config_home.as_ref().join("sessions")
}

/// `<config-home>/sessions/<pid>.json`.
#[must_use]
pub fn entry_path(config_home: impl AsRef<Path>, pid: u32) -> PathBuf {
    sessions_dir(config_home).join(format!("{pid}.json"))
}

/// Read one registry entry.
pub fn read_entry(path: impl AsRef<Path>) -> io::Result<RegistryEntry> {
    let raw = std::fs::read_to_string(path)?;
    serde_json::from_str(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Write one registry entry to `<config_home>/sessions/<pid>.json`.
pub fn write_entry(config_home: impl AsRef<Path>, entry: &RegistryEntry) -> io::Result<PathBuf> {
    let home = config_home.as_ref();
    let dir = sessions_dir(home);
    // #386: the registry names this session's cwd, socket path and embed URL under the config home,
    // so its directory is created through the ONE choke point and the file is narrowed owner-only.
    jack_config::create_private_dir_all(&dir)?;
    let path = entry_path(home, entry.pid);
    let body = serde_json::to_string(entry).map_err(io::Error::other)?;
    std::fs::write(&path, body)?;
    jack_config::set_mode(&path, jack_config::PRIVATE_FILE_MODE)?;
    Ok(path)
}

/// Whether `pid` is a running process.
///
/// Observed liveness signal (`peer/liveness.json`): a peer is listed iff its *process* exists — a
/// live socket with a dead pid is not listed. On Linux this is `/proc/<pid>`; the exact predicate
/// is not further pinned (held).
///
/// Targets without procfs ask the kernel instead (#357 S3, macOS): `kill(pid, 0)` succeeds for a
/// pid this uid may signal and fails `EPERM` for one it may not — both mean *exists*. Any other
/// error is `ESRCH`, "no such process".
#[must_use]
pub fn pid_is_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // `pid_t` is signed: a value above `i32::MAX` would be a NEGATIVE argument, and `kill`
        // reads a negative pid as a process GROUP (-1 = every process). Refuse rather than ask
        // the wrong question.
        if pid > i32::MAX as u32 {
            return false;
        }
        // SAFETY: signal 0 only performs the existence/permission check; nothing is delivered.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    // Windows asks the kernel for a handle instead: `OpenProcess` + `GetExitCodeProcess`, the
    // same pair `jack-cli`'s node-liveness probe uses (#365).
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // A pid that cannot be opened is gone OR not ours to inspect; either way it is not a live
        // process this session may address.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, std::ptr::from_mut(&mut code)) };
        unsafe { CloseHandle(handle) };
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

/// A discovered peer, ready to address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// The peer's display name, if the entry carries one.
    pub name: Option<String>,
    /// The wire address: `uds:<messagingSocketPath>`.
    pub address: String,
    /// The peer's working directory, or `?` when its registry is not known (#749).
    pub cwd: String,
    /// Which runtime the peer belongs to (#749).
    pub kind: PeerKind,
    /// The peer's self-reported state, when its registry records one (#749).
    pub status: Option<String>,
    /// The clearance the `ListPeers` description tells the model to read before writing (#749).
    pub clearance: Clearance,
}

/// One place peers are discovered: a socket directory, the protocol kind its sessions speak, and
/// (optionally) the registry home that names them (#749).
///
/// A location is the unit of configuration, so adding a runtime is a list entry and not a code
/// change. The `sockets` directory is scanned for `<pid>.sock`; `registry`, when present, is the
/// config home whose `sessions/<pid>.json` supplies `name`, `cwd` and `status`. A location
/// without a registry is still addressable — the socket path is the address — it just lists
/// without a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLocation {
    /// The directory holding `<pid>.sock` inboxes.
    pub sockets: PathBuf,
    /// The config home whose `sessions/<pid>.json` describes them, when one is known.
    pub registry: Option<PathBuf>,
    /// The protocol kind this location's sessions speak.
    pub kind: PeerKind,
}

impl PeerLocation {
    /// A location for the official runtime's standard per-user socket directory.
    #[must_use]
    pub fn official(sockets: impl Into<PathBuf>, registry: Option<PathBuf>) -> Self {
        Self {
            sockets: sockets.into(),
            registry,
            kind: PeerKind::Official,
        }
    }

    /// A location for a self-hosted runtime the operator configured: sockets only, no registry.
    #[must_use]
    pub fn self_hosted(sockets: impl Into<PathBuf>) -> Self {
        Self {
            sockets: sockets.into(),
            registry: None,
            kind: PeerKind::SelfHosted,
        }
    }
}

/// The clearance a peer of `kind` carries.
#[must_use]
pub fn clearance_of(kind: PeerKind) -> Clearance {
    match kind {
        // Jack and a self-hosted runtime on this machine reach the operator's own gateway.
        PeerKind::Jack | PeerKind::SelfHosted => Clearance::Local,
        // A stock session of the official runtime sends its conversation to a hosted model API,
        // so anything written to it leaves the machine (captured `ListPeers` description, #749).
        PeerKind::Official => Clearance::UnclearedOfficial,
    }
}

/// The name of the official runtime's standard per-user socket directory under the runtime base
/// (`/run/user/<uid>`): `cc-socks` (fixture `peer/addressing.json`, `socket-probe.log`).
pub const OFFICIAL_SOCKET_DIR_NAME: &str = "cc-socks";

/// The official runtime's config-directory names under `$HOME`, in probe order.
///
/// One concept, named once, pinned once in `ops/publish-voice-allow.txt` (the `takeover::ident`
/// pattern, #558 §8). This names the **shipped** runtime, whose standard location the operator
/// ruled is part of the product; no self-hosted runtime's name or path appears anywhere in this
/// crate — those arrive only through [`PEER_SOCKET_DIRS_KEYS`].
pub const OFFICIAL_REGISTRY_DIR_NAMES: &[&str] = &[".claude"];

/// The official runtime's standard per-user socket directory: `<runtime-base>/cc-socks`.
#[must_use]
pub fn official_socket_dir(runtime_base: impl AsRef<Path>) -> PathBuf {
    runtime_base.as_ref().join(OFFICIAL_SOCKET_DIR_NAME)
}

/// The official runtime's registry home under `home`, or `None` when it is not installed here.
#[must_use]
pub fn official_registry_home(home: impl AsRef<Path>) -> Option<PathBuf> {
    OFFICIAL_REGISTRY_DIR_NAMES
        .iter()
        .map(|name| home.as_ref().join(name))
        .find(|candidate| candidate.is_dir())
}

/// The environment keys holding extra peer socket locations, each `<dir>:<kind>`.
///
/// The operator ruling (#749): the product default is the official runtime's standard per-user
/// location, and **extras come from configuration** so that a self-hosted runtime's path never
/// appears in the repository. Format is `<dir>:<kind>[,<dir>:<kind>]`, the kind being one of
/// [`PeerKind::from_token`]'s accepted tokens.
pub const PEER_SOCKET_DIRS_KEYS: &[&str] = &["JACK_PEER_SOCKET_DIRS"];

/// Parse a [`PEER_SOCKET_DIRS_KEYS`] value into locations.
///
/// Entries that are malformed (no `<kind>`, an unknown kind, an empty directory) are skipped
/// rather than defaulting: a typo must not silently point discovery at an unintended directory.
/// Colons inside the directory are tolerated by splitting on the LAST one, so a path that itself
/// contains a colon still parses.
#[must_use]
pub fn parse_locations(spec: &str) -> Vec<PeerLocation> {
    let mut out = Vec::new();
    for item in spec.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((dir, kind)) = item.rsplit_once(':') else {
            continue;
        };
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        let Some(kind) = PeerKind::from_token(kind) else {
            continue;
        };
        out.push(PeerLocation {
            sockets: PathBuf::from(dir),
            registry: None,
            kind,
        });
    }
    out
}

/// Discover live peers from Jack's own registry and every configured location.
///
/// Jack's own registry is authoritative: its read failure is returned (it was, before #749, the
/// only source, and a broken own registry is the caller's problem). A foreign location that is
/// absent, unreadable, or full of malformed entries simply contributes nothing — it is another
/// product's directory, and it must not take the listing down with it.
///
/// Ordering is by name, then kind, then address — the ordering was not observed (held).
///
/// # Errors
///
/// Jack's own `<config_home>/sessions` read failure.
pub fn discover(config_home: &Path, locations: &[PeerLocation]) -> io::Result<Vec<Peer>> {
    let mut peers = discover_own(config_home)?;
    for location in locations {
        peers.extend(discover_location(location));
    }
    peers.sort_by(|a, b| {
        a.name
            .as_deref()
            .unwrap_or("")
            .cmp(b.name.as_deref().unwrap_or(""))
            .then(a.kind.cmp(&b.kind))
            .then(a.address.cmp(&b.address))
    });
    Ok(peers)
}

/// Scan Jack's own `sessions/*.json`.
fn discover_own(config_home: &Path) -> io::Result<Vec<Peer>> {
    let dir = sessions_dir(config_home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut peers = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(reg) = read_entry(&path) else { continue };
        if !pid_is_running(reg.pid) {
            continue;
        }
        peers.push(Peer {
            name: reg.name.clone(),
            address: reg.address(),
            cwd: reg.cwd.clone(),
            kind: PeerKind::Jack,
            status: reg.status.clone(),
            clearance: clearance_of(PeerKind::Jack),
        });
    }
    Ok(peers)
}

/// Scan one location's `<pid>.sock` inboxes, keeping the ones whose pid is running.
///
/// A socket file whose name is not a pid, or whose pid is gone, is a **ghost** and is skipped:
/// presence of a socket file is not liveness (fixture `peer/liveness.json`). When the location
/// has a registry, the matching `<pid>.json` supplies the name, cwd and status; otherwise the
/// peer is still listed (the socket path is its address) with an unknown cwd.
fn discover_location(location: &PeerLocation) -> Vec<Peer> {
    let entries = match std::fs::read_dir(&location.sockets) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut peers = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("sock") {
            continue;
        }
        let Some(pid) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if !pid_is_running(pid) {
            continue;
        }
        let reg = location
            .registry
            .as_deref()
            .and_then(|home| read_entry(entry_path(home, pid)).ok());
        peers.push(Peer {
            name: reg.as_ref().and_then(|r| r.name.clone()),
            address: format!("uds:{}", path.display()),
            cwd: reg
                .as_ref()
                .map_or_else(|| "?".to_owned(), |r| r.cwd.clone()),
            kind: location.kind,
            status: reg.as_ref().and_then(|r| r.status.clone()),
            clearance: clearance_of(location.kind),
        });
    }
    peers
}

/// Whether `reply_to` is the socket of a LIVE registry entry that answers to `from` (#876 H1).
///
/// The tier behind the `identity="verified"` frame attribute, and deliberately not a proof: every
/// field it reads was written by the sender itself, so a process that can write the config home can
/// claim to be anyone. What it does establish is that the claim is the one this machine already
/// addresses that peer by — the socket `/peer add` and `ListPeers` hand out, in a record a bare
/// message body cannot reach — rather than a word typed into the message.
///
/// Both keys must match: the name the entry declares AND the socket it declares, and the entry's
/// pid must be running. An entry whose pid is gone is a ghost and vouches for nothing, which is the
/// same rule discovery applies.
#[must_use]
pub fn registered_reply(config_home: &Path, from: &str, reply_to: &str) -> bool {
    let Some(socket) = reply_to.strip_prefix("uds:") else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(sessions_dir(config_home)) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(reg) = read_entry(entry.path()) else {
            return false;
        };
        reg.name.as_deref() == Some(from)
            && reg.messaging_socket_path == socket
            && pid_is_running(reg.pid)
    })
}

/// Discover live peers under `config_home` only: scan `sessions/*.json`, keep entries whose
/// **pid is running**, and return them as addressable [`Peer`]s.
///
/// Ordering is by name (the ordering was not observed — held).
///
/// # Errors
///
/// The registry's read failure.
pub fn list_peers(config_home: impl AsRef<Path>) -> io::Result<Vec<Peer>> {
    discover(config_home.as_ref(), &[])
}

/// Render the `ListPeers` text for `peers` (the observed format):
/// `N session(s). Address one with SendMessage using its address field.` then one
/// `  <name>  ->  send to: <addr>  <cwd>  [<kind>/<status>/<clearance>]` line per peer.
///
/// The `  <name>  ->  send to: …  <cwd>` prefix is the observed line verbatim (#86); the bracketed
/// suffix is #749's addition (kind, status, clearance).
#[must_use]
pub fn render_list(peers: &[Peer]) -> String {
    if peers.is_empty() {
        return "No other Jack sessions are running on this machine.".to_owned();
    }
    let mut out = format!(
        "{} session(s). Address one with SendMessage using its address field.",
        peers.len()
    );
    for p in peers {
        let name = p.name.as_deref().unwrap_or("");
        out.push_str(&format!(
            "\n  {name}  ->  send to: {}  {}",
            p.address, p.cwd
        ));
        out.push_str(&format!(
            "  [{}/{}]",
            p.kind.label(),
            match &p.status {
                Some(status) => format!("{status}/{}", p.clearance.label()),
                None => p.clearance.label().to_owned(),
            }
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-peer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Bind a throwaway socket at `dir/<pid>.sock` and leak the listener for the test's lifetime.
    #[cfg(unix)]
    fn bind_socket(dir: &Path, pid: u32) {
        let listener = UnixListener::bind(dir.join(format!("{pid}.sock"))).unwrap();
        // Leak: the addressable socket must outlive this helper; the temp dir is removed after.
        std::mem::forget(listener);
    }

    fn own_entry(pid: u32, name: &str) -> RegistryEntry {
        RegistryEntry {
            pid,
            session_id: format!("s{pid}"),
            cwd: "/tmp/own".into(),
            started_at: 1,
            kind: "interactive".into(),
            entrypoint: "cli".into(),
            messaging_socket_path: format!("/tmp/jack-1000/{pid}.sock"),
            name: Some(name.into()),
            agent_id: None,
            status: None,
            peer_protocol: None,
            dense: None,
            embed: None,
        }
    }

    #[test]
    fn entry_serializes_with_the_observed_field_names() {
        let entry = own_entry(42, "peerX");
        let json = serde_json::to_string(&entry).unwrap();
        // Always-present fields, under the observed camelCase names.
        for key in ["\"sessionId\"", "\"startedAt\"", "\"messagingSocketPath\""] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
        assert_eq!(entry.address(), "uds:/tmp/jack-1000/42.sock");

        // `agentId` is written only when an agent id exists — the rename is pinned on the arm that
        // writes it, and its absence must not serialise as `null` (the observed entries omit it).
        assert!(
            !json.contains("agentId"),
            "no agent id must be omitted, not null: {json}"
        );
        let with_agent = RegistryEntry {
            agent_id: Some("0123456789abcdef".into()),
            peer_protocol: Some(1),
            status: Some("idle".into()),
            ..entry
        };
        let json = serde_json::to_string(&with_agent).unwrap();
        for key in ["\"agentId\"", "\"peerProtocol\"", "\"status\""] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
    }

    /// #293: the resolved dense/embed config rides the entry under `dense`/`embed`, and BOTH keys
    /// are omitted when absent so an old or foreign entry keeps the observed shape. The API key
    /// must not appear — `SessionEmbed` carries only url and model.
    #[test]
    fn env_config_serializes_only_when_present_and_never_the_key() {
        let bare = own_entry(42, "peerX");
        let json = serde_json::to_string(&bare).unwrap();
        assert!(
            !json.contains("embed"),
            "absent embed must be omitted: {json}"
        );
        assert!(
            !json.contains("dense"),
            "absent dense must be omitted: {json}"
        );

        let recorded = RegistryEntry {
            dense: Some(true),
            embed: Some(SessionEmbed {
                url: "http://127.0.0.1:9501/v1/embeddings".into(),
                model: "gte-Qwen2".into(),
            }),
            ..bare
        };
        let json = serde_json::to_string(&recorded).unwrap();
        assert!(json.contains("\"dense\":true"), "{json}");
        assert!(json.contains("\"model\":\"gte-Qwen2\""), "{json}");
        assert!(json.contains("127.0.0.1:9501"), "{json}");
        assert!(!json.contains("api_key"), "the key is not recorded: {json}");

        // A round trip keeps both fields (the record is read back by a standalone `vitals`).
        let back: RegistryEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.dense, Some(true));
        assert_eq!(back.embed, recorded.embed);
    }

    /// A record written before #293 carries neither key and still deserialises.
    #[test]
    fn a_pre_293_entry_without_the_new_keys_still_reads() {
        let old = r#"{"pid":7,"sessionId":"s7","cwd":"/tmp","startedAt":1,"kind":"interactive",
            "entrypoint":"cli","messagingSocketPath":"/tmp/jack-1000/7.sock"}"#;
        let entry: RegistryEntry = serde_json::from_str(old).unwrap();
        assert_eq!(entry.dense, None);
        assert_eq!(entry.embed, None);
    }

    #[test]
    fn liveness_is_pid_based() {
        // Our own pid is running; a very unlikely pid is not.
        assert!(pid_is_running(std::process::id()));
        assert!(!pid_is_running(999_999));
    }

    #[test]
    fn list_peers_keeps_a_running_pid_and_drops_a_dead_one() {
        let home = scratch_dir("list");
        let live = own_entry(std::process::id(), "peerLiveNoSock");
        let dead = RegistryEntry {
            pid: 999_999,
            name: Some("peerDeadSock".into()),
            ..live.clone()
        };
        write_entry(&home, &live).unwrap();
        write_entry(&home, &dead).unwrap();

        let peers = list_peers(&home).unwrap();
        assert_eq!(peers.len(), 1, "only the running pid is a peer: {peers:?}");
        assert_eq!(peers[0].name.as_deref(), Some("peerLiveNoSock"));

        // The rendered line keeps the observed ListPeers shape, then the #749 suffix.
        let rendered = render_list(&peers);
        assert!(rendered.starts_with("1 session(s). Address one with SendMessage"));
        assert!(rendered.contains(&format!(
            "  peerLiveNoSock  ->  send to: uds:/tmp/jack-1000/{}.sock  /tmp/own  [jack/local]",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn empty_list_returns_the_no_peers_sentence() {
        assert_eq!(
            render_list(&[]),
            "No other Jack sessions are running on this machine."
        );
    }

    /// #749: the bracketed suffix names the runtime, the peer's own status when it reports one,
    /// and the clearance the model is told to read before writing.
    #[test]
    fn render_names_kind_status_and_clearance_per_peer() {
        let own = Peer {
            name: Some("mine".into()),
            address: "uds:/tmp/jack-1000/1.sock".into(),
            cwd: "/work".into(),
            kind: PeerKind::Jack,
            status: None,
            clearance: Clearance::Local,
        };
        let official = Peer {
            name: Some("theirs".into()),
            address: "uds:/tmp/fixture-official/2.sock".into(),
            cwd: "/work".into(),
            kind: PeerKind::Official,
            status: Some("idle".into()),
            clearance: Clearance::UnclearedOfficial,
        };

        let rendered = render_list(&[own, official]);
        assert!(rendered
            .contains("  mine  ->  send to: uds:/tmp/jack-1000/1.sock  /work  [jack/local]"));
        // A foreign peer carries BOTH its status and the warning, in one bracket.
        assert!(
            rendered.contains(
                "  theirs  ->  send to: uds:/tmp/fixture-official/2.sock  /work  \
                 [official/idle/uncleared-official]"
            ),
            "{rendered}"
        );
    }

    /// The kind tokens parse, and a malformed entry is refused rather than defaulted.
    #[test]
    fn location_spec_parses_kinds_and_refuses_typos() {
        assert_eq!(PeerKind::from_token("official"), Some(PeerKind::Official));
        assert_eq!(
            PeerKind::from_token(" SELF-HOSTED "),
            Some(PeerKind::SelfHosted)
        );
        assert_eq!(
            PeerKind::from_token("selfhosted"),
            Some(PeerKind::SelfHosted)
        );
        assert_eq!(PeerKind::from_token("clod"), None);

        let got = parse_locations("/tmp/a:official,/tmp/b:self-hosted");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].kind, PeerKind::Official);
        assert_eq!(got[1].kind, PeerKind::SelfHosted);
        assert_eq!(got[1].sockets, PathBuf::from("/tmp/b"));

        // A typo'd kind, an entry with no kind, and an empty directory are all skipped.
        assert!(parse_locations("/tmp/a:officialx").is_empty());
        assert!(parse_locations("/tmp/a").is_empty());
        assert!(parse_locations(":official").is_empty());
        assert!(parse_locations("  ,  ").is_empty());
        // A colon inside the directory still parses (split on the last one).
        let colon = parse_locations("/tmp/weird:dir:official");
        assert_eq!(colon.len(), 1);
        assert_eq!(colon[0].sockets, PathBuf::from("/tmp/weird:dir"));
    }

    /// A fixture peer of EACH kind in a temp dir is discovered with its own name, cwd and status;
    /// a ghost (socket whose pid is dead) and a non-pid socket name are skipped. No real path is
    /// named anywhere: both locations are scratch directories.
    #[cfg(unix)]
    #[test]
    fn discovers_a_fixture_peer_of_each_kind_and_skips_a_ghost() {
        let live = std::process::id();

        // The official kind: a socket dir plus a registry that names the session.
        let official_sockets = scratch_dir("official-sockets");
        let official_home = scratch_dir("official-home");
        bind_socket(&official_sockets, live);
        let official_entry = RegistryEntry {
            pid: live,
            session_id: "official".into(),
            cwd: "/tmp/official-cwd".into(),
            started_at: 1,
            kind: "interactive".into(),
            entrypoint: "cli".into(),
            messaging_socket_path: official_sockets
                .join(format!("{live}.sock"))
                .display()
                .to_string(),
            name: Some("official-fixture".into()),
            agent_id: Some("agent".into()),
            status: Some("shell".into()),
            peer_protocol: Some(1),
            // A foreign runtime writes neither #293 key, so the discovery path must not need them.
            dense: None,
            embed: None,
        };
        write_entry(&official_home, &official_entry).unwrap();

        // The self-hosted kind: sockets only, and one ghost to prove the pid gate.
        let self_hosted_sockets = scratch_dir("self-hosted-sockets");
        bind_socket(&self_hosted_sockets, live);
        bind_socket(&self_hosted_sockets, 999_999);
        // A socket file whose name is not a pid is not a peer either.
        let _junk = UnixListener::bind(self_hosted_sockets.join("not-a-pid.sock")).unwrap();

        let locations = [
            PeerLocation::official(&official_sockets, Some(official_home.clone())),
            PeerLocation::self_hosted(&self_hosted_sockets),
        ];
        let peers = discover(&scratch_dir("own-empty"), &locations).unwrap();

        let official = peers
            .iter()
            .find(|p| p.kind == PeerKind::Official)
            .unwrap_or_else(|| panic!("no official peer in {peers:?}"));
        assert_eq!(official.name.as_deref(), Some("official-fixture"));
        assert_eq!(official.cwd, "/tmp/official-cwd");
        assert_eq!(official.status.as_deref(), Some("shell"));
        assert_eq!(official.clearance, Clearance::UnclearedOfficial);

        let self_hosted = peers
            .iter()
            .find(|p| p.kind == PeerKind::SelfHosted)
            .unwrap_or_else(|| panic!("no self-hosted peer in {peers:?}"));
        // No registry for that location: the socket path is the address and the cwd is unknown.
        assert_eq!(self_hosted.name, None);
        assert_eq!(self_hosted.cwd, "?");
        assert_eq!(self_hosted.clearance, Clearance::Local);

        // Exactly the two live, pid-named sockets; the ghost and the junk name are gone.
        assert_eq!(peers.len(), 2, "{peers:?}");

        for dir in [&official_sockets, &official_home, &self_hosted_sockets] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A foreign location that does not exist contributes nothing rather than taking the listing
    /// (and Jack's own peers) down with it.
    #[test]
    fn discover_survives_an_absent_foreign_location() {
        let own_home = scratch_dir("discover-jack");
        write_entry(&own_home, &own_entry(std::process::id(), "onlyJack")).unwrap();

        let absent = scratch_dir("discover-absent");
        let _ = std::fs::remove_dir_all(&absent);
        let peers = discover(&own_home, &[PeerLocation::self_hosted(&absent)]).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].kind, PeerKind::Jack);
        let _ = std::fs::remove_dir_all(&own_home);
    }
}
