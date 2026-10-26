//! Shared fixtures for `cfg(test)` code (#327).
//!
//! `jack_provider::debug` is a process-wide, **first-wins** sink. Every unit test in this crate
//! that needs log lines therefore has to share one installer: two independent `Once`s would race,
//! and the loser's `install` returns `false` (the seam's contract). This module owns that single
//! install and the file the sink writes.

use std::path::PathBuf;
use std::sync::Arc;

/// A disk-backed debug sink. Assertions read the bytes back from disk, so a buffering regression
/// in a sink goes RED rather than passing on an in-memory view.
struct FileSink(PathBuf);

impl jack_provider::debug::DebugSink for FileSink {
    fn log(&self, message: &str) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
        {
            let _ = file.write_all(format!("{message}\n").as_bytes());
        }
    }
}

/// Install the shared sink once and return its file.
///
/// The file is never removed after the install: a later test must see the lines an earlier one
/// wrote.
pub(crate) fn install_debug_sink() -> PathBuf {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    let path = std::env::temp_dir().join(format!("jack-core-debug-{}.log", std::process::id()));
    INSTALL.call_once(|| {
        let _ = std::fs::remove_file(&path);
        assert!(
            jack_provider::debug::install(Arc::new(FileSink(path.clone()))),
            "the first install of the process-wide sink wins"
        );
    });
    path
}
