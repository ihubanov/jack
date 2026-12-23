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

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::browser_display::PrivateDisplay;

/// The port handed to the browser: `0`, i.e. "choose one and advertise it".
///
/// A fixed number cannot work here. Two Jacks (or two searches racing) then ask for the same port,
/// and a taken one does not make Chrome walk off — it binds `[::1]` on that same number while the
/// other holder keeps `127.0.0.1`, which is the address [`answers`] probes, so the loser looks dead
/// for the whole readiness budget (measured). With `0` Chrome picks a free port, writes it to
/// `DevToolsActivePort`, and every concurrent launch gets its own IPv4 endpoint (three at once,
/// all answered — measured). The port actually in use is always read back from that file.
const DISCOVERY_PORT: u16 = 0;

/// How long a loser of the launch race waits for the winner's port before trying itself.
const CONVERGE_BUDGET: Duration = Duration::from_secs(20);

/// How long the child gets to bind its port, i.e. to become attachable at all.
const READY_BUDGET: Duration = Duration::from_secs(30);

/// Cap on the version reply's head, so a peer that never sends the blank line still ends the read.
const MAX_VERSION_HEAD: usize = 8 * 1024;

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
/// later) and proves something *answers* there.
///
/// It is a **liveness probe, not an identity check**. The `Browser:` product string is returned but
/// never parsed, so it does not tell Jack's own launch from the operator's; what actually
/// discriminates them is the profile's `DevToolsActivePort` file (read by [`advertised_port`]) plus
/// the typed [`Inner`]. Nor could a product string discriminate: the operator's own Chrome reports
/// the same `Chrome/` prefix as the one Jack launches.
fn version_on(port: u16) -> Option<String> {
    let address = ("127.0.0.1", port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    // The port is in `Host` as well: a real browser checks it, and curl — which every hand
    // check of this used — always sends it.
    let request = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    // The response **head** is read, not the whole body. `Connection: close` is a request, not a
    // promise: Chromium answers `HTTP/1.1 200 OK` and then holds the socket open, so
    // `read_to_string` waits for an EOF that never comes, the read times out, and `.ok()?` turns a
    // live browser into "the debug port never answered" for the whole `READY_BUDGET` (#833,
    // measured: `WouldBlock` on a socket that had already sent `HTTP/1.1 200 OK`). Stopping at the
    // blank line that ends the head is enough for a liveness check and does not depend on the peer
    // closing; the timeout stays as the backstop for a peer that sends nothing at all.
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            // EOF, or the timeout: keep the head already read and judge that.
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let ended = line == "\r\n" || line == "\n";
                head.push_str(&line);
                if ended || head.len() >= MAX_VERSION_HEAD {
                    break;
                }
            }
        }
    }
    head.starts_with("HTTP/").then_some(head)
}

/// Whether something speaks CDP on `port`.
#[must_use]
fn answers(port: u16) -> bool {
    version_on(port).is_some()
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
        let port = DISCOVERY_PORT;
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

    /// Wait until the browser advertises a port that answers, so the first attach cannot race the
    /// bind.
    ///
    /// The port awaited is the one the browser **advertises**, never one we picked: with a fixed
    /// number two launches at once both ask for it, and the loser does not move to a new port — it
    /// binds `[::1]` on the taken one while the winner keeps `127.0.0.1`, the address [`answers`]
    /// probes, so polling the number we asked for would time out for the whole budget against a
    /// browser that was ready (measured). [`DISCOVERY_PORT`] makes that moot by having Chrome choose,
    /// and this reads its choice back: once the file names a port that answers, that is this launch,
    /// and `self.port` becomes it.
    fn ready(&mut self) -> Result<(), String> {
        let started = Instant::now();
        while started.elapsed() < READY_BUDGET {
            if let Some(advertised) = advertised_port(&self.profile) {
                self.port = advertised;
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

#[cfg(test)]
mod tests {
    use super::version_on;
    use std::io::Write;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    /// A live browser that answers and then **holds the connection open** is not a dead port (#833).
    ///
    /// This is Chromium's real shape, measured on a real browser: `/json/version` returns
    /// `HTTP/1.1 200 OK` and the socket stays up, so `Connection: close` never arrives as an EOF.
    /// Reading the whole body with `read_to_string` therefore blocked until the 3s read timeout and
    /// then reported nothing — a browser that was up read as a port that never answered, and
    /// `ready()` burned its entire 30s `READY_BUDGET` (three tests, reproduced on a clean tree).
    ///
    /// The server here answers and then sleeps, deliberately never closing.
    #[test]
    fn a_browser_that_answers_and_holds_the_connection_open_is_alive() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Security-Policy: none\r\n\r\n")
                .expect("write");
            // Hold it open, far past the read timeout, the way a browser does.
            std::thread::sleep(Duration::from_secs(5));
        });

        let started = Instant::now();
        let answer = version_on(port);
        let took = started.elapsed();

        assert!(
            answer.is_some(),
            "a server that answered 200 OK is alive even though it never closed the socket"
        );
        // The point of the fix: decided from the response head, not by waiting out the timeout.
        assert!(
            took < Duration::from_secs(2),
            "took {took:?}; the head alone should settle this well inside the read timeout"
        );
        server.join().expect("server");
    }

    /// A socket that accepts and sends nothing is still not a browser.
    ///
    /// The counterpart: fixing the hang must not turn every open port into "alive". This one costs
    /// the read timeout, which is the backstop the fix keeps for exactly this peer.
    #[test]
    fn a_socket_that_accepts_and_sends_nothing_is_not_a_browser() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (_socket, _) = listener.accept().expect("accept");
            std::thread::sleep(Duration::from_secs(5));
        });

        assert_eq!(version_on(port), None, "silence is not an HTTP answer");
        server.join().expect("server");
    }
}
