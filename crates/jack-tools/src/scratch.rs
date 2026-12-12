//! The scratch-directory drop guard for this crate's tests (#900).
//!
//! The unit tests below `src/` each need a throwaway directory, and every one of them used to
//! `create_dir_all` a unique `jack-680-*` name in the temp dir and never remove it — so a suite run
//! leaked one entry per test into `$TMPDIR` on the PASS path as well as the failure one, and a
//! `cargo test --workspace` accumulated thousands.
//!
//! The removal is a `Drop`, not a call at the end of the test, so a panicking test is covered too.
//! That also means the guard must OUTLIVE the test body — bind it (`let dir = scratch("x")`) rather
//! than passing `&scratch("x")` in call position, which drops it at the end of the statement.
//!
//! `JACK_KEEP_SCRATCH=1` keeps the directory and prints the path, for the run where you want to go
//! and look at what a test produced. It is read at DROP time so it can be exported for the whole
//! run; the in-process [`ScratchDir::kept`] constructor is the override the acceptance gate needs
//! (unit tests share one process, so a test setting the variable for itself is racy).
//!
//! `Deref`/`AsRef<Path>` keep the call sites reading as a plain path.

use std::path::{Path, PathBuf};

/// Is `JACK_KEEP_SCRATCH` set to a truthy spelling?
fn keep_scratch() -> bool {
    match std::env::var("JACK_KEEP_SCRATCH") {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// A unique scratch directory owned by the test that made it, removed on drop (#900).
pub struct ScratchDir {
    path: PathBuf,
    /// Decided at construction for [`ScratchDir::kept`]; `JACK_KEEP_SCRATCH` is still consulted at
    /// drop time, so exporting it keeps every directory regardless of how it was made.
    keep: bool,
}

impl ScratchDir {
    /// A fresh unique directory under the temp dir whose leaf starts with `prefix`.
    pub fn scratch(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self { path, keep: false }
    }

    /// As [`ScratchDir::scratch`], but never removed — the `JACK_KEEP_SCRATCH` arm, decided here.
    pub fn kept(prefix: &str) -> Self {
        // Not `..Self::scratch(prefix)`: that is a move out of a `Drop` type, which the compiler
        // refuses. Overwriting the flag on a live value is what the guard wants anyway.
        let mut dir = Self::scratch(prefix);
        dir.keep = true;
        dir
    }

    /// The path, by reference.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if self.keep || keep_scratch() {
            jack_provider::diag::emit(&format!("jack: kept scratch dir {}", self.path.display()));
            return;
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A scratch FILE path owned by the test that named it, removed on drop (#900).
///
/// The file is NOT created here: callers write it themselves, so a test can still start from "the
/// path is absent" as well as from "the path holds X". Only the path is unique, and only the file
/// is removed — a test that turns the path into a directory tree uses [`ScratchDir`] instead.
pub struct ScratchFile {
    path: PathBuf,
}

impl ScratchFile {
    /// A unique path under the temp dir whose leaf starts with `prefix`. Nothing is created.
    ///
    /// The uniqueness suffix goes BEFORE the extension, never after the whole prefix: a test that
    /// needs `nb.ipynb` would otherwise get `nb.ipynb-1234-5678`, and a tool that picks its
    /// behaviour from the extension refuses that as "not a Jupyter notebook". So the prefix is
    /// split at its last dot and the suffix lands between stem and extension.
    pub fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let (stem, extension) = match prefix.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
            _ => (prefix, None),
        };
        let unique = format!("{stem}-{}-{nanos}", std::process::id());
        let leaf = match extension {
            Some(extension) => format!("{unique}.{extension}"),
            None => unique,
        };
        Self {
            path: std::env::temp_dir().join(leaf),
        }
    }

    /// A guard over a caller-chosen location, for a file that must sit in a specific tree (the
    /// debug sink, say) rather than directly in the temp dir.
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }
}

impl std::ops::Deref for ScratchFile {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        if keep_scratch() {
            jack_provider::diag::emit(&format!("jack: kept scratch file {}", self.path.display()));
            return;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
