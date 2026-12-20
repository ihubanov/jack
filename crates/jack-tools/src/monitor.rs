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
//! and no notification ever fired. That refusal writes one `jack_provider::debug` line naming the
//! tool and the call context (#491): it used to be silent, so "no sink" was invisible in `--debug`.
//!
//! Since #491 the whole lifecycle is logged, not just the refusal: `armed=` at spawn, one
//! `window=` per delivered window, and `exit=` with the ending, alongside `refused=`. They are
//! written where the event is **produced** (the tool's own sampler), so they prove the tool
//! emitted a window with that content — not that a lead was woken by it:
//! [`MonitorSink::event`] returns `()`, and so does the report channel's `notify`, so a sink that
//! drops an event is unobservable from either side. What is measured is the producer.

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

/// How many bytes of one window are held in memory to hand to the sink (#564).
///
/// The drain accumulates every byte the script printed since the last sample, and the soak
/// measured that at 1 310 775 bytes per window — memory held and re-copied roughly once a second
/// for output the lead mostly never reads. The bytes past this bound are already on disk at the
/// job's `output_path` (written before the bound is applied, so the file still holds every byte)
/// and every rendered window names that path.
///
/// The lead only ever reads the HEAD of a window: its fold keeps the first 24 000 chars. This
/// bound is well above that in any encoding, so no text the model sees is lost.
///
/// Measured effect on the #564 soak: **none on RSS growth** (7.32 → 6.98 MiB/min for the byte-
/// heavy arm, inside run-to-run noise, with the cap demonstrably live at 262 144 bytes/window
/// against 1 310 775). Bounding the buffer is therefore hardening against a needlessly large
/// allocation, not the cause of the linear term — which the same soak located in monitor text
/// retained in conversation history (29.4 MB vs 2.9 MB transcripts between arms).
const WINDOW_INLINE_MAX_BYTES: usize = 256 * 1024;

/// Append `text` to `buf`, stopping at `max` bytes on a char boundary.
///
/// The bytes that do not fit are dropped from the in-memory window only — the log file is
/// written before this is called, so the job's `output_path` still holds every byte and every
/// rendered window names it.
fn push_capped(buf: &mut String, text: &str, max: usize) {
    let room = max.saturating_sub(buf.len());
    if room == 0 {
        return;
    }
    let mut cut = room.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    buf.push_str(&text[..cut]);
}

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

/// One watch that is still live in this session (#471).
///
/// The tool reads this from its [`MonitorSink`] for two things the model needs at arm time: the
/// **live set** it reports back (so a lead can see what it already has running) and the
/// **duplicate check** (so the same resource is not watched twice). Ages are whole seconds because
/// that is what a model or a row needs — the session keeps the instants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWatch {
    /// The job id reused by every event of this watch.
    pub id: String,
    /// The model's `description` label.
    pub description: String,
    /// The script being watched — the resource, as the one line the model can recognise.
    pub command: String,
    /// Seconds since the watch was armed.
    pub age_secs: u64,
    /// The file holding this job's complete combined stdout+stderr.
    ///
    /// Carried on the live listing since #772: a watch's opened view is a TAIL of that file, so the
    /// surface needs the path when the row is built rather than only from a later event.
    pub output_path: PathBuf,
}

impl LiveWatch {
    /// The one line the tool result prints for this watch (#471): `id (age) "label": command`.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "- {} ({}s) \"{}\": {}",
            self.id,
            self.age_secs,
            self.description,
            command_summary(&self.command)
        )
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
    /// The script's process-group leader, so a session can stop exactly this watch (#471): the
    /// same handle a background shell job carries (`ShellJob::process_group`).
    pub process_group: Option<u32>,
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

    /// The watches this session still has live (#471).
    ///
    /// Default: none. The tool reads it to report the live set at arm time and to find a watch on
    /// the same command; a sink with no registry therefore behaves exactly as before.
    fn live(&self) -> Vec<LiveWatch> {
        Vec::new()
    }

    /// Stop one live watch by id (#471), returning whether a stop was issued.
    ///
    /// Default: `false` — a sink with no registry has nothing to stop, and the tool then refuses a
    /// duplicate instead of claiming a replacement it did not perform. The product sink signals the
    /// watch's process group, the same primitive `TaskStop` uses for a background shell.
    fn stop(&self, _id: &str) -> bool {
        false
    }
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
    /// #914: the watches this TOOL still owns, so dropping it ends them.
    ///
    /// The sampler thread, not a timer, is the thing that must not outlive its owner — and the
    /// strongest owner a tool can name is itself. Dropping the tool drops this, which signals every
    /// group it armed. A session that drops the tool (or a test whose runtime ends) therefore
    /// leaves nothing behind, which the cap alone could never guarantee.
    owned: Arc<Mutex<Vec<u32>>>,
}

/// #914: dropping the tool ends every watch it still owns.
///
/// The cap is a timer inside a sampler thread, and a dropped runtime or a session exit does not
/// wait for it — so the group is signalled here as well. Groups are removed as each watch closes,
/// so only genuinely live ones are left to kill, and an already-dead group is ESRCH.
///
/// Every field is shared (`Arc`), so this fires with the LAST clone: a watch armed by one clone and
/// still listed in the shared `owned` is taken down when the session finally drops its copy.
impl Drop for MonitorTool {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let groups = self
                .owned
                .lock()
                .map(|mut owned| std::mem::take(&mut *owned))
                .unwrap_or_default();
            for group in groups {
                crate::bash::kill_group_of(group);
            }
        }
    }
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
            owned: Arc::new(Mutex::new(Vec::new())),
            sample_interval: SAMPLE_INTERVAL,
            shell: crate::bash::profile_shell(),
            // #428: the same resolved answer `Bash` uses — a monitor must not be a way to run a
            // command that `Bash` would have confined.
            confinement: crate::bash::confinement_from_process(),
        }
    }

    /// A `Monitor` tool with no sink: it refuses every call.
    ///
    /// This is the shape a `--invoke-tool` run, a probe, or an embedder with no session gets. A
    /// spawned child is NOT this shape: it shares its session's sink (#491). Advertising a tool
    /// that would start a script nobody is woken by is worse than not advertising it, so the
    /// refusal is explicit — and (#491) logged with the call context before it is returned.
    #[must_use]
    pub fn unwired() -> Self {
        Self {
            sink: None,
            owned: Arc::new(Mutex::new(Vec::new())),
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
                },
                // #298: optional, and only for the record. A description says WHAT is running; a
                // purpose says what the watch is FOR ("wait for the deploy to go green"), which is
                // the sentence a resumed session has to judge "is this still relevant?" against. It
                // is not required, because a watch the model could not explain is still a watch.
                "purpose": {
                    "type": "string",
                    "description": "Optional one-line purpose: what you are watching FOR and when it is finished, e.g. \"wait for PR 42's CI to go green\". Recorded with the watch so a session resumed on this id can judge whether re-arming it is still relevant."
                }
            },
            "required": ["command", "description"]
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(sink) = self.sink.clone() else {
            // #491: the refusal used to be silent, so a session that could not arm a Monitor left
            // no trace at all — the operator saw only the model's paraphrase. Name the tool and the
            // context the call came from, so a `--debug` log says WHICH construction lacked a sink.
            jack_provider::debug::log(&format!(
                "tool=Monitor refused=no-background-report-sink call_id={} cwd={} \
                 (this tool set was built outside a live session: --dump-tools/--invoke-tool, or an \
                 embedder that wired no session sink)",
                ctx.call_id,
                ctx.cwd.display()
            ));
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
        let timeout_given = input.get("timeoutSeconds").is_some();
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
        // #471: no silent duplicate pollers. A watch on the same command is REPLACED when the
        // session can stop the old one (the product sink can: it owns the process group), and
        // refused by name when it cannot. Either way the lead is told — never silently doubled.
        // This runs AFTER the timeout check: replacing first would stop a live watch for a call
        // that is then refused, leaving nothing watching.
        let mut replaced: Option<LiveWatch> = None;
        if let Some(existing) = sink
            .live()
            .into_iter()
            .find(|watch| same_watch(&watch.command, &command))
        {
            if sink.stop(&existing.id) {
                replaced = Some(existing);
            } else {
                return Outcome::error(format!(
                    "Monitor: an identical watch is already live — {} ({}s, \"{}\"), and this \
                     session cannot stop it. Refusing to arm a second poller on the same resource.",
                    existing.id, existing.age_secs, existing.description
                ));
            }
        }

        let id = next_job_id();
        let dir = sink.output_dir();
        let output_path = dir.join(format!("{id}.log"));
        if let Err(err) = jack_config::create_private_dir_all(&dir) {
            return Outcome::error(format!(
                "Monitor: cannot create the job output directory {}: {err}",
                dir.display()
            ));
        }
        // The command may be confined exactly as a `Bash` call is (#428). The spec is built from
        // the same context fields, so a monitor cannot widen what the session allows.
        let spec = self.confinement.then(|| crate::bash::sandbox_spec(ctx));
        let mut command_builder = Command::new(&self.shell);
        // #709: re-assert the scratch temp dir after the shell's startup files have run, or a
        // runner whose rc exports `TMPDIR` hands the script the operator's home instead.
        command_builder
            .arg("-c")
            .arg(format!(
                "{}; {}; {}",
                crate::bash::tmpdir_reassert(),
                crate::bash::shim_path_reassert(),
                command
            ))
            .current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // #745: its own SESSION, so the timeout kill still takes the script's descendants — the
        // same reason `Bash` does it — AND the script holds no controlling terminal. A watch
        // command is a tool command like any other: without `setsid` it kept the TUI's tty as its
        // ctty, so a script that prompts or merely calls `tcsetattr` knocked the operator's pane
        // out of raw mode. `setsid` leaves the child as leader of a new group whose id is its pid,
        // which is exactly what `track_group` and the group kill below need, so the kill path is
        // unchanged.
        #[cfg(unix)]
        crate::bash::apply_own_session(&mut command_builder);
        // #604: a monitor script is a tool process, so its temp dir is the session's scratch tree.
        // Same helper `Bash` uses, for the same reason `confinement_from_process` above is shared:
        // the two must never be able to disagree about what this session runs under.
        crate::bash::apply_scratch_tmpdir(&mut command_builder, ctx.scratch_tmpdir.as_deref());
        // #827: the exec-time build floor, same helper and same reason as `Bash`.
        crate::bash::apply_shim_path(&mut command_builder, ctx.shim_path.as_deref());
        // #385: a monitor script is a tool child too, so no secret-bearing variable is inherited.
        crate::child_env::apply_child_env_scrub(&mut command_builder);
        if let Some(spec) = spec.as_ref() {
            if let Err(err) = crate::bash::apply_confinement(&mut command_builder, spec) {
                return Outcome::error(err);
            }
        }
        // #689: the same spawn/exit gate `Bash` takes. `track_group` below is what makes the group
        // visible to the exit path, so the fork-to-register window is identical here — a `^D` in it
        // would miss the script and leave it running past Jack.
        #[cfg(unix)]
        let spawning = crate::bash::spawn_gate()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut child = match command_builder.spawn() {
            Ok(child) => child,
            Err(err) => return Outcome::error(format!("Monitor: failed to start `sh`: {err}")),
        };
        #[cfg(unix)]
        crate::bash::track_group(child.id());
        #[cfg(unix)]
        drop(spawning);
        #[cfg(unix)]
        let process_group = Some(child.id());
        #[cfg(not(unix))]
        let process_group = None;
        // #914: the TOOL owns this group too, so dropping the tool ends the watch even when the
        // sampler is still parked on a cap that will never fire. `owned` is shared by every handle
        // to the tool, which is what makes the drop reach a watch armed by a cloneless
        // `Arc<MonitorTool>` the session holds.
        #[cfg(unix)]
        if let Ok(mut owned) = self.owned.lock() {
            owned.push(child.id());
        }
        // Announce the job NOW, not at its first window: the first sample can be a whole interval
        // away, and a session that shows running work must see this one while nothing has printed.
        sink.started(MonitorJob {
            id: id.clone(),
            description: description.clone(),
            command: command.clone(),
            output_path: output_path.clone(),
            timeout_secs,
            process_group,
        });
        // #298: write the watch down HERE, at arm time, and not only on the way out. An OOM kill
        // and a `SIGKILL` run no exit hook at all, and they are the ways a session actually dies on
        // the lanes — a record written only at exit is the one a crash never writes. Placed after
        // `spawn` for the same reason the `armed=` line is: only a watch that really started is
        // worth a resumed session trying again.
        crate::watches_record::record(&crate::watches_record::WatchRecord::new(
            id.clone(),
            crate::watches_record::KIND_MONITOR,
            &command,
            &description,
            &ctx.cwd,
            Some(timeout_secs),
            input
                .get("purpose")
                .and_then(Value::as_str)
                .map(str::to_string),
        ));
        // #491: `armed=` — the first lifecycle line, emitted AFTER the spawn so it names a job that
        // really started and an id that really exists. Logging it before `spawn` could report a
        // watch for a script that failed to start.
        jack_provider::debug::log(&format!(
            "tool=Monitor armed={id} command={} timeout={timeout_secs}s",
            one_line(&command)
        ));

        // Both pipes are drained on their own threads into ONE buffer, so the sampler sees a
        // single merged stream and a full pipe buffer can never wedge the script.
        let pending: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let log = Arc::new(Mutex::new(
            // #578: monitor output is command output under the config home; born 0600, not 0644.
            jack_config::open_private_truncate(&output_path)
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
                            // The log is written and flushed per chunk, so a `tail -f` on the
                            // path the tool result names shows what the lead has been told. A log
                            // that could not be created is skipped, never fatal: the script's
                            // output still reaches the lead through the window. The exact bytes
                            // are written, not a re-encoded copy, so the file is a faithful
                            // record even across a chunk boundary that splits a character.
                            if let Ok(mut guard) = log.lock() {
                                if let Some(file) = guard.as_mut() {
                                    let _ = file.write_all(&chunk[..n]);
                                    let _ = file.flush();
                                }
                            }
                            if let Ok(mut buf) = pending.lock() {
                                // #564: no `into_owned()` per chunk — the common case borrows the
                                // chunk and appends it straight into the bounded window buffer.
                                match std::str::from_utf8(&chunk[..n]) {
                                    Ok(text) => {
                                        push_capped(&mut buf, text, WINDOW_INLINE_MAX_BYTES)
                                    }
                                    Err(_) => {
                                        let text = String::from_utf8_lossy(&chunk[..n]);
                                        push_capped(&mut buf, &text, WINDOW_INLINE_MAX_BYTES);
                                    }
                                }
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
        let tool_owned = Arc::clone(&self.owned);
        std::thread::spawn(move || {
            // #914: the watch is OWNED by this sampler. Whatever ends it — its own cap, the script
            // exiting, a sink that stops it, or this thread being dropped with the runtime — the
            // whole process group goes with it. Before this the group was killed on exactly one
            // path (the cap) and merely *forgotten* on the others, so a watch whose cap had not yet
            // fired was left reparented to init: `an_endless_watch_is_told_its_cap` returned on a
            // 1 s cap it never waited out and the `while :` loop outlived the test binary, holding
            // an inherited `flock` on a shared build lock for 61 minutes.
            let owner = crate::bash::GroupGuard::new(child.id());
            // #564: `pending` used to be emptied with `std::mem::take`, which hands the grown
            // buffer to the event and leaves a fresh empty one for the drains to grow again to
            // the same size — once per window, forever. Taking the buffer to the event and
            // installing an empty one with the SAME capacity keeps the drains from repeating the
            // doubling chain, and copies no bytes to do it.
            //
            // This is hygiene, not the #564 fix: the same re-soak showed the RSS linear term
            // unchanged when the buffer was bounded, so the growth is not this allocation.
            let take = |pending: &Arc<Mutex<String>>| -> String {
                match pending.lock() {
                    Ok(mut buf) => {
                        let capacity = buf.capacity();
                        let window = std::mem::take(&mut *buf);
                        *buf = String::with_capacity(capacity);
                        window
                    }
                    Err(_) => String::new(),
                }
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
                    // #491: `window=` — the sampler's own record that it EMITTED this window. It is
                    // logged immediately before the event is handed over, so "the tool had output"
                    // and "the tool told its sink" are the same instant; what the sink did with it
                    // is not observable here (see the module note on the producer boundary).
                    jack_provider::debug::log(&format!(
                        "tool=Monitor window={job_id} bytes={} lines={} first={} \
                         sample_interval_ms={}",
                        window.len(),
                        window.lines().count(),
                        one_line(&window),
                        interval.as_millis()
                    ));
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
                        owner.kill_now();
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
            // #914: the watch is over, so its group is no longer anyone's to stop — the guard below
            // must not fire after a later `Bash` reuses the same pid as a group id.
            owner.disarm();
            #[cfg(unix)]
            if let Ok(mut owned) = tool_owned.lock() {
                owned.retain(|group| *group != child.id());
            }
            // #491: the terminal residue is a window like any other, so it gets the same line —
            // otherwise the closing output would be missing from `--debug` while the mid-stream
            // windows were all there, and a tail lost to the #431 race would look like one.
            if !window.is_empty() {
                jack_provider::debug::log(&format!(
                    "tool=Monitor window={job_id} bytes={} lines={} first={} \
                     sample_interval_ms={}",
                    window.len(),
                    window.lines().count(),
                    one_line(&window),
                    interval.as_millis()
                ));
            }
            // #491: `exit=` — the last lifecycle line. `job_id` is borrowed here and moved into the
            // event below, so the log must be written first. `ending`/`code` are separate fields
            // because `MonitorExit::describe` is prose (`code=none` covers a signal and a timeout).
            let (ending, code) = debug_ending(exit);
            jack_provider::debug::log(&format!(
                "tool=Monitor exit={job_id} ending={ending} code={code} timeout={timeout_secs}s"
            ));
            // #298: the watch ended by itself, so its own line is stamped `exited` BEFORE the
            // terminal event. Whatever ended it — the script returning, the cap firing, a stop —
            // the session did not take it, and a resumed session must not be offered it as
            // something the exit interrupted.
            crate::watches_record::ended(&job_id, crate::watches_record::EXITED);
            sampler_sink.event(MonitorEvent {
                id: job_id,
                description: label,
                command: script,
                output: window,
                output_path: path,
                exit: Some(exit),
            });
        });

        // #471: the model-visible live set. `started` has already registered this watch, so the
        // list includes it — the lead can see the whole set, not just the one it just armed.
        let live = sink.live();
        let mut content = format!(
            "Monitoring \"{description}\" in the background ({id}). You will be woken with its \
             output as it prints, and once more when it exits (timeout {timeout_secs}s).\n\
             Full output: {}",
            output_path.display()
        );
        if let Some(old) = &replaced {
            content.push_str(&format!(
                "\nReplaced the previous watch on the same command: {} ({}s, \"{}\").",
                old.id, old.age_secs, old.description
            ));
        }
        // #471: make the bound explicit at arm time — a command with no exit condition must not
        // look unbounded just because the cap is a default rather than an argument.
        if !timeout_given {
            content.push_str(&format!(
                "\nNo `timeoutSeconds` was given, so the default cap of {timeout_secs}s applies."
            ));
        }
        if looks_unbounded(&command) {
            content.push_str(&format!(
                "\nThis command has no exit condition; it will be killed at {timeout_secs}s \
                 (bounded, not unbounded)."
            ));
        }
        if !live.is_empty() {
            content.push_str(&format!("\nLive watches ({}):", live.len()));
            for watch in &live {
                content.push('\n');
                content.push_str(&watch.line());
            }
        }
        Outcome::Ok {
            content,
            data: Some(json!({
                "id": id,
                "description": description,
                "command": command,
                "outputPath": output_path.display().to_string(),
                "timeoutSeconds": timeout_secs,
                "defaultTimeout": !timeout_given,
                "replaced": replaced.as_ref().map(|w| w.id.clone()),
                "liveWatchCount": live.len(),
                "liveWatches": live.iter().map(|w| json!({
                    "id": w.id,
                    "description": w.description,
                    "command": w.command,
                    "ageSeconds": w.age_secs,
                })).collect::<Vec<_>>(),
                "background": true,
            })),
        }
    }
}

/// A one-line summary of a shell script for the model-facing live set (#471): its first non-empty
/// line, collapsed and truncated, so a long watch does not flood the result.
fn command_summary(command: &str) -> String {
    const MAX: usize = 120;
    let first = command
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let collapsed: String = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX {
        collapsed
    } else {
        let head: String = collapsed.chars().take(MAX).collect();
        format!("{head}…")
    }
}

/// The one-line form of a script or a window for a `--debug` lifecycle record (#491).
///
/// Deliberately [`command_summary`] rather than a second truncator: a `--debug` line that cut text
/// differently from the live set would make two views of the same job disagree about what it ran.
/// A window is collapsed the same way, so its first line is one `key=value` field and a multi-line
/// batch cannot break the record into several lines.
fn one_line(text: &str) -> String {
    command_summary(text)
}

/// The `--debug` spelling of how a job ended (#491): separate key=value fields, because
/// [`MonitorExit::describe`] is prose. `code=none` covers both a signal and a timeout kill.
fn debug_ending(exit: MonitorExit) -> (&'static str, String) {
    match exit {
        MonitorExit::Exited(Some(code)) => ("exited", code.to_string()),
        MonitorExit::Exited(None) => ("signal", "none".to_string()),
        MonitorExit::TimedOut(_) => ("timed_out", "none".to_string()),
    }
}

/// Whether two watch commands are the same resource (#471), ignoring only whitespace layout — a
/// re-typed command with different spacing is the same poller, not a new one.
fn same_watch(a: &str, b: &str) -> bool {
    let norm = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    norm(a) == norm(b)
}

/// Whether a watch command looks like a loop with no exit condition (#471) — the incident's
/// `while :` shape and its close cousins. Advisory only: it never changes what runs, it makes the
/// cap explicit in the arm message so "unbounded loop" is never silently accepted.
fn looks_unbounded(command: &str) -> bool {
    const SHAPES: [&str; 8] = [
        "while :",
        "while true",
        "while 1",
        "for (( ; ;",
        "for ((;;",
        "until false",
        "tail -f",
        "tail -F",
    ];
    let compact: String = command.split_whitespace().collect::<Vec<_>>().join(" ");
    SHAPES.iter().any(|shape| compact.contains(shape))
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

    /// #564: a window stops growing at the bound, so the per-window buffer cannot be re-grown to
    /// the full byte volume the script printed.
    #[test]
    fn a_window_buffer_stops_at_the_bound() {
        let mut buf = String::new();
        for _ in 0..64 {
            push_capped(&mut buf, &"x".repeat(8192), WINDOW_INLINE_MAX_BYTES);
        }
        assert_eq!(buf.len(), WINDOW_INLINE_MAX_BYTES);
        assert!(
            buf.capacity() < WINDOW_INLINE_MAX_BYTES * 4,
            "capacity ran away"
        );
    }

    /// A window under the bound is passed through untouched — the `until` loop that prints once
    /// is the documented pattern and must not be truncated.
    #[test]
    fn a_small_window_is_not_truncated() {
        let mut buf = String::new();
        push_capped(&mut buf, "ready\n", WINDOW_INLINE_MAX_BYTES);
        assert_eq!(buf, "ready\n");
    }

    /// The cut lands on a char boundary, so a multi-byte script line cannot panic the drain. The
    /// one-byte prefix puts the naive cut mid-character on purpose.
    #[test]
    fn the_window_cut_lands_on_a_char_boundary() {
        let mut buf = String::new();
        push_capped(&mut buf, &format!("a{}", "\u{20ac}".repeat(10)), 4);
        assert_eq!(buf, "a\u{20ac}");
    }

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
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn temp_dir(tag: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-monitor-{tag}"))
    }

    /// The `--debug` capture shared by every row in this test binary (#491).
    ///
    /// `jack_provider::debug::install` is process-wide and **first-wins**, so two rows that each
    /// installed a sink would race: the first to run would own the log and the other's assertion
    /// would read an empty capture. So one sink, installed once behind a `OnceLock`, shared by
    /// every row that reads the log — and each row selects its OWN lines (by job id, or by its own
    /// call context), because the capture is cumulative.
    #[derive(Default)]
    struct Capture(Mutex<Vec<String>>);

    impl Capture {
        /// A snapshot of everything logged so far.
        fn lines(&self) -> Vec<String> {
            self.0.lock().map(|lines| lines.clone()).unwrap_or_default()
        }
    }

    impl jack_provider::debug::DebugSink for Capture {
        fn log(&self, message: &str) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(message.to_string());
        }
    }

    /// The one debug sink this test binary installs, installed on first use.
    fn debug_capture() -> Arc<Capture> {
        static CAPTURE: std::sync::OnceLock<Arc<Capture>> = std::sync::OnceLock::new();
        CAPTURE
            .get_or_init(|| {
                let capture = Arc::new(Capture::default());
                assert!(
                    jack_provider::debug::install(capture.clone()),
                    "the jack-tools test binary installs the debug sink exactly once"
                );
                capture
            })
            .clone()
    }

    /// Wait until the capture holds a line carrying every needle, or the bound expires.
    ///
    /// The lifecycle lines are written from the sampler thread, so a reader waits rather than
    /// assuming the log has caught up. Returns whether a line was seen, so a caller asserts on
    /// that instead of on a snapshot that may still be short.
    fn wait_for_line(capture: &Capture, needles: &[String], bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        loop {
            if capture
                .lines()
                .iter()
                .any(|line| needles.iter().all(|needle| line.contains(needle.as_str())))
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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

        let recorder = Recorder::new(dir.to_path_buf()).0;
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
        let recorder = Recorder::new(dir.to_path_buf()).0;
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
        let closed = Recorder::new(dir.to_path_buf())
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
        let closed = Recorder::new(dir.to_path_buf())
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
        let Outcome::Error { message, .. } = outcome else {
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
        let Outcome::Error { message, .. } = outcome else {
            panic!("an unwired Monitor must refuse: {outcome:?}");
        };
        assert!(
            message.contains("no background-report sink"),
            "the refusal must say why: {message}"
        );
    }

    /// #491: the refusal leaves a trace. Before this the only symptom was the model's paraphrase
    /// (or nothing at all in an interactive session, where the error is not rendered to the
    /// operator), so a session that could not arm a Monitor was undiagnosable. The `--debug` line
    /// names the tool, the refusal class, and the call context, so it says WHICH construction had
    /// no sink rather than only that one did.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unwired_refusal_is_logged_with_its_context() {
        // `debug::install` is process-wide and first-wins, so this binary has ONE capture and every
        // row selects its own line by shape (below) rather than owning a sink of its own.
        let capture = debug_capture();
        let dir = temp_dir("unwired-log");
        let tool = MonitorTool::unwired();
        let outcome = tool
            .call(
                json!({"command": "echo hi", "description": "no sink"}),
                &ctx(&dir),
            )
            .await;
        assert!(
            !outcome.is_ok(),
            "an unwired Monitor must still refuse: {outcome:?}"
        );
        let lines = capture.lines();
        assert!(
            lines.iter().any(|line| line.contains("tool=Monitor")
                && line.contains("refused=no-background-report-sink")
                && line.contains("cwd=")
                && line.contains("call_id=")),
            "the refusal must be logged with the tool and the call context: {lines:?}"
        );
    }

    /// #491: a Monitor's WHOLE lifecycle is observable in `--debug`, not only the refusal — armed
    /// with the spawned id and its command, one line per emitted window, and the exit with its
    /// code. All four shapes in ONE row, because the rows are one report:
    /// `armed=`/`window=`/`exit=` plus the already-existing `refused=`.
    ///
    /// This row lives here, NOT behind `jack-cli/live-transport`: CI's `test` job runs
    /// `cargo test --workspace --features jack-tui/tui` and enables no such feature, so a witness
    /// written behind it would compile out and a green job would prove nothing.
    ///
    /// The mid-stream window is made unambiguous rather than likely. The script prints
    /// `LIFECYCLE-491`, then blocks on a gate file only this test can create, then prints
    /// `DONE-491`. The `LIFECYCLE-491` window is therefore mid-stream by control flow: it is
    /// asserted while the gate is still ABSENT, so nothing had released the script. Removing the
    /// mid-stream `window=` line then leaves at most the closing window, and the `>= 2` count below
    /// reds; a bare `echo` could have arrived entirely as the closing residue and hidden that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_monitors_whole_lifecycle_is_logged_in_debug() {
        let capture = debug_capture();
        let dir = temp_dir("lifecycle");

        // --- refused -------------------------------------------------------------------------
        // Its own call id, so the assertion selects THIS row's refusal rather than any other row's.
        let refused_ctx = ToolContext {
            call_id: "m-lifecycle-491".into(),
            ..ctx(&dir)
        };
        let refused = MonitorTool::unwired()
            .call(
                json!({"command": "echo hi", "description": "no sink"}),
                &refused_ctx,
            )
            .await;
        assert!(
            !refused.is_ok(),
            "an unwired Monitor must refuse: {refused:?}"
        );
        let refused_lines = capture.lines();
        assert!(
            refused_lines
                .iter()
                .any(|line| line.contains("tool=Monitor")
                    && line.contains("refused=no-background-report-sink")
                    && line.contains("call_id=m-lifecycle-491")
                    && line.contains("cwd=")),
            "the refusal must name its sink and its own call: {refused_lines:?}"
        );

        // --- armed, and mid-stream while the script is still gated ---------------------------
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
                        "echo LIFECYCLE-491; while [ ! -e '{}' ]; do sleep 0.02; done; \
                         echo DONE-491",
                        gate.display()
                    ),
                    "description": "lifecycle",
                    "timeoutSeconds": 5,
                }),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { data, .. } = outcome else {
            panic!("the watch arms: {outcome:?}");
        };
        let id = data.expect("structured payload")["id"]
            .as_str()
            .expect("an id on the arm result")
            .to_string();

        // armed: names the id the payload returned, the script's first line, and the cap.
        assert!(
            wait_for_line(
                &capture,
                &[
                    format!("tool=Monitor armed={id}"),
                    "command=echo LIFECYCLE-491;".to_string(),
                    "timeout=5s".to_string(),
                ],
                Duration::from_secs(10),
            ),
            "the arm must be logged with its id, command and timeout: {:?}",
            capture.lines()
        );

        // The gate is still absent, so the script cannot have printed DONE-491 yet: a
        // `first=LIFECYCLE-491` window observed now is mid-stream by construction.
        assert!(
            !gate.exists(),
            "the script must still be gated when the first window is asserted"
        );
        assert!(
            wait_for_line(
                &capture,
                &[
                    format!("tool=Monitor window={id}"),
                    "first=LIFECYCLE-491 sample_interval_ms=".to_string(),
                ],
                Duration::from_secs(10),
            ),
            "the mid-stream window must be logged for {id}: {:?}",
            capture.lines()
        );

        // Release the script; its last line can now only be the terminal residue.
        std::fs::write(&gate, b"go").expect("release the script");
        assert!(
            Recorder::new(dir.to_path_buf())
                .0
                .wait_for_exit(&events, Duration::from_secs(10)),
            "no terminal event within 10s"
        );

        // --- the residue window, and the exit ------------------------------------------------
        assert!(
            wait_for_line(
                &capture,
                &[
                    format!("tool=Monitor window={id}"),
                    "first=DONE-491 sample_interval_ms=".to_string(),
                ],
                Duration::from_secs(10),
            ),
            "the terminal residue must be logged for {id}: {:?}",
            capture.lines()
        );
        assert!(
            wait_for_line(
                &capture,
                &[
                    format!("tool=Monitor exit={id}"),
                    "ending=exited".to_string(),
                    "code=0".to_string(),
                    "timeout=5s".to_string(),
                ],
                Duration::from_secs(10),
            ),
            "the exit must be logged with its ending and code: {:?}",
            capture.lines()
        );

        // At least TWO window lines for THIS id — one per emission, selected on the id so no other
        // row's `window=` (nor this row's `armed=`) can satisfy the count. This is the assertion
        // that a removed mid-stream line reds: the residue alone is exactly one.
        let windows = capture
            .lines()
            .iter()
            .filter(|line| line.contains(&format!("tool=Monitor window={id} ")))
            .count();
        assert!(
            windows >= 2,
            "the mid-stream window and the residue are two lines for {id}, got {windows}: {:?}",
            capture.lines()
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

    /// #914: an endless scanner — the `while :` loop from the incident.
    const ENDLESS: &str = "while :; do sleep 0.2; done";

    /// #914: kills every process group its sink armed, when the row ends.
    ///
    /// A `#[tokio::test]` runtime is dropped the instant the row returns, and the sampler thread
    /// goes with it — so a watch whose cap has not fired is never killed by its own timer. Before
    /// this the endless-loop row returned at once on a 1 s cap it never waited out, and the
    /// `while :` loop was reparented to init; on the build host one held an inherited `flock` on
    /// the shared build lock for 61 minutes and queued three other lanes behind it.
    ///
    /// The sink records each armed group where it hears about it — exactly what the product
    /// `MonitorRelay` does with `MonitorJob::process_group` — so a row needs no per-test
    /// bookkeeping: declare the reaper BEFORE the sink and the runtime, so it drops after both.
    ///
    /// This is test hygiene on top of the product fix, not instead of it: the product guard
    /// (`bash::GroupGuard`) is what makes the watch itself kill its group, and the reaper catches
    /// the residue of a row that returns mid-watch.
    #[cfg(unix)]
    struct Reaper {
        groups: Arc<Mutex<Vec<u32>>>,
    }

    #[cfg(unix)]
    impl Reaper {
        fn new() -> Self {
            Self {
                groups: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn groups(&self) -> Arc<Mutex<Vec<u32>>> {
            Arc::clone(&self.groups)
        }
    }

    #[cfg(unix)]
    impl Drop for Reaper {
        fn drop(&mut self) {
            let groups = self
                .groups
                .lock()
                .map(|groups| groups.clone())
                .unwrap_or_default();
            for group in groups {
                crate::bash::kill_group_of(group);
            }
        }
    }

    /// #914: every live member of `group`, from `/proc`. A zombie has already exited, so it counts
    /// as gone — this asserts about processes that are still RUNNING.
    ///
    /// `pid (comm) state ppid pgrp`, and `comm` may contain spaces and parens, so the fields are
    /// read after the LAST `)`.
    #[cfg(target_os = "linux")]
    fn group_members(group: u32) -> Vec<u32> {
        let mut members = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return members;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let Some(state) = fields.next() else { continue };
            let _ppid = fields.next();
            if fields.next().and_then(|f| f.parse::<u32>().ok()) == Some(group)
                && !matches!(state, "Z" | "X")
            {
                members.push(pid);
            }
        }
        members
    }

    /// #914: wait up to two seconds for `group` to be gone, returning whether it was.
    #[cfg(target_os = "linux")]
    fn wait_for_group_gone(group: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if group_members(group).is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        group_members(group).is_empty()
    }

    /// A sink with the same live-set registry the product sink keeps, so the tool's live-set and
    /// duplicate arms are exercised through the trait (#471) rather than against a stub that could
    /// never answer `live()`.
    struct LiveSink {
        dir: PathBuf,
        live: Arc<Mutex<Vec<LiveWatch>>>,
        stopped: Arc<Mutex<Vec<String>>>,
        can_stop: bool,
        /// #914: the armed process groups, as `MonitorRelay` keeps them.
        groups: Arc<Mutex<Vec<u32>>>,
    }

    impl LiveSink {
        fn new(dir: PathBuf, can_stop: bool, groups: Arc<Mutex<Vec<u32>>>) -> Arc<Self> {
            Arc::new(Self {
                dir,
                live: Arc::new(Mutex::new(Vec::new())),
                stopped: Arc::new(Mutex::new(Vec::new())),
                can_stop,
                groups,
            })
        }

        /// #914: the group of the one live watch, for an assertion about its lifetime.
        fn only_group(&self) -> u32 {
            self.groups
                .lock()
                .ok()
                .and_then(|groups| groups.first().copied())
                .expect("the watch armed a process group")
        }

        fn ids(&self) -> Vec<String> {
            self.live
                .lock()
                .map(|live| live.iter().map(|watch| watch.id.clone()).collect())
                .unwrap_or_default()
        }

        fn stopped_ids(&self) -> Vec<String> {
            self.stopped.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    impl MonitorSink for LiveSink {
        fn output_dir(&self) -> PathBuf {
            self.dir.clone()
        }

        fn started(&self, job: MonitorJob) {
            // #914: the group is recorded where the product sink keeps it, so a row can assert on
            // the watch's lifetime and the `Reaper` can take it down when the row ends.
            if let Some(group) = job.process_group {
                if let Ok(mut groups) = self.groups.lock() {
                    groups.push(group);
                }
            }
            if let Ok(mut live) = self.live.lock() {
                live.push(LiveWatch {
                    id: job.id,
                    description: job.description,
                    command: job.command,
                    age_secs: 0,
                    output_path: job.output_path,
                });
            }
        }

        fn event(&self, event: MonitorEvent) {
            if event.exit.is_some() {
                if let Ok(mut live) = self.live.lock() {
                    live.retain(|watch| watch.id != event.id);
                }
            }
        }

        fn live(&self) -> Vec<LiveWatch> {
            self.live
                .lock()
                .map(|live| live.clone())
                .unwrap_or_default()
        }

        fn stop(&self, id: &str) -> bool {
            if !self.can_stop {
                return false;
            }
            if let Ok(mut live) = self.live.lock() {
                live.retain(|watch| watch.id != id);
            }
            if let Ok(mut stopped) = self.stopped.lock() {
                stopped.push(id.to_string());
            }
            true
        }
    }

    fn live_sink_tool(sink: Arc<LiveSink>) -> MonitorTool {
        MonitorTool::new(sink)
            .with_sample_interval(Duration::from_millis(50))
            .with_confinement(false)
    }

    /// #471 point 1: the arm result carries the live set, so a lead can see what it already has
    /// running instead of arming another poller blind. Two live watches are named with their ids
    /// and labels, and the count travels in the data payload too.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_arm_result_lists_every_live_watch() {
        let dir = temp_dir("live-set");
        #[cfg(unix)]
        let reaper = Reaper::new();
        #[cfg(unix)]
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        #[cfg(not(unix))]
        let sink = LiveSink::new(dir.join("jobs"), true, Default::default());
        let tool = live_sink_tool(Arc::clone(&sink));

        let first = tool
            .call(
                json!({"command": "sleep 5", "description": "poll the deploy", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        assert!(first.is_ok(), "the first watch arms: {first:?}");
        let first_id = match &first {
            Outcome::Ok { data, .. } => data
                .as_ref()
                .and_then(|d| d["id"].as_str())
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        };
        assert!(
            !first_id.is_empty(),
            "the first arm reports its id: {first:?}"
        );

        let second = tool
            .call(
                json!({"command": "sleep 6", "description": "poll the tests", "timeoutSeconds": 7}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, data } = second else {
            panic!("the second watch arms: {second:?}");
        };
        let data = data.expect("the arm result carries a data payload");
        assert_eq!(
            data["liveWatchCount"],
            json!(2),
            "both watches are live: {data}"
        );
        assert!(
            content.contains("Live watches (2):"),
            "the result lists the live set: {content}"
        );
        assert!(
            content.contains("poll the deploy") && content.contains("poll the tests"),
            "both labels are named: {content}"
        );
        assert!(
            content.contains(&first_id),
            "the earlier watch is named by id: {content}"
        );
    }

    /// #471 point 2: a second watch on the SAME resource must not become a second poller. When the
    /// session can stop the old one, it is stopped and replaced, and the result says so.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identical_watch_replaces_the_live_one() {
        let dir = temp_dir("replace");
        #[cfg(unix)]
        let reaper = Reaper::new();
        #[cfg(unix)]
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        #[cfg(not(unix))]
        let sink = LiveSink::new(dir.join("jobs"), true, Default::default());
        let tool = live_sink_tool(Arc::clone(&sink));

        let first = tool
            .call(
                json!({"command": "sleep 5", "description": "poll the pipeline", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        let first_id = match &first {
            Outcome::Ok { data, .. } => data
                .as_ref()
                .and_then(|d| d["id"].as_str())
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        };

        // The same command, re-typed with different whitespace: the same poller, not a new one.
        let second = tool
            .call(
                json!({"command": "sleep  5", "description": "poll again", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, data } = second else {
            panic!("the replacement arms: {second:?}");
        };
        assert!(
            content.contains("Replaced the previous watch on the same command"),
            "the replacement is stated: {content}"
        );
        assert_eq!(
            data.expect("data payload")["replaced"],
            json!(first_id),
            "the replaced watch is named"
        );
        assert_eq!(
            sink.stopped_ids(),
            vec![first_id],
            "exactly the old one was stopped"
        );
        assert_eq!(sink.ids().len(), 1, "one poller on the resource, not two");
    }

    /// The refusal arm: a session that cannot stop the old watch must refuse rather than claim a
    /// replacement it did not perform, and it names the watch that is already there.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_duplicate_is_refused_when_the_session_cannot_stop_it() {
        let dir = temp_dir("refuse");
        #[cfg(unix)]
        let reaper = Reaper::new();
        #[cfg(unix)]
        let sink = LiveSink::new(dir.join("jobs"), false, reaper.groups());
        #[cfg(not(unix))]
        let sink = LiveSink::new(dir.join("jobs"), false, Default::default());
        let tool = live_sink_tool(Arc::clone(&sink));

        let first = tool
            .call(
                json!({"command": "sleep 5", "description": "the live poller", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        assert!(first.is_ok(), "{first:?}");
        let id = sink.ids().first().cloned().expect("one live watch");

        let second = tool
            .call(
                json!({"command": "sleep 5", "description": "a second poller", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Error { message, .. } = second else {
            panic!("a duplicate must be refused: {second:?}");
        };
        assert!(message.contains("already live"), "{message}");
        assert!(message.contains(&id), "the live watch is named: {message}");
        assert_eq!(
            sink.ids(),
            vec![id],
            "the live watch was not silently doubled"
        );
    }

    /// #471 point 3: a command with no exit condition gets an explicit cap in the arm message —
    /// the incident's `while :` scanner must never look unbounded just because the cap is a
    /// default. A bounded command carries no such line.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_endless_watch_is_told_its_cap() {
        let dir = temp_dir("cap");
        #[cfg(unix)]
        let reaper = Reaper::new();
        #[cfg(unix)]
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        #[cfg(not(unix))]
        let sink = LiveSink::new(dir.join("jobs"), true, Default::default());
        let tool = live_sink_tool(Arc::clone(&sink));

        let endless = tool
            .call(
                json!({
                    "command": ENDLESS,
                    "description": "scan for the merge",
                    "timeoutSeconds": 1,
                }),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, .. } = endless else {
            panic!("the endless watch arms: {endless:?}");
        };
        assert!(
            content.contains("no exit condition"),
            "the unbounded shape is called out: {content}"
        );
        assert!(
            content.contains("killed at 1s"),
            "the cap is the command's own timeout: {content}"
        );

        let bounded = tool
            .call(
                json!({"command": "echo READY", "description": "one shot", "timeoutSeconds": 6}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, .. } = bounded else {
            panic!("the bounded watch arms: {bounded:?}");
        };
        assert!(
            !content.contains("no exit condition"),
            "a bounded command is not warned: {content}"
        );

        // #914: and the endless watch must be GONE within 2 s of this row returning. Before the
        // fix this row was the leaker: it returned at once on a 1 s cap it never waited out, the
        // runtime was dropped, and the `while :` loop was reparented to init — where on the build
        // host it held an inherited `flock` on the shared build lock for 61 minutes.
        let group = sink.only_group();
        assert!(
            wait_for_group_gone(group),
            "the endless watch outlived its test: group {group} still has a live member"
        );
    }

    /// #914: dropping the TOOL ends a live endless watch, with no cap ever having fired.
    ///
    /// The cap here is the default 1200 s, so nothing but the drop can end this watch inside the
    /// row. A Jack session that exits or crashes drops its tool, and that must be enough — a monitor
    /// must not be able to outlive its owner.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_the_tool_kills_a_live_endless_watch() {
        let dir = temp_dir("drop-tool");
        let reaper = Reaper::new();
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        let tool = live_sink_tool(Arc::clone(&sink));

        let armed = tool
            .call(
                json!({"command": ENDLESS, "description": "endless watch"}),
                &ctx(&dir),
            )
            .await;
        assert!(armed.is_ok(), "the endless watch arms: {armed:?}");
        let group = sink.only_group();
        assert!(
            !group_members(group).is_empty(),
            "the watch is running before the drop"
        );

        drop(tool);
        assert!(
            wait_for_group_gone(group),
            "dropping the tool left the watch running (group {group})"
        );
    }

    /// #914: a DESCENDANT of the watch is killed with it, not just the shell that started it.
    ///
    /// `sh -c 'sleep 1000 & wait'` is the shape that leaked: the shell is one process and the
    /// `sleep` is another, so a kill aimed at the direct child alone leaves the real work behind and
    /// reparented to init. The group is what has to be signalled.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_descendant_of_the_watch_is_killed_with_the_group() {
        let dir = temp_dir("descendant");
        let reaper = Reaper::new();
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        let tool = live_sink_tool(Arc::clone(&sink));

        let armed = tool
            .call(
                json!({"command": "sleep 1000 & wait", "description": "descendant watch"}),
                &ctx(&dir),
            )
            .await;
        assert!(armed.is_ok(), "the watch arms: {armed:?}");
        let group = sink.only_group();

        // The `sleep` is a MEMBER of the group, not its leader: by here there must be more than the
        // shell in it, or the assertion below would pass while proving nothing.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut members = Vec::new();
        while Instant::now() < deadline {
            members = group_members(group);
            if members.len() > 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            members.len() > 1,
            "the watch forked a child to kill: {members:?}"
        );

        drop(tool);
        assert!(
            wait_for_group_gone(group),
            "the watch's child survived its owner (group {group}, members {members:?})"
        );
    }

    /// The default cap is stated at arm time: an omitted `timeoutSeconds` is a 1200 s bound, not
    /// an invitation to run forever.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_default_cap_is_stated_when_no_timeout_is_given() {
        let dir = temp_dir("default-cap");
        #[cfg(unix)]
        let reaper = Reaper::new();
        #[cfg(unix)]
        let sink = LiveSink::new(dir.join("jobs"), true, reaper.groups());
        #[cfg(not(unix))]
        let sink = LiveSink::new(dir.join("jobs"), true, Default::default());
        let tool = live_sink_tool(Arc::clone(&sink));

        let implicit = tool
            .call(
                json!({"command": "sleep 5", "description": "no timeout"}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, data } = implicit else {
            panic!("the watch arms: {implicit:?}");
        };
        assert!(
            content.contains("default cap of 1200s applies"),
            "the default bound is explicit: {content}"
        );
        assert_eq!(
            data.expect("data payload")["defaultTimeout"],
            json!(true),
            "the payload marks the default"
        );

        let explicit = tool
            .call(
                json!({"command": "sleep 6", "description": "an explicit timeout", "timeoutSeconds": 7}),
                &ctx(&dir),
            )
            .await;
        let Outcome::Ok { content, data } = explicit else {
            panic!("the second watch arms: {explicit:?}");
        };
        assert!(
            !content.contains("default cap"),
            "an explicit timeout carries no default note: {content}"
        );
        assert_eq!(
            data.expect("data payload")["defaultTimeout"],
            json!(false),
            "the payload marks the explicit timeout"
        );
    }
}
