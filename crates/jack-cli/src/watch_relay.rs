//! #764: the wake for a `WatchOutput` news verdict.
//!
//! A watch's supervisor deposits each verdict on its registry and then calls the notify closure the
//! session installed. Nothing about the deposit is a session concern, so this module is only the
//! session half: turn a *news* verdict into a report on the session's channel and then fire the
//! waker — in that order, for the reason [`crate::monitor_relay`]'s `deliver` gives: a driver woken
//! before the deposit finds an empty queue and starts a turn with nothing to narrate.
//!
//! `progress` and `ignore` never reach the channel (the issue's rule is that only
//! `needs-attention`, `done-*` and `stalled` wake anyone), but they are still visible through the
//! tool's own `status` action and the status surface's row.

use std::sync::Arc;

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{report_block, Watch, WatchVerdict as Verdict};

/// Build the closure [`jack_tools::WatchRegistry::with_notify`] wants.
///
/// `on_change` runs before the wake so a surface (the TUI's background-task panel) has repainted
/// with the settled row by the time anything acts on the report. Both are optional: `-p` has no
/// surface and a channel-only watcher is still useful (the report queues for the next turn).
pub fn notifier(
    reports: NotificationChannel,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Arc<dyn Fn(&Watch) + Send + Sync> {
    Arc::new(move |watch: &Watch| {
        // The supervisor notifies on every emitted outcome; only news is a wake.
        let Some(latest) = watch.latest() else {
            return;
        };
        if !latest.verdict.is_news() {
            if let Some(change) = &on_change {
                change();
            }
            return;
        }
        reports.notify(CompletionNotification {
            // A shell handle rather than a subagent one: a watch reports a *job's* output, and the
            // marker the fold prints has to name the right thing.
            handle: SpawnHandle::shell(watch.id().to_string(), watch.description().to_string()),
            report: report_block(watch),
            bound_note: None,
            is_error: latest.verdict == Verdict::DoneFailure,
            // `needs-attention` and `stalled` leave the watch armed, so they are updates; only a
            // `done-*` closes it. Reporting an attention line as terminal would release the
            // end-of-run predicate while the job was still printing.
            terminal: latest.verdict.is_terminal(),
            // #999: this report carries a SHELL job id, and the shell's own completion can report
            // the same id (see `shell_jobs::finished`). A hardcoded `false` let whichever path
            // landed second decide that the key had not ended the run, so the report un-defered its
            // batch and opened a turn of its own. Every path that reports a job id asks the mark.
            stopped_by_key: jack_graph::workers::stopped_run_held(watch.id()),
            brief: None,
        });
        if let Some(change) = &on_change {
            change();
        }
        // Deposited FIRST, woken SECOND.
        if let Some(wake) = &wake {
            wake();
        }
    })
}
