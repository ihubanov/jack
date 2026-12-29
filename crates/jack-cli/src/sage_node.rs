//! Jack's own SAGE node lifecycle (#147): **attach-or-start**, isolated from any other brain.
//!
//! Jack must run its **own** SAGE node — its own data root, its own port — and attach only to a
//! node it can prove is Jack's. "Attach if a node is listening" must never become "inherit
//! whatever brain is up": another tool may run a SAGE node on a different port and data root,
//! and attaching to it would load that tool's memory — the exact thing the operator ruled against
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
//!
//! ## Teardown — a node Jack starts must not outlive its Jack (#218)
//!
//! Before #218 the child was `Stdio::null()`'d and then **dropped**: dropping a `Child` in Rust
//! neither kills nor reaps it, so the node reparented to `systemd --user` and ran until a human
//! killed it or the box rebooted. Two such orphans were found on the operator's work machine long
//! after their Jack exited (one at 14.0% CPU for 36 minutes, one at 22.8% for thirteen hours),
//! each holding four ports on a 15 W-capped laptop. So now:
//!
//! - **The sentinel counts attachers.** Each Jack that attaches records itself (its `pid` **and**
//!   its process `starttime`) in the sentinel's `attachers` list.
//! - **On exit, the LAST live attacher stops the node and removes the sentinel** ([`detach_on_exit`],
//!   called once from `main`), reaping the child it started with `kill` + `wait` (#218 item 3) —
//!   **except while the node is still in first-time setup (#364)**: a brand-new node admits its
//!   companion only after app-v24 activates (~200 blocks after genesis), and a short `jack -p`
//!   turn ends seconds into that climb, so stopping it restarted the climb from a handful of
//!   blocks every time and memory never landed. The last attacher now drops its claim and leaves
//!   the node running until the node itself reports the companion admitted; the node's own
//!   pending-plan pump advances the chain with no client attached. The hold is bounded by
//!   [`SETUP_CAP_SECS`] and every not-yet-active turn reports the node's real block height.
//! - **The hold also covers the vote, not just the climb (#364).** The instant app-v24 activates
//!   the setup hold ends, so the very turn that stored a memory stopped the node — and the node's
//!   own memory auto-voter (2 s poll) never got a live chain to vote in. The row stayed `proposed`,
//!   recall's `status='committed'` filter hid it, and every later short process cold-booted a node
//!   that died before its first poll (job 141023: `votes=(0,'')`, `voter=absent` because there was
//!   no node to answer). The last attacher therefore also leaves the node running while the
//!   node's OWN `/ready` voter block reports a proposed backlog it can still drain. Bounded by
//!   [`VOTE_HOLD_CAP_SECS`] from the FIRST hold, so a backlog that can never drain cannot pin the
//!   node's ports.
//! - **A dead attacher's claim AGES OUT.** Liveness is `pid` **plus** `starttime` (Linux
//!   `/proc/<pid>/stat` field 22; macOS the Mach process start time, #357 S3), so a RECYCLED pid
//!   never counts and a Jack that was **SIGKILLed** — which runs no
//!   exit hook — cannot pin the node forever: its stale claim is ignored by the next attacher and by
//!   [`stop`] (`jack sage stop`), the explicit escape hatch.
//!
//! Getting the age-out the OTHER way round (a crashed Jack leaving the node *unstoppable*) would
//! just reproduce the original bug with extra steps, so the "is any attacher live?" test is the
//! load-bearing part and is deliberately exact (identity, not a timeout).
//!
//! ## A SIGTERMed Jack must still tear down (#239)
//!
//! `detach_on_exit` only runs when `run` RETURNS, which a terminating signal does not let it do —
//! so a `timeout`, a killed tmux pane, or a closed tab (which deliver `SIGTERM`/`SIGHUP`) left the
//! node running. [`install_shutdown_teardown`] arms `SIGTERM`/`SIGHUP`/`SIGINT`: an
//! async-signal-safe handler RECORDS the signal and a watcher thread runs the SAME
//! [`detach_on_exit`] a clean exit runs, then re-raises so the exit status still reflects the
//! signal.
//!
//! **The node outlives ANY single attacher — including the one that started it (#260).** The
//! lifetime is owned by the attacher SET, not by one process: a later session joins the same brain
//! and keeps using it after the session that spawned it exits. A `PR_SET_PDEATHSIG` backstop used
//! to sit here; the kernel delivers that signal when the parent *thread* terminates for **any**
//! reason, a clean exit included, so it killed the node under a live second attacher and
//! contradicted this lease. It is deliberately NOT used. The residual case it covered — a Jack
//! killed with **no** handler (`SIGKILL`, the OOM killer) — is #218's documented path: its claim
//! ages out ([`live_attachers`]) and the node is stopped by the next attacher's exit or by
//! [`stop`] (`jack sage stop`). A START that never becomes ready does not rely on any of this:
//! [`spawn_and_wait`] kills and reaps that child before retrying.
//!
//! ## The local embedding tier rides the node, not one Jack (#227)
//!
//! The pinned `llama-server` is a **node-singleton**: the process that STARTS the node starts it
//! (GPU → CPU, then an explicitly configured remote as the fallback), records its URL, model, pid,
//! and start time in the sentinel as `embed`, and exports `JACK_EMBED_URL` for its own wire. A
//! later attacher adopts the recorded URL and never spawns a second server; the LAST attacher's
//! teardown stops the server with the node, by pid identity, exactly as it stops `sage-gui`.
//! A tier that cannot start is never fatal — the node still serves the board, and the mode report
//! says so (`semantic_degraded` + `jack_sage::EMBED_DOWN_ENV`), instead of claiming a semantic
//! tier nothing measured (#217 class).
//!
//! ## Shared loopback services belong to an INSTALL, not to the machine (#509)
//!
//! SAGE's managed reranker (`127.0.0.1:8082`) and managed Ollama (`127.0.0.1:11434`) bind fixed
//! device-wide ports, and SAGE's own managers adopt **anything healthy** answering there. So a
//! probe that only asks "does something answer?" lets a fresh install with its own `HOME`/
//! `JACK_CONFIG_DIR` silently use the HOST's services.
//!
//! **The managed reranker is ownership-gated in EVERY install mode (#536).** `running` is the
//! node's probe of the device-wide port, so "something answers" is never proof of ownership. The
//! only witness is the live `<SAGE_HOME>/rerankd.pid` under THIS install's data root — the record
//! SAGE writes when it SPAWNED the sidecar. Without it Jack refuses loudly (the service, the
//! address and the missing record are named), sends neither `setup/start` nor `/v1/rerank`, and
//! keeps RRF. An ordinary `~/.jack/sage` install therefore cannot adopt another instance's sidecar.
//!
//! The managed Ollama keeps the #509 rule for now: an ISOLATED install
//! ([`install_is_isolated`]) requires the `<SAGE_HOME>/ollamad.pid` record, while a normal install
//! keeps shared-service adoption, because the design intends the device's engine to be shared with
//! the operator's own SAGE node.
//!
//! ## An idle node that burns CPU is made VISIBLE, never throttled (#603)
//!
//! The node Jack spawns was measured burning **82% of one core while idle** — the cause is named on
//! the issue (note 32479: it re-reads ~2 GB of Badger value log every 2 s on its own memory
//! auto-voter, whether or not anything is asking it a question), and the operator paid that cost
//! invisibly for a long time because nothing Jack did had ever looked. So [`hold_for_votes`]'s
//! `/ready` poll — the one place this process already wakes up against a running node on a sub-two
//! second cadence — also samples the node's `/proc/<pid>/stat` CPU clock, and one line names a
//! SUSTAINED burn ([`NODE_CPU_BURN_SAMPLES`] consecutive one-second windows at or above
//! [`NODE_CPU_HIGH_WATER_PCT`]).
//!
//! It is a REPORTING bound and nothing else: no kill, no restart, no backoff, no new process and no
//! new thread, and neither the poll's cadence nor its decision changes — every exit from that loop is
//! still decided by [`vote_poll_step`]. The rate is the delta of `utime + stime` over the delta of
//! WALL clock ([`cpu_pct_between`], pure and unit-tested), never `ps`'s lifetime average, which is
//! the figure that made the burn invisible in the first place.

use jack_sage::configured_rerank_target;
use jack_sage::cuda_cache;
use jack_sage::embed_server::{start_tiered_with_order, LocalServer, StartedTier};
use jack_sage::embed_tier::{Candidate, EmbedTier, HttpProbe};
use jack_sage::judge_server;
use jack_sage::outcome::outcome_ranking_enabled;
use jack_sage::placement::{
    self, Inventory, ModelKind, ModelRequest, Overrides, Plan as PlacementPlan, Target,
};
use jack_sage::rerank_server::{
    post_reranker_settings, HttpRerankProbe, LocalRerankServer, RemoteRerankProbe, RerankKind,
    RerankLocation, RerankProbe, TryFinish, WarmingRerank, JACK_SIDECAR_LOG, MANAGED_MODEL,
    MANAGED_PORT, READY_GRACE, RERANK_PID_FILE, SETTINGS_PATH, SIDECAR_LOG, STARTUP_TIMEOUT,
};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Mutex;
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

/// How long a terminating signal's teardown may wait for the start lock.
///
/// The lock is held for the WHOLE of a start: a node boot, SAGE's managed-Ollama install
/// (`JUDGE_INSTALL_TIMEOUT`, 900 s), a reranker download, and the judge restart. A SIGTERMed jack
/// that queues behind that for [`LOCK_WAIT`] is, from the operator's chair, a jack that ignores
/// SIGTERM — the very #239 symptom. So the SIGNAL path waits only this long and then skips the
/// teardown: the claim simply ages out via [`live_attachers`] and the next attacher (or [`stop`])
/// reclaims the node, exactly the recovery a SIGKILL already relies on (#218). `stop`/`wipe` keep
/// the long wait — those are deliberate operator actions, not a termination deadline.
const TEARDOWN_LOCK_WAIT: Duration = Duration::from_secs(2);

/// How long a NON-signal caller may wait for the start lock ([`ensure`], [`stop`], [`wipe`]).
const LOCK_WAIT: Duration = Duration::from_secs(30);

// --- #603: the managed node runs in its OWN scope, never the attacher's cgroup. ---

/// Unit-name prefix for the scope the node runs in. The install id ([`install_id`]) is appended so
/// two Jack installs on one host — each with its own `SAGE_HOME`, and so its own node — never share
/// a unit. A `.scope` and not a `.service`: `systemd-run --scope` EXECs the payload rather than
/// forking a managed service, so the pid Jack records in the sentinel is the node's own pid (see
/// [`scope_command`], where that property is load-bearing for the pid-based teardown).
///
/// NO `#[cfg(unix)]`, unlike the cap/oom constants below: this one is read by [`node_scope_unit_name`],
/// which the always-compiled [`spawn_and_wait`] calls on EVERY target (the pid/name pair is computed
/// outside the `Option`, so the sentinel can record which unit a node is in). Gating it would break
/// the `windows-msvc-check` row, which compiles `jack-cli` for `x86_64-pc-windows-msvc`.
const NODE_SCOPE_UNIT_PREFIX: &str = "jack-sage-node";

/// The node scope's memory cap. The node, the managed Ollama judge IT spawns, and its own reranker
/// all live inside this one scope, so the cap has to cover the whole brain; 8G is the value the
/// operator's hand-made scope on this host uses. Overridable per install ([`NODE_SCOPE_MEMORY_MAX_ENV`]).
///
/// Unix-only because its only reader is [`node_scope_command`], which does not exist off unix; an
/// unused `const` is a `dead_code` warning and the lint rows run `-D warnings`.
#[cfg(unix)]
const NODE_SCOPE_MEMORY_MAX: &str = "8G";

/// Operator override for [`NODE_SCOPE_MEMORY_MAX`]; the literal `none` emits NO `MemoryMax`
/// property at all, which is the escape hatch for a big-memory box whose node must be unbounded.
#[cfg(unix)]
const NODE_SCOPE_MEMORY_MAX_ENV: &str = "JACK_SAGE_NODE_MEMORY_MAX";

/// How much of the cap the scope's `memory.high` is set to — three quarters (#916).
///
/// `memory.high` is the SOFT limit: the kernel reclaims there and `MemoryMax` stays the hard wall
/// that OOM-kills. Without it the scope only ever reclaims AT the cap, so it runs to the wall and
/// starts swapping first — and under zswap every swapped page is re-compressed and charged back
/// into `memory.kernel`, which is a bucket `memory.stat` attributes to no leaf key. Measured on the
/// operator host: 5.595 GB of a 8.165 GB `memory.current` sat in that unexplained kernel bucket and
/// the scope's own `memory.zswap.current` matched it to within 10 kB. A `high` below the cap makes
/// the kernel reclaim before it swaps, so the compressed copy stops growing into the wall.
#[cfg(unix)]
const NODE_SCOPE_MEMORY_HIGH_NUMERATOR: u64 = 3;
#[cfg(unix)]
const NODE_SCOPE_MEMORY_HIGH_DENOMINATOR: u64 = 4;

/// The scope's `MemoryZSwapMax` as a share of the cap — half (#916).
///
/// The tightest lever on the mechanism above: it caps the compressed-page charge ITSELF rather than
/// only reacting to it. Half the cap still leaves the brain room to be compressed while resident,
/// and once the bound is reached zswap writes pages back to the swap device and they leave the
/// cgroup. Needs systemd ≥ 254, where the property and the per-cgroup zswap accounting landed.
#[cfg(unix)]
const NODE_SCOPE_MEMORY_ZSWAP_MAX_NUMERATOR: u64 = 1;
#[cfg(unix)]
const NODE_SCOPE_MEMORY_ZSWAP_MAX_DENOMINATOR: u64 = 2;

/// The first systemd that accepts `MemoryZSwapMax` (#916).
#[cfg(unix)]
const MEMORY_ZSWAP_MAX_MIN_VERSION: u32 = 254;

/// Operator override for [`NODE_SCOPE_OOM_POLICY`].
#[cfg(unix)]
const NODE_SCOPE_OOM_POLICY_ENV: &str = "JACK_SAGE_NODE_OOM_POLICY";

/// The scope's `OOMPolicy`. `continue`, deliberately NOT `stop`: under `stop` systemd takes the
/// WHOLE scope down when ONE of its processes is OOM-killed. The judge (`ollama`/`llama-server`,
/// which the NODE spawns) and the node's own reranker are the scope's biggest consumers, so the
/// likeliest victim inside the cap is the judge — and killing the node with it takes recall down
/// too, which is the original incident at smaller scale. `continue` keeps the node answering
/// whatever the cap leaves it; the judge being gone is a degraded recall quality, and #603's
/// silent-degradation half is what SURFACES that rather than letting it be quiet.
#[cfg(unix)]
const NODE_SCOPE_OOM_POLICY: &str = "continue";

/// `XDG_RUNTIME_DIR` for this user, or `None` when the session already supplies one (#749).
///
/// `systemd-run --user` talks to the user manager over `/run/user/<uid>/bus` and finds it ONLY
/// through `XDG_RUNTIME_DIR` (or `DBUS_SESSION_BUS_ADDRESS`); with neither it exits 1 with
/// `Failed to connect to bus`, the whole scope with it. An interactive shell exports it, so the
/// gap only shows where the environment is BUILT rather than inherited: a systemd unit, a cron
/// job, and every test that `env_clear()`s — where it cost 16 of 16 tests.
///
/// Inferred rather than looked up: it cannot be found via `PWD`, and the value is
/// `/run/user/<euid>` by construction. It is passed to the CHILD only, never exported into this
/// process, so it cannot leak into anything else jack spawns.
#[cfg(unix)]
fn inferred_xdg_runtime_dir() -> Option<std::ffi::OsString> {
    // SAFETY: `geteuid` cannot fail; it reads the process's own credential.
    let dir = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
    infer_runtime_dir(
        std::env::var_os("XDG_RUNTIME_DIR").is_some(),
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some(),
        // A root user's `/run/user/0` usually does not exist, and a set-but-wrong path is worse
        // than an absent one: systemd prefers it over its own fallback instead of skipping it.
        dir.is_dir(),
        &dir,
    )
}

/// The decision half of [`inferred_xdg_runtime_dir`], pure so a unit test needs no environment.
#[cfg(unix)]
fn infer_runtime_dir(
    has_xdg: bool,
    has_dbus: bool,
    dir_exists: bool,
    dir: &Path,
) -> Option<std::ffi::OsString> {
    // Either variable is enough for the bus; a session that set one is not improved here.
    if has_xdg || has_dbus || !dir_exists {
        return None;
    }
    Some(dir.as_os_str().to_os_string())
}

/// The first systemd whose `systemd-run --scope` accepts `--property=OOMPolicy=` (#749).
///
/// systemd 249 (Ubuntu 22.04) rejects the assignment outright with `Unknown assignment:
/// OOMPolicy=continue`, and `systemd-run` exits 1 — so the WHOLE scope fails and the node never
/// starts. Debian 12 (a CI image) and later accept it. 252 is the first release known to.
#[cfg(unix)]
const OOM_POLICY_MIN_VERSION: u32 = 252;

/// Set this to run the node in the attacher's cgroup, the pre-#603 behaviour. A named opt-out,
/// not a silent fallback: on a host with no `systemd-run`, or one whose `systemd-run` has no
/// `--user` manager to reach, the wrap is skipped LOUDLY (see [`spawn_and_wait`]) and every
/// fallback line names THIS variable — so an operator whose host cannot use a scope learns the
/// switch from the start itself instead of having to be told it.
///
/// NO `#[cfg(unix)]`: [`spawn_and_wait`] reads it on every target to decide WHICH fallback sentence
/// to print, and that function is compiled for Windows too.
const NODE_SCOPE_DISABLE_ENV: &str = "JACK_SAGE_NODE_NO_SCOPE";

/// Why a node start could not be put in its own scope (#603), so the caller can say WHICH (#854).
///
/// An `Option` could only say "not scoped". These three reasons have different fixes — one is an
/// operator decision and two are properties of the host — and one sentence covering all of them
/// sent a host that HAD `systemd-run` off to look for `systemd-run`.
///
/// No `#[cfg(unix)]`: it is the error half of [`node_scope_command`]'s return type, and that
/// function exists on every target so the caller has one shape to match on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeSkip {
    /// The operator opted out ([`NODE_SCOPE_DISABLE_ENV`]).
    OptedOut,
    /// No `systemd-run` on `PATH`: no user systemd manager, or no systemd at all.
    NoSystemdRun,
    /// `systemd-run` is installed, but this host has no `--user` manager bus for it to reach — a
    /// WSL2 distro with systemd off, a container, a chroot. Measured shape: `Failed to connect to
    /// bus: No such file or directory`, exit 1, on every attempt (#854).
    NoUserBus,
}

/// Does this host have a **user manager bus** for `systemd-run --user` to talk to? (#854)
///
/// `systemd-run --user` does not start a manager; it connects to the one already running for this
/// uid over `/run/user/<uid>/bus`. A host can have the binary and still no bus — WSL2 with systemd
/// off, a container, a chroot — and there `systemd-run` exits 1 with `Failed to connect to bus`
/// **after** the payload command was handed to it, so the node never starts and the failure costs a
/// full [`START_TIMEOUT`] per attempt. Three of those is 90 s of a session spent on a bus that was
/// never there. So the absence is decided BEFORE the spawn.
///
/// The probe is a **file test**, not a `systemctl --user show-environment` call: it costs one
/// `stat`, it cannot block, needs no child process and cannot inherit a `systemctl` that is present
/// but whose own manager is down. Every runtime dir a session can legally use resolves to the same
/// socket path, so `/run/user/<uid>/bus` is checked as well as the `XDG_RUNTIME_DIR` one — a sandbox
/// (or a test) may point `XDG_RUNTIME_DIR` at a private dir while the real bus still sits on the
/// default path. `DBUS_SESSION_BUS_ADDRESS` short-circuits it: a session that named a bus explicitly
/// is not second-guessed here.
///
/// False is "no bus for THIS process", which is all `systemd-run --user` can be given.
///
/// Unix-only: its only caller is `node_scope_command`, which does not exist off unix.
#[cfg(unix)]
fn user_bus_present() -> bool {
    // SAFETY: `geteuid` cannot fail; it reads the process's own credential.
    let default_bus = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }))
        .join("bus")
        .exists();
    let xdg_bus =
        std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("bus").exists());
    bus_present(
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some(),
        xdg_bus,
        default_bus,
    )
}

/// The decision half of [`user_bus_present`], pure so a unit test needs no environment and no
/// `/run/user` of its own.
#[cfg(unix)]
fn bus_present(has_dbus_address: bool, xdg_bus: bool, default_bus: bool) -> bool {
    // A session that NAMED a bus is not second-guessed: the address can be a socket anywhere, and
    // `systemd-run` honours it over both paths checked here.
    has_dbus_address || xdg_bus || default_bus
}

// --- #218 lifecycle state, process-global. ---

/// Set once this process has attached to (or started) Jack's node, so [`detach_on_exit`] knows
/// whether it owns a claim to drop. Cleared by [`detach_on_exit`] so a double call is a no-op.
static ATTACHED: AtomicBool = AtomicBool::new(false);

/// Whether this process ATTACHED to a node that was already running, rather than starting one.
/// A later session reads this once to say, on one line, that it joined the existing brain
/// (#260 §3); a starter stays silent so the first-run output is unchanged.
static ATTACHED_EXISTING: AtomicBool = AtomicBool::new(false);

/// The `sage-gui` child THIS process spawned, if it is the one that **started** the node. Holding
/// it lets the starter `kill` + `wait` (reap) instead of reparenting on exit (#218 item 3). A
/// process that only *attached* has no child and stops the node by pid signal.
static NODE_CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// The local `llama-server` THIS process started for the node (#227). Only the process that
/// STARTED the node holds one; a later attacher joins the URL recorded in the sentinel and never
/// spawns a second server — one 2 GB GPU cannot hold two. Holding it lets the last attacher
/// `stop` (kill + wait) the server with the node, and a reaped `Child` cannot become a zombie.
static EMBED_LOCAL: Mutex<Option<LocalServer>> = Mutex::new(None);

/// Jack's own GPU reranker THIS process started (#505). Like [`EMBED_LOCAL`], only the process
/// that STARTED the node holds one, so its teardown can `stop` (kill + wait) exactly its own child;
/// an attacher adopts the URL recorded in the sentinel and never spawns a second server.
static RERANK_LOCAL: Mutex<Option<LocalRerankServer>> = Mutex::new(None);

/// The one-line judge notice the session prints before the TUI takes the screen. `None` when the
/// gate is off, the node reports it ON **and its judge answered the health probe**; a gate that
/// could not be prepared, that the node does not report as on, or whose judge cannot load says so
/// LOUDLY rather than letting facts commit unjudged in silence (#448).
static JUDGE_NOTICE: Mutex<Option<String>> = Mutex::new(None);

/// Why the managed judge could not answer at startup (#448), shared with the turn receipt. `None`
/// when the judge answered (or the gate was not consulted), so a healthy turn gains no line.
static JUDGE_UNAVAILABLE: Mutex<Option<String>> = Mutex::new(None);

/// The endpoint the node's own `start-ollama` route reported for the managed engine (#509).
///
/// The pinned node serves it on `127.0.0.1:11434`, but the route is the node's own answer, so the
/// health probe follows it instead of a Jack-side constant. `None` (an attacher, or a node that
/// answered without a URL) keeps [`judge_server::DEFAULT_OLLAMA_URL`].
static MANAGED_OLLAMA_URL: Mutex<Option<String>> = Mutex::new(None);

/// #386: the one-line embedding-tier notice the session prints before the TUI takes the screen,
/// set while the tier is chosen (or while adopting a running node's record). The bug was silent:
/// a stale `embed-engine.json` made both local tiers fail, Jack fell to remote, and NOTHING on the
/// interactive screen said so — only the sentinel showed `tier: remote`. `None` when a local tier
/// answered (the ordinary case), so a healthy session gains no line.
static EMBED_NOTICE: Mutex<Option<String>> = Mutex::new(None);

/// #436: the reranker notice printed on the ordinary screen. SAGE falls back to RRF ordering
/// SILENTLY when the reranker is off or unreachable, so a user whose recall quality dropped must see
/// the reason rather than a healthy-looking session. `None` when the managed reranker answered.
static RERANK_NOTICE: Mutex<Option<String>> = Mutex::new(None);

/// #436: set once the interactive TUI owns the terminal. The reranker is probed from a background
/// thread mid-turn, and a line written to stderr after the screen grab lands on the composer row —
/// on a fresh install it overwrote what the user was typing (#436 p8082). After the grab a reranker
/// line must not add a row to the screen at all: it goes to the debug sink, and the outcome stays
/// visible through the pre-grab startup report, `/status`, and the node's sentinel.
static SCREEN_OWNED: AtomicBool = AtomicBool::new(false);

/// Note that the interactive TUI now owns the terminal (and, on exit, that it no longer does).
#[cfg(feature = "tui")]
pub(crate) fn set_screen_owned(owned: bool) {
    SCREEN_OWNED.store(owned, Ordering::Relaxed);
}

/// Whether the interactive TUI currently owns the terminal.
///
/// Ungated on purpose: a caller that only *wants to stay off a grabbed screen* must be able to ask
/// in a default build too. Only the setter is TUI-gated, so outside the TUI this is always `false`
/// and asking is one relaxed load.
pub(crate) fn screen_owned() -> bool {
    SCREEN_OWNED.load(Ordering::Relaxed)
}

/// Say one TIER lifecycle line (`kind` is `"embed"` or `"rerank"`). Before the TUI takes the
/// screen this is the ordinary screen, as it has always been; after the grab neither stderr nor
/// the transcript may take a new row — the line lands on the composer row and overwrites what the
/// user is typing (#436 p8082, !1057 p8172) — so it goes to the debug sink only and the outcome
/// stays visible through the pre-grab startup report, `/status`, and the node's sentinel.
///
/// EVERY tier message goes through here. One unguarded `eprintln!` on a tier path is enough to
/// corrupt the frame, and the tier that runs last is the one that gets caught.
fn tier_line(kind: &str, line: &str) {
    let bare = line
        .trim_start_matches("Jack: ")
        .trim_start_matches("jack: ");
    jack_provider::debug::log(&format!("jack-{kind}: {bare}"));
    if !SCREEN_OWNED.load(Ordering::Relaxed) {
        eprintln!("{line}");
    }
}

/// One reranker lifecycle line — [`tier_line`] under the reranker's name.
fn rerank_line(line: String) {
    tier_line("rerank", &line);
}

/// One Hunch-judge lifecycle line — [`tier_line`] under the judge's own name (#454). The startup
/// smoke already writes the detailed reason to the dynmem sink; this line makes the verdict visible
/// on the pre-screen stderr as well, so an unavailable Hunch judge is never silent without
/// `--debug`. After the TUI grab it goes to `--debug` only, per [`tier_line`]'s contract.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub(crate) fn hunch_unavailable_notice(reason: &str) {
    tier_line(
        "hunch",
        &format!("jack: Hunch judge UNAVAILABLE — {reason}"),
    );
}

/// One memory-tier lifecycle line — [`tier_line`] under the memory tier's name (#733).
///
/// The two re-attach transitions ("node lost" / "node re-attached") go through the same channel as
/// every other tier line, so they reach `--debug` always and the pre-screen stderr before the TUI
/// grab — and never corrupt the frame once it is owned.
pub(crate) fn memory_node_notice(line: &str) {
    tier_line("sage", line);
}

/// #451: set once the first recall's RRF fallback has been announced. Every later fallback is
/// still reported in its own recall result and in `--debug`; the loud lifecycle line does not
/// repeat per recall.
static RERANK_FALLBACK_ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// Announce the FIRST observed rerank fallback loudly (pre-grab stderr / `--debug`) and stay
/// quiet for later ones (#451).
pub(crate) fn announce_rerank_fallback(note: &str) {
    if !RERANK_FALLBACK_ANNOUNCED.swap(true, Ordering::AcqRel) {
        rerank_line(format!("jack: {note}"));
    }
}

/// #525: at most ONE background judge warm-up per process.
///
/// The warm-up is deliberately off the session's critical path, so a second caller (an attacher
/// arm, or a repeated `ensure`) must not fire a second request at the same model.
static JUDGE_WARM_STARTED: AtomicBool = AtomicBool::new(false);

/// One memory-gate lifecycle line — [`tier_line`] under the judge's name, so a failed setup is
/// visible in `--debug` and on the pre-screen stderr stream, never only in a sentinel (#447).
fn judge_line(line: String) {
    tier_line("judge", &line);
}

/// A memory-gate setup step that succeeded (or was skipped). `--debug` only: a healthy setup is
/// not screen noise, but "nothing was logged" must never again be the report for this path (#447).
fn judge_debug(line: &str) {
    jack_provider::debug::log(&format!("jack-judge: {line}"));
}

/// One `--debug` line for the #505 placement decision. It is debug-only: a healthy placement is
/// exactly what the operator asked for, and the startup tier lines already name the outcome.
fn placement_debug(line: &str) {
    jack_provider::debug::log(&format!("jack-placement: {line}"));
}

/// How a `judge_library` decision reads in a log line (#505). `None` is not "CPU": it is an
/// unprobeable inventory, where the engine's own GPU-first autodetection is authoritative.
fn planned_library_name(judge_library: Option<&str>) -> &str {
    judge_library.unwrap_or("the engine's own GPU-first autodetect")
}

/// The human-readable judge placement for the startup verdict (#505).
fn judge_placement_description(judge_library: Option<&str>) -> String {
    match judge_library {
        Some(judge_server::OLLAMA_CPU_LIBRARY) => {
            format!(
                "the CPU ({}={})",
                judge_server::OLLAMA_LLM_LIBRARY_ENV,
                judge_server::OLLAMA_CPU_LIBRARY
            )
        }
        Some(library) => format!("the GPU ({library})"),
        None => planned_library_name(None).to_string(),
    }
}

/// The normal (non-`--debug`) gate-ON placement line (#505).
///
/// For a STOCK fallback it carries the reason the derived tag was not used — the CPU fit's numeric
/// story or the unprobeable-inventory reason — so the operator sees it without `--debug`. A derived
/// tag needs no suffix: the placement description already says GPU, and the create/failure lines
/// report the derivative separately.
fn judge_placement_line(
    judge_library: Option<&str>,
    judge_choice: &judge_server::JudgeModelChoice,
) -> String {
    let reason = if judge_choice.model == judge_server::JudgeModel::Stock
        && !judge_choice.reason.is_empty()
    {
        format!(" — {}", judge_choice.reason)
    } else {
        String::new()
    };
    format!(
        "jack: SAGE's memory judge is placed on {}, verdicts via the managed Ollama model {} at \
         {}{}{}",
        judge_placement_description(judge_library),
        judge_choice.name(),
        judge_server::DEFAULT_OLLAMA_URL,
        judge_server::JUDGE_CHAT_PATH,
        reason
    )
}

/// The node's own report of its managed reranker
/// (`GET /v1/dashboard/reranker/setup/status`, `web/reranker_setup_handler.go`).
///
/// `running` is the node's real rerank probe of the MANAGED `rerankd` sidecar (`h.Rerankd`), not
/// a pid: SAGE adopts a sidecar orphaned by a node restart, so a pid check would be wrong across
/// boots. Ownership is a SEPARATE question (#509, made unconditional for the reranker in #536):
/// the probe answers for any device-wide sidecar, so [`ensure_managed_rerank`] requires a live
/// `<SAGE_HOME>/rerankd.pid` under THIS install's data root before it adopts, starts behind, or
/// probes what `running` reports — in every install mode. `url` is that sidecar's URL (empty
/// when it never started; its default is 8082).
/// `managed` is the stored `reranker_managed` preference — `true` means SAGE brings its CPU
/// sidecar back at the next boot. This surface says NOTHING about an env-adopted manual endpoint;
/// [`RerankSettings`] is the effective-config witness (#505 defect 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RerankSetup {
    available: bool,
    running: bool,
    url: String,
    model: String,
    engine_installed: bool,
    install_supported: bool,
    model_ready: bool,
    managed: bool,
}

impl RerankSetup {
    /// The sidecar base URL, defaulting to SAGE's managed port when the node answers without one.
    fn base_url(&self) -> String {
        if self.url.is_empty() {
            format!("http://127.0.0.1:{MANAGED_PORT}")
        } else {
            self.url.clone()
        }
    }

    /// The model label the node will send (`model_name`), falling back to SAGE's display name.
    fn model_name(&self) -> String {
        if self.model.is_empty() {
            MANAGED_MODEL.to_string()
        } else {
            self.model.clone()
        }
    }
}

/// The node's **effective** reranker configuration — the surface SAGE's hybrid recall actually
/// uses (`GET /v1/dashboard/settings/reranker`; SAGE pin `234cfdf7`:
/// `web/handler_reranker.go:37-60`).
///
/// `handleGetReranker` starts from `store.RerankerInfo()` (`internal/store/sqlite.go:201-207`),
/// which returns the LIVE attached `embedding.HTTPReranker`'s model + URL, then applies any
/// persisted `reranker_*` preferences on top — the same order the boot path uses
/// (`cmd/sage-gui/node.go:549-560` env attach, `:589-610` saved-preferences override). That is
/// exactly the reranker object `SearchHybrid` calls, so it reflects an env-adopted endpoint even
/// though the MANAGED sidecar never started.
///
/// `setup/status` is NOT this surface: it reports the managed `rerankd` process (`running` is a
/// probe of `h.Rerankd.URL()`) and the stored `reranker_managed` flag
/// (`web/reranker_setup_handler.go:69-80`), so on a fresh node that adopted `SAGE_RERANK_*` at
/// boot it says `running=false, url=""` and has no idea what the live reranker is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RerankSettings {
    enabled: bool,
    url: String,
}

impl RerankSettings {
    /// Whether this is Jack's endpoint. Trailing slashes are not significant; SAGE stores and
    /// echoes the URL verbatim (`handleSaveReranker` only trims spaces).
    fn is_endpoint(&self, target: &RerankTarget) -> bool {
        self.enabled && self.url.trim_end_matches('/') == target.url.trim_end_matches('/')
    }
}

/// The endpoint Jack's own reranker serves, handed to the node at spawn (the env triple) and to
/// the dashboard's manual-save route after boot.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RerankTarget {
    /// Base URL, no `/v1/rerank` path (`SAGE_RERANK_URL`).
    url: String,
    /// Model label (`SAGE_RERANK_MODEL`).
    model: String,
    /// Wire dialect (`SAGE_RERANK_KIND`). Jack's OWN local engine always speaks llama.cpp; only
    /// the operator's remote can select another (#676 follow-up).
    kind: RerankKind,
}

impl RerankTarget {
    fn from_server(server: &LocalRerankServer) -> Self {
        Self {
            url: server.url().to_string(),
            model: server.model().to_string(),
            kind: RerankKind::LlamaCpp,
        }
    }

    /// The endpoint a just-spawned (not yet ready) engine serves. The URL is final as soon as the
    /// child is spawned, so the node can be pointed at it without waiting for the model load.
    fn from_warming(warming: &WarmingRerank) -> Self {
        Self {
            url: warming.url().to_string(),
            model: warming.model().to_string(),
            kind: RerankKind::LlamaCpp,
        }
    }
}

/// The reranker this start produced (#505 gap 3).
///
/// A warm engine (the common case) is already accepted and goes through the exact pre-async
/// reconcile/record path. A genuinely cold one is still loading: its URL is handed to the node
/// now and a background thread finishes readiness, the budget walk, and the node read-back.
enum PlannedRerank {
    /// Ready within the session grace: reconcile/record synchronously after the node is up.
    Ready(LocalRerankServer),
    /// Still loading: keep the child and finish in the background.
    Warming(WarmingRerank),
    /// #676: an operator-configured REMOTE reranker. Jack spawns nothing, so there is no child to
    /// warm, adopt, or stop — the endpoint is handed to the node and confirmed by its own report.
    Remote(RerankTarget),
}

impl PlannedRerank {
    /// The endpoint handed to the node at spawn (`SAGE_RERANK_URL`/`_MODEL`).
    fn target(&self) -> RerankTarget {
        match self {
            Self::Ready(server) => RerankTarget::from_server(server),
            Self::Warming(warming) => RerankTarget::from_warming(warming),
            Self::Remote(target) => target.clone(),
        }
    }

    /// Stop the child (teardown / a node that never came up).
    fn stop(self) {
        match self {
            Self::Ready(server) => {
                let _ = server.stop();
            }
            Self::Warming(warming) => warming.stop(),
            // Nothing to stop: the remote is not Jack's process, and stopping it is never Jack's
            // call (#676).
            Self::Remote(_) => {}
        }
    }
}

/// What the node's own report says about the manual endpoint Jack just configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JackRerankVerdict {
    /// The node reports the reranker enabled and (from setup status) unmanaged at Jack's URL.
    Confirmed,
    /// The manual save was accepted but the report could not confirm it; the server stays up
    /// because stopping it would create the dead endpoint this work exists to avoid.
    Unverified,
    /// The node demonstrably is not using Jack's endpoint: it reports the reranker OFF or still
    /// managed, or the node-operator save was refused/failed so the stored preference cannot be
    /// cleared. Stop our server and turn reranking OFF (#536: never the CPU sidecar).
    Fallback,
}

// --- #239 lifecycle: shut the node down on a TERMINATING SIGNAL, not only on a clean exit. ---

/// The fatal signal (`SIGTERM`/`SIGHUP`/`SIGINT`) that asked this process to stop, recorded by the
/// async-signal-safe handler and consumed by the watcher thread [`install_shutdown_teardown`]
/// starts. An atomic because a signal handler must not lock or allocate.
static FATAL_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Whether [`install_shutdown_teardown`] has armed the handler + watcher, so a second call is a
/// no-op (the guard also keeps a second watcher thread from being spawned).
static SHUTDOWN_ARMED: AtomicBool = AtomicBool::new(false);

/// The watcher thread [`install_shutdown_teardown`] started, kept so the process's own exit can
/// block on it ([`await_signal_shutdown`]) instead of exiting out from under a teardown in progress.
static SHUTDOWN_WATCHER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// #329: a held session's peer arm OWNS `SIGTERM`/`SIGINT` — it runs the socket + node teardown and
/// exits with its own conventional code. Without this handoff BOTH owners act on the same signal:
/// `signal_hook_registry` (which tokio's registration goes through) CHAINS to the
/// `record_fatal_signal` handler armed here instead of replacing it, so the watcher below re-raises
/// the signal with `SIG_DFL` while the peer arm is still tearing down. Whichever thread wins decides
/// the exit status, which made the `held_sigint_329` gate flake (p8239 msrv-floor 153302: status 2
/// instead of 130, on a tree whose previous pipeline ran the same binary twice green). `SIGHUP`
/// stays with the watcher — the peer arm does not register it.
static PEER_OWNS_SIGTERM: AtomicBool = AtomicBool::new(false);

/// #329: see [`PEER_OWNS_SIGTERM`]. Separate because a failed SIGINT registration must leave
/// `SIGINT` with the watcher while `SIGTERM` still moves to the peer arm.
static PEER_OWNS_SIGINT: AtomicBool = AtomicBool::new(false);

/// #329: hand the held session's peer arm the terminating signals it actually registered. Called
/// after those registrations and before the socket binds, so "the socket path exists" still implies
/// "a teardown owner is armed".
///
/// Gated with `turn`, its only caller: the peer arm exists only under `live-transport`, so the
/// default build must not carry an unused setter (`-D dead-code` is a fmt-clippy row).
#[cfg(feature = "live-transport")]
pub(crate) fn yield_termination_to_peer(sigint_registered: bool) {
    PEER_OWNS_SIGTERM.store(true, Ordering::SeqCst);
    if sigint_registered {
        PEER_OWNS_SIGINT.store(true, Ordering::SeqCst);
    }
}

/// #329: hand a plain `-p` run's Ctrl-C owner SIGINT — and SIGINT only.
///
/// The print path has no socket to unlink, so `SIGTERM`/`SIGHUP` stay with the watcher (unchanged
/// behaviour): what moves is the one signal the print driver now tears down itself. Without this
/// handoff BOTH owners act — tokio's registration CHAINS to the recorded-signal handler (see
/// [`PEER_OWNS_SIGTERM`]), so the watcher would `detach` and re-raise while the print arm is still
/// running the shell-child kill (#396), and whichever thread won would decide the exit status.
#[cfg(feature = "live-transport")]
pub(crate) fn yield_sigint_to_print_driver() {
    PEER_OWNS_SIGINT.store(true, Ordering::SeqCst);
}

/// #621: hand a plain `-p` run's SIGTERM to the same print driver that owns its SIGINT.
///
/// This is the second half of the #329 handoff above, and it exists for a different reason: a
/// harness timeout delivers `SIGTERM`, and the print path must REPORT a stopped run — its
/// `graph_counts`, usage and stop reason — instead of dying of the signal with nothing written.
/// The driver therefore arms its own SIGTERM listener, and exactly as for SIGINT the watcher must
/// stand down: tokio's registration CHAINS to the recorded-signal handler (see
/// [`PEER_OWNS_SIGTERM`]), so without this handoff the watcher would `detach` and re-raise while
/// the driver is still writing its terminal frame, and whichever thread won would decide whether
/// the harness ever saw a count.
///
/// The comment on [`yield_sigint_to_print_driver`] ("SIGTERM/SIGHUP stay with the watcher") was
/// true of #329 and is false on the `-p` path now — that is the deliberate semantics change #621
/// makes, and `docs/spec/tui/terminal-restore.md` §5 records the new ownership.
#[cfg(feature = "live-transport")]
pub(crate) fn yield_sigterm_to_print_driver() {
    PEER_OWNS_SIGTERM.store(true, Ordering::SeqCst);
}

/// Whether a peer arm owns `sig`, and so runs the teardown for it itself (#329).
///
/// ONE definition, because two callers must agree and a disagreement is a hang: the watcher stands
/// down for an owned signal, and [`await_signal_shutdown`] must not wait for a teardown the watcher
/// has deliberately declined to run.
fn signal_is_peer_owned(sig: libc::c_int) -> bool {
    #[cfg(unix)]
    {
        (sig == libc::SIGTERM && PEER_OWNS_SIGTERM.load(Ordering::SeqCst))
            || (sig == libc::SIGINT && PEER_OWNS_SIGINT.load(Ordering::SeqCst))
    }
    // Windows has no `SIGTERM`/`SIGINT` to hand over: the console-control mapping above is the
    // whole of it, and the watcher keeps every signal it records.
    #[cfg(not(unix))]
    {
        let _ = sig;
        false
    }
}

/// #239: the **async-signal-safe** half — record which fatal signal arrived and return.
///
/// The teardown cannot run HERE: [`detach_on_exit`] takes a lock and touches the filesystem, and a
/// signal handler may call neither. It runs in the watcher thread that [`install_shutdown_teardown`]
/// starts. Also called by the TUI's own signal path (which restores the terminal in its handler and
/// must not re-raise before the node is down).
///
/// #829: the unix arm now installs the `SA_SIGINFO` [`record_fatal_signal_info`] instead, so on a
/// build WITHOUT the `tui` feature (nothing else calls it) and off Windows this entry has no user
/// and `dead_code` fires. Windows keeps it for the console-control handler, which has no `siginfo`.
#[cfg(any(feature = "tui", windows))]
pub(crate) extern "C" fn record_fatal_signal(sig: libc::c_int) {
    jack_core::exit_reason::record_signal(sig, None);
    FATAL_SIGNAL.store(sig, Ordering::SeqCst);
}

/// #829: the `SA_SIGINFO` half of the same handler — which also carries the SENDER.
///
/// Without it every `SIGTERM` read identically, so a `timeout` firing, a reaper cutting seven
/// lanes and a closed window all looked the same in the log. The pid comes from `siginfo` and is
/// kept only when it is positive: a kernel-generated signal leaves the field 0, and pid 0 means
/// "no such process" rather than a sender.
///
/// A `SIGHUP`/`SIGTERM` whose parent is GONE (so we have been reparented to init) is recorded as
/// [`jack_core::exit_reason::Cause::ParentDeath`] instead of a bare signal: that is the difference
/// between "somebody asked" and "the window closed under us", and it is the shape the fleet saw.
///
/// Stores only, like the plain entry above, so it stays async-signal-safe — `getppid` included.
pub(crate) extern "C" fn record_fatal_signal_info(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ctx: *mut libc::c_void,
) {
    // SAFETY: the kernel hands a valid, non-null `siginfo_t` to a `SA_SIGINFO` handler and every
    // read here is a plain field access; `getppid` is on POSIX's async-signal-safe list.
    let sender = if info.is_null() {
        None
    } else {
        Some(unsafe { (*info).si_pid() }).filter(|pid| *pid > 0)
    };
    if unsafe { libc::getppid() } == 1 && matches!(sig, libc::SIGHUP | libc::SIGTERM) {
        jack_core::exit_reason::record(jack_core::exit_reason::Cause::ParentDeath);
    } else {
        jack_core::exit_reason::record_signal(sig, sender);
    }
    FATAL_SIGNAL.store(sig, Ordering::SeqCst);
}

/// #239: run the SAME teardown on a terminating signal that a clean exit runs — arm
/// `SIGTERM`/`SIGHUP`/`SIGINT` and start the watcher that performs it. Idempotent.
///
/// A `SIGTERM`ed jack (a `timeout`, a killed tmux pane, a closed terminal tab — the last two arrive
/// as `SIGTERM`/`SIGHUP` to the process group) used to die by the DEFAULT disposition, which runs
/// **no** cleanup at all: [`detach_on_exit`] never fired, so the node Jack started kept running (15
/// such orphans were the load-39 cause). Here the handler only RECORDS the signal and a watcher
/// thread then calls [`detach_on_exit`] and RE-RAISES with the default disposition, so the exit
/// status still reflects the signal — just after the node is down. A jack that runs no handler at
/// all (a `SIGKILL`) deliberately leaves its claim behind instead: [`live_attachers`] ages it out
/// and the node is stopped by the next attacher's exit or by [`stop`] (#218). The node must NOT die
/// with one attacher — a later session of the same identity may still be using it (#260).
pub(crate) fn install_shutdown_teardown() {
    if SHUTDOWN_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    arm_termination_handlers();
    let watcher = std::thread::spawn(|| loop {
        let sig = FATAL_SIGNAL.load(Ordering::SeqCst);
        if sig != 0 {
            // #329: a held session's peer arm owns SIGTERM/SIGINT — it runs the same teardown and
            // exits 0/130, so re-raising here would race it and die OF the signal instead.
            if !signal_is_peer_owned(sig) {
                detach_on_exit();
                // #829 follow-up: the cause is named HERE, before the re-raise, because
                // `die_of_recorded_signal` restores `SIG_DFL` and raises — the kernel kills the
                // process inside that call, so nothing after it ever runs. `emit_recorded` was
                // reachable only from `main` AFTER `await_signal_shutdown`, which is this thread's
                // join: the watcher died first and the main thread never woke, so every signalled
                // exit recorded a cause into the atomics and threw it away. That is the whole of
                // #77's "teardown does not record WHY" — five lanes ended with `jack-teardown:` as
                // their last line and not one `cause=`, while the unsignalled survivor logged
                // `cause=stdin-eof` because it reached the emit by a different path.
                jack_core::exit_reason::emit_recorded();
                // Die OF the signal — but only after the node is stopped and the sentinel removed.
                die_of_recorded_signal(sig);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    });
    if let Ok(mut slot) = SHUTDOWN_WATCHER.lock() {
        *slot = Some(watcher);
    }
}

/// Arm the terminating-signal handlers the watcher above reacts to. The handler must only RECORD
/// (an async-signal-safe store); every platform entry point below satisfies that.
///
/// #829: `sigaction` rather than `signal`, because `SA_SIGINFO` is what makes the signaller's pid
/// reach the handler — `signal` installs the one-argument form, so every `SIGTERM` read
/// identically. `sigemptyset` is on the async-signal-safe list and this runs before any thread can
/// be signalled, so the extra setup is still safe here.
#[cfg(unix)]
fn arm_termination_handlers() {
    // SAFETY: `record_fatal_signal_info` only stores into atomics (plus `getppid`), which is
    // async-signal-safe, and each `sigaction` call is given a fully-initialised `sigaction`.
    unsafe {
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = record_fatal_signal_info as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

/// Windows has no `SIGTERM`/`SIGHUP`: a Ctrl+C, a Ctrl+Break, or a closing console arrives as a
/// console control event. Register the equivalent handler and map the codes onto the unix numbers
/// the rest of this file already uses, so the watcher and the 128+code exit stay one code path.
#[cfg(windows)]
fn arm_termination_handlers() {
    // SAFETY: the handler only stores into an atomic. `SetConsoleCtrlHandler` returning FALSE
    // means it could not be added, which leaves the pre-#239 floor (no cleanup on termination)
    // rather than a different failure.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(record_console_control), 1);
    }
}

#[cfg(windows)]
unsafe extern "system" fn record_console_control(ctrl_type: u32) -> i32 {
    // A TUI must give the console back before the teardown runs: `std::process::exit` skips
    // destructors, so this handler is the only point where the alternate screen and raw mode are
    // undone (the unix arm does it from the signal handler itself).
    #[cfg(feature = "tui")]
    crate::interactive::restore_line_settings(crate::interactive::RestoreCaller::ConsoleControl);
    let sig = match ctrl_type {
        0 => libc::SIGINT,  // CTRL_C_EVENT
        1 => libc::SIGINT,  // CTRL_BREAK_EVENT
        _ => libc::SIGTERM, // CTRL_CLOSE_EVENT and the logoff/shutdown events
    };
    record_fatal_signal(sig);
    1 // handled
}

/// Die of the recorded termination once the teardown has finished: unix restores the default
/// disposition and re-raises, so the exit status reflects the signal exactly as an unhandled one
/// would. Windows has no signal to re-raise, so the conventional code is the whole of it.
#[cfg(unix)]
fn die_of_recorded_signal(sig: libc::c_int) {
    // SAFETY: restoring the default disposition and raising stops the process in the kernel.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
    // Reached only if `sig` is blocked on this thread: still die, with the conventional code.
    std::process::exit(128 + sig);
}

#[cfg(windows)]
fn die_of_recorded_signal(sig: libc::c_int) {
    std::process::exit(128 + sig);
}

/// #239: block this thread until the signal-watcher's teardown has FINISHED, so the process does not
/// exit out from under it. A no-op when no terminating signal was recorded.
///
/// The watcher's teardown **kills the node**, and that kill is what resets the main thread's
/// blocking SAGE call: the main thread then unblocks, reaches the end of `main`, and — absent this
/// join — the process exits, tearing down every other thread **including the watcher, mid-teardown**.
/// Observed as the #239 failure where the node was killed (the board read got ECONNRESET) yet the
/// sentinel survived: `stop_locked` had signalled the node but had not yet reached
/// `remove_file(sentinel)` when the process died. Joining here makes the process's exit WAIT for the
/// teardown to complete; the watcher then re-raises the signal and the process dies of it, as
/// intended. On a normal (unsignalled) exit the watcher loops forever waiting for a signal, so this
/// returns immediately rather than blocking.
pub(crate) fn await_signal_shutdown() {
    let sig = FATAL_SIGNAL.load(Ordering::SeqCst);
    if sig == 0 {
        return;
    }
    // #329: a peer-owned signal has NO watcher teardown to wait for. The watcher stands down for it
    // by design ([`signal_is_peer_owned`]) and then loops forever waiting for a signal that has
    // already arrived, so joining it would block the exit permanently — the `-p` Ctrl-C hang: the
    // run returned, named the interruption, and then never exited. Nothing is missed by returning
    // here: the owner has already run the same teardown, and `main` calls `detach_on_exit` itself.
    if signal_is_peer_owned(sig) {
        return;
    }
    let watcher = SHUTDOWN_WATCHER
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(watcher) = watcher {
        let _ = watcher.join();
    }
}

// --- Process identity: pid AND start time, so a recycled pid is never mistaken for the original. ---

/// Does that process still RUN? On a host with procfs, `/proc/<pid>` merely EXISTING is not the
/// answer: a zombie keeps its entry until its parent reaps it, while serving nothing.
///
/// That is not cosmetic — [`process_matches`] is the ownership rule, so a zombie pid "proves" that
/// an address is Jack's. It hid #160 for a whole debugging round: the node was killed by a test (so
/// a zombie for an instant) while a FOREIGN node bound the address it had freed, and the re-probe
/// adopted the stranger because the dead pid still had a `/proc` entry. The sentinel recorded no
/// start time either, so [`process_matches`] fell back to bare liveness and had nothing else to
/// contradict it. Read the state field and call `Z` (zombie) and `X`/`x` (dead) not alive.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn is_alive(pid: u64) -> bool {
    let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return Path::new(&format!("/proc/{pid}")).exists();
    };
    // Field 3 (state) is the first token AFTER the parenthesised `comm`, which may itself hold
    // spaces and parentheses — so split on the LAST `)`, exactly as [`proc_starttime`] does.
    let state = raw
        .rsplit_once(')')
        .and_then(|(_, after)| after.split_whitespace().next());
    // `None` (an unreadable shape) counts as alive: only a state we positively know is dead is dead.
    !matches!(state, Some("Z") | Some("X") | Some("x"))
}

/// `kill(pid, 0)` — the cheap liveness probe without procfs (#357 S3, macOS). Nothing is
/// delivered: success means the pid exists and this uid may signal it, `EPERM` means it exists
/// under another uid, and anything else is `ESRCH`, "no such process".
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn is_alive(pid: u64) -> bool {
    // `pid_t` is signed: a value above `i32::MAX` would be a NEGATIVE argument, and `kill` reads
    // a negative pid as a process GROUP (-1 = every process). Refuse rather than ask the wrong
    // question — the same guard `jack_peer::registry::pid_is_running` applies.
    if pid > i32::MAX as u64 {
        return false;
    }
    // SAFETY: signal 0 only performs the existence/permission check; nothing is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// `OpenProcess` + `GetExitCodeProcess` — the Windows liveness probe (/proc has no equivalent).
/// A handle that cannot be opened is a pid that is gone OR one this process may not query; only
/// `STILL_ACTIVE` counts as alive, so the failure direction is "not ours", never "kill something".
#[cfg(windows)]
fn is_alive(pid: u64) -> bool {
    win_process::open(pid, false).is_some_and(|p| win_process::alive(&p))
}

/// The `starttime` field (22) of `/proc/<pid>/stat`, or `None` if it cannot be read. The field is
/// counted from the first token AFTER the parenthesised `comm`, which may itself contain spaces and
/// parentheses — hence the split on the LAST `)` rather than a whitespace split from the front.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_starttime(pid: u64) -> Option<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = raw.rsplit_once(')')?.1;
    // After `)`: token 0 = state (field 3), so field 22 (starttime) is token index 19.
    after.split_whitespace().nth(19)?.parse().ok()
}

/// Is `unit` the scope `pid` actually sits in (#959 review, L1)?
///
/// A start-spawned watcher created its unit itself, so it needs no check. An attach-armed one takes
/// the unit from the node record, which is the first place that value is evidence rather than a
/// fact of this process: a record whose `scope` outlived its node names a unit that may now be some
/// OTHER node's live scope, and `systemctl --user stop` would take that node down first.
///
/// **A LIVE pid must be shown to be in the unit; a DEAD one is taken at its word.** While the node
/// runs, `/proc/<pid>/cgroup` answers directly and is the check. Once it is dead that file is gone,
/// and the unit stop exists precisely for that state (#749: the node's managed engine is still in
/// the cgroup, and the deterministic unit name collides with the next start), so requiring a cgroup
/// of a corpse would disable the stop exactly when it is needed. A dead pid's unit is the one it
/// was recorded in, which is what the caller wants stopped.
#[cfg(unix)]
fn unit_is_ours(pid: u64, unit: &str) -> bool {
    if !is_alive(pid) {
        return true;
    }
    let Ok(cgroup) = std::fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
        return false;
    };
    cgroup_names_unit(&cgroup, unit)
}

/// Whether `cgroup` NAMES `unit`, decided on whole path components.
///
/// Split from [`unit_is_ours`] so the decision is a pure function of a text and can be a row: the
/// runner's own cgroup is a `.service` (or a bare job path, on a container with no systemd at all),
/// so a row that could only ask about `/proc/<our pid>/cgroup` proved nothing about the shapes it
/// did not have — and it panicked outright on a box with no `.scope` anywhere.
///
/// Component equality, not `contains`: `jack-node-1.scope` must not be satisfied by
/// `jack-node-12.scope`, which a substring test would accept and so stop a stranger's unit.
///
/// A whole-line match is also accepted, for the shape that has no component at all: a container
/// with no systemd reports a bare `0::/`, and there the only name available is that line.
#[cfg(unix)]
fn cgroup_names_unit(cgroup: &str, unit: &str) -> bool {
    !unit.is_empty()
        && (cgroup
            .lines()
            .filter_map(|l| l.rsplit('/').next())
            .any(|name| name == unit)
            || cgroup.lines().any(|l| l.trim() == unit))
}

/// Windows: no cgroups, so nothing to check the unit against; the callers' stop is a no-op there.
#[cfg(not(unix))]
fn unit_is_ours(_pid: u64, _unit: &str) -> bool {
    true
}

/// Stop a node's scope UNIT, not merely its pid (#749).
///
/// Killing the node is not enough to release its scope: the node spawns SAGE's managed engine
/// INSIDE the same cgroup, so the transient unit stays populated after the node itself is gone,
/// and the next start — the same deterministic unit name — dies `Unit ... already exists`. The
/// restart after a judge install is exactly that sequence, which is what turned every
/// `judge_single_instance` arm into a three-times-retried stall.
///
/// `systemctl --user stop` takes the whole cgroup down at once and the `--collect` on the start
/// then unloads the freed unit. Best-effort: a host without a user manager, or a unit already gone,
/// must not fail a teardown that has nothing else to do.
///
/// **Bounded (#923).** This used to be `.status()`, which waits for as long as the user manager
/// takes. On a busy host the stop sat in this call for minutes while seven jobs queued behind it
/// (#922 lead), and the whole teardown inherits the stall because it is called by both
/// `stop_orphan` and the start path. A wedged manager is not a reason to hang a teardown, so
/// the wait is capped and the SIGKILL follows: the caller's job is that the unit is going away, and
/// a manager that has not finished by then holds a scope with nothing useful left in it.
#[cfg(unix)]
fn stop_scope_unit(unit: &str) {
    let Some(systemctl) = find_on_path("systemctl") else {
        return;
    };
    let spawned = std::process::Command::new(systemctl)
        .args(["--user", "stop", unit])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = spawned else {
        return;
    };
    wait_or_kill(&mut child, STOP_SCOPE_TIMEOUT);
}

/// Wait for `child` to exit, but no longer than `timeout`; SIGKILL and reap it if it outstays that
/// (#923).
///
/// Split out from [`stop_scope_unit`] so the bound is a unit test and not a claim in a comment: the
/// only thing that can be asserted about a wedged `systemctl` without a real user manager is that
/// the wait stops and the child is taken down. Returns whether it exited by itself, which is the
/// answer the row keys on. A wait the OS will not let us probe counts as "not exited": the caller's
/// job is that the unit is going away.
#[cfg(unix)]
fn wait_or_kill(child: &mut Child, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => std::thread::sleep(STOP_SCOPE_TICK),
            Err(_) => break,
        }
    }
    // Out of time: take it down and reap, so no child of ours is left behind either.
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// How long a scope stop may take before the SIGKILL (#923).
///
/// Seconds, not minutes: `systemctl stop` on a live user manager answers well inside this, and the
/// observed hang was minutes. Long enough that a busy manager is not cut short.
#[cfg(unix)]
const STOP_SCOPE_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll gap while waiting out [`STOP_SCOPE_TIMEOUT`] (#923).
#[cfg(unix)]
const STOP_SCOPE_TICK: Duration = Duration::from_millis(50);

/// Windows: no cgroups, so nothing to stop. Present anyway so `spawn_and_wait`'s retry arms need no
/// `cfg` of their own (they always compile, `scope_unit` is simply always `None` there).
#[cfg(not(unix))]
fn stop_scope_unit(_unit: &str) {}

/// The real payload pid behind an `exec`ing-or-`fork`ing `systemd-run` wrapper (#749).
///
/// The librarian's assumption that `--scope` `exec`s into the payload — so `child.id()` IS the node
/// — holds on the systemd it was measured on, but NOT on 249 (this fleet's fleet host), which forks
/// and waits. There the pid Jack records is the wrapper, and every pid-based action acts on it:
/// the sentinel never names a node, and the teardown at the end of a failed start kills only the
/// wrapper, leaving the node alive and the unit occupied for the next retry to collide with.
///
/// Ask the WRAPPER which pid it is waiting for (field 5 of `/proc/<pid>/stat`, the parent pid of a
/// child) and return the child once the candidate is real. `None` means no child YET — the caller
/// is between `spawn` and that fork — so it is resolved on a short bounded poll, not once.
#[cfg(unix)]
fn payload_pid(wrapper: u64) -> Option<u32> {
    // Only a FORKING wrapper has a payload child. Tell the two shapes apart before paying for a
    // scan: under `exec` the child pid is already the payload, so there is nothing to resolve and
    // the ordinary start must not wait.
    let comm = std::fs::read_to_string(format!("/proc/{wrapper}/comm")).ok()?;
    if !comm.trim().starts_with("systemd-run") {
        return None;
    }
    // A `/proc/<pid>/stat` child of the wrapper: `comm` may hold spaces and parens, so the scan
    // starts after the LAST `)`. Parent pid is field 4, i.e. token 1 of that tail.
    let parent_of = |pid: u64| -> Option<u32> {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        raw.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u64>() else {
            continue;
        };
        if parent_of(pid) == u32::try_from(wrapper).ok() && pid != wrapper {
            found.push(u32::try_from(pid).ok()?);
        }
    }
    // Exactly one child is the `--scope` payload; more than one means something unexpected, so
    // take the lowest (the earliest spawned) rather than a random directory order.
    found.sort_unstable();
    found.first().copied()
}

/// Without procfs ask Mach: `PROC_PIDTBSDINFO` carries `pbi_start_tvsec` / `pbi_start_tvusec`,
/// the time the process started as seconds and microseconds since boot. That is the same
/// recycled-pid discriminator `/proc`'s `starttime` gives (#218 item 4) — the *unit* differs, but
/// a recorded value is only ever compared with one this host wrote (`process_matches`).
///
/// Both fields are folded into one microsecond value: seconds alone would let a pid recycled
/// within the same second read as the original, which is the exact confusion the field exists to
/// prevent.
#[cfg(target_os = "macos")]
fn proc_starttime(pid: u64) -> Option<u64> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: `proc_bsdinfo` is a plain C struct of integers, so a zeroed value is a valid
    // out-parameter; `proc_pidinfo` writes at most `size_of` bytes and returns how many it wrote.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let rc = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    if rc != size {
        return None;
    }
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// Ask the kernel for the process creation time: `GetProcessTimes` returns a `FILETIME` counted
/// in 100 ns intervals since 1601. Same recycled-pid discriminator `/proc`'s `starttime` gives
/// (#218 item 4) — the epoch and unit differ, but a recorded value is only ever compared with one
/// this host wrote ([`process_matches`]).
#[cfg(windows)]
fn proc_starttime(pid: u64) -> Option<u64> {
    let p = win_process::open(pid, false)?;
    win_process::start_time(&p)
}

/// Neither procfs nor the Mach process info is available on this target, so no start time can be
/// read: recording `None` keeps `process_matches`'s liveness-only fallback, exactly the shape the
/// `/proc` read this replaced produced when the file was absent.
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    windows
)))]
fn proc_starttime(_pid: u64) -> Option<u64> {
    None
}

/// Is `pid` alive **and**, when a `starttime` was recorded, still the SAME process that recorded
/// it? A recycled pid has a different `starttime`, so it never reads as the original (#218 item 4).
/// With no recorded `starttime` (an older sentinel) this falls back to plain liveness.
fn process_matches(pid: u64, starttime: Option<u64>) -> bool {
    if !is_alive(pid) {
        return false;
    }
    match starttime {
        Some(st) => proc_starttime(pid) == Some(st),
        None => true,
    }
}

/// A `sage-gui serve` whose `SAGE_HOME` is gone: the shape `jack gc` reclaims (#923 item 4).
///
/// The pid alone is not identity — pids are reused — so `starttime` travels with it and
/// [`stop_leftover`] re-checks it before any signal.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub(crate) struct Leftover {
    pub pid: u64,
    pub starttime: Option<u64>,
    pub home: PathBuf,
}

/// One scan's result: what may be stopped, and what was looked at and spared — with the reason,
/// so a `--verbose` run can name it (#923 item 4).
#[cfg(unix)]
#[derive(Debug, Default)]
pub(crate) struct Scan {
    pub candidates: Vec<Leftover>,
    pub spared: Vec<(u64, String)>,
}

/// Every live `sage-gui serve` whose `SAGE_HOME` directory no longer exists (#923 item 4).
///
/// Leftovers come from builds older than the watchdog: a node started with a temporary home and
/// re-parented to the user's service manager outlives the home it serves. The watchdog
/// ([`watch`]) reaps a gone home at once, but only for a node started by a build that HAS it —
/// so the operator needs a way to clear the ones already stranded.
///
/// The home-gone test is also the whole of "no client is connected": the sentinel that lists the
/// attachers lives inside the home, so a deleted home has no attacher list left to read. That is
/// the same rule the watchdog applies — a home that is gone reaps with no grace.
///
/// `None` when `/proc` cannot be read at all, so a caller spares rather than reporting an empty
/// machine. Anything the scan cannot PROVE is spared rather than stopped, with the reason
/// recorded: an unprovable check is not a licence to stop a running service.
#[cfg(unix)]
pub(crate) fn leftover_nodes() -> Option<Scan> {
    let me = u64::from(std::process::id());
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut scan = Scan::default();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u64>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        match classify(pid) {
            Classified::Candidate(home) => scan.candidates.push(Leftover {
                pid,
                starttime: proc_starttime(pid),
                home,
            }),
            Classified::Spared(reason) => scan.spared.push((pid, reason)),
            Classified::Silent => {}
        }
    }
    Some(scan)
}

/// What one pid turned out to be: a candidate, a spared process with its reason, or a process the
/// report does not mention at all.
#[cfg(unix)]
#[derive(Debug)]
enum Classified {
    Candidate(PathBuf),
    Spared(String),
    /// A process that is not a node, or whose argv cannot be read. Not reported.
    Silent,
}

/// The whole candidate rule for one pid: its home, why it is spared, or silence.
///
/// `/proc` lists every process on the machine, so a spare reason for all of them buries the
/// handful that matter under hundreds of `not a node` and `another uid` lines. The argv test
/// therefore comes FIRST and answers silence; only a process that has proved to be a node earns a
/// reason. A node spared by any check below is the interesting case, because it looks like a
/// leftover and the operator needs to know why it was walked past.
///
/// After the argv test, five checks, each one a way the naive "the home is missing" rule would stop
/// a healthy service:
///
/// 1. **Another uid.** `/proc` lists every process on the machine. Stopping another user's node is
///    a refusal by the kernel, not a cleanup, so their nodes are not ours to reap.
/// 2. **Another mount namespace.** A node inside a container is visible here with our uid and its
///    `SAGE_HOME` (`/data/…`) does not exist out here — it looks exactly like a leftover. The
///    namespace is compared, not guessed; unreadable is treated as not ours.
/// 3. **It names a `SAGE_HOME` at all.** Unreadable environ (an older node, or another user's) is
///    a spare.
/// 4. **A relative home is resolved through the process's own cwd**, because that is what it was
///    started against; an unreadable cwd is a spare.
/// 5. **The home is provably gone** ([`gone`]).
#[cfg(unix)]
fn classify(pid: u64) -> Classified {
    let Some(argv) = proc_argv(pid) else {
        return Classified::Silent;
    };
    if !looks_like_a_node(&argv) {
        return Classified::Silent;
    }
    if !same_uid(pid) {
        return Classified::Spared("another uid".to_string());
    }
    if !same_mount_namespace(pid) {
        return Classified::Spared("another mount namespace".to_string());
    }
    let Some(home) = sage_home_of(pid) else {
        return Classified::Spared("no SAGE_HOME".to_string());
    };
    let home = if home.is_absolute() {
        home
    } else {
        // Relative to THAT process's cwd, not ours.
        let Ok(cwd) = std::fs::read_link(format!("/proc/{pid}/cwd")) else {
            return Classified::Spared("relative SAGE_HOME and no cwd".to_string());
        };
        cwd.join(home)
    };
    match gone(&home) {
        Ok(()) => Classified::Candidate(home),
        Err(reason) => Classified::Spared(reason),
    }
}

/// Whether `pid` runs as our uid (the `/proc/<pid>` directory is owned by its real uid).
///
/// An unreadable owner is a spare: we cannot signal what we cannot identify.
#[cfg(unix)]
fn same_uid(pid: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(them), Ok(us)) = (
        std::fs::metadata(format!("/proc/{pid}")),
        std::fs::metadata("/proc/self"),
    ) else {
        return false;
    };
    them.uid() == us.uid()
}

/// Whether `pid` shares our mount namespace, so that a path we check is the path it sees.
///
/// Symlinks are compared rather than inode-checked: the question is "the same namespace", and the
/// kernel names each one uniquely. Unreadable is `false` — a namespace we cannot prove is not ours.
#[cfg(unix)]
fn same_mount_namespace(pid: u64) -> bool {
    let (Ok(them), Ok(us)) = (
        std::fs::read_link(format!("/proc/{pid}/ns/mnt")),
        std::fs::read_link("/proc/self/ns/mnt"),
    ) else {
        return false;
    };
    them == us
}

/// Is `home` provably gone — not merely "the last check failed"?
///
/// [`Path::exists`] answers `false` for a permission error and for a disk that is not mounted,
/// and stopping a node whose home is only unreachable loses a working store. So the answer must be
/// `try_exists() == Ok(false)`, and the direct parent must exist as well.
///
/// **What the parent rule covers.** A home deleted out from under a running node: the directory is
/// removed, its parent is left standing, and the node is a leftover. The parent existing is the
/// proof that we are reading the same tree the node was started in, not a hole where a disk should
/// be.
///
/// **What it does not cover.** An unmounted disk. That normally leaves its empty mount point
/// standing, so the parent still exists and the home — a direct child of that mount point — reads
/// as `Ok(false)` and is spared as "parent missing" only when the mount point itself has gone. So a
/// home directly below a mount point whose disk is merely unmounted is NOT swept, while one below a
/// deleted directory is. Sparse filesystems and autofs add the same shape.
///
/// The parent rule is deliberately the *direct* parent rather than a walk to the nearest existing
/// ancestor: a walk always ends at `/`, so it proves only that something exists, and the short
/// rule spares in exactly the case that matters.
#[cfg(unix)]
fn gone(home: &Path) -> Result<(), String> {
    match home.try_exists() {
        Ok(false) => {}
        Ok(true) => return Err("SAGE_HOME exists".to_string()),
        Err(err) => return Err(format!("SAGE_HOME unreadable: {err}")),
    }
    match home.parent() {
        Some(parent) if parent.try_exists().unwrap_or(false) => Ok(()),
        Some(parent) => Err(format!("parent {} is missing", parent.display())),
        None => Err("SAGE_HOME has no parent".to_string()),
    }
}

/// Whether one process's argv is a node: the binary is `sage-gui` and its subcommand is `serve`.
///
/// **argv[0] must BE the binary** (#943 F1). Searching the whole argv for the words anywhere made
/// every program that merely names the binary a candidate — so `vim …/sage-gui serve`, and every
/// other viewer an operator pointed at it, was SIGTERM'd when its inherited `SAGE_HOME` had gone.
/// Exactly two shapes are a node:
///
/// 1. `argv[0]`'s file name is `sage-gui` and `argv[1]` is `serve` — what `execve` really produces.
/// 2. `argv[0]` is the WHOLE string `<path>sage-gui serve`, two words in one element — the
///    `exec -a 'sage-gui serve'` stand-in the rows spawn.
///
/// A shell wrapper (`sh -c 'sage-gui serve'`) is deliberately NOT a node: its argv[0]'s file name is
/// `sh`, and stopping the wrapper leaves the node it started. That is the price of the rule and it
/// is why the two shapes above are the only ones accepted.
#[cfg(unix)]
fn looks_like_a_node(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    let words: Vec<&str> = first.split_whitespace().collect();
    let named_the_binary =
        |word: &str| Path::new(word).file_name().is_some_and(|n| n == "sage-gui");
    match words[..] {
        // The `exec -a` stand-in: both words in argv[0], and nothing else in it.
        [binary, "serve"] => named_the_binary(binary),
        // The real shape: the binary alone in argv[0], `serve` in argv[1].
        [binary] => named_the_binary(binary) && argv.get(1).is_some_and(|arg| arg == "serve"),
        // Three or more words in argv[0] means a program that NAMES the binary (`vim … sage-gui
        // serve`); that is covered above only when it is exactly the two-word form.
        _ => false,
    }
}

/// One process's argv from `/proc/<pid>/cmdline`, or `None` if it is gone or unreadable.
#[cfg(unix)]
fn proc_argv(pid: u64) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv: Vec<String> = raw
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    if argv.is_empty() {
        return None;
    }
    Some(argv)
}

/// The `SAGE_HOME` this process was started with, from its environment.
#[cfg(unix)]
fn sage_home_of(pid: u64) -> Option<PathBuf> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    raw.split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"SAGE_HOME="))
        .map(|value| PathBuf::from(String::from_utf8_lossy(value).into_owned()))
}

/// Stop one leftover, and say whether a signal actually reached it (#923 item 4).
///
/// The identity is re-checked before every signal: between the listing and this call the pid may
/// have been recycled onto an unrelated process, and stopping that would be a stray kill. `false`
/// means the node was already gone or is no longer the process that was listed, and the caller
/// spares it.
///
/// **The home is asked again before the SIGTERM** (#943 F2). The candidate rule IS "the home is
/// gone", and it was proved at scan time — but the scan and the signal are not the same instant, and
/// a home recreated in between (an operator's `mkdir` back, or a restart racing the sweep) makes the
/// node no longer a leftover by the very rule that selected it. Without the second look the sweep
/// stops a node whose store is intact. `gone` is the same proof, so this is the same rule re-asked,
/// not a new one.
///
/// **A leftover without a `starttime` is spared.** [`process_matches`] falls back to bare liveness
/// when none was recorded, so any process that has since taken the pid would read as the node. The
/// scan always records one, so the only way to get here without it is a shape we could not read —
/// and an identity we cannot check is not one to SIGKILL.
///
/// `SIGTERM` first, so the node can shut down its own store, then the SIGKILL after the same
/// bounded wait a scope stop uses — a node that ignores the polite signal is not a reason to hang
/// the sweep. The wait is ten seconds, so the identity is re-checked again before the SIGKILL for
/// the same reason it was checked before the SIGTERM.
#[cfg(unix)]
pub(crate) fn stop_leftover(pid: u64, starttime: Option<u64>, home: &Path) -> bool {
    let Some(starttime) = starttime else {
        return false;
    };
    if !process_matches(pid, Some(starttime)) {
        return false;
    }
    if gone(home).is_err() {
        // The home came back after the scan, so it is not a leftover any more.
        return false;
    }
    terminate_gracefully(pid);
    let deadline = std::time::Instant::now() + STOP_SCOPE_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if !is_alive(pid) {
            return true;
        }
        std::thread::sleep(STOP_SCOPE_TICK);
    }
    if is_alive(pid) {
        // The pid may have been recycled during the wait; SIGKILL to a stranger would be silent.
        if !process_matches(pid, Some(starttime)) {
            return false;
        }
        terminate_forcefully(pid);
    }
    true
}

/// Windows has no procfs to scan for another process's argv and environment.
#[cfg(not(unix))]
#[derive(Debug, Clone)]
pub(crate) struct Leftover {
    pub pid: u64,
    pub starttime: Option<u64>,
    pub home: PathBuf,
}

#[cfg(not(unix))]
pub(crate) fn leftover_nodes() -> Option<Scan> {
    None
}

#[cfg(not(unix))]
pub(crate) fn stop_leftover(_pid: u64, _starttime: Option<u64>, _home: &Path) -> bool {
    false
}

/// The `comm` field (2) of `/proc/<pid>/stat` — the process's own short name, the string `top` and
/// `ps` show.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_comm(pid: u64) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Between the FIRST `(` and the LAST `)`: the field is parenthesised precisely because it may
    // itself hold spaces and parentheses.
    let inner = raw.split_once('(')?.1.rsplit_once(')')?.0;
    Some(inner.to_string())
}

/// BSD `ps` is the only comm source off procfs; anything else has no portable equivalent.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn proc_comm(pid: u64) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "comm=", "-p"])
        .arg(pid.to_string())
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // `ps -o comm=` prints the full path on some hosts; the basename is what `/proc` would give.
    Some(name.rsplit('/').next().unwrap_or(&name).to_string())
}

/// Is `pid` still the **exact process a record names** — same start time *and* same command name?
///
/// [`process_matches`] alone falls back to plain liveness when the record carries no `starttime`,
/// which is true of every sentinel written before #218 and of any host where the start time could
/// not be read. Liveness alone cannot tell the recorded node from an unrelated process that
/// inherited its pid, and every signalling path would then signal a stranger. Adding the RECORDED
/// name closes that hole without depending on `getppid()`: the name travels in the record, so it
/// says what THIS node was, not who happens to be the parent right now — which in CI is the test
/// harness (#920).
///
/// A record carrying no name (written by an older Jack) keeps the old behaviour.
fn recorded_process_matches(pid: u64, starttime: Option<u64>, comm: Option<&str>) -> bool {
    if !process_matches(pid, starttime) {
        return false;
    }
    match comm {
        Some(recorded) => proc_comm(pid).is_some_and(|c| c == recorded),
        None => true,
    }
}

/// The process-group id of `pid` (`pgrp`, field 5 of `/proc/<pid>/stat`).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_pgid(pid: u64) -> Option<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the LAST `)`: token 0 = state (field 3), so field 5 is token index 2.
    raw.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(2)?
        .parse()
        .ok()
}

/// Does `pid` lead its OWN process group?
///
/// `kill(-pid)` addresses the group whose **id** is `pid`. That is the node's own group only when
/// the node leads it; otherwise it is some other group — under `systemd-run --scope` the scope the
/// node joined, and for a plain child the spawner's own group, which in CI is the test harness's.
/// Signalling it there reaches processes this code did not start, which is how a group signal lands
/// on the harness (#920).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn leads_its_group(pid: u64) -> bool {
    proc_pgid(pid) == Some(pid)
}

/// Off procfs there is no portable `pgrp` read, so callers keep the group form there.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn leads_its_group(_pid: u64) -> bool {
    true
}

/// THIS process as a JSON attacher entry (`pid` + `starttime`), for the sentinel's `attachers`.
fn self_attacher() -> serde_json::Value {
    let pid = u64::from(std::process::id());
    serde_json::json!({ "pid": pid, "starttime": proc_starttime(pid) })
}

/// The address the node recorded in Jack's sentinel, if any and well-formed.
fn sentinel_addr(home: &Path) -> Option<String> {
    read_sentinel_json(home)?
        .get("addr")
        .and_then(|a| a.as_str())
        .map(str::to_string)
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
    let dir = std::env::var("JACK_CONFIG_DIR").ok();
    let home = home_dir();
    config_home_from(dir.as_deref(), home.as_deref())
}

/// The `jack_config` rule with the process environment lifted out, like `jack_config::first_set`:
/// the caller supplies the values, so the rule reads no environment itself and is testable (#377).
///
/// An explicit `JACK_CONFIG_DIR` **is** the config home and needs no `$HOME` to resolve — requiring
/// the fallback home first made an unset `$HOME` silently discard the caller's dir (#377). `$HOME`
/// is only the FALLBACK, so only the fallback is delegated to the one `jack_config` rule (#153).
fn config_home_from(dir: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    match dir.map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|home| jack_config::resolve_config_home(None, home)),
    }
}

/// Jack's shared CUDA JIT cache directory (#506): `<config home>/cuda-cache`.
///
/// The same directory is supplied to the node (and therefore to the managed Ollama's runner) and
/// to Jack's own reranker engine, so the first of the two to load `libggml-cuda` warms the cache
/// for the other. Derived from the one config-home rule, never a `$HOME` constant.
fn jack_cuda_cache_dir() -> Option<PathBuf> {
    config_home().map(|home| cuda_cache::cache_dir_under(&home))
}

/// Apply the shared CUDA JIT cache pair to the node spawn (#506).
///
/// An operator's own `CUDA_CACHE_PATH`/`CUDA_CACHE_MAXSIZE` wins (the child inherits it); only the
/// missing half is supplied, so a partial override does not disable the shared cache. When the
/// config home is unresolvable the path is omitted and the driver's default cache stands.
fn apply_cuda_cache_env(cmd: &mut Command) {
    cuda_cache::apply_cuda_cache_env_from_process(cmd, jack_cuda_cache_dir().as_deref());
}

/// The user's home directory for the config home: `$HOME` on Unix. With `JACK_CONFIG_DIR` set,
/// `resolve_config_home` still prefers it (this is only the fallback home).
#[cfg(not(windows))]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The user's home directory for the config home. Windows normally leaves `HOME` unset, so there
/// an unset `HOME` falls back to `%USERPROFILE%` — the config home then resolves to
/// `%USERPROFILE%\.jack` (#365) instead of failing to locate Jack's SAGE data root. With
/// `JACK_CONFIG_DIR` set, `resolve_config_home` still prefers it (this is only the fallback home).
#[cfg(windows)]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Whether this process is an **isolated install** — the #509 predicate.
///
/// An install is isolated when its config home is NOT the operating-system user's own default
/// (`<real home>/.jack`): a scratch `HOME` (the J1 reproduction and every `env -i HOME=…` test), or
/// an explicit `JACK_CONFIG_DIR` naming a different instance. The ordinary install — `HOME` is the
/// user's account home and the config home is the default — keeps the existing **shared-service**
/// behaviour: the device's managed sidecar/engine may have been started by the operator's own SAGE
/// node, and the spec says Jack's node adopts it.
///
/// The comparison reads the OS user record, not `$HOME`: an overridden `$HOME` is exactly the
/// isolation being detected. When that record cannot be read, the answer is `false` (not isolated)
/// so an unusual host keeps the shipped behaviour instead of losing its services on a guess.
fn install_is_isolated() -> bool {
    let Some(config) = config_home() else {
        return false;
    };
    let Some(real_home) = real_user_home() else {
        return false;
    };
    install_is_isolated_from(&config, &real_home)
}

/// The pure half of [`install_is_isolated`], so the rule is a test rather than an OS assumption.
fn install_is_isolated_from(config_home: &Path, real_home: &Path) -> bool {
    config_home != jack_config::resolve_config_home(None, real_home)
}

/// #523/#509: is an inherited `SAGE_AGENT_KEY` ANOTHER install's signing identity?
///
/// The signing key is the same ownership problem as the shared loopback services (#509): an
/// exported environment follows the shell, not `$HOME`, so `env -i HOME=…` isolation does not
/// remove it. When a scratch-`HOME` install inherited the operator's
/// `~/.jack/sage/agents/jack/agent.key`, Jack signed its requests as the operator's agent; the
/// fresh node had never admitted that principal, so `POST /v1/agent/register` created it
/// `pending_review` and the first memory write was refused `principal_pending_review`. The
/// companion its OWN genesis admitted was a different key and was never used.
///
/// Only an isolated install applies the rule; a normal install keeps the shipped env precedence
/// (the spec allows `SAGE_AGENT_KEY` to name the key). A key under this install's SAGE data root
/// is always honoured — it belongs to this brain.
pub(crate) fn inherited_client_key_is_foreign(key: &Path) -> bool {
    let Some(home) = sage_home() else {
        return false;
    };
    inherited_client_key_is_foreign_from(install_is_isolated(), key, &home)
}

/// The pure half of [`inherited_client_key_is_foreign`].
fn inherited_client_key_is_foreign_from(isolated: bool, key: &Path, home: &Path) -> bool {
    isolated && !path_is_under(key, home)
}

/// Is `path` inside `root`? Symlinks and a relative spelling are resolved first so `..` cannot
/// smuggle an outside key past the prefix test; an unresolvable path is compared as written.
fn path_is_under(path: &Path, root: &Path) -> bool {
    fn resolved(p: &Path) -> PathBuf {
        std::fs::canonicalize(p).unwrap_or_else(|_| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(p))
                    .unwrap_or_else(|_| p.to_path_buf())
            }
        })
    }
    resolved(path).starts_with(resolved(root))
}

/// #523: the one line an isolated install prints when it declines to sign as another install's
/// identity. It names both paths, so the operator can see the leak and remove the export.
pub(crate) fn foreign_client_key_reason(inherited: &Path, own: &Path) -> String {
    format!(
        "warning: ignoring inherited SAGE_AGENT_KEY={} — it is another install's SAGE identity; \
         signing as this install's own {}",
        inherited.display(),
        own.display()
    )
}

/// The operating-system user's home from its own account record, independent of `$HOME`.
#[cfg(unix)]
fn real_user_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; 4096];
    // SAFETY: `getpwuid_r` writes into `pw`/`buf` and points `result` at `pw` on success. Every
    // pointer is null-checked before dereference, and the C string is copied out while `buf` is
    // still alive.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
    Some(PathBuf::from(<OsStr as OsStrExt>::from_bytes(
        dir.to_bytes(),
    )))
}

/// Windows has no portable `getpwuid_r`; `%USERPROFILE%` is its home. As on Unix, an unreadable
/// value means "not isolated" — the shipped behaviour is the default.
#[cfg(not(unix))]
fn real_user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

/// Jack's own SAGE data root: `<config home>/sage` (e.g. `~/.jack/sage`). Never `~/.sage`.
pub(crate) fn sage_home() -> Option<PathBuf> {
    config_home().map(|c| c.join("sage"))
}

/// The directory holding Jack's companion identity on the #335 layout, `<data root>/agents/jack`
/// (owner-only). The node mints its OWN Root key at `<data root>/agent.key`; Jack never writes
/// that file.
fn companion_key_dir(home: &Path) -> PathBuf {
    home.join("agents").join("jack")
}

/// Jack's companion signing key, `<data root>/agents/jack/agent.key` (#335).
fn companion_key_path(home: &Path) -> PathBuf {
    companion_key_dir(home).join("agent.key")
}

/// A pre-#335 home: the node's own key is at `<data root>/agent.key` and Jack has not yet minted
/// its companion identity at `agents/jack/`.
///
/// #539: Jack no longer signs with that file. It used to, and on an existing node the genesis admin
/// IS that file — so every board call arrived as Root and was refused `root-not-agent`, which no
/// registration could change (the name is write-once and one key is one principal). A legacy home
/// is now migrated in place: Jack mints `agents/jack/agent.key` and signs with it, leaving the
/// node's `agent.key` and its chain exactly as found. One key per user, and that key is an ORDINARY
/// agent; the genesis/operator key belongs to the node.
///
/// This predicate still answers "does Jack still have to mint its companion identity / warn about
/// the migration?", never "which key do I sign with?" — [`ensure_client_key_in`] owns that, and on
/// every layout the answer is the companion key.
fn legacy_layout(home: &Path) -> bool {
    home.join("agent.key").is_file() && !companion_key_dir(home).exists()
}

/// The **node-operator** key: `<SAGE_HOME>/agent.key`, the node's own CEREBRUM Root identity.
///
/// `POST /v1/dashboard/settings/reranker` accepts only `isCEREBRUMOperatorRequest`, whose
/// `X-Agent-ID` must equal the node's `NodeOperatorAgentID` (`cmd/sage-gui/node.go`). On the #335
/// layout the node mints this key itself; Jack only READS it (it never writes the file) to sign
/// that one route. Jack's companion key is an ordinary agent and is refused 403. #539: this is
/// NEVER Jack's client identity on any layout — a pre-#335 home is migrated to a companion key
/// rather than signing with this file, see [`ensure_client_key_in`].
fn node_operator_key_path(home: &Path) -> PathBuf {
    home.join("agent.key")
}

// The companion agent's home domain in the genesis-only bootstrap (#335) is
// `jack_sage::split_base_domain()`: the node grants only that ONE domain, others need a Root-signed
// grant, and the split leaves are built on the same string, so it lives in one place. It is the
// split BASE, not the `AGENT_DOMAIN` constant, because `JACK_SAGE_DOMAIN` wins on every write
// (#909) — granting the constant while writing the override left the written domain unowned.

/// The companion's clearance in the genesis-only bootstrap (#335; the node accepts 0-4).
const VENDORED_AGENT_CLEARANCE: &str = "1";

/// The one-time first-time-setup headline (#335/#364). A brand-new node admits the companion only
/// after app-v24 activates, so SAGE tools answer with THIS instead of looking like a
/// Root/authorisation failure while it climbs. [`startup_grace_message`] adds the live block
/// height; the const stays as the stable phrase the tests pin and the fallback when no height is
/// observable.
pub(crate) const STARTUP_GRACE_MSG: &str = "SAGE is still starting (one-time, ~16 min)";

/// Hard ceiling on first-time setup. The pinned node's pending-plan pump advances one block every
/// 5 s (`cmd/sage-gui/upgrade_pump.go`, `defaultPumpInterval`) and app-v24 activates 200 blocks
/// after the plan is proposed (`internal/abci/app.go`, `defaultUpgradeDelayBlocks`), so ~17 min is
/// the expected climb. 30 min leaves room for a slow chain and still bounds a node that will never
/// activate.
const SETUP_CAP_SECS: u64 = 30 * 60;

/// How long the teardown may keep a node alive so its OWN voter can drain memories this turn just
/// committed (#364). The voter polls every 2 s (`internal/voter/voter.go`, `PollInterval`) and a
/// vote needs a block, so a drain needs seconds — not minutes. The cap exists because a backlog
/// that can NEVER drain (a config-disabled voter, or legacy `proposed` rows the app refuses to
/// vote) must not pin the node's four ports indefinitely.
const VOTE_HOLD_CAP_SECS: u64 = 5 * 60;

/// How long the teardown polls the node's voter block before deciding whether to keep the node up
/// (#364). `pending_proposed` is a per-tick SNAPSHOT (`internal/metrics/health.go` `VoterStatus`,
/// refreshed every `voter.PollInterval` = 2 s), not a live count, and the teardown of the very turn
/// that wrote a memory runs milliseconds after that write — so a single read almost always reports
/// the count from a tick that ran BEFORE the row existed. Polling across more than one interval is
/// what lets the next tick see the row. 3 s covers one 2 s tick plus scheduling slack.
const VOTE_SETTLE: Duration = Duration::from_millis(3000);

/// Poll granularity inside [`VOTE_SETTLE`].
const VOTE_SETTLE_POLL: Duration = Duration::from_millis(250);

/// Probe timeout for the two loopback reads. Both are tiny JSON answers from the node Jack started;
/// a slow answer is "not observable", never a reason to hang a turn.
const SETUP_PROBE_TIMEOUT: Duration = Duration::from_millis(400);

/// `USER_HZ`: the kernel's `/proc/<pid>/stat` clock tick, in ticks per second (#603).
///
/// `utime`/`stime` (fields 14 and 15) are counted in these ticks. 100 is the value every Linux
/// this fleet runs reports, and it is a **build-time** constant of the kernel (`CONFIG_HZ`), not a
/// per-process one — so a wrong value here would silently scale every rate by the same factor
/// rather than misfire on one node. Named so the arithmetic below has a visible unit.
const PROC_CLK_TCK: u64 = 100;

/// The idle-CPU high-water mark for Jack's SAGE node (#603), as a percentage of ONE core.
///
/// This is a REPORTING bound, not a limit: crossing it starts no kill, no restart and no
/// backoff — it makes a cost the operator was paying invisibly become a visible line. 50% is
/// chosen from the measurement on the issue (note 32479: 82–115% of one core while idle, and 65–100%
/// across independent 10 s windows), i.e. comfortably below the defect and comfortably above the
/// noise of a node that is actually serving a recall.
const NODE_CPU_HIGH_WATER_PCT: u64 = 50;

/// How long the node's CPU must stay above [`NODE_CPU_HIGH_WATER_PCT`] before Jack says so, in
/// samples of ONE wall-clock second (#603).
///
/// One sample is not evidence: a recall, a block commit or a compaction burst legitimately spikes
/// a node for a second. #603's defect is a CONTINUOUS loop (~57 MB/s re-read at a 2 s period), so
/// requiring the mark on two consecutive samples separates "busy" from "burning" without adding
/// window state. Two samples also cost no extra time: the watch samples on the sleeps the vote poll
/// already takes ([`VOTE_SETTLE_POLL`] inside [`VOTE_SETTLE`]), so it adds neither a sleep nor a
/// cadence of its own.
const NODE_CPU_BURN_SAMPLES: u32 = 2;

/// The shortest wall-clock WINDOW a CPU percentage is computed over (#603).
///
/// The rate is a delta of tick counters divided by the real time that passed, so the window's width
/// is the resolution: at [`PROC_CLK_TCK`] = 100 a one-second window resolves 1% of a core, and the
/// defect measured on the issue is ~80%. A sample arriving sooner than this does not replace the
/// previous one — the window simply keeps running — so a slow or jittery poll widens the window
/// rather than inventing a rate from too few ticks.
const NODE_CPU_SAMPLE: Duration = Duration::from_secs(1);

/// The first-time-setup state of Jack's node, as the node itself reports it.
///
/// The pinned node (v11.25.4) exposes exactly two observables, both read in its own source rather
/// than invented here:
/// * `GET /ready` on the REST listener — `api/rest/server.go:765`, unauthenticated (it is in the
///   auth allowlist, `api/rest/middleware/auth.go:89`). Its `vendored_agent` block reports
///   `state: "waiting_for_app_v24"` until app-v24 activates, then `state: "ready"`
///   (`cmd/sage-gui/node.go:950,955`, `cmd/sage-gui/vendored_appv24_readiness.go:9`).
/// * `GET /status` on the CometBFT RPC listener — the standard
///   `result.sync_info.latest_block_height` (a string), the number the live report read as
///   "height 8".
///
/// Reading these is what makes progress `block N` and readiness "the companion is admitted",
/// instead of a wall-clock guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupState {
    /// The companion is admitted: memory writes are accepted.
    Active,
    /// The node is still climbing to app-v24; the companion is deliberately not admitted yet.
    Waiting,
    /// The node refused its own first-party companion — a real failure, not a wait.
    Blocked,
    /// The node answered, but with a body that reports no first-time-setup verdict at all — a
    /// foreign or legacy responder. UNOBSERVABLE, never [`Self::Waiting`]: reading "no answer"
    /// as "still activating" held a node Jack did not start open forever (measured by
    /// `sage_later_agent`'s stand-in: attachers dropped to 0 with the pid alive for 60 s).
    Unknown,
}

/// [`SetupState`] plus the chain height when the node reports one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SetupProgress {
    pub state: SetupState,
    pub height: Option<u64>,
}

/// Seconds since the Unix epoch (0 if the clock is before it).
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The `vendored_agent` state inside a `GET /ready` body. Pure, so the shapes are unit-tested
/// against the literal JSON the pinned node emits.
fn parse_ready(body: &serde_json::Value) -> SetupState {
    let vendored = body.get("vendored_agent");
    let required = vendored
        .and_then(|v| v.get("required"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let state = vendored
        .and_then(|v| v.get("state"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if required {
        return match state {
            "ready" => SetupState::Active,
            "blocked" => SetupState::Blocked,
            // "waiting_for_app_v24" and "checking" are both "not admitted yet".
            _ => SetupState::Waiting,
        };
    }
    // No first-party companion configured (a legacy/ordinary home): there is no activation gate to
    // wait for, so the node's overall verdict is the answer. "degraded" still serves writes.
    match body.get("status").and_then(serde_json::Value::as_str) {
        Some("ready" | "degraded") => SetupState::Active,
        // `not_ready` is still a verdict, i.e. a node that reports setup-shaped progress.
        Some(_) => SetupState::Waiting,
        // NO verdict at all: a foreign/unknown responder, not a node mid-activation. Only a body
        // WITHOUT a status key reaches this arm (the stand-in node's task-list JSON does), and
        // treating it as `Waiting` armed the teardown hold on a node Jack never bootstrapped.
        None => SetupState::Unknown,
    }
}

/// `latest_block_height` out of a CometBFT `GET /status` body. CometBFT encodes it as a STRING;
/// accept a number too so a future encoder change is not read as "no height".
fn parse_height(body: &serde_json::Value) -> Option<u64> {
    let h = body
        .get("result")?
        .get("sync_info")?
        .get("latest_block_height")?;
    h.as_u64()
        .or_else(|| h.as_str().and_then(|s| s.parse().ok()))
        .filter(|n| *n > 0)
}

/// The node's **same-origin operator boundary**, as its dashboard SPA presents it.
///
/// On the pinned node the dashboard/admin router admits a loopback request as an operator only in
/// the browser shape: an `Origin` equal to the request authority plus `Sec-Fetch-Site:
/// same-origin`, and **no agent identity**. The Ed25519 agent headers are not a substitute — they
/// DISQUALIFY: `isLoopbackCEREBRUMBrowserRequest` rejects any `X-Agent-Id`, and
/// `cerebrumBrowserLocalityGate` answers such a request **403** even when both browser headers are
/// present (#447, measured on a scratch node). Jack holds no dashboard cookie, so it presents
/// exactly these two values (derived from the address it dials) on every operator call, and never
/// signs one. Extra headers on a public route are ignored.
fn same_origin_headers(addr: &str) -> String {
    format!("Origin: http://{addr}\r\nSec-Fetch-Site: same-origin\r\n")
}

/// A minimal loopback `GET` returning the parsed JSON body, or `None` on any failure. Hand-rolled
/// over `TcpStream` for the same reason `jack-sage`'s wire is: these are two fixed loopback probes
/// and pulling an HTTP client into the CLI for them is not worth a dependency.
///
/// A `/v1/dashboard/…` path also carries the same-origin operator headers (#447); `/ready`,
/// `/status` and the other plain routes do not need them.
fn http_get_json(addr: &str, path: &str, timeout: Duration) -> Option<serde_json::Value> {
    use std::io::{Read, Write};
    let sock: SocketAddr = addr.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&sock, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let origin = if path.starts_with("/v1/dashboard/") {
        same_origin_headers(addr)
    } else {
        String::new()
    };
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{origin}Accept: application/json\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                // Both bodies are a few hundred bytes; this is a runaway guard, not a size limit.
                if raw.len() > 256 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.trim_start_matches('\r')
            .trim_start_matches('\n')
            .to_string()
    };
    serde_json::from_str(body.trim()).ok()
}

/// One loopback request to a **dashboard operator route**, returning `(status, body)`.
///
/// The shape is the local dashboard SPA's and nothing else: both same-origin headers from
/// [`same_origin_headers`], and **no agent identity**. An agent identity cannot ride along (#447):
/// the node's browser arm rejects any request carrying `X-Agent-Id` outright (`web/handler.go`
/// `isLoopbackCEREBRUMBrowserRequest`), and `cerebrumBrowserLocalityGate` answers a signed
/// non-operator with **403** even when the browser headers are present. Measured on a scratch node
/// (v11.23 line): browser-only 200, the same headers plus `X-Agent-Id` 403, bare unsigned 403.
///
/// A streamed `install-engine` / `download` response is close-delimited (the handler closes at
/// `done`), so those are read to EOF; a sized or chunked response stops as soon as its frame is
/// complete. `timeout` is a per-read bound and the caller supplies the overall budget.
fn http_request_operator(
    addr: &str,
    method: &str,
    path: &str,
    body: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    use std::io::Write;
    let sock: SocketAddr = addr
        .parse()
        .map_err(|e| format!("bad node address {addr}: {e}"))?;
    let mut stream = TcpStream::connect_timeout(&sock, RERANK_PROBE_TIMEOUT)
        .map_err(|e| format!("connect {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{origin}Accept: application/json\r\nConnection: close\r\n\r\n",
        body.len(),
        origin = same_origin_headers(addr)
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write request: {e}"))?;
    let raw = read_http_response(&mut stream)?;
    parse_operator_response(&raw)
}

/// Split one dashboard answer into `(status, body)`.
///
/// #857: the head terminator is OPTIONAL. A truncated answer still carries a status line and,
/// usually, the node's own refusal text, and it is far more useful to hand both to the caller than
/// to replace them with "malformed response: no header terminator" — the wording that hid the real
/// cause on the install this issue comes from. An unterminated head simply has no body; a first
/// line that is not a status line stays a named error, because a caller cannot act on a status it
/// could not read.
fn parse_operator_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            format!(
                "malformed status line: {:?}",
                head.lines().next().unwrap_or_default()
            )
        })?;
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok((status, body.into_bytes()))
}

/// Read one HTTP/1.1 response off `stream`, framed by `Content-Length` (or the chunked terminator)
/// rather than by the peer's close.
///
/// `read_to_end` waits for EOF, so a node that writes a complete sized body and then keeps the
/// socket open sat on the read timeout and threw the answer away (`read response: Resource
/// temporarily unavailable`). A timed-out read after a COMPLETE frame is not an error; an
/// incomplete head is.
fn read_http_response(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    use std::io::Read;

    /// How the body's end is known.
    enum Frame {
        /// The head has not arrived yet.
        Unframed,
        /// `sep + 4 + len` bytes total.
        Sized(usize),
        /// Ends at the zero chunk's terminator.
        Chunked,
        /// No length and no chunking: the peer's close is the only terminator.
        Close,
    }

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut frame = Frame::Unframed;
    loop {
        if matches!(frame, Frame::Unframed) {
            if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
                frame = if head.contains("transfer-encoding: chunked") {
                    Frame::Chunked
                } else if let Some(len) = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                }) {
                    Frame::Sized(sep + 4 + len)
                } else {
                    Frame::Close
                };
            }
        }
        match frame {
            Frame::Sized(total) if raw.len() >= total => break,
            Frame::Chunked if raw.ends_with(b"0\r\n\r\n") => break,
            _ => {}
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            // A close-delimited body can end on the deadline; the caller's parser decides whether
            // what arrived is a usable frame.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) => return Err(format!("read response: {e}")),
        }
    }
    // #857: a truncated answer is returned rather than dropped. The node can write a status line and
    // a refusal body and still close unterminated; throwing those bytes away here is what made a
    // node that HAD answered read as "read response: no header terminator", so the reranker save was
    // declared unsendable and reranking was turned off. `http_request_operator` parses a head with
    // or without its terminator; zero bytes stays a named error.
    if raw.is_empty() {
        return Err("read response: the node closed without answering".to_string());
    }
    Ok(raw)
}

/// Status and FULL body of one loopback response, read to EOF (sized or chunked).
///
/// The name differs from `read_http_response` (the bare-bytes reader used by the older planning
/// probes): the two have different return types, and Rust has no overloading.
///
/// The managed-Ollama install route streams `text/plain` progress for as long as the download
/// runs, so the response is read to its terminator rather than the first buffer; the size cap is a
/// runaway guard, not a length anyone expects.
fn read_http_response_full(stream: &mut TcpStream) -> Option<(u16, String)> {
    use std::io::Read;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > 4 * 1024 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Some((status, body))
}

/// A loopback `POST` to a dashboard operator route, returning the status and FULL body.
/// `install-ollama` streams progress lines and terminates with `done: 0`, so the body is what
/// decides success; the status alone is the stream's *opening* verdict. The shape is
/// [`http_request_operator`]'s — browser headers, no agent identity (#447).
fn http_post_operator_stream(addr: &str, path: &str, timeout: Duration) -> Option<(u16, String)> {
    use std::io::Write;
    let sock: SocketAddr = addr.parse().ok()?;
    let payload = b"{}";
    let mut stream = TcpStream::connect_timeout(&sock, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{origin}Accept: */*\r\nConnection: close\r\n\r\n",
        payload.len(),
        origin = same_origin_headers(addr)
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(payload).ok()?;
    read_http_response_full(&mut stream)
}

/// A named reason for a non-200 answer from a dashboard operator route, so a 401/403 is reported
/// as what it is instead of the opaque "did not answer" (#447). Both branches mean Jack's setup
/// step did not run; neither is retried.
fn operator_refusal(status: u16, what: &str) -> String {
    match status {
        401 => format!(
            "{what} answered HTTP 401 — the node's dashboard is encrypted, and Jack presents the \
             operator browser shape with no session"
        ),
        403 => format!(
            "{what} answered HTTP 403 — the node declined operator authority for a loopback \
             browser-shaped request"
        ),
        _ => format!("{what} answered HTTP {status}"),
    }
}

/// Decode an HTTP/1.1 chunked body. `Go`'s `net/http` streams small JSON this way when it cannot
/// size the response, so `/status` may arrive chunked where `/ready` does not.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size_line.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        if after.len() < size {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].trim_start_matches("\r\n");
    }
    out
}

/// Ask the node Jack started what its first-time setup state is. `None` means UNOBSERVABLE (no
/// sentinel, or the node did not answer) — never "ready".
pub(crate) fn setup_progress(home: &Path) -> Option<SetupProgress> {
    let sentinel = read_sentinel_json(home)?;
    let addr = sentinel.get("addr").and_then(serde_json::Value::as_str)?;
    let state = parse_ready(&http_get_json(addr, "/ready", SETUP_PROBE_TIMEOUT)?);
    let height = sentinel
        .get("ports")
        .and_then(|p| p.get("cmt_rpc"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| {
            http_get_json(&format!("127.0.0.1:{port}"), "/status", SETUP_PROBE_TIMEOUT)
        })
        .as_ref()
        .and_then(parse_height);
    Some(SetupProgress { state, height })
}

/// #364: the node Jack bootstrapped is still in first-time setup, and the sentinel is young enough
/// for that to be plausible. This is the ONE predicate behind both the "still starting" message
/// and the teardown hold, so the two can never disagree.
fn first_setup_pending(home: &Path) -> Option<SetupProgress> {
    let sentinel = read_sentinel_json(home)?;
    let at = sentinel.get("bootstrap_at")?.as_u64()?;
    if !setup_window_open(at, unix_now()) {
        return None;
    }
    let progress = setup_progress(home)?;
    (progress.state == SetupState::Waiting).then_some(progress)
}

/// Is a bootstrap begun at `bootstrap_at` still inside the bounded setup window at `now`? Pure so
/// the bound is a test, not a hope: past it the node is a stuck install, not a "still starting"
/// one, and the message must stop claiming otherwise.
fn setup_window_open(bootstrap_at: u64, now: u64) -> bool {
    now.saturating_sub(bootstrap_at) < SETUP_CAP_SECS
}

/// The node's own `voter` block from `GET /ready` (#364) — the per-tick snapshot
/// `internal/voter` mirrors into `internal/metrics` `VoterStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VoterStatus {
    running: bool,
    checked: bool,
    pending_proposed: u64,
}

/// The `voter` block inside a `GET /ready` body. `None` when the body carries no block: a node
/// that does not report its voter says NOTHING about it, so the caller must not read that as
/// "idle". Job 141023 is exactly this trap — its `voter=absent` line was printed while no node
/// was answering at all, and it read as "the auto-voter is missing".
fn parse_voter_block(body: &serde_json::Value) -> Option<VoterStatus> {
    let v = body.get("voter")?.as_object()?;
    Some(VoterStatus {
        running: v.get("running").and_then(serde_json::Value::as_bool)?,
        checked: v
            .get("checked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        pending_proposed: v
            .get("pending_proposed")
            .and_then(serde_json::Value::as_u64)?,
    })
}

/// Ask Jack's node whether it still has proposed memories its own voter can commit. `None` is
/// UNOBSERVABLE (no sentinel/address, the node did not answer, or a body with no voter block) —
/// never "drained".
fn pending_votes(home: &Path) -> Option<VoterStatus> {
    let sentinel = read_sentinel_json(home)?;
    let addr = sentinel.get("addr").and_then(serde_json::Value::as_str)?;
    parse_voter_block(&http_get_json(addr, "/ready", SETUP_PROBE_TIMEOUT)?)
}

/// One decision step over a `GET /ready` voter read during teardown (#364).
///
/// `pending_proposed` is a per-tick SNAPSHOT, so a zero is ambiguous: it can be a stale read taken
/// before the row this turn wrote, or a genuinely drained queue. A zero must therefore NOT stop the
/// node — it means "poll across one more tick". Job 141339 is exactly the stale-zero shape: the row
/// was present and indexed (`memories_fts` carried the phrase) with `votes=(0,'')`, while the node
/// was already gone 0.5 s after the store turn and the voter never took a tick with the row in
/// front of it. Only a running voter that reports a backlog holds immediately, and a voter that is
/// not running stops (nothing can drain it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VotePoll {
    /// A running voter reports a proposed backlog it can commit — leave the node up.
    Hold,
    /// The node reports its voter is NOT running — nothing can drain it, so stop.
    Stop,
    /// Unreadable, unticked, or a stale zero — wait for the next tick.
    KeepPolling,
}

fn vote_poll_step(voter: Option<&VoterStatus>) -> VotePoll {
    match voter {
        Some(v) if !v.running => VotePoll::Stop,
        // `checked` is false only before the voter's first report; until then `pending_proposed`
        // is the zero default, indistinguishable from a stale or drained count.
        Some(v) if v.checked && v.pending_proposed > 0 => VotePoll::Hold,
        _ => VotePoll::KeepPolling,
    }
}

/// Whether a vote hold already running may continue (#364). Measured from the FIRST hold so a
/// backlog that can never drain (an app that refuses legacy `proposed` rows, a config-disabled
/// voter) cannot pin the node's four ports forever.
fn vote_hold_within_cap(hold_since: Option<u64>, now: u64) -> bool {
    match hold_since {
        None => true,
        Some(at) => now.saturating_sub(at) < VOTE_HOLD_CAP_SECS,
    }
}

// --- #603: the node's own CPU, sampled on the vote poll that already runs. ---

/// One reading of the node process's CPU clock (#603): the cumulative `utime + stime` from
/// `/proc/<pid>/stat`, and the real time the read was taken.
///
/// Both halves are needed to get a RATE. `ps` reports the LIFETIME average, which is why the burn
/// stayed invisible: a node that has been idle at 82% of a core for hours and one that did 82% of
/// one core's work in a single burst during startup report the same figure there. A delta of ticks
/// over a delta of wall clock is the only form that answers "is it burning NOW".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuSample {
    /// `utime + stime` (fields 14 and 15), in [`PROC_CLK_TCK`] ticks since the process started.
    ticks: u64,
    /// When this reading was taken. Real (wall) time, not CPU time: it is the denominator.
    at: Instant,
}

/// The CPU a process consumed between two samples, as a percentage of ONE core (#603).
///
/// Pure — ticks and instants in, a number out — so the arithmetic is a test rather than a promise
/// that needs a live node. `None` means UNOBSERVABLE rather than zero, exactly the posture the rest
/// of this module takes: a window narrower than [`NODE_CPU_SAMPLE`] has not measured anything yet,
/// and a tick counter that went BACKWARDS is not a slow node but a different process (or a reset
/// clock), so it must never be turned into a rate.
///
/// Deliberately NOT capped at 100: a multi-threaded process legitimately exceeds one core, and the
/// measurement on #603 (note 32479) read 82–115% for a node doing this while idle. Capping would
/// hide the top of the very range the mark exists to distinguish.
fn cpu_pct_between(prev: CpuSample, now: CpuSample) -> Option<u64> {
    let elapsed = now.at.saturating_duration_since(prev.at);
    if elapsed < NODE_CPU_SAMPLE {
        return None;
    }
    let ticks = now.ticks.checked_sub(prev.ticks)?;
    // percent = 100 * ticks / (elapsed_seconds * ticks_per_second), in integer maths so there is no
    // float anywhere near a threshold comparison. `u128` only so a long window cannot overflow the
    // microsecond product — the quotient is small. The denominator cannot be zero here: the width
    // check above has already refused anything shorter than [`NODE_CPU_SAMPLE`].
    let numerator = u128::from(ticks) * 100_000_000;
    let denominator = elapsed.as_micros() * u128::from(PROC_CLK_TCK);
    u64::try_from(numerator / denominator).ok()
}

/// `utime + stime` (fields 14 and 15) of `/proc/<pid>/stat`, in [`PROC_CLK_TCK`] ticks. `None` when
/// the file cannot be read or does not carry both fields.
///
/// The fields are counted from the first token AFTER the parenthesised `comm`, which may itself
/// contain spaces and parentheses — hence the split on the LAST `)`, exactly as [`proc_starttime`]
/// does. After `)`, token 0 is the state (field 3), so field 14 is token index 11 and field 15 is
/// the one after it.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_cpu_ticks(pid: u64) -> Option<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = raw.rsplit_once(')')?.1;
    let mut fields = after.split_whitespace();
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

/// Without procfs there is no per-process tick counter to read, so the burn is NOT OBSERVABLE on
/// this target — never "no burn". The watch then reports nothing rather than inventing a figure,
/// the same failure direction [`proc_starttime`]'s fallback takes.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn proc_cpu_ticks(_pid: u64) -> Option<u64> {
    None
}

/// One CPU reading for the node **Jack recorded in its own sentinel** (#603), or `None` when it is
/// not observable.
///
/// The pid comes from the sentinel, never from a scan, and it is checked with [`process_matches`]
/// first — that predicate deliberately folds "the process is dead" and "the pid was recycled" into
/// one answer, which is exactly the guard a rate needs: a recycled pid would make the tick delta
/// meaningless (it belongs to a different process), and there is no reason to ask this question
/// about any node that is not provably the one Jack started.
fn sample_node_cpu(home: &Path) -> Option<CpuSample> {
    let v = read_sentinel_json(home)?;
    let pid = v.get("pid").and_then(serde_json::Value::as_u64)?;
    let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
    if !process_matches(pid, starttime) {
        return None;
    }
    Some(CpuSample {
        ticks: proc_cpu_ticks(pid)?,
        at: Instant::now(),
    })
}

/// The running state of the CPU watch across one vote poll (#603).
///
/// It holds the PREVIOUS sample and a count of consecutive hot windows — nothing else. Two samples
/// above the mark are required because one is not evidence: a recall, a block commit or a compaction
/// burst legitimately spikes a node for a second, while #603's defect is a continuous loop at a 2 s
/// period. [`reported`](Self::reported) keeps one burn to ONE line, so a 3 s poll that produces three
/// hot windows says so once.
#[derive(Debug, Default)]
struct CpuWatch {
    /// The last sample a window could be measured FROM.
    prev: Option<CpuSample>,
    /// Consecutive completed windows at or above [`NODE_CPU_HIGH_WATER_PCT`].
    hot: u32,
    /// Set once a burn has been reported, so it is not repeated every window.
    reported: bool,
}

impl CpuWatch {
    /// Feed ONE reading and return the measured percentage when this reading completes the
    /// [`NODE_CPU_BURN_SAMPLES`]-th consecutive hot window. Pure apart from its own state.
    ///
    /// `None` in `sample` is "not observable this iteration" (no sentinel, a dead or recycled pid,
    /// no procfs), which DROPS the window: the next reading then starts a fresh one instead of
    /// averaging a rate across a gap the node may have spent stopped.
    fn observe(&mut self, sample: Option<CpuSample>) -> Option<u64> {
        let Some(now) = sample else {
            self.prev = None;
            self.hot = 0;
            return None;
        };
        let Some(prev) = self.prev else {
            self.prev = Some(now);
            return None;
        };
        // A tick counter that went BACKWARDS is not a slow node but a different process, so the
        // delta belongs to someone else. Restart the window from THIS reading instead of carrying
        // it: otherwise every later reading is compared against a counter it can never catch.
        if now.ticks < prev.ticks {
            self.prev = Some(now);
            self.hot = 0;
            return None;
        }
        let Some(pct) = cpu_pct_between(prev, now) else {
            // The window is still narrower than NODE_CPU_SAMPLE. Keep the SAME `prev` so the next
            // reading widens it — replacing it here would restart the window every poll interval
            // and no window would ever complete.
            return None;
        };
        self.prev = Some(now);
        if pct < NODE_CPU_HIGH_WATER_PCT {
            self.hot = 0;
            return None;
        }
        self.hot += 1;
        if self.hot < NODE_CPU_BURN_SAMPLES || self.reported {
            return None;
        }
        self.reported = true;
        Some(pct)
    }
}

/// Report ONE sustained idle CPU burn (#603).
///
/// The cost was real and invisible: the operator paid ~82% of a core for hours without a line
/// anywhere, because nothing Jack does had ever looked. Naming the number is the whole fix here —
/// this reports and NEVER acts, so the wording says so rather than leaving a reader to wonder
/// whether the node is about to be restarted or throttled. It rides [`tier_line`] so it lands on
/// the debug sink always and on the pre-screen stderr only before the TUI takes the screen (a bare
/// `eprintln!` after the grab corrupts the frame, #436).
fn warn_node_cpu_burn(pct: u64) {
    let mark = NODE_CPU_HIGH_WATER_PCT;
    node_line(format!(
        "jack: the SAGE node is burning {pct}% of one core while idle — above the {mark}% mark on \
         consecutive one-second samples (#603). It re-reads its value log on its own 2 s poll even \
         when nothing is asking it anything. REPORTED ONLY: the node is not restarted, throttled or \
         backed off."
    ));
}

/// One SAGE-node lifecycle line (#603) — [`tier_line`] under the node's own name, so the idle-CPU
/// report follows the same contract as the reranker's and the judge's: stderr while this process
/// owns the screen, the debug sink always, and nothing after the TUI grab.
fn node_line(line: String) {
    tier_line("node", &line);
}

/// Whether the last attacher's teardown must LEAVE the node running so its own voter can commit
/// what this turn just stored (#364). Polls `/ready` across at least one voter tick, because the
/// block is a snapshot the store's own write has not yet reached.
///
/// #603 rides this loop: it is the one place Jack already wakes up against a running node at a
/// sub-two-second cadence, so the node's CPU clock is sampled on the sleeps it already takes
/// ([`VOTE_SETTLE_POLL`] inside [`VOTE_SETTLE`]) and a sustained burn is reported. It adds no
/// thread, no process, no extra sleep and no change to the poll's cadence or its decision — the
/// sampling is observation only, and every exit from this function is decided by [`vote_poll_step`]
/// exactly as before.
fn hold_for_votes(home: &Path, hold_since: Option<u64>, now: u64) -> bool {
    if !vote_hold_within_cap(hold_since, now) {
        return false;
    }
    let mut cpu = CpuWatch::default();
    let deadline = Instant::now() + VOTE_SETTLE;
    loop {
        if let Some(pct) = cpu.observe(sample_node_cpu(home)) {
            warn_node_cpu_burn(pct);
        }
        match vote_poll_step(pending_votes(home).as_ref()) {
            VotePoll::Hold => return true,
            VotePoll::Stop => return false,
            VotePoll::KeepPolling => {}
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(VOTE_SETTLE_POLL);
    }
}

/// #335/#364: is the companion still waiting for app-v24 activation? True only for a node Jack
/// bootstrapped itself and only while the NODE says it is waiting — not a wall clock.
pub(crate) fn startup_grace_active() -> bool {
    sage_home()
        .as_deref()
        .and_then(first_setup_pending)
        .is_some()
}

/// The user-facing first-time-setup line, carrying the node's REAL block height when it reports
/// one. `None` when the node is ready, not Jack's, or not observable.
///
/// Gated to its callers' features (`interactive` is `tui`, `turn` is `live-transport`): with
/// neither compiled in there is no surface that prints it, and the default clippy build would
/// (correctly) call it dead code.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub(crate) fn first_setup_notice() -> Option<String> {
    let home = sage_home()?;
    let progress = first_setup_pending(&home)?;
    Some(match progress.height {
        Some(height) => format!(
            "SAGE first-time setup: block {height}. The node is still starting (one-time, \
             ~16 min); facts are NOT stored until it completes."
        ),
        None => "SAGE first-time setup: the node is still starting (one-time, ~16 min); facts \
                 are NOT stored until it completes."
            .to_string(),
    })
}

/// The message a refused SAGE tool gets while first-time setup is pending — the const plus the
/// live height, so the model and the user see progress rather than an open-ended wait.
pub(crate) fn startup_grace_message() -> String {
    grace_message_for(sage_home().as_deref().and_then(first_setup_pending))
}

/// Pure form of [`startup_grace_message`], so the wording is a test rather than a function of
/// whatever HOME the test process happens to have.
fn grace_message_for(progress: Option<SetupProgress>) -> String {
    match progress {
        Some(SetupProgress {
            height: Some(h), ..
        }) => format!(
            "{STARTUP_GRACE_MSG} (first-time setup: block {h}); memories are NOT stored yet"
        ),
        // The node answered `/ready` as waiting but its CMT `/status` had not published a height
        // yet — job 141781 read `height=0` from that same probe two seconds later. Say the height
        // is UNREPORTED rather than dropping the parenthetical: a bare "still starting" sentence is
        // the shape #364's clause 2 has to fail on, and losing the marker for a reason unrelated to
        // the defect turns the gate red on a truthful turn (a timing case, not an arm).
        Some(_) => format!(
            "{STARTUP_GRACE_MSG} (first-time setup: block not yet reported); memories are NOT \
             stored yet"
        ),
        None => format!("{STARTUP_GRACE_MSG}; memories are NOT stored yet"),
    }
}

/// Create `dir` owner-only (0700), whatever the umask. SAGE's fresh-layout check refuses a
/// group/other-writable data root or parent.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

/// Set `path` to `mode` (owner-only for keys/dirs this module creates).
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms)
}

/// Windows has no `mode` bits. The security boundary is the ACL, and everything this module
/// creates lives under the user's own `%APPDATA%`, which inherits a user-scoped DACL — so there
/// is nothing to narrow here, and pretending otherwise (mapping 0700 onto an ACL) would be a
/// different, unmeasured mechanism.
#[cfg(windows)]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Is the directory writable by anyone but its owner? Unix reads the mode bits; Windows has no
/// equivalent and relies on the ACL instead (see [`set_mode`]).
#[cfg(unix)]
fn is_group_or_other_writable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o022 != 0
}

#[cfg(windows)]
fn is_group_or_other_writable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Print ONE clear warning when a pre-#335 home is migrated. Never touches the node's own key.
fn warn_legacy_once(home: &Path) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "warning: the SAGE home at {} predates #335: agent.key there is the NODE's genesis-admin \
             key, so Jack must not sign with it. Creating a separate companion identity at \
             agents/jack/agent.key and signing with that instead; the node's key is left as found.",
            home.display()
        );
    });
}

/// Create the 0700 `agents/jack` directory and mint the companion key there (0600) when absent.
/// Never touches `<home>/agent.key`; the node mints its own Root key there.
fn ensure_companion_key(home: &Path) -> Result<PathBuf, String> {
    let dir = companion_key_dir(home);
    private_dir(&home.join("agents"))
        .map_err(|e| format!("create {}: {e}", home.join("agents").display()))?;
    private_dir(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let key = companion_key_path(home);
    jack_sage::ensure_agent_key(&key)
        .map_err(|e| format!("create the SAGE companion key {}: {e}", key.display()))?;
    set_mode(&key, 0o600).map_err(|e| format!("make the SAGE companion key private: {e}"))?;
    Ok(key)
}

/// #335/#539: make Jack's client signing key available for this process, minting the companion
/// identity when it is absent.
///
/// #539: a legacy home is MIGRATED, not skipped. It used to return `<home>/agent.key` — the node's
/// genesis-admin credential — and sign every client call with it, which is precisely why a lane
/// arrived at the board as Root. Jack now mints `agents/jack/agent.key` beside the node's key and
/// signs with that. The node's `agent.key` is never read for this purpose and never modified.
pub(crate) fn ensure_client_key() -> Result<PathBuf, String> {
    let Some(home) = sage_home() else {
        return Err("no HOME/JACK_CONFIG_DIR to locate Jack's SAGE data root".into());
    };
    ensure_client_key_in(&home)
}

/// The env-free half of [`ensure_client_key`] (so the layout rule is testable without touching a
/// real config home). One answer on every layout: the companion key.
fn ensure_client_key_in(home: &Path) -> Result<PathBuf, String> {
    if legacy_layout(home) {
        warn_legacy_once(home);
    }
    ensure_companion_key(home)
}

/// Prepare the data root before attach-or-start. Creates the 0700 home, makes Jack's config home
/// 0700 when it is group/other-writable (SAGE refuses otherwise), and mints the companion key.
/// Idempotent.
///
/// #539: a pre-#335 home is MIGRATED rather than skipped, because that is the attach-to-an-existing
/// node case — the one where signing with `<home>/agent.key` made every board call arrive as the
/// node's genesis admin (Root). Jack now mints `agents/jack/agent.key` beside the node's key and
/// signs with that. The node's own home and its modes are still left as found; the migration only
/// creates a new `agents/` subtree. Once minted, [`legacy_layout`] is permanently false, so this
/// runs exactly once.
fn prepare_data_root(home: &Path) -> Result<(), String> {
    if legacy_layout(home) {
        // The node's own home is left as found (including its modes); only a new `agents/`
        // subtree is created beside it.
        warn_legacy_once(home);
    } else {
        private_dir(home).map_err(|e| format!("create {}: {e}", home.display()))?;
    }
    let writable_cfg = config_home().filter(|cfg| {
        std::fs::metadata(cfg).is_ok_and(|m| m.is_dir() && is_group_or_other_writable(&m))
    });
    if let Some(cfg) = writable_cfg {
        set_mode(&cfg, 0o700)
            .map_err(|e| format!("make the config home {} private (0700): {e}", cfg.display()))?;
    }
    ensure_companion_key(home).map(|_| ())
}

/// The node's CometBFT genesis file. SAGE's default `data_dir` is `<SAGE_HOME>/data`
/// (`cmd/sage-gui/config.go` `DefaultConfig`: `DataDir = filepath.Join(home, "data")`), and a
/// chain is born at `<data_dir>/cometbft/config/genesis.json`.
fn node_genesis_path(home: &Path) -> PathBuf {
    home.join("data")
        .join("cometbft")
        .join("config")
        .join("genesis.json")
}

/// Will THIS serve perform the node's one-time chain initialization? Only then may the
/// genesis-only companion bootstrap be sent: SAGE creates the chain only while its genesis is
/// absent (`initCometBFTConfigWithGenesisVersion` returns early when `config/genesis.json`
/// exists), and it consumes `SAGE_VENDORED_AGENT_*` on that same serve.
///
/// `config.yaml` is the WRONG marker (#523). SAGE persists it *after* genesis on a chain Jack
/// created, but an installer can write it earlier (or prepare it as an input) while the genesis
/// does not exist yet — so gating on `config.yaml` skipped the bootstrap on exactly the serve
/// that would create the chain, leaving the companion in the restricted review posture forever.
/// Gate on the genesis itself, whichever path prepared `config.yaml`.
///
/// #539: the genesis is now the ONLY marker. It used to require `!legacy_layout(home)` as well, as
/// a stand-in for "this chain already exists". That stand-in breaks under the #539 migration: once
/// Jack mints `agents/jack/agent.key` beside the node's key, [`legacy_layout`] is permanently
/// false, so the conjunct would start admitting a bootstrap request to a node whose chain is
/// already born. The genesis answers the question directly and cannot be shifted by a key file.
fn performs_first_init(home: &Path) -> bool {
    !node_genesis_path(home).exists()
}

/// #909: make sure the companion agent owns the domain Jack writes to — `jack.agents`, or
/// `JACK_SAGE_DOMAIN` when set (that it is `split_base_domain()` is the whole point).
///
/// Without ownership SAGE refuses every write to the domain `403 domain_claim_restricted` with
/// `retryable:false`: a companion PROFILE cannot claim an unowned domain, and a grant is not enough
/// (a non-owned domain answers `foreign_write_restricted`). The repair is the supported governance
/// path in [`jack_sage::ensure_agent_domain_owned`], signed with the node's Root key — the only key
/// the node accepts for domain registration and governance.
///
/// Idempotent and bounded: an owned domain costs one read and nothing else, and every step inside
/// the repair has its own short deadline. A repair that cannot complete warns ONCE and leaves the
/// session working, because the alternative (failing startup) is worse than a refused write the
/// operator can see.
fn ensure_agent_domain_owned(home: &Path) {
    /// One warning per process: the call site can re-enter, and a governance cooldown would print
    /// the same thing on every pass.
    static WARNED: std::sync::Once = std::sync::Once::new();
    let warn = |reason: &str| {
        WARNED.call_once(|| {
            eprintln!(
                "warning: the Jack companion does not own its memory domain `{}`, so SAGE will \
                 refuse every memory write with `domain_claim_restricted` (permanent, not \
                 retryable). The automatic repair did not complete: {reason}",
                jack_sage::agent_domain()
            );
        });
    };
    // The node address comes from Jack's own sentinel; nothing to repair against without one.
    let Some(addr) = sentinel_addr(home) else {
        return;
    };
    let companion = companion_key_path(home);
    let root = node_operator_key_path(home);
    let (Ok(companion_seed), Ok(root_seed)) = (std::fs::read(&companion), std::fs::read(&root))
    else {
        // A pre-#335 home, or a node that has not minted its Root key yet. Nothing to sign with;
        // say so once rather than on every pass.
        warn(&format!(
            "needs both the companion key at {} and the node's Root key at {}",
            companion.display(),
            root.display()
        ));
        return;
    };
    let endpoint = format!("http://{addr}");
    match jack_sage::ensure_agent_domain_owned(
        &endpoint,
        &jack_sage::agent_domain(),
        &companion_seed,
        &root_seed,
    ) {
        jack_sage::DomainOwnership::AlreadyOwned => {}
        jack_sage::DomainOwnership::Repaired => eprintln!(
            "jack: the SAGE companion now owns `{}` (it did not, which refused every write)",
            jack_sage::agent_domain()
        ),
        jack_sage::DomainOwnership::Degraded { stage, reason } => {
            warn(&format!("stopped at `{stage}` — {reason}"))
        }
    }
}

/// The ownership sentinel: written when Jack starts the node, recording its pid + address.
fn sentinel(home: &Path) -> PathBuf {
    home.join("jack-node.json")
}

/// The sentinel as JSON, or `None` if it is absent/unreadable/malformed.
fn read_sentinel_json(home: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(sentinel(home)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Write the sentinel JSON back (used by attach/detach to update the `attachers` list).
///
/// #402: the write is **all-or-nothing** for readers. A plain `fs::write` truncates first, so a
/// concurrent [`read_sentinel_json`] can catch a zero-length or half-written file and read "no
/// sentinel" from a sentinel that exists — the bare EOF that made the decision-tier test flake
/// on both of its undrafted runs. Write a same-directory temp file, fsync it, then `rename` it
/// over the sentinel: rename is atomic, so every reader opens either the old inode or the new
/// one, never a torn file.
fn write_sentinel_json(home: &Path, v: &serde_json::Value) -> Result<(), String> {
    use std::io::Write as _;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let path = sentinel(home);
    let tmp = path.with_file_name(format!(
        "jack-node.json.tmp.{}.{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(v.to_string().as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write sentinel {}: {e}", path.display())
    })
}

/// One dial attempt's window. A loopback `connect` is a handshake with the kernel, not a request to
/// the node, so it either completes at once or the port is not being served.
///
/// This is deliberately SMALL: the attempts together share a budget about the size of the single
/// 400 ms sample this replaced. `/vitals` runs every check SYNCHRONOUSLY on the session thread, so
/// whatever the dial spends here freezes the pty, and a harness waiting on the rendered report then
/// sits out its own deadline. Four full-width attempts cost 4×400 ms — enough to turn a 0.6 s pass
/// into a 60 s timeout under load. Four short attempts cover the same span for ~460 ms and retry
/// into it rather than sampling one slice, which is the property that was actually missing.
const DIAL_WINDOW: Duration = Duration::from_millis(100);

/// Dial attempts, and the gap between them.
const DIAL_ATTEMPTS: u32 = 4;
const DIAL_RETRY_GAP: Duration = Duration::from_millis(20);

/// Is anything answering on the address Jack recorded in its own sentinel (else the fallback)?
///
/// **This single boolean IS the ownership check's only dial** (#195/#207): `node_is_jacks` and
/// `ensure`'s foreign-brain guard both turn on it, and that guard is what refuses a stranger's
/// brain. So a false read is not cosmetic — it falls through to the start path, which needs a
/// `sage-gui` binary, and without one the re-probe gives up WITHOUT ever dialling. That is what hid
/// #160: the session said LOST, backed off, and never connected to the address it was backing off
/// to, so the waiting test never saw a `PROBE`.
///
/// One 400 ms sample is too thin to answer it under load. Measured on the ARM build host with 16
/// burners on an 8-core box, this address — live and listening the whole time — read `false` four
/// times in a single run, while the very next sample read `true`. A listen backlog delays the accept
/// past one window; the answer is a property of the address, not of one scheduling slice. Retry
/// across the span instead of trusting the first sample. No answer on any attempt is a genuine
/// "nothing there", and the attempts keep the single sample's budget at ~460 ms (see
/// [`DIAL_WINDOW`]).
fn addr_answers(home: &Path) -> bool {
    let addr = sentinel_addr(home).unwrap_or_else(|| JACK_NODE_ADDR.to_string());
    let Ok(addr) = addr.parse::<SocketAddr>() else {
        return false;
    };
    (0..DIAL_ATTEMPTS).any(|attempt| {
        match TcpStream::connect_timeout(&addr, DIAL_WINDOW) {
            Ok(_) => return true,
            // REFUSED is a definitive answer, not an inconclusive one: the kernel replied and
            // nothing is bound there, so retrying only burns the gaps. That matters because the
            // dial runs synchronously ahead of first paint (#200), and a refused port is exactly
            // the cold start every TUI gate performs — it should cost ~0 ms, not the retry span.
            // A full listen backlog is NOT this case: Linux drops the SYN and we time out, which
            // is the inconclusive signal #160 needed the retries for, so it still retries.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return false,
            Err(_) => {}
        }
        if attempt + 1 < DIAL_ATTEMPTS {
            std::thread::sleep(DIAL_RETRY_GAP);
        }
        false
    })
}

/// Is the node on Jack's address **Jack's**? Requires a sentinel whose pid is still alive **and** a
/// live port. A bare "something answers" is not enough — that is the foreign-brain case, and dynamic
/// selection is NOT a reason to relax this (#195).
///
/// #218: liveness is `pid` **anded** with the recorded `starttime`, so a RECYCLED pid (an unrelated
/// process now holding that number) does not make a dead node read as Jack's.
fn node_is_jacks(home: &Path) -> bool {
    let v = read_sentinel_json(home);
    let pid_matches = v.as_ref().is_some_and(sentinel_pid_matches);
    attach_plan(v.as_ref(), addr_answers(home), pid_matches).attach()
}

/// Does the sentinel's recorded process still exist **as itself**? `false` when the sentinel has no
/// pid; `process_matches` folds a recycled pid (mismatched start time) and a dead one together.
fn sentinel_pid_matches(v: &serde_json::Value) -> bool {
    let Some(pid) = pid_of(v) else {
        return false;
    };
    process_matches(pid, starttime_of(v))
}

/// The sentinel's recorded pid, if it names one.
fn pid_of(v: &serde_json::Value) -> Option<u64> {
    v.get("pid").and_then(serde_json::Value::as_u64)
}

/// The sentinel's recorded process start time (absent on a sentinel written by an older Jack).
fn starttime_of(v: &serde_json::Value) -> Option<u64> {
    v.get("starttime").and_then(serde_json::Value::as_u64)
}

/// What [`ensure`] should do about the node, decided from three observed facts and nothing else.
///
/// This is the attach decision pulled out of the I/O around it so every arm is a unit test (#603).
/// Before the extraction the decision was one boolean expression in the middle of `ensure`, and one
/// of its arms was wrong: **a sentinel whose pid was alive but whose port was dead** read as "not
/// Jack's node", the code fell through to [`start_locked`], and the old process was never reaped —
/// so its sentinel was still on disk when the new node was spawned, and two records could claim the
/// same node. That is the stale-sentinel hazard; naming it as its own arm is what makes it testable.
///
/// The address is deliberately NOT an input beyond `port_answers`: only a sentinel + a live port can
/// prove ownership, so "something is listening" never attaches (#195).
#[derive(Debug, Clone, PartialEq, Eq)]
enum AttachPlan {
    /// Jack's own node is up and answering: join it.
    Attach,
    /// Start a node, after reaping the recorded-but-dead one (if any).
    Respawn {
        /// The stale sentinel that must be cleared first, or `None` when there is nothing to clear:
        /// no sentinel at all, a malformed one with no pid, or a pid that is already gone.
        stale: Option<StaleNode>,
        /// Why a start is happening — carried into the session's report, never only `--debug`.
        reason: &'static str,
    },
}

/// The recorded node that is **alive but not answering** on its own recorded address.
///
/// Signalled only after [`process_matches`] proved the pid is still the recorded process (#218 item
/// 4), so a recycled pid is never touched. It is Jack's own — the sentinel is Jack's — so killing it
/// is the same operation [`stop_locked`] already performs for `jack sage stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StaleNode {
    /// The recorded pid.
    pid: u64,
    /// The recorded start time, re-checked immediately before signalling.
    starttime: Option<u64>,
}

impl AttachPlan {
    /// Whether this plan attaches to a running node (the `already_running` bit `ensure` records).
    fn attach(&self) -> bool {
        matches!(self, Self::Attach)
    }
}

/// Decide the attach plan: [`AttachPlan::Attach`] only when a sentinel records Jack's node **and**
/// that node is alive **and** its recorded address answers. Every other input combination starts a
/// node, and the ones that carry a recorded-but-unresponsive process say so as [`StaleNode`].
fn attach_plan(
    sentinel: Option<&serde_json::Value>,
    port_answers: bool,
    pid_matches: bool,
) -> AttachPlan {
    if sentinel.is_some() && pid_matches && port_answers {
        return AttachPlan::Attach;
    }
    // A recorded pid that is still the recorded process but whose port is not answering: the node
    // is wedged (crashed mid-serve, or bound elsewhere). It must be reaped BEFORE a start, or the
    // stale sentinel and the new node both claim to own the address.
    let stale = match (sentinel, pid_matches, port_answers) {
        (Some(v), true, false) => pid_of(v).map(|pid| StaleNode {
            pid,
            starttime: starttime_of(v),
        }),
        _ => None,
    };
    let reason = match (sentinel.is_some(), pid_matches, port_answers) {
        (true, true, false) => {
            "a recorded SAGE node process was alive but not answering on its own address; \
             reaped it and started a new node"
        }
        (true, false, true) => {
            "a SAGE node is answering on Jack's address but its recorded process is gone \
             (a stale sentinel); Jack's node is started only after that foreign address is refused"
        }
        (true, false, false) => "the recorded SAGE node process is gone; started a new node",
        _ => "no SAGE node was running; started one",
    };
    AttachPlan::Respawn { stale, reason }
}

/// Reap the recorded node an [`AttachPlan::Respawn`] named as stale, before a new node starts.
///
/// Caller holds the start lock. The identity is re-checked here rather than trusted from the
/// decision: the process can exit between the probe and the lock, and a recycled pid must never be
/// signalled (#218 item 4). When the process is already gone only the stale RECORD is removed — which
/// is the part that would otherwise let two claims name the same address.
fn reap_stale_node(home: &Path, stale: StaleNode, reason: &str) {
    // Before the TUI takes the screen, so a plain stderr line is the right channel here — the state
    // is exactly what the operator needs to see, and it must not be `--debug`-only (#603).
    //
    // #708 layer 3: a reap is also the `node-restart` cause, raised through the one watch so the
    // once-per-cause rule spans the whole session. The reclaim can fire repeatedly for the same
    // stale record (the sentinel is removed only when the process is provably gone), and a restart
    // storm must be one line, not one per reap. `warn_cause` owns the channel choice above (plain
    // stderr before the screen is taken, the debug sink after), so this needs no guard of its own.
    crate::vitals::warn_cause(crate::vitals::Cause::NodeRestart, reason);
    jack_provider::debug::log(&format!(
        "jack-sage-node: respawn after a stale sentinel: {reason}"
    ));
    if !process_matches(stale.pid, stale.starttime) {
        let _ = std::fs::remove_file(sentinel(home));
        return;
    }
    match read_sentinel_json(home) {
        // `stop_locked` is the same operation `jack sage stop` performs: signal ONLY the recorded
        // pid, stop the embedder/reranker the same sentinel names (each under the same pid+start
        // rule), and remove the sentinel.
        Some(v) => stop_locked(home, &v),
        None => {
            let _ = std::fs::remove_file(sentinel(home));
        }
    }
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
    node_verdict(url).is_admitted()
}

/// The #691 verdict for a configured node URL: local ownership, or a pinned remote identity.
///
/// `sage.rs` reports THIS rather than a bare `owns_url`, so a refusal names the actual mismatch
/// (no pin, different address, wrong key, unreachable) instead of always claiming "no live Jack
/// node sentinel records this address" — which would be false and unhelpful for a remote node.
pub(crate) fn node_verdict(url: &str) -> jack_sage::remote::RemoteVerdict {
    if jack_sage::remote::normalise_origin(url).starts_with("https://") {
        return remote_verdict(url);
    }
    // The LOCAL arm: a live sentinel still records exactly this address and is answering. Anything
    // else is refused -- including a live, perfectly healthy foreign brain.
    let owned = sage_home().is_some_and(|home| {
        url.trim().trim_end_matches('/') == node_url(&home) && node_is_jacks(&home)
    });
    if owned {
        jack_sage::remote::RemoteVerdict::Pinned
    } else {
        jack_sage::remote::RemoteVerdict::NoPin
    }
}

/// The operator-facing refusal for a configured node URL: `None` when it may be read.
///
/// One helper so `sage.rs` reports the REAL reason. For a local address that is the #207 message it
/// has always printed; for a remote it is the named remote verdict (`NoPin`, `AddrMismatch`,
/// `WrongKey`, `Unreachable`, `BadRecord`, `NotTls`). Reporting the local sentence for a remote node
/// would be false — there is no local sentinel for it and never will be — and a false refusal is
/// the silent-dead-path family this whole gate exists to prevent.
pub(crate) fn admission_refusal(url: &str) -> Option<String> {
    let origin = jack_sage::remote::normalise_origin(url);
    if origin.starts_with("https://") {
        return remote_verdict(url).refusal(url);
    }
    if owns_url(url) {
        None
    } else {
        Some(format!(
            "refusing SAGE node at {url}: it is not provably Jack's own (no live Jack \
             node sentinel records this address). Unset JACK_SAGE_URL to let Jack \
             start and use its own node, or point it at Jack's own node's address."
        ))
    }
}

/// Run the pinned-identity check for an `https://` node URL.
fn remote_verdict(url: &str) -> jack_sage::remote::RemoteVerdict {
    let Some(config_home) = config_home() else {
        return jack_sage::remote::RemoteVerdict::BadRecord {
            detail: "cannot resolve Jack's config home (set JACK_CONFIG_DIR or HOME)".to_string(),
        };
    };
    jack_sage::remote::verify(url, &config_home)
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

/// How long the `version` probe may run before the binary is treated as "unknown".
///
/// `version` is a trivial read in every real build, so this window is generous. It exists because
/// the probe runs INSIDE the start path: without a bound, a binary that neither answers nor exits
/// hangs `start_locked` forever, with no diagnostic and nothing to stop it. That is not
/// hypothetical — a `sage-gui` stand-in that models only `serve` wedges exactly this way, which is
/// what turned this MR's first pipeline red. "Unknown" is already a safe answer here, because it
/// forces the snapshot rather than assuming a first start.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `ETXTBSY` from `execve` — a write fd still open on the very inode being executed.
const ETXTBSY: i32 = 26;

/// How many times the probe retries a **transient** `ETXTBSY` before reporting "unknown". With the
/// doubling backoff below that is five sleeps (~155 ms), far inside [`VERSION_PROBE_TIMEOUT`].
const ETXTBSY_RETRIES: u32 = 5;

/// Bumped on every REFUSED probe attempt, so a test can order its release on the product's own
/// first refusal instead of guessing a wall-clock delay.
static BUSY_REFUSALS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether a spawn error is the transient `ETXTBSY` ("Text file busy") of #713, and only that.
///
/// `execve` refuses a target that still has a write end open somewhere — `install.sh` replacing
/// `sage-gui`, or a sibling `fork` inheriting the write descriptor `std::fs::write` still holds
/// before its own `exec`. The refusal clears the moment the last reference to the open file is
/// released (`__fput` on `f_count == 0`), so it is a retry signal and nothing else. Every other
/// error (a missing binary, an absent interpreter, a denial) is a real answer and must surface on
/// the FIRST attempt — that is what keeps the absent-binary arm honest.
///
/// This mirrors `crates/jack-sage/src/rerank_server.rs`, which solved the identical refusal for the
/// engine spawn (#575). It cannot be reused: that copy is private to its crate.
fn is_transient_busy(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ETXTBSY)
}

/// The version the `sage-gui` binary reports about **itself** (`sage-gui version`), or `None` when
/// it cannot be run or does not answer within [`VERSION_PROBE_TIMEOUT`].
///
/// #695 needs this to decide whether a start is an UPGRADE: the same call `scripts/sage-pin-check.sh`
/// makes, so the version recorded here is the one the pin gate already trusts.
fn node_binary_version(bin: &Path) -> Option<String> {
    probe_version(bin, VERSION_PROBE_TIMEOUT)
}

/// [`node_binary_version`] with an explicit bound, so the timeout arm is a unit test rather than a
/// property only a wedged real binary could exercise.
fn probe_version(bin: &Path, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    // #713: the spawn is RETRIED, and this is the whole fix. The deadline starts above so the retry
    // is clamped to the caller's own budget rather than added to it — the timeout arm is unchanged.
    let mut child = {
        let mut delay = Duration::from_millis(5);
        let mut attempt = 0_u32;
        loop {
            // Rebuilt each attempt: `Command` hands its configured fds to `spawn`.
            let mut command = Command::new(bin);
            // `stdin` closed and both streams piped, so the probe neither inherits the session's
            // terminal nor writes into it; the answer is a few bytes, so there is no pipe to fill.
            command
                .arg("version")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            match command.spawn() {
                Ok(child) => break child,
                Err(e) => {
                    if !is_transient_busy(&e) {
                        return None;
                    }
                    attempt += 1;
                    BUSY_REFUSALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    // Out of retries, or the next sleep would overrun the caller's deadline: report
                    // "unknown" exactly like any other un-runnable binary.
                    if attempt > ETXTBSY_RETRIES || Instant::now() + delay >= deadline {
                        return None;
                    }
                    std::thread::sleep(delay);
                    delay *= 2;
                }
            }
        }
    };
    loop {
        match child.try_wait() {
            // Exited: `try_wait` already reaped it, and `wait_with_output` reuses the status.
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
        if Instant::now() >= deadline {
            // Never leave a probe running behind the start path: kill it and reap it.
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    // A build that writes its version to stderr is still reporting it; only an empty answer on
    // BOTH streams means we do not know.
    let text = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&out.stderr).into_owned()
    } else {
        stdout
    };
    parse_version_output(&text)
}

/// Pull the version token out of `sage-gui`'s `version` output, which reads
/// `sage-gui v11.25.12 (commit c0cdc215…, built 2026-11-26T00:16:46Z)`.
///
/// Pure, so the token rule is a test rather than a guess: the pin check matches by SUBSTRING, but a
/// snapshot file name needs the bare tag (and would otherwise be named after the whole line).
fn parse_version_output(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        let rest = token.strip_prefix('v').unwrap_or(token);
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) && rest.contains('.') {
            return Some(token.to_string());
        }
    }
    None
}

/// Record which node version last opened the data directory, so the NEXT start knows whether it is
/// an upgrade (#695).
///
/// Written only after a start SUCCEEDS: that is when the binary has actually opened the database
/// and run its migrations. The snapshot itself was taken before the first attempt, so a run that
/// dies part-way still leaves a rollback point, and the version stays at the old value until a
/// start genuinely completes.
fn record_node_version(home: &Path, version: &str) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let mut object = into_object(v);
    object.insert(
        crate::sage_db_snapshot::NODE_VERSION_KEY.into(),
        serde_json::Value::String(version.to_string()),
    );
    let _ = write_sentinel_json(home, &serde_json::Value::Object(object));
}

/// What Jack's OWN sentinel says about the node — the read-only half of the self-map's live
/// overlay (#314).
///
/// Every field is what the ownership RECORD answers, not a measurement: nothing here opens a
/// socket, takes the start lock, mints a key or spawns anything, so the report is cheap enough to
/// build while merely describing a session (the same reason [`live_node_url`] exists) and cannot
/// block on an unresponsive listener. A field is `None` when the sentinel does not record it — a
/// home older than that field, or no sentinel at all — never a guess.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct NodeStatus {
    /// The address the node was started on (`addr`), exactly as recorded. Deliberately NOT the
    /// fallback constant, which is not the source of truth for a running node (#195).
    pub addr: Option<String>,
    /// The node version that last opened the data directory (`node_version`, #695).
    pub version: Option<String>,
    /// The embedding tier the node serves (`embed.tier`, #227). The literal `none` is a real
    /// answer — the owner MEASURED that no tier answered — not an absent one.
    pub embed_tier: Option<String>,
    /// Did THIS process join an already-running node instead of starting one (#260 §3)? Passed in
    /// by the caller rather than read here, because it is process state and not a sentinel field.
    pub attached: bool,
}

/// [`NodeStatus`] from the sentinel DOCUMENT. Pure, so every absent-field arm is a unit test
/// rather than a function of a live node, and the three keys are read exactly once.
#[cfg_attr(not(test), allow(dead_code))]
fn node_status(v: Option<&serde_json::Value>, attached: bool) -> NodeStatus {
    let field = |key: &str| {
        v.and_then(|v| v.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    NodeStatus {
        addr: field("addr"),
        version: field(crate::sage_db_snapshot::NODE_VERSION_KEY),
        embed_tier: v
            .and_then(|v| v.get(EMBED_KEY))
            .and_then(|embed| embed.get("tier"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        attached,
    }
}

/// Jack's node as its own ownership record describes it (#314). Sentinel-only: see [`NodeStatus`]
/// for what is deliberately absent, and [`node_status`] for the key rule.
///
/// `None` when no config home resolves (no `$HOME`, no `JACK_CONFIG_DIR`). A home with no sentinel
/// yields a report whose fields are all absent, because "Jack has no node here" is a fact worth
/// stating rather than a failure — the same shape [`setup_progress`] uses for "unobservable".
///
/// `dead_code` on purpose: the consumer is the self-map tool (#314), which lands separately, and
/// this is the read-only half it calls. The pure key rule below is what the unit test pins, so the
/// allow covers only the wrapper that resolves the config home.
#[allow(dead_code)]
pub(crate) fn status_report() -> Option<NodeStatus> {
    let home = sage_home()?;
    let sentinel = read_sentinel_json(&home);
    Some(node_status(sentinel.as_ref(), attached_existing()))
}

/// Record THIS process as an attacher of Jack's **already-running** node (#920).
///
/// [`ensure`] is the only other claim site, and it is not on every attach path: a session that
/// inherits `JACK_SAGE_URL` (which Jack exports for its children) takes `SageSurface::from_env`'s
/// explicit-URL branch and joins the node without `ensure` ever running, and a session that
/// re-attaches through the #733 backoff (`try_reattach`) needs its claim back after the node it was
/// attached to died. Unclaimed, those sessions used the node invisibly, so the spawner's own exit
/// found an empty `attachers` list, took itself for the LAST attacher and stopped the node under
/// every one of them (#920 — the fleet's recall fell to `keyword_only` while ten sessions were
/// live).
///
/// Best-effort by design: a claim that cannot be recorded leaves the node running for the #903
/// watchdog to reap, which is the pre-#920 behaviour and never a reason to fail the attach itself.
pub(crate) fn claim_attached() {
    // Same rule as [`ensure`]: the crate's own unit tests must not spawn a node.
    if cfg!(test) {
        return;
    }
    let Some(home) = sage_home() else {
        return;
    };
    if jack_config::create_private_dir_all(&home).is_err() {
        return;
    }
    let lock = home.join("start.lock");
    let Ok(_held) = acquire_lock(&lock) else {
        return; // the node is still theirs; the watchdog covers an unrecorded claim
    };
    if register_attacher(&home).is_ok() {
        ATTACHED.store(true, Ordering::SeqCst);
    }
}

/// Ensure Jack's SAGE node is up and return its base URL.
///
/// Attach if **Jack's own** node is listening; refuse a foreign node on Jack's address; otherwise
/// start Jack's node and attach. On a successful attach this process records itself as an attacher
/// in the sentinel, so the node is torn down when the LAST attacher exits (#218).
///
/// The whole check-then-attach runs under the start lock, so two Jacks racing on one config home
/// converge on ONE node with both claims recorded — never two nodes, never a lost claim.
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
    // #726: the memory switch is answered BEFORE anything is read, locked or spawned. `off` and
    // `remote` both forbid a MANAGED node — `off` forbids every node, `remote` permits only the one
    // `JACK_SAGE_URL` names — so neither may reach the attach-or-start path below. The guard lives
    // here, not only at the callers, so "a turn with JACK_MEMORY=off spawns no sage-gui" is a
    // property of the process rather than of one call site.
    match jack_config::memory_mode() {
        jack_config::MemoryMode::Managed => {}
        jack_config::MemoryMode::Off => return Err(crate::sage::memory_off_reason()),
        jack_config::MemoryMode::Remote => return Err(crate::sage::remote_forbids_managed_reason()),
    }
    let Some(home) = sage_home() else {
        return Err("no HOME/JACK_CONFIG_DIR to locate Jack's SAGE data root".into());
    };
    // The start lock lives UNDER the data root (`<home>/start.lock`) and the sentinel is written
    // there too, so the root must exist BEFORE we take the lock. On a fresh install — no
    // `~/.jack/sage` yet — acquiring the lock first fails with ENOENT and the node is never even
    // attempted (#218 regression: `start_locked`'s `create_dir_all` ran only *after* the lock).
    // #335: this also makes the home 0700, makes a group/other-writable config home 0700 (SAGE
    // refuses otherwise), and prepares the companion identity or warns about a legacy home.
    prepare_data_root(&home)?;
    // Serialise the whole attach-or-start against concurrent attachers and a possible teardown.
    let lock = home.join("start.lock");
    let _held = acquire_lock(&lock)?;
    // Retain WHICH path this was: the session announces an attach, never a start (#260 §3).
    //
    // #603: the decision itself is `attach_plan`, a pure function, so every arm — including the
    // stale-sentinel hazard — is a unit test rather than a property of the I/O around it.
    let sentinel_now = read_sentinel_json(&home);
    let pid_matches = sentinel_now.as_ref().is_some_and(sentinel_pid_matches);
    // The address is dialled ONCE here and the answer is REUSED below by the foreign-brain
    // guard. It used to be dialled twice — once for the plan, once for the guard — so a cold start
    // paid the whole retry budget twice, synchronously, ahead of first paint (#200).
    let port_answers = addr_answers(&home);
    let plan = attach_plan(sentinel_now.as_ref(), port_answers, pid_matches);
    let already_running = plan.attach();
    // #603: a recorded process that is ALIVE but not answering is not "nothing to do" — it has to
    // go before a new node starts, or its sentinel and the new node both claim the address. Reap it
    // HERE, under the start lock, using the same pid+starttime identity rule every other stop path
    // uses (#218 item 4) so a recycled pid is never signalled.
    if let AttachPlan::Respawn {
        stale: Some(stale),
        reason,
    } = plan
    {
        reap_stale_node(&home, stale, reason);
    }
    // #101: an attach is the ONLY moment a stale scope can be reached — a respawn builds a fresh one
    // — and it is exactly what an upgrade presents: an older `jack` started this node, the limits on
    // disk have since changed, and the live unit still carries the old ones. Repair them in place
    // rather than restarting the brain to pick up a property. Best-effort: the node is already up
    // and answering, so a refused `set-property` is said once and the attach proceeds.
    if already_running {
        if let Err(e) = apply_node_scope_limits(&home) {
            crate::vitals::warn_cause(crate::vitals::Cause::NodeRestart, &e);
        }
        // #28: the same attach that surfaces an old `jack`'s limits also surfaces its RANKING. The
        // judge is started by the node after the owner's pass, so an attach is the second chance to
        // demote it below the node — and the only one an upgrade ever gets, since an upgrade
        // attaches rather than restarts.
        #[cfg(unix)]
        demote_from_sentinel(&home);
        // #923: an attach is the only moment after the start that can repair a lost watcher. It
        // runs under the lock this whole branch already holds, so two attachers cannot both start
        // one, and it waits for no lock of its own.
        arm_watcher_for_attach(&home);
    }
    // #436 S3 / #447: what the first-run judge provisioning did, carried into the gate report so a
    // failed install/start is never replaced by a later green read without a trace. An attacher
    // prepares nothing (it joins the node's own judge), so its arm is `Ok`.
    let mut judge_prep: Result<(), String> = Ok(());
    // #505 judge half: the tag the node was last told to build AND the reason that tag won. The
    // FIRST boot always carries SAGE's stock tag (the managed Ollama has not answered yet, so the
    // derived tag cannot be known to exist); `prepare_managed_judge` may create the derived tag and
    // ask for one restart onto it. The health probe and the sentinel record below use the SAME tag,
    // so they never measure a model the node is not serving; the reason is carried into the normal
    // gate line (not only --debug) for the fallback arms. Both the owner branch and the attacher
    // branch assign this before any read, so it needs no initial value.
    let mut judge_choice: judge_server::JudgeModelChoice;
    // #505: the `OLLAMA_LLM_LIBRARY` the RUNNING node actually carries. It starts as the plan-time
    // fit's answer and is replaced only when this process restarts the node (an installed/started
    // runtime, or a derivative tag). The gate-ON placement line reports this, not a decision the
    // node was never booted with.
    let mut judge_library_effective: Option<String>;
    // #448: did this process MEASURE that recall has a semantic tier? `None` is "no record" (an
    // attacher joined a node whose sentinel predates the embed record); then the shipped
    // provisioning behaviour is kept rather than inventing a verdict.
    let embed_up: Option<bool>;
    // #505: the fit decision this process made (or, for an attacher, recomputed from the same
    // devices). It lives to the end of `ensure` so the judge verdict can name the PLANNED backend.
    let placement_plan: PlacementPlan;
    // #505: the Jack-owned GPU reranker this process spawned, if the fit granted it a device and
    // the install record names a launchable engine. A warm engine is already READY; a genuinely
    // cold one is still WARMING and finishes in a background thread after the node is up, so the
    // cold load cannot stall session start. `None` turns reranking OFF (#536) — the managed CPU
    // sidecar is only reachable through the explicit `SAGE_RERANK_ENABLED=1` opt-in.
    let mut jack_rerank: Option<PlannedRerank> = None;
    // #536: the operator's reranker switch is read ONCE, and the effective mode is derived from it
    // and the fit (see [`resolve_rerank_mode`] for the documented precedence).
    let rerank_switch = rerank_switch_from_env();
    // #676: the operator's REMOTE reranker, if they configured one. Resolved once here so the
    // precedence below and the spawn path agree; `None` leaves today's behaviour untouched.
    let rerank_remote = configured_rerank_target();
    let rerank_mode: RerankMode;
    // The EMBEDDER is Jack's: it runs before the node because the node reads the remote/local
    // embedding target once at boot. Its sentinel record waits for `start_locked`: the record
    // lives in the node's own sentinel file, which does not exist until the node is up.
    if !already_running {
        if port_answers {
            return Err(format!(
                "a SAGE node is listening on {} but it is not Jack's (no live node sentinel at {}); \
                 refusing to attach to a foreign brain",
                node_url(&home),
                sentinel(&home).display()
            ));
        }
        // #505: enumerate the devices ONCE, then place EVERY local model Jack can launch by VRAM
        // fit. Engine availability is an input: with no reranker install record there is nothing to
        // launch, so its request is CPU-only and the plan does not reserve its 392 MiB. The boot
        // plan includes the embedder because its tier is chosen before the node starts, and the
        // reranker because its server starts before the node too (the node reads the env triple and
        // its stored preference at boot).
        let (devices, inventory) = probe_devices(&home);
        let overrides = Overrides::from_env();
        let rerank_location = RerankLocation::locate();
        // #676: a configured REMOTE starts no local engine, so the fit must not reserve the
        // reranker's ~392 MiB — doing so could evict the embedder or judge from the card for a
        // process this run never launches. Its request is CPU-only, exactly as for a host with no
        // install record.
        let rerank_request = ModelRequest {
            gpu_capable: rerank_location.is_ok() && rerank_remote.is_none(),
            ..ModelKind::Rerank.request()
        };
        let boot_requests = [
            ModelKind::Judge.request(),
            ModelKind::Embed.request(),
            rerank_request,
        ];
        let boot_plan = placement::plan(&boot_requests, &devices, inventory.clone(), &overrides);
        let embed_record = start_embed(boot_plan.target(ModelKind::Embed));
        embed_up = embed_tier_answered(embed_record.as_ref());
        // #452 removed: there is NO default CPU pin for the judge (#505). When the device
        // inventory is unprobeable the fit answers `Unverified` and Jack pins no library at all, so
        // the engine's own GPU-first autodetect decides — the same rule the embedder and the
        // reranker follow. The old arm here pinned the judge to the CPU whenever a LOCAL embedder
        // had won the GPU tier, which forced the judge off the card by default and contradicted
        // #505's "GPU first, CPU only for a model that does not fit". A model still drops to the
        // CPU on its own when it genuinely cannot fit, which the fit calculation decides from
        // measured VRAM; and an explicit operator choice (`OLLAMA_LLM_LIBRARY`, the per-model
        // overrides) still wins over both.
        placement_plan = placement::plan(&boot_requests, &devices, inventory, &overrides);
        rerank_mode = resolve_rerank_mode(
            rerank_switch,
            placement_plan.target(ModelKind::Rerank),
            rerank_remote.is_some(),
        );
        log_placement(&placement_plan, &boot_plan, embed_record.as_ref());
        // #505: a server recorded by a PREVIOUS node is stopped before this run starts its own —
        // its port belongs to a node that is gone, and leaving it alive would be a second server.
        stop_stale_jack_rerank(&home);
        // #536: only the GPU mode starts a server. Off starts nothing; the managed CPU tier starts
        // nothing of Jack's and is driven later through the node's setup routes.
        jack_rerank = match rerank_mode {
            RerankMode::Gpu => start_planned_rerank(&home, &placement_plan, rerank_location),
            // #676: the operator's remote. Jack spawns nothing; the endpoint rides the env triple.
            RerankMode::Remote => rerank_remote.as_ref().map(|remote| {
                PlannedRerank::Remote(RerankTarget {
                    url: remote.url.clone(),
                    model: remote.model.clone(),
                    kind: remote.kind,
                })
            }),
            RerankMode::Off | RerankMode::ManagedCpu => None,
        };
        let rerank_target = jack_rerank.as_ref().map(PlannedRerank::target);
        // #451: the rerank pool cap follows the RERANKER's placement tier (GPU → full ask,
        // otherwise the CPU bound). SAGE reads it once at boot, so it is fixed when we spawn.
        let rerank_max_candidates =
            rerank_max_candidates_for(placement_plan.target(ModelKind::Rerank));
        let judge_library = placement_plan.judge_library();
        judge_library_effective = judge_library.map(str::to_string);
        // #505 judge half: what the fit wants the node to build. The first boot below deliberately
        // carries the STOCK tag: the managed Ollama has not answered yet, so a derived tag cannot
        // be known to exist, and booting onto a missing tag would leave SAGE's `EnsureJudgeModel`
        // with nothing to load. `prepare_managed_judge` creates/verifies the derivative once the
        // engine answers and asks for the single restart that applies it.
        let judge_intent = judge_server::judge_model_choice(&placement_plan);
        // #505 fresh install: the plan-time probe can run BEFORE SAGE installs its managed engine,
        // so `Unverified` is "not yet knowable", not "no GPU". Re-probe the now-installed engine
        // after provisioning and re-derive the decision (see `prepare_managed_judge`).
        //
        // #603: re-decide whenever the plan did NOT already choose the GPU. The narrow
        // `== Unverified` test left a plan-time CPU decision unrevisited for the whole run, so an
        // engine that finished appearing — or a card that freed VRAM while the install ran — could
        // never be upgraded to the GPU-first tag, and the judge spent the session on SAGE's stock
        // tag. Re-planning is cheap and idempotent: when the judge genuinely does not fit, the same
        // fit runs again and derives `Cpu` again with the CURRENT numbers, which is what the normal
        // line then reports.
        let reprobe_judge = placement_plan.target(ModelKind::Judge) != Target::Gpu;
        // The first boot carries the stock tag; keep the plan's reason so the normal gate line
        // explains a non-GPU fallback even when the derived tag is never attempted.
        judge_choice = judge_server::JudgeModelChoice {
            model: judge_server::JudgeModel::Stock,
            reason: judge_intent.reason.clone(),
        };
        // #522/#524: SAGE's `EnsureJudgeModel` runs at node boot, and on a fresh install its
        // redundant 833 MB pull is cancelled when the first turn ends and the node shuts down.
        // Place the pinned runtime and model in THIS install's managed store from a local source
        // BEFORE the first boot (hardlink when one filesystem, digest-verified copy otherwise).
        // With no local source SAGE's own fetch remains the fallback, named on the normal stream.
        if judge_server::gate_enabled()
            && may_provision_judge(embed_up, judge_server::gate_requested())
            && managed_judge_provisionable()
        {
            // #524: the runtime is the larger artifact and the node's status reads it at boot, so
            // place it FIRST; the model seed follows. Both are before the first `start_locked`, so
            // the node never sees a missing runtime/model and never starts a network pull.
            seed_managed_judge_runtime(&home);
        }
        // #503: the pinned MODEL is not one of the #448 long install/start routes — the node builds
        // the gate whenever Jack enables it (`apply_judge_env`), a keyword-only install included —
        // so seed it on every gate-on run, before the first boot, regardless of the #448 opt-in.
        // Skipping it there left exactly the issue's shape: the node fetches the model at boot and
        // holds every gated write while it downloads.
        // #726: seeding the managed store is provisioning the managed judge too, so an
        // operator-named `JACK_JUDGE_URL` (or a no-memory session) skips it as well.
        if judge_server::gate_enabled()
            && find_bin(&home).is_some()
            && managed_judge_provisionable()
        {
            seed_managed_judge_model(&home);
        }
        if let Err(e) = start_locked(
            &home,
            rerank_max_candidates,
            judge_library,
            judge_choice.model.name(),
            rerank_target.as_ref(),
        ) {
            // The node never came up: do not leave its embedder (or reranker) running unattached.
            if let Some(server) = take_embed_local() {
                let _ = server.stop();
            }
            if let Some(server) = jack_rerank.take() {
                server.stop();
            }
            return Err(e);
        }
        // #436 S3 route (a): at first run Jack asks the node it just started to install and
        // start SAGE's managed Ollama. The node builds its judge from `SAGE_LOCAL_JUDGE_MODEL`
        // at boot; when the runtime had to be installed or started NOW, that boot happened
        // before the runtime existed, so restart the node once so SAGE's `EnsureJudgeModel`
        // runs. A failure is never fatal: the node keeps running and the notice says so.
        //
        // #448: the judge is SAGE's and is INDEPENDENT of Jack's embedding tier, so a semantic
        // tier is not a precondition — but these routes can stream a 900 s Ollama install
        // (`JUDGE_INSTALL_TIMEOUT`) BEFORE the turn starts, so a keyword-only install may only
        // run them when the operator asked for the gate explicitly. On the darwin bundle (no
        // judge, no local embedder, no remote, gate at its default) that download turned a 1 s
        // turn into a 300 s kill (job 155484).
        // #726: `prepare_managed_judge` is the route that can call `install-ollama` and
        // `start-ollama`, so it is gated by the same predicate as the seeds above: a
        // session with no memory, or one whose judge the operator already named, asks for
        // neither.
        judge_prep = if judge_server::gate_enabled()
            && may_provision_judge(embed_up, judge_server::gate_requested())
            && managed_judge_provisionable()
        {
            match sentinel_addr(&home) {
                Some(addr) => {
                    match prepare_managed_judge(
                        &addr,
                        &home,
                        judge_library,
                        &judge_intent,
                        reprobe_judge,
                    ) {
                        Ok(setup) => {
                            judge_choice = setup.choice;
                            judge_library_effective = setup.library.clone();
                            if setup.restart {
                                if let Err(e) = restart_node_for_judge(
                                    &home,
                                    rerank_max_candidates,
                                    setup.library.as_deref(),
                                    judge_choice.model.name(),
                                    rerank_target.as_ref(),
                                ) {
                                    if let Some(server) = take_embed_local() {
                                        let _ = server.stop();
                                    }
                                    if let Some(server) = jack_rerank.take() {
                                        server.stop();
                                    }
                                    return Err(e);
                                }
                            }
                            Ok(())
                        }
                        Err(reason) => Err(reason),
                    }
                }
                None => Err("the node sentinel carries no address".to_string()),
            }
        } else {
            // #448: provisioning is skipped only for a measured no-tier install with no explicit
            // opt-in, but the CHEAP decision is NOT coupled to the 900 s install/start stream
            // (#505). Re-probe whatever engine is already on disk and, when the fit says GPU and
            // the engine answers, create the derivative; otherwise the normal line still names the
            // effective tag and why. No install/start route runs here.
            if judge_server::gate_enabled() {
                let setup = decide_judge_model_where(
                    &home,
                    &judge_intent,
                    judge_library,
                    reprobe_judge,
                    false,
                    true,
                );
                judge_choice = setup.choice;
                judge_library_effective = setup.library.clone();
                if setup.restart {
                    if let Err(e) = restart_node_for_judge(
                        &home,
                        rerank_max_candidates,
                        setup.library.as_deref(),
                        judge_choice.model.name(),
                        rerank_target.as_ref(),
                    ) {
                        if let Some(server) = take_embed_local() {
                            let _ = server.stop();
                        }
                        if let Some(server) = jack_rerank.take() {
                            server.stop();
                        }
                        return Err(e);
                    }
                }
            }
            Ok(())
        };
        // #227: the embedding tier is the NODE's, so it is started by the process that started
        // the node and recorded in the sentinel for every attacher (and for teardown). The
        // records are written AFTER any judge restart: `spawn_and_wait` replaces the whole
        // sentinel document.
        if let Some(record) = embed_record {
            write_embed_record(&home, record);
        }
    } else {
        // #503: an IN-PLACE UPGRADE attaches to the node the previous release left running. The
        // new pin is applied when that node is next replaced, so seed it NOW — before this
        // process warms the attached node and long before the replacement boots — using the same
        // local-only primitive as the owner path. The managed store is content-addressed and the
        // manifest is written last, so writing beside a running engine is safe. With no local copy
        // of the new pin the seed's fallback line states that SAGE fetches it at the next boot and
        // that the gate holds writes until it loads.
        // #726: the same predicate the owner path uses — seeding the managed store provisions
        // the managed judge, so an operator-named judge skips it here too.
        if judge_server::gate_enabled() && managed_judge_provisionable() {
            seed_managed_judge_model(&home);
        }
        // Joining an existing node: adopt the tier it is serving, never spawn a second server.
        adopt_embed(&home);
        let adopted = read_sentinel_json(&home);
        embed_up = embed_tier_answered(adopted.as_ref().and_then(|v| v.get(EMBED_KEY)));
        // #505: recover the same fit decision for the verdict. An attacher does not act on it (it
        // starts nothing), but naming the planned backend is what makes `reconcile_judge`'s line
        // true instead of a hardcoded "CPU".
        let (devices, inventory) = probe_devices(&home);
        let rerank_request = ModelRequest {
            gpu_capable: RerankLocation::locate().is_ok(),
            ..ModelKind::Rerank.request()
        };
        placement_plan = placement::plan(
            &[
                ModelKind::Judge.request(),
                ModelKind::Embed.request(),
                rerank_request,
            ],
            &devices,
            inventory,
            &Overrides::from_env(),
        );
        rerank_mode = resolve_rerank_mode(
            rerank_switch,
            placement_plan.target(ModelKind::Rerank),
            rerank_remote.is_some(),
        );
        for line in placement_plan.debug_lines() {
            placement_debug(&line);
        }
        judge_library_effective = placement_plan.judge_library().map(str::to_string);
        // #505 judge half: an attacher starts and provisions nothing, but its health probe must
        // ask for the tag the OWNER's node was booted with, not this process's plan. The sentinel
        // records the owner's choice; an absent/older record reads as the stock tag. The plan's
        // reason is usable only when that recomputed plan agrees with the recorded tag; otherwise
        // it would explain a choice this process did not make.
        let recorded = recorded_judge_model(&home);
        let planned = judge_server::judge_model_choice(&placement_plan);
        judge_choice = if planned.model == recorded {
            planned
        } else {
            judge_server::JudgeModelChoice {
                model: recorded,
                reason: String::new(),
            }
        };
    }
    // #436 S3: the gate is whatever the NODE reports it built at boot. Read it in every case —
    // the owner just started the node, an attacher joined one — and never infer it from the env
    // Jack supplied. A node that reports the gate off while Jack asked for it gets a loud line.
    if let Some(addr) = sentinel_addr(&home) {
        reconcile_judge(
            &home,
            &addr,
            judge_prep,
            judge_library_effective.as_deref(),
            &judge_choice,
            placement_plan.target(ModelKind::Judge),
        );
    }
    register_attacher(&home)?;
    ATTACHED.store(true, Ordering::SeqCst);
    ATTACHED_EXISTING.store(already_running, Ordering::SeqCst);
    // The claim is the start lock's LAST act (#505). Everything below is post-attach reranker
    // work, and it talks HTTP to the node: `read_rerank_setup` alone holds a status read for
    // `RERANK_STATUS_TIMEOUT` (2 s) against an unresponsive listener, and a first-time
    // install/download can take minutes. Holding the lock across that would make every other
    // attacher wait `LOCK_WAIT` (30 s) and give up — never recording its own claim — for work
    // that does not need the lock at all. (A `SIGKILL`ed owner is no longer the hazard it was
    // before #303: the kernel closes the description at death and releases the flock, where the
    // old age rule left the file behind for its full stale window.) Releasing it here is what
    // makes the claim independent of the reranker: a cold or absent engine may delay THIS
    // process's reranker, never the next attacher's claim. Concurrent attachers cannot lose each
    // other's claims either, because the check-then-attach region above is still fully
    // serialised; the
    // reranker writers below re-read the sentinel before they insert only their own key.
    drop(_held);
    // #909: the companion must OWN the domain Jack writes to, on a fresh node (where the genesis
    // bootstrap covers it, so this is the no-op arm) AND on an attach to a node born before the fix
    // (where nobody owns it and EVERY write is refused `domain_claim_restricted`, permanently).
    // Runs with the lock released and DETACHED, never failing the startup. Detached because a node
    // that does not answer the ownership read costs it the full `OWNERSHIP_TIMEOUT`; on a fresh
    // node the genesis bootstrap already covered the domain, so the read is a no-op with nothing
    // to order the reranker behind. Inline, that wait hid the reranker status read from a session
    // that had already attached (the #448 keyword-only test grades exactly that status read).
    let ownership_home = home.clone();
    std::thread::spawn(move || ensure_agent_domain_owned(&ownership_home));
    // #505 / #436 S1: whichever reranker this node serves.
    //
    // * **Jack's GPU server** — spawned before the node, which was handed the env triple. Its
    //   readiness and warm budget probe finish OFF the session's critical path in a background
    //   thread (the measured cold CUDA first answer was 33,979 ms). The stored preference may
    //   still be managed=1 and override the env; the thread writes the node-operator save and
    //   VERIFIES it from the node's own report. A node demonstrably on the managed sidecar stops
    //   the server and reranking is turned OFF (#536: never the CPU sidecar), so a 392 MiB idle
    //   allocation is not left behind. A server whose warm probe exceeds
    //   `SAGE_RERANK_TIMEOUT_MS` is never accepted: the thread tries the next installed engine and,
    //   if none meets it, turns reranking off.
    // * **Managed CPU sidecar** — ONLY with the explicit `SAGE_RERANK_ENABLED=1` opt-in
    //   (status → install-engine/download → start). An attacher that joined a node serving Jack's
    //   endpoint verifies it instead of calling the managed routes (which would persist
    //   `reranker_managed=1` behind the running node).
    // * **Off** — no reranker (`SAGE_RERANK_ENABLED=0`, or no GPU placement without the opt-in):
    //   Jack calls no `/v1/rerank`, adopts nothing and posts no `setup/start`; a stored managed
    //   preference is cleared through the node-operator save.
    //
    // #448: the status read, the adoption of a running sidecar and the loud report are NOT
    // semantic-recall work — they describe what the node actually serves — so they do not depend
    // on the embed tier. Only the long FIRST-TIME downloads are tier-gated: a keyword-only install
    // has nothing for the reranker to rerank, and on the darwin bundle that stream is what held a
    // 1 s turn to its 300 s kill (job 155484).
    //
    // This runs AFTER `register_attacher` and with the start lock RELEASED (above). The reranker
    // writers re-read the sentinel at write time and insert only their own `rerank` key, so the
    // provisional `warming: true` record (and the detached finisher that later overwrites it)
    // cannot mask or replace the `attachers` claim list the next attacher reads.
    if let Some(addr) = sentinel_addr(&home) {
        match jack_rerank.take() {
            // A warm engine finished inside the session grace: the exact pre-async path.
            Some(PlannedRerank::Ready(server)) => {
                finish_accepted_rerank(&home, &addr, server, rerank_budget_ms());
            }
            Some(PlannedRerank::Warming(warming)) => {
                record_pending_jack_rerank(&home, &warming);
                let home = home.clone();
                let budget = rerank_budget_ms();
                std::thread::spawn(move || {
                    finish_planned_rerank(home, addr, warming, budget);
                });
            }
            // #676: a configured remote. Nothing was spawned to warm, so verification is a direct
            // probe of the operator's endpoint plus the node's own read-back.
            Some(PlannedRerank::Remote(target)) => {
                finish_remote_rerank(&home, &addr, &target);
            }
            None => match rerank_mode {
                // An attacher joined a node whose owner recorded Jack's server: verify it, never
                // spawn a second one.
                RerankMode::Gpu if sentinel_rerank_is_jacks(&home) => {
                    verify_jack_rerank(&home, &addr);
                }
                // #536: a GPU target whose start failed degrades to NO reranking, not the CPU tier.
                RerankMode::Gpu => disable_rerank(&home, &addr, "the GPU reranker did not start"),
                RerankMode::ManagedCpu => {
                    ensure_managed_rerank(&home, &addr, embed_up != Some(false));
                }
                // #676: an attacher whose operator configured a remote verifies it, never spawns.
                // The failure arm turns reranking OFF — never a local tier, never the managed CPU
                // sidecar (#536).
                RerankMode::Remote => match rerank_remote.as_ref() {
                    Some(remote) => finish_remote_rerank(
                        &home,
                        &addr,
                        &RerankTarget {
                            url: remote.url.clone(),
                            model: remote.model.clone(),
                            kind: remote.kind,
                        },
                    ),
                    None => disable_rerank(&home, &addr, "no remote reranker is configured"),
                },
                RerankMode::Off => disable_rerank(
                    &home,
                    &addr,
                    match rerank_switch {
                        RerankSwitch::Off => "SAGE_RERANK_ENABLED is off",
                        _ => "no GPU-capable reranker is planned and CPU reranking is not opted in",
                    },
                ),
            },
        }
    }
    Ok(node_url(&home))
}

/// **#405** — Jack's own node URL **if it is answering right now**, without starting anything.
///
/// [`ensure`] attaches *or starts* (and mints a key); prompt assembly must not do either just to
/// describe a session, and `--dump-system-prompt` runs outside any session. This probe asks the
/// same ownership question `ensure` and [`owns_url`] ask — an explicit `JACK_SAGE_URL` must be
/// Jack's own recorded address, and with no opt-in a live Jack sentinel must answer — but a node
/// that is not up is reported as absent instead of being spawned.
pub(crate) fn live_node_url() -> Option<String> {
    // #726: a session with no memory has no node to report, whatever is or is not listening — this
    // probe is what the prompt and the TUI read, so answering `Some` here would describe a tier the
    // session does not run.
    match jack_config::memory_mode() {
        jack_config::MemoryMode::Off => return None,
        // `remote` may only report the configured node; a managed sentinel is not this session's.
        jack_config::MemoryMode::Remote => {
            return jack_config::env_first_set(jack_config::SAGE_URL_KEYS)
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .filter(|url| owns_url(url));
        }
        jack_config::MemoryMode::Managed => {}
    }
    if let Some(url) = jack_config::env_first_set(jack_config::SAGE_URL_KEYS)
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
    {
        return owns_url(&url).then_some(url);
    }
    let home = sage_home()?;
    node_is_jacks(&home).then(|| node_url(&home))
}

/// **#733** — the address of Jack's own node **if it has come back**, re-read from the sentinel
/// every time this is asked.
///
/// A running session loses its node when the node is restarted by another lane (SIGTERM, then a
/// respawn on a new port). Nothing re-read the sentinel after startup, so the wire kept dialing the
/// dead address and every later recall stayed on the `keyword_only` fallback for the rest of the
/// session. This is the re-probe that answers "is there a node to re-attach to?".
///
/// It reads the sentinel **first**, and deliberately does not consult the inherited `JACK_SAGE_URL`:
/// [`SageSurface::from_env`](crate::sage::SageSurface) sets that variable in-process to the address
/// it attached to at startup, so trusting it here would keep pointing at the dead port — the very
/// bug this exists to fix. Nothing is written back by this function; the caller owns that.
///
/// The ownership test is the existing one, unchanged (#207): a sentinel whose recorded pid is still
/// that process ([`sentinel_pid_matches`], start time included) **and** whose recorded address
/// answers ([`addr_answers`]). A FOREIGN node answering on the old port has no such sentinel naming
/// it, so it yields `None` and is refused exactly as before (`docs/spec/sage/sage-ownership.md`).
/// The address comes from the sentinel, so a respawn's new port is picked up rather than assumed.
///
/// Read-only on purpose: this runs on the recall path and must not take the start lock, mint a key,
/// or spawn a node — [`ensure`] does those and is called by the startup path only.
pub(crate) fn reprobe_owned_url() -> Option<String> {
    // #726: a session with no memory tier has no node to re-attach to, whatever is listening.
    if jack_config::memory_mode() != jack_config::MemoryMode::Managed {
        return None;
    }
    let home = sage_home()?;
    node_is_jacks(&home).then(|| node_url(&home))
}

/// Did this process attach to an already-running node (rather than start one)? Read by the session
/// to print the one-line join notice (#260 §3).
pub(crate) fn attached_existing() -> bool {
    ATTACHED_EXISTING.load(Ordering::SeqCst)
}

/// The sentinel key recording the embedding tier this node serves (#227).
const EMBED_KEY: &str = "embed";

/// #448: did the embed record say a tier answered?
///
/// `start_embed` writes `{"tier": "none", …}` when every candidate lost, so the record itself is
/// the measurement — no second probe. `None` (no record) is *unknown*, never "down": an attacher
/// that joined a node whose sentinel predates the embed record keeps the shipped behaviour.
fn embed_tier_answered(record: Option<&serde_json::Value>) -> Option<bool> {
    let tier = record?.get("tier").and_then(serde_json::Value::as_str)?;
    Some(tier != jack_sage::embed_tier::NO_TIER)
}

/// #448: may this process ask the node to prepare SAGE's managed judge runtime?
///
/// The judge is SAGE's and is **independent** of Jack's embedding tier: a keyword-only install can
/// still want writes judged. But preparing it is not free — `install-ollama` streams the managed
/// runtime download (`JUDGE_INSTALL_TIMEOUT`, 900 s) before the turn starts — so a *default-on*
/// switch must not spend it on a device that never asked. Two ways to qualify:
///
/// * a semantic tier answered ([`embed_up`] `Some(true)`): this is the operator's laptop shape,
///   where a working embedder means the device is being used for semantic recall and may want the
///   gate too (#452: the judge is on the CPU, so it needs no card);
/// * the operator asked explicitly (`JACK_SAGE_MEMORY_GATE=on/1`): the ruling's opt-in, which the
///   one-judge integration test sets to model a device that wants the gate and nothing else.
///
/// A measured no-tier install with no explicit ask (`Some(false)`, the darwin bundle) skips the
/// download and keeps the node's own gate report. `None` is "no record" — keep the shipped
/// behaviour rather than inventing a verdict from an older sentinel.
fn may_provision_judge(embed_up: Option<bool>, gate_requested: bool) -> bool {
    embed_up != Some(false) || gate_requested
}

/// #726: may this process provision SAGE's managed judge **at all**?
///
/// Two independent ways to say no, and both are statements of intent rather than symptoms:
///
/// * `JACK_MEMORY=off` — there is no node, so there is no managed judge to prepare. Every one of
///   these routes talks to the node, so on this arm they could not run anyway; saying so here means
///   no route is asked and none logs a confusing failure.
/// * `JACK_JUDGE_URL` names a judge — the operator already has one. Installing or starting a SECOND
///   engine on a device whose judge lives elsewhere is the waste this answers: before #726
///   `install-ollama` could stream its 900 s download on a machine that never needed it, and
///   nothing said why. The configured judge IS the judge in use — `vitals`' `managed-judge` row
///   already SKIPs on the same fact, so the two surfaces now agree.
///
/// Consulted at every seeding and provisioning site, so the rule is one predicate rather than a
/// condition each route restates (and can get wrong).
fn managed_judge_provisionable() -> bool {
    jack_config::memory_mode() != jack_config::MemoryMode::Off
        && !jack_dynmem::judge_config().configured
}

/// The engine binaries whose `--list-devices` may answer for this install (#505).
///
/// Deliberately NOT `PATH`: a `llama-server` there is not provably Jack's, and launching it just to
/// read a device list would break the "no second engine" contract (see
/// `tests/judge_single_instance.rs`). SAGE's bundled Ollama engine goes first (it is the engine the
/// judge runs under, and it carries the CUDA backend), then the reranker install record's engines —
/// its CUDA prebuilt is the only CUDA backend a FRESH home has, before SAGE installs Ollama — and
/// the embedder's own prebuilt engine last. [`placement::probe`] takes the first NON-EMPTY list, so
/// the reranker's CUDA engine must come BEFORE the Vulkan embedder or the MX130 enumerates as a
/// Vulkan device and the over-budget Vulkan engine is chosen (#505 gap 1).
fn device_probe_bins(home: &Path) -> Vec<PathBuf> {
    let mut bins: Vec<PathBuf> = Vec::new();
    bins.push(
        home.join("ollama")
            .join("lib")
            .join("ollama")
            .join("llama-server"),
    );
    if let Some(raw) = std::env::var_os(jack_sage::embed_server::BIN_ENV) {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            bins.push(path);
        }
    }
    if let Ok(location) = RerankLocation::locate() {
        bins.extend(location.probe_bins());
    }
    if let Ok(location) = jack_sage::embed_server::ServerLocation::locate() {
        bins.push(location.bin);
    }
    bins.dedup();
    bins
}

/// Enumerate the GPU devices the placement may use (#505).
fn probe_devices(home: &Path) -> (Vec<jack_sage::placement::GpuDevice>, Inventory) {
    placement::probe(&device_probe_bins(home))
}

/// The exact `--debug` lines the placement emits (#505): what was requested, where it landed,
/// and why.
///
/// `core` carries the models Jack places at node start (the judge); `boot` additionally carries
/// the local embedder. When the embedding tier is remote (or none) the local placement was not
/// used, and the line says so instead of naming a device nothing runs on. Pure so the wording is a
/// unit test rather than a function of a live debug sink.
fn placement_lines(core: &PlacementPlan, boot: &PlacementPlan, embed_tier: &str) -> Vec<String> {
    let mut lines = core.debug_lines();
    if embed_tier == "remote" || embed_tier == jack_sage::embed_tier::NO_TIER {
        lines.push(format!(
            "model embed ({}) requested={} effective={embed_tier} device=none — no local embedding \
             model was placed",
            ModelKind::Embed.label(),
            boot.target(ModelKind::Embed).as_str()
        ));
    } else if let Some(placement) = boot.placement(ModelKind::Embed) {
        lines.push(placement.debug_line());
    }
    lines.push(match core.inventory() {
        Inventory::Unavailable => {
            "device inventory: unavailable — engines use their own GPU-first autodetect".to_string()
        }
        Inventory::Probed => format!(
            "device inventory: {} GPU device(s) enumerated",
            core.devices().len()
        ),
    });
    lines
}

/// Write [`placement_lines`] to the `--debug` sink.
fn log_placement(
    core: &PlacementPlan,
    boot: &PlacementPlan,
    embed_record: Option<&serde_json::Value>,
) {
    let tier = embed_record
        .and_then(|record| record.get("tier"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(jack_sage::embed_tier::NO_TIER);
    for line in placement_lines(core, boot, tier) {
        placement_debug(&line);
    }
}

/// Start the embedding tier for the node this process is about to start, export it for the wire,
/// and RETURN the sentinel record for the caller to write once the node sentinel exists (#227).
///
/// The order is **remote first** (#475): an explicitly configured remote is probed first and wins
/// when it answers a 1536-dim vector within the bounded probe deadline; the installed local
/// server **GPU → CPU** is the **automatic fallback** when it does not (unreachable, wrong width,
/// or too slow). #505: the local tier's order comes from the fit calculation — a CPU placement
/// tries the CPU tier alone, and the judge's backend is likewise the placement's answer rather
/// than #452's fixed CPU pin ([`spawn_command`]). The winner's URL is exported as `JACK_EMBED_URL` for
/// THIS process (the transport is built immediately after [`ensure`] returns); the sentinel copy
/// is what lets later attachers join the same tier and the last attacher stop the same server,
/// which is why the caller writes it once the node has written its own file.
///
/// #475: a remote winner's API key is read from `JACK_EMBED_API_KEY` into a [`Secret`], so it is
/// sent on the wire and can never be printed — the notice, the tier line and the sentinel record
/// say only whether a key is in use. [`jack_config::Secret`]
///
/// #505: `placement` is the fit decision for the LOCAL embedder. A CPU placement tries the CPU
/// tier alone (no 120 s window spent on an allocation that cannot fit); a GPU or unverified
/// placement keeps the shipped GPU → CPU order, where the CPU tier is the fallback if the GPU
/// engine does not come up. The configured remote is unaffected: it is still the first candidate
/// and, when it answers, no local model is placed at all.
///
/// Failure is never fatal to the node: a node without an embedder still serves the board, so the
/// mode report (not a panic) carries the truth — [`jack_sage::EMBED_DOWN_ENV`] marks the measured
/// "nothing answered" so `semantic_degraded` cannot claim a semantic tier that does not exist.
fn start_embed(local_target: Target) -> Option<serde_json::Value> {
    // #475: the configured remote is the FIRST candidate and it carries the operator's
    // `JACK_EMBED_API_KEY`. The key is wrapped in a `Secret`, so every line, record and error this
    // function emits is redacted by construction — the report and sentinel carry the tier, URL and
    // skip reasons only.
    let remote = jack_sage::configured_embed_target().map(|(url, model)| {
        Candidate::new(EmbedTier::Remote, url, model).with_api_key(jack_config::Secret::from_env(
            jack_config::EMBED_API_KEY_KEYS,
        ))
    });
    let tiers: &[EmbedTier] = match local_target {
        Target::Cpu => &[EmbedTier::Cpu],
        Target::Gpu | Target::Unverified => &[EmbedTier::Gpu, EmbedTier::Cpu],
    };
    match start_tiered_with_order(remote, &HttpProbe::default(), tiers) {
        Ok(tier) => {
            export_embed(tier.url(), tier.model());
            tier_line(
                "embed",
                &format!(
                    "jack: embedding tier {} at {}{} ({})",
                    tier.tier(),
                    tier.url(),
                    // #475: a boolean, never the key: an operator needs to know a key is being
                    // sent, and nothing more is safe to print.
                    if tier.uses_api_key() {
                        " (api key set)"
                    } else {
                        ""
                    },
                    tier.report()
                ),
            );
            // #386: a remote fallback means the local tier was SKIPPED. Remember the reason so
            // the interactive screen can say it before it takes over, not only the sentinel.
            set_embed_notice(embed_notice_for(tier.tier(), tier.url(), &tier.report()));
            let record = embed_record(&tier);
            if let Some(local) = tier.into_local() {
                if let Ok(mut slot) = EMBED_LOCAL.lock() {
                    *slot = Some(local);
                }
            }
            Some(record)
        }
        Err(reason) => {
            std::env::set_var(jack_sage::EMBED_DOWN_ENV, "1");
            tier_line(
                "embed",
                &format!(
                    "jack: no embedding tier answered — recall has no semantic tier: {reason}"
                ),
            );
            // #386: no tier at all is the OTHER silent shape — say it on the ordinary screen too.
            set_embed_notice(Some(format!(
                "Jack: no embedding tier answered — recall has no semantic tier ({reason})"
            )));
            Some(serde_json::json!({
                "tier": jack_sage::embed_tier::NO_TIER,
                "reason": reason
            }))
        }
    }
}

/// The user-facing line for a tier that did NOT come up locally, or `None` when the local tier
/// answered. Pure so the wording is a test rather than a function of a live server (#386).
/// `report` is [`StartedTier::report`]: the chosen tier followed by why every loser lost, so the
/// pushed-out local reason is IN the line rather than reconstructed here.
///
/// #475: with the remote FIRST the pre-screen notice is no longer "the local tier was skipped"
/// for a healthy configuration — a configured remote winning is the intended order. It still
/// prints when the remote WON, because the operator should be told recall now depends on another
/// host; the report says what was tried. `url` is the endpoint only: the API key is never passed
/// here (`embed_record`/`start_embed` hold it as a [`jack_config::Secret`]).
fn embed_notice_for(tier: &str, url: &str, report: &str) -> Option<String> {
    (tier == "remote").then(|| {
        format!(
            "Jack: embedding tier {tier} at {url} — the local embedder is the fallback ({report})"
        )
    })
}

/// Remember the notice for the session's pre-screen print, replacing any earlier one.
fn set_embed_notice(notice: Option<String>) {
    if let Ok(mut slot) = EMBED_NOTICE.lock() {
        *slot = notice;
    }
}

/// The embedding-tier notice, if a local tier was skipped (#386). Mirrors [`first_setup_notice`]:
/// `None` when the local tier answered, so a healthy session prints nothing. Gated to the two
/// features that have a surface to print it, exactly like `first_setup_notice`.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub(crate) fn embed_notice() -> Option<String> {
    EMBED_NOTICE.lock().ok().and_then(|slot| slot.clone())
}

/// #489 rule 1, the decision ALONE: given what this session has configured (if anything) and the
/// URL the node recorded, which endpoint does the session use?
///
/// Pure on purpose. The defect is a precedence rule, and a precedence rule that lives only inside
/// a function reading `std::env` and writing `std::env` can only be tested by mutating the test
/// process's environment — which is shared, so the arm would be a race rather than a gate.
#[derive(Debug, PartialEq, Eq)]
enum EmbedAdoption<'a> {
    /// Nothing is configured: the node's recorded URL is adopted, as it always was.
    Adopted(&'a str),
    /// The operator configured an endpoint. It is kept and the record is refused.
    Kept,
}

/// #489 rule 1: **an explicitly set `JACK_EMBED_URL` WINS** over the node's record. The record
/// says what the node's OWNER measured for its own wire; it is not an instruction to this process.
/// Adopting it while the operator pointed this session at a remote embedder overwrites that
/// choice — exactly how two live sessions held connections to a local `llama-server` (42351) while
/// their environment named the fleet host embedder. An UNSET env is not an override, so the fallback
/// (join the tier the node started) is unchanged.
fn embed_adoption<'a>(configured: Option<&str>, recorded: &'a str) -> EmbedAdoption<'a> {
    if configured.is_some_and(|u| !u.trim().is_empty()) {
        EmbedAdoption::Kept
    } else {
        EmbedAdoption::Adopted(recorded)
    }
}

/// Join the embedding tier the node OWNER recorded (#227). No server is spawned here: one node,
/// one server. A node started before this wiring has no record, and an old node is not a reason to
/// invent one — the env is left exactly as the operator configured it.
///
/// #489 rule 1: an explicit `JACK_EMBED_URL` wins over the record; see [`embed_adoption`].
fn adopt_embed(home: &Path) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let Some(embed) = v.get(EMBED_KEY) else {
        return;
    };
    let Some(url) = embed
        .get("url")
        .and_then(serde_json::Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return;
    };
    let configured = std::env::var(jack_sage::EMBED_URL_ENV).ok();
    match embed_adoption(configured.as_deref(), url) {
        EmbedAdoption::Kept => {
            // Say which endpoint this session actually uses: a session keeping the remote while
            // its node serves locally must not be silent about it.
            let kept = configured.as_deref().unwrap_or_default().trim();
            tier_line(
                "embed",
                &format!(
                    "jack: keeping the configured embedding tier at {kept}; the SAGE node records \
                     {url}, which this session does not adopt (an explicit {} wins)",
                    jack_sage::EMBED_URL_ENV
                ),
            );
            return;
        }
        EmbedAdoption::Adopted(url) => export_embed(
            url,
            embed
                .get("model")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
        ),
    }
    if let Some(tier) = embed.get("tier").and_then(serde_json::Value::as_str) {
        tier_line(
            "embed",
            &format!("jack: joined the running SAGE node's embedding tier {tier} at {url}"),
        );
        // #386: the record's `report` repeats the owner's skip reasons to THIS session's screen.
        // An older record has no report; then the tier alone cannot explain a skip, so stay silent.
        if let Some(report) = embed.get("report").and_then(serde_json::Value::as_str) {
            set_embed_notice(embed_notice_for(tier, url, report));
        }
    }
}

/// The sentinel key recording what the node's OWN report says about its memory gate (#436 S3).
const JUDGE_KEY: &str = "judge";

/// The sentinel's `device` value when Jack pinned no runner (#526): the engine's own GPU-first
/// autodetect decides, so recording `cpu` here would assert a placement nothing made.
const JUDGE_AUTODETECT: &str = "autodetect";

/// How long one managed-Ollama status/report read may take. The node is already up; a wedged
/// listener is reported unverified rather than stalling the session on it.
const JUDGE_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the #521 ownership liveness probe (`GET /api/tags`) may take. The endpoint is loopback
/// and answers in milliseconds; this short bound cannot stall a fresh-install turn on a wedged
/// listener, and a timeout reads as "nothing answers" — which for an isolated install with no pid
/// record means "ours to start" (the #509 refusal still covers a port something ANSWERS on).
const JUDGE_LIVENESS_TIMEOUT: Duration = Duration::from_secs(2);

/// How long #603 lets a managed Ollama that SAGE has just spawned take to answer its `/api/tags`
/// route before the GPU-first tag is given up on.
///
/// The liveness probe above is a *verification*, not a wait: 2 s answers "is the device-wide port
/// occupied". Using it as the readiness test for an engine started seconds ago is the #603 defect —
/// the engine is still loading, the probe times out, and the judge falls back to the stock tag,
/// which autodetects the offload and can land on the CPU even though the GPU-first tag fits. This
/// budget is the readiness wait; it is bounded, so a wedged engine still ends in a REPORTED
/// fallback instead of a stalled session.
const JUDGE_PREPARE_WAIT: Duration = Duration::from_secs(60);

/// How often the #603 readiness wait re-probes. A loopback `/api/tags` answers in milliseconds, so
/// this only bounds how quickly a starting engine is noticed.
const JUDGE_PREPARE_POLL: Duration = Duration::from_millis(250);

/// How long the managed judge gets to load and answer the startup probe. This is a truth check,
/// not a latency budget: a model that cannot answer within it is reported UNAVAILABLE (the safe
/// direction — the gate holds writes rather than accepting them unjudged), never assumed healthy.
/// 60 s is SAGE's own default per-memory judge budget (`SAGE_LOCAL_JUDGE_TIMEOUT`), so a judge
/// that the gate would eventually accept is not called unhealthy merely for a slow first load.
const JUDGE_HEALTH_TIMEOUT: Duration = Duration::from_secs(60);

/// The pinned managed-Ollama runtime archive is ~129 MB; a first install may take minutes. This is
/// a ceiling on the whole download stream, not an expected duration.
const JUDGE_INSTALL_TIMEOUT: Duration = Duration::from_secs(900);

/// `start-ollama` waits for `/api/tags` inside the node; SAGE's own handler budgets 75 s.
const JUDGE_START_TIMEOUT: Duration = Duration::from_secs(90);

/// The create budget for Jack's derived GPU-first judge tag (#505).
///
/// `POST /api/create` copies the source model's layers into a new manifest; the measured
/// create+first-load was 18.6 s (10.0 s as a second process's first call, 1.2 s warm), so this is
/// a runaway bound rather than the expected duration. A timeout is a fallback to the stock model,
/// never a failed session.
const JUDGE_CREATE_TIMEOUT: Duration = Duration::from_secs(180);

/// What one managed-Ollama status read asks Jack to do next (#436 S3 route (a)).
///
/// `Nothing` is the second-Jack arm, and the one that keeps the judge singular: a status that
/// reports the engine installed and `ollama serve` answering means the engine SAGE started with
/// the node is the device's one judge, so Jack sends neither an install nor a start. Sending one
/// here is exactly how a second Jack would spawn a second engine on a single GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JudgePrep {
    /// The managed runtime is installed and serving; touch nothing.
    Nothing,
    /// The runtime is missing and must be installed, then started.
    Install,
    /// The runtime is installed but `ollama serve` is down; start the device's one engine.
    Start,
    /// The runtime is missing and this node build cannot install one.
    Unsupported,
}

/// The prep decision, pure so the no-second-engine arm is a unit test.
fn judge_prep(status: judge_server::OllamaStatus) -> JudgePrep {
    if status.engine_installed {
        if status.running {
            JudgePrep::Nothing
        } else {
            JudgePrep::Start
        }
    } else if status.install_supported {
        JudgePrep::Install
    } else {
        JudgePrep::Unsupported
    }
}

/// The local Ollama model stores that may already hold the pinned judge model (#522).
///
/// The install's OWN store is handled by the seeder and is never a source. The candidates are the
/// default config home of `$HOME` (the operator's store beside a `JACK_CONFIG_DIR`-isolated
/// install) and of the OS account home (the shared store even when `$HOME` itself is the scratch
/// isolation root, the J1 shape). Both are read-only to the seeder; an ordinary install's store is
/// the same path and is filtered out, so it never "seeds from itself".
fn judge_model_source_stores(home: &Path) -> Vec<PathBuf> {
    let install = judge_server::judge_model_store(home);
    let mut sources: Vec<PathBuf> = Vec::new();
    let mut push = |config_home: PathBuf| {
        let store = config_home
            .join("sage")
            .join(judge_server::MANAGED_MODEL_DIR);
        if store != install && !sources.contains(&store) {
            sources.push(store);
        }
    };
    if let Some(home) = home_dir() {
        push(jack_config::resolve_config_home(None, &home));
    }
    if let Some(real) = real_user_home() {
        push(jack_config::resolve_config_home(None, &real));
    }
    sources
}

/// Seed the pinned judge model into this install's managed-Ollama store before a node boots
/// (#522), reporting what happened without ever failing session start.
///
/// Called on BOTH `ensure` paths since #503: the owner path (before the first boot) and the
/// attacher path (an in-place upgrade attaches to the node the previous release left running, so
/// the new pin is seeded now rather than at the replacement's boot). The sources are local stores
/// only; the bundle ships no judge model (`bundle.lock`).
///
/// The fallback is SAGE's own registry fetch (a genuinely cold install, or a new pin no local
/// store holds), so a seed failure is a NORMAL line, not an error — it states what will be fetched
/// and that the gate holds writes until it loads. A `Present` store is silent on screen: it is the
/// normal second run.
fn seed_managed_judge_model(home: &Path) {
    let sources = judge_model_source_stores(home);
    let seed = judge_server::seed_judge_model_store(home, &sources, judge_server::JUDGE_MODEL);
    match &seed {
        judge_server::JudgeSeed::Present => judge_debug(&format!(
            "the pinned judge model {} is already in this install's managed-Ollama store",
            judge_server::JUDGE_MODEL
        )),
        judge_server::JudgeSeed::Seeded {
            source,
            linked,
            copied,
        } => judge_line(format!(
            "jack: seeded SAGE's managed judge model {} into {} from {} ({linked} hardlinked, \
             {copied} copied, digest-verified); the next boot needs no network pull",
            judge_server::JUDGE_MODEL,
            judge_server::judge_model_store(home).display(),
            source.display()
        )),
        judge_server::JudgeSeed::NoSource | judge_server::JudgeSeed::Unusable { .. } => {
            if let Some(line) = judge_seed_fallback_line(&seed) {
                judge_line(line);
            }
        }
    }
}

/// The NORMAL-stream line for a seed outcome that leaves SAGE's own registry fetch as the fallback
/// (#503), or `None` when nothing is at risk.
///
/// This is the only remaining window after #522/#525: when no local store holds the NEW pin, the
/// fetch happens at node boot while the gate holds writes unjudged. The line states the fetch, its
/// source, and the hold, so the operator can tell "loading the new judge" from "the judge is
/// broken"; it never weakens or silences the gate.
fn judge_seed_fallback_line(seed: &judge_server::JudgeSeed) -> Option<String> {
    match seed {
        judge_server::JudgeSeed::NoSource => Some(format!(
            "jack: no local store holds the pinned judge model {} and the bundle ships no judge \
             model, so SAGE fetches it from its own registry at node boot; the memory gate holds \
             writes (unjudged, not rejected) until that fetch and load finish",
            judge_server::JUDGE_MODEL
        )),
        judge_server::JudgeSeed::Unusable { source, reason } => Some(format!(
            "jack: could not seed the pinned judge model {} from {} ({reason}); refusing to link \
             it — SAGE's own registry fetch remains the fallback and the memory gate holds writes \
             until it loads",
            judge_server::JUDGE_MODEL,
            source.display()
        )),
        judge_server::JudgeSeed::Present | judge_server::JudgeSeed::Seeded { .. } => None,
    }
}

/// The local SAGE-managed Ollama **runtime** trees that may already hold the pinned engine (#524).
///
/// The same two homes as [`judge_model_source_stores`]: the default config home of `$HOME` (the
/// operator's runtime beside a `JACK_CONFIG_DIR`-isolated install) and of the OS account home (the
/// shared runtime even when `$HOME` itself is the scratch isolation root). The install's OWN tree
/// is handled by the seeder and is never a source; every source is read only (#509).
fn judge_runtime_source_stores(home: &Path) -> Vec<PathBuf> {
    let install = judge_server::managed_engine_root(home);
    let mut sources: Vec<PathBuf> = Vec::new();
    let mut push = |config_home: PathBuf| {
        let runtime = config_home
            .join("sage")
            .join(judge_server::MANAGED_ENGINE_DIR);
        if runtime != install && !sources.contains(&runtime) {
            sources.push(runtime);
        }
    };
    if let Some(home) = home_dir() {
        push(jack_config::resolve_config_home(None, &home));
    }
    if let Some(real) = real_user_home() {
        push(jack_config::resolve_config_home(None, &real));
    }
    sources
}

/// Seed the pinned managed-Ollama runtime into this install's SAGE home before the node can ask its
/// `install-ollama` route to download it (#524), reporting what happened without ever failing
/// session start.
///
/// The runtime is the 1.4 GB `ollama-linux-amd64.tar.zst` extraction. A second install on a machine
/// that already has the SAME pinned engine should reuse it the way #522 reuses the judge model: a
/// complete install tree is a no-op, and a local tree of the pinned version is placed by hardlink
/// on one filesystem, digest-verified copy otherwise. The version is SAGE's own `engineRelease` pin,
/// read from the SAGE binary rather than copied into a second constant; a local tree of another
/// version is refused loudly. With no reusable local tree the node's download remains the fallback,
/// and the normal line says so.
fn seed_managed_judge_runtime(home: &Path) {
    let sources = judge_runtime_source_stores(home);
    let sage_bin = find_bin(home);
    let install = judge_server::managed_engine_root(home);
    match judge_server::seed_managed_ollama_runtime(home, &sources, sage_bin.as_deref()) {
        judge_server::EngineSeed::Present => judge_debug(&format!(
            "the managed-Ollama runtime is already in this install's SAGE home ({})",
            install.display()
        )),
        judge_server::EngineSeed::Seeded {
            source,
            linked,
            copied,
            symlinked,
            bytes,
            version,
        } => judge_line(format!(
            "jack: seeded SAGE's managed Ollama runtime {version} into {} from {} ({bytes} bytes: \
             {linked} hardlinked, {copied} copied, {symlinked} symlinked, digest-verified); \
             install-ollama will not download it",
            install.display(),
            source.display()
        )),
        judge_server::EngineSeed::NoSource => judge_line(
            "jack: downloading: no local pinned Ollama runtime to reuse — the node's \
             install-ollama route will fetch it"
                .to_string(),
        ),
        judge_server::EngineSeed::Unverifiable { reason } => judge_line(format!(
            "jack: downloading: could not verify a local Ollama runtime ({reason}) — the node's \
             install-ollama route will fetch it"
        )),
        judge_server::EngineSeed::Unusable { source, reason } => judge_line(format!(
            "jack: downloading: the local Ollama runtime at {} is not reusable ({reason}) — the \
             node's install-ollama route will fetch it",
            source.display()
        )),
    }
}

/// What the judge prep leaves the caller: the tag the node should build, why, the runner library
/// that applies to it, and whether the boot it is currently running must be repeated.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JudgeSetup {
    /// The tag the next boot should build AND the reason it won (carried onto the normal line).
    choice: judge_server::JudgeModelChoice,
    /// The `OLLAMA_LLM_LIBRARY` the (re)started node carries. The plan-time library is kept when
    /// no restart happens: a running node's environment cannot be changed under it.
    library: Option<String>,
    /// Whether the node must be restarted for `choice` (and/or the runtime change) to take effect.
    restart: bool,
}

/// Ask the node to prepare SAGE's managed Ollama (#436 S3 route (a)).
///
/// Called ONLY by the process that started the node (the `!already_running` branch of
/// [`ensure`]); an attacher joins the judge the node already built and never reaches this
/// function. That, plus [`JudgePrep::Nothing`], is what makes the judge one instance per device:
/// no later Jack can install or start a second one.
///
/// `Ok(JudgeSetup)` means the runtime is ready and names the model the node should build plus
/// whether its current boot must be repeated. `restart` is true both when the runtime had to be
/// installed, started, or **restarted with the planned backend** NOW (the node's boot predates the
/// change) and when the derived GPU-first tag is ready but the boot in progress carries the stock
/// tag. `Err` is a named reason the gate cannot be prepared; the caller reports it and keeps the
/// node running. A failed derived-model create is deliberately NOT that error — it must never fail
/// session start — so the setup falls back to the stock model with a loud reason.
///
/// #452/#505: "in place" is not the same as "the engine Jack planned". SAGE's `Start` adopts any
/// healthy loopback API, so an orphaned engine keeps its old environment; a `Nothing` prep is
/// only trusted after the adopted process's own environment names the **planned** runner library
/// (`judge_library`, from the #505 fit calculation — `cpu`, a CUDA runner, or `None` when the
/// device could not be probed). A mismatch is restarted through the node's own `start-ollama`
/// route (see [`restart_adopted_ollama`]).
///
/// `reprobe` is the FRESH-INSTALL half (#505): when the plan-time device inventory was
/// `Unavailable` because SAGE's managed engine did not exist yet, the fit could not decide and the
/// plan kept the stock tag. The runtime is installed/started above, so its
/// `<SAGE_HOME>/ollama/lib/ollama/llama-server` is now on disk; re-derive the decision from a probe
/// of the engines that exist NOW rather than trusting a probe that predated every engine.
fn prepare_managed_judge(
    addr: &str,
    home: &Path,
    judge_library: Option<&str>,
    intent: &judge_server::JudgeModelChoice,
    reprobe: bool,
) -> Result<JudgeSetup, String> {
    let (code, body) = http_request_operator(
        addr,
        "GET",
        judge_server::EMBEDDINGS_STATUS_PATH,
        &[],
        JUDGE_STATUS_TIMEOUT,
    )
    .map_err(|e| format!("{}: {e}", judge_server::EMBEDDINGS_STATUS_PATH))?;
    if code != 200 {
        return Err(operator_refusal(code, judge_server::EMBEDDINGS_STATUS_PATH));
    }
    let body: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("{} was not JSON: {e}", judge_server::EMBEDDINGS_STATUS_PATH))?;
    let status = judge_server::ollama_status(&body);
    // #521: a status body that names the managed endpoint seeds the URL the ownership liveness
    // probe (and the later health probe) uses, so an isolated install decides against the engine
    // the node is talking about instead of a Jack-side constant. An older node without the field
    // keeps the #509 chain: `start-ollama`'s reply, then the sentinel's `judge.url`, then the
    // pinned default.
    if let Some(url) = judge_server::ollama_status_url(&body) {
        if let Ok(mut slot) = MANAGED_OLLAMA_URL.lock() {
            *slot = Some(url.to_string());
        }
    }
    judge_debug(&format!(
        "managed Ollama status on {}: engine_installed={}, running={}, install_supported={}",
        judge_server::EMBEDDINGS_STATUS_PATH,
        status.engine_installed,
        status.running,
        status.install_supported
    ));
    let mut runtime_changed = false;
    match judge_prep(status) {
        JudgePrep::Nothing => match managed_ollama_ownership(home) {
            ServiceOwnership::Foreign => {
                // #509: `ollama_running` is the node's probe of the DEVICE-WIDE loopback port, so
                // it answers true for an engine another install started. SAGE's `Manager.Start`
                // writes `<SAGE_HOME>/ollamad.pid` only for an engine it SPAWNED; for an ISOLATED
                // install with no live record and a port something ANSWERS on, the engine belongs
                // to another instance. Never adopt it, and never restart it — it is not ours to
                // signal. Report and fall back to the node's own gate report.
                let reason = foreign_managed_ollama_reason(home);
                judge_debug(&reason);
                return Err(reason);
            }
            ServiceOwnership::Start => {
                // #521: an ISOLATED install with no pid record and a port NOTHING answers on owns
                // the (absent) engine — a fresh install can never have a record before its first
                // start. SAGE's own `start-ollama` route spawns it and persists the record, the
                // same route the first-run Install path uses. There is nothing to adopt here, so
                // the backend verification below cannot apply.
                judge_debug(&format!(
                    "no managed Ollama answers at {} and this isolated install holds no pid record; \
                     starting SAGE's managed Ollama through {}",
                    managed_judge_url(home),
                    judge_server::OLLAMA_START_PATH
                ));
                start_managed_ollama(addr)?;
                judge_debug(
                    "managed Ollama started; the node will be restarted once so SAGE builds its \
                     judge",
                );
                runtime_changed = true;
            }
            ServiceOwnership::Ours => {
                // #452/#505: the engine answers, but SAGE's `Manager.Start` ADOPTS any healthy
                // loopback API (`if m.Probe(ctx) { return m.URL(), nil }`), so an engine orphaned
                // by an earlier node survives this boot with the environment it was launched
                // under. Jack plans a backend from the fit calculation; an engine restarted
                // towards a backend that does not match can take VRAM the plan reserved
                // elsewhere, and the judge's first load fails (`cudaMalloc failed: out of
                // memory`). Verify the ADOPTED process against the PLAN, not against a fixed CPU
                // pin: a GPU engine under a GPU plan is correct and must be left alone (#505).
                match adopted_ollama_backend(home, judge_library) {
                    (judge_server::AdoptedBackend::MatchesPlan, _) => {
                        judge_debug(&format!(
                            "managed Ollama is already installed and running with the planned \
                             backend ({}); no install/start",
                            planned_library_name(judge_library)
                        ));
                    }
                    (judge_server::AdoptedBackend::Mismatch, Some((pid, starttime))) => {
                        judge_debug(&format!(
                            "the running managed Ollama (pid {pid}) was not launched with the \
                             planned backend ({}) and cost knobs ({}={}, {}={}); restarting it \
                             through {}",
                            planned_library_name(judge_library),
                            judge_server::OLLAMA_KEEP_ALIVE_ENV,
                            judge_server::OLLAMA_KEEP_ALIVE,
                            judge_server::LLAMA_ARG_THREADS_ENV,
                            judge_server::JUDGE_THREADS,
                            judge_server::OLLAMA_START_PATH
                        ));
                        restart_adopted_ollama(addr, pid, starttime)?;
                        judge_debug(
                            "managed Ollama restarted with the planned backend and cost knobs; \
                             the node will be restarted once so SAGE builds its judge",
                        );
                        runtime_changed = true;
                    }
                    (judge_server::AdoptedBackend::Unknown, _)
                    | (judge_server::AdoptedBackend::Mismatch, None) => {
                        judge_debug(
                            "could not verify the adopted managed Ollama's backend (an unreadable \
                             environment); leaving it running",
                        );
                    }
                }
            }
        },
        JudgePrep::Unsupported => {
            return Err("this node build does not support a managed Ollama runtime".to_string())
        }
        JudgePrep::Install | JudgePrep::Start => {
            if !status.engine_installed {
                judge_debug(&format!(
                    "installing SAGE's managed Ollama through {}",
                    judge_server::OLLAMA_INSTALL_PATH
                ));
                let (code, body) = http_post_operator_stream(
                    addr,
                    judge_server::OLLAMA_INSTALL_PATH,
                    JUDGE_INSTALL_TIMEOUT,
                )
                .ok_or_else(|| {
                    format!(
                        "the node did not answer {}",
                        judge_server::OLLAMA_INSTALL_PATH
                    )
                })?;
                if code != 200 {
                    return Err(operator_refusal(code, judge_server::OLLAMA_INSTALL_PATH));
                }
                if !body.lines().any(|line| line.trim() == "done: 0") {
                    let reason = body
                        .lines()
                        .rev()
                        .find(|line| line.starts_with("error:"))
                        .unwrap_or("the stream ended without `done: 0`");
                    return Err(format!(
                        "the managed-Ollama install did not finish: {reason}"
                    ));
                }
                judge_debug("the managed Ollama install finished (`done: 0`)");
            }
            // Install and Start both need the engine running; `Nothing` did not come through here,
            // so this cannot start a second engine.
            judge_debug(&format!(
                "starting SAGE's managed Ollama through {}",
                judge_server::OLLAMA_START_PATH
            ));
            start_managed_ollama(addr)?;
            judge_debug(
                "managed Ollama started; the node will be restarted once so SAGE builds its judge",
            );
            runtime_changed = true;
        }
    }
    // The managed engine answers in every arm now (`Nothing`) or was just started (Install/Start),
    // so the derived tag can be checked/created. #505: the derived model is attempted only after
    // the engine is reachable, and a failure falls back to the stock tag loudly rather than
    // failing the session.
    Ok(decide_judge_model(
        home,
        intent,
        judge_library,
        reprobe,
        runtime_changed,
    ))
}

/// Decide the model, report it on the normal stream, and (for a GPU fit) ensure the derived tag.
///
/// The #505 fresh-install fix lives here: the plan-time inventory can be empty because SAGE's
/// managed engine is installed only AFTER the first boot, so `reprobe` re-runs the SAME fit against
/// the engines that exist now (the managed `llama-server` included). It is called from both arms of
/// the provisioning decision, so the cheap decision is never coupled to the 900 s install/start
/// stream: a skipped provisioning still re-probes and still creates the derivative when the engine
/// is already on disk and answering.
///
/// `runtime_changed` is whether the CALLER must restart anyway (the runtime was installed/started);
/// the returned `restart` is the union with a derivative that must be applied.
fn decide_judge_model(
    home: &Path,
    plan_intent: &judge_server::JudgeModelChoice,
    plan_library: Option<&str>,
    reprobe: bool,
    runtime_changed: bool,
) -> JudgeSetup {
    decide_judge_model_where(
        home,
        plan_intent,
        plan_library,
        reprobe,
        runtime_changed,
        false,
    )
}

/// [`decide_judge_model`] plus the skip context (#448): when the runtime was deliberately not
/// prepared, the stock decision names that on the normal line instead of only the fit reason.
fn decide_judge_model_where(
    home: &Path,
    plan_intent: &judge_server::JudgeModelChoice,
    plan_library: Option<&str>,
    reprobe: bool,
    runtime_changed: bool,
    skipped: bool,
) -> JudgeSetup {
    let (mut intent, reprobed_library) = if reprobe {
        reprobe_judge_intent(home, plan_intent, plan_library)
    } else {
        (plan_intent.clone(), plan_library.map(str::to_string))
    };
    if intent.model == judge_server::JudgeModel::Derived {
        // A derivative is only ever created against an engine that ANSWERS *and* — on the skip
        // path, where `prepare_managed_judge` did not establish ownership — one this install can
        // prove is its own (#509). Asking `/api/tags` first also bounds the wait at the liveness
        // probe, so a wedged or absent endpoint cannot spend the 180 s create budget on a
        // keyword-only install (#448's 300 s-turn defect).
        let mut refusal: Option<String> = None;
        if skipped {
            match managed_ollama_ownership(home) {
                ServiceOwnership::Ours => {}
                ServiceOwnership::Foreign => {
                    refusal = Some(foreign_managed_ollama_reason(home));
                }
                ServiceOwnership::Start => {
                    refusal = Some(format!(
                        "the managed Ollama at {} is not answering and this run did not start it, \
                         so the GPU-first tag {} was not attempted; this is a fallback to SAGE's \
                         stock tag {}, which autodetects the offload and may place the judge on the \
                         CPU",
                        managed_judge_url(home),
                        judge_server::JUDGE_GPU_MODEL,
                        judge_server::JUDGE_MODEL
                    ));
                }
            }
        }
        // #603: WAIT for the engine, do not sample it. A managed Ollama that this run started (or
        // that is still loading) answers `/api/tags` only after it is up, and the old single
        // 2 s liveness probe read that as "not answering" and gave up on the GPU-first tag. The
        // judge then loaded under SAGE's stock tag, which autodetects the offload and can land on
        // the CPU even though `v17b-gpu` fits in VRAM. The wait is bounded, so a genuinely wedged
        // engine still ends in a REPORTED fallback below.
        //
        // The long budget is spent ONLY when this run started the engine (`runtime_changed`), which
        // is the case the defect is about: then it is known to be coming up. On the skip path
        // nothing was started, so waiting cannot make it appear and `#448`'s keyword-only install
        // keeps the short probe instead of stalling the turn.
        let readiness_budget = if runtime_changed {
            JUDGE_PREPARE_WAIT
        } else {
            JUDGE_LIVENESS_TIMEOUT
        };
        if refusal.is_none()
            && !wait_for_managed_ollama_until(&managed_judge_url(home), readiness_budget)
        {
            refusal = Some(format!(
                "the managed Ollama at {} did not answer within {} s, so the GPU-first tag {} was \
                 not attempted; this is a fallback to SAGE's stock tag {}, which autodetects the \
                 offload and may place the judge on the CPU",
                managed_judge_url(home),
                readiness_budget.as_secs(),
                judge_server::JUDGE_GPU_MODEL,
                judge_server::JUDGE_MODEL
            ));
        }
        if let Some(reason) = refusal {
            let reason = stock_reason_with(reason.as_str(), skipped);
            intent = judge_server::JudgeModelChoice {
                model: judge_server::JudgeModel::Stock,
                reason,
            };
        }
    } else if skipped {
        let reason = stock_reason_with(intent.reason.as_str(), true);
        intent.reason = reason;
    }
    let (choice, derived_restart) = ensure_judge_model(home, &intent);
    let restart = runtime_changed || derived_restart;
    // Only a restart can put the re-probed library on the node. Without one, the running node
    // keeps the plan-time environment, so report what it was actually booted with.
    let library = if restart {
        reprobed_library
    } else {
        plan_library.map(str::to_string)
    };
    JudgeSetup {
        choice,
        library,
        restart,
    }
}

/// Re-run the #505 fit now that SAGE's managed engine may exist on disk.
///
/// Only called when the plan-time target was [`Target::Unverified`] (the probe ran before any
/// engine existed). If the re-probe still finds nothing to run, the plan-time decision stands
/// unchanged. Otherwise the same requests/overrides are re-planned and the new reason is carried
/// out, so the normal line explains a CPU/unprobeable/fits decision with the CURRENT device state.
fn reprobe_judge_intent(
    home: &Path,
    plan_time: &judge_server::JudgeModelChoice,
    plan_library: Option<&str>,
) -> (judge_server::JudgeModelChoice, Option<String>) {
    let (devices, inventory) = probe_devices(home);
    if inventory == Inventory::Unavailable {
        return (plan_time.clone(), plan_library.map(str::to_string));
    }
    let rerank_request = ModelRequest {
        gpu_capable: RerankLocation::locate().is_ok(),
        ..ModelKind::Rerank.request()
    };
    let plan = placement::plan(
        &[
            ModelKind::Judge.request(),
            ModelKind::Embed.request(),
            rerank_request,
        ],
        &devices,
        inventory,
        &Overrides::from_env(),
    );
    for line in plan.debug_lines() {
        placement_debug(&line);
    }
    let intent = judge_server::judge_model_choice(&plan);
    judge_debug(&format!(
        "jack: re-probed the devices after SAGE's managed Ollama became available ({} GPU \
         device(s)); judge model decision: {} — {}",
        plan.devices().len(),
        intent.name(),
        intent.reason
    ));
    (intent, plan.judge_library().map(str::to_string))
}

/// The STOCK decision with the skip context appended (#505 requirement 2): the normal stream must
/// name the effective tag and why, including "provisioning was skipped", without `--debug`.
fn stock_reason_with(reason: &str, skipped: bool) -> String {
    if skipped {
        format!(
            "{reason}; judge provisioning was skipped this run (no semantic embedding tier and no \
             explicit {} opt-in)",
            judge_server::GATE_ENV
        )
    } else {
        reason.to_string()
    }
}

/// Ask the node to spawn its managed Ollama (the route first-run provisioning already uses).
///
/// `start-ollama` inherits the node's environment (`internal/ollamad.childEnv` preserves every
/// `OLLAMA_*` except HOST/MODELS/NO_CLOUD), and the node carries the planned
/// `OLLAMA_LLM_LIBRARY` from [`apply_judge_env`], so a spawned engine is the engine the fit
/// calculation placed (#505).
fn start_managed_ollama(addr: &str) -> Result<(), String> {
    let (code, body) =
        http_post_operator_stream(addr, judge_server::OLLAMA_START_PATH, JUDGE_START_TIMEOUT)
            .ok_or_else(|| {
                format!(
                    "the node did not answer {}",
                    judge_server::OLLAMA_START_PATH
                )
            })?;
    if code != 200 {
        return Err(operator_refusal(code, judge_server::OLLAMA_START_PATH));
    }
    // #509: the health probe follows the endpoint the NODE reported, not a Jack-side constant. A
    // body without a URL (an older node) keeps the pinned default.
    if let Some(url) = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
    {
        if let Ok(mut slot) = MANAGED_OLLAMA_URL.lock() {
            *slot = Some(url);
        }
    }
    Ok(())
}

/// #708 layer 4: restart the managed judge engine through the node's own route, reporting where it
/// came back.
///
/// This is deliberately [`start_managed_ollama`] and not a second spawn path. That route is what
/// puts the engine **in the node's own scope** (#603): the node spawns it, so it lands in
/// `jack-sage-node-<id>.scope` under the node's `MemoryMax`, never in the attacher's session cgroup.
/// A self-heal that ran `ollama` itself would place the judge inside the very session diagnosing it,
/// and a judge sharing the session's memory limit is what starves the turn it is supposed to judge.
/// Going through the route also means the replacement inherits the node's planned
/// `OLLAMA_LLM_LIBRARY` (#505), so a repaired judge is the engine the fit calculation chose.
///
/// `Ok(url)` is the endpoint `start_managed_ollama` recorded from the route's own answer, so the
/// caller probes the engine that is running rather than the address that died.
pub(crate) fn restart_managed_judge(addr: &str) -> Result<String, String> {
    start_managed_ollama(addr)?;
    // #509: `start_managed_ollama` records the endpoint the route itself reported, so this returns
    // the engine that is running NOW rather than the address that died. A body without a URL (an
    // older node) keeps the pinned default, exactly as the health probe does.
    Ok(MANAGED_OLLAMA_URL
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| judge_server::DEFAULT_OLLAMA_URL.to_string()))
}

/// The managed-Ollama endpoint the judge health probe uses (#509).
///
/// The URL the node's own `start-ollama` route reported for THIS process wins; an attacher then
/// uses the URL the owner recorded in the sentinel's `judge` block; otherwise the pinned loopback
/// default. A node route answer is better evidence than a Jack-side constant, and it keeps an
/// attacher's probe on the owner's engine rather than whatever happens to answer 11434.
fn managed_judge_url(home: &Path) -> String {
    if let Some(url) = MANAGED_OLLAMA_URL.lock().ok().and_then(|slot| slot.clone()) {
        return url;
    }
    read_sentinel_json(home)
        .and_then(|v| v.get(JUDGE_KEY)?.get("url")?.as_str().map(str::to_string))
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| judge_server::DEFAULT_OLLAMA_URL.to_string())
}

/// #505 judge half: make sure the node's next boot can build the derived GPU-first judge model.
///
/// Only a GPU placement wants the derivative. Every other arm — a CPU fit, an unprobeable device
/// inventory — keeps SAGE's stock tag and records the reason. BOTH outcomes are printed on the
/// NORMAL stream (`judge_line`), because "stock vs derived and why" is a supervisor-visible
/// decision, not a `--debug` detail. When the derivative is wanted, the tag is checked against the
/// managed Ollama's own `/api/tags`, then its `/api/show` parameters; an existing tag is recreated
/// only when its `num_gpu`/`num_ctx`/`use_mmap` differ. A create/verify FAILURE is never fatal:
/// it falls back to the stock tag with a loud line, because a stock judge that runs beats a derived
/// judge that stops the turn from starting.
///
/// Returns the choice (model + reason for the gate-ON line) and whether applying it needs the one
/// node restart.
fn ensure_judge_model(
    home: &Path,
    intent: &judge_server::JudgeModelChoice,
) -> (judge_server::JudgeModelChoice, bool) {
    if intent.model != judge_server::JudgeModel::Derived {
        let choice = judge_server::JudgeModelChoice {
            model: judge_server::JudgeModel::Stock,
            reason: intent.reason.clone(),
        };
        judge_line(stock_judge_line(&choice));
        return (choice, false);
    }

    let url = managed_judge_url(home);
    match judge_server::ensure_gpu_judge_model(&url, JUDGE_CREATE_TIMEOUT) {
        Ok(created) => {
            if created {
                judge_line(format!(
                    "jack: created the GPU-first judge model {} in SAGE's managed Ollama ({}); it \
                     forces num_gpu={}, num_ctx={} and use_mmap=true — {}",
                    judge_server::JUDGE_GPU_MODEL,
                    url,
                    judge_server::JUDGE_GPU_LAYERS,
                    judge_server::JUDGE_GPU_NUM_CTX,
                    intent.reason
                ));
            } else {
                judge_line(format!(
                    "jack: SAGE's memory judge uses the derived GPU-first tag {} (num_gpu={}, \
                     num_ctx={}, use_mmap=true; already present in SAGE's managed Ollama) — {}",
                    judge_server::JUDGE_GPU_MODEL,
                    judge_server::JUDGE_GPU_LAYERS,
                    judge_server::JUDGE_GPU_NUM_CTX,
                    intent.reason
                ));
            }
            judge_debug(&format!(
                "jack: restarting the SAGE node once so it builds {}",
                judge_server::JUDGE_GPU_MODEL
            ));
            (
                judge_server::JudgeModelChoice {
                    model: judge_server::JudgeModel::Derived,
                    reason: intent.reason.clone(),
                },
                // The first boot always carried the stock tag; applying the derivative IS the
                // restart's purpose.
                true,
            )
        }
        Err(reason) => {
            let failure = format!(
                "could not create or verify the GPU-first judge model {} in SAGE's managed Ollama \
                 ({reason}); this is a fallback to SAGE's stock tag {}, which autodetects the \
                 offload and may place the judge on the CPU — {}",
                judge_server::JUDGE_GPU_MODEL,
                judge_server::JUDGE_MODEL,
                intent.reason
            );
            let choice = judge_server::JudgeModelChoice {
                model: judge_server::JudgeModel::Stock,
                reason: failure.clone(),
            };
            judge_line(format!(
                "jack: keeping SAGE's stock judge model — {failure}"
            ));
            (choice, false)
        }
    }
}

/// The NORMAL-line spelling of a STOCK decision (#505 requirement 2). Pure, so the line's contract
/// — effective tag, decision, and reason — is a unit test rather than a formatting assertion
/// against a live run.
fn stock_judge_line(choice: &judge_server::JudgeModelChoice) -> String {
    format!(
        "jack: SAGE's memory judge keeps the stock tag {} (auto-fit offload) — {}",
        choice.name(),
        choice.reason
    )
}

/// The judge tag the OWNER told the running node to build, from the sentinel's `judge` record
/// (#505).
///
/// An attacher did not boot the node, so its own placement plan cannot answer this: the owner
/// recorded the choice it applied. An absent record (an older build, or a node that has not
/// reported yet) reads as the stock tag, which is what those nodes were booted with.
fn recorded_judge_model(home: &Path) -> judge_server::JudgeModel {
    read_sentinel_json(home)
        .and_then(|v| {
            v.get(JUDGE_KEY)?
                .get("model")?
                .as_str()
                .map(judge_server::JudgeModel::from_name)
        })
        .unwrap_or(judge_server::JudgeModel::Stock)
}

/// #452/#505: the backend the ADOPTED managed Ollama is actually running, read from its own
/// environment and compared with the PLANNED library, with the `(pid, starttime)` that witnessed
/// it.
///
/// The pid is SAGE's own record under the node home ([`judge_server::OLLAMA_PID_FILE`]); the
/// start time makes a recycled pid visible before anything is signalled. An unreadable record or
/// environment is [`judge_server::AdoptedBackend::Unknown`], never a guess.
fn adopted_ollama_backend(
    home: &Path,
    judge_library: Option<&str>,
) -> (judge_server::AdoptedBackend, Option<(u64, u64)>) {
    let Some(pid) = managed_ollama_pid(home) else {
        return (judge_server::AdoptedBackend::Unknown, None);
    };
    let Some(starttime) = proc_starttime(pid) else {
        return (judge_server::AdoptedBackend::Unknown, None);
    };
    let Some(environ) = process_environ(pid) else {
        return (judge_server::AdoptedBackend::Unknown, None);
    };
    (
        judge_server::adopted_backend_from_environ(&environ, judge_library),
        Some((pid, starttime)),
    )
}

/// The pid SAGE recorded for its managed Ollama, if that process is alive right now.
fn managed_ollama_pid(home: &Path) -> Option<u64> {
    live_pid_record(&home.join(judge_server::OLLAMA_PID_FILE))
}

/// The pid SAGE's `rerankd` recorded for the managed sidecar it **spawned**, if that process is
/// alive right now.
///
/// This record is the ownership witness (#509). SAGE writes it under the SAGE home that spawned the
/// sidecar; an install with its own `HOME`/`JACK_CONFIG_DIR` therefore has no record for a sidecar
/// the host's instance started, even though the shared loopback port answers.
fn managed_rerank_pid(home: &Path) -> Option<u64> {
    live_pid_record(&home.join(RERANK_PID_FILE))
}

/// One SAGE pid record (`<SAGE_HOME>/<name>.pid`), read as a pid, only if that process is alive.
fn live_pid_record(path: &Path) -> Option<u64> {
    let raw = std::fs::read_to_string(path).ok()?;
    let pid = raw.trim().parse::<u64>().ok()?;
    is_alive(pid).then_some(pid)
}

/// #536: the managed **reranker**'s ownership decision.
///
/// **Install mode is deliberately not an input.** The fixed 8082 port is device-wide, so "something
/// answers" is not proof of ownership in a normal `~/.jack/sage` install either; the #509 gate that
/// only refused for an isolated install let an ordinary install adopt (and probe) another
/// instance's process. Ownership is the live `<SAGE_HOME>/rerankd.pid` under THIS install's SAGE
/// data root — the record SAGE writes only for the sidecar it SPAWNED. No record + an answer is
/// another instance's; no record + nothing answering is an absent sidecar this install may start.
///
/// Passing `true` for `isolated` is the point, not a stand-in: [`service_ownership`]'s only use of
/// that argument is to exempt a normal install, and #536 removes exactly that exemption here. The
/// managed Ollama keeps its own #509/#521 rule ([`managed_ollama_ownership`]).
fn managed_rerank_ownership(home: &Path, answers: bool) -> ServiceOwnership {
    service_ownership(true, managed_rerank_pid(home), answers)
}

/// #521: the managed-Ollama ownership decision, pure so every arm is a test.
///
/// #509 refused an isolated install's adoption of an engine another instance started, but its
/// witness was the pid record alone — and a FRESH isolated install can never have one before its
/// first start, so it refused its own absent engine (#521). Liveness supplies the missing half: a
/// record still proves ownership; with no record, whether the port ANSWERS decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceOwnership {
    /// Provably this install's: a live pid record, or a normal (non-isolated) install.
    Ours,
    /// An isolated install with no record and a port something answers on: another instance's.
    Foreign,
    /// An isolated install with no record and a port nothing answers on: ours-absent; start it.
    Start,
}

/// The pure decision: a normal install or a live record is always ours; otherwise the port's own
/// answer decides between another instance's engine and an absent one this install must start.
fn service_ownership(isolated: bool, recorded_pid: Option<u64>, answers: bool) -> ServiceOwnership {
    if !isolated || recorded_pid.is_some() {
        ServiceOwnership::Ours
    } else if answers {
        ServiceOwnership::Foreign
    } else {
        ServiceOwnership::Start
    }
}

/// Whether anything answers the managed-Ollama endpoint this install would probe (#521).
fn managed_ollama_answers(home: &Path) -> bool {
    judge_server::managed_ollama_answers(&managed_judge_url(home), JUDGE_LIVENESS_TIMEOUT)
}

/// #603: WAIT for an engine started by this run to answer, instead of probing it once and giving
/// up.
///
/// The #521 liveness probe answers "is the device-wide port occupied", which is the right question
/// for ownership and the wrong one for readiness: an engine spawned seconds ago is still loading,
/// so a single short probe reports "not answering" and the judge falls back to SAGE's stock tag.
/// That tag autodetects the offload and can put the judge on the CPU even though the GPU-first tag
/// fits in VRAM. This is the readiness test: bounded by `budget`, so a genuinely wedged engine
/// still ends in the caller's REPORTED fallback rather than a stalled session.
///
/// Each attempt uses [`JUDGE_LIVENESS_TIMEOUT`], not the poll interval: the interval paces the
/// RETRIES, and a too-tight per-request timeout would flake on a loaded runner. A listener that
/// accepts but never answers therefore costs one bounded attempt, and the loop still stops at the
/// deadline.
///
/// `budget` is a parameter rather than the constant so the deadline is a unit test.
#[must_use]
fn wait_for_managed_ollama_until(url: &str, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        if judge_server::managed_ollama_answers(url, JUDGE_LIVENESS_TIMEOUT) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(JUDGE_PREPARE_POLL);
    }
}

/// #521: the ownership decision, probing the port ONLY when the answer can change it — an isolated
/// install with no pid record. An owned or normal install pays no extra round-trip.
fn managed_ollama_ownership(home: &Path) -> ServiceOwnership {
    let isolated = install_is_isolated();
    let recorded_pid = managed_ollama_pid(home);
    let answers = isolated && recorded_pid.is_none() && managed_ollama_answers(home);
    service_ownership(isolated, recorded_pid, answers)
}

/// #509: the loud reason an ISOLATED install ignores a service because the record under THIS
/// install's SAGE data root does not prove it is ours.
///
/// "Isolated" has no dedicated flag in this repo; [`install_is_isolated`] keys it on the config
/// home being different from the OS user's own default (`<real home>/.jack`) — a scratch `HOME` or
/// an explicit `JACK_CONFIG_DIR`. Both managed services probe a fixed device-wide port, so
/// "something answers" is not ownership, and the install's own record (`rerankd.pid`,
/// `ollamad.pid`) is the only thing that proves the process was started for it.
fn foreign_service_reason(service: &str, url: &str, pid_file: &Path, home: &Path) -> String {
    format!(
        "ignoring {service} at {url} — it is owned by another instance: no live pid record at {} \
         under this install's SAGE data root {}",
        pid_file.display(),
        home.display()
    )
}

/// #509: the managed Ollama answers on the shared loopback port but has no live record here.
///
/// #521: the address is the one the ownership probe actually consulted (a node-reported status
/// URL when there is one), so the loud line names the engine that was refused.
fn foreign_managed_ollama_reason(home: &Path) -> String {
    foreign_service_reason(
        "SAGE's managed Ollama",
        &managed_judge_url(home),
        &home.join(judge_server::OLLAMA_PID_FILE),
        home,
    )
}

/// #509: the managed reranker answers on the shared loopback port but has no live record here.
fn foreign_managed_rerank_reason(home: &Path, url: &str) -> String {
    foreign_service_reason(
        "SAGE's managed reranker",
        url,
        &home.join(RERANK_PID_FILE),
        home,
    )
}

/// One process's environment. procfs is authoritative where it exists; BSD `ps -E` is the same
/// data on macOS; anything else has no portable equivalent, so the backend reads as unverified.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn process_environ(pid: u64) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

#[cfg(target_os = "macos")]
fn process_environ(pid: u64) -> Option<Vec<u8>> {
    let out = Command::new("ps")
        .args(["-Eww", "-p"])
        .arg(pid.to_string())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn process_environ(_pid: u64) -> Option<Vec<u8>> {
    None
}

/// Restart an ADOPTED engine that was not launched with the planned backend (#452/#505).
///
/// SAGE's `Start` adopts a healthy loopback API, so the route alone cannot replace the adopted
/// process. Jack stops the one engine SAGE recorded (pid + start time, so a recycled pid is never
/// signalled) and then asks the node's own `start-ollama` route to spawn it again; the replacement
/// inherits the node's PLANNED runner library. Jack spawns nothing itself and never patches SAGE. SIGTERM goes to
/// the process GROUP SAGE created (`Setpgid`), like SAGE's own `Stop`, so a GPU runner it started
/// cannot keep holding the card.
fn restart_adopted_ollama(addr: &str, pid: u64, starttime: u64) -> Result<(), String> {
    if proc_starttime(pid) != Some(starttime) {
        return Err(format!(
            "managed Ollama pid {pid} changed identity before it could be restarted"
        ));
    }
    terminate_managed(pid);
    for _ in 0..20 {
        if !is_alive(pid) {
            return start_managed_ollama(addr);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    kill_managed(pid);
    for _ in 0..20 {
        if !is_alive(pid) {
            return start_managed_ollama(addr);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(format!(
        "managed Ollama pid {pid} did not stop; its backend could not be corrected"
    ))
}

/// Ask the managed engine to stop. Unix signals the process GROUP SAGE launched (`Setpgid`),
/// falling back to the pid; Windows has no adopted-engine path to reach here.
#[cfg(unix)]
fn terminate_managed(pid: u64) {
    // The group form addresses the group whose ID is `pid` — which is this engine's group only
    // when the engine leads it. Sending it to a pid that does NOT lead its group reaches whatever
    // group happens to own that id (the scope, or the spawner's own group and, in CI, the test
    // harness). Signal the group only when it is genuinely the child's.
    if pid <= i32::MAX as u64 && leads_its_group(pid) {
        // SAFETY: a negative pid names the process group; failure (already gone) is ignored, and
        // the pid itself is signalled below.
        let _ = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGTERM) };
    }
    terminate_gracefully(pid);
}

#[cfg(windows)]
fn terminate_managed(pid: u64) {
    terminate_gracefully(pid);
}

/// Stop the managed engine without asking. Unix signals its process group, then the pid.
#[cfg(unix)]
fn kill_managed(pid: u64) {
    // Same guard as [`terminate_managed`]: the group is the engine's only when it leads it.
    if pid <= i32::MAX as u64 && leads_its_group(pid) {
        // SAFETY: a negative pid names the process group; failure is ignored and the pid itself is
        // signalled below.
        let _ = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
    terminate_forcefully(pid);
}

#[cfg(windows)]
fn kill_managed(pid: u64) {
    terminate_forcefully(pid);
}

/// Restart the node this process owns, so a boot with `SAGE_LOCAL_JUDGE_MODEL` set runs SAGE's
/// `EnsureJudgeModel` against a managed Ollama that now exists (#436 S3 route (a)).
///
/// The node's own restart route requires the operator's key, which Jack does not hold; the
/// process that STARTED the node owns its lifecycle, so it stops the node by the same pid +
/// start-time identity rule every teardown uses and starts it again. The embedding tier is an
/// independent server and is deliberately left running; so is Jack's own reranker (its endpoint
/// and `owner: "jack"` record survive the node restart, and the restart carries the same env
/// triple). SAGE's managed sidecar is untouched either way.
fn restart_node_for_judge(
    home: &Path,
    rerank_max_candidates: u32,
    judge_library: Option<&str>,
    judge_model: &str,
    rerank: Option<&RerankTarget>,
) -> Result<(), String> {
    if let Some(v) = read_sentinel_json(home) {
        if let Some(pid) = v.get("pid").and_then(serde_json::Value::as_u64) {
            let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
            if process_matches(pid, starttime) {
                let child = take_child().filter(|c| u64::from(c.id()) == pid);
                stop_pid(pid, child);
            }
        }
        // #749: only the node is stopped, never its cgroup. The managed engine was started BEFORE
        // this restart and lives INSIDE the old scope; stopping the unit here would kill the very
        // engine the restart is bringing the node back for. A fresh unit name (see
        // `node_scope_unit_name`) is what keeps the restart off the old unit's name instead.
    }
    start_locked(
        home,
        rerank_max_candidates,
        judge_library,
        judge_model,
        rerank,
    )
}

/// Read the node's OWN gate report and make this process's state match it (#436 S3).
///
/// This is the verification the ruling asks for: `GET /v1/dashboard/health` →
/// `memory_gate.enabled`. But `enabled` only says SAGE BUILT a gate; it does not say the judge
/// model can load. On a device whose only GPU is full the first call is a runner allocation
/// failure and every write is held (#448), so a report of ON is additionally verified by asking
/// the managed judge itself for one token (`managed_judge_health`). A node that says OFF (or cannot
/// say anything) while Jack asked for the gate gets a notice saying facts are unjudged; an
/// ON whose judge cannot answer gets a notice saying writes are HELD, and **no gate-ON banner**.
///
/// `prep` is what the first-run provisioning (`prepare_managed_judge`) did. It is carried into the
/// sentinel even when the node's report is ON: "no judge line in --debug" was exactly how a real
/// install's 403 stayed invisible (#447), so every setup outcome now has a witness.
fn reconcile_judge(
    home: &Path,
    addr: &str,
    prep: Result<(), String>,
    judge_library: Option<&str>,
    judge_choice: &judge_server::JudgeModelChoice,
    planned_target: Target,
) {
    let judge_model = judge_choice.model;
    let asked = judge_server::gate_enabled();
    let report = http_get_json(addr, judge_server::HEALTH_PATH, JUDGE_STATUS_TIMEOUT)
        .map(|body| judge_server::gate_report(&body));
    // #521/#509: resolve ownership ONCE — the warm decision and the truth probe must agree about
    // which engine they may touch. Only a gate-ON report probes or warms, so an OFF/absent gate
    // pays no ownership round-trip (the value is then never consulted).
    let ownership = match report {
        Some(judge_server::GateReport::On) => managed_ollama_ownership(home),
        _ => ServiceOwnership::Ours,
    };
    // #864: a boot that will not keep the judge resident must not load it either. Both the warm-up
    // and the health probe below are a real load, and on a host with no GPU that load is a CPU one
    // the operator has already said they do not want. The decision is made once, here, and a
    // normal line states it: silence would read like the old CPU warm.
    let load_denied = judge_load_denied(crate::sage::GateLocalJudge::from_env(), planned_target);
    if let (Some(reason), Some(judge_server::GateReport::On)) = (load_denied, report) {
        judge_line(format!(
            "jack: the managed judge was neither warmed nor probed — {reason}, so no model was \
             loaded at start"
        ));
    }
    // #525: START THE LOAD NOW, before the truth probe. The measured cold load is ~62 s and the
    // first judged write used to pay it inside SAGE's own judge budget (HTTP 499, "read response:
    // no header terminator"). This thread is never joined: session start returns while the model
    // is still loading, and the completion is a normal line (see `judge_warm_line`). A gate the
    // node did not build, an engine this install cannot prove is its own, or a #864 boot that must
    // not load the judge at all is left alone.
    match judge_warm_target(
        report,
        ownership,
        judge_model,
        managed_judge_url(home),
        load_denied,
    ) {
        JudgeWarmTarget::Warm { url, model } => start_judge_warm(url, model),
        JudgeWarmTarget::Skip(reason) => {
            judge_debug(&format!("not warming the judge — {reason}"));
        }
    }
    // Only a running gate is worth probing. `Ready` is the unused placeholder for the other arms.
    // #505: probe the SAME tag the node was booted with; asking for the stock tag while it serves
    // the derivative would load a second ~1 GB model and report the wrong engine.
    // #581: the probe also asks the engine WHERE the model actually loaded (`/api/ps`), because a
    // GPU plan is otherwise only arithmetic. `NotRun` on the non-probing arms: nothing was measured,
    // so nothing is claimed.
    // #864: a boot that must not load the judge is not probed either — the probe asks the engine
    // for the tag, and the engine loads a model it does not have. The rule is `judge_probe_needed`,
    // so it is keyed on the SAME denial the warm-up consults instead of being re-derived here.
    let probe = if judge_probe_needed(report, load_denied) {
        managed_judge_health(home, judge_model, ownership, planned_target)
    } else {
        judge_server::JudgeProbe::not_run(judge_server::JudgeHealth::Ready)
    };
    let outcome = judge_server::judge_outcome(report, asked, prep.clone(), probe.health);
    if let Err(reason) = &prep {
        // Loud: this is a SETUP failure, and it is why the judge may not run.
        judge_line(format!(
            "jack: SAGE's managed Ollama could not be prepared — the memory judge may not run: \
             {reason}"
        ));
    }
    if let Some(notice) = &outcome.notice {
        judge_line(notice.clone());
    }
    if outcome.banner {
        judge_debug(&format!(
            "the SAGE node reports its memory gate ON (managed-ollama {})",
            judge_model.name()
        ));
        // #505: the placement is a contract, so it is REPORTED, not inferred from a log. The
        // embedder's own device is on the `embedding tier …` line printed at start; this is the
        // judge half: the backend the fit calculation chose (GPU runner, CPU fallback, or the
        // engine's own autodetect when the inventory was unprobeable), the tag SAGE builds, and —
        // for the fallback arms — WHY the derived tag was not used. This is a `judge_line`, so the
        // reason is visible without `--debug`.
        judge_line(judge_placement_line(judge_library, judge_choice));
        // #581: the placement line above states what the FIT chose; this states whether a real
        // load agreed. They are different claims and the old code only ever made the first. A
        // mismatch is loud (a `judge_line`, visible without `--debug`) because it invalidates the
        // GPU claim the operator was just shown; `Unknown` is a `judge_debug`, because an engine
        // that did not report is an absence of evidence, not proof of a demotion — `is_demoted_to_cpu`
        // is the distinction, and only a measured CPU residency trips it.
        //
        // #603: a MEASURED CPU landing is loud whatever the plan claimed. The old test was
        // `is_demoted_to_cpu`, which by construction only fires for a GPU plan, so the #603 shape —
        // fall back to the stock tag, let it autodetect, watch it settle on the CPU — was classified
        // `Verified` and printed nothing at all. `observed_cpu` covers both that case and the GPU
        // mismatch, and still refuses to read `Unknown` as a CPU verdict.
        if probe.load.is_demoted_to_cpu() {
            judge_line(format!(
                "jack: the memory judge is placed {} by the fit, but the engine reports it loaded \
                 on the CPU — {}",
                planned_target.as_str(),
                probe.load.summary()
            ));
        } else if probe.load.observed_cpu() {
            judge_line(format!(
                "jack: the memory judge is running on the CPU — {}. The judge is meant to run on \
                 the GPU; if this device has a GPU that fits it, this is a fallback and not a \
                 placement decision",
                probe.load.summary()
            ));
        } else {
            judge_debug(&probe.load.summary());
        }
    } else if let Some(reason) = &outcome.unavailable {
        judge_debug(&format!(
            "the SAGE node reports its memory gate configured, but its judge is UNAVAILABLE \
             ({reason}); memory writes are held for review"
        ));
    } else if !asked && report == Some(judge_server::GateReport::Off) {
        judge_debug("the SAGE node reports its memory gate OFF (Jack did not ask for it)");
    } else if !asked && report == Some(judge_server::GateReport::Unjudged) {
        // #411: an install that did not ask for the gate keeps the #368 quiet reading, but the
        // state is still on --debug so it is never mistaken for "no gate at all".
        judge_debug(
            "the SAGE node reports its memory gate CONFIGURED with ZERO judges behind it \
             (Jack did not ask for it); the gate is inert and nothing is held",
        );
    }
    if outcome.active {
        // Recall asks the node for held (proposed) memories only when this marker is set.
        std::env::set_var(judge_server::GATE_ACTIVE_ENV, "1");
    } else {
        std::env::remove_var(judge_server::GATE_ACTIVE_ENV);
    }
    set_judge_unavailable(outcome.unavailable.clone());
    set_judge_notice(outcome.notice.clone());
    write_judge_report(
        home,
        outcome.active,
        outcome.notice.as_deref(),
        outcome.runtime.as_deref(),
        judge_choice,
        judge_library,
    );
}

/// Ask the managed judge to prove it can load — but only an engine this install can prove is its
/// own (#509), with the #521 liveness half.
///
/// SAGE's managed Ollama is pinned to its one loopback port (`internal/ollamad`, `DefaultPort`),
/// so "something answers" is not ownership: an isolated install would probe the HOST's engine and
/// report its answer as this install's judge. An ISOLATED install therefore still refuses a port
/// something ANSWERS on when THIS SAGE home holds no live pid record (#509). But a fresh isolated
/// install can never have a record before its first start, and nothing answering means no other
/// instance owns the port either — so that arm is reported as "not up yet", never as another
/// instance's, and the owner's `prepare_managed_judge` has already asked the node to start it
/// (#521). A NORMAL install keeps the shipped shared-service behaviour and probes the managed
/// engine. With a record, the probe follows the endpoint the node reported, else the sentinel's
/// `judge.url`, else the pinned default.
fn managed_judge_health(
    home: &Path,
    judge_model: judge_server::JudgeModel,
    ownership: ServiceOwnership,
    planned: placement::Target,
) -> judge_server::JudgeProbe {
    match ownership {
        ServiceOwnership::Foreign => {
            let reason = foreign_managed_ollama_reason(home);
            judge_debug(&reason);
            judge_server::JudgeProbe::not_run(judge_server::JudgeHealth::Unavailable(reason))
        }
        ServiceOwnership::Start => {
            // Nothing answers and no record proves ownership. The owner already asked the node to
            // start the engine in `prepare_managed_judge`; an attacher joins whatever the owner
            // started. This is "not up yet", never "owned by another instance" (#521).
            let reason = format!(
                "the managed Ollama at {} is not answering yet; Jack asked the node to start it",
                managed_judge_url(home)
            );
            judge_debug(&reason);
            judge_server::JudgeProbe::not_run(judge_server::JudgeHealth::Unavailable(reason))
        }
        ServiceOwnership::Ours => judge_server::probe_judge_placement(
            &managed_judge_url(home),
            judge_model.name(),
            planned,
            JUDGE_HEALTH_TIMEOUT,
            judge_server::JUDGE_PS_TIMEOUT,
        ),
    }
}

/// #864: why this boot must not load the managed judge at all, or `None` when it may.
///
/// The warm-up and the health probe are each a real model load, and Ollama keeps what it loaded. On
/// a host with no GPU that residency is a CPU one, and it is exactly what the operator took away
/// when they switched the gate's local half off — the switch would otherwise be honoured by the
/// write path while the model was loaded at node boot anyway (observed: `sage-memory-judge:v17b-gpu`
/// resident with `size_vram 0` on every start). The second arm is the same statement without the
/// switch: a judge the fit does not place on a GPU falls back to a stock tag that autodetects onto
/// the CPU, so warming it there is the same CPU load.
///
/// PURE, so the rule is a test rather than a claim about a host. `Some` is the denial reason: it is
/// what the normal line says, so an operator is told why nothing loaded instead of inferring it
/// from a missing line.
#[must_use]
fn judge_load_denied(
    local_judge: crate::sage::GateLocalJudge,
    planned: Target,
) -> Option<&'static str> {
    if local_judge == crate::sage::GateLocalJudge::Off {
        return Some("the local judge is off for this install (JACK_GATE_LOCAL_JUDGE=off)");
    }
    if planned == Target::Cpu {
        return Some(
            "the fit places the judge on the CPU, so loading it would not put it on a GPU",
        );
    }
    None
}

/// #864: may this boot PROBE the judge? The probe is a second load path — `probe_judge_placement`
/// asks the engine for the tag, and an engine without it loads the model to answer — so it must
/// follow the same denial as the warm-up rather than only the gate report.
///
/// PURE, so the paired rule is a test: [`judge_load_denied`] says whether loading is allowed at
/// all, and this says whether the probe may run. Both are fed the one `load_denied` value computed
/// in `reconcile_judge`, so the warm-up and the probe cannot drift apart.
#[must_use]
fn judge_probe_needed(
    report: Option<judge_server::GateReport>,
    denied: Option<&'static str>,
) -> bool {
    report == Some(judge_server::GateReport::On) && denied.is_none()
}

/// #525: what the startup path should do about warming the judge.
#[derive(Debug, Clone, PartialEq, Eq)]
enum JudgeWarmTarget {
    /// Send the background warm request to this endpoint with this tag.
    Warm { url: String, model: &'static str },
    /// No warm-up; the reason is recorded in `--debug`.
    Skip(&'static str),
}

/// #525: the PURE warm-up decision.
///
/// Warm only an engine this install has proved is its own, and only when the NODE says its memory
/// gate is ON. The request is the same `/v1/chat/completions` call SAGE will make, so it must never
/// reach another instance's engine (#509) and must never START anything (#521): a foreign engine
/// and an absent engine both skip. `Ours` on a gate-ON report is the only arm that warms — every
/// other reason a judge may be unavailable (a gate the node never built) is not a loading delay.
///
/// #864 adds one more refusal in front of all of it: a boot that must not load the judge
/// ([`judge_load_denied`]) skips even an engine of its own.
fn judge_warm_target(
    report: Option<judge_server::GateReport>,
    ownership: ServiceOwnership,
    model: judge_server::JudgeModel,
    url: String,
    denied: Option<&'static str>,
) -> JudgeWarmTarget {
    if report != Some(judge_server::GateReport::On) {
        return JudgeWarmTarget::Skip("the node does not report its memory gate ON");
    }
    if let Some(reason) = denied {
        return JudgeWarmTarget::Skip(reason);
    }
    match ownership {
        ServiceOwnership::Ours => JudgeWarmTarget::Warm {
            url,
            model: model.name(),
        },
        ServiceOwnership::Foreign => JudgeWarmTarget::Skip(
            "the managed Ollama is owned by another instance (#509); it is not ours to warm",
        ),
        ServiceOwnership::Start => JudgeWarmTarget::Skip(
            "no managed Ollama is answering yet, and this run did not start one",
        ),
    }
}

/// #525: send ONE background judge warm-up per process, then keep the judge resident (#798).
///
/// The thread is never joined, so session start does not wait for the model to load. The outcome
/// is a NORMAL line (`judge_warm_line`): `judge warmed in <ms>` on success, "still loading" on the
/// warm-up's own deadline, or "warm-up failed" for any other error. A warm failure never fails the
/// session. The process-wide latch keeps a second caller from issuing a second request.
///
/// #798: the warm-up alone only covers the START of a session. `OLLAMA_KEEP_ALIVE` (30m) unloads
/// the judge afterwards, and the first caller past that point is SAGE's own judged write with its
/// 30 s deadline — far too short for the ~62 s cold load, so the write is HELD. So a successful
/// warm-up now hands off to a resident keeper that re-pings inside the keep window. It is started
/// only on `Warmed`: an engine that never loaded the judge has nothing to keep, and a keeper firing
/// into a broken engine would only repeat its notice.
fn start_judge_warm(url: String, model: &'static str) {
    if JUDGE_WARM_STARTED.swap(true, Ordering::AcqRel) {
        judge_debug("a judge warm-up is already in flight in this process; not sending another");
        return;
    }
    judge_debug(&format!(
        "warming the managed judge {model} at {url} in the background (#525); session start does \
         not wait for it"
    ));
    std::thread::spawn(move || {
        let outcome = judge_server::warm_judge(&url, model, judge_server::JUDGE_WARM_TIMEOUT);
        judge_line(judge_server::judge_warm_line(model, &outcome));
        // #798: keep what we just loaded. The keeper stops when the process is tearing down, so a
        // held session does not leave a pinger behind it.
        if matches!(outcome, judge_server::JudgeWarm::Warmed(_)) {
            judge_debug(&format!(
                "keeping the managed judge {model} resident every {} s (#798), inside the {} \
                 keep-alive, so no judged write meets a cold load",
                judge_server::JUDGE_KEEP_RESIDENT_INTERVAL.as_secs(),
                judge_server::OLLAMA_KEEP_ALIVE
            ));
            judge_server::keep_judge_resident(
                &url,
                model,
                judge_server::JUDGE_KEEP_RESIDENT_INTERVAL,
                || FATAL_SIGNAL.load(Ordering::SeqCst) != 0,
            );
        }
    });
}

/// Merge the node's gate verdict into the sentinel so a later `--debug`/attacher reads the same
/// witness (the NODE's report, not the env Jack supplied). Best effort: the node is up either way.
///
/// `runtime` is the full provisioning/health outcome, kept even when the report is ON, so a
/// silent 403 on install/start (#447) or an unloadable judge (#448) cannot disappear behind a
/// later green read. `None` is the healthy `prepare ok`.
///
/// `judge_library` is the runner library the node was ACTUALLY launched with — the plan's pin, or,
/// on a fresh install, the re-probed one (`JudgeSetup::library`) — so the record names the real
/// placement instead of an assumed CPU pin (#526).
fn write_judge_report(
    home: &Path,
    enabled: bool,
    notice: Option<&str>,
    runtime: Option<&str>,
    judge_choice: &judge_server::JudgeModelChoice,
    judge_library: Option<&str>,
) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let mut object = into_object(v);
    let record = judge_report_record(
        enabled,
        notice,
        runtime,
        judge_choice,
        judge_library,
        &managed_judge_url(home),
    );
    object.insert(JUDGE_KEY.into(), record);
    let _ = write_sentinel_json(home, &serde_json::Value::Object(object));
}

/// The sentinel's `judge` record (#436 S3, #505, #526). Pure so the placement fields are a unit
/// test rather than a claim about the host.
///
/// `model` is the tag the node was actually booted with and `reason` is the fit's own story, so a
/// later reader sees the derived GPU tag or the stock fallback plus WHY. `device`/`placement` name
/// the runner the placement actually applied:
///
/// * `Some("cpu")` — the fit's CPU fallback: `device: "cpu"` and the pin really is on the node;
/// * `Some(<a GPU runner>)` — a GPU pin such as `cuda_v12`: `device: "gpu"`;
/// * `None` — Jack pinned nothing (an unprobeable inventory), so the engine's own GPU-first
///   autodetect is authoritative and `device: "autodetect"`, never a fabricated CPU claim.
fn judge_report_record(
    enabled: bool,
    notice: Option<&str>,
    runtime: Option<&str>,
    judge_choice: &judge_server::JudgeModelChoice,
    judge_library: Option<&str>,
    url: &str,
) -> serde_json::Value {
    let mut record = serde_json::json!({
        "mode": "managed-ollama",
        // #505: the tag the node was ACTUALLY booted with, so an attacher's health probe asks for
        // the model being served and a later reader never sees a hardcoded stock tag.
        "model": judge_choice.name(),
        "enabled": enabled,
    });
    if let Some(map) = record.as_object_mut() {
        // #526: the placement the node is ACTUALLY running and the fit's reason for it. Only a
        // running gate has a placement; with no judge the fields are absent rather than a stale
        // claim.
        if enabled {
            map.insert(
                "device".into(),
                serde_json::json!(judge_device_class(judge_library)),
            );
            map.insert(
                "placement".into(),
                serde_json::json!(judge_record_placement(judge_library)),
            );
            map.insert("reason".into(), serde_json::json!(judge_choice.reason));
            // #509: the endpoint the owner measured, so an attacher probes the same engine instead
            // of falling back to a Jack-side constant that another instance may be serving.
            map.insert("url".into(), serde_json::json!(url));
        }
        if let Some(note) = notice {
            map.insert("report".into(), serde_json::json!(note));
        }
        map.insert(
            "runtime".into(),
            serde_json::json!(runtime.unwrap_or("prepare ok")),
        );
    }
    record
}

/// The sentinel's `device` class (#526): what the runner library the node carries actually says.
fn judge_device_class(judge_library: Option<&str>) -> &'static str {
    match judge_library {
        Some(judge_server::OLLAMA_CPU_LIBRARY) => "cpu",
        Some(_) => "gpu",
        None => JUDGE_AUTODETECT,
    }
}

/// The sentinel's `placement` sentence (#526): the runner pin the SAGE node actually carries, or
/// the engine's own autodetect when Jack pinned none.
fn judge_record_placement(judge_library: Option<&str>) -> String {
    match judge_library {
        Some(library) => format!(
            "{}={library} on the SAGE node; inherited by the managed Ollama",
            judge_server::OLLAMA_LLM_LIBRARY_ENV
        ),
        None => format!(
            "{} unset on the SAGE node; the engine's own GPU-first autodetect decides",
            judge_server::OLLAMA_LLM_LIBRARY_ENV
        ),
    }
}

/// The sentinel key recording the reranker this node serves (#436).
const RERANK_KEY: &str = "rerank";

/// The node's own stderr, captured at spawn so SAGE's fallback warning is observable (#451).
///
/// SAGE's `serve` logger writes to stderr only (`cmd/sage-gui/node.go`,
/// `zerolog.ConsoleWriter{Out: os.Stderr}`); Jack used to discard it with `Stdio::null()`. A file
/// redirect keeps the daemon off our pipes (the #404 contract) while retaining the ONE signal that
/// names a rerank fallback at the control-flow position where SAGE takes it.
pub(crate) const NODE_LOG: &str = "sage-gui.log";

/// SAGE's own words when a hybrid recall's reranker failed and the store kept RRF order
/// (`cmd/sage-gui/rerank_fallback_log.go`, v11.25.1). The logger is rate-limited to one line per
/// minute, so this is a POSITIVE fallback witness: its absence is not proof a rerank completed.
const RERANK_FALLBACK_LOG_MARKER: &str = "hybrid recall reranker failed; results kept RRF order";

/// The node variable that caps how many fused candidates one rerank call scores (#451,
/// `internal/embedding/reranker.go` `SAGE_RERANK_MAX_CANDIDATES`, v11.25.1).
const RERANK_MAX_CANDIDATES_ENV: &str = "SAGE_RERANK_MAX_CANDIDATES";

/// The pool a CPU-class device can score inside SAGE's default 2000 ms budget (#451).
///
/// Measured on the fleet host AGX Orin CPU tier: 10 documents p50 779 ms / p95 783 ms (synthetic) and
/// p50 1443 ms / p95 1446 ms (record-like ~110-token documents); 20 documents already exceeded
/// 2000 ms. See `docs/provenance/sage/451-rerank-pool.md`.
const RERANK_MAX_CANDIDATES_CPU: u32 = 10;

/// The pool a GPU-accelerated reranker may score (#451): the full ask Jack can send, 20 (`top_k`)
/// × 2 (SAGE's default oversample). SAGE's own managed sidecar starts CPU-only today
/// (`internal/rerankd/rerankd.go` `Start` argv carries no `-ngl`), so this arm applies only when
/// the recorded device tier is a GPU and the operator's sidecar offloads.
const RERANK_MAX_CANDIDATES_GPU: u32 = 40;

/// The **node** variable Jack's outcome-ranking switch drives at spawn (#695).
///
/// The node parses this itself, trimmed and case-insensitively, and accepts `on`/`true`/`1`/`yes`
/// (`api/rest/memory_outcome.go` `outcomeRankingEnabled`, v11.25.12); anything else — including
/// unset — is off. Jack sends the canonical `1`, so the two spellings never have to agree beyond
/// that one value.
const NODE_OUTCOME_RANKING_ENV: &str = "SAGE_RECALL_OUTCOME_RANKING";

// The switch ITSELF (name + parse) lives in `jack_sage::outcome`, not here: `jack-sage` also
// decides whether to SEND the reports that feed the ranking, so a second copy of the name in this
// file could drift from the one the sender reads — the failure mode where a run reports the switch
// off while reports are being sent. Imported, never redefined (#695).

/// The **node** variable Jack passes the judge-unavailable retry interval through on (#840).
///
/// The node parses it itself into a Go duration (`cmd/sage-gui/write_gate.go`
/// `gateRetryUnavailableFromEnv`, v11.26.1): trimmed, `time.ParseDuration`, and any parse error or
/// non-positive value is WARNED and treated as off. Jack validates BEFORE forwarding, so the node's
/// warning stays reserved for a genuine operator typo rather than for a value Jack could already
/// see was not a duration — and so a malformed value behaves identically whether or not a node is
/// ever started. OFF is the default; the issue is explicit that it is not enabled yet (#831: the
/// local judge rejected 30/31 lasting memories, so nothing is refused on its word alone).
const NODE_GATE_RETRY_UNAVAILABLE_ENV: &str = "SAGE_MEMORY_GATE_RETRY_UNAVAILABLE";

/// Go duration units, LONGEST FIRST so `ms` is not read as `m` followed by a stray `s`.
///
/// Only the units are enumerated, not the grammar's full breadth: a value Jack forwards has to be
/// one `time.ParseDuration` accepts, and a partial validator that accepted more than the node does
/// would only move the rejection later, after the child already exists.
const GO_DURATION_UNITS: [&str; 8] = ["ns", "us", "µs", "μs", "ms", "s", "m", "h"];

/// A positive Go duration, or `None` for anything the node would treat as off.
///
/// `None` covers unset, empty, unparseable and non-positive — the four shapes
/// `gateRetryUnavailableFromEnv` folds to zero. **Zero is a `None` here on purpose**: Go parses
/// `0s` happily and then discards it, so forwarding it would be indistinguishable from forwarding
/// nothing. A value that IS forwarded is returned trimmed and otherwise untouched, so the operator's
/// own spelling reaches the node.
fn parse_retry_interval(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    let mut rest = raw;
    let mut any_positive = false;
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number = &rest[..digits];
        rest = &rest[digits..];
        let mut fraction = "";
        if let Some(after_point) = rest.strip_prefix('.') {
            let n = after_point.bytes().take_while(u8::is_ascii_digit).count();
            // `time.ParseDuration` accepts `.5h` but not a lone `.`.
            if n == 0 {
                return None;
            }
            fraction = &after_point[..n];
            rest = &after_point[n..];
        } else if digits == 0 {
            return None;
        }
        // A number must be followed by a unit, or it holds digits that belong to nothing (`15`,
        // `5s5`). Checked before the unit search because `starts_with("")` is vacuously true.
        if rest.is_empty() {
            return None;
        }
        // A unit must follow, longest-match first, or the digits belong to nothing.
        let unit = GO_DURATION_UNITS
            .iter()
            .copied()
            .find(|unit| rest.starts_with(unit))?;
        rest = &rest[unit.len()..];
        // Positive only when some digit is not zero: `0s` and `0.0m` are both Go-legal and both
        // mean off, which is exactly why they are not forwarded.
        if number
            .bytes()
            .chain(fraction.bytes())
            .any(|byte| byte != b'0')
        {
            any_positive = true;
        }
    }
    any_positive.then(|| raw.to_string())
}

/// Carry the judge-unavailable retry interval to the node (#840).
///
/// Same two arms, and the same reason for them, as [`apply_outcome_ranking_env`]: with no interval
/// the variable is REMOVED, so an inherited launcher value cannot re-judge held memories while every
/// surface reports the switch off. With an interval the operator's value is passed through.
fn apply_gate_retry_env(cmd: &mut Command, interval: Option<&str>) {
    match parse_retry_interval(interval) {
        Some(value) => cmd.env(NODE_GATE_RETRY_UNAVAILABLE_ENV, value),
        None => cmd.env_remove(NODE_GATE_RETRY_UNAVAILABLE_ENV),
    };
}

/// Carry the outcome-ranking decision to the node (#695).
///
/// `enabled` is a parameter rather than a process-env read, for the same reason
/// [`apply_judge_env`]'s is: both arms become a unit test instead of a race under the parallel
/// harness.
///
/// **With the switch OFF the variable is REMOVED, not left absent.** The node inherits the
/// launcher's environment, so an inherited `SAGE_RECALL_OUTCOME_RANKING=1` would reorder results
/// behind Jack's back while every surface still reported the switch off — the #436 S3 shape. The
/// removal is what makes "off" true regardless of how Jack was launched; on an ordinary launch
/// with nothing set it leaves the child's environment exactly as it was.
fn apply_outcome_ranking_env(cmd: &mut Command, enabled: bool) {
    if enabled {
        cmd.env(NODE_OUTCOME_RANKING_ENV, "1");
    } else {
        cmd.env_remove(NODE_OUTCOME_RANKING_ENV);
    }
}

/// How long the post-start reconciliation may spend on ONE node request. The node is already up;
/// a health read that cannot answer in this window is reported unverified rather than stalling the
/// session behind a wedged listener.
const RERANK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the evidence check waits for the sidecar to append the terminal line of a call that
/// already happened. The recall itself has returned, so this is only a flush race — never a way to
/// re-wait the rerank. A miss is reported, not retried.
const RERANK_WITNESS_WAIT: Duration = Duration::from_millis(500);

/// Ask the node to ensure SAGE's managed reranker is up (#436 S1).
///
/// Flow is the node's own guided setup (`web/reranker_setup_handler.go`):
/// `GET …/setup/status`; if the sidecar is not running, install the pinned engine when it is
/// missing and the platform has a pinned asset, download the pinned GGUF when it is missing, then
/// `POST …/setup/start`. `start` ADOPTS a healthy sidecar already on 8082 (the operator's node may
/// own it), so this is safe on a shared device and never double-spawns. It also persists
/// `reranker_managed=1`, which is what makes SAGE start the sidecar at each later boot.
///
/// A failure is NOT fatal: recall keeps RRF ordering, and the reason is printed, recorded in the
/// sentinel, and shown on the pre-screen notice.
///
/// #448: `allow_downloads` gates ONLY the two long first-time streams (`install-engine`, up to 15
/// minutes; `download`, up to an hour). With no semantic embedding tier the install/download step
/// is skipped and named, because nothing will ever ask that sidecar to rerank — but the status
/// read, the adoption of an already-running sidecar and the report all still happen, because they
/// describe what the node is actually serving.
fn ensure_managed_rerank(home: &Path, addr: &str, allow_downloads: bool) {
    let log_path = home.join(SIDECAR_LOG);
    let mut setup = match read_rerank_setup(addr) {
        Ok(setup) => setup,
        Err(reason) => {
            report_rerank_failure(home, &log_path, &reason);
            return;
        }
    };
    if !setup.available {
        report_rerank_failure(
            home,
            &log_path,
            "the node does not expose the managed reranker (rerankd is nil on this build)",
        );
        return;
    }
    // #536 (supersedes the #509 isolation gate for this service): `running` is the node's own probe
    // of the DEVICE-WIDE loopback port, so it answers true for a sidecar another instance started
    // in EVERY install mode — the ordinary `~/.jack/sage` install included. SAGE's `rerankd` writes
    // `<SAGE_HOME>/rerankd.pid` only for a sidecar it SPAWNED, so no live record here means the
    // process on 8082 is not this install's. Refuse it loudly and keep RRF — never call `start`
    // (which would ADOPT the foreign sidecar and persist `reranker_managed=1` against another
    // instance's service), and never probe it with `/v1/rerank`.
    if matches!(
        managed_rerank_ownership(home, setup.running),
        ServiceOwnership::Foreign
    ) {
        report_rerank_failure(
            home,
            &log_path,
            &foreign_managed_rerank_reason(home, &setup.base_url()),
        );
        return;
    }
    // The node's `running` field is its own REAL rerank probe of loopback 8082, not a pid. When it
    // is false, install/download if needed and start. When it is true but `managed` is false, the
    // sidecar will NOT survive the next boot, so start once: the route ADOPTS the live process and
    // only persists `reranker_managed=1` (it does not restart it).
    let needs_start = !setup.running || !setup.managed;
    if needs_start {
        if !setup.running && !setup.engine_installed {
            if !setup.install_supported {
                report_rerank_failure(
                    home,
                    &log_path,
                    "SAGE's pinned reranker engine is not installed and this platform has no \
                     pinned asset",
                );
                return;
            }
            if !allow_downloads {
                report_rerank_failure(
                    home,
                    &log_path,
                    "SAGE's pinned reranker engine is not installed and there is no semantic \
                     embedding tier to rerank — the first-time install is skipped this run",
                );
                return;
            }
            if let Err(reason) = post_rerank_setup(addr, "install-engine", INSTALL_ENGINE_TIMEOUT) {
                report_rerank_failure(home, &log_path, &format!("install-engine: {reason}"));
                return;
            }
        }
        if !setup.running && !setup.model_ready {
            if !allow_downloads {
                report_rerank_failure(
                    home,
                    &log_path,
                    "SAGE's reranker model is not downloaded and there is no semantic embedding \
                     tier to rerank — the first-time download is skipped this run",
                );
                return;
            }
            if let Err(reason) = post_rerank_setup(addr, "download", DOWNLOAD_TIMEOUT) {
                report_rerank_failure(home, &log_path, &format!("download: {reason}"));
                return;
            }
        }
        // #505: this is the MANAGED/CPU path only. Jack's own GPU server is started before the
        // node ([`start_planned_rerank`]) and reconciled through the node-operator settings route,
        // so it never reaches `setup/start` (which would persist `reranker_managed=1` and displace
        // it). On a fresh node the env triple therefore wins with no HTTP write at all.
        if let Err(reason) = post_rerank_setup(addr, "start", RERANK_START_TIMEOUT) {
            report_rerank_failure(home, &log_path, &format!("start: {reason}"));
            return;
        }
        setup = match read_rerank_setup(addr) {
            Ok(setup) if setup.running => setup,
            Ok(_) => {
                report_rerank_failure(
                    home,
                    &log_path,
                    "the node accepted start but its probe still reports the sidecar down",
                );
                return;
            }
            Err(reason) => {
                report_rerank_failure(home, &log_path, &reason);
                return;
            }
        };
        // #536: `start` ADOPTS a healthy sidecar already on the port instead of spawning one. One
        // from another instance answering the race wrote no record under THIS install's SAGE data
        // root; refuse it rather than bank the foreign answer as this node's tier. `running` was
        // required true just above, so an answer with no record is foreign in every install mode.
        if matches!(
            managed_rerank_ownership(home, true),
            ServiceOwnership::Foreign
        ) {
            report_rerank_failure(
                home,
                &log_path,
                &foreign_managed_rerank_reason(home, &setup.base_url()),
            );
            return;
        }
    }
    // The node's probe says something answers. Jack's own probe is the load-bearing evidence: the
    // two-document ranking check says it is THIS service, and the ten-document call is the shape a
    // real hybrid recall sends, measured against SAGE's rerank budget.
    let probe = HttpRerankProbe;
    let url = setup.base_url();
    let model = setup.model_name();
    let probe_started = Instant::now();
    if let Err(reason) = probe.rerank(&url, &model) {
        report_rerank_failure(
            home,
            &log_path,
            &format!("the sidecar at {url} did not answer Jack's rerank probe: {reason}"),
        );
        return;
    }
    let cold_ms = probe_started.elapsed().as_millis();
    // The readiness pair above is the discarded warm-up; this ten-document call is the steady shape
    // and the ONLY number presented as the budget check (#505).
    let steady_started = Instant::now();
    let steady = probe.rerank_many(&url, &model);
    let steady_ms = steady_started.elapsed().as_millis();
    let budget = rerank_budget_ms();
    let steady_line = match steady {
        Ok(_) => jack_sage::rerank_server::warm_budget_line(steady_ms, budget),
        Err(reason) => format!("warm 10-doc probe failed ({reason})"),
    };
    let line = format!(
        "jack: managed reranker at {url} (model {model}) — cold readiness {cold_ms} ms, \
         {steady_line}; sidecar log {}",
        log_path.display()
    );
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(None);
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": "managed",
            "url": url,
            "model": model,
            "managed": setup.managed,
            "running": true,
            "report": line,
            "log": log_path.display().to_string(),
        }),
    );
    record_node_rerank(home, addr, "managed");
}

/// How long the off save's read-back may take to converge, and the poll granularity.
///
/// SAGE applies the saved preference and stops its managed sidecar as part of the save, so the
/// EFFECTIVE surface can lag by a beat. The verdict is a bounded poll, never one read.
const RERANK_DISABLE_VERIFY: Duration = Duration::from_secs(5);
const RERANK_DISABLE_POLL: Duration = Duration::from_millis(200);

/// How many extra attempts a node-operator save gets after a TRANSPORT failure, and the pause
/// between them (#857). A refusal is never retried; only a failure to complete the round-trip is.
const RERANK_SAVE_ATTEMPTS: u32 = 2;
const RERANK_SAVE_BACKOFF: Duration = Duration::from_millis(300);

/// Poll the node's EFFECTIVE reranker settings until they report the reranker off, bounded by
/// [`RERANK_DISABLE_VERIFY`]. Returns whether a read confirmed it, and the last miss for the log.
fn wait_rerank_disabled(addr: &str) -> (bool, Option<String>) {
    let deadline = Instant::now() + RERANK_DISABLE_VERIFY;
    loop {
        let last = match read_rerank_settings(addr) {
            Ok(settings) if !settings.enabled => return (true, None),
            Ok(_) => "the node still reports the reranker enabled".to_string(),
            Err(reason) => reason,
        };
        if Instant::now() >= deadline {
            return (false, Some(last));
        }
        std::thread::sleep(RERANK_DISABLE_POLL);
    }
}

/// Post one node-operator settings save, retrying a TRANSPORT failure a bounded number of times
/// (#857).
///
/// A refusal is an answer and is returned at once — the node said something, and re-asking will
/// repeat it. A transport failure is not an answer, and the observed one was intermittent: the node
/// closes the connection mid-answer while it is still coming up, and the very next attempt lands.
/// Without the retry one hiccup at start decided the whole session, and for a REMOTE reranker that
/// means off for the run and a stale preference standing at the next boot — the opposite of the
/// operator's explicit choice. The bound is small and fixed so a genuinely wedged node still fails
/// inside the caller's budget.
fn post_settings_retrying(
    addr: &str,
    key: &Path,
    enabled: bool,
    endpoint: Option<(&str, &str)>,
    kind: RerankKind,
) -> Result<(u16, String), String> {
    let mut last = String::new();
    for attempt in 0..=RERANK_SAVE_ATTEMPTS {
        match post_reranker_settings(addr, key, enabled, endpoint, kind, RERANK_PROBE_TIMEOUT) {
            Ok(answer) => return Ok(answer),
            Err(reason) => {
                last = reason;
                if attempt < RERANK_SAVE_ATTEMPTS {
                    jack_provider::debug::log(&format!(
                        "jack-rerank: the node-operator save failed on attempt {} ({last}); \
                         retrying",
                        attempt + 1
                    ));
                    std::thread::sleep(RERANK_SAVE_BACKOFF);
                }
            }
        }
    }
    Err(format!(
        "{last} (after {} attempts)",
        RERANK_SAVE_ATTEMPTS + 1
    ))
}

/// Make the node's reranker configuration say OFF, and prove it (#536).
///
/// The SAVED preference lives in the node's database and SAGE re-applies it at boot (`reranker
/// applied from saved preferences enabled=true … managed reranker sidecar ready`), so the env
/// alone cannot turn reranking off. The off save is therefore posted **unconditionally**, as the
/// node-operator identity, to the node's own settings route — never a raw DB edit:
///
/// * never gated on the current effective/setup read. With `SAGE_RERANK_ENABLED=0` in force the
///   effective surface can ALREADY read "off" while the saved preference is still enabled, which
///   is exactly the state that resurrects the shared CPU sidecar at the next boot;
/// * never skipped because a FOREIGN sidecar answers 8082. The write is to THIS node's settings,
///   not a signal to another instance's process; adoption/probing is still ownership-gated, but
///   the clear is not.
///
/// After the save the node's own effective report is polled (bounded) until it says disabled; a
/// save that is refused, or a report that never converges, is loud. The verdict is the node's
/// report, never the fact that Jack posted, and `verified` requires BOTH: a masked "off" read after
/// a refused save is not evidence the preference was cleared.
///
/// This sends NO `setup/start` and NO `/v1/rerank`: disabling a reranker must not touch one.
fn disable_rerank(home: &Path, addr: &str, reason: &str) {
    let key = node_operator_key_path(home);
    let mut problem: Option<String> = None;
    let mut posted = false;
    if !key.is_file() {
        problem = Some(format!(
            "the node's operator key is absent at {} — refusing to fake the identity the route \
             requires, so the node's saved preference may survive",
            key.display()
        ));
    } else {
        match post_settings_retrying(addr, &key, false, None, RerankKind::LlamaCpp) {
            Ok((status, _)) if (200..300).contains(&status) => posted = true,
            Ok((status, body)) => {
                problem = Some(format!(
                    "the node-operator off save was refused (HTTP {status}{})",
                    if body.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", body.trim())
                    }
                ));
            }
            Err(reason) => {
                problem = Some(format!(
                    "the node-operator off save could not be sent ({reason})"
                ));
            }
        }
    }
    let (read_disabled, read_reason) = if posted {
        wait_rerank_disabled(addr)
    } else {
        (false, None)
    };
    let verified = posted && read_disabled;
    if posted && !read_disabled {
        problem = Some(format!(
            "the node accepted the off save but its effective settings did not report the \
             reranker disabled within {RERANK_DISABLE_VERIFY:?}{}",
            read_reason
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default()
        ));
    }
    let line = match &problem {
        Some(problem) => format!(
            "jack: reranking is off ({reason}) — no reranker is adopted or called, but the node's \
             saved preference could not be cleared: {problem}"
        ),
        None if verified => format!(
            "jack: reranking is off ({reason}) — no reranker is adopted or called; recall keeps \
             RRF ordering, and the node reports no reranker"
        ),
        None => format!(
            "jack: reranking is off ({reason}) — no reranker is adopted or called; recall keeps \
             RRF ordering"
        ),
    };
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(problem.as_deref().map(|problem| {
        format!(
            "Jack: reranking is off but the node's saved reranker preference could not be \
             cleared ({problem}); no reranker is called"
        )
    }));
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": "off",
            "reason": reason,
            "verified": verified,
            "report": line,
        }),
    );
}

/// Spawn Jack's own GPU reranker when (and only when) the fit granted it a device and the install
/// record names a launchable engine.
///
/// A CPU/`Unverified` placement starts nothing: #536 removes the implicit managed-CPU fallback, so
/// the caller leaves reranking off unless the operator explicitly opted in. A GPU plan whose first
/// engine cannot even be spawned returns `None`, and the caller turns reranking off rather than
/// falling back to SAGE's CPU sidecar.
///
/// This only SPAWNS. Readiness, the warm budget probe, and the engine walk are [`finish_planned_rerank`]
/// in a background thread: the measured cold CUDA answer was 33,979 ms, and a slow cold start must
/// not stall a turn (#505 gap 3).
fn start_planned_rerank(
    home: &Path,
    plan: &PlacementPlan,
    location: Result<RerankLocation, String>,
) -> Option<PlannedRerank> {
    let target = plan.target(ModelKind::Rerank);
    let log = home.join(JACK_SIDECAR_LOG);
    match (target, location) {
        (Target::Gpu, Ok(location)) => {
            // #505 defect 2: prefer Ollama's bundled engine with its CUDA backend when the fit
            // placed the reranker on a CUDA device; the record's CUDA prebuilt is the FRESH-home
            // answer, the record's Vulkan engine the last GPU fallback. The operator's
            // OLLAMA_LLM_LIBRARY override wins inside `engine_candidates`.
            let location = location.with_ollama_dir(home);
            let cuda_variant = plan.rerank_cuda_library();
            let override_library = plan.runner_library();
            if let Some(variant) = cuda_variant {
                jack_provider::debug::log(&format!(
                    "jack-rerank: CUDA device placed the reranker; engine preference {} -> \
                     record cuda -> Vulkan -> CPU (override {})",
                    variant,
                    override_library.unwrap_or("none")
                ));
            }
            match WarmingRerank::spawn_first(
                &location,
                EmbedTier::Gpu,
                cuda_variant,
                override_library,
                &log,
            ) {
                Ok(warming) => {
                    let launched = warming.engine();
                    let port = warming.port();
                    let budget_ms = rerank_budget_ms();
                    let budget = Duration::from_millis(budget_ms.min(u128::from(u64::MAX)) as u64);
                    match warming.try_finish_within(&HttpRerankProbe, budget, READY_GRACE, |note| {
                        jack_provider::debug::log(&format!("jack-rerank: {note}"));
                    }) {
                        TryFinish::Ready(Ok(server)) => {
                            jack_provider::debug::log(&format!(
                                "jack-rerank: engine {launched} on dynamic port {port} answered \
                                 within the {READY_GRACE:?} session grace ({})",
                                server.report()
                            ));
                            Some(PlannedRerank::Ready(server))
                        }
                        TryFinish::Ready(Err(reason)) => {
                            report_jack_rerank_failure(
                                home,
                                &format!("the GPU reranker did not become ready: {reason}"),
                            );
                            None
                        }
                        TryFinish::Warming(warming) => {
                            rerank_line(format!(
                                "jack: GPU reranker [engine {launched}] is still loading on port \
                                 {port} after {READY_GRACE:?} — session start is not blocked; \
                                 readiness and the warm budget probe continue in the background \
                                 (log {})",
                                warming.log().display()
                            ));
                            Some(PlannedRerank::Warming(warming))
                        }
                    }
                }
                Err(reason) => {
                    report_jack_rerank_failure(
                        home,
                        &format!("the GPU reranker could not be launched: {reason}"),
                    );
                    None
                }
            }
        }
        (Target::Gpu, Err(reason)) => {
            report_jack_rerank_failure(home, &reason);
            None
        }
        (Target::Cpu | Target::Unverified, location) => {
            // #536: no CPU server and no implicit managed-sidecar fallback. Say it when a GPU
            // engine EXISTS (an operator with a launchable reranker will wonder why it is idle);
            // an install without the record gets a debug line only.
            let reason = plan
                .placement(ModelKind::Rerank)
                .map(|p| p.reason.clone())
                .unwrap_or_else(|| "the plan did not place the reranker".to_string());
            if location.is_ok() {
                rerank_line(format!(
                    "jack: Jack's GPU reranker was not started ({reason}) — no CPU reranker is \
                     selected; recall keeps RRF ordering"
                ));
            }
            jack_provider::debug::log(&format!(
                "jack-rerank: GPU reranker not started: effective={} — {reason}",
                target.as_str()
            ));
            None
        }
    }
}

/// Finish a Jack-owned reranker start OFF the session's critical path (#505 gap 3).
///
/// Runs in a background thread spawned after the node is up and its sentinel is written. It waits
/// for the engine's first real answer, measures the warm ten-document probe, walks the installed
/// engines while that probe exceeds `SAGE_RERANK_TIMEOUT_MS`, then points the node at the winning
/// endpoint. The common path changes nothing in the node: the env triple already names the first
/// engine, and a fresh-node confirmation is a read. Only when a LATER engine replaced a rejected
/// first one does this path need the node-operator save (the supported hot-swap). If no engine
/// meets the budget, every child is stopped and reranking is turned OFF (#536: never the CPU
/// sidecar, and any stored managed preference is cleared so a later boot does not resurrect it).
fn finish_planned_rerank(home: PathBuf, addr: String, warming: WarmingRerank, budget_ms: u128) {
    let budget = Duration::from_millis(budget_ms.min(u128::from(u64::MAX)) as u64);
    let probe = HttpRerankProbe;
    let outcome = warming.finish_best(&probe, STARTUP_TIMEOUT, budget, |note| {
        jack_provider::debug::log(&format!("jack-rerank: {note}"));
    });
    // A teardown that began while the engine was loading must not write a sentinel for a node that
    // is already being stopped.
    if !ATTACHED.load(Ordering::SeqCst) {
        if let Ok(server) = outcome {
            let _ = server.stop();
        }
        return;
    }
    match outcome {
        Ok(server) => finish_accepted_rerank(&home, &addr, server, budget_ms),
        Err(reason) => {
            report_jack_rerank_failure(&home, &reason);
            disable_rerank(
                &home,
                &addr,
                "the GPU reranker did not serve within SAGE's budget",
            );
        }
    }
}

/// Point the node at the accepted engine and record it. The node's own effective configuration is
/// still the witness; a Fallback stops the server and turns reranking OFF (#536).
fn finish_accepted_rerank(home: &Path, addr: &str, mut server: LocalRerankServer, budget_ms: u128) {
    let target = RerankTarget::from_server(&server);
    let verdict = reconcile_jack_rerank(home, addr, &target);
    // A 2 GB card can hold the managed sidecar and Jack's server together only transiently; if
    // Jack's child OOMed during the node boot, its endpoint is dead NOW. Treat that as a fallback
    // rather than recording a server the node cannot reach.
    let exited = server.exited();
    if let Some(status) = exited.as_ref() {
        report_jack_reconcile(
            home,
            &format!("Jack's reranker exited during the node boot ({status})"),
        );
    }
    match verdict {
        JackRerankVerdict::Confirmed | JackRerankVerdict::Unverified if exited.is_none() => {
            record_jack_rerank(home, &server, verdict == JackRerankVerdict::Confirmed);
            let rejected = if server.rejected().is_empty() {
                String::new()
            } else {
                format!("; rejected {}", server.rejected().join("; "))
            };
            let line = format!(
                "jack: GPU reranker (model {}) on dynamic port {} [engine {}, tier {}] — {}; \
                 {}{}; log {}",
                server.model(),
                server.port(),
                server.engine(),
                server.tier(),
                server.report(),
                jack_sage::rerank_server::warm_budget_line(server.warm().as_millis(), budget_ms),
                rejected,
                server.log().display()
            );
            rerank_line(line.clone());
            jack_provider::debug::log(&format!("jack-rerank: {line}"));
            if let Ok(mut slot) = RERANK_LOCAL.lock() {
                *slot = Some(server);
            }
        }
        _ => {
            let _ = server.stop();
            if ATTACHED.load(Ordering::SeqCst) {
                disable_rerank(home, addr, "the node did not confirm Jack's GPU endpoint");
            }
        }
    }
}

/// Report Jack's GPU reranker as not serving. Reranking is now OFF (#536): a failed GPU start must
/// never fall through to SAGE's managed CPU sidecar, so every arm of [`start_planned_rerank`]
/// funnels here and [`disable_rerank`] clears any stored managed preference.
fn report_jack_rerank_failure(home: &Path, reason: &str) {
    let line = format!(
        "jack: Jack's GPU reranker is not serving — reranking is off; recall keeps RRF ordering: \
         {reason} (sidecar log {})",
        home.join(JACK_SIDECAR_LOG).display()
    );
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(Some(format!(
        "Jack: the GPU reranker did not start — reranking is off, recall keeps RRF ordering ({reason})"
    )));
}

/// The operator's reranker switch (#536). SAGE's own variable name — the operator already sets
/// it — is also the name Jack writes into the node. Jack reads it from ITS OWN environment: a
/// launch that says `SAGE_RERANK_ENABLED=0` must actually mean no reranker.
const RERANK_ENABLED_ENV: &str = "SAGE_RERANK_ENABLED";

/// An explicit `SAGE_RERANK_ENABLED` value from Jack's environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RerankSwitch {
    /// Explicitly off: `0`, `off`, `false` or `no`, case-insensitive and trimmed.
    Off,
    /// Explicitly on: any other non-empty value. This is the managed-CPU opt-in (#536).
    On,
    /// Unset or empty: no operator ask; the GPU-or-nothing default applies.
    Absent,
}

/// The switch as stated in Jack's own environment.
fn rerank_switch_from_env() -> RerankSwitch {
    parse_rerank_switch(std::env::var(RERANK_ENABLED_ENV).ok().as_deref())
}

/// The pure half of [`rerank_switch_from_env`], so the precedence is a unit test rather than an
/// assumption about the host's environment. Unset and empty are NOT an ask (the #448 rule).
fn parse_rerank_switch(raw: Option<&str>) -> RerankSwitch {
    let Some(raw) = raw else {
        return RerankSwitch::Absent;
    };
    let value = raw.trim();
    if value.is_empty() {
        return RerankSwitch::Absent;
    }
    match value.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => RerankSwitch::Off,
        _ => RerankSwitch::On,
    }
}

/// What reranking this run may do (#536).
///
/// Precedence, highest first:
///
/// 1. **An explicit `SAGE_RERANK_ENABLED=0`** (the operator's environment, or Jack's own
///    [`apply_rerank_env`] write when it has no endpoint) is OFF. No `/v1/rerank` reaches any
///    reranker, no managed sidecar is adopted, and no `setup/start` is posted, whatever
///    `reranker_managed` preference the node stored. [`disable_rerank`] additionally clears that
///    stored preference through the node-operator settings save, so a later boot cannot resurrect
///    it.
/// 2. **A GPU placement** is Jack's own GPU reranker ([`RerankMode::Gpu`]), explicitly `=1` or not.
///    A GPU start that fails degrades to OFF — never to SAGE's managed CPU sidecar.
/// 3. **An explicit `SAGE_RERANK_ENABLED=1`** with no GPU placement is the operator's opt-in for the
///    managed CPU sidecar ([`RerankMode::ManagedCpu`]). This is the ONLY way the CPU tier is
///    selected, on a laptop or a CPU-only host: #505 says GPU or nothing, and #536 keeps the CPU
///    tier available only to an operator who asks for it by name.
/// 4. **Unset** with no GPU placement is OFF. There is no implicit CPU fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RerankMode {
    /// No reranker: no setup/start, no adoption, no `/v1/rerank`.
    Off,
    /// Jack's own GPU reranker only.
    Gpu,
    /// SAGE's managed CPU sidecar — explicit `SAGE_RERANK_ENABLED=1` opt-in only.
    ManagedCpu,
    /// #676: an operator-configured REMOTE reranker (`JACK_RERANK_URL`). Jack starts no local
    /// engine and hands the node the endpoint; an unreachable remote turns reranking OFF rather
    /// than falling back to a local tier or to SAGE's managed CPU sidecar.
    Remote,
}

/// The pure precedence, so every arm is a unit test rather than an OS or device assumption.
fn resolve_rerank_mode(switch: RerankSwitch, target: Target, remote: bool) -> RerankMode {
    match (switch, target, remote) {
        // The operator's explicit off wins over everything, including a configured remote (#536).
        (RerankSwitch::Off, _, _) => RerankMode::Off,
        // #676: a configured remote beats the local tiers. Decided BEFORE the GPU arm, or a host
        // with a usable GPU would start its own engine and ignore `JACK_RERANK_URL`.
        (_, _, true) => RerankMode::Remote,
        (_, Target::Gpu, false) => RerankMode::Gpu,
        (RerankSwitch::On, _, false) => RerankMode::ManagedCpu,
        (RerankSwitch::Absent, _, false) => RerankMode::Off,
    }
}

/// Hand the node the endpoint Jack's server serves. `None` writes the explicit OFF switch so an
/// inherited launcher value (`SAGE_RERANK_ENABLED=1` + a stale URL) cannot point the node at an
/// endpoint nothing serves.
///
/// #536: Jack's OWN `SAGE_RERANK_ENABLED` now decides the mode ([`resolve_rerank_mode`]). An
/// explicit off beats a stored `reranker_managed=1`; [`disable_rerank`] clears that preference
/// through the node-operator save so the node does not prefer its CPU sidecar at later boots. The
/// managed CPU tier is reachable only with the explicit `=1` opt-in.
fn apply_rerank_env(cmd: &mut Command, target: Option<&RerankTarget>) {
    match target {
        Some(target) => {
            cmd.env("SAGE_RERANK_ENABLED", "1")
                .env("SAGE_RERANK_KIND", target.kind.as_str())
                .env("SAGE_RERANK_URL", &target.url)
                .env("SAGE_RERANK_MODEL", &target.model);
        }
        None => {
            cmd.env("SAGE_RERANK_ENABLED", "0")
                .env_remove("SAGE_RERANK_KIND")
                .env_remove("SAGE_RERANK_URL")
                .env_remove("SAGE_RERANK_MODEL");
        }
    }
}

/// Does the node sentinel say this node serves a reranker Jack owns?
fn sentinel_rerank_is_jacks(home: &Path) -> bool {
    read_sentinel_json(home)
        .as_ref()
        .and_then(|v| v.get(RERANK_KEY))
        .and_then(|r| r.get("owner"))
        .and_then(serde_json::Value::as_str)
        == Some("jack")
}

/// Deliver and verify a configured REMOTE reranker (#676).
///
/// Unlike every other rerank path there is no child process: the operator's endpoint is handed to
/// the node through the env triple at spawn ([`apply_rerank_env`], which needs no new SAGE
/// variable), and the node's own effective-config read-back is the verdict — the same witness
/// [`reconcile_jack_rerank`] uses for a local engine.
///
/// Failure is always OFF, never a fallback: an unreachable remote does NOT start a local engine and
/// does NOT adopt SAGE's managed CPU sidecar (#536). [`disable_rerank`] additionally clears any
/// stored managed preference so a later boot cannot resurrect a reranker nobody asked for.
fn finish_remote_rerank(home: &Path, addr: &str, target: &RerankTarget) {
    let key = jack_config::Secret::from_env(jack_config::RERANK_API_KEY_KEYS);
    // #676 note 35162: SAGE has no reranker API-key variable in this tree, so the node is not given
    // a credential. Say so ONCE and plainly when one is set, rather than letting an operator
    // believe a keyed remote is fully wired.
    if key.is_some() {
        let line = "jack: JACK_RERANK_API_KEY is set — it authenticates Jack's own probe only; \
                    SAGE has no reranker API-key setting, so the node sends no credential"
            .to_string();
        rerank_line(line.clone());
        jack_provider::debug::log(&format!("jack-rerank: {line}"));
    }
    let probe = match key {
        Some(key) => RemoteRerankProbe::with_api_key_and_kind(key, target.kind),
        None => RemoteRerankProbe::with_kind(target.kind),
    };
    // Reachability FIRST: the node's stored preference may name the endpoint while nothing answers
    // it, and a stored preference is exactly the state that makes a dead endpoint look configured.
    if let Err(reason) = probe.rerank(&target.url, &target.model) {
        report_remote_rerank_failure(&format!(
            "the remote reranker at {} did not answer: {reason}",
            target.url
        ));
        disable_rerank(home, addr, "the configured remote reranker is unreachable");
        return;
    }
    match reconcile_jack_rerank_owner(home, addr, target, RerankOwner::Operator) {
        JackRerankVerdict::Confirmed => {
            record_remote_rerank(home, target, true);
            let line = format!(
                "Jack: remote reranker (model {}) at {} — the node reports it enabled; recall is \
                 served by that endpoint",
                target.model, target.url
            );
            rerank_line(line.clone());
            write_rerank_node_note(home, &line);
            record_node_rerank(home, addr, "remote");
        }
        // Accepted by the node but not provable from its report: recorded as unverified, the same
        // distinction the local path draws.
        JackRerankVerdict::Unverified => {
            record_remote_rerank(home, target, false);
            let line = format!(
                "Jack: remote reranker (model {}) at {} — the node did not confirm it; recall may \
                 keep RRF ordering",
                target.model, target.url
            );
            rerank_line(line.clone());
            write_rerank_node_note(home, &line);
        }
        JackRerankVerdict::Fallback => {
            report_remote_rerank_failure(&format!(
                "the node did not confirm the remote reranker at {}",
                target.url
            ));
            disable_rerank(home, addr, "the node did not confirm the remote reranker");
        }
    }
}

/// Record the operator's REMOTE reranker in the node sentinel.
///
/// `tier: "remote"` follows the embedder's marker for a non-local tier, so a later reader can tell
/// this from a local engine without parsing the URL. There is no `pid`/`starttime`: Jack owns no
/// process here, and a fabricated pid would make every stop path try to signal something.
fn record_remote_rerank(home: &Path, target: &RerankTarget, verified: bool) {
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": "remote",
            "engine": target.kind.as_str(),
            "owner": "operator",
            "url": target.url,
            "model": target.model,
            "managed": false,
            "running": true,
            "verified": verified,
            "report": "operator-configured remote endpoint; Jack spawns no local engine (#676)",
        }),
    );
}

/// Report an unreachable/unconfirmed remote. Mirrors [`report_jack_rerank_failure`] but names no
/// sidecar log, because there is no local sidecar in this mode.
fn report_remote_rerank_failure(reason: &str) {
    let line = format!(
        "jack: the remote reranker is not serving — reranking is off; recall keeps RRF ordering: \
         {reason}"
    );
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(Some(format!(
        "Jack: the remote reranker did not answer — reranking is off, recall keeps RRF ordering \
         ({reason})"
    )));
}

/// Record what Jack's server is (not a claim that the node uses it — [`reconcile_jack_rerank`]
/// carries the node's own read-back separately).
fn record_jack_rerank(home: &Path, server: &LocalRerankServer, verified: bool) {
    let pid = server.pid().map(u64::from);
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": server.tier(),
            "engine": server.engine(),
            "owner": "jack",
            "url": server.url(),
            "port": server.port(),
            "model": server.model(),
            "pid": pid,
            "starttime": pid.and_then(proc_starttime),
            "managed": false,
            "running": true,
            "verified": verified,
            "report": server.report(),
            "log": server.log().display().to_string(),
        }),
    );
}

/// Record a just-spawned engine as Jack's, marked WARMING. Written before the background finisher
/// so an attacher that joins while the model loads does not mistake the load window for "no
/// reranker" and turn it off (#536 forbids a managed-sidecar fallback). The finisher overwrites
/// this with the measured record, or with `tier: off` if the placement fails.
fn record_pending_jack_rerank(home: &Path, warming: &WarmingRerank) {
    let pid = warming.pid().map(u64::from);
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": warming.tier(),
            "engine": warming.engine(),
            "owner": "jack",
            "url": warming.url(),
            "port": warming.port(),
            "model": warming.model(),
            "pid": pid,
            "starttime": pid.and_then(proc_starttime),
            "managed": false,
            "running": false,
            "warming": true,
            "verified": false,
            "report": "warming — readiness and the warm budget probe run in the background",
            "log": warming.log().display().to_string(),
        }),
    );
}

/// Did the node's own reports confirm it serves Jack's endpoint?
///
/// The authoritative witness is the node's **effective** reranker configuration
/// ([`read_rerank_settings`]): the live attached reranker with persisted preferences applied, i.e.
/// the object SAGE's hybrid recall actually calls. On a fresh node SAGE adopts the `SAGE_RERANK_*`
/// env at boot (`cmd/sage-gui/node.go` `ResolveRerankerConfig` → `SetReranker`), so the settings
/// route already names our URL and no write is needed. `setup/status` is deliberately NOT used:
/// it describes only the MANAGED `rerankd` sidecar and reports `running=false, url=""` on that
/// same node (`web/reranker_setup_handler.go`), which is the false negative this check fixes.
///
/// `/v1/dashboard/health` remains the fallback for a build without the settings route. It reports
/// `embedder.reranker {enabled, model}` from the same live store state and Jack's model label is
/// distinct from SAGE's managed display name, so `enabled` with our label is evidence the env was
/// adopted — weaker than the URL match (no URL on the public route), never the first witness.
fn jack_rerank_confirmed(addr: &str, target: &RerankTarget) -> bool {
    if let Ok(settings) = read_rerank_settings(addr) {
        return settings.is_endpoint(target);
    }
    matches!(
        read_node_rerank(addr),
        NodeRerankRead::Reported(node) if node.enabled && node.model == target.model
    )
}

/// Point the node at Jack's endpoint as the **manual/unmanaged** reranker and verify it.
///
/// On a FRESH node nothing needs writing: only `POST …/setup/start` writes
/// `reranker_managed=1`, so the unmanaged path must never call it and the env triple wins. This
/// function is entered only when the node's own report does NOT already confirm the unmanaged
/// endpoint, i.e. an EXISTING stored preference overrides the environment.
///
/// The dashboard settings route is the supported headless clear: it probes the URL, writes
/// `reranker_managed=0` and stops the managed sidecar. Its check is `isCEREBRUMOperatorRequest`,
/// so the POST is signed with the node's own `NodeOperatorAgentID` (the CEREBRUM Root key at
/// `<SAGE_HOME>/agent.key`), never with Jack's companion key. The verdict is always the node's own
/// report, never "we posted it", and a refused/failed save stops Jack's server (`Fallback`) so no
/// dead endpoint is left behind.
fn reconcile_jack_rerank(home: &Path, addr: &str, target: &RerankTarget) -> JackRerankVerdict {
    reconcile_jack_rerank_owner(home, addr, target, RerankOwner::Jack)
}

/// Who owns the endpoint being reconciled, which decides what a refusal means.
///
/// The difference is not cosmetic: for Jack's own engine a failed save really does fall back to
/// SAGE's managed sidecar, while for the operator's REMOTE (#676) there is nothing to fall back
/// TO — the outcome is reranking off. Reporting "returning to the managed sidecar" in that case
/// would describe a state the node never enters.
#[derive(Clone, Copy)]
enum RerankOwner {
    Jack,
    Operator,
}

impl RerankOwner {
    /// The honest tail of a failure line.
    fn fallback_wording(self) -> &'static str {
        match self {
            RerankOwner::Jack => "returning to the managed sidecar",
            RerankOwner::Operator => "leaving reranking OFF (no local engine, #676)",
        }
    }
}

fn reconcile_jack_rerank_owner(
    home: &Path,
    addr: &str,
    target: &RerankTarget,
    owner: RerankOwner,
) -> JackRerankVerdict {
    let whose = match owner {
        RerankOwner::Jack => "Jack's reranker",
        RerankOwner::Operator => "the operator's remote reranker",
    };
    if jack_rerank_confirmed(addr, target) {
        rerank_line(format!(
            "Jack: the node reports {whose} enabled (model {}) at {} — verified",
            target.model, target.url
        ));
        return JackRerankVerdict::Confirmed;
    }
    rerank_line(format!(
        "Jack: the node's effective reranker settings do not name {whose} endpoint at {} — a stored \
         preference overrides SAGE_RERANK_*; writing the node-operator save",
        target.url
    ));
    // The route's check is `isCEREBRUMOperatorRequest`: X-Agent-ID must be the node's own
    // `NodeOperatorAgentID`, i.e. the CEREBRUM Root key at `<SAGE_HOME>/agent.key`. Jack's
    // COMPANION key (`agents/jack/agent.key`) is an ordinary agent and is refused 403, so signing
    // with it is never a fallback: that would fake an identity the node demonstrably rejects.
    let key = node_operator_key_path(home);
    if !key.is_file() {
        report_jack_reconcile(
            home,
            &format!(
                "the node's operator key is absent at {} — Jack holds its companion identity \
                 (agents/jack/agent.key), which isCEREBRUMOperatorRequest rejects; refusing to \
                 fake an operator save",
                key.display()
            ),
        );
        return JackRerankVerdict::Fallback;
    }
    match post_settings_retrying(
        addr,
        &key,
        true,
        Some((target.url.as_str(), target.model.as_str())),
        target.kind,
    ) {
        Ok((status, _)) if (200..300).contains(&status) => {}
        Ok((status, body)) => {
            report_jack_reconcile(
                home,
                &format!(
                    "the node-operator save was refused (HTTP {status}{}) — stopping Jack's \
                     server and {}",
                    if body.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", body.trim())
                    },
                    owner.fallback_wording()
                ),
            );
            return JackRerankVerdict::Fallback;
        }
        Err(reason) => {
            report_jack_reconcile(
                home,
                &format!(
                    "the node-operator save could not be sent ({reason}) — stopping Jack's server \
                     and {}",
                    owner.fallback_wording()
                ),
            );
            return JackRerankVerdict::Fallback;
        }
    }
    if jack_rerank_confirmed(addr, target) {
        rerank_line(format!(
            "Jack: cleared the stored managed preference; the node reports Jack's reranker \
             enabled at {}",
            target.url
        ));
        return JackRerankVerdict::Confirmed;
    }
    // Diagnose the disagreement so the fallback decision is argued from a report, not a guess.
    // The effective settings are the surface the save is supposed to change, so a still-stale URL
    // or an OFF reranker here is a demonstrated fallback, not an ambiguous read.
    if let Ok(settings) = read_rerank_settings(addr) {
        if !settings.enabled {
            report_jack_reconcile(
                home,
                "the node's effective settings report the reranker OFF after the manual save — \
                 stopping Jack's server and leaving reranking off (no CPU fallback, #536)",
            );
            return JackRerankVerdict::Fallback;
        }
        if !settings.is_endpoint(target) {
            report_jack_reconcile(
                home,
                &format!(
                    "the node's effective settings still name {} after the manual save — \
                     stopping Jack's server and leaving reranking off (no CPU fallback, #536)",
                    if settings.url.trim().is_empty() {
                        "(no endpoint)".to_string()
                    } else {
                        settings.url.clone()
                    }
                ),
            );
            return JackRerankVerdict::Fallback;
        }
    }
    let setup = read_rerank_setup(addr).ok();
    match read_node_rerank(addr) {
        NodeRerankRead::Reported(node) if !node.enabled => {
            report_jack_reconcile(
                home,
                &format!(
                    "the node reports the reranker OFF after the manual save — stopping Jack's \
                     server and {}",
                    owner.fallback_wording()
                ),
            );
            JackRerankVerdict::Fallback
        }
        NodeRerankRead::Reported(_) if setup.as_ref().is_some_and(|s| s.managed) => {
            report_jack_reconcile(
                home,
                &format!(
                    "the node still reports a MANAGED reranker after the manual save — stopping \
                     Jack's server and {}",
                    owner.fallback_wording()
                ),
            );
            JackRerankVerdict::Fallback
        }
        _ => {
            report_jack_reconcile(
                home,
                "the node's report could not confirm the manual endpoint; leaving Jack's server \
                 up (stopping it could create the dead endpoint this work avoids)",
            );
            JackRerankVerdict::Unverified
        }
    }
}

/// The loud line for a manual-save outcome that is not a silent success.
fn report_jack_reconcile(home: &Path, reason: &str) {
    let line = format!(
        "jack: could not confirm Jack's GPU reranker — {reason} (sidecar log {})",
        home.join(JACK_SIDECAR_LOG).display()
    );
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(Some(format!(
        "Jack: the GPU reranker is not confirmed — recall may keep RRF ordering ({reason})"
    )));
    write_rerank_node_note(home, &line);
}

/// An attacher joined a node whose sentinel says it serves Jack's reranker. It must not spawn a
/// second server; it probes the recorded endpoint and reports the truth loudly either way.
fn verify_jack_rerank(home: &Path, addr: &str) {
    let Some(record) = read_sentinel_json(home)
        .as_ref()
        .and_then(|v| v.get(RERANK_KEY))
        .cloned()
    else {
        return;
    };
    let url = record
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let model = record
        .get("model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(MANAGED_MODEL);
    let pid = record.get("pid").and_then(serde_json::Value::as_u64);
    let starttime = record.get("starttime").and_then(serde_json::Value::as_u64);
    if pid.is_some_and(|pid| !process_matches(pid, starttime)) {
        let line = format!(
            "jack: the recorded Jack reranker (pid {}) is gone — recall keeps RRF ordering; the \
             next node start replaces it. Log {}",
            pid.unwrap_or(0),
            home.join(JACK_SIDECAR_LOG).display()
        );
        rerank_line(line.clone());
        jack_provider::debug::log(&format!("jack-rerank: {line}"));
        set_rerank_notice(Some(
            "Jack: the recorded GPU reranker is not running — recall keeps RRF ordering"
                .to_string(),
        ));
        write_rerank_node_note(home, &line);
        return;
    }
    match HttpRerankProbe.rerank(url, model) {
        Ok(_) => {
            let line = format!("Jack: adopted Jack's reranker at {url} (model {model})");
            rerank_line(line.clone());
            write_rerank_node_note(home, &line);
        }
        Err(reason) => {
            let line = format!(
                "jack: Jack's recorded reranker at {url} did not answer: {reason} — recall keeps \
                 RRF ordering (log {})",
                home.join(JACK_SIDECAR_LOG).display()
            );
            rerank_line(line.clone());
            jack_provider::debug::log(&format!("jack-rerank: {line}"));
            set_rerank_notice(Some(format!(
                "Jack: the GPU reranker at {url} is not answering — recall keeps RRF ordering"
            )));
            write_rerank_node_note(home, &line);
        }
    }
    record_node_rerank(home, addr, "jack");
}

/// Stop a Jack-owned reranker recorded by a PREVIOUS node before this run starts its own.
fn stop_stale_jack_rerank(home: &Path) {
    if let Some(v) = read_sentinel_json(home) {
        stop_rerank_locked(&v);
    }
}

/// Take (if any) the reranker child THIS process started.
fn take_rerank_local() -> Option<LocalRerankServer> {
    RERANK_LOCAL.lock().ok().and_then(|mut g| g.take())
}

/// Remember the judge notice for the session's pre-screen print, replacing any earlier one.
///
/// `pub(crate)` for `vitals`' banner-fact tests, which drive the same slots the reconcile pass sets.
pub(crate) fn set_judge_notice(notice: Option<String>) {
    if let Ok(mut slot) = JUDGE_NOTICE.lock() {
        *slot = notice;
    }
}

/// Remember (or clear) why the managed judge could not answer. The turn receipt reads this so a
/// held write is never reported as durable knowledge (#448).
pub(crate) fn set_judge_unavailable(reason: Option<String>) {
    if let Ok(mut slot) = JUDGE_UNAVAILABLE.lock() {
        *slot = reason;
    }
}

/// The managed judge's startup health verdict, for the turn receipt. `None` when it answered; the
/// value is the node's/judge's own reason when it could not. Gated with its only caller, the
/// `live-transport` memory sink.
#[cfg(feature = "live-transport")]
pub(crate) fn judge_unavailable() -> Option<String> {
    JUDGE_UNAVAILABLE.lock().ok().and_then(|slot| slot.clone())
}

/// A snapshot of the two logs that can witness one recall, taken BEFORE it (#436/#451).
///
/// * `sidecar` — SAGE's `rerankd.log`: llama.cpp's own slot lines (`Completed`/`Cancelled`).
/// * `node` — SAGE's `serve` stderr, captured at spawn: SAGE's own words when it FELL BACK
///   (`RERANK_FALLBACK_LOG_MARKER`), which is the control-flow position where the fallback happens.
///
/// The paths are recorded even when they do not exist yet, so the absence of a log becomes a LOUD
/// `UNVERIFIED` verdict instead of the silent early return that hid every fallback on a device
/// whose node adopted a sidecar started by another (shared 8082) SAGE home (#451).
pub(crate) struct RerankWatch {
    sidecar: PathBuf,
    sidecar_offset: u64,
    node: PathBuf,
    node_offset: u64,
    budget_ms: u64,
}

impl RerankWatch {
    /// The deadline the node was booted with, for the evidence line.
    pub(crate) fn budget_ms(&self) -> u64 {
        self.budget_ms
    }

    /// A watch over explicit paths, for tests. Production goes through [`rerank_watch_start`].
    #[cfg(test)]
    pub(crate) fn for_test(sidecar: PathBuf, node: PathBuf, budget_ms: u64) -> Self {
        let offset = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        Self {
            sidecar_offset: offset(&sidecar),
            node_offset: offset(&node),
            sidecar,
            node,
            budget_ms,
        }
    }
}

/// Take the pre-recall snapshot of the reranker's evidence (#436/#451).
///
/// `None` only when there is no LOCAL reranker to witness: the sentinel records no managed
/// reranker (a remote endpoint has no local sidecar). Once a reranker is recorded, this returns a
/// watch even when today's log files are absent — the witness must be able to say `UNVERIFIED`
/// loudly rather than skip the check. Reading the two files costs two `stat`s and never makes a
/// rerank call.
///
/// Since #451 this is taken on EVERY recall, not only under `--debug`: a fallback leaves the
/// results RRF-ordered, and that has to be reportable in the turn itself.
pub(crate) fn rerank_watch_start() -> Option<RerankWatch> {
    rerank_watch_start_at(&sage_home()?)
}

/// [`rerank_watch_start`] for an explicit data root (the test seam).
fn rerank_watch_start_at(home: &Path) -> Option<RerankWatch> {
    let v = read_sentinel_json(home)?;
    let rerank = v.get(RERANK_KEY)?;
    rerank
        .get("url")
        .and_then(serde_json::Value::as_str)
        .filter(|u| !u.is_empty())?;
    // The sentinel's `log` is the path the node's setup report named. The node that owns the
    // process writes there; when another SAGE home on the same device spawned the shared sidecar
    // (port 8082), the file is absent here and the witness reports UNVERIFIED — it never guesses
    // another home's path, and it never reads the retired `rerank-sidecar.log`.
    let sidecar = rerank
        .get("log")
        .and_then(serde_json::Value::as_str)
        .filter(|p| !p.is_empty())
        .map_or_else(|| home.join(SIDECAR_LOG), PathBuf::from);
    let node = home.join(NODE_LOG);
    let offset = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let budget_ms = rerank_budget_ms() as u64;
    Some(RerankWatch {
        sidecar_offset: offset(&sidecar),
        node_offset: offset(&node),
        sidecar,
        node,
        budget_ms,
    })
}

/// Read the bytes appended to `path` since `offset` (the window this recall opened).
fn read_window(path: &Path, offset: u64) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if len < offset {
        return Err(format!(
            "{} was truncated under this recall (the process restarted)",
            path.display()
        ));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What the node's own two logs say happened during [`RerankWatch`]'s window.
///
/// A positive signal wins: SAGE's own fallback sentence, then llama.cpp's terminal slot line.
/// `Err` means the ordering could not be verified (no log to read) — the caller reports that
/// LOUDLY in `--debug`, but does not turn a client-side gap into a fallback claim.
///
/// The recall has already returned, so the only reason a line can be missing is flush ordering;
/// poll for [`RERANK_WITNESS_WAIT`] and then report what is there (an in-flight or absent call is
/// a verdict, not a reason to hang).
pub(crate) fn rerank_witness(
    watch: &RerankWatch,
) -> Result<jack_sage::rerank_server::RerankCall, String> {
    use jack_sage::rerank_server::RerankCall;
    let deadline = Instant::now() + RERANK_WITNESS_WAIT;
    loop {
        let node = read_window(&watch.node, watch.node_offset);
        let sidecar = read_window(&watch.sidecar, watch.sidecar_offset);
        let fell_back = node
            .as_deref()
            .is_ok_and(|tail| tail.contains(RERANK_FALLBACK_LOG_MARKER));
        let call = sidecar
            .as_deref()
            .map_or(RerankCall::NoCall, jack_sage::rerank_server::classify_log);
        let definitive = fell_back
            || matches!(
                call,
                RerankCall::Completed | RerankCall::Cancelled | RerankCall::Mixed
            );
        if definitive || Instant::now() >= deadline {
            return match (fell_back, sidecar.map(|_| call)) {
                // SAGE said it fell back, and the sidecar also shows a finished call: overlapping
                // recalls, so which ordering THIS one got is not attributable.
                (true, Ok(RerankCall::Completed)) => Ok(RerankCall::Mixed),
                (true, _) => Ok(RerankCall::Cancelled),
                (false, Ok(call)) => Ok(call),
                (false, Err(reason)) => Err(reason),
            };
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Report the managed reranker as not serving: loud line, sentinel record, pre-screen notice.
fn report_rerank_failure(home: &Path, log_path: &Path, reason: &str) {
    let line = format!(
        "jack: SAGE's managed reranker is not serving — recall keeps RRF ordering: {reason} \
         (sidecar log {})",
        log_path.display()
    );
    rerank_line(line.clone());
    jack_provider::debug::log(&format!("jack-rerank: {line}"));
    set_rerank_notice(Some(format!(
        "Jack: SAGE's managed reranker is not serving — recall keeps RRF ordering ({reason})"
    )));
    write_rerank_value(
        home,
        serde_json::json!({
            "tier": "none",
            "reason": reason,
            "report": line,
            "log": log_path.display().to_string(),
        }),
    );
}

/// The score budget SAGE applies to a rerank call (`SAGE_RERANK_TIMEOUT_MS`, default 2000 ms).
fn rerank_budget_ms() -> u128 {
    std::env::var("SAGE_RERANK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u128>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(2000)
}

/// Bound a wedged node's guided-setup streams, not the operator's first install: the engine is a
/// pinned llama.cpp release, the GGUF is 636 MB, and `start` itself blocks up to 150 s loading it.
const INSTALL_ENGINE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const RERANK_START_TIMEOUT: Duration = Duration::from_secs(160);

/// The status probe is a cheap read; a node that does not answer it in this window is reported
/// unverified rather than stalling a session on a wedged listener.
const RERANK_STATUS_TIMEOUT: Duration = Duration::from_secs(2);

/// Read the node's managed-reranker status (`GET …/setup/status`) in the operator browser shape.
fn read_rerank_setup(addr: &str) -> Result<RerankSetup, String> {
    let path = "/v1/dashboard/reranker/setup/status";
    let (status, body) = http_request_operator(addr, "GET", path, &[], RERANK_STATUS_TIMEOUT)?;
    if status != 200 {
        return Err(operator_refusal(
            status,
            "the node's managed-reranker status",
        ));
    }
    parse_rerank_setup(&body)
}

/// Parse the status JSON. A body without `available` is a node build with no managed reranker;
/// that is reported as such rather than as a parse failure.
fn parse_rerank_setup(body: &[u8]) -> Result<RerankSetup, String> {
    let v: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| format!("the managed-reranker status was not JSON: {e}"))?;
    let Some(available) = v.get("available").and_then(serde_json::Value::as_bool) else {
        return Err("the managed-reranker status carried no `available` field".to_string());
    };
    if !available {
        return Ok(RerankSetup {
            available: false,
            ..Default::default()
        });
    }
    Ok(RerankSetup {
        available: true,
        running: v
            .get("running")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        url: v
            .get("url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        model: v
            .get("model_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        engine_installed: v
            .get("engine_installed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        install_supported: v
            .get("install_supported")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        model_ready: v
            .get("model_ready")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        managed: v
            .get("managed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

/// Read the node's EFFECTIVE reranker configuration (`GET /v1/dashboard/settings/reranker`).
///
/// This is the confirmation surface, not `setup/status`: the route reports the live attached
/// reranker (`store.RerankerInfo()` → `embedding.HTTPReranker.Model()/URL()`) with persisted
/// preferences applied — the exact object hybrid recall reorders with — so an env-adopted node
/// answers with our `SAGE_RERANK_URL` even though its managed sidecar never ran.
///
/// The route is in the dashboard's authenticated group but is NOT operator-gated
/// (`web/handler.go` registers it without `cerebrumOperatorGate`), so the same-origin loopback
/// shape `http_request_operator` already uses for `setup/status` is sufficient when encryption is
/// off. A non-200 is a named reason, never "unconfirmed by assumption".
fn read_rerank_settings(addr: &str) -> Result<RerankSettings, String> {
    let (status, body) =
        http_request_operator(addr, "GET", SETTINGS_PATH, &[], RERANK_STATUS_TIMEOUT)?;
    if status != 200 {
        return Err(operator_refusal(status, "the node's reranker settings"));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("the node's reranker settings were not JSON: {e}"))?;
    Ok(RerankSettings {
        enabled: v
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        url: v
            .get("url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// POST one guided-setup step and require its own success marker. `install-engine` and `download`
/// stream `key: value` lines ending in `done: 0`; `start` answers a small JSON object.
fn post_rerank_setup(addr: &str, step: &str, timeout: Duration) -> Result<(), String> {
    let path = format!("/v1/dashboard/reranker/setup/{step}");
    let (status, body) = http_request_operator(addr, "POST", &path, &[], timeout)?;
    let text = String::from_utf8_lossy(&body);
    if status != 200 {
        return Err(match text.trim() {
            "" => format!("HTTP {status}"),
            detail => format!("HTTP {status}: {detail}"),
        });
    }
    if text.contains("\"ok\"") && text.contains("true") {
        return Ok(());
    }
    let mut error = None;
    let mut done = false;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("error: ") {
            error = Some(v.trim().to_string());
        }
        match line.trim() {
            "done: 0" => done = true,
            "done: 1" => done = false,
            _ => {}
        }
    }
    if let Some(e) = error {
        return Err(e);
    }
    done.then_some(())
        .ok_or_else(|| format!("the {step} stream ended without `done: 0`"))
}

/// The reranker notice, if no local tier answered (#436). `None` when the reranker is serving.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub(crate) fn rerank_notice() -> Option<String> {
    RERANK_NOTICE.lock().ok().and_then(|slot| slot.clone())
}

fn set_rerank_notice(notice: Option<String>) {
    if let Ok(mut slot) = RERANK_NOTICE.lock() {
        *slot = notice;
    }
}

/// The memory-gate notice, if the enabled gate could not run its judge (#436 S3, #448). `None`
/// when the gate is off or the judge answered the health probe, so a healthy session prints
/// nothing.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub(crate) fn judge_notice() -> Option<String> {
    JUDGE_NOTICE.lock().ok().and_then(|slot| slot.clone())
}
/// Merge a reranker record into the node sentinel. Best effort, like the embedder's: the node is
/// already up and a sentinel that cannot be rewritten must not take it down.
fn write_rerank_value(home: &Path, record: serde_json::Value) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let mut obj = into_object(v);
    obj.insert(RERANK_KEY.into(), record);
    let _ = write_sentinel_json(home, &serde_json::Value::Object(obj));
}

/// Record the node's own report of its reranker (`/v1/dashboard/health` → `embedder.reranker`).
///
/// The setup/start route has already hot-swapped and persisted the managed settings, so this is a
/// READ-BACK, not a reconciliation: it names what the node says it runs, and an `enabled:false`
/// report after a successful start is called out as a silent fallback rather than banked as green.
///
/// `tier` is what THIS path just arranged, and the line says it rather than always "managed"
/// (#857): on a remote start the node's report is a plain health read that knows nothing about the
/// tier, so a fixed "managed" wording printed "the node reports its managed reranker enabled" on a
/// start that had just verified a REMOTE endpoint — the log then contradicted itself two lines
/// apart, and the macOS report read it as the remote being silently overridden.
fn record_node_rerank(home: &Path, addr: &str, tier: &str) {
    match read_node_rerank(addr) {
        NodeRerankRead::Reported(node) => {
            let now = if node.enabled {
                format!("enabled (model {})", node.model)
            } else {
                "off".to_string()
            };
            let line = format!("Jack: the node reports its {tier} reranker {now}");
            // The read-back is operator evidence of what the node ACTUALLY runs, so it rides the
            // tier line (stderr + debug log) rather than the debug log alone.
            rerank_line(line.clone());
            write_rerank_node_note(home, &line);
            if !node.enabled {
                rerank_line(format!(
                    "jack: the node reports its reranker off after start — recall keeps RRF \
                     ordering; sidecar log {}",
                    home.join(SIDECAR_LOG).display()
                ));
            }
        }
        NodeRerankRead::NoBlock => {
            let line = "Jack: the node's /v1/dashboard/health carries no embedder.reranker block \
                        (a node build older than the report?) — rerank mode unverified";
            eprintln!("{line}");
            jack_provider::debug::log(&format!(
                "jack-rerank: {}",
                line.trim_start_matches("Jack: ")
            ));
            write_rerank_node_note(home, line);
        }
        NodeRerankRead::Unreadable => {
            let line = "Jack: could not read the node's /v1/dashboard/health — rerank mode \
                        unverified";
            eprintln!("{line}");
            jack_provider::debug::log(&format!(
                "jack-rerank: {}",
                line.trim_start_matches("Jack: ")
            ));
            write_rerank_node_note(home, line);
        }
    }
}

/// The node's own report of its reranker: `embedder.reranker {enabled, model}`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeRerank {
    enabled: bool,
    model: String,
}

/// Why the node's reranker state could not be read as a report — the two cases are different
/// defects (a listener that does not answer vs a build that does not carry the block) and the
/// line Jack prints must name the one that happened.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NodeRerankRead {
    /// The node answered with `embedder.reranker`.
    Reported(NodeRerank),
    /// The node answered, and its body has no `embedder.reranker` block.
    NoBlock,
    /// No JSON answer on the dashboard health route.
    Unreadable,
}

/// Read the node's reranker report from **`/v1/dashboard/health`**.
///
/// NOT `/health`: the pinned node's metrics route answers only `{"status":"healthy"}` — the
/// reranker block has always been on the dashboard route (`web/handler.go` `handleHealth`, which
/// type-asserts the store to `rerankerInfoProvider`). That route is registered OUTSIDE the node's
/// auth group with the comment "Health is public (needed by CLI status command)", so reading it
/// needs no signature and is not a second identity.
fn read_node_rerank(addr: &str) -> NodeRerankRead {
    let Some(body) = http_get_json(addr, "/v1/dashboard/health", RERANK_PROBE_TIMEOUT) else {
        return NodeRerankRead::Unreadable;
    };
    let Some(reranker) = body.get("embedder").and_then(|e| e.get("reranker")) else {
        return NodeRerankRead::NoBlock;
    };
    match reranker.get("enabled").and_then(serde_json::Value::as_bool) {
        Some(enabled) => NodeRerankRead::Reported(NodeRerank {
            enabled,
            model: reranker
                .get("model")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }),
        None => NodeRerankRead::NoBlock,
    }
}

/// Record the node's measured state under `rerank.node` so `--debug` and later attachers read the
/// same witness (the node's report, not Jack's intent).
fn write_rerank_node_note(home: &Path, note: &str) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let mut obj = into_object(v);
    let mut rerank = obj
        .get(RERANK_KEY)
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    rerank.insert("node".into(), serde_json::json!(note));
    obj.insert(RERANK_KEY.into(), serde_json::Value::Object(rerank));
    let _ = write_sentinel_json(home, &serde_json::Value::Object(obj));
}

/// Export the serving tier for THIS process: the wire is built immediately after [`ensure`]
/// returns and reads these before it dials.
///
/// The model travels with the URL on purpose — the store keeps vectors per model (#827), and a
/// local tier whose name fell back to the wire's observed default would tag them in the wrong
/// space. The knob spelling comes from `jack-config`'s one declaration, never a second copy.
fn export_embed(url: &str, model: &str) {
    std::env::set_var(jack_sage::EMBED_URL_ENV, url);
    // An empty model name is "unset" to the wire; setting it would blank a model the operator
    // configured, so it is skipped rather than written.
    if let (Some(key), false) = (jack_config::EMBED_MODEL_KEYS.first(), model.is_empty()) {
        std::env::set_var(key, model);
    }
}

/// The sentinel record for a running tier: the URL/model later attachers adopt, plus the child's
/// pid and start time so the last attacher stops the server the way it stops the node — by
/// identity, never by a bare pid.
///
/// #386: the record also carries [`StartedTier::report`], so a remote fallback records WHY the
/// local tiers were skipped. Without it a later reader sees `tier: remote` and nothing else — the
/// exact invisible state the issue reports — and an attacher cannot repeat the reason on screen.
fn embed_record(tier: &StartedTier) -> serde_json::Value {
    let mut record = serde_json::json!({
        "tier": tier.tier(),
        "url": tier.url(),
        "model": tier.model(),
        "report": tier.report(),
    });
    if let (Some(pid), Some(obj)) = (tier.pid(), record.as_object_mut()) {
        obj.insert("pid".into(), serde_json::json!(pid));
        obj.insert(
            "starttime".into(),
            serde_json::json!(proc_starttime(u64::from(pid))),
        );
    }
    record
}

/// Merge the embed record into the node sentinel. Best effort: the node is already up and usable,
/// and a sentinel that cannot be rewritten must not take it down.
fn write_embed_record(home: &Path, record: serde_json::Value) {
    let Some(v) = read_sentinel_json(home) else {
        return;
    };
    let mut obj = into_object(v);
    obj.insert(EMBED_KEY.into(), record);
    let _ = write_sentinel_json(home, &serde_json::Value::Object(obj));
}

/// Take (if any) the local embedding server this process started.
fn take_embed_local() -> Option<LocalServer> {
    EMBED_LOCAL.lock().ok().and_then(|mut g| g.take())
}

/// Record THIS process as an attacher of Jack's node, pruning claims whose process has exited
/// (#218). Idempotent: a claim equal to ours is not duplicated. Called under the start lock.
fn register_attacher(home: &Path) -> Result<(), String> {
    let Some(v) = read_sentinel_json(home) else {
        return Err(format!(
            "no Jack SAGE node sentinel at {} to attach to",
            sentinel(home).display()
        ));
    };
    let me = self_attacher();
    let mut live = live_attachers(&v);
    if !live.iter().any(|a| a == &me) {
        live.push(me);
    }
    let mut obj = into_object(v);
    obj.insert("attachers".into(), serde_json::Value::Array(live));
    write_sentinel_json(home, &serde_json::Value::Object(obj))
}

/// The attachers recorded in the sentinel whose process is STILL the one that claimed it. A claim
/// whose pid is gone — or whose pid was RECYCLED by a different process (mismatched start time) —
/// is dropped here, so a SIGKILLed Jack's stale entry ages out instead of pinning the node.
fn live_attachers(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v.get("attachers")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|a| {
                    let Some(pid) = a.get("pid").and_then(serde_json::Value::as_u64) else {
                        return false;
                    };
                    let starttime = a.get("starttime").and_then(serde_json::Value::as_u64);
                    process_matches(pid, starttime)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// A mutable JSON object view of `v` (a fresh map if `v` is not an object).
fn into_object(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match v {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    }
}

/// Drop this process's claim but KEEP the node and its sentinel (#364's two teardown holds): the
/// setup hold leaves the climb running, the vote hold leaves the voter running. `vote_hold_since`
/// is written only for the vote hold, so its budget is measured from the FIRST hold and a later
/// teardown cannot restart the clock by forgetting it.
fn hold_node(home: &Path, v: serde_json::Value, vote_hold_since: Option<u64>) {
    let mut obj = into_object(v);
    obj.insert("attachers".into(), serde_json::Value::Array(Vec::new()));
    if let Some(at) = vote_hold_since {
        obj.insert("vote_hold_since".into(), serde_json::Value::from(at));
    }
    let _ = write_sentinel_json(home, &serde_json::Value::Object(obj));
}

/// Stop Jack's node on the LAST attacher's exit, and remove the sentinel (#218 item 1).
///
/// A no-op unless THIS process attached ([`ensure`]). Under the start lock it drops this process's
/// own claim, prunes claims whose process has exited, and — **only if no live attacher remains** —
/// stops the node (reaping it with `kill` + `wait` when this process started it) and removes the
/// sentinel — EXCEPT while the node is still in first-time setup or its own voter still has a
/// backlog to drain (#364), where the claim is dropped and the node is left running instead. It
/// never fires while another live instance still uses the node.
///
/// Called once from `main` after the session ends, and from the signal watcher
/// ([`install_shutdown_teardown`]) on a `SIGTERM`/`SIGHUP`/`SIGINT`. A Jack that is **SIGKILLed**
/// runs no hook at all; its claim then ages out via [`live_attachers`] and the node is reclaimable
/// by the next attacher or by [`stop`].
///
/// The lock wait is [`TEARDOWN_LOCK_WAIT`], not [`LOCK_WAIT`]: a PEER can hold this lock for
/// minutes (a node boot, SAGE's managed-Ollama install, a reranker download), and a terminating
/// signal must not be queued behind that. On a timeout the teardown is skipped and the claim ages
/// out — the same recovery a SIGKILL uses — rather than delaying the process's exit (#239).
///
/// #505: each step is timed and the run ends with one compact marker line (see [`teardown_marker`]),
/// logged to the debug sink always and to stderr on the SIGNAL path only — where this teardown
/// already speaks — so a test that trips its deadlock bound can name the step that ate the time.
pub(crate) fn detach_on_exit() {
    if !ATTACHED.swap(false, Ordering::SeqCst) {
        return;
    }
    let Some(home) = sage_home() else {
        return;
    };
    let clock = detach(&home);
    let line = clock.line();
    // #505: the debug sink is absent unless the operator asked for --debug, so this costs a normal
    // run no I/O. The stderr half goes ONLY where this teardown already speaks — the SIGNAL path
    // (see the lock-timeout note in `detach`) — so a clean exit stays quiet, and the next
    // `jack did not exit on SIGTERM` names the step that ate the time instead of only the bound.
    jack_provider::debug::log(&format!("jack-teardown: {line}"));
    if FATAL_SIGNAL.load(Ordering::SeqCst) != 0 {
        eprintln!("jack: {line}");
    }
}

/// One teardown step and the milliseconds it took (#505).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TeardownStep {
    name: &'static str,
    ms: u128,
}

/// Render the teardown's one-line marker (#505), e.g.
/// `teardown: lock=0ms first_setup=401ms vote_settle=3001ms stop=12ms total=3414ms`.
///
/// Pure, so the format the next failure is read through is itself testable.
fn teardown_marker(steps: &[TeardownStep], total_ms: u128) -> String {
    let mut line = String::from("teardown:");
    for step in steps {
        line.push_str(&format!(" {}={}ms", step.name, step.ms));
    }
    line.push_str(&format!(" total={total_ms}ms"));
    line
}

/// Times the steps of one teardown (#505): `lap` closes the step that just finished, so a step
/// that never ran is never named. The steps sum to less than `total` only by the instructions
/// between lapses.
struct TeardownClock {
    started: Instant,
    last: Instant,
    steps: Vec<TeardownStep>,
}

impl TeardownClock {
    fn start() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last: now,
            steps: Vec::new(),
        }
    }

    fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.steps.push(TeardownStep {
            name,
            ms: now.duration_since(self.last).as_millis(),
        });
        self.last = now;
    }

    fn line(&self) -> String {
        teardown_marker(&self.steps, self.started.elapsed().as_millis())
    }
}

/// Carry out [`detach_on_exit`]'s teardown and return its per-step timing (#505). Split out so
/// every return path still yields one marker line, and so the timing cannot leave a path behind.
fn detach(home: &Path) -> TeardownClock {
    let mut clock = TeardownClock::start();
    let lock = home.join("start.lock");
    let Ok(_held) = acquire_lock_within(&lock, TEARDOWN_LOCK_WAIT) else {
        clock.lap("lock");
        // Best-effort: the age-out path still recovers a stuck node. On the SIGNAL path say so on
        // stderr, because a silent skip is indistinguishable from "there was nothing to do"; a
        // clean exit stays quiet (it shares this function).
        if FATAL_SIGNAL.load(Ordering::SeqCst) != 0 {
            eprintln!(
                "jack: could not take the SAGE start lock within {:?} (another process is \
                 starting the node) — leaving the node for the next attacher to reclaim",
                TEARDOWN_LOCK_WAIT
            );
        }
        return clock;
    };
    clock.lap("lock");
    let Some(v) = read_sentinel_json(home) else {
        return clock;
    };
    let me = self_attacher();
    let mut live = live_attachers(&v);
    live.retain(|a| a != &me);
    if live.is_empty() {
        // #364: a short `jack -p` turn would otherwise stop the node seconds after genesis and the
        // chain would never reach app-v24 (each turn restarts the climb from a few blocks). While
        // first-time setup is pending, drop the claim but KEEP the node and its sentinel running;
        // the node's own pending-plan pump climbs to activation without a client attached, and the
        // next turn attaches to the same brain. Normal teardown resumes the moment the node reports
        // the companion admitted (or the setup cap expires, or the node stops answering).
        let setup_pending = first_setup_pending(home);
        clock.lap("first_setup");
        if setup_pending.is_some() {
            // This process is exiting; the child was spawned stdio-null with no parent-death
            // signal (#260), so it survives on its own until the next attacher's exit.
            hold_node(home, v, None);
            return clock;
        }
        // #364, the second hold: app-v24 has activated, so the node's OWN memory auto-voter can
        // commit what this turn just stored — but it polls every 2 s, and stopping the node the
        // instant this process exits leaves it nothing to vote in. A recall seconds later then
        // cold-boots one node per attempt, each shorter-lived than a single poll tick, so the row
        // strands at `proposed` and the read-back's `status='committed'` filter hides it (job
        // 141023: `row=(..., 'proposed', ...)`, `votes=(0,'')`, and the node already gone when
        // the gate probed it). Job 141339 shows why a single read is not enough: `pending_proposed`
        // is the voter's last 2 s SNAPSHOT, and the store turn's own write lands milliseconds
        // before this decision, so the read is 0 for a row that exists. `hold_for_votes` polls
        // across a tick before deciding, so a backlog written by THIS turn is seen.
        let now = unix_now();
        let hold_since = v.get("vote_hold_since").and_then(serde_json::Value::as_u64);
        let vote_hold = hold_for_votes(home, hold_since, now);
        clock.lap("vote_settle");
        if vote_hold {
            hold_node(home, v, Some(hold_since.unwrap_or(now)));
            return clock;
        }
        stop_locked(home, &v);
        clock.lap("stop");
    } else {
        let mut obj = into_object(v);
        obj.insert("attachers".into(), serde_json::Value::Array(live));
        let _ = write_sentinel_json(home, &serde_json::Value::Object(obj));
    }
    clock
}

/// `jack sage stop` — stop Jack's SAGE node and remove its sentinel: the EXPLICIT escape hatch
/// (#218 item 2). Unlike [`detach_on_exit`] this fires regardless of live attachers (the operator
/// asked for it), which is what makes a node whose last Jack was SIGKILLed reclaimable rather than
/// orphaned. Nothing to stop (no sentinel, or the pid is already gone) is a success, not an error.
///
/// # Errors
///
/// Only when the config home cannot be resolved or the start lock cannot be taken.
pub(crate) fn stop() -> Result<String, String> {
    let Some(home) = sage_home() else {
        return Err("no HOME/JACK_CONFIG_DIR to locate Jack's SAGE data root".into());
    };
    let lock = home.join("start.lock");
    let _held = acquire_lock(&lock)?;
    let Some(v) = read_sentinel_json(&home) else {
        return Ok("no Jack SAGE node to stop (no sentinel)".into());
    };
    let Some(pid) = v.get("pid").and_then(serde_json::Value::as_u64) else {
        let _ = std::fs::remove_file(sentinel(&home));
        return Ok("removed a malformed Jack SAGE node sentinel".into());
    };
    // Identity, not bare existence (#218 item 4): a dead node whose pid was RECYCLED by an
    // unrelated process must NOT be signalled — this is the escape hatch, so it is the last place
    // allowed to SIGTERM a stranger. `process_matches` is false for a dead pid and for a recycled
    // one (mismatched start time), so both collapse to the same safe "stale" outcome.
    let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
    let comm = v.get("comm").and_then(serde_json::Value::as_str);
    if !recorded_process_matches(pid, starttime, comm) {
        let _ = std::fs::remove_file(sentinel(&home));
        return Ok(format!(
            "removed a stale Jack SAGE node sentinel (pid {pid} was already gone)"
        ));
    }
    let live = live_attachers(&v).len();
    stop_locked(&home, &v);
    if live > 0 {
        Ok(format!(
            "stopped Jack's SAGE node (pid {pid}); detached {live} live attacher(s) by request"
        ))
    } else {
        Ok(format!("stopped Jack's SAGE node (pid {pid})"))
    }
}

/// The `jack` binary to run the watchdog with (#903).
///
/// Three sources, and the middle one is the one that matters. Under `cargo test` this process IS the
/// test binary (`target/debug/deps/cli-abcdef`), not `jack`, so `current_exe` alone would spawn
/// `cli-abcdef sage watch` — which the test binary does not parse, and the watchdog would silently
/// never run for exactly the tests that leak the most. A cargo test binary works around that by the
/// sibling rule: it lives one level below the binary under `deps/`, so `../jack` beside `deps/` is
/// the real thing. `CARGO_BIN_EXE_jack` is NOT consulted: it is a COMPILE-time `env!` and is absent
/// from the process environment at runtime.
///
/// `JACK_BIN` stays first, so a harness can point every child at one pinned copy rather than at a
/// path a rebuild replaces.
#[cfg(unix)]
fn watchdog_bin() -> Option<std::path::PathBuf> {
    if let Some(explicit) = std::env::var_os("JACK_BIN") {
        return Some(std::path::PathBuf::from(explicit));
    }
    let me = std::env::current_exe().ok()?;
    // `<target>/debug/deps/<test>` -> `<target>/debug/jack`. Only when `deps/` is really the parent,
    // so a shipped `bin/jack` (whose parent is not `deps`) is left alone and used as-is.
    if let Some(dir) = me.parent() {
        if dir.file_name().is_some_and(|n| n == "deps") {
            if let Some(sibling) = dir.parent().map(|p| p.join("jack")) {
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
    }
    Some(me)
}

/// Spawn the orphan watchdog for the node just started (#903), detached.
///
/// `node_pid` is the node this watchdog OWNS (#705): its identity, captured at spawn, is what the
/// watchdog later keys its exit on and what bounds the only node it may ever stop. It is not merely
/// a fallback any more.
///
/// Best-effort by design: a watchdog that could not start must not fail a start that succeeded, so
/// every failure is silent. The consequence of a missing watchdog is the pre-#903 behaviour (the
/// node is reaped by the ordinary teardown instead of by the backstop), which is a degradation, not
/// a break. It is NOT said on stderr for that reason: an operator cannot act on it, and the line
/// would appear on every start on a host where it happens.
#[cfg(unix)]
fn spawn_watchdog(home: &Path, unit: Option<&str>, node_pid: Option<u64>) {
    let Some(bin) = watchdog_bin() else {
        return;
    };
    spawn_watchdog_with(home, unit, node_pid, &bin);
}

/// [`spawn_watchdog`] with the binary chosen by the caller, so a test can point the spawn at a
/// stand-in without the process-global `JACK_BIN` that a parallel suite cannot set for one case.
#[cfg(unix)]
fn spawn_watchdog_with(home: &Path, unit: Option<&str>, node_pid: Option<u64>, bin: &Path) {
    let me = std::process::id();
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("sage")
        .arg("watch")
        .arg("--home")
        .arg(home)
        .arg("--parent-pid")
        .arg(me.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(st) = proc_starttime(u64::from(me)) {
        cmd.arg("--parent-start").arg(st.to_string());
    }
    if let Some(unit) = unit {
        cmd.arg("--unit").arg(unit);
    }
    // The node this watchdog OWNS (#705): its pid is what the watchdog keys its exit on and the
    // only pid it may ever signal. It is also the fallback for the removed-home case — the
    // sentinel that would be re-read lives INSIDE that home, so it is gone exactly when it is
    // most needed.
    if let Some(pid) = node_pid {
        cmd.arg("--node-pid").arg(pid.to_string());
    }
    // #903: `setsid` is what makes the watchdog outlive the shapes that kill the rest of the run.
    // Without it the child stays in THIS process group, so `kill -TERM -$PGID` — what a timeout
    // kill and a test harness do — takes the watchdog down at the same instant as the Jack it is
    // supposed to outlive, and the watchdog would only ever cover a clean exit. One syscall, and
    // SAFETY: `setsid` is async-signal-safe, so it is legal in the forked child before `exec`; it
    // can only fail by returning -1, which leaves the spawn working exactly as before.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: see above.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    // #923: record that a watcher of THIS node lives, so a later attach does not start a second
    // one. The pid must be the CHILD's, not this process's — the reader then asks whether that
    // process is still that process, and this process outlives its own spawn. Written from the
    // handle for that reason, and after `setsid` so the recorded pid is the session leader.
    if let Ok(child) = spawn_detached(&mut cmd) {
        jack_core::scratch::write_watcher(home, child.id());
    }
}

/// Windows has no `systemd-run` scope and no `SIGTERM`; the node is a child of this process there,
/// so the scope is the whole reason the watchdog exists. Absent rather than `cfg`-gated at the call
/// site keeps `spawn_and_wait` free of a `cfg`.
#[cfg(not(unix))]
fn spawn_watchdog(_home: &Path, _unit: Option<&str>, _node_pid: Option<u64>) {}

/// Make sure a watcher for the node in `home` LIVES, and start one if it does not (#923).
///
/// The gap this closes: a watcher is spawned by a START, so a node whose watcher died — killed, a
/// host tick, an OOM — had none at all, because nothing but another start would ever spawn one. A
/// lazy reaper only notices a node with nobody on it, so a node that keeps being attached to
/// outlives all its watchers and nothing ends it.
///
/// Called from the `already_running` branch of [`ensure`], where the start lock is ALREADY held for
/// the whole attach-or-start: two sessions attaching together therefore cannot both decide to start
/// one, and the attach path waits for no lock it does not already hold — the property that keeps
/// #200's first paint where it is.
///
/// The unit and the node pid come from the NODE RECORD, not from this process: this process did not
/// start that node, so it is not its owner, and the watcher must be able to stop the node it guards.
#[cfg(unix)]
fn arm_watcher_for_attach(home: &Path) {
    let Some(bin) = watchdog_bin() else {
        return;
    };
    arm_watcher_for_attach_with(home, &bin);
}

/// [`arm_watcher_for_attach`] with the watcher binary chosen by the caller, for a test.
#[cfg(unix)]
fn arm_watcher_for_attach_with(home: &Path, bin: &Path) {
    if jack_core::scratch::watcher_is_live(home, home) {
        return;
    }
    // The record says which node and which unit to guard, and is the normal answer.
    let from_record = read_sentinel_json(home);
    let (unit, node_pid) = match from_record {
        Some(v) => (scope_unit_of(home), pid_of(&v)),
        // #923 (5): NO record. The home is still here, so nothing removed it, and a node whose
        // sentinel was lost — an older build never wrote one, a crash between the spawn and the
        // write, an operator clearing the file — was unreachable for ever: the record lives INSIDE
        // the home, so both this arm and the watcher's own-gone test read "gone" from the same
        // absence, and no watcher was ever armed to end it. Take the node's identity from the
        // PROCESS instead: the live `sage-gui serve` that names this home. With no such process
        // there is nothing to guard.
        // #923 (7): a lost record does NOT stop the arm any more. It used to: a node with a client
        // was "in use", so nothing was armed. But "in use" is measured at one instant, and Jack
        // talks in short requests — between two of them there is no connection although the node is
        // in full use. Arming is cheap and the WATCHER is now the thing that decides, on all three
        // signals held for [`NODE_IDLE_QUIET`], so this may arm in every case. With no node of ours
        // there is still nothing to guard.
        None => {
            let Some(pid) = node_pid_for_home(home) else {
                return;
            };
            (scope_unit_of(home), Some(pid))
        }
    };
    spawn_watchdog_with(home, unit.as_deref(), node_pid, bin);
}

/// The config home a process carries, by the same rule a session itself resolves (#923 (7)).
///
/// Lifted out of the environment like [`config_home_from`], so a session that spells its home as a
/// bare `JACK_CONFIG_DIR` and one that only has `HOME` both answer, and both answer the way the
/// session's own resolution would.
#[cfg(unix)]
fn config_home_of(pid: u64) -> Option<PathBuf> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let mut dir = None;
    let mut home = None;
    for entry in raw.split(|byte| *byte == 0) {
        if let Some(value) = entry.strip_prefix(b"JACK_CONFIG_DIR=") {
            dir = Some(String::from_utf8_lossy(value).into_owned());
        } else if let Some(value) = entry.strip_prefix(b"HOME=") {
            home = Some(PathBuf::from(String::from_utf8_lossy(value).into_owned()));
        }
    }
    config_home_from(dir.as_deref(), home.as_deref())
}

/// Whether any live Jack session of ours keeps its state at the node home (or at the config home
/// that contains it) (#923 (7)).
///
/// The counter-sign that survives a request gap: Jack talks to a node in SHORT requests, so five
/// sessions using one node show no connection between two of them, while all five still wait here
/// with this home as their own. Either spelling counts as the same session, because both are it —
/// `~/.jack` *is* the config home whose `sage/` this is.
///
/// Our own pid is skipped: the watcher is not the session it guards. A zombie has no readable
/// environ, so it stops counting the moment it can no longer use anything.
#[cfg(unix)]
fn jack_session_for_home(home: &Path) -> bool {
    let Ok(target) = home.canonicalize() else {
        return false;
    };
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            return false;
        };
        if pid == u64::from(me) || !same_uid(pid) {
            return false;
        }
        // It has to BE a Jack, not merely carry the variable: a shell that exported the same home
        // is not a session.
        if !proc_argv(pid)
            .and_then(|argv| argv.first().cloned())
            .is_some_and(|first| {
                Path::new(&first)
                    .file_name()
                    .is_some_and(|name| name == "jack")
            })
        {
            return false;
        }
        let Some(theirs) = config_home_of(pid) else {
            return false;
        };
        let with_sage = theirs.join("sage");
        [theirs.as_path(), with_sage.as_path()]
            .iter()
            .any(|candidate| {
                candidate
                    .canonicalize()
                    .is_ok_and(|canonical| canonical == target)
            })
    })
}

#[cfg(not(unix))]
fn jack_session_for_home(_home: &Path) -> bool {
    false
}

/// The live `sage-gui serve` whose `SAGE_HOME` is `home`, if any (#923 (5)).
///
/// The fallback identity for a node with no sentinel. Same tests the leftover scan makes, minus the
/// `gone` one: the home is present by assumption here, so only "is this a node of ours, for this
/// home" has to be answered. Another uid's node is skipped for the same reason the scan spares it —
/// we cannot signal what we do not own.
#[cfg(unix)]
fn node_pid_for_home(home: &Path) -> Option<u64> {
    let entries = std::fs::read_dir("/proc").ok()?;
    entries.flatten().find_map(|entry| {
        let pid: u64 = entry.file_name().to_str()?.parse().ok()?;
        let argv = proc_argv(pid)?;
        if !looks_like_a_node(&argv) || !same_uid(pid) {
            return None;
        }
        let named = sage_home_of(pid)?;
        let named = if named.is_absolute() {
            named
        } else {
            std::fs::read_link(format!("/proc/{pid}/cwd"))
                .ok()?
                .join(named)
        };
        // Compare on the CANONICAL home: the attaching session resolves its own, and the node was
        // started with whatever spelling its owner had. A differently-spelled path to the same
        // directory is the same node, or the arm is missed for a spelling.
        (named.canonicalize().ok()? == home.canonicalize().ok()?).then_some(pid)
    })
}

#[cfg(not(unix))]
fn node_pid_for_home(_home: &Path) -> Option<u64> {
    None
}

/// Whether any client still has an ESTABLISHED connection to a socket `pid` is LISTENING on
/// (#923 (6)).
///
/// Jack attaches by the node's recorded ADDRESS, so a client is a peer on a listening port — which
/// is also why nothing in its environment can be asked: a session carries no `SAGE_HOME`, it carries
/// the URL. Solvable only on Linux; elsewhere the answer is "no client", which arms the watcher more
/// eagerly but never wrongly (the watcher's grace still covers a mid-turn gap).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn has_live_client(pid: u64) -> bool {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    let mut mine = Vec::new();
    for fd in fds.flatten() {
        if let Ok(target) = std::fs::read_link(fd.path()) {
            if let Some(inode) = target.to_str().and_then(|t| {
                t.strip_prefix("socket:[")
                    .and_then(|rest| rest.strip_suffix(']'))
            }) {
                mine.push(inode.to_string());
            }
        }
    }
    if mine.is_empty() {
        return false;
    }
    let row_inodes = |path: &str, wanted_state: &str| -> Vec<String> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .skip(1)
            .filter_map(|line| {
                let f: Vec<&str> = line.split_whitespace().collect();
                // Field 3 is the state (0A LISTEN, 01 ESTABLISHED), field 9 the inode.
                (f.len() > 9 && f[3] == wanted_state && mine.iter().any(|m| m == f[9]))
                    .then(|| f[9].to_string())
            })
            .collect()
    };
    // Our own listening sockets give the ADDRESSES a client could be on. A peer counts on one of
    // them, so an unrelated connection — one this pid opened itself, or a stranger's on the same
    // port NUMBER — is not read as a client.
    let mut listening = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        for inode in row_inodes(path, "0A") {
            if let Some(endpoint) = listen_endpoint_of(&inode) {
                listening.push(endpoint);
            }
        }
    }
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|path| {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        raw.lines().skip(1).any(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 10 || f[3] != "01" {
                return false;
            }
            // An ACCEPTED connection is our own socket, so its inode is in this process or it is
            // not ours: a stranger's row on the same port still carries a FOREIGN inode, which is
            // the whole point. (`mine` holds only sockets this pid actually owns.)
            if f[9] != "0" {
                return mine.iter().any(|m| m == f[9]);
            }
            // Inode 0 is a connection still sitting in the backlog: the kernel has no server socket
            // for it yet, so its row is the OPENER's and names our port as the REMOTE. Only the
            // exact address counts there — 127.0.0.2:<the same port> is a different endpoint.
            listening.iter().any(|endpoint| endpoint == f[2])
        })
    })
}

/// The `local_address` (address AND port) a listening socket's inode is bound to, as the raw
/// `/proc/net/tcp` spelling — the exact endpoint a backlog connection must name to count as a peer.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn listen_endpoint_of(inode: &str) -> Option<String> {
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in raw.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            // Field 9 is the BARE inode; `/proc/<pid>/fd` shows it as `socket:[<inode>]`, which is
            // why the caller has already stripped that down before getting here.
            if f.len() > 9 && f[3] == "0A" && f[9] == inode {
                return Some(f[1].to_string());
            }
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn has_live_client(_pid: u64) -> bool {
    false
}

/// The scope unit the node at `home` runs in, if the record names one (#923).
fn scope_unit_of(home: &Path) -> Option<String> {
    read_sentinel_json(home)?
        .get("scope")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

#[cfg(not(unix))]
fn arm_watcher_for_attach(_home: &Path) {}

/// How often the watchdog looks at its owner (#903). A second is quick enough that a test run does
/// not accumulate a node per case, and cheap enough that a long-lived node pays almost nothing: one
/// `stat` of a directory and one read of a `/proc` file per tick.
const WATCH_TICK: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a node with a LOST record must stay wholly quiet before it is ended (#923 (7)).
///
/// None of the three signals alone can answer "unused", and each fails in a way the others cover:
/// "no record" is also true for the tick in which a healthy record is rewritten, and a connection
/// is only an instant's fact because Jack talks to a node in short requests — between two of them
/// there is no connection although five sessions use it. So all three must have held WITHOUT A
/// BREAK for this long: no record, no connection seen in any tick, and no live Jack session of ours
/// whose config home is this node's. One counter-sign starts the time again.
///
/// Thirty minutes rather than the 120 s grace: the grace answers a node nobody is looking at, this
/// answers one that is merely between requests, and a fleet turn can be quiet for far longer than
/// two minutes. Being late costs a little memory; being early kills a node mid-work.
pub(crate) const NODE_IDLE_QUIET: std::time::Duration = std::time::Duration::from_secs(1800);
/// How long an owned node tolerates having no owner before it is stopped (#903).
///
/// Not zero, and the reason is the lifecycle this must not break: Jack DETACHES a node deliberately
/// and hands it to the next attacher (#218/#364), so "no Jack right now" is an ordinary state a
/// healthy node sits in — a short `jack -p` turn, a session between prompts. The bound only has to
/// be shorter than "morning after", because the failure being fixed is a node alive with no owner
/// for HOURS, wedging the host. Two minutes holds a first-setup climb (#364) and still reaps a
/// leaked fixture well inside one test run's tail.
pub(crate) const WATCH_ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// Is the node this watchdog was spawned for still the live node — i.e. still the node the sentinel
/// at `home` names (#705)?
///
/// `own_pid` is the node's pid at spawn and `own_start` its `starttime` then; together they are the
/// node's identity, not merely a liveness probe. The sentinel's `pid` + `starttime` must match BOTH,
/// and the process must still be alive, for the node to count as ours and still current. So this is
/// false once the node we were spawned for is gone (dead, or its pid recycled), or once a sentinel
/// names a DIFFERENT node — a restart, an operator stop, a wipe.
///
/// Returning true means the watchdog has nothing left to guard: the watchdog must exit. On main
/// before #705 there was no such question, and the shared home being permanent (a live attacher
/// always present) meant a watchdog outlived its node forever, leaking one per restart.
///
/// A missing sentinel is `true`: the ownership record is gone, so there is nothing left this
/// watchdog could legitimately stop (never a stranger by guess), and the removed-home fast path is
/// the caller's own check.
fn own_node_gone(home: &Path, own_pid: u64, own_start: Option<u64>) -> bool {
    let Some(v) = read_sentinel_json(home) else {
        return true; // no sentinel: nothing this watchdog could own
    };
    let pid = v.get("pid").and_then(serde_json::Value::as_u64);
    let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
    // A sentinel naming a DIFFERENT pid is a different node — a restart replaced ours, so ours is
    // gone whatever happened to it.
    if pid != Some(own_pid) {
        return true;
    }
    // Same pid: still OURS only while the sentinel's starttime matches ours AND that exact process
    // is alive (a recycled pid with a different starttime is a stranger, not our node). With no
    // starttime of our own — it could not be read at spawn — an identity claim is impossible, so
    // fall back to plain liveness on our pid rather than exit the watchdog on a guess.
    match own_start {
        Some(s) => starttime != Some(s) || !process_matches(own_pid, Some(s)),
        None => !process_matches(own_pid, None),
    }
}

/// Is the node at `home` still owned? Any one of these being LIVE means owned (#903):
///
/// * the **home exists** — `remove_dir_all` of a test scratch dir, or an operator clearing a data
///   root, takes the node's own state with it, so a node that keeps running is serving nothing;
/// * the **Jack that spawned the watchdog is alive** — compared by pid AND `starttime`, so a
///   recycled pid is not mistaken for the owner still being there (the identity rule
///   [`process_matches`] applies to the node itself);
/// * **any recorded attacher is alive** — and this is the one that is easy to get wrong. Jack
///   DETACHES a node deliberately and hands it to the next attacher (#218/#364), so the spawner
///   dying is NOT the node being orphaned: a reattach follows, or the node sits ready between a
///   user's turns. Judged on the spawner alone, the watchdog would stop a node another live Jack is
///   about to use. `live_attachers` already ages the list out with the same pid+starttime rule, so
///   a SIGKILLed attacher's stale claim cannot hold a leak open forever.
///
/// A missing sentinel (or a missing home, which takes the sentinel with it) is `true`: nothing left
/// to serve. This answers "is there anyone left who wants the node", NOT "is this watchdog still
/// relevant" — [`own_node_gone`] answers the latter, and `watch` asks it FIRST (#705), so a watchdog
/// whose own node has been replaced exits regardless of what the shared home still holds.
fn owner_is_gone(home: &Path, parent_pid: u32, parent_start: Option<&str>) -> bool {
    let Some(v) = read_sentinel_json(home) else {
        // No home, or no sentinel, is nothing to serve; a missing home is the commoner of the two.
        return true;
    };
    let start = parent_start.and_then(|s| s.trim().parse::<u64>().ok());
    !process_matches(u64::from(parent_pid), start) && live_attachers(&v).is_empty()
}

/// `jack sage watch` — the ORPHAN WATCHDOG (#903). Runs detached for one node's lifetime and stops
/// it once nothing owns it any more: see [`owner_is_gone`] for what "nothing" means.
///
/// **It keys on its OWN node, not on the shared home (#705).** The watchdog is spawned for one
/// node, so the FIRST thing each tick asks is [`own_node_gone`]: is the node the sentinel names
/// still OUR node (pid AND starttime)? The moment it is not — the node died, its pid was recycled,
/// or a restart put a different process in the sentinel — the watchdog EXITS, with no grace. The
/// shared home (`~/.jack/sage`) is permanent and always carries live attachers, so a watchdog that
/// keyed on the home + attachers never exited after its node was replaced and leaked one per
/// restart. [`own_node_gone`] is what makes the watchdog's lifetime the NODE's lifetime.
///
/// Only while our node is still the live node does [`owner_is_gone`] apply, and only for a
/// momentarily-unowned window: a healthy node between turns is excused for [`WATCH_ORPHAN_GRACE`]
/// and then stopped. And the stop never touches a node that is not ours — [`stop_orphan`] refuses
/// any pid that does not match this watchdog's node identity, so a stale watchdog cannot signal the
/// current node. The removed-home fast path is unchanged: a gone home is reaped in the same second.
///
/// **Why this process exists at all.** The node is started in its own `systemd-run --scope`
/// (#603), which is exactly why it is useful — the attacher's memory cap cannot OOM the brain — and
/// exactly why it leaks: the scope is outside the attacher's process tree, so the exit that does
/// the teardown ([`detach_on_exit`]) is one code path among many, and every path that skips it
/// (SIGKILL, a test harness, `remove_dir_all`) strands a node forever. 1,650 of them took the build
/// host down on 2026-12-09. A watchdog is the only shape that covers an uncatchable kill: it is a
/// separate process, so it does not need the owner to run anything on the way out.
///
/// This is a BACKSTOP, not the teardown. The ordinary paths still stop the node immediately via
/// [`detach_on_exit`]; the grace period here means a node is only ever reaped by the watchdog when
/// it has genuinely been left behind.
///
/// Exit 0 whether it stopped the node or found it already gone: a watchdog that failed because
/// there was nothing to do would be indistinguishable from one that failed to do something.
pub(crate) fn watch(
    home: &Path,
    parent_pid: u32,
    parent_start: Option<&str>,
    unit: Option<&str>,
    node_pid: Option<u64>,
    grace: std::time::Duration,
    idle: std::time::Duration,
) -> std::process::ExitCode {
    use std::process::ExitCode;
    // The node THIS watchdog owns (#705): pid and starttime at spawn. `own_start` is read from the
    // live node once by `proc_starttime`, so a recycled pid later can never match it. Without
    // `--node-pid` (an old watchdog spawned before #705) we cannot identify our node, so we fall
    // back to the pre-#705 gate — the shared home + attachers — rather than exit on a guess.
    let own = node_pid.map(|p| (p, proc_starttime(p)));
    let mut gone_for: Option<std::time::Instant> = None;
    // #923 (7): since when EVERY idle signal has held without a break, or `None` while one still
    // countersigns. Separate from `gone_for`, which is the ordinary owner grace.
    let mut idle_for: Option<std::time::Instant> = None;
    // #923: a watcher started by an ATTACH guards a node it did not start, so what it stops comes
    // from the node record, not from this process. Both are read once: the unit is a spawn-time
    // property and the record cannot name a different one later.
    let unit = unit.map(str::to_string).or_else(|| scope_unit_of(home));
    let unit = unit.as_deref();

    // #923 (3): the FIRST thing it does is read who is attached, and an unreadable record makes it
    // WAIT rather than decide. `owner_is_gone` folds "no sentinel" into "gone", which for a record
    // that is merely mid-rewrite would stop a node that is perfectly healthy — the one mistake a
    // backstop must not make. A missing HOME is not that case: it is not coming back, and it is the
    // test-suite shape, so that one still reaps at once.
    // #959 review (1): the wait has an END. Waiting only on the record looped for ever when a node
    // ended normally while its watcher started — the record is removed, the home stays a directory,
    // so neither arm of the old condition ever became true: one leaked process per time. Our own
    // node being gone is knowable without any record, and is the honest end.
    //
    // #959 review (2): that end only exists when there is an identity to ask. A watchdog started
    // without `--node-pid` (an old build, or `sage watch` typed by hand) has none, so the identity
    // arm can never fire for it and the wait needed an END of its own: the grace bounds it. An
    // unreadable record alone must still not stop a healthy node, so the grace is what decides
    // rather than the absence.
    let started = std::time::Instant::now();
    while read_sentinel_json(home).is_none() && home.is_dir() {
        if let Some((own_pid, own_start)) = own {
            if !process_matches(own_pid, own_start) {
                return ExitCode::SUCCESS;
            }
        }
        if started.elapsed() >= grace {
            // The grace is spent with no record. With an identity of our own, leave the wait and
            // let the main loop decide — `own_node_gone` exits at once on a still-absent record.
            // With none, the main loop would serve a SECOND grace for the same absence, so end
            // here: there is nothing left to guard and, with no record, nothing to stop.
            if own.is_none() {
                return ExitCode::SUCCESS;
            }
            break;
        }
        std::thread::sleep(WATCH_TICK);
    }
    // #923: a duty record, cleared on the way out so the next attach is not told a live watcher
    // exists when this one has just left. Written here rather than by the spawner because a
    // `sage watch` run by hand is a watcher too.
    let me = std::process::id();
    jack_core::scratch::write_watcher(home, me);
    loop {
        // #705: FIRST ask whether our OWN node is still the live node. If it is GONE (dead, pid
        // recycled) or is NO LONGER the sentinel's node (a restart replaced it), exit at once —
        // with no grace, and without stopping anything we do not own. The shared home and its
        // attachers are not ours to guard; keying on them was the leak this fixes. The ONE stop a
        // doomed watchdog still makes is the removed-home fast path: the home (taking the sentinel
        // with it) is gone, so stop the node we spawned for by its identity alone — which
        // `stop_orphan` identity-checks, so a recycled pid is never signalled.
        if let Some((own_pid, own_start)) = own {
            if own_node_gone(home, own_pid, own_start) {
                // #923 (6): `own_node_gone` folds "no record" into "gone", which is right for a node
                // that ENDED and wrong for one whose record was lost while it kept running — our
                // own process is still the very one we were armed for.
                let lost_record =
                    read_sentinel_json(home).is_none() && process_matches(own_pid, own_start);
                // #923 (7): a lost record alone does not end the node, and neither does one quiet
                // tick. Three signals, ALL of which must hold WITHOUT A BREAK for `idle`: no
                // record, no connection in ANY tick, and no live Jack session of ours keeping its
                // state here. A `TcpStream` lasts milliseconds while five sessions use a node, and
                // the record is absent for the instant it is rewritten, so each signal alone would
                // end a node in full use. Any counter-sign starts the time over.
                if lost_record {
                    if has_live_client(own_pid) || jack_session_for_home(home) {
                        idle_for = None;
                    } else {
                        let since = *idle_for.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= idle {
                            stop_orphan(home, unit, own);
                            jack_core::scratch::clear_watcher(home, me);
                            return ExitCode::SUCCESS;
                        }
                    }
                    // Guarded either way: the ordinary grace path below would reap a live node it
                    // read as ownerless, and it must not run while we are still counting.
                    std::thread::sleep(WATCH_TICK);
                    continue;
                }
                // The record is back, so the ordinary way resumes and a later loss starts afresh
                // (cleared below, after this branch). #923 (4): a watcher whose node is long gone
                // ends itself. The removed-home fast
                // path is a stop; with the home still here there is nothing left to guard, and a
                // watcher that stayed would answer "a watcher lives" for a node that ended.
                if !home.is_dir() || lost_record {
                    stop_orphan(home, unit, own);
                }
                jack_core::scratch::clear_watcher(home, me);
                return ExitCode::SUCCESS;
            }
            // #923 (7): a record that is BACK is itself a counter-sign — the node is the ordinary
            // shape again — so the quiet time starts over rather than resuming a stale count from
            // before the loss. Without this the accumulator survived every healthy period and the
            // next loss ended the node on its first quiet tick.
            idle_for = None;
        }
        if owner_is_gone(home, parent_pid, parent_start) {
            // A REMOVED HOME stops at once, with no grace: the grace exists to excuse an owner that
            // is briefly between turns, and a directory that is gone is not coming back. It is the
            // test-suite shape (`remove_dir_all` on the scratch dir) and it should be reaped in the
            // same second, not two minutes into the next test.
            if !home.is_dir() {
                stop_orphan(home, unit, own);
                jack_core::scratch::clear_watcher(home, me);
                return ExitCode::SUCCESS;
            }
            let since = *gone_for.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= grace {
                // Our node is still the sentinel's live node here (the `own_node_gone` check above
                // would have exited otherwise), so this stop targets the node we DO own.
                stop_orphan(home, unit, own);
                jack_core::scratch::clear_watcher(home, me);
                return ExitCode::SUCCESS;
            }
        } else {
            // The owner came back (a reattach after a restart): the grace starts over, so a node
            // that is briefly reclaimed is never stopped under a live Jack.
            gone_for = None;
        }
        std::thread::sleep(WATCH_TICK);
    }
}

/// Stop the node this watchdog was started for, by unit and then by pid (#903).
///
/// The unit is stopped first and the pid is the fallback: `systemctl --user stop` takes the whole
/// cgroup in one call, which is the only way to reach a node whose own handle is long gone.
///
/// **Only the node this watchdog OWNS may be signalled (#705).** A stale watchdog that fires must
/// never kill the CURRENT node — one it was not spawned for, which has its own watchdog. `own` is
/// this watchdog's node identity (pid + starttime at spawn). When `own` is `Some`, the sentinel's
/// pid is trusted ONLY if it matches `own`; if the sentinel names a different process, this refuses
/// to signal anything. When `own` is `None` (an old watchdog spawned without `--node-pid`), the
/// pre-#705 behaviour is kept: the sentinel's pid + starttime + comm are identity-checked as before.
///
/// The sentinel is re-read rather than relying on `own` alone because a restarted/removed home is
/// where the sentinel disappears first — it lives IN the home — so the spawn-time identity carries
/// the removed-home case.
///
/// **The UNIT is evidence, not a spawn-time fact, unless it was created here.** A start-spawned
/// watcher had the unit it made itself; an attach-armed one takes it from the node record
/// ([`scope_unit_of`]), so a record whose `scope` outlived its node would otherwise stop some other
/// node's live scope first. The recorded pid is what makes the unit trustworthy — it is already
/// identity-checked below — so the unit is used only while that pid really sits in it (#959 review,
/// L1). The pid path follows either way.
fn stop_orphan(home: &Path, unit: Option<&str>, own: Option<(u64, Option<u64>)>) {
    let from_sentinel = read_sentinel_json(home).and_then(|v| {
        let pid = v.get("pid").and_then(serde_json::Value::as_u64)?;
        let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
        let comm = v
            .get("comm")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        Some((pid, starttime, comm))
    });
    // The cgroup test needs a pid, so the unit stop moves below the read rather than staying first.
    // Only a unit that pid is in can be this node's.
    //
    // The pid comes from the record, else from `own` (#959 review). With the home REMOVED the record
    // is gone with it — that is the documented fast path, where the caller knows its own identity and
    // nothing else — and keying the unit stop on the record alone silently dropped the unit stop on
    // exactly that path. Then the managed engine stays in the dead node's cgroup and the next start
    // collides on the deterministic unit name (#749). The unit is checked against whichever pid we
    // have; only with neither is there nothing to check and so no unit stop.
    if let Some(unit) = unit {
        let target = from_sentinel
            .as_ref()
            .map(|(pid, _, _)| *pid)
            .or(own.map(|(pid, _)| pid));
        if target.is_some_and(|pid| unit_is_ours(pid, unit)) {
            stop_scope_unit(unit);
        }
    }
    // #705: when we know our OWN node identity, a sentinel naming a DIFFERENT node is not ours to
    // stop — refuse rather than signal the current node. Use our own identity as the stop target
    // (comm unknown; identity is pid + starttime). With no readable starttime for our own pid we
    // have no identity to check, so refuse rather than fall back to a bare liveness test that a
    // recycled pid would pass.
    let chosen = match own {
        Some((own_pid, own_start)) => match from_sentinel {
            Some((pid, starttime, comm)) if pid == own_pid && starttime == own_start => {
                (pid, starttime, comm)
            }
            _ if own_start.is_some() => (own_pid, own_start, None),
            _ => return,
        },
        // No own identity (pre-#705 watchdog): keep the old sentinel-first, then fallback shape.
        None => {
            let Some((pid, starttime, comm)) = from_sentinel else {
                return;
            };
            (pid, starttime, comm)
        }
    };
    let (pid, starttime, comm) = chosen;
    if !recorded_process_matches(pid, starttime, comm.as_deref()) {
        return;
    }
    // SAFETY: `kill` on a pid just matched by identity; a pid that died in between only gives ESRCH.
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

/// `jack sage wipe` — empty the brain under Jack's data root (§148 §5.3).
///
/// The contract is "the wipe command empties the brain, shown by a recall returning nothing where
/// it previously returned something" — so this REMOVES the state the node keeps, it does not hide
/// it behind a flag or a tombstone. Three things are deliberately KEPT, and the result names them:
///
/// * `bin/` — the bundled `sage-gui` the node is started from. Deleting it would strand the
///   install until `install.sh` ran again, which is not what emptying a brain asks for.
/// * `agent.key` — on the #335 layout this is the node's OWN Root key (the node minted it at
///   genesis); deleting it would make the next genesis a different node.
/// * `agents/jack/agent.key` — the user's ONE signing key (#238, operator ruling), now the
///   companion identity. Wiping memory must not force a re-mint: a fresh identity is a new user,
///   not a wiped brain. The rest of the node's per-identity `agents/` records are removed.
///
/// The node is stopped FIRST, under the same start lock [`ensure`]/[`stop`] use, and the wipe
/// **refuses** if the node is still answering on the address its own sentinel recorded — state is
/// never deleted out from under a live node. That check uses only the recorded address: with no
/// sentinel this function does not probe the documented fallback, because an unsentineled port may
/// belong to a foreign brain (never health-checked; see [`node_is_jacks`]).
///
/// A missing data root is an empty brain, so it is a success, not an error.
///
/// # Errors
///
/// When the config home cannot be resolved, the start lock cannot be taken, the node is still
/// answering after the stop, or an entry cannot be removed. In the last two cases the brain is
/// left as it was as far as the failed entry is concerned — the message names the entry.
pub(crate) fn wipe() -> Result<String, String> {
    let Some(home) = sage_home() else {
        return Err("no HOME/JACK_CONFIG_DIR to locate Jack's SAGE data root".into());
    };
    jack_config::create_private_dir_all(&home)
        .map_err(|e| format!("create {}: {e}", home.display()))?;
    let lock = home.join("start.lock");
    let _held = acquire_lock(&lock)?;

    // Stop first. The recorded address is captured before the sentinel is removed, so the check
    // after the stop names exactly the port Jack started — never the fallback, which may be
    // somebody else's brain.
    let mut stopped = "no Jack SAGE node was running".to_string();
    if let Some(v) = read_sentinel_json(&home) {
        let addr = v.get("addr").and_then(serde_json::Value::as_str);
        stop_locked(&home, &v);
        if let Some(addr) = addr {
            let parsed = addr.parse::<SocketAddr>().ok();
            let still_up = parsed.is_some_and(|a| {
                TcpStream::connect_timeout(&a, Duration::from_millis(400)).is_ok()
            });
            if still_up {
                return Err(format!(
                    "refusing to wipe: Jack's SAGE node is still answering on {addr} after the \
                     stop; the brain was left intact"
                ));
            }
        }
        stopped = match addr {
            Some(addr) => format!("stopped the node recorded at {addr}"),
            None => "stopped the node".to_string(),
        };
    }

    let mut removed = 0usize;
    let mut preserved: Vec<String> = Vec::new();
    let entries = std::fs::read_dir(&home).map_err(|e| format!("read {}: {e}", home.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.as_ref() == "bin" || name.as_ref() == "agent.key" {
            preserved.push(name.into_owned());
            continue;
        }
        // #335: `agents/` holds the node's per-identity records AND the companion signing key. Keep
        // the key, remove the node state around it.
        if name.as_ref() == "agents" {
            if prune_agents_dir(&home)? {
                preserved.push("agents/jack/agent.key".into());
            }
            continue;
        }
        // The start lock is HELD by this process for the whole wipe; unlinking it would hand the
        // mutual exclusion away halfway through the removal it protects.
        if name.as_ref() == "start.lock" {
            continue;
        }
        remove_path(&path)?;
        removed += 1;
    }
    preserved.sort();
    let preserved = if preserved.is_empty() {
        "nothing else was there to keep".to_string()
    } else {
        format!("kept {}", preserved.join(", "))
    };
    Ok(format!(
        "wiped the brain at {}: {stopped}, removed {removed} entries, {preserved}",
        home.display()
    ))
}

/// Remove a file or a directory tree, naming the entry on failure.
fn remove_path(path: &Path) -> Result<(), String> {
    let outcome = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    outcome.map_err(|e| format!("remove {}: {e}", path.display()))
}

/// #335: clear the node's per-identity records under `<home>/agents/` while keeping ONLY the
/// companion signing key at `agents/jack/agent.key`. Returns whether that key was kept.
fn prune_agents_dir(home: &Path) -> Result<bool, String> {
    let agents = home.join("agents");
    let keep = companion_key_path(home);
    let keep_jack = keep.is_file();
    let Ok(entries) = std::fs::read_dir(&agents) else {
        return Ok(false);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == companion_key_dir(home) && keep_jack {
            // Keep the companion directory but drop anything beside the key.
            if let Ok(inner) = std::fs::read_dir(&path) {
                for child in inner.flatten() {
                    let child = child.path();
                    if child != keep {
                        remove_path(&child)?;
                    }
                }
            }
            continue;
        }
        remove_path(&path)?;
    }
    Ok(keep_jack)
}

/// Stop the node recorded in `v` and remove the sentinel. Assumes the start lock is held.
///
/// When THIS process spawned the node its `Child` handle is used so the exit is **reaped** (no
/// zombie, no reparent to `systemd --user`); otherwise the pid is signalled directly and reaping is
/// left to the node's real parent (for an orphan, `systemd`).
fn stop_locked(home: &Path, v: &serde_json::Value) {
    if let Some(pid) = v.get("pid").and_then(serde_json::Value::as_u64) {
        // Only signal a pid that is still the recorded node (#218 item 4); a recycled pid is not
        // ours to kill. The sentinel is removed either way.
        let starttime = v.get("starttime").and_then(serde_json::Value::as_u64);
        if process_matches(pid, starttime) {
            let child = take_child().filter(|c| u64::from(c.id()) == pid);
            stop_pid(pid, child);
        }
    }
    // The scope UNIT is deliberately left loaded: the node's managed engine lives in it and is
    // SAGE's to stop (the comment below), so stopping the cgroup here would kill an engine that
    // must outlive Jack. The name cannot collide any more — it carries a per-start stamp (#749).
    stop_embed_locked(v);
    // #505: Jack's OWN GPU reranker is reaped with this node. SAGE's managed sidecar is still
    // untouchable: it lives on 8082, is shared with the operator's node, and `owner` is what tells
    // the two apart.
    stop_rerank_locked(v);
    // #436 S3 route (a): the judge and its Ollama are SAGE's, shared per device with the
    // operator's own node. Jack never stops them; SAGE owns their lifecycle and probes/restarts
    // the managed runtime itself.
    let _ = std::fs::remove_file(sentinel(home));
}

/// Stop the local embedding server that belongs to the node (#227), under the same rule as the
/// node: only a pid whose identity still matches the record is signalled. When THIS process owns
/// the child it is `stop`ped (kill + wait, so it is reaped); an attacher that merely joined the
/// node signals the recorded pid and leaves reaping to the orphan's real parent.
fn stop_embed_locked(v: &serde_json::Value) {
    let Some(embed) = v.get(EMBED_KEY) else {
        return;
    };
    let Some(pid) = embed.get("pid").and_then(serde_json::Value::as_u64) else {
        return;
    };
    let starttime = embed.get("starttime").and_then(serde_json::Value::as_u64);
    if !process_matches(pid, starttime) {
        return;
    }
    match take_embed_local().filter(|s| u64::from(s.pid().unwrap_or(0)) == pid) {
        Some(server) => {
            let _ = server.stop();
        }
        None => stop_pid(pid, None),
    }
}

/// Stop Jack's OWN reranker recorded in `v` (#505), under the same pid + start-time rule.
///
/// Only a record whose `owner` is `"jack"` is touched. SAGE's managed sidecar (loopback 8082,
/// shared with the operator's node) has no such record and must never be signalled here.
fn stop_rerank_locked(v: &serde_json::Value) {
    let Some(rerank) = v.get(RERANK_KEY) else {
        return;
    };
    if rerank.get("owner").and_then(serde_json::Value::as_str) != Some("jack") {
        return;
    }
    let Some(pid) = rerank.get("pid").and_then(serde_json::Value::as_u64) else {
        return;
    };
    let starttime = rerank.get("starttime").and_then(serde_json::Value::as_u64);
    if !process_matches(pid, starttime) {
        return;
    }
    match take_rerank_local().filter(|s| u64::from(s.pid().unwrap_or(0)) == pid) {
        Some(server) => {
            let _ = server.stop();
        }
        None => stop_pid(pid, None),
    }
}

/// Take (if any) the `sage-gui` child this process spawned.
fn take_child() -> Option<Child> {
    NODE_CHILD.lock().ok().and_then(|mut g| g.take())
}

/// Stop `pid`: SIGTERM, wait up to ~3s, then SIGKILL, waiting for it to disappear. When `child` is
/// this process's own handle it is `wait`ed so it is reaped; otherwise disappearance is polled with
/// [`is_alive`] (procfs on Linux, `kill(pid, 0)` elsewhere — #357 S3).
fn stop_pid(pid: u64, mut child: Option<Child>) {
    terminate_gracefully(pid);
    match child.as_mut() {
        Some(c) => {
            for _ in 0..20 {
                // `try_wait` reaps the child once it has exited.
                if matches!(c.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        None => {
            for _ in 0..20 {
                if !is_alive(pid) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            terminate_forcefully(pid);
            for _ in 0..20 {
                if !is_alive(pid) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
}

/// Ask `pid` to stop. Unix sends `SIGTERM`, which the node's own handler can act on.
#[cfg(unix)]
fn terminate_gracefully(pid: u64) {
    // See `is_alive`: a pid above `i32::MAX` would be read as a process GROUP, so refuse it.
    if pid <= i32::MAX as u64 {
        // SAFETY: a signal to one pid; failure (already gone, not ours) is ignored below.
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

/// Windows has no `SIGTERM` and no portable graceful equivalent for a process this one did not
/// spawn (`GenerateConsoleCtrlEvent` only reaches a shared console group), so termination is
/// abrupt there — the same disposition `Child::kill` has on both platforms.
#[cfg(windows)]
fn terminate_gracefully(pid: u64) {
    terminate_forcefully(pid);
}

/// Stop `pid` without asking. Unix `SIGKILL`; Windows `TerminateProcess`.
#[cfg(unix)]
fn terminate_forcefully(pid: u64) {
    if pid <= i32::MAX as u64 {
        // SAFETY: a signal to one pid; failure (already gone, not ours) is ignored below.
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

#[cfg(windows)]
fn terminate_forcefully(pid: u64) {
    if let Some(p) = win_process::open(pid, true) {
        win_process::terminate(&p);
    }
}

/// The Windows process handle and the two probes `/proc` used to answer: liveness (an exit code
/// of `STILL_ACTIVE`) and the creation time (the recycled-pid discriminator). A handle is closed
/// on drop, so an unsuccessful probe never leaks one.
#[cfg(windows)]
mod win_process {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, TerminateProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    /// An owned process handle. `OpenProcess` returns null on failure, so a `Proc` always owns a
    /// real handle.
    pub struct Proc(HANDLE);

    impl Drop for Proc {
        fn drop(&mut self) {
            // SAFETY: `self.0` came from `OpenProcess` and is closed exactly once, here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Open `pid`, optionally with the right to terminate it. `None` covers both "no such process"
    /// and "this process may not open it" — callers treat both as "not ours to touch".
    pub fn open(pid: u64, terminate: bool) -> Option<Proc> {
        let pid = u32::try_from(pid).ok()?;
        let access = if terminate {
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION
        } else {
            PROCESS_QUERY_LIMITED_INFORMATION
        };
        // SAFETY: the arguments are plain scalars; the returned handle is owned by `Proc`.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            None
        } else {
            Some(Proc(handle))
        }
    }

    /// Whether the process is still running: `GetExitCodeProcess` reports `STILL_ACTIVE` for a
    /// live process and its exit code once it has ended.
    pub fn alive(p: &Proc) -> bool {
        let mut code: u32 = 0;
        // SAFETY: `p.0` is a live handle and `code` is a valid out-parameter.
        let ok = unsafe { GetExitCodeProcess(p.0, std::ptr::from_mut(&mut code)) };
        ok != 0 && code == STILL_ACTIVE as u32
    }

    /// The process creation time as 100 ns intervals since 1601, folded into one `u64`.
    pub fn start_time(p: &Proc) -> Option<u64> {
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exited = created;
        let mut kernel = created;
        let mut user = created;
        // SAFETY: `p.0` is a live handle and each of the four out-parameters is a distinct,
        // writable `FILETIME`.
        let ok = unsafe {
            GetProcessTimes(
                p.0,
                std::ptr::from_mut(&mut created),
                std::ptr::from_mut(&mut exited),
                std::ptr::from_mut(&mut kernel),
                std::ptr::from_mut(&mut user),
            )
        };
        if ok == 0 {
            return None;
        }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// Terminate the process. Failure (it exited first) is not an error for a stop path.
    pub fn terminate(p: &Proc) {
        // SAFETY: `p.0` is a live handle opened with `PROCESS_TERMINATE`.
        unsafe {
            TerminateProcess(p.0, 1);
        }
    }
}

/// The `SocketAddr` a Jack address binds, tolerating the `tcp://` scheme the CMT vars carry.
fn bind_addr(addr: &str) -> Option<SocketAddr> {
    addr.strip_prefix("tcp://").unwrap_or(addr).parse().ok()
}

/// Start the node, assuming the start lock is ALREADY held by the caller ([`ensure`]).
///
/// #195: ports are SELECTED FRESH each attempt. Between probing a free port and `sage-gui` binding
/// it, something else can take it — so a failed start retries with a NEW selection, bounded, and
/// exhaustion fails with a NAMED error (never a 30s timeout hiding the cause).
fn start_locked(
    home: &Path,
    rerank_max_candidates: u32,
    judge_library: Option<&str>,
    judge_model: &str,
    rerank: Option<&RerankTarget>,
) -> Result<(), String> {
    let bin = find_bin(home).ok_or_else(|| {
        format!(
            "Jack's SAGE node binary (sage-gui) was not found: set JACK_SAGE_BIN or run \
             install.sh (expected at {})",
            home.join("bin").join("sage-gui").display()
        )
    })?;
    jack_config::create_private_dir_all(home)
        .map_err(|e| format!("create {}: {e}", home.display()))?;

    // #695: THE MANDATORY PRE-UPGRADE SNAPSHOT, before the child ever opens the database.
    //
    // v11.25.12 repacks every embedding vector on first start, and an older binary cannot read the
    // result — there is no downgrade path. So this runs BEFORE the first spawn, and a failure
    // ABORTS the start: better a node that did not come up than a brain with no way back.
    //
    // The decision needs the version the binary reports and the version the sentinel says last
    // opened the data dir. An unknown binary version is passed as "unknown", which forces the
    // snapshot rather than assuming it is a first start: a spare copy costs megabytes, a missing
    // one costs the whole memory.
    let incoming_version = node_binary_version(&bin).unwrap_or_else(|| "unknown".to_string());
    // #858: read from the DURABLE record, not the sentinel. The sentinel is deleted on every stop,
    // so reading it here made every start look like an upgrade from "unknown" and snapshotted each
    // time — the accumulation this issue reports.
    let previous_version = crate::sage_db_snapshot::recorded_version(home);
    match crate::sage_db_snapshot::take_before_upgrade(
        home,
        previous_version.as_deref(),
        &incoming_version,
        unix_now(),
    ) {
        Ok(crate::sage_db_snapshot::Snapshot::NotNeeded) => {}
        Ok(crate::sage_db_snapshot::Snapshot::Taken { path }) => {
            // Printed, not only logged: the operator must know where the rollback point is without
            // having to ask, and it is never pruned automatically.
            let line = format!(
                "jack: pre-upgrade snapshot of the node database taken at {} (from {} to {}); it is \
                 never deleted automatically — restore it only with the node stopped",
                path.display(),
                previous_version.as_deref().unwrap_or("unknown"),
                incoming_version
            );
            jack_provider::debug::log(&line);
            if !SCREEN_OWNED.load(Ordering::Relaxed) {
                eprintln!("{line}");
            }
        }
        Err(e) => return Err(e),
    }

    let mut last = String::new();
    let mut tried = String::new();
    for _ in 0..START_ATTEMPTS {
        let ports = select_ports()?;
        tried = ports.describe();
        match spawn_and_wait(
            home,
            &bin,
            ports,
            rerank_max_candidates,
            judge_library,
            judge_model,
            rerank,
        ) {
            Ok(()) => {
                // The binary opened (and migrated) the database: that is the fact the NEXT start
                // reads to decide whether it is an upgrade. Recorded only on success, so a run
                // that dies part-way keeps the old value and snaps again next time.
                record_node_version(home, &incoming_version);
                // #858: and durably, since the sentinel this also writes is deleted on every stop
                // and would otherwise be the only record.
                crate::sage_db_snapshot::record_version(home, &incoming_version);
                return Ok(());
            }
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

/// Apply SAGE's memory-gate contract to a node build (#436 S3 route (a)).
///
/// The gate is Jack's **opt-in**, and SAGE builds its OWN local judge from
/// `SAGE_LOCAL_JUDGE_MODEL` against SAGE's managed Ollama. `SAGE_HUNCH_URL` /
/// `SAGE_HUNCH_INCLUDE_DOMAINS` name a judge SERVICE instead (SAGE's documented precedence), so
/// they are removed: the gate Jack enables is the managed one, and [`reconcile_judge`] reads what
/// the node actually built. With the switch OFF every one of the three is removed, so a launch
/// environment that carries them cannot turn the gate on behind Jack's back.
///
/// `enabled` is a parameter rather than a process-env read so both arms are a unit test instead of
/// a race under the parallel harness.
///
/// #505 — GPU first, CPU only for a judge that does not fit. `judge_library` is the placement's
/// answer: `cpu`, a CUDA runner name by compute capability, the operator's explicit
/// `OLLAMA_LLM_LIBRARY`, or `None` when the device inventory was unprobeable (then no library is
/// pinned and Ollama's own GPU-first autodetection applies). The value is carried by the node and
/// inherited by the managed Ollama (`internal/ollamad.childEnv` preserves it). With the gate off
/// the variable is REMOVED, so a launch environment cannot pin a judge behind Jack's back.
///
/// `judge_model` is the tag SAGE should build: [`judge_server::JUDGE_MODEL`] (auto-fit) on the
/// first boot and whenever the judge is not placed on a GPU, or
/// [`judge_server::JUDGE_GPU_MODEL`] after the derived explicit-offload tag has been created and
/// the node is restarted onto it (#505). It is an input because the restart path must carry the
/// choice; the FIRST boot always carries the stock tag, since the managed Ollama has not answered
/// yet and the derived tag may not exist.
///
/// #474 — the judge's cost. SAGE starts the managed Ollama and its runner; Jack supplies only what
/// the node passes down to them. Two knobs, verified in the sources that read them:
/// `OLLAMA_KEEP_ALIVE=-1` (Ollama's server default would unload the ~1 GB judge after 5m, and
/// SAGE's judge request carries no keep_alive; `-1` is the runtime's own "never unload", raised
/// from `30m` by #798 because an idle half hour reloaded the judge inside a caller's too-short
/// budget and the load died with that caller) and `LLAMA_ARG_THREADS=4` (llama.cpp's env form of
/// `-t`, inherited by Ollama's `llama-server`; Ollama has no thread env of its own). Both live in
/// `apply_judge_env` because they belong to the judge, not the embedder, and neither is set with
/// the gate off, so an operator's own values are inherited untouched. `LLAMA_ARG_THREADS` is a
/// node-environment knob, so a SAGE-managed reranker that THIS node spawns (a llama.cpp sidecar,
/// `internal/rerankd`) also inherits the cap; a reranker already running as the device's shared
/// sidecar keeps the environment it was launched with.
fn apply_judge_env(
    cmd: &mut Command,
    enabled: bool,
    judge_library: Option<&str>,
    judge_model: &str,
) {
    if enabled {
        cmd.env(judge_server::LOCAL_JUDGE_MODEL_ENV, judge_model)
            .env(
                judge_server::OLLAMA_KEEP_ALIVE_ENV,
                judge_server::OLLAMA_KEEP_ALIVE,
            )
            .env(
                judge_server::LLAMA_ARG_THREADS_ENV,
                judge_server::JUDGE_THREADS,
            )
            // #603: the judge's RESIDENT SIZE, not just its duration. The two knobs above bound
            // how long it stays and how many cores it may use; neither bounds how much memory it
            // takes while loaded. These do: one parallel slot (SAGE asks one verdict at a time)
            // and a fixed context window, so the KV cache is `1 x 4096` by construction instead
            // of Ollama's VRAM-derived default.
            .env(
                judge_server::OLLAMA_NUM_PARALLEL_ENV,
                judge_server::JUDGE_NUM_PARALLEL,
            )
            .env(
                judge_server::OLLAMA_CONTEXT_LENGTH_ENV,
                judge_server::JUDGE_CONTEXT_LENGTH,
            );
        match judge_library {
            Some(library) => {
                cmd.env(judge_server::OLLAMA_LLM_LIBRARY_ENV, library);
            }
            // Unprobeable inventory: pin nothing. An inherited value would be an operator's own
            // explicit choice, but that is already carried in `judge_library` (the overrides are
            // read from this process's environment); with none, Ollama autodetects.
            None => {
                cmd.env_remove(judge_server::OLLAMA_LLM_LIBRARY_ENV);
            }
        }
    } else {
        cmd.env_remove(judge_server::LOCAL_JUDGE_MODEL_ENV)
            .env_remove(judge_server::OLLAMA_LLM_LIBRARY_ENV)
            // #603: with the gate off the engine is not the judge's, so a bound sized for the
            // judge must not be forced on whatever the operator runs there.
            .env_remove(judge_server::OLLAMA_NUM_PARALLEL_ENV)
            .env_remove(judge_server::OLLAMA_CONTEXT_LENGTH_ENV);
    }
    cmd.env_remove("SAGE_HUNCH_URL")
        .env_remove("SAGE_HUNCH_INCLUDE_DOMAINS");
}

/// The rerank pool cap for the RERANKER's own placement tier (#451).
///
/// A GPU-placed reranker may score the full ask (40 candidates); a CPU-placed or unverified one
/// takes the conservative CPU bound (10), the only value measured to fit SAGE's 2000 ms default on
/// this fleet's CPU tier. The EMBEDDER's tier is deliberately NOT consulted: it is a different
/// model, and a box can place the embedder on the GPU while the reranker stays on the CPU.
fn rerank_max_candidates_for(rerank_target: Target) -> u32 {
    match rerank_target {
        Target::Gpu => RERANK_MAX_CANDIDATES_GPU,
        Target::Cpu | Target::Unverified => RERANK_MAX_CANDIDATES_CPU,
    }
}

/// A stable 64-bit id for THIS install, derived from its data root (#603).
///
/// The scope unit name has to differ per install — two Jack installs on one host each run their own
/// node, and a shared unit name would put both in one cgroup, so a cap set for one would OOM the
/// other. The data root is the thing that already distinguishes installs (every other isolation
/// decision keys on it), so the id is FNV-1a over its string form: no dependency, deterministic
/// across runs and hosts, and short enough to read in `systemctl --user list-units`. It is an
/// IDENTIFIER, not a hash in any security sense; nothing is authenticated with it.
///
/// Compiled on EVERY target, unlike the cap/oom knobs: [`spawn_and_wait`] is common code and calls
/// [`node_scope_unit_name`], which calls this, on the path that builds the sentinel. A `#[cfg(unix)]`
/// here would not compile under the `windows-msvc-check` row, which grades `jack-cli` for
/// `x86_64-pc-windows-msvc`.
fn install_id(home: &Path) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for byte in home.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// The systemd `--user` scope unit a node start runs in (#603, #749). Fixed width hex so the name
/// sorts and reads uniformly; the `.scope` suffix is what `systemd-run --scope` creates.
///
/// The install id identifies WHICH install the unit belongs to, and the start stamp makes the unit
/// unique per start. That second half is #749: the name used to be purely a function of the data
/// root, so a restart — an ordinary step after the judge is installed — reused the name of the unit
/// it had just stopped, and `systemd-run` rejected it with `Unit ... already exists`. Whether a
/// stopped transient unit still reserves its name depends on the systemd and on whether anything
/// (the node's managed engine) is still inside the cgroup; a unique name does not have to care.
///
/// Also compiled on every target, for the same reason as [`install_id`]: [`spawn_and_wait`] names
/// the unit for the sentinel whether or not a scope could be applied. On Windows nothing consumes
/// the name (the wrap is `None` and the sentinel records `null`), but computing it unconditionally
/// keeps the sentinel-building code free of a `cfg` and keeps the field's type the same everywhere.
fn node_scope_unit_name(home: &Path) -> String {
    /// Distinguishes two starts that share a timestamp, which a coarse clock makes routine: a
    /// restart is issued immediately after the stop it follows. Monotonic within the process, and
    /// combined with the clock it is unique across processes too.
    static START_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = START_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "{NODE_SCOPE_UNIT_PREFIX}-{:016x}-{stamp}-{seq}.scope",
        install_id(home)
    )
}

/// Wrap `payload` in a `systemd-run --user --scope` invocation so the node is placed in its OWN
/// cgroup rather than inheriting the attacher's (#603).
///
/// **Why a wrapper and not a cgroup call of our own.** `fork`/`exec` puts the node wherever the
/// spawning Jack already is — under a Jack session owned by a `MemoryMax`-capped unit, that is the
/// SESSION's cgroup, so the session's cap applies to the node and the session can OOM the brain it
/// depends on. `systemd-run --scope` is the supported way to move a process you are about to start
/// into a new transient unit.
///
/// **The pid stays correct, and that is load-bearing.** Teardown in this module is entirely
/// pid-based (`NODE_CHILD`, `stop_pid`, `terminate_gracefully`), and the sentinel records
/// `child.id()`, so the wrap is only safe if `Command::spawn`'s child IS the node. Measured on
/// systemd 259: under `--scope` the tool `exec`s into the payload rather than forking a child and
/// waiting, so the child pid of `systemd-run` and the node's own pid are the same process, and its
/// `/proc/<pid>/cgroup` is the new `…/jack-sage-node-<id>.scope`. (`--scope` does wait for the
/// payload to exit, which is why this must NOT be spawned through `Command::output()` or waited on
/// before readiness — [`spawn_detached`] takes the child handle and returns immediately, exactly as
/// it already did, and `wait_ready` polls the node's own port.)
///
/// Every parameter that decides the outcome is INJECTED (`bin`, `unit`, `cap`, `oom`) for the same
/// reason [`apply_judge_env`] takes `enabled` as an argument: a unit test asserts the exact argv
/// without a user systemd manager, without a live node, and without depending on the PATH of the
/// machine running the test.
///
/// **The payload's environment is carried across — with the right reason.** A `--scope` DOES
/// inherit the caller's environment (the tool execs the payload in place), so nothing is lost if it
/// is omitted; but inheriting is exactly what the payload's `env_remove`s exist to PREVENT. The
/// payload deliberately removes `SAGE_HUNCH_URL`/`_INCLUDE_DOMAINS`, and the judge triple's
/// `OLLAMA_LLM_LIBRARY` when the gate is off, so that a value in the LAUNCHER's environment cannot
/// redirect the node behind Jack's back (#436 S3). Replaying only the `env`s and leaning on
/// inheritance would hand every one of those a path back in. So each entry is replayed faithfully:
/// `Some(v)` sets it, `None` keeps the removal — the `env_remove`s are as load-bearing as the
/// `env`s.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn scope_command(
    payload: &Command,
    bin: &Path,
    unit: &str,
    cap: &str,
    oom: &str,
    oom_supported: bool,
    high: Option<&str>,
    zswap_max: Option<&str>,
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("--user")
        .arg("--scope")
        // `--quiet` keeps a start/stop transcript out of the node's captured stderr (`NODE_LOG`,
        // #451), which is a channel Jack reads SAGE's own degradation sentence from.
        .arg("--quiet")
        .arg(format!("--unit={unit}"))
        // `--collect` unloads the unit when its last process exits. Without it the transient unit
        // LINGERS, and because a start that never becomes ready is killed and retried under the
        // same fixed unit name, every retry then dies `Unit ... already exists` — so the retries
        // that exist to recover turn into three copies of the same collision.
        .arg("--collect");
    // Only where `systemd-run` accepts it, per [`oom_policy_supported`]: on a systemd that refuses
    // the assignment this one property costs the WHOLE scope, not just the policy.
    if oom_supported {
        cmd.arg(format!("--property=OOMPolicy={oom}"));
    }
    if cap != "none" {
        cmd.arg(format!("--property=MemoryMax={cap}"));
        // #916: reclaim BELOW the wall rather than only at it, and bound the compressed-page
        // charge that made the scope swap into the wall in the first place. Both are dropped with
        // the cap (`none`) and when the size does not parse, so they can never exceed `MemoryMax`.
        if let Some(high) = high {
            cmd.arg(format!("--property=MemoryHigh={high}"));
        }
        if let Some(zswap_max) = zswap_max {
            cmd.arg(format!("--property=MemoryZSwapMax={zswap_max}"));
        }
    }
    // `--` closes the options: everything after it is the payload's argv, so a payload argument
    // that happens to start with a dash can never be read as a `systemd-run` flag.
    cmd.arg("--").arg(payload.get_program());
    cmd.args(payload.get_args());
    for (key, value) in payload.get_envs() {
        match value {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    cmd
}

/// Whether this host's `systemd-run` accepts `--property=OOMPolicy=` on `--scope` (#749).
///
/// The property cannot be probed without spawning a unit, so support is read from the manager
/// version. Anything older omits it: the node still gets its own scope and its `MemoryMax`; only
/// the OOM policy falls back to systemd's own `stop` default. UNKNOWN is treated as UNSUPPORTED —
/// a version we could not read must not cost us the node. An explicit
/// [`NODE_SCOPE_OOM_POLICY_ENV`] overrides the probe either way: an operator who has SET a policy
/// is stating that this host can take it.
#[cfg(unix)]
fn oom_policy_supported() -> bool {
    if std::env::var_os(NODE_SCOPE_OOM_POLICY_ENV).is_some_and(|v| !v.is_empty()) {
        return true;
    }
    systemd_version().is_some_and(|version| version >= OOM_POLICY_MIN_VERSION)
}

/// The user manager's major version, or `None` when it cannot be read (#749).
///
/// `systemctl --version` opens with `systemd 249 (249.11-0ubuntu3.16)`: the second field is the
/// number. `output()` is safe here rather than a detached spawn — the command answers at once and
/// this runs once per start, before any node exists.
#[cfg(unix)]
fn systemd_version() -> Option<u32> {
    let bin = find_on_path("systemctl")?;
    let out = Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let first = String::from_utf8_lossy(&out.stdout);
    first
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// The node scope, or the reason there is none, when the node must be spawned the pre-#603 way
/// (#603, #854).
///
/// An `Err` here means "spawn unscoped", and [`spawn_and_wait`] names which reason on every start:
/// the operator opted out ([`NODE_SCOPE_DISABLE_ENV`]), there is no `systemd-run` on `PATH` (a
/// container, a minimal CI image, a non-systemd init), or the binary is there but this host has no
/// `--user` manager bus to reach it on (#854 — a WSL2 distro with systemd off, a container set).
/// Wrapping unconditionally would turn "no scope available" into "no node at all", so the fallback
/// is to the old behaviour — but LOUDLY, because a silent fallback here is exactly the failure mode
/// #603 exists to remove: the guarantee would be absent while every surface said otherwise. The
/// sentinel records the unit name as `null` in that case, so the absence is machine-readable too.
///
/// The bus is tested here, BEFORE the spawn, and that ordering is the whole #854 fix: a host with
/// `systemd-run` but no bus used to be discovered only when the scoped spawn died, three times, each
/// after a full [`START_TIMEOUT`] — 90 s and then no node. It is now one `stat` and a line saying so.
///
/// Path walking instead of `Command::new("systemd-run").spawn()`: an absolute path is chosen ONCE
/// here, so the decision (`do we have it?`) and the use (the path in the command) cannot disagree,
/// and a unit test can point `PATH` at a fixture directory to exercise both branches.
#[cfg(unix)]
fn node_scope_command(payload: &Command, home: &Path, unit: &str) -> Result<Command, ScopeSkip> {
    node_scope_command_with(payload, home, unit, user_bus_present())
}

/// The decision half of [`node_scope_command_with`]: opt-out, then binary, then bus (#854).
///
/// Split out purely so the three-way order is a unit test with no environment, no `PATH` and no
/// `/run/user`: the order IS the contract. An opt-out outranks everything (an operator decision is
/// not re-litigated against the host), and a missing binary is reported as a missing binary even
/// when no bus exists too — a host without `systemd-run` should send the reader looking for
/// `systemd-run`, not for a bus. `NoUserBus` is therefore the third and last reason, and can only
/// be reached when there IS a binary to run and nothing for it to talk to.
#[cfg(unix)]
fn scope_binary(
    opted_out: bool,
    bin: Option<PathBuf>,
    bus_present: bool,
) -> Result<PathBuf, ScopeSkip> {
    if opted_out {
        return Err(ScopeSkip::OptedOut);
    }
    let bin = bin.ok_or(ScopeSkip::NoSystemdRun)?;
    if !bus_present {
        return Err(ScopeSkip::NoUserBus);
    }
    Ok(bin)
}

/// [`node_scope_command`] with the bus answer INJECTED, so a unit test can drive both branches
/// without owning the process environment (two env-mutating tests would otherwise race).
///
/// Everything decided here is either a pure file/`PATH` fact or the injected `bus_present`; the
/// only environment reads left are the operator overrides, which a test simply does not set.
#[cfg(unix)]
/// A systemd size (`8G`, `512M`, `1073741824`) as bytes, or `None` for anything else (#916).
///
/// Deliberately narrow: only the suffixes `node_scope_command` and its operator override can
/// produce are understood (K/M/G/T, binary, as systemd reads them), plus a bare byte count. An
/// unparsable cap yields no derived property at all rather than a guessed one — a wrong
/// `memory.high` ABOVE `memory.max` is rejected by systemd and would cost the whole scope.
fn size_bytes(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    let last = trimmed.chars().last()?;
    let scale: u64 = match last.to_ascii_uppercase() {
        'K' => 1024,
        'M' => 1024 * 1024,
        'G' => 1024 * 1024 * 1024,
        'T' => 1024_u64.pow(4),
        // A suffix letter this parser does not know is a refusal, not a bare number: `8X` must not
        // read as 8 bytes.
        other if other.is_ascii_alphabetic() => return None,
        _ => 1,
    };
    let digits = if scale == 1 {
        trimmed
    } else {
        &trimmed[..trimmed.len() - 1]
    };
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(scale)
}

/// A derived share of `cap`, as a systemd size string, or `None` when `cap` is unparsable or
/// `none` (#916).
#[cfg(unix)]
fn share_of(cap: &str, numerator: u64, denominator: u64) -> Option<String> {
    let bytes = size_bytes(cap)?;
    if bytes == 0 {
        return None;
    }
    Some((bytes / denominator * numerator).to_string())
}

/// What one node scope is allowed: the cap, the OOM policy, and the two ratios derived from the cap.
///
/// Split out of [`node_scope_command_with`] so the REPAIR path (#101) issues exactly the numbers a
/// START would. Two formulas for "what may this scope use" is how a scope could be repaired onto
/// limits the launcher would never have set — and the defect here is precisely a scope whose live
/// limits disagree with what this Jack would create.
#[cfg(unix)]
struct NodeScopeLimits {
    /// The hard wall, as `systemd` spells it (`8G`, or `none` for no property at all).
    cap: String,
    /// The managed OOM policy.
    oom: String,
    /// The soft limit — a share of the cap, `None` when the cap cannot be divided.
    high: Option<String>,
    /// The zswap bound — a share of the cap, `None` on a systemd too old for the property.
    zswap_max: Option<String>,
}

/// Derive [`NodeScopeLimits`] from the operator's overrides (#101, #916).
///
/// Both shares are derived from the CAP, so an operator override that lowers or raises the cap keeps
/// them proportional, and `cap = none` drops them with it.
#[cfg(unix)]
fn node_scope_limits() -> NodeScopeLimits {
    let cap = std::env::var(NODE_SCOPE_MEMORY_MAX_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| NODE_SCOPE_MEMORY_MAX.to_string());
    let oom = std::env::var(NODE_SCOPE_OOM_POLICY_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| NODE_SCOPE_OOM_POLICY.to_string());
    let high = share_of(
        &cap,
        NODE_SCOPE_MEMORY_HIGH_NUMERATOR,
        NODE_SCOPE_MEMORY_HIGH_DENOMINATOR,
    );
    let zswap_max = systemd_version()
        .is_some_and(|v| v >= MEMORY_ZSWAP_MAX_MIN_VERSION)
        .then(|| {
            share_of(
                &cap,
                NODE_SCOPE_MEMORY_ZSWAP_MAX_NUMERATOR,
                NODE_SCOPE_MEMORY_ZSWAP_MAX_DENOMINATOR,
            )
        })
        .flatten();
    NodeScopeLimits {
        cap,
        oom,
        high,
        zswap_max,
    }
}

fn node_scope_command_with(
    payload: &Command,
    _home: &Path,
    unit: &str,
    bus_present: bool,
) -> Result<Command, ScopeSkip> {
    let bin = scope_binary(
        std::env::var_os(NODE_SCOPE_DISABLE_ENV).is_some(),
        find_on_path("systemd-run"),
        bus_present,
    )?;
    // One derivation, shared with the repair path (#101), so a repaired scope cannot land on limits
    // a start would never have chosen. `None` for a share is the "not emitted" signal.
    let limits = node_scope_limits();
    let mut command = scope_command(
        payload,
        &bin,
        unit,
        &limits.cap,
        &limits.oom,
        oom_policy_supported(),
        limits.high.as_deref(),
        limits.zswap_max.as_deref(),
    );
    if let Some(dir) = inferred_xdg_runtime_dir() {
        command.env("XDG_RUNTIME_DIR", dir);
    }
    Ok(command)
}

/// Bring a LIVE node scope onto the limits this Jack would have created it with (#101).
///
/// The scope is built once, by whichever `jack` performed the start. An UPGRADE cannot reach it:
/// the running node stays in a unit created by the old launcher, so a later fix to the limits — the
/// `memory.high` and `MemoryZSwapMax` of #916 — is on disk and simply not in force until something
/// restarts the node. Restarting costs a brain reload, so the properties are applied to the running
/// unit instead: `systemctl set-property` changes the cgroup immediately, no reload, no lost context.
///
/// **Measured, not compared against a written expectation.** `MemoryHigh=infinity` is the shape
/// #916 removed *because* it lets the scope run to the wall and swap before it ever reclaims, so
/// exactly that value — on the two properties that have a derived limit — is what is read and
/// repaired. A finite value of the operator's own is left alone: it is a decision, not a leftover.
///
/// Best-effort and silent on success. Callers report a failure; a host without a user manager, or a
/// unit already gone, must not fail the attach that already succeeded.
#[cfg(unix)]
fn apply_node_scope_limits(home: &Path) -> Result<(), String> {
    let Some(unit) = read_sentinel_json(home).and_then(|v| {
        v.get("scope")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    }) else {
        return Ok(());
    };
    let Some(systemctl) = find_on_path("systemctl") else {
        return Ok(());
    };
    fn read(unit: &str, systemctl: &std::path::Path, property: &str) -> Option<String> {
        let out = std::process::Command::new(systemctl)
            .args(["--user", "show", unit, "-p", property])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // `-p X` answers `X=value`; systemd's `infinity` is the spelling `memory.stat` shows as `max`.
        let value = text.trim().strip_prefix(property)?.strip_prefix('=')?;
        Some(value.trim().to_string())
    }
    let stale = |property: &str, limit: &str| {
        matches!(
            read(&unit, &systemctl, property).as_deref(),
            Some("infinity" | "max" | "0")
        )
        .then_some(limit.to_string())
    };
    let limits = node_scope_limits();
    let mut wanted: Vec<String> = Vec::new();
    if let Some(limit) = limits.high.as_deref().and_then(|l| stale("MemoryHigh", l)) {
        wanted.push(format!("MemoryHigh={limit}"));
    }
    if let Some(limit) = limits
        .zswap_max
        .as_deref()
        .and_then(|l| stale("MemoryZSwapMax", l))
    {
        wanted.push(format!("MemoryZSwapMax={limit}"));
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let out = std::process::Command::new(&systemctl)
        .arg("--user")
        .arg("set-property")
        .arg(&unit)
        .args(&wanted)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("could not repair the node scope: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "could not repair the node scope: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// The `oom_score_adj` a scope member that is NOT the node is demoted to (#28).
///
/// The scope's cap is shared, so when it is exhausted the kernel picks a victim inside it. The
/// judge is the biggest consumer (measured growing 1.8 → 4.8 GB) and losing it is the intended
/// outcome; losing the NODE takes recall to `keyword_only` fleet-wide, which is the #603 symptom
/// that outlived the cgroup fix. Measured on the operator host: the node and its judge both sat at
/// the default `200`, so nothing ranked them and the choice fell to size alone — the node was as
/// good a victim as the judge.
///
/// Unix-only, like its three readers: the ranking is `/proc` and cgroups, and the `-D warnings`
/// lint rows cannot take an unused const on the Windows target.
#[cfg(unix)]
const SCOPE_MEMBER_OOM_SCORE_ADJ: i32 = 1000;

/// The node's own `oom_score_adj` — the most protected value an UNPRIVILEGED process may set (#28).
///
/// `-500` would be further, but LOWERING the score needs `CAP_SYS_RESOURCE` and Jack runs as a
/// plain user: the write is refused and the value silently stays at `200`. So the node is left at
/// its default and the other members are RAISED to the maximum instead, which is unprivileged and
/// reaches a far wider margin than a failed negative write would have.
#[cfg(unix)]
const NODE_OOM_SCORE_ADJ: i32 = 200;

// Compile-time, not `#[test]`: both are facts about the two constants, so a wrong pair should fail
// the build rather than a test run — and `assert!` on constants inside a `#[test]` is what
// `clippy::assertions_on_constants` flags. The plausible bug this catches is a REVERSED comparison
// (demoting the node and protecting the judge reads as working code, and takes recall down exactly
// as it went down before the fix) and a NEGATIVE node value, which an unprivileged Jack cannot set.
#[cfg(unix)]
const _: () = assert!(NODE_OOM_SCORE_ADJ < SCOPE_MEMBER_OOM_SCORE_ADJ);
#[cfg(unix)]
const _: () = assert!(NODE_OOM_SCORE_ADJ >= 0);

/// Every pid currently in the unit's cgroup, or empty when it cannot be read (#28).
///
/// The cgroup path comes from the manager (`ControlGroup`) rather than a name walk, and the pids
/// come from `cgroup.procs` rather than a `comm` match: it is the cgroup, not a process name, that
/// defines the set the OOM killer is choosing among, and the node forks its judge into it.
#[cfg(unix)]
fn scope_member_pids(unit: &str) -> Vec<u32> {
    let Some(systemctl) = find_on_path("systemctl") else {
        return Vec::new();
    };
    let Ok(out) = Command::new(systemctl)
        .args(["--user", "show", unit, "-p", "ControlGroup"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(group) = text.trim().strip_prefix("ControlGroup=") else {
        return Vec::new();
    };
    if group.is_empty() {
        return Vec::new();
    }
    let Ok(procs) = std::fs::read_to_string(format!("/sys/fs/cgroup{group}/cgroup.procs")) else {
        return Vec::new();
    };
    procs
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .collect()
}

/// Write one `oom_score_adj`, reporting whether the kernel took it (#28).
#[cfg(unix)]
fn set_oom_score_adj(pid: u32, value: i32) -> bool {
    std::fs::write(format!("/proc/{pid}/oom_score_adj"), value.to_string()).is_ok()
}

/// Rank the scope's members so the OOM killer spends the JUDGE before the NODE (#28).
///
/// Best-effort and silent: it runs after the node is already serving, so an unreadable `/proc` must
/// not fail an attach that has succeeded. Returns how many pids were set, which a test can assert.
///
/// Called again on every judge (re)start rather than once: the judge is spawned by the NODE at a
/// time of its own choosing, so a single pass at readiness would miss it and leave the likeliest
/// victim ranked level with the node — the very tie this removes.
#[must_use]
#[cfg(unix)]
fn demote_scope_members_except(unit: &str, node_pid: u32) -> usize {
    let mut set = 0;
    for pid in scope_member_pids(unit) {
        // The node is written even though it already sits there: a no-op normally, and it restores
        // the value if anything has disturbed it.
        let value = if pid == node_pid {
            NODE_OOM_SCORE_ADJ
        } else {
            SCOPE_MEMBER_OOM_SCORE_ADJ
        };
        if set_oom_score_adj(pid, value) {
            set += 1;
        }
    }
    set
}

/// Rank a LIVE node's scope from its sentinel (#28) — the attach-side entry point.
///
/// An attacher never spawns anything, so it has no unit or pid of its own; both are in the sentinel
/// the starting Jack wrote. Re-ranking on attach matters because the judge is spawned by the NODE
/// after the owner's pass, and because an upgrade presents exactly here: an older `jack` started the
/// node, so the ranking the new code wants is not in force until something applies it.
///
/// Silent: `None` when there is no sentinel, no scope recorded in it (an unscoped start), or no pid.
#[cfg(unix)]
fn demote_from_sentinel(home: &Path) -> Option<usize> {
    let record = read_sentinel_json(home)?;
    let unit = record.get("scope").and_then(serde_json::Value::as_str)?;
    let pid = record
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())?;
    Some(demote_scope_members_except(unit, pid))
}

/// Windows: the node is in the attacher's job object, so there is no scope to repair.
#[cfg(not(unix))]
fn apply_node_scope_limits(_home: &Path) -> Result<(), String> {
    Ok(())
}

/// Windows has no `systemd-run` and no cgroups, so there is nothing to move the node INTO: the
/// node stays in the attacher's job object, which is the pre-#603 behaviour. Kept as an explicit
/// `Err` rather than a `cfg` around the call site so `spawn_and_wait` has one shape on every
/// target and the fallback it reports is the same sentence everywhere.
#[cfg(not(unix))]
fn node_scope_command(_payload: &Command, _home: &Path, _unit: &str) -> Result<Command, ScopeSkip> {
    Err(ScopeSkip::NoSystemdRun)
}

/// Find an executable on `PATH` without spawning a process, or `None` (#603).
///
/// `which(1)` would be one more external command on the node-start path and one more thing to be
/// missing; the standard library has no `PATH` lookup, so this walks it. A non-empty entry that is
/// actually executable is the only accepted answer: a directory named `systemd-run`, or a file
/// without the executable bit, is not a program we can run.
#[cfg(unix)]
fn find_on_path(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        // An empty `PATH` entry means "the current directory" to the shell, and so to us.
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(program)
        } else {
            dir.join(program)
        };
        let executable = std::fs::metadata(&candidate)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if executable {
            return Some(candidate);
        }
    }
    None
}

/// Build the `sage-gui serve` command Jack spawns, carrying the FULL environment the node runs
/// under.
///
/// Split out from [`spawn_and_wait`] so the environment is inspectable **without spawning a real
/// node** (#237). `SAGE_NO_BROWSER=1` is set **unconditionally**: Jack's node is a background
/// service, and without it every start — and every test run — opens the SAGE dashboard in a browser
/// tab on the operator's machine. Opening the dashboard can become an explicit user command later,
/// but a background service must never do it implicitly (#237).
fn spawn_command(
    bin: &Path,
    home: &Path,
    ports: NodePorts,
    rerank_max_candidates: u32,
    judge_library: Option<&str>,
    judge_model: &str,
    rerank: Option<&RerankTarget>,
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("serve")
        .env("SAGE_HOME", home)
        .env("REST_ADDR", format!("127.0.0.1:{}", ports.rest))
        .env("SAGE_TLS_ADDR", format!("127.0.0.1:{}", ports.tls))
        .env(
            "SAGE_CMT_RPC_ADDR",
            format!("tcp://127.0.0.1:{}", ports.cmt_rpc),
        )
        .env(
            "SAGE_CMT_P2P_ADDR",
            format!("tcp://127.0.0.1:{}", ports.cmt_p2p),
        )
        .env("SAGE_NO_BROWSER", "1");
    apply_judge_env(
        &mut cmd,
        judge_server::gate_enabled(),
        judge_library,
        judge_model,
    );
    // #506: the CUDA JIT cache. The managed Ollama (the judge) inherits the NODE's environment, so
    // this pair reaches its `llama-server` runner; Jack's own reranker engine sets the same pair
    // from the same directory. A warm kernel set loads in ~10 s (inside Ollama's 30 s discovery
    // watchdog); a true first cold JIT is ~145 s and is covered by the fail-closed first-run path,
    // not by this env alone. An operator's own value is left untouched.
    apply_cuda_cache_env(&mut cmd);
    // #451: the rerank pool cap. Since SAGE v11.25.1 (upstream PR #528) the pool is sized from
    // the caller's `top_k` × oversample, and `SAGE_RERANK_MAX_CANDIDATES` hard-caps it — the knob
    // the 100-document pool lacked. Jack sets a DEVICE-AWARE default: 10 documents is what the
    // fleet host CPU tier scores inside the 2000 ms budget; a GPU tier may score the full ask (40).
    // An operator's own value in Jack's environment is passed through untouched.
    if std::env::var_os(RERANK_MAX_CANDIDATES_ENV).is_none() {
        cmd.env(RERANK_MAX_CANDIDATES_ENV, rerank_max_candidates.to_string());
    }
    // #505 / #436 S1: the reranker endpoint. With Jack's GPU server running, the node is told the
    // env triple; without one it gets an explicit OFF so an inherited launcher value cannot point
    // it at a stale URL. On a FRESH node the env triple wins outright: nothing writes
    // `reranker_managed=1` except `POST …/setup/start`, which the unmanaged path never calls. An
    // EXISTING stored preference overrides the env, so the node-operator save (signed with the
    // node's own Root key) clears it after boot, and the node's report decides the outcome.
    // `SAGE_RERANK_MAX_CANDIDATES` is a size cap, not a placement switch.
    apply_rerank_env(&mut cmd, rerank);
    // #695: the recall outcome-ranking arm, default OFF. The node records outcomes either way;
    // this decided whether that feedback may reorder results. Set from THIS process's switch so
    // the decision is made once, here, and the node gets one canonical value — with the switch off
    // the variable is REMOVED, so a launcher's inherited value cannot reorder behind Jack's back.
    apply_outcome_ranking_env(&mut cmd, outcome_ranking_enabled());
    // #840: the judge-unavailable retry interval, default OFF. Read from this process and validated
    // here, with the interval REMOVED when there is none — the same inherited-value rule as the arm
    // above. Documented in `sage-version.lock` beside the pin, because it is a knob on the node, not
    // a value Jack acts on; plumbing it is what lets it be switched on once #831 makes the gate's
    // verdict come from the main route.
    apply_gate_retry_env(
        &mut cmd,
        std::env::var(NODE_GATE_RETRY_UNAVAILABLE_ENV)
            .ok()
            .as_deref(),
    );
    // #335/#523: send the genesis-only companion bootstrap on the serve that CREATES the chain,
    // whoever prepared `config.yaml` (Jack's own first start, a retry, or an installer that only
    // wrote the config). The node mints its OWN Root key at `<SAGE_HOME>/agent.key` (Jack never
    // places its key there), and this enrols Jack's separate companion key as an ordinary Member
    // with an owned home domain in one step. `SAGE_IDENTITY_PATH` is a CLIENT knob the node
    // ignores at init, so the pre-#335 approach (!768) is gone. `performs_first_init` reads the
    // node's genesis, not `config.yaml`: the node only honours this while the chain has no
    // genesis, and a node that already has one never gets it again.
    if performs_first_init(home) {
        // #909: the home domain is `split_base_domain()`, not the constant, so an operator's
        // `JACK_SAGE_DOMAIN` reaches the genesis grant. With the hardcoded constant the bootstrap
        // granted `jack.agents` while every write carried the override, which nobody owned.
        cmd.env("SAGE_VENDORED_AGENT_KEY_FILE", companion_key_path(home))
            .env(
                "SAGE_VENDORED_AGENT_HOME_DOMAIN",
                jack_sage::split_base_domain(),
            )
            .env("SAGE_VENDORED_AGENT_CLEARANCE", VENDORED_AGENT_CLEARANCE);
    }
    // No `PR_SET_PDEATHSIG` here (#260): the node's lifetime is the attacher LEASE (#218), so a
    // clean exit of the session that spawned it must not take the node down under the others. A
    // start that fails readiness is still killed and reaped by `spawn_and_wait` before the next
    // attempt, so this signal is not what prevents an orphaned failed start.
    cmd
}

/// Spawn the long-lived node so it cannot hold this process's stdio (#404).
///
/// On Windows `Command::spawn` calls `CreateProcessW` with `bInheritHandles = TRUE` and **no**
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (std 1.86 `sys::pal::windows::process::spawn_with_attributes`
/// passes `None`), so every *inheritable* handle in this process is duplicated into the child. The
/// handle a terminal or CI runner hands us for stdin/stdout/stderr is inheritable, so the node gets
/// an extra copy of that pipe even though its own stdio is `NUL`. That was harmless while the last
/// attacher stopped the node on exit; since #364 a node still in first-time setup OUTLIVES the
/// `jack -p` turn, and the orphan then keeps the pipe's write end open. A caller that reads our
/// stdout to EOF — the Windows smoke's `(& $bin … 2>&1 | Out-String)` — never sees EOF, so the step
/// hangs with no output until its timeout kills it.
///
/// Clearing `HANDLE_FLAG_INHERIT` on our own standard handles for the instant of the spawn stops the
/// daemon inheriting them; the flags are restored immediately after, and every probe failure is
/// ignored so the spawn itself remains the only thing that decides success.
#[cfg(windows)]
fn spawn_detached(command: &mut Command) -> std::io::Result<Child> {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    let mut restore: Vec<HANDLE> = Vec::new();
    for std_handle in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: all three calls act on this process's own standard handles; a failed probe or set
        // is skipped, never unwrapped, so no invalid handle is ever passed on.
        unsafe {
            let handle = GetStdHandle(std_handle);
            if handle.is_null() {
                continue;
            }
            let mut flags: u32 = 0;
            if GetHandleInformation(handle, &mut flags) != 0
                && (flags & HANDLE_FLAG_INHERIT) != 0
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) != 0
            {
                restore.push(handle);
            }
        }
    }
    let spawned = command.spawn();
    for handle in restore {
        // SAFETY: we cleared exactly this flag on these handles just above; put it back.
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
    }
    spawned
}

/// Non-Windows has no inheritable-handle duplication to defeat: `fork`/`exec` passes only the stdio
/// this command was given, so a plain spawn already leaves the daemon unable to hold our stdio.
#[cfg(not(windows))]
fn spawn_detached(command: &mut Command) -> std::io::Result<Child> {
    command.spawn()
}

/// Spawn `sage-gui serve` on `ports`, record the ownership sentinel, and wait for readiness. On a
/// readiness failure the child is killed and REAPED so the next attempt can re-select ports
/// cleanly. On success the child handle is retained ([`NODE_CHILD`]) so [`detach_on_exit`] can reap
/// it when the last attacher exits (#218 item 3).
fn spawn_and_wait(
    home: &Path,
    bin: &Path,
    ports: NodePorts,
    rerank_max_candidates: u32,
    judge_library: Option<&str>,
    judge_model: &str,
    rerank: Option<&RerankTarget>,
) -> Result<(), String> {
    let rest = format!("127.0.0.1:{}", ports.rest);
    // #506: create the shared JIT cache before the node starts. `spawn_command` stays a pure
    // command builder (its unit tests never touch the operator's disk); the directory is made
    // here, at the one place a real child is about to be spawned. An operator's own
    // CUDA_CACHE_PATH is not ours to create.
    let cache_dir = jack_cuda_cache_dir()
        .filter(|_| std::env::var_os(cuda_cache::CUDA_CACHE_PATH_ENV).is_none());
    if let Some(dir) = cache_dir.as_deref() {
        cuda_cache::ensure_cache_dir(dir);
    }
    // #335: measure the fresh bootstrap BEFORE the child runs (it writes `config.yaml` once it
    // initializes). This timestamp fences the pre-activation grace window.
    let bootstrap_at = performs_first_init(home).then(unix_now);
    // #603: put the node in its OWN cgroup. `spawn_command` stays the pure payload builder; the
    // scope is a WRAPPER around it, applied here — the one place a real child is about to exist —
    // so every existing unit test that inspects the payload keeps inspecting the payload.
    //
    // Without this the node inherits the ATTACHER's cgroup, so a `MemoryMax` on a Jack session
    // applies to the brain the session depends on and that cap can OOM the node (and through it
    // recall) at a limit set for a CLI turn. In its own scope the session's cap cannot reach it,
    // and the node's own cap (NODE_SCOPE_MEMORY_MAX) is the only one that governs it.
    //
    // Every failure to scope is NAMED on stderr. A silent fallback would be this issue's defect
    // wearing a green light: the guarantee absent while every surface reads as if it were there.
    //
    // ONE name for this start, shared by the wrap and the sentinel: the sentinel is what a later
    // teardown/restart reads to stop the unit, so the two must not be able to disagree.
    let start_unit = node_scope_unit_name(home);
    // #854: the scope is decided BEFORE the spawn — `node_scope_command` probes the user bus — so a
    // host that cannot scope pays one `stat` and one line instead of three 30 s timeouts that each
    // end in "did not become ready". A bus that passes the probe and then fails at the spawn still
    // gets ONE unscoped retry below rather than three identical failures: the probe can race reality
    // (the manager stopped), and falling back is always safe.
    //
    // The payload is REBUILT per attempt rather than reused: `Command` is not `Clone`, and the
    // unscoped arm needs to take ownership of it.
    // No initialiser: every path through the loop body assigns it before anything reads it.
    let mut scope_unit: Option<String>;
    let mut unscoped_retry_used = false;
    // Set once a scope-decline line has been said, so the same reason is not repeated per attempt.
    let mut skip_said = false;
    // Set only by a retry arm: the loop must not re-decide the scope it just abandoned.
    let mut force_unscoped = false;
    let mut child;
    let mut node_pid: Option<u32>;
    loop {
        let payload = spawn_command(
            bin,
            home,
            ports,
            rerank_max_candidates,
            judge_library,
            judge_model,
            rerank,
        );
        // `node_scope_command` decides the reason as well as the command, so the message and the
        // decision cannot disagree about WHICH fallback this is (#854).
        //
        // `force_unscoped` when the retry fired: without it the `continue` would simply re-decide
        // the same scope and re-fail on the same dead bus, which is the defect the retry exists to
        // remove. A forced arm takes the payload directly and reports no reason (it was already
        // reported as a retry), so the two lines never both appear.
        let mut node_cmd = if force_unscoped {
            scope_unit = None;
            payload
        } else {
            match node_scope_command(&payload, home, &start_unit) {
                Ok(cmd) => {
                    scope_unit = Some(start_unit.clone());
                    cmd
                }
                Err(skip) => {
                    scope_unit = None;
                    // The reason is a property of the START, not of an attempt, so it is said
                    // ONCE — otherwise a host with no bus prints the same sentence on all three
                    // attempts and the operator reads it as three separate problems (#854).
                    if !skip_said {
                        skip_said = true;
                        say_scope_skipped(skip);
                    }
                    payload
                }
            }
        };
        node_cmd.stdin(Stdio::null());
        // #451: capture SAGE's own stderr instead of discarding it, so the node's fallback sentence
        // (`hybrid recall reranker failed; results kept RRF order`) is readable from THIS process.
        // A FILE is still not our pipe, so the #404 Windows-handle rule is untouched; if the log
        // cannot be opened the old `null` behaviour is kept rather than failing the start.
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join(NODE_LOG))
        {
            Ok(file) => {
                let err = file
                    .try_clone()
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null());
                node_cmd.stdout(Stdio::from(file)).stderr(err);
            }
            Err(_) => {
                node_cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        match spawn_detached(&mut node_cmd) {
            Ok(c) => {
                child = c;
                node_pid = resolve_payload_pid(&child);
            }
            Err(e) => {
                let msg = format!("start {}: {e}", bin.display());
                // A scoped spawn that never even started its wrapper is a scope problem, not a node
                // problem: retry once without it rather than spending the remaining attempts the
                // same way.
                if scope_unit.is_some() && !unscoped_retry_used {
                    unscoped_retry_used = true;
                    force_unscoped = true;
                    stop_scope_unit(&start_unit);
                    // `scope_unit` itself is cleared at the top of the retried attempt, by
                    // `force_unscoped`; setting it here would only be overwritten.
                    say_scope_retry();
                    continue;
                }
                return Err(msg);
            }
        }
        // #854: `systemd-run` exits 1 IMMEDIATELY when the user bus is gone (`Failed to connect to
        // bus: No such file or directory`), so the readiness wait below would burn its full
        // START_TIMEOUT on a node that was never exec'd — three times, since every attempt scopes
        // the same way. The wrapper being already gone with a FAILURE status and no payload pid to
        // point at IS that shape, and it is distinguishable from a slow-but-alive start, which
        // still has its wrapper (or a running payload).
        //
        // Reaped by the `try_wait` in `scope_refused`, so nothing here needs a kill. One retry,
        // unscoped, then the ordinary path: the probe in `node_scope_command` races reality (the
        // manager may stop between the `stat` and the spawn) and falling back is always safe.
        //
        // BOUNDED rather than a single `try_wait`: the wrapper has only just forked, so one
        // immediate call can read `Ok(None)` and miss an exit that lands a millisecond later. The
        // window is short enough that a genuine `--scope` start (which EXECs and stays alive) is
        // not delayed meaningfully.
        #[cfg(unix)]
        if scope_retry_eligible(
            scope_unit.is_some(),
            node_pid.is_some(),
            unscoped_retry_used,
        ) && scope_refused(&mut child)
        {
            unscoped_retry_used = true;
            force_unscoped = true;
            stop_scope_unit(&start_unit);
            // Cleared by `force_unscoped` on re-entry, exactly as in the other retry arm.
            say_scope_retry();
            continue;
        }
        break;
    }

    // The sentinel is the ownership record: only a node Jack started has one, and it records the
    // address Jack CHOSE — the source of truth for `node_url`/`addr_answers` thereafter. #218 adds
    // the node's `starttime` (pid-reuse safety) and an empty `attachers` list this Jack fills in.
    // #335 records `bootstrap_at` for a fresh chain so the startup-grace message is bounded.
    let pid = node_pid.map_or_else(|| u64::from(child.id()), u64::from);
    let mut record = serde_json::json!({
        "pid": pid,
        "comm": proc_comm(pid),
        "starttime": proc_starttime(pid),
        "addr": rest,
        "ports": { "rest": ports.rest, "tls": ports.tls,
                   "cmt_rpc": ports.cmt_rpc, "cmt_p2p": ports.cmt_p2p },
        "attachers": [],
        // #603: the scope unit this node was placed in, ALWAYS present and `null` when the node
        // runs in the attacher's cgroup instead. An absent guarantee has to be machine-readable:
        // `ops/sage-node-scope-gate.sh` reads this field and a missing key would be indistinguishable
        // from a Jack that predates the field, which is precisely the "looks fine, is not" shape
        // this issue is about.
        "scope": scope_unit,
    });
    if let (Some(at), Some(obj)) = (bootstrap_at, record.as_object_mut()) {
        obj.insert("bootstrap_at".into(), serde_json::json!(at));
    }
    if let Err(e) = write_sentinel_json(home, &record) {
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    if let Ok(mut slot) = NODE_CHILD.lock() {
        *slot = Some(child);
    }

    match wait_ready(home) {
        Ok(()) => {
            // #903: arm the orphan watchdog only once the node is actually UP. Before readiness
            // there is nothing worth guarding — a failed attempt is torn down by the arm below.
            // #705: pass the node's OWN pid (`pid` = the sentinel's node: `node_pid` when a
            // wrapper was resolved, else the child itself), not just the wrapped payload pid, so a
            // plain unscoped start's watchdog keys on its node too — not only the shared home.
            spawn_watchdog(home, scope_unit.as_deref(), Some(pid));
            // #28: rank the scope's members before anything more joins it, so a cap that later
            // runs out spends the judge and not the node the recall depends on. `pid` and not
            // `child`: the handle was moved into `NODE_CHILD` above.
            //
            // Skipped rather than passed as `0` when the pid does not fit `u32`: 0 matches no
            // member, so the node would be demoted to the bound ALONGSIDE the judge — the very
            // tie this exists to remove — instead of being written as the node.
            #[cfg(unix)]
            if let (Some(unit), Some(node)) = (scope_unit.as_deref(), u32::try_from(pid).ok()) {
                let _ = demote_scope_members_except(unit, node);
            }
            Ok(())
        }
        Err(e) => {
            // #749: if the node is known, kill IT first — it may have been forked away from the
            // wrapper and would otherwise outlive this attempt and keep the unit name.
            #[cfg(unix)]
            if let Some(node) = node_pid {
                // SAFETY: `kill` on a pid this process just spawned; a stale pid only gives ESRCH.
                unsafe {
                    libc::kill(node as libc::pid_t, libc::SIGKILL);
                }
            }
            if let Some(mut child) = take_child() {
                let _ = child.kill();
                let _ = child.wait();
            }
            // The node has itself spawned SAGE's managed engine INSIDE this scope, and that engine
            // outlives the node — so killing pids alone leaves the unit populated and the retry's
            // start dies `already exists`. Stop the whole cgroup; `--collect` then unloads the name.
            #[cfg(unix)]
            if let Some(unit) = scope_unit.as_deref() {
                stop_scope_unit(unit);
            }
            // The wrapper is gone but the node may take an instant to actually exit; the retry
            // reuses the unit name, so a lingering exit races it into `already exists`.
            #[cfg(unix)]
            if let Some(node) = node_pid {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                while std::path::Path::new(&format!("/proc/{node}")).exists()
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            Err(e)
        }
    }
}

/// Did this wrapper die within a heartbeat, unsuccessfully (#854)?
///
/// `systemd-run` exits 1 the instant the bus is gone, but it has only just forked, so a single
/// `try_wait` can read `Ok(None)` and miss an exit that lands a moment later. Watch briefly and
/// report a fast FAILED exit; a live process after the window is a start that took, and a SUCCESS
/// is an `exec` shape that has already handed over to the payload.
///
/// The child is reaped here, so a caller that retries needs no kill.
#[cfg(unix)]
fn scope_refused(child: &mut Child) -> bool {
    let deadline = std::time::Instant::now() + SCOPE_REFUSAL_WINDOW;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return !status.success(),
            Ok(None) => {}
            Err(_) => return false,
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// How long a scoped wrapper is watched for an immediate bus refusal (#854).
///
/// Millisecond-scale: `systemd-run` fails before it can fork the payload, so the exit reaches us at
/// once. Long enough to outlast forks and execs, far short of the [`START_TIMEOUT`] it replaces.
#[cfg(unix)]
const SCOPE_REFUSAL_WINDOW: Duration = Duration::from_millis(1200);

/// Is a scoped start that died immediately one to retry unscoped (#854)?
///
/// Split out so the condition is a unit test rather than a claim in a comment. It must be BOTH
/// scoped and not-retried-already and have no payload: `systemd-run` exits 1 the instant the bus is
/// gone, so the wrapper is already reaped and there is no payload pid to point at. A slow-but-alive
/// start still has its wrapper or a running payload, so it does not qualify.
#[cfg(unix)]
fn scope_retry_eligible(scoped: bool, has_payload: bool, retried: bool) -> bool {
    scoped && !has_payload && !retried
}

/// The node's pid under a `systemd-run` wrapper (#749), or `None` when this already IS the node.
///
/// `systemd-run` FORKS on some versions and `exec`s on others: where it forks, the child pid is the
/// wrapper, not the node, and everything downstream is pid-based. Bounded and short — the fork lands
/// within a millisecond of the spawn, and an `exec` shape must not be delayed by the full window.
#[cfg(unix)]
fn resolve_payload_pid(child: &Child) -> Option<u32> {
    let wrapper = u64::from(child.id());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        if let Some(pid) = payload_pid(wrapper) {
            return Some(pid);
        }
        // Not a `systemd-run` wrapper at all (an `exec` shape, or already gone): nothing to find.
        if std::fs::read_to_string(format!("/proc/{wrapper}/comm"))
            .is_ok_and(|c| !c.trim().starts_with("systemd-run"))
        {
            return None;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Windows: nothing wraps the node, so the child pid IS the node.
#[cfg(not(unix))]
fn resolve_payload_pid(_child: &Child) -> Option<u32> {
    None
}

/// Say, on ONE line, that the scope was skipped and why — and name the opt-out, so an operator
/// whose host cannot scope learns the switch from the start itself (#854).
///
/// The reasons are NOT conflated: an opt-out is an operator DECISION, no `systemd-run` is a host
/// without systemd, and no bus is a host whose `systemd-run` has nothing to talk to (WSL2 with
/// systemd off, a container). Each has a different fix, and the old single sentence sent a host
/// that HAD the binary off to look for the binary.
fn say_scope_skipped(skip: ScopeSkip) {
    let line = match skip {
        ScopeSkip::OptedOut => format!(
            "jack: starting the SAGE node in THIS session's cgroup: {NODE_SCOPE_DISABLE_ENV} is set, so #603's own-scope isolation is OFF and a memory cap on this session can OOM the node"
        ),
        ScopeSkip::NoSystemdRun => format!(
            "jack: starting the SAGE node in THIS session's cgroup: systemd-run is not on PATH (no systemd, or no user manager), so #603's own-scope isolation CANNOT be applied and a memory cap on this session can OOM the node; set {NODE_SCOPE_DISABLE_ENV}=1 to skip this check"
        ),
        ScopeSkip::NoUserBus => format!(
            "jack: starting the SAGE node in THIS session's cgroup: systemd-run is installed but this host has no user manager bus (a WSL2 distro with systemd off, a container), so #603's own-scope isolation CANNOT be applied and a memory cap on this session can OOM the node; set {NODE_SCOPE_DISABLE_ENV}=1 to skip this check"
        ),
    };
    say_once(&line);
}

/// Say that a scoped start actually failed on the bus and is being retried unscoped (#854).
fn say_scope_retry() {
    say_once(&format!(
        "jack: the scoped start of the SAGE node failed (its user manager bus did not take it), retrying ONCE in THIS session's cgroup: #603's own-scope isolation is OFF for this start and a memory cap on this session can OOM the node; set {NODE_SCOPE_DISABLE_ENV}=1 to skip the attempt"
    ));
}

/// Both sinks for a start line: the debug log always, stderr only while the TUI does not own the
/// screen. Same discipline as the tier lines — after the screen grab a new stderr row would
/// overwrite what the operator is typing.
fn say_once(line: &str) {
    jack_provider::debug::log(line);
    if !SCREEN_OWNED.load(Ordering::Relaxed) {
        eprintln!("{line}");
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

/// A held start lock, released when the kernel closes the description (#303).
///
/// The lock is an open file description with `LOCK_EX`, not the file's existence: a second Jack is
/// refused by `flock` while this value lives, and the kernel drops it when the holder dies —
/// `SIGKILL` included, so a crashed holder no longer wedges every reader for the start lock's old
/// stale window. The sidecar file is left in place on release; only the flock means anything.
struct HeldLock {
    /// The description the kernel holds `LOCK_EX` on. Dropped at release.
    _held: jack_tools::advisory_lock::HeldFileLock,
}

/// Take the start lock with the default budget.
///
/// The critical section SPAWNS THE NODE, so the primitive's `O_CLOEXEC` matters here directly: the
/// spawned node must not inherit the description and hold the start lock past its release (#857).
fn acquire_lock(path: &Path) -> Result<HeldLock, String> {
    acquire_lock_within(path, LOCK_WAIT)
}

/// [`acquire_lock`] with an explicit budget. The SIGNAL teardown passes [`TEARDOWN_LOCK_WAIT`]
/// (short: a dead process must not wait out a live peer's start), everything else [`LOCK_WAIT`].
fn acquire_lock_within(path: &Path, wait: Duration) -> Result<HeldLock, String> {
    let deadline = Instant::now() + wait;
    loop {
        match jack_tools::advisory_lock::try_lock(path) {
            Ok(Some(held)) => return Ok(HeldLock { _held: held }),
            Ok(None) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(format!(
                        "could not acquire Jack's SAGE start lock at {} within {wait:?}",
                        path.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(300).min(left));
            }
            Err(e) => return Err(format!("lock {}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Test-only: production reaches the label through `LocalRerankServer::model()`.
    use jack_sage::rerank_server::JACK_MODEL;

    /// Deadlock guard for the two socket tests (#532).
    ///
    /// It is NOT a speed assertion: the peer (`serve_one`) runs on the test thread, so a healthy
    /// exchange returns as soon as the peer answers and only a wedged one reaches this bound. The
    /// old design spawned the PEER and gave the client a 2 s read window; on the throttled CI
    /// runner the scheduler could starve that sibling past the window and the probe returned
    /// `None` (#532 job 187324, `left: None`/`right: Some(...)`). A sibling can be starved at any
    /// width, so the fix is the role split, not a larger number. A genuine hang still fails here,
    /// naming the stage the peer reached.
    const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(30);

    #[test]
    fn jack_node_fallback_address_is_its_own_port() {
        // The FALLBACK (never the source of truth for a running node) is still Jack's own.
        assert_eq!(JACK_NODE_ADDR, "127.0.0.1:8097");
    }

    /// A literal argv, as `/proc/<pid>/cmdline` would render it.
    #[cfg(unix)]
    fn argv_of(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    /// A program that merely NAMES the binary is not a node, so it is never stopped (#943 F1).
    ///
    /// The matcher used to accept `sage-gui serve` anywhere in argv, so `vim …/sage-gui serve` —
    /// and every other viewer an operator pointed at the binary — read as a candidate. A candidate
    /// whose inherited `SAGE_HOME` has gone is then SIGTERM'd, which for an editor means the
    /// buffer: the worse half of the same mistake.
    #[cfg(unix)]
    #[test]
    fn a_program_that_only_names_the_binary_is_not_a_node() {
        for shape in [
            &["vim", "/home/u/.local/opt/jack/bin/sage-gui", "serve"][..],
            &["less", "/home/u/.local/opt/jack/bin/sage-gui", "serve"][..],
            &["tail", "-f", "/tmp/jack.log", "sage-gui", "serve"][..],
        ] {
            assert!(
                !looks_like_a_node(&argv_of(shape)),
                "{shape:?} only names the binary, so it is not a node"
            );
        }
    }

    /// A shell wrapper is not the node either: stopping `sh -c` leaves the node it started.
    #[cfg(unix)]
    #[test]
    fn a_shell_wrapper_around_the_node_is_not_a_node() {
        assert!(
            !looks_like_a_node(&argv_of(&["sh", "-c", "sage-gui serve"])),
            "the wrapper is not the node"
        );
        assert!(
            !looks_like_a_node(&argv_of(&["/bin/sh", "-c", "/opt/jack/bin/sage-gui serve"])),
            "the wrapper is not the node, whatever path it names inside"
        );
    }

    /// Both real node argv shapes are still a node, unchanged.
    ///
    /// The first is what `execve` really produces; the second is the `exec -a 'sage-gui serve'`
    /// stand-in the gc rows spawn, where both words live inside argv[0].
    #[cfg(unix)]
    #[test]
    fn the_real_node_shapes_are_still_a_node() {
        assert!(
            looks_like_a_node(&argv_of(&["/home/u/.local/opt/jack/bin/sage-gui", "serve"])),
            "the real argv shape must still read as a node"
        );
        assert!(
            looks_like_a_node(&argv_of(&["sage-gui", "serve", "--port", "39411"])),
            "a bare name followed by serve is still a node"
        );
        assert!(
            looks_like_a_node(&argv_of(&["sage-gui serve"])),
            "the exec -a stand-in puts both words in argv[0] and must still read as a node"
        );
        assert!(
            looks_like_a_node(&argv_of(&["/opt/jack/bin/sage-gui serve"])),
            "the absolute exec -a stand-in must still read as a node"
        );
    }

    /// `serve` is required: the bare binary, another subcommand, an empty argv are not nodes.
    #[cfg(unix)]
    #[test]
    fn the_binary_alone_or_another_subcommand_is_not_a_node() {
        assert!(!looks_like_a_node(&argv_of(&["/opt/jack/bin/sage-gui"])));
        assert!(!looks_like_a_node(&argv_of(&[
            "/opt/jack/bin/sage-gui",
            "daemon"
        ])));
        assert!(!looks_like_a_node(&argv_of(&["sage-gui"])));
        assert!(
            !looks_like_a_node(&argv_of(&[])),
            "an empty argv is not a node"
        );
    }

    /// #386 runtime half, shape A: the sentinel record carries the tier's REPORT, so a remote
    /// fallback records why the local tiers lost rather than a bare `tier: remote`.
    #[test]
    fn embed_record_carries_the_tier_report() {
        let tier = StartedTier::Remote {
            candidate: Candidate::new(EmbedTier::Remote, "http://127.0.0.1:9/v1/embeddings", "m"),
            skipped: vec!["gpu: the embedding server binary is missing".into()],
        };
        let rec = embed_record(&tier);
        assert_eq!(rec["tier"], "remote");
        assert_eq!(
            rec["report"],
            "remote: answered a 1536-dim vector; gpu: the embedding server binary is missing"
        );
        // The remote tier has no child, so the record omits pid — it must not invent one.
        assert!(rec["pid"].is_null());
    }

    /// #505: the teardown marker names every step it ran with a NUMERIC millisecond value on one
    /// line, so the next `jack did not exit on SIGTERM` says which step ate the time.
    #[test]
    fn the_teardown_marker_names_each_step_with_milliseconds() {
        let steps = [
            TeardownStep {
                name: "lock",
                ms: 0,
            },
            TeardownStep {
                name: "first_setup",
                ms: 401,
            },
            TeardownStep {
                name: "vote_settle",
                ms: 3001,
            },
            TeardownStep {
                name: "stop",
                ms: 12,
            },
        ];
        assert_eq!(
            teardown_marker(&steps, 3_414),
            "teardown: lock=0ms first_setup=401ms vote_settle=3001ms stop=12ms total=3414ms"
        );
    }

    /// #505: the per-model debug line names the device and the requested/effective target, and
    /// the remote arm names no local model. This is the exact text `log_placement` writes.
    #[test]
    fn the_placement_debug_lines_name_every_model_and_its_device() {
        use jack_sage::placement::{self, Backend, GpuDevice, Inventory, ModelKind, Overrides};
        let devices = [GpuDevice {
            index: 0,
            name: "test-gpu".to_string(),
            backend: Backend::Cuda,
            total_mib: 2048,
            free_mib: 2048,
            compute: Some((5, 0)),
        }];
        let boot = placement::plan(
            &[ModelKind::Judge.request(), ModelKind::Embed.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let core = placement::plan(
            &[ModelKind::Judge.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );

        let lines = placement_lines(&core, &boot, "gpu");
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("model judge ") && line.contains("device=gpu0")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("model embed ") && line.contains("effective=cpu")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("device inventory: 1 GPU device")),
            "{lines:?}"
        );

        // The remote arm: the embedder is an endpoint, so no local model was placed.
        let remote = placement_lines(&core, &boot, "remote");
        assert!(
            remote
                .iter()
                .any(|line| line.contains("effective=remote device=none")),
            "{remote:?}"
        );
    }

    /// #505 review fix 3/4: the CPU-fit fallback's REASON rides the normal gate line (a
    /// `judge_line`), not only `--debug`. This is the exact string `reconcile_judge` prints.
    #[test]
    fn the_normal_gate_line_carries_the_cpu_fit_reason() {
        use jack_sage::placement::{self, Backend, GpuDevice, Inventory, ModelKind, Overrides};
        let devices = [GpuDevice {
            index: 0,
            name: "test-gpu".to_string(),
            backend: Backend::Cuda,
            total_mib: 512,
            free_mib: 512,
            compute: Some((5, 0)),
        }];
        let plan = placement::plan(
            &[ModelKind::Judge.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let choice = judge_server::judge_model_choice(&plan);
        assert_eq!(choice.model, judge_server::JudgeModel::Stock);
        let line = judge_placement_line(Some(judge_server::OLLAMA_CPU_LIBRARY), &choice);
        assert!(
            line.contains("off the GPU") && line.contains("does not fit"),
            "the normal line must carry the CPU-fit reason: {line}"
        );
        assert!(
            line.contains(judge_server::JUDGE_MODEL),
            "the normal line must name the stock tag it fell back to: {line}"
        );
        assert!(
            line.contains("942 MiB needed"),
            "the reason must name the COMPUTED need, not a table: {line}"
        );
    }

    /// #505 review fix 3/4: the unprobeable-inventory reason also rides the normal gate line.
    #[test]
    fn the_normal_gate_line_carries_the_unprobeable_reason() {
        use jack_sage::placement::{self, Inventory, ModelKind, Overrides};
        let plan = placement::plan(
            &[ModelKind::Judge.request()],
            &[],
            Inventory::Unavailable,
            &Overrides::none(),
        );
        let choice = judge_server::judge_model_choice(&plan);
        assert_eq!(choice.model, judge_server::JudgeModel::Stock);
        let line = judge_placement_line(None, &choice);
        assert!(
            line.contains("could not be probed"),
            "the normal line must carry the unprobeable reason: {line}"
        );
        assert!(
            line.contains("autodetect"),
            "the normal line must still say the engine autodetects: {line}"
        );
    }

    /// #505 requirement 2: a STOCK decision is a NORMAL line (not `--debug`) that names the
    /// EFFECTIVE tag, the decision, and the reason — including the skip context when the runtime
    /// was deliberately not provisioned (#448). The negative fresh-install arm prints exactly this.
    #[test]
    fn the_normal_stock_decision_names_the_effective_tag_and_reason() {
        use jack_sage::placement::{self, Backend, GpuDevice};
        let devices = [GpuDevice {
            index: 0,
            name: "test-gpu".to_string(),
            backend: Backend::Cuda,
            total_mib: 128,
            free_mib: 128,
            compute: Some((5, 0)),
        }];
        let plan = placement::plan(
            &[ModelKind::Judge.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let choice = judge_server::judge_model_choice(&plan);
        let line = stock_judge_line(&choice);
        assert!(line.contains(judge_server::JUDGE_MODEL), "{line}");
        assert!(
            !line.contains(judge_server::JUDGE_GPU_MODEL),
            "a stock decision must not name the derived tag as effective: {line}"
        );
        assert!(line.contains("stock tag"), "{line}");
        assert!(
            line.contains("does not fit") && line.contains("942 MiB needed"),
            "the line must carry the COMPUTED CPU-fit reason: {line}"
        );

        // The skip context (#448) rides the same line, so "provisioning skipped" is never silent.
        let skipped_reason = stock_reason_with(choice.reason.as_str(), true);
        assert!(skipped_reason.contains("does not fit"), "{skipped_reason}");
        assert!(
            skipped_reason.contains("provisioning was skipped"),
            "{skipped_reason}"
        );
        assert!(
            skipped_reason.contains(judge_server::GATE_ENV),
            "the skip reason must name the switch it honoured: {skipped_reason}"
        );
        let skipped_choice = judge_server::JudgeModelChoice {
            model: choice.model,
            reason: skipped_reason,
        };
        let line = stock_judge_line(&skipped_choice);
        assert!(line.contains(judge_server::JUDGE_MODEL), "{line}");
        assert!(line.contains("provisioning was skipped"), "{line}");
    }

    /// #505: the judge's runner library is the PLACEMENT's answer, not a fixed CPU pin. A GPU
    /// placement pins a GPU runner (the engine then adopts it), a CPU placement pins `cpu`, and an
    /// unprobeable inventory pins nothing so Ollama's own GPU-first autodetect applies. With the
    /// gate off the variable is removed entirely. `enabled` and the library are parameters, so
    /// this is deterministic under the parallel harness rather than a race on the process env.
    #[test]
    fn the_judge_library_follows_the_fit_calculation() {
        let pin = std::ffi::OsStr::new(judge_server::OLLAMA_LLM_LIBRARY_ENV);

        let mut gpu = Command::new("/nonexistent/sage-gui");
        apply_judge_env(&mut gpu, true, Some("cuda_v12"), judge_server::JUDGE_MODEL);
        let entries: Vec<_> = gpu.get_envs().filter(|(k, _)| *k == pin).collect();
        assert_eq!(
            entries.len(),
            1,
            "the judge placement is named exactly once"
        );
        assert_eq!(
            entries[0].1,
            Some(std::ffi::OsStr::new("cuda_v12")),
            "a GPU placement pins the GPU runner the fit calculation selected"
        );

        let mut cpu = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut cpu,
            true,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            judge_server::JUDGE_MODEL,
        );
        assert_eq!(
            env_of(&cpu, judge_server::OLLAMA_LLM_LIBRARY_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::OLLAMA_CPU_LIBRARY)),
            "a CPU placement pins the CPU runner"
        );

        // An unprobeable inventory must not fabricate a CPU pin: no value means autodetect.
        let mut auto = Command::new("/nonexistent/sage-gui");
        apply_judge_env(&mut auto, true, None, judge_server::JUDGE_MODEL);
        assert!(
            env_of(&auto, judge_server::OLLAMA_LLM_LIBRARY_ENV).is_none(),
            "an unverified placement pins nothing"
        );

        let mut off = Command::new("/nonexistent/sage-gui");
        apply_judge_env(&mut off, false, Some("cuda_v12"), judge_server::JUDGE_MODEL);
        assert!(
            off.get_envs().all(|(k, value)| k != pin || value.is_none()),
            "with the gate off the placement is removed, not inherited"
        );
    }

    /// #526: the sentinel's judge record names the placement the node is ACTUALLY running — the
    /// re-probed runner after a fresh install included — not a hardcoded CPU pin. A judge that
    /// really is on the CPU still reads `cpu`; an unprobeable inventory reads `autodetect`, never
    /// `cpu`, and the record carries the fit's reason beside the tag it chose.
    #[test]
    fn the_sentinel_records_the_placement_actually_used() {
        use serde_json::Value;

        let gpu = judge_server::JudgeModelChoice {
            model: judge_server::JudgeModel::Derived,
            reason: "the #505 fit places the judge on the GPU (fits)".to_string(),
        };
        let judge = judge_report_record(true, None, None, &gpu, Some("cuda_v12"), "u");
        assert_eq!(
            judge.get("device").and_then(Value::as_str),
            Some("gpu"),
            "a GPU runner must not read as cpu: {judge}"
        );
        assert_eq!(
            judge.get("model").and_then(Value::as_str),
            Some(judge_server::JUDGE_GPU_MODEL),
            "the record pairs the placement with the derived tag"
        );
        let placement = judge.get("placement").and_then(Value::as_str).unwrap_or("");
        assert!(
            placement.contains("OLLAMA_LLM_LIBRARY=cuda_v12"),
            "{placement}"
        );
        assert!(!placement.contains("=cpu"), "{placement}");
        assert_eq!(
            judge.get("reason").and_then(Value::as_str),
            Some(gpu.reason.as_str()),
            "the fit's own reason must ride the record"
        );

        let cpu = judge_server::JudgeModelChoice {
            model: judge_server::JudgeModel::Stock,
            reason: "the #505 fit keeps the judge off the GPU (does not fit)".to_string(),
        };
        let judge = judge_report_record(
            true,
            None,
            None,
            &cpu,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            "u",
        );
        assert_eq!(judge.get("device").and_then(Value::as_str), Some("cpu"));
        assert!(
            judge
                .get("placement")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("OLLAMA_LLM_LIBRARY=cpu"),
            "a real CPU placement stays honest: {judge}"
        );
        assert!(
            judge
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("does not fit"),
            "a real CPU placement says why: {judge}"
        );

        // The J1 defect arm: the plan-time inventory was unprobeable, so Jack pinned nothing and
        // the engine autodetected (GPU-first, fully in VRAM). The old record claimed `cpu`.
        let auto = judge_server::JudgeModelChoice {
            model: judge_server::JudgeModel::Stock,
            reason: "the GPU inventory could not be probed, so the engine's own autodetect decides"
                .to_string(),
        };
        let judge = judge_report_record(true, None, None, &auto, None, "u");
        assert_eq!(
            judge.get("device").and_then(Value::as_str),
            Some(JUDGE_AUTODETECT),
            "an unpinned runner is autodetect, not a CPU claim: {judge}"
        );
        let placement = judge.get("placement").and_then(Value::as_str).unwrap_or("");
        assert!(placement.contains("autodetect"), "{placement}");
        assert!(!placement.contains("=cpu"), "{placement}");

        // Only a running gate carries a placement; the gate-off record must not claim one.
        let judge = judge_report_record(
            false,
            None,
            None,
            &cpu,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            "u",
        );
        assert!(
            judge.get("device").is_none()
                && judge.get("placement").is_none()
                && judge.get("reason").is_none()
                && judge.get("url").is_none(),
            "a gate with no judge must not carry a stale placement: {judge}"
        );
    }

    /// #505 judge half: `SAGE_LOCAL_JUDGE_MODEL` is the CHOSEN tag, not a constant. The first boot
    /// and every non-GPU plan carry SAGE's stock tag; the restart onto the derivative carries the
    /// derived name. The gate-off arm still removes the variable entirely (asserted above).
    #[test]
    fn the_node_carries_the_chosen_judge_model_tag() {
        let mut derived = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut derived,
            true,
            Some("cuda_v12"),
            judge_server::JUDGE_GPU_MODEL,
        );
        assert_eq!(
            env_of(&derived, judge_server::LOCAL_JUDGE_MODEL_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::JUDGE_GPU_MODEL)),
            "the restart must boot the node onto the derived GPU-first tag"
        );

        let mut stock = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut stock,
            true,
            Some("cuda_v12"),
            judge_server::JUDGE_MODEL,
        );
        assert_eq!(
            env_of(&stock, judge_server::LOCAL_JUDGE_MODEL_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::JUDGE_MODEL)),
            "a non-GPU plan keeps SAGE's stock tag"
        );
    }

    /// #474: the managed judge's cost knobs ride the same node environment as the placement. Their
    /// names are the ones the runtime reads (Ollama's `envconfig`, llama.cpp's `arg.cpp`), and the
    /// gate-off arm sets neither, so an operator's own values are inherited untouched.
    #[test]
    fn the_managed_judge_carries_its_keep_alive_and_thread_cap() {
        let mut on = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut on,
            true,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            judge_server::JUDGE_MODEL,
        );
        assert_eq!(
            env_of(&on, judge_server::OLLAMA_KEEP_ALIVE_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::OLLAMA_KEEP_ALIVE))
        );
        assert_eq!(
            env_of(&on, judge_server::LLAMA_ARG_THREADS_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::JUDGE_THREADS))
        );
        assert_eq!(judge_server::OLLAMA_KEEP_ALIVE, "-1");
        assert_eq!(judge_server::JUDGE_THREADS, "4");

        let mut off = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut off,
            false,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            judge_server::JUDGE_MODEL,
        );
        assert!(
            env_of(&off, judge_server::OLLAMA_KEEP_ALIVE_ENV).is_none(),
            "the gate-off arm must not force a keep-alive on the managed runtime"
        );
        assert!(
            env_of(&off, judge_server::LLAMA_ARG_THREADS_ENV).is_none(),
            "the gate-off arm must not force a thread cap on the managed runtime"
        );
    }

    /// #603: the judge's RESIDENT SIZE is bounded, not just its duration and its cores. Keep-alive
    /// says how long the judge stays loaded and the thread cap says how many cores one call may
    /// take; neither bounds how much memory the loaded engine holds. One parallel slot and a fixed
    /// context window do: the KV cache is `1 x 4096` by construction instead of Ollama's
    /// VRAM-derived default. The failure this test catches is the pre-fix state, where BOTH vars
    /// are absent and the engine picks its own slot count and window.
    #[test]
    fn the_managed_judge_is_bounded_in_resident_size_not_just_in_duration() {
        let mut on = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut on,
            true,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            judge_server::JUDGE_MODEL,
        );
        assert_eq!(
            env_of(&on, judge_server::OLLAMA_NUM_PARALLEL_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::JUDGE_NUM_PARALLEL)),
            "the managed judge must run ONE parallel slot; Ollama reserves a KV cache per slot"
        );
        assert_eq!(
            env_of(&on, judge_server::OLLAMA_CONTEXT_LENGTH_ENV).as_deref(),
            Some(std::ffi::OsStr::new(judge_server::JUDGE_CONTEXT_LENGTH)),
            "the managed judge must load at a fixed context, not one derived from free VRAM"
        );
        assert_eq!(judge_server::JUDGE_NUM_PARALLEL, "1");
        // The bound is the window the derived GPU tag was already measured at (#505), not a
        // narrower one: this holds the stock tag to the same place rather than shrinking the judge.
        assert_eq!(
            judge_server::JUDGE_CONTEXT_LENGTH.parse::<u32>().ok(),
            Some(judge_server::JUDGE_GPU_NUM_CTX),
            "the stock tag's window must match the derived tag's, or the two disagree"
        );

        // The operator's own engine is not the judge's, so the gate-off arm forces neither bound.
        let mut off = Command::new("/nonexistent/sage-gui");
        apply_judge_env(
            &mut off,
            false,
            Some(judge_server::OLLAMA_CPU_LIBRARY),
            judge_server::JUDGE_MODEL,
        );
        assert!(
            env_of(&off, judge_server::OLLAMA_NUM_PARALLEL_ENV).is_none(),
            "the gate-off arm must not force a slot cap on an engine that is not the judge's"
        );
        assert!(
            env_of(&off, judge_server::OLLAMA_CONTEXT_LENGTH_ENV).is_none(),
            "the gate-off arm must not force a context window on an engine that is not the judge's"
        );
    }

    /// #489 rule 1: a SET `JACK_EMBED_URL` wins over the node's embed record; an unset (or
    /// whitespace-only) env keeps the historical "join the tier the node started" fallback. This
    /// is the precedence itself, not a restatement of it: the defect was that the record was
    /// adopted unconditionally, so the first arm fails on the pre-#489 code.
    #[test]
    fn an_explicit_embed_url_wins_over_the_node_record() {
        let recorded = "http://127.0.0.1:42351/v1/embeddings";
        let configured = "http://fleet.example:9501/v1/embeddings";
        assert_eq!(
            embed_adoption(Some(configured), recorded),
            EmbedAdoption::Kept,
            "a configured remote must not be overwritten by the node's local record"
        );
        // Whitespace is not a configuration — SAGE's own knobs treat it as unset, and adopting
        // the record for it is what keeps a node-started local tier usable.
        assert_eq!(
            embed_adoption(Some("   "), recorded),
            EmbedAdoption::Adopted(recorded)
        );
        assert_eq!(
            embed_adoption(Some(""), recorded),
            EmbedAdoption::Adopted(recorded)
        );
        assert_eq!(
            embed_adoption(None, recorded),
            EmbedAdoption::Adopted(recorded)
        );
    }

    /// #448: the embed record is the measurement of "is there a semantic tier", and an absent
    /// record is unknown — never "down", or an attacher joining an older node would skip SAGE's
    /// provisioned judge and reranker for no reason.
    #[test]
    fn the_embed_record_says_whether_a_tier_answered() {
        let answered = serde_json::json!({ "tier": "cpu", "reason": "" });
        assert_eq!(embed_tier_answered(Some(&answered)), Some(true));
        let none = serde_json::json!({
            "tier": jack_sage::embed_tier::NO_TIER,
            "reason": "no embedding tier answered a 1536-dim probe (…)"
        });
        assert_eq!(embed_tier_answered(Some(&none)), Some(false));
        assert_eq!(embed_tier_answered(None), None);
    }

    /// #448: the judge is independent of the embed tier, but its provisioning can download a 900 s
    /// runtime. A semantic tier licenses it; so does an explicit opt-in on a keyword-only install
    /// (the one-judge integration test's shape); a *default-on* gate on a measured no-tier install
    /// does not (the darwin bundle, job 155484). No record keeps the shipped behaviour.
    #[test]
    fn a_keyword_only_install_provisions_the_judge_only_when_the_gate_was_asked_for() {
        assert!(may_provision_judge(Some(true), false));
        assert!(may_provision_judge(Some(false), true));
        assert!(!may_provision_judge(Some(false), false));
        assert!(may_provision_judge(None, false));
    }

    /// #503: when no local store holds the new pin, the seed's fallback is stated on the NORMAL
    /// stream — what is fetched, from where, and that the gate holds writes (unjudged) until it
    /// loads. A present or seeded entry is not a fallback and stays off that stream.
    #[test]
    fn a_seed_fallback_names_the_registry_fetch_and_the_unjudged_hold() {
        let none = judge_seed_fallback_line(&judge_server::JudgeSeed::NoSource)
            .expect("no local source is the fallback arm");
        assert!(none.contains("sage-memory-judge:v17b"), "{none}");
        assert!(
            none.contains("bundle ships no judge model"),
            "the missing bundle blob must be stated plainly: {none}"
        );
        assert!(none.contains("registry"), "{none}");
        assert!(none.contains("holds writes"), "{none}");
        assert!(none.contains("unjudged"), "{none}");

        let unusable = judge_seed_fallback_line(&judge_server::JudgeSeed::Unusable {
            source: PathBuf::from("/source/store"),
            reason: "blob is 3 bytes, the manifest declares 7".to_string(),
        })
        .expect("an unusable source is the fallback arm");
        assert!(unusable.contains("/source/store"), "{unusable}");
        assert!(unusable.contains("blob is 3 bytes"), "{unusable}");
        assert!(unusable.contains("registry fetch"), "{unusable}");

        assert!(judge_seed_fallback_line(&judge_server::JudgeSeed::Present).is_none());
        assert!(judge_seed_fallback_line(&judge_server::JudgeSeed::Seeded {
            source: PathBuf::from("/source/store"),
            linked: 1,
            copied: 0,
        })
        .is_none());
    }

    /// #386 runtime half, shape B: a skipped local tier becomes a pre-screen line that NAMES the
    /// chosen tier and the skip reason; a local winner stays silent so a healthy session is quiet.
    #[test]
    fn a_skipped_local_tier_is_named_on_the_pre_screen_notice() {
        let report = "remote: answered a 1536-dim vector; \
                      gpu: the embedding server binary is missing at lib/jack/llama/PIN/gpu";
        let notice = embed_notice_for("remote", "http://127.0.0.1:1234/v1/embeddings", report)
            .expect("a remote fallback must be announced");
        assert!(notice.contains("embedding tier remote"), "{notice}");
        assert!(
            notice.contains("gpu: the embedding server binary is missing"),
            "the skip reason must be on the line: {notice}"
        );
        assert!(
            embed_notice_for("gpu", "http://127.0.0.1:1234/v1/embeddings", report).is_none(),
            "a local tier that answered must not print a warning"
        );
    }

    /// #237: the command Jack uses to start its node ALWAYS carries `SAGE_NO_BROWSER=1`, so a
    /// background start (and every test run) never opens a dashboard tab on the operator's machine.
    /// Asserted on the built command's environment, not by spawning a real node.
    #[test]
    fn spawned_node_disables_the_browser() {
        let ports = NodePorts {
            rest: 1,
            tls: 2,
            cmt_rpc: 3,
            cmt_p2p: 4,
        };
        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            Path::new("/tmp/sage-home"),
            ports,
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        let has = cmd
            .get_envs()
            .any(|(k, v)| k == "SAGE_NO_BROWSER" && v == Some(std::ffi::OsStr::new("1")));
        assert!(
            has,
            "the spawn command must set SAGE_NO_BROWSER=1 so no browser tab opens"
        );
    }

    /// #603: the wrapper must NOT lose the payload's environment.
    ///
    /// The payload's env is the whole judge contract (`SAGE_HOME`, the four bind addresses,
    /// `SAGE_NO_BROWSER`, the judge model, the CUDA cache pair, the rerank caps, the vendored
    /// companion key) plus a set of deliberate `env_remove`s whose entire purpose is to STOP an
    /// inherited value reaching the node. A `--scope` inherits the caller's environment, so the
    /// `env`s would survive by accident — but the REMOVALS would not: they only exist as removals
    /// on the command, and this wrapper is what has to reproduce them. Counting the `None` half as
    /// "nothing to carry" is the bug this test is written to catch.
    ///
    /// The parameters are injected (`/usr/bin/systemd-run`, a literal unit/cap/oom) so this is a
    /// pure builder assertion: no systemd, no spawn, no PATH dependence.
    ///
    /// `#[cfg(unix)]` because `scope_command` itself is unix-only: `node_scope_command` is what
    /// Windows compiles, and it is a `None`-returning stub, so the wrapper has no Windows caller and
    /// its tests would reference a function that does not exist there.
    #[cfg(unix)]
    #[test]
    fn the_scope_wrap_carries_every_payload_env_var() {
        let ports = NodePorts {
            rest: 1,
            tls: 2,
            cmt_rpc: 3,
            cmt_p2p: 4,
        };
        let payload = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            Path::new("/tmp/sage-home"),
            ports,
            RERANK_MAX_CANDIDATES_CPU,
            Some("cpu"),
            judge_server::JUDGE_MODEL,
            None,
        );
        let wrapped = scope_command(
            &payload,
            Path::new("/usr/bin/systemd-run"),
            "jack-sage-node-0000000000000001.scope",
            "8G",
            "continue",
            true,
            Some("6442450944"),
            Some("4294967296"),
        );
        // `get_envs` yields `(&OsStr, Option<&OsStr>)`, and the `None` half is MEANINGFUL (an
        // explicit `env_remove`), so neither side can be flattened to a bare `String`: that would
        // silently drop every removal and make the check pass for the wrong reason. Collected into
        // owned pairs so the two iterators can be compared after the borrows end.
        let want: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = payload
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        let got: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = wrapped
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        assert!(
            !want.is_empty(),
            "the payload sets no env at all — this check would be vacuous"
        );
        for pair in &want {
            assert!(
                got.contains(pair),
                "env {:?} lost (or its value changed) in the systemd-run wrap",
                pair.0
            );
        }
        // The isolation env is set UNCONDITIONALLY by `spawn_command`, so these can be named
        // rather than trusted to the sweep. (`SAGE_LOCAL_JUDGE_MODEL` is deliberately NOT in this
        // list: `apply_judge_env` sets it only when the judge gate is enabled, which reads the
        // process environment — asserting it would make this test depend on the harness.) The
        // sweep above still covers it whenever it IS present.
        for key in [
            "SAGE_HOME",
            "REST_ADDR",
            "SAGE_TLS_ADDR",
            "SAGE_CMT_RPC_ADDR",
            "SAGE_CMT_P2P_ADDR",
            "SAGE_NO_BROWSER",
        ] {
            assert!(
                got.iter().any(|(k, v)| k == key && v.is_some()),
                "{key} must reach the node through the wrap, not just be present in the payload"
            );
        }
        // The `None` half must really be exercised. `apply_judge_env` ALWAYS removes these two, so
        // their survival as removals is the check that the wrap reproduces `env_remove` and does
        // not just inherit it away (an inherited launcher value would silently re-point the judge).
        let removed = std::ffi::OsString::from("SAGE_HUNCH_URL");
        assert!(
            want.iter().any(|(k, v)| *k == removed && v.is_none()),
            "the payload must remove SAGE_HUNCH_URL — this half of the check would be vacuous"
        );
        assert!(
            got.iter().any(|(k, v)| *k == removed && v.is_none()),
            "SAGE_HUNCH_URL must stay REMOVED through the wrap, not merely be absent"
        );
    }

    /// #603: the wrapper's argv is exactly the scope invocation, and the payload follows the `--`.
    ///
    /// `--quiet` is asserted because the node's stderr IS `NODE_LOG` (#451): a `systemd-run`
    /// transcript would land in the file the reranker-degradation sentence is read from.
    #[cfg(unix)]
    #[test]
    fn the_scope_wrap_names_the_unit_the_cap_and_the_oom_policy() {
        let payload = Command::new("/nonexistent/sage-gui");
        let wrapped = scope_command(
            &payload,
            Path::new("/usr/bin/systemd-run"),
            "jack-sage-node-0000000000000001.scope",
            "8G",
            "continue",
            true,
            Some("6442450944"),
            Some("4294967296"),
        );
        let argv: Vec<String> = wrapped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            vec![
                "--user",
                "--scope",
                "--quiet",
                "--unit=jack-sage-node-0000000000000001.scope",
                // #749: without this the transient unit lingers, and a killed attempt's unit name
                // then turns every retry into `Unit ... already exists`.
                "--collect",
                "--property=OOMPolicy=continue",
                "--property=MemoryMax=8G",
                // #916: reclaim below the wall (3/4 of the cap) and bound the compressed-page
                // charge (1/2), so the scope stops swapping into `MemoryMax`.
                "--property=MemoryHigh=6442450944",
                "--property=MemoryZSwapMax=4294967296",
                // `--` closes systemd-run's own options: everything after is payload argv. The
                // payload's PROGRAM is an argument to systemd-run (systemd-run is the program we
                // exec), then the payload's own args follow — `Command::get_args` excludes the
                // program, which is why it has to be pushed explicitly and checked here.
                "--",
                "/nonexistent/sage-gui",
            ],
            "the scope invocation must be exactly these options, then `--`, then the payload"
        );
        assert_eq!(
            wrapped.get_program(),
            std::ffi::OsStr::new("/usr/bin/systemd-run"),
            "the wrapper must exec the systemd-run it was given"
        );
    }

    /// #603: `cap = none` is the documented escape hatch, and it must emit NO `MemoryMax` property
    /// at all — not `MemoryMax=infinity`, not an empty value, which systemd rejects and which would
    /// turn "unbounded" into "the node never starts".
    #[cfg(unix)]
    #[test]
    fn a_none_cap_emits_no_memory_max() {
        let payload = Command::new("/nonexistent/sage-gui");
        let wrapped = scope_command(
            &payload,
            Path::new("/usr/bin/systemd-run"),
            "jack-sage-node-0000000000000001.scope",
            "none",
            "continue",
            true,
            None,
            None,
        );
        let argv: Vec<String> = wrapped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            !argv.iter().any(|a| a.starts_with("--property=MemoryMax")),
            "cap `none` must emit no MemoryMax at all, got {argv:?}"
        );
        // The rest of the scope invocation is unchanged: only the cap is dropped.
        assert!(argv.iter().any(|a| a == "--property=OOMPolicy=continue"));
        assert!(argv.iter().any(|a| a == "--scope"));
        assert!(argv.iter().any(|a| a == "--"));
    }

    /// #916: the size parser is what the derived properties rest on, and it must be STRICT. A cap
    /// it misreads would put `MemoryHigh` above `MemoryMax`, which systemd rejects — costing the
    /// whole scope, not just the property.
    #[cfg(unix)]
    #[test]
    fn the_size_parser_reads_systemd_sizes_and_refuses_the_rest() {
        assert_eq!(size_bytes("8G"), Some(8 * 1024 * 1024 * 1024));
        assert_eq!(size_bytes("512M"), Some(512 * 1024 * 1024));
        assert_eq!(size_bytes("8g"), Some(8 * 1024 * 1024 * 1024));
        assert_eq!(size_bytes("1073741824"), Some(1_073_741_824));
        assert_eq!(size_bytes(" 1K "), Some(1024));
        // Refusals: an empty suffix body, a non-number, a bare suffix, and an unknown suffix.
        assert_eq!(size_bytes("G"), None);
        assert_eq!(size_bytes(""), None);
        assert_eq!(size_bytes("eight"), None);
        assert_eq!(size_bytes("8X"), None);
        assert_eq!(size_bytes("8 G"), None);
    }

    /// #101: the REPAIR path derives every limit from [`node_scope_limits`], the same function the
    /// START path calls — so a scope repaired after an upgrade is written the numbers this Jack would
    /// have created it with, never a second formula that could drift from them.
    #[cfg(unix)]
    #[test]
    fn the_repair_issues_the_numbers_a_start_would() {
        std::env::set_var(NODE_SCOPE_MEMORY_MAX_ENV, "4G");
        let limits = node_scope_limits();
        std::env::remove_var(NODE_SCOPE_MEMORY_MAX_ENV);
        assert_eq!(
            limits.cap, "4G",
            "the operator's cap is passed through as set"
        );
        // Defensive: the repair only ever writes these two, and only at a share of THAT cap.
        assert_eq!(
            limits.high.as_deref(),
            Some("3221225472"),
            "high is 3/4 of 4G"
        );
        let high = limits.high.expect("parsable cap");
        assert!(
            size_bytes(&high).expect("numeric") < size_bytes("4G").expect("numeric"),
            "the soft limit must sit strictly below the wall it protects"
        );
    }

    /// #916: `none` and an unparsable cap yield NO derived share — never a guessed one.
    #[cfg(unix)]
    #[test]
    fn a_share_is_derived_only_from_a_parsable_cap() {
        assert_eq!(
            share_of("8G", 3, 4).as_deref(),
            Some("6442450944"),
            "three quarters of an 8G cap, in bytes"
        );
        assert_eq!(share_of("8G", 1, 2).as_deref(), Some("4294967296"));
        assert_eq!(share_of("none", 3, 4), None);
        assert_eq!(share_of("8X", 3, 4), None);
        // A zero cap would derive zero, which systemd rejects as a limit.
        assert_eq!(share_of("0G", 3, 4), None);
    }

    /// #916: both derived properties stay proportional to an OVERRIDDEN cap, and drop with `none`.
    /// The shares are computed from the cap rather than hardcoded, so a 4G box still gets a `high`
    /// below its own wall instead of one sized for an 8G default.
    #[cfg(unix)]
    #[test]
    fn the_derived_limits_follow_an_overridden_cap() {
        let payload = Command::new("/nonexistent/sage-gui");
        let wrapped = scope_command(
            &payload,
            Path::new("/usr/bin/systemd-run"),
            "jack-sage-node-0000000000000001.scope",
            "4G",
            "continue",
            true,
            share_of("4G", 3, 4).as_deref(),
            share_of("4G", 1, 2).as_deref(),
        );
        let argv: Vec<String> = wrapped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(argv.iter().any(|a| a == "--property=MemoryMax=4G"));
        assert!(
            argv.iter().any(|a| a == "--property=MemoryHigh=3221225472"),
            "high must be 3/4 of the OVERRIDDEN cap, got {argv:?}"
        );
        assert!(argv
            .iter()
            .any(|a| a == "--property=MemoryZSwapMax=2147483648"));
        // The high must sit strictly below the wall, or it reclaims nothing.
        let high = share_of("4G", 3, 4).expect("parsable");
        assert!(size_bytes(&high).expect("numeric") < 4 * 1024 * 1024 * 1024);
    }

    /// #749: on a systemd that refuses `OOMPolicy` on `--scope` the property must be ABSENT —
    /// and nothing else may be lost with it. 249 exits 1 on the whole invocation, so keeping the
    /// argument on such a host costs the scope entirely: no node, no cap, no isolation. The cap
    /// and the `--` terminator are the parts that must survive.
    /// #749: the bus variable is inferred ONLY when the session did not already supply one, and
    /// never at a path that does not exist — the negative control for the judge-file stalls.
    #[test]
    #[cfg(unix)]
    fn the_bus_variable_is_inferred_only_when_absent_and_real() {
        let dir = Path::new("/run/user/1000");
        assert_eq!(
            infer_runtime_dir(false, false, true, dir).as_deref(),
            Some(std::ffi::OsStr::new("/run/user/1000")),
            "with no bus variable at all the path must be supplied"
        );
        assert_eq!(
            infer_runtime_dir(true, false, true, dir),
            None,
            "XDG already set"
        );
        assert_eq!(
            infer_runtime_dir(false, true, true, dir),
            None,
            "bus address already set"
        );
        assert_eq!(
            infer_runtime_dir(false, false, false, dir),
            None,
            "no such directory"
        );
    }

    /// The version read is one line of `systemctl --version`; the parse is `nth(1)`, so the test
    /// pins the real wording. A shape change must fall back to `None` (unsupported), never to a
    /// number, or a redesign would silently re-enable the broken property.
    #[test]
    #[cfg(unix)]
    fn the_systemd_version_parses_the_major_of_the_real_banner() {
        let parse = |banner: &str| -> Option<u32> {
            banner
                .lines()
                .next()?
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()
        };
        assert_eq!(parse("systemd 249 (249.11-0ubuntu3.16)"), Some(249));
        assert_eq!(parse("systemd 252 (252.38-1~deb12u1)"), Some(252));
        assert_eq!(parse("systemd 259"), Some(259));
        assert_eq!(parse("no banner here"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    #[cfg(unix)]
    fn an_unsupported_systemd_omits_the_oom_policy_but_keeps_the_cap() {
        let payload = Command::new("/nonexistent/sage-gui");
        let wrapped = scope_command(
            &payload,
            Path::new("/usr/bin/systemd-run"),
            "jack-sage-node-0000000000000001.scope",
            "8G",
            "continue",
            false,
            Some("6442450944"),
            Some("4294967296"),
        );
        let argv: Vec<String> = wrapped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            !argv.iter().any(|a| a.starts_with("--property=OOMPolicy")),
            "an unsupported systemd must emit no OOMPolicy at all, got {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a == "--property=MemoryMax=8G"),
            "the cap must survive the policy being dropped, got {argv:?}"
        );
        assert!(argv.iter().any(|a| a == "--scope"));
        assert!(argv.iter().any(|a| a == "--"));
    }

    /// #603: two installs on ONE host must not share a scope.
    ///
    /// Each install runs its own node under its own `SAGE_HOME`. A shared unit name would put both
    /// nodes in one cgroup, so the `MemoryMax` written for one would OOM the other — the same class
    /// of defect as the attacher-cgroup bug, just relocated. The id is derived from the data root,
    /// so distinct roots must always produce distinct units.
    ///
    /// #749 makes the name unique PER START on top of that, so the same root no longer repeats its
    /// name: the restart after a judge install stops a unit and immediately starts another under
    /// the same name, which `systemd-run` rejects on some systemds. The install id must still be
    /// the part that distinguishes INSTALLS, and the per-start half must not remove it.
    #[test]
    fn two_installs_on_one_host_get_different_scopes() {
        // `/home/u/`, not a real-looking home: the publication scanners
        // (`ops/publish-gate.sh`, `conformance/gates/ip-fixtures/scan.py`) accept that synthetic
        // placeholder BY CONSTRUCTION and RED on any other `/home/<name>/` — a tree the lanes
        // publish cannot carry a plausible local absolute path, even inside a test.
        let a = node_scope_unit_name(Path::new("/home/u/.jack/sage"));
        let b = node_scope_unit_name(Path::new("/home/u/.jack-other/sage"));
        assert_ne!(a, b, "distinct data roots must get distinct scope units");
        assert!(
            a.starts_with(NODE_SCOPE_UNIT_PREFIX) && a.ends_with(".scope"),
            "the unit must be a .scope under Jack's own prefix, got {a}"
        );
        // The install id leads every name, and is the part that separates two installs — the
        // per-start stamp is appended, so it must not displace it.
        let id = format!(
            "{NODE_SCOPE_UNIT_PREFIX}-{:016x}-",
            install_id(Path::new("/home/u/.jack/sage"))
        );
        assert!(
            a.starts_with(&id),
            "the install id must lead the name, got {a}"
        );
        assert!(
            b.starts_with(&id.replace(
                &format!("{:016x}", install_id(Path::new("/home/u/.jack/sage"))),
                &format!("{:016x}", install_id(Path::new("/home/u/.jack-other/sage")))
            )),
            "the other install must carry its OWN id, got {b}"
        );
        // Per start, not per run: two names for one root differ, so a stopped unit's name is free.
        let again = node_scope_unit_name(Path::new("/home/u/.jack/sage"));
        assert_ne!(
            again, a,
            "a new start must take a fresh unit name, got {again}"
        );
    }

    /// #854: the three ways a start is left unscoped are decided in a FIXED order, and the order is
    /// the contract — an opt-out is an operator decision and outranks the host; a missing binary is
    /// reported even when there is no bus either, so the reader is sent looking for `systemd-run`
    /// rather than a bus. `NoUserBus` is third and last, reachable only on a host with a binary and
    /// nothing to talk to.
    #[cfg(unix)]
    #[test]
    fn the_scope_declines_in_order_and_no_user_bus_is_reachable_last() {
        let bin = || Some(PathBuf::from("/usr/bin/systemd-run"));

        // An opt-out wins over everything, including a healthy bus and a present binary.
        assert_eq!(
            scope_binary(true, bin(), true),
            Err(ScopeSkip::OptedOut),
            "the operator's decision must outrank the host"
        );
        // No binary: named as such, even with no bus — the two reasons must not be conflated.
        assert_eq!(
            scope_binary(false, None, false),
            Err(ScopeSkip::NoSystemdRun),
            "a host without systemd-run must be told so, not blamed for a bus"
        );
        // #854 itself: the binary is there and the bus is not.
        assert_eq!(
            scope_binary(false, bin(), false),
            Err(ScopeSkip::NoUserBus),
            "a binary with no user manager to talk to is the WSL2/container case"
        );
        // Non-vacuity guard: the happy path must actually reach the binary, or every arm above
        // could be passing for the wrong reason.
        assert_eq!(
            scope_binary(false, bin(), true),
            Ok(PathBuf::from("/usr/bin/systemd-run"))
        );
    }

    /// #854 with a REAL wrapper stub: a fake `systemd-run` that exits 1 the way the reported host
    /// does. This is the issue's own acceptance shape — the wrapper is refused, so the retry must be
    /// taken, and it must be taken exactly once (a second refusal after the retry does not loop).
    ///
    /// Driven through `scope_refused`, which is the whole decision the call site makes; the spawn
    /// around it is the same `spawn_detached` every other start uses.
    #[cfg(unix)]
    #[test]
    fn a_stub_systemd_run_that_reports_a_bus_error_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("jack-854-stub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("systemd-run");
        std::fs::write(
            &stub,
            "#!/bin/sh\necho 'Failed to connect to bus: No such file or directory' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut child = Command::new(&stub)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the stub spawns");
        assert!(
            scope_refused(&mut child),
            "a wrapper that exits 1 is a refusal and must license the unscoped retry"
        );

        // The opposite arm, or the check could be passing for the wrong reason: a wrapper that
        // stays alive is NOT a refusal, so a healthy `--scope` is left alone.
        let mut alive = Command::new("sleep")
            .arg("5")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sleep spawns");
        assert!(
            !scope_refused(&mut alive),
            "a live wrapper must not trigger the retry"
        );
        let _ = alive.kill();
        let _ = alive.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #854: the unscoped retry is for exactly one shape — a scoped start whose wrapper is already
    /// gone with a failure and no payload — and it happens exactly once.
    #[cfg(unix)]
    #[test]
    fn only_a_dead_scoped_start_with_no_payload_is_retried_once() {
        // The shape the retry exists for.
        assert!(scope_retry_eligible(true, false, false));
        // Already retried: never twice, or a host with a genuinely dead bus flappers.
        assert!(!scope_retry_eligible(true, false, true));
        // Nothing to fall back FROM when the start was already unscoped.
        assert!(!scope_retry_eligible(false, false, false));
        // A payload pid means the node really is running — leave the ordinary path alone.
        assert!(!scope_retry_eligible(true, true, false));
        // A payload does not license a second retry either.
        assert!(!scope_retry_eligible(true, true, true));
    }

    /// #854: the probe's three inputs, in the order they short-circuit. A named bus address is
    /// authoritative (it can point anywhere, and `systemd-run` honours it over the paths we check),
    /// then the two socket paths a session can legally use.
    #[cfg(unix)]
    #[test]
    fn a_user_bus_is_found_by_address_or_by_either_socket_path() {
        assert!(bus_present(true, false, false), "a named address is enough");
        assert!(
            bus_present(false, true, false),
            "the XDG runtime socket counts"
        );
        assert!(bus_present(false, false, true), "the per-uid socket counts");
        assert!(
            bus_present(false, true, true),
            "both sockets together are still one bus"
        );
        // The case the whole issue is about: systemd-run present, nothing answering.
        assert!(!bus_present(false, false, false));
    }

    /// #436 S1: Jack does not spawn or pre-configure the reranker any more. It sets NO
    /// `SAGE_RERANK_*` variable, so the node's own managed state (the `reranker_managed` preference
    /// persisted by `POST …/setup/start`) governs every boot instead of an env switch.
    /// #436 S3 route (a): the gate is SAGE's OWN managed judge, selected by ONE env value.
    /// `SAGE_HUNCH_URL`/`_INCLUDE_DOMAINS` name a judge SERVICE and are always removed; with the
    /// switch OFF even the managed model name is removed, so a launch environment cannot turn the
    /// gate on behind Jack's back.
    #[test]
    fn the_gate_switch_names_sages_managed_judge_and_nothing_else() {
        let mut on = Command::new("/nonexistent/sage-gui");
        on.env("SAGE_HUNCH_URL", "http://127.0.0.1:12401")
            .env("SAGE_HUNCH_INCLUDE_DOMAINS", "test.facts");
        apply_judge_env(&mut on, true, Some("cuda_v12"), judge_server::JUDGE_MODEL);
        assert_eq!(
            env_of(&on, "SAGE_LOCAL_JUDGE_MODEL").as_deref(),
            Some(std::ffi::OsStr::new(jack_sage::judge_server::JUDGE_MODEL))
        );
        assert!(
            env_of(&on, "SAGE_HUNCH_URL").is_none(),
            "a judge SERVICE must never override SAGE's managed judge"
        );
        assert!(env_of(&on, "SAGE_HUNCH_INCLUDE_DOMAINS").is_none());

        let mut off = Command::new("/nonexistent/sage-gui");
        off.env(
            "SAGE_LOCAL_JUDGE_MODEL",
            jack_sage::judge_server::JUDGE_MODEL,
        )
        .env("SAGE_HUNCH_URL", "http://127.0.0.1:12401")
        .env("SAGE_HUNCH_INCLUDE_DOMAINS", "test.facts");
        apply_judge_env(&mut off, false, Some("cuda_v12"), judge_server::JUDGE_MODEL);
        assert!(
            env_of(&off, "SAGE_LOCAL_JUDGE_MODEL").is_none(),
            "with the switch OFF even an inherited model name must not enable the gate"
        );
        assert!(env_of(&off, "SAGE_HUNCH_URL").is_none());
        assert!(env_of(&off, "SAGE_HUNCH_INCLUDE_DOMAINS").is_none());
    }

    /// #436 S3 route (a): the judge is ONE per device — SAGE's managed Ollama, started with the
    /// node. The only path that can add an engine is the prep call, and only the process that
    /// started the node reaches it; an attacher joins. The `Nothing` arm is what proves a second
    /// Jack cannot spawn a second judge: a status that says installed + running sends neither
    /// `install-ollama` nor `start-ollama`.
    #[test]
    fn a_second_jack_reads_the_running_engine_and_starts_no_second_judge() {
        let status =
            |engine_installed, running, install_supported| jack_sage::judge_server::OllamaStatus {
                engine_installed,
                running,
                install_supported,
            };
        assert_eq!(
            judge_prep(status(true, true, true)),
            JudgePrep::Nothing,
            "a second Jack must adopt the engine the node started"
        );
        assert_eq!(
            judge_prep(status(true, false, true)),
            JudgePrep::Start,
            "a downed engine is the device's one engine being started, not a second one"
        );
        assert_eq!(judge_prep(status(false, false, true)), JudgePrep::Install);
        assert_eq!(
            judge_prep(status(false, false, false)),
            JudgePrep::Unsupported
        );
    }

    /// With no Jack-owned GPU reranker the node gets an EXPLICIT OFF, not a silent absence: an
    /// inherited launcher value (`SAGE_RERANK_ENABLED=1` + a stale URL) must not point the node at
    /// an endpoint nothing serves. The off write goes to the NODE; the mode decision itself is
    /// [`resolve_rerank_mode`]'s (an explicit off in Jack's own environment beats a stored
    /// `reranker_managed=1`, and [`disable_rerank`] clears that preference).
    #[test]
    fn the_off_path_spawns_the_node_with_the_reranker_off() {
        let mut cmd = Command::new("/nonexistent/sage-gui");
        cmd.env("SAGE_RERANK_ENABLED", "1")
            .env("SAGE_RERANK_KIND", "llamacpp")
            .env("SAGE_RERANK_URL", "http://127.0.0.1:9999")
            .env("SAGE_RERANK_MODEL", "stale");
        apply_rerank_env(&mut cmd, None);
        assert_eq!(
            env_of(&cmd, "SAGE_RERANK_ENABLED").as_deref(),
            Some(std::ffi::OsStr::new("0"))
        );
        for key in ["SAGE_RERANK_KIND", "SAGE_RERANK_URL", "SAGE_RERANK_MODEL"] {
            assert!(
                env_of(&cmd, key).is_none(),
                "{key} must be removed, not inherited"
            );
        }
    }

    /// With Jack's GPU server running, the node gets the full endpoint triple the reranker tier
    /// reads at boot, so its first recall can be reranked rather than falling back silently.
    #[test]
    fn the_gpu_endpoint_spawns_the_node_with_the_full_rerank_triple() {
        let target = RerankTarget {
            url: "http://127.0.0.1:9501".to_string(),
            model: JACK_MODEL.to_string(),
            kind: RerankKind::LlamaCpp,
        };
        let mut cmd = Command::new("/nonexistent/sage-gui");
        apply_rerank_env(&mut cmd, Some(&target));
        assert_eq!(
            env_of(&cmd, "SAGE_RERANK_ENABLED").as_deref(),
            Some(std::ffi::OsStr::new("1"))
        );
        assert_eq!(
            env_of(&cmd, "SAGE_RERANK_KIND").as_deref(),
            Some(std::ffi::OsStr::new("llamacpp"))
        );
        assert_eq!(
            env_of(&cmd, "SAGE_RERANK_URL").as_deref(),
            Some(std::ffi::OsStr::new("http://127.0.0.1:9501"))
        );
        assert_eq!(
            env_of(&cmd, "SAGE_RERANK_MODEL").as_deref(),
            Some(std::ffi::OsStr::new(JACK_MODEL))
        );
    }

    /// #536: the off switch wins over everything, and the managed CPU tier exists only behind an
    /// explicit `SAGE_RERANK_ENABLED=1`. Unset is GPU-or-nothing: a non-GPU placement is OFF, never
    /// an implicit CPU fallback. Unset/empty are NOT an ask (the #448 rule).
    #[test]
    fn an_explicit_off_beats_the_stored_preference_and_the_cpu_tier_needs_an_opt_in() {
        use RerankMode::{Gpu, ManagedCpu, Off};
        use RerankSwitch::{Absent, Off as OffSwitch, On};
        use Target::{Cpu, Gpu as GpuTarget, Unverified};

        for target in [GpuTarget, Cpu, Unverified] {
            assert_eq!(
                resolve_rerank_mode(OffSwitch, target, false),
                Off,
                "an explicit SAGE_RERANK_ENABLED=0 must be OFF for {target:?}"
            );
        }
        assert_eq!(resolve_rerank_mode(On, GpuTarget, false), Gpu);
        assert_eq!(resolve_rerank_mode(Absent, GpuTarget, false), Gpu);
        assert_eq!(
            resolve_rerank_mode(On, Cpu, false),
            ManagedCpu,
            "an explicit =1 is the only way a CPU host gets the managed tier"
        );
        assert_eq!(resolve_rerank_mode(On, Unverified, false), ManagedCpu);
        assert_eq!(
            resolve_rerank_mode(Absent, Cpu, false),
            Off,
            "no implicit CPU fallback"
        );
        assert_eq!(
            resolve_rerank_mode(Absent, Unverified, false),
            Off,
            "no inventory is not a licence for a CPU sidecar"
        );

        // #676: a configured remote beats the local tiers — including a usable GPU, which is the
        // arm a naive `Target::Gpu` match would win first — and an explicit off still wins over it.
        use RerankMode::Remote;
        assert_eq!(
            resolve_rerank_mode(Absent, GpuTarget, true),
            Remote,
            "a configured remote must not be pre-empted by a local GPU tier"
        );
        assert_eq!(resolve_rerank_mode(On, Cpu, true), Remote);
        assert_eq!(resolve_rerank_mode(Absent, Unverified, true), Remote);
        for target in [GpuTarget, Cpu, Unverified] {
            assert_eq!(
                resolve_rerank_mode(OffSwitch, target, true),
                Off,
                "an explicit SAGE_RERANK_ENABLED=0 must beat a configured remote for {target:?}"
            );
        }

        // The switch parse: unset and empty are no ask; the falsy words are off; anything else on.
        for raw in [None, Some(""), Some("   ")] {
            assert_eq!(parse_rerank_switch(raw), Absent, "{raw:?}");
        }
        for raw in ["0", "off", "FALSE", " no "] {
            assert_eq!(parse_rerank_switch(Some(raw)), OffSwitch, "{raw:?}");
        }
        for raw in ["1", "on", "true", "yes"] {
            assert_eq!(parse_rerank_switch(Some(raw)), On, "{raw:?}");
        }
    }

    /// #451: the device-aware `SAGE_RERANK_MAX_CANDIDATES` cap is the ONE size knob Jack sets.
    /// A CPU tier gets the measured 10-document bound; a GPU tier may ask for the full pool
    /// (20 top_k × SAGE's oversample 2). The env is present in the spawned node exactly once.
    #[test]
    fn the_rerank_pool_cap_follows_the_device_tier() {
        use jack_sage::placement::{Backend, GpuDevice};

        assert_eq!(
            rerank_max_candidates_for(Target::Gpu),
            RERANK_MAX_CANDIDATES_GPU
        );
        assert_eq!(
            rerank_max_candidates_for(Target::Cpu),
            RERANK_MAX_CANDIDATES_CPU
        );
        assert_eq!(
            rerank_max_candidates_for(Target::Unverified),
            RERANK_MAX_CANDIDATES_CPU,
            "an unverified tier is unknown, never a licence for the larger pool"
        );

        // THE DEFECT: the fleet host places the EMBEDDER on the GPU and the RERANKER on the CPU.
        // Keyed off the embed record this yielded 40 for a CPU-only reranker; keyed off the rerank
        // target it must be the CPU bound.
        let mixed = placement::plan(
            &[ModelKind::Embed.request(), ModelKind::Rerank.request()],
            &[GpuDevice {
                index: 0,
                name: "test-gpu".to_string(),
                backend: Backend::Cuda,
                total_mib: 8192,
                free_mib: 8192,
                compute: Some((8, 7)),
            }],
            Inventory::Probed,
            &Overrides::none().set(ModelKind::Rerank, Target::Cpu),
        );
        assert_eq!(
            mixed.target(ModelKind::Embed),
            Target::Gpu,
            "the fixture must really put the embedder on the GPU, or it does not reproduce the bug"
        );
        assert_eq!(
            rerank_max_candidates_for(mixed.target(ModelKind::Rerank)),
            RERANK_MAX_CANDIDATES_CPU,
            "a GPU embedder with a CPU reranker must not be handed the GPU pool"
        );

        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            Path::new("/tmp/sage-home"),
            test_ports(),
            RERANK_MAX_CANDIDATES_GPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        let entries: Vec<_> = cmd
            .get_envs()
            .filter(|(k, _)| *k == std::ffi::OsStr::new(RERANK_MAX_CANDIDATES_ENV))
            .collect();
        assert_eq!(entries.len(), 1, "the cap is set exactly once");
        assert_eq!(
            entries[0].1,
            Some(std::ffi::OsStr::new("40")),
            "a GPU tier caps at the full ask"
        );
    }

    /// #695: the arm's two spawn arms, asserted on the built command rather than on a running
    /// node. ON sets the node variable to the canonical `1`; OFF REMOVES it, so an inherited
    /// launcher value cannot reorder recall results while every surface reports the switch off.
    #[test]
    fn the_outcome_ranking_arm_sets_or_removes_the_node_variable() {
        let key = std::ffi::OsStr::new(NODE_OUTCOME_RANKING_ENV);
        let mut on = Command::new("/nonexistent/sage-gui");
        on.env(NODE_OUTCOME_RANKING_ENV, "0"); // a stale inherited value must be overwritten
        apply_outcome_ranking_env(&mut on, true);
        let set: Vec<_> = on.get_envs().filter(|(k, _)| *k == key).collect();
        assert_eq!(
            set.len(),
            1,
            "the arm must leave exactly ONE entry for the key, not a set plus a stale one"
        );
        assert_eq!(
            set[0].1,
            Some(std::ffi::OsStr::new("1")),
            "the node gets the canonical truthy value, overwriting any inherited one"
        );

        let mut off = Command::new("/nonexistent/sage-gui");
        off.env(NODE_OUTCOME_RANKING_ENV, "1");
        apply_outcome_ranking_env(&mut off, false);
        assert!(
            env_of(&off, NODE_OUTCOME_RANKING_ENV).is_none(),
            "with the switch OFF an inherited enable must be REMOVED, not passed through"
        );
        // Removal is recorded as a removal, not as an absence: the child genuinely loses the
        // variable even though Jack's own environment still has it.
        assert!(
            off.get_envs()
                .any(|(k, v)| k == std::ffi::OsStr::new(NODE_OUTCOME_RANKING_ENV) && v.is_none()),
            "the removal must be on the command, or the wrapper (#603) cannot reproduce it"
        );
    }

    /// #840: the retry-interval arm's two spawn arms, mirroring the #695 test above. An interval is
    /// forwarded VERBATIM (the operator's spelling is the node's input); no interval REMOVES the
    /// variable, so an inherited launcher value cannot re-judge held memories behind a Jack whose
    /// own lock documents the switch as off.
    #[test]
    fn the_gate_retry_arm_sets_or_removes_the_node_variable() {
        let key = std::ffi::OsStr::new(NODE_GATE_RETRY_UNAVAILABLE_ENV);
        let mut on = Command::new("/nonexistent/sage-gui");
        on.env(NODE_GATE_RETRY_UNAVAILABLE_ENV, "9h"); // a stale inherited value must be overwritten
        apply_gate_retry_env(&mut on, Some("15m"));
        let set: Vec<_> = on.get_envs().filter(|(k, _)| *k == key).collect();
        assert_eq!(
            set.len(),
            1,
            "the arm must leave exactly ONE entry for the key, not the new value plus the stale one"
        );
        assert_eq!(
            set[0].1,
            Some(std::ffi::OsStr::new("15m")),
            "the operator's own interval reaches the node untouched"
        );

        let mut off = Command::new("/nonexistent/sage-gui");
        off.env(NODE_GATE_RETRY_UNAVAILABLE_ENV, "15m");
        apply_gate_retry_env(&mut off, None);
        assert!(
            env_of(&off, NODE_GATE_RETRY_UNAVAILABLE_ENV).is_none(),
            "with no interval an inherited one must be REMOVED, not passed through"
        );
        assert!(
            off.get_envs().any(
                |(k, v)| k == std::ffi::OsStr::new(NODE_GATE_RETRY_UNAVAILABLE_ENV) && v.is_none()
            ),
            "the removal must be on the command, or the wrapper (#603) cannot reproduce it"
        );
    }

    /// #840: what Jack forwards, and what it withholds. Validated here rather than left to the node
    /// so a typo behaves the same whether or not a node ever starts; the node would warn and carry
    /// on with the hold rather than fail, so forwarding a non-duration is a silent no-op.
    #[test]
    fn a_retry_interval_is_forwarded_only_when_it_is_a_positive_go_duration() {
        for good in ["15m", "90s", "1h30m", "500ms", ".5h", " 15m ", "2h45m10s"] {
            assert!(
                parse_retry_interval(Some(good)).is_some(),
                "{good:?} is a positive Go duration and must be forwarded"
            );
        }
        assert_eq!(
            parse_retry_interval(Some(" 15m ")).as_deref(),
            Some("15m"),
            "whitespace is trimmed, and only whitespace — the node trims too"
        );
        // Everything the node folds to zero, plus the shapes it folds to a WARNING, plus the two
        // that are syntactically fine but mean off, is withheld.
        for off in [
            "0", "0s", "0.0m", "", "   ", "-5m", "15", "m", "15x", "15 m", "5s5",
        ] {
            assert!(
                parse_retry_interval(Some(off)).is_none(),
                "{off:?} is not a positive Go duration and must be withheld"
            );
        }
        assert!(
            parse_retry_interval(None).is_none(),
            "unset must be withheld, which is the default"
        );
        // `ms` must not be read as `m` plus a stray `s`: the longest unit wins.
        assert_eq!(
            parse_retry_interval(Some("250ms")).as_deref(),
            Some("250ms")
        );
    }

    /// spawned before this arm existed.
    ///
    /// The assertion is on the child's EFFECTIVE environment, not on `get_envs()`. Rust records a
    /// `env_remove` as a `(key, None)` removal entry, so the raw list carries a marker even when
    /// nothing was inherited — comparing raw lists would fail for a reason that never reaches the
    /// node. What the node actually sees is the set-variable map, and that is what must not move.
    #[test]
    fn the_switch_off_leaves_the_nodes_environment_byte_identical() {
        // The effective environment: exactly the variables the child would receive.
        fn effective(cmd: &Command) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
            let mut vars: Vec<_> = cmd
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_os_string(), v.to_os_string())))
                .collect();
            vars.sort();
            vars
        }

        // Bare launch: nothing inherited, so the node must be told nothing either way.
        let mut off = Command::new("/nonexistent/sage-gui");
        let before = effective(&off);
        apply_outcome_ranking_env(&mut off, false);
        assert_eq!(
            before,
            effective(&off),
            "with nothing inherited, the switch OFF must not add or change a single variable"
        );
        assert!(
            env_of(&off, NODE_OUTCOME_RANKING_ENV).is_none(),
            "the node must not receive the outcome-ranking variable at all"
        );

        // Launcher-inherited enable: the ONLY change is that the stale value is taken away. Every
        // other variable is untouched, so nothing else about the child can drift.
        let mut stale = Command::new("/nonexistent/sage-gui");
        stale.env("PATH", "/usr/bin:/bin").env("HOME", "/tmp");
        let mut expected: Vec<_> = effective(&stale);
        expected.sort();
        stale.env(NODE_OUTCOME_RANKING_ENV, "1");
        apply_outcome_ranking_env(&mut stale, false);
        assert_eq!(
            expected,
            effective(&stale),
            "removing the inherited enable must leave every OTHER variable byte-identical"
        );
        assert!(
            env_of(&stale, NODE_OUTCOME_RANKING_ENV).is_none(),
            "and the inherited enable itself must be gone, not merely disabled"
        );
    }

    /// #451: a recorded reranker yields a watch EVEN WHEN today's two logs do not exist. The old
    /// `metadata(...).ok()?` turned the shared-device shape — the sidecar was spawned by another
    /// SAGE home on 8082, so `<jack home>/rerankd.log` never appears — into `None`, and the caller
    /// then returned without writing a line. A watch here forces the loud UNVERIFIED verdict.
    #[test]
    fn a_recorded_reranker_yields_a_watch_without_its_logs() {
        let dir = std::env::temp_dir().join(format!("jack-451-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            sentinel(&dir),
            serde_json::json!({
                "addr": "127.0.0.1:1",
                "rerank": {"url": "http://127.0.0.1:8082", "log": dir.join("rerankd.log")}
            })
            .to_string(),
        )
        .unwrap();
        let watch = rerank_watch_start_at(&dir).expect("a recorded reranker is watched");
        assert_eq!(watch.sidecar, dir.join("rerankd.log"));
        assert_eq!(watch.node, dir.join(NODE_LOG));
        assert_eq!(watch.sidecar_offset, 0, "an absent log starts at offset 0");
        assert_eq!(watch.node_offset, 0);

        // With no reranker recorded there is nothing local to witness (a remote endpoint).
        std::fs::write(
            sentinel(&dir),
            serde_json::json!({"addr": "127.0.0.1:1"}).to_string(),
        )
        .unwrap();
        assert!(rerank_watch_start_at(&dir).is_none());
    }

    fn test_ports() -> NodePorts {
        NodePorts {
            rest: 1,
            tls: 2,
            cmt_rpc: 3,
            cmt_p2p: 4,
        }
    }

    fn env_of(cmd: &Command, key: &str) -> Option<std::ffi::OsString> {
        cmd.get_envs().find_map(|(k, v)| {
            if k == key {
                v.map(std::ffi::OsStr::to_os_string)
            } else {
                None
            }
        })
    }

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack335-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn id_of(seed: &[u8]) -> String {
        jack_sage::SageSigner::from_seed(seed)
            .expect("32-byte Ed25519 seed")
            .agent_id()
            .to_string()
    }

    /// #335: on a fresh home Jack signs with a SEPARATE companion key and leaves `<home>/agent.key`
    /// absent, so the node mints its own genesis Root key there. This checks the on-disk layout AND
    /// the built spawn env (all three bootstrap values, not one var), then simulates the node's mint
    /// and asserts the genesis admin id differs from the companion agent id. No live node is started.
    #[test]
    fn a_fresh_home_keeps_the_companion_identity_distinct_from_the_nodes_root() {
        let home = temp_home("fresh").join("sage");
        private_dir(&home).unwrap();
        let companion = ensure_companion_key(&home).unwrap();

        assert!(
            companion.is_file(),
            "the companion key is minted before the first spawn"
        );
        assert!(
            !home.join("agent.key").exists(),
            "Jack must not place its key at <home>/agent.key; the node mints its Root there"
        );
        assert!(!legacy_layout(&home), "a fresh layout is not legacy");
        assert_eq!(ensure_client_key_in(&home).unwrap(), companion);
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&home), 0o700, "the SAGE home is owner-only");
            assert_eq!(
                mode_of(&home.join("agents")),
                0o700,
                "agents/ is owner-only"
            );
            assert_eq!(
                mode_of(&companion_key_dir(&home)),
                0o700,
                "agents/jack is owner-only"
            );
            assert_eq!(
                mode_of(&companion),
                0o600,
                "the companion key is owner-only"
            );
        }

        // The built command carries the genesis-only bootstrap ...
        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            &home,
            test_ports(),
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        assert_eq!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_KEY_FILE").as_deref(),
            Some(companion.as_os_str()),
            "the bootstrap must name the companion key"
        );
        assert_eq!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_HOME_DOMAIN").as_deref(),
            Some(std::ffi::OsStr::new(
                jack_sage::split_base_domain().as_str()
            )),
            "the bootstrap grants the domain Jack actually writes to (#909)"
        );
        assert_eq!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_CLEARANCE").as_deref(),
            Some(std::ffi::OsStr::new("1"))
        );
        // ... and NOT the pre-#335 node knob.
        assert!(
            !cmd.get_envs().any(|(k, _)| k == "SAGE_IDENTITY_PATH"),
            "the node-identity env from !768 is gone"
        );

        // Simulate the node minting its genesis Root key at <home>/agent.key. The genesis
        // initial_admin is that key's id, which must differ from the companion's.
        let companion_id = id_of(&std::fs::read(&companion).unwrap());
        let root_seed = [7u8; 32];
        std::fs::write(home.join("agent.key"), root_seed).unwrap();
        let genesis_admin = id_of(&root_seed);
        assert_ne!(
            genesis_admin, companion_id,
            "the genesis initial_admin must differ from the companion agent id"
        );

        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// #909: the genesis bootstrap grants `split_base_domain()`, NOT the `AGENT_DOMAIN` constant, so
    /// an operator who names a domain with `JACK_SAGE_DOMAIN` sees that domain granted at genesis.
    ///
    /// The neighbouring #335 test asserts the env equals `split_base_domain()` as well, but it also
    /// passes on the pre-#909 code whenever the variable is unset — there the constant IS the base
    /// domain, so the two implementations are indistinguishable. Only an override separates them,
    /// which makes this the arm that is red on main.
    #[test]
    fn the_genesis_bootstrap_carries_the_jack_sage_domain_override() {
        let home = temp_home("domain-override").join("sage");
        private_dir(&home).unwrap();
        ensure_companion_key(&home).unwrap();

        let previous = std::env::var("JACK_SAGE_DOMAIN").ok();
        std::env::set_var("JACK_SAGE_DOMAIN", "ops.facts");
        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            &home,
            test_ports(),
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        let granted = env_of(&cmd, "SAGE_VENDORED_AGENT_HOME_DOMAIN");
        // Restore before asserting, so a failure cannot leak the override into the next test.
        match previous {
            Some(old) => std::env::set_var("JACK_SAGE_DOMAIN", old),
            None => std::env::remove_var("JACK_SAGE_DOMAIN"),
        }

        assert_eq!(
            granted.as_deref(),
            Some(std::ffi::OsStr::new("ops.facts")),
            "the genesis grant must follow JACK_SAGE_DOMAIN, not the AGENT_DOMAIN constant"
        );

        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// #539: a pre-#335 home (the node's key at the top, no `agents/jack/`) is MIGRATED. It used to
    /// be left untouched and Jack signed with `<home>/agent.key` — the node's genesis-admin
    /// credential — which is exactly what made a lane arrive at the board as Root. Jack now mints a
    /// separate ordinary companion identity beside the node's key and signs with that; the node's
    /// key file is never modified and never used as the client identity.
    #[test]
    fn a_legacy_home_is_migrated_to_an_ordinary_companion_identity() {
        let dir = temp_home("legacy");
        let home = dir.join("sage");
        std::fs::create_dir_all(&home).unwrap();
        let node_key = home.join("agent.key");
        std::fs::write(&node_key, [3u8; 32]).unwrap();
        std::fs::write(home.join("config.yaml"), "agent_key_file: /x/agent.key\n").unwrap();
        // A real pre-#335 home is an EXISTING node, so its chain is already born. Without this the
        // fixture would be an uninitialized home and would (correctly) get the genesis bootstrap.
        let genesis = node_genesis_path(&home);
        std::fs::create_dir_all(genesis.parent().unwrap()).unwrap();
        std::fs::write(&genesis, "{}").unwrap();
        let before = std::fs::read(&node_key).unwrap();

        assert!(
            legacy_layout(&home),
            "a home with no companion dir is legacy"
        );
        // The client identity is the companion even BEFORE it exists — never the node's key.
        assert_ne!(
            companion_key_path(&home),
            node_key,
            "Jack must never select the node's genesis-admin key as its client identity"
        );
        let key = ensure_client_key_in(&home).unwrap();
        assert_eq!(
            key,
            companion_key_path(&home),
            "a legacy home is migrated to the companion identity"
        );
        assert!(key.is_file(), "the companion key is minted on migration");
        assert_ne!(
            std::fs::read(&key).unwrap(),
            before,
            "the companion key is a distinct key, not the node's copied"
        );
        assert_eq!(
            std::fs::read(&node_key).unwrap(),
            before,
            "the node's genesis-admin key is never modified"
        );
        assert!(
            !legacy_layout(&home),
            "after migration the home is no longer legacy, so the migration runs once"
        );

        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            &home,
            test_ports(),
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        assert!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_KEY_FILE").is_none(),
            "an already-initialized node (no first init) must not be re-bootstrapped"
        );
        assert!(!cmd.get_envs().any(|(k, _)| k == "SAGE_IDENTITY_PATH"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #539: a legacy home whose chain already exists must never receive the genesis-only
    /// companion bootstrap, even after migration makes `legacy_layout` false. The genesis is the
    /// only marker: key files can be created and cannot move a born chain.
    #[test]
    fn a_migrated_legacy_home_with_a_genesis_is_never_re_bootstrapped() {
        let dir = temp_home("539-legacy-genesis");
        let home = dir.join("sage");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        let genesis = node_genesis_path(&home);
        std::fs::create_dir_all(genesis.parent().unwrap()).unwrap();
        std::fs::write(&genesis, "{}").unwrap();

        assert!(legacy_layout(&home));
        ensure_client_key_in(&home).unwrap();
        assert!(
            !legacy_layout(&home),
            "migration clears the legacy marker (this is what used to gate the bootstrap)"
        );
        assert!(
            !performs_first_init(&home),
            "an existing genesis forbids the bootstrap regardless of the key layout"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #523: the bootstrap decision follows the node's GENESIS, not `config.yaml`. A config file
    /// alone is not an initialized chain — an installer (or a prepared input) can write it while
    /// the genesis does not exist yet — so the serve that creates the genesis must still carry the
    /// companion bootstrap. Once the genesis exists, the node ignores it and Jack must not send it.
    #[test]
    fn the_bootstrap_follows_the_genesis_not_the_config_file() {
        let dir = temp_home("523-genesis");
        let home = dir.join("sage");
        private_dir(&home).unwrap();

        // A prepared `config.yaml` with no genesis: the node is still uninitialized, so THIS
        // serve is the one that initializes it and must send the bootstrap.
        std::fs::write(home.join("config.yaml"), "data_dir: data\n").unwrap();
        assert!(
            performs_first_init(&home),
            "config.yaml without a genesis is not an initialized chain"
        );
        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            &home,
            test_ports(),
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        assert!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_KEY_FILE").is_some(),
            "the genesis-creating serve must carry the companion bootstrap even when config.yaml \
             was prepared earlier"
        );

        // Once the genesis exists the chain is initialized, whatever wrote config.yaml.
        let genesis = node_genesis_path(&home);
        std::fs::create_dir_all(genesis.parent().unwrap()).unwrap();
        std::fs::write(&genesis, "{}").unwrap();
        assert!(
            !performs_first_init(&home),
            "an existing genesis must never be re-bootstrapped"
        );
        let cmd = spawn_command(
            Path::new("/nonexistent/sage-gui"),
            &home,
            test_ports(),
            RERANK_MAX_CANDIDATES_CPU,
            None,
            judge_server::JUDGE_MODEL,
            None,
        );
        assert!(
            env_of(&cmd, "SAGE_VENDORED_AGENT_KEY_FILE").is_none(),
            "an initialized chain must not be re-bootstrapped"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #364: the wait is bounded, and every surface says the fact was NOT stored — the whole
    /// defect was that "still starting" was silent and read as an ordinary empty brain.
    #[test]
    fn the_first_setup_window_is_bounded_and_names_the_wait() {
        assert_eq!(
            STARTUP_GRACE_MSG,
            "SAGE is still starting (one-time, ~16 min)"
        );
        assert!(setup_window_open(1_000, 1_000));
        assert!(setup_window_open(1_000, 1_000 + SETUP_CAP_SECS - 1));
        assert!(!setup_window_open(1_000, 1_000 + SETUP_CAP_SECS));
        assert!(!setup_window_open(1_000, 1_000 + SETUP_CAP_SECS + 1));
        // The message must never imply the fact landed: that read is the bug.
        let msg = grace_message_for(None);
        assert!(msg.starts_with(STARTUP_GRACE_MSG), "got {msg:?}");
        let with_height = grace_message_for(Some(SetupProgress {
            state: SetupState::Waiting,
            height: Some(8),
        }));
        assert!(
            with_height.contains("block 8"),
            "the wait must carry the real height, got {with_height:?}"
        );
        // Job 141781: `/ready` said waiting while the CMT `/status` had published no height yet.
        // The parenthetical must survive as "block not yet reported" — dropping it leaves the bare
        // "still starting" sentence the hold arm cannot tell apart from a turn that says nothing.
        let no_height = grace_message_for(Some(SetupProgress {
            state: SetupState::Waiting,
            height: None,
        }));
        assert!(
            no_height.contains("(first-time setup: block not yet reported)"),
            "an unreported height must still be named as unreported, got {no_height:?}"
        );
        assert!(
            no_height.to_ascii_lowercase().contains("not stored"),
            "the wait must say the memory was NOT stored, got {no_height:?}"
        );
        assert!(
            msg.to_ascii_lowercase().contains("not stored"),
            "the wait must say the memory was NOT stored, got {msg:?}"
        );
    }

    /// #364: the voter block is the pinned node's own `VoterStatus` (`internal/metrics/health.go`
    /// → `internal/voter/voter.go`), and a body WITHOUT it must read as unobservable, never as
    /// "the voter is idle". That misread is what made job 141023's `voter=absent` look like a
    /// missing auto-voter when the node itself was not answering.
    #[test]
    fn the_voter_block_is_read_from_ready_and_never_invented() {
        let reported = serde_json::json!({
            "status": "ready",
            "vendored_agent": {"checked": true, "required": true, "ok": true, "state": "ready"},
            "voter": {"checked": true, "running": true, "validator_id": "ab12cd34",
                      "last_vote_unix": 0, "pending_proposed": 1,
                      "oldest_proposed_age_seconds": 61.2},
        });
        assert_eq!(
            parse_voter_block(&reported),
            Some(VoterStatus {
                running: true,
                checked: true,
                pending_proposed: 1
            })
        );

        // The 141023 shape: the node answered nothing at all, so the gate printed `voter=absent`.
        let no_block = serde_json::json!({"status": "ready"});
        assert_eq!(parse_voter_block(&no_block), None);
        // A block that never took a tick reports no measurement — checked=false is not "idle".
        let unticked = serde_json::json!({
            "voter": {"checked": false, "running": true, "validator_id": "ab12cd34",
                      "last_vote_unix": 0, "pending_proposed": 0},
        });
        assert_eq!(
            parse_voter_block(&unticked),
            Some(VoterStatus {
                running: true,
                checked: false,
                pending_proposed: 0
            })
        );
    }

    /// #364: a ZERO from the voter block is not "drained", because `pending_proposed` is a per-tick
    /// snapshot and the teardown of the writing turn runs before the next tick can see the row
    /// (job 141339: row present + indexed, `votes=(0,'')`, node gone 0.5 s after the store turn).
    /// So a zero, an unticked block and an unreadable block all keep polling; only a voter that is
    /// NOT running stops (nothing can drain it), and a running voter's positive backlog holds.
    #[test]
    fn a_stale_zero_from_the_voter_block_keeps_polling_instead_of_stopping() {
        let v = |running, checked, pending_proposed| VoterStatus {
            running,
            checked,
            pending_proposed,
        };
        assert_eq!(vote_poll_step(Some(&v(true, true, 1))), VotePoll::Hold);
        assert_eq!(
            vote_poll_step(Some(&v(true, true, 0))),
            VotePoll::KeepPolling
        );
        assert_eq!(
            vote_poll_step(Some(&v(true, false, 0))),
            VotePoll::KeepPolling
        );
        assert_eq!(vote_poll_step(None), VotePoll::KeepPolling);
        assert_eq!(vote_poll_step(Some(&v(false, true, 1))), VotePoll::Stop);
        assert_eq!(vote_poll_step(Some(&v(false, false, 0))), VotePoll::Stop);
    }

    /// #364: the hold is measured from the FIRST hold, so a backlog that can never drain (an app
    /// that refuses legacy `proposed` rows) stops pinning the node's four ports after the cap.
    #[test]
    fn the_vote_hold_is_bounded_from_the_first_hold() {
        assert!(vote_hold_within_cap(None, 1_000));
        assert!(vote_hold_within_cap(Some(1_000), 1_000));
        assert!(vote_hold_within_cap(
            Some(1_000),
            1_000 + VOTE_HOLD_CAP_SECS - 1
        ));
        assert!(!vote_hold_within_cap(
            Some(1_000),
            1_000 + VOTE_HOLD_CAP_SECS
        ));
    }

    /// One CPU reading at `micros` after `base`, carrying `ticks` cumulative ticks (#603).
    fn cpu_at(base: Instant, micros: u64, ticks: u64) -> CpuSample {
        CpuSample {
            ticks,
            at: base + Duration::from_micros(micros),
        }
    }

    /// The rate between two readings `micros` apart, from tick counters `from` and `to` (#603).
    /// A helper so each case below stays one short line.
    fn rate(from: u64, to: u64, micros: u64) -> Option<u64> {
        let base = Instant::now();
        cpu_pct_between(cpu_at(base, 0, from), cpu_at(base, micros, to))
    }

    /// #603: the tick delta over the WALL-CLOCK delta is the rate. The arithmetic is a pure function
    /// precisely so these cases need no process, no `/proc` and no live node — a test that needed a
    /// real pid could not run in CI's shape, and sampling the operator's node from a test would be
    /// the one thing this module must never do.
    #[test]
    fn the_cpu_percentage_is_ticks_over_wall_clock() {
        // 100 ticks in one second at PROC_CLK_TCK=100 is exactly one core, i.e. 100%.
        assert_eq!(rate(0, 100, 1_000_000), Some(100));
        // The same ticks over TWO seconds is half a core — the window width is the divisor, which
        // is what makes a lifetime average and a live rate different numbers for one process.
        assert_eq!(rate(0, 100, 2_000_000), Some(50));
        // #603's measured defect: 82% of one core over a one-second window, read as a delta of
        // lifetime counters rather than as `ps`'s average.
        assert_eq!(rate(1_000, 1_082, 1_000_000), Some(82));
        // Above one core is REAL (a multi-threaded node), not a bug to be capped away: note 32479
        // measured 82–115%, and clamping would blur the top of the range the mark distinguishes.
        assert_eq!(rate(0, 115, 1_000_000), Some(115));
        // A fully idle node: the counter stands still and the rate is zero, not "unobservable".
        assert_eq!(rate(500, 500, 1_000_000), Some(0));
    }

    /// #603: a window NARROWER than [`NODE_CPU_SAMPLE`] has measured nothing, and a tick counter
    /// that went backwards is a different process — neither may become a rate. `None` is
    /// "unobservable", never zero, the same posture every other probe in this module takes.
    #[test]
    fn an_unmeasurable_cpu_window_never_becomes_a_rate() {
        // Too narrow: one tick in 250 ms would read 4%, a figure this window cannot support.
        assert_eq!(rate(0, 1, 250_000), None);
        // Zero elapsed is not a division by zero to be papered over — it is no window at all.
        assert_eq!(rate(7, 99, 0), None);
        // Ticks going BACKWARDS (a recycled pid sampled across the gap, or a reset clock).
        assert_eq!(rate(900, 100, 1_000_000), None);
    }

    /// #603: one sample is not evidence. A recall, a block commit or a compaction burst legitimately
    /// spikes a node for a second; the defect is a CONTINUOUS loop. So a burn is named on the
    /// SECOND consecutive hot window, and a cold window in between clears the run.
    #[test]
    fn a_single_hot_sample_is_not_reported_as_a_burn() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        // The first reading can only start a window; it cannot be a rate.
        assert_eq!(w.observe(Some(cpu_at(base, 0, 0))), None);
        // One hot window (#603's 82%) — still not evidence.
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 82))), None);
        // The second consecutive hot window is the burn, and it carries the rate it measured.
        assert_eq!(w.observe(Some(cpu_at(base, 2_000_000, 164))), Some(82));
    }

    /// #603: the run must be CONSECUTIVE. A node that burns, then answers a recall (dropping below
    /// the mark), then burns again has had one hot window each time, not two in a row.
    #[test]
    fn a_cold_sample_breaks_the_hot_run() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        assert_eq!(w.observe(Some(cpu_at(base, 0, 0))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 82))), None);
        // A quiet second resets the count even though the window measured fine.
        assert_eq!(w.observe(Some(cpu_at(base, 2_000_000, 90))), None);
        // So one more hot window is a FIRST hot window again, not the second.
        assert_eq!(w.observe(Some(cpu_at(base, 3_000_000, 172))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 4_000_000, 254))), Some(82));
    }

    /// #603: exactly at the mark counts. The bound is a high-WATER mark (the line is drawn at 50%,
    /// not above it), so a node sitting precisely on it is on the report's side — and a node one
    /// percent under it is not.
    #[test]
    fn the_cpu_high_water_mark_is_inclusive() {
        let base = Instant::now();
        let mut at = CpuWatch::default();
        assert_eq!(at.observe(Some(cpu_at(base, 0, 0))), None);
        assert_eq!(at.observe(Some(cpu_at(base, 1_000_000, 50))), None);
        assert_eq!(at.observe(Some(cpu_at(base, 2_000_000, 100))), Some(50));

        let mut under = CpuWatch::default();
        assert_eq!(under.observe(Some(cpu_at(base, 0, 0))), None);
        assert_eq!(
            under.observe(Some(cpu_at(base, 1_000_000, 49))),
            None,
            "49% is under the mark, so the first window is cold"
        );
        assert_eq!(
            under.observe(Some(cpu_at(base, 2_000_000, 98))),
            None,
            "a second 49% window is a cold run, not a burn"
        );
    }

    /// #603: a burn is ONE line per poll, not one per window. A 3 s poll that yields three hot
    /// windows must not print three times — the cost is noteworthy, not a stream.
    #[test]
    fn a_burn_is_reported_once_per_poll() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        assert_eq!(w.observe(Some(cpu_at(base, 0, 0))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 82))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 2_000_000, 164))), Some(82));
        // Every later hot window in the same poll stays quiet.
        assert_eq!(w.observe(Some(cpu_at(base, 3_000_000, 246))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 4_000_000, 328))), None);
    }

    /// #603: an UNOBSERVABLE reading (a dead or recycled pid, a vanished sentinel, no procfs) drops
    /// the window instead of being carried across it. A rate computed over a gap the node may have
    /// spent stopped is a number about two different things — so the hot run restarts too, and the
    /// burn needs two fresh consecutive windows rather than completing the pre-gap one.
    #[test]
    fn an_unobservable_sample_drops_the_cpu_window() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        assert_eq!(w.observe(Some(cpu_at(base, 0, 0))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 82))), None);
        // Not observable: the hot run so far is discarded with the window.
        assert_eq!(w.observe(None), None);
        // One fresh hot window, then the second: only THAT pair is a burn. If the pre-gap window
        // had survived, the first of these would already have completed a run.
        assert_eq!(w.observe(Some(cpu_at(base, 4_000_000, 400))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 5_000_000, 482))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 6_000_000, 564))), Some(82));
    }

    /// #603: a tick counter that goes BACKWARDS is a different process, not a slower one. The
    /// window restarts from the new reading rather than being compared against a counter it can
    /// never catch — the recycled-pid shape [`process_matches`] folds into "not ours".
    #[test]
    fn a_backwards_tick_counter_restarts_the_window() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        assert_eq!(w.observe(Some(cpu_at(base, 0, 5_000))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 5_082))), None);
        // A smaller counter: unmeasurable, and the run so far goes with it.
        assert_eq!(w.observe(Some(cpu_at(base, 2_000_000, 12))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 3_000_000, 94))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 4_000_000, 176))), Some(82));
    }

    /// #603: a reading that arrives BEFORE the window is wide enough keeps the window RUNNING. The
    /// vote poll ticks every [`VOTE_SETTLE_POLL`] (250 ms), i.e. four times per one-second window —
    /// if a sub-window reading replaced `prev`, no window would ever complete and the burn could
    /// never be reported on the very cadence this rides.
    #[test]
    fn a_sub_second_reading_widens_the_window_instead_of_restarting_it() {
        let base = Instant::now();
        let mut w = CpuWatch::default();
        assert_eq!(w.observe(Some(cpu_at(base, 0, 0))), None);
        // The 250 ms poll ticks carry no usable window yet...
        assert_eq!(w.observe(Some(cpu_at(base, 250_000, 20))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 500_000, 41))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 750_000, 61))), None);
        // ...and the one-second reading measures the WHOLE second from the original sample.
        assert_eq!(w.observe(Some(cpu_at(base, 1_000_000, 82))), None);
        assert_eq!(w.observe(Some(cpu_at(base, 2_000_000, 164))), Some(82));
    }

    /// #364: the readiness shapes are the pinned node's own, lifted from its source
    /// (`cmd/sage-gui/vendored_appv24_readiness.go`, `api/rest/middleware/auth.go`). Reading them
    /// wrong in EITHER direction is a bug: "waiting" must not read as ready (silent drop), and
    /// "ready" must not read as waiting (a permanent false stall).
    #[test]
    fn parse_ready_reads_the_pinned_nodes_vendored_states() {
        let waiting = serde_json::json!({
            "status": "not_ready",
            "vendored_agent": {"checked": true, "required": true, "ok": false,
                               "state": "waiting_for_app_v24"},
        });
        assert_eq!(parse_ready(&waiting), SetupState::Waiting);

        let checking = serde_json::json!({
            "status": "not_ready",
            "vendored_agent": {"checked": false, "required": true, "ok": false,
                               "state": "checking"},
        });
        assert_eq!(parse_ready(&checking), SetupState::Waiting);

        let ready = serde_json::json!({
            "status": "ready",
            "vendored_agent": {"checked": true, "required": true, "ok": true, "state": "ready"},
        });
        assert_eq!(parse_ready(&ready), SetupState::Active);

        let blocked = serde_json::json!({
            "status": "not_ready",
            "vendored_agent": {"checked": true, "required": true, "ok": false, "state": "blocked"},
        });
        assert_eq!(parse_ready(&blocked), SetupState::Blocked);

        // A legacy/ordinary node configures no first-party companion: there is no activation gate,
        // so its overall verdict decides — and "degraded" still serves writes.
        let legacy_ready = serde_json::json!({"status": "ready"});
        assert_eq!(parse_ready(&legacy_ready), SetupState::Active);
        let legacy_degraded = serde_json::json!({"status": "degraded"});
        assert_eq!(parse_ready(&legacy_degraded), SetupState::Active);
        let legacy_down = serde_json::json!({"status": "not_ready"});
        assert_eq!(parse_ready(&legacy_down), SetupState::Waiting);
    }

    /// #364 regression: a node that answers with JSON but carries NO readiness verdict is
    /// UNOBSERVABLE, not "still activating". Measured: `sage_later_agent`'s stand-in answers every
    /// GET with its task-list body, so `parse_ready` read `Waiting` and `detach_on_exit` held that
    /// node open with `attachers: []` — the test saw `Some((pid, 0))` until its 60 s deadline.
    #[test]
    fn parse_ready_treats_a_body_with_no_verdict_as_unobservable() {
        let stand_in = serde_json::json!({
            "returned": 0, "total": 0, "scan_capped": false, "tasks": [],
        });
        assert_eq!(parse_ready(&stand_in), SetupState::Unknown);
        // An empty object is the same case: no verdict, no hold.
        assert_eq!(parse_ready(&serde_json::json!({})), SetupState::Unknown);
    }

    /// #364: CometBFT encodes `latest_block_height` as a STRING; a number is accepted too so an
    /// encoder change cannot silently turn the progress line into "height unknown".
    #[test]
    fn parse_height_reads_the_cometbft_status_shape() {
        let body = serde_json::json!({
            "jsonrpc": "2.0", "id": -1,
            "result": {"node_info": {"moniker": "jack"},
                       "sync_info": {"latest_block_height": "8", "catching_up": false}},
        });
        assert_eq!(parse_height(&body), Some(8));
        let numeric = serde_json::json!({"result": {"sync_info": {"latest_block_height": 204}}});
        assert_eq!(parse_height(&numeric), Some(204));
        assert_eq!(
            parse_height(&serde_json::json!({"result": {"sync_info": {}}})),
            None
        );
        // Height 0 is "no block yet", not a progress number to print.
        let zero = serde_json::json!({"result": {"sync_info": {"latest_block_height": "0"}}});
        assert_eq!(parse_height(&zero), None);
    }

    /// #364: `/status` may arrive chunked where `/ready` does not (Go sizes small JSON, streams
    /// chunked when it cannot). A body left framed would parse as garbage and read as "unknown".
    #[test]
    fn dechunk_decodes_a_chunked_body() {
        let body = "5\r\n{\"a\":\r\n3\r\n1}\n\r\n0\r\n\r\n";
        assert_eq!(dechunk(body), "{\"a\":1}\n");
    }

    /// #364: the probe really answers over a socket — the parsing tests above would pass with a
    /// `http_get_json` that never sent a request.
    #[test]
    fn http_get_json_reads_a_loopback_json_body() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        // The PRODUCT call is the spawned side; the peer runs on the test thread (`serve_one`).
        let client = std::thread::spawn(move || {
            http_get_json(&addr.to_string(), "/ready", LOOPBACK_TIMEOUT)
        });
        let request = serve_one(
            &listener,
            "503 Service Unavailable",
            r#"{"status":"not_ready"}"#,
        );
        assert!(request.starts_with("GET /ready "), "got {request:?}");
        let got = client.join().unwrap();
        assert_eq!(
            got,
            Some(serde_json::json!({"status": "not_ready"})),
            "a 503 with a JSON body is still the node's answer, not a probe failure"
        );
    }

    /// #447: the operator boundary is derived from the address Jack dials. `Origin` must match the
    /// request authority (the same shape the !1043 `ReviewClient` sends), never a compiled host.
    #[test]
    fn the_dashboard_headers_present_the_loopback_origin() {
        assert_eq!(
            same_origin_headers("127.0.0.1:8099"),
            "Origin: http://127.0.0.1:8099\r\nSec-Fetch-Site: same-origin\r\n"
        );
    }

    /// #447, load-bearing: a `/v1/dashboard/…` GET really puts both headers on the wire, so a node
    /// that follows its own same-origin rule does not answer 403. The plain `/ready` route must NOT
    /// pay for them.
    #[test]
    fn a_dashboard_get_carries_the_same_origin_headers() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            http_get_json(&addr.to_string(), "/v1/dashboard/health", LOOPBACK_TIMEOUT)
        });
        let request = serve_one(&listener, "200 OK", r#"{"memory_gate":{"enabled":true}}"#);
        let got = client.join().unwrap();
        assert_eq!(
            got,
            Some(serde_json::json!({"memory_gate": {"enabled": true}}))
        );
        assert!(
            request.contains(&format!("Origin: http://{addr}\r\n")),
            "the dashboard call must present the request authority as its Origin: {request:?}"
        );
        assert!(
            request.contains("Sec-Fetch-Site: same-origin"),
            "the dashboard call must present Sec-Fetch-Site: {request:?}"
        );
    }

    /// #603: the readiness wait must WAIT, not sample once. A single `/api/tags` probe against an
    /// engine that is still starting reads as "not answering", which is exactly how the judge fell
    /// back to SAGE's stock tag and onto the CPU. This asserts the helper keeps retrying for its
    /// whole budget instead of returning on the first failure.
    #[test]
    fn the_judge_prepare_wait_retries_on_an_engine_that_is_not_up_yet() {
        // A port nothing listens on: bind to reserve a free one, then drop the listener.
        let addr = {
            let reserved = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            reserved.local_addr().unwrap()
        };
        let budget = Duration::from_millis(300);
        let started = Instant::now();
        let answered = wait_for_managed_ollama_until(&format!("http://{addr}"), budget);
        let waited = started.elapsed();
        assert!(
            !answered,
            "nothing is listening, so the wait must not claim an answer"
        );
        assert!(
            waited >= budget,
            "#603: the wait must retry for its whole budget rather than giving up on the first \
             failed probe (waited {waited:?} of {budget:?})"
        );
    }

    /// #603: and it returns as soon as the engine answers, so a healthy start pays nothing extra.
    #[test]
    fn the_judge_prepare_wait_returns_once_the_engine_answers() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        // #532: the PEER runs on the test thread and the product call is the sibling, so a loaded
        // runner cannot starve the peer past the client's deadline.
        let client = std::thread::spawn(move || {
            wait_for_managed_ollama_until(&format!("http://{addr}"), Duration::from_secs(10))
        });
        serve_one(&listener, "200 OK", r#"{"models":[]}"#);
        assert!(
            client.join().unwrap(),
            "an engine that answers must satisfy the readiness wait"
        );
    }

    /// Run the PEER side of one loopback exchange ON THE TEST THREAD, returning the request.
    ///
    /// #532: the peer must not be a sibling thread. On a loaded runner the harness can starve a
    /// spawned peer past any client deadline, so the old `thread::spawn(server)` design read load,
    /// not the product (job 187324: `left: None`/`right: Some(...)`). The thread the harness runs
    /// THIS test on is by construction scheduled, so the peer lives here and only the product call
    /// (`http_get_json`) is spawned. Every stage is bounded by [`LOOPBACK_TIMEOUT`], which is
    /// therefore a deadlock guard for a wedged exchange — not a speed assertion — and a failure
    /// names the stage the peer actually reached.
    fn serve_one(listener: &std::net::TcpListener, status: &str, body: &str) -> String {
        use std::io::Write;
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + LOOPBACK_TIMEOUT;
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        panic!("the client never connected within {LOOPBACK_TIMEOUT:?}");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        };
        // Linux does not inherit O_NONBLOCK on an accepted socket, but pin it: a partial request
        // must surface as it is, never as an indefinite block on the test thread.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
        // Wait for the COMPLETE request (the header terminator) before answering, so the
        // assertions see every header however TCP segmented the client's write.
        let request = read_full_http_request(&mut stream);
        if !request.contains("\r\n\r\n") {
            panic!("the client's request never completed; got {request:?}");
        }
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
        request
    }

    /// Read one HTTP/1.1 request in FULL — the head plus its `Content-Length` body — so the
    /// stand-in answers only after the client finished writing and the assertion sees every byte
    /// however TCP happened to segment the request. Returns what arrived on EOF.
    fn read_full_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut raw = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if raw.len() >= sep + 4 + len {
                    return String::from_utf8_lossy(&raw).to_string();
                }
            }
            match stream.read(&mut chunk) {
                Ok(0) => return String::from_utf8_lossy(&raw).to_string(),
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(_) => return String::from_utf8_lossy(&raw).to_string(),
            }
        }
    }

    /// Write the one complete response the stand-in exists to send, then flush it, so no partial
    /// frame can reach the client even if the thread is descheduled mid-write.
    fn write_full_http_response(stream: &mut std::net::TcpStream, body: &str) {
        use std::io::Write;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    /// #447, the regression this test exists for: the operator routes reject a request that
    /// carries agent identity — the node's browser arm refuses any `X-Agent-Id`
    /// (`isLoopbackCEREBRUMBrowserRequest`) and `cerebrumBrowserLocalityGate` answers 403 — so the
    /// exact bytes on the wire must be the browser shape alone. Measured on a scratch node:
    /// browser-only 200, the same headers plus `X-Agent-Id` 403, bare unsigned 403.
    #[test]
    fn an_operator_request_carries_the_browser_shape_and_no_agent_identity() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_full_http_request(&mut stream);
            write_full_http_response(&mut stream, r#"{"available":false}"#);
            request
        });
        // The stand-in is a thread in this 273-test binary, so a 2 s read window raced the
        // scheduler (job 182216: "read response: no header terminator"). This is a deadlock guard,
        // not a speed assertion; the header checks below are unchanged in strength.
        let got = http_request_operator(
            &addr.to_string(),
            "GET",
            "/v1/dashboard/reranker/setup/status",
            &[],
            Duration::from_secs(30),
        );
        let request = server.join().unwrap();
        let (status, body) = got.expect("the operator request must reach the stand-in");
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"available":false}"#);
        assert!(
            request.contains(&format!("Origin: http://{addr}\r\n")),
            "the operator call must present the request authority as its Origin: {request:?}"
        );
        assert!(
            request.contains("Sec-Fetch-Site: same-origin"),
            "the operator call must present Sec-Fetch-Site: {request:?}"
        );
        for header in [
            "X-Agent-Id:",
            "X-Agent-ID:",
            "X-Nonce:",
            "X-Timestamp:",
            "X-Signature:",
        ] {
            assert!(
                !request.contains(header),
                "an operator request must carry no agent identity ({header}): {request:?}"
            );
        }
    }

    /// #857: the node answers a dashboard route only in the browser shape, and it can end that
    /// answer WITHOUT a header terminator (a refused route closes after its status line). The
    /// client must still succeed on the good shape and must still hand back the node's status and
    /// reason on the bad one — throwing those bytes away is what made the reranker save report
    /// `read response: no header terminator` and turn reranking off although the node had answered.
    ///
    /// The stub enforces the node's real rule rather than trusting the client: an `Origin` equal to
    /// the request authority plus `Sec-Fetch-Site: same-origin` is admitted, anything else gets the
    /// unterminated `403` the real router sends. Both arms are captured, so the good-path assertion
    /// cannot pass vacuously on a stub that admits everything.
    #[test]
    fn a_same_origin_answer_is_read_and_an_unterminated_refusal_keeps_its_status() {
        use std::io::Write;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let authority = addr.to_string();
        let stub_authority = authority.clone();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_full_http_request(&mut stream);
                let same_origin = request.contains(&format!("Origin: http://{stub_authority}\r\n"))
                    && request.contains("Sec-Fetch-Site: same-origin");
                requests.push((same_origin, request));
                if same_origin {
                    write_full_http_response(&mut stream, r#"{"enabled":true}"#);
                } else {
                    // The refused shape the issue observed: ONE status line, then the close. No
                    // blank line, no Content-Length, no body — the frame the old client threw away
                    // with `read response: no header terminator`, taking the 403 with it. The
                    // reason rides the status line, because an unterminated head HAS no body.
                    stream
                        .write_all(b"HTTP/1.1 403 Forbidden: operator authority required\r\n")
                        .unwrap();
                    stream.flush().unwrap();
                }
            }
            requests
        });

        // The good arm: an operator call carries the browser shape and reads the 200 back.
        let good = http_request_operator(
            &authority,
            "GET",
            "/v1/dashboard/settings/reranker",
            &[],
            Duration::from_secs(30),
        )
        .expect("a same-origin operator call must reach the stand-in");
        assert_eq!(good.0, 200);
        assert_eq!(good.1, br#"{"enabled":true}"#);

        // The bad arm: the SAME route, dialled by hand with the same-origin headers left off. The
        // stub refuses it in the real node's shape, and the refusal is kept — status and reason
        // both — instead of collapsing to "no header terminator".
        let mut bare = TcpStream::connect(&authority).expect("connect the stand-in");
        bare.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        bare.write_all(
            b"GET /v1/dashboard/settings/reranker HTTP/1.1\r\nHost: stub\r\n\
              Connection: close\r\n\r\n",
        )
        .unwrap();
        bare.flush().unwrap();
        let raw =
            read_http_response(&mut bare).expect("an unterminated refusal is still an answer");
        let (status, body) =
            parse_operator_response(&raw).expect("the refusal must parse to a status");
        assert_eq!(status, 403, "the node's status must survive: {raw:?}");
        assert!(
            body.is_empty(),
            "an unterminated head carries no body, and must not be invented: {body:?}"
        );
        // The node's own words survive because the frame is kept at all: the old client returned
        // the content-free `read response: no header terminator` and dropped every byte.
        assert!(
            String::from_utf8_lossy(&raw).contains("operator authority required"),
            "the node's own reason must survive: {:?}",
            String::from_utf8_lossy(&raw)
        );

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].0,
            "the operator call must have been same-origin"
        );
        assert!(!requests[1].0, "the bare call must not have been");
    }

    /// #335: the wipe prunes the node's per-identity records but keeps `agents/jack/agent.key`.
    #[test]
    fn wipe_keeps_the_companion_key_and_removes_the_node_records() {
        let home = temp_home("wipe-335");
        let companion = companion_key_path(&home);
        std::fs::create_dir_all(companion_key_dir(&home)).unwrap();
        std::fs::write(&companion, [5u8; 32]).unwrap();
        std::fs::write(home.join("agents").join("other-record"), b"state").unwrap();
        std::fs::write(companion_key_dir(&home).join("stale"), b"state").unwrap();

        assert!(prune_agents_dir(&home).unwrap());
        assert!(
            companion.is_file(),
            "the companion signing key must survive the wipe"
        );
        assert!(
            !home.join("agents").join("other-record").exists(),
            "node identity records must be removed"
        );
        assert!(
            !companion_key_dir(&home).join("stale").exists(),
            "only the companion key is kept"
        );

        let _ = std::fs::remove_dir_all(&home);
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

    /// #195 GATE (new shape): the four ports Jack hands `sage-gui` are **mutually distinct** and
    /// **none falls back to a hardcoded value** while the dynamic path is active. The old
    /// assertion — *"Jack's port is its own"* — held for REST and broke for CometBFT, which is
    /// why distinctness and non-fallback are asserted here rather than "some port is mine".
    ///
    /// #308: this test used to re-probe every selected port with `port_is_free` after
    /// `select_ports()` returned, asserting "must be free at selection time". That predicate is
    /// not re-verifiable, so the test raced ITSELF, not the network. `pick_port` verifies
    /// freeness while it HOLDS the decision, then closes the probe socket so `sage-gui` can bind
    /// it; by the time this test looks, the port has been released, and cargo runs unit tests as
    /// threads in one process — so the negative control in this module can be handed that exact
    /// ephemeral port and the probe fails. The red named a real mechanism but an impossible
    /// assertion. Freeness still has a deterministic witness, which is that control: it holds a
    /// listener and asserts `!port_is_free(held_port)`, plus a refused dynamic pick reported by
    /// name. Closing the select→bind gap for real needs fd passing (or SO_REUSEPORT), which is
    /// the caller's problem and out of scope here.
    #[test]
    fn selected_ports_are_distinct_and_dynamic() {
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
        // 1. the four are mutually distinct.
        let mut ports: Vec<u16> = all.iter().map(|(_, p)| *p).collect();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 4, "the four selected ports must be distinct");
        // 2. none is the hardcoded fallback while the dynamic path is active.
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
    fn data_root_is_under_the_jack_config_home() {
        // Relative paths only: an absolute `/home/...` here trips the redaction scanner.
        let cfg = Path::new(".jack");
        assert_eq!(sage_home_for(cfg), PathBuf::from(".jack/sage"));
    }

    /// #509: "isolated" is the config home NOT being the OS user's own default. The normal arm is
    /// what keeps the shipped shared-service adoption; the scratch arm is the J1/M8/`env -i`
    /// shape. Relative paths only (the redaction scanner).
    #[test]
    fn only_a_non_default_config_home_is_an_isolated_install() {
        let real = Path::new("home-u");
        assert!(
            !install_is_isolated_from(Path::new("home-u/.jack"), real),
            "the user's own default config home is a normal install"
        );
        assert!(
            install_is_isolated_from(Path::new("scratch-home/.jack"), real),
            "a scratch HOME is isolated"
        );
        assert!(
            install_is_isolated_from(Path::new("home-u/other-config"), real),
            "an explicit JACK_CONFIG_DIR naming another instance is isolated"
        );
    }

    /// #536: the managed reranker's refusal is NOT scoped to an isolated install. The decision has
    /// no install-mode input at all, so an ordinary `~/.jack/sage` install reaches the same arm: a
    /// port something answers on with no live `rerankd.pid` under THIS home is another instance's
    /// sidecar. A live record is ours; nothing answering with no record is an absent sidecar this
    /// install may start.
    #[test]
    fn a_foreign_managed_rerank_is_refused_in_a_normal_install_too() {
        use ServiceOwnership::{Foreign, Ours, Start};
        let home = temp_home("rerank-ownership-normal");
        // No `rerankd.pid` under this install's data root, and something answers on 8082. There is
        // deliberately no `isolated` argument to flip: this is the same answer for every install.
        assert_eq!(
            managed_rerank_ownership(&home, true),
            Foreign,
            "a normal install must not adopt another instance's sidecar"
        );
        assert_eq!(
            managed_rerank_ownership(&home, false),
            Start,
            "nothing answering with no record is this install's absent sidecar to start"
        );
        std::fs::write(home.join(RERANK_PID_FILE), std::process::id().to_string()).unwrap();
        assert_eq!(
            managed_rerank_ownership(&home, true),
            Ours,
            "a live record under this home proves the sidecar is ours"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #523: the signing identity follows the same ownership rule as the shared services. An
    /// isolated install must not sign as a key inherited from the operator's export — the fresh
    /// node admitted a DIFFERENT companion at genesis, so that inherited principal registered as a
    /// `pending_review` stranger and the first memory write was refused. A normal install keeps
    /// the shipped `SAGE_AGENT_KEY` precedence, and any key under this install's own root is ours.
    #[test]
    fn an_isolated_install_ignores_an_inherited_key_from_another_sage_home() {
        let home = Path::new("scratch-home/.jack/sage");
        let own = home.join("agents/jack/agent.key");
        let operator = Path::new("home-u/.jack/sage/agents/jack/agent.key");

        assert!(
            !inherited_client_key_is_foreign_from(false, operator, home),
            "a normal install keeps the shipped SAGE_AGENT_KEY precedence"
        );
        assert!(
            inherited_client_key_is_foreign_from(true, operator, home),
            "an isolated install must not sign as another install's identity"
        );
        assert!(
            !inherited_client_key_is_foreign_from(true, &own, home),
            "a key under THIS install's SAGE root belongs to this brain"
        );
        assert!(
            !inherited_client_key_is_foreign_from(
                true,
                Path::new("scratch-home/.jack/sage/../sage/agents/jack/agent.key"),
                home
            ),
            "a `..` spelling that stays under the root is still ours"
        );
        assert!(
            inherited_client_key_is_foreign_from(
                true,
                Path::new("scratch-home/.jack/sage-other/agent.key"),
                home
            ),
            "a sibling with a shared name prefix is NOT under the root"
        );
    }

    /// #521: the managed-Ollama ownership arm adds liveness to #509. A live pid record or a normal
    /// install is ours; with no record, "something answers" is another instance's (the #509
    /// refusal) and "nothing answers" is an absent engine this fresh install owns and must start.
    /// Every arm is asserted, including the two that must keep the shipped behaviour.
    #[test]
    fn a_free_port_with_no_record_is_this_installs_engine_to_start() {
        use ServiceOwnership::{Foreign, Ours, Start};

        // A NORMAL install keeps the shipped shared-service behaviour whatever the port says.
        assert_eq!(service_ownership(false, None, false), Ours);
        assert_eq!(service_ownership(false, None, true), Ours);
        assert_eq!(service_ownership(false, Some(4242), false), Ours);

        // An ISOLATED install with a live record is ours (adopt/probe/restart as planned).
        assert_eq!(service_ownership(true, Some(4242), false), Ours);
        assert_eq!(service_ownership(true, Some(4242), true), Ours);

        // #509 protection, unchanged: no record but something ANSWERS -> another instance's.
        assert_eq!(service_ownership(true, None, true), Foreign);

        // #521: no record and NOTHING answers -> the absent engine is this install's to start.
        assert_eq!(service_ownership(true, None, false), Start);
    }

    /// #525: the pure warm-up decision. Only a gate the NODE reports ON, on an engine this install
    /// proved is its own, is warmed. A foreign engine is never sent the request (#509), an absent
    /// one is never started (#521), and a gate that is off/absent/unreadable is not warmed at all.
    #[test]
    fn only_our_own_engine_behind_a_gate_on_report_is_warmed() {
        use judge_server::GateReport;
        use ServiceOwnership::{Foreign, Ours, Start};

        let url = || "http://127.0.0.1:11434".to_string();
        assert_eq!(
            judge_warm_target(
                Some(GateReport::On),
                Ours,
                judge_server::JudgeModel::Stock,
                url(),
                None
            ),
            JudgeWarmTarget::Warm {
                url: "http://127.0.0.1:11434".to_string(),
                model: "sage-memory-judge:v17b",
            },
            "the stock tag is warmed when the fit keeps it"
        );
        assert_eq!(
            judge_warm_target(
                Some(GateReport::On),
                Ours,
                judge_server::JudgeModel::Derived,
                url(),
                None
            ),
            JudgeWarmTarget::Warm {
                url: "http://127.0.0.1:11434".to_string(),
                model: "sage-memory-judge:v17b-gpu",
            },
            "the warm-up must carry the DERIVED tag the node was booted with"
        );

        // #509: another instance's engine is not ours to warm.
        assert!(matches!(
            judge_warm_target(
                Some(GateReport::On),
                Foreign,
                judge_server::JudgeModel::Derived,
                url(),
                None
            ),
            JudgeWarmTarget::Skip(_)
        ));
        // #521: an absent engine is not started by the warm-up.
        assert!(matches!(
            judge_warm_target(
                Some(GateReport::On),
                Start,
                judge_server::JudgeModel::Derived,
                url(),
                None
            ),
            JudgeWarmTarget::Skip(_)
        ));
        // The gate is what authorizes the load: off, absent, unjudged, or not reported.
        for report in [
            Some(GateReport::Off),
            Some(GateReport::Absent),
            Some(GateReport::Unjudged),
            None,
        ] {
            assert!(
                matches!(
                    judge_warm_target(report, Ours, judge_server::JudgeModel::Derived, url(), None),
                    JudgeWarmTarget::Skip(_)
                ),
                "report {report:?} must not warm"
            );
        }
    }

    /// #864: the boot's own refusal, in front of every engine question. The switch off is the
    /// operator's ruling and beats even our own warm engine; a CPU-only fit is the same CPU load
    /// without the switch. Nothing denied means the old behaviour is untouched.
    #[test]
    fn a_boot_that_must_not_load_the_judge_never_warms_it() {
        use judge_server::GateReport;
        use ServiceOwnership::Ours;

        let url = || "http://127.0.0.1:11434".to_string();
        let denial = |planned| judge_load_denied(crate::sage::GateLocalJudge::On, planned);

        // The switch off is the reason, whatever the fit says.
        for planned in [Target::Gpu, Target::Cpu, Target::Unverified] {
            let reason = judge_load_denied(crate::sage::GateLocalJudge::Off, planned)
                .expect("the switch off must deny the load on every placement");
            assert!(reason.contains("JACK_GATE_LOCAL_JUDGE=off"), "{reason}");
            assert!(matches!(
                judge_warm_target(
                    Some(GateReport::On),
                    Ours,
                    judge_server::JudgeModel::Derived,
                    url(),
                    Some(reason)
                ),
                JudgeWarmTarget::Skip(_)
            ));
        }
        // Without the switch, a CPU fit is its own denial: warming there is a CPU load.
        assert!(judge_load_denied(crate::sage::GateLocalJudge::On, Target::Cpu).is_some());
        // A GPU fit and an unprobeable inventory keep the warm-up: the engine decides on a GPU.
        assert_eq!(denial(Target::Gpu), None);
        assert_eq!(denial(Target::Unverified), None);
    }

    /// #864: the PROBE follows the same denial as the warm-up. A probe is a second load path (it
    /// asks the engine for the tag, and the engine loads the model to answer), so a boot that must
    /// not load the judge must not probe either — and the allowed boot must still probe, so the
    /// #581 placement truth is not lost by accident.
    #[test]
    fn the_judge_probe_follows_the_same_denial_as_the_warm_up() {
        use judge_server::GateReport;

        let on = Some(GateReport::On);
        // Denied: no probe, whatever the gate says.
        for planned in [Target::Gpu, Target::Cpu, Target::Unverified] {
            let reason = judge_load_denied(crate::sage::GateLocalJudge::Off, planned)
                .expect("the switch off must deny");
            assert!(
                !judge_probe_needed(on, Some(reason)),
                "{planned:?} denied must not probe"
            );
        }
        // Allowed on a gate-ON report: the probe runs, so `NotRun` is never claimed for nothing.
        assert!(judge_probe_needed(on, None));
        // No running gate: no probe, exactly as before #864.
        for report in [
            Some(GateReport::Off),
            Some(GateReport::Absent),
            Some(GateReport::Unjudged),
            None,
        ] {
            assert!(
                !judge_probe_needed(report, None),
                "{report:?} must not probe"
            );
        }
    }

    /// #377: an explicit `JACK_CONFIG_DIR` must survive an **unset** `$HOME`. The pre-fix rule
    /// asked `home_dir()?` first, so a caller who named the dir lost it silently — on a box where
    /// `HOME` never reaches the daemon (systemd unit, cron, bare container) the config appeared
    /// empty. The env-free rule is the witness; a FIXED dir name keeps it parallel-safe, since
    /// cargo runs unit tests as threads in one process (#195 noted the same constraint).
    #[test]
    fn an_explicit_config_dir_survives_an_unset_home() {
        assert_eq!(
            config_home_from(Some("jack-377-cfg"), None),
            Some(PathBuf::from("jack-377-cfg")),
            "JACK_CONFIG_DIR is the config home and needs no $HOME"
        );
        // The fallback still needs a home, and still resolves through the single rule (#153).
        assert_eq!(
            config_home_from(None, None),
            None,
            "no dir and no home: None"
        );
        assert_eq!(
            config_home_from(None, Some(Path::new(".jack-377-home"))),
            Some(jack_config::resolve_config_home(
                None,
                Path::new(".jack-377-home")
            ))
        );
        // A blank/space-only dir is NOT an explicit dir — it must fall through to the home.
        for blank in ["", "   "] {
            assert_eq!(
                config_home_from(Some(blank), Some(Path::new(".jack-377-home"))),
                Some(PathBuf::from(".jack-377-home/.jack")),
                "blank JACK_CONFIG_DIR={blank:?} must fall through to the home fallback"
            );
            assert_eq!(
                config_home_from(Some(blank), None),
                None,
                "blank JACK_CONFIG_DIR with no home is still no config home"
            );
        }
        // Surrounding whitespace is trimmed, as the env-first lookup elsewhere does.
        assert_eq!(
            config_home_from(Some("  jack-377-cfg  "), None),
            Some(PathBuf::from("jack-377-cfg"))
        );
    }

    #[test]
    fn sentinel_lives_in_jacks_data_root() {
        assert_eq!(
            sentinel(Path::new(".jack/sage")),
            PathBuf::from(".jack/sage/jack-node.json")
        );
    }

    /// #402: a sentinel rewrite is all-or-nothing for a reader that is mid-read. The reader opens
    /// the sentinel, the writer replaces it, and the ALREADY-OPEN handle must still read the
    /// complete OLD document. With `fs::write` (the same inode truncated in place) that handle
    /// reads the new bytes — or, caught between truncate and payload, an empty or partial body,
    /// which is the bare EOF the decision-tier test flaked on. Write-temp-then-rename leaves the
    /// old inode untouched. Deterministic: no sleeps and no timing window.
    #[test]
    fn a_sentinel_rewrite_never_tears_an_open_read() {
        use std::io::Read as _;
        let home = std::env::temp_dir().join(format!(
            "jack-sentinel-atomic-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).expect("temp home");
        let old = serde_json::json!({"pid": 11, "attachers": [{"pid": 11, "starttime": 1}]});
        let new = serde_json::json!({"pid": 22, "attachers": []});
        write_sentinel_json(&home, &old).expect("seed sentinel");

        // A reader that opened the sentinel just before the rewrite.
        let mut open_reader = std::fs::File::open(sentinel(&home)).expect("open sentinel");
        write_sentinel_json(&home, &new).expect("rewrite sentinel");

        let mut seen = String::new();
        open_reader
            .read_to_string(&mut seen)
            .expect("read via the pre-rewrite handle");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&seen).expect("a COMPLETE document"),
            old,
            "an open handle must read the complete OLD sentinel, never the new body or a torn one"
        );
        // A fresh open sees the new document, and the temp file is gone.
        assert_eq!(read_sentinel_json(&home), Some(new));
        let leftovers: Vec<String> = std::fs::read_dir(&home)
            .expect("read temp home")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "jack-node.json")
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left beside the sentinel: {leftovers:?}"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// #314: the sentinel-only status report answers from the RECORD alone — no socket, no lock,
    /// no spawn — so it is safe to build while merely describing a session. Absent fields stay
    /// absent rather than being filled from the fallback constant, and a measured `none` embed
    /// tier is reported as the answer it is.
    #[test]
    fn the_status_report_reads_only_the_sentinel_record() {
        // No sentinel at all: every field absent, and `attached` still carried through.
        let empty = node_status(None, false);
        assert_eq!(empty, NodeStatus::default());
        assert!(!empty.attached);

        // A complete record: each field comes from its own key.
        let record = serde_json::json!({
            "addr": "127.0.0.1:8123",
            "node_version": "v11.25.14",
            "embed": { "tier": "gpu", "url": "http://127.0.0.1:8081/v1/embeddings" },
            "attachers": [],
        });
        let status = node_status(Some(&record), true);
        assert_eq!(status.addr.as_deref(), Some("127.0.0.1:8123"));
        assert_eq!(
            status.version.as_deref(),
            Some("v11.25.14"),
            "the version key is the snapshot crate's, not a local spelling"
        );
        assert_eq!(status.embed_tier.as_deref(), Some("gpu"));
        assert!(status.attached);

        // A measured no-tier is a fact, not an absence.
        let no_tier = serde_json::json!({
            "embed": { "tier": jack_sage::embed_tier::NO_TIER, "reason": "nothing answered" },
        });
        let measured = node_status(Some(&no_tier), false);
        assert_eq!(
            measured.embed_tier.as_deref(),
            Some(jack_sage::embed_tier::NO_TIER)
        );

        // An older sentinel (no version, no embed) reports those as unknown, never as the
        // fallback address or an invented tier.
        let old = serde_json::json!({ "addr": "127.0.0.1:9001" });
        let old_status = node_status(Some(&old), false);
        assert_eq!(old_status.version, None);
        assert_eq!(old_status.embed_tier, None);
        assert_eq!(old_status.addr.as_deref(), Some("127.0.0.1:9001"));
    }

    /// Pure form of [`sage_home`] for a given config home (the env-free part).
    fn sage_home_for(config_home: &Path) -> PathBuf {
        config_home.join("sage")
    }

    // --- #603: the attach decision, as a pure function so every arm is testable. ---

    /// A sentinel naming a recorded pid + start time, as `ensure` writes it.
    fn recorded_node(pid: u64, starttime: u64) -> serde_json::Value {
        serde_json::json!({ "pid": pid, "starttime": starttime, "url": "127.0.0.1:8081" })
    }

    /// The ONLY attach case: a sentinel, its process still itself, and its address answering.
    #[test]
    fn attach_requires_a_live_recorded_process_and_a_live_port() {
        let v = recorded_node(4242, 99);
        assert_eq!(
            attach_plan(Some(&v), true, true),
            AttachPlan::Attach,
            "sentinel + matching pid + answering port is Jack's own node"
        );
        assert!(attach_plan(Some(&v), true, true).attach());
    }

    /// **The stale-sentinel hazard.** A recorded process that is ALIVE but no longer answering must
    /// be reaped before a start — not attached to, and not silently started over.
    #[test]
    fn an_alive_process_with_a_dead_port_is_reaped_before_the_respawn() {
        let v = recorded_node(4242, 99);
        let plan = attach_plan(Some(&v), false, true);
        assert!(!plan.attach(), "a silent process must not be attached to");
        match plan {
            AttachPlan::Respawn { stale, reason } => {
                assert_eq!(
                    stale,
                    Some(StaleNode {
                        pid: 4242,
                        starttime: Some(99)
                    }),
                    "the wedged node must be named so `ensure` reaps it BEFORE starting"
                );
                assert!(
                    reason.contains("not answering"),
                    "the reason must say what was wrong: {reason:?}"
                );
            }
            AttachPlan::Attach => panic!("a dead port must never attach"),
        }
    }

    /// A stale sentinel whose process is GONE starts a node and clears the record — the reason is
    /// the ordinary one, and there is nothing to signal.
    #[test]
    fn a_sentinel_whose_process_is_gone_starts_a_node_and_signals_nothing() {
        let v = recorded_node(4242, 99);
        for port_answers in [true, false] {
            match attach_plan(Some(&v), port_answers, false) {
                AttachPlan::Respawn { stale, reason } => {
                    assert_eq!(
                        stale, None,
                        "a dead or recycled pid must never be signalled (#218 item 4)"
                    );
                    assert!(!reason.is_empty(), "a start must have a stated reason");
                }
                AttachPlan::Attach => panic!("a dead recorded process must never attach"),
            }
        }
    }

    /// No sentinel at all is the fresh-install case: start, and nothing to reap.
    #[test]
    fn no_sentinel_starts_a_node_with_nothing_to_reap() {
        assert_eq!(
            attach_plan(None, false, false),
            AttachPlan::Respawn {
                stale: None,
                reason: "no SAGE node was running; started one"
            }
        );
        // A bare listener with no sentinel is NOT Jack's — the foreign-brain refusal (#195/#207)
        // reads this as "start Jack's own node", and `ensure` refuses the foreign address itself.
        assert_eq!(
            attach_plan(None, true, false),
            AttachPlan::Respawn {
                stale: None,
                reason: "no SAGE node was running; started one"
            },
            "a bare listener with no sentinel must never be adopted"
        );
    }

    /// A malformed sentinel (no pid) is not a node and not something to reap.
    #[test]
    fn a_malformed_sentinel_starts_a_node_and_reaps_nothing() {
        let junk = serde_json::json!({ "url": "127.0.0.1:8081" });
        assert_eq!(
            attach_plan(Some(&junk), false, false),
            AttachPlan::Respawn {
                stale: None,
                reason: "the recorded SAGE node process is gone; started a new node"
            }
        );
    }

    /// #218: liveness is the pid ANDed with the recorded start time, so a RECYCLED pid is never
    /// treated as the node — it neither attaches nor gets signalled.
    #[test]
    fn a_recycled_pid_neither_attaches_nor_is_reaped() {
        let v = recorded_node(u64::from(std::process::id()), 1);
        // `pid_matches == false` is what `process_matches` reports for a mismatched start time.
        match attach_plan(Some(&v), true, false) {
            AttachPlan::Respawn { stale, .. } => {
                assert_eq!(
                    stale, None,
                    "a stranger holding a recycled pid is not ours to kill"
                );
            }
            AttachPlan::Attach => panic!("a recycled pid must never attach"),
        }
    }

    // --- #218: pid-reuse safety and the age-out predicate. ---

    /// Our OWN process reads as alive (the cheap positive control); an unused pid reads dead.
    #[test]
    fn this_process_is_alive_and_an_unused_pid_is_not() {
        let me = u64::from(std::process::id());
        assert!(is_alive(me), "our own pid must read as alive");
        assert!(!is_alive(999_999_999), "an unused pid must read as dead");
    }

    /// A pid that is ALIVE but whose recorded start time is wrong does NOT match — the recycled-pid
    /// guard (#218 item 4). Without a start time it falls back to plain liveness.
    #[test]
    fn a_mismatched_start_time_is_not_the_same_process() {
        let me = u64::from(std::process::id());
        let real = proc_starttime(me).expect("our own start time is readable");
        assert!(
            process_matches(me, Some(real)),
            "the real start time matches"
        );
        assert!(
            !process_matches(me, Some(real.wrapping_add(1))),
            "a different start time is a DIFFERENT process — the recycled-pid case"
        );
        assert!(
            process_matches(me, None),
            "no recorded start time falls back to plain liveness"
        );
        assert!(
            !process_matches(999_999_999, Some(1)),
            "a dead pid never matches"
        );
    }

    /// The age-out predicate (#218): a claim whose process is gone is dropped, one whose process is
    /// THIS one is kept. This is the whole "a SIGKILLed Jack does not pin the node" mechanism.
    #[test]
    fn live_attachers_drops_dead_claims_and_keeps_live_ones() {
        let me = self_attacher();
        let dead = serde_json::json!({ "pid": 999_999_999, "starttime": 1 });
        let v = serde_json::json!({ "attachers": [ me.clone(), dead ] });
        let live = live_attachers(&v);
        assert_eq!(live, vec![me], "only the live claim survives the age-out");
        // A claim with no pid at all is not live either.
        let junk = serde_json::json!({ "attachers": [ { "starttime": 3 } ] });
        assert!(live_attachers(&junk).is_empty());
        // No `attachers` key at all (an old sentinel) is simply empty, never a panic.
        assert!(live_attachers(&serde_json::json!({ "pid": 1 })).is_empty());
    }

    /// A non-object sentinel body does not panic when we merge the `attachers` list back in.
    #[test]
    fn into_object_tolerates_a_non_object() {
        assert!(into_object(serde_json::Value::Null).is_empty());
        assert_eq!(
            into_object(serde_json::json!({ "pid": 7 })).get("pid"),
            Some(&serde_json::json!(7))
        );
    }

    /// #923: a stop that never returns is cut off and the child is taken down with it.
    ///
    /// The teardown is the wrong place to hang: [`stop_scope_unit`] is reached from every stop
    /// path, so a wedged user manager stalls whatever was stopping, and on a busy host that was a
    /// stop sitting for minutes while seven jobs queued behind it. A `sleep` stands in
    /// for a `systemctl --user stop` that never answers — the bound is what is under test, not the
    /// manager, so the timeout here is milliseconds rather than the production second count.
    ///
    /// Arm 2 is the other half and the reason this is not simply "kill it": a manager that answers
    /// promptly must be left alone and must not be signalled, or every ordinary stop gets a stray
    /// SIGKILL against a process that already finished.
    #[cfg(unix)]
    #[test]
    fn a_stop_that_never_returns_is_killed_and_a_fast_one_is_not() {
        // Arm 1 — wedged past the bound: killed, reaped, reported as not-exited-by-itself.
        // Its own shorter stand-in rather than `stand_in_process`, so this row costs seconds if it
        // is ever run against the unbounded shape: `sleep 20` outlasts the 300 ms bound by enough
        // that the cut-off is unambiguous, and a version that waited for ever would take 20 s here
        // instead of the 300 s the shared helper sleeps.
        let mut wedged = Command::new("sleep")
            .arg("20")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a stand-in that outlives the bound");
        let started = Instant::now();
        let exited = wait_or_kill(&mut wedged, Duration::from_millis(300));
        let took = started.elapsed();
        assert!(
            !exited,
            "a child that outstayed the bound must be reported as killed, not as an exit"
        );
        assert!(
            took < Duration::from_secs(5),
            "the wait must return close to the bound rather than hanging on it (took {took:?})"
        );
        assert!(
            wedged
                .try_wait()
                .expect("probe the killed stand-in")
                .is_some(),
            "the child must be REAPED, or the killed systemctl is left as our zombie (#923)"
        );

        // Arm 2 — answers well inside the bound: returns at once, uninterrupted.
        let mut prompt = Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a prompt child");
        assert!(
            wait_or_kill(&mut prompt, Duration::from_secs(5)),
            "a child that exited by itself must be reported as an exit"
        );
    }

    // --- #705: a watchdog keys on ITS OWN NODE, never on the shared home. ---

    /// A real, live process standing in for a node that a watchdog was (or was not) spawned for.
    /// `sleep` needs no node binary and can be signalled. The records below carry no `comm`, so
    /// `recorded_process_matches` judges by pid + starttime alone, exactly as it would for this.
    #[cfg(unix)]
    fn stand_in_process() -> Child {
        Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a stand-in process")
    }

    /// The unit name a live process actually sits in, read from its own cgroup. Used to ask
    /// [`unit_is_ours`] about a REAL cgroup instead of a guessed one: the last path component of a
    /// cgroup line is the name any `systemctl` unit string would have to contain.
    ///
    /// Nothing here may panic on a shape this box does not have. A developer machine runs the row
    /// inside a systemd session, so a `*.scope` component is there — a CI container does not run
    /// systemd at all and its cgroup is a bare `/` or a job path, so requiring the `.scope` suffix
    /// made this row green locally and red in CI (the #959 push, run 52032759727).
    #[cfg(unix)]
    fn scope_unit_of_pid(pid: u64) -> String {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).expect("read the cgroup");
        let last_of = |l: &str| l.rsplit('/').next().unwrap_or("").to_string();
        raw.lines()
            .map(last_of)
            .find(|s| s.contains(".scope"))
            // No scope anywhere: take any real component, and if there is no component at all (a
            // container with no systemd reports a bare `0::/`) take the whole line, which
            // [`cgroup_names_unit`] also matches.
            .or_else(|| raw.lines().map(last_of).find(|s| !s.is_empty()))
            .or_else(|| {
                raw.lines()
                    .map(|l| l.trim().to_string())
                    .find(|s| !s.is_empty())
            })
            .unwrap_or_default()
    }

    /// Is `child` still running across `window`? A signalled stand-in dies promptly, so a short
    /// poll separates "survived" from "was stopped by the code under test" without depending on an
    /// exact signal timing.
    #[cfg(unix)]
    fn survived(child: &mut Child, window: Duration) -> bool {
        let deadline = Instant::now() + window;
        while Instant::now() < deadline {
            if child.try_wait().expect("probe the stand-in").is_some() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        true
    }

    /// #705 (a): a watchdog exits promptly once the node it was spawned for is GONE — even though
    /// the shared home still holds a sentinel and a live attacher, which is the state that made
    /// every node restart leak one watchdog forever.
    ///
    /// The node this watchdog was spawned for is dead (`REPLACED_NODE`); the sentinel names a
    /// stand-in node that is alive. The watchdog must return, and the stand-in must survive.
    #[cfg(unix)]
    #[test]
    fn watchdog_705_exit_on_own_node_gone_leaves_the_new_node_alone() {
        const REPLACED_NODE: u64 = 999_999_999;
        let home = temp_home("705-watch-replaced");
        let mut new_node = stand_in_process();
        let new_pid = u64::from(new_node.id());
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": new_pid,
                "starttime": proc_starttime(new_pid),
                "attachers": [ self_attacher() ],
            }),
        )
        .expect("write the sentinel for the NEW node");
        // Witness the premise: the shared home really does have a live attacher, so the pre-#705
        // gate is OPEN and this is the state that leaks rather than one that dies on its own.
        assert!(
            !live_attachers(&read_sentinel_json(&home).expect("sentinel")).is_empty(),
            "the shared home must carry a LIVE attacher, or this test is not measuring the leak"
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let h = home.clone();
        let me = std::process::id();
        std::thread::spawn(move || {
            // A live spawner AND a live attacher: `owner_is_gone` is false for as long as they
            // live, so on main this call never returns at all.
            let _ = tx.send(watch(
                &h,
                me,
                None,
                None,
                Some(REPLACED_NODE),
                WATCH_ORPHAN_GRACE,
                WATCH_ORPHAN_GRACE,
            ));
        });
        let exited = rx.recv_timeout(Duration::from_secs(20)).is_ok();
        let alive = survived(&mut new_node, Duration::from_millis(1500));
        let _ = new_node.kill();
        let _ = new_node.wait();
        let _ = std::fs::remove_dir_all(&home);

        assert!(
            exited,
            "the watchdog for node {REPLACED_NODE} must exit once that node is gone, but it is \
             still running 20 s later while the shared home holds a sentinel and a live attacher \
             (#705: every node restart leaks one watchdog forever)"
        );
        assert!(
            alive,
            "the watchdog must NOT stop the node it was not spawned for (pid {new_pid})"
        );
    }

    /// #923 (3) and (4): a watcher started by an ATTACH keeps guarding, so a record it cannot read
    /// is a reason to WAIT — and once its node really ends, it clears its own record and goes.
    ///
    /// The exit this guards against is the `own_node_gone` fast path, which treats a removed
    /// sentinel as "nothing left to own". A start always has its sentinel before the watcher runs;
    /// an attach can spawn onto a record that is mid-rewrite, so on main such a watcher leaves
    /// within one tick and the node is unguarded again — the whole gap of this issue.
    #[cfg(unix)]
    #[test]
    fn watchdog_923_waits_out_an_unreadable_record_and_clears_its_own() {
        let home = temp_home("923-wait");
        let mut node = stand_in_process();
        let node_pid = u64::from(node.id());
        let thread_home = home.clone();
        // No sentinel at all: the record is absent, the way a mid-rewrite one reads.
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(node_pid),
                WATCH_ORPHAN_GRACE,
                WATCH_ORPHAN_GRACE,
            )
        });

        // Three ticks with nothing to read: the watcher must still be there.
        std::thread::sleep(WATCH_TICK * 3);
        assert!(
            !watcher.is_finished(),
            "a watcher whose record is unreadable must wait, not exit (#923: an attach can spawn \
             onto a record that is being rewritten)"
        );

        // The record comes back naming the node: the watcher still does not leave.
        let start = proc_starttime(node_pid);
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": node_pid,
                "starttime": start,
                "attachers": [ self_attacher() ],
            }),
        )
        .expect("write the sentinel");
        std::thread::sleep(WATCH_TICK * 2);
        assert!(
            !watcher.is_finished(),
            "with the record readable and its node the current one, the watcher keeps guarding"
        );

        // The node ends for real: the watcher must go, and clear its duty record on the way out.
        let _ = node.kill();
        let _ = node.wait();
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline && !watcher.is_finished() {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            watcher.is_finished(),
            "a watcher whose node is gone must end itself (#923)"
        );
        assert!(
            jack_core::scratch::read_watcher(&home).is_none(),
            "the watcher must clear its own record, or the next attach is told a watcher lives \
             when none does (#923)"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #959 review (1): the wait for an unreadable record has an END — its own node being gone.
    ///
    /// The loop as written ends only on a readable record or a removed home. A node that ends
    /// normally while its watcher starts removes the record and leaves the directory, so the
    /// watcher waits for ever: one leaked process per time. The end must be its OWN node (pid and
    /// start time) being gone, which is knowable here without any record.
    #[cfg(unix)]
    #[test]
    fn watchdog_959_stops_waiting_once_its_own_node_is_gone() {
        let home = temp_home("959-end");
        let mut node = stand_in_process();
        let node_pid = u64::from(node.id());
        let thread_home = home.clone();
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(node_pid),
                WATCH_ORPHAN_GRACE,
                WATCH_ORPHAN_GRACE,
            )
        });

        // Two ticks with nothing to read: it waits, which is the state the bug needs.
        std::thread::sleep(WATCH_TICK * 2);
        assert!(
            !watcher.is_finished(),
            "with no record the watcher must still be waiting, or this row measures nothing"
        );

        // The node ends for real. No record is ever written, and the home stays a directory.
        let _ = node.kill();
        let _ = node.wait();
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline && !watcher.is_finished() {
            std::thread::sleep(Duration::from_millis(25));
        }
        let ended = watcher.is_finished();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            ended,
            "the wait must end when its own node is gone: with no record and the home still a \
             directory it otherwise waits for ever, one leaked watcher per time (#959)"
        );
    }

    /// #959 review (2): with NO identity of its own the wait still has an end — the grace.
    ///
    /// The identity arm above only exists when `--node-pid` was passed. An old watchdog (spawned
    /// by a pre-#959 build) has none, so nothing in the loop can ever fire and the process leaks
    /// exactly as before: the fix would be incomplete for every watcher already running. The grace
    /// is the end there. It must NOT fire early — a record that is merely mid-rewrite must not end
    /// a watcher that is holding a healthy node — so a short innings plus a longer one is measured.
    #[cfg(unix)]
    #[test]
    fn watchdog_959_without_an_identity_ends_on_the_grace_but_not_before_it() {
        let home = temp_home("959-grace");
        let grace = WATCH_TICK * 3;
        let thread_home = home.clone();
        // `None` for the node pid is the old-build shape.
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                None,
                grace,
                grace,
            )
        });

        // Inside the grace: still waiting. This is what keeps a mid-rewrite record from stopping
        // a healthy node.
        std::thread::sleep(WATCH_TICK);
        assert!(
            !watcher.is_finished(),
            "the grace must not be spent in a single tick, or it is not a grace"
        );

        // Past it, with the home still a directory and no record ever written: it must end.
        let deadline = Instant::now() + grace + Duration::from_secs(6);
        while Instant::now() < deadline && !watcher.is_finished() {
            std::thread::sleep(Duration::from_millis(25));
        }
        let ended = watcher.is_finished();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            ended,
            "a watchdog with no identity has nothing to ask, so the grace is its only end: \
             without it the pre-#959 shape loops for ever (#959 review 2)"
        );
    }

    /// #959 review (2): the decision, on FIXED cgroup texts.
    ///
    /// The runner's own cgroup is a `.service`, or a bare job path on a container with no systemd at
    /// all — so a row that could only ever ask about this process's own `/proc` entry proved nothing
    /// about those shapes, and panicked outright where no `.scope` existed (push `8da7f73c9`, run
    /// 52032759727, both `.scope`-assuming jobs red).
    ///
    /// The prefix pair is the reason the test is not `contains`: `jack-sage-node-1.scope` is a
    /// substring of `jack-sage-node-12.scope`, and accepting that would stop a stranger's unit.
    #[cfg(unix)]
    #[test]
    fn cgroup_names_unit_matches_a_whole_component_and_only_the_named_unit() {
        let one =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/jack-sage-node-1.scope\n";
        assert!(
            cgroup_names_unit(one, "jack-sage-node-1.scope"),
            "our own scope is ours"
        );
        assert!(
            cgroup_names_unit(
                "0::/user.slice/user@1000.service/jack-sage-node-7.scope\n",
                "jack-sage-node-7.scope"
            ),
            "a scope is named by its last component at any nesting depth"
        );
        assert!(
            !cgroup_names_unit(one, "jack-sage-node-12.scope"),
            "'jack-sage-node-1.scope' must not claim 'jack-sage-node-12.scope'"
        );
        assert!(
            cgroup_names_unit(
                "0::/user.slice/user@1000.service/jack-sage-node-12.scope\n",
                "jack-sage-node-12.scope"
            ),
            "and the longer name is still itself"
        );
        assert!(
            !cgroup_names_unit(
                "0::/user.slice/user@1000.service/session.slice/jack.service\n",
                "jack-sage-node-1.scope"
            ),
            "a `.service` text is not the scope asked about"
        );
        assert!(
            cgroup_names_unit(
                "0::/user.slice/user@1000.service/session.slice/jack.service\n",
                "jack.service"
            ),
            "a `.service` text is matched by its own component"
        );
        assert!(
            !cgroup_names_unit("0::/\n", "jack-sage-node-1.scope"),
            "a bare root names nothing"
        );
        assert!(
            !cgroup_names_unit(one, ""),
            "an empty unit has nothing to be found"
        );
    }

    /// #959 review (L1): the unit is only stopped while the recorded pid is IN it.
    ///
    /// An attach-armed watcher takes the unit from the node record ([`scope_unit_of`]). A record
    /// whose `scope` outlived its node — the node ended, the record still names the scope — would
    /// otherwise `systemctl --user stop` a scope that is now some OTHER node's, taking that node
    /// down first. Accepted/refused on the accepted side live in the fixed-text row above; what only
    /// a real pid can show is the DEAD case, where `/proc/<pid>/cgroup` is gone and the unit must be
    /// taken at its word (#749: the cgroup outlives the node, which is why the unit stop exists).
    #[cfg(unix)]
    #[test]
    fn unit_is_ours_refuses_a_live_stranger_and_takes_a_dead_pid_at_its_word() {
        let mut ours = stand_in_process();
        let our_pid = u64::from(ours.id());
        assert!(
            !unit_is_ours(our_pid, "jack-sage-node-9999999999999999.scope"),
            "a live pid in another unit must be refused, or a stale record stops a stranger"
        );
        let _ = ours.kill();
        let _ = ours.wait();
        assert!(
            unit_is_ours(our_pid, "jack-sage-node-9999999999999999.scope"),
            "a dead pid's /proc entry is gone, so its unit is taken at its word (#749)"
        );
    }

    /// #959 review (1): the unit stop must survive a REMOVED home.
    ///
    /// With the home gone the record is gone with it — that is the documented fast path, where the
    /// caller knows its own identity and nothing else. Keying the unit stop on the record alone
    /// silently dropped it there, leaving the node's managed engine in the dead node's cgroup and
    /// colliding the next start on the deterministic unit name (#749). The `own` pid must carry it.
    ///
    /// A stand-in `systemctl` on PATH records the unit it was asked for, so the assertion is that
    /// the CALL happens; the real user manager is not involved.
    #[cfg(unix)]
    #[test]
    fn stop_orphan_still_stops_the_unit_when_the_home_is_gone() {
        let home = temp_home("959-unit-no-record");
        std::fs::remove_dir_all(&home).expect("the home being gone is the point");
        let bin = temp_home("959-fake-systemctl");
        let called = bin.join("called");
        let script = bin.join("systemctl");
        // `--user stop <unit>`: the unit is the third argument.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$3\" >> '{}'\n",
                called.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let old = std::env::var_os("PATH");
        let mut path = std::ffi::OsString::from(bin.as_os_str());
        if let Some(old) = &old {
            path.push(":");
            path.push(old);
        }
        std::env::set_var("PATH", &path);

        let mut ours = stand_in_process();
        let our_pid = u64::from(ours.id());
        // The unit must be one our own live pid is really in, so the cgroup check can pass.
        let unit = scope_unit_of_pid(our_pid);
        stop_orphan(&home, Some(&unit), Some((our_pid, None)));

        if let Some(old) = old {
            std::env::set_var("PATH", old);
        }
        let _ = ours.kill();
        let _ = ours.wait();
        // Read BEFORE the directory goes: the record of the call lives inside it.
        let seen = std::fs::read_to_string(&called).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&bin);

        assert!(
            seen.contains(unit.as_str()),
            "with the record gone the own identity must still get the unit stopped, or the engine \
             stays in the dead node's cgroup (#749); asked for: {unit:?}, got: {seen:?}"
        );
    }

    /// #923 (1) and (2): an attach starts a watcher when none lives, and does NOT start a second
    /// one when one does — both read from the node's own record, not from the attaching process.
    #[cfg(unix)]
    #[test]
    fn attaching_arms_a_watcher_only_when_none_lives() {
        let home = temp_home("923-arm");
        let mut node = stand_in_process();
        let pid = u64::from(node.id());
        // NOT `/bin/sh`: run that as `sh sage watch …` and it treats `sage` as a script file, so
        // the child exits at once and never reads as a live watcher. The stub stays alive.
        let bin = watcher_bin(&home);
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": pid,
                "starttime": proc_starttime(pid),
                "attachers": [ self_attacher() ],
                "scope": "jack-node-923.scope",
            }),
        )
        .expect("write the sentinel");

        // No record: the attach must start one, and the record must name that new process.
        arm_watcher_for_attach_with(&home, &bin);
        let armed = jack_core::scratch::read_watcher(&home).expect("the attach writes the record");
        let armed_pid = armed.pid.expect("the record names its watcher");
        assert_ne!(
            armed_pid,
            std::process::id(),
            "the record names the WATCHER, not the attacher"
        );
        assert!(
            jack_core::scratch::watcher_is_live(&home, &home),
            "what the attach spawned is a live watcher of this home"
        );

        // A live watcher already: a second attach must not spawn another.
        arm_watcher_for_attach_with(&home, &bin);
        let again = jack_core::scratch::read_watcher(&home).expect("the record survives");
        assert_eq!(
            again.pid,
            Some(armed_pid),
            "the second attach must leave the live watcher alone"
        );

        // A record whose process is gone is repaired, not believed.
        unsafe { libc::kill(armed_pid as i32, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(250));
        arm_watcher_for_attach_with(&home, &bin);
        let repaired = jack_core::scratch::read_watcher(&home).expect("the record is rewritten");
        assert_ne!(
            repaired.pid,
            Some(armed_pid),
            "a dead watcher's record must be replaced, not read as a live one (#923)"
        );

        // With no sentinel there is nothing to guard, so an attach starts nothing and must not
        // leave a record behind.
        let bare = temp_home("923-arm-bare");
        arm_watcher_for_attach_with(&bare, &bin);
        assert!(
            jack_core::scratch::read_watcher(&bare).is_none(),
            "no sentinel means no watcher, and no record claiming one"
        );

        if let Some(w) = repaired.pid {
            unsafe { libc::kill(w as i32, libc::SIGKILL) };
        }
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&bare);
    }

    /// A stand-in for the NODE itself: a live `sage-gui serve` naming `home` as its `SAGE_HOME`,
    /// which is all [`node_pid_for_home`] has to recognise. `exec -a` needs bash (it is a bashism,
    /// and `/bin/sh` is dash on Debian/Ubuntu); `sleep` keeps it alive to be found and signalled.
    #[cfg(unix)]
    fn stand_in_node(home: &Path) -> std::process::Child {
        Command::new("bash")
            .arg("-c")
            .arg("exec -a 'sage-gui serve' sleep 300")
            .env("SAGE_HOME", home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a stand-in node")
    }

    /// #923 (5), the RED row: the shape that stranded a node for 18 days on the host — the home is
    /// still there, the node is alive, and the SENTINEL IS LOST. The record lives inside the home,
    /// so the old arm read "gone" from that absence and armed nothing, and nothing else ever
    /// reaps an idle node: `gc` needs the home gone, and the attach-armed watcher never existed.
    ///
    /// The identity must come from the PROCESS instead, and a watcher armed that way is what ends
    /// the node once its last client leaves.
    #[cfg(unix)]
    #[test]
    fn an_attach_arms_a_watcher_for_a_live_node_whose_sentinel_is_lost() {
        let home = temp_home("923-lost-record");
        let mut node = stand_in_node(&home);
        // The stand-in is `bash -c "exec -a 'sage-gui serve' ..."`, so until that `exec` lands the
        // process still carries BASH's argv and `/proc` shows no node — arming in that window reads
        // "no node of ours" and arms nothing. A real binary needs no such wait: its argv is set by
        // the kernel at exec, before it can answer a probe.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while node_pid_for_home(&home).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never presented itself as a node in this home"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let pid = u64::from(node.id());
        let bin = watcher_bin(&home);
        // Nothing but the node: no sentinel, no watcher record, no client.
        assert!(
            read_sentinel_json(&home).is_none(),
            "the row is the no-record shape"
        );
        assert!(!has_live_client(pid), "and no client is attached");

        arm_watcher_for_attach_with(&home, &bin);

        // The watcher is armed from the node's own identity, not from a record that is not there.
        let armed = jack_core::scratch::read_watcher(&home)
            .expect("a node with no record must still be guarded, or nothing ever ends it");
        assert!(
            armed.pid.is_some_and(|w| w != std::process::id()),
            "the record names the WATCHER process, not the attacher: {armed:?}"
        );
        assert!(
            jack_core::scratch::watcher_is_live(&home, &home),
            "what was armed is a live watcher of this home"
        );

        if let Some(w) = armed.pid {
            unsafe { libc::kill(w as i32, libc::SIGKILL) };
        }
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A node stand-in that LISTENS, which [`has_live_client`] can then see a peer on: it publishes
    /// its port in `<home>/port` (renamed into place, so a reader that waits for the file never finds
    /// it empty), accepts, and HOLDs the connection without reading or closing, so
    /// only the client's own departure ends the established state. `exec -a` for the same reason as
    /// [`stand_in_node`], and so [`looks_like_a_node`] still accepts it.
    #[cfg(unix)]
    fn listening_stand_in_node(home: &Path) -> std::process::Child {
        let script = home.join("node.py");
        std::fs::write(
            &script,
            "import os, socket\n\
             s = socket.socket()\n\
             s.bind(('127.0.0.1', 0))\n\
             s.listen(8)\n\
             port = os.path.join(os.environ['SAGE_HOME'], 'port')\n\
             with open(port + '.new', 'w') as f:\n\
             \x20   f.write(str(s.getsockname()[1]))\n\
             os.replace(port + '.new', port)\n\
             held = []\n\
             while True:\n\
             \x20   held.append(s.accept())\n",
        )
        .expect("write the node stub");
        Command::new("bash")
            .arg("-c")
            .arg(format!(
                "exec -a 'sage-gui serve' python3 '{}'",
                script.display()
            ))
            .env("SAGE_HOME", home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a listening stand-in node")
    }

    /// #923 (6), the end itself — the half a stand-in cannot show. A node whose record was lost is
    /// ended by its watcher once its LAST CLIENT is gone, and NOT while one is still attached.
    ///
    /// Both halves run the real [`watch`]: the arming row above shows a watcher now exists, and
    /// arming one that then walks away would leave the node exactly as stranded as before.
    #[cfg(unix)]
    #[test]
    fn a_lost_record_node_is_ended_once_its_last_client_leaves() {
        let home = temp_home("923-lost-client");
        let mut node = listening_stand_in_node(&home);
        let pid = u64::from(node.id());
        let port_file = home.join("port");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !port_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        let port: u16 = std::fs::read_to_string(&port_file)
            .expect("the stand-in publishes its port")
            .trim()
            .parse()
            .expect("a port");

        // One client attached, as a live session would be.
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).expect("attach a client");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !has_live_client(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(has_live_client(pid), "the client is attached");

        let thread_home = home.clone();
        let parent = std::process::id();
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                parent,
                None,
                None,
                Some(pid),
                WATCH_TICK * 2,
                WATCH_TICK * 2,
            )
        });

        // Served grace and all: while somebody is attached the node must stand, and the watcher
        // must keep guarding rather than walk away from a node it cannot tell was ours.
        std::thread::sleep(WATCH_TICK * 3);
        assert!(
            !watcher.is_finished(),
            "with a client attached the watcher must keep guarding, not end the node"
        );
        assert!(
            survived(&mut node, Duration::from_millis(500)),
            "and the attached node must still be running after the grace was spent"
        );

        // The last client leaves. The record is still lost, so nothing but the watcher can act.
        drop(client);
        let deadline = Instant::now() + WATCH_TICK * 6 + Duration::from_secs(20);
        let mut stopped = false;
        while Instant::now() < deadline {
            if node.try_wait().expect("probe the node").is_some() {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            stopped,
            "the lost-record node must be ended once its last client is gone, or it is stranded \
             exactly as the issue describes"
        );
        assert!(watcher.is_finished(), "and the watcher goes with it");
        assert!(
            jack_core::scratch::read_watcher(&home).is_none(),
            "clearing its record so the next attach is not told a live watcher exists"
        );
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A node home under a config home, as a managed node has (`<config>/sage`), plus the config
    /// home itself. Used by the rows that need a Jack session to point at the same node.
    fn home_under_config(tag: &str) -> (PathBuf, PathBuf) {
        let config = temp_home(tag);
        let node_home = config.join("sage");
        std::fs::create_dir_all(&node_home).expect("create the node home");
        (config, node_home)
    }

    /// A stand-in Jack SESSION: a process named `jack` whose config home is `config`, so
    /// [`jack_session_for_home`] counts it — with no connection to anything.
    #[cfg(unix)]
    fn stand_in_jack_session(config: &Path) -> Child {
        Command::new("bash")
            .arg("-c")
            .arg("exec -a jack sleep 300")
            .env("JACK_CONFIG_DIR", config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a stand-in jack session")
    }

    /// #923 (7) row 1: a lost record with a client that reconnects in short bursts. Jack talks to a
    /// node in short requests, so between two of them there is no connection at all — sampling one
    /// instant would end a node five sessions are using. The node must live.
    #[cfg(unix)]
    #[test]
    fn a_lost_record_node_with_a_reconnecting_client_lives() {
        let home = temp_home("923-idle-bursts");
        let mut node = listening_stand_in_node(&home);
        let pid = u64::from(node.id());
        let port_file = home.join("port");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !port_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        let port: u16 = std::fs::read_to_string(&port_file)
            .expect("the stand-in publishes its port")
            .trim()
            .parse()
            .expect("a port");

        // Short requests: each connection is held LONGER than one tick plus the time a tick needs
        // (three ticks against a one-tick tick), then dropped after a 5 ms gap — so two gaps are
        // always further apart than two samples and two empty samples in a row cannot happen by
        // construction. It still proves its point: no connection lasts the window, and at least four
        // different ones are seen in it.
        let hold = WATCH_TICK * 3;
        let gap = Duration::from_millis(5);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let flag = std::sync::Arc::clone(&stop);
        let counted = std::sync::Arc::clone(&seen);
        let client = std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(held) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    std::thread::sleep(hold);
                    drop(held);
                }
                std::thread::sleep(gap);
            }
        });

        let thread_home = home.clone();
        let idle = WATCH_TICK * 3;
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(pid),
                WATCH_TICK,
                idle,
            )
        });

        // Well past the idle time, and long enough that at least four separate requests fall in it.
        let window = idle * 4 + Duration::from_secs(2);
        assert!(
            survived(&mut node, window),
            "a node a client keeps asking something must survive a request gap"
        );
        assert!(!watcher.is_finished(), "and its watcher keeps guarding");
        assert!(
            seen.load(std::sync::atomic::Ordering::Relaxed) >= 4,
            "and it was four different connections, not one held: {}",
            seen.load(std::sync::atomic::Ordering::Relaxed)
        );

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = client.join();
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #923 (7) row 2: a lost record and a live Jack session whose config home is this node's — and
    /// NO connection at all, as between two of its requests. The session is the honest counter-sign,
    /// so the node lives.
    #[cfg(unix)]
    #[test]
    fn a_lost_record_node_with_a_live_session_and_no_connection_lives() {
        let (config, home) = home_under_config("923-idle-session");
        let mut node = stand_in_node(&home);
        let pid = u64::from(node.id());
        let mut session = stand_in_jack_session(&config);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !jack_session_for_home(&home) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            jack_session_for_home(&home),
            "the row needs the session counted, or it proves nothing: {:?}",
            config
        );

        let thread_home = home.clone();
        let idle = WATCH_TICK * 2;
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(pid),
                WATCH_TICK,
                idle,
            )
        });

        assert!(
            survived(&mut node, idle * 2 + Duration::from_secs(2)),
            "a node a live session points at must not be ended for being quiet between requests"
        );
        assert!(!watcher.is_finished(), "and its watcher keeps guarding");

        let _ = session.kill();
        let _ = session.wait();
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&config);
    }

    /// #923 (7) row 3: the record is absent for ONE tick and comes back — the tick in which a
    /// healthy record is rewritten. Nothing may end, and the quiet time must START OVER: the second
    /// loss is only one tick old too, so a clock that merely survived would end the node here.
    #[cfg(unix)]
    #[test]
    fn a_record_away_for_one_tick_restarts_the_quiet_time() {
        let home = temp_home("923-idle-rewrite");
        let mut node = stand_in_node(&home);
        let pid = u64::from(node.id());
        let record = serde_json::json!({
            "pid": pid,
            "starttime": proc_starttime(pid),
            "url": "127.0.0.1:8081",
        });
        write_sentinel_json(&home, &record).expect("write the sentinel");

        let thread_home = home.clone();
        let idle = WATCH_TICK * 4;
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(pid),
                WATCH_TICK,
                idle,
            )
        });

        for _ in 0..2 {
            std::fs::remove_file(sentinel(&home)).expect("take the record away");
            std::thread::sleep(WATCH_TICK + WATCH_TICK / 2);
            assert!(
                survived(&mut node, Duration::from_millis(100)),
                "one tick without a record is not enough to end a node"
            );
            assert!(
                !watcher.is_finished(),
                "and the watcher waits rather than exit"
            );
            write_sentinel_json(&home, &record).expect("put the record back");
            std::thread::sleep(WATCH_TICK + WATCH_TICK / 2);
        }

        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #923 (7) row 4: the end itself, on a short constant. All three signals quiet for the whole
    /// time — no record, no connection, no session — and only then does the node go.
    #[cfg(unix)]
    #[test]
    fn a_wholly_quiet_lost_record_node_is_ended() {
        let home = temp_home("923-idle-end");
        let mut node = stand_in_node(&home);
        let pid = u64::from(node.id());
        assert!(
            read_sentinel_json(&home).is_none(),
            "the row is the no-record shape"
        );
        assert!(!has_live_client(pid), "and nothing is connected");
        assert!(
            !jack_session_for_home(&home),
            "and no session of ours points at it"
        );

        let thread_home = home.clone();
        let idle = WATCH_TICK * 2;
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                std::process::id(),
                None,
                None,
                Some(pid),
                WATCH_TICK,
                idle,
            )
        });

        let deadline = Instant::now() + idle * 3 + Duration::from_secs(10);
        let mut stopped = false;
        while Instant::now() < deadline {
            if node.try_wait().expect("probe the node").is_some() {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            stopped,
            "a node nothing records, nothing talks to and no session points at is stale and must go"
        );
        assert!(watcher.is_finished(), "and the watcher goes with it");
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The control on the same predicate: a node somebody is STILL USING must read as used, so the
    /// idle end never takes a node out from under a client. A bare listener is not a client.
    ///
    /// This is the stand-in NODE's own pid, not the test program's: the test has other threads with
    /// connections of their own, so asking about its own pid measured those instead.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_client_counts_only_once_it_is_really_connected() {
        let home = temp_home("923-live-client");
        let mut node = listening_stand_in_node(&home);
        let pid = u64::from(node.id());
        let port = stand_in_port(&home);
        assert!(
            !has_live_client(pid),
            "a listening socket with nobody on it is not a client"
        );

        let client =
            std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect a stand-in client");
        // The connect completes out of the listen backlog, so this is ESTABLISHED without an
        // `accept` — exactly the state a live attached session is in.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !has_live_client(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            has_live_client(pid),
            "an established peer on the node's own listening socket is a client"
        );

        drop(client);
        let deadline = Instant::now() + Duration::from_secs(2);
        while has_live_client(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !has_live_client(pid),
            "and once it leaves, nobody is attached"
        );

        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #1012, the second half: a STRANGER's connection on the same port NUMBER is not a client of
    /// the node. `has_live_client` used to accept an established row whose local *or* remote port
    /// merely equalled one of the node's — so anything on another address at that number kept an
    /// idle node alive for ever. The address is the node's own and the port is the same; only the
    /// owning socket differs.
    #[cfg(unix)]
    #[test]
    fn a_stranger_connection_on_the_same_port_number_is_not_a_client() {
        let home = temp_home("923-stranger-port");
        let mut node = listening_stand_in_node(&home);
        let pid = u64::from(node.id());
        let port = stand_in_port(&home);

        // The same port number on another loopback address, so only the port can match.
        let stranger = std::net::TcpListener::bind(("127.0.0.2", port))
            .expect("bind the node's port on another address");
        let _stranger_client =
            std::net::TcpStream::connect(("127.0.0.2", port)).expect("connect a stranger client");
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::net::TcpStream::connect(("127.0.0.2", port)).is_err()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(25));
        }
        // Give the kernel a moment to explain the connection, then insist it is not read as ours.
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !has_live_client(pid),
            "a stranger on the same port number is not attached to this node"
        );

        // And the node's OWN client still counts with the stranger sitting there.
        let _client =
            std::net::TcpStream::connect(("127.0.0.1", port)).expect("attach a real client");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !has_live_client(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            has_live_client(pid),
            "the node's own client is still seen next to the stranger"
        );

        drop(stranger);
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The port a [`listening_stand_in_node`] published in its home, once it has.
    #[cfg(unix)]
    fn stand_in_port(home: &Path) -> u16 {
        let port_file = home.join("port");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !port_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        std::fs::read_to_string(&port_file)
            .expect("the stand-in publishes its port")
            .trim()
            .parse()
            .expect("a port")
    }

    /// A stand-in the spawn can use as the WATCHER binary (#923): it stays alive and carries
    /// `sage watch --home <home>` in its argv, so [`jack_core::scratch::watcher_is_live`] accepts it
    /// and a row can kill a watcher the way the host does. A full `watch()` run is the other rows'
    /// job; this one only has to be identifiably a watcher of this home.
    #[cfg(unix)]
    fn watcher_bin(home: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join("watch-stub.sh");
        std::fs::write(&path, "#!/bin/sh\nsleep 300\n").expect("write the watcher stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make the stub executable");
        path
    }

    /// #923 (3): a watcher killed while sessions are attached is replaced by the NEXT attach —
    /// exactly one replacement — and the fourth session's node is never ended by it.
    #[cfg(unix)]
    #[test]
    fn a_killed_watcher_is_replaced_once_by_the_next_attach_and_the_node_lives() {
        let home = temp_home("923-replace");
        let mut node = stand_in_process();
        let pid = u64::from(node.id());
        let mut holders = Vec::new();
        let mut attachers = Vec::new();
        for _ in 0..3 {
            let holder = stand_in_process();
            let holder_pid = u64::from(holder.id());
            attachers.push(serde_json::json!({
                "pid": holder_pid,
                "starttime": proc_starttime(holder_pid),
            }));
            holders.push(holder);
        }
        write_sentinel_json(
            &home,
            &serde_json::json!({ "pid": pid, "starttime": proc_starttime(pid), "attachers": attachers }),
        )
        .expect("write the sentinel");
        let bin = watcher_bin(&home);

        arm_watcher_for_attach_with(&home, &bin);
        let first = jack_core::scratch::read_watcher(&home)
            .expect("the attach arms a watcher")
            .pid
            .expect("the record names it");
        assert!(
            jack_core::scratch::watcher_is_live(&home, &home),
            "what the attach armed is a live watcher of this home"
        );

        // The watcher dies the way the host kills one: SIGKILL, with no chance to clear its record.
        unsafe { libc::kill(first as i32, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !jack_core::scratch::watcher_is_live(&home, &home),
            "a killed watcher leaves a stale record, and a stale record must read as NO watcher"
        );

        // The fourth session attaches while the other three are still attached.
        arm_watcher_for_attach_with(&home, &bin);
        let second = jack_core::scratch::read_watcher(&home)
            .expect("the record is repaired")
            .pid
            .expect("the record names it");
        assert_ne!(second, first, "the dead watcher's record is replaced");
        assert!(
            jack_core::scratch::watcher_is_live(&home, &home),
            "the replacement is a live watcher of this home, not another stale record"
        );

        // Exactly one: a further attach finds it and starts nothing.
        arm_watcher_for_attach_with(&home, &bin);
        assert_eq!(
            jack_core::scratch::read_watcher(&home).and_then(|w| w.pid),
            Some(second),
            "a live watcher is never doubled (#923 (2))"
        );

        // The replacement does not end the healthy node it now guards, with three sessions on it.
        assert!(
            survived(&mut node, Duration::from_millis(2500)),
            "a watcher started by an attach must not stop the node it was armed for (#923 (3))"
        );

        unsafe { libc::kill(second as i32, libc::SIGKILL) };
        for holder in &mut holders {
            let _ = holder.kill();
            let _ = holder.wait();
        }
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #923: a node started BEFORE this build has no watcher entry in its record at all. An attach
    /// to it arms one, and the absent entry is not a reason to skip the repair.
    #[cfg(unix)]
    #[test]
    fn a_record_with_no_watcher_entry_still_gets_one() {
        let home = temp_home("923-prebuild");
        let mut node = stand_in_process();
        let pid = u64::from(node.id());
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": pid,
                "starttime": proc_starttime(pid),
                "attachers": [ self_attacher() ],
            }),
        )
        .expect("write a record that predates this build");

        assert!(
            jack_core::scratch::read_watcher(&home).is_none(),
            "the arm has to be the thing that creates the entry"
        );
        arm_watcher_for_attach_with(&home, &watcher_bin(&home));
        let armed = jack_core::scratch::read_watcher(&home)
            .expect("an old record gets a watcher entry")
            .pid
            .expect("the entry names the watcher");
        assert!(
            jack_core::scratch::watcher_is_live(&home, &home),
            "and what it armed really is a watcher of this home"
        );
        assert!(
            survived(&mut node, Duration::from_millis(1500)),
            "arming against an old record must not end the node it guards"
        );

        unsafe { libc::kill(armed as i32, libc::SIGKILL) };
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #923 (3), the other half: once the LAST session leaves, the node ends after the usual grace.
    /// The attach-armed watcher is a backstop, not a keeper — a node that keeps being attached to
    /// must not outlive all its sessions.
    ///
    /// This runs the real [`watch`], because the grace and the stop are loop behaviour a stand-in
    /// cannot show. It therefore waits [`WATCH_ORPHAN_GRACE`] out, which is the slowest row here.
    #[cfg(unix)]
    #[test]
    fn after_the_last_attacher_leaves_the_watcher_ends_the_node_with_the_usual_grace() {
        let home = temp_home("923-grace");
        let mut node = stand_in_process();
        let pid = u64::from(node.id());
        let mut last = stand_in_process();
        let last_pid = u64::from(last.id());
        let last_start = proc_starttime(last_pid);
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": pid,
                "starttime": proc_starttime(pid),
                "attachers": [ { "pid": last_pid, "starttime": last_start } ],
            }),
        )
        .expect("write the sentinel");

        // The watcher an attach would have armed: it guards the node from the RECORD, and the
        // session that attached is its parent.
        let thread_home = home.clone();
        let parent = u32::try_from(last_pid).expect("pid fits");
        let parent_start = last_start.map(|s| s.to_string());
        let watcher = std::thread::spawn(move || {
            watch(
                &thread_home,
                parent,
                parent_start.as_deref(),
                None,
                Some(pid),
                WATCH_ORPHAN_GRACE,
                WATCH_ORPHAN_GRACE,
            )
        });

        std::thread::sleep(WATCH_TICK * 2);
        assert!(
            !watcher.is_finished(),
            "with a session still attached the watcher must keep guarding"
        );
        assert!(
            survived(&mut node, Duration::from_millis(1000)),
            "and must not stop the node while somebody is attached"
        );

        // The last session leaves: its pid dies, so both halves of "owned" are gone.
        let _ = last.kill();
        let _ = last.wait();

        // The grace is the only thing between that and the stop, so wait it out.
        let deadline = Instant::now() + WATCH_ORPHAN_GRACE + Duration::from_secs(20);
        let mut stopped = false;
        while Instant::now() < deadline {
            if node.try_wait().expect("probe the node").is_some() {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            stopped,
            "with no attacher left and the grace spent, the watcher must end the node — otherwise \
             a node kept alive by attaches outlives every session (#923)"
        );
        assert!(
            watcher.is_finished(),
            "and the watcher goes with it rather than guarding a dead node"
        );
        assert!(
            jack_core::scratch::read_watcher(&home).is_none(),
            "its record is cleared on the way out"
        );

        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #705 (b): the stop a stale watchdog performs is refused when the sentinel names a node the
    /// watchdog was not spawned for. On main the sentinel's pid is exactly what gets signalled —
    /// the CURRENT node, which this watchdog has nothing to do with and which already has a
    /// watchdog of its own.
    #[cfg(unix)]
    #[test]
    fn watchdog_705_stop_orphan_never_signals_another_node() {
        let home = temp_home("705-stop-orphan");

        // Arm 1 — a different node entirely: this watchdog's own pid is a dead one, the sentinel
        // names a live stand-in. It must not be signalled.
        let mut wrong_pid = stand_in_process();
        let new_pid = u64::from(wrong_pid.id());
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": new_pid,
                "starttime": proc_starttime(new_pid),
                "attachers": [],
            }),
        )
        .expect("write the sentinel for the NEW node");
        stop_orphan(&home, None, Some((999_999_999, None)));
        let alive_1 = survived(&mut wrong_pid, Duration::from_millis(1500));
        let _ = wrong_pid.kill();
        let _ = wrong_pid.wait();
        assert!(
            alive_1,
            "a watchdog spawned for node 999999999 must never signal the sentinel's current node \
             (pid {new_pid}): that node is not its own (#705)"
        );

        // Arm 2 — the RIGHT pid but a MISMATCHED starttime (the recycled-pid case): the sentinel
        // names (new_pid, real_start) but our own identity claims (new_pid, real_start + 1), so it
        // is a different process and must not be signalled either.
        let mut recycled = stand_in_process();
        let p = u64::from(recycled.id());
        let real = proc_starttime(p).expect("read the stand-in's starttime");
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": p,
                "starttime": real,
                "attachers": [],
            }),
        )
        .expect("write the sentinel for the recycled-pid arm");
        stop_orphan(&home, None, Some((p, Some(real.wrapping_add(1)))));
        let alive_2 = survived(&mut recycled, Duration::from_millis(1500));
        let _ = recycled.kill();
        let _ = recycled.wait();
        assert!(
            alive_2,
            "a watchdog whose own starttime does not match the sentinel's pid must not signal it \
             (a recycled pid is a stranger, #705)"
        );

        // Positive control: the watchdog that OWNS the node (exact pid + starttime) DOES stop it,
        // so the refusals above are not simply an inert stop_orphan.
        let mut mine = stand_in_process();
        let mine_pid = u64::from(mine.id());
        let mine_start = proc_starttime(mine_pid).expect("read my stand-in's starttime");
        write_sentinel_json(
            &home,
            &serde_json::json!({
                "pid": mine_pid,
                "starttime": mine_start,
                "attachers": [],
            }),
        )
        .expect("write the sentinel for the positive control");
        stop_orphan(&home, None, Some((mine_pid, Some(mine_start))));
        let stopped = !survived(&mut mine, Duration::from_millis(1500));
        let _ = mine.kill();
        let _ = mine.wait();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            stopped,
            "the watchdog that OWNS this node (pid {mine_pid}) must still be able to stop it — \
             the refusal must not disable the stop outright (#705)"
        );
    }

    /// #705: the exit predicate itself. `own_node_gone` is true when the sentinel no longer names
    /// our node, or our node is gone; false only while the sentinel names it (pid AND starttime)
    /// and it is still alive as that exact process.
    #[cfg(unix)]
    #[test]
    fn watchdog_705_own_node_gone_is_identity_not_liveness() {
        let home = temp_home("705-predicate");
        let mut node = stand_in_process();
        let pid = u64::from(node.id());
        let start = proc_starttime(pid).expect("read the stand-in's starttime");
        write_sentinel_json(
            &home,
            &serde_json::json!({ "pid": pid, "starttime": start, "attachers": [] }),
        )
        .expect("write the sentinel");
        assert!(
            !own_node_gone(&home, pid, Some(start)),
            "while the sentinel names our live node, it is not gone"
        );
        assert!(
            own_node_gone(&home, pid, Some(start.wrapping_add(1))),
            "a watchdog for a node whose starttime differs is no longer the sentinel's node"
        );
        assert!(
            own_node_gone(&home, pid.wrapping_add(1), Some(start)),
            "a watchdog for a different pid is no longer the sentinel's node"
        );
        let _ = std::fs::remove_file(sentinel(&home));
        assert!(
            own_node_gone(&home, pid, Some(start)),
            "a removed sentinel means nothing left to own"
        );
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #505: the reranker is placed by the same fit, but engine availability is the caller's
    /// input. No record means no GPU claim; an unprobeable inventory means `Unverified`, which the
    /// runtime must not turn into a Jack server start.
    #[test]
    fn the_reranker_joins_the_plan_only_when_an_engine_is_launchable() {
        use jack_sage::placement::{Backend, GpuDevice};
        let devices = [GpuDevice {
            index: 0,
            name: "test-gpu".to_string(),
            backend: Backend::Cuda,
            total_mib: 2048,
            free_mib: 2048,
            compute: Some((5, 0)),
        }];
        let launchable = ModelRequest {
            gpu_capable: true,
            ..ModelKind::Rerank.request()
        };
        let no_engine = ModelRequest {
            gpu_capable: false,
            ..ModelKind::Rerank.request()
        };
        let gpu = placement::plan(
            std::slice::from_ref(&launchable),
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(gpu.target(ModelKind::Rerank), Target::Gpu);
        let cpu = placement::plan(
            std::slice::from_ref(&no_engine),
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(cpu.target(ModelKind::Rerank), Target::Cpu);
        let unknown = placement::plan(
            &[launchable],
            &[],
            Inventory::Unavailable,
            &Overrides::none(),
        );
        assert_eq!(
            unknown.target(ModelKind::Rerank),
            Target::Unverified,
            "no inventory is not a licence to launch a Jack reranker"
        );
    }

    /// The runtime's start decision: only a GPU plan AND a launchable record starts Jack's server.
    /// A CPU plan with a record present is still refused (#536 removes the implicit managed-CPU
    /// fallback; the caller only reaches this function in `RerankMode::Gpu`); a GPU plan with no
    /// record is refused loudly by `start_planned_rerank`.
    #[test]
    fn a_cpu_plan_or_a_missing_engine_never_starts_jacks_reranker() {
        use jack_sage::placement::{Backend, GpuDevice};
        let devices = [GpuDevice {
            index: 0,
            name: "test-gpu".to_string(),
            backend: Backend::Cuda,
            total_mib: 2048,
            free_mib: 2048,
            compute: Some((5, 0)),
        }];
        let home = temp_home("rerank-start-decision");
        let cpu_plan = placement::plan(
            &[ModelRequest {
                gpu_capable: false,
                ..ModelKind::Rerank.request()
            }],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let location = RerankLocation::new("/nonexistent/llama-server", "/nonexistent/bge.gguf");
        assert!(
            start_planned_rerank(&home, &cpu_plan, Ok(location.clone())).is_none(),
            "a CPU placement must start no second Jack server (and, by default, no CPU tier either)"
        );
        let gpu_plan = placement::plan(
            &[ModelKind::Rerank.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert!(
            start_planned_rerank(&home, &gpu_plan, Err("no local reranker record".into()))
                .is_none(),
            "a GPU placement without an engine must not start anything"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn rerank_target() -> RerankTarget {
        RerankTarget {
            url: "http://127.0.0.1:9501".to_string(),
            model: JACK_MODEL.to_string(),
            kind: RerankKind::LlamaCpp,
        }
    }

    /// The node-operator save is the write; the node's own report is the witness. The stub starts
    /// MANAGED and accepts the settings call ONLY when X-Agent-Id is the node's operator id (the
    /// Root key at `<home>/agent.key`) with the four signature headers. The home also carries a
    /// companion key to prove the save is not signed with the ordinary agent identity.
    #[test]
    fn the_operator_save_clears_the_managed_pref_and_the_nodes_report_confirms_it() {
        let target = rerank_target();
        let home = temp_home("rerank-reconcile");
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        std::fs::create_dir_all(companion_key_dir(&home)).unwrap();
        std::fs::write(companion_key_path(&home), [4u8; 32]).unwrap();
        let operator = id_of(&[3u8; 32]);
        let (addr, enabled, requests) =
            rerank_node_stub(&target, true, Some(operator.clone()), false, false);
        assert_eq!(
            reconcile_jack_rerank(&home, &addr, &target),
            JackRerankVerdict::Confirmed
        );
        assert!(enabled.load(Ordering::SeqCst), "the operator save applied");
        let requests = requests.lock().unwrap();
        let save = requests
            .iter()
            .find(|line| line.starts_with("settings "))
            .expect("the settings save was posted");
        assert!(
            save.contains(&format!("agent={operator}")),
            "the save must be signed by the node operator, not the companion: {save}"
        );
        assert!(save.contains("signed=true"), "{save}");
        let companion = id_of(&[4u8; 32]);
        assert!(!save.contains(&companion), "{save}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #505 defect 1: a FRESH node adopted `SAGE_RERANK_*` at boot, so its `setup/status` is
    /// stale/empty (`running=false, url=""`, the managed sidecar never started) while the
    /// EFFECTIVE settings route already names our endpoint. The old check read only the stale
    /// status and fired a needless node-operator save; the effective surface must win and the
    /// save must not be posted at all.
    #[test]
    fn a_fresh_env_adopted_node_confirms_from_the_effective_settings_without_a_save() {
        let target = rerank_target();
        let home = temp_home("rerank-fresh-effective");
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        let operator = id_of(&[3u8; 32]);
        let (addr, _applied, requests) =
            rerank_node_stub(&target, true, Some(operator), false, true);
        assert_eq!(
            reconcile_jack_rerank(&home, &addr, &target),
            JackRerankVerdict::Confirmed
        );
        let requests = requests.lock().unwrap();
        assert!(
            requests.iter().any(|line| line == "GET settings"),
            "the effective settings surface must be read: {requests:?}"
        );
        assert!(
            !requests.iter().any(|line| line.starts_with("settings ")),
            "a fresh env-adopted node must NEVER receive the node-operator save: {requests:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #536 regression: with reranking disabled, the node's SAVED preference must be cleared even
    /// when the EFFECTIVE read already says off (the env-off masks it) and even when the answering
    /// sidecar is foreign (no `rerankd.pid` here). The off save is posted unconditionally, as the
    /// node operator; `setup/start` and `/v1/rerank` are never sent.
    #[test]
    fn disabling_rerank_posts_the_off_save_even_when_the_effective_read_already_says_off() {
        let target = rerank_target();
        let home = temp_home("rerank-disable");
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        // DELIBERATELY no `rerankd.pid`: the answering sidecar is another instance's. That is not
        // a reason to skip a write to THIS node's settings.
        std::fs::write(
            home.join("jack-node.json"),
            serde_json::json!({"addr": "127.0.0.1:1", "rerank": {}}).to_string(),
        )
        .unwrap();
        let operator = id_of(&[3u8; 32]);
        // The stub's EFFECTIVE settings report the reranker OFF from boot (`fresh_env=false`,
        // `flag=false`) while setup/status reports the managed preference set — exactly the
        // regression shape that let the saved preference win at the next boot.
        let (addr, _enabled, requests) =
            rerank_node_stub(&target, true, Some(operator), false, false);

        disable_rerank(&home, &addr, "SAGE_RERANK_ENABLED=0");

        let requests = requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .any(|line| line.starts_with("settings enabled=false")),
            "the stored managed preference must be cleared through the operator save: {requests:?}"
        );
        assert!(
            !requests.iter().any(|line| line == "POST setup/start"),
            "a disabled reranker must never call setup/start: {requests:?}"
        );
        assert!(
            !requests.iter().any(|line| line == "POST rerank"),
            "a disabled reranker must never receive /v1/rerank: {requests:?}"
        );
        let record = read_sentinel_json(&home).unwrap()["rerank"].clone();
        assert_eq!(
            record.get("tier").and_then(serde_json::Value::as_str),
            Some("off"),
            "{record:#}"
        );
        assert_eq!(
            record.get("verified").and_then(serde_json::Value::as_bool),
            Some(true),
            "the node's effective settings are the verdict: {record:#}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #536 regression: a masked "off" read is NOT evidence the saved preference was cleared. When
    /// the node refuses the off save, the fallback must be loud and `verified` must be false even
    /// though the effective surface already reports off (the env-off masks the saved preference).
    #[test]
    fn disabling_rerank_never_banks_a_masked_off_read_after_a_refused_save() {
        let target = rerank_target();
        let home = temp_home("rerank-disable-refused");
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        std::fs::write(
            home.join("jack-node.json"),
            serde_json::json!({"addr": "127.0.0.1:1", "rerank": {}}).to_string(),
        )
        .unwrap();
        let operator = id_of(&[3u8; 32]);
        let (addr, _enabled, requests) =
            rerank_node_stub(&target, true, Some(operator), true, false);

        disable_rerank(&home, &addr, "SAGE_RERANK_ENABLED=0");

        let requests = requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .any(|line| line.starts_with("settings enabled=false")),
            "the off save must be ATTEMPTED: {requests:?}"
        );
        assert!(
            !requests.iter().any(|line| line == "POST setup/start"),
            "a disabled reranker must never call setup/start: {requests:?}"
        );
        assert!(
            !requests.iter().any(|line| line == "POST rerank"),
            "a disabled reranker must never receive /v1/rerank: {requests:?}"
        );
        let record = read_sentinel_json(&home).unwrap()["rerank"].clone();
        assert_eq!(
            record.get("verified").and_then(serde_json::Value::as_bool),
            Some(false),
            "a refused save cannot be verified by a masked read: {record:#}"
        );
        let report = record
            .get("report")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        assert!(
            report.contains("refused"),
            "the refusal must be loud in the record: {report}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A home with no node-operator key: Jack holds only its companion identity, which the route
    /// rejects. Do not fake it and do not post — fall back loudly so the caller stops Jack's server
    /// (no dead endpoint).
    #[test]
    fn a_missing_operator_key_is_not_faked_and_falls_back() {
        let target = rerank_target();
        let home = temp_home("rerank-no-operator");
        std::fs::create_dir_all(companion_key_dir(&home)).unwrap();
        std::fs::write(companion_key_path(&home), [4u8; 32]).unwrap();
        let (addr, enabled, requests) = rerank_node_stub(&target, true, None, false, false);
        std::fs::write(
            home.join("jack-node.json"),
            serde_json::json!({"addr": addr, "rerank": {}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            reconcile_jack_rerank(&home, &addr, &target),
            JackRerankVerdict::Fallback
        );
        assert!(!enabled.load(Ordering::SeqCst));
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .all(|line| !line.starts_with("settings ")),
            "the companion must never be posted as the operator"
        );
        let note = read_sentinel_json(&home).unwrap()["rerank"]["node"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(note.contains("operator key is absent"), "{note}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The node refuses the operator save (403 / encryption). The verdict is `Fallback` — the
    /// caller stops Jack's server and returns to the managed sidecar, never a silent dead endpoint.
    #[test]
    fn a_refused_manual_save_falls_back_instead_of_leaving_a_dead_endpoint() {
        let target = rerank_target();
        let home = temp_home("rerank-fallback");
        std::fs::write(home.join("agent.key"), [3u8; 32]).unwrap();
        let operator = id_of(&[3u8; 32]);
        let (addr, enabled, requests) =
            rerank_node_stub(&target, true, Some(operator), true, false);
        std::fs::write(
            home.join("jack-node.json"),
            serde_json::json!({"addr": addr, "rerank": {}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            reconcile_jack_rerank(&home, &addr, &target),
            JackRerankVerdict::Fallback
        );
        assert!(!enabled.load(Ordering::SeqCst));
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.starts_with("settings ")),
            "the operator save was attempted before falling back"
        );
        let note = read_sentinel_json(&home).unwrap()["rerank"]["node"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(
            note.contains("refused"),
            "the fallback must be loud: {note}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Teardown's ownership rule: SAGE's managed sidecar (8082) has no `owner: "jack"` record and
    /// is left alone; Jack's own server is stopped by pid + start-time identity.
    #[cfg(unix)]
    #[test]
    fn a_managed_sidecar_is_never_stopped_but_jacks_own_server_is() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .expect("spawn a stand-in server");
        let pid = u64::from(child.id());
        let starttime = proc_starttime(pid);
        stop_rerank_locked(&serde_json::json!({
            "rerank": { "owner": "managed", "pid": pid, "starttime": starttime }
        }));
        assert!(
            child.try_wait().unwrap().is_none(),
            "SAGE's managed sidecar must never be signalled by Jack's teardown"
        );
        stop_rerank_locked(&serde_json::json!({
            "rerank": { "owner": "jack", "pid": pid, "starttime": starttime }
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("Jack's recorded reranker was not stopped");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A minimal node answering the routes the reconcile reads/writes. State starts MANAGED,
    /// unless `fresh_env` models a node whose boot adopted `SAGE_RERANK_*`: its setup/status is
    /// then STALE/EMPTY (`running=false, url=""` — the managed sidecar never started) while its
    /// effective settings already name our endpoint, exactly the false negative that fired a
    /// needless save before this fix.
    ///
    /// `GET /v1/dashboard/settings/reranker` is the EFFECTIVE surface and is NOT operator-gated
    /// (`web/handler.go`), so it answers the browser-shaped read; `POST` models the real gate
    /// (`isCEREBRUMOperatorRequest`): accepted only when `expected_operator` is present,
    /// `X-Agent-Id` equals it, and all four signature headers are present. `refuse_save` answers
    /// 403 even then. `apply_save` models a node that honours an accepted save; `false` models one
    /// that accepts but ignores it. Captured request lines are returned so the surface and the
    /// identity are asserted from the wire, not inferred.
    fn rerank_node_stub(
        target: &RerankTarget,
        apply_save: bool,
        expected_operator: Option<String>,
        refuse_save: bool,
        fresh_env: bool,
    ) -> (
        String,
        std::sync::Arc<AtomicBool>,
        std::sync::Arc<Mutex<Vec<String>>>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the stand-in node");
        let addr = listener.local_addr().unwrap();
        let enabled = std::sync::Arc::new(AtomicBool::new(fresh_env));
        let flag = enabled.clone();
        let captured = std::sync::Arc::new(Mutex::new(Vec::new()));
        let requests = captured.clone();
        let url = target.url.clone();
        let model = target.model.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut scratch = [0u8; 4096];
                let mut head_end = None;
                let mut body_len = 0usize;
                while raw.len() < 64 * 1024 {
                    match stream.read(&mut scratch) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&scratch[..n]),
                    }
                    if head_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            head_end = Some(pos + 4);
                            body_len = raw[..pos]
                                .split(|b| *b == b'\n')
                                .find_map(|line| {
                                    let line = String::from_utf8_lossy(line);
                                    line.strip_prefix("Content-Length:")
                                        .or_else(|| line.strip_prefix("content-length:"))
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                        }
                    }
                    if let Some(end) = head_end {
                        if raw.len() >= end + body_len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                let request_line = head.lines().next().unwrap_or_default();
                let method = request_line.split_whitespace().next().unwrap_or("GET");
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                let header = |name: &str| {
                    head.lines().skip(1).find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case(name)
                            .then(|| v.trim().to_string())
                    })
                };
                let (status, reply) = match (path, method) {
                    ("/v1/dashboard/health", _) => {
                        let on = fresh_env || flag.load(Ordering::SeqCst);
                        (
                            200,
                            serde_json::json!({
                                "embedder": { "reranker": {
                                    "enabled": on,
                                    "model": model.clone(),
                                }}
                            })
                            .to_string(),
                        )
                    }
                    ("/v1/dashboard/reranker/setup/status", _) => {
                        let on = flag.load(Ordering::SeqCst);
                        if fresh_env {
                            // The MANAGED sidecar never started: stale/empty status while the
                            // effective (settings) surface already names our endpoint.
                            (
                                200,
                                serde_json::json!({
                                    "available": true,
                                    "running": false,
                                    "managed": false,
                                    "url": "",
                                    "model_name": MANAGED_MODEL,
                                    "engine_installed": true,
                                    "install_supported": true,
                                    "model_ready": true,
                                })
                                .to_string(),
                            )
                        } else {
                            (
                                200,
                                serde_json::json!({
                                    "available": true,
                                    "running": true,
                                    "managed": !on,
                                    "url": if on { url.clone() } else { format!("http://127.0.0.1:{MANAGED_PORT}") },
                                    "model_name": model.clone(),
                                })
                                .to_string(),
                            )
                        }
                    }
                    ("/v1/dashboard/settings/reranker", "GET") => {
                        requests.lock().unwrap().push("GET settings".to_string());
                        // The EFFECTIVE surface: the live attached reranker with prefs applied.
                        // A fresh env-adopted node is ours from boot; a stored preference that
                        // the save has not cleared still names the managed sidecar.
                        let endpoint = if fresh_env || flag.load(Ordering::SeqCst) {
                            (url.clone(), model.clone())
                        } else {
                            (
                                format!("http://127.0.0.1:{MANAGED_PORT}"),
                                MANAGED_MODEL.to_string(),
                            )
                        };
                        (
                            200,
                            serde_json::json!({
                                "enabled": fresh_env || flag.load(Ordering::SeqCst),
                                "url": endpoint.0,
                                "model": endpoint.1,
                                "kind": "llamacpp",
                            })
                            .to_string(),
                        )
                    }
                    ("/v1/dashboard/settings/reranker", _) => {
                        let agent = header("X-Agent-Id").unwrap_or_default();
                        let signed = ["X-Nonce", "X-Timestamp", "X-Signature"]
                            .iter()
                            .all(|name| header(name).is_some());
                        let operator_ok = expected_operator
                            .as_deref()
                            .is_some_and(|expected| agent == expected);
                        let asked_enabled = body.contains("\"enabled\":true");
                        requests.lock().unwrap().push(format!(
                            "settings enabled={asked_enabled} agent={agent} signed={signed}"
                        ));
                        if refuse_save || !operator_ok || !signed {
                            (
                                403,
                                "This CEREBRUM resource requires operator authority".to_string(),
                            )
                        } else {
                            if apply_save {
                                flag.store(asked_enabled, Ordering::SeqCst);
                            }
                            (200, "{\"ok\":true}".to_string())
                        }
                    }
                    ("/v1/dashboard/reranker/setup/start", _) => {
                        requests
                            .lock()
                            .unwrap()
                            .push("POST setup/start".to_string());
                        (200, "{\"ok\":true}".to_string())
                    }
                    ("/v1/rerank", _) => {
                        // #536: no disabled path may reach a reranker. Recording the call makes the
                        // absence a request-level assertion, not a state flag.
                        requests.lock().unwrap().push("POST rerank".to_string());
                        (
                            200,
                            serde_json::json!({
                                "results": [
                                    {"index": 0, "relevance_score": -0.083},
                                    {"index": 1, "relevance_score": -10.64},
                                ]
                            })
                            .to_string(),
                        )
                    }
                    _ => (404, "{}".to_string()),
                };
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (addr.to_string(), enabled, captured)
    }
    /// #695: the probe reads the version a real `sage-gui` reports about itself.
    #[cfg(unix)]
    #[test]
    fn the_version_probe_reads_what_the_binary_reports() {
        let dir = temp_home("version-answers");
        let bin = dir.join("sage-gui");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho 'sage-gui v11.25.12 (commit c0cdc215, built 2026-11-26T00:16:46Z)'\n",
        )
        .unwrap();
        set_mode(&bin, 0o755).unwrap();
        assert_eq!(
            probe_version(&bin, Duration::from_secs(10)).as_deref(),
            Some("v11.25.12")
        );
    }

    /// #713: WHY THIS USED TO FLAKE, and the plant that proves the retry is what fixes it.
    ///
    /// `std::fs::write` keeps its write descriptor open past the call, and a sibling `fork` copies
    /// it into a child that holds it until its own `execve` — so the next `execve` of that inode is
    /// refused with `ETXTBSY` and the probe answered `None` (the WRONG version) rather than the
    /// version the binary reports. #695's start path decides an UPGRADE on exactly that answer.
    ///
    /// The plant is chosen over `std::fs::write` alone because it is deterministic: a handle held
    /// HERE is refused on every run, whereas the sibling race needs the right interleaving. The
    /// releaser is ordered on the product's own first refusal (`BUSY_REFUSALS`), not a wall clock,
    /// so the refusal is transient *because the retry is already under way* and a descheduled
    /// runner cannot spend the whole budget before the handle drops.
    #[cfg(unix)]
    #[test]
    fn the_version_probe_outlives_a_writer_that_still_holds_the_binary() {
        let dir = temp_home("version-busy");
        let bin = dir.join("sage-gui");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho 'sage-gui v11.25.12 (commit c0cdc215, built 2026-11-26T00:16:46Z)'\n",
        )
        .unwrap();
        set_mode(&bin, 0o755).unwrap();

        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(&bin)
            .expect("open the binary for writing");

        let seen = BUSY_REFUSALS.load(std::sync::atomic::Ordering::Relaxed);
        let releaser = std::thread::spawn(move || {
            // Bounded, so a probe that is never refused reports that instead of hanging.
            let deadline = Instant::now() + Duration::from_secs(5);
            while BUSY_REFUSALS.load(std::sync::atomic::Ordering::Relaxed) == seen {
                if Instant::now() > deadline {
                    break;
                }
                std::thread::yield_now();
            }
            drop(holder);
        });

        let got = probe_version(&bin, Duration::from_secs(10));
        releaser.join().expect("the releaser thread must not panic");
        assert_eq!(
            got.as_deref(),
            Some("v11.25.12"),
            "a probe refused only because a writer held the binary must answer once it closes"
        );
    }

    /// #695 REGRESSION: a binary that never answers `version` must not hang the start path.
    ///
    /// This is the defect that turned this MR's first pipeline red. Every `sage-gui` stand-in in
    /// the integration tests modelled only `serve`, so the probe waited on a process that would
    /// never exit, `start_locked` wedged, and four node-start tests in the Linux suite and the
    /// macOS census went red on a 60-180 s deadline. The probe must give up and answer "unknown" —
    /// which is the safe answer, because it forces the snapshot rather than assuming a first start.
    ///
    /// Bounded on both sides: the deadline shortens the wait, and the elapsed assertion catches the
    /// failure mode that matters (returning only once the CHILD dies, not at the probe's bound).
    #[cfg(unix)]
    #[test]
    fn the_version_probe_gives_up_instead_of_hanging_the_start_path() {
        let dir = temp_home("version-hangs");
        let bin = dir.join("sage-gui");
        // `exec` so the pid the probe kills IS the sleeper, not a shell that would leave it behind.
        std::fs::write(&bin, "#!/bin/sh\nexec sleep 600\n").unwrap();
        set_mode(&bin, 0o755).unwrap();
        let bound = Duration::from_millis(300);
        let started = Instant::now();
        assert_eq!(probe_version(&bin, bound), None);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "the probe must return at its own bound, not when the child finally exits; took {elapsed:?}"
        );
    }

    /// #695: a binary that is simply absent is "unknown", never a panic or a wait.
    #[cfg(unix)]
    #[test]
    fn the_version_probe_reports_unknown_for_a_binary_that_cannot_be_run() {
        let dir = temp_home("version-absent");
        assert_eq!(
            probe_version(&dir.join("no-such-sage-gui"), Duration::from_millis(300)),
            None
        );
    }

    /// #28: the node must outrank everything else in its own scope, so a cap that runs out spends
    /// the judge instead of the brain.
    ///
    /// The same two facts are asserted at compile time beside the constants; this keeps a runnable
    /// witness. `black_box` is what makes them RUNTIME assertions — without it clippy sees two
    /// constant comparisons (`clippy::assertions_on_constants`) and the test is only a compile.
    #[cfg(unix)]
    #[test]
    fn the_node_is_the_most_protected_member_of_its_scope() {
        let node = std::hint::black_box(NODE_OOM_SCORE_ADJ);
        let member = std::hint::black_box(SCOPE_MEMBER_OOM_SCORE_ADJ);
        // Higher value = killed sooner, so the node's number must be the SMALLER of the two.
        assert!(
            node < member,
            "the node ({node}) must be less killable than a member ({member})"
        );
        // Unprivileged Jack can only RAISE the score, so the node's value must not need root.
        assert!(
            node >= 0,
            "the node's value must be settable without CAP_SYS_RESOURCE, so not negative"
        );
    }

    /// #28: the write really carries the ranking — the node gets its protected value and a member
    /// gets the demoted one.
    ///
    /// Uses the current process as the "node" and its parent as the "judge": two real `/proc`
    /// entries, so the kernel write path is exercised with no scope and no live node. The parent's
    /// value is restored, because it is a real process the session shares.
    #[cfg(unix)]
    #[test]
    fn demoting_writes_the_ranking_to_a_real_pid() {
        let node = std::process::id();
        let other = std::os::unix::process::parent_id();
        let read = |pid: u32| {
            std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj"))
                .ok()
                .map(|t| t.trim().to_string())
        };
        let other_before = read(other);
        assert!(
            set_oom_score_adj(node, NODE_OOM_SCORE_ADJ),
            "the node's own value must be writable unprivileged"
        );
        assert_eq!(
            read(node),
            Some(NODE_OOM_SCORE_ADJ.to_string()),
            "the node must carry the protected value"
        );
        if set_oom_score_adj(other, SCOPE_MEMBER_OOM_SCORE_ADJ) {
            assert_eq!(
                read(other),
                Some(SCOPE_MEMBER_OOM_SCORE_ADJ.to_string()),
                "a non-node member must be demoted"
            );
            if let Some(before) = other_before.and_then(|t| t.trim().parse::<i32>().ok()) {
                let _ = set_oom_score_adj(other, before);
            }
        }
    }
}
