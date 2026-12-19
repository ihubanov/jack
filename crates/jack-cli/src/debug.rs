//! # Debug mode and the debug-log sink (#165)
//!
//! `--debug [filter]` enables debug mode; `--debug-file <path>` writes the debug log to a
//! specific file (and implies debug mode). The log line shape is
//! `<rfc3339-millis>Z [DEBUG] [#<n>] <message>`; Jack writes its own diagnostics in that shape. The
//! `[#<n>]` field is #504's per-file sequence number — see [`line`] and [`next_sequence`] for what
//! it does and does not prove.
//!
//! ## Observed contract (`docs/spec/core/observation-sweep-noninteractive.md` §3, #165)
//!
//! Observed by EXECUTION (no source read):
//!
//! * `--debug [filter]` — optional category filter (`-d, --debug [filter]`, e.g. `api,hooks`).
//!   With `--debug` alone the log is written to a FILE under the config home
//!   (`<home>/debug/<session>.txt`), **not** to stderr; stdout/stderr are unchanged.
//! * `--debug-file <path>` — writes the same `[DEBUG]` lines to `<path>` in **append** mode
//!   (create + append; a repeated run grows the file), and does **not** also print them to
//!   stderr. It implies debug mode. The parent directory is **not** created.
//! * A **bad/unwritable `--debug-file` directory is an uncaught startup crash** — exit 1, stderr
//!   `Error: ENOENT: no such file or directory, open '<path>'` … `at …appendFileSync` …
//!   `Node.js v26.5.0`, no friendly diagnostic. Jack reproduces the OUTCOME (exit 1) with a named
//!   diagnostic instead of a stack trace (Jack's own error style; the crash-shape is a
//!   defect, not a contract worth reproducing byte-for-byte).
//! * Neither flag (the **absent case**) — no debug output anywhere.
//!
//! ## Non-coverage
//!
//! Category filtering (the optional `[filter]`) is **deferred** (#165): the value is accepted and
//! recorded in the startup line, not applied to route messages.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Resolve the debug-log sink for this run, or `None` when debug is off (the absent case).
///
/// `--debug-file <path>` wins and writes to exactly `<path>` (append); it implies debug mode even
/// without `--debug`. `--debug` alone writes to `<config-home>/debug/jack-<pid>.txt` — the
/// observed file-sink shape, keyed by pid here because Jack has no session uuid at this point.
pub fn sink(debug: Option<&str>, debug_file: Option<&Path>, config_home: &Path) -> Option<PathBuf> {
    if let Some(path) = debug_file {
        return Some(path.to_path_buf());
    }
    debug.map(|_| {
        config_home
            .join("debug")
            .join(format!("jack-{}.txt", std::process::id()))
    })
}

/// Per-target-path line counters (#504).
///
/// A debug log is the evidence a session is graded on, and the same session can rewrite it — the
/// field report behind #504 is a session that wrote marker lines into its own live log and then
/// `cp`'d a cleaned copy back over it. A monotonic per-line sequence number makes that kind of
/// edit **visible afterwards**: a rewrite that loses lines leaves a gap, a reordering shows as
/// out-of-order numbers, and a duplicated or spliced line repeats one.
///
/// Keyed by PATH so two sinks in one process (the session log and the `.error` breadcrumb, or a
/// child's own sink) each count from 1 — a single global counter would make a healthy file look
/// full of holes. The counter is per PROCESS: it starts again on the next run, exactly like the
/// pid-keyed file name.
///
/// **A poisoned lock is recovered, never unwrapped** (`PoisonError::into_inner`): a panic in one
/// writer must not turn every later debug line into a panic, because the sink exists to be the one
/// thing that never takes the session down.
fn next_sequence(path: &Path) -> u64 {
    static COUNTS: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    let counts = COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
    // The lock is held ONLY across the increment — never across the file write, so two threads
    // logging concurrently do not serialise their I/O on this counter.
    let mut guard = counts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let seen = guard.entry(path.to_path_buf()).or_insert(0);
    *seen += 1;
    *seen
}

/// Append one `<rfc3339-millis>Z [DEBUG] [#<n>] <message>` line to `path` (the observed line
/// shape, plus the #504 sequence number).
///
/// Append (`create(true).append(true)`). The parent directory is NOT
/// created here — a user-supplied `--debug-file` path is opened as given (its absence is the
/// observed startup failure); the caller creates the parent for Jack's own
/// default sink under the config home.
///
/// **Flushed per record (#292):** each call opens, writes the complete line with one `write_all`,
/// and closes. There is no buffered writer, so the record is on disk before this returns —
/// `--debug` exists because nothing was visible, and a buffer would reproduce that bug for every
/// line still held.
///
/// **The sequence number is taken only when the file opens (#504):** a write that fails takes no
/// number, so the counter never advances across a line that was never written — otherwise an
/// unrelated ENOSPC would look like a tampered log.
pub fn line(path: &Path, message: &str) -> std::io::Result<()> {
    // #386: the debug log carries session excerpts, so it is created owner-only and an existing
    // one is narrowed — the config home's 0700 is the directory guard, this restates it on the file.
    let mut file = jack_config::open_private_append(path)?;
    // One `write_all` per line: the provider's request thread and the agent loop log concurrently,
    // and an `O_APPEND` write of a complete line cannot interleave with another. (`write!` would
    // issue several writes — timestamp, marker, message — and two threads could weave them.)
    file.write_all(
        format!(
            "{} [DEBUG] [#{}] {}\n",
            jack_core::session::now_rfc3339_millis(),
            next_sequence(path),
            message
        )
        .as_bytes(),
    )
}

/// The `--debug` file sink (#292): installed process-wide at startup ([`jack_provider::debug`]),
/// so the provider transport and the agent loop write their lines to the same file the startup
/// line names.
///
/// **First-wins and never fatal:** installation never panics or swaps a sink (the registry is
/// first-wins), a write failure is dropped, and each record is line-flushed by [`line`] before
/// `log` returns — a debug log must never red a turn, and an in-memory buffer must never hide the
/// lines it exists to show.
///
/// **A dropped write is not a silent one (#473):** the first failure is latched in the registry
/// ([`jack_provider::debug::note_write_failure`]) and a one-time breadcrumb is written beside the
/// log ([`failure_path`]). Before this, an ENOSPC/EACCES/ENOENT made `--debug` go quiet for the
/// rest of the session with no evidence at all — the 2026-11-04 dogfood silence looked exactly
/// like a hung turn.
pub struct FileSink(PathBuf);

impl FileSink {
    /// A sink appending to `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl jack_provider::debug::DebugSink for FileSink {
    fn target(&self) -> Option<&Path> {
        Some(&self.0)
    }

    fn log(&self, message: &str) {
        if let Err(err) = line(&self.0, message) {
            // The turn is never failed and the line is still dropped, but the reason is kept for
            // the driver's one-time notice and written once beside the log.
            let detail = format!("{}: {err}", self.0.display());
            if jack_provider::debug::note_write_failure(detail.clone()) {
                let _ = line(
                    &failure_path(&self.0),
                    &format!("debug log is NOT being written: {detail}"),
                );
            }
        }
    }
}

/// Where a failed sink leaves its one-time breadcrumb: beside the log it could not write
/// (`<log>.error`). Best-effort — if the directory or filesystem itself is unavailable the
/// breadcrumb write fails too, and the registry latch is then the only signal.
#[must_use]
pub fn failure_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".error");
    PathBuf::from(name)
}

/// The interactive driver's one plain-language notice for a sink that has stopped writing (#473).
///
/// `None` when every debug write has succeeded, or when a previous turn already reported the
/// first failure. Taking it clears the latch, so a session shows the cause once.
///
/// Gated with its only caller (the interactive driver): a default build has no renderer to say
/// it on, and CI's `-D warnings` rejects the unused helper there.
#[cfg(feature = "tui")]
#[must_use]
pub fn write_failure_notice() -> Option<String> {
    jack_provider::debug::take_write_failure().map(|err| {
        format!("the --debug log is NOT being written ({err}) — diagnostic lines are being dropped")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::debug::DebugSink;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// The failed-write latch is process-wide, so the two tests that drive a real sink failure
    /// must not race each other for "the first failure" — which one wins would decide whether
    /// the breadcrumb is written.
    static FAILED_WRITE_TESTS: Mutex<()> = Mutex::new(());

    /// A unique scratch dir under the system temp dir (no `tempfile` dep).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-debug-{name}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn absent_case_has_no_sink() {
        let home = Path::new("/cfg");
        assert!(sink(None, None, home).is_none());
    }

    #[test]
    fn debug_file_wins_and_is_used_verbatim() {
        let home = Path::new("/cfg");
        let path = Path::new("/tmp/some/x.log");
        assert_eq!(sink(Some("api"), Some(path), home).as_deref(), Some(path));
    }

    #[test]
    fn debug_alone_writes_under_the_config_home() {
        let home = Path::new("/cfg");
        let got = sink(Some(""), None, home).expect("debug on -> a sink");
        assert_eq!(
            got,
            home.join("debug")
                .join(format!("jack-{}.txt", std::process::id()))
        );
    }

    #[test]
    fn line_appends_the_observed_shape() {
        let dir = scratch("shape");
        let path = dir.join("x.log");
        line(&path, "hello").unwrap();
        line(&path, "again").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2, "append, not truncate: {body:?}");
        for l in &lines {
            // `<rfc3339>Z [DEBUG] [#<n>] <msg>` — 24 chars of timestamp, the level marker, then
            // the #504 sequence number. `Z [DEBUG] ` stays CONTIGUOUS (the observed shape that
            // `tests/cli.rs` pins); the number goes after it.
            assert!(l.contains("Z [DEBUG] "), "line shape: {l:?}");
        }
        assert!(lines[0].ends_with("[DEBUG] [#1] hello"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("[DEBUG] [#2] again"), "{:?}", lines[1]);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- #504: the per-line sequence number ------------------------------------------------

    /// The `[#<n>]` number of every line in `body`, in file order.
    fn seq_column(body: &str) -> Vec<u64> {
        body.lines()
            .map(|l| {
                let (_, after) = l
                    .split_once("[DEBUG] [#")
                    .unwrap_or_else(|| panic!("no sequence field on line {l:?}"));
                after
                    .split(']')
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap_or_else(|e| panic!("bad sequence field on line {l:?}: {e}"))
            })
            .collect()
    }

    #[test]
    fn writes_number_1_to_n_and_keep_the_debug_marker() {
        let dir = scratch("seq");
        let path = dir.join("x.log");
        for i in 0..4 {
            line(&path, &format!("record {i}")).unwrap();
        }
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            seq_column(&body),
            [1, 2, 3, 4],
            "1-based and ascending: {body:?}"
        );
        // The parity marker must survive on EVERY line — `tests/cli.rs` pins `Z [DEBUG] `.
        for l in body.lines() {
            assert!(l.contains("Z [DEBUG] "), "line shape: {l:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_second_path_counts_from_1_again() {
        // Per PATH, not global: the session log and its `.error` breadcrumb share a process, and a
        // single counter would make a healthy file look full of holes.
        let dir = scratch("two-paths");
        let a = dir.join("a.log");
        let b = dir.join("b.log");
        line(&a, "a1").unwrap();
        line(&a, "a2").unwrap();
        line(&b, "b1").unwrap();
        line(&b, "b2").unwrap();
        assert_eq!(seq_column(&std::fs::read_to_string(&a).unwrap()), [1, 2]);
        assert_eq!(seq_column(&std::fs::read_to_string(&b).unwrap()), [1, 2]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_truncated_and_spliced_record_shows_its_gap() {
        // THE POINT OF THE FIELD: cut the file back to its first two lines and append a fabricated
        // line claiming to be number 5 — the hole is legible in the file alone.
        let dir = scratch("tamper");
        let path = dir.join("x.log");
        for i in 0..3 {
            line(&path, &format!("record {i}")).unwrap();
        }
        let body = std::fs::read_to_string(&path).unwrap();
        let kept: Vec<&str> = body.lines().take(2).collect();
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n2026-11-06T00:00:00.000Z [DEBUG] [#5] fabricated\n",
                kept[0], kept[1]
            ),
        )
        .unwrap();

        let edited = std::fs::read_to_string(&path).unwrap();
        let numbers = seq_column(&edited);
        assert_eq!(numbers, [1, 2, 5], "the gap is visible: {edited:?}");
        assert!(
            !numbers.windows(2).all(|w| w[1] == w[0] + 1),
            "a contiguous record is the only one that reads as intact — this one must read broken"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_write_takes_no_number() {
        // An OPEN failure consumes no number from that path's counter — otherwise an unrelated
        // ENOSPC would later look like a hole punched in the record. A DIRECTORY at the log path
        // makes `open` fail (EISDIR); removing it lets the same path succeed afterwards.
        let dir = scratch("no-number");
        let path = dir.join("x.log");
        std::fs::create_dir_all(&path).unwrap();
        assert!(line(&path, "refused").is_err(), "EISDIR must surface");
        std::fs::remove_dir(&path).unwrap();
        line(&path, "first real line").unwrap();
        assert_eq!(seq_column(&std::fs::read_to_string(&path).unwrap()), [1]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bad_parent_is_an_error_not_a_silent_no_op() {
        let dir = scratch("badparent");
        let path = dir.join("no-such-subdir").join("x.log");
        assert!(
            line(&path, "nope").is_err(),
            "a missing parent directory must surface as an error (the observed startup failure)"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- #292: the sink's disk contract -----------------------------------------------------

    #[test]
    fn file_sink_is_on_disk_before_log_returns() {
        // FLUSH PER RECORD (#292): read the bytes back immediately after `log` returns, with no
        // explicit flush/close and no in-memory view. If a buffered writer ever replaces the
        // open-write-close path, this goes RED instead of silently hiding the line.
        let dir = scratch("flush");
        let path = dir.join("x.log");
        FileSink::new(path.clone()).log("first record");
        let on_disk = std::fs::read_to_string(&path).expect("the record is already on disk");
        assert!(
            on_disk.contains("[DEBUG] [#1] first record"),
            "a record must be flushed before `log` returns: {on_disk:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_sink_swallows_a_write_failure() {
        // NEVER FATAL (#292): an unwritable destination must not panic or fail the caller — the
        // sink's own `log` returns `()`, and the error is dropped.
        let _serial = FAILED_WRITE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = scratch("fatal");
        let path = dir.join("no-such-subdir").join("x.log");
        FileSink::new(path).log("dropped, not fatal");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_write_failure_leaves_a_breadcrumb_beside_the_log() {
        // #473: never silent. A sink whose destination stops accepting writes must leave the
        // reason on disk, beside the log — this is the difference between "the turn hung" and
        // "the disk refused the line", which the 2026-11-04 dogfood silence could not tell apart.
        //
        // A DIRECTORY at the log path makes the append open fail (EISDIR) while its parent stays
        // writable, so the breadcrumb has somewhere real to land.
        let _serial = FAILED_WRITE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Start from "no failure seen": the latch is process-wide and an earlier test may have
        // latched one, in which case this write would (correctly) not write a second breadcrumb.
        let _ = jack_provider::debug::take_write_failure();
        let dir = scratch("breadcrumb");
        let path = dir.join("x.log");
        std::fs::create_dir_all(&path).unwrap();
        FileSink::new(path.clone()).log("dropped");

        let crumb = failure_path(&path);
        let body = std::fs::read_to_string(&crumb).unwrap_or_else(|e| {
            panic!(
                "a failed sink write must leave a breadcrumb at {}: {e}",
                crumb.display()
            )
        });
        assert!(
            body.contains("x.log") && body.contains("NOT being written"),
            "the breadcrumb must name the log and the failure: {body:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
