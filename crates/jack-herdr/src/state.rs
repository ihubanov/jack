//! Report Jack's **agent lifecycle state** to herdr (#531).
//!
//! Some agents' panes have their state *detected* by herdr's own screen rules; an agent that knows
//! its own lifecycle reports it instead. The supported interface is
//!
//! ```text
//! herdr pane report-agent <pane> --source jack --agent jack --state idle|working|blocked|unknown
//!       [--message TEXT] [--seq N] [--agent-session-id ID]
//! herdr pane report-agent-session <pane> --source jack --agent jack --seq N --agent-session-id ID
//! ```
//!
//! (`herdr pane report-agent --help`; the CLI forwards to the `pane.report_agent` and
//! `pane.report_agent_session` socket methods). `blocked` is the waiting-on-user state — the red
//! dot — and is what an open permission or question dialog reports.
//!
//! ## The mapping
//!
//! | lifecycle | reported state | message |
//! |---|---|---|
//! | a turn starts | `working` | — |
//! | a permission/question dialog opens | `blocked` | names the pending permission/question |
//! | the dialog is answered (the turn is still live) | `working` | — |
//! | the turn ends | `idle` | — |
//! | the process exits | `unknown` | — |
//!
//! A dialog answer resumes the turn, so it reports `working`, not `idle`; only the turn's own end
//! reports `idle`. Both clear the red dot, which is what the operator sees.
//!
//! ## CLI, not a second socket client
//!
//! `jack_herdr::registration` already drives herdr through its documented CLI and owns the
//! spawn-versus-refused classification a post-mortem reads (#299). This module reuses that
//! executor ([`crate::registration::run_argv`]) rather than growing a second transport: Jack has
//! no socket client for herdr's request/positive-response envelope, and adding one would duplicate
//! the host's request id and newline-JSON framing on unix only.
//!
//! ## Best effort
//!
//! Every call is inert on failure: [`Reporter::report`] returns the error for a caller that wants
//! it (tests), while [`StateHandle`] — the production surface — queues transitions to one worker
//! thread and **swallows** every error. A missing herdr binary, a detached pane, a refused call or
//! a wedged process therefore never fails a turn and never blocks the UI.
//!
//! `seq` is strictly increasing per reporter and seeded from the wall clock, so a restarted Jack
//! session cannot report a value herdr has already seen. The state and identity calls share the
//! counter, which keeps one monotonic stream per `source`.

use crate::registration::{run_argv, Error};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The agent id Jack reports as `--source` and `--agent`.
pub const SOURCE: &str = "jack";
/// The lifecycle reporter's `--agent` label (same value as [`SOURCE`]).
pub const AGENT: &str = "jack";

/// How long [`StateHandle`]'s drop waits for the worker to flush its final `unknown` before
/// detaching it. A wedged herdr must not hold process exit open.
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// A reportable lifecycle state — the four values `herdr pane report-agent --state` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    /// Nothing is running; the composer is live.
    Idle,
    /// A turn is running.
    Working,
    /// Waiting on the user in an interactive dialog. This is the red dot.
    Blocked,
    /// The process is exiting, or the state cannot be determined.
    Unknown,
}

impl AgentState {
    /// The token `--state` takes on the command line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }
}

/// A lifecycle transition, independent of the transport.
///
/// Kept pure so the state mapping is unit-testable without a herdr. [`Self::state`] is the one
/// mapping; [`Self::message`] is the text carried on a `blocked` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifecycle {
    /// A turn just started.
    TurnStarted,
    /// A permission or question dialog is now waiting on the user.
    Waiting {
        /// What is being asked; reported as `--message` on the `blocked` state.
        message: String,
    },
    /// The dialog was answered. The turn continues, so the agent is working again.
    WaitingCleared,
    /// The turn ended and the composer is live.
    TurnEnded,
    /// The process is exiting.
    Shutdown,
}

impl Lifecycle {
    /// The state this transition reports.
    #[must_use]
    pub fn state(&self) -> AgentState {
        match self {
            Self::TurnStarted | Self::WaitingCleared => AgentState::Working,
            Self::Waiting { .. } => AgentState::Blocked,
            Self::TurnEnded => AgentState::Idle,
            Self::Shutdown => AgentState::Unknown,
        }
    }

    /// The `--message` this transition carries, if any.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Waiting { message } => Some(message),
            _ => None,
        }
    }
}

/// Builds and runs the individual herdr calls. Synchronous and fully testable.
///
/// The production path wraps this in [`StateHandle`], which moves the blocking spawn off the UI
/// thread. Constructing a reporter performs no I/O.
#[derive(Debug)]
pub struct Reporter {
    bin: PathBuf,
    pane_id: String,
    source: String,
    agent: String,
    session_id: String,
    seq: AtomicU64,
}

impl Reporter {
    /// A reporter for `pane_id`'s `session_id`, using [`SOURCE`]/[`AGENT`].
    ///
    /// The sequence is seeded from the wall clock (nanoseconds), so it is strictly increasing
    /// across a process restart. No herdr call happens here.
    #[must_use]
    pub fn new(
        bin: impl Into<PathBuf>,
        pane_id: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        Self::with_initial_seq(bin, pane_id, session_id, wall_clock_seed())
    }

    /// A reporter whose first report uses `seq` verbatim. Tests use this for a deterministic
    /// sequence; production uses [`Self::new`].
    #[must_use]
    pub fn with_initial_seq(
        bin: impl Into<PathBuf>,
        pane_id: impl Into<String>,
        session_id: impl Into<String>,
        seq: u64,
    ) -> Self {
        Self {
            bin: bin.into(),
            pane_id: pane_id.into(),
            source: SOURCE.to_string(),
            agent: AGENT.to_string(),
            session_id: session_id.into(),
            seq: AtomicU64::new(seq),
        }
    }

    /// Report the session identity once, so herdr attributes later state reports to this session.
    ///
    /// # Errors
    ///
    /// [`Error::EmptyPane`] / [`Error::EmptySource`] / [`Error::EmptyAgent`] for a blank subject;
    /// [`Error::Spawn`] when herdr cannot be run; [`Error::Herdr`] when it runs and refuses.
    pub fn report_identity(&self) -> Result<(), Error> {
        let argv = self.identity_argv(self.next_seq())?;
        run_argv(&argv)
    }

    /// Report one lifecycle transition.
    ///
    /// # Errors
    ///
    /// The same validation and transport errors as [`Self::report_identity`].
    pub fn report(&self, lifecycle: &Lifecycle) -> Result<(), Error> {
        let argv = self.argv(lifecycle, self.next_seq())?;
        run_argv(&argv)
    }

    /// The next strictly increasing sequence number.
    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// The argv for `pane report-agent-session`, carrying the identity and a sequence.
    fn identity_argv(&self, seq: u64) -> Result<Vec<OsString>, Error> {
        self.validate()?;
        Ok(vec![
            self.bin.as_os_str().to_owned(),
            "pane".into(),
            "report-agent-session".into(),
            self.pane_id.clone().into(),
            "--source".into(),
            self.source.clone().into(),
            "--agent".into(),
            self.agent.clone().into(),
            "--agent-session-id".into(),
            self.session_id.clone().into(),
            "--seq".into(),
            seq.to_string().into(),
        ])
    }

    /// The argv for one `pane report-agent` call.
    ///
    /// The state report carries `--agent-session-id` as well: it anchors the state to the session
    /// herdr learned from [`Self::report_identity`], the way herdr's own integrations attach their
    /// session ref to every state report.
    fn argv(&self, lifecycle: &Lifecycle, seq: u64) -> Result<Vec<OsString>, Error> {
        self.validate()?;
        let mut argv: Vec<OsString> = vec![
            self.bin.as_os_str().to_owned(),
            "pane".into(),
            "report-agent".into(),
            self.pane_id.clone().into(),
            "--source".into(),
            self.source.clone().into(),
            "--agent".into(),
            self.agent.clone().into(),
            "--state".into(),
            lifecycle.state().as_str().into(),
        ];
        if let Some(message) = lifecycle.message() {
            argv.push("--message".into());
            argv.push(message.into());
        }
        argv.push("--agent-session-id".into());
        argv.push(self.session_id.clone().into());
        argv.push("--seq".into());
        argv.push(seq.to_string().into());
        Ok(argv)
    }

    fn validate(&self) -> Result<(), Error> {
        if self.pane_id.is_empty() {
            return Err(Error::EmptyPane);
        }
        if self.source.is_empty() {
            return Err(Error::EmptySource);
        }
        if self.agent.is_empty() {
            return Err(Error::EmptyAgent);
        }
        Ok(())
    }
}

/// A wall-clock seed for sequence numbers: nanoseconds since the Unix epoch, never `0`.
fn wall_clock_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |elapsed| (elapsed.as_nanos() as u64).max(1))
}

/// One queued message for the reporter worker.
enum Message {
    /// Report this transition.
    Transition(Lifecycle),
    /// Flush and exit.
    Stop,
}

/// The **production** surface: a fire-and-forget handle over one worker thread.
///
/// `report` only queues; a CLI spawn never runs on the caller's thread. Every error is swallowed
/// (see the module docs), so a broken or absent herdr is inert. Dropping the handle reports
/// [`Lifecycle::Shutdown`] (`unknown`) and waits up to [`SHUTDOWN_FLUSH_TIMEOUT`] for the worker
/// to finish, then detaches a wedged worker rather than holding process exit open.
pub struct StateHandle {
    tx: Sender<Message>,
    worker: Option<JoinHandle<()>>,
    done: mpsc::Receiver<()>,
}

impl StateHandle {
    /// Start the worker that applies transitions in arrival order.
    #[must_use]
    pub fn spawn(reporter: Reporter) -> Self {
        let (tx, rx) = mpsc::channel::<Message>();
        let (done_tx, done) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            while let Ok(message) = rx.recv() {
                match message {
                    Message::Transition(lifecycle) => {
                        // Best effort by contract: a refusal is not the caller's problem.
                        let _ = reporter.report(&lifecycle);
                    }
                    Message::Stop => break,
                }
            }
            let _ = done_tx.send(());
        });
        Self {
            tx,
            worker: Some(worker),
            done,
        }
    }

    /// Queue a transition; never blocks and never reports an error.
    pub fn report(&self, lifecycle: Lifecycle) {
        let _ = self.tx.send(Message::Transition(lifecycle));
    }

    /// A turn just started: report `working` now and `idle` when the guard drops.
    ///
    /// The guard makes the end-of-turn report RAII, so every early return and cancellation path
    /// reports `idle` exactly once.
    #[must_use]
    pub fn turn(&self) -> TurnGuard<'_> {
        self.report(Lifecycle::TurnStarted);
        TurnGuard { state: self }
    }

    /// A permission/question dialog is waiting on the user: report `blocked` with `message`.
    pub fn waiting(&self, message: impl Into<String>) {
        self.report(Lifecycle::Waiting {
            message: message.into(),
        });
    }

    /// The dialog was answered; the turn is live again.
    pub fn waiting_cleared(&self) {
        self.report(Lifecycle::WaitingCleared);
    }

    /// The turn ended and the composer is live.
    pub fn turn_finished(&self) {
        self.report(Lifecycle::TurnEnded);
    }
}

impl Drop for StateHandle {
    fn drop(&mut self) {
        // The final report is queued with everything before it, so arrival order survives.
        let _ = self.tx.send(Message::Transition(Lifecycle::Shutdown));
        let _ = self.tx.send(Message::Stop);
        if let Some(worker) = self.worker.take() {
            match self.done.recv_timeout(SHUTDOWN_FLUSH_TIMEOUT) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                    // The worker finished; join cannot block on anything but the thread itself.
                    let _ = worker.join();
                }
                // A wedged herdr: detach rather than hold the process open. The pane's own
                // process exit is herdr's fallback signal.
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

/// Reports `idle` when dropped, so a turn's end needs no explicit call on each return path.
pub struct TurnGuard<'a> {
    state: &'a StateHandle,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.state.turn_finished();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-herdr-state-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Install `body` without holding a write fd for the inode this process execs (#300/#166).
    fn write_executable(path: &Path, body: &str) -> PathBuf {
        let staging = path.with_extension("tmp-install");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(path)
            .status()
            .expect("install fake herdr");
        assert!(
            status.success(),
            "the fake-herdr installer failed: {status}"
        );
        path.to_path_buf()
    }

    /// A fake herdr that appends every invocation's argv to `calls.log` and exits with `code`.
    fn fake_herdr(dir: &Path, code: i32) -> PathBuf {
        let bin = dir.join("herdr");
        let log = dir.join("calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit {}\n",
            log.display(),
            code
        );
        write_executable(&bin, &script)
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn seq_of(call: &str) -> u64 {
        let mut words = call.split_whitespace();
        while let Some(word) = words.next() {
            if word == "--seq" {
                return words.next().expect("--seq has a value").parse().unwrap();
            }
        }
        panic!("no --seq in: {call}");
    }

    fn state_of(call: &str) -> String {
        let mut words = call.split_whitespace();
        while let Some(word) = words.next() {
            if word == "--state" {
                return words.next().expect("--state has a value").to_string();
            }
        }
        panic!("no --state in: {call}");
    }

    #[test]
    fn turn_start_is_working_and_a_finished_turn_is_idle() {
        assert_eq!(Lifecycle::TurnStarted.state(), AgentState::Working);
        assert_eq!(Lifecycle::TurnEnded.state(), AgentState::Idle);
        assert_eq!(Lifecycle::TurnStarted.message(), None);
    }

    #[test]
    fn an_open_dialog_is_blocked_and_carries_the_question() {
        let waiting = Lifecycle::Waiting {
            message: "question: Deploy to staging?".into(),
        };
        assert_eq!(waiting.state(), AgentState::Blocked);
        assert_eq!(waiting.message(), Some("question: Deploy to staging?"));
    }

    #[test]
    fn an_answered_dialog_resumes_working_and_only_the_turn_end_is_idle() {
        // The turn is still live after the answer, and `blocked` is the ONLY state that draws the
        // red dot, so returning to `working` clears it without claiming the session is idle.
        assert_eq!(Lifecycle::WaitingCleared.state(), AgentState::Working);
        assert_eq!(Lifecycle::TurnEnded.state(), AgentState::Idle);
    }

    #[test]
    fn shutdown_is_unknown() {
        assert_eq!(Lifecycle::Shutdown.state(), AgentState::Unknown);
        assert_eq!(AgentState::Unknown.as_str(), "unknown");
    }

    #[test]
    fn the_four_state_tokens_are_the_cli_words() {
        let tokens: Vec<&str> = [
            AgentState::Idle,
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Unknown,
        ]
        .iter()
        .map(|state| state.as_str())
        .collect();
        assert_eq!(tokens, vec!["idle", "working", "blocked", "unknown"]);
    }

    #[test]
    fn a_fake_herdr_records_identity_then_transitions_in_order_with_increasing_seq() {
        let dir = tmp_dir("order");
        let bin = fake_herdr(&dir, 0);
        let reporter = Reporter::with_initial_seq(&bin, "w1:p2H", "sess-1", 100);

        reporter.report_identity().unwrap();
        reporter.report(&Lifecycle::TurnStarted).unwrap();
        reporter
            .report(&Lifecycle::Waiting {
                message: "question: Deploy to staging?".into(),
            })
            .unwrap();
        reporter.report(&Lifecycle::WaitingCleared).unwrap();
        reporter.report(&Lifecycle::TurnEnded).unwrap();
        reporter.report(&Lifecycle::Shutdown).unwrap();

        let log = calls(&dir);
        assert_eq!(log.len(), 6, "one call per report: {log:?}");
        assert!(
            log[0].starts_with("pane report-agent-session w1:p2H"),
            "identity first: {log:?}"
        );
        for (call, label) in [
            (&log[0], "--agent-session-id"),
            (&log[0], "--source"),
            (&log[0], "--agent"),
        ] {
            assert!(call.contains(label), "identity carries {label}: {call}");
        }
        let states: Vec<String> = log[1..].iter().map(|call| state_of(call)).collect();
        assert_eq!(
            states,
            vec!["working", "blocked", "working", "idle", "unknown"],
            "the transition order is the report order: {log:?}"
        );
        assert!(
            log[2].contains("--message question: Deploy to staging?"),
            "the blocked report names the pending question: {}",
            log[2]
        );
        let seqs: Vec<u64> = log.iter().map(|call| seq_of(call)).collect();
        assert_eq!(seqs, vec![100, 101, 102, 103, 104, 105]);
    }

    #[test]
    fn the_handle_queues_in_order_and_reports_unknown_on_drop() {
        let dir = tmp_dir("handle");
        let bin = fake_herdr(&dir, 0);
        let reporter = Reporter::with_initial_seq(&bin, "w1:p2H", "sess-1", 7);
        reporter.report_identity().unwrap();
        let handle = StateHandle::spawn(reporter);
        {
            let _turn = handle.turn();
            handle.waiting("permission requested: Bash");
            handle.waiting_cleared();
        }
        // The guard dropped at the end of the block: idle is already queued.
        drop(handle);
        let log = calls(&dir);
        let states: Vec<String> = log
            .iter()
            .filter(|c| c.contains("--state"))
            .map(|c| state_of(c))
            .collect();
        assert_eq!(
            states,
            vec!["working", "blocked", "working", "idle", "unknown"],
            "the worker preserves queue order and flushes unknown on drop: {log:?}"
        );
        let seqs: Vec<u64> = log.iter().map(|call| seq_of(call)).collect();
        assert!(
            seqs.windows(2).all(|pair| pair[0] < pair[1]),
            "every report takes a higher seq: {seqs:?}"
        );
    }

    #[test]
    fn a_failing_herdr_is_non_fatal_and_does_not_stop_later_reports() {
        let dir = tmp_dir("failing");
        let bin = fake_herdr(&dir, 1);
        let reporter = Reporter::with_initial_seq(&bin, "w1:p2H", "sess-1", 1);
        // The synchronous surface names the refusal...
        let refused = reporter.report(&Lifecycle::TurnStarted);
        assert!(
            matches!(refused, Err(Error::Herdr(ref msg)) if msg.contains("pane report-agent exited")),
            "a refusal is reported to a caller that asks: {refused:?}"
        );
        // ...while the production handle swallows it and keeps going. The direct call above is
        // already one `--state` line; the worker must add its own three after it.
        let before = calls(&dir).len();
        let handle = StateHandle::spawn(reporter);
        handle.report(Lifecycle::TurnStarted);
        handle.report(Lifecycle::TurnEnded);
        drop(handle);
        let log = calls(&dir);
        assert_eq!(
            log.len(),
            before + 3,
            "a refusal does not stop the worker; it reports the next two transitions and unknown: {log:?}"
        );
    }

    #[test]
    fn a_missing_herdr_is_inert_by_construction() {
        let dir = tmp_dir("missing");
        let missing = dir.join("no-such-herdr");
        let reporter = Reporter::with_initial_seq(&missing, "w1:p2H", "sess-1", 1);
        let err = reporter
            .report(&Lifecycle::Waiting {
                message: "question: x?".into(),
            })
            .expect_err("a missing binary must not look like a sent report");
        assert!(
            matches!(err, Error::Spawn(ref msg) if msg.contains("no-such-herdr")),
            "the spawn failure names the binary: {err:?}"
        );
        // The handle exists only when a pane was advertised; even a broken reporter never panics.
        let handle = StateHandle::spawn(reporter);
        handle.report(Lifecycle::TurnStarted);
        drop(handle);
    }

    #[test]
    fn validation_refuses_a_blank_subject_before_spawning() {
        let dir = tmp_dir("blank");
        let bin = fake_herdr(&dir, 0);
        assert_eq!(
            Reporter::with_initial_seq(&bin, "", "s", 1).report_identity(),
            Err(Error::EmptyPane)
        );
        let mut reporter = Reporter::with_initial_seq(&bin, "w1:p2H", "s", 1);
        reporter.agent = String::new();
        assert_eq!(
            reporter.report(&Lifecycle::TurnEnded),
            Err(Error::EmptyAgent)
        );
        assert!(
            calls(&dir).is_empty(),
            "validation refuses before any spawn: {:?}",
            calls(&dir)
        );
    }

    #[test]
    fn the_argv_is_one_report_agent_call_with_the_message_and_session() {
        let reporter = Reporter::with_initial_seq("/opt/herdr", "w1:p2H", "sess-1", 42);
        let argv = reporter
            .argv(
                &Lifecycle::Waiting {
                    message: "permission requested: Bash".into(),
                },
                43,
            )
            .unwrap();
        let words: Vec<String> = argv
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            words[..3].to_vec(),
            vec!["/opt/herdr", "pane", "report-agent"]
        );
        assert_eq!(words[3], "w1:p2H");
        assert!(words.contains(&"--source".to_string()));
        assert!(words.contains(&"jack".to_string()));
        assert!(words.contains(&"--state".to_string()));
        assert!(words.contains(&"blocked".to_string()));
        assert!(words.contains(&"--message".to_string()));
        assert!(words.contains(&"permission requested: Bash".to_string()));
        assert!(words.contains(&"--agent-session-id".to_string()));
        assert!(words.contains(&"sess-1".to_string()));
        assert_eq!(words[words.len() - 2], "--seq");
        assert_eq!(words[words.len() - 1], "43");
        assert_eq!(
            words.iter().filter(|word| *word == "report-agent").count(),
            1
        );
    }
}
