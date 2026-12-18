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

use std::path::PathBuf;

/// The Xvfb binary this module starts.
pub const XVFB_BIN: &str = "Xvfb";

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
    /// The command for display number `n`.
    #[must_use]
    pub fn new(n: u32) -> Self {
        Self {
            display: format!(":{n}"),
            args: vec![
                format!(":{n}"),
                "-screen".to_string(),
                "0".to_string(),
                format!("{SCREEN_WIDTH}x{SCREEN_HEIGHT}x24"),
                // No access control: the display is local and short-lived, and an xauth cookie
                // would need a file the browser must also read. Nothing else can reach a Unix
                // socket under our own runtime dir.
                "-nolisten".to_string(),
                "tcp".to_string(),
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
}

impl PrivateDisplay {
    /// The `DISPLAY` value a browser must be given to use this screen.
    #[must_use]
    pub fn display(&self) -> String {
        format!(":{}", self.number)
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
        let taken = existing_display_numbers();
        let number = choose_display_number(&taken);
        let cmd = XvfbCommand::new(number);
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
                format!(
                    "WebSearch could not start its private display ({XVFB_BIN} at {}): {e}. It \
                     will not fall back to a visible window on your screen and will not run \
                     headless.",
                    found.display()
                )
            })?;
        let display = Self { child, number };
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

    /// Wait until the display's socket exists, so a browser started immediately after is not
    /// racing a server that has not bound yet.
    #[cfg(target_os = "linux")]
    fn await_ready(&self) -> Result<(), String> {
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{}", self.number));
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_secs(10);
        while started.elapsed() < budget {
            if socket.exists() {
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
    }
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
        assert_eq!(XvfbCommand::new(101).display, ":101");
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
        let cmd = XvfbCommand::new(99);
        assert_eq!(cmd.display, ":99");
        assert_eq!(cmd.args[0], ":99", "the display is the first argument");
        assert!(
            cmd.args.iter().any(|a| a == "1920x1080x24"),
            "a real desktop geometry, not a small headless one: {:?}",
            cmd.args
        );
        // No TCP listener: nothing off this machine should reach the display.
        assert!(cmd.args.iter().any(|a| a == "-nolisten"));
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
        assert_eq!(XvfbCommand::new(101).display, ":101");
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
}
