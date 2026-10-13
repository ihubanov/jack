//! Jack's own SAGE node lifecycle (#147): **attach-or-start**, isolated from any other brain.
//!
//! Jack must run its **own** SAGE node — its own data root, its own port — and attach only to a
//! node it can prove is Jack's. "Attach if a node is listening" must never become "inherit
//! whatever brain is up": claude-local runs a SAGE node on a different port and data root, and
//! attaching to it would load claude-local's memory — the exact thing the operator ruled against
//! in #147. So the two things this module guarantees:
//!
//! 1. **Isolation** — Jack's node binds Jack's own addresses and its bytes land under Jack's own
//!    data root, using SAGE's documented "Node isolation" environment:
//!    `SAGE_HOME`, `REST_ADDR`, `SAGE_TLS_ADDR`, `SAGE_CMT_RPC_ADDR`, `SAGE_CMT_P2P_ADDR`.
//! 2. **Ownership** — Jack records the node it started in a sentinel under its data root and only
//!    ever probes **Jack's own** port; a foreign node answering there (no live sentinel) is
//!    **refused**, never attached to.
//!
//! An absent node stays **BROKEN**, never a silent empty store (the loud-failure property the
//! staging transport already has).

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Jack's own SAGE node REST address — a port distinct from claude-local's (8099/8080), so
/// attaching on Jack's address can never reach claude-local's brain.
pub(crate) const JACK_NODE_ADDR: &str = "127.0.0.1:8097";
/// Jack's own HTTPS/MCP listen address (distinct, so secondary nodes do not compete for 8443).
const JACK_TLS_ADDR: &str = "127.0.0.1:8442";
/// Jack's own CometBFT addresses (kept off the default 26657/…).
const JACK_CMT_RPC_ADDR: &str = "tcp://127.0.0.1:26656";
const JACK_CMT_P2P_ADDR: &str = "tcp://127.0.0.1:26655";

const START_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_STALE: Duration = Duration::from_secs(120);

/// Jack's node base URL (`http://<JACK_NODE_ADDR>`).
fn jack_url() -> String {
    format!("http://{JACK_NODE_ADDR}")
}

/// Jack's config home (`.jack` or `JACK_CONFIG_DIR`), resolved by the single `jack_config` rule
/// (#153) — the module keeps **no** path constant of its own.
fn config_home() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let dir = std::env::var("JACK_CONFIG_DIR").ok();
    Some(jack_config::resolve_config_home(dir.as_deref(), &home))
}

/// Jack's own SAGE data root: `<config home>/sage` (e.g. `~/.jack/sage`). Never `~/.sage`.
pub(crate) fn sage_home() -> Option<PathBuf> {
    config_home().map(|c| c.join("sage"))
}

/// Jack's client key for the node: `SAGE_AGENT_KEY` if set, else `<data root>/agent.key`.
pub(crate) fn agent_key_path() -> Option<PathBuf> {
    sage_home().map(|h| h.join("agent.key"))
}

/// The ownership sentinel: written when Jack starts the node, recording its pid + address.
fn sentinel(home: &Path) -> PathBuf {
    home.join("jack-node.json")
}

/// Is anything answering on Jack's own port?
fn addr_answers() -> bool {
    let Ok(addr) = JACK_NODE_ADDR.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

/// Is the node on Jack's port **Jack's**? Requires a sentinel whose pid is still alive **and** a
/// live port. A bare "something answers" is not enough — that is the foreign-brain case.
fn node_is_jacks(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(sentinel(home)) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(pid) = v.get("pid").and_then(serde_json::Value::as_u64) else {
        return false;
    };
    is_alive(pid) && addr_answers()
}

fn is_alive(pid: u64) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Locate the `sage-gui` binary: `JACK_SAGE_BIN`, else `<data root>/bin/sage-gui` (where
/// `install.sh` places the bundled copy), else `sage-gui` on `PATH`.
fn find_bin(home: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("JACK_SAGE_BIN") {
        if !p.trim().is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let local = home.join("bin").join("sage-gui");
    if local.is_file() {
        return Some(local);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("sage-gui"))
        .find(|c| c.is_file())
}

/// Ensure Jack's SAGE node is up and return its base URL.
///
/// Attach if **Jack's own** node is listening; refuse a foreign node on Jack's address; otherwise
/// start Jack's node and attach. Returns a loud message (never a silent empty store) when the
/// node cannot be reached or started.
///
/// # Errors
///
/// A human-readable reason the node is unavailable (no config home, a foreign brain on Jack's
/// port, the `sage-gui` binary missing, or a start timeout).
pub(crate) fn ensure() -> Result<String, String> {
    // Never start or attach to a node from inside the crate's own unit tests (CI must not spawn
    // `sage-gui`); production builds and the shipped binary take the real path.
    if cfg!(test) {
        return Err("SAGE node lifecycle is disabled under unit tests".into());
    }
    let Some(home) = sage_home() else {
        return Err("no HOME/JACK_CONFIG_DIR to locate Jack's SAGE data root".into());
    };
    if node_is_jacks(&home) {
        return Ok(jack_url());
    }
    if addr_answers() {
        return Err(format!(
            "a SAGE node is listening on Jack's address {JACK_NODE_ADDR} but it is not Jack's \
             (no live node sentinel at {}); refusing to attach to a foreign brain",
            sentinel(&home).display()
        ));
    }
    start(&home).map(|()| jack_url())
}

fn start(home: &Path) -> Result<(), String> {
    let bin = find_bin(home).ok_or_else(|| {
        format!(
            "Jack's SAGE node binary (sage-gui) was not found: set JACK_SAGE_BIN or run \
             install.sh (expected at {})",
            home.join("bin").join("sage-gui").display()
        )
    })?;
    std::fs::create_dir_all(home).map_err(|e| format!("create {}: {e}", home.display()))?;

    // One start per host: N concurrent sessions must converge on ONE node. A create-new lock
    // serialises the check-then-start; the winner starts, the rest observe the sentinel.
    let lock = home.join("start.lock");
    let _held = acquire_lock(&lock)?;
    if node_is_jacks(home) {
        return Ok(()); // another starter won the race while we waited
    }

    let child = Command::new(&bin)
        .arg("serve")
        .env("SAGE_HOME", home)
        .env("REST_ADDR", JACK_NODE_ADDR)
        .env("SAGE_TLS_ADDR", JACK_TLS_ADDR)
        .env("SAGE_CMT_RPC_ADDR", JACK_CMT_RPC_ADDR)
        .env("SAGE_CMT_P2P_ADDR", JACK_CMT_P2P_ADDR)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start {}: {e}", bin.display()))?;

    // The sentinel is the ownership record: only a node Jack started has one.
    let record = serde_json::json!({ "pid": child.id(), "addr": JACK_NODE_ADDR });
    std::fs::write(sentinel(home), record.to_string())
        .map_err(|e| format!("write sentinel {}: {e}", sentinel(home).display()))?;

    wait_ready(home)
}

fn wait_ready(home: &Path) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < START_TIMEOUT {
        if node_is_jacks(home) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(format!(
        "Jack's SAGE node on {JACK_NODE_ADDR} did not become ready within {}s",
        START_TIMEOUT.as_secs()
    ))
}

/// A create-new lock file, with a stale-lock takeover so a crashed starter cannot wedge the node.
fn acquire_lock(path: &Path) -> Result<std::fs::File, String> {
    for _ in 0..100 {
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
        {
            Ok(f) => return Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = std::fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > LOCK_STALE);
                if stale {
                    let _ = std::fs::remove_file(path);
                    continue;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            Err(e) => return Err(format!("lock {}: {e}", path.display())),
        }
    }
    Err(format!(
        "could not acquire Jack's SAGE start lock at {}",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jack_node_address_is_its_own_port() {
        // The isolation guarantee: Jack's node port is not claude-local's (8099/8080).
        assert_eq!(JACK_NODE_ADDR, "127.0.0.1:8097");
        assert_eq!(jack_url(), "http://127.0.0.1:8097");
    }

    #[test]
    fn data_root_is_under_the_config_home_never_dot_sage() {
        // Relative paths only: an absolute `/home/...` here trips the redaction scanner.
        let cfg = Path::new(".jack");
        assert_eq!(sage_home_for(cfg), PathBuf::from(".jack/sage"));
        assert!(!sage_home_for(cfg).to_string_lossy().contains(".sage-beast"));
    }

    #[test]
    fn sentinel_lives_in_jacks_data_root() {
        assert_eq!(
            sentinel(Path::new(".jack/sage")),
            PathBuf::from(".jack/sage/jack-node.json")
        );
    }

    /// Pure form of [`sage_home`] for a given config home (the env-free part).
    fn sage_home_for(config_home: &Path) -> PathBuf {
        config_home.join("sage")
    }
}
