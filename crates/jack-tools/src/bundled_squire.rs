//! The bundled browser host: Squire started by Jack, on Jack's own machine (#555).
//!
//! **This is the default, and the correction that put it here matters.** An earlier draft of §7 said
//! the browser lived on the fleet host and the laptop only sent requests. That is backwards for the
//! product: WebSearch must work on any machine Jack runs on, with no tunnel, no second host and no
//! configuration. So the default is a Squire that Jack **starts itself**, on the machine Jack runs
//! on. A remote Squire is an *option* ([`crate::websearch::SETTING`]), and our fleet host is only the
//! live test host that exercises it.
//!
//! ## Why a child process and not an in-process browser
//!
//! Squire is a Node MCP server that drives a real browser (Playwright/Appium). Jack is Rust. The
//! honest seam between them is the protocol Squire already speaks — MCP over HTTP — so the bundled
//! host supervises a child process instead of building a browser of its own. It also means the
//! *same* [`SquireHost`] code drives both the bundled and the remote case: only the endpoint
//! differs.
//!
//! ## What this module owns, and what it deliberately does not
//!
//! It owns: picking a free loopback port, starting the child, waiting for it to answer, and
//! stopping it when the process ends. It does **not** own the browser display — that is
//! [`crate::browser_display`] — and it does not own the Squire version, which stays with
//! `jack-cli`'s built-in server so there is exactly one place in the tree that decides which
//! release ships. This module takes the launch spec as an argument for that reason.
//!
//! ## Failure is loud and named
//!
//! Every failure names what is missing: no `npx` on PATH, no Node above the floor, a port that will
//! not open, a child that exits, a server that never answers. None of them becomes an empty result
//! list, which is §6.1's rule and the operator's explicit instruction.

use std::path::PathBuf;
use std::process::Child;
#[cfg(feature = "webfetch")]
use std::process::{Command, Stdio};
use std::time::Duration;
#[cfg(feature = "webfetch")]
use std::time::Instant;

/// The Squire npm package, matching `jack-cli`'s built-in server.
pub const SQUIRE_PACKAGE: &str = "@sniffski/squire";

/// `ETXTBSY` — the errno `exec` returns when a path's inode is open for writing (#849).
const ETXTBSY: i32 = 26;

/// How many times a spawn is retried on `ETXTBSY`, and the gap between tries.
///
/// `exec` refuses a path while ANY process holds a writable fd to that inode, and under a parallel
/// test run that holder is another thread's `fork` that has not execed yet. Writing the stub to a
/// temp name and `rename`ing it into place does *not* close the window: the fork inherits the fd to
/// the TEMP inode and `rename` moves that SAME inode to the final path, so `exec` still meets a
/// live writer. Measured on the build host, with the fd deliberately held: rename alone failed
/// 1256-1277 of 1280 execs, and 20 of 20 parallel runs hit it. So retry, which is what Go and cargo
/// do. 100 x 2 ms covers a fork that is merely scheduled late, and the window is a few ms wide.
const EXEC_BUSY_ATTEMPTS: u32 = 100;
const EXEC_BUSY_BACKOFF: Duration = Duration::from_millis(2);

/// Is this error the exec-vs-writer race?
#[cfg(feature = "webfetch")]
fn is_exec_busy(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ETXTBSY)
}

/// [`Command::output`], retrying while the stub's inode is still open for writing (#849).
#[cfg(feature = "webfetch")]
fn output_retrying(command: &mut Command) -> std::io::Result<std::process::Output> {
    let mut attempt = 1;
    loop {
        match command.output() {
            Err(err) if is_exec_busy(&err) && attempt < EXEC_BUSY_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(EXEC_BUSY_BACKOFF);
            }
            other => return other,
        }
    }
}

/// [`Command::spawn`], retrying while the stub's inode is still open for writing (#849).
#[cfg(feature = "webfetch")]
fn spawn_retrying(command: &mut Command) -> std::io::Result<Child> {
    let mut attempt = 1;
    loop {
        match command.spawn() {
            Err(err) if is_exec_busy(&err) && attempt < EXEC_BUSY_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(EXEC_BUSY_BACKOFF);
            }
            other => return other,
        }
    }
}

/// The lowest Squire that carries the solver, the default-on captcha tools, and a typed
/// DataDome hard block (#555).
///
/// **1.34.13 is the floor.** It inherits everything 1.34.9 guaranteed, and adds the one thing
/// 1.34.13 was raised for:
///
///   * it carries the reCAPTCHA solver, which 1.34.7 introduced — on anything older,
///     `playwright_captcha_solve` exists but can only address a rotation dial, so a Google widget
///     returns an empty reply;
///   * the captcha tools are **registered by default** from 1.34.9, so Jack no longer depends on
///     the host exporting `APPIUM_MCP_CAPTCHA=1`. On 1.34.7 they are opt-in, and a host that never
///     set the flag silently had no solver at all — a solve failure that costs §4's mandatory
///     engine fallback on every reCAPTCHA page;
///   * `playwright_captcha_recaptcha` is advertised from 1.34.9, which is the tool the grid path
///     calls directly;
///   * **from 1.34.13 a DataDome hard block is a typed error** (`datadome_hard_block: …`,
///     `create-session.js:737`) thrown *before* the session returns, instead of a page that looks
///     merely empty. That distinction is what lets the tool treat it as an **engine-level block**
///     and fall back, rather than reporting an unreachable browser and giving up on the search.
///
/// 1.34.13 also changed browser selection in a way this tree relies on: it prefers installed Google
/// Chrome, then a distro Chromium, then bundled Chromium, and `channel: 'chrome'` pins real Chrome
/// (`create-session.js:518`). That is a preference, not a guarantee — a host with neither still
/// falls back — so the `Browser:` line stays asserted rather than trusted.
pub const SOLVER_FLOOR: (u32, u32, u32) = (1, 34, 13);

/// How long the child gets to answer its first request.
///
/// A **cold** `npx` install of a release took 56-157 s on the owner's measurement, so this must be
/// well clear of the worst case; a shorter budget would read a first install as a hang.
pub const START_TIMEOUT: Duration = Duration::from_secs(300);

/// How long the whole start may take before the CALL is failed (#1053).
///
/// Before this, nothing bounded the three `npm` steps at all: a first install ran to completion
/// however long npm took, and the model waited with no line and no way out (160 s observed, and the
/// harness ended it). The bound is over the START, not the install: at its end the call fails with
/// a sentence naming the number and the way on, and the download is left to finish so a later call
/// finds it. The readiness budget [`START_TIMEOUT`] stays as the inner, once-the-child-is-up limit.
///
/// Above the 56-157 s a cold `npx` install was measured at on the owner's machine, so an ordinary
/// first install still fits, and short enough that a stuck one is not a lost turn.
/// The start watch — bound, slow line, and the two sentences — is defined in
/// [`crate::start_watch`], ungated, because the built-in `mcp__squire__*` server in `jack-cli`
/// starts this same browser helper down a different path and must share one answer with it.
/// Re-exported here so every existing `bundled_squire::` path still names the one definition.
pub use crate::start_watch::{
    start_bound_error, start_cancelled_error, StartWatch, SLOW_START_LINE_AT,
};

/// How often the readiness probe runs while waiting.
const PROBE_INTERVAL: Duration = Duration::from_millis(250);

/// The port range to try. High, and away from Squire's own 8080 default so a developer's server is
/// not collided with.
pub const PORT_RANGE: std::ops::Range<u16> = 18_400..18_500;

/// A running bundled Squire: the child, the endpoint it serves, and the private display its
/// browser runs on.
///
/// The display is held here rather than in a local so it lives exactly as long as the server: a
/// display dropped at the end of [`start`] would be killed while the browser still needed it, and
/// a display leaked past the server would accumulate one Xvfb per search.
#[derive(Debug)]
pub struct BundledSquire {
    /// The child Jack started, or `None` for a server that was already answering (#907's operator
    /// stopgap): there is nothing to kill when someone else owns it.
    child: Option<Child>,
    endpoint: String,
    /// Held, never read — that is the whole point of the field.
    ///
    /// A `PrivateDisplay` owns an Xvfb child and kills it on `Drop`, so keeping it here is what
    /// guarantees the display lives exactly as long as the server. Nothing needs to *ask* it
    /// anything after the launch already read `display()` to set `DISPLAY`, so it carries an
    /// explicit `allow` rather than a fake accessor: an unused-looking field is the correct shape
    /// for a lifetime guard, and the alternative is a getter no caller wants.
    #[cfg(feature = "webfetch")]
    #[allow(dead_code)]
    display: Option<crate::browser_display::PrivateDisplay>,
}

impl BundledSquire {
    /// The endpoint the child serves, as `SquireHost` should dial it.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Stop the child. Called from `Drop`, so a panic cannot leak a browser server.
    fn shutdown(&mut self) {
        // `kill` only, no `wait`: the goal is that no server outlives Jack, and a blocking wait on
        // an unresponsive child would hang the drop. A reaped zombie is the OS's business here.
        // An adopted server has no child — it is somebody else's process, and killing it would
        // take down the operator's own unit — so there is nothing to do.
        if let Some(child) = self.child.as_mut() {
            child.kill().ok();
        }
    }

    /// A handle for a server that was already answering, so nothing is spawned (#907 stopgap).
    #[cfg(feature = "webfetch")]
    fn adopted(endpoint: String) -> Self {
        Self {
            child: None,
            endpoint,
            display: None,
        }
    }
}

impl Drop for BundledSquire {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The npm spec to launch, honouring `JACK_SQUIRE_VERSION` when it is a real release.
///
/// The parsing rules (and the warning for a malformed value) belong to `jack-cli`, which owns the
/// release decision; this function only assembles the spec, so a caller that already resolved a
/// version passes it in.
#[must_use]
pub fn launch_spec(version: Option<&str>) -> String {
    match version {
        Some(v) => format!("{SQUIRE_PACKAGE}@{v}"),
        None => format!("{SQUIRE_PACKAGE}@latest"),
    }
}

/// Whether `version` (as `x.y.z`) meets [`SOLVER_FLOOR`].
///
/// A pin below the floor is an **operator escape hatch that defeats the solver**, so the search
/// reports it rather than spending an engine fallback per reCAPTCHA page and blaming the site. An
/// unparseable version is treated as below the floor: the floor exists to guarantee the solver, and
/// a version this cannot read is not a guarantee.
#[must_use]
pub fn meets_solver_floor(version: &str) -> bool {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let parse = |p: Option<&str>| p.and_then(|s| s.parse::<u32>().ok());
    let (Some(major), Some(minor), Some(patch)) = (
        parse(parts.next()),
        parse(parts.next()),
        parse(parts.next()),
    ) else {
        return false;
    };
    (major, minor, patch) >= SOLVER_FLOOR
}

/// The error when an operator pinned a Squire too old to solve reCAPTCHA.
#[must_use]
pub fn below_floor_error(version: &str) -> String {
    format!(
        "WebSearch needs Squire >= {}.{}.{} for its reCAPTCHA solver, but {PIN} pins {version}. \
         Unset {PIN} to use the bundled latest release, or pin {}.{}.{} or newer.",
        SOLVER_FLOOR.0,
        SOLVER_FLOOR.1,
        SOLVER_FLOOR.2,
        SOLVER_FLOOR.0,
        SOLVER_FLOOR.1,
        SOLVER_FLOOR.2
    )
}

/// The name of the operator's version escape hatch.
pub const PIN: &str = "JACK_SQUIRE_VERSION";

/// The `npx` arguments that serve MCP over HTTP on `port`.
///
/// `--httpStream` is Squire's own flag (`dist/index.js:19`) and the transport `SquireHost` speaks;
/// `--port=` is parsed the same way (`:20`). Both are verified against the released package rather
/// than guessed.
#[must_use]
pub fn args_for(version: Option<&str>, port: u16) -> Vec<String> {
    vec![
        "-y".to_string(),
        launch_spec(version),
        "--httpStream".to_string(),
        format!("--port={port}"),
    ]
}

/// The error when no `npx` is available.
#[must_use]
pub fn missing_npx_error() -> String {
    "WebSearch runs a bundled browser server and needs `npx` (Node) to start it, but no `npx` was \
     found on PATH. Install Node.js 22.12 or newer (which provides `npx`), or set \
     `JACK_SQUIRE_ENDPOINT` to a Squire already running somewhere you control."
        .to_string()
}

/// The error when the child started but never answered.
#[must_use]
pub fn start_timeout_error(endpoint: &str, waited: Duration) -> String {
    format!(
        "WebSearch started its bundled browser server but it did not answer at {endpoint} within \
         {}s. The first run of a new release can take a few minutes to install; if this repeats, \
         run `npx -y @sniffski/squire@latest --httpStream --port={}` by hand to see the error.",
        waited.as_secs(),
        PORT_RANGE.start
    )
}

/// The directory name for the bundled server's own temp dir, under Jack's config home.
///
/// `squire` follows the shape the tree already uses for Jack's own state under the config home
/// (`<config home>/debug`, `<config home>/sage`, `<config home>/browser-profile`), so the dir reads
/// as one more piece of Jack's state rather than a stray temp tree. See [`squire_tmpdir`] for why it
/// must be here and not in the per-session scratch dir.
#[cfg(any(feature = "webfetch", test))]
const SQUIRE_TMPDIR_DIR: &str = "squire";

/// The lowest Node major Squire runs on (#907).
///
/// Node 20 refuses the release outright — `ERR_REQUIRE_ESM: require() of ES Module .../uuid/
/// dist-node/index.js` — because Squire requires an ESM dependency from CJS, which is only legal
/// from Node 22. Upstream's real floor is `^20.19 || ^22.12 || >=24`, but a 20.15 host is exactly
/// the machine this was reported on, so the check is stated as the major it is: 22.
pub const NODE_FLOOR_MAJOR: u32 = 22;

/// The error when the Node that would run the child is too old (#907).
///
/// Names the version found, the floor, and both ways out. This is the defect's second half: the
/// crash used to be invisible, so the operator saw a 300 s timeout and a note about first runs
/// instead of "your Node is 20".
#[must_use]
pub fn old_node_error(found: &str, node: &str) -> String {
    format!(
        "WebSearch needs Node.js {NODE_FLOOR_MAJOR} or newer to run its bundled browser server, but \
         the Node it would launch is {found} ({node}). Squire fails on older Node with \
         `ERR_REQUIRE_ESM`, which reads as an unreachable server rather than a version problem. \
         Put a Node {NODE_FLOOR_MAJOR}+ first on PATH, or install Node {NODE_FLOOR_MAJOR}+."
    )
}

/// Parse a `node --version` reply (`v22.12.0`) into its major, or `None` when unreadable.
#[must_use]
pub fn node_major(version: &str) -> Option<u32> {
    version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|major| major.parse().ok())
}

/// Whether a `node --version` reply meets [`NODE_FLOOR_MAJOR`]. Unreadable is too old: the floor
/// is a guarantee, and a version that cannot be read is not one.
#[must_use]
pub fn node_is_new_enough(version: &str) -> bool {
    node_major(version).is_some_and(|major| major >= NODE_FLOOR_MAJOR)
}

/// The error when the child exited before it answered (#907).
///
/// Carries the exit status and the tail of its stderr, so the real cause (`ERR_REQUIRE_ESM`, a
/// missing module, a port clash) reaches the model instead of being swallowed until the timeout.
#[must_use]
pub fn child_died_error(endpoint: &str, status: &str, stderr_tail: &str) -> String {
    let detail = if stderr_tail.trim().is_empty() {
        "it printed nothing on stderr".to_string()
    } else {
        format!("its last stderr lines were:\n{stderr_tail}")
    };
    format!(
        "WebSearch's bundled browser server at {endpoint} exited before it answered ({status}); \
         {detail}"
    )
}

/// The two environment values a start resolves from, carried as a VALUE (#1077).
///
/// `start` read both off the process environment, so a test could only steer it with
/// `std::env::set_var` — process-wide, and read by every other row in the binary while it lasted.
/// A row that started a command in that window inherited the stub shell, and when the guard went
/// away it also deleted the directory holding it: the other row was left pointing at a shell that
/// no longer existed (`bash::tests::an_ordinary_loud_command_is_never_called_partial`, run 243,
/// `/bin/sh: cannot open …/bin/shell`).
///
/// Production reads the same two values it always did ([`StartEnv::from_process`]); a test hands
/// its own in and leaves the process environment alone.
#[cfg(feature = "webfetch")]
#[derive(Debug, Clone, Default)]
pub struct StartEnv {
    /// The profile shell to ask for the session `PATH`; `None` uses the process `$SHELL`.
    pub shell: Option<String>,
    /// A `PATH` to fall back on when no shell can be asked at all.
    pub path: Option<String>,
}

#[cfg(feature = "webfetch")]
impl StartEnv {
    /// The process environment — what a real launch uses.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            shell: std::env::var("SHELL").ok(),
            path: std::env::var("PATH").ok(),
        }
    }
}

/// [`session_path`] for a caller with its own shell instead of the process `$SHELL`.
#[cfg(feature = "webfetch")]
fn session_path_from(env: &StartEnv) -> Option<String> {
    session_path_with(
        &env.shell
            .clone()
            .filter(|shell| !shell.trim().is_empty())
            .unwrap_or_else(crate::bash::profile_shell),
    )
}

/// The PATH probe for `shell`, in its **own session** (#493).
///
/// The defect: this probe is an **interactive** shell (`-i`, and `-i` stays — measured on the
/// operator's host, `zsh -lic` resolves nvm/npm paths that `zsh -lc` does not, so dropping it
/// would re-break #907). An interactive shell runs job control: it puts itself in a new process
/// group and calls `tcsetpgrp` on its terminal — and it finds that terminal through `/dev/tty`,
/// which `stdin(null)` does NOT deny, because the child inherits Jack's controlling terminal.
/// Jack's next tty read then comes from a background group and the kernel stops the whole session
/// with `SIGTTIN` (the operator's `suspended (tty input) jack --resume …`).
///
/// `setsid` is what denies it: the probe gets a new session with no controlling terminal, so
/// `/dev/tty` fails, `tcsetpgrp` cannot reach the operator's terminal, and Jack's foreground group
/// is untouched. Same call the Bash/Monitor/`!` spawns already make (#745) — this was the one
/// spawn that still lacked it.
#[cfg(feature = "webfetch")]
fn session_path_with(shell: &str) -> Option<String> {
    let mut command = Command::new(shell);
    command
        .args(["-lic", "printf %s \"$PATH\""])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // #385: the profile-sourcing probe is a tool child like any other.
    crate::child_env::apply_child_env_scrub(&mut command);
    crate::child_oom::apply_oom_adj(&mut command);
    #[cfg(unix)]
    crate::bash::apply_own_session(&mut command);
    let output = output_retrying(&mut command).ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!path.is_empty()).then_some(path)
}

/// The `node` that `path` resolves, and the version it reports.
///
/// `None` when no `node` is found; an unreadable version comes back as the empty string so the
/// caller reports "too old" rather than "missing".
#[cfg(feature = "webfetch")]
fn node_version_on(path: Option<&str>) -> Option<String> {
    let mut command = Command::new(program_on(path, &["node", "node.exe"]));
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // #385: the version probe is a tool child too.
    crate::child_env::apply_child_env_scrub(&mut command);
    crate::child_oom::apply_oom_adj(&mut command);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let output = output_retrying(&mut command).ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether `npx` is on PATH.
///
/// Delegates to [`crate::availability::npx_on_path`] rather than keeping a second copy: since #680
/// the launch asks the same question at session start to decide whether `WebSearch` is advertised at
/// all, and two probes that could disagree would let the tool be offered while its starter refuses.
#[must_use]
pub fn has_npx(path_var: Option<&str>) -> bool {
    crate::availability::npx_on_path(path_var)
}

/// Pick a port from [`PORT_RANGE`] that will not collide, given the ports already bound.
///
/// Deterministic and pure so the choice is testable without opening sockets: the caller passes what
/// it found busy, and a test passes a fixed set.
#[must_use]
pub fn choose_port(taken: &[u16]) -> Option<u16> {
    PORT_RANGE.clone().find(|port| !taken.contains(port))
}

/// The temp directory the bundled server gets, as `<config home>/squire`.
///
/// **Why the server needs a TMPDIR it owns, and why it must not be the session's.** A session runs
/// with the per-session scratch dir as `TMPDIR` (#604, `jack_core::scratch`), and the shared server
/// is *long-lived*: when the session that launched it ends, `gc::sweep_stale_scratch` deletes that
/// scratch dir. Playwright then calls `mkdtemp("<TMPDIR>/playwright-artifacts-XXXXXX")`, and
/// `mkdtemp` **does not create parents**, so every later search through the still-running server
/// dies on a missing directory. So the server is given a directory under Jack's own home instead:
/// nothing sweeps it, and it outlives every session that might reach the server.
///
/// Resolved through [`jack_config::resolve_config_home`] — the ONE config-home resolver — and never
/// a second copy of the chain, exactly like [`crate::websearch`]'s `browser_profile_dir`, so the
/// path sits where the rest of Jack's own state sits (`~/.jack/squire`) rather than somewhere
/// nobody looks. `None` when nothing resolves, so the caller names the failure instead of a guessed
/// relative path.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn squire_tmpdir(config_dir: Option<String>, home: Option<PathBuf>) -> Option<PathBuf> {
    let config_dir = config_dir
        .map(|dir| dir.trim().to_owned())
        .filter(|dir| !dir.is_empty());
    // `resolve_config_home` ignores `home` when the dir is set, so a fully configured launch does
    // not have to have `$HOME` at all (the rule `browser_profile_dir` and `config_tool` follow).
    let home = match (config_dir.is_some(), home) {
        (true, home) => home.unwrap_or_default(),
        (false, Some(home)) => home,
        (false, None) => return None,
    };
    Some(jack_config::resolve_config_home(config_dir.as_deref(), &home).join(SQUIRE_TMPDIR_DIR))
}

/// [`squire_tmpdir`] read from the process environment, through `jack_config` so the keys are the
/// same ones every other consumer reads.
#[cfg(feature = "webfetch")]
fn squire_tmpdir_from_env() -> Option<PathBuf> {
    squire_tmpdir(
        jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

/// The error when no Jack home resolves, so the server cannot be given a temp dir of its own.
#[must_use]
pub fn no_squire_tmpdir_error() -> String {
    "WebSearch must give its bundled browser server a temp directory of its own, but Jack has no \
     home to put one in: neither `JACK_CONFIG_DIR` nor `HOME` is set. Set one of them (or \
     `JACK_SQUIRE_ENDPOINT` to a Squire already running somewhere you control)."
        .to_string()
}

/// The error when the server's temp dir exists on paper but cannot be created.
///
/// Named, like every other failure here: a missing directory reads far downstream as a Playwright
/// `mkdtemp` failure on each later search, so the reason has to be said at the launch instead.
#[must_use]
pub fn squire_tmpdir_error(dir: &std::path::Path, reason: &str) -> String {
    format!(
        "WebSearch could not create the temp directory its bundled browser server needs at {} \
         ({reason}). It is created under Jack's home: check the directory is writable, or set \
         `JACK_CONFIG_DIR` to a writable location.",
        dir.display()
    )
}

/// Create the server's temp dir, failing loudly if it cannot be made.
///
/// `create_dir_all`, because the parent is Jack's home which need not exist yet on a fresh machine.
#[cfg(feature = "webfetch")]
fn ensure_squire_tmpdir(dir: &std::path::Path) -> Result<(), String> {
    // #578: the temp dir lives under Jack's home and must be born owner-only, not at the umask.
    jack_config::create_private_dir_all(dir).map_err(|e| squire_tmpdir_error(dir, &e.to_string()))
}

/// Point the child's `TMPDIR`/`TMP` at the server's own temp dir, before `spawn`.
///
/// Both are set: `TMPDIR` is what `std` and most Unix software reads and `TMP` is what shell scripts
/// and a good deal of native tooling reads. The pair is [`crate::bash::SCRATCH_TMPDIR_VARS`] — the
/// same list every other spawn site in this crate uses — so no site can set a different pair.
///
/// Takes the dir as a value rather than reading the environment, so it is total and testable without
/// a real launch.
#[cfg(feature = "webfetch")]
fn apply_squire_tmpdir(command: &mut Command, dir: &std::path::Path) {
    for var in crate::bash::SCRATCH_TMPDIR_VARS {
        command.env(var, dir);
    }
}

/// Point the server at the private display: its `DISPLAY` and the `XAUTHORITY` cookie that opens it.
///
/// **Both values, or neither.** A private display started with `-auth` (#811) refuses a client that
/// presents no cookie, so handing over `DISPLAY` alone gets a server whose browser is told about a
/// screen it cannot attach to — and the cookie it would otherwise present is the operator's own,
/// inherited from the session, which says nothing about a display the session never saw.
///
/// The two values are taken as arguments rather than as a `&PrivateDisplay`, because a
/// `PrivateDisplay` can only be made by starting one: this is the seam that lets a test build the
/// child's environment and read it back, the way `create_session_args_for` takes its inputs instead
/// of reading globals (`websearch.rs`). Same reasoning, same reason to prefer it.
///
/// `None` is "there is no private display on this target" (macOS and Windows have no Xvfb), and both
/// names are **removed** rather than left alone: on those hosts the session's own display is the
/// correct one, and an inherited `XAUTHORITY` names a cookie of a display the browser is not on.
#[cfg(feature = "webfetch")]
fn apply_private_display(command: &mut Command, display: Option<(&str, &std::path::Path)>) {
    if let Some((display, xauthority)) = display {
        command.env("DISPLAY", display);
        command.env("XAUTHORITY", xauthority);
    } else {
        // No private display on this target: an inherited `DISPLAY` is the correct session one and
        // is left alone, but an inherited `XAUTHORITY` names a cookie of a display that is not this
        // one, so it is dropped rather than passed on.
        command.env_remove("XAUTHORITY");
    }
}

/// A Squire release as npm describes it, resolved BEFORE anything runs (#389).
///
/// Every field comes from `npm view @sniffski/squire@<spec> version dist.integrity dist.tarball
/// --json`. `integrity` is npm's recorded `dist.integrity` — a `sha512-<base64>` SRI over the
/// **tarball bytes** — and is what the packed download is checked against before launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SquireRelease {
    pub version: String,
    pub integrity: String,
    pub tarball: String,
}

/// Parse `npm view … --json` into a [`SquireRelease`] (#389).
///
/// Two shapes are accepted because npm's `--json` output varies by version: the flat dotted keys
/// (`{"version":…,"dist.integrity":…,"dist.tarball":…}`) and the nested `dist` object
/// (`{"version":…,"dist":{"integrity":…,"tarball":…}}`). Neither is optional: a view output with no
/// version, no integrity, or no tarball is a named refusal, never a launch of an unverified copy.
#[must_use = "a release missing its integrity must be refused, not silently launched"]
pub fn parse_view_json(raw: &str) -> Result<SquireRelease, String> {
    let value: serde_json::Value = serde_json::from_str(raw.trim()).map_err(|e| {
        format!(
            "WebSearch could not read the Squire release metadata npm returned ({e}); refusing to \
             launch an unverified copy. Check your network/proxy or npm config, then retry."
        )
    })?;
    let str_at = |path: &[&str]| -> Option<String> {
        let mut cursor = &value;
        for key in path {
            cursor = cursor.get(*key)?;
        }
        cursor
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let version = str_at(&["version"]);
    let integrity = str_at(&["dist.integrity"]).or_else(|| str_at(&["dist", "integrity"]));
    let tarball = str_at(&["dist.tarball"]).or_else(|| str_at(&["dist", "tarball"]));
    let (Some(version), Some(integrity), Some(tarball)) = (version, integrity, tarball) else {
        return Err(
            "WebSearch could not find the Squire release's version, dist.integrity and \
             dist.tarball in npm's reply, so it will not launch an unverified copy. Check your \
             network/proxy or npm config, then retry."
                .to_string(),
        );
    };
    Ok(SquireRelease {
        version,
        integrity,
        tarball,
    })
}

/// The SRI string (`sha512-<base64>`) for a tarball's bytes (#389).
///
/// This is computed over the **tarball bytes**, never an unpacked directory tree — npm's
/// `dist.integrity` is defined over the packed `.tgz`, so hashing anything else would compare two
/// different things. The base64 is the standard padded encoding npm uses
/// ([`jack_bridge::base64_encode`], already a dependency).
#[cfg(feature = "webfetch")]
#[must_use]
pub fn sha512_integrity(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha512};
    let digest = Sha512::digest(bytes);
    format!("sha512-{}", jack_bridge::base64_encode(&digest[..]))
}

/// Whether `tarball`'s bytes match npm's recorded `integrity` (#389).
///
/// SRI allows several space-separated entries and an optional `?options` suffix; each `sha512-`
/// entry is compared, and a record with no `sha512-` entry does not match (a weaker algorithm is
/// not a pass for a sha512 expectation).
#[cfg(feature = "webfetch")]
#[must_use]
pub fn integrity_matches(recorded: &str, tarball: &[u8]) -> bool {
    let actual = sha512_integrity(tarball);
    recorded.split_whitespace().any(|entry| {
        let bare = entry.split('?').next().unwrap_or(entry);
        bare.eq_ignore_ascii_case(&actual)
    })
}

/// The named refusal when the npm-packed tarball does not match npm's recorded integrity (#389).
///
/// Security's approved wording, verbatim: it names the release, an integrity prefix, that it is
/// refusing to run, and the likely causes to check. There is deliberately no fallback path — a
/// mismatch means the bytes npm served are not the bytes npm recorded, and Jack will not run them.
#[must_use]
pub fn integrity_mismatch_error(version: &str, recorded_integrity: &str) -> String {
    let prefix: String = recorded_integrity.chars().take(24).collect();
    format!(
        "the Squire release npm served ({version}) does not match the integrity npm recorded for \
         it ({prefix}…); refusing to run it. Check your network/proxy or npm config, then retry."
    )
}

/// Whether `url` is npm's tarball URL for the Squire package at `version` (#389).
///
/// The guard against an unexpected package: npm's tarball URL for `@sniffski/squire@<version>`
/// always ends `/@sniffski/squire/-/squire-<version>.tgz`, so a URL naming any other scope,
/// package or version is refused rather than handed to the cache. The bytes are still
/// integrity-checked afterwards; this catches a substitution before the download is even used.
#[must_use]
pub fn is_expected_tarball(url: &str, version: &str) -> bool {
    url.ends_with(&format!("/@sniffski/squire/-/squire-{version}.tgz"))
}

/// The error when no `npm` is available to resolve and verify the release (#389).
#[must_use]
pub fn missing_npm_error() -> String {
    "WebSearch verifies its bundled Squire release before running it, but no `npm` was found on \
     PATH to resolve and download it. Install npm (it ships with Node.js 22.12 or newer), or set \
     `JACK_SQUIRE_ENDPOINT` to a Squire already running somewhere you control."
        .to_string()
}

/// The error when `npm view` could not resolve the release (#389).
#[must_use]
pub fn npm_view_failed_error(spec: &str, detail: &str) -> String {
    let detail = detail.trim();
    format!(
        "WebSearch could not resolve the Squire release {spec} with `npm view` ({detail}). It \
         does not launch an unverified release; check your network/proxy or npm config, then retry."
    )
}

/// The error when `npm pack` could not download the release tarball (#389).
#[must_use]
pub fn npm_pack_failed_error(spec: &str, detail: &str) -> String {
    let detail = detail.trim();
    format!(
        "WebSearch resolved Squire {spec} but `npm pack` could not download its tarball to verify \
         it ({detail}). Refusing to launch an unverified copy; check your network/proxy or npm \
         config, then retry."
    )
}

/// The notice when the resolved Squire version differs from the remembered last-good one (#389).
///
/// `None` when the version is unchanged (or there is no remembered one yet). A version that moves
/// under `@latest` is what the operator should see, since the whole point of pinning the check is
/// that `@latest` is a different release than last time.
#[must_use]
pub fn version_change_notice(previous: Option<&str>, current: &str) -> Option<String> {
    let previous = previous?.trim();
    if previous.is_empty() || previous == current {
        return None;
    }
    Some(format!(
        "WebSearch's bundled Squire changed from {previous} to {current} since the last run. Its \
         tarball was verified against npm's recorded integrity before launch."
    ))
}

/// The file under the config home that remembers the last verified Squire version (#389).
#[cfg(any(feature = "webfetch", test))]
const LAST_GOOD_VERSION_FILE: &str = "last-good-version";

/// Report a version change against the remembered last-good one, then remember `current` (#389).
///
/// Best effort: a notice is informational, so a missing or unwritable config home must not fail a
/// launch that has already been verified. The memory is written only after verification passed, so
/// it always names a version whose tarball Jack checked.
#[cfg(feature = "webfetch")]
fn announce_version_change(current: &str) {
    let Some(dir) = squire_tmpdir_from_env() else {
        return;
    };
    let path = dir.join(LAST_GOOD_VERSION_FILE);
    let previous = std::fs::read_to_string(&path).ok();
    if let Some(notice) = version_change_notice(previous.as_deref(), current) {
        jack_provider::diag::emit(&notice);
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, current);
}

/// A private temp directory for the packed tarball, removed on drop (#389).
///
/// Mode `0700` where the platform supports it, because the tarball is the thing being verified and
/// no other user should be able to swap it between the hash and the cache add.
#[cfg(feature = "webfetch")]
struct VerifyDir {
    path: PathBuf,
}

#[cfg(feature = "webfetch")]
impl VerifyDir {
    fn new() -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-squire-verify-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&path);
        created.map_err(|e| {
            format!(
                "WebSearch could not create a private temp directory to verify its bundled Squire \
                 tarball at {} ({e}).",
                path.display()
            )
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

#[cfg(feature = "webfetch")]
impl Drop for VerifyDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Resolve the Squire release npm would serve, or refuse with a named error (#389).
#[cfg(feature = "webfetch")]
fn resolve_release(version: Option<&str>, path: Option<&str>) -> Result<SquireRelease, String> {
    let spec = launch_spec(version);
    let mut command = npm_command(
        path,
        &[
            "view",
            spec.as_str(),
            "version",
            "dist.integrity",
            "dist.tarball",
            "--json",
        ],
    );
    let output = output_retrying(&mut command).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            missing_npm_error()
        } else {
            format!("WebSearch could not run `npm view` for {spec}: {e}")
        }
    })?;
    if !output.status.success() {
        return Err(npm_view_failed_error(
            &spec,
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    let release = parse_view_json(&String::from_utf8_lossy(&output.stdout))?;
    if !is_expected_tarball(&release.tarball, &release.version) {
        return Err(format!(
            "npm resolved Squire {spec} to a tarball Jack does not recognise as the Squire package \
             ({}); refusing to run an unexpected package. Check your network/proxy or npm config, \
             then retry.",
            release.tarball
        ));
    }
    Ok(release)
}

/// The `npm` program to spawn, resolved on `path` when one is given (#389).
///
/// Resolved to an absolute path when `path` names one, so the verifier runs the same npm the
/// session's PATH does rather than whatever a stray lookup might find — the rule #907 imposed on
/// `node`/`npx` applies to the verifier too.
#[cfg(feature = "webfetch")]
fn npm_program(path: Option<&str>) -> String {
    program_on(path, &["npm", "npm.cmd", "npm.exe"])
}

/// `name` resolved to an absolute path on `path`, or the bare name when `path` names none (#1077).
///
/// The child is spawned with `PATH` set to the probed session PATH, but `Command::new` resolves the
/// PROGRAM on the process PATH — so without this a test that never touches the process environment
/// would still be handed whichever `node`/`npx` the operator's own PATH resolves first.
#[cfg(feature = "webfetch")]
fn program_on(path: Option<&str>, names: &[&str]) -> String {
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    names.first().copied().unwrap_or_default().to_string()
}

/// Run `npm` on the session PATH with the child-env scrub applied (#389).
#[cfg(feature = "webfetch")]
fn npm_command(path: Option<&str>, args: &[&str]) -> Command {
    let mut command = Command::new(npm_program(path));
    command.args(args);
    crate::child_env::apply_child_env_scrub(&mut command);
    crate::child_oom::apply_oom_adj(&mut command);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.stdin(Stdio::null()).stderr(Stdio::piped());
    command
}

/// Download the release tarball without running it, and return its path (#389).
#[cfg(feature = "webfetch")]
fn pack_release(
    release: &SquireRelease,
    dest: &std::path::Path,
    path: Option<&str>,
) -> Result<PathBuf, String> {
    let spec = format!("{SQUIRE_PACKAGE}@{}", release.version);
    let mut command = npm_command(path, &["pack", spec.as_str(), "--pack-destination"]);
    command.arg(dest);
    let output = output_retrying(&mut command).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            missing_npm_error()
        } else {
            format!("WebSearch could not run `npm pack` for {spec}: {e}")
        }
    })?;
    if !output.status.success() {
        return Err(npm_pack_failed_error(
            &spec,
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    let expected = format!("sniffski-squire-{}.tgz", release.version);
    let found = std::fs::read_dir(dest)
        .map_err(|e| {
            format!(
                "WebSearch could not list the Squire tarball directory at {} ({e}).",
                dest.display()
            )
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|entry| entry.file_name().and_then(|n| n.to_str()) == Some(&expected));
    found.ok_or_else(|| {
        format!(
            "`npm pack` for {spec} did not produce the expected tarball {expected}; refusing to \
             launch an unexpected package."
        )
    })
}

/// Verify the npm-packed tarball against npm's recorded `dist.integrity`, then add it to the cache
/// (#389).
///
/// The route-A sequence: pack without running code, sha512 the `.tgz`,
/// compare against `dist.integrity`; on match `npm cache add <tarball>`, on mismatch REFUSE with the
/// named error. There is no branch that continues after a mismatch — an unverified copy is never
/// launched.
#[cfg(feature = "webfetch")]
fn verify_release(release: &SquireRelease, path: Option<&str>) -> Result<(), String> {
    let dir = VerifyDir::new()?;
    let tarball = pack_release(release, dir.path(), path)?;
    let bytes = std::fs::read(&tarball).map_err(|e| {
        format!(
            "WebSearch could not read the packed Squire tarball at {} to verify it ({e}).",
            tarball.display()
        )
    })?;
    if !integrity_matches(&release.integrity, &bytes) {
        return Err(integrity_mismatch_error(
            &release.version,
            &release.integrity,
        ));
    }
    // On a match, hand the VERIFIED tarball to the cache so the launch installs those exact bytes.
    let spec = format!("{SQUIRE_PACKAGE}@{}", release.version);
    let mut command = npm_command(path, &["cache", "add"]);
    command.arg(&tarball);
    let output = output_retrying(&mut command).map_err(|e| {
        format!("WebSearch could not add the verified Squire tarball to the npm cache: {e}")
    })?;
    if !output.status.success() {
        return Err(format!(
            "WebSearch verified Squire {spec} but `npm cache add` failed ({}). Refusing to launch \
             without the verified tarball cached.",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Run one blocking start step off the polling thread.
///
/// The three `npm` steps block their thread in `Command::output()`, so a cancel or a bound could
/// otherwise only be seen between them. Moving each onto a blocking worker keeps the polling thread
/// free to notice, and the `npm` child survives the drop: the install finishes for the next call.
#[cfg(feature = "webfetch")]
async fn off_thread<T, F>(work: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| format!("WebSearch's browser start could not be run: {err}"))?
}

/// Run the start under `watch`: bounded, stoppable, and never silent about being slow.
///
/// The npm steps block, so the loop polls between them; `start_guarded` moves each onto a blocking
/// worker so a poll can actually land. On expiry or a cancel the future is dropped, which leaves
/// the `npm`/`npx` children running — the install finishes for the next call.
#[cfg(feature = "webfetch")]
pub async fn start(
    version: Option<&str>,
    taken: &[u16],
    watch: &StartWatch,
) -> Result<BundledSquire, String> {
    start_in(&StartEnv::from_process(), version, taken, watch).await
}

/// [`start`] with the environment carried as a VALUE instead of read from the process (#1077).
#[cfg(feature = "webfetch")]
pub async fn start_in(
    env: &StartEnv,
    version: Option<&str>,
    taken: &[u16],
    watch: &StartWatch,
) -> Result<BundledSquire, String> {
    let started = Instant::now();
    let work = start_guarded(env, version, taken, watch);
    tokio::pin!(work);
    // Half the bound, capped at [`SLOW_START_LINE_AT`]: a shipped bound gets the fixed second, and
    // a test that shortens the bound still gets its line proportionally early rather than never.
    let slow_at = SLOW_START_LINE_AT
        .min(watch.bound / 2)
        .max(Duration::from_millis(1));
    let mut said_slow = false;
    loop {
        if watch.stopped() {
            return Err(start_cancelled_error("WebSearch"));
        }
        if started.elapsed() >= watch.bound {
            return Err(start_bound_error("WebSearch", watch.bound));
        }
        if !said_slow && started.elapsed() >= slow_at {
            said_slow = true;
            watch.say(crate::start_watch::SLOW_START_NOTICE);
        }
        tokio::select! {
            out = &mut work => return out,
            () = tokio::time::sleep(PROBE_INTERVAL) => {}
        }
    }
}

/// The start itself, with its steps logged and told (#1053 points 1 and 2).
#[cfg(feature = "webfetch")]
async fn start_guarded(
    env: &StartEnv,
    version: Option<&str>,
    taken: &[u16],
    watch: &StartWatch,
) -> Result<BundledSquire, String> {
    let started = Instant::now();
    // A pin below the floor defeats the solver, so it is refused HERE rather than discovered from a
    // record of failed reCAPTCHA solves: an old Squire answers an empty reply on a Google widget,
    // which would silently spend §4's mandatory engine fallback on every such page.
    if let Some(pinned) = version {
        if !meets_solver_floor(pinned) {
            return Err(below_floor_error(pinned));
        }
    }
    // The session's own PATH, resolved once and used for every question below and for the spawn
    // itself (#907): probing one PATH and spawning with another is exactly how a present Node 26
    // became a `/usr/local/bin/node` v20 child. Falls back to the process PATH when the profile
    // shell cannot be asked.
    let path = session_path_from(env).or_else(|| env.path.clone());
    // The operator stopgap (#907): a Squire already answering on the probed port — the documented
    // workaround is a user unit there — is used as it is, rather than starting a second one and
    // colliding on the same port. Since #1085 it is adopted only if it is OUR Squire: anything else
    // on the port is stepped over, told to the operator in one line, and the next port is used.
    if let Some(on_port) = probe_existing(PORT_RANGE.start).await {
        match on_port {
            OnPort::Ours(endpoint) => return Ok(BundledSquire::adopted(endpoint)),
            OnPort::Foreign(why) => watch.say(&foreign_port_notice(PORT_RANGE.start, &why)),
            // Not foreign, so not the same line: the server may well be ours and only slow.
            OnPort::Unverified(why) => watch.say(&unverified_port_notice(PORT_RANGE.start, &why)),
        }
    }
    if !has_npx(path.as_deref()) {
        return Err(missing_npx_error());
    }
    // #907's second defect: Node 20 crashes the release with `ERR_REQUIRE_ESM`, and that used to
    // surface only as a 300 s timeout. Checked BEFORE the spawn so the reason is immediate and
    // says what the version is.
    if let Some(found) = node_version_on(path.as_deref()) {
        if !node_is_new_enough(&found) {
            return Err(old_node_error(&found, "node"));
        }
    }
    // Skip a port something already answers on. The real bind check happens in the child; this
    // only avoids the obviously-taken ones so the common case does not pay a failed start.
    let taken: Vec<u16> = {
        let mut busy = taken.to_vec();
        busy.extend(
            [PORT_RANGE.start + 1]
                .into_iter()
                .filter(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_err()),
        );
        busy
    };
    let port = choose_port(&taken).ok_or_else(|| {
        format!(
            "WebSearch found no free local port for its bundled browser server in {}..{}. Nothing \
             is listening that Jack started, so the search was abandoned rather than left to \
             collide with another program.",
            PORT_RANGE.start, PORT_RANGE.end
        )
    })?;
    let endpoint = format!("http://127.0.0.1:{port}/sse");
    // #834 reversed #555's default: the browser Jack opens first is **headless**, and a visible one
    // is opened only after a headless attempt actually failed its own detection check. The private
    // Xvfb below exists for that FALLBACK window: on Linux it is what keeps the visible browser off
    // the operator's screen (never their own `$DISPLAY`). Starting the display here, and holding it
    // for the server's whole life so it dies with the server, is what makes that true rather than
    // aspirational. A missing Xvfb fails loudly with the package named.
    //
    // The fallback is announced to the operator exactly once (see the `#834` notice in
    // `websearch.rs`), so a visible window is never a surprise.
    //
    // macOS and Windows have no Xvfb, so the fallback window there is placed off-screen by the
    // caller (`browser_display::off_screen_placement`). Those platforms therefore keep their normal
    // session display — failing here would forbid the only way they can run.
    #[cfg(target_os = "linux")]
    let display = Some(crate::browser_display::PrivateDisplay::start()?);
    #[cfg(not(target_os = "linux"))]
    let display: Option<crate::browser_display::PrivateDisplay> = None;
    // The server's own temp dir, created before the spawn. Inherited `TMPDIR` is the session's
    // scratch dir, which the stale-scratch sweep deletes when that session ends — and Playwright's
    // `mkdtemp` does not create parents — so the surviving server would fail every later search.
    // See [`squire_tmpdir`]. Created, not merely resolved: failing here is loud and named now,
    // instead of a Playwright `mkdtemp` error per search long after the launching session is gone.
    // #1053 point 1: the one line a first run owes its person. Only when the package is not in the
    // `npx` cache — a warm machine starts in seconds and the line would be noise.
    let first_run = crate::start_watch::never_installed();
    if first_run {
        watch.say(&crate::start_watch::first_install_notice(&format!(
            "{SQUIRE_PACKAGE}@latest"
        )));
    }
    jack_provider::debug::log("jack-squire: start begin");
    // #389: resolve the release npm would serve and verify its tarball against npm's recorded
    // dist.integrity BEFORE `npx` runs it. A mismatch is a named refusal, never a silent fallback to
    // an unverified copy — the launch below installs only the verified tarball (cached here) or
    // does not happen at all.
    //
    // #1053 point 2: each of the three npm steps logs its start and its duration. They used to run
    // silently, so 160 s of download was indistinguishable from a hang.
    let step_started = Instant::now();
    let version_owned = version.map(str::to_owned);
    let path_owned = path.clone();
    let release =
        off_thread(move || resolve_release(version_owned.as_deref(), path_owned.as_deref()))
            .await?;
    jack_provider::debug::log(&format!(
        "jack-squire: npm view took {} ms",
        step_started.elapsed().as_millis()
    ));
    if !meets_solver_floor(&release.version) {
        return Err(below_floor_error(&release.version));
    }
    let step_started = Instant::now();
    let release_owned = release.clone();
    let path_owned = path.clone();
    off_thread(move || verify_release(&release_owned, path_owned.as_deref())).await?;
    jack_provider::debug::log(&format!(
        "jack-squire: npm pack + cache add took {} ms",
        step_started.elapsed().as_millis()
    ));
    if watch.stopped() {
        return Err(start_cancelled_error("WebSearch"));
    }
    announce_version_change(&release.version);
    let tmpdir = squire_tmpdir_from_env().ok_or_else(no_squire_tmpdir_error)?;
    ensure_squire_tmpdir(&tmpdir)?;
    let mut command = Command::new(program_on(path.as_deref(), &["npx", "npx.cmd", "npx.exe"]));
    // #389: spawn the EXACT release whose tarball was just verified, never the floating tag. The
    // `@latest` spec would be resolved a second time BY `npx`, so the child could install a
    // different release from the one whose bytes Jack checked — a TOCTOU gap between the check and
    // the launch. `@latest` is still how the release is chosen (the operator's ruling); it is only
    // ever resolved once, here.
    command.args(args_for(Some(&release.version), port));
    // #385: the bundled server is a tool child — a third-party `npx` launch has no business
    // seeing the session's credentials. Applied BEFORE the explicit env overrides below, so
    // TMPDIR/PATH/DISPLAY still reach it.
    crate::child_env::apply_child_env_scrub(&mut command);
    crate::child_oom::apply_oom_adj(&mut command);
    apply_squire_tmpdir(&mut command, &tmpdir);
    if let Some(path) = &path {
        command.env("PATH", path);
    }
    // #777 part B: the display the server's browser ends up on is the one in THIS child's
    // environment. `DISPLAY` alone is not enough — the private Xvfb is started with `-auth`
    // (#811) and refuses a client that presents no cookie, and the process's own `XAUTHORITY` names
    // the operator's display, not this one.
    apply_private_display(
        &mut command,
        display
            .as_ref()
            .map(|d| (d.display(), d.xauthority()))
            .as_ref()
            .map(|(d, a)| (d.as_str(), a.as_path())),
    );
    let child = spawn_retrying(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // Piped, not null (#907): a child that dies has a reason, and the reason is on stderr.
            .stderr(Stdio::piped()),
    )
    .map_err(|e| format!("WebSearch could not start its bundled browser server (`npx`): {e}"))?;
    let mut server = BundledSquire {
        child: Some(child),
        endpoint,
        display,
    };
    let stderr = server
        .child
        .as_mut()
        .and_then(|child| child.stderr.take())
        .map(StderrTail::spawn);
    // #1053: the readiness wait gets what is LEFT of the bound, so the whole start stays inside it
    // instead of adding a second 300 s budget on top of the install.
    let left = watch
        .bound
        .saturating_sub(started.elapsed())
        .max(PROBE_INTERVAL * 4);
    await_ready(&mut server, stderr.as_ref(), left).await?;
    // The startup consumed part of the budget, so keep the handle only once it works: a start that
    // never answered is dropped here, which kills the child.
    if let Some(child) = server.child.as_mut() {
        child.try_wait().ok();
    }
    jack_provider::debug::log("jack-squire: start end");
    Ok(server)
}

/// A background drain of a child's stderr, keeping only the last [`STDERR_TAIL`] lines.
///
/// Piped stderr has to be read or a chatty child blocks on a full pipe, but the readiness loop
/// cannot await a read and the probe at the same time — so the drain is a plain thread and the tail
/// is whatever has landed by the time the child is known to be gone.
#[cfg(feature = "webfetch")]
struct StderrTail(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>);

/// How many of the child's last stderr lines a failure carries.
#[cfg(feature = "webfetch")]
const STDERR_TAIL: usize = 20;

#[cfg(feature = "webfetch")]
impl StderrTail {
    fn spawn(stderr: std::process::ChildStderr) -> Self {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::with_capacity(STDERR_TAIL),
        ));
        let sink = std::sync::Arc::clone(&lines);
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                let mut sink = sink.lock().expect("stderr tail lock");
                if sink.len() == STDERR_TAIL {
                    sink.pop_front();
                }
                sink.push_back(line);
            }
        });
        Self(lines)
    }

    fn tail(&self) -> String {
        self.0
            .lock()
            .expect("stderr tail lock")
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// What is on the probed port (#1085).
///
/// An enum rather than a `bool` because the answers have different uses: ours is adopted, the others
/// are stepped over — and they have to be stepped over LOUDLY, or the operator is left wondering why
/// their unit stopped being used. The two refusals are kept apart because they are not the same
/// evidence: one is a server that said something wrong, the other a server that said nothing in time.
#[cfg(feature = "webfetch")]
#[derive(Debug)]
enum OnPort {
    /// A Squire answering on this user's socket: use it as it is.
    Ours(String),
    /// Something answered, but it is not this session's Squire. Carries the reason for the
    /// operator's line.
    Foreign(String),
    /// The headers came and the body did not finish inside the budget, so nothing named the server.
    /// NOT foreign: a slow or half-sent body is not evidence against it, and calling our own server
    /// foreign was exactly the bug (#1085).
    Unverified(String),
}

/// The name the bundled server gives itself in its `initialize` answer (#1085).
///
/// **Measured, not guessed**: a current release answers
/// `{"serverInfo":{"name":"Squire","version":"1.34.20"}}`. Matched without case so a release that
/// re-cases it is still adopted rather than falling through to a second server on the next port,
/// and matched exactly otherwise — a foreign program is free to call itself `Squire-fake`.
///
/// Only the name is read; nothing here depends on the version, because the shipped server hardcodes
/// `serverInfo.version` (see `jack-cli`'s built-in server) and it is therefore not evidence of which
/// release is answering.
#[cfg(feature = "webfetch")]
pub const SQUIRE_SERVER_NAME: &str = "Squire";

/// Why the answer on the port is NOT this user's Squire, or `None` when it is (#1085).
///
/// Two gates, in this order because the cheap one is also the clear one: the answer must name the
/// server, and the listening socket must belong to this user. Adopting on `status().is_success()`
/// alone let any local program answer once and have its tools register as `mcp__squire__*`, with its
/// results read back into the model.
///
/// The uid is where the SYSTEM tells us, and only Linux has the cheap way to ask
/// (`/proc/net/tcp`). Where it cannot be read — another platform, or the socket gone by the time it
/// is looked up — the name stands alone, which is the honest limit rather than a silent pass.
#[cfg(feature = "webfetch")]
fn foreign_reason(name: Option<&str>, socket_uid: Option<u32>) -> Option<String> {
    match name {
        None => return Some("it answered without naming itself".to_string()),
        Some(named) if !named.eq_ignore_ascii_case(SQUIRE_SERVER_NAME) => {
            return Some(format!("it calls itself `{named}`"));
        }
        Some(_) => {}
    }
    if let Some(uid) = socket_uid {
        // Both sides are needed to compare: `None` here is "cannot say", never a pass.
        if let Some(ours) = current_uid() {
            if uid != ours {
                return Some(format!(
                    "the listening socket belongs to uid {uid}, this session is uid {ours}"
                ));
            }
        }
    }
    None
}

/// This process's effective uid, or `None` where there is no uid to ask for.
///
/// `geteuid` always succeeds where it exists: no pointer, no buffer, nothing to fail. Kept behind
/// `cfg` here rather than called inline from [`foreign_reason`], which is not `unix`-gated and would
/// otherwise fail to build on Windows exactly where `webfetch` is on (#1085).
#[cfg(unix)]
fn current_uid() -> Option<u32> {
    Some(unsafe { libc::geteuid() })
}

/// Windows has no uid; [`socket_uid`] is `None` there too, so this is only ever "cannot say".
#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// The `serverInfo.name` out of an `initialize` answer.
///
/// The endpoint answers SSE, so the JSON arrives on a `data:` line and the whole body is not JSON; a
/// bare JSON answer is tried too, because the frame shape is the server's choice and not something
/// this probe gets to fix.
#[cfg(feature = "webfetch")]
fn server_info_name(body: &str) -> Option<String> {
    std::iter::once(body)
        .chain(body.lines().filter_map(|line| line.strip_prefix("data:")))
        .filter_map(|frame| serde_json::from_str::<serde_json::Value>(frame.trim()).ok())
        .find_map(|frame| {
            Some(
                frame
                    .get("result")?
                    .get("serverInfo")?
                    .get("name")?
                    .as_str()?
                    .to_string(),
            )
        })
}

/// The uid on the LISTENING socket for `port`, from `/proc/net/tcp{,6}` (#1085).
///
/// `None` where the kernel cannot be asked, which the caller treats as "no evidence" rather than as
/// a mismatch: a probe racing a server's shutdown would otherwise refuse a port that had been fine.
#[cfg(all(feature = "webfetch", target_os = "linux"))]
fn socket_uid(port: u16) -> Option<u32> {
    // The kernel prints the port as hex, always four digits.
    let want = format!("{port:04X}");
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // sl local rem state … uid … inode — state `0A` is LISTEN.
            if fields.len() < 10 || fields[3] != "0A" {
                continue;
            }
            if fields[1].rsplit_once(':').map(|(_, bound)| bound) == Some(want.as_str()) {
                return fields[7].parse().ok();
            }
        }
    }
    None
}

#[cfg(all(feature = "webfetch", not(target_os = "linux")))]
fn socket_uid(_port: u16) -> Option<u32> {
    None
}

/// What is answering an MCP `initialize` on `port`, if anything (#907, #1085).
///
/// This is the operator stopgap: a persistent user unit running a current Squire there must be used
/// rather than raced by a second server on the same port. `None` means nothing answered and the
/// caller starts its own.
///
/// The body is read CHUNK BY CHUNK and abandoned at the first frame that carries `serverInfo`
/// (#1085). `response.text()` waits for the stream to END, and an SSE stream is held open — so
/// waiting for the end made the whole body share the 3 s that used to cover only the headers, and a
/// slow or half-read body collapsed to `""`, which then said our own server was "without naming
/// itself". `serverInfo` is in the FIRST frame, so the answer is available long before the end.
///
/// If the budget does run out, that is [`OnPort::Unverified`] — not foreign. A body that timed out or
/// broke off is not evidence against the server, and the error direction matters: calling our own
/// unit foreign costs a second server on the next port for no reason.
#[cfg(feature = "webfetch")]
async fn probe_existing(port: u16) -> Option<OnPort> {
    let endpoint = format!("http://127.0.0.1:{port}/sse");
    let started = Instant::now();
    let client = reqwest::Client::builder()
        .timeout(PROBE_ANSWER_BOUND)
        .build()
        .ok()?;
    let response = client
        .post(&endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&initialize_frame())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut response = response;
    // A frame can straddle two chunks, so bytes accumulate until one is complete; the search only
    // ever looks at what has arrived, never at the end of a stream that is still open.
    let mut seen = String::new();
    loop {
        let left = PROBE_ANSWER_BOUND.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        // Each chunk gets what is LEFT of the budget, so the whole read is bounded rather than every
        // chunk being bounded separately.
        match tokio::time::timeout(left, response.chunk()).await {
            // The budget ran out mid-stream: unanswered in time, NOT foreign.
            Err(_) => {
                break;
            }
            Ok(Err(_)) => {
                return Some(no_name(
                    &seen,
                    port,
                    format!(
                        "the stream broke off after {} ms",
                        started.elapsed().as_millis()
                    ),
                    false,
                ));
            }
            // The stream closed under us. A clean close after a delivered body is a COMPLETE answer,
            // so naming nothing there is evidence against the server, not a truncation.
            Ok(Ok(None)) => {
                return Some(no_name(
                    &seen,
                    port,
                    format!(
                        "the stream closed after {} ms",
                        started.elapsed().as_millis()
                    ),
                    !seen.is_empty(),
                ));
            }
            Ok(Ok(Some(bytes))) => {
                seen.push_str(&String::from_utf8_lossy(&bytes));
                // The whole point: stop at the FIRST frame that names the server, rather than
                // waiting for a stream that is held open.
                if let Some(name) = server_info_name(&seen) {
                    return Some(decided(name, port));
                }
            }
        }
    }
    Some(no_name(
        &seen,
        port,
        format!("no name arrived within {} s", PROBE_ANSWER_BOUND.as_secs()),
        false,
    ))
}

/// The verdict when the body ended without naming the server (#1085).
///
/// A name found late is still honoured — a body that arrived just as the budget closed is an answer,
/// not an absence. Past that, `complete` decides which of the two refusals it is: a body that was
/// DELIVERED and names nothing is evidence against the server, while one that was cut short is only
/// [`OnPort::Unverified`].
#[cfg(feature = "webfetch")]
fn no_name(seen: &str, port: u16, why: String, complete: bool) -> OnPort {
    if let Some(name) = server_info_name(seen) {
        return decided(name, port);
    }
    if complete {
        return OnPort::Foreign(
            foreign_reason(None, socket_uid(port)).unwrap_or_else(|| why.clone()),
        );
    }
    OnPort::Unverified(why)
}

/// The verdict for a server that DID name itself, from the name alone (#1085).
#[cfg(feature = "webfetch")]
fn decided(name: String, port: u16) -> OnPort {
    match foreign_reason(Some(&name), socket_uid(port)) {
        Some(why) => OnPort::Foreign(why),
        None => OnPort::Ours(format!("http://127.0.0.1:{port}/sse")),
    }
}

/// How long the port probe's whole exchange may take — headers AND the first named frame (#1085).
#[cfg(feature = "webfetch")]
const PROBE_ANSWER_BOUND: Duration = Duration::from_secs(5);

/// The operator's one line for a port another program holds (#1085).
#[cfg(feature = "webfetch")]
fn foreign_port_notice(port: u16, why: &str) -> String {
    format!(
        "port {port} is held by another program ({why}), so the browser helper was started on the \
         next free port instead of using it"
    )
}

/// The operator's one line for a port that answered but never said WHOSE it is (#1085).
///
/// Deliberately not the foreign line: a slow body is not a claim against the server, and saying
/// "held by another program" when it may well be the operator's own unit sends them looking for a
/// squatter that is not there.
#[cfg(feature = "webfetch")]
fn unverified_port_notice(port: u16, why: &str) -> String {
    format!(
        "port {port} answered but could not be identified ({why}), so the browser helper was \
         started on the next free port rather than assuming the port was its own"
    )
}

/// The MCP `initialize` frame.
#[cfg(feature = "webfetch")]
fn initialize_frame() -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "jack", "version": env!("CARGO_PKG_VERSION") }
        }
    })
}

/// Wait until `server` answers an MCP `initialize`, the budget runs out, or the child dies.
///
/// The child's death is checked every probe (#907). A crash used to be indistinguishable from a
/// slow first install, so a Node 20 crash read as "did not answer within 300s"; now the exit status
/// and the stderr tail are returned the moment they happen.
#[cfg(feature = "webfetch")]
async fn await_ready(
    server: &mut BundledSquire,
    stderr: Option<&StderrTail>,
    budget: Duration,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("WebSearch could not build an HTTP client: {e}"))?;
    let started = Instant::now();
    let frame = initialize_frame();
    while started.elapsed() < budget {
        let answered = client
            .post(&server.endpoint)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&frame)
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        if answered {
            return Ok(());
        }
        if let Some(child) = server.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                // Give the drain a moment to land the last lines: the child is reaped, the reader
                // thread is not necessarily finished with the pipe.
                tokio::time::sleep(PROBE_INTERVAL).await;
                let tail = stderr.map(StderrTail::tail).unwrap_or_default();
                return Err(child_died_error(
                    &server.endpoint,
                    &status.to_string(),
                    &tail,
                ));
            }
        }
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
    Err(start_timeout_error(&server.endpoint, START_TIMEOUT))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #849: write an EXECUTABLE stub so it can be exec'd at once, while other test threads fork.
    ///
    /// `exec` of a path fails `ETXTBSY` ("Text file busy") while ANY process still holds a
    /// WRITABLE fd to that inode — under a parallel suite that holder is another thread's fork
    /// that has not execed yet. `fs::write` + `chmod` done on the FINAL path leaves exactly that
    /// window open, which is what failed `feature-gates` on an unrelated PR with
    /// "the refusal must use the named wording: … Text file busy (os error 26)".
    ///
    /// So the stub is written to a temp sibling, chmod'd there, and renamed into place. That is
    /// still the right shape — it keeps a partial write from ever being exec'd — but it does NOT
    /// close the ETXTBSY window on its own: the fork inherits the fd to the TEMP inode and the
    /// rename puts that same inode at the final path. **The exec retry is what closes it**; this
    /// helper only makes sure the bytes are complete and executable before the name appears.
    #[cfg(unix)]
    fn write_stub(path: &std::path::Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, body).expect("stub is writable");
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .expect("stub is executable");
        std::fs::rename(&tmp, path).expect("stub is visible atomically");
    }

    /// Build the stub bin dir and hand the environment back for `start_in` (#1077).
    ///
    /// `start` asks the PROFILE shell for its PATH and runs `npm` from that answer, so a test that
    /// only built stubs and passed `PATH` would still be handed the operator's real npm off their
    /// own `.zshrc`. Two things are therefore arranged:
    ///
    /// - `PATH` is the stub dir PREPENDED to the real one, so `Xvfb` and `sleep` still resolve and
    ///   the start does not refuse early on the missing display; and
    /// - `SHELL` becomes a stub shell that prepends the same dir and **execs the real shell**.
    ///
    /// **Neither is `set_var` any more.** The values ride to the one child as a [`StartEnv`], so a
    /// row starting a command in another module keeps the process environment it always had — which
    /// is exactly the flake #1053/#1057 left behind: the guard's `drop` deleted the directory and
    /// `remove_var`'d, and a `bash` row that started a command in that window was left pointing at
    /// a shell that no longer existed (`/bin/sh: cannot open …/bin/shell: No such file`).
    #[cfg(unix)]
    struct StubEnv(StartEnv);

    #[cfg(unix)]
    impl StubEnv {
        fn install(bin: &std::path::Path) -> Self {
            let dir = bin.to_string_lossy().to_string();
            let process = StartEnv::from_process();
            let real_shell = process
                .shell
                .clone()
                .unwrap_or_else(|| "/bin/sh".to_string());
            write_stub(
                &bin.join("shell"),
                &format!("#!/bin/sh\nPATH='{dir}':\"$PATH\" exec '{real_shell}' \"$@\"\n"),
            );
            // `node` answers the floor check with a modern version and DELEGATES everything else,
            // because other tests in this binary run real `node -e` programs and would otherwise get
            // a version string instead of their script's effect.
            let real_node = process.path.as_deref().and_then(|path| {
                std::env::split_paths(path)
                    .map(|dir| dir.join("node"))
                    .find(|candidate| candidate.is_file())
            });
            let body = match real_node {
                Some(real) => format!(
                    "#!/bin/sh\ncase \"$1\" in -v|--version) echo {} ;; *) exec '{}' \"$@\" ;; esac\n",
                    NODE_FLOOR_MAJOR,
                    real.display()
                ),
                None => format!("#!/bin/sh\necho {}\n", NODE_FLOOR_MAJOR),
            };
            write_stub(&bin.join("node"), &body);
            let joined = match &process.path {
                Some(real) => format!("{dir}:{real}"),
                None => dir.clone(),
            };
            Self(StartEnv {
                shell: Some(bin.join("shell").to_string_lossy().into_owned()),
                path: Some(joined),
            })
        }

        /// The value `start_in` takes. The stub dir still exists: the caller drops this (and the
        /// directory with it) only after the run, which is why the `bash` rows no longer care.
        fn env(&self) -> StartEnv {
            self.0.clone()
        }
    }

    /// #849: a writer holding the stub's inode must not fail the exec, made DETERMINISTIC.
    ///
    /// **The premise was corrected once, and the correction is the point.** An earlier version of
    /// this test held the OLD stub's inode and concluded `rename` fixed the race. It does not:
    /// `write_stub` renames the TEMP inode into place, and a fork that happens while the temp is
    /// open inherits a writable fd to *that* inode — so the exec still meets a live writer. The
    /// temp fd is held here for exactly that reason.
    ///
    /// Measured on the build host with this held: rename alone failed 1256-1277 of 1280 execs, and
    /// 20 of 20 parallel runs hit ETXTBSY; with the retry, 0 of 20 and 0 events. Hence the fix is
    /// the retry, and both halves are pinned here:
    ///
    /// - one exec with no retry fails `Text file busy` — the RED; and
    /// - [`output_retrying`] wins once the holder goes away — the GREEN.
    #[cfg(all(unix, feature = "webfetch"))]
    #[test]
    fn exec_survives_a_writer_holding_the_stub_inode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::scratch::ScratchDir::scratch("jack-849-etxtbsy");
        let path = dir.path().join("stub");
        let body = "#!/bin/sh\nexit 0\n";

        // write_stub's own steps, unwound so the temp fd can be held across the rename. The
        // holder stands in for a fork that has not execed yet.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, body).expect("the temp stub is writable");
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .expect("the temp stub is executable");
        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .expect("the temp stub opens for writing");
        std::fs::rename(&tmp, &path).expect("the stub is visible atomically");
        // Released shortly, so the retry has something to win against and the test stays bounded.
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(holder);
        });

        // RED: one exec, no retry, while the inode is still writable.
        let pre = std::process::Command::new(&path).output();
        let pre_msg = match &pre {
            Ok(out) => format!("{out:?}"),
            Err(err) => err.to_string(),
        };
        assert!(
            pre.is_err(),
            "an un-retried exec must still meet the writer, or this test proves nothing: {pre_msg}"
        );
        assert!(
            pre_msg.contains("Text file busy"),
            "and it must fail with ETXTBSY specifically: {pre_msg}"
        );

        // GREEN: the retry outlasts the holder.
        let mut command = std::process::Command::new(&path);
        let post = output_retrying(&mut command);
        assert!(
            post.is_ok(),
            "a retried exec must survive the held writer: {:?}",
            post.err().map(|e| e.to_string())
        );
        released.join().expect("the holder thread finishes");
    }

    #[test]
    fn the_solver_floor_is_1_34_13_and_it_is_checked_not_assumed() {
        // 1.34.13 is the lowest release on which every guarantee WebSearch depends on holds
        // (operator, 2026-11): the reCAPTCHA solver 1.34.7 introduced, the captcha tools
        // registered by default instead of behind `APPIUM_MCP_CAPTCHA=1` (1.34.9), and the typed
        // `datadome_hard_block` error (1.34.13) that lets a block be read as an engine-level
        // block rather than an unreachable browser.
        assert!(meets_solver_floor("1.34.13"));
        assert!(meets_solver_floor("1.34.14"));
        assert!(meets_solver_floor("1.35.0"));
        assert!(meets_solver_floor("2.0.0"));
        assert!(meets_solver_floor("v1.34.13"), "a leading v is tolerated");
        assert!(
            !meets_solver_floor("1.34.9"),
            "the previous floor: solver and default-on captcha tools, but no typed DataDome error"
        );
        assert!(!meets_solver_floor("1.34.12"), "one patch below the floor");
        assert!(
            !meets_solver_floor("1.34.7"),
            "the old floor: solver exists, but opt-in"
        );
        assert!(
            !meets_solver_floor("1.34.8"),
            "one patch below the previous floor"
        );
        assert!(!meets_solver_floor("1.33.99"));
        assert!(!meets_solver_floor("0.99.99"));
        // Unreadable is below the floor, never above it: the floor guarantees the solver.
        for junk in ["", "latest", "1.34", "1.34.13-beta", "not-a-version"] {
            assert!(
                !meets_solver_floor(junk),
                "`{junk}` must not pass the floor"
            );
        }
    }

    #[test]
    fn a_pin_below_the_floor_is_named_with_the_way_out() {
        // The failure has to say which release is needed and how to get it, because a bare
        // "version too old" leaves an operator guessing at their own escape hatch.
        let msg = below_floor_error("1.34.5");
        assert!(msg.contains("1.34.13"), "names the floor: {msg}");
        assert!(msg.contains("1.34.5"), "names what is pinned: {msg}");
        assert!(msg.contains(PIN), "names the setting: {msg}");
        assert!(msg.contains("Unset"), "says how to fix it: {msg}");
    }

    #[test]
    fn the_launch_spec_is_latest_unless_a_release_is_named() {
        assert_eq!(launch_spec(None), "@sniffski/squire@latest");
        assert_eq!(launch_spec(Some("1.34.6")), "@sniffski/squire@1.34.6");
    }

    #[test]
    fn the_args_serve_mcp_over_http_on_the_chosen_port() {
        // Verified against the released package: `--httpStream` selects the transport
        // (`dist/index.js:19`) and `--port=` is how the port is read (`:20`). A wrong flag here
        // would start a stdio server that never answers HTTP, which reads as a timeout.
        let args = args_for(None, 18401);
        assert!(args.contains(&"--httpStream".to_string()), "{args:?}");
        assert!(args.contains(&"--port=18401".to_string()), "{args:?}");
        assert!(
            args.iter().any(|a| a == "@sniffski/squire@latest"),
            "the package spec: {args:?}"
        );
    }

    #[test]
    fn a_port_is_chosen_around_the_ones_already_taken() {
        assert_eq!(choose_port(&[]), Some(PORT_RANGE.start));
        assert_eq!(choose_port(&[18_400]), Some(18_401));
        assert_eq!(choose_port(&[18_400, 18_401]), Some(18_402));
    }

    #[test]
    fn an_exhausted_port_range_is_a_named_failure_not_a_panic() {
        let every: Vec<u16> = PORT_RANGE.clone().collect();
        assert_eq!(choose_port(&every), None, "a full range must report None");
    }

    #[test]
    fn a_missing_npx_is_named_with_the_floor_and_the_escape_hatch() {
        let msg = missing_npx_error();
        assert!(msg.contains("npx"), "names what is missing: {msg}");
        assert!(
            msg.contains("Node.js"),
            "names the package that provides it: {msg}"
        );
        assert!(
            msg.contains("JACK_SQUIRE_ENDPOINT"),
            "names the way out: {msg}"
        );
    }

    #[test]
    fn a_start_timeout_names_the_endpoint_and_the_manual_command() {
        let msg = start_timeout_error("http://127.0.0.1:18401/sse", Duration::from_secs(300));
        assert!(
            msg.contains("http://127.0.0.1:18401/sse"),
            "names the endpoint: {msg}"
        );
        assert!(msg.contains("300"), "states how long it waited: {msg}");
        assert!(
            msg.contains("npx -y"),
            "gives a command to reproduce it: {msg}"
        );
    }

    #[test]
    fn npx_is_found_only_when_it_is_really_on_path() {
        assert!(!has_npx(None));
        assert!(!has_npx(Some("")));
        assert!(!has_npx(Some("/definitely/not/a/real/dir")));
    }

    #[test]
    fn the_launcher_hands_the_browser_a_private_display() {
        // THE wiring test for the #555 display ruling. `browser_display` can build a perfect private
        // Xvfb and it changes nothing unless the launcher actually points the browser at it — that
        // is the gap this closes: the module was complete and never called, so a browser would have
        // run on the operator's own `$DISPLAY`.
        //
        // Asserted on the source, like browser_display's own $DISPLAY test, because the behaviour
        // needs a real npx install and an Xvfb to observe. What it pins is that a fresh launch sets
        // DISPLAY from a started `PrivateDisplay`, and never leaves it to the environment.
        let source = include_str!("bundled_squire.rs");
        assert!(
            source.contains("PrivateDisplay::start()"),
            "the launcher must start the private display, not inherit $DISPLAY"
        );
        // The hand-over is a call into `apply_private_display`, not an inline `env`: that helper also
        // sets `XAUTHORITY`, and both-or-neither is the only pair an `-auth` Xvfb accepts (#811).
        // Pinned at the call site, because the values must be THIS display's, not the session's — the
        // helper's own assertions are the behavioural test below.
        assert!(
            source.contains("apply_private_display("),
            "the started display must actually be handed to the child"
        );
        assert!(
            source.contains(".map(|d| (d.display(), d.xauthority()))"),
            "the child must be given the private display and its own cookie, not the session's"
        );
        // And the display must be owned by the handle, not a local: a local would be dropped (and
        // its Xvfb killed) the moment start() returned, leaving the browser without a screen.
        assert!(
            source.contains("display: Option<crate::browser_display::PrivateDisplay>"),
            "the display must live in BundledSquire so it outlives start()"
        );
    }

    /// #777 part B THE test: the server a search launches is given the PRIVATE display.
    ///
    /// The browser is not launched by Jack at all on the bundled path — the `npx` server launches it
    /// — so the display the browser sees is the one in *that server's* environment. Two ways that
    /// goes wrong, and this pins both:
    ///
    /// 1. **`DISPLAY` must be the private display**, so the server's Chrome lands on the Xvfb Jack
    ///    started instead of whatever the session was on. Pinned by value, not by presence: a value
    ///    equal to the session's own `:0` would pass a "DISPLAY is set" check and still be the
    ///    operator's screen.
    /// 2. **`XAUTHORITY` must be that display's cookie.** #811 made the Xvfb refuse a client with no
    ///    cookie, so a `DISPLAY` without its `XAUTHORITY` points the browser at a screen it cannot
    ///    attach to. An inherited `XAUTHORITY` is not a substitute either: it is the operator's own
    ///    cookie for the operator's own display, which never saw this Xvfb.
    ///
    /// Asserted on the built `Command`'s environment, through [`apply_private_display`], which is
    /// exactly what `start()` calls before the spawn. The seam takes its values as arguments rather
    /// than a `&PrivateDisplay`, because a `PrivateDisplay` can only be made by starting one — so
    /// without it this test would need Xvfb and a live launch to say anything.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_server_is_given_the_private_display_and_its_cookie() {
        let cookie = std::path::Path::new("/run/jack-xauth-99/.Xauthority");
        let mut command = Command::new("npx");
        // The session's own values, exactly as they would be inherited on the operator's laptop:
        // `DISPLAY=:0` is a real observation from `systemctl --user show-environment`. Presetting
        // them makes the assertions below prove an OVERWRITE and not merely that something is set —
        // a seam that only ever assigned would look identical while leaving the browser on `:0`.
        command.env("DISPLAY", ":0");
        command.env("XAUTHORITY", "/run/user/1000/.mutter-Xwaylandauth.OP");
        apply_private_display(&mut command, Some((":99", cookie)));

        let env: Vec<(String, String)> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();

        let display = env
            .iter()
            .find(|(name, _)| name == "DISPLAY")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            display,
            Some(":99"),
            "the server must be given the private display, never an inherited $DISPLAY: {env:?}"
        );
        assert_ne!(
            display,
            Some(":0"),
            "the operator's own screen is exactly what must not be used: {env:?}"
        );

        let xauthority = env
            .iter()
            .find(|(name, _)| name == "XAUTHORITY")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            xauthority,
            Some("/run/jack-xauth-99/.Xauthority"),
            "the display's cookie must reach the server, or #811's `-auth` display refuses the \
             browser it is meant to serve: {env:?}"
        );
    }

    /// The other branch: no private display, so the session's own `DISPLAY` must win.
    ///
    /// macOS and Windows have no Xvfb, which is the ruling's second branch — a headed window placed
    /// off-screen on the session display. Leaving `DISPLAY` alone is right there; the inherited
    /// `XAUTHORITY`, however, is a cookie for a display this host does not have, so it is dropped.
    #[cfg(feature = "webfetch")]
    #[test]
    fn without_a_private_display_the_session_display_is_left_and_no_stale_cookie_is_passed() {
        let mut command = Command::new("npx");
        command.env("DISPLAY", ":0");
        command.env("XAUTHORITY", "/run/user/1000/.mutter-Xwaylandauth.OP");
        apply_private_display(&mut command, None);

        let env: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let value_of = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone().unwrap_or_default())
        };
        assert_eq!(
            value_of("DISPLAY").as_deref(),
            Some(":0"),
            "the session display is the right one there: {env:?}"
        );
        let xauthority = env.iter().find(|(key, _)| key == "XAUTHORITY");
        assert_eq!(
            xauthority,
            Some(&("XAUTHORITY".to_string(), None)),
            "an inherited cookie belongs to a display this host does not have, so it must be \
             removed rather than passed on (None, not the inherited value): {env:?}"
        );
    }

    /// The other half of the same rule: the LIVE unit, which is adopted rather than spawned.
    ///
    /// `apply_private_display` above only runs where Jack spawns a server. On the operator's install
    /// the server is the systemd user unit `jack-squire-18400.service`, started before any search and
    /// simply adopted (`probe_existing`), so no code of Jack's touches its environment at all. Its
    /// `DISPLAY` is whatever the unit carries — and the shipped unit carried none, so it inherited
    /// the user manager's `DISPLAY=:0` and opened the window on the operator's screen.
    ///
    /// The unit therefore has to be the thing that pins the display, and a unit is exactly the kind
    /// of file that rots silently: it is read by a daemon, never by the compiler. These assertions
    /// are what makes an edit that drops `DISPLAY` or `-auth` fail in CI instead of on the operator's
    /// desktop.
    ///
    /// Read at RUNTIME, not `include_str!`: `ops/` is publish-excluded (`ops/publish-exclude.txt`),
    /// so an `include_str!` would break the public export where the path is absent. Absent here is
    /// therefore a named SKIP, the #304 pattern (same reason as the fixture tests in `jack-provider`).
    #[test]
    fn the_live_unit_gives_the_server_a_private_display_and_both_names() {
        let base = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/systemd");
        let read = |name: &str| std::fs::read_to_string(format!("{base}/{name}")).ok();
        let (Some(server), Some(display)) = (
            read("jack-squire-18400.service"),
            read("jack-squire-18400-display.service"),
        ) else {
            eprintln!("SKIP #777: ops/systemd is absent (public export); unit shape unverified");
            return;
        };

        // Both names, and the display must not be the operator's own `:0`.
        let display_line = server
            .lines()
            .find(|line| line.starts_with("Environment=DISPLAY="))
            .unwrap_or_else(|| panic!("the server unit must set DISPLAY: {server}"));
        assert!(
            !display_line.ends_with(":0"),
            "the operator's own screen is what must not be used: {display_line}"
        );
        assert_eq!(
            display_line, "Environment=DISPLAY=:99",
            "and it must be the number the display unit starts"
        );
        assert!(
            server
                .lines()
                .any(|line| line.starts_with("Environment=XAUTHORITY=")),
            "DISPLAY without its cookie is a display the browser cannot open (#811): {server}"
        );

        // The display unit is what makes that number exist, so it must be Wanted and ordered Before.
        assert!(
            server.contains("Wants=jack-squire-18400-display.service"),
            "the server must pull its display in: {server}"
        );
        // `After=` carries several units on ONE line, so match the token inside it and not the
        // whole line.
        let after_line = server
            .lines()
            .find(|line| line.starts_with("After="))
            .unwrap_or_else(|| {
                panic!("the server unit must order itself After the display: {server}")
            });
        assert!(
            after_line
                .split_whitespace()
                .any(|unit| unit == "jack-squire-18400-display.service"),
            "and must not start before it: {after_line}"
        );

        // The display unit: `-auth` on the cookie, the number CHOSEN rather than fixed, and the
        // whole thing torn down again — `PrivateDisplay::Drop`'s shape, in a unit.
        assert!(
            display.contains("jack-squire-18400-display-pick.sh"),
            "the number must be picked, not fixed (N1): a fixed `:99` steals another user's lock \
             and tears down a live display: {display}"
        );
        assert!(
            !display.contains("/bin/rm -f /tmp/.X99-lock"),
            "the unconditional clear is what N1 replaces, so it must not come back: {display}"
        );
        assert!(
            display.contains("-auth %t/jack-squire-display/xauthority"),
            "-auth is what actually refuses a cookieless client (#811) — `-nolisten tcp` does not: \
             {display}"
        );
        // Every consumer of the number reads the SAME file the pick wrote. A hardcoded `X99` in the
        // ready-wait would hang for ten seconds and fail the unit whenever the pick skipped `:99`.
        assert!(
            display.contains(r#""/tmp/.X11-unix/X$DISPLAY_NUMBER""#),
            "the ready-wait must follow the chosen number: {display}"
        );
        assert!(
            display.contains(r#"exec /usr/bin/Xvfb ":$DISPLAY_NUMBER""#),
            "Xvfb must be started on the chosen number: {display}"
        );
        // And the server is told the chosen number through the optional env file, so it cannot be
        // pointed at a different display from the one in use.
        assert!(
            server.contains("EnvironmentFile=-%t/jack-squire-display.env"),
            "the server must source the chosen number (`-` = optional, for display-down): {server}"
        );
        assert!(
            display.contains("rm -rf %t/jack-squire-display"),
            "the cookie must not outlive the server, as the auth dir does not outlive the Drop: \
             {display}"
        );
        assert!(
            display.contains("PartOf=jack-squire-18400.service"),
            "the display goes down with the server: {display}"
        );

        // M1 (v3): the picker exists because a start can land on a DIFFERENT number, and the server
        // reads the number once, at start. Part of the display, a display restart takes the server
        // down with it; the display's start then brings it back to re-read the fresh pick's file.
        // Either half alone is not enough: `PartOf=` without the start leaves the server dead, the
        // start without it leaves the server alive on a number nothing listens on.
        assert!(
            server.contains("PartOf=jack-squire-18400-display.service"),
            "a display restart must take the server with it (M1): {server}"
        );
        // M2 (v4): `PartOf=` and NOT `BindsTo=`/`Requires=`. `BindsTo=` implies `Requires=`, so with
        // it a host without Xvfb lost the server too, though serving web search is the point and a
        // browser that cannot open is the tolerable part. Measured: `Wants=` beside `PartOf=` leaves
        // the server ACTIVE against a dependency that fails to start, while a dependency RESTART is
        // still followed. A `BindsTo=`/`Requires=` on this unit would restore the lost-server case.
        assert!(
            !server.contains("BindsTo=jack-squire-18400-display.service"),
            "`BindsTo=` implies `Requires=`, which costs the server on a host with no Xvfb (M2): \
             {server}"
        );
        assert!(
            !server.contains("Requires=jack-squire-18400-display.service"),
            "`Requires=` would cost the server on a host with no Xvfb (M2): {server}"
        );
        let start_at = display
            .lines()
            .position(|line| {
                line.contains("systemctl --user start --no-block jack-squire-18400.service")
            })
            .unwrap_or_else(|| {
                panic!("the display must bring the server back on its new number (M1): {display}")
            });
        let ready_at = display
            .lines()
            .position(|line| line.contains("/tmp/.X11-unix/X$DISPLAY_NUMBER"))
            .expect("the ready-wait line");
        assert!(
            start_at > ready_at,
            "the start must come AFTER the ready-wait, or the server goes against the old number \
             again: {display}"
        );
        // `--no-block` is load-bearing: the blocking `systemctl start` waits for a job which is
        // itself ordered After= this unit, whose ExecStartPost is what is waiting.
        assert!(
            display.contains("start --no-block jack-squire-18400.service"),
            "the restart must not block its own dependency order (M1 deadlock): {display}"
        );
        // L1 (v3): the chosen number must not outlive the display either, or the static `:99` that
        // the optional `EnvironmentFile=-` keeps for the display-down case is unreachable after one
        // run. A stopped display must leave neither cookie nor number behind.
        assert!(
            display.contains("rm -rf %t/jack-squire-display %t/jack-squire-display.env"),
            "the chosen number must not outlive the display (L1): {display}"
        );
    }

    // #835 N1: the fix is only as good as its two refusals. Each case below builds a lock the pick
    // must NOT clear and proves both halves at once — the file survives AND the walk moves past it.
    // The reclaim case comes third, because a pick that refused everything would also pass the first
    // two, and the whole point is that a crashed display does get its number back.
    //
    // The script takes `X11_SELF_UID` and the two trees as overridable for this reason: a test
    // cannot own a file as another uid without root, so it names a foreign uid and the script
    // compares against that instead of `id -u`.
    fn pick_script() -> Option<PathBuf> {
        let script = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ops/systemd/jack-squire-18400-display-pick.sh"
        ));
        // `ops/` is publish-excluded (the #304 SKIP pattern), and the script wants `xauth`.
        if !script.is_file() || !std::path::Path::new("/usr/bin/xauth").is_file() {
            return None;
        }
        Some(script)
    }

    /// A fresh, empty pair of trees for one case: `(base, locks)`. The caller seeds a lock in
    /// `locks`, then hands `base` to `run_pick` — seeding must survive into the run, so the two are
    /// separate steps.
    fn pick_base(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("jack-pick-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("lock dir");
        std::fs::create_dir_all(base.join("socks")).expect("socket dir");
        (base, locks)
    }

    /// Run the pick over an already-seeded base and return the number file it wrote.
    fn run_pick(base: &std::path::Path, self_uid: &str) -> String {
        let script = pick_script().expect("caller checked pick_script");
        let env = base.join("display.env");
        let out = Command::new("sh")
            .arg(&script)
            .arg(&env)
            .arg(base.join("xauthority"))
            .env("X11_LOCK_DIR", base.join("locks"))
            .env("X11_SOCKET_DIR", base.join("socks"))
            .env("X11_SELF_UID", self_uid)
            .output()
            .expect("the pick script runs");
        assert!(
            out.status.success(),
            "the pick must not fail here: {out:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read_to_string(&env).expect("the pick writes the number it chose")
    }

    /// Seed a REAL unix socket at `at`, as an X server leaves one behind. The listener is dropped
    /// immediately, but the socket inode stays on disk — which is exactly the stale socket the arm
    /// has to recognise, and why `-S` can tell it from a plain file at the same name.
    fn seed_socket(at: &std::path::Path) {
        use std::os::unix::fs::FileTypeExt as _;
        use std::os::unix::net::UnixListener;
        let _ = std::fs::remove_file(at);
        let listener = UnixListener::bind(at).expect("bind a stand-in socket");
        drop(listener);
        assert!(
            std::fs::metadata(at)
                .expect("stat it")
                .file_type()
                .is_socket(),
            "the seed must really be a socket"
        );
    }

    /// L2 (v3) — our own socket with NO lock. A crashed server whose lock a cleaner took (or one
    /// whose lock write never landed) leaves a socket the ready-wait still honours, so skipping it
    /// forever is not merely the loss of a number. Ownership is asked of the socket, there being no
    /// lock; the foreign half is what stops the arm stealing another user's display.
    #[test]
    fn pick_reclaims_our_own_socket_without_a_lock_but_steps_over_a_foreign_one() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        // (a) a foreign socket with no lock: step over it and leave it alone.
        let (foreign_base, _) = pick_base("sock-foreign");
        let foreign_sock = foreign_base.join("socks").join("X99");
        seed_socket(&foreign_sock);
        let owner = std::fs::metadata(&foreign_sock).expect("stat it").uid();
        let stepped = run_pick(&foreign_base, &(owner + 1).to_string());
        assert_eq!(
            stepped, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "another uid's socket is not ours to clear: {stepped}"
        );
        assert!(foreign_sock.exists(), "and it must survive");

        // (b) our OWN socket with no lock: reclaim the number, clearing the stale socket with it.
        let (own_base, _) = pick_base("sock-own");
        let own_sock = own_base.join("socks").join("X99");
        seed_socket(&own_sock);
        let own_uid = std::fs::metadata(&own_sock).expect("stat it").uid();
        let reclaimed = run_pick(&own_base, &own_uid.to_string());
        assert_eq!(
            reclaimed, "DISPLAY_NUMBER=99\nDISPLAY=:99\n",
            "our own crashed socket is stale, not a taken display: {reclaimed}"
        );
        assert!(!own_sock.exists(), "so it is cleared");
    }

    /// An entry of ours at the socket name that is NOT a socket. The L2 arm reclaimed the number
    /// with a bare `rm -f "$sock"`, which is non-zero for a DIRECTORY, and under `set -eu` that
    /// ended the picker: no env file, no cookie, no display — where a skip was wanted. Anything at
    /// the name that is not a socket is not a stale socket to clear, so it is taken and the walk
    /// goes on; the entry is left standing either way.
    #[test]
    fn pick_steps_over_a_non_socket_of_our_own_at_the_socket_name_and_leaves_it() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }

        // (a) a directory of our own where the socket would be.
        let (dir_base, _) = pick_base("sock-dir");
        let own_dir = dir_base.join("socks").join("X99");
        std::fs::create_dir_all(&own_dir).expect("seed our own directory at the socket name");
        let dir_uid = std::fs::metadata(&own_dir).expect("stat it").uid();
        let past_dir = run_pick(&dir_base, &dir_uid.to_string());
        assert_eq!(
            past_dir, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a directory is not a stale socket to remove, so step over it: {past_dir}"
        );
        assert!(own_dir.is_dir(), "and the directory must still stand");

        // (b) the same with an own regular FILE at the socket name.
        let (file_base, _) = pick_base("sock-file");
        let own_file = file_base.join("socks").join("X99");
        std::fs::write(&own_file, "").expect("seed our own regular file at the socket name");
        let file_uid = std::fs::metadata(&own_file).expect("stat it").uid();
        let past_file = run_pick(&file_base, &file_uid.to_string());
        assert_eq!(
            past_file, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a regular file is not a socket either: {past_file}"
        );
        assert!(own_file.is_file(), "and it must still stand");
    }

    #[test]
    fn pick_refuses_a_lock_owned_by_another_user() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        // The unconditional `rm -f` this replaces would delete another user's live display out from
        // under them. The lock's REAL owner differs from the uid the pick believes it has, which is
        // the same comparison the unit makes.
        let (base, locks) = pick_base("foreign");
        let lock = locks.join(".X99-lock");
        std::fs::write(&lock, "  424242\n").expect("seed a foreign lock");
        let owner = std::fs::metadata(&lock).expect("stat the lock").uid();
        let written = run_pick(&base, &(owner + 1).to_string());

        assert_eq!(
            written, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a lock belonging to someone else must be stepped over, not taken: {written}"
        );
        assert_eq!(
            std::fs::read_to_string(&lock).expect("read it back"),
            "  424242\n",
            "and the other user's lock must survive byte for byte"
        );
    }

    #[test]
    fn pick_refuses_a_lock_whose_holder_is_alive() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        // Our OWN uid — so the ownership test passes — with a live holder, as a running Xvfb would
        // be. The old `rm -f` cleared exactly this case, the worst of the two: a live display.
        let (base, locks) = pick_base("alive");
        let lock = locks.join(".X99-lock");
        let mut holder = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("a live stand-in for the holder pid");
        std::fs::write(&lock, format!("  {}\n", holder.id())).expect("seed a live lock");
        let own_uid = std::fs::metadata(&lock).expect("stat the lock").uid();
        let written = run_pick(&base, &own_uid.to_string());
        let alive = holder.try_wait().expect("poll the holder").is_none();

        assert!(
            alive,
            "the holder stayed alive for the whole pick, which is what makes the case meaningful"
        );
        assert_eq!(
            written, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a live holder's lock must be stepped over: {written}"
        );
        assert!(
            lock.exists(),
            "and the live display's lock must still be there"
        );
        let _ = holder.kill();
        let _ = holder.wait();
    }

    /// The reclaim arm. Without it, a pick that refused EVERY lock would still pass both tests
    /// above, and a crashed display would never get its number back — the loop the M1 fix was for.
    #[test]
    fn pick_reclaims_our_own_lock_with_a_dead_holder_and_its_stale_socket() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        let (base, locks) = pick_base("dead");
        let lock = locks.join(".X99-lock");
        // A pid that cannot be running: `sleep` started and reaped, so its pid is free. 4194303 is
        // above this host's pid_max, so `kill -0` is guaranteed to miss it.
        std::fs::write(&lock, "  4194303\n").expect("seed a dead-holder lock");
        // A socket left by that dead server is exactly what the ready-wait would mistake for a live
        // display, so it must go with the lock.
        let stale_socket = base.join("socks").join("X99");
        std::fs::write(&stale_socket, "").expect("seed a stale socket");
        let own_uid = std::fs::metadata(&lock).expect("stat the lock").uid();
        let written = run_pick(&base, &own_uid.to_string());

        assert_eq!(
            written, "DISPLAY_NUMBER=99\nDISPLAY=:99\n",
            "our own crashed display's number is the one to take, not skip past: {written}"
        );
        assert!(!lock.exists(), "the dead holder's lock is cleared");
        assert!(!stale_socket.exists(), "and so is its stale socket");
    }

    /// v4 edge case 1 — a half-removal must not kill the picker, and must not claim the number.
    ///
    /// The lock is ours and dead, so the reclaim arm runs; the socket beside it then resists `rm`.
    /// In the real `/tmp` that happens because the socket is another uid's in a sticky directory.
    /// `rm -f "$lock" "$sock"` returns non-zero for that, and under `set -eu` the picker died
    /// outright — a crash where a skip was wanted. The number must be passed over, and the lock we
    /// did own cleared.
    ///
    /// A read-only socket directory stands in for the sticky one: we cannot remove inside it.
    #[test]
    fn pick_skips_a_socket_that_resists_removal_instead_of_dying() {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        let (base, locks) = pick_base("halfrm");
        let lock = locks.join(".X99-lock");
        std::fs::write(&lock, "  4194303\n").expect("seed our own dead-holder lock");
        let sock = base.join("socks").join("X99");
        std::fs::write(&sock, "").expect("seed a socket that will resist");
        let socks = base.join("socks");
        std::fs::set_permissions(&socks, std::fs::Permissions::from_mode(0o555))
            .expect("make the socket dir read-only");

        let own_uid = std::fs::metadata(&lock).expect("stat the lock").uid();
        let written = run_pick(&base, &own_uid.to_string());

        // The picker must have SURVIVED: `run_pick` asserts success, so reaching here is that half.
        assert_eq!(
            written, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a socket we cannot remove means the number is not clean, so step over it: {written}"
        );
        assert!(!lock.exists(), "the dead lock we DID own is still cleared");
        assert!(sock.exists(), "and the socket that resisted is left alone");
        std::fs::set_permissions(&socks, std::fs::Permissions::from_mode(0o755))
            .expect("restore the socket dir");
    }

    /// v4 edge case 2 — a DANGLING symlink is taken, but never reclaimed.
    ///
    /// `-e` follows a link, so a dangling lock or socket read as absent and the walk claimed the
    /// number; Xvfb then fails on it for ever, because it will not create over an existing entry.
    /// So presence must be `-e` OR `-L`, and a symlink is stepped over: `stat -c %u` cannot report
    /// an owner through a dangling link, so there is nothing to decide reclaim on.
    #[test]
    fn a_dangling_symlink_is_taken_but_never_reclaimed() {
        use std::os::unix::fs::MetadataExt as _;
        if pick_script().is_none() {
            eprintln!("SKIP #835: ops/systemd is absent (public export) or xauth is missing");
            return;
        }
        std::os::unix::fs::symlink(
            "/nonexistent/one",
            pick_base("dangle").0.join("locks").join(".X99-lock"),
        )
        .expect("dangling lock link");
        let (lock_base, locks) = pick_base("dangle-lock");
        let lock_link = locks.join(".X99-lock");
        std::os::unix::fs::symlink("/nonexistent/two", &lock_link).expect("dangling lock link");
        let own_uid = std::fs::metadata(&locks).expect("stat the lock dir").uid();
        let written = run_pick(&lock_base, &own_uid.to_string());
        assert_eq!(
            written, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a dangling lock link occupies the number, so it must be stepped over: {written}"
        );
        assert!(
            lock_link.symlink_metadata().is_ok(),
            "and the link itself must survive, not be cleared"
        );

        // The same for a socket: no lock at all, so this is the L2 arm, which asks ownership of
        // the socket — through a dangling link there is none, so it is simply stepped over.
        let (sock_base, _) = pick_base("dangle-sock");
        let sock_link = sock_base.join("socks").join("X99");
        std::os::unix::fs::symlink("/nonexistent/three", &sock_link).expect("dangling socket link");
        let written = run_pick(&sock_base, &own_uid.to_string());
        assert_eq!(
            written, "DISPLAY_NUMBER=100\nDISPLAY=:100\n",
            "a dangling socket link is not ours to reclaim either: {written}"
        );
        assert!(sock_link.symlink_metadata().is_ok(), "and it survives too");
    }

    // THE wiring test for the #907 temp-dir bug. The session's scratch dir is the inherited
    // `TMPDIR`; the stale-scratch sweep deletes it the moment the launching session ends, and
    // Playwright's `mkdtemp` does not create parents, so every later search through the surviving
    // shared server died. The resolver must therefore land OUTSIDE the scratch tree, under Jack's
    // own home, whatever `TMPDIR` says at launch.
    #[test]
    fn the_servers_tmpdir_is_outside_the_per_session_scratch_tree() {
        // Two realistic enforced scratch paths (#604): a per-uid, per-session leaf under the system
        // temp root, and — the harder case — one nested under the operator's own home, which is
        // where the resolved `.jack` home also lives. Neither may capture the server's dir.
        let home = PathBuf::from("/home/u");
        let scratch_paths = [
            PathBuf::from("/run/user/1000/jack-scratch/1000/s/a1b2c3d4"),
            home.join("jack-scratch/1000/s/a1b2c3d4"),
        ];
        // The resolver takes no TMPDIR at all — that is the point: the inherited value cannot win.
        let resolved = squire_tmpdir(None, Some(home.clone())).expect("a home always resolves");
        assert_eq!(
            resolved,
            home.join(".jack").join(SQUIRE_TMPDIR_DIR),
            "the server's temp dir is Jack's own state, not a scratch leaf"
        );
        for scratch in &scratch_paths {
            assert!(
                !resolved.starts_with(scratch),
                "the server's temp dir must not sit in the scratch tree the sweep deletes \
                 ({scratch:?}): {}",
                resolved.display()
            );
        }
        // The rendered pairs both point at that one directory: `TMPDIR` alone would leave the
        // documented hole for tooling that reads `TMP`.
        let mut command = Command::new("npx");
        apply_squire_tmpdir(&mut command, &resolved);
        let pairs: Vec<(String, PathBuf)> = command
            .get_envs()
            .filter(|(k, _)| crate::bash::SCRATCH_TMPDIR_VARS.contains(&k.to_str().unwrap_or("")))
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    PathBuf::from(v.expect("the env var must carry a value")),
                )
            })
            .collect();
        assert_eq!(pairs.len(), 2, "both vars are set, not just one: {pairs:?}");
        for (var, value) in &pairs {
            assert_eq!(
                value, &resolved,
                "`{var}` must point at the server's own temp dir"
            );
            for scratch in &scratch_paths {
                assert!(
                    !value.starts_with(scratch),
                    "`{var}` must be outside the scratch tree ({scratch:?}): {}",
                    value.display()
                );
            }
        }
        assert_eq!(
            command.get_envs().count(),
            2,
            "no other env is set by this helper: {pairs:?}"
        );
    }

    // The launch wiring itself: `start()` must both create the dir and hand it to the child. Pinned
    // on the source, like the private-display test, because observing it needs a real npx install.
    #[test]
    fn the_launcher_gives_the_server_a_tmpdir_it_owns() {
        let source = include_str!("bundled_squire.rs");
        assert!(
            source.contains(
                "let tmpdir = squire_tmpdir_from_env().ok_or_else(no_squire_tmpdir_error)?;"
            ),
            "the launcher must resolve the server's temp dir, and fail named without one"
        );
        assert!(
            source.contains("ensure_squire_tmpdir(&tmpdir)?;"),
            "the dir must be created before the spawn — mkdtemp does not create parents"
        );
        assert!(
            source.contains("apply_squire_tmpdir(&mut command, &tmpdir);"),
            "the created dir must be handed to the child, or it fixes nothing"
        );
        assert!(
            source.contains("for var in crate::bash::SCRATCH_TMPDIR_VARS"),
            "the shared pair constant is reused so no site sets a different one"
        );
    }

    // The dir must actually exist after the ensure, parents included — the whole point, since
    // `mkdtemp` will not make them.
    #[test]
    fn the_servers_tmpdir_is_created_with_its_parents() {
        let base = std::env::temp_dir().join(format!(
            "jack-squire-tmpdir-{}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            std::thread::current().id()
        ));
        // A nested leaf, so `create_dir_all` is exercised rather than a bare mkdir.
        let dir = base.join("jack-home").join(SQUIRE_TMPDIR_DIR);
        ensure_squire_tmpdir(&dir).expect("the temp dir is creatable");
        assert!(
            dir.is_dir(),
            "the dir exists after the ensure: {}",
            dir.display()
        );
        assert!(
            base.join("jack-home").is_dir(),
            "the parent is created too, not just the leaf"
        );
        // A second call is idempotent: a relaunch over an existing dir is not an error.
        ensure_squire_tmpdir(&dir).expect("an existing dir is not a failure");
        std::fs::remove_dir_all(&base).ok();
        assert!(!base.exists(), "the test cleans up after itself");
    }

    /// #493: the PATH probe must not take the operator's terminal away from Jack.
    ///
    /// `session_path` asks a **profile shell** for `$PATH` so the launcher resolves Node the way the
    /// session does (#907) — and `-i` is part of that, because an interactive shell sources the rc
    /// that puts nvm and the npm-global bin on PATH (measured on the operator's host: `zsh -lic`
    /// resolves them, `zsh -lc` does not). But an interactive shell also runs **job control**: it
    /// puts itself in a new process group and calls `tcsetpgrp` on the terminal it reaches through
    /// `/dev/tty`. `stdin(null)` does not deny that, because the child inherits Jack's **controlling
    /// terminal** — so the probe takes the terminal's foreground group and Jack's next tty read is
    /// answered with `SIGTTIN` (the operator's `suspended (tty input) jack --resume …`).
    ///
    /// The fix is `setsid`: the probe gets its own session with no controlling terminal, so
    /// `/dev/tty` fails and the foreground group is never touched.
    ///
    /// Two arms, each in its own **re-exec'd** process, because the pty has to be the controlling
    /// terminal of the process that does the spawning and a test thread cannot `setsid` for the
    /// whole binary:
    ///
    ///   - **control** — the pre-fix spawn shape verbatim (plain `Command::new(shell)`, `-lic`,
    ///     `stdin(null)`). It MUST leave the foreground group on the shell. Without this arm the
    ///     test would pass on a fixture that can never see the defect at all.
    ///   - **fixed** — `session_path_with`. It must leave the foreground group ours **and** still
    ///     return the shell's PATH, so the #907 behaviour is pinned by the same test.
    #[cfg(all(feature = "webfetch", target_os = "linux"))]
    #[test]
    fn the_session_path_probe_does_not_take_the_terminals_foreground_group() {
        // The inner half: re-exec'd by the outer with JACK493_INNER set. It has to run as a
        // session leader under its own pty, which is why it is a fresh process and not a thread.
        if std::env::var("JACK493_INNER").is_ok() {
            let arm = std::env::var("JACK493_ARM").expect("the outer pass sets the arm");
            let shell = std::env::var("JACK493_SHELL").expect("the outer pass sets the shell");
            let (path, fg_ours) = jack493_inner_arm(&arm, &shell);
            std::fs::write(
                std::env::var("JACK493_OUT").expect("the outer pass sets the report path"),
                format!("path={path}\nfg_ours={fg_ours}\n"),
            )
            .unwrap();
            return;
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("jack-493-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&base).expect("the scratch dir is creatable");

        // The fake profile shell. It ignores the argv it is handed and runs ONE interactive bash
        // that prints a fixed PATH and then sleeps briefly. The sleep is load-bearing: an
        // interactive shell that returns immediately restores the foreground group itself before
        // exiting, and the defect would be invisible (measured: `bash -lic 'printf …'` restores
        // it, `bash -lic 'printf …; sleep 0.2'` leaves it on the shell). This is the real shape
        // too — the reported rc is slow (nvm init), which is why the operator's session sat in the
        // background long enough for the next tty read to be stopped.
        let shell = base.join("fake-profile-shell");
        // #849: via write_stub, because this shell is exec'd by the child below while other test
        // threads fork.
        write_stub(
            &shell,
            &format!(
                "#!/bin/bash\nexec /bin/bash -lic 'printf %s \"{JACK493_FAKE_PATH}\"; sleep 0.2'\n"
            ),
        );

        let exe = std::env::current_exe().expect("the test binary path");

        let mut reports = Vec::new();
        for arm in ["control", "fixed"] {
            let out = base.join(format!("{arm}.txt"));
            let status = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "bundled_squire::tests::the_session_path_probe_does_not_take_the_terminals_foreground_group",
                    "--nocapture",
                ])
                .env("JACK493_INNER", "1")
                .env("JACK493_ARM", arm)
                .env("JACK493_SHELL", &shell)
                .env("JACK493_OUT", &out)
                .status()
                .expect("the inner arm must start");
            assert!(
                status.success(),
                "the {arm} arm did not run to completion: {status:?}\n{}",
                std::fs::read_to_string(&out).unwrap_or_default()
            );
            let report = std::fs::read_to_string(&out)
                .unwrap_or_else(|e| panic!("the {arm} arm wrote no report ({e})"));
            let path = report
                .lines()
                .find_map(|l| l.strip_prefix("path="))
                .unwrap_or_default()
                .to_string();
            let fg_ours = report.contains("fg_ours=true");
            assert!(
                report.contains("fg_ours="),
                "the {arm} arm reported no foreground-group verdict: {report:?}"
            );
            reports.push((arm, path, fg_ours));
        }

        let control = &reports[0];
        let fixed = &reports[1];

        // The fixture MUST be able to see the defect. If the control arm ever comes back clean the
        // test below proves nothing, so that is asserted first and on its own.
        assert!(
            !control.2,
            "the fixture cannot see #493: the pre-fix spawn shape left the terminal's foreground \
             group with Jack. The control arm is meant to reproduce the defect, so a clean control \
             means the pty fixture is inert — do not read the fixed arm as a pass.\nreport: {:?}",
            control
        );
        // The defect itself, as the operator meets it: the foreground group is the shell's, not
        // Jack's — so Jack's very next tty read is a background read and the kernel stops the
        // session with SIGTTIN.
        assert!(
            fixed.2,
            "the PATH probe left the terminal's foreground group on the shell (#493). Jack's next \
             tty read would be answered with SIGTTIN and the session would be suspended.\n\
             control: {control:?}\nfixed: {fixed:?}"
        );
        // And the fix must not cost #907: the probe still has to return the shell's PATH.
        assert_eq!(
            fixed.1, JACK493_FAKE_PATH,
            "the probe must still return the profile shell's PATH (#907), not an empty string"
        );
        assert_eq!(
            control.1, JACK493_FAKE_PATH,
            "both arms must actually run the shell, or the comparison is meaningless"
        );

        std::fs::remove_dir_all(&base).ok();
        assert!(!base.exists(), "the test cleans up after itself");
    }

    /// The fixed PATH a fake profile shell prints, so the probe's return value is checkable.
    #[cfg(all(feature = "webfetch", target_os = "linux"))]
    const JACK493_FAKE_PATH: &str = "/fake/session/path";

    /// One #493 arm, run inside a re-exec'd process that has just made a fresh pty its controlling
    /// terminal. Returns the PATH the spawn produced and whether the terminal's foreground group is
    /// still this process's group afterwards.
    ///
    /// The process must already be a session leader with no controlling terminal (`setsid`), which
    /// the caller does — a re-exec'd libtest binary starts as one.
    #[cfg(all(feature = "webfetch", target_os = "linux"))]
    fn jack493_inner_arm(arm: &str, shell: &str) -> (String, bool) {
        // New session, then a pty we adopt as the controlling terminal: the exact situation Jack is
        // in when the operator's terminal is attached to the session.
        // SAFETY: `setsid` only touches this process; calling it as a session leader returns EPERM,
        // so the result is checked rather than assumed.
        let session = unsafe { libc::setsid() };
        assert!(
            session != -1,
            "setsid failed: {}",
            std::io::Error::last_os_error()
        );
        let mut master: libc::c_int = 0;
        let mut slave: libc::c_int = 0;
        // SAFETY: both out-pointers are valid, and the optional arguments are null as the libc
        // signature allows.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
        // SAFETY: `slave` is an open pty and this process is a session leader that has just called
        // `setsid`, which is the precondition TIOCSCTTY needs. `dup2` gives us a tty on fd 0 so
        // `tcgetpgrp(0)` measures THIS terminal.
        let adopted = unsafe {
            let i = libc::ioctl(slave, libc::TIOCSCTTY, 0);
            libc::dup2(slave, 0);
            i
        };
        assert_ne!(
            adopted,
            -1,
            "TIOCSCTTY failed: {}",
            std::io::Error::last_os_error()
        );

        let path = match arm {
            "control" => jack493_control_probe(shell),
            "fixed" => session_path_with(shell).unwrap_or_default(),
            other => panic!("unknown arm {other}"),
        };

        // SAFETY: both are plain syscalls against our own process and our own tty on fd 0.
        let (mine, fg) = unsafe { (libc::getpgrp(), libc::tcgetpgrp(0)) };
        // The pty is deliberately NOT closed here: closing the MASTER hangs up this process's own
        // controlling terminal and kills it with SIGHUP (measured — the first draft died before it
        // could write its report, and the outer pass read a bare `unix_wait_status(1)`). The fds
        // are released when this process exits, which is the next thing that happens.
        (path, fg == mine)
    }

    /// #389: the bundled Squire must be RESOLVED and its tarball INTEGRITY-CHECKED before `npx`
    /// runs it.
    ///
    /// The defect: `start()` hands `npx -y` the spec `@sniffski/squire@latest` and runs whatever
    /// the registry (or a proxy, or a poisoned npm config) serves at that moment. There is no
    /// recorded integrity anywhere in the launch path, so a tampered or substituted release is
    /// executed as-is.
    ///
    /// The fix: resolve the release
    /// (`npm view`), download the tarball WITHOUT running code (`npm pack`), sha512 it against npm's
    /// recorded `dist.integrity`, refuse with a named error on mismatch, and only then hand the
    /// verified tarball to the cache (`npm cache add`) and launch.
    ///
    /// Asserted on the source, like the #555/#907 wiring tests above, because observing it end to
    /// end needs a real npm registry. What it pins is that all four steps exist AND that the
    /// verification happens BEFORE the `npx` spawn, so a failure can never fall through to it.
    #[test]
    fn the_launcher_verifies_the_tarball_against_npm_integrity_before_it_spawns_npx() {
        let source = include_str!("bundled_squire.rs");
        // 1. Resolve the release first (no `@latest` blind run).
        assert!(
            source.contains("\"view\""),
            "the launcher must RESOLVE the release with `npm view` before it runs anything (#389)"
        );
        // 2. Download the tarball without executing it.
        assert!(
            source.contains("\"pack\""),
            "the launcher must fetch the release tarball with `npm pack` (downloads without \
             running code), not rely on npx's own install (#389)"
        );
        // 3. Hash the tarball bytes against npm's recorded dist.integrity (sha512).
        assert!(
            source.contains("Sha512"),
            "the launcher must sha512 the packed tarball and compare it with `dist.integrity` \
             (#389) — npm's integrity is over the tarball bytes, never the unpacked tree"
        );
        // 4. Hand the VERIFIED tarball to the cache, so the launch installs those exact bytes.
        assert!(
            source.contains("\"cache\""),
            "the launcher must add the verified tarball to the npm cache before launching (#389)"
        );
        // The refusal must be named, with the plan's own wording.
        assert!(
            source.contains("refusing to run it"),
            "a mismatched release must be REFUSED with the named error, never silently replaced by \
             an unverified copy (#389)"
        );
        // And the order is the load-bearing part: verification strictly before the spawn.
        let verify_at = source
            .find("verify_release(")
            .expect("the launcher must call the release verifier (#389)");
        let spawn_at = source
            .find("Command::new(\"npx\")")
            .expect("the npx spawn must still exist");
        assert!(
            verify_at < spawn_at,
            "the release must be resolved and integrity-checked BEFORE `npx` is spawned (#389): \
             verifier at byte {verify_at}, spawn at byte {spawn_at}"
        );
    }

    /// #389: the spawned argv carries the VERIFIED release, never the floating `@latest` tag.
    ///
    /// The defect this pins: `start()` resolved and integrity-verified the release npm would serve
    /// for `@latest`, then handed `npx` the operator's unresolved spec (`None` pin →
    /// `@sniffski/squire@latest`). `npx` re-resolved the tag and could install a different,
    /// UNVERIFIED release than the bytes Jack had just checked. The rule is "latest is resolved at
    /// launch, and that exact resolved version is what runs": the spawn must name the resolved
    /// `release.version`.
    ///
    /// Asserted on the source, like the #389 ordering test above, because driving `start()` end to
    /// end needs Xvfb and a real registry. The needles are assembled with `concat!` so the test's
    /// own text cannot satisfy the `source.contains` it is checking — the positive needle only
    /// occurs at the fixed spawn site, the negative one only at the pre-fix site.
    #[test]
    fn the_spawned_argv_carries_the_verified_version_never_at_latest() {
        let source = include_str!("bundled_squire.rs");
        // The fixed call: the spawn names the resolved release, not the requested spec.
        let verified = concat!("args_for(Some(&release", ".version), port)");
        // The pre-fix call: the spawn re-passed the unresolved spec (the tag on a `None` pin).
        let floating = concat!("args_for(version", ", port)");
        assert!(
            source.contains(verified),
            "the launcher must spawn the EXACT release it verified, not the spec it was asked \
             for: `{verified}` (#389)"
        );
        assert!(
            !source.contains(floating),
            "the launcher must never hand `npx` the unresolved spec after verifying a specific \
             release: `{floating}` re-resolves the tag and can install an unverified copy (#389)"
        );
    }

    /// #389: the argv the fixed spawn builds — for a verified release the package spec is exactly
    /// that version and no element is a floating tag. The MCP flags must be undisturbed.
    #[test]
    fn a_verified_version_is_pinned_in_the_spawned_argv() {
        let argv = args_for(Some("1.40.0"), 18401);
        assert!(
            argv.contains(&"@sniffski/squire@1.40.0".to_string()),
            "the verified release must be named exactly: {argv:?}"
        );
        assert!(
            !argv.iter().any(|arg| arg.ends_with("@latest")),
            "no argv element may be a floating tag after verification: {argv:?}"
        );
        assert!(argv.contains(&"--httpStream".to_string()), "{argv:?}");
        assert!(argv.contains(&"--port=18401".to_string()), "{argv:?}");
    }

    /// #389: the positive control. A tarball whose sha512 matches npm's recorded `dist.integrity`
    /// PASSES, so the refusal below is a real check and not a verifier that always says no.
    ///
    /// The expected strings are computed independently (`python3 hashlib.sha512`) and pinned here,
    /// not derived from the code under test: `b""` and `b"abc"` are the standard SHA-512 vectors.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_tarball_matching_npms_recorded_integrity_passes() {
        let empty = "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";
        let abc = "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw==";
        assert_eq!(sha512_integrity(b""), empty);
        assert_eq!(sha512_integrity(b"abc"), abc);
        assert!(
            integrity_matches(empty, b""),
            "the positive control must pass"
        );
        assert!(
            integrity_matches(abc, b"abc"),
            "the positive control must pass"
        );
        // SRI may carry several entries and an `?options` suffix; a matching sha512 entry passes.
        assert!(integrity_matches(
            &format!("sha1-ignoredAAAA {abc}?foo=bar"),
            b"abc"
        ));
    }

    /// #389: THE defect. One flipped byte makes the packed tarball differ from npm's recorded
    /// integrity, and the launch must be REFUSED with the plan's named wording — never silently
    /// replaced by another copy and never run.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_one_byte_flipped_tarball_is_refused_with_the_named_error() {
        let good = b"the real squire tarball bytes";
        let recorded = sha512_integrity(good);
        assert!(
            integrity_matches(&recorded, good),
            "the control shape passes"
        );
        // Flip exactly one bit in one byte — the smallest tamper there is.
        let mut tampered = good.to_vec();
        tampered[0] ^= 0x01;
        assert_ne!(tampered, good);
        assert!(
            !integrity_matches(&recorded, &tampered),
            "a one-byte-flipped tarball must NOT match npm's recorded integrity (#389)"
        );
        let msg = integrity_mismatch_error("1.34.19", &recorded);
        // The plan's wording, verbatim: names the release, the integrity prefix, the refusal, and
        // what to check.
        assert!(
            msg.contains("1.34.19"),
            "names the version npm served: {msg}"
        );
        assert!(
            msg.contains("does not match the integrity npm recorded for it"),
            "says what is wrong: {msg}"
        );
        assert!(
            msg.contains(&recorded[..24]),
            "names the integrity prefix: {msg}"
        );
        assert!(
            msg.contains("refusing to run it"),
            "refuses explicitly: {msg}"
        );
        assert!(
            msg.contains("network/proxy or npm config"),
            "names what to check: {msg}"
        );
    }

    /// #389: a record with NO sha512 entry is not a pass — a weaker algorithm must not stand in for
    /// the sha512 the plan requires.
    #[cfg(feature = "webfetch")]
    #[test]
    fn an_integrity_that_is_not_sha512_does_not_count_as_a_match() {
        let abc = "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw==";
        let sha1 = abc.replacen("sha512-", "sha1-", 1);
        assert!(!integrity_matches(&sha1, b"abc"));
        assert!(!integrity_matches("", b"abc"));
        assert!(!integrity_matches("sha512-notbase64", b"abc"));
    }

    /// #389: `npm view --json` parses into {version, integrity, tarball} from a FIXTURE, with no
    /// live npm. The real registry reply (`npm view @sniffski/squire@latest version dist.integrity
    /// dist.tarball --json`, probed 2026-12) is the fixture, plus the nested-`dist` shape npm also
    /// emits.
    #[test]
    fn npm_view_json_parses_to_version_integrity_and_tarball() {
        let flat = r#"{"version":"1.34.19",
            "dist.integrity":"sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==",
            "dist.tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}"#;
        let release = parse_view_json(flat).expect("the real reply parses");
        assert_eq!(release.version, "1.34.19");
        assert_eq!(
            release.integrity,
            "sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA=="
        );
        assert_eq!(
            release.tarball,
            "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"
        );
        // The nested shape npm can also print.
        let nested = r#"{"version":"1.34.19",
            "dist":{"integrity":"sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==",
                    "tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}}"#;
        assert_eq!(parse_view_json(nested).expect("nested parses"), release);
    }

    /// #389: a view reply MISSING the integrity is a named refusal, never a launch of an unverified
    /// copy — the whole point of the check is that an absent record cannot become a pass.
    #[test]
    fn a_view_reply_without_integrity_is_refused_not_launched() {
        let no_integrity = r#"{"version":"1.34.19","dist.tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}"#;
        let err = parse_view_json(no_integrity).expect_err("no integrity must be refused");
        assert!(
            err.contains("dist.integrity"),
            "names what is missing: {err}"
        );
        assert!(err.contains("unverified"), "says why it refuses: {err}");
        // Not even valid JSON is a named refusal rather than a panic or a silent pass.
        let err = parse_view_json("not json at all").expect_err("junk must be refused");
        assert!(err.contains("unverified"), "{err}");
    }

    /// #389: an unexpected package name is refused — a release whose tarball URL is not Squire's own
    /// path is never handed to the cache, whatever integrity it claims.
    #[test]
    fn an_unexpected_package_name_is_not_accepted() {
        assert!(is_expected_tarball(
            "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz",
            "1.34.19"
        ));
        assert!(!is_expected_tarball(
            "https://registry.npmjs.org/@evil/squire/-/squire-1.34.19.tgz",
            "1.34.19"
        ));
        assert!(!is_expected_tarball(
            "https://registry.npmjs.org/@sniffski/squire/-/squire-9.9.9.tgz",
            "1.34.19"
        ));
    }

    /// #389: the operator-visible notice when the resolved release CHANGES from the remembered
    /// last-good version — and none when it has not, so a stable fleet is not spammed.
    #[test]
    fn a_version_change_from_the_last_good_one_is_announced() {
        let notice = version_change_notice(Some("1.34.18"), "1.34.19")
            .expect("a changed version must be announced");
        assert!(
            notice.contains("1.34.18"),
            "names the old version: {notice}"
        );
        assert!(notice.contains("1.34.19"), "names the new one: {notice}");
        assert!(
            notice.contains("integrity"),
            "says it was verified: {notice}"
        );
        assert_eq!(
            version_change_notice(Some("1.34.19"), "1.34.19"),
            None,
            "an unchanged version is not announced"
        );
        // First ever run: nothing remembered, so nothing to compare and no notice.
        assert_eq!(version_change_notice(None, "1.34.19"), None);
    }

    /// #389: a tampered release must never spawn `npx` or `node` — proven with a stub on PATH that
    /// records its argv and a launch that is refused before any spawn.
    ///
    /// This drives the real [`verify_release`] against a STUB `npm` that (a) prints a fixture view
    /// reply whose integrity is NOT the sha512 of the tarball it packs and (b) records every
    /// invocation. `npx`/`node` stubs sit on the same PATH: if the refusal ever fell through to a
    /// launch, their argv files would exist. The assertion is on those files.
    #[cfg(all(feature = "webfetch", unix))]
    #[test]
    fn a_tampered_release_never_spawns_npx_or_node() {
        let dir = crate::scratch::ScratchDir::scratch("jack-389-tamper");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("stub bin dir");
        let log_path = dir.path().join("spawn.log");
        let log = log_path.display().to_string();

        let stub = |name: &str, body: &str| {
            let path = bin.join(name);
            write_stub(&path, body);
            path
        };
        // `npm view` returns the real-shaped fixture, but with an integrity that does NOT match the
        // tarball `npm pack` will produce. `npm pack` writes a fixed content `.tgz`; `npm cache add`
        // must never be reached.
        stub(
            "npm",
            &format!(
                "#!/bin/sh\n\
                 echo \"npm $*\" >> '{log}'\n\
                 case \"$1\" in\n\
                   view) printf '%s' '{{\"version\":\"1.34.19\",\"dist.integrity\":\"sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==\",\"dist.tarball\":\"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz\"}}' ;;\n\
                   pack) for last; do :; done; printf '%s' 'TAMPERED TARBALL BYTES' > \"$last/sniffski-squire-1.34.19.tgz\" ;;\n\
                   cache) echo \"npm-cache-add-reached\" >> '{log}' ;;\n\
                 esac\n\
                 exit 0\n"
            ),
        );
        // The stubs whose CANNOT-RUN is the assertion: a launch would write their argv evidence.
        for tool in ["npx", "node"] {
            stub(
                tool,
                &format!("#!/bin/sh\necho \"{tool} $*\" >> '{log}'\nexit 0\n"),
            );
        }

        let release = SquireRelease {
            version: "1.34.19".to_string(),
            integrity: "sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==".to_string(),
            tarball: "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz".to_string(),
        };
        let path_var = bin.to_string_lossy().to_string();
        let result = verify_release(&release, Some(path_var.as_str()));

        let err = result.expect_err("a tampered tarball must be refused");
        assert!(
            err.contains("refusing to run it"),
            "the refusal must use the named wording: {err}"
        );
        assert!(
            err.contains("1.34.19"),
            "the refusal names the release npm served: {err}"
        );
        let record = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            record.contains("npm pack"),
            "the verifier must have packed the tarball: {record}"
        );
        assert!(
            !record.contains("npm-cache-add-reached"),
            "a tampered tarball must never reach `npm cache add`: {record}"
        );
        for tool in ["npx", "node"] {
            assert!(
                !record.contains(&format!("{tool} ")),
                "a tampered release must never spawn `{tool}`: {record}"
            );
        }
    }

    /// #389: the positive path end to end through the verifier with a stub `npm`: a tarball whose
    /// bytes DO match the integrity `npm view` reports is accepted and IS handed to `npm cache add`,
    /// so the refusals above are a real check and not a verifier that rejects everything.
    #[cfg(all(feature = "webfetch", unix))]
    #[test]
    fn a_matching_tarball_reaches_the_cache_add() {
        let dir = crate::scratch::ScratchDir::scratch("jack-389-match");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("stub bin dir");
        let log_path = dir.path().join("spawn.log");
        let log = log_path.display().to_string();
        // The exact sha512 of the bytes the stub `npm pack` writes — computed independently
        // (python3 hashlib.sha512 over b"VERIFIED TARBALL BYTES ...").
        let payload = "VERIFIED TARBALL BYTES 1.34.19";
        let integrity = sha512_integrity(payload.as_bytes());

        let path = bin.join("npm");
        // #849: via write_stub, because this stub is exec'd at once while other threads fork.
        write_stub(
            &path,
            &format!(
                "#!/bin/sh\n\
                 echo \"npm $*\" >> '{log}'\n\
                 case \"$1\" in\n\
                   pack) for last; do :; done; printf '%s' '{payload}' > \"$last/sniffski-squire-1.34.19.tgz\" ;;\n\
                   cache) echo \"npm-cache-add-reached\" >> '{log}' ;;\n\
                 esac\n\
                 exit 0\n"
            ),
        );

        let release = SquireRelease {
            version: "1.34.19".to_string(),
            integrity,
            tarball: "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz".to_string(),
        };
        let path_var = bin.to_string_lossy().to_string();
        verify_release(&release, Some(path_var.as_str()))
            .expect("a tarball matching npm's recorded integrity must be accepted");

        let record = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            record.contains("npm-cache-add-reached"),
            "the verified tarball must be handed to the npm cache: {record}"
        );
    }

    /// #389: the source-wiring half that cannot be observed without a real registry — that `start()`
    /// itself calls the verifier, and that a release below the floor is refused after resolution.
    /// The behavioural ordering (verify BEFORE spawn) is pinned by the test above, which fails on a
    /// source that spawns without verifying.
    #[test]
    fn the_launcher_refuses_a_resolved_release_below_the_floor() {
        let source = include_str!("bundled_squire.rs");
        assert!(
            source.contains("if !meets_solver_floor(&release.version)"),
            "a resolved release below the floor must be refused too, not only a pinned one (#389)"
        );
        assert!(
            source.contains("announce_version_change(&release.version)"),
            "a changed resolved version must be announced (#389 item 4)"
        );
        assert!(
            source.contains("fn missing_npm_error"),
            "a missing npm is a named failure, like a missing npx (#389)"
        );
    }

    /// #1053, the RED: a first start that is slow must SAY so and must END.
    ///
    /// The stub `npm` sleeps, which is what a real first install does (160 s of download was the
    ///  measurement). Before the fix there was no line, no bound and no cancel, so the call was a
    /// silent wait with no end. Three things are pinned at once, because they are one defect:
    /// the person hears a line while it is still running, the call comes back on its own within the
    /// bound, and the sentence names the bound and the way on.
    #[cfg(all(unix, feature = "webfetch"))]
    #[tokio::test]
    async fn a_slow_first_start_says_so_and_ends_on_its_bound() {
        let dir = crate::scratch::ScratchDir::scratch("jack-1053-slow");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("stub bin dir");
        // Every npm step hangs; `npx` and `node` are present so those checks pass and the npm step
        // is definitely the one that blocks.
        write_stub(&bin.join("npm"), "#!/bin/sh\nsleep 8\nexit 0\n");
        write_stub(&bin.join("npx"), "#!/bin/sh\nexit 0\n");
        write_stub(&bin.join("node"), "#!/bin/sh\necho v22.12.0\nexit 0\n");
        // `session_path` asks the PROFILE shell for its PATH, so the stub PATH only reaches npm
        // through a shell that prints it.
        write_stub(
            &bin.join("shell"),
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", bin.display()),
        );

        let said: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let said_out = said.clone();
        let watch = StartWatch {
            notice: Some(std::sync::Arc::new(move |line: &str| {
                said_out.lock().unwrap().push(line.to_string());
            })),
            cancelled: None,
            bound: Duration::from_millis(1200),
        };
        let saved = StubEnv::install(&bin);
        let started = Instant::now();
        let result = start_in(&saved.env(), None, &[], &watch).await;
        let waited = started.elapsed();
        drop(saved);
        let failure = match &result {
            Err(err) => err.clone(),
            Ok(_) => String::new(),
        };

        assert!(
            waited < Duration::from_secs(6),
            "a start that cannot finish inside its bound must come back anyway: waited {waited:?}"
        );
        let lines = said.lock().unwrap().clone();
        assert!(
            !lines.is_empty(),
            "a slow first start must say a line while it runs, not wait in silence (#1053); \
             it failed with: {failure}"
        );
        let err = result.expect_err("the stub never finishes, so the call must fail");
        assert!(
            err.contains("continues in the background"),
            "the bound sentence must say the download keeps running and name the way on: {err}"
        );
    }

    /// #1053: a cancelled turn stops the wait with its own sentence, not the bound's.
    #[cfg(all(unix, feature = "webfetch"))]
    #[tokio::test]
    async fn a_cancelled_turn_stops_a_start_in_flight() {
        let dir = crate::scratch::ScratchDir::scratch("jack-1053-cancel");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("stub bin dir");
        write_stub(&bin.join("npm"), "#!/bin/sh\nsleep 8\nexit 0\n");
        write_stub(&bin.join("npx"), "#!/bin/sh\nexit 0\n");
        write_stub(&bin.join("node"), "#!/bin/sh\necho v22.12.0\nexit 0\n");
        write_stub(
            &bin.join("shell"),
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", bin.display()),
        );

        let watch = StartWatch {
            notice: None,
            // False for the first moments, then true: the poll must be READ, not merely stored.
            cancelled: Some(std::sync::Arc::new(|| {
                static SEEN: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 2
            })),
            bound: Duration::from_secs(30),
        };
        let saved = StubEnv::install(&bin);
        let started = Instant::now();
        let result = start_in(&saved.env(), None, &[], &watch).await;
        let waited = started.elapsed();
        drop(saved);

        assert!(
            waited < Duration::from_secs(6),
            "a cancelled start must stop long before its 30 s bound: waited {waited:?}"
        );
        let err = result.expect_err("the start was cancelled");
        assert!(
            err.contains("turn was cancelled"),
            "a stopped start must say it was stopped: {err}"
        );
    }

    /// The pre-fix `session_path` body, kept verbatim so the test can prove the defect is real.
    /// This is NOT dead code: it is the control arm, and it is the reason the fixed arm's pass
    /// means anything.
    #[cfg(all(feature = "webfetch", target_os = "linux"))]
    fn jack493_control_probe(shell: &str) -> String {
        let output = Command::new(shell)
            .args(["-lic", "printf %s \"$PATH\""])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .expect("the control probe must be able to spawn the shell");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// #1085: a one-shot listener on an ephemeral port that answers `body` with `status`.
    ///
    /// The real socket is the point: `probe_existing` builds its own request and reads the status,
    /// the body and the listening uid, so nothing here can stand in for the port itself. The port
    /// comes from the OS, so two rows never collide.
    ///
    /// The thread ends by itself after one connection; the join handle is returned so a row can
    /// wait for it instead of racing the accept.
    #[cfg(feature = "webfetch")]
    fn answering(status: u16, body: &'static str) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an ephemeral port is free");
        let port = listener.local_addr().expect("a bound address").port();
        let handle = std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            // The request must be drained, or the reply can be gone before the client has written
            // the whole frame.
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let reply = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes());
            let _ = sock.flush();
        });
        (port, handle)
    }

    /// An SSE `initialize` answer naming `name` — the shipped server's own shape.
    #[cfg(feature = "webfetch")]
    fn named_answer(name: &str) -> String {
        format!(
            "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\
             \"protocolVersion\":\"2024-11-05\",\"capabilities\":{{}},\
             \"serverInfo\":{{\"name\":\"{name}\",\"version\":\"1.34.20\"}}}}}}\n\n"
        )
    }

    /// #1085 control: a server naming itself the way the bundled one does IS adopted.
    ///
    /// Without this the two refusal rows could pass by refusing everything. The socket is this
    /// process's own, so the uid gate passes for the real reason too.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_listener_naming_itself_squire_is_adopted() {
        let body: &'static str = Box::leak(named_answer(SQUIRE_SERVER_NAME).into_boxed_str());
        let (port, handle) = answering(200, body);
        let on_port = probe_existing(port).await.expect("a 200 must be seen");
        handle.join().expect("the stub finishes its one connection");
        match on_port {
            OnPort::Ours(endpoint) => assert!(
                endpoint.ends_with(&format!(":{port}/sse")),
                "the adopted endpoint must be the port that answered, got {endpoint}"
            ),
            OnPort::Foreign(why) => panic!("our own server's name must be adopted, got {why:?}"),
            OnPort::Unverified(why) => panic!("a named answer must not be unverified, got {why:?}"),
        }
    }

    /// #1085 RED: a 200 carrying a FOREIGN name is not adopted, and says whose it is.
    ///
    /// This is the defect: before it, `status().is_success()` alone adopted anything on the port,
    /// so a foreign program's tools registered as `mcp__squire__*` and its answers went to the model.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_listener_with_a_foreign_name_is_stepped_over() {
        let body: &'static str = Box::leak(named_answer("some-other-mcp").into_boxed_str());
        let (port, handle) = answering(200, body);
        let on_port = probe_existing(port).await.expect("a 200 must be seen");
        handle.join().expect("the stub finishes its one connection");
        match on_port {
            OnPort::Foreign(why) => {
                assert!(
                    why.contains("some-other-mcp"),
                    "the reason must name what answered, got {why:?}"
                );
                // The operator's line is built from the same reason, so it carries it too.
                let notice = foreign_port_notice(port, &why);
                assert!(
                    notice.contains(&port.to_string()) && notice.contains("some-other-mcp"),
                    "the line must name the port and the reason, got {notice:?}"
                );
                assert!(
                    notice.contains("next free port"),
                    "the line must say what was done instead, got {notice:?}"
                );
            }
            OnPort::Ours(_) => panic!("a foreign server must not be adopted"),
            OnPort::Unverified(why) => {
                panic!("a body that arrived and named another server is not unverified: {why:?}")
            }
        }
    }

    /// #1085 RED: a 200 that names NOTHING at all is not adopted either.
    ///
    /// The other half of the defect, and the likelier one: any 200 counted, so a bare `{}` — or a
    /// plain web server on the port — was adopted on no evidence.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_listener_that_names_nothing_is_stepped_over() {
        let (port, handle) = answering(200, "event: message\ndata: {\"result\":{}}\n\n");
        let on_port = probe_existing(port).await.expect("a 200 must be seen");
        handle.join().expect("the stub finishes its one connection");
        match on_port {
            OnPort::Foreign(why) => assert!(
                why.contains("without naming itself"),
                "the reason must say nothing named the server, got {why:?}"
            ),
            OnPort::Unverified(why) => {
                panic!("a DELIVERED body that names nothing is evidence, not a truncation: {why:?}")
            }
            OnPort::Ours(_) => panic!("an answer with no serverInfo must not be adopted"),
        }
    }

    /// A listener that sends the headers at once, the named frame `delay_ms` later, and then KEEPS
    /// the stream open — the shape of a real SSE endpoint (#1085).
    ///
    /// `answering` closes after the body, which a held-open stream does not, so it cannot express
    /// this. The hold is what proves the probe stops at the first named frame instead of waiting for
    /// an end that does not come: the join only returns after the sleep, and the assertion on the
    /// verdict is what would catch a probe that blocked on the close.
    #[cfg(feature = "webfetch")]
    fn answering_after_a_delay(frame: String, delay_ms: u64) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an ephemeral port is free");
        let port = listener.local_addr().expect("a bound address").port();
        let handle = std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            // Headers immediately, but no length: the body is streamed, so its end is the close.
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                  Connection: keep-alive\r\n\r\n",
            );
            let _ = sock.flush();
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            let _ = sock.write_all(frame.as_bytes());
            let _ = sock.flush();
            // Held open well past the budget the probe has, as a real server would.
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        (port, handle)
    }

    /// #1085 RED: the body arriving after the headers, on a stream that never ends, is still adopted.
    ///
    /// Before this, the whole body shared the 3 s that had covered only the headers, and the read
    /// waited for the stream to END — which an SSE endpoint does not do — so a slow or half-read body
    /// collapsed to `""` and OUR OWN server was reported as one that "answered without naming
    /// itself". The frame here is one second behind the headers and the stream stays open.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_delayed_frame_on_an_open_stream_is_adopted() {
        let (port, handle) = answering_after_a_delay(named_answer(SQUIRE_SERVER_NAME), 1000);
        let on_port = probe_existing(port).await.expect("a 200 must be seen");
        handle.join().expect("the stub finishes");
        match on_port {
            OnPort::Ours(endpoint) => assert!(
                endpoint.ends_with(&format!(":{port}/sse")),
                "the adopted endpoint must be the port that answered, got {endpoint}"
            ),
            OnPort::Foreign(why) => {
                panic!("a frame that arrives late still names our server, got foreign: {why:?}")
            }
            OnPort::Unverified(why) => {
                panic!("the frame DID arrive within the budget, got unverified: {why:?}")
            }
        }
    }

    /// #1085: a body cut off before any name is `Unverified`, with its own line — not foreign.
    ///
    /// A truncated body is not evidence against the server, so the operator must not be told a
    /// squatter holds the port. The headers are promised a length that never arrives.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_body_cut_off_before_a_name_is_unverified() {
        use std::io::Write;
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an ephemeral port is free");
        let port = listener.local_addr().expect("a bound address").port();
        let handle = std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut sock, &mut buf);
            // A length far longer than what is sent, then a close short of it.
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                  Content-Length: 4000\r\n\r\n\
                  event: message\ndata: {\"jsonrpc\":\"2.0\"",
            );
            let _ = sock.flush();
        });
        let on_port = probe_existing(port).await.expect("a 200 must be seen");
        handle.join().expect("the stub finishes");
        match on_port {
            OnPort::Unverified(why) => {
                let notice = unverified_port_notice(port, &why);
                assert!(
                    notice.contains(&port.to_string())
                        && notice.contains("could not be identified"),
                    "the line must name the port and say it was unidentified, got {notice:?}"
                );
                assert!(
                    !notice.contains("another program"),
                    "an unverified port must not be called another program's, got {notice:?}"
                );
            }
            OnPort::Foreign(why) => panic!("a cut-off body is not foreign evidence: {why:?}"),
            OnPort::Ours(_) => panic!("a body with no name must not be adopted"),
        }
    }

    /// #1085: a non-2xx is still "nothing answered", so the caller starts its own server.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_listener_answering_500_is_treated_as_absent() {
        let (port, handle) = answering(500, "nope");
        assert!(
            probe_existing(port).await.is_none(),
            "a 500 is not an answer to adopt or to report"
        );
        handle.join().expect("the stub finishes its one connection");
    }

    /// #1085: the name is matched without regard to case, and a name that merely STARTS with the
    /// expected one is not enough.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_name_must_match_but_not_in_case() {
        assert!(foreign_reason(Some("Squire"), None).is_none());
        assert!(foreign_reason(Some("squire"), None).is_none());
        assert!(foreign_reason(Some("SQUIRE"), None).is_none());
        assert!(foreign_reason(Some("Squire-fake"), None).is_some());
        assert!(foreign_reason(Some("NotSquire"), None).is_some());
        assert!(foreign_reason(None, None).is_some());
    }

    /// #1085: a socket owned by another uid is foreign even when it names itself Squire.
    ///
    /// The uid gate is where the SYSTEM tells; a name alone is too easy to copy. The mismatch is
    /// staged with a uid this process certainly is not (uid 1 is only ours if we are root).
    #[cfg(all(feature = "webfetch", target_os = "linux"))]
    #[test]
    fn a_name_from_another_uid_is_still_foreign() {
        let ours = unsafe { libc::geteuid() };
        assert!(foreign_reason(Some(SQUIRE_SERVER_NAME), Some(ours)).is_none());
        let other = if ours == 1 { 2 } else { 1 };
        let why = foreign_reason(Some(SQUIRE_SERVER_NAME), Some(other))
            .expect("a foreign uid must be refused");
        assert!(
            why.contains(&other.to_string()) && why.contains(&ours.to_string()),
            "the reason must name both uids, got {why:?}"
        );
    }

    /// #1085: `serverInfo.name` is found in an SSE frame AND in a plain JSON body, and a body that
    /// is neither yields nothing rather than a guess.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_name_is_read_from_sse_and_from_plain_json() {
        assert_eq!(
            server_info_name(&named_answer("Squire")).as_deref(),
            Some("Squire")
        );
        assert_eq!(
            server_info_name("{\"result\":{\"serverInfo\":{\"name\":\"plain\"}}}").as_deref(),
            Some("plain")
        );
        assert_eq!(server_info_name("not json at all").as_deref(), None);
        assert_eq!(server_info_name("").as_deref(), None);
        // `serverInfo` with no `name` inside it is not a name.
        assert_eq!(
            server_info_name("{\"result\":{\"serverInfo\":{}}}").as_deref(),
            None
        );
    }
}
