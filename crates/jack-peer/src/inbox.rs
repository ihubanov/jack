//! The peer inbox — a unix-domain socket that accepts newline-delimited JSON frames.
//!
//! Observed (`docs/spec/peer/peering.md` §1, `peer-message-frame.md` §4): a session binds
//! `<socket-dir>/<pid>.sock` (mode `0600`), and the server **sends no greeting on connect** —
//! the client connects and immediately writes its frame. For each inbound frame:
//!
//! - `ping` → reply `pong`;
//! - `message` → deliver (the caller's `on_message` decides the reply; the default is the
//!   observed `receipt`/`delivered`/`default`);
//! - anything else (including an unparseable line) → `receipt`/`error`/`unrecognised frame`.

use crate::frame::Frame;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::thread::JoinHandle;

use std::io;

/// How long a connection is kept open, after a reply has gone out, with nothing more to read.
///
/// The release must key on the sender going **quiet**, not on it closing (#775). Every test the
/// earlier #775 work added closes the write side, so every one of them releases on a FIN — but a
/// sender is under no obligation to ever send one: a Remote Control sender holds the connection
/// open outright, and the official runtime can read its receipt and close whenever it likes.
/// Against such a sender the read loop parks in `read_line` for the life of the connection, the
/// caller's connection thread is held with it, and the sender sees no EOF to wait on.
///
/// Measured against a live session with the write side held open: no EOF in 8 s, on both wires;
/// with a half-close, 0.5–0.8 ms. So the wait here is the only thing between a quiet sender and
/// its release.
///
/// 250 ms is chosen to be far inside the sender's own [`crate::client::RECEIPT_TIMEOUT`] (5 s) —
/// the sender bills its timeout on the linger, so this must be much shorter than it — while still
/// being generous for a client that means to send another frame on the same connection. Idle time
/// is only ever paid once, at the end of a connection that has gone quiet.
#[cfg(unix)]
const IDLE_RELEASE: std::time::Duration = std::time::Duration::from_millis(250);

/// The bound on ONE read: the longest a connection may hold a thread without producing a whole
/// line (#840 M1, L1).
///
/// [`IDLE_RELEASE`] is only consulted at a frame BOUNDARY, so on its own it bounds the second frame
/// onward and nothing before it: a peer that connects and writes nothing parks the first
/// `read_line` for the life of the process, and so does one that writes half a line and stops.
/// This is the backstop for both — a read that produces no line inside it ends the connection.
///
/// It is a safety net, not the policy: a sender that is merely thinking is released by
/// [`IDLE_RELEASE`] first, three orders of magnitude earlier. It is also the reason
/// [`MAX_CONNECTIONS`] can wait rather than drop — a slot is back within this bound.
const FIRST_FRAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The most connections served at once (#840 M1). `serve` spawns a thread per connection, so
/// without a cap a local peer that passes the uid check can buy unbounded threads by opening
/// sockets. At the cap the accept loop waits for a slot, which is what the listen backlog is for.
const MAX_CONNECTIONS: usize = 64;

/// The in-flight connection count, so `serve` cannot spawn past [`MAX_CONNECTIONS`] (#840 M1).
#[cfg(unix)]
struct ConnSlots {
    live: std::sync::Mutex<usize>,
    freed: std::sync::Condvar,
}

/// One occupied slot, released on drop.
#[cfg(unix)]
struct ConnPermit(std::sync::Arc<ConnSlots>);

#[cfg(unix)]
impl ConnSlots {
    fn new() -> Self {
        Self {
            live: std::sync::Mutex::new(0),
            freed: std::sync::Condvar::new(),
        }
    }

    /// Block until a slot is free, then take it.
    fn acquire(self: &std::sync::Arc<Self>) -> ConnPermit {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        while *live >= MAX_CONNECTIONS {
            live = self.freed.wait(live).unwrap_or_else(|e| e.into_inner());
        }
        *live += 1;
        ConnPermit(std::sync::Arc::clone(self))
    }
}

#[cfg(unix)]
impl Drop for ConnPermit {
    fn drop(&mut self) {
        let mut live = self.0.live.lock().unwrap_or_else(|e| e.into_inner());
        *live = live.saturating_sub(1);
        self.0.freed.notify_one();
    }
}

/// Whether `stream` has a byte to read within `wait`, or already has one buffered in `reader`.
#[cfg(unix)]
fn readable_within(reader: &BufReader<UnixStream>, wait: std::time::Duration) -> bool {
    // Buffered bytes short-circuit to "live" without touching the fd: a sender that has already
    // sent its next frame must not be cut off just because it beat the poll by a hair.
    if !reader.buffer().is_empty() {
        return true;
    }
    let mut raw = libc::pollfd {
        fd: reader.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `raw` is one initialized `pollfd` for a live fd owned by `reader`, and the count is
    // its length. `poll` only reads/writes the descriptors it is given.
    let ready = unsafe { libc::poll(&mut raw, 1, wait.as_millis() as libc::c_int) };
    // #840 L3: the result was read as a boolean, so `-1` (an error) fell into the same arm as
    // `0` (expiry) and an interrupted poll released a perfectly deliverable connection. A signal
    // is not the sender going quiet, so EINTR counts as live and the loop gets another window.
    match ready {
        n if n > 0 => true,
        0 => false,
        _ => std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted,
    }
}

/// The transport does not exist on this target yet: an explicit refusal, never a silent no-op.
#[cfg(windows)]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "the peer inbox is an AF_UNIX socket: not available on this platform yet (#365)",
    )
}

/// The filesystem identity of a socket node: its device and inode.
///
/// Recorded when an inbox binds and checked again before it unlinks, so a socket that another
/// session has since bound at the same path is never removed (#340).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SocketIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl SocketIdentity {
    /// The identity of the node at `path` (does not follow a symlink).
    #[cfg(unix)]
    pub fn of(path: impl AsRef<Path>) -> io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// No socket can be bound on this target yet, so there is no node to identify.
    #[cfg(windows)]
    pub fn of(_path: impl AsRef<Path>) -> io::Result<Self> {
        Err(unsupported())
    }

    /// Whether `path` still names exactly this node.
    #[must_use]
    pub fn still_at(&self, path: impl AsRef<Path>) -> bool {
        Self::of(path).is_ok_and(|now| now == *self)
    }
}

/// A bound peer inbox at `path`.
///
/// Removes its socket file on drop (the upstream tool's socket disappears when the process exits)
/// — but only if the path still names the node this inbox created.
///
/// The inbox keeps NO id set and dedupes nothing (#840 v4 M1). An id is only worth carrying if the
/// same id can arrive twice for one logical send. Nothing does that: `send_message_tracked` is one
/// write on one connection whose `Silent` reply is handed back to the caller, and any re-send is the
/// MODEL calling the tool again — which, while the id was derived from the content, minted a fresh
/// id for a repeat and so never matched anyway. The official wire mints a fresh uuid per send for
/// the same reason.
///
/// So every frame that arrives is delivered, and two identical messages 30 s apart are two
/// messages. That is the point: the old collapse was invisible harm. A dropped second "yes" was
/// receipted `Delivered` exactly like the first, so neither the sender nor the operator could tell
/// it had been swallowed, and the 120 s window decided the question with no signal.
pub struct PeerInbox {
    path: PathBuf,
    #[cfg(unix)]
    listener: UnixListener,
    identity: SocketIdentity,
}

/// Whether `meta` describes a socket PARENT directory this session may bind inside (#384).
///
/// The parent must be a real directory that other local users cannot unlink entries from:
/// either owned by `uid` with no group or other WRITE bits (`mode & 0o022 == 0`), or a STICKY
/// directory (`S_ISVTX`) whose owner is **root or this session's uid**. The sticky bit is what
/// stops other local users from unlinking or renaming our socket in a shared directory — but a
/// sticky directory's own owner is exempt from the sticky bit, so a foreign-owned sticky
/// directory is NOT acceptable: its owner could unlink and re-bind the socket. `/tmp` is the
/// canonical accepted case (root-owned, `0o1777`).
///
/// The sticky arm is what lets a caller bind directly in a shared temp root such as `/tmp`:
/// refusing it would break every caller that hands an explicit `--messaging-socket-path` under
/// `std::env::temp_dir()`.
///
/// A group/world-readable but not -writable parent (e.g. a `0755` scratch dir owned by this uid)
/// is allowed: readers cannot substitute entries, and refusing it would break every test that
/// binds under a default-mode temp dir. Pure and split out from [`PeerInbox::bind`] so the
/// other-uid refusal is testable without root: the caller names the path and the offending
/// mode/uid in its error.
#[cfg(unix)]
pub fn parent_is_acceptable(meta: &std::fs::Metadata, uid: u32, path: &Path) -> Result<(), String> {
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    // The sticky bit never skips the ownership check: it protects a node only from users who are
    // neither the node owner, the directory owner, nor root, so a foreign-owned sticky directory
    // still lets its owner unlink and re-bind our socket. Accept sticky only for root or self.
    let owner = meta.uid();
    if meta.mode() & 0o1000 != 0 && (owner == uid || owner == 0) {
        return Ok(());
    }
    if owner != uid {
        return Err(format!(
            "{} is owned by uid {owner}, not this session's uid {uid}",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} has mode {:04o}; a peer socket parent must be owned by uid {uid} and not group \
             or world writable, or be sticky",
            path.display(),
            meta.mode() & 0o7777
        ));
    }
    Ok(())
}

impl PeerInbox {
    /// Bind a new inbox socket at `path`, creating the parent directory at mode `0700` and setting
    /// the socket mode `0600` (#384).
    ///
    /// The parent directory is created `0700` and then VERIFIED: it must be a directory owned by
    /// this uid with no group/other WRITE bits, or the bind refuses with `PermissionDenied` naming
    /// the path and its mode/uid. That is what stops another local user from pre-creating the
    /// socket directory and substituting or intercepting peer traffic.
    ///
    /// A stale socket file at `path` is replaced; a live socket, a file owned by another uid, or
    /// any non-socket node is left untouched and the bind fails with `AddrInUse` (#340). Unlinking
    /// blind is what let a reused `--messaging-socket-path` or a recycled pid take over — or
    /// delete — a live session's inbox.
    #[cfg(unix)]
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            // Create the parent `0700` when it is missing, then re-apply the mode: `DirBuilder::mode`
            // is masked by the process umask, so the mode it asks for is the ceiling, not the result.
            match std::fs::symlink_metadata(parent) {
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    let created = match std::fs::DirBuilder::new().mode(0o700).create(parent) {
                        Ok(()) => Ok(()),
                        // A nested missing ancestor (e.g. `/run/user/<uid>/jack-<uid>` with the
                        // runtime dir absent) is created with `create_dir_all`, then the leaf is
                        // narrowed to `0700` like the single-level case.
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            std::fs::create_dir_all(parent).map_err(|e| {
                                io::Error::new(
                                    e.kind(),
                                    format!(
                                        "cannot create peer socket dir {} at mode 0700: {e}",
                                        parent.display()
                                    ),
                                )
                            })
                        }
                        // Another session may create the same parent between our stat and our
                        // create; that is not an error — the verification below decides whether
                        // the directory that now exists is one we may bind in.
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                        Err(e) => Err(io::Error::new(
                            e.kind(),
                            format!(
                                "cannot create peer socket dir {} at mode 0700: {e}",
                                parent.display()
                            ),
                        )),
                    };
                    created?;
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
                }
                Err(err) => return Err(err),
            }
            let meta = std::fs::symlink_metadata(parent)?;
            parent_is_acceptable(&meta, current_uid(), parent).map_err(|reason| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to bind: {reason}"),
                )
            })?;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                // Only a crashed session's leftover is ours to remove: it must be a socket, owned
                // by this uid, and nobody may still be listening on it.
                if meta.file_type().is_socket() && meta.uid() == current_uid() && !is_live(&path) {
                    std::fs::remove_file(&path)?;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!(
                            "{} already exists and is not a stale socket owned by this session",
                            path.display()
                        ),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        // A `sun_path` is 104 bytes on macOS and 108 on Linux, INCLUDING the NUL. Refuse a too-long
        // path by name rather than letting `UnixListener::bind` return a bare OS error: it does fail
        // cleanly (no truncation), but the caller sees only a truncation message with no hint that
        // the socket path is the problem.
        let too_long = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes().len()
        };
        if too_long >= 104 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "socket path is {too_long} bytes, over the 104-byte `sun_path` limit (103 plus \
                     the NUL): {}",
                    path.display()
                ),
            ));
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let identity = SocketIdentity::of(&path)?;
        Ok(Self {
            path,
            listener,
            identity,
        })
    }

    /// Nothing can be bound on this target yet: refuse with a named error rather than pretend an
    /// inbox exists.
    #[cfg(windows)]
    pub fn bind(_path: impl AsRef<Path>) -> io::Result<Self> {
        Err(unsupported())
    }

    /// The identity of the socket node this inbox created — the handle a caller keeps to unlink
    /// it later without risking another session's socket at the same path.
    #[must_use]
    pub fn identity(&self) -> SocketIdentity {
        self.identity
    }

    /// A boxed path helper for the standard per-uid socket dir: `<base>/<pid>.sock`.
    #[must_use]
    pub fn socket_path(base: impl AsRef<Path>, pid: u32) -> PathBuf {
        base.as_ref().join(format!("{pid}.sock"))
    }

    /// The socket path this inbox is bound to.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept one connection (blocking). Embedders that drive their own accept loop use this with
    /// [`PeerInbox::handle_stream`]; [`PeerInbox::serve`] wraps both.
    #[cfg(unix)]
    pub fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().map(|(stream, _)| stream)
    }

    /// Serve connections until the process exits, each on **its own thread**.
    ///
    /// Per-connection threads are load-bearing, not tidiness (#908). `on_message` is where a
    /// session journals the frame and queues it for the model, and it can block on a lock the turn
    /// holds. Handled serially on the accept loop, one slow handler stops *accepting*: the next
    /// sender's connect succeeds (the backlog takes it) and then no `accept` ever picks it up, so
    /// it waits out its own receipt timeout and reports a failure for a message that lands anyway.
    ///
    /// `on_message` is called for each [`Frame::Message`]; the acknowledgement is already on the
    /// wire by then (see [`PeerInbox::handle_stream`]).
    #[cfg(unix)]
    pub fn serve<F>(self, on_message: F) -> JoinHandle<()>
    where
        F: Fn(Frame) + Send + Sync + 'static,
    {
        std::thread::spawn(move || {
            let on_message = std::sync::Arc::new(on_message);
            // #840 M1: a thread per connection with no ceiling is a one-line denial of service for
            // any local process that can pass the uid check. A slot is taken before the spawn and
            // released when the connection ends; at the cap this waits rather than dropping the
            // connection, and `FIRST_FRAME_TIMEOUT` means a slot is back within seconds.
            let slots = std::sync::Arc::new(ConnSlots::new());
            for stream in self.listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let on_message = std::sync::Arc::clone(&on_message);
                        let permit = slots.acquire();
                        std::thread::spawn(move || {
                            let _permit = permit;
                            let _ = Self::handle_stream_from(stream, current_uid(), &*on_message);
                        });
                    }
                    Err(_) => break,
                }
            }
        })
    }

    /// Handle a single accepted connection to completion (blocking) — used by tests and embedders
    /// that drive accept themselves.
    ///
    /// The connecting process must have this session's uid (`SO_PEERCRED`); any other connection
    /// is closed without a reply (#340).
    ///
    /// **The acknowledgement goes on the wire before `on_message` runs** (#908). A receipt means
    /// *enqueued*, not *read*: the sender's question is "did it land", and `on_message` is the work
    /// that journals the frame and queues it for the model — which can block for as long as a turn
    /// holds its locks. A sender must not have to wait that out, or it reports a timeout for a
    /// message that landed, and re-sends.
    ///
    /// **A sender that has already half-closed is released at once** (#717): the write side is shut
    /// down before `on_message`, so the sender's own read sees an EOF rather than waiting out the
    /// callback. That is conditional on the read side being at EOF — a live connection keeping
    /// the socket open for another frame is left alone.
    #[cfg(unix)]
    pub fn handle_stream<F>(stream: UnixStream, on_message: &F) -> io::Result<()>
    where
        F: Fn(Frame),
    {
        Self::handle_stream_from(stream, current_uid(), on_message)
    }

    /// [`PeerInbox::handle_stream`] with the expected uid injected, so the refusal arm can be
    /// exercised without a second uid on the host.
    #[cfg(unix)]
    fn handle_stream_from<F>(
        stream: UnixStream,
        expected_uid: u32,
        on_message: &F,
    ) -> io::Result<()>
    where
        F: Fn(Frame),
    {
        authorize_peer(&stream, expected_uid)?;
        // #840 M1/L1: bound every individual read, so a connection that never finishes a line —
        // none at all, or half of one — releases its thread instead of parking forever. See
        // [`FIRST_FRAME_TIMEOUT`]; the per-connection policy is still [`IDLE_RELEASE`].
        stream.set_read_timeout(Some(FIRST_FRAME_TIMEOUT))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        // #775 (reopened): the READ side runs on its own thread for the life of this connection,
        // and delivery runs on the caller's. The EOF is therefore written by the reader the
        // instant the sender half-closes, whether or not `on_message` is inside a callback.
        //
        // #717 put the EOF behind `on_message`; #778 moved it in front by PROBING for a half-close
        // with a fixed grace. The probe is still a guess about the sender's timing: a sender that
        // closes later than the grace leaves the read loop blocked inside the callback anyway —
        // the same linger, one constant further out (proven by
        // `a_sender_that_half_closes_later_than_the_grace_is_still_released_promptly`, which fails
        // on the 200 ms #778 shipped). Running the read side off-thread removes the guess.
        //
        // Delivery stays on the caller's thread, so no `Sync` bound is added to `on_message`, and
        // the single FIFO channel preserves the order the frames were read in. `scope` ends the
        // reader before this returns, so a caller's post-connection work is unchanged.
        let (deliver_tx, deliver_rx) = mpsc::channel::<Frame>();
        std::thread::scope(|scope| {
            let reader_side =
                scope.spawn(move || Self::pump(&mut reader, &mut writer, &deliver_tx));
            for frame in deliver_rx {
                on_message(frame);
            }
            reader_side
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("the peer read thread panicked")))
        })
    }

    /// The read loop: acknowledge each line, hand deliveries to the caller's thread, end at EOF.
    #[cfg(unix)]
    fn pump(
        reader: &mut BufReader<UnixStream>,
        writer: &mut UnixStream,
        deliver_tx: &mpsc::Sender<Frame>,
    ) -> io::Result<()> {
        loop {
            let mut line = String::new();
            // #840 M1/L1: a read that produces nothing inside the bound ends the connection. This
            // is a `WouldBlock`/`TimedOut` on the stream's read timeout — a connection that never
            // started a frame, or stopped halfway through one — and it is the only way either case
            // gets released, since the release below only fires at a frame boundary.
            let read = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut =>
                {
                    0
                }
                Err(err) => return Err(err),
            };
            if read == 0 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            // Split per line: `reply` goes on the wire first, `deliver` is handed over only once
            // it has gone (#908).
            //
            // `reply` is RAW BYTES, not a `Frame`: a Jack peer is owed a Jack receipt, but an
            // official-runtime sender cannot read one — it waits for a receipt in its OWN dialect
            // (#254). Both are newline-terminated JSON, and only the bytes differ.
            let mut deliver: Option<Frame> = None;
            let reply: Option<Vec<u8>> = match Frame::parse(&line) {
                Ok(Frame::Ping) => Some(Frame::Pong.to_wire()),
                // A Jack peer is acked with the plain delivered receipt. The richer #876 receipt
                // that names the item it landed as is unaffected: the session writes that on the
                // sender's own reply socket, a different connection, so this arm neither carries
                // nor delays it.
                Ok(Frame::Message { .. }) => {
                    // #840 v4 M1: no dedupe. Every message frame is delivered, so two identical
                    // sends are two messages; see the note above `PeerInbox`.
                    deliver = Some(Frame::parse(&line).unwrap());
                    Some(Frame::delivered().to_wire())
                }
                // #749: the official runtime answers in ITS OWN envelope, whose `type` is "user",
                // so `Frame::parse` rejects it. Without this arm the reply to a message we sent
                // came back as `unrecognised frame` and never surfaced — the return path was
                // broken in both directions. Unpack it into the `message` shape the callback
                // already understands, so it arrives as a normal inbound peer message.
                Err(_) => match crate::official::parse_inbound(&line) {
                    Some(incoming) => {
                        // Prefer the sender's name for display; fall back to its address when the
                        // envelope carried no `from-name`.
                        let who = if incoming.from_name.is_empty() {
                            incoming.from.clone()
                        } else {
                            incoming.from_name
                        };
                        // #254: a receipt goes back on THIS connection, in the sender's dialect.
                        // #908 wrote one here, but as `{"type":"receipt"}` — the Jack frame the
                        // official runtime cannot parse (it reads a `success` boolean; see
                        // `official::parse_receipt`). So the sender still got nothing it could
                        // read, still timed out on a message that had landed, and still resent.
                        // The reply is now shaped for the runtime that is waiting on it, and is
                        // written before `on_message` runs (that call can block on a turn's lock).
                        //
                        // #840 v4 M1, official path: no dedupe here either. The id is echoed in
                        // the receipt because the sender ties the receipt to its send, but it does
                        // not gate delivery — so an official peer's repeated "yes" is delivered.
                        deliver = Some(Frame::message(who, incoming.body, incoming.from));
                        Some(crate::official::receipt(
                            (!incoming.msg_id.is_empty()).then_some(incoming.msg_id.as_str()),
                        ))
                    }
                    None => Some(Frame::unrecognised().to_wire()),
                },
                // A client never legitimately sends pong/receipt; treat as unrecognised.
                Ok(_) => Some(Frame::unrecognised().to_wire()),
            };
            if let Some(reply) = reply {
                writer.write_all(&reply)?;
                writer.flush()?;
            }
            // #775: the frame is handed to the caller's thread, which owns delivery. A send only
            // fails if that thread has gone, and the `join` below surfaces that.
            if let Some(frame) = deliver {
                let _ = deliver_tx.send(frame);
            }
            // #775: a reply has gone out, so from here the connection is only worth holding while
            // the sender still has something to say. Wait a bounded idle on THIS thread — it does
            // not sit behind `on_message`, which is why a busy turn cannot delay it — and end the
            // connection if it expires. A sender that sends another frame or a FIN is picked up at
            // once, so this is not a cap on a live multi-frame sender.
            if !readable_within(reader, IDLE_RELEASE) {
                break;
            }
        }
        // The loop ended: the sender reached EOF, or the receiver decided the connection had gone
        // quiet, or a read inside it never finished a line (#840 M1/L1 — on those two no FIN
        // happened at all, the receiver chose to leave). Either way there is nothing more to read
        // and the caller's thread may still be inside a callback. THE EOF IS WHAT THE SENDER IS
        // WAITING ON, so send it now rather than waiting out the turn — unconditionally, not only
        // when a probe happened to catch the FIN (#717 for the position, #775 for it no longer
        // being a guess).
        // Best-effort: a peer that has already gone must not turn a delivery that landed into an
        // error.
        let _ = writer.shutdown(std::net::Shutdown::Write);
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for PeerInbox {
    fn drop(&mut self) {
        // Unlink only the node this inbox created: if another session has bound a fresh socket at
        // the same path since, that node's inode differs and must survive (#340).
        if self.identity.still_at(&self.path) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// This process's effective uid.
///
/// `geteuid(2)` is the portable spelling (#357 S3): the `/proc/self` read this used to do is
/// Linux-only, and its `u32::MAX` fallback made every uid comparison fail closed on macOS.
#[cfg(unix)]
pub(crate) fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Windows has no uid, and no inbox can be bound there yet (#365), so the only honest value is a
/// constant — used solely to name the per-user socket directory if that transport lands.
#[cfg(windows)]
fn current_uid() -> u32 {
    0
}

/// Whether a process is still listening on the socket at `path`.
///
/// A socket file left by a dead session refuses the connection; anything else (including an
/// error we cannot classify) is treated as live, because refusing to replace it is the safe side.
#[cfg(unix)]
fn is_live(path: &Path) -> bool {
    match UnixStream::connect(path) {
        Ok(_) => true,
        Err(err) => !matches!(
            err.kind(),
            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
        ),
    }
}

/// Reject a connection whose kernel-reported uid is not `expected_uid` (#340).
///
/// The kernel-reported peer credential is the only one a unix-socket server gets: without this
/// check any same-host uid could send frames attributed to a teammate. Linux spells the query
/// `SO_PEERCRED`; macOS spells it `getpeereid(2)` (#357 S3) — the darwin arm performs the SAME
/// check, it is not a no-op. On any other target the transport is unauthenticated by
/// construction (the peer gate is Linux-only until that platform is ported, `m6-peer-gate.md` §6).
#[cfg(unix)]
pub(crate) fn authorize_peer(stream: &UnixStream, expected_uid: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` is a correctly sized `ucred` out-buffer and `len` its byte length; the
        // fd is a live connected unix socket owned by `stream`.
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
            return Err(io::Error::last_os_error());
        }
        if cred.uid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "peer uid {} is not this session's uid {expected_uid}",
                    cred.uid
                ),
            ));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        // SAFETY: `euid`/`egid` are valid out-pointers and the fd is a live connected unix socket
        // owned by `stream`.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if euid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("peer uid {euid} is not this session's uid {expected_uid}"),
            ));
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (stream, expected_uid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;

    /// A fresh private `0700` directory owned by this uid — the parent shape #384 requires, and
    /// the shape a test must not be handed by a shared `/tmp` (mode `0o1777`).
    ///
    /// The name is kept SHORT: `sun_path` is 104 bytes, a test host's `$TMPDIR` can be deep, and a
    /// long scratch name pushes the socket over the limit (the #329/#680 failure).
    fn private_dir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jp{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn tmp_socket(tag: &str) -> PathBuf {
        private_dir(tag).join(format!("{tag}.sock"))
    }

    /// #384: a parent directory any other local user can WRITE into must be refused before
    /// anything is bound, naming the path and its mode.
    ///
    /// This is the pre-creatable `/tmp/jack-<uid>` attack: another user makes the directory first
    /// and can then substitute or intercept peer traffic. `0777` is the shape `/tmp` itself has,
    /// and the one an attacker can actually arrange. Today `bind` accepts it.
    #[test]
    fn bind_refuses_a_group_or_world_writable_parent() {
        let parent = private_dir("shared");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = match PeerInbox::bind(parent.join("1.sock")) {
            Ok(_) => panic!("a group/world-writable parent must be refused"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "got {err:?}");
        let message = err.to_string();
        assert!(
            message.contains(&parent.display().to_string()),
            "the refusal must name the parent, got {message:?}"
        );
        assert!(
            message.contains("0777"),
            "the refusal must name the offending mode, got {message:?}"
        );
        assert!(
            !parent.join("1.sock").exists(),
            "nothing may be bound under a refused parent"
        );
        std::fs::remove_dir_all(&parent).unwrap();
    }

    /// #384/#570: a STICKY shared directory (root-owned `0o1777`, the shape `/tmp` has) is an
    /// #384/#570: a STICKY shared directory owned by ROOT (`0o1777`, the shape `/tmp` has) is an
    /// acceptable parent: its owner is not another local user, so the sticky bit does protect the
    /// socket from unlink/rename by everyone but us and root.
    #[test]
    fn bind_accepts_a_sticky_shared_parent() {
        let parent = private_dir("sticky");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let inbox =
            PeerInbox::bind(parent.join("4.sock")).expect("a sticky 1777 parent is not the attack");
        assert_eq!(inbox.path(), parent.join("4.sock").as_path());
        std::fs::remove_dir_all(&parent).unwrap();
    }

    /// #384/#570: a sticky directory owned by a FOREIGN uid is NOT acceptable. The sticky bit does
    /// not protect a node from the directory's own owner (they are exempt from it), so that owner
    /// could unlink and re-bind our socket. The sticky bit must never skip the ownership check.
    ///
    /// Fed through the pure seam (`parent_is_acceptable`) so the foreign-owner refusal is testable
    /// without root: the directory is owned by this uid and the session uid is another one, which
    /// is the same relation as an attacker-owned sticky directory and a victim session.
    #[test]
    fn bind_refuses_a_foreign_owned_sticky_parent() {
        let dir = private_dir("foreign-sticky");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let meta = std::fs::symlink_metadata(&dir).unwrap();
        let other = current_uid().wrapping_add(1);
        let reason = parent_is_acceptable(&meta, other, &dir)
            .expect_err("a sticky directory owned by a foreign uid must be refused");
        assert!(
            reason.contains(&dir.display().to_string()),
            "the refusal must name the path, got {reason:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// #384/#570: the root-owned sticky parent arm — the real `/tmp` shape — is accepted. Checked
    /// against the host's own `/tmp` when it has that shape (it does on a normal Linux host).
    #[test]
    fn root_owned_sticky_parent_is_accepted() {
        let tmp = Path::new("/tmp");
        let Ok(meta) = std::fs::symlink_metadata(tmp) else {
            return;
        };
        if meta.is_dir() && meta.mode() & 0o1000 != 0 && meta.uid() == 0 {
            parent_is_acceptable(&meta, current_uid(), tmp)
                .expect("root-owned sticky /tmp must be an acceptable parent");
        }
    }

    /// #384: a parent owned by this uid that is group/world-READABLE but not writable is allowed —
    /// a reader cannot create or rename entries, so it is not the attack, and refusing it would
    /// break every caller binding under a default-mode scratch dir.
    #[test]
    fn bind_accepts_a_readable_but_not_writable_parent() {
        let parent = private_dir("readable");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let inbox =
            PeerInbox::bind(parent.join("3.sock")).expect("a 0755 parent is not the attack");
        assert_eq!(inbox.path(), parent.join("3.sock").as_path());
        std::fs::remove_dir_all(&parent).unwrap();
    }

    /// #570: a socket path over the `sun_path` limit is refused by name before `bind`, not with a
    /// bare OS truncation error.
    #[test]
    fn bind_refuses_a_too_long_socket_path_by_name() {
        let root = private_dir("long-path");
        let deep = root.join("a".repeat(120));
        std::fs::create_dir(&deep).unwrap();
        // The parent must pass the parent check first, or the sun_path refusal is never reached.
        std::fs::set_permissions(&deep, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = match PeerInbox::bind(deep.join("x.sock")) {
            Ok(_) => panic!("a path over the sun_path limit must be refused"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "got {err:?}");
        let message = err.to_string();
        assert!(
            message.contains("sun_path") && message.contains("104"),
            "the refusal must name the sun_path limit, got {message:?}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// #384: a missing parent is created at `0700`, not the umask default (`0755`), and the bind
    /// then proceeds. The directory's own mode is what closes the bind→chmod window.
    #[test]
    fn bind_creates_a_missing_parent_at_mode_0700() {
        let root = private_dir("missing-parent");
        let parent = root.join("jack-1000");
        assert!(!parent.exists(), "the parent must not exist yet");
        let inbox = PeerInbox::bind(parent.join("2.sock")).expect("bind under a fresh parent");
        let mode = std::fs::symlink_metadata(&parent)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o700,
            "the created parent must be 0700, got {mode:04o}"
        );
        assert_eq!(inbox.path(), parent.join("2.sock").as_path());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// #384: the pure seam behind the parent check. A directory whose owner is a different uid is
    /// refused even at `0700`, because that uid can rename or replace anything inside it.
    #[test]
    fn bind_refuses_a_parent_owned_by_another_uid() {
        let dir = private_dir("foreign-uid");
        let meta = std::fs::symlink_metadata(&dir).unwrap();
        let other = current_uid().wrapping_add(1);
        let reason = parent_is_acceptable(&meta, other, &dir)
            .expect_err("a directory owned by another uid must be refused");
        assert!(
            reason.contains(&other.to_string()),
            "the refusal must name the owning uid {other}, got {reason:?}"
        );
        assert!(
            reason.contains(&dir.display().to_string()),
            "the refusal must name the path, got {reason:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ping_gets_pong_and_unknown_gets_error() {
        let path = tmp_socket("ping");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Serve ONE connection; `handle_stream` loops over lines, so both frames ride it.
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                PeerInbox::handle_stream(stream, &|_f| {}).unwrap();
            })
        };

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);

        writer.write_all(&Frame::Ping.to_wire()).unwrap();
        writer.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(Frame::parse(&line).unwrap(), Frame::Pong);

        // A raw unknown type line gets the error receipt, on the same connection.
        line.clear();
        writer.write_all(b"{\"type\":\"bogus\"}\n").unwrap();
        writer.flush().unwrap();
        reader.read_line(&mut line).unwrap();
        assert!(Frame::parse(&line).unwrap().is_error());

        drop(writer);
        drop(reader);
        handle.join().unwrap();
    }

    #[test]
    fn message_is_delivered_and_acked() {
        let path = tmp_socket("msg");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| tx.send(f).unwrap();
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };
        let stream = UnixStream::connect(&path).unwrap();
        let sent = Frame::message("peerA-zz", "hi", "uds:/tmp/jack-1000/1.sock");
        let reply = client::exchange(stream, &sent).unwrap();
        assert!(reply.is_delivered());
        assert_eq!(rx.recv().unwrap(), sent);
        handle.join().unwrap();
    }

    /// #908: the ack is written even though the callback has not run yet — a receiver that is
    /// BLOCKED mid-turn still answers inside the sender's timeout.
    ///
    /// This is the reported bug and the fix in one test. `on_message` here blocks on a channel the
    /// test holds closed, standing in for the journal-and-queue step that waits on a lock a live
    /// turn owns. The sender must come back delivered anyway: it is being told the frame landed,
    /// which is true, and the alternative is what the sender saw — a timeout followed by a re-send
    /// of a message that was already accepted.
    #[test]
    fn a_busy_receiver_still_acks_inside_the_sender_timeout() {
        let path = tmp_socket("busy");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Closed only when the test drops it: the callback outlasts the whole send.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    seen_tx.send(f).unwrap();
                    // Stands in for the turn holding the thing delivery needs.
                    let _ = gate_rx.recv();
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        let sent = Frame::message("peerA-zz", "hello", "uds:/tmp/jack-1000/1.sock");
        let started = std::time::Instant::now();
        let reply = client::send(&format!("uds:{}", path.display()), &sent).unwrap();
        let elapsed = started.elapsed();

        assert!(
            reply.is_delivered(),
            "a busy receiver must still ack, got {reply:?}"
        );
        // `send` bounds its read by RECEIPT_TIMEOUT, so "did not time out" is already the
        // assertion; this states the margin explicitly so a regression toward "ack after the
        // callback" fails here with a readable number rather than a bare io error.
        assert!(
            elapsed < client::RECEIPT_TIMEOUT,
            "the ack waited out the sender timeout: {elapsed:?}"
        );
        // The callback had NOT returned when the ack arrived — `gate` is still un-sent, so the
        // frame reaching `seen_rx` yet the reply being delivered is exactly the mid-turn shape.
        assert_eq!(
            seen_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            sent,
            "the frame must still reach the callback"
        );

        drop(gate);
        let _ = handle.join();
    }

    /// #717: a sender that HALF-CLOSES after writing its envelope is answered and then released at
    /// once — not held ~5 s while `on_message` waits out a turn's lock.
    ///
    /// The supervisor's wire trace (2026-12-21): the sender wrote its envelope and half-closed at
    /// 0.128 s, Jack's receipt came back at 0.128 s, and Jack's EOF did not arrive until 5.443 s.
    /// Against an immediate ack, that linger is what makes the official sender report "Timed out
    /// sending". The EOF is only noticed when the read loop's NEXT `read_line` returns `Ok(0)`, and
    /// that read sits BEHIND `on_message`, which blocks on a lock the turn owns.
    ///
    /// `on_message` is gated exactly as in `a_busy_receiver_still_acks_inside_the_sender_timeout`:
    /// the gate is never sent during the measurement, so the only way this EOF can arrive inside
    /// 500 ms is if the write side is shut down before the callback blocks. And the receipt must
    /// stay in the sender's own dialect — this is a timing fix, not a dialect change.
    #[test]
    fn a_half_closed_sender_sees_eof_right_after_the_receipt() {
        let path = tmp_socket("eof");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Closed only when the test drops it: the callback outlasts the whole send.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    seen_tx.send(f).unwrap();
                    // Stands in for the turn holding the lock delivery needs.
                    let _ = gate_rx.recv();
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The official envelope, verbatim (the same capture the other official tests use).
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-717","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#717-EOF: inert fixture. No action requested.\n\n"#,
            r#"</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(wire.as_bytes()).unwrap();
        stream.flush().unwrap();
        // What the official sender does at 0.128 s: it has nothing more to say.
        stream.shutdown(std::net::Shutdown::Write).unwrap();

        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|err| panic!("no receipt came back to an official envelope: {err}"));
        assert_eq!(
            crate::official::parse_receipt(&line),
            Some(crate::official::OfficialReceipt::Queued),
            "the receipt must still be in the sender's own dialect, got {line:?}"
        );
        let receipt_at = std::time::Instant::now();

        // Now the half-close must be answered with an EOF of Jack's own — at once, not when the
        // gate releases. The read is bounded well inside the sender's receipt timeout, so a
        // regression fails with the elapsed number rather than a bare block.
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_millis(700)))
            .unwrap();
        let mut tail = String::new();
        match reader.read_line(&mut tail) {
            Ok(0) => {}
            Ok(n) => panic!("expected EOF after the receipt, got {n} more bytes: {tail:?}"),
            Err(err) => panic!(
                "Jack held the connection open after the receipt — the EOF waited out the gate \
                 ({:?}), which is the ~5.3 s linger a half-closed sender times out on (#717)",
                err.kind()
            ),
        }
        let waited = receipt_at.elapsed();
        assert!(
            waited < std::time::Duration::from_millis(500),
            "the EOF must follow the receipt promptly, not after the callback: {waited:?}"
        );

        // The frame itself still reached the callback, which the gate is still holding.
        assert!(
            matches!(
                seen_rx.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(Frame::Message { .. })
            ),
            "the message must still be delivered to the callback"
        );

        drop(gate);
        let _ = handle.join();
    }

    /// #775: the same release, but for a sender that half-closes a moment AFTER it has read the
    /// receipt — which is what the official runtime actually does.
    ///
    /// `a_half_closed_sender_sees_eof_right_after_the_receipt` closes *immediately* after writing,
    /// so the FIN is already in the queue when the single `sent closed` peek runs. The real sender
    /// reads the receipt first and only then shuts its write side down (~0.1 s later), by which
    /// time the peek has long returned "still open": `half_closed` stays false, the callback runs
    /// and the EOF waits it out, and the sender reports "Timed out sending" for a delivered
    /// message. Measured on the live wire, an idle receiver releases in 0.6 ms but a mid-turn one
    /// took 17-31 ms here and would take the whole callback.
    ///
    /// The gate is held throughout, so only a wait squeezed in before the callback can produce an
    /// EOF inside 500 ms. Delivery must still happen, and the receipt must still be in the
    /// sender's own dialect.
    #[test]
    fn a_sender_that_half_closes_after_the_receipt_is_still_released_promptly() {
        let path = tmp_socket("eof-late");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Closed only when the test drops it: the callback outlasts the whole send.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    seen_tx.send(f).unwrap();
                    // Stands in for the turn holding the lock delivery needs.
                    let _ = gate_rx.recv();
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The official envelope, verbatim (the same capture the other official tests use).
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-775","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#775-EOF: inert fixture. No action requested.\n\n"#,
            r#"</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(wire.as_bytes()).unwrap();
        stream.flush().unwrap();

        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|err| panic!("no receipt came back to an official envelope: {err}"));
        assert_eq!(
            crate::official::parse_receipt(&line),
            Some(crate::official::OfficialReceipt::Queued),
            "the receipt must still be in the sender's own dialect, got {line:?}"
        );

        // The receipt is in hand BEFORE the FIN goes out, and this pause puts the send well past
        // the receiver's one peek: from here on the only thing that can produce the EOF is a wait
        // taken after the peek and before the callback.
        std::thread::sleep(std::time::Duration::from_millis(100));
        reader
            .get_mut()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        let closed_at = std::time::Instant::now();

        // The read is bounded well inside the sender's receipt timeout, so a regression fails with
        // the elapsed number rather than a bare block.
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_millis(700)))
            .unwrap();
        let mut tail = String::new();
        match reader.read_line(&mut tail) {
            Ok(0) => {}
            Ok(n) => panic!("expected EOF after the receipt, got {n} more bytes: {tail:?}"),
            Err(err) => panic!(
                "Jack held the connection open after a half-close that followed the receipt — the \
                 EOF waited out the callback ({:?}), which is the linger the official sender times \
                 out on (#775)",
                err.kind()
            ),
        }
        let waited = closed_at.elapsed();
        assert!(
            waited < std::time::Duration::from_millis(500),
            "the EOF must follow the receipt promptly, not after the callback: {waited:?}"
        );

        // The frame itself still reached the callback, which the gate is still holding.
        assert!(
            matches!(
                seen_rx.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(Frame::Message { .. })
            ),
            "the message must still be delivered to the callback"
        );

        drop(gate);
        let _ = handle.join();
    }

    /// **#775 reopened**: the release must not depend on WHEN the sender half-closes.
    ///
    /// #778 waits a fixed 200 ms for the FIN and then runs `on_message` **on the read loop's own
    /// thread**. A sender that closes later than that grace leaves the loop blocked inside the
    /// callback, so the EOF waits the whole turn out and the sender reports "Timed out sending" for
    /// a message that landed — the same symptom, one constant further out. The official sender is
    /// under no obligation to close inside 200 ms: it reads the receipt first, and a Remote Control
    /// sender may hold the connection open outright. So no grace value can fix this on its own.
    ///
    /// Here the sender holds the connection 600 ms before closing — far past any grace a probe
    /// could have waited — so no probe saves a loop that delivers inline.
    /// Only a loop that keeps reading while the callback runs can answer the FIN promptly; a loop
    /// that calls the callback inline has its read sitting behind the gate and fails.
    #[test]
    fn a_sender_that_half_closes_later_than_the_grace_is_still_released_promptly() {
        let path = tmp_socket("eof-past-grace");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Closed only when the test drops it: the callback outlasts the whole send.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    seen_tx.send(f).unwrap();
                    // Stands in for the turn holding the lock delivery needs.
                    let _ = gate_rx.recv();
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The official envelope, verbatim (the same capture the other official tests use).
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-775-late","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#775-LATE: inert fixture. No action requested.\n\n"#,
            r#"</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(wire.as_bytes()).unwrap();
        stream.flush().unwrap();

        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|err| panic!("no receipt came back to an official envelope: {err}"));
        assert_eq!(
            crate::official::parse_receipt(&line),
            Some(crate::official::OfficialReceipt::Queued),
            "the receipt must still be in the sender's own dialect, got {line:?}"
        );

        // Sleep well past anything a probe could have waited in #778, so the callback is certainly
        // running. Whatever produces the EOF now has to happen while it blocks.
        std::thread::sleep(std::time::Duration::from_millis(600));
        reader
            .get_mut()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        let closed_at = std::time::Instant::now();

        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_millis(700)))
            .unwrap();
        let mut tail = String::new();
        match reader.read_line(&mut tail) {
            Ok(0) => {}
            Ok(n) => panic!("expected EOF after the receipt, got {n} more bytes: {tail:?}"),
            Err(err) => panic!(
                "the EOF waited out the callback ({:?}) because delivery ran on the read loop — \
                 a sender closing after the grace still times out (#775)",
                err.kind()
            ),
        }
        let waited = closed_at.elapsed();
        assert!(
            waited < std::time::Duration::from_millis(300),
            "the EOF must follow the sender's close promptly, not after the callback: {waited:?}"
        );

        // Delivery still happened, and still reached the callback.
        assert!(
            matches!(
                seen_rx.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(Frame::Message { .. })
            ),
            "the message must still be delivered to the callback"
        );

        drop(gate);
        let _ = handle.join();
    }

    /// **#775, third time**: the release must not depend on the sender ever CLOSING.
    ///
    /// Every release test above half-closes its write side, so every one of them releases on a
    /// FIN. A sender is not obliged to send one. A Remote Control sender holds the connection
    /// open outright, and an official sender is free to read its receipt and close whenever it
    /// likes. Measured against a live session with the write side HELD OPEN: no EOF at all inside
    /// 8 s, on both wires, against 0.5–0.8 ms when the same probe half-closes. The connection thread is held for the life of the connection, so the sender
    /// bills its whole receipt timeout for a message that landed — the reported symptom exactly.
    ///
    /// This test therefore holds the write side open for the WHOLE measurement — there is no
    /// `shutdown` anywhere in it — and requires the EOF inside 500 ms of the receipt while the
    /// callback is gated. On the pre-fix tree the read loop parks in `read_line` and the EOF never
    /// comes.
    #[test]
    fn a_sender_that_never_closes_is_still_released_after_the_receipt() {
        let path = tmp_socket("eof-open");
        let inbox = PeerInbox::bind(&path).unwrap();
        // Closed only when the test drops it: the callback outlasts the whole send.
        let (gate, gate_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| {
                    seen_tx.send(f).unwrap();
                    // Stands in for the turn holding the lock delivery needs.
                    let _ = gate_rx.recv();
                };
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The official envelope, verbatim (the same capture the other official tests use).
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-775-open","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#775-OPEN: inert fixture. No action requested.\n\n"#,
            r#"</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer.write_all(wire.as_bytes()).unwrap();
        writer.flush().unwrap();
        // NO half-close here: `writer` is only dropped at the end of the test, so the only thing
        // that can release this connection is the receiver deciding it has gone quiet.

        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|err| panic!("no receipt came back to an official envelope: {err}"));
        assert_eq!(
            crate::official::parse_receipt(&line),
            Some(crate::official::OfficialReceipt::Queued),
            "the receipt must still be in the sender's own dialect, got {line:?}"
        );
        let receipt_at = std::time::Instant::now();

        // The read is bounded well inside the sender's receipt timeout, so a regression fails with
        // the elapsed number rather than a bare block.
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_millis(700)))
            .unwrap();
        let mut tail = String::new();
        match reader.read_line(&mut tail) {
            Ok(0) => {}
            Ok(n) => panic!("expected EOF after the receipt, got {n} more bytes: {tail:?}"),
            Err(err) => panic!(
                "Jack kept the connection open for a sender that never closes — the EOF waited on \
                 a FIN that never came ({:?}), which is the receipt-timeout linger (#775)",
                err.kind()
            ),
        }
        let waited = receipt_at.elapsed();
        assert!(
            waited < std::time::Duration::from_millis(500),
            "the EOF must follow the receipt promptly, not the sender's close: {waited:?}"
        );

        // Delivery still happened, and still reached the callback.
        assert!(
            matches!(
                seen_rx.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(Frame::Message { .. })
            ),
            "the message must still be delivered to the callback"
        );

        drop(gate);
        drop(writer);
        let _ = handle.join();
    }

    /// The control the idle release needs: a LIVE multi-frame sender must not be cut off.
    ///
    /// The release now fires on silence, so a sender that is between frames is the case most at
    /// risk of being shut down early. Three frames on one connection, 100 ms apart — well inside
    /// [`IDLE_RELEASE`] — must all be receipted on the same connection, and only then does the
    /// EOF come. Order is asserted, because the FIFO channel is what makes it meaningful.
    #[test]
    fn a_sender_that_keeps_sending_is_not_cut_off_between_frames() {
        let path = tmp_socket("eof-live");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| seen_tx.send(f).unwrap();
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();

        for n in 0..3 {
            writer
                .write_all(
                    Frame::message("peer-live", format!("M-{n}"), "uds:/tmp/x.sock")
                        .to_wire()
                        .as_slice(),
                )
                .unwrap();
            writer.flush().unwrap();
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .unwrap_or_else(|err| panic!("frame {n} was cut off before its receipt: {err}"));
            assert!(
                Frame::parse(&line).is_ok_and(|f| f.is_delivered()),
                "frame {n} must be receipted on the same connection, got {line:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // And the connection is released once it does go quiet.
        writer.shutdown(std::net::Shutdown::Write).unwrap();
        let mut tail = String::new();
        reader
            .read_line(&mut tail)
            .unwrap_or_else(|err| panic!("no EOF after the last frame: {err}"));

        let got: Vec<String> = (0..3)
            .map(|_| {
                match seen_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap()
                {
                    Frame::Message { text, .. } => text,
                    other => panic!("expected a message, got {other:?}"),
                }
            })
            .collect();
        assert_eq!(
            got,
            ["M-0", "M-1", "M-2"],
            "all three must be delivered, in order"
        );

        let _ = handle.join();
    }

    ///
    /// Acking earlier must not make an absent peer look delivered. Connecting to a path with no
    /// listener is the true-gone case; a socket whose inbox has been dropped and unlinked is the
    /// stronger one, because the path exists but nothing is behind it.
    #[test]
    fn a_gone_receiver_still_fails() {
        // Never bound: nothing at this path at all.
        let absent = tmp_socket("gone-absent");
        let frame = Frame::message("peerA-zz", "hello", "uds:/tmp/jack-1000/1.sock");
        assert!(
            client::send(&format!("uds:{}", absent.display()), &frame).is_err(),
            "an absent receiver must be an error"
        );

        // Bound then dropped: the inbox's Drop unlinks, so the connect must refuse rather than
        // succeed into a socket nobody serves.
        let closed = tmp_socket("gone-closed");
        {
            let _inbox = PeerInbox::bind(&closed).unwrap();
        }
        assert!(
            !closed.exists(),
            "dropping the inbox must unlink its socket"
        );
        assert!(
            client::send(&format!("uds:{}", closed.display()), &frame).is_err(),
            "a dropped receiver must be an error, not a receipt"
        );
    }

    /// #749 + #908: an official-framed message is surfaced to the callback and IS acked.
    ///
    /// #749 measured the old arm answering the captured envelope with
    /// `{"type":"receipt","status":"error","reason":"unrecognised frame"}` — the sender could not
    /// read its own frame back, so the arm was changed to unpack it. It was changed to write
    /// NOTHING at the same time, on the strength of the capture listener
    /// (`peer/official-outbound-frame.raw`) writing nothing; that is what #908 restored. A sender
    /// of this shape waits for a receipt like any other, and silence is why it reported a timeout
    /// for a message that had landed.
    ///
    /// So: the callback fires with the parsed body and a usable reply address, AND the captured
    /// envelope is answered with the ordinary delivered receipt — a frame it discards harmlessly
    /// if it is not reading, and the only acknowledgement if it is.
    #[test]
    fn official_envelope_is_surfaced_and_acked() {
        let path = tmp_socket("official");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let on_message = move |f: Frame| tx.send(f).unwrap();
                PeerInbox::handle_stream(stream, &on_message).unwrap();
            })
        };

        // The captured wire, verbatim.
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-1","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#749-CAPTURE-2: second inert frame, for capture only. No action requested.\n\n"#,
            r#"<artifact-content-authored-by-others/>\nNotice text.\n</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer.write_all(wire.as_bytes()).unwrap();
        writer.flush().unwrap();

        // The callback saw it, decoded, with the sender's own address as the reply target.
        let seen = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        match seen {
            Frame::Message {
                from,
                text,
                reply_to,
                ..
            } => {
                assert_eq!(from, "<official-runtime>");
                assert_eq!(text, "JACK-#749-CAPTURE-2: second inert frame, for capture only. No action requested.");
                assert_eq!(reply_to, "uds:/run/user/1000/cc-socks/<official-pid>.sock");
            }
            other => panic!("expected a decoded message, got {other:?}"),
        }

        // And a delivered receipt DID come back — the acknowledgement this arm used to omit.
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .get_mut()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|err| panic!("no receipt came back to an official envelope: {err}"));
        assert!(
            crate::official::parse_receipt(&line).is_some(),
            "an official envelope must be acked in its OWN dialect, got {line:?}"
        );

        drop(reader);
        drop(writer);
        handle.join().unwrap();
    }

    /// #254: a RESENT envelope is receipted again but delivered once.
    ///
    /// The sender resends because it got no receipt it could read (the `#254` bug). Both sends
    /// must therefore come back with a receipt the official runtime can parse, and inside its own
    /// timeout, or the sender keeps retrying — but only the FIRST may reach the turn, or the same
    /// message appears twice.
    /// #840 v4 M1 RED: the same OFFICIAL envelope sent twice is delivered TWICE.
    ///
    /// The complaint that reopened this: an official-runtime peer saying "yes" twice inside the
    /// dedupe window had its second copy swallowed, and both copies were receipted identically, so
    /// nothing on either side could tell. Since no transport retry re-presents an id, every copy on
    /// the wire is a delivery.
    #[test]
    fn a_resent_official_envelope_is_delivered_twice() {
        let path = tmp_socket("dedupe");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = {
            let listener = inbox.listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let on_message = move |f: Frame| tx.send(f).unwrap();
                // Two connections, as a resending sender makes them.
                for _ in 0..2 {
                    let (stream, _) = listener.accept().unwrap();
                    PeerInbox::handle_stream(stream, &on_message).unwrap();
                }
            })
        };

        // One envelope, sent twice with the SAME msg_id — exactly what a retry looks like.
        let wire = concat!(
            r#"{"msgV":1,"msg_id":"m-dup","type":"user","message":{"role":"user","content":"#,
            r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
            r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
            r#"JACK-#254-DUP: inert retry fixture. No action requested.\n\n"#,
            r#"</cross-session-message>"}"#,
            r#","priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}"#,
            "\n"
        );

        let mut receipts = Vec::new();
        for _ in 0..2 {
            let stream = UnixStream::connect(&path).unwrap();
            let mut writer = stream.try_clone().unwrap();
            writer.write_all(wire.as_bytes()).unwrap();
            writer.flush().unwrap();

            let mut reader = BufReader::new(stream);
            reader
                .get_mut()
                .set_read_timeout(Some(std::time::Duration::from_secs(30)))
                .unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap_or_else(|err| {
                panic!("a resent envelope went unacknowledged within the timeout: {err}")
            });
            // Each receipt must be one the official runtime can read — that is the whole point.
            assert!(
                crate::official::parse_receipt(&line).is_some(),
                "receipt must be in the official dialect, got {line:?}"
            );
            receipts.push(line);
            drop(reader);
            drop(writer);
        }

        // Delivered TWICE: that is the point. Both receipts are readable by the sender's runtime,
        // and neither claims the copy was a duplicate, because nothing was suppressed.
        for _ in 0..2 {
            assert!(
                matches!(
                    rx.recv_timeout(std::time::Duration::from_secs(30)),
                    Ok(Frame::Message { .. })
                ),
                "each identical send must be delivered (#840 v4 M1)"
            );
        }
        for (i, line) in receipts.iter().enumerate() {
            assert!(
                !line.contains("duplicate"),
                "receipt {i} must not call itself a duplicate, got {line:?}"
            );
        }

        handle.join().unwrap();
    }

    /// #840 v4 M1: an identical official envelope sent twice is delivered TWICE and receipted
    /// twice.
    ///
    /// The sender resent because it got no receipt; #840 fixed that timeout, so a resend now only
    /// happens when the model sends again — which is a real second message and must not vanish.
    /// Both connections are driven through `serve`, as a resending sender makes them.
    #[test]
    fn a_resent_envelope_is_receipted_and_delivered_each_time() {
        let path = tmp_socket("dupe");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        inbox.serve(move |f: Frame| {
            let _ = tx.send(f);
        });

        let wire = |id: &str| {
            format!(
                concat!(
                    r#"{{"msgV":1,"msg_id":"{id}","type":"user","message":{{"role":"user","content":"#,
                    r#""<cross-session-message from=\"uds:/run/user/1000/cc-socks/<official-pid>.sock\""#,
                    r#" from-name=\"<official-runtime>\" from-mode=\"bypass\">\n"#,
                    r#"JACK-#254-DUPE: repeated body, inert. No action requested.\n\n"#,
                    r#"</cross-session-message>"}},"priority":"next","from":"uds:/run/user/1000/cc-socks/<official-pid>.sock"}}"#,
                    "\n"
                ),
                id = id
            )
        };

        // Send the SAME envelope twice, each on its own connection, reading the receipt each time.
        let mut receipts = Vec::new();
        for _ in 0..2 {
            let stream = UnixStream::connect(&path).unwrap();
            let mut writer = stream.try_clone().unwrap();
            writer.write_all(wire("m-dup").as_bytes()).unwrap();
            writer.flush().unwrap();
            let mut reader = BufReader::new(stream);
            reader
                .get_mut()
                .set_read_timeout(Some(std::time::Duration::from_secs(30)))
                .unwrap();
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .unwrap_or_else(|err| panic!("a resend must still be receipted: {err}"));
            receipts.push(line);
        }

        // BOTH sends were receipted, and in the dialect the sender can read. Neither receipt calls
        // itself a duplicate, because nothing was suppressed.
        for (i, line) in receipts.iter().enumerate() {
            assert!(
                crate::official::parse_receipt(line).is_some(),
                "send {i} must be receipted in the sender's dialect, got {line:?}"
            );
            assert!(
                !line.contains("duplicate"),
                "receipt {i} must not call itself a duplicate, got {line:?}"
            );
        }

        // …and the turn is handed the body TWICE (#840 v4 M1).
        for i in 0..2 {
            let got = rx.recv_timeout(std::time::Duration::from_secs(30));
            match got {
                Ok(Frame::Message { text, .. }) => {
                    assert!(text.contains("JACK-#254-DUPE"), "copy {i} got {text:?}");
                }
                other => panic!("expected delivered copy {i}, got {other:?}"),
            }
        }
    }

    #[test]
    fn socket_is_mode_0600() {
        let path = tmp_socket("mode");
        let inbox = PeerInbox::bind(&path).unwrap();
        let mode = std::fs::metadata(inbox.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// #340: a path already serving a live inbox is NOT ours to take over — bind refuses and the
    /// live socket is neither replaced nor unlinked. (Answering is covered by the wire tests; the
    /// node identity is the fact this arm owns — `is_live` probed with a connect, so accepting here
    /// would first see that closed probe, not a client frame.)
    #[test]
    fn bind_refuses_a_live_socket() {
        let path = tmp_socket("live");
        let live = PeerInbox::bind(&path).unwrap();
        let identity = live.identity();
        let err = match PeerInbox::bind(&path) {
            Ok(_) => panic!("a live inbox must not be taken over"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert!(
            identity.still_at(&path),
            "the refused bind must leave the live session's node in place"
        );
        UnixStream::connect(&path).expect("the live inbox must still be bound");
    }

    /// The arm the old blind `remove_file` existed for: a crashed session's leftover is reused.
    #[test]
    fn bind_replaces_a_stale_socket() {
        let path = tmp_socket("stale");
        // A listener that dies leaves its socket file behind with nobody listening on it.
        drop(UnixListener::bind(&path).unwrap());
        assert!(
            path.exists(),
            "the dead listener's socket file is still there"
        );
        let inbox = PeerInbox::bind(&path).expect("a stale socket owned by this uid is reused");
        assert_eq!(inbox.path(), path.as_path());
    }

    /// Only a stale SOCKET is replaceable; another kind of node is never unlinked.
    #[test]
    fn bind_refuses_a_non_socket_file() {
        let path = tmp_socket("regular");
        std::fs::write(&path, b"not a socket").unwrap();
        let err = match PeerInbox::bind(&path) {
            Ok(_) => panic!("a regular file must not be clobbered"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket".to_vec());
        std::fs::remove_file(&path).unwrap();
    }

    /// #340 takeover-by-path: another session binds the same path after ours is removed. Our
    /// `Drop` must not unlink ITS socket — while a check that never fired would fail the control
    /// arm at the end (the node we DID create is still removed).
    #[test]
    fn drop_keeps_a_socket_another_session_bound_at_the_same_path() {
        let path = tmp_socket("takeover");
        let first = PeerInbox::bind(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let second = PeerInbox::bind(&path).unwrap();

        drop(first);
        UnixStream::connect(&path).expect("the second session's socket must survive");

        drop(second);
        assert!(!path.exists(), "the owner's own drop still unlinks");
    }

    /// #340: `SO_PEERCRED` is checked. The kernel always reports this process's real uid, so the
    /// expectation is perturbed to exercise the refusal: the peer is closed without a reply.
    #[test]
    fn a_connection_from_another_uid_is_refused() {
        let path = tmp_socket("cred");
        let inbox = PeerInbox::bind(&path).unwrap();
        let listener = inbox.listener.try_clone().unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            PeerInbox::handle_stream_from(stream, current_uid().wrapping_add(1), &|_f: Frame| {})
        });

        let mut stream = UnixStream::connect(&path).unwrap();
        // The refusal closes the socket before reading, so it races this write: if the close lands
        // first, `write_all` gets EPIPE; if the write lands first, the close discards the queued
        // bytes and the read below gets ECONNRESET rather than EOF. Both shapes ARE the refusal —
        // the only outcome that must never happen is an answer.
        let wrote = stream.write_all(&Frame::Ping.to_wire());
        let _ = stream.flush();
        let mut line = String::new();
        match BufReader::new(stream).read_line(&mut line) {
            Ok(0) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("a refused peer must not be answered: write={wrote:?} read={other:?}"),
        }
        assert!(line.is_empty(), "a refused peer got a reply: {line:?}");

        let err = handle
            .join()
            .unwrap()
            .expect_err("a foreign uid must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    /// **#840 M1**: a connection that never sends a FIRST frame must not hold a thread forever.
    ///
    /// Any local process that passes the uid check can connect and write nothing. The read loop
    /// then parks in the first `read_line`, and `IDLE_RELEASE` cannot see it — that constant is
    /// only consulted AFTER a line has been read, so it bounds the second frame onward and nothing
    /// before it. N such connections are N threads for the life of the process.
    ///
    /// There is no `shutdown` anywhere in this test: nothing is ever sent, so the only thing that
    /// can end the connection is the receiver giving up on the first frame. The sender sees it as
    /// an EOF. On the pre-fix tree the read blocks and no EOF ever arrives.
    #[test]
    fn a_connection_that_never_sends_a_first_frame_is_released() {
        let path = tmp_socket("never-first");
        let inbox = PeerInbox::bind(&path).unwrap();
        let _handle = inbox.serve(|_f: Frame| {});

        let stream = UnixStream::connect(&path).unwrap();
        let mut reader = BufReader::new(stream);
        // OUTSIDE the receiver's own first-frame bound (5 s): the timeout under test is the
        // receiver's, so the sender must not expire first — at 5 s they race and the sender wins.
        let bound = std::time::Duration::from_secs(8);
        reader.get_mut().set_read_timeout(Some(bound)).unwrap();

        let started = std::time::Instant::now();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            // Nothing was sent, so the only thing that can come back is an EOF.
            Ok(0) => {}
            Ok(n) => panic!("no frame was sent; expected only an EOF, got {n} bytes: {line:?}"),
            Err(err) => panic!(
                "a connection that never sent a first frame held its thread ({:?} after {:?}): \
                 the pre-first-frame connection has no bound (#840 M1)",
                err.kind(),
                started.elapsed()
            ),
        }
    }

    /// **#840 L1**: a PARTIAL frame must not walk past the release and park the thread.
    ///
    /// `readable_within` answers "live" as soon as a single byte is readable, so half a line
    /// passes the release check and the blocking `read_line` then waits for the rest — with no
    /// bound on the accepted stream, forever when the rest never comes. The frame here is cut
    /// mid-line and never finished, and no shutdown is sent: the only thing that can release this
    /// connection is a bound on completing the frame.
    ///
    /// The bytes already read must not be lost either: a remainder that does arrive has to finish
    /// the SAME frame, which the next test depends on.
    #[test]
    fn a_partial_frame_that_never_finishes_is_still_released() {
        let path = tmp_socket("partial-frame");
        let inbox = PeerInbox::bind(&path).unwrap();
        let _handle = inbox.serve(|_f: Frame| {});

        let stream = UnixStream::connect(&path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        // A prefix of a real message frame, with no terminating newline.
        writer
            .write_all(br#"{"type":"message","from":"peer-part","te"#)
            .unwrap();
        writer.flush().unwrap();

        let bound = std::time::Duration::from_secs(8);
        let mut reader = BufReader::new(stream);
        reader.get_mut().set_read_timeout(Some(bound)).unwrap();

        let started = std::time::Instant::now();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {}
            Ok(n) => panic!("half a frame is not a frame; expected only an EOF, got {n}"),
            Err(err) => panic!(
                "a partial frame parked the connection ({:?} after {:?}): the release only sees \
                 frame boundaries (#840 L1)",
                err.kind(),
                started.elapsed()
            ),
        }
        drop(writer);
    }

    /// **#840 v4 M1**: the same Jack message sent twice is delivered TWICE, and receipted twice.
    ///
    /// Dedupe was removed, so there is no id on the wire and no suppression to assert: two real
    /// sends of the same text are two messages, which is what "yes" answered twice needs. The
    /// receipt is still written for each, because the sender's question is "did this copy land".
    #[test]
    fn the_same_jack_message_sent_twice_is_delivered_twice() {
        let path = tmp_socket("dup-frame");
        let inbox = PeerInbox::bind(&path).unwrap();
        let (seen_tx, seen_rx) = mpsc::channel::<Frame>();
        let _handle = inbox.serve(move |frame| {
            seen_tx.send(frame).unwrap();
        });

        // Send the same body twice, on its own connection, requiring a receipt each time.
        let send = || {
            let wire = "{\"type\":\"message\",\"from\":\"peer-dup\",\"text\":\"DUP-840\",\
                        \"replyTo\":\"uds:/tmp/x.sock\",\"senderBypasses\":true}\n";
            let stream = UnixStream::connect(&path).unwrap();
            let mut writer = stream.try_clone().unwrap();
            writer.write_all(wire.as_bytes()).unwrap();
            writer.flush().unwrap();
            let mut reader = BufReader::new(stream);
            reader
                .get_mut()
                .set_read_timeout(Some(std::time::Duration::from_secs(30)))
                .unwrap();
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .unwrap_or_else(|err| panic!("no receipt: {err}"));
            assert!(
                Frame::parse(&line).is_ok_and(|f| f.is_delivered()),
                "every send must be receipted, got {line:?}"
            );
            drop(writer);
        };

        // The RED half: a second identical send must NOT be swallowed.
        send();
        assert!(
            seen_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_ok(),
            "the first copy must be delivered"
        );

        send();
        assert!(
            seen_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_ok(),
            "the SAME body sent again is a second message and must be delivered (#840 v4 M1)"
        );
    }
}
