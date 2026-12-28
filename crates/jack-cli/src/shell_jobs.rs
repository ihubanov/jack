//! #431: the CLI side of `run_in_background` shell jobs.
//!
//! A background command is started by the `Bash` tool (which owns the shell, the process group and
//! confinement) and reported through [`jack_tools::BackgroundShells`]. This module is the one
//! implementation: a started job becomes a [`TaskEntry`] — so the lead's own registry shows it
//! running — and a finished job becomes a [`CompletionNotification`] plus the registry's terminal
//! transition.
//!
//! The ordering is the same load-bearing one the subagent dispatcher keeps
//! (`crates/jack-cli/src/subagents.rs`): **deposit the report first, then `finish` the entry**.
//! `finish` is the registry's one wake, and a driver that wakes on it drains the queue — so a
//! wake that beat the deposit would hand the lead an empty queue and the report would sit
//! unnoticed until the next user turn, which is exactly the gap #431 closes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jack_core::tasks::{TaskEntry, TaskRegistry, TaskStatus};
use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{BackgroundShells, ShellCompletion, ShellJob};

/// The registry entry an agent type gets so a status line can say what kind of work is running.
///
/// `pub(crate)` because the activity view (#772) reads it off a registry entry to tell a background
/// shell row from an agent row — the two open different live views.
pub(crate) const SHELL_AGENT_TYPE: &str = "bash";

/// Session-scoped [`BackgroundShells`]: one task registry, one report channel, one job directory.
///
/// Cheap to clone — every clone shares the registry and the channel.
#[derive(Clone)]
pub struct ShellJobs {
    tasks: Arc<TaskRegistry>,
    channel: NotificationChannel,
    dir: PathBuf,
    /// #1013: the session's queued prompts, so a foreground call can ask whether the operator is
    /// waiting. `None` for a seam built without one (most tests), which keeps them as they were.
    prompts: Option<Arc<jack_core::PromptQueue>>,
}

impl std::fmt::Debug for ShellJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellJobs")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl ShellJobs {
    /// Build the seam over the session's registry and report channel, writing job output under
    /// `dir` (created on first use by the `Bash` tool).
    #[must_use]
    pub fn new(tasks: Arc<TaskRegistry>, channel: NotificationChannel, dir: PathBuf) -> Self {
        Self {
            tasks,
            channel,
            dir,
            prompts: None,
        }
    }

    /// #1013: arm the seam with the session's queued prompts, so a foreground call can ask whether
    /// the operator is waiting and stand aside when it is.
    ///
    /// A builder rather than another `new` argument: only the interactive session has a queue, and
    /// the tests and one-shot paths that build this seam have nothing to say about one.
    #[must_use]
    pub fn with_prompts(mut self, prompts: Arc<jack_core::PromptQueue>) -> Self {
        self.prompts = Some(prompts);
        self
    }
}

impl BackgroundShells for ShellJobs {
    fn output_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn is_running(&self, job_id: &str) -> Option<bool> {
        self.tasks
            .snapshot()
            .iter()
            .find(|entry| entry.id == job_id)
            .map(|entry| entry.status.is_live())
    }

    /// #1013: the wait is the OLDEST undelivered operator message, asked of the live queue — a
    /// prompt folded mid-turn drops out by itself because it is no longer undelivered.
    fn prompt_wait(&self) -> Option<Duration> {
        self.prompts
            .as_ref()
            .and_then(|prompts| prompts.oldest_undelivered_operator_wait())
    }

    fn started(&self, job: &ShellJob) {
        // #999: the mark names a RUN, not an id, and shell ids are reused (`shell-<pid>-<n>` restarts
        // its counter every process). A new shell under a marked id must start unmarked, or it
        // inherits the previous run's hold and its first report opens no turn. Called at the START of
        // the run, before anything can report — the same rule subagent spawns already follow.
        jack_graph::workers::forget_stopped_run(&job.id);
        // #431: `TaskOutput` reads this file, and `TaskStop` signals this process group. Both live
        // in the registry's side tables so `TaskEntry` stays plain data.
        //
        // #772: these are written BEFORE `register`, not after. `register` wakes the registry's
        // observers synchronously, and the activity panel builds its rows from that wake — so a
        // path set afterwards was missing from the very first row and left the shell's opened view
        // with nothing to tail.
        self.tasks
            .set_output_path(job.id.clone(), job.output_path.clone());
        if let Some(group) = job.process_group {
            self.tasks.set_stopper(
                job.id.clone(),
                Arc::new(move || jack_tools::stop_shell_group(group)),
            );
        }
        self.tasks.register(TaskEntry {
            id: job.id.clone(),
            // The command line is the job's brief — the thing actually run.
            brief: job.command.clone(),
            description: Some(job.description.clone()),
            agent_type: Some(SHELL_AGENT_TYPE.to_string()),
            background: true,
            status: TaskStatus::Running,
            started_at: None,
            last_activity_at: None,
            activity: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        });
    }

    /// #913: a job's log grew, so it is alive. `touch` is the right verb, not `note_activity`: a
    /// background shell has no tool name to render, and `note_activity` would overwrite the row's
    /// activity with an empty string. `touch` stamps the clock, un-stalls an entry the predicate
    /// already flagged, and leaves the rendered activity alone — the row keeps saying what it is.
    fn progressed(&self, id: &str) {
        self.tasks.touch(id);
    }

    fn finished(&self, completion: ShellCompletion) {
        self.channel.notify(CompletionNotification {
            handle: SpawnHandle::shell(completion.id.clone(), completion.description.clone()),
            report: completion.report(),
            bound_note: None,
            is_error: completion.is_error(),
            terminal: true,
            // #999: ask the mark the key took (`89-note-stopped`, taken BEFORE the kill precisely so
            // this report can be judged). A hardcoded `false` here made the shells' noting useless:
            // the gate was told no shell report was ever the key's, so a killed watch un-defered its
            // own batch and opened a turn — the fleet restarting at once after ctrl+k.
            stopped_by_key: jack_graph::workers::stopped_run_held(&completion.id),
            brief: None,
        });
        let status = if completion.is_error() {
            TaskStatus::Failed
        } else {
            TaskStatus::Completed
        };
        self.tasks.finish(&completion.id, status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_tools::BackgroundShells;

    fn completion(code: Option<i32>) -> ShellCompletion {
        ShellCompletion {
            id: "shell-1".into(),
            description: "build the thing".into(),
            command: "make all".into(),
            output_tail: "compiled ok".into(),
            exit_code: code,
            signal: None,
            elapsed: std::time::Duration::ZERO,
            output_path: PathBuf::from("/tmp/jack-jobs/shell-1.log"),
        }
    }

    fn job() -> ShellJob {
        ShellJob {
            id: "shell-1".into(),
            description: "build the thing".into(),
            command: "make all".into(),
            output_path: PathBuf::from("/tmp/jack-jobs/shell-1.log"),
            process_group: None,
        }
    }

    /// The seam's whole contract: start records a running entry, finish deposits a report that
    /// folds as a SHELL job (not a subagent) and closes the entry.
    #[test]
    fn a_finished_job_deposits_a_shell_report_and_closes_its_entry() {
        let tasks = TaskRegistry::shared();
        let channel = NotificationChannel::new();
        let jobs = ShellJobs::new(
            Arc::clone(&tasks),
            channel.clone(),
            PathBuf::from("/tmp/jack-jobs"),
        );

        jobs.started(&job());
        let entry = tasks
            .snapshot()
            .into_iter()
            .find(|e| e.id == "shell-1")
            .expect("the job is registered");
        assert_eq!(entry.status, TaskStatus::Running);
        assert_eq!(entry.brief, "make all");
        assert!(entry.background);
        assert_eq!(
            tasks.output_path("shell-1"),
            Some(PathBuf::from("/tmp/jack-jobs/shell-1.log")),
            "TaskOutput can read the job's captured output file"
        );

        jobs.finished(completion(Some(0)));

        let pending = channel.drain();
        assert_eq!(pending.len(), 1, "one report per job");
        let text = pending[0].render();
        assert!(
            text.starts_with(jack_core::SHELL_REPORT_MARKER),
            "a shell job folds as a shell, got: {text}"
        );
        assert!(text.contains("compiled ok"), "the tail reaches the lead");
        assert!(!pending[0].is_error);
        let entry = tasks
            .snapshot()
            .into_iter()
            .find(|e| e.id == "shell-1")
            .expect("entry still present");
        assert_eq!(entry.status, TaskStatus::Completed);
    }

    /// A non-zero exit is a failed job: the report says so and the entry is terminal-failed, so a
    /// lead reading the registry does not see a green row for a red command.
    #[test]
    fn a_nonzero_exit_is_reported_as_a_failed_shell_job() {
        let tasks = TaskRegistry::shared();
        let channel = NotificationChannel::new();
        let jobs = ShellJobs::new(
            Arc::clone(&tasks),
            channel.clone(),
            PathBuf::from("/tmp/jack-jobs"),
        );
        jobs.started(&job());
        jobs.finished(completion(Some(2)));

        let pending = channel.drain();
        assert!(pending[0].is_error);
        assert!(pending[0].render().contains("failed"));
        let entry = tasks
            .snapshot()
            .into_iter()
            .find(|e| e.id == "shell-1")
            .expect("entry still present");
        assert_eq!(entry.status, TaskStatus::Failed);
    }

    /// #999: the stopped mark names a RUN, so it must decide one run's reports and not the next.
    ///
    /// Two halves, and a hardcoded `false` fails both: a report of a run the key ENDED must say so
    /// (otherwise its batch reads as not-held, un-defers and the fleet restarts at once, #942), and
    /// a NEW run that picks up the same id must start clean.
    ///
    /// The spend on a run's last report belongs to the relay. This row deliberately leaves the mark
    /// standing — what a spend misses when the report is deposited but the operator's turn goes away
    /// before it is carried — and holds the SPAWN to it, which is the case that needs the forget.
    #[test]
    fn a_stopped_run_is_the_keys_and_a_reused_id_starts_clean() {
        let tasks = TaskRegistry::shared();
        let channel = NotificationChannel::new();
        let jobs = ShellJobs::new(
            Arc::clone(&tasks),
            channel.clone(),
            PathBuf::from("/tmp/jack-jobs"),
        );
        let id = "shell-999life";
        let mut job_ = job();
        job_.id = id.to_string();

        // `ctrl+k` notes the id BEFORE it kills the group, so the report is judged against a mark
        // that already stands.
        jack_graph::workers::note_stopped_run(id);
        jobs.finished(ShellCompletion {
            id: id.to_string(),
            ..completion(Some(0))
        });
        let pending = channel.drain();
        assert!(
            pending[0].stopped_by_key,
            "a report of a run the key ended must say so, or its batch reads as not-held and \
             un-defers the fleet (#999)"
        );

        // The mark is still standing. A new run under that id must not inherit it.
        jobs.started(&job_);
        jobs.finished(ShellCompletion {
            id: id.to_string(),
            ..completion(Some(0))
        });
        let pending = channel.drain();
        assert!(
            !pending[0].stopped_by_key,
            "the new run under a reused id inherited the previous run's mark, so its report opens \
             no turn and the lead never hears it (#999)"
        );
        jack_graph::workers::forget_stopped_run(id);
    }

    /// #913: a shell's log growing is its only sign of life — it makes no model call and no tool
    /// call — so the poller reports it. `progressed` must un-stall a row the predicate already
    /// flagged AND leave the rendered activity alone: a shell has no tool name, so `note_activity`
    /// (which overwrites it) would blank the row.
    #[test]
    fn growth_unstalls_a_flagged_job_without_blanking_its_activity() {
        let tasks = TaskRegistry::shared();
        let channel = NotificationChannel::new();
        let jobs = ShellJobs::new(
            Arc::clone(&tasks),
            channel.clone(),
            PathBuf::from("/tmp/jack-jobs"),
        );
        jobs.started(&job());
        // The stall predicate flagged it, which is the reported symptom. `mark_stalled` sweeps
        // every running entry, so time is moved past both clocks rather than naming an id.
        let stalled = tasks.mark_stalled(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(30),
            std::time::Instant::now() + std::time::Duration::from_secs(120),
        );
        assert_eq!(stalled.len(), 1, "the predicate flagged the job");
        let entry = tasks
            .snapshot()
            .into_iter()
            .find(|e| e.id == "shell-1")
            .expect("the job is registered");
        assert_eq!(entry.status, TaskStatus::Stalled, "precondition");

        jobs.progressed("shell-1");

        let entry = tasks
            .snapshot()
            .into_iter()
            .find(|e| e.id == "shell-1")
            .expect("the entry survives");
        assert_eq!(
            entry.status,
            TaskStatus::Running,
            "a shell that wrote more output is running again"
        );
        assert_eq!(
            entry.brief, "make all",
            "the row still says what it is running — growth must not blank the activity"
        );
    }

    /// #330: a finished background job WAKES the idle session with its result.
    ///
    /// "You will be told when it finishes" is a promise the tool makes, and until this was pinned
    /// nothing proved it: a session parked on the registry's wake never came back from
    /// `run_in_background`, so the report sat in the queue and the lead went on believing the job
    /// was running. The wake must fire on the CHANGING thread (so it is cheap, per `on_change`),
    /// and the report must already be in the queue when it does — a wake that beat the deposit
    /// would hand the lead an empty drain and the job would look like it produced nothing.
    #[test]
    fn a_finished_job_wakes_the_idle_session_with_its_report_queued() {
        let tasks = TaskRegistry::shared();
        let channel = NotificationChannel::new();
        let jobs = ShellJobs::new(
            Arc::clone(&tasks),
            channel.clone(),
            PathBuf::from("/tmp/jack-jobs"),
        );
        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        {
            let woke = Arc::clone(&woke);
            let seen = Arc::clone(&seen);
            let channel = channel.clone();
            tasks.on_change(move || {
                woke.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // What the woken driver would find: the drain must already have the report.
                seen.lock().unwrap().push(
                    channel
                        .drain()
                        .iter()
                        .map(|p| p.render())
                        .collect::<Vec<_>>(),
                );
            });
        }

        jobs.started(&job());
        let at_start = woke.load(std::sync::atomic::Ordering::SeqCst);
        jobs.finished(completion(Some(0)));

        let at_finish = woke.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            at_finish > at_start,
            "the completion wakes the parked session (wakes at start: {at_start}, at finish: {at_finish})"
        );
        let seen = seen.lock().unwrap();
        let woken_with_report = seen.iter().any(|drained| {
            drained
                .iter()
                .any(|text| text.starts_with(jack_core::SHELL_REPORT_MARKER))
        });
        assert!(
            woken_with_report,
            "the report is already queued when the wake fires: {seen:?}"
        );
    }
}
