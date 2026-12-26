//! Workspace trust (#188).
//!
//! A **first-run trust decision per workspace**, persisted, with a refusal path that EXITS. Until
//! #188 `WorkspaceTrust::Untrusted` was unreachable in the shipped binary — every live path passed
//! `Trusted` unconditionally — so a `jack` launch in a freshly-cloned, untrusted repo would read,
//! edit and execute with nothing asked (capability present, safety surface absent; the fourth such
//! defect in two days, and the first where the missing surface is a *safety* gate).
//!
//! ## The policy: Untrusted REFUSES the session
//!
//! **Ruling (supervisor, under precedent — NOT the operator's):** `Untrusted` means **refuse the
//! session**. Not a reduced tool set, not read-only, not a prompt-per-call: the session exits
//! before a provider or a tool set is built, with a named reason and the one-line command that
//! records trust for that directory. A per-tool "what may an untrusted workspace do" matrix is
//! behaviour nobody observed; inventing it would be parity asserted without measurement. A hard
//! refusal needs no invented table and cannot be made vacuous.
//!
//! ## Ordering: trust resolves STRICTLY BEFORE the bypass flags
//!
//! Trust is a property of the **directory** (may this workspace be live at all); `--no-guardrails`
//! and `--permission-mode bypassPermissions` are properties of the **call**. Different axes, so
//! bypass must **not** lift the trust question: it can allow calls *inside a trusted workspace*, it
//! can never untrust a refusal. This module is consulted by `main` before either flag is used.
//!
//! ## What is observed and what is Jack's own
//!
//! **Observed**: the *shape* — a per-workspace boolean, a
//! first-run prompt with a default of **no**, and a persisted allow-list. **Jack's own design**:
//! the storage location (`<config-home>/trusted-workspaces.json`, via `jack-config`), the key
//! (`canonical workspace root`), and the prompt/refusal wording. The second does not borrow the
//! first's authority.
//!
//! ## The record's integrity (#342)
//!
//! The record is one JSON array shared by every workspace, so three properties are load-bearing:
//!
//! - **Atomic publish.** A new record is written to a sibling temp file (same directory, same
//!   filesystem), fsynced, closed, then `rename`d over the target. A reader never observes a
//!   partial file, and a failed write leaves the previous record intact.
//! - **A corrupt record FAILS LOUD.** An existing record that cannot be read or parsed is an
//!   error carrying its path — never an empty allow-list. Swallowing it would silently untrust
//!   every workspace with no message naming the file.
//! - **Canonical identity.** Trust is matched by `canonicalize`d path on both sides, so the same
//!   workspace reached through a symlink (or recorded before it existed, then read after) is one
//!   identity. Two different directories never compare equal.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use jack_perm::WorkspaceTrust;

/// The per-user trust record: an allow-list of canonical workspace roots under Jack's config home.
#[derive(Debug, Clone)]
pub(crate) struct TrustStore {
    path: PathBuf,
    trusted: Vec<String>,
}

/// An existing trust record that could not be read or parsed. The carried path is what makes the
/// failure actionable: the message NAMES the file, so a half-written record cannot masquerade as
/// "nothing is trusted" (#342).
#[derive(Debug)]
pub(crate) struct TrustRecordError {
    path: PathBuf,
    detail: String,
}

impl std::fmt::Display for TrustRecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.detail)
    }
}

impl std::error::Error for TrustRecordError {}

/// A workspace's canonical identity — the key trust is recorded and matched under.
///
/// `canonicalize` resolves symlinks, `.`/`..` and the platform's real spelling, so the same
/// directory reached through a different spelling resolves to one key. When it fails (the
/// directory does not exist yet), the fallback to the given spelling is **deliberate**: the entry
/// is stored as written, and [`TrustStore::trust_for`] canonicalises the *stored* entry on read,
/// so it matches as soon as that spelling exists. The fallback is safe because equality still
/// means either two equal canonical paths or two identical literal paths — two different existing
/// directories can never compare equal.
fn workspace_identity(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

impl TrustStore {
    /// Open the record under `config_home`.
    ///
    /// A **missing** record is an empty allow-list (first run — the safe default). An existing
    /// record that cannot be read or parsed is a [`TrustRecordError`] naming the file; it is never
    /// silently flattened to an empty list.
    pub(crate) fn open(config_home: &Path) -> Result<Self, TrustRecordError> {
        let path = config_home.join(jack_config::TRUST_RECORD_NAME);
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Vec<String>>(&text) {
                Ok(trusted) => Ok(Self { path, trusted }),
                Err(err) => Err(TrustRecordError {
                    path,
                    detail: format!("corrupt trust record (invalid JSON): {err}"),
                }),
            },
            // A MISSING record is a first run. But `read_to_string` also reports NotFound for a
            // dangling symlink at the record path — that entry is PRESENT and broken, so stat the
            // path before treating the absence as "never trusted anything".
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&path) {
                    Err(meta) if meta.kind() == ErrorKind::NotFound => Ok(Self {
                        path,
                        trusted: Vec::new(),
                    }),
                    _ => Err(TrustRecordError {
                        path,
                        detail: err.to_string(),
                    }),
                }
            }
            Err(err) => Err(TrustRecordError {
                path,
                detail: err.to_string(),
            }),
        }
    }

    /// The resolved posture for `cwd`. `Trusted` iff its canonical identity is recorded.
    ///
    /// Recorded entries are canonicalised on read as well as the query, which is what lets an
    /// entry stored before its directory existed match once it does.
    pub(crate) fn trust_for(&self, cwd: &Path) -> WorkspaceTrust {
        let key = workspace_identity(cwd);
        if self
            .trusted
            .iter()
            .any(|entry| workspace_identity(Path::new(entry)) == key)
        {
            WorkspaceTrust::Trusted
        } else {
            WorkspaceTrust::Untrusted
        }
    }

    /// Record `cwd` as trusted and persist atomically. Returns the record path.
    pub(crate) fn record(&mut self, cwd: &Path) -> std::io::Result<PathBuf> {
        let key = workspace_identity(cwd);
        if !self
            .trusted
            .iter()
            .any(|entry| workspace_identity(Path::new(entry)) == key)
        {
            self.trusted.push(key.to_string_lossy().into_owned());
            self.trusted.sort();
            self.trusted.dedup();
        }
        if let Some(parent) = self.path.parent() {
            // #386: the record's parent is the config home; create it through the ONE choke point.
            let privacy = jack_config::ensure_private_config_home(parent)?;
            jack_config::report_tightened(privacy, parent);
        }
        let body = serde_json::to_string_pretty(&self.trusted)?;
        write_atomically(&self.path, body.as_bytes())?;
        Ok(self.path.clone())
    }
}

/// A per-process sequence for temp-file names; combined with the pid it is unique among the
/// writers that can race on one record.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Publish `body` at `path` atomically: write a sibling temp file, fsync it, close it, then
/// `rename` it over the target. The temp file lives in the TARGET's directory so the rename cannot
/// cross a filesystem boundary (#342).
///
/// `pub(crate)` since #160: the plugin lockfile writer needs the same publish guarantee, and two
/// atomic-write implementations is how one of them ends up not being atomic.
pub(crate) fn write_atomically(path: &Path, body: &[u8]) -> std::io::Result<()> {
    // #929 layer B: the workspace trust record is Jack's OWN write, so a shell call it lands beside
    // must not be reported as the model having gone round the operator. The record is rebuilt from
    // the in-memory set rather than re-read, so what this write was based on is that set's source —
    // passed as `None`, which makes a whole-file replacement rather than a merge (#929 point 7).
    jack_config::note_own_write(path, None, body);
    write_atomically_with(path, body, rename_over)
}

/// The production publish step, named so it coerces cleanly to the helper's closure parameter.
fn rename_over(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

/// [`write_atomically`] with an injectable `rename`, so the failed-publish arm is deterministic in
/// tests (the real call passes [`std::fs::rename`]). Every failure path removes the temp file; the
/// target is touched only by `rename`, so a failure leaves the previous record intact.
fn write_atomically_with(
    path: &Path,
    body: &[u8],
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let (temp, mut file) = create_temp_sibling(parent, path)?;
    let written = file
        .write_all(body)
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    drop(file); // close before publishing so the renamed file is complete on every platform
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    if let Err(err) = rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    sync_directory(parent);
    Ok(())
}

/// Create a uniquely named temp file beside `target` (same directory, `create_new` so a racing
/// writer cannot share it).
fn create_temp_sibling(parent: &Path, target: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let stem = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "trust-record".to_string());
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.tmp.{}.{seq}", std::process::id()));
        // #386: the record's temp file is Jack's own, so it is born 0600 whatever the umask — and
        // `rename` carries that mode onto the record itself.
        match jack_config::open_private_new(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "could not create a unique temp file beside the trust record",
    ))
}

/// Best-effort durability for the directory entry after a successful rename. Ignored: the record
/// is already published, and a platform that cannot open/sync a directory must not turn success
/// into an error.
fn sync_directory(parent: &Path) {
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

/// The refusal text for an untrusted workspace: **loud, named, and actionable** — never empty, the
/// #185/#193 lesson (a silent-success path cost a false "the release is broken" reading). It names
/// the directory, says what is refused, and gives the one-line command that records trust.
/// Gated on the features that run a live session, matching `workspace_trust` in `main` — its only
/// caller is behind the same cfg, and `cargo clippy --all-targets -- -D warnings` refuses dead code
/// in the bin target. The `test` arm keeps the property test below compiling with no features on.
#[cfg(any(feature = "live-transport", feature = "tui", test))]
#[must_use]
pub(crate) fn refusal(cwd: &Path) -> String {
    format!(
        "jack: this directory is not recorded as trusted: {}\n\
         jack: refusing to start a session here — no provider or tool set is built until it is trusted.\n\
         jack: to trust it and continue, run: cd {} && jack --trust-workspace",
        cwd.display(),
        cwd.display()
    )
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    /// The refusal's whole value is being loud, named and actionable (#185/#193). That was asserted
    /// by nobody — the function had no test and no caller outside a feature-gated path, which is
    /// how it reached CI as dead code. Assert the PROPERTIES, not the prose, so the wording stays
    /// the author's to change.
    #[test]
    fn the_refusal_names_the_directory_and_the_command_that_fixes_it() {
        let text = refusal(Path::new("/tmp/not-trusted-xyz"));
        assert!(!text.trim().is_empty(), "a silent refusal is a #193");
        assert!(
            text.contains("/tmp/not-trusted-xyz"),
            "the refusal must name the directory it refused:\n{text}"
        );
        assert!(
            text.contains("--trust-workspace"),
            "the refusal must name the one-line command that resolves it:\n{text}"
        );
        assert!(
            text.to_lowercase().contains("refus"),
            "the refusal must say that it refused, not merely describe a state:\n{text}"
        );
    }
}

#[cfg(test)]
mod trust_record_tests {
    use super::*;

    /// A unique scratch tree, removed on drop. One tag per test so the suite runs in parallel.
    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("jack-342-trust-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("create scratch dir");
            Self { root }
        }

        fn path(&self) -> &Path {
            &self.root
        }

        /// A config home inside the scratch tree, created if needed.
        fn config_home(&self) -> PathBuf {
            let home = self.root.join("config");
            std::fs::create_dir_all(&home).expect("create config home");
            home
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn record_path(home: &Path) -> PathBuf {
        home.join(jack_config::TRUST_RECORD_NAME)
    }

    fn sibling_temps(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".tmp."))
            })
            .collect()
    }

    /// The same workspace reached through a symlink is ONE identity, in both directions. Control:
    /// a different directory in the same tree stays untrusted.
    #[cfg(unix)]
    #[test]
    fn a_workspace_reached_through_a_symlink_is_one_identity() {
        let scratch = Scratch::new("symlink");
        let real = scratch.path().join("real-workspace");
        std::fs::create_dir_all(&real).expect("real dir");
        let link = scratch.path().join("link-workspace");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let other = scratch.path().join("other-workspace");
        std::fs::create_dir_all(&other).expect("other dir");

        // Recorded via the real path, decided through the symlink.
        let home = scratch.config_home();
        let mut store = TrustStore::open(&home).expect("a fresh home has no record");
        store.record(&real).expect("record the real path");
        let store = TrustStore::open(&home).expect("readable record");
        assert_eq!(store.trust_for(&link), WorkspaceTrust::Trusted);
        assert_eq!(store.trust_for(&other), WorkspaceTrust::Untrusted);

        // ...and the reverse: recorded through the symlink, decided via the real path.
        let reverse_home = scratch.path().join("config-reverse");
        let mut store = TrustStore::open(&reverse_home).expect("a fresh home has no record");
        store.record(&link).expect("record the symlink");
        let store = TrustStore::open(&reverse_home).expect("readable record");
        assert_eq!(store.trust_for(&real), WorkspaceTrust::Trusted);
        assert_eq!(store.trust_for(&other), WorkspaceTrust::Untrusted);
    }

    /// A directory recorded before it existed resolves to the same canonical identity once it
    /// exists — even when the recorded spelling was non-canonical at record time.
    #[test]
    fn a_directory_recorded_before_it_existed_matches_once_it_exists() {
        let scratch = Scratch::new("late-created");
        let home = scratch.config_home();
        let late = scratch.path().join("late-workspace");
        // A spelling that cannot resolve while the directory is absent.
        let spelling = scratch.path().join("late-workspace/../late-workspace");
        assert!(!late.exists());

        let mut store = TrustStore::open(&home).expect("a fresh home has no record");
        store
            .record(&spelling)
            .expect("record a path that does not exist yet");
        // Record time cannot canonicalise, so the literal spelling is what was persisted.
        let written = std::fs::read_to_string(record_path(&home)).expect("record body");
        assert!(
            written.contains("late-workspace"),
            "the entry keeps the only identity available at record time: {written}"
        );

        std::fs::create_dir_all(&late).expect("create the directory later");
        let store = TrustStore::open(&home).expect("readable record");
        assert_eq!(store.trust_for(&late), WorkspaceTrust::Trusted);
        assert_eq!(store.trust_for(&spelling), WorkspaceTrust::Trusted);
    }

    /// A truncated record (the lost-update shape) is a named error, never an empty allow-list.
    #[test]
    fn a_corrupt_record_is_an_error_naming_the_file() {
        let scratch = Scratch::new("corrupt");
        let home = scratch.config_home();
        let record = record_path(&home);
        // A prefix of the JSON array: exactly what a truncated write leaves behind.
        std::fs::write(&record, "[\"/a/workspace-that-was-trusted\"").expect("truncated record");

        let err = TrustStore::open(&home).expect_err("a corrupt record must not read as empty");
        let message = err.to_string();
        assert!(
            message.contains(&record.display().to_string()),
            "the error must name the corrupt file: {message}"
        );
        assert!(
            message.contains("corrupt"),
            "the error must say the record is corrupt: {message}"
        );
    }

    /// An unreadable-but-present record (invalid UTF-8 here) is likewise named, not swallowed.
    #[test]
    fn an_unreadable_record_is_an_error_naming_the_file() {
        let scratch = Scratch::new("unreadable");
        let home = scratch.config_home();
        let record = record_path(&home);
        std::fs::write(&record, [0xff, 0xfe, 0xfd]).expect("unreadable record");

        let err = TrustStore::open(&home).expect_err("invalid UTF-8 is not an empty record");
        assert!(
            err.to_string().contains(&record.display().to_string()),
            "the error must name the unreadable file: {err}"
        );
    }

    /// A record path that EXISTS but cannot be followed (a dangling symlink) is present-and-broken,
    /// not a first run: it is named like any other unreadable record.
    #[cfg(unix)]
    #[test]
    fn a_dangling_record_symlink_is_an_error_naming_the_file() {
        let scratch = Scratch::new("dangling");
        let home = scratch.config_home();
        let record = record_path(&home);
        std::os::unix::fs::symlink(scratch.path().join("missing-target"), &record)
            .expect("dangling symlink");

        let err = TrustStore::open(&home).expect_err("a broken record path is not an empty record");
        assert!(
            err.to_string().contains(&record.display().to_string()),
            "the error must name the broken record path: {err}"
        );
    }

    /// The control: a MISSING record is still a first run, not an error.
    #[test]
    fn a_missing_record_is_an_empty_allow_list() {
        let scratch = Scratch::new("missing");
        let home = scratch.config_home();
        let store = TrustStore::open(&home).expect("a missing record is not an error");
        assert_eq!(
            store.trust_for(&scratch.path().join("workspace")),
            WorkspaceTrust::Untrusted
        );
    }

    /// A successful publish is complete at the target and leaves no temp sibling behind.
    #[test]
    fn an_atomic_publish_leaves_only_the_completed_record() {
        let scratch = Scratch::new("atomic-publish");
        let target = scratch.path().join("trusted-workspaces.json");
        std::fs::write(&target, "previous\n").expect("previous record");

        write_atomically(&target, b"completed").expect("publish");
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "completed\n"
        );
        assert!(
            sibling_temps(scratch.path()).is_empty(),
            "a publish must not leave temp files: {:?}",
            sibling_temps(scratch.path())
        );
    }

    /// A failed publish leaves the previous record intact and removes its temp file — the
    /// lost-update/truncation shape cannot occur.
    #[test]
    fn a_failed_publish_leaves_the_previous_record_intact() {
        let scratch = Scratch::new("atomic-failure");
        let target = scratch.path().join("trusted-workspaces.json");
        std::fs::write(&target, "previous\n").expect("previous record");

        let err = write_atomically_with(&target, b"completed", |_temp, _target| {
            Err(std::io::Error::other("injected rename failure"))
        })
        .expect_err("the injected rename fails");
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert_eq!(
            std::fs::read_to_string(&target).expect("previous record survives"),
            "previous\n"
        );
        assert!(
            sibling_temps(scratch.path()).is_empty(),
            "a failed publish must remove its temp file"
        );
    }

    /// `record` goes through the atomic helper: no temp file survives a real recording.
    #[test]
    fn recording_publishes_atomically() {
        let scratch = Scratch::new("atomic-record");
        let home = scratch.config_home();
        let workspace = scratch.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");

        let mut store = TrustStore::open(&home).expect("a fresh home has no record");
        let written = store.record(&workspace).expect("record");
        assert_eq!(written, record_path(&home));
        assert!(record_path(&home).is_file());
        assert!(
            sibling_temps(&home).is_empty(),
            "record must publish via temp+rename (no temp left): {:?}",
            sibling_temps(&home)
        );
    }
}
