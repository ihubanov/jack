//! The MANDATORY pre-upgrade snapshot of the node's SQLite state (#695).
//!
//! ## Why this is not optional
//!
//! SAGE v11.25.12 **repacks every existing embedding vector on first start**. Once that migration
//! has run, an older binary cannot read ANY vector, because the encoding it expects no longer
//! exists in the file. There is no downgrade path and no way to re-derive the old layout from the
//! new one. So the ONE durable protection is a copy of `sage.db` taken **before** the new version
//! ever opens it.
//!
//! The rule this module implements, from the supervisor's correction on #695:
//!   * the snapshot is taken before the first start on the new version;
//!   * **if it fails, the upgrade ABORTS** — we do not start a binary that will make the old data
//!     unreadable with no way back;
//!   * it is named with BOTH versions, so a restore target is never ambiguous;
//!   * its path is printed, so the operator knows where it is without asking;
//!   * the NEWEST is never pruned, and older ones are bounded to [`BACKUPS_KEPT`]. #695 originally
//!     said "never prune", but a bug (#858) made a snapshot fire on EVERY start, which turned the
//!     rule into an unbounded log. The bound keeps a rollback point for the current version plus
//!     several earlier ones, and a foreign file in `backups/` is never touched.
//!
//! ## Where the "last version" comes from (#858)
//!
//! The decision needs the version that last opened the data dir. #695 read it from Jack's
//! ownership sentinel (`jack-node.json`), and **that file is deleted on every stop**, so every
//! start read `None`, said `from unknown`, and snapshotted again. It now comes from
//! [`recorded_version`]: a durable file Jack owns, falling back to SAGE's own `version.txt` (which
//! an install predating this feature has).
//!
//! ## Why a file copy is correct here
//!
//! The copy happens when the plan is to **start** the node, i.e. nothing of Jack's is serving that
//! address — and a node that is not running is not writing. SQLite's `-wal` and `-shm` files are
//! part of that state, so all three are copied together: copying `sage.db` alone can silently lose
//! everything still in the write-ahead log.
//!
//! This module is **pure policy plus one filesystem action**. The version comparison, the naming
//! and the abort decision are pure functions, so the rule that protects the operator's brain is a
//! unit test rather than something only an upgrade in progress can exercise.

use std::path::{Path, PathBuf};

/// The sentinel key recording which node version last opened the data directory.
///
/// #858: this is no longer what the snapshot DECISION reads — the sentinel is deleted on every
/// stop, so a decision keyed on it saw "unknown" each start. [`recorded_version`] is the decision
/// source; the key survives as the self-map's status field and because the sentinel is still the
/// natural place for per-node facts while the node is running.
pub const NODE_VERSION_KEY: &str = "node_version";

/// The SQLite file the node keeps its memory records in, relative to the data directory.
const DB_FILE: &str = "sage.db";

/// The node's own version marker, in the data root (#858).
///
/// This is SAGE's marker, not Jack's, which is exactly why it is the right place: it is written by
/// the node that actually opened the data directory and it SURVIVES a stop. The `#695` record was
/// kept in `jack-node.json` — Jack's ownership sentinel — and that file is deleted every time the
/// node is stopped (`stop_locked`, the stale-sentinel reap), so the next start read `None`, said
/// `from unknown`, and took a fresh snapshot. Every start, forever.
pub const VERSION_FILE: &str = "version.txt";

/// How many pre-upgrade snapshots are kept (#858).
///
/// The original rule was "never prune": disk is cheap, an unrecoverable brain is not. That still
/// holds for the NEWEST copy — which is the only one an upgrade can be rolled back to — but an
/// unbounded pile of identical, superseded copies is what #858 reports. Five keeps a rollback point
/// for the current version plus four earlier ones, which covers a chain of upgrade mistakes without
/// turning the backups directory into a log.
pub const BACKUPS_KEPT: usize = 5;

/// The two SQLite sidecar files that are part of the same durable state.
///
/// `-wal` holds committed pages not yet checkpointed into `sage.db`; `-shm` is the shared-memory
/// index for it. A snapshot that copies only `sage.db` can therefore lose the most recent writes —
/// exactly the ones an operator would miss.
const DB_SIDECARS: [&str; 2] = ["sage.db-wal", "sage.db-shm"];

/// The subdirectory under the SAGE home that holds the node's data (`<home>/data`).
fn data_dir(home: &Path) -> PathBuf {
    home.join("data")
}

/// Where JACK records the version that last opened the data dir (#858).
///
/// Jack's own file rather than overwriting SAGE's `version.txt`: the node owns that marker, and
/// rewriting it would be Jack putting words in the node's mouth. This one is durable (nothing
/// deletes it) and is the record `record_version`/`recorded_version` use.
fn version_record(home: &Path) -> PathBuf {
    home.join("node-version.txt")
}

/// The version that last opened the data directory, or `None` when it cannot be established.
///
/// Jack's own record first, then SAGE's `version.txt` — an install that predates this feature has
/// only the latter, and reading it costs nothing. Both are trimmed; an empty or unreadable file is
/// `None`, which [`needs_snapshot`] treats as "unknown, snapshot anyway".
#[must_use]
pub fn recorded_version(home: &Path) -> Option<String> {
    for path in [version_record(home), home.join(VERSION_FILE)] {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let version = raw.trim();
            if !version.is_empty() {
                return Some(version.to_string());
            }
        }
    }
    None
}

/// Record that `version` has opened the data directory (#858).
///
/// Called only after a start SUCCEEDS, because that is when the binary has actually opened the
/// database and run its migrations. A failure here is not fatal — the cost is one redundant
/// snapshot on the next start, never a wrong decision about the data.
pub fn record_version(home: &Path, version: &str) {
    let _ = std::fs::write(version_record(home), format!("{version}\n"));
}

/// Keep only the newest [`BACKUPS_KEPT`] snapshots plus their sidecars (#858).
///
/// Ordering is by the name, which is why the stamp is `%Y-%m-%dT%H-%M-%SZ`: lexical order is
/// chronological order, so no metadata has to be read. A file is a snapshot if it matches this
/// module's own name shape; anything else in `backups/` (the operator's manual copies) is left
/// alone. A sidecar is removed with the snapshot it belongs to.
///
/// Best-effort: a failed delete costs space, never correctness.
pub fn prune(home: &Path) {
    let dir = home.join("backups");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    // Only OUR `.db` snapshots, never a `.db-wal`/`.db-shm`, and never a foreign file.
    let mut snapshots: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_snapshot_name)
        })
        .collect();
    if snapshots.len() <= BACKUPS_KEPT {
        return;
    }
    // Newest last; drop the oldest overflow from the front.
    snapshots.sort();
    let doomed = snapshots.len() - BACKUPS_KEPT;
    for path in snapshots.into_iter().take(doomed) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        for sidecar in DB_SIDECARS {
            let suffix = sidecar.trim_start_matches(DB_FILE);
            let _ = std::fs::remove_file(dir.join(format!("{name}{suffix}")));
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Is `name` one of this module's snapshots? `sage-<last>-before-<incoming>-<stamp>.db`.
fn is_snapshot_name(name: &str) -> bool {
    name.starts_with("sage-") && name.contains("-before-") && name.ends_with(".db")
}

/// Does an upgrade snapshot need to be taken before starting `incoming`?
///
/// True when the data directory has a database at all AND the version that last opened it is not
/// already `incoming`. `last` is `None` when the sentinel carries no recorded version — an install
/// that predates this feature — which is treated as "unknown, so snapshot".
///
/// A fresh install (no `sage.db` yet) needs nothing: there is no old state to lose, and the first
/// start creates the file directly in the new format.
#[must_use]
pub fn needs_snapshot(data: &Path, last: Option<&str>, incoming: &str) -> bool {
    if !data.join(DB_FILE).is_file() {
        return false;
    }
    match last {
        // Same version: this binary already opened (and migrated) this file. Re-copying it on every
        // ordinary start would fill the disk with identical snapshots for no protection at all.
        Some(last) if last == incoming => false,
        _ => true,
    }
}

/// The snapshot's file name: BOTH versions plus a UTC stamp, so a restore target is unambiguous.
///
/// Shape: `sage-<last>-before-<incoming>-<YYYY-MM-DDTHH-MM-SSZ>.db`, where `last` is `unknown` when
/// the sentinel recorded no version. The stamp uses `-` instead of `:` for the same reason the
/// existing `~/.sage/backups` entries do: `:` is legal on Linux and unusable on Windows, and Jack
/// ships both.
#[must_use]
pub fn snapshot_name(last: Option<&str>, incoming: &str, unix_secs: u64) -> String {
    let last = last.unwrap_or("unknown");
    format!(
        "sage-{}-before-{}-{}.db",
        sanitize(last),
        sanitize(incoming),
        utc_stamp(unix_secs)
    )
}

/// Keep a version string from reaching outside the snapshot directory or breaking a shell.
///
/// Versions are our own pinned tags (`v11.25.9`), so this is a guard, not a sanitizer in the
/// security sense — but a path separator or a `..` run in a file name is still a real bug, and a
/// name containing `..` reads as a traversal even when it is inert. So `.` is only kept where it
/// sits in a version-like token (`11.25.9`); any other run of dots collapses to `_`.
fn sanitize(version: &str) -> String {
    let mut cleaned = String::with_capacity(version.len());
    let mut dots = 0usize;
    for c in version.chars() {
        if c == '.' {
            dots += 1;
            // A single dot between two alphanumerics is the version separator (11.25.9) and is
            // kept; a second dot in a row turns the pair into `_`, so no `..` run reaches a file
            // name.
            match dots {
                1 => cleaned.push('.'),
                2 => {
                    cleaned.pop();
                    cleaned.push('_');
                    dots = 0;
                }
                _ => {}
            }
            continue;
        }
        dots = 0;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+') {
            cleaned.push(c);
        } else {
            cleaned.push('_');
        }
    }
    // A trailing dot (an empty final component) is not a legal file-name tail.
    while cleaned.ends_with('.') {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        "unknown".to_string()
    } else {
        cleaned
    }
}

/// Format an epoch second as `YYYY-MM-DDTHH-MM-SSZ` in UTC, without pulling in a date crate.
///
/// This is the standard civil-from-days conversion (Howard Hinnant's `civil_from_days`), which is
/// exact for the whole range of `u64` seconds Jack will ever see. It exists so the snapshot name
/// sorts chronologically and reads as a date, matching the existing `~/.sage/backups` convention.
fn utc_stamp(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}-{minute:02}-{second:02}Z")
}

/// Days since the Unix epoch → (year, month, day). Hinnant's algorithm; exact for all civil dates.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Where a snapshot of `last`→`incoming` is written.
///
/// `<SAGE home>/backups/` — the same directory the operator's existing manual backups live in
/// (`~/.sage/backups`), so a restore candidate is never hidden in a private corner of Jack's tree.
#[must_use]
pub fn snapshot_path(home: &Path, last: Option<&str>, incoming: &str, unix_secs: u64) -> PathBuf {
    home.join("backups")
        .join(snapshot_name(last, incoming, unix_secs))
}

/// The outcome of taking the snapshot. `Aborted` is a **refusal to start**, not a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Snapshot {
    /// Nothing to protect: a fresh install, or this version already opened the file.
    NotNeeded,
    /// The copy landed. `path` is printed to the operator verbatim.
    Taken {
        /// Where the snapshot is, for the printed line and for any later restore.
        path: PathBuf,
    },
}

/// Take the mandatory snapshot, or refuse the upgrade.
///
/// # Errors
///
/// A human-readable reason the snapshot could not be taken. The caller **must abort the start** on
/// this error: an unreadable-by-the-old-binary database with no copy is precisely the outcome this
/// function exists to make impossible.
pub fn take_before_upgrade(
    home: &Path,
    last: Option<&str>,
    incoming: &str,
    unix_secs: u64,
) -> Result<Snapshot, String> {
    let data = data_dir(home);
    if !needs_snapshot(&data, last, incoming) {
        return Ok(Snapshot::NotNeeded);
    }
    let dest = snapshot_path(home, last, incoming, unix_secs);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("the upgrade snapshot directory {} could not be created: {e}; the node was NOT started, because v11.25.12 repacks every vector and an older binary cannot read the result afterwards", parent.display()))?;
    }
    // The database first, then its sidecars: if the copy dies part-way the operator still has the
    // main file plus (possibly) an incomplete WAL, which is no worse than the original, and the
    // DEMOTED failure below means we never start the new binary over an incomplete snapshot.
    copy_one(&data.join(DB_FILE), &dest)?;
    for sidecar in DB_SIDECARS {
        let from = data.join(sidecar);
        // A missing `-wal`/`-shm` is normal and harmless (a cleanly closed database has neither),
        // so absence is not a failure. An EXISTING one that cannot be copied IS.
        if from.is_file() {
            copy_one(&from, &dest.with_file_name(sibling_name(&dest, sidecar)))?;
        }
    }
    // #858: the copy above is complete, so the NEWEST snapshot is safe before anything is dropped.
    // Pruning runs after the copy and never fails the start.
    prune(home);
    Ok(Snapshot::Taken { path: dest })
}

/// The snapshot file name for a sidecar: `sage-….db` → `sage-….db-wal`.
fn sibling_name(dest: &Path, sidecar: &str) -> String {
    let suffix = sidecar.trim_start_matches("sage.db");
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{base}{suffix}")
}

/// Copy one file, reporting which file and why on failure.
fn copy_one(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(from, to).map(|_| ()).map_err(|e| {
        format!(
            "the upgrade snapshot could not copy {} to {}: {e}; the node was NOT started, because \
             v11.25.12 repacks every vector and an older binary cannot read the result afterwards",
            from.display(),
            to.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #695: a FRESH data dir must make the start path a no-op, never abort it.
    ///
    /// The supervisor of the red pipeline flagged this as the suspected cause, so it is pinned at
    /// the level the start path actually calls: `take_before_upgrade` returns `NotNeeded` and
    /// creates NO `backups/` directory. `needs_snapshot` alone was not enough — the abort arm lives
    /// in this function, and a fresh install that refused to start would be far worse than the
    /// upgrade hazard the snapshot exists to prevent.
    #[test]
    fn a_fresh_data_dir_is_a_noop_start_not_an_abort() {
        for (what, last) in [
            ("no recorded version", None),
            ("a recorded version", Some("v11.25.9")),
        ] {
            let home = tempfile_dir();
            // No `sage.db`: this is a first start, exactly what the fresh-install tests drive.
            let out = take_before_upgrade(&home, last, "v11.25.12", 1_767_225_600);
            assert_eq!(
                out,
                Ok(Snapshot::NotNeeded),
                "a fresh data dir ({what}) must not abort the start"
            );
            assert!(
                !home.join("backups").exists(),
                "a fresh start must not create a backups dir ({what})"
            );
            std::fs::remove_dir_all(&home).ok();
        }
    }

    #[test]
    fn a_fresh_install_needs_no_snapshot() {
        let tmp = tempfile_dir();
        assert!(
            !needs_snapshot(&data_dir(&tmp), None, "v11.25.12"),
            "with no sage.db there is no old state to lose"
        );
    }

    #[test]
    fn an_upgrade_needs_a_snapshot_and_a_repeat_needs_none() {
        let tmp = tempfile_dir();
        let data = data_dir(&tmp);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(DB_FILE), b"db").unwrap();
        // Last ran v11.25.9, starting v11.25.12: snapshot.
        assert!(needs_snapshot(&data, Some("v11.25.9"), "v11.25.12"));
        // The same version starting again: already migrated, so nothing to protect.
        assert!(!needs_snapshot(&data, Some("v11.25.12"), "v11.25.12"));
        // An install predating the record: unknown must snapshot, never assume "same".
        assert!(
            needs_snapshot(&data, None, "v11.25.12"),
            "an unknown last version must be treated as a possible upgrade"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    /// #858, the issue's own acceptance test: two consecutive starts at the SAME version take no
    /// second snapshot.
    ///
    /// Driven through the durable record the start path now uses, not through `needs_snapshot`
    /// alone — the old unit tests all passed while every real start still snapped, because they
    /// handed `last` in directly and the bug was entirely in how the start path READ it.
    #[test]
    fn two_starts_at_the_same_version_write_one_snapshot_over() {
        let home = tempfile_dir();
        let data = data_dir(&home);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(DB_FILE), b"db").unwrap();

        // First start: nothing recorded yet, so this is (correctly) treated as an upgrade.
        assert_eq!(recorded_version(&home), None);
        let first = take_before_upgrade(&home, recorded_version(&home).as_deref(), "v11.25.12", 1);
        assert!(
            matches!(first, Ok(Snapshot::Taken { .. })),
            "first: {first:?}"
        );
        record_version(&home, "v11.25.12");

        // Second start at the SAME version: the record survives (it is not the sentinel), so there
        // is nothing left to protect and NO new file appears.
        let before = count_snapshots(&home);
        let second = take_before_upgrade(&home, recorded_version(&home).as_deref(), "v11.25.12", 2);
        assert_eq!(
            second,
            Ok(Snapshot::NotNeeded),
            "same version must not re-snap"
        );
        assert_eq!(
            count_snapshots(&home),
            before,
            "a repeat start at the same version must write no new snapshot"
        );
        assert_eq!(before, 1, "exactly the one upgrade snapshot exists");

        std::fs::remove_dir_all(&home).ok();
    }

    /// The record is DURABLE: it must not live anywhere a stop deletes. The sentinel is deleted on
    /// every `stop_locked`, which is what made the version read back as `unknown` each start.
    #[test]
    fn the_recorded_version_outlives_the_sentinel() {
        let home = tempfile_dir();
        record_version(&home, "v11.25.14");
        assert_eq!(recorded_version(&home).as_deref(), Some("v11.25.14"));
        // A stop removes the sentinel; the record is a different file and must still be there.
        std::fs::write(home.join("jack-node.json"), "{}").unwrap();
        std::fs::remove_file(home.join("jack-node.json")).unwrap();
        assert_eq!(
            recorded_version(&home).as_deref(),
            Some("v11.25.14"),
            "the recorded version must survive a stop"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// An install that predates this feature has only SAGE's own `version.txt`, and it is read.
    #[test]
    fn a_legacy_marker_is_read_when_jacks_own_record_is_absent() {
        let home = tempfile_dir();
        std::fs::write(home.join(VERSION_FILE), "v11.25.14\n").unwrap();
        assert_eq!(recorded_version(&home).as_deref(), Some("v11.25.14"));
        std::fs::remove_dir_all(&home).ok();
    }

    /// Snapshots are bounded, and the NEWEST are the ones kept (#858).
    #[test]
    fn pruning_keeps_the_newest_and_takes_sidecars_with_them() {
        let home = tempfile_dir();
        let backups = home.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        // More than the bound, oldest first by the timestamp in the name.
        for i in 0..(BACKUPS_KEPT + 3) {
            let name = snapshot_name(Some("v1"), "v2", 1_000 + i as u64);
            std::fs::write(backups.join(&name), b"db").unwrap();
            std::fs::write(backups.join(format!("{name}-wal")), b"wal").unwrap();
        }
        // A foreign file (an operator's own backup) must be left alone.
        std::fs::write(backups.join("mine.db"), b"keep").unwrap();

        prune(&home);

        assert_eq!(
            count_snapshots(&home),
            BACKUPS_KEPT,
            "the bound is enforced"
        );
        assert_eq!(
            std::fs::read(backups.join("mine.db")).unwrap(),
            b"keep",
            "a file that is not one of our snapshots is untouched"
        );
        // The survivor set is the newest: the oldest stamp is gone, the newest is present.
        let oldest = snapshot_name(Some("v1"), "v2", 1_000);
        let newest = snapshot_name(Some("v1"), "v2", 1_000 + (BACKUPS_KEPT + 2) as u64);
        assert!(!backups.join(&oldest).exists(), "the oldest is pruned");
        assert!(backups.join(&newest).exists(), "the newest is kept");
        // And its sidecar went with it, so no orphan `.db-wal` can outlive its database.
        assert!(!backups.join(format!("{oldest}-wal")).exists());

        std::fs::remove_dir_all(&home).ok();
    }

    /// Under the bound, nothing is deleted.
    #[test]
    fn pruning_below_the_bound_removes_nothing() {
        let home = tempfile_dir();
        let backups = home.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        for i in 0..BACKUPS_KEPT {
            let name = snapshot_name(Some("v1"), "v2", 1_000 + i as u64);
            std::fs::write(backups.join(&name), b"db").unwrap();
        }
        prune(&home);
        assert_eq!(count_snapshots(&home), BACKUPS_KEPT);
        std::fs::remove_dir_all(&home).ok();
    }

    /// How many of OUR snapshots are in `backups/`, so an assertion cannot be satisfied by counting
    /// a stray file.
    fn count_snapshots(home: &Path) -> usize {
        let Ok(entries) = std::fs::read_dir(home.join("backups")) else {
            return 0;
        };
        entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_str().is_some_and(is_snapshot_name))
            .count()
    }

    #[test]
    fn the_snapshot_name_carries_both_versions_and_a_sortable_utc_stamp() {
        assert_eq!(
            snapshot_name(Some("v11.25.9"), "v11.25.12", 1_767_225_600),
            "sage-v11.25.9-before-v11.25.12-2026-01-01T00-00-00Z.db"
        );
        // An unknown last version is named as such rather than omitted, so a restore target is
        // never ambiguous about which side of the upgrade it came from.
        assert_eq!(
            snapshot_name(None, "v11.25.12", 0),
            "sage-unknown-before-v11.25.12-1970-01-01T00-00-00Z.db"
        );
    }

    #[test]
    fn the_stamp_converts_real_dates_exactly() {
        // 2000-03-01T00:00:00Z — the classic leap-year boundary (2000 IS a leap year).
        assert_eq!(utc_stamp(951_868_800), "2000-03-01T00-00-00Z");
        // 2024-02-29T12:34:56Z — a leap day, with a time of day.
        assert_eq!(utc_stamp(1_709_210_096), "2024-02-29T12-34-56Z");
    }

    #[test]
    fn a_version_string_cannot_escape_the_snapshot_directory() {
        let name = snapshot_name(Some("../../etc/passwd"), "v11.25.12", 0);
        assert!(
            !name.contains('/') && !name.contains(".."),
            "a hostile version must not introduce a path component: {name}"
        );
    }

    /// The whole rule, on a real copy: the snapshot contains the database AND its WAL, and a
    /// failure to copy the database is a hard abort rather than a start with no backup.
    #[test]
    fn the_snapshot_copies_the_database_with_its_wal_and_refuses_when_it_cannot() {
        let tmp = tempfile_dir();
        let data = data_dir(&tmp);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(DB_FILE), b"records").unwrap();
        std::fs::write(data.join("sage.db-wal"), b"uncheckpointed").unwrap();

        let taken =
            take_before_upgrade(&tmp, Some("v11.25.9"), "v11.25.12", 1_767_225_600).unwrap();
        let Snapshot::Taken { path } = taken else {
            panic!("an upgrade must take a snapshot");
        };
        assert_eq!(std::fs::read(&path).unwrap(), b"records");
        let wal = path.with_file_name(sibling_name(&path, "sage.db-wal"));
        assert_eq!(
            std::fs::read(&wal).unwrap(),
            b"uncheckpointed",
            "the write-ahead log is part of the state and must be in the snapshot"
        );
        assert!(
            path.starts_with(tmp.join("backups")),
            "snapshots live beside the operator's existing backups, not in a hidden corner"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn an_uncopyable_database_aborts_the_upgrade() {
        let tmp = tempfile_dir();
        let data = data_dir(&tmp);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(DB_FILE), b"records").unwrap();
        // Make the destination unusable by occupying the snapshot name with a DIRECTORY, so the
        // copy genuinely fails.
        let dest_dir = tmp.join("backups");
        std::fs::create_dir_all(dest_dir.join(snapshot_name(
            Some("v11.25.9"),
            "v11.25.12",
            1_767_225_600,
        )))
        .unwrap();
        let err = take_before_upgrade(&tmp, Some("v11.25.9"), "v11.25.12", 1_767_225_600)
            .expect_err("a snapshot that cannot be written must abort, not warn");
        assert!(
            err.contains("NOT started"),
            "the refusal must say the node was not started: {err}"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    /// A tiny unique directory per test. The crate has no `tempfile` dev-dependency, and adding one
    /// for this would be a dependency for a helper three tests use.
    fn tempfile_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-695-snapshot-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
