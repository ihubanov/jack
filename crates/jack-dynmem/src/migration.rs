//! The **silent** JSONL → index migration (#252): one flocked migrator, a machine-readable marker,
//! a parity gate, and the disk/version rules around the switch.
//!
//! # Why a module of its own
//!
//! [`crate::sqlite::migrate_from_jsonl`] already imports a flat store idempotently and resumably. What
//! it cannot answer is *whether it is allowed to run, who runs it, and whether the result may be
//! trusted enough to read from* — that is this module. Nothing here writes transcripts; the only file
//! it ever removes is `chunks.jsonl`, and only under the rules of requirement 4.
//!
//! # The shared state contract
//!
//! Everything lives in the store directory (`<config_home>/dynmem`) and is read by the vitals row
//! another worker renders:
//!
//! * [`LOCK_FILE`] — `flock`ed by the ONE migrator. Taken with `LOCK_NB` (try-lock): a process that
//!   cannot have it keeps serving JSONL and retries on the next start, because a turn is never made
//!   to wait behind a migration.
//! * [`STATE_FILE`] — [`State`], written by temp-file + `rename` so a reader sees all of one version
//!   or all of the other. It is the ONLY thing the read switch consults, and [`State::verified`] is
//!   the load-bearing field: `state` alone is a claim, `verified` is the outcome of [`verify`].
//! * [`HOLD_FILE`] — a test/diagnostic seam. While it exists, a migrator that has the lock waits for
//!   it to disappear, which is what makes "the turn is not blocked" and "exactly one migrator"
//!   assertable without racing the clock.
//!
//! # The lifecycle
//!
//! `running` → (`complete` + `verified`) or `failed` + `reason`. A failed or unverified marker means
//! JSONL stays the read store and the next start retries. `skipped_low_disk` is the one terminal
//! "not this time": there is not room for two full copies, so nothing is attempted.
//!
//! Deletion is a LATER-version concern and never this one: [`should_remove_jsonl`] wants the marker
//! verified, complete, and written by a DIFFERENT crate version than the running build.

use std::path::{Path, PathBuf};

/// The lock file: held by the one process that migrates.
pub const LOCK_FILE: &str = "migration.lock";

/// The state marker ([`State`]), atomically replaced.
pub const STATE_FILE: &str = "migration.json";

/// While this file exists, the migrator holds after taking the lock — the deterministic pause.
pub const HOLD_FILE: &str = "migration.hold";

/// The flat store, the source of every migration and the file requirement 4 deletes.
pub const JSONL_FILE: &str = "chunks.jsonl";

/// The rename [`remove_flat_store`] leaves behind, deleted by the update AFTER that.
pub const JSONL_BAK: &str = "chunks.jsonl.bak";

/// How many times the free-space floor is multiplied by the store size. Two copies exist for one
/// release cycle, so the index needs roughly the store's own size in room beside it; doubling that
/// leaves headroom for the WAL and the copy-on-write churn of a running import.
pub const FREE_SPACE_FACTOR: u64 = 2;

/// The version recorded on a build that could not derive one — the manifest literal of the era
/// this fallback was introduced in (#268).
///
/// A marker carrying this is "from the unstamped era" and retires under any stamped build. The
/// workspace has not bumped past it, so `current_version`'s fallback equals it today; the constant
/// is spelled out rather than derived so that stays a fact about markers already on disk, and keeps
/// recognising them after a bump.
pub const LEGACY_MIGRATED_BY: &str = "0.2.0";

/// The version that wrote a marker: the BUILD STAMP's version, falling back to the manifest
/// literal when the build could not derive one (#268).
///
/// It used to be plainly `env!("CARGO_PKG_VERSION")`, and the workspace pins `version = "0.2.0"`
/// for every build. `should_remove_jsonl` compares `migrated_by` against this, so both sides were
/// always `0.2.0` and **no later build could ever retire `chunks.jsonl`** — req 4 broke in the
/// opposite direction, leaving the flat store and its dual-writes in place forever.
///
/// `JACK_BUILD_VERSION` is baked in by `build.rs` from the same `git describe`/`VERSION` inputs
/// `jack --version` uses (#700), so a marker now records the identity the running binary prints.
pub fn current_version() -> &'static str {
    // Only a DERIVED value is trusted, the same `is_derived` gate `build.rs` forwards through:
    // a malformed one must not reach a marker dressed as a build.
    match option_env!("JACK_BUILD_VERSION") {
        Some(v) if crate::version_from_tag::is_derived(v.trim()) => v.trim(),
        // The manifest literal, NOT `LEGACY_MIGRATED_BY`: once the workspace bumps, an unstamped
        // build records the new number and so retires properly, while the constant keeps
        // recognising the markers already written as `0.2.0`.
        _ => env!("CARGO_PKG_VERSION"),
    }
}

/// The machine-readable migration state. Every field is written every time, so a reader never has to
/// distinguish "absent" from "not applicable".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct State {
    /// `running`, `complete`, `failed`, `skipped_low_disk` — the coarse phase. [`State::verified`]
    /// is what the read switch actually trusts.
    pub state: String,
    /// Whether the index passed [`verify`]. Only a `true` here moves reads.
    pub verified: bool,
    /// Why this run ended as it did, in operator words. `None` while running and after a clean
    /// completion.
    pub reason: Option<String>,
    /// Rows this run imported.
    pub imported: usize,
    /// Rows the source held — the denominator of the vitals progress figure.
    pub total: usize,
    /// A hash over the index's sorted chunk ids, recorded only on a verified run: cheap identity for
    /// "this is the index the marker describes".
    pub index_sha: Option<String>,
    /// Rows the index held when the marker was written.
    pub count: usize,
    /// The crate version that wrote the marker — the deletion rule compares against it.
    pub migrated_by: String,
    /// Unix seconds at the start of the run.
    pub started_at: u64,
}

impl State {
    /// A `running` marker for a run over `total` rows.
    #[must_use]
    pub fn running(total: usize) -> Self {
        Self {
            state: "running".to_string(),
            verified: false,
            reason: None,
            imported: 0,
            total,
            index_sha: None,
            count: 0,
            migrated_by: current_version().to_string(),
            started_at: now_unix(),
        }
    }

    /// A terminal marker in state `state`, with `reason`.
    #[must_use]
    pub fn ended(state: &str, reason: Option<String>, imported: usize, total: usize) -> Self {
        Self {
            state: state.to_string(),
            verified: false,
            reason,
            imported,
            total,
            index_sha: None,
            count: 0,
            migrated_by: current_version().to_string(),
            started_at: now_unix(),
        }
    }

    /// Whether this marker is a completed, verified index — the read switch, and half the deletion
    /// rule.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.state == "complete" && self.verified
    }

    /// Whether the marker describes work another migrator is doing right now. A marker left
    /// `running` by a process that died is indistinguishable from a live one, and is deliberately
    /// treated the same: both are retried, and the import is idempotent either way.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }
}

/// Unix seconds — the marker's `started_at`.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The lock file for `dir`.
#[must_use]
pub fn lock_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(LOCK_FILE)
}

/// The marker file for `dir`.
#[must_use]
pub fn state_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(STATE_FILE)
}

/// The hold file for `dir`.
#[must_use]
pub fn hold_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(HOLD_FILE)
}

/// The flat store under `dir`.
#[must_use]
pub fn jsonl_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(JSONL_FILE)
}

/// The one-migrator lock, held for as long as the value lives.
///
/// `flock` is released by the kernel when the descriptor closes — including when the process dies —
/// so a crashed migrator never leaves the store pinned. On a non-Unix build the fallback is a
/// process-local mutex: two processes there can both "win", which is safe because the import is
/// idempotent, but it is not a cross-process guarantee.
#[derive(Debug)]
pub struct Lock {
    #[cfg(unix)]
    _file: std::fs::File,
    #[cfg(not(unix))]
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Lock {
    /// Try to take the lock without waiting. `None` means another migrator has it — the caller stays
    /// on JSONL and tries again on the next start.
    #[must_use]
    pub fn try_acquire(dir: impl AsRef<Path>) -> Option<Self> {
        let path = lock_path(dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::io::AsRawFd;
            // Close-on-exec for the reason #857 gives on the team lock: a child that inherited the fd
            // would keep the store held past this process's own release.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(libc::O_CLOEXEC)
                .open(&path)
                .ok()?;
            // SAFETY: `file` owns a valid descriptor for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            (rc == 0).then_some(Self { _file: file })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            fn fallback() -> &'static std::sync::Mutex<()> {
                static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
                &LOCK
            }
            Some(Self {
                _guard: fallback()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            })
        }
    }
}

/// Take the lock WITHOUT waiting, for the operator's `dynmem reindex` — `None` is "a session is
/// migrating right now", which the caller reports rather than queueing behind.
///
/// Re-exported here rather than reached for directly so the try-lock rule has one spelling.
#[must_use]
pub fn try_lock(dir: impl AsRef<Path>) -> Option<Lock> {
    Lock::try_acquire(dir)
}

/// Read the marker. A missing or unparsable file is `None` — the migrator treats both as "never run"
/// and a tampered marker therefore costs one retry, never a stuck deployment.
#[must_use]
pub fn read(dir: impl AsRef<Path>) -> Option<State> {
    let bytes = std::fs::read(state_path(dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Replace the marker atomically: temp file in the same directory, write, `rename` over the target.
///
/// `rename` is atomic within a directory, so a concurrent reader sees one whole marker or the other —
/// never the half-written prefix that a truncate-and-write would expose it to mid-run.
///
/// # Errors
/// Propagates an uncreatable directory, an unwritable temp file or a failed rename.
pub fn write(dir: impl AsRef<Path>, state: &State) -> std::io::Result<()> {
    let dir = dir.as_ref();
    std::fs::create_dir_all(dir)?;
    let target = state_path(dir);
    let temp = dir.join(format!(".{STATE_FILE}.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(state).unwrap_or_default();
    std::fs::write(&temp, &bytes)?;
    std::fs::rename(&temp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Forget the marker entirely — `dynmem reindex`'s "the index was rebuilt from the source" signal, so
/// a `failed` record cannot outlive its cause.
pub fn clear(dir: impl AsRef<Path>) {
    let _ = std::fs::remove_file(state_path(dir));
}

/// Whether reads may be served from the index: a completed AND verified marker. Nothing else.
#[must_use]
pub fn is_verified(dir: impl AsRef<Path>) -> bool {
    read(dir).is_some_and(|s| s.is_verified())
}

/// Whether the flat store should be removed on THIS start (requirement 4).
///
/// All of: the marker is verified and complete, and it was written by a different crate version. The
/// second half is what makes "never in the version that migrated it" structural rather than a
/// release checklist item — the migrator stamps its own version, so the same build can never satisfy
/// the comparison.
#[must_use]
pub fn should_remove_jsonl(dir: impl AsRef<Path>) -> bool {
    let dir = dir.as_ref();
    // The `.bak` counts as "there is something to remove": the rename already happened on an earlier
    // start, and the start after that is the one that deletes it.
    if !jsonl_path(dir).is_file() && !dir.join(JSONL_BAK).is_file() {
        return false;
    }
    read(dir).is_some_and(|s| s.is_verified() && may_retire(&s.migrated_by))
}

/// Is `marker` a version this build may retire the flat store on behalf of?
///
/// "Different build" is the whole rule, but two cases mean it literally rather than uselessly
/// (#268):
///
/// * a marker from the **unstamped** era (`0.2.0`) is older than ANY stamped build, so it retires
///   as soon as a stamped binary starts — otherwise every install migrating today would never
///   retire, which is the bug this fixes;
/// * an **unstamped** build retires nothing it did not itself write, because it cannot tell its own
///   markers from a later build's: both read `0.2.0`.
///
/// Both sides unstamped is therefore a hold ("the migrating version never deletes"), and a marker
/// equal to this build is a hold too.
fn may_retire(marker: &str) -> bool {
    marker != current_version()
        && (marker != LEGACY_MIGRATED_BY || current_version() != LEGACY_MIGRATED_BY)
}

/// Remove the flat store the way requirement 4 asks: rename to [`JSONL_BAK`], and delete a `.bak`
/// left by the start BEFORE this one — so the real deletion lands an update after the rename, and a
/// rollback in between still has the file.
///
/// Returns what happened, for the one notice.
#[must_use]
pub fn remove_flat_store(dir: impl AsRef<Path>) -> RemoveOutcome {
    let dir = dir.as_ref();
    let jsonl = jsonl_path(dir);
    let bak = dir.join(JSONL_BAK);
    // The previous start's `.bak` has now survived a whole update cycle: drop it.
    let dropped_previous = std::fs::remove_file(&bak).is_ok();
    // A start where the rename already happened (the JSONL is gone) only has the deletion left, and
    // `rename` on a missing source would report a failure that did not happen.
    if !jsonl.is_file() {
        return if dropped_previous {
            RemoveOutcome::DeletedAfterRename
        } else {
            RemoveOutcome::Failed(format!("no {} and no {}", JSONL_FILE, JSONL_BAK))
        };
    }
    match std::fs::rename(&jsonl, &bak) {
        Ok(()) => {
            if dropped_previous {
                RemoveOutcome::DeletedAfterRename
            } else {
                RemoveOutcome::Renamed
            }
        }
        Err(err) => RemoveOutcome::Failed(err.to_string()),
    }
}

/// What [`remove_flat_store`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// `chunks.jsonl` → `chunks.jsonl.bak`.
    Renamed,
    /// `.bak` from the previous update removed, then the rename.
    DeletedAfterRename,
    /// The rename failed; the JSONL is untouched and stays the read store.
    Failed(String),
}

/// The flat store's size in bytes, `0` when it is absent.
#[must_use]
pub fn jsonl_size(dir: impl AsRef<Path>) -> u64 {
    std::fs::metadata(jsonl_path(dir))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Free bytes on the filesystem holding `dir`, `None` where it cannot be asked (a non-Unix build).
///
/// `statvfs` is used directly rather than through a crate: it is one `unsafe` call, and a dependency
/// for it would be the only reason to carry one.
#[must_use]
pub fn free_bytes(dir: impl AsRef<Path>) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(dir.as_ref().as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` fills a plain struct; the path is a valid NUL-terminated C string that
        // outlives the call.
        let mut out = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), out.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        // SAFETY: `rc == 0` means the struct was filled.
        let out = unsafe { out.assume_init() };
        free_from_statvfs(&out)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// `f_bavail * f_frsize`. Both are widened through `u64::from`, which is a no-op on the 64-bit
/// targets and a real widening on the 32-bit ones — so `clippy::useless_conversion` fires here on
/// any host where it is a no-op and the conversion is still load-bearing everywhere else.
#[cfg(unix)]
#[allow(clippy::useless_conversion)]
fn free_from_statvfs(out: &libc::statvfs) -> Option<u64> {
    let avail = u64::from(out.f_bavail);
    let unit = u64::from(out.f_frsize);
    avail.checked_mul(unit)
}

/// Whether there is room for the index beside the store: free space of at least
/// [`FREE_SPACE_FACTOR`] × the JSONL. `None` (unaskable) is treated as enough — a missing answer must
/// not be the thing that stops a migration.
pub fn has_room(dir: impl AsRef<Path>) -> Result<(), String> {
    let dir = dir.as_ref();
    let size = jsonl_size(dir);
    if size == 0 {
        return Ok(());
    }
    let Some(free) = free_bytes(dir) else {
        return Ok(());
    };
    let need = size.saturating_mul(FREE_SPACE_FACTOR);
    if free < need {
        return Err(format!(
            "{free} byte(s) free beside a {size} byte store; the index needs about {need} \
             ({FREE_SPACE_FACTOR}× the store) while both copies exist"
        ));
    }
    Ok(())
}

/// Wait while the test/diagnostic [`HOLD_FILE`] exists. Bounded so a stale hold cannot wedge a real
/// start.
pub fn respect_hold(dir: impl AsRef<Path>, patience: std::time::Duration) {
    let hold = hold_path(dir);
    let deadline = std::time::Instant::now() + patience;
    while hold.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Hash over a set of chunk ids: the `index_sha` of a verified run.
#[must_use]
pub fn ids_sha(ids: impl IntoIterator<Item = String>) -> String {
    use std::hash::{Hash, Hasher};
    let mut sorted: Vec<String> = ids.into_iter().collect();
    sorted.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for id in &sorted {
        id.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// The ids of the **effective** flat store: one entry per id, in first-seen order.
///
/// The store is append-only — a rewrite (a superseded `add_chunk`, a `set_vector` backfill) appends
/// a second line for an id it already wrote — so a plain line count is not the store's size and a
/// duplicate list is not its id set. The loader's rule is last-wins (#706), so the LAST line for an
/// id is the one it would serve, and that is the entry kept here; the id keeps its first-seen
/// position, exactly as the loader keeps the row's position and swaps only its contents. A corrupt
/// line is skipped exactly as every other reader of the store skips it, so a store the loader
/// tolerates is a store this tolerates.
///
/// This is what `total` and the parity gate need: the index holds one row per id, so comparing it
/// against the line count can never pass on a store that has ever rewritten a chunk (#271).
///
/// There are no tombstones to apply — the flat store has no delete, only supersede — so last-wins
/// is the whole rule the loader has.
///
/// # Errors
/// Propagates an unreadable `chunks.jsonl`.
pub fn jsonl_ids(jsonl: impl AsRef<Path>) -> std::io::Result<Vec<String>> {
    use std::io::BufRead;
    let file = std::fs::File::open(jsonl.as_ref())?;
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(row) = crate::sqlite::row_from_json(trimmed) {
            match seen.get(&row.id) {
                // Already filed: the later line wins, and only the contents move.
                Some(&at) => out[at] = row.id,
                None => {
                    seen.insert(row.id.clone(), out.len());
                    out.push(row.id);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("jack-dynmem-mig-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_marker_round_trips_and_a_torn_one_reads_as_absent() {
        let dir = tmpdir("round-trip");
        let mut state = State::running(4);
        state.state = "complete".to_string();
        state.verified = true;
        write(&dir, &state).unwrap();
        assert_eq!(read(&dir), Some(state.clone()));
        assert!(is_verified(&dir));
        // A marker hand-mangled by an operator or a crashed write is a retry, not a stuck install.
        std::fs::write(state_path(&dir), b"{ not json").unwrap();
        assert_eq!(read(&dir), None);
        assert!(!is_verified(&dir));
    }

    /// `verified` alone is not the switch and `state` alone is not either: both halves are required,
    /// so a marker that says complete without having verified moves nothing.
    #[test]
    fn only_complete_and_verified_counts() {
        let dir = tmpdir("gate");
        let mut state = State::running(1);
        state.state = "complete".to_string();
        state.verified = false;
        write(&dir, &state).unwrap();
        assert!(!is_verified(&dir));
        state.verified = true;
        write(&dir, &state).unwrap();
        assert!(is_verified(&dir));
    }

    /// The second migrator to arrive gets nothing, and the first keeps the lock until it drops it.
    #[test]
    fn a_held_lock_turns_the_second_migrator_away() {
        let dir = tmpdir("lock");
        let held = lock_path(&dir);
        std::fs::write(&held, b"").unwrap();
        let first = try_lock(&dir).expect("first takes it");
        assert!(try_lock(&dir).is_none(), "and the second does not");
        drop(first);
        assert!(try_lock(&dir).is_some(), "dropping it frees the store");
    }

    /// The deletion rule in one place: not the migrating version, and not without `verified`.
    ///
    /// #268: "another version" is decided against the REAL source — `current_version()`, the
    /// build stamp — not a hand-set string that can drift from what a marker actually records.
    #[test]
    fn deletion_needs_a_verified_marker_from_another_version() {
        let dir = tmpdir("delete");
        let jsonl = jsonl_path(&dir);
        std::fs::write(&jsonl, b"{\"id\":\"a\",\"text\":\"t\",\"vec\":[]}\n").unwrap();
        assert!(!should_remove_jsonl(&dir), "no marker yet");

        let mut same = State::running(1);
        same.state = "complete".to_string();
        same.verified = true;
        same.migrated_by = current_version().to_string();
        write(&dir, &same).unwrap();
        assert!(
            !should_remove_jsonl(&dir),
            "the version that migrated it never deletes"
        );

        // A LATER build, taken from the same source the marker records from. It must differ from
        // this one or the test would pass by comparing a build with itself (the #268 defect).
        let mut other = same.clone();
        other.migrated_by = format!("{}.0", current_version());
        assert_ne!(other.migrated_by, current_version());
        write(&dir, &other).unwrap();
        assert!(should_remove_jsonl(&dir));

        other.verified = false;
        write(&dir, &other).unwrap();
        assert!(!should_remove_jsonl(&dir), "and never unverified");
    }

    /// #268: a marker from the UNSTAMPED era retires as soon as a STAMPED build starts, and an
    /// unstamped build holds its own era's markers.
    ///
    /// The first half is what fixes the reported bug — installs migrating today record `0.2.0`,
    /// and a plain `"0.2.0" != "0.2.0"` compare would leave their flat stores in place forever.
    #[test]
    fn a_legacy_marker_retires_only_under_a_stamped_build() {
        assert_eq!(
            may_retire(LEGACY_MIGRATED_BY),
            current_version() != LEGACY_MIGRATED_BY,
            "a 0.2.0 marker retires exactly when this build records something else"
        );
        assert!(
            !may_retire(current_version()),
            "and a build holds its own marker"
        );

        // The rule stated as the two halves, so it is pinned whichever kind of build runs the
        // suite (a CI build is stamped, a plain checkout's `cargo build` is not).
        if current_version() == LEGACY_MIGRATED_BY {
            assert!(
                !may_retire(LEGACY_MIGRATED_BY),
                "an unstamped build cannot tell an older marker from its own"
            );
            assert!(may_retire("0.3.1"), "but it still retires a stamped marker");
        } else {
            assert!(
                may_retire(LEGACY_MIGRATED_BY),
                "a stamped build retires the unstamped era"
            );
        }
    }

    /// #268: the recorded version is the build stamp's, and it parses as a version.
    ///
    /// The regression was that it was `CARGO_PKG_VERSION` — the same `0.2.0` literal for every
    /// build, so nothing ever differed. A value that is at least well-formed is the floor.
    #[test]
    fn the_recorded_version_is_the_build_stamp_and_is_well_formed() {
        let recorded = State::running(1).migrated_by;
        assert_eq!(
            recorded,
            current_version(),
            "State records current_version()"
        );
        assert!(
            crate::version_from_tag::is_derived(&recorded),
            "a marker must carry a version-shaped build identity, got {recorded:?}"
        );
        assert_eq!(
            LEGACY_MIGRATED_BY,
            env!("CARGO_PKG_VERSION"),
            "the fallback IS the manifest literal, which is why it can be recognised"
        );
    }

    /// Rename first, delete the older `.bak` only on the NEXT start — a rollback in between still
    /// finds the file.
    #[test]
    fn removal_renames_then_deletes_the_previous_bak() {
        let dir = tmpdir("remove");
        std::fs::write(jsonl_path(&dir), b"row\n").unwrap();
        assert_eq!(remove_flat_store(&dir), RemoveOutcome::Renamed);
        assert!(!jsonl_path(&dir).exists());
        assert!(dir.join(JSONL_BAK).is_file(), "kept for a rollback");

        std::fs::write(jsonl_path(&dir), b"row\n").unwrap();
        assert_eq!(remove_flat_store(&dir), RemoveOutcome::DeletedAfterRename);
        assert_eq!(std::fs::read(dir.join(JSONL_BAK)).unwrap(), b"row\n");
    }

    /// A corrupt line is skipped here too, so the id set is the set the loader would build.
    #[test]
    fn jsonl_ids_skip_corrupt_lines() {
        let dir = tmpdir("ids");
        let jsonl = jsonl_path(&dir);
        std::fs::write(
            &jsonl,
            b"not json\n{\"id\":\"a\",\"text\":\"t\"}\n{}\n{\"id\":\"b\",\"text\":\"u\"}\n",
        )
        .unwrap();
        assert_eq!(
            jsonl_ids(&jsonl).unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    /// A rewritten chunk appends a second line for an id the store already has (#271: the live
    /// store was 29763 lines over 13545 ids). The id set is the store's, one entry per id —
    /// counting lines would overstate it by every rewrite, and the parity gate can never pass
    /// against that.
    #[test]
    fn jsonl_ids_collapse_a_rewritten_id_to_one_entry() {
        let dir = tmpdir("ids-rewritten");
        let jsonl = jsonl_path(&dir);
        std::fs::write(
            &jsonl,
            b"{\"id\":\"a\",\"text\":\"first\"}\n{\"id\":\"b\",\"text\":\"only\"}\n\
              {\"id\":\"a\",\"text\":\"rewritten\"}\n",
        )
        .unwrap();
        assert_eq!(
            jsonl_ids(&jsonl).unwrap(),
            vec!["a".to_string(), "b".to_string()],
            "two ids, in first-seen order, not three lines"
        );
    }

    #[test]
    fn the_sha_ignores_order_and_moves_with_content() {
        assert_eq!(
            ids_sha(vec!["b".to_string(), "a".to_string()]),
            ids_sha(vec!["a".to_string(), "b".to_string()])
        );
        assert_ne!(
            ids_sha(vec!["a".to_string()]),
            ids_sha(vec!["a".to_string(), "b".to_string()])
        );
    }
}
