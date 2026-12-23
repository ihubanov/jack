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
        // Taken = sockets that already exist under /tmp/.X11-unix, which is where a running X
        // server leaves them. This is how a real X session is detected without touching $DISPLAY.
        // The number is also *reserved* against this process's own launches, because the socket
        // only appears once Xvfb is up: two searches starting together would otherwise both see
        // the number as free (#833).
        let number = reserve_display_number();
        // #811: the cookie and its file are minted before the server starts, because the server
        // must be given `-auth` on the command line. A failure here is fatal to the launch: a
        // display without `-auth` is the very defect this closes, so there is no authless fallback.
        let auth_dir = auth_dir_for(number);
        let auth_file = auth_dir.join(XAUTHORITY_FILE);
        let auth = mint_xauthority(&auth_dir, &auth_file).map_err(|e| {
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
        let child = display_cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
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
        let display = Self {
            child,
            number,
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

    /// Wait until the display's socket is actually **served**, so a browser started immediately
    /// after is not racing a server that has not bound yet.
    ///
    /// `exists()` is not enough (#833): the socket file outlives the server that bound it, so a
    /// stale `/tmp/.X11-unix/X<n>` from a killed run answers "ready" and the browser is launched
    /// onto a dead display. Connecting succeeds only while something is listening.
    #[cfg(target_os = "linux")]
    fn await_ready(&self) -> Result<(), String> {
        let socket = socket_path(self.number);
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_secs(10);
        while started.elapsed() < budget {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err(format!(
            "WebSearch started its private display on :{} but it did not become ready within {}s \
             ({} never appeared). The browser was not started, because running it without the \
             private display would either show it to you or force it headless.",
            self.number,
            budget.as_secs(),
            socket.display()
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
        // Reap BEFORE unlinking: a server that is still up can recreate its socket, and a
        // SIGKILLed `Xvfb` never unlinks it on the way out.
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(5) {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        // #811: after the kill, so nothing is left holding a cookie path into a directory that has
        // gone. The cookie is per-launch and worth nothing once the server is dead.
        #[cfg(target_os = "linux")]
        {
            remove_auth_dir(&self.auth_dir);
            // #833: the socket and the lock name THIS server, so they go with it. Without this the
            // number stays "taken" for good — `existing_display_numbers` counts sockets, so a leak
            // walks the counter up the whole run of a test binary (measured: 34 stale sockets and
            // 0 live servers on the build host, one leaked per launch).
            let _ = std::fs::remove_file(socket_path(self.number));
            let _ = std::fs::remove_file(lock_path(self.number));
            release_display_number(self.number);
        }
    }
}

/// The private auth directory for display `n` (#811).
///
/// Named by pid as well as number so two Jack sessions on this host cannot land on the same
/// directory, even if they raced to the same display number before either bound a socket.
///
/// Same-pid racers are kept apart by [`reserve_display_number`]: two searches in one process would
/// otherwise both see the number as free and the second `mint_xauthority` would fail `EEXIST`
/// (#833). The counter in the leaf is the belt to that brace — a number can be released and reused
/// within one process, and a leftover directory from a crashed run must never fail a launch.
#[cfg(target_os = "linux")]
#[must_use]
fn auth_dir_for(n: u32) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("jack-xauth-{}-{n}-{seq}", std::process::id()))
}

/// The socket an X server for `number` binds. Host-wide, because clients reach it by number.
#[cfg(target_os = "linux")]
#[must_use]
fn socket_path(number: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/.X11-unix/X{number}"))
}

/// The lock file `Xvfb` holds for as long as a server on `number` is up.
#[cfg(target_os = "linux")]
#[must_use]
fn lock_path(number: u32) -> PathBuf {
    std::env::temp_dir().join(format!(".X{number}-lock"))
}

/// Display numbers this process is currently using, so a racer never picks one already taken.
#[cfg(target_os = "linux")]
static RESERVED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Reserve a display number against both the live sockets and this process's own launches.
///
/// `existing_display_numbers` alone is racy *inside one process*: the socket only appears once
/// `Xvfb` has started, so two threads starting at the same moment both see the number as free and
/// both choose it — the second then fails on the shared socket and on the auth directory. Holding
/// the reservation from the choice to the `Drop` is what makes the choice exclusive.
#[cfg(target_os = "linux")]
fn reserve_display_number() -> u32 {
    let mut reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    let mut taken = existing_display_numbers();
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
#[cfg(target_os = "linux")]
fn mint_xauthority(dir: &Path, file: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    let cookie = random_cookie()?;
    let bytes = xauthority_entry(&cookie, &local_hostname());
    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    handle.write_all(&bytes)?;
    Ok(file.to_path_buf())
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
    /// Needs `xdpyinfo` (x11-utils) and `Xvfb` (from `find_xvfb_in`, the module's own search). A
    /// host without `xdpyinfo` cannot judge the display at all, so the test says so and passes
    /// rather than reporting a green it did not earn.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unauthenticated_client_is_refused_and_an_authenticated_one_attaches() {
        let Some(xdpyinfo) = find_on_path("xdpyinfo") else {
            eprintln!(
                "SKIPPED an_unauthenticated_client_is_refused_and_an_authenticated_one_attaches: \
                 `xdpyinfo` is not on PATH (install x11-utils) — the display was not probed"
            );
            return;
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
        mint_xauthority(&dir, &file).expect("minting must succeed");

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "the auth directory must be private to us");
        assert_eq!(file_mode, 0o600, "the cookie file must be private to us");
        // The written file is a real entry, not zero bytes.
        assert!(std::fs::metadata(&file).unwrap().len() > 32);

        remove_auth_dir(&dir);
        assert!(!dir.exists(), "removal must take the directory down");
    }
}
