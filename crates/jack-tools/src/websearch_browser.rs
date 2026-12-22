//! The long-lived browser WebSearch attaches to, and the rule that Jack closes what it opened (#777).
//!
//! **Why the browser and not the session.** The local Squire on `:18400` runs with
//! `FASTMCP_STATELESS=true`: its session map is per-request, so no MCP session survives between two
//! searches and every call has to `create_session` again. A bare `create_session` *launches* a
//! browser onto the persistent profile and nothing closes it, so the second call hits
//! `Failed to create a ProcessSingleton … Aborting now to avoid profile corruption` — and, because
//! the fallback is bundled Chromium and that is not installed here, the caller is told the browser
//! is *missing* while the real cause is a profile in use.
//!
//! An attach takes **no profile lock**: the profile is opened by the process that launched it and
//! CDP merely connects to that process. So under a stateless server the durable object has to be
//! this browser. Jack keeps one, launches it once, and every later call attaches by `cdpEndpoint`.
//!
//! Three properties are load-bearing, each closing a defect:
//!
//! 1. **Never a second launch on the same profile.** Converging is serialised by an exclusive
//!    `flock` beside the profile, held for the life of the process — so it spans threads *and* a
//!    second concurrent Jack, which a mutex alone would not. The loser of the race waits for the
//!    winner's debug port and attaches instead of launching.
//! 2. **Never a window on the operator's desktop.** The child gets `DISPLAY` from
//!    [`crate::browser_display::PrivateDisplay`] — the #555 mechanism, a private Xvfb nothing is
//!    looking at. Headed throughout: no `--headless`, which is what keeps the page from seeing the
//!    `HeadlessChrome` tell list in [`crate::headless_signals`].
//! 3. **What Jack started, Jack closes.** An owned browser is killed on idle or on drop; the
//!    display goes with it and `DevToolsActivePort`/the lock are released. A browser Jack did *not*
//!    launch (an operator Chrome that answers on the port) is only attached and left running.
//!
//! Attaching has one real cost, stated rather than hidden: Squire cannot switch engine from an
//! attached session, so a DataDome hard block raises the typed error instead of retrying on
//! patchright (`create-session.ts:1009`, the `!attachedToUserBrowser` guard). The check itself is
//! driven by the initial `url`, not by the launch, so the block is still detected and still typed;
//! only the one-shot engine switch is lost.

#![cfg(feature = "webfetch")]

use std::io::{BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::browser_display::PrivateDisplay;

/// The port asked for first. Squire walks off a taken port by itself, so this is only a preference:
/// the port actually in use is always read back from `DevToolsActivePort`.
const PREFERRED_PORT: u16 = 9222;

/// How long a loser of the launch race waits for the winner's port before trying itself.
const CONVERGE_BUDGET: Duration = Duration::from_secs(20);

/// How long the child gets to bind its port, i.e. to become attachable at all.
const READY_BUDGET: Duration = Duration::from_secs(30);

/// How long an owned browser may sit unused before it is closed.
const IDLE: Duration = Duration::from_secs(120);

/// The CDP port the browser on `profile` advertises, if a live one does.
///
/// Chrome writes `DevToolsActivePort` as its port on line one and its WebSocket path on line two.
/// A file left by a killed browser is why the port is then actually probed rather than trusted.
#[must_use]
fn advertised_port(profile: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let port = text.lines().next()?.trim().parse().ok()?;
    answers(port).then_some(port)
}

/// The `Browser:` product string of whatever answers on `port`, if anything does.
///
/// `/json/version` is a one-shot HTTP call, so it both proves the endpoint is real (a dead browser
/// leaves the port file behind, and a socket that accepts and hangs would only move the failure
/// later) and names the browser, which is what tells Jack's own launch from the operator's.
fn version_on(port: u16) -> Option<String> {
    let address = ("127.0.0.1", port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    stream
        .write_all(b"GET /json/version HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut body = String::new();
    BufReader::new(stream).read_to_string(&mut body).ok()?;
    body.starts_with("HTTP/").then_some(body)
}

/// Whether something speaks CDP on `port`.
#[must_use]
fn answers(port: u16) -> bool {
    version_on(port).is_some()
}

/// `preferred` when nothing holds it, else an unused port.
#[must_use]
fn free_port(preferred: u16) -> u16 {
    if std::net::TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
        return preferred;
    }
    for _ in 0..64 {
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", 0)) {
            if let Ok(address) = listener.local_addr() {
                return address.port();
            }
        }
    }
    preferred
}

/// The browser binary to launch: the operator's pin when set, else installed Chrome, else Chromium.
///
/// Deliberately not bundled Chromium (Chrome for Testing), which sites treat as automation — #555's
/// `is_chrome_for_testing` guard exists for exactly that. The order matches what Squire itself
/// prefers, so a host able to serve a *launched* session can serve this one too.
#[must_use]
fn binary() -> PathBuf {
    if let Some(pinned) = super::websearch::chrome_override() {
        return PathBuf::from(pinned);
    }
    [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/opt/google/chrome/chrome",
        "/snap/bin/chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.exists())
    .unwrap_or_else(|| PathBuf::from("google-chrome"))
}

/// The exclusive launch lock beside `profile`, or `None` while another live process holds it.
///
/// `flock` and not a created marker file: a marker left by a killed Jack would wedge every later
/// search, while the kernel drops an `flock` with the process. The lock is held for as long as the
/// returned file lives — the whole process, for a launched browser.
#[must_use]
fn lock(profile: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile.join("jack-launch.lock"))
        .ok()?;
    let fd = std::os::unix::io::AsRawFd::as_raw_fd(&file);
    // SAFETY: `fd` is a valid descriptor owned by `file` for the duration of the call.
    let taken = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0;
    taken.then_some(file)
}

/// A browser Jack launched, with everything needed to stop it again.
///
/// The child is fed the private display's `DISPLAY`, and dropped **after** the child on teardown —
/// a browser whose X server vanished is one that wedges instead of exiting.
#[derive(Debug)]
pub struct Owned {
    child: std::process::Child,
    port: u16,
    profile: PathBuf,
    /// Held until the process exits; freeing it is what lets the next Jack launch again.
    _lock: std::fs::File,
    /// Never read: it is here so it outlives the child. Field order is drop order, and this must
    /// drop last — a browser whose X server has already gone wedges instead of exiting.
    _display: PrivateDisplay,
}

impl Owned {
    /// Launch on `display`/`port` for `profile`, returning once the port answers.
    fn launch(profile: &Path, lock: std::fs::File) -> Result<Self, String> {
        let display = PrivateDisplay::start()?;
        let port = free_port(PREFERRED_PORT);
        let binary = binary();
        let mut command = Command::new(&binary);
        command
            .arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", profile.display()))
            // Its own WM class, so the window manager never groups it with the operator's Chrome.
            .arg("--class=jack-websearch")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("about:blank")
            .env("DISPLAY", display.display())
            // #811: the display refuses a client that presents no cookie, so the browser needs the
            // private one. `XAUTHORITY` is NOT secret-bearing by `child_env`'s matcher (no
            // `_`-delimited marker segment, no `_KEY`/`_API_KEY` suffix), so the scrub below keeps
            // it; a `child_env` test pins that so a wider matcher cannot start stripping it here.
            .env("XAUTHORITY", display.xauthority())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::child_env::apply_child_env_scrub(&mut command);
        let child = command.spawn().map_err(|e| {
            format!(
                "WebSearch could not start its browser ({}): {e}. It does not fall back to \
                 headless, because a headless page is refused by the sites this exists to read.",
                binary.display()
            )
        })?;
        let mut owned = Self {
            child,
            port,
            profile: profile.to_path_buf(),
            _lock: lock,
            _display: display,
        };
        owned.ready()?;
        Ok(owned)
    }

    /// Wait until the port answers, so the first attach cannot race the bind.
    fn ready(&mut self) -> Result<(), String> {
        let started = Instant::now();
        while started.elapsed() < READY_BUDGET {
            if answers(self.port) {
                return Ok(());
            }
            // A child that already exited will never bind; say so now, not after the whole budget.
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!(
                    "WebSearch started its browser but it exited at once ({status}) before opening \
                     its debug port — run {} by hand to see why.",
                    binary().display()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "WebSearch started its browser but its debug port never answered within {}s. That \
             launch is what the attach path stands on; without it every search would open a \
             browser onto the same profile and collide on it (#777).",
            READY_BUDGET.as_secs()
        ))
    }

    /// Stop the child, insist, then drop the port file this launch wrote.
    fn stop(&mut self) {
        let _ = self.child.kill();
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        // This launch's own file: leaving it would point the next browser at a port nothing serves.
        let _ = std::fs::remove_file(self.profile.join("DevToolsActivePort"));
    }
}

/// Stopping on drop, so a browser replaced in place (`*held = …`) is still killed.
///
/// The `display` field is dropped **after** this runs, which is the order that matters: a browser
/// whose X server has already gone wedges instead of exiting.
impl Drop for Owned {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The browser a WebSearch attaches to: one Jack owns, or the operator's own.
#[derive(Debug)]
pub struct Browser {
    inner: Mutex<Inner>,
    /// Its own lock, so `idle_for` never waits behind a launch or a teardown.
    used: Mutex<Instant>,
}

#[derive(Debug)]
pub enum Inner {
    /// Jack started it, so Jack stops it.
    Ours(Box<Owned>),
    /// Someone else's: attached only, never killed.
    Theirs { port: u16 },
}

impl Inner {
    /// The port to attach on, whichever kind it is.
    fn port(&self) -> u16 {
        match self {
            Self::Ours(owned) => owned.port,
            Self::Theirs { port } => *port,
        }
    }

    /// The `cdpEndpoint` for this browser.
    pub(crate) fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    /// Whether it still answers CDP.
    ///
    /// On `Inner` and not only on `Browser` because the caller holds the guard while it decides, and
    /// `Browser`'s own helpers take the same mutex again — which a `std::sync::Mutex` does not allow.
    #[must_use]
    pub(crate) fn alive(&self) -> bool {
        answers(self.port())
    }
}

impl Browser {
    /// Converge on the browser for `profile`: the live one already there, else launch one.
    ///
    /// Returns the [`Inner`] rather than a whole `Browser` so a dead handle can be replaced in place
    /// (`*held = …`), which drops the old one and therefore stops it.
    ///
    /// The launch is serialised by the profile lock, so concurrent searches — and a second Jack —
    /// converge on one browser; a caller that loses the race waits for the winner's port and attaches
    /// instead of launching twice.
    pub fn converge(profile: &Path) -> Result<Inner, String> {
        if let Some(port) = advertised_port(profile) {
            return Ok(Inner::Theirs { port });
        }
        let started = Instant::now();
        loop {
            if let Some(held) = lock(profile) {
                let owned = Owned::launch(profile, held)?;
                return Ok(Inner::Ours(Box::new(owned)));
            }
            if let Some(port) = wait_for_advertised(profile) {
                return Ok(Inner::Theirs { port });
            }
            if started.elapsed() > CONVERGE_BUDGET {
                return Err(format!(
                    "WebSearch: another Jack holds the browser profile {} but never opened a debug \
                     port on it. If no browser is really running, remove {} and retry.",
                    profile.display(),
                    profile.join("DevToolsActivePort").display()
                ));
            }
        }
    }

    /// The `cdpEndpoint` to attach this call with, replacing a browser that has died.
    ///
    /// One lock covers the whole decision — touch, liveness check, possible replacement — because
    /// the replacement has to be atomic: two searches that both saw a dead port would otherwise each
    /// converge, and the second would launch onto a profile the first had just taken.
    ///
    /// A dead browser is swapped for a fresh [`Inner`], which drops the old handle and therefore
    /// stops it. That also frees the profile lock, so the `converge` below can take it. Without the
    /// swap, every call after the browser exited would attach to a port nothing serves.
    pub fn attach_endpoint(&self, profile: &Path) -> Result<String, String> {
        let mut held = self.lock();
        self.touch();
        if !held.alive() {
            *held = Self::converge(profile)?;
        }
        Ok(held.endpoint())
    }

    /// Wrap an [`Inner`] as a live handle.
    #[must_use]
    pub fn new(inner: Inner) -> Self {
        Self {
            inner: Mutex::new(inner),
            used: Mutex::new(Instant::now()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A poisoned lock still carries a usable handle; a search is worth more than the panic.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the browser is Jack's and has sat unused past the idle window.
    ///
    /// Only an owned browser is ever closed: the operator's Chrome would look like a crash if it
    /// disappeared behind their back.
    #[must_use]
    pub fn expired(&self) -> bool {
        matches!(&*self.lock(), Inner::Ours(_)) && self.idle_for() >= IDLE
    }

    /// How long since the last search used this browser.
    #[must_use]
    pub fn idle_for(&self) -> Duration {
        self.used
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }

    /// Record a search, so the idle sweep does not close the browser under it.
    pub fn touch(&self) {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// The idle window, spelled out for the message that names it.
    #[must_use]
    pub fn idle_window() -> Duration {
        IDLE
    }
}

/// Poll for the winner's port while it launches.
fn wait_for_advertised(profile: &Path) -> Option<u16> {
    let started = Instant::now();
    while started.elapsed() < CONVERGE_BUDGET {
        if let Some(port) = advertised_port(profile) {
            return Some(port);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    None
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Inner::Ours(owned) = &mut *self.lock() {
            owned.stop();
        }
    }
}
