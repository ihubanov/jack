//! The `Monitor` tool's session sink (#431) — where a monitored script's output becomes a wake.
//!
//! `jack-tools` owns *how* a script is started; this owns *what the session does with its output*.
//! The seam is [`jack_tools::MonitorSink`], and the one implementation here is shared by both live
//! launches (the `-p` turn and the interactive session) so the two cannot relay differently.
//!
//! ## Why the report channel is the destination
//!
//! A monitor window is **not** a subagent report, but it must reach the lead by the same route.
//! Both drivers already relay everything on their [`NotificationChannel`] without the user
//! prompting — `-p` in `relay_background`, the interactive loop in its relay arm — so depositing a
//! window there reuses ONE tested wake path instead of adding a second notification system with
//! its own timing and its own coalescing.
//!
//! ## Why the wake is separate from the queue
//!
//! Depositing is not waking: the interactive driver's idle loop selects on a keystroke, the
//! sub-agent tree, and one `Notify` — nothing polls the channel. So a window that is only deposited
//! waits for the user to type, which is the opposite of "wake me while it is still running". The
//! caller therefore passes the same waker its driver already listens on, and this sink fires it
//! after the deposit.
//!
//! ## What this deliberately does NOT do
//!
//! It registers nothing on [`TaskRegistry`]. `StopWorker` stops a *worker* by setting a token its
//! agent polls at loop boundaries, and a monitor is a detached shell that never polls one — an
//! entry here would show a row that the stop key cannot stop. It would also make `-p`'s end-of-run
//! wait (`relay_background`, which loops while `TaskRegistry::running() > 0` under an unbounded
//! default deadline) hold the process open for the script's whole life, up to `timeoutSeconds`.
//! A monitor is bounded by [`MonitorTool`]'s own `timeoutSeconds`, which is the control the
//! capture documents.

use std::path::PathBuf;
use std::sync::Arc;

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{MonitorEvent, MonitorJob, MonitorSink};

/// How one monitor event reads to the lead once it is folded into its context.
///
/// The label and the ending are on the first line, so a folded window is attributable without
/// reading the body; the body is the script's own bytes, unmodified — an `until` loop that prints
/// once is the documented pattern, and rewriting that text would break it.
fn render(job_description: &str, event: &MonitorEvent) -> String {
    let ending = match event.exit {
        Some(exit) => format!(" finished: {}", exit.describe()),
        None => " output".to_string(),
    };
    let path = event.output_path.display();
    if event.output.is_empty() {
        format!("[monitor \"{job_description}\"{ending}] full output: {path}")
    } else {
        format!(
            "[monitor \"{job_description}\"{ending}]\n{}\nfull output: {path}",
            event.output.trim_end_matches('\n')
        )
    }
}

/// The session's monitor sink: it places job logs and relays windows onto the report channel.
///
/// Cheap to clone; each clone shares the same channel and the same waker, which is the point — the
/// tool holds one, and a test holds another to observe the same relay.
#[derive(Clone)]
pub struct MonitorRelay {
    dir: PathBuf,
    reports: NotificationChannel,
    /// The driver's own waker, fired after each deposit. `None` means the driver polls (or relays
    /// only when its turn settles), so there is nothing to wake.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl std::fmt::Debug for MonitorRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorRelay")
            .field("dir", &self.dir)
            .field("wakes", &self.wake.is_some())
            .finish_non_exhaustive()
    }
}

impl MonitorRelay {
    /// A sink writing this session's logs under `config_home` and relaying onto `reports`.
    ///
    /// `wake` is the driver's own waker (`TaskRegistry::on_change`'s callback, or the interactive
    /// loop's `Notify`); pass `None` where the driver lets its turn settle before relaying, as `-p`
    /// does. See the module docs for why this is not a registry entry.
    #[must_use]
    pub fn new(
        config_home: &std::path::Path,
        session_id: &str,
        reports: NotificationChannel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            dir: jack_tools::session_output_dir(config_home, session_id),
            reports,
            wake,
        }
    }
}

impl MonitorSink for MonitorRelay {
    fn output_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn started(&self, _job: MonitorJob) {
        // Nothing to wake: nothing has printed yet, and the tool result already tells the lead the
        // job started (with its id and log path).
    }

    fn event(&self, event: MonitorEvent) {
        self.reports.notify(CompletionNotification {
            handle: SpawnHandle::new(event.id.clone(), event.description.clone()),
            report: render(&event.description, &event),
            is_error: event.exit.is_some_and(|exit| exit.is_error()),
            // #463: a window (`exit: None`) is progress; only the event that carries the exit
            // closes the watch. Folding a window as `completed` told the lead the job was over
            // while the script was still printing.
            terminal: event.exit.is_some(),
        });
        // Deposited FIRST, woken SECOND: the driver's wake must observe a non-empty queue, or the
        // relay turn it starts would find nothing to narrate.
        if let Some(wake) = &self.wake {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn event(
        description: &str,
        output: &str,
        exit: Option<jack_tools::MonitorExit>,
    ) -> MonitorEvent {
        MonitorEvent {
            id: "monitor-1".to_string(),
            description: description.to_string(),
            command: "echo hi".to_string(),
            output: output.to_string(),
            output_path: PathBuf::from("/tmp/jobs/monitor-1.log"),
            exit,
        }
    }

    /// A window is attributable and keeps the script's bytes; the terminal event says how it ended.
    /// This is what the lead actually reads, so it is asserted rather than assumed.
    #[test]
    fn a_window_names_the_job_and_keeps_the_scripts_bytes() {
        let text = render(
            "tail the deploy log",
            &event("tail the deploy log", "line one\nline two\n", None),
        );
        assert!(
            text.starts_with("[monitor \"tail the deploy log\""),
            "{text}"
        );
        assert!(text.contains("line one\nline two"), "{text}");
        assert!(!text.contains("line two\n\n"), "the tail newline is folded");
        assert!(text.contains("/tmp/jobs/monitor-1.log"), "{text}");
    }

    #[test]
    fn the_terminal_event_states_the_ending() {
        let done = render(
            "wait for ready",
            &event(
                "wait for ready",
                "",
                Some(jack_tools::MonitorExit::Exited(Some(0))),
            ),
        );
        assert!(done.contains("finished: exit code 0"), "{done}");
        let failed = render(
            "wait for ready",
            &event(
                "wait for ready",
                "",
                Some(jack_tools::MonitorExit::TimedOut(60)),
            ),
        );
        assert!(failed.contains("finished: killed after 60s"), "{failed}");
    }

    /// The relay deposits on the channel the driver already relays — one window, one report — and
    /// it fires the driver's waker so an idle loop stops waiting.
    #[test]
    fn a_window_reaches_the_channel_and_fires_the_drivers_wake() {
        let reports = NotificationChannel::new();
        let woken = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&woken);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || flag.store(true, Ordering::SeqCst))),
        );
        assert!(reports.is_empty(), "the channel starts empty");
        relay.event(event("watch", "READY-431\n", None));
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 1, "the window was deposited exactly once");
        assert!(woken.load(Ordering::SeqCst), "the driver was woken");
    }

    /// A turn that is still running must not be interrupted by a wake it cannot service; a sink
    /// given no waker still deposits, so a settling driver finds the window.
    #[test]
    fn without_a_waker_the_window_still_lands_on_the_channel() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event("watch", "hi\n", None));
        assert_eq!(reports.drain().len(), 1);
    }

    /// A failure is marked as one, so the fold says "failed" rather than "completed".
    #[test]
    fn a_failed_monitor_is_marked_as_an_error() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::TimedOut(5)),
        ));
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 1);
        assert!(deposited[0].is_error, "a failure reads as one");
    }

    /// #463: a mid-stream window is NOT a completion.
    ///
    /// The fold renders every report on the report channel with a terminal status word
    /// (`completed`/`failed`), because every other producer on it (a subagent, a background
    /// shell) reports exactly once, on exit. A monitor is the one producer that reports while
    /// the job is still running, so folding a window as "completed" told the lead the watch had
    /// ended on its first sample — the lead stopped waiting for the terminal event while the
    /// script kept printing (the observed #463 shape: six watches, none watched to the end).
    /// The window's own body already says `output`; the folded status must agree.
    #[test]
    fn a_mid_stream_window_is_not_folded_as_a_completed_job() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event("watch the pipeline", "sample one\n", None));
        let pending = reports.drain();
        assert_eq!(pending.len(), 1, "the window was deposited");
        let folded = pending[0].render();
        assert!(
            !folded.contains("completed"),
            "a mid-stream window must not read as a completion (#463): {folded}"
        );
    }

    /// The terminal event still says the job ended — the fix must not turn every report into a
    /// progress note. A clean exit is `completed`; the status word is what closes the watch.
    #[test]
    fn the_terminal_event_is_still_folded_as_a_completed_job() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event(
            "watch the pipeline",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        let pending = reports.drain();
        assert_eq!(pending.len(), 1, "the terminal event was deposited");
        let folded = pending[0].render();
        assert!(
            folded.contains("completed"),
            "the terminal event closes the watch as completed: {folded}"
        );
        assert!(
            folded.contains("finished: exit code 0"),
            "the terminal event states how it ended: {folded}"
        );
    }

    /// The job log lives under this session's own directory, so two sessions never share a file.
    #[test]
    fn the_output_dir_is_the_sessions_own() {
        let relay = MonitorRelay::new(
            &std::path::PathBuf::from("/cfg"),
            "sess-1",
            NotificationChannel::new(),
            None,
        );
        assert_eq!(relay.output_dir(), PathBuf::from("/cfg/monitor/sess-1"));
    }
}
