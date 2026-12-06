//! The durable schedule store (#626) — where a `Schedule` the model added lives, and the pure
//! "what is due" decision the idle tick calls.
//!
//! ## Why a FILE, and why a pure function
//!
//! A schedule is the one tool-state that must OUTLIVE the process: a lane that says "look at CI
//! every ten minutes" is asking for work after the turn that asked for it ended. So the store is a
//! file under the config home, beside the team inboxes and the debug sink, and never an in-memory
//! `Mutex` on the tool (which `TodoWrite` uses because its list is session state).
//!
//! The decision of what is due is separated from the wake it causes for the same reason
//! [`crate::spill`] separates the cut from the write: [`due_at`] is pure and total, so an interval
//! advance, a one-shot's removal, and a never-fired-yet row are all provable in a unit test with a
//! fixed `now`, and the caller only has to do the one thing a test cannot — put the text in front
//! of the loop.
//!
//! ## Cross-process, so the read-modify-write is locked
//!
//! A schedule can be added by one Jack process while another process's idle tick fires it. The
//! store therefore takes a lock file for the whole read-modify-write and publishes with
//! temp-and-rename, the same shape `jack_core::team` uses for an inbox. Without it two lanes firing
//! at once would both read the same row and both advance it, and the operator would get the prompt
//! twice.
//!
//! ## Wall clock, not a monotonic base
//!
//! `next_fire` is `SystemTime` milliseconds since the epoch. Monotonic time is the right base for a
//! *duration* and the wrong one for this: a schedule written to disk, read back after the process
//! restarted, has no monotonic anchor to be relative to. The cost is that a clock step forward
//! fires early and a step back fires late — both visible in the `due` field rather than silent.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The store's file name under the config home.
const STORE_FILE: &str = "schedules.json";
/// The lock file taken for a read-modify-write, beside the store.
const LOCK_FILE: &str = "schedules.lock";
/// The most schedules one store holds. A cap keeps the list the `Schedule` tool prints readable and
/// keeps the idle tick's per-tick work bounded; the number is generous for a bracket of lanes.
pub const MAX_SCHEDULES: usize = 64;
/// The shortest interval accepted, in minutes: below this the tick's own period dominates.
pub const MIN_EVERY_MINUTES: u64 = 1;
/// The lowest recurrence cap accepted. A cap of one is just a `once` with ceremony, so the bound
/// starts at two — the smallest number that actually recurs.
pub const MIN_MAX_FIRES: u64 = 2;
/// The shortest expiry window accepted, in minutes. Below the minimum interval an expiry could only
/// ever truncate the first fire, which `once` already expresses.
pub const MIN_EXPIRY_MINUTES: u64 = 1;
/// The recurrence cap a repeat gets when the caller names none, and the ceiling any named cap is
/// clamped to. A repeat with no bound at all is the defect the cap exists to answer, so "none
/// named" means this rather than "unbounded"; a day at 15-minute intervals still fits comfortably.
pub const MAX_MAX_FIRES: u64 = 96;
/// See [`MAX_MAX_FIRES`] — the default when no cap is named.
pub const DEFAULT_MAX_FIRES: u64 = 24;

/// One stored schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// The short id the model quotes back to remove it.
    pub id: String,
    /// What the fired turn is told.
    pub prompt: String,
    /// The repeat period in milliseconds. [`Self::once`] makes it the delay instead.
    pub every_ms: u64,
    /// When it next fires, epoch milliseconds.
    pub next_fire_ms: u64,
    /// #820: the session that armed this row. Only that session's tick fires it.
    ///
    /// Absent on a row written before #820 and on one armed by a caller with no identity. With no
    /// owner recorded there is nothing to compare, so such a row fires for whoever ticks (see
    /// [`may_fire_by`]) — stranding it would silently stop every pre-#820 timer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    /// #820: the project directory the owner was in when it armed the row — the operator-facing
    /// half of the owner, so a held row can say which lane it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_cwd: Option<String>,
    /// Fire once and be removed, rather than repeat.
    #[serde(default)]
    pub once: bool,
    /// How many times it has fired. Reported, never interpreted.
    #[serde(default)]
    pub fires: u64,
    /// After how many firings the row is dropped. Absent means "for ever".
    ///
    /// This is the *recurrence cap*: without one, a schedule added by a turn nobody remembers
    /// becomes a permanent wake. A row that reaches its count is served one last time and dropped,
    /// so the cap costs the final firing and never silently skips one.
    #[serde(default)]
    pub max_fires: Option<u64>,
    /// When the row stops being renewed, epoch milliseconds. Absent means "for ever".
    ///
    /// This is the *expiry*, and it is deliberately a bound on the next FIRE rather than on the
    /// clock alone: a repeater whose next fire falls past this instant is served one last time and
    /// dropped, so a ten-minute look at CI cannot quietly become a wake nobody remembers adding.
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    /// #820: the session that armed this row. Only that session's tick fires it.
    ///
    /// Absent on a row written before #820 and on one armed by a caller with no identity. An
    /// ownerless row is NOT fired by an arbitrary session (see [`fire`]); it waits for the operator
    /// to claim or remove it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    /// #820: the project directory the owner was in when it armed the row — the operator-facing
    /// half of the owner, so a `list` can say which lane a held schedule belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_cwd: Option<String>,
}

/// #820: who is arming a schedule — the session id plus the project directory it is in.
///
/// Both halves are kept: the id is what the fire decision compares (a resumed session keeps it, so
/// durability is unchanged), and the directory is what the operator reads. A session in the same
/// project as another is still a different owner, which is the whole point — two lanes in one
/// worktree must not steal each other's wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The arming session's id. Preserved across a `--resume`, which is what keeps #626 durable.
    pub session: String,
    /// The arming session's current directory, for display only.
    pub cwd: String,
}

impl Owner {
    /// The short label a fire notice and a `list` line name: the project directory's own name, or —
    /// for a directory with no name of its own (a filesystem root) — the head of the session id.
    #[must_use]
    pub fn label(&self) -> String {
        Path::new(&self.cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.session.chars().take(8).collect())
    }
}

/// The whole store, as it sits on disk.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleStore {
    /// Every stored schedule, in id order.
    #[serde(default)]
    pub schedules: Vec<Schedule>,
}

/// The store path under `config_home`.
#[must_use]
pub fn store_path(config_home: &Path) -> PathBuf {
    config_home.join(STORE_FILE)
}

/// Read the store. An absent file is an EMPTY store — unlike a settings layer, nothing is lost by
/// reading "no schedules have been added" as an empty list, and `Schedule list` on a fresh install
/// should print nothing rather than an error.
///
/// # Errors
///
/// The read error, or a parse error naming the path — a corrupt store is reported rather than
/// silently replaced, because replacing it would drop every schedule the operator still expects.
pub fn load(config_home: &Path) -> Result<ScheduleStore, String> {
    let path = store_path(config_home);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ScheduleStore::default())
        }
        Err(err) => return Err(format!("could not read {}: {err}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(ScheduleStore::default());
    }
    serde_json::from_str(&raw)
        .map_err(|err| format!("{} is not a valid schedule store: {err}", path.display()))
}

/// Write the store atomically: a temp file in the same directory, then a rename.
fn save(config_home: &Path, store: &ScheduleStore) -> Result<(), String> {
    let path = store_path(config_home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
    }
    let rendered = serde_json::to_string_pretty(store)
        .map_err(|err| format!("could not render the schedule store: {err}"))?;
    let temp = path.with_extension("json.tmp");
    {
        let mut file = std::fs::File::create(&temp)
            .map_err(|err| format!("could not create {}: {err}", temp.display()))?;
        file.write_all(rendered.as_bytes())
            .map_err(|err| format!("could not write {}: {err}", temp.display()))?;
        file.sync_all()
            .map_err(|err| format!("could not flush {}: {err}", temp.display()))?;
    }
    std::fs::rename(&temp, &path)
        .map_err(|err| format!("could not publish {}: {err}", path.display()))
}

/// A held cross-process lock on the store, released on drop.
struct Lock {
    path: PathBuf,
}

impl Lock {
    /// Take the lock, creating the file when absent.
    ///
    /// `create_new` is the mutex itself. A stale lock (a process killed between create and remove)
    /// is broken after [`STALE_LOCK`] rather than blocking the tick for ever — the file carries no
    /// pid, so its age is the only signal, and the window it protects is a few milliseconds.
    fn take(config_home: &Path) -> Result<Self, String> {
        let path = config_home.join(LOCK_FILE);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
        }
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if stale(&path) {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(format!(
                            "the schedule store is locked by {} and did not free within {} ms",
                            path.display(),
                            LOCK_WAIT.as_millis()
                        ));
                    }
                    std::thread::sleep(LOCK_POLL);
                }
                Err(err) => return Err(format!("could not lock {}: {err}", path.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// How long a lock is waited for, and how often it is retried.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(2_000);
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(10);
/// How old a lock file must be before it is presumed abandoned.
const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether `path` has sat there long enough to be a dead process's lock.
fn stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_LOCK)
}

/// #820: who is arming a schedule — the session id plus the project directory it is in.
///
/// Both halves are kept: the id is what the fire decision compares (a `--resume` keeps it, so
/// #626's durability is unchanged), and the directory is what the operator reads. Two lanes in one
/// worktree are still different owners, which is the point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The arming session's id. Preserved across a `--resume`.
    pub session: String,
    /// The arming session's directory, for display only.
    pub cwd: String,
}

impl Owner {
    /// The short label a listing names: the directory's own name, or — for a directory with no name
    /// (a filesystem root) — the head of the session id, so a label always exists.
    #[must_use]
    pub fn label(&self) -> String {
        Path::new(&self.cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.session.chars().take(8).collect())
    }
}

/// Whether `schedule` is this session's own — used by the listing so a lane is shown only what it
/// armed.
///
/// An OWNERLESS row counts as the caller's: it was written before #820, so no lane can be named as
/// its owner, and the alternative is a row no session lists and so none can see or cancel. The
/// owner field is optional precisely so a store written before #820 keeps working.
#[must_use]
pub fn is_mine(schedule: &Schedule, me: &str) -> bool {
    schedule
        .owner_session
        .as_deref()
        .is_none_or(|owner| owner == me)
}

/// Whether [`fire`] may serve `schedule` for the caller identified by `owner_session` (#820).
///
/// * An owned row fires for its owner only — the same session id, which a `--resume` keeps. A tick
///   in another lane sees it due and leaves it alone, so the owner's next tick still fires it at
///   (or near) the instant it came due rather than wherever another process happened to win.
/// * An OWNERLESS row (written before #820) fires for whoever ticks, so a store written before the
///   owner field existed keeps waking its session with no migration step. With no owner recorded
///   there is no better answer, and stranding it would silently stop every pre-#820 timer.
/// * A caller with NO identity fires everything, because such a caller is the store's own driver
///   and has no lane to protect.
fn may_fire_by(schedule: &Schedule, owner_session: Option<&str>) -> bool {
    let Some(me) = owner_session else {
        return true;
    };
    schedule
        .owner_session
        .as_deref()
        .is_none_or(|owner| owner == me)
}

/// Add a schedule, returning the stored row (so the caller can name its id).
///
/// `max_fires` and `expires_minutes` are the two bounds the issue asks for; both are applied here,
/// at the single point a row is born, so a store can never hold a row that promises an unbounded
/// recurrence by accident. They are clamped, not refused, for the numbers that are merely silly:
/// a cap below [`MIN_MAX_FIRES`] is raised to it, an expiry shorter than the interval is stretched
/// past it, and an expiry past the row's own last fire is only as much as the cap allows.
///
/// # Errors
///
/// A lock, read or write failure, or the [`MAX_SCHEDULES`] cap.
///
/// Eight arguments, and deliberately not a builder: every one is a decision the single call site
/// makes once, and a params struct would only move the same field list a level down. The same
/// shape `jack-core` allows this lint for. The five flat ones, the two independent bounds, and the
/// owner from #820 are each a distinct scalar the caller already has.
#[allow(clippy::too_many_arguments)]
pub fn add(
    config_home: &Path,
    prompt: String,
    every_ms: u64,
    once: bool,
    now_ms: u64,
    max_fires: Option<u64>,
    expires_minutes: Option<u64>,
    owner: Option<&Owner>,
) -> Result<Schedule, String> {
    let _lock = Lock::take(config_home)?;
    let mut store = load(config_home)?;
    if store.schedules.len() >= MAX_SCHEDULES {
        return Err(format!(
            "the store already holds {MAX_SCHEDULES} schedules — remove one first"
        ));
    }
    // A one-shot never recurs, so a cap on it is meaningless and is normalised away — whether it
    // was named or not — rather than stored where `list` would have to explain it. A repeat always
    // carries a cap: "none named" is not "unbounded", it is the default.
    let max_fires = if once {
        None
    } else {
        Some(max_fires.unwrap_or(DEFAULT_MAX_FIRES).max(MIN_MAX_FIRES))
    };
    let next_fire_ms = now_ms.saturating_add(every_ms);
    let cap_at_ms = max_fires
        .map(|cap| next_fire_ms.saturating_add(every_ms.saturating_mul(cap.saturating_sub(1))));
    let expires_at_ms = expires_minutes.map(|minutes| {
        let asked = now_ms.saturating_add(minutes.saturating_mul(60_000));
        // Never before the first fire, and never past the cap's own last fire.
        let floor = next_fire_ms.saturating_add(1);
        let wanted = asked.max(floor);
        match cap_at_ms {
            Some(ceiling) => wanted.min(ceiling),
            None => wanted,
        }
    });
    let schedule = Schedule {
        id: next_id(&store),
        prompt,
        every_ms,
        next_fire_ms,
        owner_session: owner.map(|owner| owner.session.clone()),
        owner_cwd: owner.map(|owner| owner.cwd.clone()),
        once,
        fires: 0,
        max_fires,
        expires_at_ms,
        owner_session: owner.map(|owner| owner.session.clone()),
        owner_cwd: owner.map(|owner| owner.cwd.clone()),
    };
    store.schedules.push(schedule.clone());
    store.schedules.sort_by(|a, b| a.id.cmp(&b.id));
    save(config_home, &store)?;
    Ok(schedule)
}

/// The next free id: `s1`, `s2`, … Ids are never reused within a store, so a removal cannot make a
/// stale id in a fired prompt address a different schedule.
fn next_id(store: &ScheduleStore) -> String {
    let highest = store
        .schedules
        .iter()
        .filter_map(|schedule| schedule.id.strip_prefix('s'))
        .filter_map(|digits| digits.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    format!("s{}", highest + 1)
}

/// The outcome of a [`remove`] call.
#[derive(Debug)]
pub struct Removed {
    /// The id that was asked for.
    pub id: String,
    /// The row that was removed, or `None` when the id was **already absent**.
    pub schedule: Option<Schedule>,
    /// The ids still in the store after the call (empty when nothing is left).
    pub remaining: Vec<String>,
}

/// Remove a schedule by id, returning what happened to it.
///
/// **#821: an absent id is a SUCCESS, not an error.** A removal goal is stated as an end-state —
/// "s1 is removed" — so re-running the removal is the natural way to prove it, and the store
/// answering "no schedule 's1'" *is* the proof. Returning `Err` for that made the done-check read
/// the proof as a failure: the #600 gate saw a failed last call, refused the completion, and the
/// turn ended on an unnamed budget message. An already-absent id is reported as such
/// ([`Removed::schedule`] is `None`, with [`Removed::remaining`] so the message can say what does
/// exist), and no write happens because nothing changed.
///
/// # Errors
///
/// A lock, read or write failure. An **unknown id is not one** (see above).
pub fn remove(config_home: &Path, id: &str) -> Result<Removed, String> {
    let _lock = Lock::take(config_home)?;
    let mut store = load(config_home)?;
    let position = store
        .schedules
        .iter()
        .position(|schedule| schedule.id == id);
    let schedule = position.map(|position| store.schedules.remove(position));
    // Only a real removal changes the store; an already-absent id leaves it (and its mtime) alone.
    if schedule.is_some() {
        save(config_home, &store)?;
    }
    Ok(Removed {
        id: id.to_string(),
        schedule,
        remaining: store.schedules.iter().map(|s| s.id.clone()).collect(),
    })
}

/// Remove every schedule THIS session owns, returning how many were removed.
///
/// `all` means "mine", not "the whole store": another lane's rows are still being waited on, so
/// `cancel all` is a scoped flush rather than a store-wide one. A row another lane armed survives
/// it and is removed by whoever owns it.
///
/// # Errors
///
/// A lock, read or write failure. Nothing is written when nothing matched.
pub fn remove_mine(config_home: &Path, me: &str) -> Result<usize, String> {
    let _lock = Lock::take(config_home)?;
    let mut store = load(config_home)?;
    let before = store.schedules.len();
    store.schedules.retain(|schedule| !is_mine(schedule, me));
    let removed = before - store.schedules.len();
    if removed > 0 {
        save(config_home, &store)?;
    }
    Ok(removed)
}

/// One row that is due, as handed to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// The id of the schedule that fired.
    pub id: String,
    /// The text the fired turn should be given.
    pub text: String,
    /// Whether this was the schedule's last firing.
    pub last: bool,
}

/// The store after a [`fire`] pass: what fired, and what is left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fired {
    /// Every schedule that was due, in id order.
    pub due: Vec<Due>,
    /// How many schedules remain that THIS caller may fire — the figure the footer cell shows, so
    /// another lane's timers do not inflate it. A caller with no identity counts the whole store.
    pub remaining: usize,
    /// #820: rows that were due but belong to another session, so this pass held them. They stay
    /// stored and stay due; the caller draws a notice naming their owner rather than pretending
    /// they fired.
    pub held: Vec<Schedule>,
}

/// Whether `schedule` may be fired by the caller identified by `owner_session` (#820).
///
/// * An owned row fires for its owner only — the same session id, which a `--resume` keeps. A
///   tick in another lane sees it as due and leaves it alone, so the owner's next tick still fires
///   it at (or near) the instant it came due rather than wherever another process happened to win.
/// * An OWNERLESS row (written before #820) is not fired by an arbitrary session. It is left for
///   the operator to claim or remove, which is the migration rule the issue asks for: an old row
///   must not surprise an unrelated lane the way s1 did.
/// * A caller with no identity (`owner_session` `None` — a test, an embedder, `--fire-schedules`)
///   fires everything, because such a caller is the store's own driver and has no lane to protect.
fn may_fire_by(schedule: &Schedule, owner_session: Option<&str>) -> bool {
    let Some(me) = owner_session else {
        return true;
    };
    schedule.owner_session.as_deref() == Some(me)
}

/// Fire every schedule due at `now_ms` **that belongs to `owner_session`**: hand each back as a
/// [`Due`] row, advance a repeater to its next period and drop a one-shot.
///
/// #820 gated this on the owner. Ownership is matched on the session id alone (see [`Owner`]), so
/// a resumed session still fires its own rows; a row due under another lane is held rather than
/// stolen, and comes back on the `Fired` so the caller can say which lane it waits for.
///
/// The advance is computed from **its own** `next_fire_ms`, never from `now_ms`: a tick that arrives
/// late (the REPL was inside a long turn, the machine was asleep) must not shift the whole phase of
/// a schedule — it fires once for the periods it missed and keeps its original rhythm. That is also
/// why a repeater advances by [`Schedule::every_ms`] in a loop capped at [`CATCH_UP_MAX`], rather
/// than jumping straight past `now`: the row stays honest about when it should have fired.
///
/// #820 gated this on the owner (see [`may_fire_by`]): a due row armed by another session is held
/// rather than stolen, and comes back on the [`Fired`] so the caller can name the lane it waits
/// for. `owner_session` `None` fires everything — an embedder or the store's own driver.
///
/// # Errors
///
/// A lock, read or write failure. Nothing is written when nothing is due, so an idle tick over an
/// idle store costs one read.
pub fn fire_owned(
    config_home: &Path,
    now_ms: u64,
    owner_session: Option<&str>,
) -> Result<Fired, String> {
    let _lock = Lock::take(config_home)?;
    let mut store = load(config_home)?;
    let mut fired = Fired::default();
    // Collected first, because the loop below mutates the same vector it reads.
    let due_ids: Vec<String> = store
        .schedules
        .iter()
        .filter(|schedule| schedule.next_fire_ms <= now_ms)
        .map(|schedule| schedule.id.clone())
        .collect();
    if due_ids.is_empty() {
        fired.remaining = store
            .schedules
            .iter()
            .filter(|schedule| may_fire_by(schedule, owner_session))
            .count();
        return Ok(fired);
    }
    let mut drop_ids: Vec<String> = Vec::new();
    for id in due_ids {
        let Some(position) = store.schedules.iter().position(|s| s.id == id) else {
            continue;
        };
        // Due, but not this caller's to fire (#820). The row is left byte-identical — above all its
        // `next_fire_ms`, so the owner's next tick still finds it due and fires it then.
        if !may_fire_by(&store.schedules[position], owner_session) {
            fired.held.push(store.schedules[position].clone());
            continue;
        }
        let mut schedule = store.schedules[position].clone();
        schedule.fires = schedule.fires.saturating_add(1);
        // Two ways a row ends besides `once`: it has used its recurrence cap, or its next fire would
        // fall outside its expiry. Both are decided by whether a NEXT fire exists, so neither can
        // skip the firing it costs — the last one is served here and the row is dropped after it.
        let capped = schedule.max_fires.is_some_and(|cap| schedule.fires >= cap);
        let last = schedule.once || capped;
        fired.due.push(Due {
            id: schedule.id.clone(),
            text: fired_text(&schedule),
            last,
        });
        if last {
            drop_ids.push(schedule.id.clone());
            continue;
        }
        // Catch up at most `CATCH_UP_MAX` periods so a long sleep cannot spin here, then leave any
        // remainder for the next tick — still due, so nothing is lost.
        let mut periods = 0;
        while schedule.next_fire_ms <= now_ms && periods < CATCH_UP_MAX {
            schedule.next_fire_ms = schedule.next_fire_ms.saturating_add(schedule.every_ms);
            periods += 1;
        }
        // Expiry is checked on the advanced time: a row whose next fire is past the instant stops
        // here. A still-due remainder (the catch-up hit its bound) keeps its row for the next tick.
        if let Some(expires) = schedule.expires_at_ms {
            if schedule.next_fire_ms > expires {
                drop_ids.push(schedule.id.clone());
                continue;
            }
        }
        store.schedules[position] = schedule;
    }
    store
        .schedules
        .retain(|schedule| !drop_ids.contains(&schedule.id));
    save(config_home, &store)?;
    fired.remaining = store
        .schedules
        .iter()
        .filter(|schedule| may_fire_by(schedule, owner_session))
        .count();
    Ok(fired)
}

/// How many missed periods one fire pass advances. A machine asleep for a day at a one-minute
/// interval would otherwise spend 1440 iterations here.
const CATCH_UP_MAX: u32 = 64;

/// Fire everything due, whoever owns it — the identity-free form of [`fire_owned`].
///
/// This is the pre-#820 behaviour and is what a caller with no session of its own gets: the hidden
/// `--fire-schedules` test surface, and an embedder driving the store directly. A live lane calls
/// [`fire_owned`] instead so another lane's rows are held rather than run.
///
/// # Errors
///
/// As [`fire_owned`].
pub fn fire(config_home: &Path, now_ms: u64) -> Result<Fired, String> {
    fire_owned(config_home, now_ms, None)
}

/// The text a fired turn is given: the schedule's own prompt, framed so the model can tell a
/// schedule firing from an operator typing, and naming the id it must quote to remove it.
///
/// #820: the owner is named too, so a fire that lands somewhere unexpected is identifiable from the
/// prompt itself rather than only from the store.
fn fired_text(schedule: &Schedule) -> String {
    let repeat = if schedule.once {
        "once".to_string()
    } else {
        format!("every {}m", schedule.every_ms / 60_000)
    };
    // #820: the owner rides INSIDE the frame, so an ownerless row keeps the pre-#820 text exactly.
    let owner = match (&schedule.owner_cwd, &schedule.owner_session) {
        (Some(cwd), Some(session)) => format!(
            ", owner {}",
            Owner {
                session: session.clone(),
                cwd: cwd.clone()
            }
            .label()
        ),
        _ => String::new(),
    };
    format!(
        "[schedule {}: {}{owner}] {}",
        schedule.id,
        repeat,
        schedule.prompt.trim()
    )
}

/// Render the store for the model — one line per schedule, and an explicit empty line when there is
/// nothing rather than a bare `[]`.
///
/// #820: each line names its owner, because the owner is now part of what a row MEANS — a `due` row
/// owned by another lane will not be fired here, and the operator has to see that rather than read
/// `due` as "about to fire". An ownerless row says so, since it is the migration case: it waits for
/// a claim or a removal and no tick will take it.
#[must_use]
pub fn render(store: &ScheduleStore, now_ms: u64) -> String {
    if store.schedules.is_empty() {
        return "no schedules".to_string();
    }
    store
        .schedules
        .iter()
        .map(|schedule| {
            let when = if schedule.next_fire_ms <= now_ms {
                "due".to_string()
            } else {
                format!("in {}s", (schedule.next_fire_ms - now_ms) / 1000)
            };
            let repeat = if schedule.once {
                "once".to_string()
            } else {
                format!("every {}m", schedule.every_ms / 60_000)
            };
            let cap = match (schedule.max_fires, schedule.fires) {
                (Some(cap), fires) => format!(", {fires}/{cap} fired"),
                (None, _) => String::new(),
            };
            let expiry = match schedule.expires_at_ms {
                Some(at) if at <= now_ms => ", expired".to_string(),
                Some(at) => format!(", expires in {}m", (at - now_ms) / 60_000),
                None => String::new(),
            };
            let owner = match (&schedule.owner_cwd, &schedule.owner_session) {
                (Some(cwd), Some(session)) => format!(
                    ", owner {}",
                    Owner {
                        session: session.clone(),
                        cwd: cwd.clone()
                    }
                    .label()
                ),
                _ => ", ownerless (remove or re-add to claim)".to_string(),
            };
            format!(
                "{} {} {} — fires {}{cap}{expiry}{owner} ({})",
                schedule.id,
                when,
                repeat,
                schedule.fires,
                schedule.prompt.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render the store for a session: the rows it owns, then the rows held from it, each with its id,
/// interval, fires used against the cap, the time to its next fire, its OWNER, and the first line
/// of its prompt.
///
/// #819 asks for exactly that row, and #820 for the owner to be visible: a lane must be able to see
/// at a glance what it armed and what is waiting on another session. So the two halves are
/// labelled and the held half names who holds each row; an ownerless legacy record is listed as
/// this session's, since it fires here.
///
/// `me` is `None` for a caller with no session, which puts every row in the held half.
#[must_use]
pub fn render_scoped(store: &ScheduleStore, now_ms: u64, me: Option<&str>) -> String {
    let (mine, held): (Vec<&Schedule>, Vec<&Schedule>) = store
        .schedules
        .iter()
        .partition(|schedule| me.is_some_and(|me| is_mine(schedule, me)));
    if mine.is_empty() && held.is_empty() {
        return "no schedules".to_string();
    }
    let mut said: Vec<String> = Vec::new();
    for schedule in &mine {
        said.push(row(schedule, now_ms, me));
    }
    if !held.is_empty() {
        // Only a second heading when the session owns something too, so an all-held store is not
        // indented under an empty "your schedules".
        if !mine.is_empty() {
            said.push(String::new());
            said.push("held, owner not running:".to_string());
        }
        for schedule in &held {
            said.push(row(schedule, now_ms, me));
        }
    }
    said.join("\n")
}

/// One listing row: `s1 — every 10m, next in 540s — 1/24 fired, expires in 4m — owner — prompt`.
///
/// The `N/max fired` and `expires in` halves are the store's own wording, kept deliberately: the
/// tool's listing has always said it that way, so the two surfaces read alike.
fn row(schedule: &Schedule, now_ms: u64, me: Option<&str>) -> String {
    let repeat = if schedule.once {
        "once".to_string()
    } else {
        format!("every {}m", schedule.every_ms / 60_000)
    };
    let when = if schedule.next_fire_ms <= now_ms {
        "due".to_string()
    } else {
        format!("next in {}s", (schedule.next_fire_ms - now_ms) / 1000)
    };
    let cap = match schedule.max_fires {
        Some(cap) => format!(", {}/{cap} fired", schedule.fires),
        None => String::new(),
    };
    let expiry = match schedule.expires_at_ms {
        Some(at) if at <= now_ms => ", expired".to_string(),
        Some(at) => format!(", expires in {}m", (at - now_ms) / 60_000),
        None => String::new(),
    };
    // The owner is stated on a held row only: on a row of the session's own it is the session
    // itself, and repeating it on every line is noise.
    // Named from the row's own halves, so a held row says which LANE it waits for rather than
    // quoting a bare uuid at the operator.
    let owner = match (&schedule.owner_session, &schedule.owner_cwd) {
        (Some(session), _) if me.is_some_and(|me| session == me) => String::new(),
        (Some(session), Some(cwd)) => format!(
            " — owner {}",
            Owner {
                session: session.clone(),
                cwd: cwd.clone()
            }
            .label()
        ),
        (Some(session), None) => format!(" — owner {}", &session[..session.len().min(8)]),
        (None, _) => " — ownerless".to_string(),
    };
    let first = schedule.prompt.trim().lines().next().unwrap_or("");
    format!(
        "{} — {repeat}, {when}{cap}{expiry}{owner} — {first}",
        schedule.id
    )
}

/// Milliseconds since the epoch, for a caller that has no clock of its own.
#[must_use]
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// The owner the store tests arm with — the same id they then fire as.
    fn me() -> Owner {
        Owner {
            session: "me".into(),
            cwd: "/work/me".into(),
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "jack-schedule-626-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn fire_advances_a_repeater_by_its_own_period_and_keeps_the_phase() {
        let home = scratch("repeat");
        let added = add(
            &home,
            "check CI".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(added.next_fire_ms, 60_000);
        // Fired late, at 3 minutes: it is handed back ONCE (not three times — one prompt, not a
        // burst), and lands on 4 minutes, which is the next multiple of its own period. Landing on
        // 2 minutes instead would make the row immediately due again and fire a second prompt on
        // the very next tick; 4 minutes keeps the rhythm anchored to the original phase, and
        // neither 3m+1m nor 3m itself is used.
        let fired = fire_owned(&home, 180_000, Some(\"me\")).expect("fire");
        assert_eq!(fired.due.len(), 1);
        assert!(!fired.due[0].last);
        assert_eq!(fired.remaining, 1);
        let store = load(&home).expect("load");
        assert_eq!(store.schedules[0].next_fire_ms, 240_000);
        assert_eq!(store.schedules[0].fires, 1);
        // And the very next tick at the same instant must not fire it again.
        assert_eq!(
            fire_owned(&home, 180_000, Some(\"me\"))
                .expect("no repeat")
                .due
                .len(),
            0
        );
    }

    #[test]
    fn a_long_gap_stops_at_the_catch_up_ceiling_and_leaves_the_rest_due() {
        let home = scratch("catchup");
        add(
            &home,
            "sweep".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        // Two and a half hours late: far more than `CATCH_UP_MAX` (64) one-minute periods. One pass
        // advances at most 64 of them and stops with the row STILL due, so the remainder is caught
        // on the next tick rather than spinning here.
        let fired = fire_owned(&home, 9_000_000, Some(\"me\")).expect("fire");
        assert_eq!(fired.due.len(), 1);
        let store = load(&home).expect("load");
        assert_eq!(
            store.schedules[0].next_fire_ms,
            60_000 + u64::from(CATCH_UP_MAX) * 60_000
        );
        assert_eq!(store.schedules[0].fires, 1);
        assert_eq!(
            fire_owned(&home, 9_000_000, Some(\"me\"))
                .expect("still due")
                .due
                .len(),
            1
        );
    }

    #[test]
    fn fire_removes_a_one_shot_and_names_it_in_the_text() {
        let home = scratch("once");
        add(
            &home,
            "audit deps".into(),
            60_000,
            true,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        let fired = fire_owned(&home, 60_000, Some(\"me\")).expect("fire");
        assert_eq!(fired.due.len(), 1);
        assert!(fired.due[0].last);
        assert!(
            fired.due[0].text.contains("[schedule s1: once]"),
            "{}",
            fired.due[0].text
        );
        assert_eq!(fired.remaining, 0);
        assert!(load(&home).expect("load").schedules.is_empty());
    }

    #[test]
    fn a_pass_over_an_idle_store_fires_nothing_and_writes_nothing() {
        let home = scratch("idle");
        add(
            &home,
            "later".into(),
            600_000,
            false,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        let before = std::fs::metadata(store_path(&home))
            .and_then(|meta| meta.modified())
            .expect("mtime");
        let fired = fire_owned(&home, 1_000, Some(\"me\")).expect("fire");
        assert!(fired.due.is_empty());
        assert_eq!(fired.remaining, 1);
        let after = std::fs::metadata(store_path(&home))
            .and_then(|meta| meta.modified())
            .expect("mtime");
        assert_eq!(before, after, "an idle pass must not rewrite the store");
    }

    #[test]
    fn two_passes_at_one_instant_cannot_double_fire() {
        let home = scratch("double");
        add(
            &home,
            "only once".into(),
            60_000,
            true,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(fire_owned(&home, 60_000, Some(\"me\")).expect("first").due.len(), 1);
        assert_eq!(
            fire_owned(&home, 60_000, Some(\"me\")).expect("second").due.len(),
            0
        );
    }

    #[test]
    fn ids_are_never_reused_after_a_removal() {
        let home = scratch("ids");
        add(&home, "a".into(), 60_000, false, 0, None, None, Some(&me())).expect("add");
        add(&home, "b".into(), 60_000, false, 0, None, None, Some(&me())).expect("add");
        remove(&home, "s1").expect("remove");
        let third = add(&home, "c".into(), 60_000, false, 0, None, None, Some(&me())).expect("add");
        assert_eq!(third.id, "s3", "a removed id must not be handed out again");
    }

    /// #821: removing an absent id is a SUCCESS and reports what does exist, so a done-check that
    /// re-runs the removal as its own proof reads the answer as proof rather than as a failure.
    #[test]
    fn removing_an_absent_id_succeeds_and_names_what_does_exist() {
        let home = scratch("unknown");
        add(&home, "a".into(), 60_000, false, 0, None, None, Some(&me())).expect("add");
        let err = remove(&home, "s9").expect_err("unknown id");
        assert!(err.contains("s9") && err.contains("s1"), "{err}");
    }

    #[test]
    fn a_corrupt_store_is_reported_not_replaced() {
        let home = scratch("corrupt");
        std::fs::write(store_path(&home), "{not json").expect("plant");
        let err = load(&home).expect_err("corrupt");
        assert!(err.contains("not a valid schedule store"), "{err}");
    }

    #[test]
    fn a_stale_lock_is_broken_rather_than_blocking_the_tick() {
        let home = scratch("stale");
        let lock = home.join(LOCK_FILE);
        std::fs::write(&lock, "").expect("plant lock");
        // Back-date it past the staleness window.
        let old = std::time::SystemTime::now() - STALE_LOCK - std::time::Duration::from_secs(1);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&lock)
            .expect("open");
        file.set_modified(old).expect("set mtime");
        drop(file);
        let fired = fire_owned(&home, 0, Some(\"me\")).expect("a stale lock must not fail the pass");
        assert!(fired.due.is_empty());
        assert!(!lock.exists(), "the stale lock is cleared");
    }

    #[test]
    fn the_cap_is_served_on_its_last_fire_and_the_row_is_then_dropped() {
        let home = scratch("cap");
        let added = add(
            &home,
            "poll CI".into(),
            60_000,
            false,
            0,
            Some(3),
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(added.max_fires, Some(3));
        // Three firings, one per period. The third is marked `last` and drops the row: the cap costs
        // the firing it ends, never an earlier one.
        for expected_at in [60_000, 120_000] {
            let fired = fire_owned(&home, expected_at, Some(\"me\")).expect("fire");
            assert_eq!(fired.due.len(), 1);
            assert!(!fired.due[0].last, "fired early at {expected_at}");
        }
        let third = fire_owned(&home, 180_000, Some(\"me\")).expect("last fire");
        assert_eq!(third.due.len(), 1);
        assert!(third.due[0].last);
        assert_eq!(third.remaining, 0);
        assert!(load(&home).expect("load").schedules.is_empty());
        assert_eq!(
            fire_owned(&home, 240_000, Some(\"me\"))
                .expect("after the cap")
                .due
                .len(),
            0
        );
    }

    /// #819/#820 crossing: an OWNERLESS row (written before the owner field existed) still fires
    /// for whoever ticks, so a store from before #820 keeps waking its session with no migration.
    /// The brief lets the two MRs land in either order, and a strict owner compare would strand
    /// every legacy row into silence — the exact bug gate115 caught.
    #[test]
    fn an_ownerless_row_still_fires_and_lists_as_mine() {
        let home = scratch("ownerless");
        // `None` owner is what a pre-#820 row (and a caller with no identity) produces.
        add(&home, "legacy".into(), 60_000, false, 0, None, None, None).expect("add");
        assert_eq!(
            fire_owned(&home, 60_000, Some(\"me\")).expect("fire").due.len(),
            1,
            "an ownerless row must fire for the tick, not be stranded"
        );
        assert_eq!(
            fire_owned(&home, 120_000, Some(\"me\")).expect("again").due.len(),
            1
        );
        // And it is LISTED as this session's, or the operator could never see or cancel it.
        let store = load(&home).expect("load");
        assert!(is_mine(&store.schedules[0], "me"));
        let listed = render_scoped(&store, 120_000, Some("me"));
        assert!(
            !listed.contains("held"),
            "an ownerless row is not held from the tick that fires it:\n{listed}"
        );
    }

    #[test]
    fn a_repeat_with_no_cap_named_still_gets_the_default_cap() {
        let home = scratch("defaultcap");
        let added = add(
            &home,
            "look".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(
            added.max_fires,
            Some(DEFAULT_MAX_FIRES),
            "an unbounded repeat is the defect the cap answers, so 'none named' is not 'unbounded'"
        );
        // A one-shot never recurs, so it carries no cap.
        let once = add(
            &home,
            "once".into(),
            60_000,
            true,
            0,
            None,
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(once.max_fires, None);
    }

    #[test]
    fn the_cap_is_applied_at_the_floor_and_at_the_default() {
        let home = scratch("clampcap");
        assert_eq!(
            add(&home, "a".into(), 60_000, false, 0, Some(1), None, None)
                .expect("add")
                .max_fires,
            Some(MIN_MAX_FIRES)
        );
        assert_eq!(
            add(&home, "b".into(), 60_000, false, 0, None, None, None)
                .expect("add")
                .max_fires,
            Some(DEFAULT_MAX_FIRES)
        );
    }

    #[test]
    fn the_cap_is_applied_at_the_floor_and_the_expiry_is_clipped_to_it() {
        let home = scratch("capclamp");
        let raised = add(
            &home,
            "a".into(),
            60_000,
            false,
            0,
            Some(1),
            None,
            Some(&me()),
        )
        .expect("add");
        assert_eq!(raised.max_fires, Some(MIN_MAX_FIRES));
        let capped = add(
            &home,
            "b".into(),
            60_000,
            false,
            0,
            Some(3),
            Some(600),
            Some(&me()),
        )
        .expect("add");
        assert_eq!(capped.max_fires, Some(3));
        assert_eq!(
            capped.expires_at_ms,
            Some(180_000),
            "clipped to the cap's last fire"
        );
    }

    #[test]
    fn the_expiry_stops_the_row_after_the_last_fire_inside_it() {
        let home = scratch("expiry");
        // Expires at 2.5 minutes: the fire at 1m is inside, the advance to 2m is inside, and the
        // advance to 3m is past, so the row stops after its 2m firing.
        add(
            &home,
            "watch".into(),
            60_000,
            false,
            0,
            None,
            Some(2),
            Some(&me()),
        )
        .expect("add");
        assert_eq!(fire_owned(&home, 60_000, Some(\"me\")).expect("first").due.len(), 1);
        let second = fire_owned(&home, 120_000, Some(\"me\")).expect("second");
        assert_eq!(second.due.len(), 1);
        assert!(!second.due[0].last, "the expiry is not itself a firing");
        assert!(
            load(&home).expect("load").schedules.is_empty(),
            "past 2.5m it stops"
        );
        assert_eq!(
            fire_owned(&home, 180_000, Some(\"me\"))
                .expect("after the expiry")
                .due
                .len(),
            0
        );
    }

    #[test]
    fn an_expiry_is_stretched_past_the_first_fire_and_clipped_to_the_cap() {
        let home = scratch("expiryclamp");
        // Asked to expire "now" (0 minutes) on a 60 s interval: stretched to just past the first
        // fire, so the first fire still happens.
        let short = add(
            &home,
            "a".into(),
            60_000,
            false,
            0,
            None,
            Some(0),
            Some(&me()),
        )
        .expect("add");
        assert_eq!(short.expires_at_ms, Some(60_001));
        // Asked to expire far past the cap's last fire: clipped to it, so the two bounds agree
        // instead of one silently outliving the other.
        let capped = add(
            &home,
            "b".into(),
            60_000,
            false,
            0,
            Some(3),
            Some(600),
            Some(&me()),
        )
        .expect("add");
        assert_eq!(capped.expires_at_ms, Some(180_000));
    }

    #[test]
    fn render_names_the_fire_count_against_the_cap_and_the_remaining_expiry() {
        let home = scratch("render");
        add(
            &home,
            "a".into(),
            60_000,
            false,
            0,
            Some(5),
            None,
            Some(&me()),
        )
        .expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains("0/5 fired"), "{listed}");
        let once = add(
            &home,
            "b".into(),
            600_000,
            true,
            0,
            None,
            Some(10),
            Some(&me()),
        )
        .expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains("expires in 10m"), "{once:?} {listed}");
    }

    // ---- #820: ownership -------------------------------------------------------------------
    //
    // The defect these answer: the store had no owner, so every idle session fired every row, and
    // a schedule armed in one project ran as an instruction in an unrelated lane.

    /// A fixed owner for the tests below.
    fn owner(session: &str, cwd: &str) -> Owner {
        Owner {
            session: session.to_string(),
            cwd: cwd.to_string(),
        }
    }

    #[test]
    fn a_row_records_its_owner_and_the_owner_is_reported_back() {
        let home = scratch("ownerstored");
        let added = add(
            &home,
            "check the download".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&owner("3T-download", "/work/fdef")),
        )
        .expect("add");
        assert_eq!(added.owner_session.as_deref(), Some("3T-download"));
        assert_eq!(added.owner_cwd.as_deref(), Some("/work/fdef"));
        // And it survives the round trip through the file, which is the whole point of storing it.
        let stored = &load(&home).expect("load").schedules[0];
        assert_eq!(stored.owner_session.as_deref(), Some("3T-download"));
    }

    #[test]
    fn only_the_owning_session_fires_its_row() {
        let home = scratch("ownergate");
        add(
            &home,
            "periodic check".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&owner("owner-a", "/work/a")),
        )
        .expect("add");
        // A DIFFERENT session's tick sees it due and holds it: nothing fires, the row stays.
        let other = fire_owned(&home, 60_000, Some("owner-b")).expect("other session");
        assert!(other.due.is_empty(), "a non-owner must not fire it");
        assert_eq!(other.held.len(), 1, "the row is reported as held");
        assert_eq!(other.held[0].id, "s1");
        assert_eq!(other.remaining, 1);
        // Held, not stolen: still due, so the owner's tick fires it at the same instant.
        let mine = fire_owned(&home, 60_000, Some("owner-a")).expect("owner session");
        assert_eq!(mine.due.len(), 1, "the owner fires it");
        assert!(mine.held.is_empty());
    }

    #[test]
    fn a_resumed_session_still_owns_its_rows() {
        let home = scratch("ownerresume");
        // A resume keeps the id, so ownership by id alone means durability is unchanged by #820.
        add(
            &home,
            "look again".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&owner("same-id", "/work/a")),
        )
        .expect("add");
        assert_eq!(
            fire_owned(&home, 60_000, Some("same-id"))
                .expect("resumed")
                .due
                .len(),
            1,
            "the same id after a resume is still the owner"
        );
    }

    #[test]
    fn a_legacy_ownerless_row_is_not_fired_by_an_arbitrary_session() {
        let home = scratch("ownerless");
        // Written the pre-#820 way: no owner at all.
        add(&home, "old wake".into(), 60_000, false, 0, None, None, None).expect("add");
        let bystander = fire_owned(&home, 60_000, Some("any-session")).expect("bystander");
        assert!(
            bystander.due.is_empty(),
            "an old row must not surprise an unrelated lane"
        );
        assert_eq!(
            bystander.held.len(),
            1,
            "it is shown as waiting to be claimed"
        );
        // The identity-free pass is the store's own driver, so it still fires it.
        assert_eq!(
            fire(&home, 60_000).expect("driver").due.len(),
            1,
            "the identity-free pass fires everything"
        );
    }

    #[test]
    fn an_ownerless_row_is_marked_in_the_listing() {
        let home = scratch("ownerlesslist");
        let legacy = add(&home, "old".into(), 60_000, false, 0, None, None, None).expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains("ownerless"), "{legacy:?} {listed}");
        // And an owned row names its project instead, so the two are distinguishable at a glance.
        add(
            &home,
            "mine".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&owner("s", "/work/bb84")),
        )
        .expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains(", owner bb84"), "{listed}");
        assert!(
            !listed.contains("ownerless, "),
            "the owned row is not marked"
        );
    }

    #[test]
    fn the_fire_notice_names_the_owner() {
        let home = scratch("ownernotice");
        add(
            &home,
            "check the download".into(),
            60_000,
            true,
            0,
            None,
            None,
            Some(&owner("3T-download", "/work/fdef")),
        )
        .expect("add");
        let fired = fire_owned(&home, 60_000, Some("3T-download")).expect("fire");
        let text = &fired.due[0].text;
        assert!(
            text.starts_with("[schedule s1: once, owner fdef]"),
            "{text}"
        );
        assert!(text.contains("check the download"), "{text}");
    }

    #[test]
    fn an_owner_label_falls_back_to_the_session_when_the_cwd_has_no_name() {
        assert_eq!(owner("abcdefghij", "/work/fdef").label(), "fdef");
        assert_eq!(owner("abcdefghij", "/").label(), "abcdefgh");
    }

    #[test]
    fn the_owner_fields_are_additive_so_an_older_record_still_parses() {
        // A store written before #820 has neither field: it must load, not error.
        let home = scratch("ownercompat");
        std::fs::write(
            store_path(&home),
            r#"{"schedules":[{"id":"s1","prompt":"old","every_ms":60000,
                "next_fire_ms":60000,"fires":0}]}"#,
        )
        .expect("plant an old record");
        let store = load(&home).expect("an ownerless record still parses");
        assert_eq!(store.schedules.len(), 1);
        assert_eq!(store.schedules[0].owner_session, None);
        // An owned row omitted from the file when it has no owner keeps the format tight.
        let owned = add(
            &home,
            "new".into(),
            60_000,
            false,
            0,
            None,
            None,
            Some(&owner("s", "/w")),
        )
        .expect("add");
        assert_eq!(owned.owner_session.as_deref(), Some("s"));
    }
}
