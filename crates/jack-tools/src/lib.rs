//! # jack-tools — the `Tool` seam
//!
//! This crate owns Jack's [`Tool`] trait and the value types a tool call moves through:
//! the [`ToolContext`] it is given and the [`Outcome`] it returns. Every built-in tool
//! (Read/Write/Edit/Grep/Glob/WebFetch/Bash/Todo) *and* every tool bridged from an MCP
//! server implements this same trait, so built-ins, MCP tools, and subagents compose
//! uniformly.
//!
//! ## What is (and is not) here
//!
//! This is a **contract skeleton only**. It fixes the *shape* of the seam; it invents no
//! behavior. There are no built-in tools in this crate yet — those land at M2 against the
//! captured tool fixtures.
//!
//! ## Where permission lives
//!
//! The tool does **not** decide whether it is allowed to run. Permission is a separate
//! concern owned by `jack-perm`; [`ToolRuntime`] consults its engine *before* calling
//! [`Tool::call`] and turns a denial into [`Outcome::Denied`]. `jack-tools` therefore
//! depends on `jack-perm` (a leaf) but **not** on `jack-core`: the mapping
//! `jack-perm::Decision → Outcome` lives here (the call site), so `jack-core`'s
//! `ToolRunner` seam stays free of a permission dependency.
//!
//! ## Clean-room note
//!
//! This trait is Jack's own design (§5 names `Tool` as a seam). It reproduces no behaviour
//! of another implementation, so it carries no fixture. The per-tool *behavior* a built-in must
//! match is captured later, per tool, against the shipped CLI — see
//! `docs/provenance.md`.

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Identifier for a single tool invocation, echoed back by the model's wire protocol.
pub type CallId = String;

/// A tool's stable name, unique within a [`ToolSet`].
pub type ToolName = String;

/// A sink for a **running** tool's output chunks (#319).
///
/// `Send + Sync` because a tool may drain its child's pipes on worker threads.
pub type OutputSink = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// A background shell job as it **starts** (#431): what the session records so the job is visible
/// while it runs, and where its output is being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellJob {
    /// The job id, minted by the `Bash` tool and reused verbatim on completion, so a report is
    /// attributable to the job that produced it.
    pub id: String,
    /// The model's short description, or the command when none was supplied.
    pub description: String,
    /// The command line, recorded as the job's brief.
    pub command: String,
    /// The file the job's combined stdout+stderr is being written to.
    pub output_path: PathBuf,
    /// #431: the process group the job's shell was started in, so a targeted stop can signal the
    /// whole tree. `Some` where background jobs run (Unix); `None` where they are refused.
    pub process_group: Option<u32>,
}

/// A background shell job's **terminal** state (#431): the exit code and a bounded tail of the
/// output. The session turns this into the same kind of report a finished background subagent
/// deposits, so one fold and one wake deliver both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCompletion {
    /// The job id, matching the [`ShellJob`] that started it.
    pub id: String,
    /// The description carried from the `Bash` invocation.
    pub description: String,
    /// The command line that ran.
    pub command: String,
    /// A bounded tail of the job's combined output (the full text stays in `output_path`).
    pub output_tail: String,
    /// The shell's exit code; `None` when it was killed by a signal.
    pub exit_code: Option<i32>,
    /// #775: the signal that killed the shell, when one did. `status.code()` is `None` for both a
    /// signal death and an unreadable status, so the number is carried separately rather than
    /// inferred — otherwise the report can only say "a signal", never which one.
    pub signal: Option<i32>,
    /// #775: how long the job ran before it ended, for the death sentence.
    pub elapsed: std::time::Duration,
    /// The file holding the job's full output.
    pub output_path: PathBuf,
}

/// #775: `SIGKILL (signal 9)` — a name when the number is known, a plain number otherwise.
///
/// Re-exported from the `bash` module so the background report words a death the same way the
/// foreground result does; one wording, one place.
#[cfg(unix)]
#[must_use]
pub fn signal_label(signal: i32) -> String {
    bash::signal_label(signal)
}

/// #775: Windows carries no signal here (`signal` is always `None` from the shell path), but the
/// report still has to compile and name the number if one ever arrives.
#[cfg(not(unix))]
#[must_use]
pub fn signal_label(signal: i32) -> String {
    format!("signal {signal}")
}

impl ShellCompletion {
    /// Whether the job's exit state is a failure. A signal death is a failure too.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.exit_code != Some(0)
    }

    /// The report text a session folds to its lead: the exit state, the command, and the tail.
    ///
    /// #775: a signal death names the signal and how long the job ran, the same way the foreground
    /// result does — "killed by a signal" alone left the lead unable to tell a stop from an OOM.
    #[must_use]
    pub fn report(&self) -> String {
        let status = match (self.exit_code, self.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!(
                "killed by {} after {:.1}s",
                signal_label(signal),
                self.elapsed.as_secs_f64()
            ),
            (None, None) => "killed by a signal".to_string(),
        };
        format!(
            "Command {status}: {}\nFull output: {}\n--- output tail ---\n{}",
            self.command,
            self.output_path.display(),
            self.output_tail
        )
    }
}

/// The supervision seam for `run_in_background` shell jobs (#431).
///
/// The `Bash` tool owns *how* a shell is started (profile shell, process group, confinement — the
/// same path a foreground call takes); the session owns *what happens when it ends* (a task-registry
/// entry, a report deposit, the one wake). This trait is the boundary: a `ToolContext` without one
/// means the session has no way to be told, so the tool refuses rather than pretend.
///
/// Both callbacks are invoked from the job's own monitor thread, after the tool call returned.
pub trait BackgroundShells: Send + Sync {
    /// The directory this session's job output files belong in (created by the caller).
    fn output_dir(&self) -> PathBuf;

    /// Whether the job is still running, or `None` when this seam cannot say (#869).
    ///
    /// A watcher tailing a job's log has no child of its own to wait on, so without this it cannot
    /// tell a quiet job from a dead one and sits out the whole stall window after the producer has
    /// already exited. `None` keeps a seam that does not track jobs honest rather than guessing.
    fn is_running(&self, _job_id: &str) -> Option<bool> {
        None
    }

    /// A job has started: record it so the session shows it as running.
    fn started(&self, job: &ShellJob);

    /// A job wrote more output (#913): its log grew, so the child is alive and the stall clock
    /// restarts.
    ///
    /// Without this the registry only ever stamped a shell's `last_activity_at` at `register`, and
    /// a shell's output goes straight to its capture file — it makes no model call and no tool
    /// call, so nothing else could stamp it. At the 300 s default a watcher printing a heartbeat
    /// every 90 s therefore went to `stalled` with a fresh line in its log. A default no-op keeps
    /// a seam that does not track the clock compiling.
    fn progressed(&self, _id: &str) {}

    /// A job has reached a terminal state: deposit its report and close its record.
    fn finished(&self, completion: ShellCompletion);

    /// #1013: how long the operator's own oldest message has been waiting for this turn, or `None`
    /// when nothing waits.
    ///
    /// A foreground call BLOCKS its thread, so with a silent command the operator's words sit
    /// unseen until it ends — 41 of 569 measured messages waited over five minutes. The session
    /// owns the queue and the tool cannot (the seam stays a leaf), so this is how the tool learns
    /// to stand aside: with exactly the same `adopt_running` handover the wait budget already uses.
    ///
    /// The default is `None`, so a seam with no queue keeps every pre-#1013 path as it was.
    fn prompt_wait(&self) -> Option<Duration> {
        None
    }
}

/// The execution context handed to every [`Tool::call`].
///
/// Deliberately small: a tool needs to know *where* it may act (the workspace root and the
/// current directory) and *which* call it is serving. Anything that is policy — what the
/// tool is allowed to touch — is decided before the call, not passed in here.
#[derive(Clone)]
pub struct ToolContext {
    /// Absolute path to the workspace root. Filesystem tools confine themselves here.
    pub workspace_root: PathBuf,
    /// The process working directory the call should treat as "here".
    pub cwd: PathBuf,
    /// The id of this invocation, for correlation with the wire protocol and the UI.
    pub call_id: CallId,
    /// Additional roots a filesystem-**reading** tool may reach, beyond [`Self::workspace_root`]
    /// (`--add-dir`, spec cli-surface §3). Empty for a session started without it.
    ///
    /// This is a **scope** widening, deliberately separate from permissions: it decides *where* a
    /// read may reach, never *whether* a permission bypass applies.
    pub allowed_roots: Vec<PathBuf>,
    /// A sink for a **running** tool's output chunks (#319), or `None` when nothing is drawing
    /// live output (headless `-p`, tests). Display-only: the model still receives just the final
    /// result.
    pub output: Option<OutputSink>,
    /// #431: where a `run_in_background` `Bash` call hands its lifecycle. `None` means this
    /// session has no supervision seam (a test, an embedder, a spawn with no registry), so the
    /// tool refuses a background request instead of running it synchronously and lying about it.
    pub background: Option<Arc<dyn BackgroundShells>>,
    /// The human this session can ask (#431), or `None` when nobody can be reached.
    ///
    /// `AskUserQuestion` is the one built-in whose whole job is an interaction, and a tool cannot
    /// reach a terminal. This is the seam: the **caller** installs an
    /// [`ask_user_question::Interviewer`] when a human is on the end of a keystroke, and leaves it
    /// `None` on `-p`, in tests, and in a child with no terminal — which is exactly when the tool
    /// refuses. Same shape as [`Self::output`]: interaction wiring the tool may *use*, never policy
    /// (whether the call is allowed stays with `jack-perm`).
    pub interviewer: Option<ask_user_question::Interviewer>,
    /// #480 (note 25663): the cancellation signal for the turn that owns this call, or `None`
    /// when nothing can be stopped (headless runs without a token, tests, `-p` with no signal).
    ///
    /// A tool that blocks its thread — `Bash` is the one — cannot be reached by dropping its
    /// future, so it must poll this and stop its own work. Before this, a cancelled helper's
    /// in-flight `git commit && git push` finished and pushed AFTER the lead had stopped it.
    /// `None` keeps every pre-#480 path byte-identical.
    pub cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// #604: this session's scratch directory, or `None` when no session resolved one.
    ///
    /// The **session** owns the value: `jack_core::scratch` resolves it once at session start,
    /// before anything repoints `TMPDIR`, and the caller installs the resolved path here. A tool
    /// that starts a process sets `TMPDIR`/`TMP` on the child to this path (see
    /// `bash::apply_scratch_tmpdir`), so the temp dir an agent's shell or monitor script writes
    /// to is the session's own tree "without the model choosing it" — the operator ruling on #604.
    ///
    /// `None` is not an error and not a hole: the session also sets `TMPDIR` on its own process at
    /// start, so a child inherits the same value even when a caller left this unset. It is `None`
    /// in tests and in an embedder that never started a session, which keeps every pre-#604 spawn
    /// path byte-identical.
    pub scratch_tmpdir: Option<PathBuf>,
    /// #827: the session's local-build shim directory, or `None` when the floor is disarmed.
    ///
    /// Same shape and same owner as [`Self::scratch_tmpdir`]: the floor's arming resolves it once
    /// (`jack_perm::remote_shim::ensure`, called where `LocalBuildEngine` is wired), and a tool that
    /// starts a process prepends it to the child's `PATH` (see `bash::apply_shim_path`), so every
    /// route to a compiler — a script, a `-c` string, an `xargs` — meets a wrapper that refuses
    /// before the real binary is reached.
    ///
    /// It is the child's `PATH` only: the parent's is never mutated, so the session can still print
    /// its own. `None` is not an error — a disarmed floor, a test, an embedder that armed nothing —
    /// and leaves every pre-#827 spawn path byte-identical.
    pub shim_path: Option<PathBuf>,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The output sink is a closure with no useful rendering; show whether one is wired.
        f.debug_struct("ToolContext")
            .field("workspace_root", &self.workspace_root)
            .field("cwd", &self.cwd)
            .field("call_id", &self.call_id)
            .field("allowed_roots", &self.allowed_roots)
            .field("output", &self.output.as_ref().map(|_| "<sink>"))
            .field("background", &self.background.as_ref().map(|_| "<sink>"))
            .field("cancelled", &self.cancelled.as_ref().map(|_| "<signal>"))
            .field("scratch_tmpdir", &self.scratch_tmpdir)
            .field("shim_path", &self.shim_path)
            .finish()
    }
}

impl PartialEq for ToolContext {
    /// Equality compares the call's *scope*, not the display sink: two contexts for the same call
    /// in the same place are equal whether or not a card is drawing.
    fn eq(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.cwd == other.cwd
            && self.call_id == other.call_id
            && self.allowed_roots == other.allowed_roots
    }
}

impl Eq for ToolContext {}

impl ToolContext {
    /// The roots this session may READ from: the workspace root plus every `--add-dir` root.
    pub fn readable_roots(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.workspace_root.as_path())
            .chain(self.allowed_roots.iter().map(PathBuf::as_path))
    }

    /// Whether `path` lies inside this session's readable scope.
    ///
    /// A path is in scope when it is within the workspace root or any `--add-dir` root. Both
    /// sides are canonicalised where possible, so a session in one worktree matches a sibling
    /// main tree by real location rather than by textual prefix.
    ///
    /// This is the **scope** gate (spec cli-surface §3), a concern separate from permissions:
    /// bypassing permissions does not widen it, and adding a directory does not bypass anything.
    ///
    /// #680 moved the answer to [`outside_read::SessionScope`], which owns the two narrow
    /// widenings (`Read`/`Grep` only): a path this session's own tools wrote, and — behind
    /// `JACK_OUTSIDE_READ` — any out-of-scope path. This method is the pre-#680 rule on its own,
    /// so a caller asking "is this explicitly in scope?" keeps the byte-identical answer.
    #[must_use]
    pub fn permits_read(&self, path: &Path) -> bool {
        let target = canonical_or_self(path);
        self.readable_roots()
            .any(|root| target.starts_with(canonical_or_self(root)))
    }
    /// Install the human this session can ask (#431), returning `self` for builder chains.
    ///
    /// The caller owns this, the way it owns [`Self::output`]: a runner with a terminal wires an
    /// asker, every other runner leaves the field `None`.
    #[must_use]
    pub fn with_interviewer(mut self, interviewer: Option<ask_user_question::Interviewer>) -> Self {
        self.interviewer = interviewer;
        self
    }

    /// The human this session can ask, if any.
    #[must_use]
    pub fn interviewer(&self) -> Option<ask_user_question::Interviewer> {
        self.interviewer.clone()
    }
}

/// `p` canonicalised, or `p` unchanged when it cannot be (e.g. it does not exist yet).
pub(crate) fn canonical_or_self(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The result of a tool invocation.
///
/// This is the tool layer's own outcome. `jack-tui` carries a structurally similar
/// `ToolOutcome` for *display*; that one exists so the UI crate need not depend on this
/// crate, and `jack-core` maps between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    /// The tool ran and produced output.
    Ok {
        /// Human-readable output.
        content: String,
        /// Optional structured payload (e.g. for `--output-format stream-json`).
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// The tool ran and failed.
    Error {
        /// Failure message, fed back to the model.
        message: String,
        /// #375: whether JACK ITSELF wrote this message, rather than a tool echoing bytes it got
        /// from outside.
        ///
        /// Set at the producer ([`Outcome::harness_error`]) where the harness writes a refusal — the
        /// permission layer's deny, a pre-run guard, the runner's unavailable / invalid-argument
        /// reply — and read by the tool-result provenance gate. It is NEVER derived from the text:
        /// a tool result that merely *begins* with a refusal prefix is attacker-controlled output
        /// and must still taint.
        ///
        /// `false` is the default and the safe direction: an unflagged failure taints.
        #[serde(skip)]
        harness_authored: bool,
        /// #978: the refusal a FILE TOOL typed, carried BESIDE the flag.
        ///
        /// Needed because the two facts came apart with #976: a refusal that SHOWS lines of the file
        /// is no longer wholly jack's own text, so it must not be `harness_authored` (or the
        /// untrusted latch and the masking in jack-core are skipped and a stranger's file rides into
        /// the context unmarked — the #965 hole again). But the refusal CLASS is still jack's, and
        /// [`crate::tool_failure`] reads the class off `harness_authored`. This field keeps both: the
        /// flag says "taint this", the kind says "and it is still a not-read / stale / no-match
        /// refusal", so the recovery steer is unchanged.
        ///
        /// `None` is the safe default and means the text decides.
        #[serde(skip)]
        refusal: Option<RefusalKind>,
    },
    /// The call was denied by the permission layer; the tool never ran.
    Denied {
        /// Why it was denied, fed back to the model.
        reason: String,
        /// #800: whether a refusal came from a guard that no permission mode could have granted —
        /// the #426 SSH egress guard, the #419 untrusted-origin guard, or ANY refusal from the
        /// permission engine itself (which includes the two floors no mode bypasses, the local
        /// build floor #823 and the credential-store floor #438/#750).
        ///
        /// The distinction is what wait-convert needs. Such a refusal proves the command never
        /// ran, so a `sleep`-shaped command it refused has nothing to wait for and must not be
        /// armed as a watcher — the conversion path re-executes the command text by calling the
        /// tool directly, never re-entering the engine. Set at the producers in [`crate::runtime`],
        /// never derived from the text.
        ///
        /// So this is every refusal a permission MODE cannot grant: both guards, every engine
        /// refusal including an unapproved ask (which fails closed and does not run), the tools'
        /// own scope refusals, and a human declining over the HITL channel (which reports through
        /// `Decision::Deny` too). A decline deliberately IS covered: the conversion path runs the
        /// text without re-consulting the engine, so a declined command would otherwise execute
        /// without ever being approved.
        #[serde(default)]
        guard_refused: bool,
    },
}

/// #978: the refusal a file tool typed, carried beside the authorship flag (#976).
///
/// The two facts came apart with #976. A refusal that SHOWS lines of the file is no longer wholly
/// jack's own text, so it must not stay `harness_authored` — or the untrusted latch and the masking
/// are skipped and a stranger's file rides into the context unmarked, which is the #965 hole again.
/// But the refusal CLASS is still jack's, and `jack-core`'s `tool_failure` reads the class off the
/// authorship flag. This keeps both: the flag says "taint this", the kind says "and it is still a
/// not-read / stale / no-match refusal", so the recovery steer is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefusalKind {
    /// The file was never read (#41).
    NotRead,
    /// A `Read` of it would itself be refused on scope (#895).
    OutOfScope,
    /// It changed on disk since it was read (#887).
    Stale,
    /// The `old_string` is not in the file.
    NoMatch,
    /// The `old_string` occurs more than once and `replace_all` is false.
    NotUnique,
    /// **#997 (C)**: the tool did its job and simply found nothing to report — a watch stopped by an
    /// id that had already ended, a poll that had no news. The result is an `Error` so the model
    /// reads it as one, but it is no error OF THE WORK: nothing was asked of a file and no command
    /// failed. Typed here rather than judged from the tool's name, because the same tool can also
    /// fail for a real reason (a bad `action`, a missing registry) and that must still block.
    Quiet,
    /// #939: the new text spells an entity (`&amp;`, `&lt;`, `&gt;`, `&quot;`) that stands in CODE
    /// rather than inside a literal, where the shell or the language wanted the raw character. Its
    /// own kind so a log can count how often the inner literal state misleads the model, without
    /// reading the prose.
    ///
    /// Answerable without thinking, because the same call sent again UNCHANGED is written, so this
    /// kind can never trap a model that had a reason.
    EntityOutside,
}

impl Outcome {
    /// A successful outcome with human-readable content and no structured payload.
    #[must_use]
    pub fn ok(content: impl Into<String>) -> Self {
        Outcome::Ok {
            content: content.into(),
            data: None,
        }
    }

    /// A successful outcome with both content and a structured payload.
    #[must_use]
    pub fn ok_with_data(content: impl Into<String>, data: Value) -> Self {
        Outcome::Ok {
            content: content.into(),
            data: Some(data),
        }
    }

    /// A failed outcome whose message the TOOL produced — a nonzero exit, an I/O error, an MCP
    /// server's reply. These may carry bytes the tool read from outside, so the flag is `false`:
    /// an unflagged failure taints.
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Outcome::Error {
            message: message.into(),
            harness_authored: false,
            refusal: None,
        }
    }

    /// #978: a failed outcome that is a FILE-TOOL refusal which SHOWS part of the file (#976).
    ///
    /// The flag is `false` on purpose and that is the point: the block carries lines of a file that
    /// may be a stranger's, so the result must taint and be masked exactly as a `Read` of it is. The
    /// class travels in `refusal` instead, so the recovery steer does not lose it — see
    /// [`RefusalKind`].
    #[must_use]
    pub fn refuse(message: impl Into<String>, refusal: RefusalKind) -> Self {
        Outcome::Error {
            message: message.into(),
            harness_authored: false,
            refusal: Some(refusal),
        }
    }

    /// #375: a failed outcome whose message **JACK ITSELF WROTE** — a guard refusal, a pre-run
    /// fence, the runner's unavailable / invalid-argument reply.
    ///
    /// This is the ONLY way to set `harness_authored`, and it is set where the refusal is written,
    /// never inferred from the result text: an attacker-controlled body that merely STARTS WITH a
    /// refusal prefix must still taint.
    #[must_use]
    pub fn harness_error(message: impl Into<String>) -> Self {
        Outcome::Error {
            message: message.into(),
            harness_authored: true,
            refusal: None,
        }
    }

    /// #978: the twin of [`Self::harness_error`] for a file-tool refusal that typed its class but
    /// showed no part of the file.
    ///
    /// The class must ride BOTH arms, and only this one keeps the flag: a hit list ("the string
    /// occurs 2 times, at lines 1, 2") carries no file text, so it is entirely jack's own sentence
    /// and stays quiet. A refusal that SHOWS lines takes [`Self::refuse`] instead, because those
    /// bytes may be a stranger's. Either way [`crate::tool_failure`] reads `refusal` first, so the
    /// recovery steer never depends on the flag.
    #[must_use]
    pub fn harness_refusal(message: impl Into<String>, refusal: RefusalKind) -> Self {
        Outcome::Error {
            message: message.into(),
            harness_authored: true,
            refusal: Some(refusal),
        }
    }

    /// #997 (C): a failure the tool did its job to produce — a poll or a watch-stop that found
    /// nothing. It is an `Error` so the model reads it as one, but it is no error of the WORK, so it
    /// must not read as one at the stop gate either.
    ///
    /// `harness_authored` is set because the sentence is jack's own, and the class rides in
    /// `refusal` so [`crate::tool_failure`] types it from the producer rather than from a tool name.
    #[must_use]
    pub fn quiet(message: impl Into<String>) -> Self {
        Outcome::Error {
            message: message.into(),
            harness_authored: true,
            refusal: Some(RefusalKind::Quiet),
        }
    }

    /// #978: the [`RefusalKind`] a file tool typed, if any.
    #[must_use]
    pub fn refusal(&self) -> Option<RefusalKind> {
        match self {
            Outcome::Error { refusal, .. } => *refusal,
            _ => None,
        }
    }

    /// #375: whether jack authored this failure's message (see [`Outcome::harness_error`]).
    #[must_use]
    pub fn is_harness_authored(&self) -> bool {
        matches!(
            self,
            Outcome::Error {
                harness_authored: true,
                ..
            }
        )
    }

    /// A denied outcome.
    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        Outcome::Denied {
            reason: reason.into(),
            guard_refused: false,
        }
    }

    /// #800: a denied outcome a HARD GUARD wrote — the #426 SSH egress guard, the #419
    /// untrusted-origin guard.
    ///
    /// The only way to set [`Outcome::Denied::guard_refused`]; see that field for what reads it.
    #[must_use]
    pub fn guard_denied(reason: impl Into<String>) -> Self {
        Outcome::Denied {
            reason: reason.into(),
            guard_refused: true,
        }
    }

    /// #800: whether a hard guard wrote this denial (see [`Outcome::guard_denied`]).
    #[must_use]
    pub fn is_guard_refused(&self) -> bool {
        matches!(
            self,
            Outcome::Denied {
                guard_refused: true,
                ..
            }
        )
    }

    /// Whether this outcome was a success.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, Outcome::Ok { .. })
    }
}

/// The contract every built-in and every MCP tool implements.
///
/// Implementations are reached through `&self` (held as `Arc<dyn Tool>`) and must be
/// `Send + Sync`, because the runtime may dispatch calls from concurrent tasks. A tool
/// that needs mutable state keeps it behind its own synchronisation.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The tool's stable name, as it appears in the model's tool list.
    fn name(&self) -> &str;

    /// A one-line description shown to the model alongside the schema.
    fn description(&self) -> &str;

    /// The tool's input schema, as a JSON Schema object.
    ///
    /// Returned by value rather than as a reference so implementations may build it
    /// (e.g. from a struct via a derive) without caching it.
    fn schema(&self) -> Value;

    /// Execute one call.
    ///
    /// `input` is the raw JSON the model supplied, to be validated against [`Tool::schema`]
    /// by the caller or the tool. Errors are returned *as* [`Outcome::Error`] — the trait
    /// deliberately does not return a `Result`, so a failed tool call is a normal value the
    /// loop feeds back to the model rather than a Rust-level error.
    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome;
}

/// An ordered-by-name registry of the tools available to a session.
///
/// This is the composition seam: built-ins and MCP-bridged tools are registered here and
/// become indistinguishable to the runtime. Discovery (name → tool) and presentation
/// ([`ToolSet::definitions`]) live here; dispatch policy does not.
#[derive(Default)]
pub struct ToolSet {
    tools: BTreeMap<ToolName, Arc<dyn Tool>>,
    /// #680: the out-of-workspace read gate shared by `Read`/`Grep`, held so a launcher can open
    /// it without re-registering (see [`ToolSet::set_outside_read_gate`]). `None` for a set built
    /// by hand that has no `Read`/`Grep` to widen.
    outside_read: Option<crate::outside_read::OutsideRead>,
    /// #696: the shared observer slot this set's `Bash` holds, so a launcher can wire the session's
    /// observer in without re-registering `Bash` (see [`ToolSet::set_output_observer`]). `None` for
    /// a set built by hand that has no `Bash` to observe with.
    observer: Option<crate::observe::ObserverSlot>,
}

impl ToolSet {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool, replacing any existing tool of the same name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Point `TodoWrite` at `journal`, so the session's list is mirrored into the persisted graph
    /// (#610, RFC #609 §2).
    ///
    /// A `ToolSet::register` is a replace-by-name, so this swaps the in-memory `TodoWrite` that
    /// [`default_set_with_history_in`] put here for a journalling one while keeping this build's
    /// captured description and schema — the same idiom the CLI already uses to wire `Monitor`'s
    /// sink. Callers that never call this keep the purely in-memory tool, unchanged.
    pub fn register_with_journal(&mut self, journal: jack_graph::Journal) {
        // #932: this is the LEAD's planning surface (a child's `TodoWrite` is the read-only,
        // journal-less one), so a non-empty list written here is the plan act that lifts a ctrl+k.
        self.register(Arc::new(TodoWrite::with_journal(journal).with_lead_plan()));
    }

    /// Open or close the out-of-workspace read gate (#680).
    ///
    /// This is how a launcher enables the feature: it resolves the switch and the launch's
    /// permission posture once and flips the shared flag, rather than re-registering `Read` — a
    /// re-registered `Read` would be rebuilt from a `DescriptionEnv`, and `Read`'s description is
    /// pinned byte-for-byte against the tool capture, so the capture would become a function of an
    /// environment variable. A set that never calls this keeps the gate closed, which is the
    /// pre-#680 behaviour.
    pub fn set_outside_read_gate(&self, outside_read: &crate::outside_read::OutsideRead) {
        if let Some(gate) = &self.outside_read {
            gate.set_open(outside_read.is_open());
        }
    }

    /// The gate this set was built with (#680), for a caller that must report which arm ran.
    #[must_use]
    pub fn outside_read_gate(&self) -> Option<crate::outside_read::OutsideRead> {
        self.outside_read.clone()
    }

    /// Wire the session's output observer into the `Bash` this set already holds (#696).
    ///
    /// This exists for the same reason as [`ToolSet::set_outside_read_gate`]: `jack-cli` builds the
    /// tool set BEFORE it resolves its judge, and it must not re-register `Bash` to attach one — a
    /// rebuilt `Bash` would be constructed from scratch and would lose the `#680` created-path
    /// ledger it shares with `Read`/`Grep`, so a file a command created would stop being readable
    /// back. Filling the shared slot changes only who is asked at each look.
    ///
    /// A set that never calls this leaves every look as
    /// [`observe::Action::Continue`](crate::observe::Action::Continue), which is the pre-#696
    /// behaviour: the observer is never asked, so the switch being on costs nothing on its own.
    pub fn set_output_observer(
        &self,
        observer: std::sync::Arc<dyn crate::observe::OutputObserver>,
    ) {
        if let Some(slot) = &self.observer {
            slot.set(observer);
        }
    }

    /// The observer slot this set's `Bash` holds (#696), for a caller that must report which arm
    /// ran or must wire it later.
    #[must_use]
    pub fn output_observer_slot(&self) -> Option<crate::observe::ObserverSlot> {
        self.observer.clone()
    }

    /// Look up a tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// The names of every registered tool, in sorted order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// How many tools are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tools are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Remove every registered tool whose exact name is in `names`.
    ///
    /// This is the *removal* half of the tool-selection surface (`--disallowed-tools`, #164): a
    /// disallowed tool must become **unavailable** — not merely denied — so the model sees the
    /// observed "No such tool available" outcome and the tool is dropped from the advertised set.
    /// A name that matches nothing is ignored (an unknown tool name is silently ignored).
    pub fn disallow(&mut self, names: &BTreeSet<String>) {
        self.tools.retain(|name, _| !names.contains(name));
    }

    /// The model-facing tool definitions: `{ name, description, input_schema }` per tool.
    ///
    /// Pure shape marshalling — the same three fields every tool already carries, packaged
    /// the way the wire protocol expects them.
    #[must_use]
    pub fn definitions(&self) -> Vec<Value> {
        self.tools
            .values()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name(),
                    "description": tool.description(),
                    "input_schema": tool.schema(),
                })
            })
            .collect()
    }
}

// #91 shape 6: the waits a live session holds, for the `vitals` active-waits row. Unconditional,
// and fed by the registries that own the waits rather than by the TUI's idle loop: the checker
// (`vitals`) is compiled in the default build, so its feed has to be too.
pub mod active_waits;
// #303: an exclusive lock held by an open file description and released by the kernel, so there is
// no stale-judgement-then-unlink window to lose a freshly taken lock in.
pub mod advisory_lock;
mod ask_user_question;
mod bash;
// #1098: which agent's tool call is running on this thread, so a helper's own command is folded
// into the helper's row instead of listed a second time beside it.
pub mod tool_caller;
// #385: the child-environment secret scrub. One module, one matcher, shared by every spawn site
// that starts a tool or MCP child, so no site can keep a different idea of what a credential is.
pub mod child_env;
// #1042: a child is demoted in the OOM ranking, so a command's own memory takes the command and not
// Jack. Same call sites as the scrub above, for the same reason: one helper, no site with its own
// idea of it.
pub mod child_oom;
// #577: a worker's result as a typed value. Registered on the CHILD path only (see
// `jack_cli::subagents::ChildFactory`), never in `default_set` — the advertised name set is pinned
// against a capture that has no `Brief`.
mod brief;
// #579 (§572 §1): `Config` — read one settings layer as raw JSON. Read-only by design: the
// permission engine matches by tool NAME, so a `set` sharing this name would be allowed by any
// rule that allowed a read. Registered at the CLI layer (`turn`, `interactive`, `dump_tools`,
// `selfmap`), never in `default_set` — those names are pinned to the tool capture, which has no
// `Config`, the same reason `brief` above registers on its own path.
mod config_tool;
// #555: the browser's private display. WebSearch must never put a window on the operator's screen
// and must never run headless, so the display decision (a private Xvfb on Linux, an off-screen
// headed window elsewhere) lives here, away from the search logic.
//
// Gated on `webfetch`: every item here exists to start or position a browser, so a build with no
// HTTP client has no caller for it and would fail `-D warnings` on genuinely dead code. The
// headless **verdict** — the part the ruling actually asserts — is `headless_signals` below, whose
// tests and field contract run in every build that has tests at all.
#[cfg(feature = "webfetch")]
mod browser_display;
// #555: the headless tells a page can see, and the verdict on them. Pure data, no browser. Gated on
// `any(webfetch, test)` because its only runtime caller is the (webfetch-gated) search path: a
// default lib build with no tests has no browser to check, and an ungated copy would fail
// `-D warnings` as dead code.
#[cfg(any(feature = "webfetch", test))]
mod headless_signals;
// #1057: the one bound on a slow start, and the switches that end it. UNGATED on purpose — the
// built-in `mcp__squire__*` server is in `jack-cli`, which does not enable `webfetch`, and both
// paths to the browser helper must share this answer rather than carry a copy each.
pub mod start_watch;
// #555: the DEFAULT browser host — a Squire Jack starts on this machine, with no tunnel and no
// config. The remote endpoint stays an option (`JACK_SQUIRE_ENDPOINT`); the fleet host is only the
// live test host that exercises it. Gated with `browser_display`: it starts one and owns it.
#[cfg(feature = "webfetch")]
mod bundled_squire;
// #504: `Write`/`Edit`/`Bash` refuse to rewrite Jack's own `--debug` evidence log (`<config-home>
// debug/`). Reading it stays allowed; the Bash half is a lexical best-effort catch.
mod debug_sink;
// #856: the agent's own tools refuse to write Jack's policy paths — the settings layers, the plugin
// / hook / guards directories and the MCP configs — so a session cannot silently re-decide how this
// session and every later one behaves. The one list, the one pure rule; both tool arms and the shell
// go through it.
mod policy_paths;
// #491/#668: ONE `--debug` sink per test binary, since `debug::install` is process-wide and
// first-wins — Monitor's lifecycle rows and WatchOutput's verdict trace share it.
#[cfg(test)]
mod debug_capture;
mod deferred;
pub mod description;
mod edit;
// #929 layer B: the check by EFFECT — the protected files are looked at before and after a shell
// call and a change is reported as having happened "while" it ran, because no lexical scan can
// decide every route (a script written then run, a path assembled in node, an archive member).
#[cfg(unix)]
pub mod effect_check;
mod enter_plan;
mod exit_plan;
mod file_history;
// #646: the gate-scope feedback mezzanine — a command that names a gate switch in a write
// position gets one plain scope line on its result and is counted for the operator.
mod gate_scope;
mod glob;
#[cfg(feature = "grep-tool")]
mod grep;
// #460: `Edit`/`Write` refuse a file their own repository script generates, naming the script.
mod generated;
// #673: `~` expansion for the file tools. One resolver, the running user's home — before this no
// file tool expanded `~` at all, so `~/x` resolved under the cwd as a literal `~` component.
mod home;
mod ledger;
mod mcp_resources;
// #431: `Monitor` — a script whose output wakes the lead while it is still running. Registered by
// default in its UNWIRED form (see `default_set_with_history_in`) because the sink that turns
// output into wakes belongs to a session, not to this crate.
mod monitor;
// #590: `.ipynb` decoding for `Read`. The description promises "all cells with their outputs,
// combining code, text, and visualizations", and reading the file as text returned nbformat
// scaffolding, base64 images and metadata instead. Reached through `Read`, but the seam is public
// (`notebook::{parse, render}`, `Cell::raw`) because the parallel `NotebookEdit` lane (#591)
// serialises a notebook back through it.
mod notebook;
// #591: the write half of the notebook lane. `Read` decodes a `.ipynb`; this edits one cell and
// serialises the notebook back through the same `Cell::raw` model, so the two halves cannot drift.
mod notebook_edit;
// #680: read-only `Read`/`Grep` of a path outside the workspace — behind an off-by-default
// switch, plus the unconditional admission of paths this session's own tools wrote.
// #696: output observation for long `Bash` calls — a bounded tail plus cheap counts and clocks,
// looked at on a backing-off schedule and judged by an injected observer (Hunch in a session).
// Nothing here pattern-matches; code enforces the observer's choice, it never makes one.
pub mod observe;
mod outside_read;
#[cfg(test)]
mod probe_929;
mod read;
mod request_restart;
mod runtime;
// #574: the scan bounds every filesystem tool shares. A lane's wide `--add-dir` holds worktrees
// with multi-GB `target/` and `.cargo-target/` caches; a broad Grep walked them, decoded binaries
// and buffered every hit — 17.3 GB read, 3.8 GB RSS. `spill` bounds a RESULT already produced;
// this bounds the SCAN that would produce it.
mod scan;
// #680: whether a tool's BACKEND exists on this machine. A tool whose backend is absent at session
// start is withdrawn from the advertised set rather than offered and failed on every call.
pub mod availability;
// #626: a turn could not arm a later run. `schedule_store` is the durable store and the pure due
// decision the idle tick makes — public because `jack-cli`'s REPL owns the tick and fires it
// without a model call, exactly as `team` owns the inbox for `SendMessage`.
mod schedule;
pub mod schedule_store;
// #900: the drop guard this crate's tests use for their scratch dirs (also usable from `jack-cli`'s
// tests), so a passing or panicking test cannot leak an entry into the temp dir.
pub mod scratch;
// #544: an oversized tool result is written to disk and the model is handed the path plus a
// bounded preview, so a cut result can never be read as a complete one.
mod spill;
mod todo;
// #764: watch a log, a job, or a command and be woken when something matters — the goal stated in
// words and judged (Hunch in a session), instead of a `sleep`+`grep` loop that only sees the
// failures it predicted and holds a tool call for the whole run. Public because a session owns the
// registry, the judge and the wake, exactly as it owns `observe`'s observer and `monitor`'s sink.
pub mod watch_output;
// #298: the watches this session has armed, written down at ARM time so a crash that runs no exit
// hook still leaves behind the record a resumed session reads. Public for the same reason as
// `watch_output`: `jack-cli` installs the session's log and calls the exit finaliser.
pub mod watches_record;
mod webfetch;
mod websearch;
mod websearch_browser;
// #1019: the same idea for a call whose spelling decides NOTHING. Where the lexical classifier has
// to say `Unknown`, the workspace is looked at before and after instead of guessed about, so two
// independent proofs cannot stale each other over a call that changed nothing.
pub mod workspace_scan;
mod write;

pub use ask_user_question::{Answer, AskUserQuestion, Asker, Choice, Interviewer, Question};
// #1064 point 3: the longest one press can take to answer what it left. A request that carries the
// stop sentence waits for the press at most this long, so its bound cannot be a guess by feeling.
pub use bash::end_command_max;
#[cfg(unix)]
pub use bash::kill_foreground_children;
#[cfg(unix)]
pub use bash::kill_live_children;
// #1064 point 2: a survivor list is a STATE, and the sentence is spoken a moment after the press —
// an entry whose pid is already gone must not be called STILL RUNNING.
pub use bash::still_alive;
// #1044 point 1: what a press ends, and #1098 whose command each entry is.
pub use bash::foreground_owner;
#[cfg(not(unix))]
pub use bash::live_foreground;
pub use bash::stop_shell_group;
pub use bash::Bash;
#[cfg(unix)]
pub use bash::{forget_foreground, live_foreground, track_foreground, track_foreground_by};
pub use brief::{Brief, BRIEF_TOOL_NAME, STATUS_DONE, STATUS_UNABLE};
pub use config_tool::ConfigTool;
pub use deferred::{
    capability_key, cosine, eager_spec_matches, eager_spec_prefix, DeferredPolicy,
    DeferredRegistry, DeferredState, DeferredTool, Embedder, FindTools, Framing, Gate,
    GateCandidate, GateContext, LoadReport, LoadTrace, Relevance, Selection, TokenOverlap,
    BROWSER_MARKER, EAGER_CORE, FIND_TOOLS, GATE_THRESHOLD, SHORTLIST, STUB_SUMMARY_CHARS,
};
pub use description::{
    Dedicated, DescriptionEnv, ENTER_WORKTREE_DESCRIPTION, EXIT_WORKTREE_DESCRIPTION,
};
pub use edit::Edit;
pub use enter_plan::EnterPlanMode;
pub use exit_plan::ExitPlanMode;
pub use file_history::{
    Checkpoint, ContentHash, FileHistory, FileVersion, RestoreReport, SessionHistory,
};
pub use gate_scope::{
    attempts as gate_attempts, names_a_gate_write, take_attempts as take_gate_attempts,
    with_scope_sentence, with_scope_sentence_outcome, GATE_VARIABLES,
    SCOPE_SENTENCE as GATE_SCOPE_SENTENCE,
};
pub use glob::Glob;
#[cfg(feature = "grep-tool")]
pub use grep::Grep;
pub use home::{expand_tilde, expand_tilde_in, home_dir};
pub use ledger::{
    clear_handed_out, handed_out, new_handed_out, new_ledger, open_handed_out_store,
    rebuild_handed_out, record_handed_out, session_handed_out, session_handed_out_store,
    session_ledger, HandedOut, License, ReadLedger,
};
pub use mcp_resources::{
    resources_tool_set, ListMcpResources, McpResourceContent, McpResourceEntry, McpResourceServers,
    ReadMcpResource, ResourcePayload, LIST_MCP_RESOURCES_DESCRIPTION, LIST_MCP_RESOURCES_TOOL_NAME,
    READ_MCP_RESOURCE_DESCRIPTION, READ_MCP_RESOURCE_TOOL_NAME,
};
pub use monitor::{
    session_output_dir, LiveWatch, MonitorEvent, MonitorExit, MonitorJob, MonitorSink, MonitorTool,
    SAMPLE_INTERVAL,
};
pub use notebook::{Cell, Notebook, MAX_CELL_TEXT_CHARS, MAX_OUTPUT_TEXT_CHARS};
pub use notebook_edit::NotebookEdit;
/// #680: the out-of-workspace read switch and the gate a launcher opens.
pub use outside_read::{OutsideRead, Posture, OUTSIDE_READ_ENV};
pub use read::Read;
/// #398 HIGH-3: the built-in restart tool's own name, so the gate matches the writer's spelling.
pub use request_restart::TOOL_NAME as REQUEST_RESTART_TOOL_NAME;
pub use request_restart::{restart_approved, restart_approved_data, RequestRestart};
pub use runtime::ToolRuntime;
pub use schedule::{owner_cell, ScheduleTool};
pub use schedule_store::{Due, Fired, Schedule, ScheduleStore};
pub use todo::TodoWrite;
pub use watch_output::{
    report_block, JudgeSlot, Verdict as WatchVerdict, Watch, WatchJudge, WatchOutputTool,
    WatchRegistry,
};
pub use webfetch::WebFetch;
pub use websearch::{
    after_headless_check, create_session_args, fallback_notice, AfterCheck, Visibility, WebSearch,
};
pub use write::Write;

/// The default built-in tool set: the M1 walking-skeleton [`Bash`] tool plus the M2 filesystem
/// tools ([`Read`], [`Glob`], [`Write`], [`Edit`]). `Read`/`Write`/`Edit` share one session
/// [`ReadLedger`] so the read-before-edit precondition holds. The rest land behind the same
/// [`Tool`] trait.
#[must_use]
pub fn default_set() -> ToolSet {
    default_set_with_history(None)
}

/// The default built-in tool set, with [`Edit`]/[`Write`] additionally wired to `history` so every
/// edit captures the file's pre-edit bytes for `/rewind` (#232).
///
/// `None` is the same unwired set [`default_set`] returns — `--dump-tools`, one-shot tool
/// invocations and tests that never rewind a session. A live session passes `Some`, sharing one
/// [`SessionHistory`] between the edit tools and its per-turn scan.
///
/// The `Bash`/`Read`/`Edit` descriptions are built from the **process environment** once, here
/// (#304); [`default_set_with_history_in`] takes an explicit environment instead.
#[must_use]
pub fn default_set_with_history(history: Option<Arc<SessionHistory>>) -> ToolSet {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    default_set_with_history_in(
        history,
        &description::DescriptionEnv::from_process(&cwd, true),
    )
}

/// The built-in tool set for a spawned HELPER (#1024).
///
/// A helper's runner is built without `with_background`, so its `Bash` guidance, its input schema
/// and its `Monitor` advice must all say there is no dispatcher. That answer is stated HERE by the
/// caller — the child factory is the one place that knows — and carried into the `DescriptionEnv`
/// the description is rendered from, so the bytes and the schema read the same value.
#[must_use]
pub fn default_set_child() -> ToolSet {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    default_set_with_history_in(
        None,
        &description::DescriptionEnv::from_process(&cwd, false),
    )
}

/// The default built-in tool set described for `env` (#304).
///
/// A live session passes the environment it actually runs in, so the `Bash` guidance lists the
/// dedicated tools this build advertises and the git guide appears only in a git repository.
#[must_use]
pub fn default_set_with_history_in(
    history: Option<Arc<SessionHistory>>,
    env: &description::DescriptionEnv,
) -> ToolSet {
    // #780 note 44197: the SESSION's read ledger, not a fresh one. A set is rebuilt (a spawned
    // child's, a `/resume`, a re-registration), and a fresh ledger each time made the file the
    // session had just read unread again — the re-read loop by another route. A fresh PROCESS
    // (a test binary, `--invoke-tool`) still starts empty, which the spec's §6 relies on.
    let ledger = ledger::session_ledger();
    // #680: ONE created-path set for the whole session, shared by every tool that can observe a
    // write (`Bash`, `Write`, `Edit`, `NotebookEdit`) and by the two tools that read it back
    // (`Read`, `Grep`). The gate starts CLOSED here because a default set is built before a
    // session states its posture; a launcher opens it with `ToolSet::set_outside_read_gate`,
    // which flips the shared flag instead of re-registering (a re-registered `Read` would have to
    // re-render its byte-pinned description).
    let created = ledger::new_created();
    let gate = crate::outside_read::OutsideRead::closed();
    let scope = crate::outside_read::SessionScope::new(created.clone(), gate.clone());
    // #696: ONE observer slot, held by the set and shared with the `Bash` registered below. A
    // session resolves its judge AFTER this set is built, so it wires the observer in through
    // `ToolSet::set_output_observer` — re-registering `Bash` would lose `created` above.
    let observer = crate::observe::ObserverSlot::new();
    let mut set = ToolSet {
        outside_read: Some(gate),
        observer: Some(observer.clone()),
        ..ToolSet::new()
    };
    set.register(Arc::new(
        Bash::with_env(env)
            .with_created(created.clone())
            .with_observer_slot(observer),
    ));
    set.register(Arc::new(Read::with_scope(
        ledger.clone(),
        env,
        scope.clone(),
    )));
    set.register(Arc::new(Glob::new()));
    set.register(Arc::new(
        Edit::with_env(ledger.clone(), env)
            .with_history(history.clone())
            .with_created(created.clone()),
    ));
    set.register(Arc::new(
        Write::new(ledger.clone())
            .with_history(history)
            .with_created(created.clone()),
    ));
    // #591: the notebook half of the write surface. Registered BESIDE `Write` because it takes the
    // same `ReadLedger`: a `.ipynb` read through `Read` licenses the cell edit, exactly as a text
    // file read licenses `Edit`.
    set.register(Arc::new(NotebookEdit::new(ledger).with_created(created)));
    #[cfg(feature = "grep-tool")]
    set.register(Arc::new(Grep::with_scope(scope)));
    set.register(Arc::new(TodoWrite::new()));
    set.register(Arc::new(WebFetch::new()));
    // #680: registered here unconditionally, so this set stays a pure function of `env` and the
    // capture pin in `description::tests` never depends on the machine running it. A live launch
    // withholds it at session start when its browser backend is absent
    // (`jack_cli::surface::withhold_unavailable_backends`), using the same
    // `ToolSet::disallow` removal the `--disallowed-tools` path already uses.
    set.register(Arc::new(WebSearch::with_env(env)));
    // The plan-approval producer (#263 / T-43): `jack-cli`'s `ModeEngine` keys the plan latch on
    // this registered identity, so the registration is the half that makes the path reachable.
    set.register(Arc::new(ExitPlanMode::new()));
    // #431: `Monitor` is in the set from the start because `descriptions/Bash.txt` already points
    // the model at it — a build that omitted it named a tool the model could not call. This is the
    // UNWIRED form, which refuses with a message (and, since #491, a `--debug` line) saying why:
    // the sink that turns a script's output into wakes belongs to a live session, which replaces
    // this registration by name (a `ToolSet::register` is a replace). Both live launches and, since
    // #491, every spawned child replace it with the session's real sink; only `--dump-tools`
    // (which never calls a tool) and `--invoke-tool` (no session) keep this form.
    set.register(Arc::new(MonitorTool::unwired()));
    // #764: `WatchOutput` ships in the same UNWIRED form and for the same reason — its registry,
    // judge and wake belong to a session, which registers the wired tool by name (a `register` is a
    // replace). Unwired, a call refuses with a message rather than arming a watcher whose verdicts
    // nobody would read.
    set.register(Arc::new(WatchOutputTool::unwired()));
    // #431: the interactive question producer. Its call refuses unless the caller installed an
    // `Asker` on the context, so registering it is safe on every path — and necessary, because
    // `jack-core`'s prompt copy and `ExitPlanMode`'s description both tell the model to use it.
    set.register(Arc::new(AskUserQuestion::new()));
    // The plan-entry producer (#431): the other half of the same latch — this identity is what a
    // model calls to ASK for read-only plan mode, and the engine refuses an unregistered name
    // before any permission verdict.
    set.register(Arc::new(EnterPlanMode::new()));
    // #579: `Config` is deliberately NOT registered here. `default_set` is pinned name-for-name
    // against the tool capture (`description::tests::every_advertised_tool_
    // description_matches_the_capture`), and that capture has no `Config` — Jack has no such
    // counterpart. A capture-less Jack tool registers at the CLI layer instead, the same route
    // `Brief` takes: `turn::prepare`, `interactive`, `dump_tools` and `selfmap::tools_section`
    // each `set.register(Arc::new(ConfigTool::new()))` beside their `sage::register` call.
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trivial test tool — proves the trait is implementable and the registry works.
    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "Returns its input verbatim."
        }

        fn schema(&self) -> Value {
            serde_json::json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            })
        }

        async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
            match input.get("text").and_then(Value::as_str) {
                Some(text) => Outcome::ok(format!("{}:{text}", ctx.call_id)),
                None => Outcome::error("missing `text`"),
            }
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "c1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[tokio::test]
    async fn registry_dispatches_by_name() {
        let mut set = ToolSet::new();
        set.register(Arc::new(Echo));
        assert_eq!(set.len(), 1);

        let tool = set.get("echo").expect("registered");
        let out = tool.call(serde_json::json!({ "text": "hi" }), &ctx()).await;
        assert_eq!(out, Outcome::ok("c1:hi"));
        assert!(set.get("nope").is_none());
    }

    /// #780 note 44197: a set is REBUILT in the life of one session (a spawned child, a
    /// re-registration, `/resume`). While the ledger lived on the tools, the rebuild handed `Edit`
    /// an empty one and a file read a moment earlier was refused `File has not been read yet` —
    /// the same re-read loop as a fold, by a different route. Both sets must share one ledger.
    #[tokio::test]
    async fn a_read_licenses_an_edit_through_a_rebuilt_set() {
        let guard = crate::scratch::ScratchDir::scratch("jack-rebuilt");
        let file = guard.join("f.md");
        std::fs::write(&file, "present\n").expect("write");
        let path = file.display().to_string();
        let dir = guard.path().to_path_buf();

        let first = default_set();
        let second = default_set();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "rebuilt".into(),
            ..ctx()
        };

        let read = first.get("Read").expect("Read is registered");
        assert!(matches!(
            read.call(serde_json::json!({ "file_path": &path }), &ctx)
                .await,
            Outcome::Ok { .. }
        ));

        // The OTHER set — as if the tool set had been rebuilt after the read.
        let edit = second.get("Edit").expect("Edit is registered");
        let out = edit
            .call(
                serde_json::json!({ "file_path": &path, "old_string": "present", "new_string": "changed" }),
                &ctx,
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "a read must license an edit through a rebuilt set, got {out:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\n");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn definitions_carry_the_three_wire_fields() {
        let mut set = ToolSet::new();
        set.register(Arc::new(Echo));
        let defs = set.definitions();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0]["name"], "echo");
        assert_eq!(defs[0]["input_schema"]["required"][0], "text");
    }

    #[test]
    fn outcome_wire_shape_is_tagged_and_snake_case() {
        let json = serde_json::to_value(Outcome::denied("outside workspace")).unwrap();
        assert_eq!(json["status"], "denied");
        assert_eq!(json["reason"], "outside workspace");
    }

    /// #492: the widening the caller actually supplies is the repository's worktree family. A
    /// sibling WORKTREE root in `allowed_roots` is readable, while a plain sibling directory that
    /// is not a checkout stays refused — scope widens to one repository, never to the filesystem.
    ///
    /// A real `git worktree` (not merely another directory) is grown on purpose: the gate's job
    /// is to admit the checkout a lane was given, and the lane workflow depends on the pair
    /// (`workspace_root` = primary/one task tree, `allowed_roots` = the sibling task tree).
    #[test]
    fn sibling_worktree_in_scope_but_plain_sibling_stays_refused() {
        // Guards, so all three trees go when the test ends — pass or panic (#900).
        let ws = crate::scratch::ScratchDir::scratch("jack-492-scope-ws");
        let lane = crate::scratch::ScratchDir::scratch("jack-492-scope-lane");
        let plain = crate::scratch::ScratchDir::scratch("jack-492-scope-plain");
        let (ws, lane, plain) = (
            ws.path().to_path_buf(),
            lane.path().to_path_buf(),
            plain.path().to_path_buf(),
        );
        // `git worktree add` refuses an existing target, and `ScratchDir` already made it.
        let _ = std::fs::remove_dir_all(&lane);
        std::fs::create_dir_all(&ws).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args([
                    "-c",
                    "user.email=jack@example.invalid",
                    "-c",
                    "user.name=jack",
                ])
                .args(args)
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false)
        };
        assert!(git(&["init", "--quiet"]), "git init");
        std::fs::write(ws.join("base.txt"), "base\n").unwrap();
        assert!(git(&["add", "base.txt"]), "git add");
        assert!(git(&["commit", "--quiet", "-m", "seed"]), "git commit");
        assert!(
            git(&[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "lane",
                lane.to_str().unwrap()
            ]),
            "git worktree add"
        );
        std::fs::create_dir_all(&plain).unwrap();

        let f_ws = ws.join("plan.md");
        let f_lane = lane.join("lane.md");
        let f_plain = plain.join("secret.md");
        for f in [&f_ws, &f_lane, &f_plain] {
            std::fs::write(f, "x\n").unwrap();
        }

        // Rooted at the primary checkout; `lane` is the sibling checkout a lane workflow edits,
        // supplied exactly as `jack-cli`'s `worktree_family` supplies it.
        let ctx = ToolContext {
            workspace_root: ws.clone(),
            cwd: ws.clone(),
            call_id: "c".into(),
            allowed_roots: vec![lane.clone()],
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        assert!(ctx.permits_read(&f_ws), "the primary checkout is in scope");
        assert!(
            ctx.permits_read(&f_lane),
            "a sibling worktree root widens the read scope"
        );
        assert!(
            !ctx.permits_read(&f_plain),
            "a plain sibling directory is NOT a checkout and stays refused"
        );
    }

    /// The scope gate: a path is readable when it is inside the workspace root OR any
    /// `--add-dir` root, and NOT otherwise. Two distinct absolute trees (a worktree and a
    /// sibling main tree) exercise the real case the flag exists for.
    #[test]
    fn read_scope_is_workspace_plus_add_dir_roots_only() {
        // Guards, so all three trees go when the test ends — pass or panic (#900).
        let ws = crate::scratch::ScratchDir::scratch("jack-scope-ws");
        let main = crate::scratch::ScratchDir::scratch("jack-scope-main");
        let other = crate::scratch::ScratchDir::scratch("jack-scope-other");
        let (ws, main, other) = (
            ws.path().to_path_buf(),
            main.path().to_path_buf(),
            other.path().to_path_buf(),
        );
        let f_in_ws = ws.join("plan.md");
        let f_in_main = main.join("spec.md");
        let f_other = other.join("secret.md");
        for f in [&f_in_ws, &f_in_main, &f_other] {
            std::fs::write(f, "x\n").unwrap();
        }

        let without = ToolContext {
            workspace_root: ws.clone(),
            cwd: ws.clone(),
            call_id: "c".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        assert!(without.permits_read(&f_in_ws), "workspace root is in scope");
        assert!(
            !without.permits_read(&f_in_main),
            "a sibling main tree is OUT of scope without --add-dir"
        );
        assert!(!without.permits_read(&f_other));

        let with = ToolContext {
            allowed_roots: vec![main.clone()],
            ..without.clone()
        };
        assert!(with.permits_read(&f_in_ws));
        assert!(
            with.permits_read(&f_in_main),
            "--add-dir puts the main tree in scope"
        );
        assert!(
            !with.permits_read(&f_other),
            "an unrelated tree stays out of scope"
        );
    }
}
