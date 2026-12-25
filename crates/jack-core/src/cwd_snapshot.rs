//! #604 stage 2 — the cwd snapshot and the after-turn diff, **observation only**.
//!
//! Operator ruling (issue #604, note 32356): *"Track what the session creates: take a snapshot of
//! the cwd at session start (paths, mtime and size). After each turn, code lists files and dirs
//! that are new or changed in the cwd."* A judge (Hunch) then decides deliverable-or-not per path,
//! and code moves the non-deliverables to the session scratch directory.
//!
//! ## What this stage is, and what it deliberately is not
//!
//! This module is the **stage-2** half only: the snapshot, the diff, and the one-line report. The
//! candidate list it produces is the input every later stage consumes, so the value of landing it
//! separately is that the list can be checked against a real session **before anything acts on
//! it**. Deliberately absent here:
//!
//! - the Hunch judge call that classifies a path as deliverable or not;
//! - the move step (nothing is moved, renamed or deleted by this module — it only reads);
//! - the path map, the scratch-directory resolver, the `TMPDIR` plumbing, `jack gc`, and worktree
//!   cleanup. Those live in their own stages; the scratch-directory resolver in particular is a
//!   **parameter** here (see [`SnapshotConfig::with_exclude_path`]), never re-derived.
//!
//! ## Why the exclusions matter more than the inclusions
//!
//! A diff that reports Jack's own bookkeeping as user litter is a false positive on **every single
//! turn**, and a feature that is wrong on every turn is worse than no feature: the operator learns
//! to ignore the line, and the judge spends its calls on paths that were never candidates. So the
//! walk does not descend into, and does not report, at minimum:
//!
//! - any directory named `.git` (version-control internals — a `git status` full of object files
//!   is not the session's work);
//! - any directory named `.jack` (the worktree directory Jack itself uses, at whatever depth —
//!   worktrees are created under `.jack/wt/`, so a nested one is still Jack's);
//! - any directory the caller names in [`SnapshotConfig::with_exclude_name`];
//! - any path under an absolute path the caller names in
//!   [`SnapshotConfig::with_exclude_path`] — the exact way the **session scratch directory** is
//!   excluded, because a tool that was handed `TMPDIR` may well have pointed a write at it, and
//!   those files are Jack's plumbing, not the session's artefacts;
//! - any **child of the temp root** whose name starts with `jack-` — the structural shape of the
//!   stage-1 scratch tree (`<temp root>/jack-<uid>/<project-slug>/<session>/`). This is a **name
//!   rule, not a resolver**: it hardcodes no uid, slug or session id, so it cannot disagree with
//!   the resolver's own layout, and it still excludes the scratch tree when this module is wired
//!   into a build that does not yet have the stage-1 resolver available.
//!
//! ## The temp root is read ONCE, and that is load-bearing
//!
//! [`SnapshotConfig::from_process`] captures `std::env::temp_dir()` at **session start** and the
//! same config drives both the before and the after walk. This is the same discipline stage 1
//! applies for the same reason: stage 1 repoints `TMPDIR` at the scratch directory, so a walk that
//! re-read the environment *after* that point would compute a different temp root for the after
//! snapshot than for the before one, and the structural exclusion above would silently stop
//! matching. One config, one captured root, both walks.
//!
//! ## The walk is bounded, and the bound is stated rather than silent
//!
//! A cwd can contain a very large tree (a compiled `target/` alone runs to six figures of entries).
//! [`DEFAULT_MAX_ENTRIES`] caps how many directory entries one snapshot examines. When the cap is
//! reached the walk **stops, keeps what it has, and records the fact** in
//! [`Snapshot::is_truncated`]; [`Changes::notice_line`] then says the list is incomplete. It never
//! truncates silently, because a silently short list reads as "this turn created nothing".
//!
//! ## Determinism
//!
//! Entries are held in a [`BTreeMap`] keyed by the path relative to the root, and each directory's
//! names are sorted before they are examined — so both the retained set and the reported order are
//! a function of the tree alone, not of `read_dir`'s iteration order. The output feeds a one-line
//! message and a judge call, so an unordered walk (a `HashMap`, or a raw `read_dir` order) would
//! make the tests flaky and the message unstable.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The environment variable that turns the cwd snapshot on (#604 stage 2).
///
/// Follows `JACK_SANDBOX`'s shape in `jack-tools` (`Bash`'s command confinement, #428): one
/// setting, read once at session start, a pure truthiness function over the raw value. The
/// polarity is the **same** as `JACK_SANDBOX`'s and the **opposite** of stage 1's
/// `JACK_SCRATCH_TMPDIR`.
///
/// **Unset now means ON** (#824). The stage-2 half was opt-in only because the acting half it
/// feeds was unproven; arm B of the stage-3 A/B could not even produce a measurement without it,
/// so it ships on and the flag survives as the opt-out.
pub const CWD_SNAPSHOT_ENV: &str = "JACK_CWD_SNAPSHOT";

/// The default cap on directory entries examined by one snapshot.
///
/// Sized so an ordinary project tree is walked in full and a tree carrying a build directory hits
/// the cap instead of costing a second. Deliberately a plain number rather than a time budget: a
/// time budget makes the retained set depend on machine load, and the diff has to be reproducible.
pub const DEFAULT_MAX_ENTRIES: usize = 20_000;

/// Directory names that are never descended into and never reported.
///
/// `.git` is version-control internals; `.jack` is the worktree directory Jack itself uses (all
/// worktrees are created under `.jack/wt/`, so a nested `.jack` is Jack's too, not the session's).
pub const ALWAYS_EXCLUDED_DIR_NAMES: [&str; 2] = [".git", ".jack"];

/// The name prefix that marks a stage-1 scratch tree directly under the temp root.
///
/// `<temp root>/jack-<uid>/<project-slug>/<session>/` — see the module docs. Matched on the name
/// only, and only for a **child of the temp root**, so it cannot swallow an ordinary directory that
/// merely happens to be called `jack-…`.
pub const SCRATCH_ROOT_PREFIX: &str = "jack-";

/// Whether this session takes a cwd snapshot and reports the after-turn diff (#604 stage 2).
///
/// Two states only, the same shape as `Bash`'s `Confinement` in `jack-tools` (#428), because both
/// answer one question: does this session run this code, or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CwdSnapshotSetting {
    /// No snapshot is taken and no walk happens. Reached only by an explicit falsy value.
    Off,
    /// The observation runs. **This is the default.**
    #[default]
    On,
}

impl CwdSnapshotSetting {
    /// Whether the observation runs.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, CwdSnapshotSetting::On)
    }

    /// The setting's own rule, over any `JACK_CWD_SNAPSHOT` value.
    ///
    /// #824: the default is ON, so an explicit falsy spelling is the opt-out — case-insensitive
    /// `0`/`false`/`no`/`off` — and **unset, empty, or an unrecognised value leaves it on**. The
    /// walk is bounded by [`DEFAULT_MAX_ENTRIES`], so the cost of the default is capped; turning it
    /// off is the way to skip the walk entirely.
    ///
    /// Pure, so the rule is unit-testable without mutating — or racing on — the process
    /// environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        let off = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"));
        if off {
            CwdSnapshotSetting::Off
        } else {
            CwdSnapshotSetting::On
        }
    }

    /// Resolve the setting from the process environment (see [`CWD_SNAPSHOT_ENV`]).
    ///
    /// Read ONCE at session start, for the reason `JACK_SANDBOX` is: a mid-session change must not
    /// rewrite what a turn actually observes (#304's stability rule for session facts).
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_value(std::env::var(CWD_SNAPSHOT_ENV).ok().as_deref())
    }
}

/// What one recorded path is.
///
/// Split rather than folded into "changed": a new empty **directory** is a real artefact of a
/// session, while every directory leading to a new file is not — the diff needs the kind to tell
/// those apart (see [`diff`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A directory. Never followed through a symlink, and never descended into by a second walk.
    Dir,
    /// A symbolic link. Reported as an entry; its target is never walked, which is what makes a
    /// symlink cycle unable to hang the walk.
    Symlink,
    /// Anything else the platform reports (a fifo, a socket): recorded, so a turn that creates one
    /// is not invisible, but not treated as a file or a directory.
    Other,
}

/// One path's recorded state: its kind, its mtime, and its size in bytes.
///
/// Deliberately small and `Copy`-sized-in-practice: a snapshot is a map of these, and the map's
/// size is the walk's cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    kind: Kind,
    mtime: Option<SystemTime>,
    size: u64,
}

impl Entry {
    /// The recorded kind.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The recorded mtime, or `None` when the platform could not report one.
    #[must_use]
    pub fn mtime(&self) -> Option<SystemTime> {
        self.mtime
    }

    /// The recorded size in bytes (for a symlink: the length of the target path).
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether `self` and `other` describe the same on-disk state.
    ///
    /// One definition, used by [`diff`] and available to a caller that wants to compare entries
    /// without restating the rule: same kind, same size, same mtime.
    #[must_use]
    pub fn same_state(&self, other: &Entry) -> bool {
        self.kind == other.kind && self.size == other.size && self.mtime == other.mtime
    }
}

/// How [`Snapshot::walk`] is configured: what to skip, and how much to look at.
///
/// Built **once** at session start and reused for both walks (see the module docs on the temp root).
/// Production builds it with [`SnapshotConfig::from_process`]; a test builds it with
/// [`SnapshotConfig::new`] plus the `with_*` builders so it never depends on the developer's
/// environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotConfig {
    exclude_names: Vec<String>,
    exclude_paths: Vec<PathBuf>,
    temp_root: PathBuf,
    max_entries: usize,
}

impl SnapshotConfig {
    /// A config with no caller-supplied exclusions and [`DEFAULT_MAX_ENTRIES`], reading the temp
    /// root from the process environment.
    ///
    /// This is the one place the temp root is read. Call it at session start, before stage 1 can
    /// repoint `TMPDIR`.
    #[must_use]
    pub fn from_process() -> Self {
        // #886: the structural `jack-<uid>` exclusion is anchored on the temp root, so it has to be
        // the root the resolver actually chose. Reading `temp_dir()` verbatim would anchor the rule
        // on `$TMPDIR` even after #886 moved the tree to disk, and the exclusion would stop matching.
        Self::new(crate::scratch::scratch_root_from_process())
    }

    /// A config over an explicit temp root — the same values [`Self::from_process`] produces, with
    /// the environment read removed so a test can pin the structural scratch-tree exclusion.
    #[must_use]
    pub fn new(temp_root: impl Into<PathBuf>) -> Self {
        Self {
            exclude_names: Vec::new(),
            exclude_paths: Vec::new(),
            temp_root: temp_root.into(),
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    /// Also skip any directory whose name is `name`, at any depth (builder form).
    #[must_use]
    pub fn with_exclude_name(mut self, name: impl Into<String>) -> Self {
        self.exclude_names.push(name.into());
        self
    }

    /// Also skip everything under the absolute path `path` (builder form).
    ///
    /// This is how the **session scratch directory** is excluded exactly. The path is taken as
    /// given: pass an absolute one (the resolver returns an absolute path), because a relative
    /// value would be compared against an absolute walk and could only ever fail to match.
    #[must_use]
    pub fn with_exclude_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.exclude_paths.push(path.into());
        self
    }

    /// Replace the walk cap (builder form). Mainly for tests; production uses the default.
    #[must_use]
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// The cap on directory entries one snapshot examines.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Whether a directory at `abs` with name `name` is excluded from the walk.
    ///
    /// Only directories are asked about: a *file* called `.git` is a real file a session can
    /// create, and excluding it would hide work. The scratch rule is restricted to a direct child
    /// of the temp root, which is the shape stage 1 creates.
    fn excludes_dir(&self, abs: &Path, name: &Path) -> bool {
        if let Some(name) = name.to_str() {
            if ALWAYS_EXCLUDED_DIR_NAMES.contains(&name)
                || self.exclude_names.iter().any(|excluded| excluded == name)
            {
                return true;
            }
            if name.starts_with(SCRATCH_ROOT_PREFIX)
                && abs.parent() == Some(self.temp_root.as_path())
            {
                return true;
            }
        }
        self.exclude_paths
            .iter()
            .any(|excluded| abs.starts_with(excluded))
    }
}

/// One directory tree's state at one instant: per path, its kind, mtime and size.
///
/// Paths are relative to [`Self::root`], so a snapshot is comparable with another one taken from
/// the same directory even though the two were built at different times.
#[derive(Debug, Clone)]
pub struct Snapshot {
    root: PathBuf,
    entries: BTreeMap<PathBuf, Entry>,
    truncated: bool,
    unreadable: usize,
}

impl Snapshot {
    /// Walk `root` and record it.
    ///
    /// Iterative, not recursive, so a deep tree cannot overflow the stack; entries are bounded by
    /// [`SnapshotConfig::max_entries`] and per-directory names are sorted so the result is
    /// deterministic. Symlinks are recorded, never followed.
    ///
    /// Exclusions are applied **before** a directory is recorded or entered, so an excluded
    /// directory's contents — and the excluded directory itself — can never appear in a snapshot,
    /// and therefore can never appear in a diff.
    ///
    /// # Errors
    ///
    /// [`io::Error`] only when `root` itself cannot be stat'd. A subdirectory or a single entry
    /// that cannot be read is skipped and counted in [`Self::unreadable_entries`]: the observation
    /// must degrade to "less information", never to a failed turn.
    pub fn walk(root: &Path, config: &SnapshotConfig) -> io::Result<Self> {
        let root_meta = std::fs::symlink_metadata(root)?;
        let mut snapshot = Snapshot {
            root: root.to_path_buf(),
            entries: BTreeMap::new(),
            truncated: false,
            unreadable: 0,
        };
        if !root_meta.is_dir() {
            // A cwd that is not a directory has nothing to walk. Not an error: the caller asked
            // about a path, and "no entries" is the honest answer for one.
            return Ok(snapshot);
        }

        let mut examined = 0usize;
        // (absolute, relative-to-root) — the pair is what lets the map stay root-relative while the
        // filesystem calls get an absolute path.
        let mut pending: Vec<(PathBuf, PathBuf)> = vec![(root.to_path_buf(), PathBuf::new())];
        while let Some((dir_abs, dir_rel)) = pending.pop() {
            if snapshot.truncated {
                break;
            }
            let mut names: Vec<OsString> = Vec::new();
            match std::fs::read_dir(&dir_abs) {
                Ok(read) => {
                    for entry in read {
                        match entry {
                            Ok(entry) => names.push(entry.file_name()),
                            Err(_) => snapshot.unreadable += 1,
                        }
                    }
                }
                Err(_) => {
                    // A directory this process may not read is one entry of missing information,
                    // not a reason to abandon the walk.
                    snapshot.unreadable += 1;
                    continue;
                }
            }
            // Sorted, so the retained set does not depend on `read_dir`'s order — which is what
            // makes the output deterministic even when the cap below cuts the walk short.
            names.sort();
            for name in names {
                if examined >= config.max_entries {
                    // The stated policy: stop, keep what was collected, and RECORD it. The diff's
                    // one-line notice names the incompleteness.
                    snapshot.truncated = true;
                    break;
                }
                examined += 1;
                let abs = dir_abs.join(&name);
                let rel = dir_rel.join(&name);
                let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                    snapshot.unreadable += 1;
                    continue;
                };
                let kind = kind_of(&meta);
                if kind == Kind::Dir {
                    if config.excludes_dir(&abs, Path::new(&name)) {
                        continue;
                    }
                    pending.push((abs, rel.clone()));
                }
                snapshot.entries.insert(
                    rel,
                    Entry {
                        kind,
                        mtime: meta.modified().ok(),
                        size: meta.len(),
                    },
                );
            }
        }
        Ok(snapshot)
    }

    /// The directory this snapshot was taken from.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// How many paths were recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the walk hit [`SnapshotConfig::max_entries`] and stopped early.
    ///
    /// A caller that sees `true` must not present the snapshot as a complete picture of the tree:
    /// paths may be missing from it, and therefore from any diff taken against it.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// How many entries or subdirectories could not be read (and were skipped).
    #[must_use]
    pub fn unreadable_entries(&self) -> usize {
        self.unreadable
    }

    /// The recorded state of one root-relative path, if the walk recorded it.
    #[must_use]
    pub fn get(&self, relative: &Path) -> Option<&Entry> {
        self.entries.get(relative)
    }

    /// Whether any recorded path lies under `relative` — the "is this directory empty" question.
    ///
    /// Exclusions apply, so a directory whose only children were excluded counts as empty: the diff
    /// reports what a reader could see, not what exists behind an exclusion.
    #[must_use]
    pub fn contains_under(&self, relative: &Path) -> bool {
        self.entries
            .keys()
            .any(|path| path != relative && path.starts_with(relative))
    }
}

/// The paths one turn left new or changed, in deterministic order.
///
/// Produced by [`diff`]. This is the candidate list every later stage consumes; nothing in this
/// module acts on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    paths: Vec<PathBuf>,
    truncated: bool,
}

impl Changes {
    /// The new-or-changed paths, relative to the snapshot root, sorted ascending.
    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// How many paths were reported.
    #[must_use]
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Whether nothing was reported.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Whether a snapshot this list was computed from was cut short by the walk cap.
    ///
    /// `true` means the list may be **missing** paths, which a caller feeding a judge must know:
    /// an incomplete list is not the same claim as an empty one.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// The single line to show the user, or `None` when there is nothing to say.
    ///
    /// `None` on a quiet turn is deliberate: a line that says "0 new paths" after every turn is
    /// noise, and the point of this shape is that it is only ever as long as the ruling's acting
    /// form (`moved 301 intermediate files -> <scratch>`) with no move.
    ///
    /// Full paths are NOT included here — they go to `--debug` via [`Self::debug_text`].
    #[must_use]
    pub fn notice_line(&self) -> Option<String> {
        if self.paths.is_empty() && !self.truncated {
            return None;
        }
        let count = self.paths.len();
        Some(if self.truncated {
            format!("new: {count} paths (see --debug; walk bound hit, list incomplete)")
        } else {
            format!("new: {count} paths (see --debug)")
        })
    }

    /// The full list, one path per line, for `--debug`.
    ///
    /// Absolute paths: a debug reader is chasing a file, and a root-relative path in a session that
    /// may have changed directory is a puzzle rather than a diagnostic.
    #[must_use]
    pub fn debug_text(&self, root: &Path) -> String {
        let mut text = format!(
            "cwd snapshot: {} new or changed path(s) under {}{}",
            self.paths.len(),
            root.display(),
            if self.truncated {
                " (walk bound hit: list incomplete)"
            } else {
                ""
            }
        );
        for path in &self.paths {
            text.push('\n');
            text.push_str(&root.join(path).display().to_string());
        }
        text
    }
}

/// Classify metadata from [`std::fs::symlink_metadata`].
///
/// The file type is checked for symlink FIRST: on the platforms where a link is reported as a
/// directory by a following stat, `symlink_metadata` already avoids that, and this ordering keeps
/// the intent explicit.
fn kind_of(meta: &std::fs::Metadata) -> Kind {
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        Kind::Symlink
    } else if file_type.is_dir() {
        Kind::Dir
    } else if file_type.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

/// What is new or changed in `after` relative to `before`.
///
/// The rule, which is exactly the ruling's "files and dirs that are new or changed":
///
/// - a path absent from `before` is **new** and is reported — unless it is a directory that already
///   has something under it, because every directory leading to a new file is not itself a
///   candidate (the file is). A new directory with nothing under it IS reported: a directory a
///   session created and left empty is a real artefact, and nothing else would ever name it;
/// - a path present in both is **changed** when its kind, its size or its mtime differs — a write
///   that left the size identical is still a change if the mtime moved, and a write that preserved
///   the mtime is still a change if the size moved. A path whose kind/size/mtime are all identical
///   is not reported;
/// - **deletions are not reported.** Nothing acts on them in this stage, so reporting them would be
///   output with no consumer; when a stage does act on them, the diff is the place to add it.
///
/// `truncated` is `true` when EITHER snapshot hit the walk cap. The before-snapshot case matters:
/// if `before` is incomplete, paths that simply were not seen the first time will appear new, so an
/// incomplete list must be labelled as such rather than presented as a finding.
///
/// Deterministic: the after snapshot's entries are held in path order, so the result is sorted by
/// path with no further step.
#[must_use]
pub fn diff(before: &Snapshot, after: &Snapshot) -> Changes {
    let mut paths = Vec::new();
    for (relative, entry) in &after.entries {
        match before.entries.get(relative) {
            // New. A directory only counts when nothing lies under it (see above).
            None => match entry.kind {
                Kind::Dir if after.contains_under(relative) => {}
                _ => paths.push(relative.clone()),
            },
            // Present before. Only a real state change is reported, and a directory that existed
            // before is never reported however its mtime moved: a child written into it is the
            // candidate, not the directory.
            Some(previous) => {
                if entry.kind != Kind::Dir && !previous.same_state(entry) {
                    paths.push(relative.clone());
                }
            }
        }
    }
    Changes {
        paths,
        truncated: before.truncated || after.truncated,
    }
}

/// Walk `root` again, diff it against `before`, and log the full list to `--debug`.
///
/// This is the after-turn entry point, and the whole fail-open policy lives here rather than in
/// every caller: a walk that cannot even stat the root is logged as a diagnostic and returns "no
/// candidates". The ruling's own mechanic is that a **false move is a failure**, so the observation
/// half must never be able to break a turn — a cwd that vanished mid-turn is not an error worth
/// failing a session over.
#[must_use]
pub fn observe_after_turn(before: &Snapshot, root: &Path, config: &SnapshotConfig) -> Changes {
    match Snapshot::walk(root, config) {
        Ok(after) => {
            let changes = diff(before, &after);
            // No sink installed (the ordinary case) makes this a no-op, so this costs nothing when
            // `--debug` is off.
            jack_provider::debug::log(&changes.debug_text(root));
            changes
        }
        Err(err) => {
            jack_provider::debug::log(&format!(
                "cwd snapshot: the after-turn walk of {} failed ({err}); no candidates this turn",
                root.display()
            ));
            Changes::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp tree unique to this test process, created for one test and removed by the caller.
    ///
    /// The `jack-` name prefix here is harmless: the structural scratch exclusion only matches a
    /// **child of `config.temp_root`**, and this directory is the walk root, never one of its own
    /// children.
    fn tree(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-604-snapshot-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test's temp tree");
        dir
    }

    /// Write `contents` at `root/relative`, creating parent directories.
    fn put(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the parent directory");
        }
        std::fs::write(&path, contents).expect("the file");
    }

    /// A config that reads nothing from the environment, bounded only by the default.
    fn config(root: &Path) -> SnapshotConfig {
        SnapshotConfig::new(root.to_path_buf())
    }

    // ---- the flag: default on, falsy spellings opt out (pure; no process env is touched) ----

    /// The default must be ON (#824): the stage-3 A/B could not produce a measurement without it,
    /// so it ships on. Unset and unrecognised values stay on; only an explicit falsy turns it off.
    #[test]
    fn the_flag_defaults_on_when_unset() {
        assert_eq!(CwdSnapshotSetting::from_value(None), CwdSnapshotSetting::On);
        assert!(CwdSnapshotSetting::from_value(None).is_on());
        assert_eq!(CwdSnapshotSetting::default(), CwdSnapshotSetting::On);
        for value in ["", "  ", "maybe", "2", "-1", "enabled"] {
            assert_eq!(
                CwdSnapshotSetting::from_value(Some(value)),
                CwdSnapshotSetting::On,
                "`{value}` must leave the observation on"
            );
        }
        // The opt-out, in every spelling the operator might reach for.
        for value in ["0", "false", "no", "off", "FALSE", "  Off  "] {
            assert_eq!(
                CwdSnapshotSetting::from_value(Some(value)),
                CwdSnapshotSetting::Off,
                "`{value}` must turn the observation off"
            );
        }
    }

    /// Each truthy spelling turns it on, case-insensitively and whitespace-trimmed.
    #[test]
    fn each_truthy_spelling_turns_the_flag_on() {
        for value in ["1", "true", "yes", "on"] {
            let upper = value.to_ascii_uppercase();
            for variant in [
                value.to_string(),
                upper.clone(),
                format!("  {value}  "),
                format!("\t{upper}\n"),
            ] {
                assert_eq!(
                    CwdSnapshotSetting::from_value(Some(variant.as_str())),
                    CwdSnapshotSetting::On,
                    "`{variant}` must turn the observation on"
                );
                assert!(CwdSnapshotSetting::from_value(Some(variant.as_str())).is_on());
            }
        }
    }

    // ---- reporting: once per new file, never once per directory on the way ----

    /// A new file two levels down is reported exactly once, and neither directory on the way to it
    /// is reported — while a new directory left empty IS reported, because nothing else names it.
    #[test]
    fn a_new_file_in_a_nested_dir_is_reported_once_and_its_parents_are_not() {
        let root = tree("nested");
        put(&root, "kept.txt", "unchanged");
        let before = Snapshot::walk(&root, &config(&root)).expect("the before walk");

        put(&root, "a/b/deep.txt", "new work");
        std::fs::create_dir_all(root.join("empty-dir")).expect("the empty dir");
        let after = Snapshot::walk(&root, &config(&root)).expect("the after walk");

        let changes = diff(&before, &after);
        assert_eq!(
            changes.paths(),
            [
                Path::new("a/b/deep.txt").to_path_buf(),
                Path::new("empty-dir").to_path_buf(),
            ],
            "the file once, the empty dir once, and no `a`/`a/b`: {:?}",
            changes.paths()
        );
        // The point stated as its own assertion: the parents leading to the file are absent.
        for parent in ["a", "a/b"] {
            assert!(
                !changes.paths().iter().any(|p| p == Path::new(parent)),
                "`{parent}` leads to a new file and must not be reported"
            );
        }
        assert_eq!(changes.paths().len(), 2, "exactly two reported paths");
        assert_eq!(
            changes.notice_line().as_deref(),
            Some("new: 2 paths (see --debug)")
        );
        assert!(!changes.is_truncated());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file nobody wrote to is not reported; a size change alone IS, and so is an mtime change
    /// alone. Both halves are driven through a real file with its mtime set explicitly, so neither
    /// property is tested by a hand-built in-memory value.
    #[test]
    fn an_unchanged_file_is_not_reported_and_a_size_change_alone_is() {
        let root = tree("changed");
        put(&root, "untouched.txt", "same bytes");
        put(&root, "grows.txt", "short");
        put(&root, "touched.txt", "same bytes");
        let before = Snapshot::walk(&root, &config(&root)).expect("the before walk");
        let original = std::fs::metadata(root.join("touched.txt"))
            .expect("the file's metadata")
            .modified()
            .expect("an mtime");

        // 1. `untouched.txt` is not touched at all: no report.
        // 2. `grows.txt` gets longer, and its mtime is set BACK to what it was, so only the size
        //    differs — the discriminating case for "a size change alone IS reported".
        let grow_mtime = std::fs::metadata(root.join("grows.txt"))
            .expect("the file's metadata")
            .modified()
            .expect("an mtime");
        put(&root, "grows.txt", "a longer payload");
        set_mtime(&root.join("grows.txt"), grow_mtime);
        // 3. `touched.txt` keeps its bytes and its size; only its mtime moves — the discriminating
        //    case for "an mtime change alone IS reported".
        set_mtime(
            &root.join("touched.txt"),
            original + std::time::Duration::from_secs(60),
        );

        let after = Snapshot::walk(&root, &config(&root)).expect("the after walk");
        // The premise of each half, asserted rather than assumed.
        let size_before = before.get(Path::new("grows.txt")).expect("recorded").size();
        let size_after = after.get(Path::new("grows.txt")).expect("recorded").size();
        assert!(size_after > size_before, "the size really changed");
        assert_eq!(
            before
                .get(Path::new("grows.txt"))
                .expect("recorded")
                .mtime(),
            after.get(Path::new("grows.txt")).expect("recorded").mtime(),
            "the mtime really did not change for `grows.txt`"
        );
        assert_eq!(
            before
                .get(Path::new("touched.txt"))
                .expect("recorded")
                .size(),
            after
                .get(Path::new("touched.txt"))
                .expect("recorded")
                .size(),
            "the size really did not change for `touched.txt`"
        );

        let changes = diff(&before, &after);
        assert_eq!(
            changes.paths(),
            [
                Path::new("grows.txt").to_path_buf(),
                Path::new("touched.txt").to_path_buf(),
            ],
            "a size change and an mtime change are each a change; the untouched file is not: {:?}",
            changes.paths()
        );
        assert!(
            !changes
                .paths()
                .contains(&Path::new("untouched.txt").to_path_buf()),
            "a file nobody wrote to must never be reported"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Set `path`'s mtime, leaving its contents and size alone.
    fn set_mtime(path: &Path, mtime: std::time::SystemTime) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("the file reopens for a timestamp write");
        file.set_times(std::fs::FileTimes::new().set_modified(mtime))
            .expect("the mtime is settable on this filesystem");
    }

    // ---- exclusions: `.git` and `.jack` specifically ----

    /// An excluded directory's contents are never reported, and the excluded directory itself is
    /// never recorded. Asserted for `.git` and `.jack` by name, plus a caller-supplied name.
    ///
    /// The parent directories (`sub`, `deep`) exist in the BEFORE snapshot so the only question the
    /// diff is asked is about the excluded trees themselves.
    #[test]
    fn an_excluded_directory_is_never_reported() {
        let root = tree("excluded");
        put(&root, "work.txt", "the session's own file");
        put(&root, "sub/keep.txt", "pre-existing");
        put(&root, "deep/keep.txt", "pre-existing");
        let cfg = config(&root).with_exclude_name("vendor-cache");
        let before = Snapshot::walk(&root, &cfg).expect("the before walk");

        // A whole turn's worth of writes inside each excluded tree, plus one real file.
        put(&root, ".git/index", "object bookkeeping");
        put(&root, ".git/objects/ab/cdef", "an object");
        put(&root, "sub/.git/HEAD", "a nested repository");
        put(&root, ".jack/wt/w/lock", "Jack's own worktree");
        put(&root, "deep/.jack/notes", "a nested .jack");
        put(&root, "vendor-cache/x.bin", "a caller-excluded tree");
        put(&root, "newfile.txt", "real work");
        let after = Snapshot::walk(&root, &cfg).expect("the after walk");

        let changes = diff(&before, &after);
        assert_eq!(
            changes.paths(),
            [Path::new("newfile.txt").to_path_buf()],
            "only the file in the cwd itself may be reported: {:?}",
            changes.paths()
        );
        // The exclusion is in the SNAPSHOT too, not merely filtered out of the diff — otherwise the
        // walk would pay for trees it must never report, and a later consumer of the snapshot would
        // see them.
        for excluded in [".git", ".jack", "sub/.git", "deep/.jack", "vendor-cache"] {
            assert_eq!(
                after.get(Path::new(excluded)),
                None,
                "`{excluded}` must not be recorded at all"
            );
            assert!(
                !after
                    .entries
                    .keys()
                    .any(|p| p.starts_with(Path::new(excluded))),
                "nothing under `{excluded}` may be recorded"
            );
        }
        // Stated literally for the two names the brief calls out, so a rename of the constant can
        // never quietly drop one of them.
        for name in [".git", ".jack"] {
            assert!(
                !after.entries.keys().any(|p| p == Path::new(name)),
                "{name} must be absent from the snapshot"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The session scratch directory is excluded two ways, because either alone leaves a hole:
    /// exactly (an absolute path the caller passes from the resolver), and structurally (a
    /// `jack-`-prefixed child of the temp root, for a build without the stage-1 resolver).
    ///
    /// Without this, every turn would report Jack's own plumbing as the session's litter — a false
    /// positive on every single turn.
    #[test]
    fn the_session_scratch_tree_is_never_reported() {
        // Half 1: an exact path, in the shape the resolver returns.
        let root = tree("scratch-exact");
        put(&root, "real.txt", "work");
        // The scratch parent exists BEFORE the baseline, so the only thing the diff is asked about
        // is what a tool wrote inside the scratch dir — not the directory that was already there.
        std::fs::create_dir_all(root.join("somewhere-else")).expect("the scratch parent");
        let scratch = root.join("somewhere-else").join("session");
        let cfg = config(&root).with_exclude_path(scratch.clone());
        let before = Snapshot::walk(&root, &cfg).expect("the before walk");
        put(
            &root,
            "somewhere-else/session/jack-tmp-1234",
            "a tool's temp file",
        );
        put(&root, "somewhere-else/session/nested/x", "more plumbing");
        let after = Snapshot::walk(&root, &cfg).expect("the after walk");
        assert!(
            diff(&before, &after).is_empty(),
            "nothing written under the session scratch dir may be a candidate: {:?}",
            diff(&before, &after).paths()
        );
        let _ = std::fs::remove_dir_all(&root);

        // Half 2: the structural rule, with the walk root standing in for the temp root and the
        // stage-1 layout (`<temp root>/jack-<uid>/<slug>/<session>/`) created under it.
        let temp_root = tree("scratch-structural");
        let cfg = SnapshotConfig::new(temp_root.clone());
        put(&temp_root, "work/seed.txt", "pre-existing");
        let before = Snapshot::walk(&temp_root, &cfg).expect("the before walk");
        put(
            &temp_root,
            "jack-1000/-work-proj/87654321/kid/f.txt",
            "a tool's temp file",
        );
        // A directory that merely LOOKS like the scratch prefix but is not under the temp root is
        // not excluded — the rule must not swallow an ordinary directory.
        put(&temp_root, "work/jack-1000/f.txt", "ordinary work");
        let after = Snapshot::walk(&temp_root, &cfg).expect("the after walk");
        assert_eq!(
            after.get(Path::new("jack-1000")),
            None,
            "the scratch tree's own root must not be recorded"
        );
        let changes = diff(&before, &after);
        assert_eq!(
            changes.paths(),
            [Path::new("work/jack-1000/f.txt").to_path_buf()],
            "only the ordinary file is reported — the scratch tree is gone from the snapshot \
             entirely, and `work/jack-1000` is named by the file it holds, not on its own: {:?}",
            changes.paths()
        );
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    // ---- the walk bound ----

    /// A tree over the cap degrades in the stated way: the snapshot says it was truncated, the diff
    /// carries that fact, and the one-line notice says the list is incomplete. It does NOT silently
    /// return a short list that reads as "this turn created little".
    #[test]
    fn the_walk_bound_degrades_loudly_rather_than_truncating_silently() {
        let root = tree("bound");
        let cfg = config(&root).with_max_entries(3);
        let before = Snapshot::walk(&root, &cfg).expect("the empty before walk");
        assert!(!before.is_truncated(), "an empty tree is under any cap");

        for index in 0..20 {
            put(&root, &format!("file-{index:02}.txt"), "payload");
        }
        let after = Snapshot::walk(&root, &cfg).expect("the after walk");
        assert!(
            after.is_truncated(),
            "a tree of 20 entries over a cap of 3 must report truncation"
        );
        assert!(
            after.len() <= 3,
            "the cap is a real bound, not advisory: {} entries recorded",
            after.len()
        );

        let changes = diff(&before, &after);
        assert!(
            changes.is_truncated(),
            "the truncation must reach the diff, or a caller cannot tell a short list \
             from a complete one"
        );
        let line = changes
            .notice_line()
            .expect("a truncated walk always owes a line, even with zero paths");
        assert!(
            line.contains("incomplete"),
            "the line must state that the list is incomplete: {line}"
        );
        assert!(
            line.contains("walk bound hit"),
            "the line must name the bound: {line}"
        );
        // The debug text carries the same warning, so `--debug` cannot look complete either.
        assert!(changes.debug_text(&root).contains("list incomplete"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The same before/after pair produces the identical ordered list twice, and the order is the
    /// sorted path order. This is what stops the one-line message (and the judge's input) from
    /// being unstable.
    #[test]
    fn the_diff_is_deterministic_and_ordered() {
        let root = tree("determinism");
        let before = Snapshot::walk(&root, &config(&root)).expect("the before walk");
        // Written in an order that is deliberately NOT path order, and across several directories.
        for relative in [
            "z/last.txt",
            "a/first.txt",
            "m/middle.txt",
            "b.txt",
            "a/aaa.txt",
            "z/deeper/deepest.txt",
        ] {
            put(&root, relative, "payload");
        }
        let cfg = config(&root);
        let after = Snapshot::walk(&root, &cfg).expect("the first after walk");

        let first = diff(&before, &after);
        let second = diff(&before, &after);
        assert_eq!(
            first.paths(),
            second.paths(),
            "the same pair must produce the same list"
        );
        assert_eq!(first, second, "and the same truncation flag");

        // A fresh walk of an unchanged tree must also agree: the order comes from the tree, not
        // from `read_dir`.
        let again = Snapshot::walk(&root, &cfg).expect("a second after walk");
        assert_eq!(
            diff(&before, &again).paths(),
            first.paths(),
            "two independent walks of the same tree must agree"
        );

        // Sorted, by path.
        let mut sorted = first.paths().to_vec();
        sorted.sort();
        assert_eq!(
            first.paths(),
            sorted.as_slice(),
            "the list is sorted by path"
        );
        // And the specific order, so a change of ordering rule is caught.
        assert_eq!(
            first.paths(),
            [
                Path::new("a/aaa.txt").to_path_buf(),
                Path::new("a/first.txt").to_path_buf(),
                Path::new("b.txt").to_path_buf(),
                Path::new("m/middle.txt").to_path_buf(),
                Path::new("z/deeper/deepest.txt").to_path_buf(),
                Path::new("z/last.txt").to_path_buf(),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- the fail-open surface ----

    /// A root that cannot be stat'd is an `io::Error` from `walk` and "no candidates" from the
    /// after-turn wrapper — never a panic and never a failure the caller must propagate.
    #[test]
    fn a_missing_root_yields_no_candidates_rather_than_an_error() {
        let root = tree("missing");
        let before = Snapshot::walk(&root, &config(&root)).expect("the before walk");
        let gone = root.join("never-existed");
        assert!(
            Snapshot::walk(&gone, &config(&root)).is_err(),
            "a missing root is reported to the caller"
        );
        let changes = observe_after_turn(&before, &gone, &config(&root));
        assert!(
            changes.is_empty(),
            "the after-turn wrapper degrades to no candidates: {:?}",
            changes.paths()
        );
        assert!(
            changes.notice_line().is_none(),
            "and says nothing on the user's line"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A quiet turn says nothing; deletions are not reported, because nothing in this stage acts on
    /// them.
    #[test]
    fn a_quiet_turn_is_silent_and_deletions_are_not_reported() {
        let root = tree("quiet");
        put(&root, "keep.txt", "kept");
        put(&root, "remove-me.txt", "doomed");
        let before = Snapshot::walk(&root, &config(&root)).expect("the before walk");

        std::fs::remove_file(root.join("remove-me.txt")).expect("the file is removed");
        let after = Snapshot::walk(&root, &config(&root)).expect("the after walk");
        let changes = diff(&before, &after);
        assert!(
            changes.is_empty(),
            "a deletion is not a candidate in this stage: {:?}",
            changes.paths()
        );
        assert_eq!(
            changes.notice_line(),
            None,
            "an empty turn prints nothing at all — not even a zero line"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
