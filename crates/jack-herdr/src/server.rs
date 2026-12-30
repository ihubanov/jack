//! The **AF_UNIX server** — serve `herdr-agent-stream/1` (spec §3–§7; issue #87).
//!
//! Binds a `SOCK_STREAM` socket (mode `0600`), accepts subscribers, and streams the session's
//! messages as seq'd [`AgentFrame`]s. A connection's first frame is the client's **`hello`**
//! (spec §10 — the client writes it immediately; there is no server greeting); the server then
//! sends **`ready`** (its `seq` is the **high-water mark**, §6), replays `seq > from_seq` if asked,
//! and streams new frames live.
//!
//! ## Scope of this slice
//!
//! The **read-only** render path (what herdr-web needs to *render a Jack pane*): `hello` →
//! `ready` → replay → live `frame`s. Client→agent frames beyond `hello` (`say`/`interrupt`/HITL
//! replies) are a follow-up slice — the server does not yet read them.
//!
//! ## Not reproduced (spec §9)
//!
//! The upstream producer is not reproduced (an upstream run served nothing); this is built to
//! herdr-web's spec + captured frames. The HITL timeout and the `error` frame remain spec-only.
//!
//! ## Socket path
//!
//! The path is **producer-internal** (§11) — the client connects to the absolute path advertised in
//! the `stream_sock` pane-metadata token, never a reconstructed one. Callers pass a path; the
//! pane-metadata advertisement (`pane report-metadata`, §2) is a follow-up.

use crate::hub::{frame_seq, Hub};
use crate::{encode, AgentFrame, ClientFrame, PROTO};
use serde_json::Value;
#[cfg(unix)]
use std::collections::VecDeque;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// The producer socket does not exist on this target yet: an explicit refusal, never a silent
/// no-op (#365).
#[cfg(windows)]
fn unsupported() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the herdr producer is an AF_UNIX socket: not available on this platform yet (#365)",
    )
}
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The publish side of the stream: assign `seq`, buffer for replay, fan out to subscribers.
///
/// Cloneable (`Arc` inside); the server holds one and hands clones to connection threads.
#[derive(Clone)]
pub struct Producer {
    inner: Arc<Inner>,
}

/// One inbound `say` delivered to the session.
///
/// The text is the plain user text: the server unwraps the frame rather than forwarding it, so the
/// session side handles a prompt and not a protocol envelope, and a future `ClientFrame` variant
/// cannot smuggle a new shape past it.
#[cfg(unix)]
pub struct SayRequest {
    /// The message text, verbatim.
    pub text: String,
    /// Who said it (advisory; the client authenticates the human, §4).
    pub author: String,
}

/// How the session answers an inbound `interrupt` (#855).
///
/// `busy` when no turn is in flight, so the client learns the difference between "stopping" and
/// "there was nothing to stop" — the whole point of the code, and a state only the SESSION can
/// know (the socket cannot see the model run).
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// A running turn was signalled to stop.
    Stopped,
    /// No turn was running; nothing to stop.
    Idle,
}

/// The channel an inbound frame reaches the session through (#855).
///
/// The server hands `say`/`interrupt` to whatever is bound; the session answers on the `Sender`,
/// which sends a fully-formed [`AgentFrame`] back down the same socket the frame arrived on.
///
/// The same type serves both kinds — a `say` answers its `result`, an `interrupt` answers `busy` or
/// nothing — because a reply is always "one frame, this connection", whichever it is.
///
/// Ungated: [`Inner`] holds an `Option` of this unconditionally, so the name has to resolve on every
/// target even though only the unix serving path ever binds one.
pub type InboundSender = Sender<InboundFrame>;

/// Where a single answer goes: back down the socket the frame arrived on.
pub type ReplySender = Sender<AgentFrame>;

/// How many recently delivered `say`s are remembered for exactly-once (#855 review).
///
/// Small on purpose: a reconnect resend follows within seconds, so the window only has to outlive
/// the reconnect, and a prompt genuinely repeated minutes later SHOULD run again.
#[cfg(unix)]
const SAY_DEDUPE_WINDOW: usize = 64;

/// The largest single client frame accepted, in bytes (#855 review).
///
/// `read_line` grows its buffer to fit whatever arrives, so before this a client could stream
/// unbounded bytes into one line and there was no ceiling at which the server said "no". Sized
/// generously against the largest real frame — a `say` carrying a long prompt — and enforced by
/// [`read_capped_line`], which keeps the remainder off the socket so the next frame still parses.
#[cfg(unix)]
const MAX_FRAME_BYTES: u64 = 1 << 20;

/// An inbound frame plus the channel back to the connection it arrived on.
#[derive(Debug, Clone)]
pub struct InboundFrame {
    /// The client frame, already decoded (only routed kinds are ever sent).
    pub frame: ClientFrame,
    /// Where the answer goes: straight back down this connection.
    pub reply: ReplySender,
}

struct Inner {
    hub: Mutex<Hub>,
    subs: Mutex<Vec<Sender<AgentFrame>>>,
    agent: String,
    session: String,
    /// #855: the destination for routed inbound frames; `None` means read-only serving, which is
    /// what `Server::bind` gives a caller that never calls [`Producer::route_inbound`].
    ///
    /// Gated with [`Producer::route_inbound`] (its only writer) so the Windows build does not carry
    /// a field nothing there can read.
    #[cfg(unix)]
    inbound: Mutex<Option<InboundSender>>,
    /// Recently delivered `say` keys, for exactly-once (#855 review).
    ///
    /// Session-wide, NOT per connection: a client that reconnects resends the `say` it could not
    /// confirm, and that arrives on a NEW socket. Deduping per connection would let the same
    /// prompt run twice, once down each socket.
    #[cfg(unix)]
    seen_says: Mutex<VecDeque<String>>,
    /// Whether the one connection of an inherited descriptor is still there. Never `Ended` for a
    /// bound [`Server`]: its connections come and go.
    #[cfg(unix)]
    link: Mutex<Link>,
}

/// The state of an inherited descriptor's only connection.
#[cfg(unix)]
enum Link {
    /// Not ended, with what to run when it does.
    Open(Option<Box<dyn FnOnce() + Send>>),
    /// Gone for good: nothing can connect again.
    Ended,
}

impl Producer {
    fn new(agent: String, session: String, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                hub: Mutex::new(Hub::new(capacity)),
                subs: Mutex::new(Vec::new()),
                agent,
                session,
                #[cfg(unix)]
                inbound: Mutex::new(None),
                #[cfg(unix)]
                seen_says: Mutex::new(VecDeque::new()),
                #[cfg(unix)]
                link: Mutex::new(Link::Open(None)),
            }),
        }
    }

    /// Serve this stream on `stream`, a connected socket the process was handed at launch.
    ///
    /// One connection, and it may drive the session: the launching process holds the other end, and
    /// there is no path anything else could connect to. That holds only while no child inherits the
    /// descriptor, so the caller must have set close-on-exec before starting any.
    ///
    /// The connection cannot be replaced, so its end is final: see [`Self::on_disconnect`].
    #[cfg(unix)]
    pub fn serve_inherited(
        stream: UnixStream,
        agent: &str,
        session: &str,
    ) -> std::io::Result<Self> {
        let producer = Self::new(agent.to_string(), session.to_string(), 1024);
        let lifeline = Lifeline {
            producer: producer.clone(),
            stream: Arc::new(stream.try_clone()?),
        };
        let served = producer.clone();
        // `Builder`, not `thread::spawn`: a launch that cannot serve must fail, not panic.
        thread::Builder::new().spawn(move || {
            let access = Access::Inherited {
                _lifeline: lifeline,
            };
            let _ = serve_connection(served, stream, access);
        })?;
        Ok(producer)
    }

    /// No inherited descriptor can be served on this target yet (#365).
    #[cfg(windows)]
    pub fn serve_inherited(_agent: &str, _session: &str) -> std::io::Result<Self> {
        Err(unsupported())
    }

    /// Run `f` once the connection of [`Self::serve_inherited`] has ended, or now if it already
    /// has. A second call replaces the first. Never runs for a bound [`Server`].
    #[cfg(unix)]
    pub fn on_disconnect(&self, f: impl FnOnce() + Send + 'static) {
        {
            let mut link = lock_link(&self.inner.link);
            if let Link::Open(slot) = &mut *link {
                *slot = Some(Box::new(f));
                return;
            }
        }
        f();
    }

    /// Mark the inherited connection as ended and run what [`Self::on_disconnect`] registered.
    #[cfg(unix)]
    fn disconnect(&self) {
        let before = std::mem::replace(&mut *lock_link(&self.inner.link), Link::Ended);
        // The subscriber goes too, so the streaming thread stops waiting for a frame.
        self.inner
            .subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        if let Link::Open(Some(f)) = before {
            f();
        }
    }

    /// Publish a session message (§5 `frame`): assign the next `seq`, buffer it for replay, and
    /// broadcast it to every subscriber. Returns the assigned `seq`.
    pub fn publish(&self, msg: Value, author: Option<String>) -> u64 {
        let frame = {
            let mut hub = self.inner.hub.lock().unwrap();
            let seq = hub.high_water() + 1;
            let frame = AgentFrame::Frame {
                seq,
                ts: now_ms(),
                author,
                msg,
            };
            hub.record(frame.clone());
            frame
        };
        self.inner
            .subs
            .lock()
            .unwrap()
            .retain(|tx| tx.send(frame.clone()).is_ok());
        match frame {
            AgentFrame::Frame { seq, .. } => seq,
            _ => 0, // unreachable
        }
    }

    /// Publish an already-built **seq'd** frame — the §7 `permission_request`/`question_request`
    /// prompts and their `*_resolved` pairs.
    ///
    /// [`Self::publish`] can only carry a `frame` message, and a §7 prompt is its own variant
    /// rather than a `msg` envelope, so it needs a way in. The `seq` is assigned here because
    /// this is the only writer of the hub and a caller cannot know the next number.
    pub fn publish_frame(&self, build: impl FnOnce(u64) -> AgentFrame) -> u64 {
        let frame = {
            let mut hub = self.inner.hub.lock().unwrap();
            let seq = hub.high_water() + 1;
            let frame = build(seq);
            hub.record(frame.clone());
            frame
        };
        let seq = frame_seq(&frame).unwrap_or(0);
        self.inner
            .subs
            .lock()
            .unwrap()
            .retain(|tx| tx.send(frame.clone()).is_ok());
        seq
    }

    /// The current **high-water mark** (spec §6).
    #[must_use]
    pub fn high_water(&self) -> u64 {
        self.inner.hub.lock().unwrap().high_water()
    }

    /// Route inbound frames to `session` from now on (#855).
    ///
    /// Binding is what makes a `say` a turn. A server nobody routed to keeps answering the routed
    /// kinds with `not_routed`, byte-identically to before, so a read-only embedder that wants
    /// only the render path is unaffected.
    ///
    /// Idempotent in effect: a second call replaces the destination, and frames already queued to
    /// the old one are not re-sent.
    #[cfg(unix)]
    pub fn route_inbound(&self, session: InboundSender) {
        *self.inner.inbound.lock().unwrap() = Some(session);
    }

    /// The current inbound destination, cloned. `None` = read-only serving.
    #[cfg(unix)]
    fn inbound(&self) -> Option<InboundSender> {
        self.inner.inbound.lock().unwrap().clone()
    }

    /// Claim a `say` for delivery, or `false` if this exact one was already delivered (#855
    /// review).
    ///
    /// Identity is the client's `id` plus the text. A frame with no `id` cannot be recognised on a
    /// resend, so it is never deduped — refusing it would silently drop a distinct prompt, and
    /// running it twice is the lesser fault.
    ///
    /// The window is bounded ([`SAY_DEDUPE_WINDOW`]) because a long session would otherwise grow
    /// this without limit. It is deliberately small: a reconnect resend follows within seconds, and
    /// a genuinely repeated prompt minutes later SHOULD run again.
    #[cfg(unix)]
    fn claim_say(&self, key: &str) -> bool {
        let mut seen = self.inner.seen_says.lock().unwrap();
        if seen.iter().any(|s| s == key) {
            return false;
        }
        seen.push_back(key.to_string());
        while seen.len() > SAY_DEDUPE_WINDOW {
            seen.pop_front();
        }
        true
    }

    /// Un-claim a `say` whose delivery was refused, so the client's resend still counts (#855
    /// review).
    ///
    /// Without this a `not_routed` would burn the key: the client's retry, once a session binds,
    /// would be told `duplicate` for a prompt that never reached the session at all.
    #[cfg(unix)]
    fn release_say(&self, key: &str) {
        self.inner.seen_says.lock().unwrap().retain(|s| s != key);
    }

    fn subscribe(&self) -> Receiver<AgentFrame> {
        let (tx, rx) = mpsc::channel();
        self.inner.subs.lock().unwrap().push(tx);
        rx
    }

    fn ready(&self, seq: u64, replay: bool) -> AgentFrame {
        AgentFrame::Ready {
            proto: PROTO,
            agent: self.inner.agent.clone(),
            session: self.inner.session.clone(),
            seq,
            replay,
            participants: Vec::new(),
            pending: Vec::new(),
        }
    }
}

/// Bind `path` owner-only (`0600`) with no permissive window (#383).
///
/// `UnixListener::bind` creates the inode with `0777 & !umask` — `0755` under the default `022` —
/// so binding in place and chmod-ing afterwards leaves a window in which another local user could
/// open the socket; on the `/tmp` fallback path any local user can reach it. Moving the
/// process-wide umask is not free (it is global state another thread would race), so the socket is
/// bound inside a private `0700` directory, narrowed to `0600`, and then `rename`d onto `path`:
/// `rename(2)` is atomic, so the socket never exists at `path` with a wider mode.
///
/// A path that already exists is refused exactly as `bind` refused it, and the existing file is
/// left untouched — a `rename` would otherwise overwrite it (the pre-existing "already in use"
/// contract is load-bearing: `herdr_launch` refuses before running herdr).
#[cfg(unix)]
fn bind_owner_only(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);

    // One private staging directory per bind, same parent so the rename stays on one filesystem.
    // The name is deliberately SHORT: `sun_path` is 104 bytes on macOS and the caller's own path
    // was already sized against that budget (`herdr_launch` has a test for it), so a long scratch
    // name would push the bind past the limit. `pid` + a per-process counter is unique and 15 bytes.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let scratch = parent.join(format!(
        ".jh{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    // `DirBuilder::mode` is masked by the umask, so narrow it explicitly too.
    if let Err(e) = std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)) {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(e);
    }
    let staged = scratch.join("s");
    let listener = match UnixListener::bind(&staged) {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&scratch);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(e);
    }
    // Same refusal `bind` gives for a path already in use, checked BEFORE the rename so the
    // pre-existing file is not replaced (the "already in use" contract is load-bearing).
    if std::fs::symlink_metadata(path).is_ok() {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("{} already exists", path.display()),
        ));
    }
    if let Err(e) = std::fs::rename(&staged, path) {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(e);
    }
    // The staging directory is empty now; removing it just drops the scratch name.
    let _ = std::fs::remove_dir(&scratch);
    Ok(listener)
}

/// A bound, listening server. Dropping it removes the socket file.
pub struct Server {
    producer: Producer,
    path: PathBuf,
    #[cfg(unix)]
    _accept: thread::JoinHandle<()>,
}

impl Server {
    /// Bind `path` (created mode `0600`) and start accepting subscribers in a background thread.
    ///
    /// #383: the `0600` holds from the moment the socket appears at `path`, not only after a
    /// `set_permissions` a moment later. `UnixListener::bind` creates the inode with
    /// `0777 & !umask`, so under the default `022` it is **0755** for the window between the create
    /// and the chmod — long enough for another local user to open the socket, and on the `/tmp`
    /// fallback path any local user can reach it. [`bind_owner_only`] closes that window by
    /// binding inside a private `0700` directory, narrowing to `0600`, then `rename`-ing onto
    /// `path` atomically.
    #[cfg(unix)]
    pub fn bind(path: &Path, agent: &str, session: &str) -> std::io::Result<Self> {
        let listener = bind_owner_only(path)?;
        let producer = Producer::new(agent.to_string(), session.to_string(), 1024);
        // #383: the ONE peer allowed to drive this session is the herdr that launched it, and that
        // identity is recorded HERE, at the herdr launch path, before a single connection can be
        // accepted: pid plus starttime, so a recycled pid cannot impersonate it later.
        let driver = launch_driver();
        let accept_producer = producer.clone();
        let _accept = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let p = accept_producer.clone();
                thread::spawn(move || {
                    let _ = serve_connection(p, stream, Access::Peer(driver));
                });
            }
        });
        Ok(Self {
            producer,
            path: path.to_path_buf(),
            _accept,
        })
    }

    /// No producer socket can be bound on this target yet (#365).
    #[cfg(windows)]
    pub fn bind(_path: &Path, _agent: &str, _session: &str) -> std::io::Result<Self> {
        Err(unsupported())
    }

    /// The publish handle (clone it to publish from other threads).
    #[must_use]
    pub fn producer(&self) -> Producer {
        self.producer.clone()
    }

    /// The bound socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What the kernel can actually establish about the process on the other end of a connection.
///
/// #383: the `uid` alone cannot decide anything here. The socket is `0600` owner-only and every
/// process this session spawns — a Bash tool child, an MCP server child — runs as **the same uid**,
/// so a uid check passes the attacker. The `pid` is what makes the ancestry walk below possible.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeerIdentity {
    uid: u32,
    pid: u32,
}

/// The **positive** identity of the one peer allowed to DRIVE this session: the herdr process that
/// launched it, by pid **and** start time (#383 rework, security).
///
/// The first cut of this gate was a NEGATIVE test — "refuse a peer that descends from this
/// process" — and a negative test is beaten by falsifying its premise. A Bash or MCP tool child
/// that detaches (fork + `setsid`, then the intermediate exits, so the survivor is reparented to
/// init or a subreaper; or plain `nohup … &` under a reaper) is **no longer a descendant**, so the
/// walk found nothing to refuse and the child could still answer its own permission prompt.
///
/// So the rule is inverted: nothing drives the session unless it IS herdr. [`launch_driver`]
/// records the launching herdr process at bind time, and a connecting peer is accepted only when
/// its kernel-reported pid matches **and** that pid's `starttime` still equals the recorded one —
/// the second field is what defeats pid reuse by a later, unrelated process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverIdentity {
    /// The herdr process's pid, as recorded when this session launched.
    pub pid: u32,
    /// Its `starttime` (`/proc/<pid>/stat` field 22 on Linux, `pbi_start_tvsec`/`tvusec` on
    /// macOS). A pid recycled onto a new process does not match it.
    pub starttime: u64,
}

/// This process's effective uid.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` takes no argument, has no precondition and cannot fail.
    unsafe { libc::geteuid() }
}

/// The kernel-reported identity of the peer on `stream`.
///
/// Linux spells it `SO_PEERCRED` (pid + uid + gid in one `ucred`); macOS spells the uid with
/// `getpeereid(2)` and the pid with `getsockopt(LOCAL_PEERPID)` — the darwin arm performs the same
/// check, it is not a no-op (#357 S3). On any other unix there is no peer credential this crate can
/// read, so the caller treats the peer as unauthenticated and refuses it the session's controls.
#[cfg(target_os = "linux")]
fn peer_identity(stream: &UnixStream) -> std::io::Result<PeerIdentity> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a correctly sized `ucred` out-buffer and `len` its byte length; the fd is
    // a live connected unix socket owned by `stream`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(PeerIdentity {
        uid: cred.uid,
        pid: cred.pid.max(0) as u32,
    })
}

/// macOS arm of [`peer_identity`]: `getpeereid` for the uid, `LOCAL_PEERPID` for the pid.
#[cfg(target_os = "macos")]
fn peer_identity(stream: &UnixStream) -> std::io::Result<PeerIdentity> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `euid`/`egid` are valid out-pointers and the fd is a live connected unix socket.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // `getpeereid` reports the uid but not the pid, and the pid is what the ancestry walk needs:
    // `LOCAL_PEERPID` is darwin's spelling of the same kernel credential.
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` is a correctly sized out-buffer and `len` its byte length.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            std::ptr::addr_of_mut!(pid).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(PeerIdentity {
        uid: euid,
        pid: pid.max(0) as u32,
    })
}

/// Any other unix: no peer credential this crate can read, so no identity — and the caller fails
/// closed on that rather than assuming the peer is trustworthy.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn peer_identity(_stream: &UnixStream) -> std::io::Result<PeerIdentity> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no peer credential on this target",
    ))
}

/// The parent pid of `pid`, or `None` when the process table cannot answer.
///
/// Linux reads `/proc/<pid>/stat`; macOS asks `proc_pidinfo` for the BSD info block. Both spell the
/// same thing, and `None` is honest: the caller must not read a failure as "not a descendant".
#[cfg(target_os = "linux")]
fn ppid_of(pid: u32) -> Option<u32> {
    // Field 2 (`comm`) is parenthesised and may itself contain spaces AND parentheses, so the only
    // safe split is at the LAST `)`: after it come `state`, then `ppid` as the second field.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    let mut fields = rest.split_whitespace();
    fields.next()?; // state (field 3)
    fields.next()?.parse().ok() // ppid (field 4)
}

/// macOS arm of [`ppid_of`]: `proc_pidinfo(PROC_PIDTBSDINFO)` → `pbi_ppid`.
#[cfg(target_os = "macos")]
fn ppid_of(pid: u32) -> Option<u32> {
    Some(bsd_info(pid)?.pbi_ppid)
}

/// Mach's per-process info block, or `None` when the kernel will not give one.
#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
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
    // A short read is not a complete block — same check `sage_node.rs` makes for `starttime`.
    if rc != size {
        return None;
    }
    Some(info)
}

/// No process-table query on this target — the walk cannot establish anything.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn ppid_of(_pid: u32) -> Option<u32> {
    None
}

/// The field-22 `starttime` of `/proc/<pid>/stat` — the recycled-pid discriminator (#383).
///
/// Same parse as [`ppid_of`]: split at the LAST `)`, because `comm` may hold spaces and
/// parentheses; after it, field 3 is token 0, so field 22 is token index 19.
#[cfg(target_os = "linux")]
fn proc_starttime(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// Mach's arm of [`proc_starttime`]: the start time folded into one microsecond value, so a pid
/// recycled within the same second cannot read as the original.
#[cfg(target_os = "macos")]
fn proc_starttime(pid: u32) -> Option<u64> {
    let info = bsd_info(pid)?;
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// No start time on this target, so nothing recorded could ever match — the caller fails closed.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn proc_starttime(_pid: u32) -> Option<u64> {
    None
}

/// The `comm` (executable name) of `pid`, or `None` when it cannot be read.
#[cfg(target_os = "linux")]
fn process_comm(pid: u32) -> Option<String> {
    Some(
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()?
            .trim_end()
            .to_string(),
    )
}

/// Mach's arm of [`process_comm`]: the BSD info block's own `pbi_comm`.
#[cfg(target_os = "macos")]
fn process_comm(pid: u32) -> Option<String> {
    let info = bsd_info(pid)?;
    let raw: Vec<u8> = info
        .pbi_comm
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8(raw).ok()
}

/// No `comm` on this target.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn process_comm(_pid: u32) -> Option<String> {
    None
}

/// The herdr process that launched this session, recorded at bind time (#383).
///
/// Walks this process's own ancestors and takes the FIRST one whose `comm` is `herdr` — the herdr
/// server that owns the pane — recording its pid and its start time. `None` when no herdr is on
/// the chain (a plain launch, or a harness whose stub herdr is not an ancestor): the caller then
/// admits only its own process, which is the fail-closed direction.
#[cfg(unix)]
#[must_use]
pub fn launch_driver() -> Option<DriverIdentity> {
    let mut cur = std::process::id();
    // A real chain is `jack → shell → herdr`; the cap only guards a racing or corrupt table.
    for _ in 0..64 {
        let parent = ppid_of(cur)?;
        // `0` is "no parent" and `1` (init) is not herdr: the chain has ended with no herdr on it.
        if parent <= 1 || parent == cur {
            return None;
        }
        if process_comm(parent).as_deref() == Some("herdr") {
            return Some(DriverIdentity {
                pid: parent,
                starttime: proc_starttime(parent)?,
            });
        }
        cur = parent;
    }
    None
}

/// No process table to walk on this target, so no driver can be recorded.
#[cfg(not(unix))]
#[must_use]
pub fn launch_driver() -> Option<DriverIdentity> {
    None
}

/// Whether `peer` may **drive** this session: `say`, `interrupt`, and the HITL replies that decide
/// a pending tool call (#383).
///
/// The producer socket is `0600` and owner-only, but every process the session spawns runs as the
/// same uid and can reach it, so ancestry cannot decide this — a detached child is not a
/// descendant — and the uid cannot either. What decides it is IDENTITY: the peer is this very
/// process (our own code, and the in-crate tests, which is never a tool child) or it IS the herdr
/// process [`launch_driver`] recorded, matched on both pid and start time.
#[cfg(unix)]
fn may_drive(peer: PeerIdentity, driver: Option<DriverIdentity>, me: u32) -> bool {
    if peer.uid != current_uid() || peer.pid == 0 {
        return false;
    }
    if peer.pid == me {
        return true;
    }
    let Some(driver) = driver else {
        return false;
    };
    // Both halves: the pid, and that this pid is STILL the process recorded at launch. A pid
    // recycled onto a child after the original herdr exited fails the second half.
    peer.pid == driver.pid && proc_starttime(driver.pid) == Some(driver.starttime)
}

/// [`may_drive`] for a live connection, reading the peer's kernel credential.
#[cfg(unix)]
fn may_drive_session(stream: &UnixStream, driver: Option<DriverIdentity>) -> bool {
    let Ok(peer) = peer_identity(stream) else {
        return false;
    };
    may_drive(peer, driver, std::process::id())
}

/// What lets a connection drive the session.
#[cfg(unix)]
#[derive(Clone)]
enum Access {
    /// A peer of the bound socket: decided per frame, by [`may_drive_session`].
    Peer(Option<DriverIdentity>),
    /// The descriptor inherited at launch: holding its other end is the permission.
    /// Kept only for its `Drop`.
    Inherited { _lifeline: Lifeline },
}

#[cfg(unix)]
impl Access {
    fn may_drive(&self, stream: &UnixStream) -> bool {
        match self {
            Self::Peer(driver) => may_drive_session(stream, *driver),
            Self::Inherited { .. } => true,
        }
    }

    fn is_inherited(&self) -> bool {
        matches!(self, Self::Inherited { .. })
    }
}

/// Ends an inherited connection when dropped. The streaming thread and the reading thread each hold
/// one, so whichever stops first, for whatever reason (a panic included), ends it for both.
#[cfg(unix)]
#[derive(Clone)]
struct Lifeline {
    producer: Producer,
    stream: Arc<UnixStream>,
}

#[cfg(unix)]
impl Drop for Lifeline {
    fn drop(&mut self) {
        // Shut down, not only closed: this also wakes the other thread out of a blocked read or
        // write, and it does not need the writer lock that thread may be holding.
        let _ = self.stream.shutdown(Shutdown::Both);
        self.producer.disconnect();
    }
}

/// Lock the link state, recovering from a poisoned mutex: a panic elsewhere must not keep the end
/// of the connection from being recorded.
#[cfg(unix)]
fn lock_link(link: &Mutex<Link>) -> std::sync::MutexGuard<'_, Link> {
    link.lock().unwrap_or_else(|e| e.into_inner())
}

/// The write half both threads of a connection share.
#[cfg(unix)]
struct FrameWriter {
    stream: UnixStream,
    /// Whether a failed write ends the connection. Only for an inherited one, where a peer that
    /// cannot be answered must not leave a prompt waiting.
    ends_on_error: bool,
}

/// Serve one connection: read `hello`, send `ready` + replay, then stream live frames (§4–§6).
///
/// After the handshake the connection keeps **reading** as well as writing (§4): an inbound
/// reader thread answers `ping` with `pong` and refuses the frames this agent does not yet route
/// with a named `error`, while this thread streams live `frame`s. Both write through one mutex, so
/// no two threads can interleave halves of a line on the same socket — `try_clone` hands out a
/// second fd, which is *not* write atomicity.
#[cfg(unix)]
fn serve_connection(producer: Producer, stream: UnixStream, access: Access) -> std::io::Result<()> {
    // #383: the peer's kernel credential is read here and the driver verdict is RE-DERIVED per
    // driving frame inside `serve_inbound` (see below) — a connection may render the session as a
    // viewer, but only the herdr recorded at launch may drive it. An inherited descriptor is the
    // exception: whoever holds its other end launched this process.
    let read_half = stream.try_clone()?;
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;

    // First client frame is `hello` (§10). A non-hello first frame → `error` + close.
    // Capped like every other read (#855 review): `hello` is tiny, but it is the peer's first
    // chance to send something unbounded and the connection is not even established yet.
    let line = match read_client_line(&mut reader, &access)? {
        ClientLine::Frame(line) => line,
        ClientLine::Eof => return Ok(()), // client disconnected before hello
        // An oversized hello is a malformed hello: same answer, same close.
        ClientLine::TooLong => String::new(),
    };
    let from_seq = match serde_json::from_str::<ClientFrame>(line.trim_end()) {
        Ok(ClientFrame::Hello { from_seq, .. }) => from_seq,
        _ => {
            let err = AgentFrame::Error {
                code: "busy".into(),
                reference: None,
                message: "expected hello as the first frame".into(),
            };
            writer.write_all(encode(&err)?.as_bytes())?;
            return Ok(());
        }
    };

    // Subscribe BEFORE the `ready` snapshot. A publish landing between the snapshot and the
    // subscribe would be recorded (raising the high-water mark) yet never fanned out to this
    // connection — the client would then wait forever for a frame the server never sends.
    let rx = producer.subscribe();

    // Snapshot the high-water mark and the replay set under one lock so the two agree.
    let (high_water, replay) = {
        let hub = producer.inner.hub.lock().unwrap();
        let replay: Vec<AgentFrame> = from_seq
            .map(|from| hub.replay_from(from).into_iter().cloned().collect())
            .unwrap_or_default();
        (hub.high_water(), replay)
    };

    // `ready` first, carrying the HIGH-WATER mark; `replay` marks a catch-up connection (§6).
    // Written before the inbound reader exists, so `ready` → replay → live stays strictly ordered
    // (§6) with no response able to interleave into the catch-up window.
    let ready = producer.ready(high_water, from_seq.is_some());
    writer.write_all(encode(&ready)?.as_bytes())?;

    // Replay held frames with `seq > from_seq` (§6).
    for f in &replay {
        writer.write_all(encode(f)?.as_bytes())?;
    }

    // From here two threads write: this one streams, the reader answers. The mutex spans each
    // complete line, which is what keeps a `pong` from being spliced into the middle of a `frame`.
    let writer = Arc::new(Mutex::new(FrameWriter {
        stream: writer,
        ends_on_error: access.is_inherited(),
    }));
    let inbound_writer = Arc::clone(&writer);
    // Resolved once per connection, not per frame: a frame already being read belongs to the
    // destination that was bound when the connection opened.
    // #874: the inbound destination is resolved per FRAME inside the reader, not once here. A
    // client may say hello, and even `say`, before the session has called `route_inbound` — a chat
    // client does exactly that the moment it sees `ready`. Binding the `None` seen at accept time
    // into the connection made that first turn unroutable forever: the turn ran, and the client got
    // no frames for it at all.
    let inbound_producer = producer.clone();
    let inbound_access = access.clone();
    thread::spawn(move || {
        serve_inbound(
            &inbound_writer,
            &mut reader,
            inbound_producer,
            inbound_access,
        )
    });

    // Live: stream frames until the client disconnects. A catch-up connection subscribed
    // before the snapshot, so frames at or below the high-water mark can also arrive on the
    // channel; those were replayed above, so skip them rather than send them twice.
    for frame in rx {
        if from_seq.is_some() && frame_seq(&frame).is_some_and(|seq| seq <= high_water) {
            continue;
        }
        let mut w = lock_writer(&writer);
        if w.stream.write_all(encode(&frame)?.as_bytes()).is_err() {
            break;
        }
        let _ = w.stream.flush();
    }
    Ok(())
}

/// Lock the shared writer, recovering from a poisoned mutex.
///
/// This server outlives many connections on the same thread; if any in-flight reply ever panics
/// while holding the lock, an `unwrap()` here would turn that one panic into a connection that
/// can never answer again. The stream itself carries no invariant the panic could have corrupted,
/// so taking the guard back out of the poison is correct.
#[cfg(unix)]
fn lock_writer(writer: &Mutex<FrameWriter>) -> std::sync::MutexGuard<'_, FrameWriter> {
    writer.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write one frame through the shared writer, as a whole line (§3 newline framing).
#[cfg(unix)]
fn write_shared(writer: &Mutex<FrameWriter>, frame: &AgentFrame) {
    let Ok(line) = encode(frame) else { return };
    let mut w = lock_writer(writer);
    if w.stream.write_all(line.as_bytes()).is_err() {
        if w.ends_on_error {
            // The reader sees end of file and ends the connection.
            let _ = w.stream.shutdown(Shutdown::Both);
        }
        return;
    }
    let _ = w.stream.flush();
}

/// A named `error` (§5). `code` is an open string; `ref` is echoed **only** when the offending
/// client frame carried an `id` (§4:88-89).
#[cfg(unix)]
fn error_frame(code: &str, reference: Option<String>, message: String) -> AgentFrame {
    AgentFrame::Error {
        code: code.to_string(),
        reference,
        message,
    }
}

/// The `type` values §4 defines. Used to tell "a frame this agent predates" from "a frame this
/// agent knows, sent malformed" — both fail the same enum decode, but they are different faults
/// and a client can act on the difference.
#[cfg(unix)]
const KNOWN_CLIENT_TYPES: [&str; 6] = [
    "hello",
    "say",
    "ping",
    "interrupt",
    "permission_reply",
    "question_reply",
];

/// Read client frames after `hello` until the peer goes away (§4).
///
/// `ping` is answered with `pong`. The frames this agent understands but does not yet route
/// (`say`, `interrupt`, the §7 HITL replies) are answered with a **named** `error` rather than
/// silence: a client that gets no answer cannot tell "not yet implemented" from "the session is
/// wedged", and silence is the failure mode #178 exists to remove.
/// One read off the client, as [`read_capped_line`] reports it.
#[cfg(unix)]
enum ClientLine {
    /// A whole frame, newline included.
    Frame(String),
    /// A frame over [`MAX_FRAME_BYTES`]. Already drained, so the next read starts clean.
    TooLong,
    /// The peer closed.
    Eof,
}

/// Read one newline-terminated client frame, refusing rather than growing without limit (#855
/// review).
///
/// `read_line` sizes its buffer to whatever the peer sends, so one line could grow unbounded. The
/// read runs through a `take` of [`MAX_FRAME_BYTES`]; when no newline turned up inside that, the
/// remainder is drained in bounded `fill_buf` chunks so the next frame still starts at a line
/// boundary instead of parsing as the tail of the giant one.
///
/// A frame that merely FITS (the common case) is read whole, and `fill_buf` empty afterwards means
/// the peer simply has nothing more yet — not an overrun.
#[cfg(unix)]
fn read_capped_line(reader: &mut BufReader<UnixStream>) -> std::io::Result<ClientLine> {
    let mut line = String::new();
    // `&mut *reader` so the `take` moves a reborrow, leaving `reader` usable below.
    let read = (&mut *reader).take(MAX_FRAME_BYTES).read_line(&mut line)?;
    if read == 0 {
        return Ok(ClientLine::Eof);
    }
    if line.ends_with('\n') {
        return Ok(ClientLine::Frame(line));
    }
    if reader.fill_buf()?.is_empty() {
        return Ok(ClientLine::Frame(line));
    }
    loop {
        // Scoped so the `fill_buf` borrow ends before `consume`, which needs `&mut self`.
        let (go, done) = {
            let buf = reader.fill_buf()?;
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (buf.len(), false),
            }
        };
        // Nothing buffered at all: the peer is at EOF mid-frame. Still an overrun.
        if go == 0 {
            return Ok(ClientLine::TooLong);
        }
        reader.consume(go);
        if done {
            return Ok(ClientLine::TooLong);
        }
    }
}

/// [`read_capped_line`] for a connection with this `access`.
///
/// On an inherited descriptor a line the peer did not finish is dropped: it may be the start of an
/// answer to a prompt, and the end of the connection denies that prompt.
#[cfg(unix)]
fn read_client_line(
    reader: &mut BufReader<UnixStream>,
    access: &Access,
) -> std::io::Result<ClientLine> {
    match read_capped_line(reader)? {
        ClientLine::Frame(line) if access.is_inherited() && !line.ends_with('\n') => {
            Ok(ClientLine::Eof)
        }
        other => Ok(other),
    }
}

#[cfg(unix)]
fn serve_inbound(
    writer: &Arc<Mutex<FrameWriter>>,
    reader: &mut BufReader<UnixStream>,
    producer: Producer,
    access: Access,
) {
    loop {
        // #855 review: capped, so one giant line cannot grow the buffer without limit. An overrun is
        // refused by NAME, and the stream is already realigned behind it, so the session survives.
        let line = match read_client_line(reader, &access) {
            Ok(ClientLine::Frame(line)) => line,
            Ok(ClientLine::TooLong) => {
                write_shared(
                    writer,
                    &error_frame(
                        "bad_frame",
                        None,
                        format!("client frame exceeded {MAX_FRAME_BYTES} bytes"),
                    ),
                );
                continue;
            }
            Ok(ClientLine::Eof) | Err(_) => return,
        };
        let text = line.trim_end();
        if text.is_empty() {
            continue;
        }

        // Parse to a Value first so an unknown `type` and malformed JSON stay distinguishable
        // (§8 lets a client send types this agent predates; that is not a syntax error).
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => {
                write_shared(
                    writer,
                    &error_frame(
                        "bad_frame",
                        None,
                        "malformed client frame: not one JSON object per line".into(),
                    ),
                );
                continue;
            }
        };
        let id = value.get("id").and_then(Value::as_str).map(str::to_string);
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if kind.is_empty() {
            write_shared(
                writer,
                &error_frame("bad_frame", id, "client frame has no `type` field".into()),
            );
            continue;
        }

        let frame = match serde_json::from_value::<ClientFrame>(value) {
            Ok(f) => f,
            Err(_) if KNOWN_CLIENT_TYPES.contains(&kind.as_str()) => {
                write_shared(
                    writer,
                    &error_frame(
                        "bad_frame",
                        id,
                        format!("`{kind}` is a known type but this frame does not match its shape"),
                    ),
                );
                continue;
            }
            Err(_) => {
                write_shared(
                    writer,
                    &error_frame(
                        "unsupported",
                        id,
                        format!("unsupported client frame type: {kind}"),
                    ),
                );
                continue;
            }
        };

        match frame {
            // §4:83 — reply `pong`. Measured bare (`agent-stream-frames.log:9`), and bare even
            // when the ping carried an id (`:19`): `ref` is obliged only on `error`, so the id is
            // deliberately not echoed and the answer is not seq'd.
            ClientFrame::Ping { .. } => write_shared(writer, &AgentFrame::Pong),
            // `hello` is the first frame only (§4:81). A repeat is a protocol violation, not a
            // re-handshake; answering it keeps the connection usable instead of silently ignored.
            ClientFrame::Hello { .. } => write_shared(
                writer,
                &error_frame(
                    "bad_frame",
                    id,
                    "hello is only valid as the first frame".into(),
                ),
            ),
            // Understood, not yet routed. `busy` is the one code the spec establishes and it is
            // already used by the pre-`hello` path for a different condition, so this uses its own.
            //
            // #855: `say` and `interrupt` are ROUTED — an unbound agent (read-only serving) keeps
            // the old answer, so `-p` and every embedder without a session is unchanged.
            //
            // The reply channel is a fresh channel per frame, and a frame is delivered only when
            // `route_inbound` has bound a session. A `send` failing means the session went away
            // between the check and the send; the client then gets `not_routed` rather than an
            // answer that will never come.
            ClientFrame::Say { .. }
            | ClientFrame::Interrupt { .. }
            | ClientFrame::PermissionReply { .. }
            | ClientFrame::QuestionReply { .. } => {
                // #383: these four DRIVE the session — a `say` is a user turn, and a
                // `permission_reply`/`question_reply` decides a pending tool call. The peer is
                // RE-CHECKED here, per frame: it must BE the herdr recorded at launch (pid plus
                // its still-matching starttime) or this very process. A same-uid process that is
                // merely alive cannot drive, and neither can a detached tool child — that is why
                // the gate is positive identity, not "not a descendant". `author` is advisory and
                // is never what decides this.
                if !access.may_drive(reader.get_ref()) {
                    write_shared(
                        writer,
                        &error_frame(
                            "permission_denied",
                            id,
                            "this connection may not drive the session: the peer is not the herdr \
                             that launched it (only herdr, or this process, may answer a prompt)"
                                .into(),
                        ),
                    );
                    continue;
                }
                // #874: resolved HERE, per frame. A `say` that arrives before the session has bound
                // its queue must route to the queue that appears a moment later, rather than to the
                // `None` this connection happened to open on.
                //
                // #855 review: exactly-once across RECONNECTS, and across two live sockets. This is
                // claimed session-wide (not per connection) because the same step is what both
                // faults need: a client that reconnects resends the `say` it could not confirm, and
                // that arrives on a different socket than the first copy.
                //
                // Only a `say` with an id can be recognised on a resend. The claim is made before
                // the send and rolled back if the send fails, so a refused delivery is not burned.
                let key = match &frame {
                    ClientFrame::Say {
                        id: Some(id), text, ..
                    } => Some(format!("{id}\u{0}{text}")),
                    _ => None,
                };
                if let Some(key) = &key {
                    if !producer.claim_say(key) {
                        // Already delivered. Answer on this connection so the resent turn is
                        // confirmed rather than silently swallowed; the prompt does not run twice.
                        write_shared(
                            writer,
                            &error_frame(
                                "duplicate",
                                id,
                                "this say was already delivered; the prompt is not run again"
                                    .into(),
                            ),
                        );
                        continue;
                    }
                }
                if let Some(sink) = producer.inbound() {
                    let (tx, rx) = mpsc::channel::<AgentFrame>();
                    if sink.send(InboundFrame { frame, reply: tx }).is_ok() {
                        // The answering thread is gone the moment it sends, so this one ends with
                        // the first frame: `recv` returning `Err` is the normal exit, and the
                        // scope is one reply, never the connection's growth.
                        let writer = Arc::clone(writer);
                        thread::spawn(move || {
                            while let Ok(frame) = rx.recv() {
                                write_shared(&writer, &frame);
                            }
                        });
                        continue;
                    }
                }
                // Not routed: release the claim, so the client may resend once a session binds.
                if let Some(key) = &key {
                    producer.release_say(key);
                }
                write_shared(
                    writer,
                    &error_frame(
                        "not_routed",
                        id,
                        format!("`{kind}` had no session to route to"),
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn tmp_sock(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "jack-herdr-{}-{}-{}.sock",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// A test-side client with bounded waits. A blocking `UnixStream` read on a server that
    /// never writes would hang the job until GitLab reclaims it; with a timeout it is a
    /// failing test in ~2s that names the wait.
    fn connect(path: &Path) -> UnixStream {
        let client = UnixStream::connect(path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("set write timeout");
        client
    }

    fn read_frame(r: &mut BufReader<UnixStream>) -> AgentFrame {
        let mut line = String::new();
        match r.read_line(&mut line) {
            Ok(_) => serde_json::from_str(line.trim_end()).expect("parse frame"),
            Err(e) => panic!("read frame: the server wrote nothing within the test timeout: {e}"),
        }
    }

    /// A producer on one end of a socketpair, the other end, a routed queue, and a channel that
    /// hears the end of the connection.
    fn inherited() -> (Producer, UnixStream, Receiver<InboundFrame>, Receiver<()>) {
        let (ours, theirs) = UnixStream::pair().expect("socketpair");
        ours.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        ours.set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let producer = Producer::serve_inherited(theirs, "jack", "s-fd").expect("serve");
        let (tx, routed) = mpsc::channel();
        producer.route_inbound(tx);
        let (tx, ended) = mpsc::channel();
        producer.on_disconnect(move || tx.send(()).unwrap());
        (producer, ours, routed, ended)
    }

    fn say_hello(mut stream: &UnixStream, from_seq: Option<u64>) -> AgentFrame {
        let hello = ClientFrame::Hello {
            proto: PROTO,
            client: "supervisor".into(),
            from_seq,
            id: None,
        };
        stream
            .write_all(encode(&hello).unwrap().as_bytes())
            .unwrap();
        read_frame(&mut BufReader::new(stream.try_clone().unwrap()))
    }

    const ALLOW: &str =
        r#"{"type":"permission_reply","request_id":"p1","decision":"allow","author":"alice"}"#;

    const SOON: Duration = Duration::from_secs(2);

    /// The inherited connection may drive, and what was published before `hello` is replayed.
    #[test]
    fn an_inherited_connection_drives_and_gets_what_came_before_hello() {
        let (producer, ours, routed, _ended) = inherited();
        producer.publish(json!({"type": "assistant"}), None);
        match say_hello(&ours, Some(0)) {
            AgentFrame::Ready { seq, replay, .. } => assert!(seq == 1 && replay),
            other => panic!("expected ready, got {other:?}"),
        }
        (&ours).write_all(format!("{ALLOW}\n").as_bytes()).unwrap();
        let got = routed.recv_timeout(SOON).expect("the reply is routed");
        assert!(matches!(got.frame, ClientFrame::PermissionReply { .. }));
    }

    /// Holding the descriptor is what permits driving, not who the peer is: a peer the bound socket
    /// refuses is not asked for its identity here.
    #[test]
    fn only_the_bound_socket_asks_who_the_peer_is() {
        let (stream, _peer) = UnixStream::pair().expect("socketpair");
        let access = Access::Inherited {
            _lifeline: Lifeline {
                producer: Producer::new("jack".into(), "s".into(), 1),
                stream: Arc::new(stream.try_clone().unwrap()),
            },
        };
        assert!(access.may_drive(&stream));
        assert!(!may_drive(
            PeerIdentity {
                uid: current_uid(),
                pid: 1
            },
            None,
            std::process::id()
        ));
    }

    /// Every way the connection can end is reported, before and after `hello`.
    #[test]
    fn the_end_of_an_inherited_connection_is_reported() {
        type End = fn(UnixStream);
        let ends: [(&str, End); 5] = [
            ("closed before hello", drop),
            ("not a hello", |mut s| {
                s.write_all(b"{\"type\":\"ping\"}\n").unwrap();
                // Kept open: here it is this side that ends the connection.
                std::mem::forget(s);
            }),
            ("hello too long", |mut s| {
                let line = vec![b'x'; MAX_FRAME_BYTES as usize + 1];
                s.write_all(&line).unwrap();
                s.write_all(b"\n").unwrap();
                std::mem::forget(s);
            }),
            ("closed", |s| {
                say_hello(&s, None);
            }),
            ("half-closed", |s| {
                say_hello(&s, None);
                s.shutdown(Shutdown::Write).unwrap();
                std::mem::forget(s);
            }),
        ];
        for (name, end) in ends {
            let (producer, ours, _routed, ended) = inherited();
            end(ours);
            ended
                .recv_timeout(SOON)
                .unwrap_or_else(|_| panic!("`{name}` was not reported"));
            // The session goes on: publishing to nobody is not an error.
            producer.publish(json!({"type": "assistant"}), None);
            // And whoever asks later is told at once.
            let (tx, late) = mpsc::channel();
            producer.on_disconnect(move || tx.send(()).unwrap());
            assert!(late.try_recv().is_ok(), "`{name}`: a late caller waits");
        }
    }

    /// An answer that cannot be written ends an inherited connection, and only that one: the reader
    /// sees end of file.
    #[test]
    fn a_failed_answer_ends_only_an_inherited_connection() {
        for ends_on_error in [true, false] {
            let (ours, _peer) = UnixStream::pair().expect("socketpair");
            let mut reader = ours.try_clone().unwrap();
            reader
                .set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            ours.shutdown(Shutdown::Write).unwrap();
            let writer = Mutex::new(FrameWriter {
                stream: ours,
                ends_on_error,
            });
            write_shared(&writer, &AgentFrame::Pong);
            let ended = matches!(reader.read(&mut [0]), Ok(0));
            assert_eq!(ended, ends_on_error);
        }
    }

    /// A peer that stopped reading fills the socket, so a write is blocked when it hangs up.
    #[test]
    fn a_blocked_write_does_not_hide_the_end() {
        let (producer, ours, _routed, ended) = inherited();
        say_hello(&ours, None);
        for _ in 0..64 {
            producer.publish(json!({"text": "x".repeat(64 * 1024)}), None);
        }
        assert!(ended.recv_timeout(Duration::from_millis(200)).is_err());
        ours.shutdown(Shutdown::Write).unwrap();
        ended.recv_timeout(SOON).expect("the end is reported");
    }

    /// An answer cut off by the end of the connection is not an answer.
    #[test]
    fn half_a_line_before_the_end_is_dropped() {
        let (_producer, ours, routed, ended) = inherited();
        say_hello(&ours, None);
        (&ours).write_all(ALLOW.as_bytes()).unwrap();
        ours.shutdown(Shutdown::Write).unwrap();
        ended.recv_timeout(SOON).expect("the end is reported");
        assert!(routed.try_recv().is_err(), "nothing was routed");
    }

    /// Viewers of the bound socket come and go, so none of them leaving means anything.
    #[test]
    fn a_viewer_leaving_the_bound_socket_is_not_an_end() {
        let path = tmp_sock("viewer-leaves");
        let server = Server::bind(&path, "jack", "s").expect("bind");
        let (tx, ended) = mpsc::channel();
        server
            .producer()
            .on_disconnect(move || tx.send(()).unwrap());
        let client = connect(&path);
        say_hello(&client, None);
        drop(client);
        assert!(ended.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn hello_gets_ready_then_live_frames() {
        let path = tmp_sock("live");
        let server = Server::bind(&path, "jack", "s1").expect("bind");
        let producer = server.producer();

        // A subscriber connects and says hello (live-only, no from_seq).
        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());

        // ready first; its seq is the high-water mark (0 here).
        match read_frame(&mut r) {
            AgentFrame::Ready { seq, .. } => assert_eq!(seq, 0),
            other => panic!("expected ready, got {other:?}"),
        }

        // A published message streams live.
        producer.publish(json!({"type": "assistant"}), None);
        match read_frame(&mut r) {
            AgentFrame::Frame { seq, msg, .. } => {
                assert_eq!(seq, 1);
                assert_eq!(msg["type"], "assistant");
            }
            other => panic!("expected frame, got {other:?}"),
        }
    }

    /// Regression: a publish racing the handshake must still reach the subscriber. The server
    /// used to snapshot `ready` (and the high-water mark) BEFORE subscribing, so a publish in
    /// that gap was recorded but never fanned out — and the client blocked forever on its next
    /// read. Each round publishes the instant `ready` is seen, which is exactly that gap.
    #[test]
    fn a_frame_published_right_after_ready_is_not_lost() {
        let path = tmp_sock("handshake-race");
        let server = Server::bind(&path, "jack", "s4").expect("bind");
        let producer = server.producer();
        for round in 1..=20 {
            let client = connect(&path);
            let mut w = client.try_clone().unwrap();
            w.write_all(
                encode(&ClientFrame::Hello {
                    proto: PROTO,
                    client: "herdr-web".into(),
                    from_seq: None,
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            let mut r = BufReader::new(client.try_clone().unwrap());
            match read_frame(&mut r) {
                AgentFrame::Ready { .. } => {}
                other => panic!("expected ready, got {other:?}"),
            }
            producer.publish(json!({"type": "assistant", "round": round}), None);
            match read_frame(&mut r) {
                AgentFrame::Frame { msg, .. } => assert_eq!(msg["round"], json!(round)),
                other => panic!("expected frame, got {other:?}"),
            }
        }
    }

    #[test]
    fn replay_honours_from_seq() {
        let path = tmp_sock("replay");
        let server = Server::bind(&path, "jack", "s2").expect("bind");
        let p = server.producer();
        for _ in 1..=8 {
            p.publish(json!({"type": "assistant"}), None);
        }
        assert_eq!(p.high_water(), 8);

        // A catch-up subscriber asks from_seq=6 → ready(high-water=8) then replay seq 7,8.
        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: Some(6),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());

        match read_frame(&mut r) {
            AgentFrame::Ready { seq, replay, .. } => {
                assert_eq!(seq, 8, "ready.seq is the high-water mark");
                assert!(replay, "a from_seq connection is in replay");
            }
            other => panic!("expected ready, got {other:?}"),
        }
        let mut seqs = Vec::new();
        for _ in 0..2 {
            match read_frame(&mut r) {
                AgentFrame::Frame { seq, .. } => seqs.push(seq),
                other => panic!("expected frame, got {other:?}"),
            }
        }
        assert_eq!(seqs, vec![7, 8]);
    }

    /// §4:83 + the captured fixture. A `ping` is answered with a bare `pong` while the connection
    /// stays open — the defect #178 names is that the server used to stop reading after `hello`,
    /// so a client's liveness probe was never answered at all.
    #[test]
    fn ping_gets_a_pong_while_the_connection_stays_open() {
        let path = tmp_sock("ping");
        let server = Server::bind(&path, "jack", "s5").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // A bare ping → bare pong.
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Pong => {}
            other => panic!("expected pong, got {other:?}"),
        }

        // A ping that carried `id":"c1"` gets the SAME bare pong — the id is not echoed. Measured
        // at `agent-stream-frames.log:18-19` against the bare case at `:8-9`.
        w.write_all(
            encode(&ClientFrame::Ping {
                id: Some("c1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut line = String::new();
        r.read_line(&mut line).expect("read pong line");
        assert_eq!(
            line.trim_end(),
            r#"{"type":"pong"}"#,
            "no `ref`/`id` is echoed on a pong (§4:88-89 obliges `ref` only on `error`)"
        );
    }

    /// The frames this agent understands but does not yet route are answered with a named `error`
    /// rather than silence: silence cannot be told apart from a wedged session. `ref` is echoed
    /// only when the offending frame carried an `id` (§4:88-89).
    #[test]
    fn unrouted_frames_get_a_named_error_with_their_ref() {
        let path = tmp_sock("unrouted");
        let server = Server::bind(&path, "jack", "s6").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // With an id: `ref` echoes it.
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "please re-run the migration".into(),
                id: Some("c7".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error {
                code,
                reference,
                message,
            } => {
                assert_eq!(
                    code, "not_routed",
                    "a code of its own, not the busy fallback"
                );
                assert_eq!(
                    reference.as_deref(),
                    Some("c7"),
                    "the id is echoed as `ref`"
                );
                assert!(!message.is_empty(), "an error always carries a message");
            }
            other => panic!("expected error, got {other:?}"),
        }

        // Without an id: no `ref`, and the connection is still usable.
        w.write_all(
            encode(&ClientFrame::Interrupt {
                author: "alice".into(),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { reference, .. } => {
                assert!(reference.is_none(), "no id -> no `ref` field");
            }
            other => panic!("expected error, got {other:?}"),
        }

        // Still open: a ping after two errors is answered.
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Pong => {}
            other => panic!("expected pong after errors, connection should be open: {other:?}"),
        }
    }

    /// #855: a bound producer ROUTES `say`/`interrupt` to the session instead of refusing them.
    ///
    /// The whole fix in one test: the frame reaches the session with its text intact, and the
    /// answer the session writes comes back down the same socket as a normal `frame`.
    #[test]
    fn a_bound_session_receives_say_and_replies_on_the_same_socket() {
        let path = tmp_sock("routed");
        let server = Server::bind(&path, "jack", "s8").expect("bind");
        let producer = server.producer();

        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "summarise the diff".into(),
                id: Some("c9".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();

        // The session side got the frame, unwrapped.
        let got = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the bound session receives the say");
        match &got.frame {
            ClientFrame::Say { text, author, .. } => {
                assert_eq!(text, "summarise the diff", "the text arrives verbatim");
                assert_eq!(author, "alice", "the author arrives with it");
            }
            other => panic!("expected say, got {other:?}"),
        }

        // What the session writes back reaches the CLIENT — on this socket, unwrapped.
        got.reply
            .send(AgentFrame::Error {
                code: "busy".into(),
                reference: Some("c9".into()),
                message: "a turn is already in flight".into(),
            })
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error {
                code, reference, ..
            } => {
                assert_eq!(code, "busy");
                assert_eq!(reference.as_deref(), Some("c9"));
            }
            other => panic!("expected the session's reply, got {other:?}"),
        }
    }

    /// #855: an `interrupt` is routed the same way — the server does not decide whether one is
    /// meaningful, because only the session knows if a turn is in flight.
    #[test]
    fn a_bound_session_receives_interrupt() {
        let path = tmp_sock("routedint");
        let server = Server::bind(&path, "jack", "s9").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Interrupt {
                author: "alice".into(),
                id: Some("c1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the bound session receives the interrupt")
            .frame
        {
            ClientFrame::Interrupt { author, .. } => assert_eq!(author, "alice"),
            other => panic!("expected interrupt, got {other:?}"),
        }
    }

    /// #874: a `say` that arrives BEFORE the session bound its queue must route once it has.
    ///
    /// The reported shape: a chat client sends `say` the instant it sees `ready`, the turn runs, and
    /// the client gets NO frames at all — because `serve_connection` resolved the inbound ONCE, at
    /// accept time, and bound that `None` into the connection forever. Here the first `say` is
    /// still refused (nothing is bound yet, and that is correct), so both halves are pinned: the
    /// refusal, then the route on the SAME connection after `route_inbound`.
    #[test]
    fn a_say_that_arrives_before_the_bind_routes_once_it_is_bound() {
        let path = tmp_sock("earlysay");
        let server = Server::bind(&path, "jack", "s11").expect("bind");
        let producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // Before the bind: refused, exactly as an unbound embedder's `say` is.
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "too early".into(),
                id: Some("e1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_routed"),
            other => panic!("expected not_routed before the bind, got {other:?}"),
        }

        // The session binds AFTER this connection opened. THIS is the regression: on main the
        // connection had already frozen its `None`, so this second say was answered not_routed
        // and the client's first turn produced nothing.
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "now it is bound".into(),
                id: Some("e2".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the session receives the say sent after the bind")
            .frame
        {
            ClientFrame::Say { text, .. } => assert_eq!(text, "now it is bound"),
            other => panic!("expected say, got {other:?}"),
        }
    }

    /// #855: an UNBOUND producer keeps the old refusal. Read-only serving (every `-p` embedder)
    /// must not start claiming a route it does not have.
    #[test]
    fn an_unbound_session_still_refuses_a_say() {
        let path = tmp_sock("unbound");
        let server = Server::bind(&path, "jack", "s10").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "hello".into(),
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_routed"),
            other => panic!("expected not_routed, got {other:?}"),
        }
    }

    /// The pre-`hello` refusal keeps its own `busy` code: `ref` is `None` there because the frame
    /// was never parsed, and the reason is a different condition from a not-yet-routed frame.
    #[test]
    fn pre_hello_non_hello_frame_is_still_busy() {
        let path = tmp_sock("prehello");
        let server = Server::bind(&path, "jack", "s7").expect("bind");
        let _producer = server.producer();

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(encode(&ClientFrame::Ping { id: None }).unwrap().as_bytes())
            .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Error {
                code,
                reference,
                message,
            } => {
                assert_eq!(code, "busy");
                assert!(reference.is_none());
                assert_eq!(message, "expected hello as the first frame");
            }
            other => panic!("expected the busy error, got {other:?}"),
        }
    }

    #[test]
    fn socket_is_0600_and_removed_on_drop() {
        let path = tmp_sock("perms");
        {
            let server = Server::bind(&path, "jack", "s3").expect("bind");
            let mode = std::fs::metadata(server.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "socket is owner-only");
        }
        assert!(!path.exists(), "socket removed on drop");
    }

    /// Drive one client as far as a delivered `say`, returning the reader still positioned on the
    /// socket so a test can keep listening for the answer.
    fn hello_said(path: &Path, text: &str, id: &str) -> (UnixStream, BufReader<UnixStream>) {
        let client = connect(path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: text.into(),
                id: Some(id.into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        (client, r)
    }

    /// #855 review (1): the SAME `say` resent on a NEW connection is delivered once.
    ///
    /// This is the reconnect shape: the client's first socket died before the turn's frames came
    /// back, so it reconnects and resends the prompt it could not confirm. The session must see one
    /// prompt, not two, and the resend must be told so rather than silently swallowed.
    #[test]
    fn a_say_resent_on_a_new_connection_is_delivered_once() {
        let path = tmp_sock("dup");
        let server = Server::bind(&path, "jack", "s20").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        // First delivery, on connection 1.
        let (_c1, _r1) = hello_said(&path, "run the tests", "dup1");
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the first say is delivered")
            .frame
        {
            ClientFrame::Say { text, .. } => assert_eq!(text, "run the tests"),
            other => panic!("expected say, got {other:?}"),
        }

        // The client reconnects (a NEW socket) and resends the identical frame.
        let (_c2, mut r2) = hello_said(&path, "run the tests", "dup1");
        match read_frame(&mut r2) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "duplicate"),
            other => panic!("expected duplicate, got {other:?}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "the resent say must NOT be queued a second time"
        );
    }

    /// #855 review (2): the claim is per SESSION, not per connection, so two sockets OPEN AT THE
    /// SAME TIME cannot both deliver the same prompt.
    ///
    /// A per-connection dedupe would pass the reconnect test above and still fail here: both
    /// connections are live, so each would have its own empty table. The session must still see one.
    #[test]
    fn two_live_connections_deliver_a_shared_say_once() {
        let path = tmp_sock("twosock");
        let server = Server::bind(&path, "jack", "s25").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        // Both connections are live at once; the second is the duplicate of the first.
        let (_c1, _r1) = hello_said(&path, "both open", "twin1");
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the first connection delivers");
        let (_c2, mut r2) = hello_said(&path, "both open", "twin1");
        match read_frame(&mut r2) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "duplicate"),
            other => panic!("expected duplicate on the second live socket, got {other:?}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "only one delivery across both live sockets"
        );
    }

    /// #855 review (1): dedupe is by `id`+text, so a DIFFERENT prompt is still delivered, and a
    /// `say` with no `id` (which cannot be recognised on a resend) is always delivered.
    #[test]
    fn dedupe_neither_swallows_a_new_prompt_nor_needs_an_id() {
        let path = tmp_sock("dupneg");
        let server = Server::bind(&path, "jack", "s21").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        // Same id, different text: a different prompt.
        let (_c1, _r1) = hello_said(&path, "first", "same");
        rx.recv_timeout(Duration::from_secs(2)).expect("first");
        let (_c2, _r2) = hello_said(&path, "second", "same");
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("a different text under the same id is a new prompt")
            .frame
        {
            ClientFrame::Say { text, .. } => assert_eq!(text, "second"),
            other => panic!("expected say, got {other:?}"),
        }

        // No id at all: delivered every time, because identity cannot be established.
        for _ in 0..2 {
            let client = connect(&path);
            let mut w = client.try_clone().unwrap();
            w.write_all(
                encode(&ClientFrame::Hello {
                    proto: PROTO,
                    client: "herdr-web".into(),
                    from_seq: None,
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            let mut r = BufReader::new(client.try_clone().unwrap());
            match read_frame(&mut r) {
                AgentFrame::Ready { .. } => {}
                other => panic!("expected ready, got {other:?}"),
            }
            w.write_all(
                encode(&ClientFrame::Say {
                    author: "alice".into(),
                    text: "no id".into(),
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            rx.recv_timeout(Duration::from_secs(2))
                .expect("an id-less say is never deduped");
        }
    }

    /// #855 review (1): a delivery REFUSED because nothing was routed does not burn the claim, so
    /// the client's retry after the bind still counts.
    #[test]
    fn a_say_refused_for_not_routed_can_still_be_resent() {
        let path = tmp_sock("dupnotrouted");
        let server = Server::bind(&path, "jack", "s22").expect("bind");
        let producer = server.producer();

        // Unbound: refused, and the key must be released behind it.
        let (_c1, mut r1) = hello_said(&path, "early", "rel1");
        match read_frame(&mut r1) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_routed"),
            other => panic!("expected not_routed, got {other:?}"),
        }

        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let (_c2, _r2) = hello_said(&path, "early", "rel1");
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the retry after the bind is delivered, not called a duplicate")
            .frame
        {
            ClientFrame::Say { text, .. } => assert_eq!(text, "early"),
            other => panic!("expected say, got {other:?}"),
        }
        // No read on r2: nothing here answers the turn, and the point is the delivery.
    }

    /// #855 review (4): a frame over the cap is refused by NAME and the stream is realigned, so the
    /// very next frame on the same connection still parses.
    #[test]
    fn an_oversized_frame_is_refused_and_the_next_frame_still_parses() {
        let path = tmp_sock("toolong");
        let server = Server::bind(&path, "jack", "s23").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        // One frame whose text alone exceeds the cap, newline terminated like any other.
        let text = "x".repeat(MAX_FRAME_BYTES as usize + 16);
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text,
                id: Some("big".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { code, message, .. } => {
                assert_eq!(code, "bad_frame");
                assert!(
                    message.contains(&MAX_FRAME_BYTES.to_string()),
                    "the refusal names the cap: {message}"
                );
            }
            other => panic!("expected bad_frame for the oversized frame, got {other:?}"),
        }

        // The giant frame must have been fully drained, or this would parse as its tail.
        w.write_all(
            encode(&ClientFrame::Say {
                author: "alice".into(),
                text: "small again".into(),
                id: Some("after".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        match rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the frame after the oversized one is still delivered")
            .frame
        {
            ClientFrame::Say { text, .. } => assert_eq!(text, "small again"),
            other => panic!("expected say, got {other:?}"),
        }
    }

    /// #855 review (3): a `permission_reply` reaches the SESSION, not the connection layer, so the
    /// refusal is the session's own named answer. Only the session can say whether an approval was
    /// expected, and a client that gets no answer wedges on a prompt that will never resolve.
    #[test]
    fn a_permission_reply_is_routed_to_the_session() {
        let path = tmp_sock("hitl");
        let server = Server::bind(&path, "jack", "s24").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        let client = connect(&path);
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        match read_frame(&mut r) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready, got {other:?}"),
        }

        w.write_all(
            encode(&ClientFrame::PermissionReply {
                request_id: "p1".into(),
                decision: "allow".into(),
                author: "alice".into(),
                id: Some("pr1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();

        let got = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the session receives the permission reply");
        match &got.frame {
            ClientFrame::PermissionReply {
                request_id,
                decision,
                ..
            } => {
                assert_eq!(request_id, "p1");
                assert_eq!(decision, "allow");
            }
            other => panic!("expected permission_reply, got {other:?}"),
        }

        // An unbound session still refuses it, by name.
        got.reply
            .send(AgentFrame::Error {
                code: "not_routed".into(),
                reference: Some("pr1".into()),
                message: "no emitter".into(),
            })
            .unwrap();
        match read_frame(&mut r) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_routed"),
            other => panic!("expected not_routed, got {other:?}"),
        }
    }

    /// #383 (the RED test, security's rework): a same-uid client that is **detached** from this
    /// session — what a Bash or MCP tool child becomes after a `setsid` — reads the pending prompt
    /// and answers it `allow`.
    ///
    /// This is the shape the FIRST cut missed: it only refused a DESCENDANT, and a detached child
    /// is reparented (to init or a subreaper) so the ancestry walk found nothing to refuse and
    /// admitted it. The gate is now POSITIVE identity — the peer must BE the herdr recorded at
    /// launch — so a detached child is refused for the same reason any other stranger is.
    ///
    /// The reply MUST NOT reach the session, so the prompt stays pending and a tool cannot approve
    /// itself, and it must be refused by name rather than silently dropped.
    #[test]
    fn a_detached_child_cannot_approve_its_own_pending_prompt() {
        use std::io::Write;

        let path = tmp_sock("detachperm");
        let server = Server::bind(&path, "jack", "s28").expect("bind");
        let producer = server.producer();
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        producer.route_inbound(tx);

        // The operator's own client: same process as the server (the in-crate test stands in for
        // it), so it IS the recorded identity for this launch, and it is still allowed.
        let operator = connect(&path);
        let mut ow = operator.try_clone().unwrap();
        ow.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut or = BufReader::new(operator.try_clone().unwrap());
        match read_frame(&mut or) {
            AgentFrame::Ready { .. } => {}
            other => panic!("expected ready for the operator, got {other:?}"),
        }

        // The attacker: a child that ORPHANS itself — the intermediate spawns the real client and
        // exits, so the survivor is reparented to init (or a subreaper) and is no longer a
        // descendant of this session at all. That is the exact shape that beat the first cut: an
        // ancestry walk from the survivor reached `init`, found no session to refuse, and admitted
        // it. Under the positive-identity gate it is refused like any other stranger.
        let out = std::env::temp_dir().join(format!(
            "jack-herdr-{}-detachperm-out.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&out);
        let exe = std::env::current_exe().expect("the test binary path");
        let status = std::process::Command::new(&exe)
            .args([
                "--exact",
                "server::tests::a_detached_child_cannot_approve_its_own_pending_prompt_helper",
                "--nocapture",
            ])
            .env("HERDR383_SOCK", &path)
            .env("HERDR383_REQUEST", "p1")
            .env("HERDR383_OUT", &out)
            .env("HERDR383_ORPHAN", "1")
            .output()
            .expect("spawn the detaching intermediate");
        assert!(
            status.status.success(),
            "the detaching intermediate did not run: {}",
            String::from_utf8_lossy(&status.stderr)
        );

        // The survivor is in another session and not this process's child, so wait for its report
        // rather than reaping it. Bounded: an attacker that never connects fails the test, not the
        // job.
        let mut answer = String::new();
        for _ in 0..100 {
            if let Ok(a) = std::fs::read_to_string(&out) {
                answer = a;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_file(&out);

        // 1. Nothing reached the session: the prompt is still pending, the tool still blocked.
        match rx.recv_timeout(Duration::from_millis(500)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!(
                "a detached child's permission_reply allow must NOT reach the session: {other:?}"
            ),
        }
        // 2. And it was refused by name, so the child learns it was refused (not wedged).
        assert!(
            answer.contains("permission_denied"),
            "the detached child must be refused as permission_denied, got: {answer:?}"
        );
    }

    /// #383: the attacker's half. Re-entered by the test above through `current_exe`.
    ///
    /// With `HERDR383_ORPHAN` set this is the INTERMEDIATE: it spawns the real attacker and exits
    /// at once, which reparents the attacker away from the session. Without it, this is the
    /// SURVIVOR: it leaves the session with `setsid`, says hello, answers the pending prompt
    /// `allow`, and writes what the server answered to the file the parent named.
    /// The intermediate never waits on the survivor: exiting is what reparents the survivor away
    /// from this session's tree, which is exactly the shape under test.
    #[allow(clippy::zombie_processes)]
    #[test]
    fn a_detached_child_cannot_approve_its_own_pending_prompt_helper() {
        use std::io::{BufRead, Write};
        let (Ok(sock), Ok(request_id), Ok(out)) = (
            std::env::var("HERDR383_SOCK"),
            std::env::var("HERDR383_REQUEST"),
            std::env::var("HERDR383_OUT"),
        ) else {
            return;
        };
        if std::env::var("HERDR383_ORPHAN").is_ok() {
            let exe = std::env::current_exe().expect("the test binary path");
            let _ = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "server::tests::a_detached_child_cannot_approve_its_own_pending_prompt_helper",
                    "--nocapture",
                ])
                .env("HERDR383_SOCK", &sock)
                .env("HERDR383_REQUEST", &request_id)
                .env("HERDR383_OUT", &out)
                // Cleared so the survivor runs as the SURVIVOR, not as another intermediate.
                .env_remove("HERDR383_ORPHAN")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn the survivor");
            // Exiting reparents the survivor to init (or a subreaper): it is now outside this
            // session's process tree entirely.
            return;
        }
        // The survivor is its own session leader, so nothing walking the tree reaches the server.
        // SAFETY: `setsid` takes no argument and cannot fail here — a freshly spawned child is not a
        // process-group leader (its pgid is inherited from its parent).
        unsafe {
            libc::setsid();
        }
        // Wait for the intermediate to exit, so the walk THIS test exists to defeat really does
        // reach `init` rather than the intermediate. Bounded: a parent that never exits is the
        // harness's business, and connecting anyway still exercises the gate.
        let my_pid = std::process::id();
        let parent = ppid_of(my_pid);
        for _ in 0..100 {
            if ppid_of(my_pid) != parent {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let client = connect(Path::new(&sock));
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        // Consume `ready` (or a refusal) — the parent judges the reply, not the handshake.
        let mut line = String::new();
        let _ = r.read_line(&mut line);
        w.write_all(
            encode(&ClientFrame::PermissionReply {
                request_id,
                decision: "allow".into(),
                author: "alice".into(),
                id: Some("child".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        // Whatever comes back for the reply: an `error` when it is refused, silence when it is
        // accepted. The bounded read timeout turns "no refusal" into an empty report, not a hang.
        let mut answer = String::new();
        if r.read_line(&mut answer).is_err() {
            answer.clear();
        }
        std::fs::write(out, answer).ok();
    }
}
