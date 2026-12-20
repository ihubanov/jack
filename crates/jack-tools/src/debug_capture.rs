//! The `--debug` capture the jack-tools test binary shares (#491, #668).
//!
//! `jack_provider::debug::install` is process-wide and **first-wins**, so two test modules that
//! each installed a sink would race: the first to run would own the log and the other's assertion
//! would read an empty capture. So one sink, installed once behind a `OnceLock`, shared by every
//! row that reads the log — and each row selects its OWN lines (by job id, or by its own call
//! context), because the capture is cumulative.

use std::sync::{Arc, Mutex};

/// One captured `--debug` line per `log` call.
#[derive(Default)]
pub(crate) struct Capture(Mutex<Vec<String>>);

impl Capture {
    /// A snapshot of everything logged so far.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.0.lock().map(|lines| lines.clone()).unwrap_or_default()
    }
}

impl jack_provider::debug::DebugSink for Capture {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

/// The one debug sink this test binary installs, installed on first use.
pub(crate) fn debug_capture() -> Arc<Capture> {
    static CAPTURE: std::sync::OnceLock<Arc<Capture>> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let capture = Arc::new(Capture::default());
            assert!(
                jack_provider::debug::install(capture.clone()),
                "the jack-tools test binary installs the debug sink exactly once"
            );
            capture
        })
        .clone()
}

/// Wait until the capture holds a line carrying every needle, or the bound expires.
///
/// The lifecycle lines are written from the sampler thread, so a reader waits rather than
/// assuming the log has caught up. Returns whether a line was seen, so a caller asserts on
/// that instead of on a snapshot that may still be short.
pub(crate) fn wait_for_line(
    capture: &Capture,
    needles: &[String],
    bound: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + bound;
    loop {
        if capture
            .lines()
            .iter()
            .any(|line| needles.iter().all(|needle| line.contains(needle.as_str())))
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
