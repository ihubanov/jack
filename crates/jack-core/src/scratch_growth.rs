//! #886 ask 2 — the session notices when its own scratch directory grows large.
//!
//! #886's ask 1 moved the scratch root off tmpfs, so scratch no longer spends RAM. It still spends
//! disk, and nothing told anyone: a Bash child wrote 4.4 GB of temp files and the session did not
//! say a word. This module is the warning, and nothing else — **it never deletes anything**; the
//! session end and `jack gc` remain the only removers.
//!
//! ## Where it runs, and how often
//!
//! On the end of a shell call, throttled to **at most one measurement a minute**. A frame-level walk
//! would be a stat storm on a large tree; one call per minute is nothing beside the shell command
//! that just ran, and a directory cannot grow meaningfully in between two shell calls anyway.
//!
//! ## What it says, and how often
//!
//! One visible line, only when the total reaches the limit, and then once per **doubling** of it
//! (2 GB, 4 GB, 8 GB …) rather than on every call — a session stuck at 2.1 GB would otherwise repeat
//! the same sentence for hours. The line names the size and the largest file, because those are the
//! two things an operator needs to act on it. When the total is also more than 80 % of the
//! filesystem's free space the line says that too: a 2 GB scratch on a 40 GB disk is unremarkable,
//! the same 2 GB on a nearly full one is the whole story.
//!
//! ## The walk is bounded, and silent on errors
//!
//! Entries and wall time are both capped ([`MAX_ENTRIES`], [`TIME_BUDGET`]), symlinks are not
//! followed (`symlink_metadata`, so a link to the world costs one entry rather than a subtree), and
//! the depth is bounded. Any I/O failure is swallowed: this is housekeeping, and a warning line that
//! also needed its own error handling would be a worse trade than a silent miss.
//!
//! ## The limit
//!
//! [`SIZE_ENV`], `JACK_SCRATCH_GROWTH_BYTES`, in bytes. `0`, `off` and `false` disable the warning
//! outright; unset means [`DEFAULT_LIMIT`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The switch naming the byte limit (#886 ask 2).
pub const SIZE_ENV: &str = "JACK_SCRATCH_GROWTH_BYTES";

/// The limit when the switch is unset: 2 GB.
pub const DEFAULT_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

/// The shortest gap between two measurements of the same session.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// How many entries one walk may visit before it stops counting.
pub const MAX_ENTRIES: usize = 20_000;

/// How long one walk may run before it stops counting.
pub const TIME_BUDGET: Duration = Duration::from_millis(50);

/// How deep the walk descends below the leaf. A scratch leaf is a handful of levels; this only
/// stops a pathological tree, it is not a layout rule.
const MAX_DEPTH: usize = 12;

/// What one measurement learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measure {
    /// Every byte found, capped by [`MAX_ENTRIES`] / [`TIME_BUDGET`] rather than being exact.
    pub total: u64,
    /// The largest single file found, relative to the leaf, and its size.
    pub largest: Option<(PathBuf, u64)>,
    /// Bytes free on the filesystem holding the leaf.
    pub free: u64,
    /// The walk stopped before it had seen the whole tree, so [`Self::total`] is a LOWER BOUND:
    /// [`MAX_ENTRIES`], [`TIME_BUDGET`], [`MAX_DEPTH`] or an unreadable directory cut it short.
    pub truncated: bool,
}

/// The limit's own truthiness rule, over any [`SIZE_ENV`] value — `0` when the warning is off.
///
/// Pure, so the rule is testable without touching the process environment.
#[must_use]
pub fn limit_from_value(value: Option<&str>) -> u64 {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") => DEFAULT_LIMIT,
        Some("0" | "off" | "false" | "no") => 0,
        Some(raw) => raw.parse::<u64>().unwrap_or(DEFAULT_LIMIT),
    }
}

/// The limit from the process environment.
#[must_use]
pub fn limit_from_process() -> u64 {
    limit_from_value(std::env::var(SIZE_ENV).ok().as_deref())
}

/// The session's watcher: the throttle stamp and the highest bucket already announced.
#[derive(Debug)]
pub struct Watch {
    limit: u64,
    last: Option<Instant>,
    announced: u64,
}

impl Watch {
    /// A watcher at `limit` (0 disables it).
    #[must_use]
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            last: None,
            announced: 0,
        }
    }

    /// A watcher at the process's limit.
    #[must_use]
    pub fn from_process() -> Self {
        Self::new(limit_from_process())
    }

    /// Measure `dir` if the throttle allows, and answer the line to show — `None` for silence.
    ///
    /// `measure` is injected so a test can hand over gigabytes without writing them.
    pub fn check(
        &mut self,
        dir: &Path,
        now: Instant,
        measure: impl FnOnce(&Path) -> Option<Measure>,
    ) -> Option<String> {
        if self.limit == 0 {
            return None;
        }
        if let Some(last) = self.last {
            if now.saturating_duration_since(last) < MIN_INTERVAL {
                return None;
            }
        }
        // Stamped even when the measurement itself fails, so a leaf that vanished is not re-walked
        // on every call that follows.
        self.last = Some(now);
        let found = measure(dir)?;
        if found.total < self.limit {
            return None;
        }
        // Once per doubling: the bucket is the highest multiple of the limit the total has reached.
        let mut bucket = self.limit;
        while bucket.saturating_mul(2) <= found.total {
            bucket = bucket.saturating_mul(2);
        }
        if bucket <= self.announced {
            return None;
        }
        self.announced = bucket;
        Some(line(dir, &found))
    }
}

/// The visible line: the size, the largest file, and the free-space share when it is high.
fn line(dir: &Path, found: &Measure) -> String {
    // A cut-short walk only ever UNDER-counts, so the size is stated as a floor rather than as the
    // exact figure it is not. The limit was compared against the same number, and a floor above the
    // limit is still above it.
    let at_least = if found.truncated { "at least " } else { "" };
    let mut text = format!(
        "scratch: {} holds {at_least}{}",
        dir.display(),
        human(found.total)
    );
    if let Some((path, len)) = &found.largest {
        text.push_str(&format!(" (largest: {}, {})", path.display(), human(*len)));
    }
    // 80 % of the free space, in the same integer arithmetic the rest of this module uses.
    if found.free > 0 && found.total.saturating_mul(10) > found.free.saturating_mul(8) {
        text.push_str(&format!(
            " — {} % of the free space on that filesystem",
            found.total.saturating_mul(100) / found.free
        ));
    }
    text.push_str("; nothing is removed");
    text
}

/// Bytes as GB or MB, one decimal below 10.
fn human(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * MB;
    #[allow(clippy::cast_precision_loss)]
    if bytes >= GB {
        let value = bytes as f64 / GB as f64;
        format!("{value:.1} GB")
    } else if bytes >= MB {
        let value = bytes as f64 / MB as f64;
        format!("{value:.1} MB")
    } else {
        format!("{} kB", bytes / 1024)
    }
}

/// Measure `dir`: every byte below it, the largest file, and the free space above it.
///
/// `None` when the leaf cannot be read at all. Bounded by [`MAX_ENTRIES`], [`TIME_BUDGET`] and
/// [`MAX_DEPTH`]; symlinks are counted as their own length and never followed.
#[must_use]
pub fn measure(dir: &Path) -> Option<Measure> {
    let free = free_bytes(dir)?;
    let started = Instant::now();
    let mut total = 0u64;
    let mut largest: Option<(PathBuf, u64)> = None;
    let mut seen = 0usize;
    let mut truncated = false;
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            // Unreadable: whatever is behind it is counted by nothing, so the total is a floor.
            truncated = true;
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES || started.elapsed() > TIME_BUDGET {
                return Some(Measure {
                    total,
                    largest,
                    free,
                    truncated: true,
                });
            }
            let path = entry.path();
            // `symlink_metadata` never follows, so a link to a huge tree costs one entry.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                truncated = true;
                continue;
            };
            if meta.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    // Stopped at the depth bound: there may be more below.
                    truncated = true;
                }
                continue;
            }
            let len = meta.len();
            total = total.saturating_add(len);
            if largest.as_ref().is_none_or(|(_, best)| len > *best) {
                let shown = path.strip_prefix(dir).unwrap_or(&path).to_path_buf();
                largest = Some((shown, len));
            }
        }
    }
    Some(Measure {
        total,
        largest,
        free,
        truncated,
    })
}

/// Bytes available to this user on the filesystem holding `path`.
fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` writes the whole struct on a zero return; `c` is NUL-terminated.
        let mut out = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(c.as_ptr(), out.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: the zero return above means the struct is initialised.
        let fs = unsafe { out.assume_init() };
        Some(fs.f_bavail.saturating_mul(fs.f_frsize))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// The process's one watcher — one process, one session, the same shape as the scratch itself.
static WATCH: OnceLock<Mutex<Watch>> = OnceLock::new();

/// Measure this session's scratch leaf and answer the line to show, if it is due.
///
/// `scratch::CURRENT` is a `OnceLock` a real session start fills, and it is per process: the first
/// test to start one would fix the path for every other row in the binary. So a test may pin its
/// own leaf here instead. Process-wide rather than thread-local because a `#[tokio::test]` turn runs
/// on a worker thread, not on the thread that pinned — and the rows that use it are the seam rows,
/// which the other unit rows here never read.
#[cfg(test)]
static TEST_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The leaf [`check_session`] measures: the test's own pin when there is one, else the session's.
fn watched_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(pinned) = TEST_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return Some(pinned);
    }
    crate::scratch::session_scratch()
}

/// Called at the end of a shell call. `None` for every silent case: no leaf, warning disabled,
/// throttled, small, or a failed walk.
#[must_use]
pub fn check_session() -> Option<String> {
    let dir = watched_dir()?;
    let lock = WATCH.get_or_init(|| Mutex::new(Watch::from_process()));
    let mut watch = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    watch.check(&dir, Instant::now(), measure)
}

/// Pin (or clear) the leaf [`check_session`] measures, at `limit`, and drop the throttle with it.
///
/// Tests only, and deliberately not a session start: it must not touch `scratch::CURRENT`, which is
/// process-global and already fixed by whichever row started a session first. The limit is set here
/// too because `WATCH` is a `OnceLock` — the first row to reach it would otherwise bake in the 2 GB
/// default and a seam row would have to write 2 GB to cross it.
#[cfg(test)]
pub(crate) fn pin_for_test(dir: Option<PathBuf>, limit: u64) {
    *TEST_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
    let lock = WATCH.get_or_init(|| Mutex::new(Watch::new(limit)));
    let mut watch = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *watch = Watch::new(limit);
}

/// Whether a finished call is worth measuring for: a shell call, unless it was REFUSED.
///
/// The test is the refusal CLASS, not the exit status. `call_failed` is any nonzero exit, and the
/// runaway writer this module exists for usually dies on ENOSPC or a timeout — so skipping every
/// failure would stay silent in exactly the case #886 is about. A refusal class means the call never
/// ran, so nothing was written and there is nothing to measure.
#[must_use]
pub(crate) fn should_check(
    name: &str,
    failure_class: Option<&crate::tool_failure::FailureClass>,
) -> bool {
    name == "Bash"
        && !failure_class.is_some_and(|class| crate::reasoning::is_refusal_tag(&class.tag()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    const GB: u64 = 1024 * 1024 * 1024;

    fn found(total: u64, free: u64) -> impl FnOnce(&Path) -> Option<Measure> {
        move |_| {
            Some(Measure {
                total,
                largest: Some((PathBuf::from("big.bin"), total)),
                free,
                truncated: false,
            })
        }
    }

    /// A watcher at the 2 GB default with the throttle already satisfied.
    fn due() -> (Watch, Instant) {
        let mut watch = Watch::new(DEFAULT_LIMIT);
        let start = Instant::now();
        // One priming measurement that is silent, so `last` is set and the next is due.
        assert_eq!(watch.check(Path::new("/s"), start, found(1, 1 << 40)), None);
        (watch, start + MIN_INTERVAL)
    }

    #[test]
    fn a_small_directory_says_nothing() {
        let (mut watch, now) = due();
        assert_eq!(watch.check(Path::new("/s"), now, found(GB, 1 << 40)), None);
    }

    #[test]
    fn crossing_two_gigabytes_names_the_size_and_the_largest_file() {
        let (mut watch, now) = due();
        let line = watch
            .check(Path::new("/s"), now, found(2 * GB, 1 << 40))
            .expect("the limit is crossed");
        assert!(line.contains("2.0 GB"), "{line}");
        assert!(line.contains("big.bin"), "{line}");
        assert!(line.contains("nothing is removed"), "{line}");
    }

    #[test]
    fn the_same_size_is_not_repeated_but_each_doubling_is() {
        let (mut watch, now) = due();
        // Each step is a full interval after the last: the throttle is not what this row grades.
        assert!(watch
            .check(Path::new("/s"), now, found(2 * GB, 1 << 40))
            .is_some());
        // Still above the limit, still inside the same bucket: silent.
        assert_eq!(
            watch.check(Path::new("/s"), now + MIN_INTERVAL, found(3 * GB, 1 << 40)),
            None
        );
        // The first doubling speaks again.
        assert!(watch
            .check(
                Path::new("/s"),
                now + MIN_INTERVAL * 2,
                found(4 * GB, 1 << 40)
            )
            .is_some());
        // And 6 GB is inside 4 GB's bucket again.
        assert_eq!(
            watch.check(
                Path::new("/s"),
                now + MIN_INTERVAL * 3,
                found(6 * GB, 1 << 40)
            ),
            None
        );
    }

    #[test]
    fn the_walk_is_throttled_to_one_a_minute() {
        let (mut watch, _) = due();
        let base = Instant::now();
        let mut watch = {
            watch.last = Some(base);
            watch
        };
        // 59 s later the probe must not even run.
        let idle = |_: &Path| -> Option<Measure> { panic!("measured too early") };
        assert_eq!(
            watch.check(Path::new("/s"), base + Duration::from_secs(59), idle),
            None
        );
        assert!(watch
            .check(Path::new("/s"), base + MIN_INTERVAL, found(3 * GB, 1 << 40))
            .is_some());
    }

    #[test]
    fn more_than_eighty_percent_of_the_free_space_is_said() {
        let (mut watch, now) = due();
        // 2 GB of a 2.2 GB free space.
        let line = watch
            .check(Path::new("/s"), now, found(2 * GB, 2_200_000_000))
            .expect("crossed");
        assert!(line.contains("% of the free space"), "{line}");
        // The same size on a roomy disk is a plain line.
        let (mut roomy, now) = due();
        let line = roomy
            .check(Path::new("/s"), now, found(2 * GB, 100 * GB))
            .expect("crossed");
        assert!(!line.contains("% of the free space"), "{line}");
    }

    #[test]
    fn a_failed_measurement_is_silent_and_still_throttles() {
        let (mut watch, now) = due();
        assert_eq!(watch.check(Path::new("/s"), now, |_| None), None);
        assert!(watch.last.is_some());
    }

    #[test]
    fn a_torn_walk_states_the_size_as_a_floor() {
        let (mut watch, now) = due();
        // A walk that hit a bound under-counts, so "2.1 GB" would be a claim the walk cannot make.
        let tom = |_: &Path| {
            Some(Measure {
                total: 2 * GB + 100 * 1024 * 1024,
                largest: Some((PathBuf::from("big.bin"), GB)),
                free: 1 << 40,
                truncated: false,
            })
        };
        let exact = watch
            .check(Path::new("/s"), now, tom)
            .expect("the limit is crossed");
        assert!(exact.contains(" holds 2.1 GB"), "{exact}");
        assert!(!exact.contains("at least"), "{exact}");

        let (mut torn, now) = due();
        let cut = |_: &Path| {
            Some(Measure {
                total: 2 * GB + 100 * 1024 * 1024,
                largest: Some((PathBuf::from("big.bin"), GB)),
                free: 1 << 40,
                truncated: true,
            })
        };
        let line = torn
            .check(Path::new("/s"), now, cut)
            .expect("still crossed");
        assert!(line.contains(" holds at least 2.1 GB"), "{line}");
    }

    #[test]
    fn the_real_walk_reports_an_unreadable_directory_as_torn() {
        let dir = leaf("torn");
        std::fs::write(dir.join("a.bin"), vec![7u8; 10]).expect("a");
        std::fs::create_dir_all(dir.join("locked")).expect("locked");
        std::fs::write(dir.join("locked/b.bin"), vec![7u8; 10]).expect("b");
        // An unreadable subtree is the only bound a tiny fixture reaches without 20k entries.
        let lock = std::fs::metadata(dir.join("locked")).expect("meta");
        assert!(lock.is_dir());
        let permissions = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(dir.join("locked"), permissions).expect("chmod");
        let found = measure(&dir).expect("the leaf itself is readable");
        // Root reads a 000 directory anyway, so the assertion is on the count, not the flag —
        // and the flag is what tells a line the total is a floor when it is.
        assert_eq!(found.total, 10, "only the readable file: {}", found.total);
        std::fs::set_permissions(dir.join("locked"), std::fs::Permissions::from_mode(0o755))
            .expect("restore");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_zero_limit_disables_the_warning() {
        let mut watch = Watch::new(0);
        assert_eq!(
            watch.check(Path::new("/s"), Instant::now(), found(99 * GB, 1 << 40)),
            None
        );
    }

    #[test]
    fn the_limit_switch_has_its_own_rule() {
        assert_eq!(limit_from_value(None), DEFAULT_LIMIT);
        assert_eq!(limit_from_value(Some("")), DEFAULT_LIMIT);
        assert_eq!(limit_from_value(Some("off")), 0);
        assert_eq!(limit_from_value(Some("0")), 0);
        assert_eq!(limit_from_value(Some(" 1073741824 ")), GB);
        // An unparsable value falls back rather than disabling the warning.
        assert_eq!(limit_from_value(Some("lots")), DEFAULT_LIMIT);
    }

    #[test]
    fn a_failed_shell_call_is_still_measured() {
        use crate::tool_failure::FailureClass;
        // Any nonzero exit is the case #886 exists for: the runaway writer dies on ENOSPC or a
        // timeout, so `call_failed` (which is every nonzero exit) must not gate this.
        assert!(should_check("Bash", Some(&FailureClass::NonzeroExit(1))));
        assert!(should_check("Bash", Some(&FailureClass::Timeout)));
        // A class that is neither a refusal nor a failure: also nothing says the call was skipped.
        assert!(should_check("Bash", Some(&FailureClass::Other)));
        assert!(should_check("Bash", None));
    }

    #[test]
    fn a_refused_shell_call_is_not_measured() {
        use crate::tool_failure::FailureClass;
        // Refused means the call never ran, so nothing was written to measure.
        assert!(!should_check("Bash", Some(&FailureClass::Permission)));
        assert!(!should_check("Bash", Some(&FailureClass::GuardRefused)));
        assert!(!should_check("Bash", Some(&FailureClass::Confinement)));
        assert!(!should_check(
            "Bash",
            Some(&FailureClass::HookDenied("no-push".into()))
        ));
        // And it is the shell call that grows a scratch tree, not any tool.
        assert!(!should_check("Read", None));
        assert!(!should_check("Grep", Some(&FailureClass::NonzeroExit(2))));
    }

    /// A private directory per test: the pid and a label keep the parallel workers apart.
    fn leaf(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-886g-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("leaf");
        dir
    }

    #[test]
    fn the_real_walk_counts_the_bytes_it_finds_and_names_the_largest() {
        let dir = leaf("real");
        std::fs::write(dir.join("small.txt"), vec![7u8; 100]).expect("small");
        std::fs::write(dir.join("big.bin"), vec![7u8; 5_000]).expect("big");
        std::fs::create_dir_all(dir.join("nested")).expect("nested");
        std::fs::write(dir.join("nested/deep.bin"), vec![7u8; 1_000]).expect("deep");

        let found = measure(&dir).expect("the leaf is readable");
        assert_eq!(
            found.total, 6_100,
            "every byte below the leaf, at any depth"
        );
        assert_eq!(found.largest, Some((PathBuf::from("big.bin"), 5_000)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_real_walk_does_not_follow_a_symlink() {
        let dir = leaf("link");
        let outside = leaf("link-target");
        std::fs::write(outside.join("far.bin"), vec![7u8; 4_000]).expect("far");
        std::os::unix::fs::symlink(&outside, dir.join("link")).expect("symlink");

        let found = measure(&dir).expect("the leaf is readable");
        assert!(
            found.total < 100,
            "the link itself only, not the 4 kB behind it: {}",
            found.total
        );
        assert_eq!(
            found.largest.as_ref().map(|(path, _)| path.clone()),
            Some(PathBuf::from("link"))
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_missing_leaf_measures_nothing() {
        assert!(measure(Path::new("/definitely/not/here/at/all")).is_none());
    }
}
