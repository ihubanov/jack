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

/// Jack's own SAGE node REST address — **the FALLBACK**, used only when nothing was discovered from
/// the sentinel and no `JACK_NODE_ADDR` override is set. The source of truth for a running node is
/// the address it recorded in its own sentinel (#195, operator direction).
pub(crate) const JACK_NODE_ADDR: &str = "127.0.0.1:8097";
// TLS and the CometBFT pair have **no production fallback constant**, and that is deliberate:
// unset override == dynamic selection. These three exist only so the gate can assert that no
// hardcoded number ever comes back (see `fallback_port` below), which is why they are test-only.
// Calling them "the FALLBACK" in a doc comment, as an earlier revision did, described behaviour
// the code does not have — the kind of comment that outlives the code it describes.
#[cfg(test)]
const JACK_TLS_ADDR: &str = "127.0.0.1:8442";
#[cfg(test)]
const JACK_CMT_RPC_ADDR: &str = "tcp://127.0.0.1:26658";
#[cfg(test)]
const JACK_CMT_P2P_ADDR: &str = "tcp://127.0.0.1:26659";

/// How many times to re-probe a free port before failing with a NAMED error (#195.4).
const PORT_ATTEMPTS: u32 = 16;

/// The four ports ONE `sage-gui` instance binds, all chosen at START time and all `127.0.0.1`.
///
/// **Why dynamic, not constants (#195, operator direction).** An invariant of the form "our
/// hardcoded numbers happen not to clash with theirs" degrades the instant the environment changes,
/// and it degrades SILENTLY — which is exactly what happened: REST was checked, the CometBFT pair
/// was not, and Jack's RPC was set to another node's P2P port. A port chosen because it was observed
/// free **cannot** be a port something else holds, by construction. Constants remain only as
/// documented overrides/fallbacks for anyone with firewall rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodePorts {
    pub rest: u16,
    pub tls: u16,
    pub cmt_rpc: u16,
    pub cmt_p2p: u16,
}

impl NodePorts {
    /// The four ports as a slice, for assertions and reporters.
    fn all(&self) -> [(&'static str, u16); 4] {
        [
            ("REST", self.rest),
            ("TLS", self.tls),
            ("CMT RPC", self.cmt_rpc),
            ("CMT P2P", self.cmt_p2p),
        ]
    }

    /// The four ports, named, for an error message a human can act on.
    fn describe(&self) -> String {
        self.all()
            .iter()
            .map(|(name, port)| format!("{name}={port}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Is `127.0.0.1:<port>` free to bind **right now**? The verification every selected port must pass.
pub(crate) fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Choose ONE free port. An explicit `forced` port is honoured **as-is but VERIFIED free** — a held
/// override fails LOUDLY, never silently reused. Otherwise the port is discovered by binding `0`
/// (the OS returns a free one) and re-probed up to [`PORT_ATTEMPTS`] times, failing with a NAMED
/// error on exhaustion — never a start timeout that hides the cause (#195.4, the #185 style).
///
/// `taken` carries the ports already chosen this run, so the four are **mutually distinct**.
fn pick_port(name: &str, forced: Option<u16>, taken: &[u16]) -> Result<u16, String> {
    if let Some(p) = forced {
        if taken.contains(&p) || !port_is_free(p) {
            return Err(format!(
                "{name} port {p} (explicitly set) is held or already used by this node"
            ));
        }
        return Ok(p);
    }
    for _ in 0..PORT_ATTEMPTS {
        let Ok(l) = std::net::TcpListener::bind(("127.0.0.1", 0)) else {
            continue;
        };
        let Ok(p) = l.local_addr().map(|a| a.port()) else {
            continue;
        };
        drop(l); // release so `sage-gui` can bind it
        if !taken.contains(&p) && port_is_free(p) {
            return Ok(p);
        }
    }
    Err(format!(
        "could not find a free port for {name} after {PORT_ATTEMPTS} attempts"
    ))
}

/// The `u16` an env override names (`JACK_NODE_ADDR=127.0.0.1:8097` or a `tcp://…` CMT form).
fn env_port(key: &str) -> Option<u16> {
    let raw = std::env::var(key).ok()?;
    bind_addr(&raw).map(|s| s.port())
}

/// Select all FOUR ports: env overrides honoured when set, else dynamically. Mutually distinct by
/// construction — each `pick_port` is told the ones already taken.
pub(crate) fn select_ports() -> Result<NodePorts, String> {
    let mut taken: Vec<u16> = Vec::new();
    let mut take = |name: &str, key: &str| -> Result<u16, String> {
        let p = pick_port(name, env_port(key), &taken)?;
        taken.push(p);
        Ok(p)
    };
    let rest = take("REST", "JACK_NODE_ADDR")?;
    let tls = take("TLS", "JACK_TLS_ADDR")?;
    let cmt_rpc = take("CMT RPC", "JACK_CMT_RPC_ADDR")?;
    let cmt_p2p = take("CMT P2P", "JACK_CMT_P2P_ADDR")?;
    Ok(NodePorts {
        rest,
        tls,
        cmt_rpc,
        cmt_p2p,
    })
}

const START_TIMEOUT: Duration = Duration::from_secs(30);
/// Bounded start retries, each with a FRESH port selection (#195).
const START_ATTEMPTS: u32 = 3;
const LOCK_STALE: Duration = Duration::from_secs(120);

/// The address the node recorded in Jack's sentinel, if any and well-formed.
fn sentinel_addr(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(sentinel(home)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("addr").and_then(|a| a.as_str()).map(str::to_string)
}

/// Jack's node base URL: the address from Jack's **OWN sentinel**, else the documented fallback.
/// The constant is never the source of truth for a running node — its port is chosen at start
/// (#195, operator direction).
fn node_url(home: &Path) -> String {
    match sentinel_addr(home) {
        Some(a) => format!("http://{a}"),
        None => format!("http://{JACK_NODE_ADDR}"),
    }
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

/// Is anything answering on the address Jack recorded in its own sentinel (else the fallback)?
fn addr_answers(home: &Path) -> bool {
    let addr = sentinel_addr(home).unwrap_or_else(|| JACK_NODE_ADDR.to_string());
    match addr.parse::<SocketAddr>() {
        Ok(a) => TcpStream::connect_timeout(&a, Duration::from_millis(400)).is_ok(),
        Err(_) => false,
    }
}

/// Is the node on Jack's address **Jack's**? Requires a sentinel whose pid is still alive **and** a
/// live port. A bare "something answers" is not enough — that is the foreign-brain case, and dynamic
/// selection is NOT a reason to relax this (#195).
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
    is_alive(pid) && addr_answers(home)
}

fn is_alive(pid: u64) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Is the node at `url` **provably Jack's own**?
///
/// True only when Jack's own sentinel records exactly that address **and** the recorded node is
/// alive and answering ([`node_is_jacks`]). Any other address — including a live, perfectly
/// healthy foreign brain — is **not** Jack's and must be refused.
///
/// This is the ownership check the explicit `JACK_SAGE_URL` opt-in runs (#207). Before #207 the
/// check lived only inside [`ensure`], i.e. only on the *unset* path, which inverted the risk:
/// the dangerous case (a node pointed at from the environment) was the one that skipped the
/// guard. `owns_url` lets the configured-URL path run the SAME check, so a node we cannot prove
/// is ours is named and declined rather than read silently.
pub(crate) fn owns_url(url: &str) -> bool {
    let Some(home) = sage_home() else {
        return false;
    };
    url.trim().trim_end_matches('/') == node_url(&home) && node_is_jacks(&home)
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
        return Ok(node_url(&home));
    }
    if addr_answers(&home) {
        return Err(format!(
            "a SAGE node is listening on {} but it is not Jack's (no live node sentinel at {}); \
             refusing to attach to a foreign brain",
            node_url(&home),
            sentinel(&home).display()
        ));
    }
    start(&home)?;
    Ok(node_url(&home))
}

/// The `SocketAddr` a Jack address binds, tolerating the `tcp://` scheme the CMT vars carry.
fn bind_addr(addr: &str) -> Option<SocketAddr> {
    addr.strip_prefix("tcp://").unwrap_or(addr).parse().ok()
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

    // #195: ports are SELECTED FRESH each attempt. Between probing a free port and `sage-gui`
    // binding it, something else can take it — so a failed start retries with a NEW selection,
    // bounded, and exhaustion fails with a NAMED error (never a 30s timeout hiding the cause).
    let mut last = String::new();
    let mut tried = String::new();
    for _ in 0..START_ATTEMPTS {
        let ports = select_ports()?;
        tried = ports.describe();
        match spawn_and_wait(home, &bin, ports) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    // Name the ports in the failure. A start error that does not say WHICH ports were tried sends
    // the reader hunting for a hardcoded number that is no longer there (#195.4).
    Err(format!(
        "Jack's SAGE node could not start after {START_ATTEMPTS} attempts, each with freshly \
         selected ports (last attempt: {tried}): {last}"
    ))
}

/// Spawn `sage-gui serve` on `ports`, record the ownership sentinel, and wait for readiness. On a
/// readiness failure the child is killed so the next attempt can re-select ports cleanly.
fn spawn_and_wait(home: &Path, bin: &Path, ports: NodePorts) -> Result<(), String> {
    let rest = format!("127.0.0.1:{}", ports.rest);
    let mut child = Command::new(bin)
        .arg("serve")
        .env("SAGE_HOME", home)
        .env("REST_ADDR", &rest)
        .env("SAGE_TLS_ADDR", format!("127.0.0.1:{}", ports.tls))
        .env(
            "SAGE_CMT_RPC_ADDR",
            format!("tcp://127.0.0.1:{}", ports.cmt_rpc),
        )
        .env(
            "SAGE_CMT_P2P_ADDR",
            format!("tcp://127.0.0.1:{}", ports.cmt_p2p),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start {}: {e}", bin.display()))?;

    // The sentinel is the ownership record: only a node Jack started has one, and it records the
    // address Jack CHOSE — the source of truth for `node_url`/`addr_answers` thereafter.
    let record = serde_json::json!({
        "pid": child.id(),
        "addr": rest,
        "ports": { "rest": ports.rest, "tls": ports.tls,
                   "cmt_rpc": ports.cmt_rpc, "cmt_p2p": ports.cmt_p2p },
    });
    std::fs::write(sentinel(home), record.to_string())
        .map_err(|e| format!("write sentinel {}: {e}", sentinel(home).display()))?;

    match wait_ready(home) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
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
        "Jack's SAGE node on {} did not become ready within {}s",
        node_url(home),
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
    fn jack_node_fallback_address_is_its_own_port() {
        // The FALLBACK (never the source of truth for a running node) is still not claude-local's.
        assert_eq!(JACK_NODE_ADDR, "127.0.0.1:8097");
    }

    /// The fallback port for a named address, for the "dynamic, not the fallback" assertion.
    fn fallback_port(name: &str) -> u16 {
        let a = match name {
            "REST" => JACK_NODE_ADDR,
            "TLS" => JACK_TLS_ADDR,
            "CMT RPC" => JACK_CMT_RPC_ADDR,
            _ => JACK_CMT_P2P_ADDR,
        };
        bind_addr(a).expect("fallback parses").port()
    }

    /// #195 GATE (new shape): every port Jack hands `sage-gui` was **verified free at selection
    /// time**, the four are **mutually distinct**, and **none falls back to a hardcoded value**
    /// while the dynamic path is active. The old assertion — *"Jack's port is not claude-local's"* —
    /// held for REST and broke for CometBFT; a port chosen because it was observed free cannot be
    /// one something else holds, by construction.
    #[test]
    fn selected_ports_are_free_distinct_and_dynamic() {
        for k in [
            "JACK_NODE_ADDR",
            "JACK_TLS_ADDR",
            "JACK_CMT_RPC_ADDR",
            "JACK_CMT_P2P_ADDR",
        ] {
            std::env::remove_var(k); // exercise the DYNAMIC path
        }
        let p = select_ports().expect("selection succeeds on a normal host");
        let all = p.all();
        // 1. every port was verified free at selection time.
        for (name, port) in all {
            assert!(
                port_is_free(port),
                "{name} {port} must be free at selection time"
            );
        }
        // 2. the four are mutually distinct.
        let mut ports: Vec<u16> = all.iter().map(|(_, p)| *p).collect();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 4, "the four selected ports must be distinct");
        // 3. none is the hardcoded fallback while the dynamic path is active.
        for (name, port) in all {
            assert_ne!(
                port,
                fallback_port(name),
                "{name} must be dynamically chosen, not the fallback"
            );
        }
    }

    /// NEGATIVE CONTROL (#195): a port KNOWN to be occupied must be REJECTED, never used — by the
    /// forced/override path (loud, named error) and by never being handed out dynamically.
    #[test]
    fn the_selector_rejects_a_held_port() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a probe listener");
        let held_port = held.local_addr().unwrap().port();
        assert!(
            !port_is_free(held_port),
            "the probe port is genuinely occupied"
        );
        // The forced/override path REFUSES a held port, and the error names it.
        let err =
            pick_port("X", Some(held_port), &[]).expect_err("a held override must be refused");
        assert!(
            err.contains(&held_port.to_string()),
            "the error names it: {err}"
        );
        // A dynamic pick told the port is taken never returns it.
        assert_ne!(pick_port("Y", None, &[held_port]).unwrap(), held_port);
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
