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

/// The display number to use, given the numbers already taken.
///
/// Picks the lowest free number from 99 upward. Starting high avoids colliding with a developer's
/// own `:0`/`:1` sessions, and checking before starting means a busy display number is skipped
/// rather than becoming a start failure.
#[must_use]
pub fn choose_display_number(taken: &[u32]) -> u32 {
    let mut n = 99;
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
        let taken = taken_display_numbers();
        let number = choose_display_number(&taken);
        // #811: the cookie and its file are minted before the server starts, because the server
        // must be given `-auth` on the command line. A failure here is fatal to the launch: a
        // display without `-auth` is the very defect this closes, so there is no authless fallback.
        // #828 L1: the cookie is drawn FIRST, because the directory name is derived from it — so an
        // observer who can read `/proc` (the pid) and knows the lowest free display number still
        // cannot predict the path and pre-create it.
        let cookie = random_cookie().map_err(|e| {
            format!("WebSearch could not read /dev/urandom for the private display's cookie: {e}")
        })?;
        let auth_dir = auth_dir_for(number, &cookie);
        let auth_file = auth_dir.join(XAUTHORITY_FILE);
        let auth = mint_xauthority(&auth_dir, &auth_file, &cookie).map_err(|e| {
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
        // #857: Xvfb's own stderr was thrown away (`Stdio::null`), so a display that refused to
        // start said why to nobody and the caller only ever saw a timeout. Send it to a file in the
        // private auth directory, which is ours and outlives the spawn long enough to quote.
        let stderr_path = auth_dir.join(XVFB_STDERR_FILE);
        let stderr_file = std::fs::File::create(&stderr_path).map_err(|e| {
            remove_auth_dir(&auth_dir);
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
    /// The child is also checked every pass, so a display that dies is reported in the first moments
    /// with `Xvfb`'s own stderr, rather than after the whole budget as "never answered".
    #[cfg(target_os = "linux")]
    fn await_ready(&mut self) -> Result<(), String> {
        let socket = socket_path(self.number);
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_secs(10);
        while started.elapsed() < budget {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return Ok(());
            }
            if let Some(status) = reap(&mut self.child) {
                let stderr = std::fs::read_to_string(&self.stderr_path).unwrap_or_default();
                return Err(display_died_error(self.number, Some(status), &stderr));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // A last look: the child may have exited between the final reap and the deadline.
        if let Some(status) = reap(&mut self.child) {
            let stderr = std::fs::read_to_string(&self.stderr_path).unwrap_or_default();
            return Err(display_died_error(self.number, Some(status), &stderr));
        }
        let stderr = std::fs::read_to_string(&self.stderr_path).unwrap_or_default();
        let words = stderr.trim();
        Err(format!(
            "WebSearch started its private display on :{} but it did not serve within {}s \
             ({} was never listening). {XVFB_BIN} said: {}. The browser was not started, because \
             running it without the private display would either show it to you or force it \
             headless.",
            self.number,
            budget.as_secs(),
            socket.display(),
            if words.is_empty() {
                "(it printed nothing)"
            } else {
                words
            }
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn await_ready(&self) -> Result<(), String> {
        Ok(())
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
        remove_auth_dir(&self.auth_dir);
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
            name.strip_prefix('X')?.parse().ok()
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

/// The display numbers a lock file claims, whether or not anything is serving them.
///
/// Read as well as the sockets: a lock outlives its server exactly as a socket does, and picking
/// only from sockets would let a launch land on a number whose lock still names someone (#857).
#[cfg(target_os = "linux")]
#[must_use]
fn locked_display_numbers() -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/tmp") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            name.strip_prefix(".X")?.strip_suffix("-lock")?.parse().ok()
        })
        .collect()
}

/// The pid a lock names, if it names one at all.
#[cfg(target_os = "linux")]
fn lock_holder(number: u32) -> Option<u32> {
    std::fs::read_to_string(lock_path(number))
        .ok()?
        .trim()
        .parse()
        .ok()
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
/// Both files are unlinked rather than overwritten: `Xvfb` writes its lock `0444`, so a write in
/// place fails `EACCES` for the unprivileged user that owns it.
#[cfg(target_os = "linux")]
fn sweep_stale_displays() {
    for number in locked_display_numbers() {
        let stale = lock_holder(number).is_none_or(pid_is_dead_or_zombie);
        if stale {
            let _ = std::fs::remove_file(lock_path(number));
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
    let words = stderr.trim();
    let words = if words.is_empty() {
        "(it printed nothing)".to_string()
    } else {
        words.lines().take(6).collect::<Vec<_>>().join(" / ")
    };
    format!(
        "WebSearch started its private display on :{number} but {how}, before it served anything. \
         {XVFB_BIN} said: {words}. The browser was not started, because running it without the \
         private display would either show it to you or force it headless."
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

    /// A display number well clear of the ones a developer box really has, derived per test so two
    /// tests in the same run cannot collide.
    #[cfg(target_os = "linux")]
    fn scratch_number(offset: u32) -> u32 {
        300 + (std::process::id() % 200) + offset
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
        (&mut child).try_wait().ok();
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
    /// is serving it, so it must be reclaimed — and `Xvfb` must then start on that same number.
    ///
    /// The second half is the part that matters: sweeping alone would pass while the number stayed
    /// avoided. It asserts `Xvfb` itself accepts the number afterwards, which is the behaviour the
    /// issue is about (`server already running`, rc 1).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_display_left_by_a_killed_server_is_reclaimed_and_startable_again() {
        let Some(xvfb) = find_xvfb_in(std::env::var("PATH").ok().as_deref()) else {
            panic!("Xvfb is required by this module and must be installed");
        };
        let number = scratch_number(0);
        let (zombie, pid) = zombie_pid();

        leave_stale_socket(number);
        std::fs::write(lock_path(number), format!("{pid}\n")).expect("the lock must be writable");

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
        assert!(
            !taken_display_numbers().contains(&number),
            "the reclaimed number must no longer be offered up as taken"
        );

        // The real proof: Xvfb starts on it. Pre-#857 this died with "server already running".
        let auth = fake_auth();
        let cmd = XvfbCommand::new(number, &auth);
        let mut start = std::process::Command::new(&xvfb);
        start
            .args(&cmd.args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        let mut child = start.spawn().expect("Xvfb must spawn");
        let mut connected = false;
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(socket_path(number)).is_ok() {
                connected = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let status = child.try_wait().ok().flatten();
        if !connected {
            let err = child.wait_with_output().expect("reaping Xvfb");
            let text = String::from_utf8_lossy(&err.stderr);
            panic!("Xvfb must serve the reclaimed display :{number}, said: {text}");
        }
        assert!(
            status.is_none() || status.is_some_and(|s| s.success()),
            "Xvfb must still be running on the reclaimed display"
        );

        for _ in 0..40 {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child.kill().ok();
        child.wait().ok();
        let _ = std::fs::remove_file(lock_path(number));
        let _ = std::fs::remove_file(socket_path(number));
        drop(zombie);
        child.wait().ok();
    }

    /// A lock naming a **live** server must survive the sweep, and a lock naming a plain **dead** pid
    /// must not: the sweep reclaims leaks without stealing a display somebody is using.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sweep_keeps_a_live_lock_and_clears_a_dead_one() {
        // Dead pid: certainly not running, and certainly not a zombie of this process.
        let dead = scratch_number(1);
        leave_stale_socket(dead);
        std::fs::write(lock_path(dead), "999999\n").expect("the lock must be writable");

        // Live pid: this very test process.
        let live = scratch_number(2);
        leave_stale_socket(live);
        std::fs::write(lock_path(live), format!("{}\n", std::process::id()))
            .expect("the lock must be writable");

        sweep_stale_displays();

        assert!(
            !lock_path(dead).exists() && !socket_path(dead).exists(),
            "a lock naming a dead pid is a leak and must go"
        );
        assert!(
            lock_path(live).exists() && socket_path(live).exists(),
            "a lock naming a live pid belongs to a running display and must stay"
        );
        // And the live number is still avoided by a new launch.
        assert!(
            taken_display_numbers().contains(&live),
            "a display that survived the sweep must still count as taken"
        );

        let _ = std::fs::remove_file(lock_path(dead));
        let _ = std::fs::remove_file(socket_path(dead));
        let _ = std::fs::remove_file(lock_path(live));
        let _ = std::fs::remove_file(socket_path(live));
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
        // Neither forbidden fallback may be presented as having happened.
        assert!(
            text.contains("headless"),
            "the no-headless rule still holds"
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
}
