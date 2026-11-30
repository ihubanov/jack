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
//! wait (the inline loop in `crates/jack-cli/src/turn.rs`, which turns over while
//! `TaskRegistry::running() > 0`) hold the process open for the script's whole life, up to
//! `timeoutSeconds`. A monitor is bounded by [`MonitorTool`]'s own `timeoutSeconds`, which is the
//! control the capture documents.
//!
//! ## The pending count (#467)
//!
//! Because of that, `TaskRegistry::running()` is `0` for a live monitor, and `-p`'s end-of-run wait
//! used to see "nothing to wait for" and exit the instant its turn settled — killing the script
//! *and* the promise the tool result had just made ("You will be woken with its output as it
//! prints, and once more when it exits"). A wake alone could not fix that: the loop never reaches
//! its wait if the predicate is already false.
//!
//! So the sink also counts what it is watching: [`PendingMonitors`] goes up in
//! [`MonitorSink::started`] and down on the event that carries an exit. `-p` folds that count into
//! its end-of-run predicate. Unlike a registry entry it is not a stop handle — it is a *liveness*
//! fact, and it is bounded by the same `timeoutSeconds` the capture already documents: `started`
//! fires only after a successful spawn, and every sampler path ends in an event whose `exit` is
//! `Some`, so the count returns to zero on its own.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{LiveWatch, MonitorEvent, MonitorJob, MonitorSink};

/// One watch this session is still running (#471), as the sink holds it.
///
/// Not a registry entry (see the module docs): it carries the watch's own process group, which is
/// what a stop signals, and the instant it was armed, which is what the model-facing live set
/// reports as an age. The registry lives here in the sink so the tool, the TUI count and the stop
/// path all read ONE set.
struct LiveEntry {
    id: String,
    description: String,
    command: String,
    process_group: Option<u32>,
    armed: Instant,
}

/// How many monitors this session is still watching (#467).
///
/// Shared by the sink that increments it and the driver whose end-of-run predicate reads it, which
/// is why it is a handle and not a field. See the module docs for why this is not a registry entry.
#[derive(Clone, Debug, Default)]
pub struct PendingMonitors(Arc<AtomicUsize>);

impl PendingMonitors {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monitors still running. `0` means nothing here is holding the driver open.
    #[must_use]
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    fn started(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    /// Decrement, saturating: a terminal event for a job whose `started` was never seen (a sink
    /// constructed mid-flight, as every test below does) must not wrap to `usize::MAX` and hold the
    /// driver open forever.
    ///
    /// `fetch_update` is deprecated in favour of `Atomic::try_update`, but that spelling is still
    /// UNSTABLE on this workspace's declared floor — rustc 1.86 rejects it with E0658
    /// (`atomic_try_update`) — and this module compiles unconditionally, so `msrv-floor` builds it
    /// there. `fetch_update` is the only spelling that compiles at BOTH ends, so the deprecation is
    /// expected here and suppressed at this item rather than followed into an unstable API, which
    /// would trade a lint for a broken MSRV promise. Revisit when the declared floor passes the
    /// rename.
    #[allow(deprecated)]
    fn finished(&self) {
        let _ = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_sub(1))
            });
    }
}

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
    /// The driver's own waker, fired after each deposit. Both live launches pass one, so a deposit
    /// wakes its wait instead of waiting for a prompt; `None` is a test or embedder shape, and the
    /// window is still deposited.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// #467: what this session is still watching, so a driver whose predicate is otherwise "nothing
    /// is running" can see a live monitor. Counted here, not registered on `TaskRegistry`.
    pending: PendingMonitors,
    /// #471: the watches themselves, so the model can be told what is live, a duplicate can be
    /// replaced instead of doubled, and the session (Ctrl-K) can stop them by process group.
    live: Arc<Mutex<Vec<LiveEntry>>>,
    /// #471: fired with the live watches whenever the set changes, so the TUI's status row can show
    /// how many without polling. `None` where the driver has no renderer to tell (`-p`).
    ///
    /// #617 carries the watches THEMSELVES, not a bare count: the background-task panel lists a
    /// watch under the `description` it was armed with, and a count and a list pushed as two
    /// separate reads could disagree about a watch that ended between them. A caller that wants
    /// only the figure takes `watches.len()` — one snapshot, so the figure and the list can never
    /// describe different sets.
    on_change: Option<Arc<dyn Fn(Vec<LiveWatch>) + Send + Sync>>,
}

impl std::fmt::Debug for MonitorRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorRelay")
            .field("dir", &self.dir)
            .field("wakes", &self.wake.is_some())
            .field("pending", &self.pending.count())
            .field(
                "live",
                &self.live.lock().map(|live| live.len()).unwrap_or(0),
            )
            .finish_non_exhaustive()
    }
}

impl MonitorRelay {
    /// A sink writing this session's logs under `config_home` and relaying onto `reports`.
    ///
    /// `wake` is the driver's own waker (`TaskRegistry::on_change`'s callback, or the interactive
    /// loop's `Notify`). Both live launches pass a real one — `-p` through [`Self::new_counting`],
    /// which also shares the pending count — so `None` is only for a test or an embedder that
    /// drains the channel on its own. See the module docs for why this is not a registry entry.
    #[must_use]
    pub fn new(
        config_home: &std::path::Path,
        session_id: &str,
        reports: NotificationChannel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self::new_counting(
            config_home,
            session_id,
            reports,
            wake,
            PendingMonitors::new(),
        )
    }

    /// The same sink, sharing a [`PendingMonitors`] the caller also reads.
    ///
    /// `-p` uses this: it hands one handle to the sink and folds [`PendingMonitors::count`] into
    /// its end-of-run predicate, so a live watch holds the process open (#467). The interactive
    /// driver passes the waker instead and needs no count.
    #[must_use]
    pub fn new_counting(
        config_home: &std::path::Path,
        session_id: &str,
        reports: NotificationChannel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
        pending: PendingMonitors,
    ) -> Self {
        Self {
            dir: jack_tools::session_output_dir(config_home, session_id),
            reports,
            wake,
            pending,
            live: Arc::new(Mutex::new(Vec::new())),
            on_change: None,
        }
    }

    /// #471/#617: tell `on_change` WHICH watches are live whenever that changes.
    ///
    /// The interactive driver wires this to `UiEvent::MonitorsChanged`, whose `count` the status row
    /// draws and whose `rows` the background-task view lists. One snapshot feeds both, so the
    /// figure and the list can never describe different sets.
    #[must_use]
    pub fn with_on_change(mut self, on_change: Arc<dyn Fn(Vec<LiveWatch>) + Send + Sync>) -> Self {
        self.on_change = Some(on_change);
        self
    }

    /// Stop every live watch (#471) and return how many were running.
    ///
    /// Ctrl-K reaches this: the key already stops every live child of the session, and a monitor is
    /// one. The process group is signalled rather than a token flipped, because a monitor is a
    /// detached shell that never polls one; the terminal event that follows clears the entry.
    pub fn stop_all(&self) -> usize {
        let entries: Vec<LiveEntry> = match self.live.lock() {
            Ok(mut live) => std::mem::take(&mut *live),
            Err(_) => return 0,
        };
        let count = entries.len();
        for entry in entries {
            if let Some(group) = entry.process_group {
                jack_tools::stop_shell_group(group);
            }
        }
        if count > 0 {
            self.notify_change();
        }
        count
    }

    /// Fire the change callback, if the driver asked for one.
    ///
    /// #617: the callback takes the live set (id, label, command, age) rather than a bare figure —
    /// see the `on_change` field for why one snapshot must feed both the count and the panel's rows.
    fn notify_change(&self) {
        if let Some(on_change) = &self.on_change {
            on_change(self.live());
        }
    }

    /// Stop ONE live watch by its job id (#617), reporting whether it was signalled.
    ///
    /// This is the background panel's stop: Ctrl-K ends every watch at once, and the issue is
    /// precisely that an operator with several live pollers had no way to end the dead one. The
    /// signal is the same process-group kill the session-wide stop uses; the terminal event that
    /// follows clears the entry, and this method clears it here too so the panel's list shrinks the
    /// moment the operator presses the key rather than one sampler tick later.
    ///
    /// `false` means nothing was stopped — no such id, or a watch with no process group on this
    /// platform (the same refusal [`MonitorSink::stop`] reports, for the same reason).
    pub fn stop_one(&self, id: &str) -> bool {
        let Ok(mut live) = self.live.lock() else {
            return false;
        };
        let Some(at) = live.iter().position(|entry| entry.id == id) else {
            return false;
        };
        // A watch with no process group cannot be signalled on this platform: no stop is issued,
        // and the entry stays so the duplicate check still sees it.
        let Some(group) = live[at].process_group else {
            return false;
        };
        live.remove(at);
        drop(live);
        jack_tools::stop_shell_group(group);
        self.notify_change();
        true
    }
}

impl MonitorSink for MonitorRelay {
    fn output_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn started(&self, job: MonitorJob) {
        // Nothing to wake: nothing has printed yet, and the tool result already tells the lead the
        // job started (with its id and log path). But this IS the moment a watch becomes live, and
        // a driver that would otherwise exit now has something to hold for (#467).
        self.pending.started();
        // #471: the same moment is when the live set — what the model is told about and what a
        // duplicate check and a stop read — gains this watch.
        if let Ok(mut live) = self.live.lock() {
            live.push(LiveEntry {
                id: job.id,
                description: job.description,
                command: job.command,
                process_group: job.process_group,
                armed: Instant::now(),
            });
        }
        self.notify_change();
    }

    fn live(&self) -> Vec<LiveWatch> {
        self.live
            .lock()
            .map(|live| {
                live.iter()
                    .map(|entry| LiveWatch {
                        id: entry.id.clone(),
                        description: entry.description.clone(),
                        command: entry.command.clone(),
                        age_secs: entry.armed.elapsed().as_secs(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stop(&self, id: &str) -> bool {
        let Ok(mut live) = self.live.lock() else {
            return false;
        };
        let Some(at) = live.iter().position(|entry| entry.id == id) else {
            return false;
        };
        // A watch with no process group cannot be signalled on this platform: no stop is issued,
        // and the entry stays so the duplicate check still sees it. The tool then refuses rather
        // than pretending it replaced the poller.
        let Some(group) = live[at].process_group else {
            return false;
        };
        live.remove(at);
        drop(live);
        jack_tools::stop_shell_group(group);
        self.notify_change();
        true
    }

    fn event(&self, event: MonitorEvent) {
        let terminal = event.exit.is_some();
        self.reports.notify(CompletionNotification {
            handle: SpawnHandle::new(event.id.clone(), event.description.clone()),
            report: render(&event.description, &event),
            bound_note: None,
            is_error: event.exit.is_some_and(|exit| exit.is_error()),
            // #463: a window (`exit: None`) is progress; only the event that carries the exit
            // closes the watch. Folding a window as `completed` told the lead the job was over
            // while the script was still printing.
            terminal: event.exit.is_some(),
            brief: None,
        });
        // #552: `deposit=` — the stretch between "the report is queued" and "the driver is told"
        // was the one silent part of this path, so a lane that sat until it was nudged left no
        // record of WHICH step failed and the three candidate modes could not be told apart after
        // the fact. `queued` is read AFTER the deposit, so `queued=true` that the driver never
        // drained names the driver, not the sink.
        jack_provider::debug::log(&format!(
            "jack-monitor deposit={} terminal={terminal} queued={}",
            event.id,
            !self.reports.is_empty()
        ));
        // #467: the watch stops holding the driver the moment its exit is known. Done BEFORE the
        // wake so a driver woken here re-checks its predicate and correctly sees nothing left.
        if event.exit.is_some() {
            self.pending.finished();
            // #471: the watch is no longer live, whether it exited on its own or was stopped.
            if let Ok(mut live) = self.live.lock() {
                live.retain(|entry| entry.id != event.id);
            }
            self.notify_change();
        }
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

    /// #552: the TERMINAL event reorders two steps — the watch stops holding the driver
    /// (`pending.finished()`) *before* the wake — so the deposit-before-wake ordering has to be
    /// asserted for this path specifically. The window test below cannot catch a regression here:
    /// a window never enters the `finished` branch, so it never exercises the reordering.
    ///
    /// The assertion is taken INSIDE the wake, because that is the only instant at which both
    /// facts are observable: a driver woken here must find a report it can drain, or the relay
    /// turn it starts narrates nothing.
    #[test]
    fn a_terminal_event_deposits_before_it_wakes_the_driver() {
        let reports = NotificationChannel::new();
        let queued_at_wake = Arc::new(Mutex::new(None::<bool>));
        let seen = Arc::clone(&queued_at_wake);
        let channel = reports.clone();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || {
                *seen.lock().unwrap() = Some(!channel.is_empty());
            })),
        );
        relay.event(event(
            "watch",
            "READY\n",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(
            *queued_at_wake.lock().unwrap(),
            Some(true),
            "the driver's wake must observe the already-deposited report; a wake that fires first \
             starts a relay turn that finds nothing to narrate"
        );
        assert_eq!(
            reports.drain().len(),
            1,
            "the terminal event is deposited exactly once"
        );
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

    /// #467: a watch that has started HOLDS the driver, and the event carrying its exit RELEASES
    /// it. This is the predicate `-p`'s end-of-run wait reads; if the count never rose, `-p` would
    /// exit the instant its turn settled and kill the script it had just promised to watch (the
    /// defect this issue was split out for). The release half matters just as much: a count that
    /// never fell would hold `-p` open until `timeoutSeconds` on every monitor, which is the
    /// unbounded hold the registry-avoidance exists to prevent.
    #[test]
    fn a_live_watch_holds_the_driver_and_its_exit_releases_it() {
        let pending = PendingMonitors::new();
        assert_eq!(pending.count(), 0, "nothing is watched before a start");
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        relay.started(MonitorJob {
            id: "monitor-1".to_string(),
            description: "watch the pipeline".to_string(),
            command: "until false; do sleep 1; done".to_string(),
            output_path: PathBuf::from("/tmp/jobs/monitor-1.log"),
            timeout_secs: 60,
            process_group: None,
        });
        assert_eq!(pending.count(), 1, "a started watch holds the driver");

        // A mid-stream window is progress, not an ending — it must NOT release the hold (#463).
        relay.event(event("watch the pipeline", "sample one\n", None));
        assert_eq!(
            pending.count(),
            1,
            "a mid-stream window must not end the watch"
        );

        relay.event(event(
            "watch the pipeline",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 0, "the exit releases the driver");
    }

    /// Two watches are counted independently: one ending does not release the other.
    #[test]
    fn one_watch_ending_does_not_release_another() {
        let pending = PendingMonitors::new();
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        for id in ["monitor-1", "monitor-2"] {
            relay.started(MonitorJob {
                id: id.to_string(),
                description: "watch".to_string(),
                command: "sleep 1".to_string(),
                output_path: PathBuf::from("/tmp/jobs/log"),
                timeout_secs: 60,
                process_group: None,
            });
        }
        assert_eq!(pending.count(), 2);
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 1, "the other watch still holds the driver");
    }

    /// A terminal event with no matching `started` saturates at zero instead of wrapping to
    /// `usize::MAX` — that would hold `-p` open forever, the one unbounded failure this design
    /// must not have.
    #[test]
    fn a_finish_without_a_start_cannot_wrap_the_count() {
        let pending = PendingMonitors::new();
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 0, "the count saturates, it never wraps");
    }

    fn job(id: &str, command: &str, process_group: Option<u32>) -> MonitorJob {
        MonitorJob {
            id: id.to_string(),
            description: format!("watch {id}"),
            command: command.to_string(),
            output_path: PathBuf::from(format!("/tmp/jobs/{id}.log")),
            timeout_secs: 60,
            process_group,
        }
    }

    /// #471 point 1: the sink — not the renderer — is the session's live set. A started watch is
    /// reported with its id, label and command; the terminal event is what removes it.
    #[test]
    fn a_started_watch_is_live_until_its_terminal_event() {
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        assert!(relay.live().is_empty(), "a fresh session watches nothing");

        // The `event` helper pins the id to `monitor-1`, so the job must carry that id too — an
        // entry stored under one id is never cleared by an event naming another.
        relay.started(job("monitor-1", "until ready; do sleep 1; done", None));
        let live = relay.live();
        assert_eq!(live.len(), 1, "the started watch is live: {live:?}");
        assert_eq!(live[0].id, "monitor-1");
        assert_eq!(live[0].command, "until ready; do sleep 1; done");
        assert_eq!(live[0].description, "watch monitor-1");

        // A mid-stream window does not close the watch (#463's rule, reused here).
        relay.event(event("watch monitor-1", "still waiting\n", None));
        assert_eq!(relay.live().len(), 1, "a window is not an exit");

        relay.event(event(
            "watch monitor-1",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert!(relay.live().is_empty(), "the exit clears the live set");
    }

    /// #471 point 4's producer: the live set the TUI draws is pushed on every change, so the
    /// renderer never invents it. A start reports the watch; the exit reports an empty set.
    ///
    /// #617: the callback carries the watches themselves, so the same assertion covers both the
    /// figure (`len()`) and the label the background panel lists — one read, so the two cannot
    /// drift.
    #[test]
    fn the_live_count_is_pushed_on_every_change() {
        let counts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&counts);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        )
        .with_on_change(Arc::new(move |watches| {
            if let Ok(mut sink) = sink.lock() {
                let labels: Vec<String> = watches
                    .iter()
                    .map(|watch| watch.description.clone())
                    .collect();
                sink.push(labels);
            }
        }));
        relay.started(job("monitor-1", "sleep 5", None));
        relay.event(event(
            "watch monitor-1",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        let seen = counts.lock().map(|c| c.clone()).unwrap_or_default();
        // The carried string is the watch's LABEL (`description`), which is what the background
        // panel lists and what #617 is about — not its command. The `job` helper distinguishes the
        // two on purpose (`description` = "watch monitor-1", `command` = "sleep 5"), so this
        // assertion fails if the push ever starts carrying the command instead.
        assert_eq!(
            seen,
            vec![vec!["watch monitor-1".to_string()], Vec::new()],
            "one push per transition, carrying the labels: {seen:?}"
        );
    }

    /// A watch with no process group cannot be signalled, so the stop path reports failure and
    /// keeps the entry — the tool then refuses a duplicate instead of doubling the poller.
    #[test]
    fn a_watch_with_no_process_group_cannot_be_stopped() {
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 5", None));
        assert!(!relay.stop("m-1"), "nothing to signal on this platform");
        assert_eq!(relay.live().len(), 1, "the watch is still live");
    }

    /// #471 point 2's stop half: stopping the watch on a resource signals ITS process group (not
    /// the session's) and removes it from the live set. The child is real, so the signal is the
    /// evidence — a stub that only deleted an entry would leave it running.
    #[cfg(unix)]
    #[test]
    fn stopping_a_watch_signals_its_own_process_group() {
        use std::os::unix::process::CommandExt as _;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn the watched process");
        let pid = child.id();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 30", Some(pid)));
        relay.started(job("m-2", "sleep 30", None));

        assert!(relay.stop("m-1"), "the watch had a process group to signal");
        let ids: Vec<String> = relay.live().into_iter().map(|w| w.id).collect();
        assert_eq!(ids, vec!["m-2"], "only the stopped watch left the set");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let gone = loop {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = child.kill();
        assert!(gone, "the stopped watch's process group was signalled");
    }

    /// Ctrl-K's primitive: every live watch is stopped and the count is reported, so the notice can
    /// say what it stopped rather than leaving the user to guess.
    #[cfg(unix)]
    #[test]
    fn stop_all_stops_every_live_watch() {
        use std::os::unix::process::CommandExt as _;
        let spawn = || {
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("spawn the watched process")
        };
        let mut one = spawn();
        let mut two = spawn();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 30", Some(one.id())));
        relay.started(job("m-2", "sleep 30", Some(two.id())));

        assert_eq!(relay.stop_all(), 2, "both live watches were stopped");
        assert!(relay.live().is_empty(), "nothing is left live");
        assert_eq!(relay.stop_all(), 0, "a second press has nothing to stop");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let gone = loop {
            let a = matches!(one.try_wait(), Ok(Some(_)));
            let b = matches!(two.try_wait(), Ok(Some(_)));
            if a && b {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = one.kill();
        let _ = two.kill();
        assert!(gone, "both watched process groups were signalled");
    }
}
