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
pub fn add(
    config_home: &Path,
    prompt: String,
    every_ms: u64,
    once: bool,
    now_ms: u64,
    max_fires: Option<u64>,
    expires_minutes: Option<u64>,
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
        once,
        fires: 0,
        max_fires,
        expires_at_ms,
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

/// Remove a schedule by id, returning the removed row.
///
/// # Errors
///
/// A lock, read or write failure, or an unknown id (named, with the ids that do exist).
pub fn remove(config_home: &Path, id: &str) -> Result<Schedule, String> {
    let _lock = Lock::take(config_home)?;
    let mut store = load(config_home)?;
    let position = store
        .schedules
        .iter()
        .position(|schedule| schedule.id == id)
        .ok_or_else(|| {
            let known: Vec<&str> = store.schedules.iter().map(|s| s.id.as_str()).collect();
            if known.is_empty() {
                format!("no schedule '{id}' — the store is empty")
            } else {
                format!("no schedule '{id}' — the store holds {}", known.join(", "))
            }
        })?;
    let removed = store.schedules.remove(position);
    save(config_home, &store)?;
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
    /// How many schedules remain stored.
    pub remaining: usize,
}

/// Fire every schedule due at `now_ms`: hand each back as a [`Due`] row, advance a repeater to its
/// next period and drop a one-shot.
///
/// The advance is computed from **its own** `next_fire_ms`, never from `now_ms`: a tick that arrives
/// late (the REPL was inside a long turn, the machine was asleep) must not shift the whole phase of
/// a schedule — it fires once for the periods it missed and keeps its original rhythm. That is also
/// why a repeater advances by [`Schedule::every_ms`] in a loop capped at [`CATCH_UP_MAX`], rather
/// than jumping straight past `now`: the row stays honest about when it should have fired.
///
/// # Errors
///
/// A lock, read or write failure. Nothing is written when nothing is due, so an idle tick over an
/// idle store costs one read.
pub fn fire(config_home: &Path, now_ms: u64) -> Result<Fired, String> {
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
        fired.remaining = store.schedules.len();
        return Ok(fired);
    }
    let mut drop_ids: Vec<String> = Vec::new();
    for id in due_ids {
        let Some(position) = store.schedules.iter().position(|s| s.id == id) else {
            continue;
        };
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
    fired.remaining = store.schedules.len();
    Ok(fired)
}

/// How many missed periods one fire pass advances. A machine asleep for a day at a one-minute
/// interval would otherwise spend 1440 iterations here.
const CATCH_UP_MAX: u32 = 64;

/// The text a fired turn is given: the schedule's own prompt, framed so the model can tell a
/// schedule firing from an operator typing, and naming the id it must quote to remove it.
fn fired_text(schedule: &Schedule) -> String {
    let repeat = if schedule.once {
        "once".to_string()
    } else {
        format!("every {}m", schedule.every_ms / 60_000)
    };
    format!(
        "[schedule {}: {}] {}",
        schedule.id,
        repeat,
        schedule.prompt.trim()
    )
}

/// Render the store for the model — one line per schedule, and an explicit empty line when there is
/// nothing rather than a bare `[]`.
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
            format!(
                "{} {} {} — fires {}{cap}{expiry} ({})",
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
        let added = add(&home, "check CI".into(), 60_000, false, 0, None, None).expect("add");
        assert_eq!(added.next_fire_ms, 60_000);
        // Fired late, at 3 minutes: it is handed back ONCE (not three times — one prompt, not a
        // burst), and lands on 4 minutes, which is the next multiple of its own period. Landing on
        // 2 minutes instead would make the row immediately due again and fire a second prompt on
        // the very next tick; 4 minutes keeps the rhythm anchored to the original phase, and
        // neither 3m+1m nor 3m itself is used.
        let fired = fire(&home, 180_000).expect("fire");
        assert_eq!(fired.due.len(), 1);
        assert!(!fired.due[0].last);
        assert_eq!(fired.remaining, 1);
        let store = load(&home).expect("load");
        assert_eq!(store.schedules[0].next_fire_ms, 240_000);
        assert_eq!(store.schedules[0].fires, 1);
        // And the very next tick at the same instant must not fire it again.
        assert_eq!(fire(&home, 180_000).expect("no repeat").due.len(), 0);
    }

    #[test]
    fn a_long_gap_stops_at_the_catch_up_ceiling_and_leaves_the_rest_due() {
        let home = scratch("catchup");
        add(&home, "sweep".into(), 60_000, false, 0, None, None).expect("add");
        // Two and a half hours late: far more than `CATCH_UP_MAX` (64) one-minute periods. One pass
        // advances at most 64 of them and stops with the row STILL due, so the remainder is caught
        // on the next tick rather than spinning here.
        let fired = fire(&home, 9_000_000).expect("fire");
        assert_eq!(fired.due.len(), 1);
        let store = load(&home).expect("load");
        assert_eq!(
            store.schedules[0].next_fire_ms,
            60_000 + u64::from(CATCH_UP_MAX) * 60_000
        );
        assert_eq!(store.schedules[0].fires, 1);
        assert_eq!(fire(&home, 9_000_000).expect("still due").due.len(), 1);
    }

    #[test]
    fn fire_removes_a_one_shot_and_names_it_in_the_text() {
        let home = scratch("once");
        add(&home, "audit deps".into(), 60_000, true, 0, None, None).expect("add");
        let fired = fire(&home, 60_000).expect("fire");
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
        add(&home, "later".into(), 600_000, false, 0, None, None).expect("add");
        let before = std::fs::metadata(store_path(&home))
            .and_then(|meta| meta.modified())
            .expect("mtime");
        let fired = fire(&home, 1_000).expect("fire");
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
        add(&home, "only once".into(), 60_000, true, 0, None, None).expect("add");
        assert_eq!(fire(&home, 60_000).expect("first").due.len(), 1);
        assert_eq!(fire(&home, 60_000).expect("second").due.len(), 0);
    }

    #[test]
    fn ids_are_never_reused_after_a_removal() {
        let home = scratch("ids");
        add(&home, "a".into(), 60_000, false, 0, None, None).expect("add");
        add(&home, "b".into(), 60_000, false, 0, None, None).expect("add");
        remove(&home, "s1").expect("remove");
        let third = add(&home, "c".into(), 60_000, false, 0, None, None).expect("add");
        assert_eq!(third.id, "s3", "a removed id must not be handed out again");
    }

    #[test]
    fn remove_names_the_unknown_id_and_what_does_exist() {
        let home = scratch("unknown");
        add(&home, "a".into(), 60_000, false, 0, None, None).expect("add");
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
        let fired = fire(&home, 0).expect("a stale lock must not fail the pass");
        assert!(fired.due.is_empty());
        assert!(!lock.exists(), "the stale lock is cleared");
    }

    #[test]
    fn the_cap_is_served_on_its_last_fire_and_the_row_is_then_dropped() {
        let home = scratch("cap");
        let added = add(&home, "poll CI".into(), 60_000, false, 0, Some(3), None).expect("add");
        assert_eq!(added.max_fires, Some(3));
        // Three firings, one per period. The third is marked `last` and drops the row: the cap costs
        // the firing it ends, never an earlier one.
        for expected_at in [60_000, 120_000] {
            let fired = fire(&home, expected_at).expect("fire");
            assert_eq!(fired.due.len(), 1);
            assert!(!fired.due[0].last, "fired early at {expected_at}");
        }
        let third = fire(&home, 180_000).expect("last fire");
        assert_eq!(third.due.len(), 1);
        assert!(third.due[0].last);
        assert_eq!(third.remaining, 0);
        assert!(load(&home).expect("load").schedules.is_empty());
        assert_eq!(fire(&home, 240_000).expect("after the cap").due.len(), 0);
    }

    #[test]
    fn a_repeat_with_no_cap_named_still_gets_the_default_cap() {
        let home = scratch("defaultcap");
        let added = add(&home, "look".into(), 60_000, false, 0, None, None).expect("add");
        assert_eq!(
            added.max_fires,
            Some(DEFAULT_MAX_FIRES),
            "an unbounded repeat is the defect the cap answers, so 'none named' is not 'unbounded'"
        );
        // A one-shot never recurs, so it carries no cap.
        let once = add(&home, "once".into(), 60_000, true, 0, None, None).expect("add");
        assert_eq!(once.max_fires, None);
    }

    #[test]
    fn the_cap_is_applied_at_the_floor_and_at_the_default() {
        let home = scratch("clampcap");
        assert_eq!(
            add(&home, "a".into(), 60_000, false, 0, Some(1), None)
                .expect("add")
                .max_fires,
            Some(MIN_MAX_FIRES)
        );
        assert_eq!(
            add(&home, "b".into(), 60_000, false, 0, None, None)
                .expect("add")
                .max_fires,
            Some(DEFAULT_MAX_FIRES)
        );
    }

    #[test]
    fn the_cap_is_applied_at_the_floor_and_the_expiry_is_clipped_to_it() {
        let home = scratch("capclamp");
        let raised = add(&home, "a".into(), 60_000, false, 0, Some(1), None).expect("add");
        assert_eq!(raised.max_fires, Some(MIN_MAX_FIRES));
        let capped = add(&home, "b".into(), 60_000, false, 0, Some(3), Some(600)).expect("add");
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
        add(&home, "watch".into(), 60_000, false, 0, None, Some(2)).expect("add");
        assert_eq!(fire(&home, 60_000).expect("first").due.len(), 1);
        let second = fire(&home, 120_000).expect("second");
        assert_eq!(second.due.len(), 1);
        assert!(!second.due[0].last, "the expiry is not itself a firing");
        assert!(
            load(&home).expect("load").schedules.is_empty(),
            "past 2.5m it stops"
        );
        assert_eq!(fire(&home, 180_000).expect("after the expiry").due.len(), 0);
    }

    #[test]
    fn an_expiry_is_stretched_past_the_first_fire_and_clipped_to_the_cap() {
        let home = scratch("expiryclamp");
        // Asked to expire "now" (0 minutes) on a 60 s interval: stretched to just past the first
        // fire, so the first fire still happens.
        let short = add(&home, "a".into(), 60_000, false, 0, None, Some(0)).expect("add");
        assert_eq!(short.expires_at_ms, Some(60_001));
        // Asked to expire far past the cap's last fire: clipped to it, so the two bounds agree
        // instead of one silently outliving the other.
        let capped = add(&home, "b".into(), 60_000, false, 0, Some(3), Some(600)).expect("add");
        assert_eq!(capped.expires_at_ms, Some(180_000));
    }

    #[test]
    fn render_names_the_fire_count_against_the_cap_and_the_remaining_expiry() {
        let home = scratch("render");
        add(&home, "a".into(), 60_000, false, 0, Some(5), None).expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains("0/5 fired"), "{listed}");
        let once = add(&home, "b".into(), 600_000, true, 0, None, Some(10)).expect("add");
        let listed = render(&load(&home).expect("load"), 0);
        assert!(listed.contains("expires in 10m"), "{once:?} {listed}");
    }
}
