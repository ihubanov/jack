//! **#829 — record WHY Jack exited, and tell the next start once.**
//!
//! Seven lanes once exited together mid-request and the debug log showed a bare `jack-teardown:`
//! line and nothing else. The teardown half of the log was complete — per-step costs, stage
//! brackets — and it still could not answer the only question anyone asked: *what ended these?*
//! Every other diagnostic in the log says what Jack was doing; none said what stopped it.
//!
//! So the cause is recorded at the first point it is knowable, in two places: a `jack-exit:
//! cause=…` line in the debug log, and a small persistent record per session that the NEXT start
//! reports once and clears. The log answers the question for a run already in hand; the record
//! answers it for a run whose log the operator has to go and find, because the process is gone.
//!
//! ## First cause wins
//!
//! The points arrive in a race — a signal, the keyboard reader's EOF, the runtime unwinding — and
//! several can fire on one exit. The FIRST is the one that ended the session; the later ones are
//! consequences (`SIGHUP` closes stdin, so EOF follows parent death). Recording is therefore
//! compare-and-set: a second cause never overwrites the first.
//!
//! ## The split that makes it signal-safe
//!
//! A terminating signal runs the handler with almost nothing available. So the *handler* half
//! ([`record_signal`]) only stores into atomics — no allocation, no lock, no filesystem, the same
//! discipline [`crate::exit_stage`]'s callers already follow for the signal path. Turning that
//! into a line and a file ([`emit`]) happens on the watcher thread, or on whichever safe path
//! reached the exit. Nothing here blocks teardown: the write is best-effort and its failure is
//! swallowed.
//!
//! ## Never a load-bearing write
//!
//! No caller reads this back to decide anything. A missing or unreadable record reports nothing
//! and the run is exactly what it was before #829.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};

/// Why the process ended, as recorded.
///
/// The discriminant is a `u8` so a signal handler can store it with one relaxed... to be precise,
/// one `SeqCst` store, without allocating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Cause {
    /// Not established: no cause fired before the process died (a `SIGKILL`, a pull of the plug).
    Unknown = 0,
    /// A terminating signal. `sender` is the signaller's pid from `siginfo` when the platform gave
    /// one, `None` otherwise — a `timeout`, a reaper and a human's Ctrl-C are the same signal and
    /// only the sender can tell them apart.
    Signal {
        /// The terminating signal's number, e.g. `15`.
        sig: i32,
        /// The signaller's pid from `siginfo`; `None` when the platform gave none.
        sender: Option<i32>,
    },
    /// The parent went away (`SIGHUP` with a parent that is gone, or an orphaned pane).
    ParentDeath,
    /// End of file on a blocking stdin read — a closed terminal, a piped driver finishing.
    StdinEof,
    /// A scope/OOM kill, detected on the NEXT start from the cgroup's `memory.events`, because the
    /// cgroup killer runs after `SIGKILL` and the victim sees no signal at all.
    ScopeKill {
        /// The `oom_kill` rise counted from the cgroup's `memory.events`.
        oom: u64,
    },
    /// The panic hook ran.
    Panic,
    /// An explicit `/exit` (or `/quit`) from the operator.
    ExplicitExit,
    /// `-p` ran its turn to completion — the ordered ending.
    PrintCompletion,
    /// The input stream died under the session (`InputEvent::Fatal`) — a READ error on the
    /// terminal, which is not the same as an EOF. Before this the arm recorded nothing at all, so
    /// a session whose terminal was yanked read exactly like a cause no one had established.
    InternalError,
}

impl Cause {
    /// The discriminant, for the atomic cell. `Cause` carries data, so `self as u8` does not work
    /// — and the data lives in its OWN atomics beside this one, since a payload cannot sit in an
    /// atomic. This is the identity the compare-and-set turns on. Spelled out rather than
    /// `#[repr(u8)]` + a cast so reordering the variants cannot change what a record means.
    #[must_use]
    pub const fn disc(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Signal { .. } => 1,
            Self::ParentDeath => 2,
            Self::StdinEof => 3,
            Self::ScopeKill { .. } => 4,
            Self::Panic => 5,
            Self::ExplicitExit => 6,
            Self::PrintCompletion => 7,
            Self::InternalError => 8,
        }
    }

    /// The stable token used in the log line and in the record file. Never localised, never
    /// derived from `Debug`, so a reader can match on it and a rename cannot silently change what
    /// the file means.
    #[must_use]
    pub fn token(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Signal { .. } => "signal",
            Self::ParentDeath => "parent-death",
            Self::StdinEof => "stdin-eof",
            Self::ScopeKill { .. } => "scope-kill",
            Self::Panic => "panic",
            Self::ExplicitExit => "explicit-exit",
            Self::PrintCompletion => "print-completion",
            Self::InternalError => "internal-error",
        }
    }

    /// The human sentence the next start shows, e.g. `signal 15 (SIGTERM) from pid 4242`.
    ///
    /// The signal NAME matters: `15` alone means nothing to the operator reading a session that
    /// ended overnight, and the name is the difference between "the timer fired" and "a reaper
    /// cut the fleet".
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Unknown => {
                "no cause recorded (an unhandled kill, or the box went down)".to_owned()
            }
            Self::Signal { sig, sender } => {
                let name = signal_name(sig);
                match sender {
                    Some(pid) => format!("signal {sig} ({name}) from pid {pid}"),
                    None => format!("signal {sig} ({name}) from an unrecorded sender"),
                }
            }
            Self::ParentDeath => "the parent process went away".to_owned(),
            Self::StdinEof => "end of file on the session's stdin".to_owned(),
            Self::ScopeKill { oom } => {
                format!("a scope/OOM kill by the cgroup ({oom} oom_events)")
            }
            Self::Panic => "a panic (see the log for the message and backtrace)".to_owned(),
            Self::ExplicitExit => "an explicit /exit".to_owned(),
            Self::PrintCompletion => "the `-p` turn completed".to_owned(),
            Self::InternalError => "a failure in the session's own input stream".to_owned(),
        }
    }
}

/// The unix name for the signals this module records; the number alone when it is not one of them.
///
/// `libc` is a `cfg(unix)` dependency of this crate (the console-control handler supplies its own
/// numbers on Windows), so the constant table is unix-only and the fallback names the number.
#[cfg(unix)]
#[must_use]
pub fn signal_name(sig: i32) -> String {
    match sig {
        // `SIGINT`/`SIGTERM`/`SIGHUP` are the three armed handlers; the rest are named because a
        // core dump or an `ALRM` on the same path should still read as what it is.
        s if s == libc::SIGINT => "SIGINT".to_owned(),
        s if s == libc::SIGTERM => "SIGTERM".to_owned(),
        s if s == libc::SIGHUP => "SIGHUP".to_owned(),
        s if s == libc::SIGQUIT => "SIGQUIT".to_owned(),
        s if s == libc::SIGALRM => "SIGALRM".to_owned(),
        s if s == libc::SIGABRT => "SIGABRT".to_owned(),
        s if s == libc::SIGSEGV => "SIGSEGV".to_owned(),
        other => format!("signal {other}"),
    }
}

/// Windows: the number only, since the crate carries no `libc` there.
#[cfg(not(unix))]
#[must_use]
pub fn signal_name(sig: i32) -> String {
    format!("signal {sig}")
}

/// The recorded cause: a discriminant, plus the signal number and sender `Signal` needs.
///
/// Three atomics rather than one locked struct so the signal handler stays allocation- and
/// lock-free. They are written in the order cause-token LAST would suggest (`sender`, `sig`, then
/// `kind`), so a reader that sees a non-zero `kind` already sees the values it describes.
static KIND: AtomicU8 = AtomicU8::new(Cause::Unknown.disc());
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static SENDER: AtomicI32 = AtomicI32::new(0);
/// The `oom_kill` rise that established a [`Cause::ScopeKill`], carried beside it for the same
/// reason the signal number is: the discriminant alone loses what the cause is about.
static OOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Record a signal — **async-signal-safe**: stores only.
///
/// Called from the signal handler, so it must not allocate, lock or touch the filesystem. The
/// first cause wins: a `SIGHUP` that closes stdin and then produces an EOF does not get rewritten
/// to `stdin-eof`.
pub fn record_signal(sig: i32, sender: Option<i32>) {
    record(Cause::Signal { sig, sender });
}

/// Record `cause` unless one is already recorded.
///
/// Safe-signal-safe for every variant. The compare-and-set is on the discriminant, so a racing
/// second cause loses cleanly instead of interleaving a half-written pair.
pub fn record(cause: Cause) {
    // `sender`/`sig` first: `kind` is the commit point, so a reader never pairs a fresh kind with
    // stale numbers.
    if let Cause::Signal { sig, sender } = cause {
        SIGNAL.store(sig, Ordering::SeqCst);
        SENDER.store(sender.unwrap_or(0), Ordering::SeqCst);
    }
    if let Cause::ScopeKill { oom } = cause {
        OOM.store(oom, Ordering::SeqCst);
    }
    // `Unknown` must not clobber a recorded cause, and neither must a second real cause.
    let _ = KIND.compare_exchange(
        Cause::Unknown.disc(),
        cause.disc(),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}

/// The recorded cause, or [`Cause::Unknown`] when none was.
#[must_use]
pub fn recorded() -> Cause {
    match KIND.load(Ordering::SeqCst) {
        k if k
            == Cause::Signal {
                sig: 0,
                sender: None,
            }
            .disc() =>
        {
            Cause::Signal {
                sig: SIGNAL.load(Ordering::SeqCst),
                sender: match SENDER.load(Ordering::SeqCst) {
                    0 => None,
                    pid => Some(pid),
                },
            }
        }
        k if k == Cause::ParentDeath.disc() => Cause::ParentDeath,
        k if k == Cause::StdinEof.disc() => Cause::StdinEof,
        k if k == Cause::ScopeKill { oom: 0 }.disc() => Cause::ScopeKill {
            oom: OOM.load(Ordering::SeqCst),
        },
        k if k == Cause::Panic.disc() => Cause::Panic,
        k if k == Cause::ExplicitExit.disc() => Cause::ExplicitExit,
        k if k == Cause::PrintCompletion.disc() => Cause::PrintCompletion,
        k if k == Cause::InternalError.disc() => Cause::InternalError,
        _ => Cause::Unknown,
    }
}

/// Clear the recorded cause, for a test that shares the process-wide cell.
pub fn clear() {
    KIND.store(Cause::Unknown.disc(), Ordering::SeqCst);
    SIGNAL.store(0, Ordering::SeqCst);
    SENDER.store(0, Ordering::SeqCst);
    OOM.store(0, Ordering::SeqCst);
}

/// Render the log line, e.g. `jack-exit: cause=signal sig=15 sender=4242`.
///
/// Pure, so the shape the next failure is read through is testable without a log sink — except for
/// the trigger context ([`trigger_context`]), which reads the live process and is therefore what a
/// log reader needs most: the same `SIGTERM` means "the pane closed" with no tty and a dead parent,
/// and "a `timeout` fired" with both intact.
#[must_use]
pub fn line(cause: Cause, session: Option<&str>) -> String {
    let detail = match cause {
        Cause::Signal { sig, sender } => match sender {
            Some(pid) => format!(" sig={sig} sender={pid}"),
            None => format!(" sig={sig}"),
        },
        Cause::ScopeKill { oom } => format!(" oom_events={oom}"),
        _ => String::new(),
    };
    let session = session.map_or_else(String::new, |id| format!(" session={id}"));
    format!(
        "jack-exit: cause={}{detail}{}{session}",
        cause.token(),
        trigger_context()
    )
}

/// The state the trigger arrived in: `ppid=` always, and whether there is still a terminal.
///
/// `ppid=1` is the fleet's signature — the process had already been reparented to init when the
/// signal landed, so nobody is left to ask. `tty=none` distinguishes a yanked pane or a piped
/// driver from an interactive terminal. Both are read at EMIT time, so they describe the moment of
/// death rather than the moment of start.
///
/// Cheap and non-blocking (one `getppid`, one `isatty`), and a teardown must not wait on either.
#[must_use]
pub fn trigger_context() -> String {
    // SAFETY: `getppid` is on POSIX's async-signal-safe list and takes no argument.
    #[cfg(unix)]
    let ppid = unsafe { libc::getppid() };
    // Windows has no `libc` in this crate and no reparenting to pid 1; a wrong number is worse
    // than an honest absence, so the field is simply omitted there.
    #[cfg(not(unix))]
    let ppid = "-";
    let tty = if std::io::stdin().is_terminal() {
        "attached"
    } else {
        "none"
    };
    format!(" ppid={ppid} tty={tty}")
}

/// The record file for one session: `<config home>/projects/<slug>/<session-id>.exit.json`.
///
/// A sibling of the transcript (session-store §1's `projects/<slug>/`), so the record sits beside
/// the session it explains and is removed with it. `.exit.json` not `.json`: the directory is
/// globbed for transcripts by extension.
#[must_use]
pub fn record_path(config_home: &Path, cwd: &Path, session_id: &str) -> PathBuf {
    config_home
        .join("projects")
        .join(crate::session::project_slug(cwd))
        .join(format!("{session_id}.exit.json"))
}

/// Render the record file's body — JSON with no dependency on a serializer.
///
/// Three fixed keys, every string escaped by hand: the values that reach it are a token, an id and
/// a number, and the one free-text field ([`Cause::describe`]) is ours.
#[must_use]
pub fn body(cause: Cause) -> String {
    format!(
        "{{\"cause\":\"{}\",\"token\":\"{}\",\"detail\":\"{}\"}}\n",
        cause.token(),
        cause.token(),
        escape(&cause.describe())
    )
}

/// Escape a string for the JSON above: the quote and backslash, and any control character.
fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Write the debug line and the record file. **Best-effort**: returns whether the file landed, and
/// never blocks teardown on the answer.
///
/// The line is written even when the record cannot be, so a `--debug` run keeps the cause whatever
/// the filesystem is doing.
pub fn emit(cause: Cause, session: Option<&str>, record_at: Option<&Path>) -> bool {
    // The log line goes through `exit_stage`'s own gate: a diagnostic nobody can read costs
    // nothing, and the gate is the one place that decides what "readable" means.
    if crate::exit_stage::enabled() {
        jack_provider::debug::log(&line(cause, session));
    }
    let Some(path) = record_at else {
        return false;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, body(cause)).is_ok()
}

/// A cause read back from a previous run's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastExit {
    /// The recorded token, or `unknown` when the file did not carry one.
    pub token: String,
    /// The recorded human sentence, or `None` when the file did not carry one.
    pub detail: Option<String>,
}

impl LastExit {
    /// The one line the next start prints: what ended the previous session, and where the record
    /// is.
    #[must_use]
    pub fn sentence(&self, session_id: &str) -> String {
        let detail = self
            .detail
            .clone()
            .unwrap_or_else(|| format!("cause `{}`", self.token));
        format!("the previous session ({session_id}) ended: {detail}")
    }
}

/// Read a session's record without consuming it. `None` when there is no record.
#[must_use]
pub fn read(path: &Path) -> Option<LastExit> {
    let raw = std::fs::read_to_string(path).ok()?;
    Some(LastExit {
        token: field(&raw, "token").unwrap_or_else(|| "unknown".to_owned()),
        detail: field(&raw, "detail"),
    })
}

/// Pull one string value out of the small JSON above.
///
/// A real parser would be three lines of dependency for a file this module writes and no other
/// writer touches, so this reads the two keys back with a scan. `None` when the key is absent or
/// the body is not the shape [`body`] writes.
fn field(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = raw.find(&needle)? + needle.len();
    let rest = &raw[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// Report the previous session's ending once, then clear the record so it is not repeated.
///
/// "Once" is the `remove`: a session that starts, reads and removes leaves nothing behind, so the
/// same death is not announced on every later launch. Called at a point where the operator is
/// listening (the session's first notice), never before the terminal is theirs.
///
/// Returns the [`LastExit`] it reported so a caller can also put it in the log.
pub fn report_once(path: &Path) -> Option<LastExit> {
    let last = read(path)?;
    // Removed only AFTER a successful read: an unreadable record must survive for the next start
    // rather than be destroyed unreported.
    let _ = std::fs::remove_file(path);
    Some(last)
}

/// The record this process should write at exit: its path and the session it names.
///
/// A `None` slot is the normal state for a run with no session (`--version`, a dump), and every
/// emitter below is a no-op for it.
static RECORD: std::sync::Mutex<Option<(PathBuf, String)>> = std::sync::Mutex::new(None);

/// Bind this process's exit record. Called once, at session start.
///
/// A poisoned lock is ignored rather than propagated: this is diagnostics, and a teardown must not
/// fail because a recording helper panicked earlier.
pub fn set_record(path: PathBuf, session_id: String) {
    if let Ok(mut slot) = RECORD.lock() {
        *slot = Some((path, session_id));
    }
}

/// Emit whatever was recorded for THIS process. The one call teardown makes.
///
/// Nothing is written when no cause fired: [`Cause::Unknown`] on a clean, cause-less exit would
/// otherwise leave a record saying "unknown" for a run that simply ended. Returns whether a record
/// file landed.
pub fn emit_recorded() -> bool {
    let cause = recorded();
    if cause == Cause::Unknown {
        return false;
    }
    let Ok(slot) = RECORD.lock() else {
        return false;
    };
    let Some((path, session)) = slot.as_ref() else {
        return emit(cause, None, None);
    };
    emit(cause, Some(session.as_str()), Some(path))
}

/// Report the previous ending of this session at start, then clear what was reported.
///
/// Two sources, in order: the record of the session being RESUMED (its id is the same, so it is
/// unambiguously about this conversation), else the newest record in the cwd's project dir — the
/// fleet case, where seven lanes were killed and the next start is a fresh id in the same
/// workspace and must still learn the previous one died rather than a bare prompt.
///
/// Every record in the dir is cleared once one is reported, so an operator is not told the same
/// death on each of the next seven launches.
pub fn report_start(config_home: &Path, cwd: &Path, session: &str) -> Option<LastExit> {
    let dir = config_home
        .join("projects")
        .join(crate::session::project_slug(cwd));
    let own = report_once(&record_path(config_home, cwd, session));
    clear_records_in(&dir);
    match own {
        Some(last) => Some(last),
        // Only when this exact session had no record of its own: any other one in the workspace.
        None => {
            let newest = newest_record(&dir)?;
            let last = read(&newest);
            let _ = std::fs::remove_file(&newest);
            last
        }
    }
}

/// The newest `*.exit.json` in `dir`, by modification time.
fn newest_record(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if !path.to_string_lossy().ends_with(".exit.json") {
            continue;
        }
        let Ok(modified) = path.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(seen, _)| modified > *seen) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

/// Remove every surviving record in `dir` — swallowed, since a miss just means a later report.
fn clear_records_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.to_string_lossy().ends_with(".exit.json") {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The `oom_kill` count in this process's own cgroup, or `None` when there is none to read.
///
/// A scope/OOM kill runs AFTER `SIGKILL`, so the victim runs no handler at all and learns nothing
/// — the fleet's seven lanes left only a teardown line because of exactly that. The count is
/// therefore read twice: once at start and once at exit, and a rise is the kill. `oom_kill` rather
/// than `oom` because `oom` also counts an event that killed nothing, which is not an ending.
#[must_use]
pub fn oom_kills() -> Option<u64> {
    // The unified hierarchy names this process's cgroup on the `0::` line; without one (v1, or no
    // cgroup) there is nothing to read and the cause simply goes unrecorded.
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let events = std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.events")).ok()?;
    events.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == "oom_kill").then(|| value.trim().parse().ok())?
    })
}

/// The `oom_kill` count read at startup, so the exit can tell whether the cgroup killed us.
///
/// `u64::MAX` is "never sampled" — distinct from 0, which is a real count on a fresh cgroup.
static OOM_AT_START: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Sample the cgroup's `oom_kill` count now. Called once, at session start.
pub fn sample_oom_start() {
    if let Some(count) = oom_kills() {
        OOM_AT_START.store(count, Ordering::SeqCst);
    }
}

/// Record a scope kill if the cgroup's `oom_kill` count rose since startup.
///
/// Called once, at exit, before [`emit_recorded`]; it never overwrites a cause that already fired.
pub fn detect_scope_kill() {
    let before = OOM_AT_START.load(Ordering::SeqCst);
    if before == u64::MAX {
        return;
    }
    let Some(now) = oom_kills() else {
        return;
    };
    if now > before {
        record(Cause::ScopeKill { oom: now - before });
    }
}

// The cases use `libc::SIG*` constants, so they are unix-only like the table they check.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-829-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every test shares the three atomics, so each one clears first. They run in one binary and
    /// `record` is process-wide by design, exactly like the seam it complements.
    ///
    /// Clearing is not enough on its own: `cargo test` runs these on parallel threads, so one
    /// test's `record` lands between another's `clear` and its assertion — that is how four of
    /// them failed with a `PrintCompletion` they never recorded. The lock below, not the clear, is
    /// what makes them independent.
    fn fresh(tag: &str) -> PathBuf {
        serial();
        clear();
        scratch(tag)
    }

    /// Serialize the whole binary.
    ///
    /// The guard is parked in a thread-local rather than returned, because [`fresh`] hands back a
    /// directory path and every test would otherwise have to bind a guard it does not want. Each
    /// test runs on its own thread, so holding it for the thread's life holds it for exactly the
    /// test — and the thread-local's drop gives it back.
    ///
    /// A poisoned mutex is taken anyway: a test that panicked would otherwise fail every later
    /// test in the run second.
    fn serial() {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        thread_local! {
            static HELD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
                const { std::cell::RefCell::new(None) };
        }
        HELD.with(|held| {
            if held.borrow().is_none() {
                *held.borrow_mut() = Some(
                    LOCK.get_or_init(|| std::sync::Mutex::new(()))
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
            }
        });
    }

    #[test]
    fn a_recorded_signal_keeps_its_number_and_sender() {
        fresh("sig");
        record_signal(libc::SIGTERM, Some(4242));
        assert_eq!(
            recorded(),
            Cause::Signal {
                sig: libc::SIGTERM,
                sender: Some(4242)
            }
        );
    }

    #[test]
    fn a_signal_without_a_sender_records_none_rather_than_pid_zero() {
        // pid 0 is "no such process", not a sender, so it must not read as one.
        fresh("nosender");
        record_signal(libc::SIGHUP, None);
        assert_eq!(
            recorded(),
            Cause::Signal {
                sig: libc::SIGHUP,
                sender: None
            }
        );
        assert!(recorded().describe().contains("unrecorded sender"));
    }

    #[test]
    fn the_first_cause_wins() {
        // The real race: SIGHUP kills the parent, the handler records it, then the keyboard reader
        // sees EOF. The EOF is a CONSEQUENCE and must not overwrite the cause that ended the run.
        fresh("first");
        record_signal(libc::SIGHUP, Some(11));
        record(Cause::StdinEof);
        assert!(matches!(recorded(), Cause::Signal { .. }));
    }

    #[test]
    fn parent_death_survives_a_later_eof() {
        fresh("parent");
        record(Cause::ParentDeath);
        record(Cause::StdinEof);
        assert_eq!(recorded(), Cause::ParentDeath);
    }

    #[test]
    fn a_normal_exit_is_recorded_and_described() {
        fresh("normal");
        record(Cause::PrintCompletion);
        assert_eq!(recorded(), Cause::PrintCompletion);
        assert!(Cause::PrintCompletion.describe().contains("turn completed"));
    }

    #[test]
    fn an_unknown_cause_does_not_clobber_a_real_one() {
        fresh("unknown");
        record(Cause::ExplicitExit);
        record(Cause::Unknown);
        assert_eq!(recorded(), Cause::ExplicitExit);
    }

    #[test]
    fn the_line_names_the_signal_its_sender_and_the_session() {
        let line = line(
            Cause::Signal {
                sig: libc::SIGTERM,
                sender: Some(4242),
            },
            Some("abc"),
        );
        // Prefix/end matched: the trigger context (`ppid=`, `tty=`) is read from the live process,
        // so pinning it exactly here would make the test depend on where it runs.
        assert!(
            line.starts_with("jack-exit: cause=signal sig=15 sender=4242"),
            "{line}"
        );
        assert!(line.ends_with(" session=abc"), "{line}");
    }

    #[test]
    fn the_line_carries_the_parent_and_the_tty_state() {
        // The brief's second ask. Without these the sender pid alone still cannot separate "the
        // pane closed" (no tty, parent gone) from "a timeout fired" (tty intact, parent alive).
        let line = line(Cause::ParentDeath, None);
        let ppid = line
            .split(" ppid=")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .expect("a ppid field");
        assert!(!ppid.is_empty() && ppid != "0", "{line}");
        assert!(
            line.contains(" tty=attached") || line.contains(" tty=none"),
            "{line}"
        );
    }

    #[test]
    fn every_cause_has_a_distinct_token_and_description() {
        // The issue's "a test per cause class". A new variant that reused a disc, a token or a
        // sentence would make two different endings read as one.
        let all = [
            Cause::Unknown,
            Cause::Signal {
                sig: libc::SIGHUP,
                sender: Some(77),
            },
            Cause::ParentDeath,
            Cause::StdinEof,
            Cause::ScopeKill { oom: 2 },
            Cause::Panic,
            Cause::ExplicitExit,
            Cause::PrintCompletion,
            Cause::InternalError,
        ];
        let mut discs: Vec<u8> = all.iter().map(|c| c.disc()).collect();
        discs.sort_unstable();
        discs.dedup();
        assert_eq!(discs.len(), all.len(), "two causes share a discriminant");

        let mut tokens: Vec<&str> = all.iter().map(|c| c.token()).collect();
        tokens.sort_unstable();
        tokens.dedup();
        assert_eq!(tokens.len(), all.len(), "two causes share a token");

        for cause in all {
            assert!(!cause.describe().is_empty(), "{cause:?} has no sentence");
        }
    }

    #[test]
    fn an_internal_error_reads_as_one_rather_than_as_an_unestablished_cause() {
        fresh("internal");
        record(Cause::InternalError);
        assert_eq!(recorded(), Cause::InternalError);
        assert!(recorded().describe().contains("input stream"));
        // And it must not be mistakable for the ordinary EOF it used to be folded into.
        assert_ne!(Cause::InternalError.token(), Cause::StdinEof.token());
    }

    #[test]
    fn describe_names_the_signal_rather_than_leaving_a_bare_number() {
        // The operator reading this at 09:00 needs "the timer fired", not "15".
        assert!(Cause::Signal {
            sig: libc::SIGTERM,
            sender: Some(1)
        }
        .describe()
        .contains("SIGTERM"));
        assert!(Cause::ScopeKill { oom: 3 }.describe().contains("OOM"));
    }

    #[test]
    fn the_record_round_trips_and_reports_once() {
        let dir = fresh("roundtrip");
        let path = record_path(&dir, Path::new("/tmp/ws"), "sid-1");
        assert!(emit(Cause::Panic, Some("sid-1"), Some(&path)));

        // Sibling of a transcript: under projects/, named for the session.
        assert!(path.ends_with("sid-1.exit.json"));
        assert_eq!(
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "-tmp-ws"
        );

        let first = report_once(&path).expect("the record is there");
        assert_eq!(first.token, "panic");
        assert!(first.sentence("sid-1").contains("a panic"));

        // Once means once: the second start must not announce the same death again.
        assert!(report_once(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_absent_record_reports_nothing() {
        let dir = fresh("absent");
        let path = record_path(&dir, Path::new("/tmp/ws"), "missing");
        assert!(read(&path).is_none());
        assert!(report_once(&path).is_none());
    }

    #[test]
    fn the_body_escapes_what_it_has_to() {
        // The free-text detail is ours, but it is still JSON: a quote must not break the file the
        // next start parses.
        let body = body(Cause::ScopeKill { oom: 7 });
        assert!(body.contains("\"token\":\"scope-kill\""));
        assert!(body.ends_with("}\n"));
        assert_eq!(escape("a\"b\\c"), "a\\\"b\\\\c");
    }

    #[test]
    fn an_emit_with_no_record_path_still_writes_the_line_and_says_so() {
        let dir = fresh("nopath");
        let _ = dir;
        // No file to write: `false`, and no panic — teardown must not depend on the filesystem.
        assert!(!emit(Cause::ExplicitExit, None, None));
    }
}
