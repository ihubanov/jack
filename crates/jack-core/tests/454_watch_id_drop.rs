//! #454: a watch verdict is never DROPPED because its watch id collides with an already-delivered
//! one from an earlier process.
//!
//! The defect: `WatchOutput` mints its id from a process-local `static NEXT` that starts at 1
//! (`crates/jack-tools/src/watch_output.rs:1621`, `next_id()`), so a new process in an existing
//! session mints `watch-1` again — while the durable `ReportLog`'s `.consumed` sidecar outlives the
//! process and is keyed by that same id (`crates/jack-core/src/agent.rs:1260`,
//! `ReportLog::consumed_path`). `NotificationChannel::notify` (`crates/jack-core/src/agent.rs:1451`)
//! returns early for a terminal notification whose id is already consumed, so the second process's
//! terminal watch verdict never reaches the lead and the session sits idle.
//!
//! The live case (a resumed session, restarted process): a watch was armed on a log file a build
//! job was writing; the job finished (`########## end` in its output); a later `WatchOutput stop`
//! for that id answered "no running watcher … Live: …" — the watcher HAD reached its terminal
//! verdict (`Watch::is_finished`, watch_output.rs:981) and the verdict was then dropped, and the
//! session sat idle until the operator nudged it. The session's `.reports.consumed` already
//! carried that watch id from an earlier process: the collision itself.
//!
//! #454 fixed exactly this for background shells (`next_shell_id`, `shell-<pid>-<n>`,
//! crates/jack-tools/src/bash.rs) but not for watches.
//!
//! On the unfixed tree the first watch this test binary mints is `watch-1`, which the seeded
//! sidecar already marks consumed, so the terminal report is dropped and the assertion below
//! fails. On the fixed tree the id is process-scoped (`watch-<pid>-<n>`), nothing it mints is in
//! the sidecar, and the verdict is delivered.

#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{
    report_block, JudgeSlot, Outcome, Tool, ToolContext, Watch, WatchOutputTool, WatchRegistry,
    WatchVerdict as Verdict,
};
use serde_json::json;

/// The session half of a watch verdict, twinned from `crates/jack-cli/src/watch_relay.rs::notifier`:
/// only a *news* verdict becomes a report, and only a terminal verdict closes the watch. Inlined
/// rather than imported because that module lives in the binary crate; `report_block` is the same
/// function the production closure uses.
fn notify_closer(channel: NotificationChannel) -> Arc<dyn Fn(&Watch) + Send + Sync> {
    Arc::new(move |watch: &Watch| {
        let Some(latest) = watch.latest() else {
            return;
        };
        if !latest.verdict.is_news() {
            return;
        }
        channel.notify(CompletionNotification {
            handle: SpawnHandle::shell(watch.id().to_string(), watch.description().to_string()),
            report: report_block(watch),
            bound_note: None,
            is_error: latest.verdict == Verdict::DoneFailure,
            terminal: latest.verdict.is_terminal(),
            stopped_by_key: false,
            brief: None,
        });
    })
}

fn unique() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

fn ctx_at(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        workspace_root: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        call_id: "watch-454-drop".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: None,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_consumed_watch_id_never_drops_the_next_watch_verdict() {
    let dir = std::env::temp_dir().join(format!("jack-454-watch-{}", unique()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // The durable report log of an EARLIER process in this session: it already delivered and
    // consumed `watch-1`, the id a fresh process mints first (watch_output.rs:1621).
    let log_path = dir.join("reports.ndjson");
    std::fs::write(log_path.with_extension("consumed"), "watch-1\n").unwrap();

    let channel = NotificationChannel::new().with_log(log_path.clone());
    let registry =
        WatchRegistry::new(dir.clone(), "454-watch").with_notify(notify_closer(channel.clone()));
    // A `command` watch: its exit is a terminal verdict with no judge wired, which is the same
    // `notify` → consumed-check drop point a finished file watch hit in the live case.
    let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
        .with_interval(Duration::from_millis(80));
    let ctx = ctx_at(&dir);

    let armed = tool
        .call(
            json!({
                "action": "arm",
                "source": "command",
                "target": "echo done",
                "description": "the build log watch",
                "goal": "the build finishes and reports its result",
            }),
            &ctx,
        )
        .await;
    assert!(
        matches!(armed, Outcome::Ok { .. }),
        "the watch must arm: {armed:?}"
    );
    let watch_id = registry
        .all()
        .first()
        .map(|w| w.id().to_string())
        .expect("armed");

    // Wait for the watcher to reach its terminal verdict. The verdict is deposited on the channel
    // by `notify_closer`; the drop happens in `NotificationChannel::notify` (agent.rs:1451), so a
    // finished watcher with no terminal report in the queue is the defect.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut terminal_delivered = false;
    while Instant::now() < deadline {
        if channel
            .drain()
            .iter()
            .any(|n| n.terminal && n.handle.id == watch_id)
        {
            terminal_delivered = true;
            break;
        }
        // #671: an empty `live()` set is NOT the signal that the verdict will never arrive.
        // `mark_finished()` — which makes `is_finished()` true and so removes the watcher from
        // `live()` (watch_output.rs:992-1001, 1115-1118) — runs STRICTLY BEFORE `emit()`, which is
        // what deposits the terminal notification (watch_output.rs:2093-2102, #470). Breaking on
        // the first empty `live()` drain therefore used to land in the window between the two and
        // find the notification not yet deposited. Keep draining until the terminal emit follows
        // (guaranteed) or the deadline expires.
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        registry.live().len(),
        0,
        "the watch must have finished (`echo done` exits at once)"
    );
    assert!(
        terminal_delivered,
        "the terminal verdict for `{watch_id}` was never delivered — a terminal notification whose \
         id the durable `.consumed` sidecar already holds is dropped by NotificationChannel::notify \
         (crates/jack-core/src/agent.rs:1451)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
