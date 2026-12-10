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
        }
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

    fn started(&self, job: &ShellJob) {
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

    fn finished(&self, completion: ShellCompletion) {
        self.channel.notify(CompletionNotification {
            handle: SpawnHandle::shell(completion.id.clone(), completion.description.clone()),
            report: completion.report(),
            bound_note: None,
            is_error: completion.is_error(),
            terminal: true,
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
}
