//! The session **read-ledger** — which files have been `Read` (issue #41).
//!
//! `Edit` and `Write` refuse to touch a file that has not been `Read` this session
//! (`docs/spec/tools/edit-write.md` §1). `ToolContext` carries no session state and tools are
//! reached through `&self`, so the ledger is a shared handle threaded into the filesystem
//! tools by [`default_set`](crate::default_set).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A shared, mutable set of file paths that have been `Read` this session.
pub type ReadLedger = Arc<Mutex<HashSet<PathBuf>>>;

/// A fresh, empty ledger.
#[must_use]
pub fn new_ledger() -> ReadLedger {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Record `path` as read. A poisoned lock is recovered (the set is trivial).
pub fn record(ledger: &ReadLedger, path: &std::path::Path) {
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(path.to_path_buf());
}

/// Whether `path` has been read this session.
#[must_use]
pub fn has(ledger: &ReadLedger, path: &std::path::Path) -> bool {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    guard.contains(path)
}
