//! # Debug mode and the debug-log sink (#165)
//!
//! `--debug [filter]` enables debug mode; `--debug-file <path>` writes the debug log to a
//! specific file (and implies debug mode). The reference's log line shape is
//! `<rfc3339-millis>Z [DEBUG] <message>`; Jack writes its own diagnostics in that shape.
//!
//! ## Observed contract (`docs/spec/core/observation-sweep-noninteractive.md` §3, #165)
//!
//! Observed by EXECUTION of the pinned reference (`claude-local` → `node dist/cli.mjs`, no
//! reference source read):
//!
//! * `--debug [filter]` — optional category filter (`-d, --debug [filter]`, e.g. `api,hooks`).
//!   With `--debug` alone the log is written to a FILE under the config home
//!   (`<home>/debug/<session>.txt`), **not** to stderr; stdout/stderr are unchanged.
//! * `--debug-file <path>` — writes the same `[DEBUG]` lines to `<path>` in **append** mode
//!   (create + append; a repeated run grows the file), and does **not** also print them to
//!   stderr. It implies debug mode. The reference does **not** create the parent directory.
//! * A **bad/unwritable `--debug-file` directory is an uncaught startup crash** — exit 1, stderr
//!   `Error: ENOENT: no such file or directory, open '<path>'` … `at …appendFileSync` …
//!   `Node.js v26.5.0`, no friendly diagnostic. Jack reproduces the OUTCOME (exit 1) with a named
//!   diagnostic instead of a stack trace (Jack's own error style; the crash-shape is the
//!   reference's defect, not a contract worth reproducing byte-for-byte).
//! * Neither flag (the **absent case**) — no debug output anywhere.
//!
//! ## Non-coverage
//!
//! Category filtering (the optional `[filter]`) is **deferred** (#165): the value is accepted and
//! recorded in the startup line, not applied to route messages.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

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

/// Append one `<rfc3339-millis>Z [DEBUG] <message>` line to `path` (the observed line shape).
///
/// Append (`create(true).append(true)`), matching the reference. The parent directory is NOT
/// created here — a user-supplied `--debug-file` path is opened as given, exactly as the reference
/// does (its absence is the observed startup failure); the caller creates the parent for Jack's own
/// default sink under the config home.
pub fn line(path: &Path, message: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(
        file,
        "{} [DEBUG] {}",
        jack_core::session::now_rfc3339_millis(),
        message
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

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
            // `<rfc3339>Z [DEBUG] <msg>` — 24 chars of timestamp then the level marker.
            assert!(l.contains("Z [DEBUG] "), "line shape: {l:?}");
        }
        assert!(lines[0].ends_with("[DEBUG] hello"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("[DEBUG] again"), "{:?}", lines[1]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bad_parent_is_an_error_not_a_silent_no_op() {
        let dir = scratch("badparent");
        let path = dir.join("no-such-subdir").join("x.log");
        assert!(
            line(&path, "nope").is_err(),
            "a missing parent directory must surface as an error (the reference's startup failure)"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
