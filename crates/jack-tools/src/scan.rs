//! #574: the scan bounds every filesystem tool shares — what to skip, and how much to read.
//!
//! ## The incident
//!
//! Lanes run with a wide `--add-dir` (a 22 GB tree of git worktrees). Each worktree carries a
//! `target/` or `.cargo-target/` build cache of 0.6–1.7 GB. A broad `Grep` walked those caches,
//! decoded multi-GB binaries and buffered every hit: one process read **17.3 GB** and reached
//! **3.8 GB RSS**. Nothing in the code said "this is too much" — the caps that existed bounded the
//! *result* (`spill::bound`) and the *entry count* (`head_limit`), never the *scan*.
//!
//! ## Why this is not in `spill.rs`
//!
//! Spilling bounds a result that has already been produced. These bounds stop the work that would
//! produce it. Keeping them apart matters: a cap applied after a 2 GB read is a cap on the
//! symptom.
//!
//! ## The hidden-file rule is spec-pinned, not a preference
//!
//! `docs/spec/tools/grep.md` §3 is a captured observation: default `Grep` **respects `.gitignore`
//! and does NOT skip hidden files** — `.hidden.txt` is matched, and a conformance test asserts it.
//! So this module cannot answer the incident by skipping hidden entries; it names the *build and
//! VCS directory names* to prune and leaves every hidden **file** visible. `.cargo-target` is
//! pruned because of its name, not because of its leading dot.
//!
//! ## Deliberately not pruned
//!
//! `build`, `dist`, `vendor`, `out`, `bin`. Each is a plausible build cache *and* a plausible name
//! for real source a caller means to search; pruning them would silently narrow a correct search.
//! A name earns its place here only when it is a cache or a VCS store far more often than it is
//! searchable source — and the list is evidenced by the incident rather than guessed at.

use std::ffi::OsStr;
use std::path::Path;

/// Directory names every filesystem walk skips, at any depth.
///
/// `target` and `.cargo-target` are Cargo's default and this repo's override; `node_modules` is
/// the JS equivalent; the VCS entries are version stores that hold no searchable source. A `.git`
/// directory also holds packs that are unreadable as text, so walking it costs bytes for nothing.
pub(crate) const PRUNED_DIR_NAMES: &[&str] = &[
    "target",
    ".cargo-target",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
];

/// Whether a directory with this NAME is pruned.
///
/// The comparison is exact and case-sensitive: a case-insensitive match would prune a real
/// directory called `Target` or `TARGET` on a case-sensitive filesystem, where those are simply
/// different names.
pub(crate) fn is_pruned_dir_name(name: &OsStr) -> bool {
    PRUNED_DIR_NAMES.iter().any(|p| name == *p)
}

/// Whether a walk entry must be skipped, holding only what a walker already has.
///
/// `file_type` is `Option` because `ignore`'s entries and a bare `read_dir` entry both expose it
/// fallibly (a broken symlink has no type). A `None` is **not** treated as a directory: pruning on
/// uncertainty would skip a file we merely failed to stat, and the candidate would then be missing
/// from a result that claims to be complete. Skipping it costs a `stat` and nothing else.
pub(crate) fn prune_entry(path: &Path, file_type: Option<std::fs::FileType>) -> bool {
    if !file_type.is_some_and(|t| t.is_dir()) {
        return false;
    }
    path.file_name().is_some_and(is_pruned_dir_name)
}

/// A file larger than this is skipped by `Grep` without being opened.
///
/// A source file over 8 MiB is not source. The value is far above any hand-written file in this
/// repo (the largest is well under 1 MiB) and far below the 0.6–1.7 GB caches that caused the
/// incident, so it separates the two classes without touching a real search.
///
/// Gated because `Grep` itself is: `mod grep` is behind `grep-tool`, so in any other build these
/// constants have no consumer and `-D warnings` rejects them as dead code. The gate must be the
/// FEATURE ALONE — an added `test` arm declares them in a test build that still does not compile
/// `grep.rs`, which reproduces the very dead-code error it was meant to avoid. This module's tests
/// do not reference these; `Grep`'s own tests are what use them. `Glob` and `Read` are always
/// compiled, which is why their constants below are not gated.
#[cfg(feature = "grep-tool")]
pub(crate) const GREP_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// How many file bytes ONE `Grep` call may read before it stops walking.
///
/// 256 MiB is roughly a whole source tree's worth of text. Hitting it means the search was too
/// broad to finish, which is information the model needs (see `ScanBudget::exhausted`), not a
/// silent truncation. The incident read 17.3 GB — 67× this cap.
#[cfg(feature = "grep-tool")]
pub(crate) const GREP_MAX_BYTES_READ: u64 = 256 * 1024 * 1024;

/// How many files ONE `Grep` call may visit, so a huge tree of tiny files cannot cost nothing.
#[cfg(feature = "grep-tool")]
pub(crate) const GREP_MAX_FILES: usize = 200_000;

/// How many directory entries ONE `Glob` call may visit while matching.
pub(crate) const GLOB_MAX_SCANNED: usize = 200_000;

/// The largest file `Read` loads whole into memory before switching to a streamed, windowed read.
///
/// 16 MiB. At or under it, behaviour is byte-identical to the previous `read_to_string`; above it,
/// the file is streamed so its size never becomes the process's size.
pub(crate) const READ_MAX_INLINE_BYTES: u64 = 16 * 1024 * 1024;

/// How far `Read` will scan a streamed (over-[`READ_MAX_INLINE_BYTES`]) file looking for a window.
///
/// Past this the reported line count is a lower bound, and the truncation marker says so — a total
/// that is really "at least N" must never print as "N".
pub(crate) const READ_SCAN_BYTES: u64 = 512 * 1024 * 1024;

/// How many leading bytes [`is_binary_prefix`] inspects.
///
/// The same 8 KiB `grep` and `git` use: a NUL byte in the first block is the oldest and still the
/// most reliable "this is not text" signal, and a real text file's first 8 KiB is representative.
pub(crate) const BINARY_PROBE_BYTES: usize = 8 * 1024;

/// Whether a file's leading bytes mark it as binary.
///
/// A NUL byte in the first [`BINARY_PROBE_BYTES`] is the test — the same one `grep -I` and `git`
/// apply. It is deliberately not a UTF-8 validity check: a Latin-1 source file is text a caller may
/// want, and refusing it would be a false negative that no cap justifies.
pub(crate) fn is_binary_prefix(prefix: &[u8]) -> bool {
    prefix[..prefix.len().min(BINARY_PROBE_BYTES)].contains(&0)
}

/// A running cap on how much one tool call may read.
///
/// Kept as a value rather than a set of loose counters so every tool spends from the same rule and
/// a test can assert the arithmetic without touching a process-wide setting. Gated with the `Grep`
/// constants above: `Grep` is the only tool that spends a byte budget today — `Glob` is capped by
/// entry count and `Read` by a window — so in the default build this type has no user.
#[cfg(any(feature = "grep-tool", test))]
#[derive(Debug)]
pub(crate) struct ScanBudget {
    /// The most bytes this call may read.
    limit: u64,
    /// The bytes charged so far.
    used: u64,
}

#[cfg(any(feature = "grep-tool", test))]
impl ScanBudget {
    /// A budget that may spend `limit` bytes.
    pub(crate) fn new(limit: u64) -> Self {
        Self { limit, used: 0 }
    }

    /// Charge `bytes`; `false` when the budget is now exhausted.
    ///
    /// The charge is taken **before** the read it pays for, so a call can never exceed its cap by
    /// the size of one file: the file that would cross the line is the one that is skipped.
    pub(crate) fn take(&mut self, bytes: u64) -> bool {
        self.used = self.used.saturating_add(bytes);
        !self.exhausted()
    }

    /// Whether the cap has been reached or passed.
    pub(crate) fn exhausted(&self) -> bool {
        self.used >= self.limit
    }

    /// The bytes charged so far — what this walk actually cost, not what it was allowed.
    ///
    /// `Grep` returns this to its regression test and deliberately keeps it OUT of the tool's
    /// `data` payload: that shape is pinned to the captured CLI shape
    /// (`conformance/fixtures/tools/grep-tool.json`, `docs/spec/tools/grep.md`), so a new JSON
    /// field would drift from the CLI Jack reproduces. Without a reader, a cost claim is
    /// unfalsifiable, which is how a 17.3 GB read passed a green suite (#574).
    ///
    /// A charge for a file that CROSSED the cap is included: `take` records it before refusing
    /// it, because that refused read is what stopped the walk.
    ///
    /// This stays inside the `any(feature = "grep-tool", test)` impl, not the feature-only gate
    /// the constants above use: its consumers are `Grep` (feature build) and the budget test
    /// below (test build), and those two together are what keep it live under `-D warnings` in
    /// both. A `feature = "grep-tool"`-alone gate here would red the default `--all-targets` lint
    /// in the build where `grep.rs` is not compiled at all.
    pub(crate) fn used(&self) -> u64 {
        self.used
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_build_and_vcs_dirs_are_named_and_source_like_names_are_not() {
        for name in [
            "target",
            ".cargo-target",
            "node_modules",
            ".git",
            ".hg",
            ".svn",
        ] {
            assert!(
                PRUNED_DIR_NAMES.contains(&name),
                "`{name}` is a cache or VCS store and must be pruned"
            );
        }
        // The counter-examples are the point of the list: these are plausible SOURCE directory
        // names, and pruning them would silently narrow a search the caller meant.
        for name in ["build", "dist", "vendor", "src", "out", "bin", "docs"] {
            assert!(
                !PRUNED_DIR_NAMES.contains(&name),
                "`{name}` can hold real source and must stay searchable"
            );
        }
    }

    #[test]
    fn a_directory_named_target_is_pruned_but_a_file_named_target_is_not() {
        let dir = std::env::temp_dir().join(format!("jack-scan-{}", std::process::id()));
        fs::create_dir_all(dir.join("target")).unwrap();
        fs::write(dir.join("target/keep.txt"), "text").unwrap();
        fs::write(dir.join("target"), "not a dir").ok(); // only if the name were a file
        fs::write(dir.join("real.txt"), "text").unwrap();

        let candidate = dir.join("target");
        let meta = fs::symlink_metadata(&candidate).unwrap();
        assert!(
            prune_entry(&candidate, Some(meta.file_type())),
            "a directory named `target` is a build cache"
        );

        let real = dir.join("real.txt");
        let meta = fs::symlink_metadata(&real).unwrap();
        assert!(
            !prune_entry(&real, Some(meta.file_type())),
            "a plain file is never pruned"
        );

        // A name that LOOKS like a cache but is a file must survive: the rule prunes directories.
        let fake = dir.join("node_modules");
        fs::write(&fake, "file, not a dir").unwrap();
        let meta = fs::symlink_metadata(&fake).unwrap();
        assert!(
            !prune_entry(&fake, Some(meta.file_type())),
            "only a DIRECTORY is pruned, so a file of the same name stays searchable"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unstattable_entry_is_not_pruned() {
        // `file_type` is `None` when the entry could not be typed. Pruning on uncertainty would
        // drop a candidate from a result that claims to be complete.
        let path = Path::new("/some/where/target");
        assert!(!prune_entry(path, None));
    }

    #[test]
    fn the_budget_charges_before_it_reads_and_stops_at_the_cap() {
        let mut budget = ScanBudget::new(100);
        assert!(budget.take(60), "60 of 100 is within the cap");
        // #574: `used` is the number `Grep` reports, so the charge must be RECORDED, not merely
        // compared against the cap. This assertion is also what keeps the accessor live in the
        // default `--all-targets` build: `Grep` is behind `grep-tool` and is not compiled there,
        // so its tests cannot be the consumer.
        assert_eq!(budget.used(), 60, "the accepted charge is accounted");
        assert!(!budget.exhausted());
        // The charge that would cross the line is the one refused, so the call never overshoots
        // by the size of the file it was about to read.
        assert!(!budget.take(60), "120 of 100 is over the cap");
        assert!(budget.exhausted());
        // The refused read is still charged: that debt is what stopped the walk.
        assert_eq!(budget.used(), 120, "a refused charge is recorded too");
    }

    #[test]
    fn a_file_lands_exactly_on_the_cap_without_being_refused() {
        let mut budget = ScanBudget::new(100);
        assert!(
            !budget.take(100),
            "exactly the cap is exhausted but was allowed"
        );
        assert!(budget.exhausted());
    }

    #[test]
    fn a_nul_byte_in_the_leading_block_marks_binary_text_stays_text() {
        assert!(is_binary_prefix(b"ELF\x00\x01\x02"));
        assert!(is_binary_prefix(&[0u8; 16]));
        assert!(!is_binary_prefix(b"fn main() {}\n"));
        assert!(!is_binary_prefix("héllo wörld".as_bytes()));
        assert!(
            !is_binary_prefix(b""),
            "an empty file is text, not binary (Read reports it empty)"
        );
        // A NUL past the probe window is not consulted: a text file's first 8 KiB is
        // representative, and scanning the whole file to decide is the cost this avoids.
        let mut late_nul = vec![b'a'; BINARY_PROBE_BYTES + 4];
        late_nul[BINARY_PROBE_BYTES + 1] = 0;
        assert!(!is_binary_prefix(&late_nul));
    }
}
