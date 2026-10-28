//! Discovery — the session registry and `ListPeers` (issue #86).
//!
//! Observed (`docs/spec/peer/peer-message-frame.md` §1, `docs/spec/peer/peering.md` §2,
//! fixture `peer/liveness.json`):
//!
//! - Peers are described by `<config-home>/sessions/<pid>.json`, one file per session.
//! - `ListPeers` returns a peer as `uds:<messagingSocketPath>` — **only if its `pid` is a
//!   running process**. A *dead* pid with a **live** socket is **not** listed, and discovery
//!   never connects/pings the socket (`peer/liveness.{json,log}`).
//! - The listed line is `  <name>  ->  send to: <addr>  <cwd>` under an
//!   `N session(s). …` header.
//!
//! **Held — not reproduced** (spec §5 discipline): the ordering of the list, the exact
//! `N session(s)` pluralisation for 0/1 vs many beyond what was observed, and what counts as a
//! "running process" beyond pid-existence.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use std::io;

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
    std::fs::create_dir_all(&dir)?;
    let path = entry_path(home, entry.pid);
    let body = serde_json::to_string(entry).map_err(io::Error::other)?;
    std::fs::write(&path, body)?;
    Ok(path)
}

/// Whether `pid` is a running process.
///
/// Observed liveness signal (`peer/liveness.json`): the upstream tool lists a peer iff its *process*
/// exists — a live socket with a dead pid is not listed. On Linux this is `/proc/<pid>`; the
/// exact predicate the upstream tool uses is not further pinned (held).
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
    /// The peer's working directory.
    pub cwd: String,
}

/// Discover live peers under `config_home`: scan `sessions/*.json`, keep entries whose **pid is
/// running**, and return them as addressable [`Peer`]s.
///
/// Ordering is by name then pid (the upstream tool's ordering was not observed — held).
pub fn list_peers(config_home: impl AsRef<Path>) -> io::Result<Vec<Peer>> {
    let dir = sessions_dir(config_home);
    let mut peers = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(peers),
        Err(err) => return Err(err),
    };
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
        });
    }
    peers.sort_by(|a, b| {
        a.name
            .as_deref()
            .unwrap_or("")
            .cmp(b.name.as_deref().unwrap_or(""))
    });
    Ok(peers)
}

/// Render the `ListPeers` text for `peers` (the observed format):
/// `N session(s). Address one with SendMessage using its address field.` then one
/// `  <name>  ->  send to: <addr>  <cwd>` line per peer. An empty list returns the upstream tool's
/// no-peers sentence.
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
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-peer-reg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn entry_serializes_with_the_observed_field_names() {
        let entry = RegistryEntry {
            pid: 42,
            session_id: "s".into(),
            cwd: "/tmp".into(),
            started_at: 1,
            kind: "interactive".into(),
            entrypoint: "cli".into(),
            messaging_socket_path: "/tmp/jack-1000/42.sock".into(),
            name: Some("peerX".into()),
            agent_id: Some("ab".into()),
        };
        let json = serde_json::to_string(&entry).unwrap();
        for key in [
            "\"sessionId\"",
            "\"startedAt\"",
            "\"messagingSocketPath\"",
            "\"agentId\"",
        ] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
        assert_eq!(entry.address(), "uds:/tmp/jack-1000/42.sock");
    }

    #[test]
    fn liveness_is_pid_based() {
        // Our own pid is running; a very unlikely pid is not.
        assert!(pid_is_running(std::process::id()));
        assert!(!pid_is_running(999_999));
    }

    #[test]
    fn list_peers_keeps_a_running_pid_and_drops_a_dead_one() {
        let home = temp_home("list");
        // A live entry (our own pid) and a dead one (999999) — the observed isolation.
        let live = RegistryEntry {
            pid: std::process::id(),
            session_id: "live".into(),
            cwd: "/tmp/peerD".into(),
            started_at: 1,
            kind: "interactive".into(),
            entrypoint: "cli".into(),
            messaging_socket_path: format!("/tmp/jack-1000/{}.sock", std::process::id()),
            name: Some("peerLiveNoSock".into()),
            agent_id: None,
        };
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

        // The rendered line matches the observed ListPeers shape.
        let rendered = render_list(&peers);
        assert!(rendered.starts_with("1 session(s). Address one with SendMessage"));
        assert!(rendered.contains(&format!(
            "  peerLiveNoSock  ->  send to: uds:/tmp/jack-1000/{}.sock  /tmp/peerD",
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
}
