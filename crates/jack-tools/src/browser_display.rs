//! The browser's private display: a headed browser the user never sees (#555).
//!
//! Two rules shape this module, and both are operator rulings rather than design preferences:
//!
//! 1. **Never a visible window.** WebSearch must not put a browser on the operator's screen, even on
//!    a machine that has one. A search that steals focus mid-keystroke costs more than it returns.
//! 2. **Never headless, and never headless footprints.** The browser is a *real* headed browser
//!    behind a virtual display, because headless Chromium is a different, detectable animal: it
//!    reports `HeadlessChrome` in its user agent, exposes no plugins, and sets `navigator.webdriver`.
//!    Sites that gate on those treat a headless search as a bot and block it, which is the very
//!    thing §4's solve path exists to avoid. Spoofing the headers instead is explicitly ruled out —
//!    a lie that has to be maintained is worse than a browser that has nothing to hide.
//!
//! ## Linux: our own Xvfb, never the operator's screen
//!
//! On Linux the display is always a **private Xvfb** this module starts, on a display number it
//! picked after confirming the socket is free. It is deliberately **not** `$DISPLAY`: a developer
//! laptop has `DISPLAY=:0`, and using it would open the window on the screen the operator is
//! looking at — a silent violation of rule 1 that no test would catch, because the browser would
//! still work. The virtual display is invisible by construction, so there is nothing to hide.
//!
//! **A missing `Xvfb` is a loud failure, not a degraded mode.** There is no fallback to the
//! operator's screen and none to headless, because both are the outcomes the ruling forbids. The
//! error names the missing binary and the package that provides it, so the operator can install it
//! in one step.
//!
//! ## macOS and Windows: no Xvfb, so an off-screen headed window
//!
//! Neither platform has Xvfb, so there is no invisible display to move the browser onto. The
//! browser runs headed on the normal session — a real window, real plugins, a real user agent — and
//! [`off_screen_placement`] reports where it should be put so it never appears in front of the
//! user: positioned beyond the visible desktop and never focused. That placement is applied by the
//! caller over CDP; this module measures and decides, it does not drive the browser.

use std::path::{Path, PathBuf};

/// The Xvfb binary this module starts.
pub const XVFB_BIN: &str = "Xvfb";

/// The name of the auth file inside the private auth directory.
///
/// The path is handed to the browser as `XAUTHORITY`; a private directory is what keeps the file
/// itself off `/tmp`'s top level, so it cannot be replaced by another uid between mint and read.
const XAUTHORITY_FILE: &str = ".Xauthority";

/// The auth protocol name an Xauthority `MIT-MAGIC-COOKIE-1` entry is written for.
#[cfg(target_os = "linux")]
const AUTH_PROTOCOL: &[u8] = b"MIT-MAGIC-COOKIE-1";

/// The file `Xvfb`'s stderr is sent to, inside the private auth directory (#857).
///
/// In that directory rather than `/tmp`'s top level because it is already ours and `0700`: a leaked
/// one is removed with the display, and no other uid can write over the text a failure will quote.
#[cfg(target_os = "linux")]
const XVFB_STDERR_FILE: &str = "xvfb-stderr";

/// The env var that lets the lockout test skip (rather than fail) when `xdpyinfo` is absent (#828
/// L4). Hoisted to a constant above the test module rather than written inline in the test: the
/// self-map generator cuts a file at its `#[cfg(test)]` module, so a literal that lives only in the
/// test never reaches the shipped map and the pre-push self-map guard reds on it. `cfg(test,
/// target_os = "linux")` keeps it out of the non-test build and off non-Linux (where only the
/// private-display tests, and so this var, are compiled).
#[cfg(all(test, target_os = "linux"))]
const DISPLAY_TEST_ALLOW_SKIP_ENV: &str = "JACK_DISPLAY_TEST_ALLOW_SKIP";

/// The package that provides [`XVFB_BIN`], for the failure text.
///
/// Named per family because "install Xvfb" is not actionable on its own: a Debian operator needs
/// `apt`, a Fedora operator `dnf`, and an Arch operator `pacman`. The text names the package, not a
/// command, so it is correct on all three.
pub const XVFB_PACKAGE: &str = "xvfb";

/// The virtual screen geometry. 1920x1080 is what a normal desktop reports and what Squire's own
/// web session defaults to (`create-session.js:188`); a smaller virtual screen would itself be a
/// headless tell (`window.outerWidth` far from a real monitor's).
pub const SCREEN_WIDTH: u32 = 1920;
pub const SCREEN_HEIGHT: u32 = 1080;

/// How far off-screen the window is placed on macOS/Windows.
///
/// Negative coordinates are the portable way to ask for "not on any visible desktop": both Quartz
/// and the Windows window manager accept a position outside the desktop bounds, and the window is
/// neither shown to the user nor moved back by the compositor. The offset is larger than any
/// plausible multi-monitor span so it cannot land on a second display.
///
/// Gated to the platforms that take this branch: on Linux the Xvfb display is already invisible,
/// so there is no window to position and the values would be dead code the warning gate rejects.
#[cfg(not(target_os = "linux"))]
pub const OFF_SCREEN_X: i32 = -32_000;
#[cfg(not(target_os = "linux"))]
pub const OFF_SCREEN_Y: i32 = -32_000;

/// Which display strategy this machine needs.
///
#[cfg(not(target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayKind {
    /// Linux: a private Xvfb this process starts.
    Xvfb,
    /// macOS and Windows: a headed window placed off-screen, never focused.
    OffScreen,
}

#[cfg(not(target_os = "linux"))]
impl DisplayKind {
    /// The strategy for the compiling target.
    ///
    /// Chosen by target family rather than by probing, because the decision is a property of the
    /// platform, not of what happens to be installed: a Linux box without Xvfb must *fail* (see
    /// [`missing_xvfb_error`]), not quietly become a macOS-style off-screen window, and there is no
    /// supported way to hide a window on a Linux desktop without a display server.
    #[must_use]
    pub const fn for_target() -> Self {
        if cfg!(target_os = "linux") {
            Self::Xvfb
        } else {
            Self::OffScreen
        }
    }
}

/// Where the window must be placed on a platform with no virtual display.
///
/// Reported rather than applied: this module decides, the caller drives the placement. `None` on
/// Linux is not an omission — the Xvfb display is invisible, so there is no window to move and
/// nothing to position.
///
/// **Known gap, stated rather than hidden:** Squire's `create_session` schema (the committed roster,
/// `crates/jack-cli/builtin/squire-tools.json`) takes no window position, so nothing currently
/// applies this on macOS or Windows. It is kept because it is the ruling's second branch and the
/// value a caller must pass once Squire exposes one; until then a non-Linux host runs headed and
/// visible, and that is a gap to close, not a behaviour this module can pretend to provide.
#[cfg(not(target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffScreenPlacement {
    pub x: i32,
    pub y: i32,
    /// Always `false`: a window that takes focus can also be raised by the compositor.
    pub focus: bool,
}

/// The placement for this target, or `None` when a virtual display makes it unnecessary.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub const fn off_screen_placement() -> Option<OffScreenPlacement> {
    match DisplayKind::for_target() {
        DisplayKind::Xvfb => None,
        DisplayKind::OffScreen => Some(OffScreenPlacement {
            x: OFF_SCREEN_X,
            y: OFF_SCREEN_Y,
            focus: false,
        }),
    }
}

/// The launch spec for the virtual display: the binary and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XvfbCommand {
    pub display: String,
    pub args: Vec<String>,
}

impl XvfbCommand {
    /// The command for display number `n`, authorising clients with the Xauthority file at `auth`.
    ///
    /// `auth` is a path this module minted ([`write_xauthority`]); a client that presents the cookie
    /// in it attaches, and one that does not is refused by the server itself.
    #[must_use]
    pub fn new(n: u32, auth: &Path) -> Self {
        Self {
            display: format!(":{n}"),
            args: vec![
                format!(":{n}"),
                "-screen".to_string(),
                "0".to_string(),
                format!("{SCREEN_WIDTH}x{SCREEN_HEIGHT}x24"),
                // #811: access control. `-nolisten tcp` alone does NOT make this private — Xvfb
                // still binds the host-wide `/tmp/.X11-unix/X<n>` with mode `srwxrwxrwx`, so any
                // local uid could attach (read screenshots and the clipboard, inject XTEST input
                // into the profile-backed browser). `-auth` is what stops that; the socket stays
                // world-writable but a cookie-less client is refused.
                "-nolisten".to_string(),
                "tcp".to_string(),
                "-auth".to_string(),
                auth.display().to_string(),
            ],
        }
    }
}

/// The lowest display number a private display is ever given.
///
/// Everything below is a real session's: `:0` on a desktop, and numbers a few above it on a server
/// with several seated users. Both the picker and the sweep key off it — the picker never allocates
/// below it, and the sweep never deletes below it (#864 H2).
pub const OPERATOR_DISPLAY_FLOOR: u32 = 99;

/// The display number to use, given the numbers already taken.
///
/// Picks the lowest free number from [`OPERATOR_DISPLAY_FLOOR`] upward. Starting high avoids
/// colliding with a developer's own `:0`/`:1` sessions, and checking before starting means a busy
/// display number is skipped rather than becoming a start failure.
#[must_use]
pub fn choose_display_number(taken: &[u32]) -> u32 {
    let mut n = OPERATOR_DISPLAY_FLOOR;
    while taken.contains(&n) {
        n += 1;
    }
    n
}

/// The error when `Xvfb` cannot be found, naming the binary and the package.
///
/// Deliberately spells out both forbidden fallbacks. An operator reading this must not be left
/// wondering whether Jack quietly opened their own browser instead — it did not, and it will not.
#[must_use]
pub fn missing_xvfb_error(searched: &str) -> String {
    format!(
        "WebSearch needs a private display for its browser and {XVFB_BIN} is not available \
         (looked on PATH: {searched}). Install the `{XVFB_PACKAGE}` package (Debian/Ubuntu: \
         `apt install {XVFB_PACKAGE}`; Fedora: `dnf install {XVFB_PACKAGE}`; Arch: \
         `pacman -S {XVFB_PACKAGE}`). Jack will not fall back to a visible window on your screen \
         and will not run headless, because both are detectable by the sites it searches and the \
         first is also rude."
    )
}

/// Whether `Xvfb` is runnable, and the PATH entry it was found on.
///
/// Returns the directory rather than the full path so the failure text can name where it looked.
/// `path_var` is the `PATH` to search, passed in rather than read so a test can prove the search
/// really happens without mutating the test process's environment.
#[must_use]
pub fn find_xvfb_in(path_var: Option<&str>) -> Option<PathBuf> {
    std::env::split_paths(path_var?)
        .map(|dir| dir.join(XVFB_BIN))
        .find(|candidate| candidate.is_file())
}

/// A private Xvfb Jack started, killed when this value is dropped.
///
/// Holding this is what makes the browser invisible: the child is given `DISPLAY=:<n>` pointing at
/// a screen nothing is looking at. Dropping it takes the display down, which is also why the
/// browser must be stopped first — a browser whose display vanished is a browser that will wedge.
#[derive(Debug)]
pub struct PrivateDisplay {
    child: std::process::Child,
    number: u32,
    /// Where `Xvfb`'s stderr was sent (#857). Kept so the failure text can quote the server's own
    /// words instead of guessing, and removed with the display.
    stderr_path: PathBuf,
    /// The private auth directory (#811): `0700`, holding the `0600` Xauthority file. Owned here so
    /// it is removed with the display, after the child is dead and cannot want it again.
    ///
    /// Kept on every target rather than gated, so the accessor below reads unconditionally and the
    /// browser spawn site can set `XAUTHORITY` without a `cfg` in an argument chain. It is simply
    /// never constructed off Linux, where `start()` always errors.
    auth_dir: PathBuf,
}

impl PrivateDisplay {
    /// The `DISPLAY` value a browser must be given to use this screen.
    #[must_use]
    pub fn display(&self) -> String {
        format!(":{}", self.number)
    }

    /// The `XAUTHORITY` value a browser must be given to attach to this screen.
    ///
    /// Without it the browser is a cookie-less client and the server refuses it — the same refusal
    /// that stops another uid on this host from attaching (#811).
    #[must_use]
    pub fn xauthority(&self) -> PathBuf {
        self.auth_dir.join(XAUTHORITY_FILE)
    }

    /// Start a private Xvfb.
    ///
    /// The display number is chosen by probing for a free socket, never by reusing `$DISPLAY`: a
    /// developer laptop has `DISPLAY=:0`, and honouring it would open the browser on the screen
    /// the operator is actually using — the silent violation of the "never visible" rule. Nothing
    /// in this function reads `DISPLAY`, and a test asserts that.
    #[cfg(target_os = "linux")]
    pub fn start() -> Result<Self, String> {
        let found = find_xvfb_in(std::env::var("PATH").ok().as_deref())
            .ok_or_else(|| missing_xvfb_error("PATH"))?;
        // #857: reclaim displays whose server is gone before choosing, so a leaked number is reused
        // instead of the counter walking upward forever. Then pick from what is left — sockets AND
        // surviving locks, because a lock naming a live server is a display that must be skipped.
        sweep_stale_displays();
        // The number is also **reserved** against this process's own launches (#833), not merely
        // read from the sockets: the socket only appears once Xvfb has started, so two searches
        // starting together would otherwise both see the number as free and both choose it.
        let number = reserve_display_number();
        // #811: the cookie and its file are minted before the server starts, because the server
        // must be given `-auth` on the command line. A failure here is fatal to the launch: a
        // display without `-auth` is the very defect this closes, so there is no authless fallback.
        // #828 L1: the cookie is drawn FIRST, because the directory name is derived from it — so an
        // observer who can read `/proc` (the pid) and knows the lowest free display number still
        // cannot predict the path and pre-create it.
        let cookie = random_cookie().map_err(|e| {
            release_display_number(number);
            format!("WebSearch could not read /dev/urandom for the private display's cookie: {e}")
        })?;
        let auth_dir = auth_dir_for(number, &cookie);
        let auth_file = auth_dir.join(XAUTHORITY_FILE);
        let auth = mint_xauthority(&auth_dir, &auth_file, &cookie).map_err(|e| {
            release_display_number(number);
            format!(
                "WebSearch could not write the private display's Xauthority file ({}): {e}. It \
                 will not start the display unauthorised, because an unauthorised display is \
                 attachable by every other user on this host.",
                auth_file.display()
            )
        })?;
        let cmd = XvfbCommand::new(number, &auth);
        let mut display_cmd = std::process::Command::new(&found);
        display_cmd.args(&cmd.args);
        // #385: the private display is a tool child of WebSearch, so it inherits no session secret.
        crate::child_env::apply_child_env_scrub(&mut display_cmd);
        crate::child_oom::apply_oom_adj(&mut display_cmd);
        // #857: Xvfb's own stderr was thrown away (`Stdio::null`), so a display that refused to
        // start said why to nobody and the caller only ever saw a timeout. Send it to a file in the
        // private auth directory, which is ours and outlives the spawn long enough to quote.
        let stderr_path = auth_dir.join(XVFB_STDERR_FILE);
        let stderr_file = std::fs::File::create(&stderr_path).map_err(|e| {
            remove_auth_dir(&auth_dir);
            release_display_number(number);
            format!(
                "WebSearch could not open {} for the private display's error output: {e}. It will \
                 not start a display it cannot diagnose.",
                stderr_path.display()
            )
        })?;
        let child = display_cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(stderr_file))
            .spawn()
            .map_err(|e| {
                // The dir outlives a failed spawn only until this returns, so take it down now.
                remove_auth_dir(&auth_dir);
                release_display_number(number);
                format!(
                    "WebSearch could not start its private display ({XVFB_BIN} at {}): {e}. It \
                     will not fall back to a visible window on your screen and will not run \
                     headless.",
                    found.display()
                )
            })?;
        let mut display = Self {
            child,
            number,
            stderr_path,
            auth_dir,
        };
        display.await_ready()?;
        Ok(display)
    }

    /// Non-Linux: there is no Xvfb, so there is no private display to start.
    #[cfg(not(target_os = "linux"))]
    pub fn start() -> Result<Self, String> {
        Err(
            "a private Xvfb display is Linux-only; this platform uses off-screen placement \
             instead (browser_display::off_screen_placement)"
                .to_string(),
        )
    }

    /// Wait until the display is actually **served**, so a browser started immediately after is not
    /// racing a server that has not bound yet.
    ///
    /// `exists()` is not enough (#857): the socket file outlives the server that bound it, so a stale
    /// `/tmp/.X11-unix/X<n>` from a leaked run reads as "ready" and the browser is then launched onto
    /// a dead display. Connecting only succeeds while something is listening.
    ///
    /// The child is also checked **first**, on every pass (#864 H3): a successful connect proves only
    /// that *something* serves that number, not that it is ours. Reaping before the connect means a
    /// display whose own child has died reports that death and `Xvfb`'s own words, instead of
    /// returning `Ok` against a foreign server that will then refuse our cookie. A dead child's
    /// socket cannot itself be connectable, so the order only ever turns a false `Ok` into the true
    /// `Err`.
    #[cfg(target_os = "linux")]
    fn await_ready(&mut self) -> Result<(), String> {
        let socket = socket_path(self.number);
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_secs(10);
        while started.elapsed() < budget {
            if let Some(status) = reap(&mut self.child) {
                let stderr = read_stderr(&self.stderr_path);
                return Err(display_died_error(self.number, Some(status), &stderr));
            }
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // A last look, in the same order: the child may have exited between the final reap and the
        // deadline, and its death still outranks an `Ok` from a socket we did not just prove is ours.
        if let Some(status) = reap(&mut self.child) {
            let stderr = read_stderr(&self.stderr_path);
            return Err(display_died_error(self.number, Some(status), &stderr));
        }
        let stderr = read_stderr(&self.stderr_path);
        Err(display_timeout_error(
            self.number,
            budget.as_secs(),
            &socket,
            &stderr,
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn await_ready(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Whether the socket and lock at `number` are still **this** server's to unlink (review F2).
///
/// [`reserve_display_number`] only knows this process's own reservations, and the on-disk guards
/// (`socket_is_served`, `lock_is_stale`, the uid gate) are only consulted when *choosing* a number.
/// Nothing re-checks at **drop** time, so two Jack processes can each come to hold `:n` — the reserve
/// is per-process — and the second to drop then unlinks the first's socket and lock while that first
/// server still runs. Its browser keeps working (a connected client survives the unlink) but the path
/// is gone for anything connecting later, and the lock no longer names it.
///
/// So: a socket that still accepts says someone serves this display, and a lock naming a pid that is
/// not `me` says the same. Either means the files stay; only the number is released.
#[cfg(target_os = "linux")]
#[must_use]
fn teardown_is_ours(number: u32, me: u32) -> bool {
    if socket_is_served(number) {
        return false;
    }
    match lock_holder_at(&lock_path(number)) {
        // A lock naming the server we are tearing down is ours even once that pid is gone — this
        // runs after the kill, so the holder is normally a zombie by now.
        Some(pid) => pid == me || pid_is_dead_or_zombie(pid),
        // No lock, or a lock already reaped: nothing names anybody, so neither file is a claim.
        None => true,
    }
}

impl Drop for PrivateDisplay {
    fn drop(&mut self) {
        self.child.kill().ok();
        // #857: reap as well as kill. An unreaped child stays a zombie for the life of this process,
        // and a zombie still answers `kill(pid, 0)` — so the display it held reads as "in use" to
        // anything that only probes for liveness, which is what refused the next launch.
        #[cfg(target_os = "linux")]
        {
            let _ = self.child.wait();
        }
        // #811: after the kill, so nothing is left holding a cookie path into a directory that has
        // gone. The cookie is per-launch and worth nothing once the server is dead.
        #[cfg(target_os = "linux")]
        {
            remove_auth_dir(&self.auth_dir);
            // #833: the socket and the lock file name THIS server, so they go with it. Without this
            // the number stays "taken" for good — the sweep counts sockets and locks, so a leak
            // walks the counter up the whole run of a process (measured: 34 stale sockets, 0 live
            // servers, one leaked per launch).
            //
            // Only while they are still ours (review F2): by number alone, a second Jack that chose
            // the same display would unlink this server's socket and lock out from under it.
            if teardown_is_ours(self.number, self.child.id()) {
                let _ = std::fs::remove_file(socket_path(self.number));
                let _ = std::fs::remove_file(lock_path(self.number));
            }
            release_display_number(self.number);
        }
    }
}

/// The private auth directory for display `n` (#811).
///
/// Carries the pid and the display number, then a random suffix drawn from the cookie itself
/// (#828 L1). Both the pid (`/proc`) and the number (the lowest free display) are observable, so
/// without the suffix another uid can pre-create the path and make our `create` fail with
/// `AlreadyExists` — fail-closed, but a denial. The suffix makes the name unguessable.
#[cfg(target_os = "linux")]
#[must_use]
fn auth_dir_for(n: u32, cookie: &[u8; 16]) -> PathBuf {
    // Eight of the sixteen cookie bytes — 64 bits of suffix — is ample against a guess, and the
    // cookie is random by construction, so no extra entropy source is needed.
    let mut suffix = String::with_capacity(16);
    for byte in &cookie[..8] {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    std::env::temp_dir().join(format!("jack-xauth-{}-{n}-{suffix}", std::process::id()))
}

/// The hostname an Xauthority `FamilyLocal` address holds.
///
/// `HOSTNAME` first because it is what the shell and the X tools agree on, then the kernel's own
/// record, which is correct even in a bare process. `localhost` is the last resort — X clients
/// and servers on one host accept it, which is the only case `FamilyLocal` describes.
#[cfg(target_os = "linux")]
fn local_hostname() -> String {
    if let Ok(name) = std::env::var("HOSTNAME") {
        if !name.is_empty() {
            return name;
        }
    }
    if let Ok(bytes) = std::fs::read("/proc/sys/kernel/hostname") {
        let name = String::from_utf8_lossy(&bytes).trim().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    "localhost".to_string()
}

/// Append one big-endian u16 length-prefixed field, as the Xauthority format requires.
#[cfg(target_os = "linux")]
fn push_field(out: &mut Vec<u8>, bytes: &[u8]) {
    // The format's lengths are u16, so a field longer than that cannot be expressed. Every field
    // here is far inside it (a hostname, a protocol name, a 16-byte cookie).
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Display numbers this process is currently using, so a racer never picks one already taken.
#[cfg(target_os = "linux")]
static RESERVED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Reserve a display number against both the live sockets and this process's own launches.
///
/// `taken_display_numbers` alone is racy *inside one process*: the socket and the lock only appear
/// once `Xvfb` has started, so two threads starting at the same moment both see the number as free,
/// both choose it, and the second then fails on the shared socket and on the auth directory.
/// Holding the reservation from the choice until [`PrivateDisplay`]'s `Drop` is what makes the
/// choice exclusive (#833).
#[cfg(target_os = "linux")]
fn reserve_display_number() -> u32 {
    let mut reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    let mut taken = taken_display_numbers();
    taken.extend(reserved.iter().copied());
    let number = choose_display_number(&taken);
    reserved.push(number);
    number
}

/// Give a reserved number back, whether the launch succeeded or not.
#[cfg(target_os = "linux")]
fn release_display_number(number: u32) {
    let mut reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    reserved.retain(|held| *held != number);
}

/// The `MIT-MAGIC-COOKIE-1` entry in the Xauthority file's binary format.
///
/// Four length-prefixed fields after the family: address (our own hostname, because the server only
/// looks an entry up for a local connection), an empty display number (meaning "any display", so the
/// entry needs no rewrite per number), the protocol name, and 16 random bytes. Written by hand
/// rather than by shelling out to `xauth` or `mcookie`, neither of which is guaranteed present —
/// `Xvfb` is the only binary this module already requires.
#[cfg(target_os = "linux")]
fn xauthority_entry(cookie: &[u8; 16], hostname: &str) -> Vec<u8> {
    let mut out = Vec::new();
    // FamilyLocal, big-endian u16 — a connection over the host's own Unix socket.
    out.extend_from_slice(&0x0100u16.to_be_bytes());
    push_field(&mut out, hostname.as_bytes());
    push_field(&mut out, &[]);
    push_field(&mut out, AUTH_PROTOCOL);
    push_field(&mut out, cookie);
    out
}

/// Sixteen bytes from `/dev/urandom`.
///
/// A `File` + `read_exact`, not `std::fs::read`: that helper reads to EOF, and `/dev/urandom` has no
/// EOF, so it never returns — it is bounded here to the 16 bytes a cookie is.
#[cfg(target_os = "linux")]
fn random_cookie() -> std::io::Result<[u8; 16]> {
    use std::io::Read;

    let mut cookie = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut cookie)?;
    Ok(cookie)
}

/// Create `dir` `0700` and write the Xauthority file inside it `0600`.
///
/// Both modes are set at creation rather than corrected afterwards, so the file is never briefly
/// group- or world-readable — a window of 0644 would be the same defect one step smaller. Returns
/// the cookie path.
///
/// The cookie is passed in rather than drawn here, because the directory name is derived from it
/// (#828 L1): the caller must have the cookie before it can name the directory.
///
/// Any failure after the directory exists takes the directory down again (#828 L2), so a partial
/// mint leaves neither the `0700` dir nor a 0-byte `.Xauthority` behind in `/tmp`.
///
/// An already-existing directory is tolerated rather than fatal: the random suffix makes a
/// collision unlikely, not impossible, and the second half of a mint is what decides whether the
/// directory is usable.
#[cfg(target_os = "linux")]
fn mint_xauthority(dir: &Path, file: &Path, cookie: &[u8; 16]) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;

    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    // From here the dir is ours and must not survive a failure below.
    match write_xauthority(file, cookie) {
        Ok(()) => Ok(file.to_path_buf()),
        Err(e) => {
            remove_auth_dir(dir);
            Err(e)
        }
    }
}

/// Write the Xauthority entry to `file`, `0600` at creation. Split out so `mint_xauthority` can
/// own the directory's lifetime around it.
#[cfg(target_os = "linux")]
fn write_xauthority(file: &Path, cookie: &[u8; 16]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = xauthority_entry(cookie, &local_hostname());
    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    handle.write_all(&bytes)?;
    Ok(())
}

/// Remove the auth directory and the cookie with it. Best-effort: teardown must not fail a drop.
#[cfg(target_os = "linux")]
fn remove_auth_dir(dir: &Path) {
    std::fs::remove_dir_all(dir).ok();
}

/// The display numbers whose sockets already exist.
#[cfg(target_os = "linux")]
#[must_use]
pub fn existing_display_numbers() -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/tmp/.X11-unix") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            display_number_from(name.strip_prefix('X')?)
        })
        .collect()
}

/// The socket an X server for `number` binds.
#[cfg(target_os = "linux")]
#[must_use]
fn socket_path(number: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/.X11-unix/X{number}"))
}

/// The lock file an X server on `number` holds while it is up.
///
/// Always `/tmp`, not `TMPDIR`: `Xvfb` writes it there whatever the environment says, next to the
/// socket it guards.
#[cfg(target_os = "linux")]
#[must_use]
fn lock_path(number: u32) -> PathBuf {
    Path::new("/tmp").join(format!(".X{number}-lock"))
}

/// The display number a `X<n>` socket name or a `.X<n>-lock` lock name encodes.
///
/// One helper for both scanners (#864 L6): they disagreeing is what made a `0x63`-style lock skipped by
/// the sweep while the socket beside it was still counted, so the leak was permanent. A `0x`/`0X`
/// prefix is stripped before parsing, and `+99` and `099` parse as themselves already.
#[cfg(target_os = "linux")]
fn display_number_from(name: &str) -> Option<u32> {
    let digits = name
        .strip_prefix("0x")
        .or_else(|| name.strip_prefix("0X"))
        .unwrap_or(name);
    digits.parse().ok()
}

/// The display numbers a lock file claims, whether or not anything is serving them.
///
/// Read as well as the sockets: a lock outlives its server exactly as a socket does, and picking
/// only from sockets would let a launch land on a number whose lock still names someone (#857).
#[cfg(target_os = "linux")]
#[must_use]
fn locked_display_numbers() -> Vec<u32> {
    locked_display_locks()
        .into_iter()
        .map(|(number, _)| number)
        .collect()
}

/// Every lock in `/tmp` as the number it parses to **plus the path it was scanned at**.
///
/// The path travels with the number because the name is not always the canonical `.X<n>-lock`: an
/// odd spelling (`.X0x63-lock`, a leading zero) parses to a number that does not re-derive that same
/// path, so re-deriving it fails to find the file at all (#877 F4). The sweep reads and unlinks at
/// the scanned path; only the socket is addressed by number.
#[cfg(target_os = "linux")]
#[must_use]
fn locked_display_locks() -> Vec<(u32, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir("/tmp") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let number = display_number_from(name.strip_prefix(".X")?.strip_suffix("-lock")?)?;
            Some((number, entry.path()))
        })
        .collect()
}

/// The pid a lock names, if it names one at all.
#[cfg(target_os = "linux")]
#[cfg(test)]
fn lock_holder(number: u32) -> Option<u32> {
    lock_holder_at(&lock_path(number))
}

/// The pid a lock at `path` names — the form the sweep uses, so an odd-named lock is read where it
/// actually is rather than at a re-derived path that does not exist (#877 F4).
#[cfg(target_os = "linux")]
fn lock_holder_at(path: &Path) -> Option<u32> {
    use std::io::Read as _;
    // A *bounded* read, gated on a regular file (#864 L1). `read_to_string` on a `mkfifo`'d
    // `/tmp/.X<n>-lock` blocks with no timeout — inside `sweep_stale_displays`, so every later launch
    // hangs behind it until the fifo's writer arrives. A lock is a handful of bytes, so the cap is
    // never reached by a real one, and a longer file is still parsed from its first token.
    //
    // `metadata`, not `symlink_metadata` (#877 F3): a SYMLINKED lock was otherwise a type that is not
    // a file, so the holder read as unknown, the display was kept for ever and the number leaked —
    // where `read_to_string` had followed the link. Following it here restores that, while a link to
    // a fifo still fails the `is_file` gate below. `lock_uid` keeps the symlink form on purpose: the
    // sweep unlinks *the link*, not its target.
    let meta = std::fs::metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    lock_holder_from(&text)
}

/// The pid in a lock's text, or `None` if it names no readable pid.
///
/// The historical X lock layout is **two lines** — the pid, then the hostname — so only the first
/// whitespace-separated token is read and the hostname can never defeat the parse (#864 H1). A lock
/// that does not parse is *not* stale (see [`lock_is_stale`]): the failure direction has to be a
/// leaked display number, never a live display deleted out from under its server.
#[cfg(target_os = "linux")]
fn lock_holder_from(lock: &str) -> Option<u32> {
    lock.split_whitespace().next()?.parse().ok()
}

/// Whether `pid` still runs an X server, by the basename of its executable.
///
/// A lock names a **pid**, and pids are reused (#864 M1): a leaked display whose number got handed to
/// an unrelated process reads as alive and is kept for the life of the machine. Checking the exe keeps
/// the lock only while an X server holds it. `None` when the exe cannot be read at all — the caller
/// treats that as "not evidence either way", because a live-but-unreadable holder is not a reason to
/// delete someone's display.
#[cfg(target_os = "linux")]
fn holder_is_x_server(pid: u32) -> Option<bool> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = exe.file_name()?.to_str()?;
    Some(matches!(name, "Xvfb" | "X" | "Xorg" | "Xwayland"))
}

/// Whether the lock reads as stale — names a dead or zombie pid.
///
/// **Unreadable or unparseable is not stale** (#864 H1). An empty lock, a two-line lock, or a lock
/// that vanished between the directory scan and the read all leave the display standing: a wrongly
/// kept number costs a higher display number, a wrongly swept one breaks a running display.
///
/// A pid that is alive but no longer an X server is stale too (#864 M1) — that is a reused number,
/// not a display.
#[cfg(target_os = "linux")]
#[cfg(test)]
fn lock_is_stale(number: u32) -> bool {
    lock_is_stale_at(&lock_path(number))
}

/// [`lock_is_stale`] for a lock at a given path, so the sweep can judge an odd-named lock where it
/// actually is instead of at a canonical path that does not exist (#877 F4).
#[cfg(target_os = "linux")]
fn lock_is_stale_at(lock: &Path) -> bool {
    let Some(pid) = lock_holder_at(lock) else {
        return false;
    };
    pid_is_dead_or_zombie(pid) || holder_is_x_server(pid) == Some(false)
}

/// The test-only lock every sweep serialises on, so a fixture cannot be swept by a neighbour.
///
/// The tests share one `/tmp` and a real sweep deletes any stale lock this uid owns. Without this, a
/// test that needs its own stale fixture to hang around (the ownership one, which marks a number as
/// somebody else's while the file is really ours) loses it to a concurrently running sweep. Poisoning
/// is ignored: the guard protects file state, not a data structure, so a panicking neighbour still has
/// to be waited for and its leftovers are the next test's problem anyway.
#[cfg(test)]
fn sweep_serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The effective uid of this process — the owner every lock the sweep may unlink has to match.
#[cfg(target_os = "linux")]
#[must_use]
fn our_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// The uid that owns the lock at `path`, read without following a symlink.
///
/// `symlink_metadata` is deliberate (#864 L2): a symlinked lock is unlinked as the *link* it is, so
/// the link's own owner is the one that decides whether it is ours to remove.
///
/// Keyed by the PATH, not the number (#903 v2, #877 F4): an odd-named lock (`.X0x63-lock`) parses to
/// a number that does not re-derive its own path, so a number-keyed read stat-ed the canonical
/// sibling — a different file from the one the sweep then unlinked. That spared a dead odd lock for
/// ever while answering for the sibling, and could credit our uid to a foreign file.
#[cfg(target_os = "linux")]
fn lock_uid_at(path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(std::fs::symlink_metadata(path).ok()?.uid())
}

/// Whether the socket at `number` is ours to unlink — the same `symlink_metadata` rule as the lock.
///
/// The socket is judged on ITSELF rather than on the lock's owner (#903 v3), because the sweep also
/// reclaims a socket whose lock has already gone: there is no lock left to stat, and `/tmp`'s sticky
/// bit would refuse a foreign unlink with `EPERM` anyway. `None` (no socket) counts as ours, so a
/// `remove_file` that then answers `ENOENT` is not an error worth distinguishing.
#[cfg(target_os = "linux")]
#[must_use]
fn socket_is_ours(number: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(socket_path(number)).map_or(true, |meta| meta.uid() == our_uid())
}

/// Whether anything is actually **listening** on `number`'s socket.
///
/// A socket file outlives the server that bound it, so its existence is no evidence of a server. Only
/// a successful connect is (#857) — and it is what keeps the sweep off a display whose lock lies
/// about being stale (#864 H2/H3).
#[cfg(target_os = "linux")]
#[must_use]
fn socket_is_served(number: u32) -> bool {
    std::os::unix::net::UnixStream::connect(socket_path(number)).is_ok()
}

/// Whether `pid` is gone, or a **zombie** — either way nothing is serving the display.
///
/// The zombie case is the whole of #857 and cannot be answered by `kill(pid, 0)`: that succeeds for
/// a zombie, so the number looks served although its server is already dead. Only the process state
/// in `/proc/<pid>/stat` tells the two apart.
#[cfg(target_os = "linux")]
#[must_use]
fn pid_is_dead_or_zombie(pid: u32) -> bool {
    // Field 3, after the parenthesised command name (which may itself contain spaces or parens).
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    match stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
    {
        Some("Z") | Some("X") | Some("x") => true,
        Some(_) => false,
        None => true,
    }
}

/// The display numbers to avoid: every socket, and every lock that survived the sweep.
///
/// A lock outlives its server exactly as a socket does, so picking only from sockets would let a
/// launch land on a number whose lock still names someone and be refused by Xvfb (#857). After
/// [`sweep_stale_displays`] the locks that remain are the ones a live server holds.
#[cfg(target_os = "linux")]
#[must_use]
fn taken_display_numbers() -> Vec<u32> {
    let mut taken = existing_display_numbers();
    taken.extend(locked_display_numbers());
    taken.sort_unstable();
    taken.dedup();
    taken
}

/// Remove the socket and lock of every display whose lock names a dead or zombie pid.
///
/// Without this a leaked display is never reclaimed: the number stays "taken" for the life of the
/// machine and each attempt walks the counter up, leaving more litter (#857 — 34 stale sockets and
/// 0 live servers on the build host). A lock naming a *live* server is kept.
///
/// Three things are checked before anything is deleted, because `/tmp` is world-writable (#864):
///
/// * **Only our own displays.** The picker starts at `:99`, so a number below that is somebody's real
///   session and is not ours to touch. Above it, the lock has to be owned by this uid.
/// * **Not served.** The socket is *connected to*, not merely stat-ed — a socket file outlives its
///   server, so its existence proves nothing, while a live listener means a live display whatever the
///   lock says.
/// * **Still stale at the moment of the unlink.** The decision is taken, then re-taken immediately
///   before each `remove_file`, because another launch may have claimed the number in the window.
///
/// Both files are unlinked rather than overwritten: `Xvfb` writes its lock `0444`, so a write in
/// place fails `EACCES` for the unprivileged user that owns it.
#[cfg(target_os = "linux")]
fn sweep_stale_displays() {
    // Other tests hold this across their own fixtures: a real sweep deletes any stale lock this uid
    // owns, so a test that needs its own fixture to survive one must not race a concurrent sweep.
    #[cfg(test)]
    let _serialised = sweep_serial();
    // A lock some other uid owns is that uid's display, and an unprivileged unlink of it would only
    // work by the luck of `/tmp`'s sticky bit. Keyed by the PATH the sweep will unlink (#903 v2):
    // the scanned path travels with the number, so the gate stats the very file it removes rather
    // than a canonical sibling that an odd spelling does not re-derive.
    sweep_stale_displays_except(|lock| lock_uid_at(lock) == Some(our_uid()));
}

/// [`sweep_stale_displays`] with the "is this lock ours to touch" decision supplied.
///
/// A fixture cannot `chown` its own lock without root, so every file it leaves is owned by this uid and
/// a uid argument alone cannot stand in for a foreign owner. Injecting the decision can: the test marks
/// one number as somebody else's and the ownership gate has to be what spares it (#864 M1).
///
/// The decision takes the **scanned path**, not the number (#903 v2): the sweep stats and unlinks one
/// file, so a number-keyed gate could answer for a different one. The path is also the only thing a
/// fixture can inject a uid for, without root and without `chown`.
#[cfg(target_os = "linux")]
fn sweep_stale_displays_except(ours: impl Fn(&Path) -> bool) {
    for (number, lock) in locked_display_locks() {
        // Below the picker's floor is the operator's own `:0`/`:1` — never swept, however it reads.
        if number < OPERATOR_DISPLAY_FLOOR {
            continue;
        }
        // `lock`, not `lock_path(number)`: an odd-named lock (`.X0x63-lock`) parses to `number` but
        // does not re-derive to its own path, so the canonical path would not be found (#877 F4).
        if socket_is_served(number) {
            continue;
        }
        // A lock is swept when it is OURS and stale — or when it has already GONE, which is the
        // certainty case: nobody holds it. The gone test is taken AFTER the two reads, not before,
        // because a peer sweep can remove the lock inside them (#903 v3, early window): the scan
        // enumerates locks, so a number whose lock vanished never comes back to a later sweep and
        // its socket would be stranded for ever. `lock_is_stale_at` answers `false` for a vanished
        // file exactly as it does for a live display, so it cannot tell the two apart on its own.
        let sweepable = ours(&lock) && lock_is_stale_at(&lock);
        if !sweepable && lock.exists() {
            continue;
        }
        // Re-verify immediately before each unlink (L1): the number can be claimed in the window
        // between the decision above and the removal below, and a fresh claim is a live server. The
        // OWNERSHIP is re-taken for the same reason and against the same path (#903 v2) — the gate
        // above decides on a file read one scan earlier, and a lock replaced in that window belongs
        // to whoever wrote it.
        let removed_lock = if !socket_is_served(number) && lock_is_stale_at(&lock) && ours(&lock) {
            match std::fs::remove_file(&lock) {
                Ok(()) => true,
                // Already gone between the re-check above and this call — the case that must NOT
                // strand the socket (#903 v3, late window).
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                // Survived: `EPERM` against a foreign lock on sticky `/tmp` is the ordinary one.
                Err(_) => false,
            }
        } else {
            // Not stale or not ours any more; gone is still gone, and only a lock that is really
            // still there counts as surviving.
            !lock.exists()
        };
        // Drop the socket once the lock is gone EITHER way — we removed it, `remove_file` said
        // `NotFound`, or the checks above found no file at the scanned path. A lock that SURVIVED
        // still names a display, so its socket would be left with nothing beside it. The socket has
        // to be ours to unlink, judged on the socket itself: the lock's owner is not available in
        // the gone case, and `/tmp`'s sticky bit fails a foreign unlink with `EPERM` either way.
        if removed_lock && !socket_is_served(number) && socket_is_ours(number) {
            let _ = std::fs::remove_file(socket_path(number));
        }
    }
}

/// Reap `child` if it has already exited, and report its exit status when it has.
///
/// A killed child that is never waited for stays a zombie for as long as the Jack process lives, and
/// a zombie still satisfies `kill(pid, 0)` — so it is exactly the state that poisoned the next
/// launch (#857).
#[cfg(target_os = "linux")]
fn reap(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    match child.try_wait() {
        Ok(Some(status)) => Some(status),
        _ => None,
    }
}

/// The server's stderr as text, lossily.
///
/// Lossy, because a non-UTF-8 byte made `read_to_string(..).unwrap_or_default()` hand back `""` and the
/// message then asserted the confident, wrong "(it printed nothing)" while the file held the reason
/// (#864 L2).
#[cfg(target_os = "linux")]
#[must_use]
fn read_stderr(path: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}

/// Bound the server's words to their first lines, or say it printed nothing.
#[cfg(target_os = "linux")]
#[must_use]
fn quote_words(stderr: &str) -> String {
    let words = stderr.trim();
    if words.is_empty() {
        return "(it printed nothing)".to_string();
    }
    words.lines().take(6).collect::<Vec<_>>().join(" / ")
}

/// The failure text for a display that died instead of serving, quoting the server's own words.
///
/// The issue asks for Xvfb's own error rather than a generic "never answered": the operator can act
/// on "server already running" or a missing library, but not on a timeout that hides both (#857).
#[cfg(target_os = "linux")]
#[must_use]
fn display_died_error(
    number: u32,
    status: Option<std::process::ExitStatus>,
    stderr: &str,
) -> String {
    let how = match status {
        Some(status) => format!("it exited at once ({status})"),
        None => "it went away".to_string(),
    };
    format!(
        "WebSearch started its private display on :{number} but {how}, before it served anything. \
         {XVFB_BIN} said: {}. The browser was not started, because running it without the \
         private display would either show it to you or force it headless.",
        quote_words(stderr)
    )
}

/// The message for a display that was still alive at the deadline but never served.
///
/// #877 F1: this branch and [`display_died_error`] carried the same shaping until the refactor moved
/// it into `quote_words` and left it applied to one caller only. Both now go through that one helper,
/// so the server's words reach the caller the same way whichever way the start fails.
#[cfg(target_os = "linux")]
#[must_use]
fn display_timeout_error(number: u32, budget_secs: u64, socket: &Path, stderr: &str) -> String {
    format!(
        "WebSearch started its private display on :{number} but it did not serve within \
         {budget_secs}s ({} was never listening). {XVFB_BIN} said: {}. The browser was not started, \
         because running it without the private display would either show it to you or force it \
         headless.",
        socket.display(),
        quote_words(stderr)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The auth file the command tests pass in: only its path is read by `XvfbCommand`, so it need
    /// not exist on disk.
    fn fake_auth() -> PathBuf {
        PathBuf::from("/tmp/jack-xauth-test/.Xauthority")
    }

    /// Linux: the strategy is a private Xvfb, and there is no window to position.
    ///
    /// The assertion is on the type system as much as the code — on Linux neither `DisplayKind` nor
    /// `off_screen_placement` exists — so this test pins the observable half: the display Jack
    /// starts never carries the operator's own display number.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_gets_its_own_display_and_never_positions_a_window() {
        // A taken :0 (a real X session) is passed over, so the browser cannot open on the screen
        // the operator is using.
        let taken = vec![0];
        assert_ne!(choose_display_number(&taken), 0);
        assert_eq!(XvfbCommand::new(101, &fake_auth()).display, ":101");
    }

    /// macOS and Windows: no Xvfb, so the window is placed off-screen and never focused.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn other_platforms_get_an_off_screen_window_that_never_takes_focus() {
        let p = off_screen_placement().expect("an off-screen placement is required");
        assert!(p.x < 0 && p.y < 0, "off-screen must be negative: {p:?}");
        assert!(!p.focus, "a window must never take focus");
    }

    #[test]
    fn the_display_number_skips_numbers_already_taken() {
        // A developer running their own X sessions must not be run over.
        assert_eq!(choose_display_number(&[]), 99);
        assert_eq!(choose_display_number(&[99]), 100);
        assert_eq!(choose_display_number(&[99, 100, 101]), 102);
        // A taken :0 is irrelevant — we never consider it, because it is the operator's screen.
        assert_eq!(choose_display_number(&[0, 1]), 99);
    }

    #[test]
    fn the_xvfb_command_uses_the_private_display_and_a_real_screen_size() {
        let cmd = XvfbCommand::new(99, &fake_auth());
        assert_eq!(cmd.display, ":99");
        assert_eq!(cmd.args[0], ":99", "the display is the first argument");
        assert!(
            cmd.args.iter().any(|a| a == "1920x1080x24"),
            "a real desktop geometry, not a small headless one: {:?}",
            cmd.args
        );
        // No TCP listener: nothing off this machine should reach the display.
        assert!(cmd.args.windows(2).any(|w| w == ["-nolisten", "tcp"]));
        // #811: `-auth` and the file path, because `-nolisten tcp` alone does not make the
        // host-wide Unix socket private. Without this pair the command is the defect.
        let auth_at = cmd
            .args
            .iter()
            .position(|a| a == "-auth")
            .expect("the command must carry -auth");
        assert_eq!(
            cmd.args.get(auth_at + 1).map(String::as_str),
            Some(fake_auth().to_string_lossy().as_ref()),
            "the file after -auth is the minted cookie: {:?}",
            cmd.args
        );
        // The operator's display is never mentioned.
        assert!(!cmd.args.iter().any(|a| a == ":0"));
    }

    #[test]
    fn a_missing_xvfb_is_named_with_its_package_and_both_forbidden_fallbacks() {
        let msg = missing_xvfb_error("PATH");
        assert!(msg.contains("Xvfb"), "names the binary: {msg}");
        assert!(msg.contains("`xvfb`"), "names the package: {msg}");
        assert!(
            msg.contains("apt install"),
            "gives an actionable command: {msg}"
        );
        // An operator must not wonder whether a silent fallback happened.
        assert!(msg.contains("will not fall back"), "{msg}");
        assert!(
            msg.contains("headless"),
            "names the other forbidden mode: {msg}"
        );
    }

    #[test]
    fn the_xvfb_search_really_searchs_path_and_finds_nothing_in_an_empty_one() {
        // A directory with no Xvfb must not be reported as a hit, and an empty PATH must not panic.
        assert!(find_xvfb_in(Some("/definitely/not/a/real/dir")).is_none());
        assert!(find_xvfb_in(Some("")).is_none());
        assert!(find_xvfb_in(None).is_none());
    }

    // Guards the constants themselves: a small virtual screen would be a tell even behind Xvfb.
    // Written as compile-time assertions rather than a `#[test]` body because that is what they
    // are — lowering either constant must fail the BUILD, not one test at run time.
    const _: () = assert!(SCREEN_WIDTH >= 1280 && SCREEN_HEIGHT >= 720);
    const _: () = assert!(!(SCREEN_WIDTH == 800 && SCREEN_HEIGHT == 600));

    #[test]
    fn the_display_never_comes_from_the_environment() {
        // THE rule of this module. A developer laptop has DISPLAY=:0 — the screen the operator is
        // looking at. If the display were ever taken from the environment, the browser would open
        // in front of them, and every other test here would still pass because the browser works.
        //
        // Proven structurally: the module reads no environment variable to decide a display. The
        // assertion is on the source, because a behavioural test would need to set DISPLAY and
        // race the process environment, which is exactly the flakiness this guarantee must not
        // depend on.
        let source = include_str!("browser_display.rs");
        assert!(
            !source.contains("var(\"DISPLAY\"") && !source.contains("var_os(\"DISPLAY\""),
            "browser_display must never read $DISPLAY — the private display is chosen by probing"
        );
    }

    #[test]
    fn the_display_number_is_chosen_by_probing_not_by_guessing() {
        // Two calls with the same input agree (determinism), and a taken number is passed over.
        let taken = vec![99, 100];
        assert_eq!(choose_display_number(&taken), 101);
        assert_eq!(choose_display_number(&taken), 101);
        // The command built from that choice carries it, and never :0.
        assert_eq!(XvfbCommand::new(101, &fake_auth()).display, ":101");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_existing_displays_are_read_from_the_socket_directory() {
        // Real numbers on this machine (a developer box has :0), each a plausible display number.
        // A missing directory is an empty list, not a panic — a container has no X at all.
        for number in existing_display_numbers() {
            assert!(number < 1000, "a display number is small, got {number}");
        }
    }

    /// #811 THE test: a client with no cookie must be REFUSED, and the same client with the cookie
    /// must still attach.
    ///
    /// Not "a cookie file exists" — that passes even if `-auth` were never given and the server
    /// were wide open. The refusal is the property, so the refusal is what is asserted. The second
    /// half is what keeps the cure from being tested only as a lockout: a display nobody can reach
    /// is also broken.
    ///
    /// Needs `xdpyinfo` (x11-utils) and `Xvfb` (from `find_xvfb_in`, the module's own search).
    /// `Xvfb` is already required by this module; requiring `x11-utils` for the one lockout test is
    /// reasonable, so a host without `xdpyinfo` **fails** here rather than passing silently
    /// (#828 L4). An early `return` on absence read exactly like a real green — the test finished in
    /// 0.00s having probed nothing — and this is the only test that proves the fix is a lockout.
    ///
    /// `JACK_DISPLAY_TEST_ALLOW_SKIP=1` restores the old silent skip for a host where installing
    /// `x11-utils` is not possible; the `SKIPPED` line still prints so the skip is visible.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unauthenticated_client_is_refused_and_an_authenticated_one_attaches() {
        let Some(xdpyinfo) = find_on_path("xdpyinfo") else {
            let msg =
                "`xdpyinfo` is not on PATH (install x11-utils) — the display was not probed, \
                       so this green would be unearned";
            if std::env::var_os(DISPLAY_TEST_ALLOW_SKIP_ENV).is_some() {
                eprintln!(
                    "SKIPPED an_unauthenticated_client_is_refused_and_an_authenticated_one_attaches: \
                     {msg} (allowed by {DISPLAY_TEST_ALLOW_SKIP_ENV})"
                );
                return;
            }
            panic!(
                "an_unauthenticated_client_is_refused_and_an_authenticated_one_attaches: {msg} — \
                 set {DISPLAY_TEST_ALLOW_SKIP_ENV}=1 to skip instead of failing"
            );
        };
        assert!(
            find_xvfb_in(std::env::var("PATH").ok().as_deref()).is_some(),
            "Xvfb must be installed for this test to have anything to probe"
        );

        let display = PrivateDisplay::start().expect("a private display must start");
        let cookie = display.xauthority();
        assert!(
            cookie.is_file(),
            "the cookie file must exist before the browser is asked to use it: {}",
            cookie.display()
        );

        // The whole point: a client with no cookie is refused. Removing `XAUTHORITY` from a child of
        // this process also stops an inherited one (a developer's own) from standing in.
        let refused = probe(&xdpyinfo, &display, false);
        assert!(
            !refused.status.success(),
            "an unauthenticated client MUST be refused, but xdpyinfo attached (rc {:?}):\n{}",
            refused.status.code(),
            String::from_utf8_lossy(&refused.stdout)
        );
        // The server's own words, not just a non-zero exit from some other cause.
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&refused.stdout),
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(
            text.to_ascii_lowercase().contains("authorization required"),
            "the refusal must be the server's own: {text}"
        );

        // And with the cookie it must still work, or the fix would be a lockout.
        let allowed = probe(&xdpyinfo, &display, true);
        assert!(
            allowed.status.success(),
            "an authenticated client MUST attach, but xdpyinfo failed (rc {:?}):\n{}{}",
            allowed.status.code(),
            String::from_utf8_lossy(&allowed.stdout),
            String::from_utf8_lossy(&allowed.stderr)
        );

        // The world-writable socket is still world-writable — the fix is the cookie, not a chmod.
        let socket = format!("/tmp/.X11-unix/X{}", display.number);
        assert!(Path::new(&socket).exists(), "{socket} must exist");
    }

    /// Run `xdpyinfo` against `display`, with `XAUTHORITY` removed or set to its cookie.
    #[cfg(target_os = "linux")]
    fn probe(
        xdpyinfo: &Path,
        display: &PrivateDisplay,
        authenticated: bool,
    ) -> std::process::Output {
        let mut cmd = std::process::Command::new(xdpyinfo);
        cmd.arg("-display").arg(display.display());
        if authenticated {
            cmd.env("XAUTHORITY", display.xauthority());
        } else {
            cmd.env_remove("XAUTHORITY");
        }
        cmd.output().expect("xdpyinfo must run")
    }

    /// The first `name` found on `PATH`, if any.
    #[cfg(target_os = "linux")]
    fn find_on_path(name: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    }

    /// The Xauthority file is written by hand, so its binary layout is pinned here: FamilyLocal, our
    /// hostname, an empty number, the protocol name, and exactly 16 bytes of cookie — every field
    /// with a big-endian u16 length prefix. A format drift here would make every client fail while
    /// the rest of the module still compiled.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_xauthority_entry_is_family_local_with_a_sixteen_byte_cookie() {
        let cookie = [0xABu8; 16];
        let bytes = xauthority_entry(&cookie, "somehost");
        let u16_at = |off: usize| u16::from_be_bytes([bytes[off], bytes[off + 1]]);

        assert_eq!(
            u16_at(0),
            0x0100,
            "family must be FamilyLocal, big-endian: {bytes:02x?}"
        );
        let mut off = 2;
        let host_len = u16_at(off) as usize;
        off += 2;
        assert_eq!(&bytes[off..off + host_len], b"somehost");
        off += host_len;
        assert_eq!(u16_at(off), 0, "the display number field must be empty");
        off += 2;
        let name_len = u16_at(off) as usize;
        off += 2;
        assert_eq!(&bytes[off..off + name_len], AUTH_PROTOCOL);
        off += name_len;
        let data_len = u16_at(off) as usize;
        off += 2;
        assert_eq!(data_len, 16, "a cookie is 16 bytes");
        assert_eq!(&bytes[off..off + data_len], &cookie);
        assert_eq!(off + data_len, bytes.len(), "nothing trails the cookie");
    }

    /// The cookie is real randomness from the kernel, not a constant: two draws differ, and each is
    /// the length the entry writer expects.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_cookie_is_sixteen_random_bytes() {
        let a = random_cookie().expect("/dev/urandom must be readable");
        let b = random_cookie().expect("/dev/urandom must be readable");
        assert_eq!(a.len(), 16);
        assert_eq!(b.len(), 16);
        assert_ne!(a, b, "two cookies must not be equal");
        assert_ne!(a, [0u8; 16], "an all-zero cookie would be no cookie");
    }

    /// The hostname is never empty — an empty address field is an entry no client matches.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_authority_hostname_is_never_empty() {
        assert!(!local_hostname().is_empty());
    }

    /// The auth directory is `0700` and the file inside is `0600`, set at creation — plus it is
    /// removed again by `remove_auth_dir`, so a launch leaves nothing behind.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_auth_dir_is_private_and_goes_away_again() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("jack-xauth-test-{}", std::process::id()));
        let file = dir.join(XAUTHORITY_FILE);
        remove_auth_dir(&dir);
        mint_xauthority(&dir, &file, &[0x5Au8; 16]).expect("minting must succeed");

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "the auth directory must be private to us");
        assert_eq!(file_mode, 0o600, "the cookie file must be private to us");
        // The written file is a real entry, not zero bytes.
        assert!(std::fs::metadata(&file).unwrap().len() > 32);

        remove_auth_dir(&dir);
        assert!(!dir.exists(), "removal must take the directory down");
    }

    /// #828 L1: the directory name is unpredictable. Both the pid and the display number are
    /// observable, so given the same display the name must still vary with the cookie — otherwise
    /// another uid can pre-create the path and make our `create` fail with `AlreadyExists`.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_auth_dir_name_carries_a_suffix_from_the_cookie() {
        let a = auth_dir_for(99, &[0x00u8; 16]);
        let b = auth_dir_for(99, &[0xFFu8; 16]);
        assert_ne!(a, b, "the same pid and number must still name two paths");
        // The suffix is hex of the first eight cookie bytes.
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.ends_with(&"00".repeat(8)),
            "the dir name must end on the cookie's first eight bytes as hex: {name}"
        );
        // Same cookie, same name — so it is a function of the cookie, not of wall clock.
        assert_eq!(a, auth_dir_for(99, &[0x00u8; 16]));
    }

    /// #828 L2: a failure after the directory exists must not leave the `0700` dir behind. A
    /// pre-created file inside the dir makes the `create_new` open fail, so the mint fails after
    /// the directory exists — exactly the partial-failure shape the leak was.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_mint_leaves_no_auth_dir_behind() {
        let dir = std::env::temp_dir().join(format!("jack-xauth-leak-{}", std::process::id()));
        let file = dir.join(XAUTHORITY_FILE);
        remove_auth_dir(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        std::fs::write(&file, b"stale").expect("a pre-existing file");

        // The dir exists and the file exists, so `create_new` fails and the mint returns Err.
        let res = mint_xauthority(&dir, &file, &[0x11u8; 16]);
        assert!(
            res.is_err(),
            "a pre-existing file must fail the create_new open"
        );
        // And the caller-visible contract: a failed mint takes the directory down.
        assert!(
            !dir.exists(),
            "the 0700 dir must not survive a failed mint: {}",
            dir.display()
        );
    }

    /// A display number well clear of the ones a developer box really has, taken from a process-wide
    /// **cursor** so that an allocation is a reservation rather than an observation (#864 M3, #877 F2).
    ///
    /// Neither the derivation nor a walk over the host's files is enough on its own. The harness runs
    /// tests as parallel threads of one process, so two allocations made at the same moment both see
    /// a clean number and both take it — and two tests that share an offset collide even when they run
    /// one after the other (#877 F2). Every number handed out here is therefore a `fetch_add`, which
    /// two threads cannot both receive, and the offset survives only as the **seed** of the
    /// allocation that starts the sequence, which is all an offset can honestly be once the cursor
    /// owns it. A number is never released on drop: a number that has been used is the one most
    /// likely to still have litter at it.
    ///
    /// The walk past the host cannot be folded into that, because a real session at the number makes
    /// the bind fail `EADDRINUSE`, or the lock write fail `EACCES`, and `/tmp`'s sticky bit means the
    /// test cannot recover by unlinking a foreign uid's file. Each step of the walk is itself a
    /// `fetch_add` for the same reason: stepping over a taken number reserves it too, so a walker can
    /// never land on a number a neighbour is about to be handed.
    #[cfg(target_os = "linux")]
    fn scratch_number(offset: u32) -> u32 {
        use std::sync::atomic::{AtomicU32, Ordering};

        static CURSOR: AtomicU32 = AtomicU32::new(0);
        // Seed once, from the first caller's offset; a caller that loses the race keeps its offset
        // only as a guess and takes whatever the cursor gives it.
        let _ = CURSOR.compare_exchange(
            0,
            300 + (std::process::id() % 200) + offset,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        for _ in 0..200 {
            let n = CURSOR.fetch_add(1, Ordering::Relaxed);
            if !socket_path(n).exists() && !lock_path(n).exists() {
                return n;
            }
        }
        CURSOR.fetch_add(1, Ordering::Relaxed)
    }

    /// A scratch number plus the files a test left at it, cleaned up even when an assertion panics
    /// (#864 M2).
    ///
    /// Without this every assert between the write and the tail skips the cleanup, and the leftover
    /// lock names a *live* pid — so the next test's sweep deliberately keeps it and the litter
    /// outlives the run.
    #[cfg(target_os = "linux")]
    struct Scratch {
        number: u32,
        child: Option<std::process::Child>,
    }

    #[cfg(target_os = "linux")]
    impl Scratch {
        fn new(offset: u32) -> Self {
            Self {
                number: scratch_number(offset),
                child: None,
            }
        }

        /// Take ownership of a spawned server, so it is killed on the way out.
        fn adopt(&mut self, child: std::process::Child) {
            self.child = Some(child);
        }

        fn child(&mut self) -> &mut std::process::Child {
            self.child.as_mut().expect("a server was adopted")
        }

        /// Give the child up, for a caller that must consume it (e.g. `wait_with_output`).
        fn take_child(&mut self) -> Option<std::process::Child> {
            self.child.take()
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Scratch {
        fn drop(&mut self) {
            // Read before the child is given up: it is what `teardown_is_ours` compares the lock
            // against, and `take` below leaves nothing to ask (#910 F2).
            let me = self
                .child
                .as_ref()
                .map_or_else(std::process::id, std::process::Child::id);
            if let Some(mut child) = self.child.take() {
                child.kill().ok();
                child.wait().ok();
            }
            // Same rule as `PrivateDisplay`'s teardown (review F2): the tests share one `/tmp`, so
            // a fixture must not unlink a socket and lock a real server may have taken over.
            if teardown_is_ours(self.number, me) {
                let _ = std::fs::remove_file(lock_path(self.number));
                let _ = std::fs::remove_file(socket_path(self.number));
            }
        }
    }

    /// Leave a **stale socket** at `number` — a socket file with nothing listening on it.
    ///
    /// This is exactly what a leaked run leaves behind: binding creates the file, and Rust does not
    /// unlink it on drop, so the path survives with no server behind it.
    #[cfg(target_os = "linux")]
    fn leave_stale_socket(number: u32) {
        let path = socket_path(number);
        let leftover = std::os::unix::net::UnixListener::bind(&path)
            .unwrap_or_else(|e| panic!("binding {} must work: {e}", path.display()));
        drop(leftover);
        assert!(path.exists(), "the stale socket must survive its listener");
    }

    /// As [`leave_stale_socket`], but returns the number it actually got.
    ///
    /// `scratch_number` picks by existence check, which is a TOCTOU: the tests share one `/tmp`, and
    /// four rows running in parallel pick the same free number often enough that the bind fails
    /// (10 of 12 residual failures under load were this, not the assertion). Here the bind *is* the
    /// claim, so a number a neighbour took a moment ago is simply stepped over.
    #[cfg(target_os = "linux")]
    fn bind_scratch(offset: u32) -> (u32, std::os::unix::net::UnixListener) {
        for _ in 0..200 {
            let n = scratch_number(offset);
            match std::os::unix::net::UnixListener::bind(socket_path(n)) {
                Ok(listener) => return (n, listener),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
                Err(e) => panic!("binding {} must work: {e}", socket_path(n).display()),
            }
        }
        panic!("no free display number for offset {offset} after 200 tries");
    }

    /// [`leave_stale_socket`] that returns the number it actually got, so the number the caller
    /// then asserts on is one this row really holds rather than one it hoped for.
    #[cfg(target_os = "linux")]
    fn stale_socket(offset: u32) -> u32 {
        let (n, listener) = bind_scratch(offset);
        drop(listener);
        assert!(
            socket_path(n).exists(),
            "the stale socket must survive its listener"
        );
        n
    }

    /// A live pid that is genuinely an X server, for a lock the sweep must keep.
    ///
    /// This test process's own pid is no longer enough (#864 M1): a live pid whose exe is not an X
    /// server is a *reused* number, and the sweep now reclaims it. The server runs on `spare`'s own
    /// number, so `spare`'s `Drop` cleans up the socket, lock and child it leaves.
    #[cfg(target_os = "linux")]
    fn an_x_server_pid(spare: &mut Scratch) -> u32 {
        let child = std::process::Command::new(XVFB_BIN)
            .arg(format!(":{}", spare.number))
            .arg("-screen")
            .arg("0")
            .arg("640x480x24")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the spare Xvfb must spawn");
        let pid = child.id();
        spare.adopt(child);
        // `/proc/<pid>/exe` is still the *parent's* until the child execs, so wait for the swap
        // rather than racing it — otherwise the holder briefly looks like a non-X pid and is swept.
        let started = std::time::Instant::now();
        while holder_is_x_server(pid) != Some(true) {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "the spare Xvfb never became the holder of its own pid ({}s)",
                started.elapsed().as_secs()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        pid
    }

    /// A pid that is certainly not running, derived rather than guessed (#864 L5).
    ///
    /// The fixture used to hardcode `999999`, which is only dead while `pid_max` stays below it — on a
    /// host configured higher the number is live and the stance the test asserts inverts. `pid_max`
    /// itself is the last assignable pid, so one past it cannot be handed out.
    #[cfg(target_os = "linux")]
    fn certainly_dead_pid() -> u32 {
        let max = std::fs::read_to_string("/proc/sys/kernel/pid_max")
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
            .expect("pid_max must be readable for the dead-pid fixture");
        let candidate = max + 1;
        assert!(
            pid_is_dead_or_zombie(candidate),
            "the derived pid {candidate} must really be dead, or the fixture proves nothing"
        );
        candidate
    }

    /// A **zombie** child's pid: exited, and deliberately never waited for.
    ///
    /// The caller must hold the returned `Child` for as long as the pid must stay a zombie — dropping
    /// it is what reaps it. This is the state `kill(pid, 0)` cannot distinguish from a live server.
    #[cfg(target_os = "linux")]
    fn zombie_pid() -> (std::process::Child, u32) {
        let mut child = std::process::Command::new("/bin/true")
            .spawn()
            .expect("/bin/true must run");
        let pid = child.id();
        // Wait for it to exit without reaping it.
        for _ in 0..100 {
            if pid_is_dead_or_zombie_state(pid) {
                return (child, pid);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.try_wait().ok();
        panic!("pid {pid} never reached the zombie state");
    }

    /// Whether `pid` has exited but has not been reaped yet (state `Z`), without accepting a dead pid.
    #[cfg(target_os = "linux")]
    fn pid_is_dead_or_zombie_state(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            == Some("Z")
    }

    /// #857 THE test: the operator's exact shape. A display left by a killed server keeps its socket,
    /// and its lock names a **zombie**, so a plain liveness probe says the display is in use. Nobody
    /// is serving it, so it must be reclaimed — and a real `PrivateDisplay::start()` must then come up
    /// on that very number.
    ///
    /// Two details are what make this the test it claims to be (#864 H1/H2):
    ///
    /// * The lock is written **padded**, `{pid:10}`, which is the format `Xvfb` itself writes. A bare
    ///   `{pid}` lock is honoured by `Xvfb`'s own stale-lock handling and starts even with no sweep,
    ///   so the test written that way passed identically pre-#857 and proved nothing about the number
    ///   having been reclaimed.
    /// * The start goes through `start()`, not a hand-rolled connect loop, so `await_ready` — the
    ///   actual fix — is on the path. A hand-rolled loop keeps passing if `exists()` is put back.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_display_left_by_a_killed_server_is_reclaimed_and_startable_again() {
        let scratch = Scratch::new(0);
        let number = scratch.number;
        let (zombie, pid) = zombie_pid();

        leave_stale_socket(number);
        std::fs::write(lock_path(number), format!("{pid:10}\n"))
            .expect("the lock must be writable");

        // Precondition: the shape is the poisoning one — a zombie, not merely a dead pid.
        assert_eq!(
            lock_holder(number),
            Some(pid),
            "the lock must name the zombie before the sweep"
        );

        sweep_stale_displays();

        assert!(
            !lock_path(number).exists(),
            "the lock naming a zombie must be removed: {}",
            lock_path(number).display()
        );
        assert!(
            !socket_path(number).exists(),
            "the zombie's stale socket must be removed: {}",
            socket_path(number).display()
        );
        // Asserting only `!taken_display_numbers().contains(&number)` restates the two asserts above —
        // the sweep already removed both sources that set is derived from — and says nothing about
        // `choose_display_number`, which the reclaim exists to serve. Freeing a number the picker still
        // skips would reclaim nothing (#864 L4). The picker starts at the floor, so the fixture stands
        // in the numbers below this one; the scratch number is then what it must reach.
        let below: Vec<u32> = (OPERATOR_DISPLAY_FLOOR..number).collect();
        assert_eq!(
            choose_display_number(&below),
            number,
            "the picker must walk up to the reclaimed number and hand it out"
        );
        assert!(
            !taken_display_numbers().contains(&number),
            "and the reclaimed number must no longer be counted as taken"
        );

        // The real proof: a private display starts on that very number and `await_ready` accepts
        // it. Pre-#857 this died with "server already running", rc 1. Built by hand rather than via
        // `start()`, which picks the lowest free number — here the *reclaimed* number is the claim,
        // and going through `await_ready` keeps the readiness fix on the path (#864 H2).
        let xvfb = find_xvfb_in(std::env::var("PATH").ok().as_deref())
            .expect("Xvfb is required by this module and must be installed");
        let auth = fake_auth();
        let cmd = XvfbCommand::new(number, &auth);
        let stderr_path = std::env::temp_dir().join(format!("jack-xvfb-h1-{number}.log"));
        let stderr_file = std::fs::File::create(&stderr_path).expect("the stderr file is ours");
        let spawned = std::process::Command::new(&xvfb)
            .args(&cmd.args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(stderr_file))
            .spawn()
            .expect("Xvfb must spawn");
        let mut display = PrivateDisplay {
            child: spawned,
            number,
            stderr_path: stderr_path.clone(),
            auth_dir: std::env::temp_dir().join(format!("jack-xvfb-auth-h1-{number}")),
        };
        let ready = display.await_ready();
        if let Err(why) = &ready {
            let quoted = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            panic!("Xvfb must serve the reclaimed display :{number}: {why} / it said: {quoted}");
        }
        assert!(
            socket_is_served(number),
            "the display `await_ready` accepted must actually be served"
        );
        drop(display);
        let _ = std::fs::remove_file(&stderr_path);
        drop(zombie);
    }

    /// A lock naming a **live** server must survive the sweep, and a lock naming a plain **dead** pid
    /// must not: the sweep reclaims leaks without stealing a display somebody is using.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sweep_keeps_a_live_lock_and_clears_a_dead_one() {
        // Dead pid: certainly not running, and certainly not a zombie of this process.
        let dead = Scratch::new(1);
        leave_stale_socket(dead.number);
        std::fs::write(
            lock_path(dead.number),
            format!("{}\n", certainly_dead_pid()),
        )
        .expect("the lock must be writable");

        // Live pid: a server really running on a number of its own.
        let mut spare = Scratch::new(3);
        let live_pid = an_x_server_pid(&mut spare);
        let live = Scratch::new(2);
        leave_stale_socket(live.number);
        std::fs::write(lock_path(live.number), format!("{live_pid}\n"))
            .expect("the lock must be writable");

        sweep_stale_displays();

        assert!(
            !lock_path(dead.number).exists() && !socket_path(dead.number).exists(),
            "a lock naming a dead pid is a leak and must go"
        );
        assert!(
            lock_path(live.number).exists() && socket_path(live.number).exists(),
            "a lock naming a live pid belongs to a running display and must stay"
        );
        // And the live number is still avoided by a new launch.
        assert!(
            taken_display_numbers().contains(&live.number),
            "a display that survived the sweep must still count as taken"
        );
    }

    /// A stale lock and socket owned by **another uid** must survive the sweep (#864 M1).
    ///
    /// `/tmp` is shared, so another user's dead display is in the readdir too. Without the ownership
    /// gate the sweep unlinks it — and under a sticky `/tmp` the unlink of a foreign file can then fail
    /// silently while the socket beside it still goes. A fixture cannot `chown` without root, so every
    /// file it leaves is owned by this uid and a uid argument alone cannot stand in for a foreign owner;
    /// the *decision* is injected instead. Our own display sits in the same pass as the positive
    /// control, so a sweep that simply stopped deleting would not pass either.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sweep_leaves_a_display_owned_by_another_uid_alone() {
        // Held across setup and asserts: the fixture is really owned by this uid, so any concurrent
        // real sweep would delete it. Taken here rather than inside, because this test calls the
        // decision-taking entry point directly instead of `sweep_stale_displays`.
        let _serialised = sweep_serial();
        let foreign = Scratch::new(8);
        leave_stale_socket(foreign.number);
        std::fs::write(
            lock_path(foreign.number),
            format!("{}\n", certainly_dead_pid()),
        )
        .expect("the lock must be writable");

        let ours = Scratch::new(9);
        leave_stale_socket(ours.number);
        std::fs::write(
            lock_path(ours.number),
            format!("{}\n", certainly_dead_pid()),
        )
        .expect("the lock must be writable");

        // Precondition: both read as stale, so ownership is the only thing that can spare one.
        for number in [foreign.number, ours.number] {
            assert!(
                lock_is_stale(number),
                "fixture {number} must read as stale, or the test proves nothing"
            );
        }

        sweep_stale_displays_except(|lock| lock != lock_path(foreign.number));

        assert!(
            lock_path(foreign.number).exists() && socket_path(foreign.number).exists(),
            "another uid's display must not be swept, lock and socket both"
        );
        // Our own is reclaimed by the very same pass, so the test cannot pass on a no-op.
        assert!(
            !lock_path(ours.number).exists() && !socket_path(ours.number).exists(),
            "our own stale display must still be swept in the same pass"
        );
    }

    /// The teardown rule (#910 F2): a drop unlinks the socket and lock only while they are still
    /// this server's own.
    ///
    /// The number reserve is per process and the on-disk guards are consulted only when *choosing* a
    /// number, so nothing re-checks them at drop time: two Jack processes can each come to hold `:n`,
    /// and the second to drop unlinks the first's socket and lock while that server still runs.
    ///
    /// Three arms, because the rule has three. Ambiguity resolves to "leave it": an extra file costs
    /// a higher display number next time, an unlinked one strands a running server.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_teardown_only_unlinks_what_is_still_its_own() {
        let _serial = sweep_serial();
        let me = std::process::id();

        // Nothing at all: neither file names anybody, so neither one is a claim.
        let bare = Scratch::new(11);
        assert!(
            teardown_is_ours(bare.number, me),
            "with no socket and no lock there is nothing to steal, so both may go"
        );

        // A socket that still accepts: something serves this display, whoever holds it. This is the
        // second-Jack shape the rule exists for.
        let mut served = Scratch::new(12);
        let (served_number, listener) = bind_scratch(12);
        served.number = served_number;
        assert!(
            !teardown_is_ours(served.number, me),
            "a socket that answers belongs to a live server and must survive the unlink"
        );
        drop(listener);

        // A lock naming a live pid that is not us: `:n` is someone else's even with no socket. The
        // lock names our own pid while a *different* pid is passed as the dropper, which is exactly
        // the relation two Jack processes have to each other's files; no Xvfb is needed to stage it.
        let mut foreign = Scratch::new(13);
        foreign.number = stale_socket(13);
        std::fs::write(lock_path(foreign.number), format!("{me}\n"))
            .expect("the lock must be writable");
        assert!(
            !teardown_is_ours(foreign.number, me.wrapping_add(1)),
            "a lock naming a live pid that is not the dropper must be left alone"
        );

        // And a lock naming a dead pid is ours to reclaim — the ordinary state a moment after the
        // kill, which is why a dead holder must not read as "someone else's".
        //
        // #930: the holder is a child this row starts and then reaps, not `certainly_dead_pid()`.
        // That helper derived `pid_max + 1`, a number the kernel never handed out, so the fixture
        // only ever proved "a number with no /proc entry reads dead" — never that a pid a process
        // had actually owned reads dead once it is gone. The child supplies exactly that, and it
        // passes through the live arm first, so the two stances are the same number one reap apart.
        let mut held = Scratch::new(15);
        held.number = stale_socket(15);
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("/bin/sleep must run for the dead-holder fixture");
        let gone = child.id();
        // Adopted so a panic before the reap still kills and waits it.
        held.adopt(child);
        std::fs::write(lock_path(held.number), format!("{gone}\n"))
            .expect("the lock must be writable");
        assert!(
            !teardown_is_ours(held.number, me),
            "while the holder is alive its lock must be left alone (pid {gone})"
        );
        let mut child = held.take_child().expect("the fixture child was adopted");
        child.kill().ok();
        let _ = child.wait();
        // `kill` is not a promise that the number is already gone from /proc; wait for the entry to
        // disappear rather than racing the reap.
        for _ in 0..100 {
            if pid_is_dead_or_zombie(gone) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            pid_is_dead_or_zombie(gone),
            "the reaped child's pid {gone} must really be dead, or this fixture proves nothing"
        );
        let mut dead = Scratch::new(14);
        dead.number = stale_socket(14);
        std::fs::write(lock_path(dead.number), format!("{gone}\n"))
            .expect("the lock must be writable");
        assert!(
            teardown_is_ours(dead.number, me),
            "a lock whose holder is gone is this display's own leftover and must go"
        );
    }

    /// A lock that does not state a readable pid is **kept**, not swept: the failure direction has to
    /// be a leaked number, never a live display deleted from under its server (#864 H1).
    ///
    /// The two-line form is the historical X lock layout — pid, newline, hostname. Parsing the whole
    /// text as a pid made it unparseable, so it was judged stale and removed; only the first token is
    /// a pid.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unreadable_lock_is_kept_and_a_two_line_lock_is_read() {
        let empty = Scratch::new(5);
        leave_stale_socket(empty.number);
        std::fs::write(lock_path(empty.number), "").expect("the lock must be writable");

        let mut spare = Scratch::new(7);
        let live_pid = an_x_server_pid(&mut spare);
        let two_line = Scratch::new(6);
        leave_stale_socket(two_line.number);
        // A live pid in the historical two-line layout must parse, so the display is kept.
        std::fs::write(
            lock_path(two_line.number),
            format!("{live_pid}\nlocalhost\n"),
        )
        .expect("the lock must be writable");
        sweep_stale_displays();

        assert!(
            lock_path(empty.number).exists() && socket_path(empty.number).exists(),
            "an empty lock is unreadable and must be kept"
        );
        assert!(
            lock_path(two_line.number).exists() && socket_path(two_line.number).exists(),
            "a two-line lock naming a live pid must parse and be kept"
        );
        assert_eq!(
            lock_holder_from(&format!("{}\nlocalhost\n", std::process::id())),
            Some(std::process::id()),
            "the hostname line must not defeat the pid parse"
        );
    }

    /// `await_ready` must not accept a socket that merely **exists** (#864 H2).
    ///
    /// This is the half of #857 the suite never called: `start()` was the only caller and the H1 test
    /// went around it with a hand-rolled connect loop. A stale socket is present and the child is
    /// alive, so the connect keeps failing while `exists()` would return `Ok` on the first pass: the
    /// display is never served and the call must say so.
    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_refuses_a_socket_that_nothing_serves() {
        let mut scratch = Scratch::new(3);
        let number = scratch.number;
        leave_stale_socket(number);
        scratch.adopt(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .expect("/bin/sleep must run"),
        );
        let stderr_path = std::env::temp_dir().join(format!("jack-xvfb-ready-{number}.log"));
        let mut display = PrivateDisplay {
            child: scratch.take_child().expect("a child was adopted"),
            number,
            stderr_path: stderr_path.clone(),
            auth_dir: std::env::temp_dir().join(format!("jack-xvfb-auth-{number}")),
        };

        // The precondition the old code mistook for readiness.
        assert!(
            socket_path(number).exists(),
            "a stale socket is exactly the path `exists()` accepts"
        );
        let refused = display.await_ready();
        let _ = std::fs::remove_file(&stderr_path);
        let why = refused.expect_err("a socket nothing serves must not read as ready");
        assert!(
            why.contains("never listening") || why.contains("did not serve"),
            "the refusal must say the display never served, got: {why}"
        );
        // The child outlived the budget, so it must not be reported as having died.
        assert!(
            !why.contains("exited at once"),
            "the live child must not be reported dead, got: {why}"
        );
    }

    /// A timed-out start must shape the server's words exactly as a died start does (#877 F1).
    ///
    /// `quote_words` was extracted for `display_died_error` and, in the same refactor, the deadline
    /// branch was left interpolating the raw stderr — untrimmed, unbounded, unwrapped, and on an
    /// empty one "said: .", the cosmetic defect #864 L2 had already removed one branch over. The
    /// shaping must not depend on *which way* the start failed, so this exercises the real deadline
    /// branch through `await_ready` rather than calling a helper.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_timeout_shapes_the_servers_words_like_a_death_does() {
        let mut scratch = Scratch::new(13);
        let number = scratch.number;
        leave_stale_socket(number);
        scratch.adopt(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .expect("/bin/sleep must run"),
        );
        let stderr_path = std::env::temp_dir().join(format!("jack-xvfb-shape-{number}.log"));
        std::fs::write(
            &stderr_path,
            "_XSERVTransmkdir: ERROR\nfailed to bind\n(repeating)\na\nb\nc\nd\ne\nf\n",
        )
        .expect("the stderr file must be writable");
        let mut display = PrivateDisplay {
            child: scratch.take_child().expect("a child was adopted"),
            number,
            stderr_path: stderr_path.clone(),
            auth_dir: std::env::temp_dir().join(format!("jack-xvfb-auth-{number}")),
        };

        let refused = display.await_ready();
        let _ = std::fs::remove_file(&stderr_path);
        let why = refused.expect_err("a socket nothing serves must not read as ready");
        assert!(
            why.contains("(repeating) / a / b / c"),
            "the server's lines must be joined, not appended raw: {why}"
        );
        assert!(
            !why.contains("ERROR\n"),
            "no newline may survive into the one-line message: {why}"
        );
        assert!(
            !why.contains("d / e / f"),
            "the words must stay bounded to their first lines: {why}"
        );
    }

    /// A **live foreign server** must not mask our own child's death (#864 H3).
    ///
    /// A successful connect proves only that something listens on the number, never that it is ours.
    /// With the connect checked first, a foreign listener returns `Ok` while our `Xvfb` has already
    /// exited on "server already running" — and the browser is then pointed at a display holding a
    /// cookie we do not have. Reaping first reports the death and quotes the server's own words.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_dead_child_is_reported_even_while_another_server_serves_the_number() {
        let mut scratch = Scratch::new(4);
        let number = scratch.number;
        // A *live* listener: something is genuinely serving the number.
        let foreign = std::os::unix::net::UnixListener::bind(socket_path(number))
            .unwrap_or_else(|e| panic!("binding the foreign socket must work: {e}"));
        assert!(socket_is_served(number), "the foreign server must connect");
        // Our own child, already exited.
        scratch.adopt(
            std::process::Command::new("/bin/true")
                .spawn()
                .expect("/bin/true must run"),
        );
        for _ in 0..100 {
            if pid_is_dead_or_zombie_state(scratch.child().id()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let stderr_path = std::env::temp_dir().join(format!("jack-xvfb-h3-{number}.log"));
        std::fs::write(&stderr_path, "server already running\n").expect("the stderr file is ours");
        let mut display = PrivateDisplay {
            child: scratch.take_child().expect("a child was adopted"),
            number,
            stderr_path: stderr_path.clone(),
            auth_dir: std::env::temp_dir().join(format!("jack-xvfb-auth-h3-{number}")),
        };

        let refused = display.await_ready();
        let _ = std::fs::remove_file(&stderr_path);
        drop(foreign);
        let why = refused.expect_err("our dead child must outrank a foreign connect");
        assert!(
            why.contains("exited at once"),
            "the child's death must be reported, got: {why}"
        );
        assert!(
            why.contains("server already running"),
            "Xvfb's own words must be quoted, got: {why}"
        );
    }

    /// A number below the picker's floor is never swept, whatever its lock says (#864 H2).
    ///
    /// `:0` is the operator's own session and its lock normally belongs to another uid, so the number
    /// alone has to exclude it. Guarded on whether the host actually has a live `:0`, so a real
    /// session is never written over.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sweep_leaves_a_display_below_the_floor_alone() {
        if socket_is_served(0) {
            // A real session: the floor is what protects it, so probe the decision directly.
            assert!(
                choose_display_number(&existing_display_numbers()) > 0,
                "the picker must never hand out the operator's own :0"
            );
            return;
        }
        leave_stale_socket(0);
        std::fs::write(lock_path(0), format!("{}\n", certainly_dead_pid()))
            .expect("the lock must be writable");
        assert!(
            lock_holder(0).is_some_and(pid_is_dead_or_zombie),
            "the fixture must read as stale, or the test proves nothing"
        );

        sweep_stale_displays();

        let kept = lock_path(0).exists() && socket_path(0).exists();
        let _ = std::fs::remove_file(lock_path(0));
        let _ = std::fs::remove_file(socket_path(0));
        assert!(kept, "a stale-looking :0 must be kept, below the floor");
    }

    /// `pid_is_dead_or_zombie` answers all three cases, and the zombie one is the whole point: it
    /// must be true even though `kill(pid, 0)` would still succeed for it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_zombie_counts_as_dead_and_a_running_child_does_not() {
        let (mut zombie, pid) = zombie_pid();
        assert!(
            pid_is_dead_or_zombie(pid),
            "pid {pid} is a zombie and must count as dead"
        );

        let mut running = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("/bin/sleep must run");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !pid_is_dead_or_zombie(running.id()),
            "a running child must not count as dead"
        );
        running.kill().ok();
        running.wait().ok();
        // Waiting is what reaps it, so this closes the zombie out without moving the handle first.
        zombie.wait().ok();
    }

    /// `reap` reports the status of a child that has exited, and `None` while one still runs — a
    /// killed child that is never waited for stays a zombie, which is what poisoned the next launch.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_finished_child_is_reaped_and_a_running_one_is_not() {
        let mut finished = std::process::Command::new("/bin/true")
            .spawn()
            .expect("/bin/true must run");
        let mut status = None;
        for _ in 0..100 {
            if let Some(got) = reap(&mut finished) {
                status = Some(got);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(status.is_some(), "an exited child must be reaped");
        assert!(status.is_some_and(|s| s.success()), "and its status kept");

        let mut running = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("/bin/sleep must run");
        assert!(
            reap(&mut running).is_none(),
            "a running child is not reaped"
        );
        running.kill().ok();
        running.wait().ok();
    }

    /// The failure text carries the server's own words, because "never answered" hides the reason.
    ///
    /// Only the first lines are quoted: a long Xvfb complaint must not turn the tool error into a
    /// wall the model has to parse.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_failure_text_quotes_xvfbs_own_error() {
        let mut child = std::process::Command::new("/bin/false")
            .spawn()
            .expect("/bin/false must run");
        // `/bin/false` exits immediately but not synchronously with `spawn`, so give it a moment.
        let mut status = None;
        for _ in 0..100 {
            status = reap(&mut child);
            if status.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(status.is_some(), "the child must be reapable");

        let text = display_died_error(
            42,
            status,
            "_XSERVTransSocketUNIXCreateListener: failed\nserver already running\n",
        );
        assert!(
            text.contains("server already running"),
            "the server's own words must reach the caller: {text}"
        );
        assert!(
            text.contains(":42") && text.contains(XVFB_BIN),
            "the display number and binary must be named: {text}"
        );
        // Neither forbidden fallback may be presented as having happened. Both messages *end* by
        // naming headless, so `contains("headless")` alone holds for any output (#864 L9) — the
        // assertion has to be on the negation that says the fallback did not happen.
        assert!(
            text.contains("force it headless"),
            "the no-headless rule must be stated as a prohibition: {text}"
        );

        let silent = display_died_error(43, None, "   ");
        assert!(
            silent.contains("printed nothing"),
            "a silent death must say so rather than quote blanks: {silent}"
        );
        assert!(
            silent.contains("went away"),
            "an unknown status must be described, not guessed: {silent}"
        );
    }

    /// #877 F1: the deadline message must shape the server's words exactly as the death message does.
    ///
    /// The refactor that introduced `quote_words` applied it to one caller and left the deadline
    /// branch interpolating the raw stderr — untrimmed, unbounded, unwrapped, and with an empty
    /// stderr it said "said: .", which is the very defect #864 L2 had removed one branch over.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_timeout_text_shapes_the_servers_words_the_same_way() {
        let socket = socket_path(77);
        let noisy = "_XSERVTransmkdir: ERROR\nfailed to bind\n(repeating)\na\nb\nc\nd\ne\nf\n";
        let text = display_timeout_error(77, 10, &socket, noisy);
        assert!(
            text.contains("(repeating) / a / b / c"),
            "the lines must be joined, not appended raw: {text}"
        );
        assert!(
            !text.contains("ERROR\n"),
            "no newline may survive into the one-line message: {text}"
        );
        assert!(
            text.contains(":77") && text.contains("10s") && text.contains(XVFB_BIN),
            "the number, the budget and the binary must be named: {text}"
        );
        assert!(
            text.contains("force it headless"),
            "the fallback must still be stated as a prohibition: {text}"
        );

        let silent = display_timeout_error(78, 10, &socket, "   \n");
        assert!(
            silent.contains("printed nothing"),
            "a silent deadline must say so rather than quote blanks: {silent}"
        );
    }

    /// #877 F2: a scratch number must be RESERVED by the allocator, not merely observed free.
    ///
    /// The harness runs tests as parallel threads of one process, so two allocations made at the same
    /// moment both see a clean number and take it — and two tests that share an offset then collide.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_scratch_number_is_reserved_and_not_merely_observed() {
        let first = Scratch::new(3);
        let second = Scratch::new(3);
        assert_ne!(
            first.number, second.number,
            "two allocations on the same offset must not share a number"
        );
    }

    /// #877 F2: the reservation must hold under concurrency, not only in a sequence.
    ///
    /// This is the form the finding was actually reported in: an allocator that only *observes* `/tmp`
    /// hands every thread the same clean number, because none of them has created a file yet when the
    /// others probe. Only a number taken from a shared cursor, which two threads cannot both receive,
    /// closes it — so the allocations are released together by a barrier rather than one after another.
    #[cfg(target_os = "linux")]
    #[test]
    fn concurrent_scratch_allocations_do_not_collide() {
        const THREADS: usize = 8;
        let gate = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let numbers: Vec<u32> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let gate = std::sync::Arc::clone(&gate);
                    scope.spawn(move || {
                        gate.wait();
                        Scratch::new(3).number
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("an allocation thread must not panic"))
                .collect()
        });
        let unique: std::collections::BTreeSet<u32> = numbers.iter().copied().collect();
        assert_eq!(
            unique.len(),
            THREADS,
            "every one of {THREADS} simultaneous allocations must get its own number, got {numbers:?}"
        );
        assert!(
            numbers.iter().all(|&n| n >= 300),
            "the cursor must start clear of a real box's displays, got {numbers:?}"
        );
    }

    /// #877 F2: the offset is a **hint**, the cursor is the number, so an allocation never steps back.
    ///
    /// A reservation that merely blacklists what this process has already taken still derives the
    /// number from the caller's offset, so a lower offset issued *later* gets a *lower* number — the
    /// sequence zig-zags through the range and an allocation can be handed a number a previous
    /// allocation passed over. With a cursor the numbers come from one monotone sequence, so a later
    /// allocation is always above every earlier one whatever offset it names.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_scratch_allocation_never_steps_back_to_a_later_offset() {
        let high = Scratch::new(150);
        let low = Scratch::new(0);
        assert!(
            low.number > high.number,
            "an allocation after another must come from further up the cursor, not back down its \
             offset: {} then {}",
            high.number,
            low.number
        );
    }

    /// #877 F3: a symlinked lock must still be FOLLOWED, so its dead display is reclaimed.
    ///
    /// Gating the read on `is_file()` is false for a symlink, which made the holder unknown and the
    /// display kept forever — a leak against the `read_to_string` it replaced — while `lock_uid` still
    /// described unlinking "the link it is", so the two disagreed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_symlinked_lock_is_followed_so_its_display_is_still_swept() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(11);
        leave_stale_socket(scratch.number);
        let target = std::path::PathBuf::from(format!(
            "/tmp/.X{}-lock-target-{}",
            scratch.number,
            std::process::id()
        ));
        std::fs::write(&target, format!("{}\n", certainly_dead_pid()))
            .expect("the symlink target must be writable");
        std::os::unix::fs::symlink(&target, lock_path(scratch.number))
            .expect("the lock symlink must be creatable");
        assert!(
            lock_path(scratch.number).is_symlink(),
            "precondition: the lock must be a symlink"
        );

        sweep_stale_displays_except(|lock| lock == lock_path(scratch.number));

        assert!(
            !lock_path(scratch.number).exists(),
            "a symlinked stale lock names a leak and must be reclaimed, the link itself"
        );
        let _ = std::fs::remove_file(&target);
    }

    /// #877 F4: a lock whose NAME is an odd spelling must be swept at that name.
    ///
    /// `display_number_from` strips `0x`, so `.X0x<n>-lock` is read as number `n` — but every path
    /// was then re-derived as `.X<n>-lock`, which does not exist, so the holder was unknown, the lock
    /// kept for ever, and its socket still counted. Carrying the scanned path to the read and the
    /// unlink closes the leak L6 named.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_is_read_and_unlinked_at_the_name_it_was_scanned_at() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(12);
        let odd = std::path::PathBuf::from(format!("/tmp/.X0x{}-lock", scratch.number));
        leave_stale_socket(scratch.number);
        std::fs::write(&odd, format!("{}\n", certainly_dead_pid()))
            .expect("the odd-named lock must be writable");
        assert!(
            !lock_path(scratch.number).exists(),
            "precondition: only the odd-named lock exists, not the canonical one"
        );

        // Take everything: the gate is now fed the SCANNED path, and this fixture deliberately has no
        // canonical sibling, so a `lock == lock_path(number)` comparison answers "not ours" for the
        // very file the sweep is standing on. The uid gate has its own row through the real one,
        // `probe_odd_named_lock_through_the_real_uid_gate`.
        sweep_stale_displays_except(|_| true);

        assert!(
            !odd.exists(),
            "the lock must be swept at the name it was scanned at, not left behind"
        );
    }

    /// #903 v2 (the row the F4 test was missing): the ownership gate must read the **scanned** path.
    ///
    /// The test above injects its own decision, so it never runs `lock_uid` at all and passed while
    /// production gate-kept on `/tmp/.X<n>-lock` — a file an odd spelling does not re-derive. Here the
    /// odd lock has NO canonical sibling, exactly as in production, and the sweep runs its real gate:
    /// `lock_uid` stats a file that does not exist, answers `None`, and the dead lock is skipped for
    /// ever. That is the permanent leak F4 existed to close, one layer below where F4 fixed it.
    ///
    /// No `sweep_serial()` here: `sweep_stale_displays` takes it itself under `cfg(test)`, and an
    /// outer guard would deadlock on the inner one.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_odd_named_lock_through_the_real_uid_gate() {
        let scratch = Scratch::new(13);
        let odd = std::path::PathBuf::from(format!("/tmp/.X0x{}-lock", scratch.number));
        leave_stale_socket(scratch.number);
        std::fs::write(&odd, format!("{}\n", certainly_dead_pid()))
            .expect("the odd-named lock must be writable");
        assert!(
            !lock_path(scratch.number).exists(),
            "precondition: no canonical sibling, so the gate can only answer for a missing file"
        );

        sweep_stale_displays();

        assert!(
            !odd.exists(),
            "a dead odd-named lock of ours must be swept through the real gate, not skipped"
        );
        assert!(
            !socket_path(scratch.number).exists(),
            "its socket goes with it, or the display is left half reclaimed"
        );
        let _ = std::fs::remove_file(&odd);
    }

    /// #903 v2 Q1 sibling: the gate answers for the file it REMOVES, not for a sibling of that number.
    ///
    /// A fixture cannot `chown`, so the foreign owner is injected **by path**: the odd lock is declared
    /// foreign while the canonical sibling of the same number counts as ours. On the old number-keyed
    /// gate the sibling's owner decided for the odd file and the foreign one was removed. The sibling's
    /// lock is left unparseable, so it is not stale and is not itself swept — that keeps the socket in
    /// place and makes the odd lock's survival the only thing under test.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_odd_lock_moved_by_its_canonical_siblings_owner() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(14);
        let odd = std::path::PathBuf::from(format!("/tmp/.X0x{}-lock", scratch.number));
        leave_stale_socket(scratch.number);
        std::fs::write(&odd, format!("{}\n", certainly_dead_pid()))
            .expect("the odd-named lock must be writable");
        std::fs::write(lock_path(scratch.number), "not-a-pid\n")
            .expect("the canonical sibling must be writable");
        assert!(
            !lock_is_stale_at(&lock_path(scratch.number)),
            "precondition: the sibling must not be stale, or it would take the socket with it"
        );

        sweep_stale_displays_except(|lock| {
            if lock == odd {
                false
            } else {
                lock_uid_at(lock) == Some(our_uid())
            }
        });

        assert!(
            odd.exists(),
            "a foreign odd-named lock must be spared even though its number belongs to us"
        );
        assert!(
            socket_path(scratch.number).exists(),
            "and its socket must stay: nothing else in this pass removed the lock"
        );
        let _ = std::fs::remove_file(&odd);
    }

    /// #903 v2 Q2: a lock symlinked to a foreign file is READ, the LINK removed, the target kept.
    ///
    /// `lock_holder_at` follows the link, `lock_uid_at` does not — the split is deliberate, since the
    /// link is what gets unlinked. A `metadata` on the link here would spare a link whose target owner
    /// has nothing to do with it; the target must survive because only the link is removed.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_symlinked_lock_to_a_foreign_file_is_read_not_deleted() {
        let scratch = Scratch::new(15);
        let target = std::path::PathBuf::from(format!(
            "/tmp/.X{}-lock-target-903-{}",
            scratch.number,
            std::process::id()
        ));
        leave_stale_socket(scratch.number);
        std::fs::write(&target, format!("{}\n", certainly_dead_pid()))
            .expect("the stand-in target must be writable");
        std::os::unix::fs::symlink(&target, lock_path(scratch.number))
            .expect("the lock symlink must be creatable");

        sweep_stale_displays();

        assert!(
            !lock_path(scratch.number).exists(),
            "the link is the lock and must be swept"
        );
        assert!(
            target.exists(),
            "the link's TARGET is not the lock and must be kept"
        );
        let _ = std::fs::remove_file(&target);
    }

    /// #903 v2 Q3: a fifo lock must not hang the sweep — a `mkfifo`'d `.X<n>-lock` with no writer.
    ///
    /// `read_to_string` on it blocks with no timeout, inside the sweep, so every later launch hangs
    /// behind it. `lock_holder_at` gates on `metadata().is_file()` before the `open`. A fifo is also
    /// not stale, so it must be KEPT as well as returned from.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_fifo_lock_does_not_block_the_sweep() {
        let scratch = Scratch::new(16);
        let fifo = lock_path(scratch.number);
        leave_stale_socket(scratch.number);
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo must run");
        assert!(
            made.success(),
            "precondition: the fifo lock must be created"
        );

        let started = std::time::Instant::now();
        sweep_stale_displays();

        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the sweep blocked on the fifo for {:?}",
            started.elapsed()
        );
        assert!(fifo.exists(), "a fifo lock is not stale and must be kept");
    }

    /// #903 v2 Q3: the same for a lock symlinked to a fifo — `metadata` follows, so the `is_file`
    /// gate has to reject it on the TARGET rather than the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_symlink_to_fifo_does_not_block() {
        let scratch = Scratch::new(17);
        let target = std::path::PathBuf::from(format!(
            "/tmp/.X{}-lock-fifo-903-{}",
            scratch.number,
            std::process::id()
        ));
        leave_stale_socket(scratch.number);
        let made = std::process::Command::new("mkfifo")
            .arg(&target)
            .status()
            .expect("mkfifo must run");
        assert!(
            made.success(),
            "precondition: the fifo target must be created"
        );
        std::os::unix::fs::symlink(&target, lock_path(scratch.number))
            .expect("the lock symlink must be creatable");

        let started = std::time::Instant::now();
        sweep_stale_displays();

        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the sweep blocked on the symlink-to-fifo for {:?}",
            started.elapsed()
        );
        assert!(
            lock_path(scratch.number).exists(),
            "the link points at a fifo, so it is not stale and must be kept"
        );
        let _ = std::fs::remove_file(&target);
    }

    /// #903 v3, EARLY window: a peer sweeper takes the lock before the staleness read.
    ///
    /// `lock_is_stale_at` answers `false` for a file that has vanished, exactly as it does for a live
    /// display, so a lock removed between the directory scan and the read used to `continue` — and
    /// because the scan enumerates *locks*, that number never came back to a later sweep, so the
    /// socket was stranded for ever. A display with no lock is the certainty case: nobody holds it.
    ///
    /// The peer is injected through the gate, which is the call that runs between the scan and the
    /// staleness read: it removes the lock and returns "ours" as if it had read one.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_socket_goes_when_a_peer_sweeper_took_the_lock_before_the_staleness_check() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(18);
        let lock = lock_path(scratch.number);
        leave_stale_socket(scratch.number);
        std::fs::write(&lock, format!("{}\n", certainly_dead_pid()))
            .expect("the stale lock must be writable");
        assert!(
            !socket_is_served(scratch.number),
            "precondition: nothing may answer on the socket"
        );

        sweep_stale_displays_except(|path| {
            if path == lock.as_path() {
                let _ = std::fs::remove_file(path);
            }
            true
        });

        assert!(!lock.exists(), "precondition: the peer took the lock");
        assert!(
            !socket_path(scratch.number).exists(),
            "a socket whose lock is gone must still be reclaimed, not stranded"
        );
    }

    /// #903 v3, LATE window: a peer sweeper wins the unlink race, so ours answers `ENOENT`.
    ///
    /// `remove_file` answering `is_ok() == false` on a file that has *already gone* is the one case
    /// where the display is certainly dead and the socket is certainly rubbish, so gating the socket
    /// on the unlink result kept it — the regression v3 introduced. The gate is called a second time
    /// immediately before the unlink, so advancing the lock at that second call sites the peer
    /// between the staleness re-check and our own call.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_socket_goes_when_a_peer_sweeper_wins_the_unlink_race() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(19);
        let lock = lock_path(scratch.number);
        leave_stale_socket(scratch.number);
        std::fs::write(&lock, format!("{}\n", certainly_dead_pid()))
            .expect("the stale lock must be writable");
        let gates = std::cell::Cell::new(0_u32);

        sweep_stale_displays_except(|path| {
            if path == lock.as_path() {
                gates.set(gates.get() + 1);
                if gates.get() == 2 {
                    let _ = std::fs::remove_file(path);
                }
            }
            true
        });

        assert!(
            gates.get() >= 2,
            "precondition: the ownership gate must be reached again before the unlink, got {}",
            gates.get()
        );
        assert!(!lock.exists(), "precondition: the peer took the lock");
        assert!(
            !socket_path(scratch.number).exists(),
            "an unlink that lost the race to a peer must not strand the socket"
        );
    }

    /// #903 v3: a lock that SURVIVED keeps its socket, so a display is never left lock-without-socket.
    ///
    /// On sticky `/tmp` an unprivileged unlink of a foreign lock fails `EPERM`, which is the ordinary
    /// way a lock survives. It is injected the same way as the foreign-owner row: the first gate
    /// answers "ours" so the sweep proceeds, and the re-check answers "not ours" for the same path as
    /// a lock replaced in that window would, so no unlink is attempted and the lock is still there.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_socket_stays_when_the_lock_survives_a_refused_unlink() {
        let _serialised = sweep_serial();
        let scratch = Scratch::new(20);
        let lock = lock_path(scratch.number);
        leave_stale_socket(scratch.number);
        std::fs::write(&lock, format!("{}\n", certainly_dead_pid()))
            .expect("the stale lock must be writable");
        let gates = std::cell::Cell::new(0_u32);

        // Ours at the first gate, foreign at the re-check — the refused-`EPERM` shape without root.
        sweep_stale_displays_except(|path| {
            if path == lock.as_path() {
                gates.set(gates.get() + 1);
                return gates.get() < 2;
            }
            true
        });

        assert!(
            gates.get() >= 2,
            "precondition: the re-check must be reached, got {}",
            gates.get()
        );
        assert!(
            lock.exists(),
            "precondition: the lock must be the thing that survives"
        );
        assert!(
            socket_path(scratch.number).exists(),
            "a surviving lock still names a display, so its socket must stay beside it"
        );
    }
}
