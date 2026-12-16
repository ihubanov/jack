//! #342 — the `--dump-trust` / `--trust-workspace` surfaces must NAME a corrupt record and refuse,
//! never read it as "nothing is trusted" and never overwrite it.
//!
//! The record itself (canonical identity, symlinks, late-created dirs, atomic publish, the error
//! type) is graded in `src/trust.rs::trust_record_tests`. This file covers the two CALLERS whose
//! user-visible behaviour changed when `open` started returning its error.

use std::path::PathBuf;
use std::process::{Command, Output};

/// A scratch tree laid out like the conformance runner's `setup`: `cfg/`, `home/`, `cwd/`.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-342-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(root.join("cfg")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("cwd")).unwrap();
        Self { root }
    }

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    fn record(&self) -> PathBuf {
        self.cfg().join("trusted-workspaces.json")
    }

    fn jack(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(args)
            .current_dir(self.cwd())
            .env(jack_config::CONFIG_DIR_KEYS[0], self.cfg())
            .env("HOME", self.root.join("home"))
            .output()
            .expect("run jack")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A truncated array is exactly what the old non-atomic write left behind. `--dump-trust` must
/// print no verdict at all and exit non-zero with the record's path on stderr.
#[test]
fn a_corrupt_record_makes_dump_trust_refuse_and_name_the_file() {
    let scratch = Scratch::new("corrupt-dump");
    // The lost-update shape: a prefix of the JSON array, with no closing bracket.
    let corrupt = "[\"/a/workspace-that-was-trusted\"";
    std::fs::write(scratch.record(), corrupt).unwrap();

    let out = scratch.jack(&["--dump-trust"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a corrupt record must refuse, not answer: {}",
        text(&out.stderr)
    );
    assert!(
        text(&out.stdout).trim().is_empty(),
        "no trusted/untrusted verdict may be derived from a corrupt record: {}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).contains(&scratch.record().display().to_string()),
        "the error must name the corrupt record: {}",
        text(&out.stderr)
    );
}

/// `--trust-workspace` must not silently discard every other workspace's entry by overwriting a
/// record it could not read: it refuses, names the file, and leaves the bytes untouched.
#[test]
fn a_corrupt_record_makes_trust_workspace_refuse_without_overwriting() {
    let scratch = Scratch::new("corrupt-trust");
    let corrupt = "[\"/a/workspace-that-was-trusted\"";
    std::fs::write(scratch.record(), corrupt).unwrap();

    let out = scratch.jack(&["--trust-workspace"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "recording over a corrupt record must refuse: {}",
        text(&out.stderr)
    );
    assert!(
        text(&out.stderr).contains(&scratch.record().display().to_string()),
        "the error must name the corrupt record: {}",
        text(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(scratch.record()).unwrap(),
        corrupt,
        "a refused recording must leave the previous bytes intact"
    );
}

/// Control: a MISSING record is still a first run, not corruption.
#[test]
fn a_missing_record_still_reports_untrusted() {
    let scratch = Scratch::new("missing");
    let out = scratch.jack(&["--dump-trust"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a first run is not an error: {}",
        text(&out.stderr)
    );
    assert_eq!(text(&out.stdout).trim(), "untrusted");
}

/// The happy caller path publishes through temp+rename (no temp sibling survives) and reads back.
#[test]
fn trusting_publishes_the_record_atomically_and_reads_back() {
    let scratch = Scratch::new("trust-roundtrip");
    let out = scratch.jack(&["--trust-workspace"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "recording a fresh workspace must succeed: {}",
        text(&out.stderr)
    );
    assert!(scratch.record().is_file(), "the record must be written");

    let temps: Vec<PathBuf> = std::fs::read_dir(scratch.cfg())
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(".tmp."))
        })
        .collect();
    assert!(
        temps.is_empty(),
        "the publish must not leave temp files: {temps:?}"
    );

    let out = scratch.jack(&["--dump-trust"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "--dump-trust failed: {}",
        text(&out.stderr)
    );
    assert_eq!(text(&out.stdout).trim(), "trusted");
}
