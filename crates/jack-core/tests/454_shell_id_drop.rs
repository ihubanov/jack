//! #454: a shell completion is never DROPPED because its id collides with an already-delivered
//! one.
//!
//! The defect: `run_in_background` and the #916 budget handover each carried their own
//! process-local `static NEXT`, both starting at 1, so the first detached foreground shell and
//! the first background shell in a session were both `shell-1`. A durable `ReportLog` (armed by
//! `NotificationChannel::new().with_log(path)`) drops a terminal notification whose spawn id is
//! already in the `.consumed` sidecar (`NotificationChannel::notify`), so once the first
//! completion was delivered and consumed the second completion carrying the SAME id was silently
//! dropped.
//!
//! This drives the two REAL spawn paths through the public `jack_tools::Bash` tool and feeds the
//! collected `ShellCompletion`s through the REAL notification channel the way
//! `jack_cli::shell_jobs::ShellJobs::finished` does. On the unfixed tree both spawns mint
//! `shell-1`, so the second notify is dropped and the assertion below fails; on the fixed tree
//! the ids are distinct (and process-scoped) and both completions are delivered.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{BackgroundShells, Bash, Outcome, ShellCompletion, ShellJob, Tool, ToolContext};
use serde_json::json;

/// Records the lifecycle callbacks the `Bash` tool fires on the `BackgroundShells` seam.
#[derive(Default)]
struct Recorder {
    dir: PathBuf,
    started: Mutex<Vec<ShellJob>>,
    finished: Mutex<Vec<ShellCompletion>>,
}

impl BackgroundShells for Recorder {
    fn output_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn started(&self, job: &ShellJob) {
        self.started.lock().unwrap().push(job.clone());
    }

    fn finished(&self, completion: ShellCompletion) {
        self.finished.lock().unwrap().push(completion);
    }
}

/// Owns the scratch job dir and SIGKILLs any job that never finished before drop (a panicking
/// assertion must not leave a `sleep` shell behind).
struct Scratch(Arc<Recorder>);

impl Drop for Scratch {
    fn drop(&mut self) {
        let finished = self.0.finished.lock().unwrap().clone();
        let started = self.0.started.lock().unwrap().clone();
        for job in started {
            if finished.iter().any(|c| c.id == job.id) {
                continue;
            }
            if let Some(group) = job.process_group {
                jack_tools::stop_shell_group(group);
            }
        }
        let _ = std::fs::remove_dir_all(&self.0.dir);
    }
}

fn notification(completion: &ShellCompletion) -> CompletionNotification {
    CompletionNotification {
        handle: SpawnHandle::shell(completion.id.clone(), completion.description.clone()),
        report: completion.report(),
        bound_note: None,
        brief: None,
        is_error: completion.is_error(),
        terminal: true,
        stopped_by_key: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_consumed_shell_completion_never_drops_a_second_shell() {
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let job_dir = std::env::temp_dir().join(format!("jack-454-drop-jobs-{unique}"));
    let log_path = std::env::temp_dir().join(format!("jack-454-drop-reports-{unique}.jsonl"));
    let _ = std::fs::remove_dir_all(&job_dir);
    let _ = std::fs::remove_file(&log_path);
    let _ = std::fs::remove_file(log_path.with_extension("consumed"));

    let recorder = Arc::new(Recorder {
        dir: job_dir.clone(),
        ..Default::default()
    });
    let _scratch = Scratch(Arc::clone(&recorder));
    let background: Arc<dyn BackgroundShells> = recorder.clone();
    let ctx = ToolContext {
        workspace_root: std::env::temp_dir(),
        cwd: std::env::temp_dir(),
        call_id: "bash-454-drop".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: Some(background),
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    };

    // 1. A foreground call that outlives its wait budget is ADOPTED by the background supervisor
    //    (`adopt_running`), the #916 handover — the first id-minting spawn site.
    let detached = Bash::new()
        .with_foreground_budget(Duration::from_millis(100))
        .call(
            json!({ "command": "sleep 2", "description": "detached foreground" }),
            &ctx,
        )
        .await;
    assert!(
        matches!(detached, Outcome::Ok { .. }),
        "the foreground call must detach: {detached:?}"
    );

    // 2. A `run_in_background` call (`spawn_background`) — the second id-minting spawn site.
    let background = Bash::new()
        .call(
            json!({
                "command": "sleep 2",
                "description": "true background",
                "run_in_background": true,
            }),
            &ctx,
        )
        .await;
    assert!(
        matches!(background, Outcome::Ok { .. }),
        "the background call must dispatch: {background:?}"
    );

    // Wait (bounded) for BOTH completions before feeding the notification channel, so the test is
    // deterministic and does not race the reaper/monitor threads.
    let deadline = Instant::now() + Duration::from_secs(20);
    let completions = loop {
        let done = recorder.finished.lock().unwrap().clone();
        if done.len() >= 2 {
            break done;
        }
        assert!(
            Instant::now() < deadline,
            "only {} of 2 shell completions arrived within 20s; started: {:?}",
            done.len(),
            recorder.started.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let first = notification(&completions[0]);
    let second = notification(&completions[1]);

    // The real session-side shape: one durable report log for the session, and a delivery marks
    // its spawn id consumed (the fold's commit).
    let channel = NotificationChannel::new().with_log(log_path.clone());
    channel.notify(first.clone());
    let delivered = channel.drain();
    assert_eq!(delivered.len(), 1, "the first completion must be delivered");
    assert_eq!(delivered[0].handle.id, first.handle.id);
    channel.mark_consumed(&delivered);

    // The second shell's completion must STILL be delivered. On the unfixed tree it shares
    // `first`'s spawn id (`shell-1`), so `notify` sees the id in the `.consumed` sidecar and drops
    // the report — this is the exact #454 completion drop.
    channel.notify(second.clone());
    let delivered = channel.drain();
    assert!(
        !delivered.is_empty(),
        "the second shell completion was DROPPED: id {:?} collides with the consumed first id {:?}",
        second.handle.id,
        first.handle.id
    );
    assert_eq!(
        delivered.len(),
        1,
        "exactly one report for the second shell"
    );
    assert_eq!(
        delivered[0].handle.id, second.handle.id,
        "the delivered report is the second shell's"
    );

    let _ = std::fs::remove_file(&log_path);
    let _ = std::fs::remove_file(log_path.with_extension("consumed"));
}
