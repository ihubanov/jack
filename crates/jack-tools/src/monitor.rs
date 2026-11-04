//! The `Monitor` tool (#431) — run a script in the background and wake the lead as it prints.
//!
//! ## Observed contract
//!
//! The model-facing shape (name `Monitor`, `description`, `input_schema`) is the captured `tools`
//! entry in `conformance/fixtures/tools/tools.json` (authoritative). The description is embedded
//! verbatim from that capture (`descriptions/Monitor.txt`), so the definition Jack advertises is
//! the pinned one. The schema is the capture's: two required strings (`command`, `description`)
//! and an optional integer `timeoutSeconds` (`exclusiveMinimum: 0`, `maximum: 86400`).
//!
//! The capture states the behaviour as a difference from `Bash with run_in_background: true`:
//! that one notifies **once, on exit**, while `Monitor` notifies **while the script is still
//! running**, in ~5 s windows of new output, and again on exit. Chatty scripts are fine because a
//! window coalesces.
//!
//! ## Why it exists
//!
//! `crates/jack-tools/src/descriptions/Bash.txt:22` already tells the model to "Use the Monitor
//! tool to stream events from a background process". Until this module existed that sentence
//! named a tool the build did not ship — the model was pointed at nothing, and lanes fell back to
//! blocking shell loops to watch CI. The capture is the contract; this is the implementation.
//!
//! ## The seam
//!
//! The tool owns *how* a script is started — the same profile shell, process group and sandbox
//! confinement a `Bash` call gets ([`crate::bash`] exposes those helpers to this module rather
//! than re-deriving them). The session owns *what happens with the output*: a
//! [`MonitorSink`] is handed every window and the terminal event, and is what turns them into
//! wakes. A `MonitorTool` built without a sink **refuses** rather than running a script whose
//! output nobody can be woken by — the #431 failure shape, where the call blocked, the run exited
//! and no notification ever fired.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/Monitor.txt");

/// The capture's default: "Defaults to 1200 (20 minutes)".
const DEFAULT_TIMEOUT_SECS: u64 = 1_200;

/// The capture's ceiling: "Max 86400 (24 hours)".
const MAX_TIMEOUT_SECS: u64 = 86_400;

/// The capture's sampling window: "Output is sampled every ~5 seconds".
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

/// How long a closing job waits for its pipe drains before taking the residue (#431).
///
/// A bound, not a `join()`: a descendant can outlive the script while still holding a pipe's write
/// end, and joining that drain would stall the closing notification forever — the one wake the
/// lead is guaranteed. On a normal exit the script's own write ends are closed, so its drains are
/// one `read` returning 0 from finishing and this wait ends in microseconds; the deadline is only
/// reached by a straggler, and it caps how late the terminal event can be by exactly this much.
///
/// 500 ms buys ~10x the slowest plausible scheduling delay for a drain thread that is merely
/// behind, while leaving 9.5 s of headroom inside the 10 s bound every test here waits on. Waiting
/// longer cannot rescue the descendant case at all — that drain never finishes — so a bigger
/// number would only delay the close it cannot improve.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// One batch of output, or the script's exit — what a [`MonitorSink`] is handed.
///
/// Mid-stream windows and the terminal event are the **same** type so a sink has one ordering to
/// honour: windows arrive oldest first, and exactly one [`Self::Output`] with `final_event` set
/// follows. A sink that renders the terminal event as the end of the job can therefore never
/// receive output attributed to a job it has already closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorEvent {
    /// The job id, minted by the tool and reused for every window of that job.
    pub id: String,
    /// The model's `description`, shown as the job's label.
    pub description: String,
    /// The script, recorded so a report names what was actually run.
    pub command: String,
    /// The bytes printed since the previous window (already coalesced).
    pub output: String,
    /// The file holding the job's complete combined stdout+stderr.
    pub output_path: PathBuf,
    /// Whether this is the job's last event, and how it ended when it is.
    pub exit: Option<MonitorExit>,
}

/// How a monitored script ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorExit {
    /// The script exited on its own with this status (`None` when a signal killed it).
    Exited(Option<i32>),
    /// The script outlived `timeoutSeconds` and was killed; the value is that limit.
    TimedOut(u64),
}

impl MonitorExit {
    /// The sentence a report uses for this ending.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Exited(Some(0)) => "exit code 0".to_string(),
            Self::Exited(Some(code)) => format!("exit code {code}"),
            Self::Exited(None) => "killed by a signal".to_string(),
            Self::TimedOut(secs) => format!("killed after {secs}s (timeoutSeconds)"),
        }
    }

    /// Whether this ending should read as a failure to the lead.
    #[must_use]
    pub fn is_error(self) -> bool {
        match self {
            Self::Exited(Some(0)) => false,
            Self::Exited(_) | Self::TimedOut(_) => true,
        }
    }
}

impl MonitorEvent {
    /// Whether this event closes the job.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.exit.is_some()
    }
}

/// A monitored job, as it is at spawn — handed to [`MonitorSink::started`].
///
/// The first window can be a whole sampling interval away, so a job that is only announced by its
/// first [`MonitorEvent`] is invisible for the first ~5 s. A session that shows or counts running
/// work needs it at the instant the script starts, which is what this is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorJob {
    /// The job id, reused by every event of this job.
    pub id: String,
    /// The model's `description`, shown as the job's label.
    pub description: String,
    /// The script, recorded so a report names what was actually run.
    pub command: String,
    /// The file holding the job's complete combined stdout+stderr.
    pub output_path: PathBuf,
    /// The wall-clock limit this job was started with.
    pub timeout_secs: u64,
}

/// Where a session's monitor output lives and who hears about it (#431).
///
/// Every callback runs on the job's own monitor thread, after the tool call returned — the tool
/// never blocks on the script. Ordering is fixed: [`Self::started`] once, then
/// [`Self::event`] for each window oldest first, ending with the single event whose
/// [`MonitorEvent::exit`] is set.
pub trait MonitorSink: Send + Sync {
    /// The directory this session's monitor logs belong in (created on demand).
    fn output_dir(&self) -> PathBuf;

    /// The job exists and its script has been spawned.
    ///
    /// Default: nothing. A sink that only renders windows has nothing to do here, and a no-op
    /// default keeps the trait implementable for the one-callback case.
    fn started(&self, _job: MonitorJob) {}

    /// One window of output, or the terminal event.
    fn event(&self, event: MonitorEvent);
}

/// The `Monitor` tool: a script whose output wakes the lead while it is still running.
///
/// The sink is baked in at construction (like the SAGE tools, which take their surface the same
/// way) rather than carried on [`ToolContext`]: the surface the session advertises and the sink it
/// reports through must be the same decision, and `ToolContext` is per-call state a caller could
/// forget to fill.
pub struct MonitorTool {
    sink: Option<Arc<dyn MonitorSink>>,
    /// Overridable so a test does not have to wait five real seconds per window.
    sample_interval: Duration,
    /// The shell a script runs under — the profile shell, as `Bash` uses.
    shell: String,
    /// Whether scripts are confined, resolved once from `JACK_SANDBOX` exactly as `Bash` does.
    confinement: bool,
}

impl std::fmt::Debug for MonitorTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorTool")
            .field("wired", &self.sink.is_some())
            .field("sample_interval", &self.sample_interval)
            .field("confinement", &self.confinement)
            .finish_non_exhaustive()
    }
}

impl MonitorTool {
    /// A `Monitor` tool that reports to `sink`.
    #[must_use]
    pub fn new(sink: Arc<dyn MonitorSink>) -> Self {
        Self {
            sink: Some(sink),
            sample_interval: SAMPLE_INTERVAL,
            shell: crate::bash::profile_shell(),
            // #428: the same resolved answer `Bash` uses — a monitor must not be a way to run a
            // command that `Bash` would have confined.
            confinement: crate::bash::confinement_from_process(),
        }
    }

    /// A `Monitor` tool with no sink: it refuses every call.
    ///
    /// This is the shape a `--dump-tools` surface, a probe, or an embedder with no session gets.
    /// Advertising a tool that would start a script nobody is woken by is worse than not
    /// advertising it, so the refusal is explicit.
    #[must_use]
    pub fn unwired() -> Self {
        Self {
            sink: None,
            sample_interval: SAMPLE_INTERVAL,
            shell: crate::bash::profile_shell(),
            confinement: crate::bash::confinement_from_process(),
        }
    }

    /// Override the sampling window (tests; the capture's value is [`SAMPLE_INTERVAL`]).
    #[must_use]
    pub fn with_sample_interval(mut self, interval: Duration) -> Self {
        self.sample_interval = interval;
        self
    }

    /// Override the confinement decision (tests must not race on process env).
    #[must_use]
    pub fn with_confinement(mut self, enabled: bool) -> Self {
        self.confinement = enabled;
        self
    }
}

/// The directory a session's monitor logs belong in, under its config home (#431).
///
/// One place, so both live launches write to the same tree and a resumed session can find the log
/// the tool result named: `<config-home>/monitor/<session-id>`.
#[must_use]
pub fn session_output_dir(config_home: &std::path::Path, session_id: &str) -> PathBuf {
    config_home.join("monitor").join(session_id)
}

#[async_trait]
impl Tool for MonitorTool {
    fn name(&self) -> &str {
        "Monitor"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "command": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Shell script to run as a background monitor."
                },
                "description": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Short label shown in the background tasks indicator."
                },
                "timeoutSeconds": {
                    "type": "integer",
                    "exclusiveMinimum": 0,
                    "maximum": MAX_TIMEOUT_SECS,
                    "description": "Maximum runtime IN SECONDS (not ms). Defaults to 1200 (= 20 minutes). Max 86400 (= 24h). Examples: 60 = 1 minute, 600 = 10 minutes, 3600 = 1 hour."
                }
            },
            "required": ["command", "description"]
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(sink) = self.sink.clone() else {
            return Outcome::error(
                "Monitor: this session has no background-report sink, so a monitored script's \
                 output could never wake you. Use Bash with run_in_background for a one-shot wait, \
                 or run the command in the foreground.",
            );
        };
        // The capture's required strings are non-empty (`minLength: 1`). A blank command would
        // start a shell that prints nothing and exits; a blank label would make the report
        // unattributable — both are the model's error and are fed back, not raised.
        let command = match input.get("command").and_then(Value::as_str).map(str::trim) {
            Some(command) if !command.is_empty() => command.to_string(),
            _ => return Outcome::error("Monitor: missing required `command` (a non-empty script)"),
        };
        let description = match input
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            Some(description) if !description.is_empty() => description.to_string(),
            _ => {
                return Outcome::error(
                    "Monitor: missing required `description` (a non-empty label)",
                )
            }
        };
        // `exclusiveMinimum: 0` / `maximum: 86400`, and seconds — not milliseconds. The capture
        // calls the ms mistake out by name, so it is refused rather than clamped silently: a
        // clamped 600000 would look accepted and kill the script ~7 days early instead.
        let timeout_secs = match input.get("timeoutSeconds") {
            None => DEFAULT_TIMEOUT_SECS,
            Some(value) => match value.as_u64() {
                Some(secs) if secs > 0 && secs <= MAX_TIMEOUT_SECS => secs,
                _ => {
                    return Outcome::error(format!(
                        "Monitor: `timeoutSeconds` must be an integer between 1 and \
                         {MAX_TIMEOUT_SECS} seconds (got {value}). It is IN SECONDS, not \
                         milliseconds: 600 is ten minutes."
                    ))
                }
            },
        };

        let id = next_job_id();
        let dir = sink.output_dir();
        let output_path = dir.join(format!("{id}.log"));
        if let Err(err) = std::fs::create_dir_all(&dir) {
            return Outcome::error(format!(
                "Monitor: cannot create the job output directory {}: {err}",
                dir.display()
            ));
        }
        // The command may be confined exactly as a `Bash` call is (#428). The spec is built from
        // the same context fields, so a monitor cannot widen what the session allows.
        let spec = self.confinement.then(|| crate::bash::sandbox_spec(ctx));
        let mut command_builder = Command::new(&self.shell);
        command_builder
            .arg("-c")
            .arg(&command)
            .current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own process group, so the timeout kill takes the script's descendants too — the
        // same reason `Bash` does it.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command_builder.process_group(0);
        }
        if let Some(spec) = spec.as_ref() {
            if let Err(err) = crate::bash::apply_confinement(&mut command_builder, spec) {
                return Outcome::error(err);
            }
        }
        let mut child = match command_builder.spawn() {
            Ok(child) => child,
            Err(err) => return Outcome::error(format!("Monitor: failed to start `sh`: {err}")),
        };
        #[cfg(unix)]
        crate::bash::track_group(child.id());
        // Announce the job NOW, not at its first window: the first sample can be a whole interval
        // away, and a session that shows running work must see this one while nothing has printed.
        sink.started(MonitorJob {
            id: id.clone(),
            description: description.clone(),
            command: command.clone(),
            output_path: output_path.clone(),
            timeout_secs,
        });

        // Both pipes are drained on their own threads into ONE buffer, so the sampler sees a
        // single merged stream and a full pipe buffer can never wedge the script.
        let pending: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let log = Arc::new(Mutex::new(
            std::fs::File::create(&output_path)
                .map(std::io::BufWriter::new)
                .ok(),
        ));
        // `ChildStdout` and `ChildStderr` are distinct types, so the two pipes are boxed into one
        // reader list rather than arrayed — both are `Read + Send`, which is all the drain needs.
        let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
        if let Some(out) = child.stdout.take() {
            pipes.push(Box::new(out));
        }
        if let Some(err) = child.stderr.take() {
            pipes.push(Box::new(err));
        }
        // The drains announce their own completion, so the sampler can wait for the *finish* rather
        // than for the handles — joining is not an option (see `DRAIN_GRACE`).
        let draining = Arc::new(AtomicUsize::new(pipes.len()));
        let mut readers = Vec::new();
        for mut pipe in pipes {
            let pending = Arc::clone(&pending);
            let log = Arc::clone(&log);
            let draining = Arc::clone(&draining);
            readers.push(std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
                            // The log is written and flushed per chunk, so a `tail -f` on the
                            // path the tool result names shows what the lead has been told. A log
                            // that could not be created is skipped, never fatal: the script's
                            // output still reaches the lead through the window.
                            if let Ok(mut guard) = log.lock() {
                                if let Some(file) = guard.as_mut() {
                                    let _ = file.write_all(text.as_bytes());
                                    let _ = file.flush();
                                }
                            }
                            if let Ok(mut buf) = pending.lock() {
                                buf.push_str(&text);
                            }
                        }
                    }
                }
                // Published AFTER the last `push_str`, so a sampler that sees this at zero knows
                // every byte read has already landed in `pending`.
                draining.fetch_sub(1, Ordering::AcqRel);
            }));
        }

        // The supervisor thread: sample, emit, and close the job exactly once.
        let sampler_sink = Arc::clone(&sink);
        let interval = self.sample_interval;
        let job_id = id.clone();
        let label = description.clone();
        let script = command.clone();
        let path = output_path.clone();
        let limit = Duration::from_secs(timeout_secs);
        std::thread::spawn(move || {
            let take = |pending: &Arc<Mutex<String>>| -> String {
                pending
                    .lock()
                    .map(|mut buf| std::mem::take(&mut *buf))
                    .unwrap_or_default()
            };
            let deadline = Instant::now() + limit;
            let exit = loop {
                std::thread::sleep(
                    interval.min(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .max(Duration::from_millis(20)),
                    ),
                );
                // A window of output goes out before the exit check, so the last thing a script
                // printed is never swallowed by the notification that it ended.
                let window = take(&pending);
                if !window.is_empty() {
                    sampler_sink.event(MonitorEvent {
                        id: job_id.clone(),
                        description: label.clone(),
                        command: script.clone(),
                        output: window,
                        output_path: path.clone(),
                        exit: None,
                    });
                }
                match child.try_wait() {
                    Ok(Some(status)) => break MonitorExit::Exited(status.code()),
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        #[cfg(unix)]
                        crate::bash::kill_group_of(child.id());
                        let _ = child.wait();
                        break MonitorExit::TimedOut(timeout_secs);
                    }
                    Ok(None) => {}
                    Err(_) => break MonitorExit::Exited(None),
                }
            };
            // The script's exit is visible to `try_wait` before its drains have necessarily moved
            // their last bytes into `pending`, so the residue must not be taken until they are
            // done — otherwise the script's tail is dropped from the notification (the log file
            // still has it, but the lead is never told).
            //
            // Bounded, deliberately, and NOT a `join()`: a descendant can keep a pipe's write end
            // open past the script's exit, and then the drain blocks in `read` with no end in
            // sight. Joining would hold the closing notification hostage to a process the job does
            // not own — the #431 failure shape over again. The grace covers a drain that is merely
            // one `read` behind; after it the residue is taken once and the job closes regardless.
            let grace_deadline = Instant::now() + DRAIN_GRACE;
            while draining.load(Ordering::Acquire) > 0 && Instant::now() < grace_deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Handles are dropped, not joined: the threads are unowned from here. A straggler still
            // blocked in `read` exits when the pipe closes or when the process ends.
            drop(readers);
            let window = take(&pending);
            #[cfg(unix)]
            crate::bash::untrack_group_of(child.id());
            sampler_sink.event(MonitorEvent {
                id: job_id,
                description: label,
                command: script,
                output: window,
                output_path: path,
                exit: Some(exit),
            });
        });

        Outcome::Ok {
            content: format!(
                "Monitoring \"{description}\" in the background ({id}). You will be woken with \
                 its output as it prints, and once more when it exits (timeout {timeout_secs}s).\n\
                 Full output: {}",
                output_path.display()
            ),
            data: Some(json!({
                "id": id,
                "description": description,
                "command": command,
                "outputPath": output_path.display().to_string(),
                "timeoutSeconds": timeout_secs,
                "background": true,
            })),
        }
    }
}

/// Mint a job id. Unique per process without pulling in a uuid dependency: the clock plus a
/// counter, in the same shape `Bash`'s background jobs use.
fn next_job_id() -> String {
    // `Ordering` is the module-level import, shared with the drain counter.
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("monitor-{millis:x}-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A sink that keeps every event, so the assertions read the delivered sequence itself.
    struct Recorder {
        dir: PathBuf,
        events: Arc<Mutex<Vec<MonitorEvent>>>,
    }

    impl Recorder {
        fn new(dir: PathBuf) -> (Self, Arc<Mutex<Vec<MonitorEvent>>>) {
            let events = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    dir,
                    events: Arc::clone(&events),
                },
                events,
            )
        }

        /// Block until a terminal event for the job has been recorded, or the bound expires.
        ///
        /// Returns whether the terminal event was seen, so a caller asserts on that instead of
        /// indexing a list that may still be empty and panicking out of bounds.
        fn wait_for_exit(&self, events: &Arc<Mutex<Vec<MonitorEvent>>>, bound: Duration) -> bool {
            let deadline = Instant::now() + bound;
            loop {
                if events
                    .lock()
                    .map(|e| e.iter().any(|e| e.is_terminal()))
                    .unwrap_or(false)
                {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl MonitorSink for Recorder {
        fn output_dir(&self) -> PathBuf {
            self.dir.clone()
        }

        fn event(&self, event: MonitorEvent) {
            if let Ok(mut events) = self.events.lock() {
                events.push(event);
            }
        }
    }

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            workspace_root: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            call_id: "m1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-monitor-{tag}-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// The capture's whole point: output while the script is STILL RUNNING reaches the sink, and
    /// the terminal event follows it. A build that notified only on exit would show one event
    /// here, so this discriminates the two behaviours rather than asserting "events arrived".
    ///
    /// The script is held on a gate file the test creates, not on `sleep 1`. The sleep version
    /// asserted the call returned within 500 ms and that FIRST landed within 900 ms — both
    /// scheduler-timing claims, and !1103's test job reded this row (564.9 ms for the call) in
    /// code the MR never touched. With the gate the script CANNOT exit until this test creates
    /// the file, so "the call returned while the script was still running" and "FIRST arrived
    /// before the exit" are control-flow facts. The remaining deadlines are liveness bounds on
    /// a correct implementation, not a race against the script.
    #[tokio::test(flavor = "multi_thread")]
    async fn output_arrives_while_the_script_is_still_running() {
        let dir = temp_dir("stream");
        let (sink, events) = Recorder::new(dir.join("jobs"));
        let gate = dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        let tool = MonitorTool::new(Arc::new(sink))
            .with_sample_interval(Duration::from_millis(50))
            .with_confinement(false);

        let outcome = tool
            .call(
                json!({
                    "command": format!(
                        "echo FIRST; while [ ! -e '{}' ]; do sleep 0.02; done; echo SECOND",
                        gate.display()
                    ),
                    "description": "stream two lines",
                }),
                &ctx(&dir),
            )
            .await;
        assert!(outcome.is_ok(), "the call should be accepted: {outcome:?}");
        // The call returned with the gate still absent, so the script had not exited — it cannot,
        // until this test creates the file below. A call that waited for the script could only
        // have returned after the release, and nothing has released it.
        assert!(
            !gate.exists(),
            "the tool call must return while the script is still gated"
        );
        let recorded = events.lock().map(|e| e.clone()).unwrap_or_default();
        assert!(
            !recorded.iter().any(MonitorEvent::is_terminal),
            "the watch ended before its command did: {recorded:?}"
        );

        // The first line must arrive BEFORE the script exits — that is the mid-stream window.
        // The script is still gated, so a non-terminal FIRST is mid-stream by construction; the
        // deadline only fails a sink that never receives it at all.
        let saw_first_early = {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let found = events
                    .lock()
                    .map(|e| {
                        e.iter()
                            .any(|event| !event.is_terminal() && event.output.contains("FIRST"))
                    })
                    .unwrap_or(false);
                if found {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(
            saw_first_early,
            "no mid-stream notification reached the sink while the script was gated: {:?}",
            events.lock().map(|e| e.clone()).unwrap_or_default()
        );

        // Release the script: it prints its last line and exits.
        std::fs::write(&gate, b"go").expect("release the script");

        let recorder = Recorder::new(dir.clone()).0;
        let closed = recorder.wait_for_exit(&events, Duration::from_secs(10));
        let recorded = events.lock().map(|e| e.clone()).unwrap_or_default();
        assert!(closed, "no terminal event within 10s: {recorded:?}");
        // The contract is the sequence, not how many windows it took. The number of mid-stream
        // windows is the sampler's phase — the two echoes can land in one window or in two — so
        // the count is deliberately not asserted.
        let terminals = recorded.iter().filter(|event| event.is_terminal()).count();
        assert_eq!(terminals, 1, "one terminal event: {recorded:?}");
        // The sink appends in call order, so the LAST recorded event being the terminal one is
        // what says nothing arrived after the close.
        let terminal = recorded.last().expect("a terminal event");
        assert!(terminal.is_terminal(), "last must close: {recorded:?}");
        assert_eq!(terminal.exit, Some(MonitorExit::Exited(Some(0))));
        // Each line is delivered exactly once across every window and the terminal event. The
        // concatenation is the stream, because the sink appends in call order.
        //
        // Concatenating rather than matching per event is deliberate. A line may land in a
        // mid-stream window or in the terminal event's residue — both are fine, that is the
        // sampler's phase — and a single read could in principle split one across a boundary,
        // which a per-event `contains` would call lost. "Exactly once in the stream" accepts all
        // of those and rejects the two real failures: the tail-take race this test exists to
        // catch drops SECOND entirely (count 0), and a double-take would repeat it (count 2).
        let mut delivered = String::new();
        for event in &recorded {
            delivered.push_str(&event.output);
        }
        let firsts = delivered.matches("FIRST").count();
        let seconds = delivered.matches("SECOND").count();
        assert_eq!(firsts, 1, "FIRST exactly once: {recorded:?}");
        assert_eq!(seconds, 1, "SECOND exactly once: {recorded:?}");
    }

    /// #463: the watch streams every line until the command exits, then closes — no sample ends
    /// the watch early.
    ///
    /// The command cannot reach its second line until this test creates `GATE`, so "the first
    /// line arrived while the script was still running, and no terminal event had fired" is a
    /// control-flow fact, not a scheduling guess. Same sentinel discipline as the process-tree
    /// test in `bash.rs`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_watch_streams_every_line_until_the_command_exits() {
        let dir = temp_dir("gated");
        let (sink, events) = Recorder::new(dir.join("jobs"));
        let gate = dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        let tool = MonitorTool::new(Arc::new(sink))
            .with_sample_interval(Duration::from_millis(20))
            .with_confinement(false);
        let outcome = tool
            .call(
                json!({
                    "command": format!(
                        "echo FIRST; while [ ! -e '{}' ]; do sleep 0.02; done; echo SECOND",
                        gate.display()
                    ),
                    "description": "gated two lines",
                }),
                &ctx(&dir),
            )
            .await;
        assert!(outcome.is_ok(), "the call should be accepted: {outcome:?}");

        // Wait for the first line to reach the sink while the script is blocked on the gate.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let recorded = events.lock().map(|e| e.clone()).unwrap_or_default();
            if recorded
                .iter()
                .any(|event| !event.is_terminal() && event.output.contains("FIRST"))
            {
                // The command is still blocked (the gate does not exist), so the watch must not
                // have closed: a terminal event here is a premature end.
                assert!(
                    !recorded.iter().any(MonitorEvent::is_terminal),
                    "the watch ended before its command did: {recorded:?}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the first line never reached the sink: {recorded:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Let the command finish; the watch must observe the real exit and carry the last line.
        std::fs::write(&gate, b"go").expect("release the script");
        let recorder = Recorder::new(dir.clone()).0;
        assert!(
            recorder.wait_for_exit(&events, Duration::from_secs(10)),
            "no terminal event after the command exited"
        );
        let recorded = events.lock().map(|e| e.clone()).unwrap_or_default();
        assert_eq!(
            recorded.iter().filter(|e| e.is_terminal()).count(),
            1,
            "exactly one terminal event: {recorded:?}"
        );
        assert_eq!(
            recorded.last().and_then(|e| e.exit),
            Some(MonitorExit::Exited(Some(0))),
            "the watch ends on the command's real exit: {recorded:?}"
        );
        let mut delivered = String::new();
        for event in &recorded {
            delivered.push_str(&event.output);
        }
        assert_eq!(delivered.matches("FIRST").count(), 1, "{recorded:?}");
        assert_eq!(delivered.matches("SECOND").count(), 1, "{recorded:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The script's whole output is written to the path the tool result names, so the lead can
    /// read what it was not told in full.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_full_output_is_written_to_the_reported_path() {
        let dir = temp_dir("logfile");
        let (sink, events) = Recorder::new(dir.join("jobs"));
        let tool = MonitorTool::new(Arc::new(sink))
            .with_sample_interval(Duration::from_millis(20))
            .with_confinement(false);
        let outcome = tool
            .call(
                json!({"command": "echo LOGGED-LINE", "description": "log one line"}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { data, .. } = outcome else {
            panic!("expected success, got {outcome:?}");
        };
        let path = data.expect("structured payload")["outputPath"]
            .as_str()
            .expect("outputPath")
            .to_string();
        let closed = Recorder::new(dir.clone())
            .0
            .wait_for_exit(&events, Duration::from_secs(10));
        assert!(closed, "no terminal event arrived within 10s");
        let text = std::fs::read_to_string(&path).expect("the log file is written");
        assert!(text.contains("LOGGED-LINE"), "log was {text:?}");
    }

    /// `timeoutSeconds` is enforced: a script that outlives it is killed and the terminal event
    /// says why, rather than hanging until the session ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_past_its_timeout_is_killed_and_reported_as_timed_out() {
        let dir = temp_dir("timeout");
        let (sink, events) = Recorder::new(dir.join("jobs"));
        let tool = MonitorTool::new(Arc::new(sink))
            .with_sample_interval(Duration::from_millis(50))
            .with_confinement(false);
        let Outcome::Ok { .. } = tool
            .call(
                json!({
                    "command": "echo up; sleep 30",
                    "description": "outlive the limit",
                    "timeoutSeconds": 1,
                }),
                &ctx(&dir),
            )
            .await
        else {
            panic!("expected the call to be accepted");
        };
        let closed = Recorder::new(dir.clone())
            .0
            .wait_for_exit(&events, Duration::from_secs(10));
        assert!(closed, "the timed-out job must still close");
        let recorded = events.lock().map(|e| e.clone()).unwrap_or_default();
        let last = recorded.last().expect("a terminal event");
        assert_eq!(last.exit, Some(MonitorExit::TimedOut(1)));
        assert!(
            last.exit.unwrap().is_error(),
            "a timeout reads as a failure"
        );
    }

    /// The capture calls the milliseconds mistake out by name. It is refused with a message that
    /// says seconds, not clamped into something that looks accepted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_millisecond_timeout_is_refused_rather_than_clamped() {
        let dir = temp_dir("ms");
        let (sink, _events) = Recorder::new(dir.join("jobs"));
        let tool = MonitorTool::new(Arc::new(sink)).with_confinement(false);
        let outcome = tool
            .call(
                json!({
                    "command": "echo hi",
                    "description": "ms mistake",
                    "timeoutSeconds": 600_000,
                }),
                &ctx(&dir),
            )
            .await;
        let Outcome::Error { message } = outcome else {
            panic!("a 600000-second timeout must be refused: {outcome:?}");
        };
        assert!(
            message.contains("IN SECONDS"),
            "the refusal must name the unit mistake: {message}"
        );
    }

    /// An unwired session refuses instead of starting a script nobody can be woken by.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unwired_session_refuses_instead_of_running_the_script() {
        let dir = temp_dir("unwired");
        let tool = MonitorTool::unwired();
        let outcome = tool
            .call(
                json!({"command": "echo hi", "description": "no sink"}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Error { message } = outcome else {
            panic!("an unwired Monitor must refuse: {outcome:?}");
        };
        assert!(
            message.contains("no background-report sink"),
            "the refusal must say why: {message}"
        );
    }

    /// The advertised description is the capture's, byte for byte — the gate and the drift test
    /// both read this, so a paraphrase is a failure here too.
    #[test]
    fn the_description_is_the_captured_one() {
        assert!(DESCRIPTION.starts_with("Run a script in the background and get woken up"));
        assert!(DESCRIPTION.contains("Output is sampled every ~5 seconds"));
        assert!(DESCRIPTION.contains("Defaults to 1200 (20 minutes)"));
    }

    /// The schema carries the capture's bounds, including the two required strings.
    #[test]
    fn the_schema_matches_the_captured_bounds() {
        let schema = MonitorTool::unwired().schema();
        assert_eq!(schema["required"], json!(["command", "description"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(
            schema["properties"]["timeoutSeconds"]["maximum"],
            json!(86400)
        );
        assert_eq!(
            schema["properties"]["timeoutSeconds"]["exclusiveMinimum"],
            json!(0)
        );
        assert_eq!(schema["properties"]["command"]["minLength"], json!(1));
    }
}
