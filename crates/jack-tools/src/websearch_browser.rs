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
use std::time::{Duration, Instant, SystemTime};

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

/// How long a launch that lost the `ProcessSingleton` race waits for the winner's port (#910 F1).
///
/// Much shorter than [`CONVERGE_BUDGET`] on purpose. That budget is for a *launch* — our own child
/// binding a port on a slow host. Here the decision is already made: Chrome checks the singleton
/// before it binds anything, so a losing child prints "profile in use" and exits in milliseconds.
/// What this waits for is not our child but the *winner's* file, which the operator's own Squire
/// writes when its endpoint comes up. So: seconds, not the converge budget, and the original launch
/// error still surfaces if the file never arrives (a loser for some other reason).
const LOST_SPAWN_BUDGET: Duration = Duration::from_millis(2000);

/// How long the child gets to bind its port, i.e. to become attachable at all.
const READY_BUDGET: Duration = Duration::from_secs(30);

/// Cap on the version reply's head, so a peer that never sends the blank line still ends the read.
const MAX_VERSION_HEAD: usize = 8 * 1024;

/// How long an owned browser may sit unused before it is closed.
const IDLE: Duration = Duration::from_secs(120);

/// How many consecutive polls a discovery file must stay the same file — and keep answering —
/// before the port it names is taken as this launch's own (#833 M4).
///
/// The interval between polls is 100 ms, so this is ~300 ms of the 30 s `READY_BUDGET`: cheap
/// against a launch that writes its file in well under a second, and long enough that a *stranger*
/// holding a dead browser's port is caught. A stranger never rewrites the file; only a real second
/// browser could, and that is not what this window is for.
const SETTLE_POLLS: usize = 3;

/// The identity of a file, so a rewrite is visible even when the mtime resolution is coarse.
///
/// `mtime` alone would call two writes inside one timestamp tick identical, and the whole point is
/// to notice that the file became another browser's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    modified: std::time::SystemTime,
}

impl FileIdentity {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            modified: meta.modified().unwrap_or(std::time::UNIX_EPOCH),
        }
    }
}

/// The port `profile`'s discovery file names, with the identity of the file that named it.
///
/// Not liveness-checked: this is the raw read, for callers that have to tell *which file* they are
/// looking at rather than only what it says.
fn advertised_port_stamped(profile: &Path) -> Option<(u16, FileIdentity)> {
    let path = profile.join("DevToolsActivePort");
    let identity = FileIdentity::of(&std::fs::metadata(&path).ok()?);
    let text = std::fs::read_to_string(&path).ok()?;
    let port = text.lines().next()?.trim().parse().ok()?;
    Some((port, identity))
}

/// The CDP port a live browser on `profile` advertises, if one does.
///
/// Chrome writes `DevToolsActivePort` as its port on line one and its WebSocket path on line two.
/// A file left by a killed browser is why the port is then actually probed rather than trusted.
#[must_use]
fn advertised_port(profile: &Path) -> Option<u16> {
    let (port, _) = advertised_port_stamped(profile)?;
    answers(port).then_some(port)
}

/// Drop a discovery file a previous browser left behind, if nothing answers on the port it names.
///
/// A file outlives the browser that wrote it, and the port it names is one the kernel is free to
/// hand straight back: [`DISCOVERY_PORT`] is `0`, so Chrome takes its number from the ephemeral
/// range and a dead browser's number is reused as soon as it is free. If something has since bound
/// that port **and speaks HTTP**, `advertised_port` says `true` and the new launch is "ready" on a
/// stranger's endpoint while the child it spawned is still starting — and it is the child the
/// `Child` handle will kill (#833 M4). Removing the file is what leaves only this launch's write in
/// the profile.
///
/// The caller holds the profile's exclusive launch lock, so no other Jack is mid-launch, and
/// [`Browser::converge`] has already returned `Theirs` for any file a live browser wrote. A file
/// still here therefore names a dead browser or a stranger.
///
/// Best-effort: if the profile is not writable the file stays, and `await_own_port`'s settle check
/// still refuses the stranger's port.
///
/// Returns the file's content whether or not it was removed, because the lock does not exclude the
/// operator's Squire: the winner can write its file inside this function — between the probe and the
/// removal, or between a keep and the loser's own teardown (whose `stop` unlinks the file whatever
/// it names) — and a launch that then exits leaves nothing to attach to. The caller puts it back
/// with [`restore_discovery`] and waits for it to answer (#910 F1).
fn clear_stale_discovery(profile: &Path) -> Option<String> {
    let path = profile.join("DevToolsActivePort");
    let text = std::fs::read_to_string(&path).ok();
    if advertised_port(profile).is_none() {
        let _ = std::fs::remove_file(&path);
    }
    text
}

/// Put a discovery file back after a launch lost the profile, unless a browser rewrote one since.
///
/// Only ever on the failure path: a successful launch has its own file. Rewriting unconditionally
/// would clobber the winner's newer file with the one the loser saw.
fn restore_discovery(profile: &Path, previous: Option<String>) {
    let Some(text) = previous else {
        return;
    };
    let path = profile.join("DevToolsActivePort");
    if path.exists() {
        return;
    }
    let _ = std::fs::write(&path, text);
}

/// Why [`await_own_port`] gave up, kept typed so the message can name what actually happened.
#[derive(Debug, PartialEq, Eq)]
enum ReadyFailure {
    /// The child exited on its own before opening a port.
    Exited(String),
    /// Nothing settled inside the budget.
    TimedOut,
}

impl ReadyFailure {
    /// The refusal handed to the caller, naming the binary to run by hand where that helps.
    fn say(&self, binary: &Path) -> String {
        match self {
            Self::Exited(status) => format!(
                "WebSearch started its browser but it exited at once ({status}) before opening its \
                 debug port — run {} by hand to see why.",
                binary.display()
            ),
            Self::TimedOut => format!(
                "WebSearch started its browser but no debug port it owns answered within {}s. \
                 That launch is what the attach path stands on; without it every search would open \
                 a browser onto the same profile and collide on it (#777).",
                READY_BUDGET.as_secs()
            ),
        }
    }
}

/// How far a discovery file's mtime may fall short of the spawn and still be taken as this launch's
/// (#833 M4).
///
/// Some filesystems stamp whole seconds, so a file the child writes in the spawn's own second can
/// carry an mtime that looks older than the spawn. One second absorbs that without reopening the
/// stale window: a file a dead browser left is minutes or more behind, not a second.
const SPAWN_SLACK: Duration = Duration::from_secs(1);

/// Poll `profile` until the port its discovery file names is this launch's own, and return it.
///
/// "This launch's own" is the whole point (#833 M4). A file left by a dead browser names that
/// browser's port, and that number is what a fresh launch tends to be handed straight back — so a
/// *stranger* that has since bound the port and answers HTTP makes a single `answers` call say
/// `true` while the child is still starting, and the attach would go to the wrong browser (the one
/// the `Child` handle will kill stays a different process).
///
/// Two things together make a file this launch's: it was **written after `spawned`** — a leftover
/// predates the launch by definition, and this is the deterministic fence, needing no timeout — and
/// it stays the same file (same inode, same mtime) and keeps answering for [`SETTLE_POLLS`]
/// consecutive polls, so rewriting it restarts the count. [`clear_stale_discovery`] removes a
/// dead file before the spawn, so this is the fence that still stands on an unwritable profile, and
/// the settle half is what stands on a filesystem coarse enough to blur the mtime.
///
/// `spawned`, `budget` and `child_exit` are passed in so a test drives it with an old file, a short
/// budget and no browser; production passes the spawn time, [`READY_BUDGET`] and the real
/// `try_wait`.
fn await_own_port<F, S>(
    profile: &Path,
    spawned: SystemTime,
    budget: Duration,
    mut child_exit: F,
) -> Result<u16, ReadyFailure>
where
    F: FnMut() -> Option<S>,
    S: std::fmt::Display,
{
    let floor = spawned.checked_sub(SPAWN_SLACK).unwrap_or(spawned);
    let started = Instant::now();
    let mut settled: Option<(u16, FileIdentity)> = None;
    let mut agreeing = 0usize;
    while started.elapsed() < budget {
        if let Some((advertised, identity)) = advertised_port_stamped(profile) {
            // A file older than the launch is someone else's leftover, whatever it says.
            if identity.modified >= floor && answers(advertised) {
                if settled.is_some_and(|(port, file)| port == advertised && file == identity) {
                    agreeing += 1;
                } else {
                    settled = Some((advertised, identity));
                    agreeing = 1;
                }
                if agreeing >= SETTLE_POLLS {
                    return Ok(advertised);
                }
            }
        }
        // A child that already exited will never bind; say so now, not after the whole budget.
        if let Some(status) = child_exit() {
            return Err(ReadyFailure::Exited(status.to_string()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(ReadyFailure::TimedOut)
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
    /// When the child was spawned; a discovery file older than this is someone else's (#833 M4).
    spawned: SystemTime,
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
        crate::child_oom::apply_oom_adj(&mut command);
        // Before the spawn, so a file a dead browser left cannot be mistaken for this launch's
        // (#833 M4). Held under the launch lock, so it is only ever our own leftover — except that
        // the lock does not fence the operator's Squire, whose browser can win the profile inside
        // this very call, so what was dropped is kept and put back if we lose (#910 F1).
        let cleared = clear_stale_discovery(profile);
        let spawned = SystemTime::now();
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
            spawned,
            _lock: lock,
            _display: display,
        };
        match owned.ready() {
            // Teardown is the second half of the hazard: `stop` unlinks the discovery file
            // unconditionally, so a losing child would take the winner's file with it and leave
            // nothing for `converge` to read. Take the file as it stands now (the winner's, if one
            // wrote during the wait), let the drop remove it, then put that back on top of the
            // pre-spawn copy (#910 F1).
            Err(failure) => {
                let current = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok();
                drop(owned);
                restore_discovery(profile, current.or(cleared));
                Err(failure)
            }
            Ok(()) => Ok(owned),
        }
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
    ///
    /// **Answering is not enough; the file must also be this launch's own (#833 M4).** A file left
    /// by a dead browser names the port that browser used, and that number is exactly what a fresh
    /// launch tends to be handed back — so if something else has since bound it *and speaks HTTP*,
    /// one `answers` is true for a stranger while the child is still starting, and the attach goes
    /// to the wrong browser. Two fences, both in `await_own_port`: a file older than our own spawn
    /// is a leftover whatever it says, and a file that passes must then stay the same file, still
    /// answering, for [`SETTLE_POLLS`] polls. [`clear_stale_discovery`] already removed a dead file
    /// before the spawn; the mtime fence is what stands if the profile was unwritable.
    fn ready(&mut self) -> Result<(), String> {
        let child_exit = || self.child.try_wait().ok().flatten();
        let binary = binary();
        let port = await_own_port(&self.profile, self.spawned, READY_BUDGET, child_exit)
            .map_err(|failure| failure.say(&binary))?;
        self.port = port;
        Ok(())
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
    ///
    /// **The lock is only half the fence (review F1).** It is an `flock` on a file inside the
    /// profile, which another *Jack* takes and the operator's own Squire — the local unit, anything
    /// they point Jack at — never does, so nothing stops that server launching a browser onto this
    /// profile while Jack is here. Since the shared profile is exactly what the `ProcessSingleton`
    /// collision is made of, launching anyway reproduces the defect this module fixes, from the
    /// other side. The re-read inside the lock is the cheap half of the answer, and it closes the
    /// window that matters (the read-to-lock gap); the other half would be a claim the server side
    /// writes, which it does not today.
    ///
    /// The re-read can still be outrun — the server can launch between it and our spawn — so the
    /// lose is handled rather than assumed away: a child that dies on the singleton is met with a
    /// short wait for the winner's port and an attach, and only a loser with no port behind it
    /// surfaces the launch error (review F1, #910).
    pub fn converge(profile: &Path) -> Result<Inner, String> {
        if let Some(port) = advertised_port(profile) {
            return Ok(Inner::Theirs { port });
        }
        let started = Instant::now();
        loop {
            if let Some(held) = lock(profile) {
                // The lock only fences Jack against Jack: a browser the operator's own Squire
                // launched on this profile never takes it, so one can appear in the window between
                // the read above and this point. Re-read under the lock and attach rather than
                // launch a second Chrome onto a profile that already has one (review F1, #910).
                if let Some(port) = advertised_port(profile) {
                    drop(held);
                    return Ok(Inner::Theirs { port });
                }
                match Owned::launch(profile, held) {
                    Ok(owned) => return Ok(Inner::Ours(Box::new(owned))),
                    // The lock only fences Jack against Jack, so it does not stop a browser the
                    // operator's own Squire launches onto this profile in the same window: our
                    // child then loses Chrome's `ProcessSingleton` and exits at once. That is not a
                    // launch failure to report — the winner is exactly the browser we wanted — so
                    // wait for its port and attach, and let the launch error surface only if no
                    // port ever appears (#910 F1).
                    Err(failure) => {
                        if let Some(port) = wait_for_advertised_within(profile, LOST_SPAWN_BUDGET) {
                            return Ok(Inner::Theirs { port });
                        }
                        return Err(failure);
                    }
                }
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

/// Poll for the winner's port while it launches, for up to [`CONVERGE_BUDGET`].
fn wait_for_advertised(profile: &Path) -> Option<u16> {
    wait_for_advertised_within(profile, CONVERGE_BUDGET)
}

/// [`wait_for_advertised`] under a caller-chosen budget, for the case that is not a launch at all:
/// a spawn that already lost the profile, where only an already-ceding winner is being waited on
/// ([`LOST_SPAWN_BUDGET`], #910 F1).
fn wait_for_advertised_within(profile: &Path, budget: Duration) -> Option<u16> {
    let started = Instant::now();
    while started.elapsed() < budget {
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

// Gated on `webfetch` as well as `test`: every test here carries its own
// `#[cfg(feature = "webfetch")]` (they all exercise a browser, a discovery file or the readiness
// wait), so without the gate a plain `cargo test` compiles an EMPTY module and fails
// `-D warnings` on the `use super::{…}` block below.
#[cfg(all(test, feature = "webfetch"))]
mod tests {
    use super::{
        advertised_port, await_own_port, clear_stale_discovery, version_on, Browser, FileIdentity,
        Inner, ReadyFailure, SETTLE_POLLS,
    };
    use std::io::Write;
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime};

    /// A throwaway profile directory; removed on drop.
    struct Profile(PathBuf);

    impl Profile {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jack-833-m4-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir profile");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// Write a discovery file the way Chrome does: port, then the WS path.
        fn advertise(&self, port: u16) {
            std::fs::write(
                self.0.join("DevToolsActivePort"),
                format!("{port}\n/devtools/browser/deadbeef\n"),
            )
            .expect("write discovery");
        }

        fn discovery_exists(&self) -> bool {
            self.0.join("DevToolsActivePort").exists()
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A server that answers CDP on `port` and holds each connection open, as a browser does.
    ///
    /// Returns the port and a handle that shuts it down. Bound first, so the port is known live
    /// before the test writes it into a profile.
    fn stranger() -> (u16, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        (port, listener)
    }

    /// Serve `calls` connections with a CDP version answer, answering at once.
    fn answer_on(listener: TcpListener, calls: usize) {
        answer_on_after(listener, calls, Duration::from_millis(0));
    }

    /// Serve `calls` connections with a CDP version answer, each after a `delay`.
    ///
    /// A delay stretches the poll cadence, which is what lets a test place a rewrite safely between
    /// two polls instead of racing it. Every connection is answered and then held open, as a
    /// browser does; the listener outlives the loop so the port stays bound for later probes.
    fn answer_on_after(listener: TcpListener, calls: usize, delay: Duration) {
        std::thread::spawn(move || {
            for _ in 0..calls {
                let Ok((mut socket, _)) = listener.accept() else {
                    return;
                };
                std::thread::sleep(delay);
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
                // Held open past the read timeout, like a real browser.
                std::thread::sleep(Duration::from_millis(50));
            }
            std::thread::sleep(Duration::from_secs(1));
        });
    }

    /// The port that is definitely free right now: bound once, then released.
    fn dead_port() -> u16 {
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = probe.local_addr().expect("addr").port();
        drop(probe);
        port
    }

    const NO_EXIT: fn() -> Option<&'static str> = || None;

    /// The settle rule is only a check if it asks for more than one look. Pinned at compile time
    /// because the two settle tests below are about the rule, not about the number.
    const _: () = assert!(SETTLE_POLLS >= 2);

    /// A live browser that answers and then **holds the connection open** is not a dead port (#833).
    ///
    /// This is Chromium's real shape, measured on a real browser: `/json/version` returns
    /// `HTTP/1.1 200 OK` and the socket stays up, so `Connection: close` never arrives as an EOF.
    /// Reading the whole body with `read_to_string` therefore blocked until the 3s read timeout and
    /// then reported nothing — a browser that was up read as a port that never answered, and
    /// `ready()` burned its entire 30s `READY_BUDGET` (three tests, reproduced on a clean tree).
    ///
    /// The server here answers and then sleeps, deliberately never closing.
    #[cfg(feature = "webfetch")]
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
    #[cfg(feature = "webfetch")]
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

    // ---- #833 M4: the discovery file must be this launch's own ----

    /// `clear_stale_discovery` drops a file naming a dead browser, and keeps one naming a live one.
    ///
    /// Load-bearing in both directions. The first is the M4 shape: a port left behind and since
    /// taken by a stranger, whose file would otherwise be read as this launch's own.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_dead_browsers_discovery_file_is_dropped_and_a_live_ones_is_kept() {
        let profile = Profile::new("clear");

        // Live: something answers on the port it names — this is a browser, keep the file.
        let (live, listener) = stranger();
        answer_on(listener, 20);
        profile.advertise(live);
        clear_stale_discovery(profile.path());
        assert!(
            profile.discovery_exists(),
            "a live browser's file must survive"
        );

        // Dead: nothing answers on the port it names — the file is a leftover, drop it.
        std::fs::write(
            profile.path().join("DevToolsActivePort"),
            format!("{}\n/devtools/browser/deadbeef\n", dead_port()),
        )
        .expect("write stale");
        clear_stale_discovery(profile.path());
        assert!(
            !profile.discovery_exists(),
            "a dead browser's file names no one, so it must be removed before the launch"
        );
    }

    /// The wait returns the port named by a file written *after* it started, not the stale one it found.
    ///
    /// This is M4 end to end minus the browser: the profile already holds a file naming a stranger
    /// that answers, and the launch rewrites the file with its own port shortly after. The stale
    /// port answers on every poll, so a first-answer-wins `ready()` would return it — the assertion
    /// that the *new* port came back is what the settle rule buys.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_port_written_after_the_wait_began_wins_over_a_stale_one() {
        let profile = Profile::new("settle-beats-stale");

        // The stale file: a live stranger, exactly what makes one `answers` call a false positive.
        // Answered with a delay so the poll cadence is slow enough to place the rewrite between two
        // polls rather than race it: the stale file is seen answering, twice, and would settle on
        // the third look — the rewrite lands before it does.
        let (stale, stale_listener) = stranger();
        answer_on_after(stale_listener, 100, Duration::from_millis(120));
        profile.advertise(stale);
        assert!(advertised_port(profile.path()).is_some());

        // The launch's own port arrives a little later, written the way a browser would.
        let (own, own_listener) = stranger();
        answer_on(own_listener, 100);
        let path = profile.path().to_path_buf();
        let rewriter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let temp = path.join("DevToolsActivePort.new");
            std::fs::write(&temp, format!("{own}\n/devtools/browser/own\n")).expect("write own");
            std::fs::rename(&temp, path.join("DevToolsActivePort")).expect("rename own");
        });

        let answer = await_own_port(
            profile.path(),
            SystemTime::now(),
            Duration::from_secs(5),
            NO_EXIT,
        )
        .expect("the launch's own port must be found");
        rewriter.join().expect("rewriter");

        assert_eq!(
            answer, own,
            "returned the stale stranger's port {stale} instead of this launch's own"
        );
    }

    /// A stale file that keeps answering, with nothing rewriting it, is not trusted immediately.
    ///
    /// The counterpart of the test above: with too short a budget to collect `SETTLE_POLLS` polls,
    /// the wait must give up rather than accept the first answer.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_stale_answer_alone_does_not_settle_the_wait() {
        let profile = Profile::new("settle-timeout");
        let (stale, stale_listener) = stranger();
        answer_on(stale_listener, 100);
        profile.advertise(stale);

        // Room for roughly one poll: enough to see the stale answer, not enough to settle it.
        let budget = Duration::from_millis(100 * (SETTLE_POLLS - 1) as u64 / 2);
        assert_eq!(
            await_own_port(profile.path(), SystemTime::now(), budget, NO_EXIT),
            Err(ReadyFailure::TimedOut),
            "budget {budget:?} should not be enough to settle {SETTLE_POLLS} polls"
        );
    }

    /// A child that has already exited fails the wait at once, naming the status.
    ///
    /// Kept green by the refactor too: the exit check must survive the move out of `ready()`.
    #[cfg(feature = "webfetch")]
    #[test]
    fn an_exited_child_fails_the_wait_without_the_budget() {
        let profile = Profile::new("exited");
        let started = Instant::now();
        let failure = await_own_port(
            profile.path(),
            SystemTime::now(),
            Duration::from_secs(30),
            || Some("exit status: 1"),
        )
        .expect_err("an empty profile and a dead child cannot be ready");

        assert_eq!(failure, ReadyFailure::Exited("exit status: 1".to_string()));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the exit must be reported from the first poll, not after the budget"
        );
        // And the refusal names the binary to run by hand.
        let said = failure.say(Path::new("/usr/bin/chromium"));
        assert!(said.contains("/usr/bin/chromium"), "said: {said}");
        assert!(said.contains("exit status: 1"), "said: {said}");
    }

    /// The stamp the settle rule compares on really does change when the file is rewritten.
    ///
    /// If it did not, a rewrite would read as the same file and the rule would be inert. Uses the
    /// rename shape a browser writes with, so the inode changes even inside one mtime tick.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_rewritten_discovery_file_has_a_different_stamp() {
        let profile = Profile::new("stamp");
        profile.advertise(1000);
        let first: (u16, FileIdentity) =
            super::advertised_port_stamped(profile.path()).expect("first stamp");

        let temp = profile.path().join("DevToolsActivePort.new");
        std::fs::write(&temp, "2000\n/devtools/browser/other\n").expect("write");
        std::fs::rename(&temp, profile.path().join("DevToolsActivePort")).expect("rename");
        let second: (u16, FileIdentity) =
            super::advertised_port_stamped(profile.path()).expect("second stamp");

        assert_eq!(second.0, 2000);
        assert_ne!(
            first.1, second.1,
            "a replaced file must not carry the old file's identity"
        );
    }

    /// A file written before the launch is refused even though it answers, however long we wait.
    ///
    /// The deterministic half of M4 and the reason the settle rule is only a backstop: a leftover
    /// predates the spawn by definition, so the mtime fence needs no timeout to see it. The spawn
    /// time is taken a minute ahead of real time here, which makes the just-written file a leftover
    /// relative to it — the same relation a real old file has to a real spawn, without waiting.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_file_written_before_the_spawn_is_not_taken_even_while_it_answers() {
        let profile = Profile::new("mtime-fence");
        let (stale, stale_listener) = stranger();
        answer_on(stale_listener, 100);
        profile.advertise(stale);

        let spawn_a_minute_hence = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(
            await_own_port(
                profile.path(),
                spawn_a_minute_hence,
                Duration::from_secs(2),
                NO_EXIT
            ),
            Err(ReadyFailure::TimedOut),
            "an old file that keeps answering must not be accepted as this launch's own"
        );
    }

    // ---- #910 F1: a lost spawn attaches, and the re-read under the lock is checked ----

    /// A fake browser binary that leaves `marker` behind and then exits at once.
    ///
    /// The marker is the whole point: it exists **only if a child was spawned**, so a test can
    /// assert "no spawn" on the filesystem instead of inferring it from a timing. Dying at once
    /// also makes the spawned arm fast — `await_own_port` sees the exit on its first poll, so a
    /// test that does launch is over in milliseconds rather than in `READY_BUDGET`.
    ///
    /// Returns the path to point `JACK_CHROME` at; it lives beside the marker in `profile`.
    fn fake_browser(profile: &Profile) -> PathBuf {
        let script = profile.path().join("fake-browser.sh");
        let marker = profile.path().join("spawned");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .expect("write fake browser");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake browser");
        script
    }

    /// A `DevToolsActivePort` naming a fake port that answers, written `port` into the future.
    ///
    /// A thread rather than an inline write, because the value of the test is *when* the file
    /// appears: after `converge` has already read the profile, so nothing but the spawn path can
    /// still notice it.
    fn advertise_after(profile: &Profile, port: u16, after: Duration) {
        let path = profile.path().join("DevToolsActivePort");
        std::thread::spawn(move || {
            std::thread::sleep(after);
            std::fs::write(path, format!("{port}\n/devtools/browser/winner\n")).expect("advertise");
        });
    }

    /// A port that answers now, for as long as the test lives.
    ///
    /// The listener is moved into [`answer_on`]'s thread, so only the port comes back — nothing here
    /// needs a handle to shut it down.
    fn live_stranger() -> u16 {
        let (port, listener) = stranger();
        answer_on(listener, 200);
        port
    }

    /// A file that appears between the entry read and the lock means the re-read must attach.
    ///
    /// Timing this on wall-clock alone is hopeless — the gap is microseconds — so the *entry read*
    /// is made slow: the profile already names a port that accepts and stays silent, and
    /// [`answers`] spends its whole read timeout on it. The real file lands during that probe, so it
    /// is invisible to the entry read by construction and is the **only** thing the in-lock re-read
    /// can see. Nothing holds the lock, so the wait after it is never reached from this loop either:
    /// without the re-read the fake binary is spawned, and the marker proves it.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_re_read_under_the_lock_attaches_without_spawning() {
        let _serial = crate::policy_paths::test_support::lock();
        let profile = Profile::new("reread");
        let script = fake_browser(&profile);
        let previous = std::env::var_os("JACK_CHROME");
        std::env::set_var("JACK_CHROME", &script);

        // The black hole: one connection, accepted and never written to, so the entry probe blocks.
        let hole = TcpListener::bind("127.0.0.1:0").expect("bind hole");
        let silent = hole.local_addr().expect("addr").port();
        let holder = std::thread::spawn(move || {
            let _conn = hole.accept();
            std::thread::sleep(Duration::from_secs(5));
        });
        profile.advertise(silent);

        // The browser that appears during the probe: it answers, so the re-read must take it.
        let winner = live_stranger();
        let path = profile.path().to_path_buf();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            std::fs::write(
                path.join("DevToolsActivePort"),
                format!("{winner}\n/devtools/browser/winner\n"),
            )
            .expect("advertise the winner");
        });

        let inner = Browser::converge(profile.path()).expect("converge");
        if let Some(previous) = previous {
            std::env::set_var("JACK_CHROME", previous);
        } else {
            std::env::remove_var("JACK_CHROME");
        }
        writer.join().expect("writer");

        match inner {
            Inner::Theirs { port: attached } => assert_eq!(attached, winner),
            Inner::Ours(_) => panic!("the winner was advertised under the lock; nothing to launch"),
        }
        assert!(
            !profile.path().join("spawned").exists(),
            "the fake browser left no marker, so no child was spawned past the entry read"
        );
        drop(holder);
    }

    /// A spawn that dies on the `ProcessSingleton` attaches to the winner instead of failing.
    ///
    /// The loser is reproduced with a fake binary that exits at once, and the winner's file is
    /// written **after** the re-read had its chance (120 ms in, while the fake is dying) — so only
    /// the post-launch wait can see it. The marker asserts the complement of the test above: here a
    /// child *was* spawned. RED without the wait, which surfaced the exit status as an error.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_lost_spawn_attaches_to_the_winner_instead_of_failing() {
        let _serial = crate::policy_paths::test_support::lock();
        let profile = Profile::new("lost-spawn");
        let script = fake_browser(&profile);
        let previous = std::env::var_os("JACK_CHROME");
        std::env::set_var("JACK_CHROME", &script);

        let port = live_stranger();
        advertise_after(&profile, port, Duration::from_millis(120));

        let inner = Browser::converge(profile.path()).expect("the loser must not fail");
        if let Some(previous) = previous {
            std::env::set_var("JACK_CHROME", previous);
        } else {
            std::env::remove_var("JACK_CHROME");
        }

        match inner {
            Inner::Theirs { port: attached } => assert_eq!(attached, port),
            Inner::Ours(_) => panic!("the fake never binds, so the winner must be attached"),
        }
        assert!(
            profile.path().join("spawned").exists(),
            "the re-read passed before the file existed, so a child was spawned and lost"
        );
    }

    /// A loser with no browser behind it still reports the launch failure, and by its status.
    ///
    /// The other side of the wait: attaching must not swallow a real launch failure. Nothing is
    /// advertised here, so the fake's exit status has to come back out of `converge`.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_lost_spawn_with_no_winner_still_fails_with_the_launch_error() {
        let _serial = crate::policy_paths::test_support::lock();
        let profile = Profile::new("lost-spawn-no-winner");
        let script = fake_browser(&profile);
        let previous = std::env::var_os("JACK_CHROME");
        std::env::set_var("JACK_CHROME", &script);

        let failure = Browser::converge(profile.path()).expect_err("nothing answers, so it fails");
        if let Some(previous) = previous {
            std::env::set_var("JACK_CHROME", previous);
        } else {
            std::env::remove_var("JACK_CHROME");
        }

        assert!(
            failure.contains("exit status: 1"),
            "the launch error must surface, naming what the child did: {failure}"
        );
    }
}
