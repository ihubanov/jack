//! #868 slice 2: the session half of a converted wait.
//!
//! The permission floor refuses a `sleep` long enough to hold the turn (#868 slice 1). This turns
//! the refusal into a **conversion**: the wait is armed as an ordinary `WatchOutput` watcher, the
//! run ends, and the wake arrives on its own with the result. Nothing here is a new subsystem — the
//! armer is a thin adapter over the `WatchOutput` tool, the registry and `watch_relay` the session
//! already owns, which is what keeps one wake path instead of two.
//!
//! `jack-core` decides *that* a wait should become a watcher; it cannot arm one, because it has no
//! `jack-tools` dependency. `jack_core::poll_nudge` carries the trait and the classification; this
//! module supplies the session's implementation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::Future;
use jack_core::poll_nudge::{WaitArmer, WaitConversion, SESSION_ENV_KEY};
use jack_tools::{Outcome, Tool, ToolContext, WatchRegistry};

/// Arms a converted wait by calling the session's own `WatchOutput` tool.
///
/// The tool is called rather than its internals reached into, so the conversion inherits every
/// guard a model-armed watcher gets — the live-watcher cap, the log directory, the spawn gate, the
/// confinement — with no second copy to drift.
pub struct WatchArmer {
    /// The session's `WatchOutput`, by trait object: only `call` is used.
    tool: Arc<dyn Tool>,
    /// The registry the tool arms into, for the ONE-watcher check below.
    registry: WatchRegistry,
    /// **#91**: the session's monitor sink, so a turn ending under a live monitor can name it. It is
    /// NOT needed to arm anything — a converted wait is a watcher, never a monitor — only to answer
    /// [`WaitArmer::live`], which is why it is optional.
    monitors: Option<Arc<dyn jack_tools::MonitorSink>>,
    /// The turn's working directory, so a watched command runs where the model's would have.
    cwd: PathBuf,
    /// Change key -> watcher id, for the whole SESSION.
    ///
    /// Session- and not run-scoped, deliberately: a conversion ENDS the run, so a repeat wait is
    /// necessarily a later run and a per-run latch would never see it. Behind a `Mutex` because
    /// the check and the insert must not interleave.
    armed: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for WatchArmer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchArmer")
            .field("cwd", &self.cwd)
            .field("armed", &self.armed.lock().map(|map| map.len()).ok())
            .finish()
    }
}

impl WatchArmer {
    /// Adapt the session's `WatchOutput` tool and the registry it arms into.
    #[must_use]
    pub fn new(tool: Arc<dyn Tool>, registry: WatchRegistry, cwd: PathBuf) -> Self {
        Self {
            tool,
            registry,
            monitors: None,
            cwd,
            armed: Mutex::new(HashMap::new()),
        }
    }

    /// **#91**: the same armer, also able to name live monitors.
    #[must_use]
    pub fn with_monitors(mut self, monitors: Arc<dyn jack_tools::MonitorSink>) -> Self {
        self.monitors = Some(monitors);
        self
    }

    fn armed(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.armed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl WaitArmer for WatchArmer {
    fn arm(&self, conversion: &WaitConversion) -> Result<String, String> {
        let key = conversion.key();
        // ONE watcher per change key for the session. A remembered id that has since finished or
        // been STOPPED is re-armed rather than reused: reusing it would end the turn against a
        // watcher that can no longer wake anyone.
        //
        // `is_stopped` and not just `is_finished` (#915): the tool's own same-target dedupe stops a
        // live watcher on the target, and `stop` only raises a flag — the supervisor honours it at
        // its next tick. So between the two, an id can be live and finished by neither measure
        // while already unable to report again. Handing that id back would end the turn against a
        // dead watcher.
        if let Some(id) = self.armed().get(&key).cloned() {
            let live = self
                .registry
                .all()
                .iter()
                .any(|watch| watch.id() == id && !watch.is_finished() && !watch.is_stopped());
            if live {
                return Ok(id);
            }
        }
        // A converted command runs with no tool context of its own, so the session id is handed
        // over in the environment: it is how the CI watcher finds the pipeline of the session that
        // armed it.
        let mut command = conversion.command.clone();
        if let Some(id) = std::env::var_os(SESSION_ENV_KEY) {
            let id = id.to_string_lossy().replace('\'', "'\\''");
            command = format!("{SESSION_ENV_KEY}='{id}'; {command}");
        }
        let input = serde_json::json!({
            "action": "arm",
            "goal": conversion.goal,
            "target": command,
            "source": "command",
            "description": conversion.what,
            // Re-checked on our pace, not the nap's: a watcher that kept a 590 s nap would look
            // once per ten minutes and call a fat build stalled. `max` is the deadline in looks, so
            // a wait that never resolves EXPIRES with the reason naming the ceiling instead of
            // becoming the forever-wait one layer down.
            "intervalSeconds": conversion.interval_secs,
            // Sized to the silence this wait normally shows, never the tool's 180 s default: a
            // converted wait is one that prints NOTHING until it is over, so the default window
            // would call an expected-silent nap `stalled` — and keep doing it on every look, since
            // the silence only grows. The session would get a dozen "stalled" wakes on a nap that
            // was simply still running.
            "stallSeconds": conversion.stall_secs,
            "max": conversion.max_looks(),
        });
        let ctx = ToolContext {
            workspace_root: self.cwd.clone(),
            cwd: self.cwd.clone(),
            call_id: "wait-convert".to_string(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: jack_core::scratch::session_scratch(),
            shim_path: jack_perm::session_shim(),
        };
        // Driven to completion by hand, NOT with `block_on`: a conversion is reached from inside
        // the agent loop's runtime, where a blocking `block_on` panics. Arming spawns a supervisor
        // thread and returns, so the call settles on the first poll; the cap is only a guard
        // against a future that decided to wait.
        let mut call = std::pin::pin!(self.tool.call(input, &ctx));
        let noop = futures_util::task::noop_waker();
        let mut task = std::task::Context::from_waker(&noop);
        let mut settled = None;
        for _ in 0..1_000 {
            if let std::task::Poll::Ready(outcome) = call.as_mut().poll(&mut task) {
                settled = Some(outcome);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let outcome =
            settled.ok_or_else(|| "arming a watcher did not settle within a second".to_string())?;
        match outcome {
            Outcome::Ok { data, .. } => {
                let id = data
                    .as_ref()
                    .and_then(|value| value.get("id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| "the arm answered without an id".to_string())?;
                self.armed().insert(key, id.clone());
                Ok(id)
            }
            Outcome::Error { message, .. } => Err(message),
            Outcome::Denied { reason, .. } => Err(reason),
        }
    }

    /// **#91**: what this session is actually waiting on — every live watcher and every live
    /// monitor, under the label the status line shows.
    ///
    /// Read off the two registries `jack-core` cannot see (it has no `jack-tools` dependency), which
    /// is the whole reason the ending asks the session instead of guessing from the reply.
    /// `is_finished`/`is_stopped` are both checked: a stopped watcher stops reporting only at the
    /// supervisor's next tick, so a finished flag alone can hand back a watch that cannot wake.
    fn live(&self) -> Vec<String> {
        let mut live: Vec<String> = self
            .registry
            .all()
            .iter()
            .filter(|watch| !watch.is_finished() && !watch.is_stopped())
            .map(|watch| watch.description().to_string())
            .collect();
        if let Some(monitors) = self.monitors.as_ref() {
            live.extend(monitors.live().into_iter().map(|watch| watch.description));
        }
        live
    }
}

/// The expiry a converted watcher is stopped at, re-exported for the tests.
///
/// Test-only, and gated as such: nothing outside `mod tests` reads it, so an ungated `pub fn` in a
/// binary crate is dead code under `-D warnings`.
#[cfg(test)]
#[must_use]
pub fn converted_deadline() -> u64 {
    jack_core::poll_nudge::CONVERTED_DEADLINE_SECS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-waitconvert-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A registry whose notify records every verdict, so the test sees the WAKE and not just the
    /// watcher's final row.
    fn registry(
        dir: &std::path::Path,
    ) -> (
        WatchRegistry,
        std::sync::mpsc::Receiver<(String, Option<String>)>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(dir, "s").with_notify(Arc::new(move |watch: &jack_tools::Watch| {
                let _ = tx.send((
                    watch.id().to_string(),
                    watch
                        .latest()
                        .map(|outcome| outcome.verdict.as_str().to_string()),
                ));
            }));
        (registry, rx)
    }

    fn armer(dir: &std::path::Path, registry: WatchRegistry) -> Arc<WatchArmer> {
        armer_with_stall(dir, registry, Duration::from_secs(180))
    }

    /// The armer over a tool whose DEFAULT stall window is `stall` — the tool's 180 s in production,
    /// a second or two here so the "expected silence is not a stall" relation is exercised in
    /// seconds rather than minutes.
    fn armer_with_stall(
        dir: &std::path::Path,
        registry: WatchRegistry,
        stall: Duration,
    ) -> Arc<WatchArmer> {
        let tool = Arc::new(
            jack_tools::WatchOutputTool::new(registry.clone(), jack_tools::JudgeSlot::new())
                .with_stall(stall),
        );
        Arc::new(WatchArmer::new(tool, registry, dir.to_path_buf()))
    }

    /// A wait that has already finished by the time it is looked at: the command sleeps a hair and
    /// then exits, so the exit tier concludes and the wake carries the final status.
    fn short_wait() -> WaitConversion {
        jack_core::poll_nudge::WaitConversion {
            command: "sleep 0.2; echo done".to_string(),
            goal: "the wait finishes".to_string(),
            what: "sleep".to_string(),
            interval_secs: 1,
            stall_secs: 5,
            deadline_secs: converted_deadline(),
        }
    }

    fn until(mut check: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        check()
    }

    /// THE wake half of the brief: the watcher is armed, and when the wait resolves the session is
    /// woken with a final status — not merely left with a row that says it ended.
    #[test]
    fn the_wake_arrives_with_the_final_status() {
        let dir = fixture("wake");
        let (registry, wakes) = registry(&dir);
        let armer = armer(&dir, registry.clone());

        let id = armer.arm(&short_wait()).expect("the watcher is armed");
        let (woken, verdict) = wakes
            .recv_timeout(Duration::from_secs(20))
            .expect("the resolved wait wakes the session");

        assert_eq!(woken, id);
        assert_eq!(
            verdict.as_deref(),
            Some("done-success"),
            "the wake carries the FINAL status, so the session is told what happened"
        );
        assert!(until(|| registry
            .all()
            .iter()
            .all(|watch| watch.is_finished())));
    }

    /// ONE watcher per change key, session-scoped — the reason the latch is not in `jack-core`: a
    /// conversion ends the run, so a repeat wait is necessarily a later run.
    #[test]
    fn the_same_wait_armed_twice_reuses_the_one_watcher() {
        let dir = fixture("same");
        let (registry, _wakes) = registry(&dir);
        let armer = armer(&dir, registry.clone());
        let conversion = short_wait();

        let first = armer.arm(&conversion).expect("armed once");
        let second = armer.arm(&conversion).expect("reported, not re-armed");

        assert_eq!(first, second, "the second wait reports the watcher it has");
        assert_eq!(registry.all().len(), 1, "and only one watcher exists");
        assert!(until(|| registry
            .all()
            .iter()
            .all(|watch| watch.is_finished())));
    }

    /// A converted wait is silent BY NATURE, so the stall window it is armed with must cover that
    /// silence. Armed with the tool's short default instead, a nap that is merely still running
    /// wakes the session as `stalled` — and again on every look, because the silence only grows —
    /// instead of the one wake the wait owes it. The window here (2 s) is far shorter than the
    /// silence (5 s) and the conversion's own `stallSeconds` is what bridges them.
    #[test]
    fn an_expected_silence_is_not_woken_as_a_stall() {
        let dir = fixture("silence");
        let (registry, wakes) = registry(&dir);
        let armer = armer_with_stall(&dir, registry.clone(), Duration::from_secs(2));

        let conversion = WaitConversion {
            command: "sleep 5; echo done".to_string(),
            goal: "the nap finishes".to_string(),
            what: "sleep".to_string(),
            interval_secs: 1,
            // What `for_command` sizes for a bare nap: at least the nap itself.
            stall_secs: 30,
            deadline_secs: converted_deadline(),
        };
        let id = armer.arm(&conversion).expect("armed");

        // Everything the session is told, in order, until the watcher is over.
        let mut told = Vec::new();
        while !registry.all().iter().all(|watch| watch.is_finished()) {
            if let Ok((_, verdict)) = wakes.recv_timeout(Duration::from_millis(100)) {
                told.push(verdict);
            }
        }
        while let Ok((_, verdict)) = wakes.recv_timeout(Duration::from_millis(100)) {
            told.push(verdict);
        }

        assert_eq!(
            told,
            vec![Some("done-success".to_string())],
            "exactly one wake, and it is the FINAL status — no `stalled` before it"
        );
        assert_eq!(
            registry.all()[0].id(),
            id,
            "and it is the watcher the turn is waiting on"
        );
    }

    /// The window is sized from the wait, never left at a fixed default: a bare nap carries its own
    /// silence, everything else at least the re-check pace.
    #[test]
    fn the_stall_window_covers_the_silence_being_waited_on() {
        let nap = WaitConversion::for_command("sleep 590").expect("a bare nap is a wait");
        assert!(
            nap.stall_secs >= 590,
            "a 590 s nap must not be called stalled at {}s",
            nap.stall_secs
        );

        // The operator's own poll loop (the issue's shape), copied from the core-side tests.
        let loop_wait = WaitConversion::for_command(
            "for i in $(seq 1 19); do sleep 30; glab api projects/1/pipelines/2 | tail -1; done",
        )
        .expect("the loop is a wait");
        assert!(loop_wait.stall_secs >= loop_wait.interval_secs);
        assert!(
            loop_wait.stall_secs >= jack_core::poll_nudge::CONVERTED_STALL_SECS,
            "and never below the floor, so a quiet loop is not a stall either"
        );
    }

    /// A DIFFERENT wait is a different key and gets its own watcher.
    #[test]
    fn a_different_wait_is_armed_separately() {
        let dir = fixture("diff");
        let (registry, _wakes) = registry(&dir);
        let armer = armer(&dir, registry.clone());

        let one = armer.arm(&short_wait()).expect("armed");
        let two = armer
            .arm(&WaitConversion {
                command: "sleep 0.2; echo other".to_string(),
                ..short_wait()
            })
            .expect("armed");

        assert_ne!(one, two);
        assert_eq!(registry.all().len(), 2);
        assert!(until(|| registry
            .all()
            .iter()
            .all(|watch| watch.is_finished())));
    }

    /// A key remembered after its watcher finished is RE-armed, not reused: rewiring the turn to a
    /// finished watcher would end it against something that can never wake anyone.
    #[test]
    fn a_finished_watcher_is_replaced_rather_than_reused() {
        let dir = fixture("replace");
        let (registry, _wakes) = registry(&dir);
        let armer = armer(&dir, registry.clone());
        let conversion = short_wait();

        let first = armer.arm(&conversion).expect("armed");
        assert!(until(|| registry
            .all()
            .iter()
            .all(|watch| watch.is_finished())));
        let second = armer.arm(&conversion).expect("re-armed");

        assert_ne!(first, second, "a finished watcher cannot wake anyone");
        assert_eq!(registry.live_count(), 1, "and the replacement is live");
    }

    /// #915: a watcher the tool's same-target dedupe STOPPED is reused only if it can still wake
    /// someone. `stop` raises a flag the supervisor honours at its next tick, so the row is briefly
    /// live and finished by neither measure while already unable to report again.
    #[test]
    fn a_stopped_watcher_is_replaced_rather_than_reused() {
        let dir = fixture("stopped");
        let (registry, _wakes) = registry(&dir);
        let armer = armer(&dir, registry.clone());
        let conversion = short_wait();

        let first = armer.arm(&conversion).expect("armed");
        assert!(registry.stop(&first), "the dedupe stops it");
        let second = armer.arm(&conversion).expect("re-armed");

        assert_ne!(first, second, "a stopped watcher cannot wake anyone");
    }
}
