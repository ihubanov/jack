//! `WatchOutput` (#764) — watch a log, a job, or a command, and be woken when something matters.
//!
//! ## The defect this answers
//!
//! The model watched a long job with a hand-written poll loop:
//!
//! ```text
//! for i in $(seq 1 19); do sleep 30; grep -E 'START|END|FAILED' out/runner.log | tail -1; done
//! ```
//!
//! Three things are wrong with that, and none of them is the sleep. It is **blind** to any failure
//! wording the model did not predict — a traceback, an `OOM`, a `permission denied`, or a hang that
//! prints nothing at all. It **burns a foreground tool call** for as long as the job runs. And it
//! reports only the last line that matched, so the evidence the judgement was made on is gone by the
//! time anyone reads it.
//!
//! The operator's ruling is the design: *watch the log output and act on certain outputs, maybe
//! using Hunch to decide whether it needs to act*. The model states the goal **in words** and this
//! module — not a regex — decides.
//!
//! ## What decides, and what code decides
//!
//! Split the way [`crate::observe`] splits it: the judgement belongs to a [`WatchJudge`] (in a
//! session, Hunch) and **code enforces the consequence**. A judge that is absent, slow, or
//! unreachable never loses output — the next look simply sees it again.
//!
//! Only three verdicts are news: [`Verdict::NeedsAttention`], a `done-*`, and [`Verdict::Stalled`].
//! [`Verdict::Progress`] updates the status and nothing else, so a chatty-but-healthy job cannot
//! wake the lead on every chunk. That is the point of the debounce: the expensive thing is a
//! **wake**, not a judge call.
//!
//! ## A no-change event does not wake (#915)
//!
//! "[`Verdict::Stalled`] wakes" is not the whole rule: a stall is re-emitted on EVERY look once the
//! window has passed, so a merely quiet job woke the turn once an interval forever. A REPEAT of the
//! same verdict with unchanged evidence is therefore not a wake — the first stalled is genuine news
//! (nothing is arriving) and every identical one after it is folded, as is a `needs-attention` whose
//! fatal signature stays in the window. `done-*` is never folded: it states how the watch ended.
//!
//! The fold is not silent. Every delivered report names how many identical events were absorbed
//! before it, so a watch that has been quiet for a while reads as quiet rather than as dead, and the
//! count is what a reader uses to see the wake it skipped.
//!
//! ## Obvious cases never reach the judge
//!
//! Four cheap short-circuits run first, each cheaper and surer than a round trip:
//!
//! 1. **A watched command's exit** is a terminal verdict carrying the exit code — known already.
//! 2. **A known fatal signature** in the new bytes (`Traceback`, `panicked`, `OOM`, `Killed`, …) is
//!    `needs-attention` naming the line. Deliberately a small fixed set: this is the *obvious* tier,
//!    and the judge exists for everything it does not know.
//! 3. **No new output** for the stall window is `stalled`. An exited command's exit wins, because
//!    nothing will print again.
//! 4. **A budget** on judge calls, so a pathological log cannot spend the session's allowance. Past
//!    it the verdict is `stalled` naming the budget, and the watcher stays armed.
//!
//! ## Why the look runs off the supervisor's thread
//!
//! A judgement is a round trip. Asking inline would hold the loop that must also notice the child
//! exiting, honour a stop, and emit the next window. Each look therefore happens its own thread
//! (`ask_judge`) under its own bound, and the supervisor only collects the answer.
//!
//! ## Deliberately not here
//!
//! No regex is required, no pattern is *parsed*, nothing is decided by matching. The optional
//! `hints` are curated lines shown to the judge as context and never applied by code.
//!
//! ## The seam
//!
//! The registry owns the watchers; a session owns the registry. Polling is always available (so a
//! watcher works with nobody listening), and [`WatchRegistry::with_notify`] adds a wake. A session
//! with no registry refuses the call rather than arming a watcher whose verdicts nobody reads.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{Outcome, Tool, ToolContext};

/// The tool's name, as the model sees it.
pub const TOOL_NAME: &str = "WatchOutput";

/// The model-facing description, embedded from the captured text so the bytes a model reads are
/// the pinned ones (the description gate requires the file to be `include_str!`-embedded).
const DESCRIPTION: &str = include_str!("descriptions/WatchOutput.txt");

/// How much new output one look reads, in bytes.
///
/// A judge is asked what is happening and the newest few KB answer that better than a megabyte would
/// while staying small enough to put in a request. A source that outruns this is not lost: the bytes
/// are on disk at the path every report names.
const WINDOW_BYTES: usize = 8 * 1024;

/// How much of a job log one look reads when it realigns to the tail.
const JOB_WINDOW_BYTES: u64 = 8 * 1024;

/// The most a job log may grow past the read position before the window realigns to its tail.
///
/// A job that prints faster than it is looked at would otherwise leave the judge permanently behind,
/// narrating history. Past this the offset jumps near the end and the report says it skipped ahead.
const MAX_LAG: u64 = 64 * 1024;

/// The default gap between looks: the issue's own debounce ("every 20 lines or 30 s").
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// The default number of new lines that forces a look before the interval elapses — the other half
/// of that debounce. A burst of output is worth reading at once; a trickle is not.
pub const DEFAULT_LINE_TRIGGER: usize = 20;

/// The default silence that reads as [`Verdict::Stalled`].
pub const DEFAULT_STALL: Duration = Duration::from_secs(180);

/// The default ceiling on judge calls for one watcher.
pub const DEFAULT_BUDGET: u32 = 40;

/// The most `hints` accepted: enough to describe a shape, few enough that a second pattern language
/// does not creep in.
pub const MAX_HINTS: usize = 8;

/// The default ceiling on live watchers per session.
///
/// Each watcher owns a supervisor thread and spends judge budget, so a runaway `arm` loop has to hit
/// a wall the model can read and clear rather than starving the session.
pub const DEFAULT_MAX_WATCHERS: usize = 8;

/// The switch that raises or lowers [`DEFAULT_MAX_WATCHERS`].
pub const MAX_WATCHERS_ENV: &str = "JACK_WATCH_MAX";

/// The watcher cap over any value of [`MAX_WATCHERS_ENV`].
///
/// Trimmed and parsed; `0`, an unparseable value, or an unset value fall back to the default, so a
/// typo can never close the tool.
#[must_use]
pub fn max_watchers_from_value(value: Option<&str>) -> usize {
    value
        .map(str::trim)
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|cap| *cap > 0)
        .unwrap_or(DEFAULT_MAX_WATCHERS)
}

/// Read [`MAX_WATCHERS_ENV`] once at construction.
fn max_watchers_from_env() -> usize {
    max_watchers_from_value(std::env::var(MAX_WATCHERS_ENV).ok().as_deref())
}

/// How long the judge has for one look before the look reports "no opinion".
const JUDGE_SLACK: Duration = Duration::from_secs(10);

/// The supervisor's poll period: fine enough to honour a stop promptly, coarse enough not to spin.
const TICK: Duration = Duration::from_millis(50);

/// How long a stop's caller waits for the supervisor to settle before giving up.
const STOP_SETTLE: Duration = Duration::from_secs(3);

/// Fatal signatures the cheap tier knows without asking anyone. Lower-case; the comparison lowers
/// the window. Each is fatal in any language and any project, so none is a guess.
const FATAL_SIGNATURES: [&str; 9] = [
    "traceback",
    "panicked",
    "out of memory",
    "oom-kill",
    "killed",
    "segmentation fault",
    "permission denied",
    "command not found",
    "no such file or directory",
];

/// What a look concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing worth saying.
    Ignore,
    /// Alive and moving, but this chunk alone is not news.
    Progress,
    /// Something the model must see: an error, a prompt, an unpredicted shape.
    NeedsAttention,
    /// The goal was reached and the source has nothing more to give.
    DoneSuccess,
    /// The job failed.
    DoneFailure,
    /// Nothing new arrived for the stall window, or the judge budget is spent.
    Stalled,
    /// The watched file was deleted or moved after it had existed (#869).
    TargetGone,
    /// The producer the watcher waits on has exited without ever reaching the goal (#869).
    EndedWithoutMarker,
    /// A stop was honoured on request.
    Stopped,
}

impl Verdict {
    /// The stable wire name, for the data payload and the status line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ignore => "ignore",
            Self::Progress => "progress",
            Self::NeedsAttention => "needs-attention",
            Self::DoneSuccess => "done-success",
            Self::DoneFailure => "done-failure",
            Self::Stalled => "stalled",
            Self::TargetGone => "target-gone",
            Self::EndedWithoutMarker => "ended-without-marker",
            Self::Stopped => "stopped",
        }
    }

    /// Whether this verdict is worth a wake.
    ///
    /// The issue's rule, in one place so no caller can drift from it: `progress` sets a field only.
    /// A vanished target and a dead producer are news because both are CERTAIN: nothing further is
    /// coming, and before #869 each one was indistinguishable from `stalled` silence.
    #[must_use]
    pub fn is_news(self) -> bool {
        matches!(
            self,
            Self::NeedsAttention
                | Self::DoneSuccess
                | Self::DoneFailure
                | Self::Stalled
                | Self::TargetGone
                | Self::EndedWithoutMarker
        )
    }

    /// Whether the watcher is over once this verdict is emitted.
    ///
    /// `needs-attention` is deliberately **not** terminal: the job usually keeps running and the
    /// model decides whether to stop it. `stalled` is not terminal either — a spent budget still
    /// leaves a live job to wake later. `target-gone` is not terminal either: a rotation recreates
    /// the log, and `seen` folds the identical verdict so a still-missing file cannot re-wake on
    /// every look. A dead producer is terminal — it is the one shape nothing can follow.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::DoneSuccess | Self::DoneFailure | Self::EndedWithoutMarker | Self::Stopped
        )
    }
}

/// One look's conclusion: the verdict, why, and the lines it was made on.
///
/// The evidence is carried rather than re-derived, so a report quotes what was actually seen — the
/// thing a `grep | tail -1` threw away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchOutcome {
    /// What the look concluded.
    pub verdict: Verdict,
    /// One line in the model's terms.
    pub reason: String,
    /// The newest lines of the window, verbatim and capped.
    pub evidence: String,
    /// Which look produced it — a stale in-flight verdict can never look current.
    pub look: u32,
    /// How many identical no-change looks were folded into this one before it (#915).
    ///
    /// Zero for an ordinary report. A run of them is not silent: the next report that differs (or
    /// the ending) says how many were absorbed, the way a monitor counts its unchanged windows.
    pub folded: u32,
}

impl WatchOutcome {
    fn new(
        verdict: Verdict,
        reason: impl Into<String>,
        evidence: impl Into<String>,
        look: u32,
    ) -> Self {
        Self {
            verdict,
            reason: reason.into(),
            evidence: evidence.into(),
            look,
            folded: 0,
        }
    }

    /// The most recent line of the evidence, capped — what a report quotes.
    fn quoted_line(&self) -> String {
        self.evidence
            .lines()
            .last()
            .map_or_else(String::new, cap_line)
    }
}

/// How a watched command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Exited with this status (`None` when a signal killed it).
    Exited(Option<i32>),
}

impl Ending {
    /// Whether the ending is a success — the only thing that makes a `done-success`.
    ///
    /// A signal death is a failure even when the signal was `SIGTERM`: nothing asked it to stop, so
    /// the watch that wanted it to finish did not get what it wanted.
    fn is_success(self) -> bool {
        matches!(self, Self::Exited(Some(0)))
    }

    /// The sentence a report uses.
    fn describe(self) -> String {
        match self {
            Self::Exited(Some(code)) => format!("exit code {code}"),
            Self::Exited(None) => "killed by a signal".to_string(),
        }
    }
}

/// What is being watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The log of an existing `run_in_background` job, named by job id.
    Job,
    /// A log on disk.
    File,
    /// A command whose combined stdout and stderr are the output.
    Command,
}

impl Source {
    /// The name the model uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::File => "file",
            Self::Command => "command",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "job" => Some(Self::Job),
            "file" => Some(Self::File),
            "command" => Some(Self::Command),
            _ => None,
        }
    }
}

/// One window of output and the clocks around it.
#[derive(Debug, Clone)]
struct Window {
    /// The newest bytes, verbatim, which is what the evidence quotes.
    text: String,
    /// How long since a window last carried bytes.
    since_new_output: Duration,
    /// Whether the log was rotated or truncated, and the read began again at 0.
    restarted: bool,
    /// Whether the window realigned past bytes (a job log outran the looks).
    skipped: bool,
    /// Whether the watched log disappeared after it had been read (#869).
    gone: bool,
    /// The look number the verdict is filed under.
    look: u32,
}

impl Window {
    fn empty(look: u32) -> Self {
        Self {
            text: String::new(),
            since_new_output: Duration::ZERO,
            restarted: false,
            skipped: false,
            gone: false,
            look,
        }
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// A log plus the byte offset the next look starts from, kept **per watcher**.
///
/// Rotation-safe: the offset is compared against the file length and only ever rewound, so two
/// watchers on one file each see everything and neither can call the other's position "unchanged".
#[derive(Debug)]
struct WatchSource {
    path: PathBuf,
    read_from: u64,
    /// Job logs realign to the tail when they outrun the looks; scanned sources read in order.
    realign: bool,
    /// Whether the log has ever been opened, which separates "not created yet" from "deleted under
    /// us": only the second is an event, and a command's log legitimately does not exist before its
    /// first write.
    ever_opened: bool,
    /// Set by a `poll` that finds a previously-read log gone (#869); cleared when it comes back, so
    /// a rotation recreates the file and the watcher simply resumes.
    gone: bool,
}

impl WatchSource {
    /// `start_at_end` aligns to the current end NOW, which is what "watch from now" means for a file
    /// or a running job. A command's log is created EMPTY for it, so it starts at the beginning:
    /// aligning would discard whatever the command printed, which for a fast one is everything.
    ///
    /// The align happens HERE, not on the first `poll`: aligning at the first look skips everything
    /// written between arming and that look, which is exactly the window a caller arms to catch.
    fn new(path: PathBuf, realign: bool, start_at_end: bool) -> Self {
        let existing = std::fs::metadata(&path);
        let read_from = if start_at_end {
            existing.as_ref().map_or(0, |meta| meta.len())
        } else {
            0
        };
        Self {
            path,
            read_from,
            realign,
            ever_opened: existing.is_ok(),
            gone: false,
        }
    }

    /// Read what has arrived since the last look, as `(text, restarted, skipped)`.
    ///
    /// `restarted` means the file is now *shorter* than the offset — it was rotated or truncated —
    /// so the read began again at 0 instead of reporting nothing forever. `skipped` means a job log
    /// outran [`MAX_LAG`] and the window jumped to its tail. A file that does not exist yet is `Ok`
    /// and empty: a command that has not created its log is not an error.
    fn poll(&mut self) -> Result<(String, bool, bool), String> {
        let mut file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // #869: a log that WAS here and is not any more is an event, not silence. A path
                // that has never existed stays an early look, or every command watch would report
                // its own not-yet-written log as gone on the first look.
                self.gone = self.ever_opened;
                return Ok((String::new(), false, false));
            }
            Err(err) => {
                return Err(format!(
                    "cannot read the watched log {}: {err}",
                    self.path.display()
                ))
            }
        };
        self.gone = false;
        self.ever_opened = true;
        let len = file
            .metadata()
            .map_err(|err| format!("cannot stat the watched log {}: {err}", self.path.display()))?
            .len();
        let restarted = len < self.read_from;
        if restarted {
            self.read_from = 0;
        }
        let mut skipped = false;
        let start = if self.realign && len.saturating_sub(self.read_from) > MAX_LAG {
            skipped = true;
            len.saturating_sub(JOB_WINDOW_BYTES)
        } else {
            self.read_from
        };
        let want = len.saturating_sub(start).min(WINDOW_BYTES as u64);
        if want == 0 {
            self.read_from = len;
            return Ok((String::new(), restarted, skipped));
        }
        file.seek(SeekFrom::Start(start))
            .map_err(|err| format!("cannot seek the watched log {}: {err}", self.path.display()))?;
        let mut buf = vec![0u8; want as usize];
        let read = file
            .read(&mut buf)
            .map_err(|err| format!("cannot read the watched log {}: {err}", self.path.display()))?;
        self.read_from = start + read as u64;
        Ok((
            String::from_utf8_lossy(&buf[..read]).into_owned(),
            restarted,
            skipped,
        ))
    }

    /// How many new lines are waiting, without moving the offset.
    ///
    /// The line half of the debounce needs this *between* looks: a burst must shorten the wait, and
    /// only a read can count lines. Capped at [`WINDOW_BYTES`] so a huge burst costs one small read
    /// on the way to the look that reads it anyway.
    fn pending_lines(&self) -> usize {
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return 0;
        };
        let Ok(len) = file.metadata().map(|meta| meta.len()) else {
            return 0;
        };
        let start = self.read_from.min(len);
        let want = len.saturating_sub(start).min(WINDOW_BYTES as u64);
        if want == 0 || file.seek(SeekFrom::Start(start)).is_err() {
            return 0;
        }
        let mut buf = vec![0u8; want as usize];
        match file.read(&mut buf) {
            Ok(read) => buf[..read].iter().filter(|byte| **byte == b'\n').count(),
            Err(_) => 0,
        }
    }

    /// Whether the last `poll` found a previously-read log gone (#869).
    ///
    /// A method rather than a wider `poll` tuple: the flag is the supervisor's business alone, and
    /// every other reader of the source would have to thread a fourth return value it ignores.
    fn is_gone(&self) -> bool {
        self.gone
    }
}

/// What a [`WatchJudge`] is shown.
#[derive(Debug, Clone)]
pub struct LookRequest {
    /// What is watched, in the judge's own words.
    pub what: String,
    /// The model's goal, verbatim.
    pub goal: String,
    /// The model's hints, verbatim.
    pub hints: Vec<String>,
    /// Matched hint lines so far, for orientation.
    pub matches: Vec<String>,
    /// The newest output.
    pub text: String,
    /// How long since new output.
    pub since_new_output: Duration,
    /// Whether the log restarted.
    pub restarted: bool,
    /// Whether the window skipped ahead.
    pub skipped: bool,
}

/// What a judge returns. [`Verdict::Progress`] is the ordinary "alive, nothing to say" answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    /// The verdict.
    pub verdict: Verdict,
    /// Why, in the model's terms. Empty uses a default phrased for the verdict.
    pub reason: String,
}

impl Judged {
    /// A judged verdict with a reason.
    #[must_use]
    pub fn new(verdict: Verdict, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            reason: reason.into(),
        }
    }
}

/// Decides what a window means: Hunch in a session, a scripted fake in a test.
///
/// Synchronous like [`crate::observe::OutputObserver`], and for the same reason: a future here would
/// put a runtime requirement on the supervisor thread. The implementation owns its bound and must
/// always return; `None` is "no opinion", which the caller treats as [`Verdict::Ignore`].
pub trait WatchJudge: Send + Sync {
    /// Look at one window and decide.
    fn judge(&self, request: &LookRequest) -> Option<Judged>;
}

/// The judge a session installs after the tool set is built, the way
/// [`crate::observe::ObserverSlot`] carries the output observer.
#[derive(Clone, Default)]
pub struct JudgeSlot(Arc<Mutex<Option<Arc<dyn WatchJudge>>>>);

impl std::fmt::Debug for JudgeSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.is_wired() {
            "JudgeSlot(Some(..))"
        } else {
            "JudgeSlot(None)"
        })
    }
}

impl JudgeSlot {
    /// An empty slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Install (or replace) the judge behind every handle to this slot.
    pub fn set(&self, judge: Arc<dyn WatchJudge>) {
        *self.lock() = Some(judge);
    }

    /// The judge, if one is installed.
    #[must_use]
    pub fn get(&self) -> Option<Arc<dyn WatchJudge>> {
        self.lock().clone()
    }

    /// Whether anything is installed, without cloning it.
    #[must_use]
    pub fn is_wired(&self) -> bool {
        self.lock().is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Arc<dyn WatchJudge>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The judge-call ceiling for one watcher.
///
/// A call per look could otherwise run for hours on a source that never settles, spending the
/// session's allowance on one watcher. Past the ceiling the verdict that says so is emitted, naming
/// the count, once; the watcher stays armed so a later real failure still wakes the model.
#[derive(Debug)]
struct Budget {
    limit: u32,
    used: u32,
}

impl Budget {
    fn new(limit: u32) -> Self {
        Self { limit, used: 0 }
    }

    /// Resume a budget at a given count.
    fn new_at(used: u32, limit: u32) -> Self {
        Self { limit, used }
    }

    /// Claim one call; `false` when the ceiling is already reached (and then stays reached).
    fn claim(&mut self) -> bool {
        if self.used >= self.limit {
            return false;
        }
        self.used += 1;
        true
    }
}

/// Deduplication: what was last actually posted.
///
/// Without it the judge is paid twice for one error — once when it arrives and again while it is
/// still the newest bytes — and a watcher left armed warns about the same traceback forever.
///
/// #845: the key is the LAST POSTED observation, not the look before this one. The old rule
/// re-posted a repeat that happened to be exactly one look old, so a poll whose output had not
/// changed (a CI run re-reading its own unchanged step line) posted again on every single look and
/// filled the transcript with identical blocks. Posting only on a CHANGE is both quieter and what
/// the operator asked for, and it keeps the blip case: A, B, A re-posts the second A because it
/// differs from the last posted B.
///
/// #915: a repeat is COUNTED, not just dropped, and the run rides the next delivery (or the ending),
/// so a watch that has been quiet for a while reads as quiet rather than as dead.
#[derive(Debug, Default)]
struct Seen {
    /// The most recently reported observation, as (verdict hash, evidence hash, length).
    last: Option<(u64, u64, usize)>,
    /// Identical repeats folded since the last delivery (#915).
    folded: u32,
    /// Occurrences seen per fatal signature, so "once" is per occurrence and not per string.
    fatal: std::collections::BTreeMap<&'static str, usize>,
}

/// What [`Seen::report`] decided about one outcome.
///
/// #915: a repeat is COUNTED rather than merely dropped, so the next delivery — or the ending — can
/// say how many identical events a quiet or stuck watch emitted in the meantime.
enum Report {
    /// Not a repeat: deliver it, carrying any folded run that preceded it.
    Deliver(WatchOutcome),
    /// An identical repeat, folded. The outcome is still handed back so the status row can be
    /// refreshed with it (it is the current look); the count is the run so far.
    Fold { outcome: WatchOutcome, folded: u32 },
}

impl Seen {
    /// Report this outcome, or fold it as a repeat. A terminal verdict is never a repeat.
    fn report(&mut self, mut outcome: WatchOutcome) -> Report {
        // The verdict is part of the key, not just the evidence. Silence carries NO evidence at all,
        // so a stalled look and the `no new output` ignores before it keyed identically — the stall
        // that fires when the window expires was swallowed as a repeat of an ignore and never woke
        // the lead. Two looks are the same observation only when they agree on what they SAW and
        // what they CONCLUDED.
        let key = (
            fnv(outcome.verdict.as_str().as_bytes()),
            fnv(outcome.evidence.as_bytes()),
            outcome.evidence.len(),
        );
        // A terminal verdict states how the watch ended, which is never a repeat even when its
        // closing residue repeats the last window's bytes — and the watch is over, so there is no
        // successor to fold against either. It still CARRIES the run, so an ending after a quiet
        // stretch reports how many identical events were folded before it.
        if !outcome.verdict.is_terminal() {
            if self.last == Some(key) {
                self.folded = self.folded.saturating_add(1);
                return Report::Fold {
                    outcome,
                    folded: self.folded,
                };
            }
            self.last = Some(key);
        }
        outcome.folded = std::mem::take(&mut self.folded);
        Report::Deliver(outcome)
    }

    /// Take the folded count without reporting anything — for the ending, whose verdict is terminal
    /// by construction.
    fn take_folded(&mut self) -> u32 {
        std::mem::take(&mut self.folded)
    }
}

/// FNV-1a. Stable across runs and builds, so a repeat is recognisable.
fn fnv(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Cap a line at 400 chars, so a minified blob cannot fill the judge's context.
fn cap_line(line: &str) -> String {
    let trimmed = line.trim_end();
    if trimmed.chars().count() <= 400 {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(400).collect();
    out.push('…');
    out
}

/// The default reason for a judge verdict that carried none, phrased per verdict.
fn default_reason(verdict: Verdict) -> String {
    match verdict {
        Verdict::NeedsAttention => "the judge read something that needs a decision".into(),
        Verdict::DoneSuccess => "the goal is reached".into(),
        Verdict::DoneFailure => "the job failed".into(),
        Verdict::Stalled => "nothing is arriving".into(),
        _ => "ordinary progress".into(),
    }
}

/// Build/test failures that are never a success, whatever a marker line says (#668).
///
/// Deliberately NOT in [`FATAL_SIGNATURES`]: that tier is `NeedsAttention` and non-terminal, is
/// checked *before* the judge, and would therefore replace the verdict rather than qualify it. The
/// guard in [`run_look`] fires only when the judge already wanted to say [`Verdict::DoneSuccess`],
/// so a run that printed a goal marker over a refusal cannot be read as green.
const FAILURE_SIGNATURES: [&str; 4] = [
    "could not compile",
    "no library targets found",
    "test result: failed",
    "aborting due to",
];

/// The first [`FAILURE_SIGNATURES`] hit in an already-lowered window, if any.
fn failure_hit(lowered: &str) -> Option<&'static str> {
    FAILURE_SIGNATURES
        .iter()
        .copied()
        .find(|signature| lowered.contains(signature))
}

/// The last few lines of a window, capped — the "tail it read" the `--debug` trace quotes (#668).
fn trace_tail(evidence: &str) -> String {
    let lines: Vec<&str> = evidence.lines().collect();
    let start = lines.len().saturating_sub(4);
    cap_line(&lines[start..].join(" | "))
}

/// Record the judge's verdict and the tail it read (#668).
///
/// The pane rendering was the only witness of the #668 misjudgement — `watch-output` wrote nothing
/// to `--debug` at all. One line per judged look, naming the verdict the judge returned and the
/// verdict this look actually produced (they differ when the failure guard overrides it).
fn trace_judged(request: &LookRequest, judged: Verdict, outcome: &WatchOutcome) {
    jack_provider::debug::log(&format!(
        "watch-output {}: judge={} verdict={} reason={:?} tail={:?}",
        request.what,
        judged.as_str(),
        outcome.verdict.as_str(),
        outcome.reason,
        trace_tail(&outcome.evidence),
    ));
}

/// The first fatal signature in the window whose occurrence count is new.
///
/// Counts occurrences per signature across the watcher, so a line merely *present* because the
/// window overlaps the previous one does not re-report.
fn fatal_hit(lowered: &str, seen: &mut Seen) -> Option<&'static str> {
    for signature in FATAL_SIGNATURES {
        let here = lowered.matches(signature).count();
        let before = seen.fatal.get(signature).copied().unwrap_or(0);
        seen.fatal.insert(signature, here);
        if here > before {
            return Some(signature);
        }
    }
    None
}

/// The decision order, in one place: fatal tier, silence, budget, judge, no-opinion.
///
/// Here rather than in the caller so no caller can reorder it and the budget's exact semantics have
/// one home. **Always returns an outcome.**
fn run_look(
    request: &LookRequest,
    window: &Window,
    judge: Option<&Arc<dyn WatchJudge>>,
    budget: &mut Budget,
    seen: &mut Seen,
    stall: Duration,
) -> WatchOutcome {
    let look = window.look;
    let evidence = window.text.clone();
    // 0. The target vanished (#869). The old behaviour was to call the resulting silence `stalled`
    // on every look forever, which reads as a quiet job rather than a missing file.
    if window.gone {
        return WatchOutcome::new(
            Verdict::TargetGone,
            "the watched file is gone — it was deleted or moved after it had existed".to_string(),
            evidence,
            look,
        );
    }
    // 1. The fatal tier: cheap, deterministic, the reason a grep loop was needed at all.
    let lowered = evidence.to_lowercase();
    if let Some(signature) = fatal_hit(&lowered, seen) {
        let line = evidence
            .lines()
            .find(|line| line.to_lowercase().contains(signature))
            .map_or_else(
                || evidence.lines().last().unwrap_or_default().to_string(),
                cap_line,
            );
        return WatchOutcome::new(
            Verdict::NeedsAttention,
            format!("`{signature}` — a known fatal signature, matched by inspection"),
            line,
            look,
        );
    }
    // 2. Nothing new. Silence past the window is the stall the hand-written loop could not see.
    if window.is_empty() {
        return if window.since_new_output >= stall {
            WatchOutcome::new(
                Verdict::Stalled,
                format!(
                    "no new output for {}s — nothing has printed since the last look",
                    window.since_new_output.as_secs()
                ),
                String::new(),
                look,
            )
        } else {
            WatchOutcome::new(
                Verdict::Ignore,
                format!("no new output for {}s", window.since_new_output.as_secs()),
                String::new(),
                look,
            )
        };
    }
    // 3. The budget: named, so the model knows no judge is being asked any more.
    if !budget.claim() {
        return WatchOutcome::new(
            Verdict::Stalled,
            format!(
                "the budget of {} judge calls is spent, so this window was read but not judged — \
                 re-arm if it still matters",
                budget.limit
            ),
            evidence,
            look,
        );
    }
    // 4. The judge, off this thread, with our own bound.
    let Some(judged) = ask_judge(judge, request) else {
        return WatchOutcome::new(
            Verdict::Ignore,
            "the judge returned no opinion, so this window is left for the next look",
            // The evidence is kept even though nothing was concluded: the caller may be about to
            // report a command's exit, and the last thing it printed must not be lost with it.
            evidence,
            look,
        );
    };
    let reason = if judged.reason.trim().is_empty() {
        default_reason(judged.verdict)
    } else {
        judged.reason
    };
    // #668: a build/test failure in the window beats a judged success. The judge was told not to
    // call a run failed "only because a line says 'error'", which is right for a transient error a
    // retry recovered from — but a cargo refusal (`error: no library targets found …`) followed by
    // the goal's own DONE marker means nothing ran, and the pane read that as green.
    if judged.verdict == Verdict::DoneSuccess {
        if let Some(signature) = failure_hit(&lowered) {
            let line = evidence
                .lines()
                .find(|line| line.to_lowercase().contains(signature))
                .map_or_else(
                    || evidence.lines().last().unwrap_or_default().to_string(),
                    cap_line,
                );
            let failed = WatchOutcome::new(
                Verdict::DoneFailure,
                format!(
                    "`{signature}` in the window — the run failed even though the goal's marker \
                     printed"
                ),
                line,
                look,
            );
            trace_judged(request, judged.verdict, &failed);
            return failed;
        }
    }
    let outcome = WatchOutcome::new(judged.verdict, reason, evidence, look);
    trace_judged(request, judged.verdict, &outcome);
    outcome
}

/// Ask the judge on a short-lived thread, bounded by [`JUDGE_SLACK`]. `None` on any failure.
fn ask_judge(judge: Option<&Arc<dyn WatchJudge>>, request: &LookRequest) -> Option<Judged> {
    let judge = Arc::clone(judge?);
    let asked = request.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("jack-watch-look".to_string())
        .spawn(move || {
            // `catch_unwind`, so a panicking judge cannot skip the send and become a silent "no
            // opinion" with nothing to explain it.
            let answer =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| judge.judge(&asked)))
                    .unwrap_or(None);
            let _ = tx.send(answer);
        })
        .ok()?;
    rx.recv_timeout(JUDGE_SLACK).ok().flatten()
}

/// Everything a command watcher needs from the call that armed it, carried to the supervisor so the
/// spawn happens where the loop lives.
#[derive(Debug, Clone)]
struct SpawnSpec {
    ctx: ToolContext,
    confined: bool,
}

impl SpawnSpec {
    fn from_ctx(ctx: &ToolContext) -> Self {
        Self {
            ctx: ctx.clone(),
            confined: crate::bash::confinement_from_process(),
        }
    }
}

/// One watcher, as the model and the session hold it. Fields are private with accessors, so a
/// caller cannot move the counters out from under the supervisor.
pub struct Watch {
    id: String,
    description: String,
    target: String,
    source: Source,
    goal: String,
    hints: Vec<String>,
    /// The resolved log path, kept for a session's status surface.
    path: PathBuf,
    armed_at: u64,
    /// When the watcher ENDED, in epoch seconds; zero while it still runs. #470: `status` keeps an
    /// ended watcher listed, so its elapsed must stop at this mark rather than grow for ever.
    ended_at: AtomicU64,
    /// Verdicts ready to be collected, in order.
    outcomes: Mutex<Vec<WatchOutcome>>,
    /// Set by `stop`.
    stopped: AtomicBool,
    /// Set by the supervisor, however it ended.
    finished: AtomicBool,
    /// The latest look's verdict, for the status row.
    latest: Mutex<Option<WatchOutcome>>,
    /// Looks performed.
    looks: AtomicU64,
    /// Verdicts that were news, for the status row.
    news: AtomicU64,
    interval: Duration,
    stall: Duration,
    line_trigger: usize,
    max_looks: Option<u32>,
    budget: Mutex<Budget>,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("target", &self.target)
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl Watch {
    /// The stable id (`watch-<pid>-<n>`) every event and the stop form use.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The model's label.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// What is watched, as one recognisable line.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Which kind of source.
    #[must_use]
    pub fn source(&self) -> Source {
        self.source
    }

    /// The model's goal, verbatim.
    #[must_use]
    pub fn goal(&self) -> &str {
        &self.goal
    }

    /// The resolved log being read.
    #[must_use]
    pub fn output_path(&self) -> &std::path::Path {
        &self.path
    }

    /// Whether the watcher has finished, however it did.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// #470: mark the watcher ended and FREEZE its elapsed clock.
    ///
    /// The freeze lands BEFORE the flag is published, so a reader that observes `finished`
    /// also reads a stopped age, and the terminal `emit` below reports the ended row.
    fn mark_finished(&self) {
        let _ = self.ended_at.compare_exchange(
            0,
            epoch_secs().max(1),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.finished.store(true, Ordering::Release);
    }

    /// Whether a stop was requested.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// How many seconds since arming.
    #[must_use]
    pub fn age_secs(&self) -> u64 {
        // #470: a FINISHED watcher's elapsed is frozen at the moment it ended. `status` keeps
        // ended rows (their verdicts are still readable there), and a clock that grew for ever
        // made a watch that ended an hour ago read as `3840s in` while saying `finished`.
        let ended = self.ended_at.load(Ordering::Acquire);
        let now = if ended == 0 { epoch_secs() } else { ended };
        now.saturating_sub(self.armed_at)
    }

    /// The verdicts that have arrived, oldest first, removed from the watcher.
    pub fn drain(&self) -> Vec<WatchOutcome> {
        let mut guard = self
            .outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    /// The verdicts that have arrived without removing them.
    #[must_use]
    pub fn peek(&self) -> Vec<WatchOutcome> {
        self.outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The latest look's verdict.
    #[must_use]
    pub fn latest(&self) -> Option<WatchOutcome> {
        self.latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Looks performed, and how many were news.
    #[must_use]
    pub fn counters(&self) -> (u64, u64) {
        (
            self.looks.load(Ordering::Relaxed),
            self.news.load(Ordering::Relaxed),
        )
    }

    /// Judge calls made and allowed.
    #[must_use]
    pub fn budget(&self) -> (u32, u32) {
        let guard = self
            .budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.used, guard.limit)
    }

    /// The status row's one-line verdict.
    #[must_use]
    pub fn status_line(&self) -> String {
        match self.latest() {
            None => "no look yet".to_string(),
            Some(outcome) if outcome.reason.is_empty() => outcome.verdict.as_str().to_string(),
            Some(outcome) => outcome.reason,
        }
    }
}

/// The per-verdict wake a session attaches to its registry: called with the watch that reported,
/// once per news verdict.
pub type WatchNotify = Arc<dyn Fn(&Watch) + Send + Sync>;

/// The session's watchers: what arms, lists and stops them.
///
/// Cloneable and shared, because the tool, the status form and the supervisor all hold the same
/// registry. A session builds one at launch; a context without one means the session cannot be
/// woken, and the tool refuses rather than arming a watcher nobody reads.
#[derive(Clone)]
pub struct WatchRegistry {
    dir: PathBuf,
    /// The session id, so a resumed session finds its logs.
    session_id: String,
    live: Arc<Mutex<Vec<Arc<Watch>>>>,
    notify: Arc<Mutex<Option<WatchNotify>>>,
}

impl std::fmt::Debug for WatchRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchRegistry")
            .field("dir", &self.dir)
            .field("session", &self.session_id)
            .field("live", &self.live_count())
            .finish_non_exhaustive()
    }
}

impl WatchRegistry {
    /// A registry whose command logs go under `dir/<session>/`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            session_id: session_id.into(),
            live: Arc::new(Mutex::new(Vec::new())),
            notify: Arc::new(Mutex::new(None)),
        }
    }

    /// Add a wake, called once per news verdict (and never for `progress`/`ignore`).
    ///
    /// Polling alone already works; this is what turns a verdict into a nudge the session delivers
    /// instead of the model having to ask for it.
    #[must_use]
    pub fn with_notify(self, notify: WatchNotify) -> Self {
        *self
            .notify
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notify);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Watch>>> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The watchers still running.
    #[must_use]
    pub fn live(&self) -> Vec<Arc<Watch>> {
        self.lock()
            .iter()
            .filter(|watch| !watch.is_finished())
            .cloned()
            .collect()
    }

    /// How many are running.
    #[must_use]
    pub fn live_count(&self) -> usize {
        self.lock()
            .iter()
            .filter(|watch| !watch.is_finished())
            .count()
    }

    /// Every watcher, finished ones included — what a status shows.
    #[must_use]
    pub fn all(&self) -> Vec<Arc<Watch>> {
        self.lock().clone()
    }

    /// Request a stop by id. `false` when there is no such running watcher.
    pub fn stop(&self, id: &str) -> bool {
        let found = self
            .lock()
            .iter()
            .find(|watch| watch.id == id && !watch.is_finished())
            .cloned();
        let Some(watch) = found else {
            return false;
        };
        watch.stopped.store(true, Ordering::Release);
        true
    }

    /// Stop a watcher by id for the OPERATOR, removing the row afterwards (#242).
    ///
    /// Distinct from [`Self::stop`] because the background panel's job is to get the row off the
    /// surface, and a finished watcher is still a row: pressing stop on one must CLEAR it rather
    /// than keep a row that can never change. The distinction used to be invisible — the panel's
    /// key read the live set alone, so a watch that had already reported was answered "no longer
    /// live" and stayed on the bar. `false` only when the id is unknown altogether.
    ///
    /// The panel is repainted here: the notifier otherwise fires only from `publish`, and a cleared
    /// row has no verdict left to fire one, so the caller would have to wait for another watch to
    /// move before seeing the row go.
    pub fn stop_and_clear(&self, id: &str) -> bool {
        let gone = {
            let mut live = self.lock();
            let Some(at) = live.iter().position(|watch| watch.id == id) else {
                return false;
            };
            if !live[at].is_finished() {
                live[at].stopped.store(true, Ordering::Release);
                return true;
            }
            live.remove(at)
        };
        // Repaint rather than wait for a verdict: a finished watch publishes nothing more, so the
        // row would otherwise sit on the bar until some OTHER watch happened to speak.
        let notify = self
            .notify
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(notify) = notify {
            notify(&gone);
        }
        true
    }

    /// The log directory for this session (created).
    fn log_dir(&self) -> Result<PathBuf, String> {
        let dir = self.dir.join(&self.session_id);
        std::fs::create_dir_all(&dir).map_err(|err| {
            format!(
                "cannot create the watch log directory {}: {err}",
                dir.display()
            )
        })?;
        Ok(dir)
    }
}

/// The `WatchOutput` tool.
pub struct WatchOutputTool {
    registry: Option<WatchRegistry>,
    judge: Option<JudgeSlot>,
    interval: Duration,
    line_trigger: usize,
    stall: Duration,
    budget: u32,
    max_watchers: usize,
}

impl std::fmt::Debug for WatchOutputTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchOutputTool")
            .field("registered", &self.registry.is_some())
            .field("judge", &self.judge)
            .finish_non_exhaustive()
    }
}

impl WatchOutputTool {
    /// The production form. `judge` may be an unwired slot — the cheap tiers work without one.
    #[must_use]
    pub fn new(registry: WatchRegistry, judge: JudgeSlot) -> Self {
        Self {
            registry: Some(registry),
            judge: Some(judge),
            interval: DEFAULT_INTERVAL,
            line_trigger: DEFAULT_LINE_TRIGGER,
            stall: DEFAULT_STALL,
            budget: DEFAULT_BUDGET,
            max_watchers: max_watchers_from_env(),
        }
    }

    /// The listing form used by `--dump-tools`: no registry, so a call refuses.
    #[must_use]
    pub fn unwired() -> Self {
        Self {
            registry: None,
            judge: None,
            interval: DEFAULT_INTERVAL,
            line_trigger: DEFAULT_LINE_TRIGGER,
            stall: DEFAULT_STALL,
            budget: DEFAULT_BUDGET,
            max_watchers: max_watchers_from_env(),
        }
    }

    /// Override the look interval.
    #[must_use]
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Override the line trigger.
    #[must_use]
    pub fn with_line_trigger(mut self, lines: usize) -> Self {
        self.line_trigger = lines.max(1);
        self
    }

    /// Override the stall window.
    #[must_use]
    pub fn with_stall(mut self, stall: Duration) -> Self {
        self.stall = stall;
        self
    }

    /// Override the judge budget.
    #[must_use]
    pub fn with_budget(mut self, budget: u32) -> Self {
        self.budget = budget;
        self
    }

    /// Override the live-watcher cap.
    #[must_use]
    pub fn with_max_watchers(mut self, cap: usize) -> Self {
        self.max_watchers = cap.max(1);
        self
    }

    /// Resolve the log a watcher reads, or explain why it cannot be resolved.
    ///
    /// Every refusal happens HERE, while the model can still see the reason.
    fn resolve(
        &self,
        source: Source,
        target: &str,
        ctx: &ToolContext,
        id: &str,
    ) -> Result<(PathBuf, bool), String> {
        match source {
            Source::File => {
                let path = ctx.cwd.join(target);
                if !path.exists() {
                    return Err(format!(
                        "WatchOutput: no log at {} — pass a path relative to {} or an absolute one",
                        path.display(),
                        ctx.cwd.display()
                    ));
                }
                Ok((path, false))
            }
            Source::Job => {
                let Some(background) = ctx.background.as_ref() else {
                    return Err(
                        "WatchOutput: this session has no background seam, so it has no jobs to \
                         watch — use `source: file` or `source: command`"
                            .to_string(),
                    );
                };
                let path = background.output_dir().join(format!("{target}.log"));
                if !path.exists() {
                    return Err(format!(
                        "WatchOutput: no output yet for job `{target}` at {} — a job's log appears \
                         on its first write",
                        path.display()
                    ));
                }
                Ok((path, true))
            }
            Source::Command => {
                let dir = self
                    .registry
                    .as_ref()
                    .ok_or_else(|| "WatchOutput: no registry".to_string())?
                    .log_dir()?;
                Ok((dir.join(format!("{id}.log")), false))
            }
        }
    }

    fn arm(&self, registry: &WatchRegistry, input: &Value, ctx: &ToolContext) -> Outcome {
        let goal = match required(input, "goal") {
            Ok(goal) => goal,
            Err(err) => return Outcome::error(err),
        };
        let target = match required(input, "target") {
            Ok(target) => target,
            Err(err) => return Outcome::error(err),
        };
        let source = match input.get("source").and_then(Value::as_str) {
            None => Source::Job,
            Some(raw) => match Source::parse(raw) {
                Some(source) => source,
                None => {
                    return Outcome::error(format!(
                        "WatchOutput: `source` must be `file`, `job`, or `command` (got `{raw}`)"
                    ))
                }
            },
        };
        let description = match input.get("description") {
            None => cap_line(&target),
            Some(_) => match required(input, "description") {
                Ok(value) => value,
                Err(err) => return Outcome::error(err),
            },
        };
        let hints = match hints(input) {
            Ok(hints) => hints,
            Err(err) => return Outcome::error(err),
        };
        let interval = match seconds(input, "intervalSeconds", self.interval) {
            Ok(value) => value,
            Err(err) => return Outcome::error(err),
        };
        let stall = match seconds(input, "stallSeconds", self.stall) {
            Ok(value) => value,
            Err(err) => return Outcome::error(err),
        };
        let max_looks = match input.get("max") {
            None => None,
            Some(value) => match value.as_u64() {
                Some(0) | None => {
                    return Outcome::error(
                        "WatchOutput: `max` must be a positive integer number of looks",
                    )
                }
                Some(max) => Some(max.min(u64::from(u32::MAX)) as u32),
            },
        };
        let id = next_id();
        let (path, realign) = match self.resolve(source, &target, ctx, &id) {
            Ok(resolved) => resolved,
            Err(err) => return Outcome::error(err),
        };

        // #915: no silent duplicate pollers. A second watcher on the same `(source, target)` is
        // REPLACED when the session can stop the old one, and refused by name when it cannot —
        // exactly what `Monitor` already does for the same command. Either way the model is told,
        // never silently doubled: re-arming one watch seven times used to leave seven near-copies,
        // each running the remote probe twice a cycle.
        //
        // Routed through `registry.stop`, so the replacement goes down the ONE stop path (the
        // supervisor honours it at its next tick and still emits its `stopped` verdict). This runs
        // AFTER validation and `resolve` — replacing first would stop a live watcher for a call
        // that is then refused — and BEFORE the live-cap check, so a replacement is never refused
        // for the slot it is about to free.
        //
        // The key is `(source, target)`, not the target alone: a `job` named `deploy` and a
        // `command` whose text is `deploy` are different resources. `file` handles both the model's
        // relative spelling and the resolved path in `same_watch`, so `./run.log` and `run.log`
        // are one watcher.
        // #242: an armed watch on the SAME target is REUSED rather than replaced — stopping it to
        // start an identical poller costs the looks it had already made, resets its age, and shows
        // the model a second id for one wait. The reuse path must NOT call `stop`, because the
        // supervisor breaks out with a `stopped` verdict at its next tick — a stopped watcher is
        // ended, not paused.
        //
        // A watch on only a RELATED target (see `same_watch`) is replaced instead, and the result
        // names the one it replaced. The key is `(source, target)`, not the target alone: a `job`
        // named `deploy` and a `command` whose text is `deploy` are different resources. `file`
        // handles both the model's relative spelling and the resolved path, so `./run.log` and
        // `run.log` are one watcher.
        let mut replaced = None;
        if let Some(existing) = registry
            .live()
            .into_iter()
            // #915: a STOPPED watch is `live` until its supervisor reaches the flag, so `live`
            // alone is not enough — it can no longer wake anyone, and handing it back would give
            // the model an id that never reports. Reuse is for a watcher that can still speak.
            .filter(|watch| !watch.is_stopped())
            .find(|watch| same_watch(watch, source, &target, ctx))
        {
            if same_target(&existing, source, &target, ctx) {
                return Outcome::ok_with_data(
                    format!(
                        "WatchOutput: `{}` is already watching exactly this target ({}, \"{}\") — \
                         reused it, nothing was re-armed. Read its verdicts with `status`.",
                        existing.id(),
                        existing.status_line(),
                        existing.description()
                    ),
                    json!({
                        "id": existing.id(),
                        "source": source.as_str(),
                        "target": target,
                        "goal": existing.goal(),
                        "status": "reused",
                        "path": existing.output_path().display().to_string(),
                        "reused": existing.id(),
                    }),
                );
            }
            if !registry.stop(existing.id()) {
                return Outcome::error(format!(
                    "WatchOutput: `{}` is already live on this target ({}, \"{}\") and this \
                     session cannot stop it — stop it yourself (`action: stop`, id `{}`), or \
                     wait for a terminal verdict.",
                    existing.id(),
                    existing.status_line(),
                    existing.description(),
                    existing.id()
                ));
            }
            replaced = Some(existing);
        }

        let record = Arc::new(Watch {
            id: id.clone(),
            description,
            target: target.clone(),
            source,
            goal: goal.clone(),
            hints: hints.clone(),
            path: path.clone(),
            armed_at: epoch_secs(),
            ended_at: AtomicU64::new(0),
            outcomes: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            latest: Mutex::new(None),
            looks: AtomicU64::new(0),
            news: AtomicU64::new(0),
            interval,
            stall,
            line_trigger: self.line_trigger,
            max_looks,
            budget: Mutex::new(Budget::new(self.budget)),
        });
        // Only a LIVE watcher holds a slot: a finished one keeps its row for `status` but frees the
        // cap, which is exactly how the model clears a refusal.
        if registry.live_count() >= self.max_watchers {
            return Outcome::error(format!(
                "WatchOutput: {} watchers are already live and the cap is {} — stop one you no longer \
                 need (`action: stop`, or wait for a terminal verdict) or raise {}",
                self.max_watchers,
                self.max_watchers,
                MAX_WATCHERS_ENV
            ));
        }
        registry.lock().push(Arc::clone(&record));
        // #91 shape 6: a live watcher is a wait this session is holding. Recorded at the arm, beside
        // the push that makes it live, so `vitals` names it and its age in every build — the row is
        // not a rendering concern and must not depend on a TUI being drawn.
        // Read from the record, not the local: `description` was moved into the `Watch` above.
        crate::active_waits::armed("watch", &id, record.description().to_string(), None);
        let judge = self.judge.as_ref().and_then(JudgeSlot::get);
        spawn_supervisor(
            Arc::clone(&record),
            registry.clone(),
            WatchSource::new(path.clone(), realign, source != Source::Command),
            judge,
            SpawnSpec::from_ctx(ctx),
        );
        let mut content = format!(
            "WatchOutput armed `{id}` on the {} `{target}` — goal: {goal}. Only \
             needs-attention, done-*, and stalled wake you; read the rest with `status`. Log: {}",
            source.as_str(),
            path.display()
        );
        if let Some(old) = &replaced {
            content.push_str(&format!(
                "\nReplaced the previous watch on the same target: {} ({}s, \"{}\").",
                old.id(),
                old.age_secs(),
                old.description()
            ));
        }
        Outcome::ok_with_data(
            content,
            json!({
                "id": id,
                "source": source.as_str(),
                "target": target,
                "goal": goal,
                "status": "armed",
                "path": path.display().to_string(),
                "replaced": replaced.as_ref().map(|watch| watch.id().to_string()),
            }),
        )
    }

    fn status(&self, registry: &WatchRegistry) -> Outcome {
        let rows = registry.all();
        if rows.is_empty() {
            return Outcome::ok("WatchOutput: nothing has been watched in this session.");
        }
        let mut text = String::from("WatchOutput:");
        let mut data = Vec::new();
        for watch in rows {
            let (looks, news) = watch.counters();
            let (used, allowed) = watch.budget();
            text.push_str(&format!(
                "\n- `{}` {} — {} ({}s in, {} look(s), {} news, judge {used}/{allowed}): {}",
                watch.id(),
                if watch.is_finished() {
                    "finished"
                } else {
                    "watching"
                },
                watch.description(),
                watch.age_secs(),
                looks,
                news,
                watch.status_line(),
            ));
            for outcome in watch.peek() {
                text.push_str(&format!(
                    "\n  · {}: {}",
                    outcome.verdict.as_str(),
                    outcome.reason
                ));
                let tail = outcome.quoted_line();
                if !tail.is_empty() {
                    text.push_str(&format!("\n      {tail}"));
                }
            }
            data.push(json!({
                "id": watch.id(),
                "source": watch.source().as_str(),
                "target": watch.target(),
                "goal": watch.goal(),
                "status": if watch.is_finished() { "finished" } else { "watching" },
                "looks": looks,
                "news": news,
                "judge_used": used,
                "judge_limit": allowed,
            }));
        }
        Outcome::ok_with_data(text, json!({ "watches": data }))
    }

    fn stop(&self, registry: &WatchRegistry, input: &Value) -> Outcome {
        let Some(id) = stop_token(input) else {
            return Outcome::error(format!(
                "WatchOutput: `stop` needs an id{}",
                live_list(registry)
            ));
        };
        if !registry.stop(&id) {
            // #997 (C): an id that had already ended. The stop did its job — there is simply
            // nothing left to stop — so this is quiet, not an error of the work.
            return Outcome::quiet(format!(
                "WatchOutput: no running watcher `{id}`{}",
                live_list(registry)
            ));
        }
        Outcome::ok(format!(
            "WatchOutput: stopped `{id}`. Its collected verdicts are still in `status`; arm a fresh \
             one if you still need it."
        ))
    }
}

/// " Live: a, b" for an error, or " — nothing is running".
fn live_list(registry: &WatchRegistry) -> String {
    let live: Vec<String> = registry
        .live()
        .iter()
        .map(|watch| watch.id().to_string())
        .collect();
    if live.is_empty() {
        " — nothing is running".to_string()
    } else {
        format!(". Live: {}", live.join(", "))
    }
}

/// Mint the next watch id (#454).
///
/// The id carries the process id for the same reason `next_shell_id` does
/// (`crates/jack-tools/src/bash.rs`): the durable `ReportLog` keys its consumed sidecar by spawn id
/// (`NotificationChannel::notify` in `crates/jack-core/src/agent.rs` drops a terminal report whose
/// id is already consumed), and that sidecar outlives the process while `NEXT` restarts at 1 — so a
/// resumed session minted `watch-1` again and its terminal verdict was silently dropped.
fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "watch-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Whether a live watcher and this arm call are the same target (#915).
///
/// The key is `(source, target)` — a `job` named `deploy` and a `command` whose text is `deploy`
/// are different resources, and folding them would stop a live watcher for a call that watches
/// something else. A `command` is also compared whitespace-normalised, so re-typing a poll loop
/// with different spacing is the same poller and not a second one (the same normalisation
/// `Monitor::same_watch` uses). A `file` compares the model's spelling AND the resolved path, so
/// `./run.log` and `run.log` are one log whichever way the second call spells it.
fn same_watch(watch: &Watch, source: Source, target: &str, ctx: &ToolContext) -> bool {
    if same_target(watch, source, target, ctx) {
        return true;
    }
    if watch.source() != source {
        return false;
    }
    match source {
        // #242: a poller RE-TYPED to watch the same thing — one `curl` of a pipeline's status and
        // another that also reads its jobs are one wait on one pipeline, and arming both wakes the
        // session twice for one event. Folding on `(source, target)` alone missed every such pair,
        // which is how three watchers came to sit on pipeline 14146.
        //
        // Only an INTERSECTION of the named resources folds them: a command naming nothing
        // recognizable keeps the old target-only rule, so an unrelated poller is never stopped for
        // a call that watches something else.
        Source::Command => {
            let theirs = resources_of(target);
            !theirs.is_empty()
                && resources_of(watch.target())
                    .iter()
                    .any(|mine| theirs.contains(mine))
        }
        _ => false,
    }
}

/// Whether the live watcher and this call name the very same target — the reuse case (#242).
///
/// Deliberately stricter than [`same_watch`]: two `curl`s on one pipeline differ in what they
/// print but are the same target's status, while `run.log` and `./run.log` are one file.
fn same_target(watch: &Watch, source: Source, target: &str, ctx: &ToolContext) -> bool {
    if watch.source() != source {
        return false;
    }
    match source {
        Source::Command => normalise(watch.target()) == normalise(target),
        Source::File => watch.target() == target || watch.output_path() == ctx.cwd.join(target),
        Source::Job => watch.target() == target,
    }
}

/// A command's text with runs of whitespace collapsed — the comparison form for a `command`.
fn normalise(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The remote resources a poll command names, as `<kind>:<project>:<id>` (#242).
///
/// Deliberately narrow: only the token shapes a REST path states unambiguously —
/// `projects/<n>/pipelines/<id>` and `projects/<n>/merge_requests/<iid>`. A poller is recognised by
/// the resource it reaches, so two different spellings of one pipeline fold together, while the
/// tail of the path (`/jobs?per_page=40`) and the surrounding shell are ignored. Anything else —
/// `git ls-remote`, a `glab ci list --ref` sweep — names no resource and is left to the
/// target comparison.
fn resources_of(command: &str) -> Vec<String> {
    let segments: Vec<&str> = command.split('/').collect();
    let mut found = Vec::new();
    for (at, segment) in segments.iter().enumerate() {
        if *segment != "projects" {
            continue;
        }
        let (Some(project), Some(kind), Some(id)) = (
            segments.get(at + 1).copied(),
            segments.get(at + 2).copied(),
            segments.get(at + 3).copied(),
        ) else {
            continue;
        };
        let noun = match kind {
            "pipelines" => "pipeline",
            "merge_requests" => "mr",
            _ => continue,
        };
        let digits = |text: &str| -> Option<String> {
            let len = text.chars().take_while(char::is_ascii_digit).count();
            (len > 0).then(|| text[..len].to_string())
        };
        if let (Some(project), Some(id)) = (digits(project), digits(id)) {
            found.push(format!("{noun}:{project}:{id}"));
        }
    }
    found
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn required(input: &Value, field: &str) -> Result<String, String> {
    match input.get(field) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Some(other) => Err(format!(
            "WatchOutput: `{field}` must be a non-empty string (got {other})"
        )),
        None => Err(format!("WatchOutput: missing required `{field}`")),
    }
}

fn stop_token(input: &Value) -> Option<String> {
    input
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| input.get("input").and_then(Value::as_str))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

fn hints(input: &Value) -> Result<Vec<String>, String> {
    let Some(value) = input.get("hints") else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(format!(
            "WatchOutput: `hints` must be an array of strings (got {value})"
        ));
    };
    if items.len() > MAX_HINTS {
        return Err(format!(
            "WatchOutput: at most {MAX_HINTS} hints (got {})",
            items.len()
        ));
    }
    items
        .iter()
        .map(|item| match item {
            Value::String(text) => Ok(text.clone()),
            other => Err(format!(
                "WatchOutput: a hint must be a string (got {other})"
            )),
        })
        .collect()
}

fn seconds(input: &Value, field: &str, default: Duration) -> Result<Duration, String> {
    let Some(value) = input.get(field) else {
        return Ok(default);
    };
    match value.as_f64() {
        Some(secs) if secs > 0.0 => Ok(Duration::from_secs_f64(secs)),
        _ => Err(format!(
            "WatchOutput: `{field}` must be a positive number of seconds (got {value})"
        )),
    }
}

#[async_trait]
impl Tool for WatchOutputTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["arm", "status", "stop"],
                    "description": "`arm` starts a watcher; `status` reads the ones in this session; `stop` ends one."
                },
                "goal": {
                    "type": "string",
                    "minLength": 1,
                    "description": "What you are waiting for, in words — e.g. \"the fetch run finishes or fails\". Required to arm. Not a regex: the output is read against this."
                },
                "source": {
                    "type": "string",
                    "enum": ["file", "job", "command"],
                    "description": "`file` tails a log on disk, `job` tails a `run_in_background` job's output by id, `command` runs a command and watches it. Defaults to `job`."
                },
                "target": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The log path, the job id, or the command — matching `source`."
                },
                "hints": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": 8,
                    "description": "Optional lines worth showing the reader (a start or end marker). Never required, and never applied as a pattern."
                },
                "description": {
                    "type": "string",
                    "minLength": 1,
                    "description": "A short label for the status row and every report."
                },
                "intervalSeconds": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "Gap between looks. Defaults to 30."
                },
                "stallSeconds": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "Silence that reads as stalled. Defaults to 180."
                },
                "max": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "Stop after this many looks even if nothing was concluded."
                },
                "input": {
                    "type": "string",
                    "description": "For `action: stop`, the watcher id (`id` is accepted as the same thing)."
                },
                "id": { "type": "string" }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(registry) = self.registry.clone() else {
            return Outcome::error(
                "WatchOutput: this session has no watcher registry, so a watcher's verdicts could \
                 never wake you. Use `run_in_background` for a one-shot wait, or run the command in \
                 the foreground.",
            );
        };
        match input.get("action").and_then(Value::as_str) {
            Some("arm") => self.arm(&registry, &input, ctx),
            Some("status") => self.status(&registry),
            Some("stop") => self.stop(&registry, &input),
            Some(other) => Outcome::error(format!(
                "WatchOutput: unknown action `{other}` — use `arm`, `status`, or `stop`"
            )),
            None => Outcome::error("WatchOutput: missing required `action`"),
        }
    }
}

/// The supervisor: poll, judge, emit — and never block the caller.
fn spawn_supervisor(
    watch: Arc<Watch>,
    registry: WatchRegistry,
    mut source: WatchSource,
    judge: Option<Arc<dyn WatchJudge>>,
    spec: SpawnSpec,
) {
    std::thread::Builder::new()
        .name(format!("jack-watch-{}", watch.id))
        .spawn(move || supervise(watch, registry, &mut source, judge, spec))
        .ok();
}

/// Take the child's ending, once, without blocking. `Some` stays `Some` afterwards.
fn child_ended(child: &mut Option<Child>, ended: &mut Option<Ending>) -> bool {
    if ended.is_none() {
        if let Some(running) = child.as_mut() {
            if let Ok(Some(status)) = running.try_wait() {
                *ended = Some(Ending::Exited(status.code()));
            }
        }
    }
    ended.is_some()
}

/// One watcher's whole life. Ends on a terminal verdict, a stop, or the look ceiling.
fn supervise(
    watch: Arc<Watch>,
    registry: WatchRegistry,
    source: &mut WatchSource,
    judge: Option<Arc<dyn WatchJudge>>,
    spec: SpawnSpec,
) {
    let limit = watch
        .budget
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .limit;
    let mut budget = Budget::new(limit);
    let mut seen = Seen::default();
    let mut child = match watch.source {
        Source::Command => match start_command(&watch, source, &spec) {
            Ok(child) => Some(child),
            Err(err) => {
                watch.looks.fetch_add(1, Ordering::Relaxed);
                watch.news.fetch_add(1, Ordering::Relaxed);
                // #685: settled BEFORE `finished` is published, so a reader that observes this
                // watcher ended (the terminal push below, `live_count()`) never finds its wait
                // still named. The row and the watcher must disagree for no interval at all.
                crate::active_waits::settled(watch.id());
                watch.mark_finished();
                emit(
                    &watch,
                    &registry,
                    WatchOutcome::new(Verdict::DoneFailure, err, String::new(), 0),
                );
                return;
            }
        },
        _ => None,
    };
    let mut last_new = Instant::now();
    let mut next_look = Instant::now() + watch.interval;
    let mut look: u32 = 0;
    let mut ended: Option<Ending> = None;
    // #869: a job's producer is not our child, so the seam is asked instead. Once it is gone
    // nothing further can print, which shortens the wait exactly as a command's exit does.
    let mut producer_dead = false;

    // The last window that actually carried output, kept for the exit report (see below).
    let mut last_text = String::new();
    let outcome = loop {
        // A stop is honoured before anything else, so it is prompt even mid-stream.
        if watch.is_stopped() {
            break WatchOutcome::new(
                Verdict::Stopped,
                "stopped on request".to_string(),
                String::new(),
                look,
            );
        }
        if !producer_dead && child.is_none() && matches!(watch.source, Source::Job) {
            producer_dead = spec
                .ctx
                .background
                .as_ref()
                .and_then(|background| background.is_running(&watch.target))
                == Some(false);
        }
        // A command's exit shortens the wait the same way a burst does — nothing else is coming.
        let exited = child_ended(&mut child, &mut ended) || producer_dead;
        if !exited && Instant::now() < next_look && source.pending_lines() < watch.line_trigger {
            std::thread::sleep(TICK);
            continue;
        }
        if let Some(max) = watch.max_looks {
            if look >= max {
                break WatchOutcome::new(
                    Verdict::Stalled,
                    format!("the look ceiling of {max} is reached and nothing was concluded"),
                    String::new(),
                    look,
                );
            }
        }
        look += 1;
        next_look = Instant::now() + watch.interval;
        watch.looks.fetch_add(1, Ordering::Relaxed);

        let (text, restarted, skipped) = match source.poll() {
            Ok(read) => read,
            Err(err) => break WatchOutcome::new(Verdict::DoneFailure, err, String::new(), look),
        };
        let mut window = Window::empty(look);
        window.restarted = restarted;
        window.skipped = skipped;
        // A command reports its own exit, which outranks an absent target; only a job or file watch
        // has nothing else to say it, so only there is the missing log an event.
        if child.is_none() && source.is_gone() {
            window.gone = true;
        }
        if !text.is_empty() {
            last_new = Instant::now();
            window.text = cap_window(&text);
        }
        window.since_new_output = last_new.elapsed();
        // The window that will still be on hand if THIS look turns out to be the one the command
        // dies on. A command's exit is reported after the windows are consumed, so without this the
        // final report carries whatever the dying look happened to read — usually nothing, its
        // output having been consumed by the look before.
        if !window.text.is_empty() {
            last_text = window.text.clone();
        }

        let request = LookRequest {
            what: describe_source(&watch),
            goal: watch.goal.clone(),
            hints: watch.hints.clone(),
            matches: matched_hints(&watch.hints, &window.text),
            text: window.text.clone(),
            since_new_output: window.since_new_output,
            restarted: window.restarted,
            skipped: window.skipped,
        };
        let mut outcome = run_look(
            &request,
            &window,
            judge.as_ref(),
            &mut budget,
            &mut seen,
            watch.stall,
        );
        // The supervisor's budget is the watcher's, so a status row reads the real spend.
        *watch
            .budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Budget::new_at(budget.used, limit);

        // The exit is applied after the window is built, so the last thing the command printed is
        // never swallowed by the report that it ended. It outranks whatever was judged: nothing
        // prints again, and the status is certain.
        if let Some(ending) = ended {
            // Carry the last window that had anything in it: this look consumed the bytes before a
            // fast command died, so its own window is usually empty and would report the exit with
            // no evidence at all.
            if outcome.evidence.is_empty() && !last_text.is_empty() {
                outcome.evidence = last_text.clone();
            }
            outcome = command_end(ending, outcome);
        } else if producer_dead && !outcome.verdict.is_terminal() {
            // Same evidence carry as above: this look usually read nothing, and the last window
            // that had bytes is the only thing that can say the run concluded anything.
            if outcome.evidence.is_empty() && !last_text.is_empty() {
                outcome.evidence = last_text.clone();
            }
            outcome = producer_exit(outcome);
        }
        if outcome.verdict.is_terminal() {
            break outcome;
        }
        publish(&watch, &registry, &mut seen, outcome);
    };
    // #915: the ending carries the folded run — the look ceiling and a stop both break out of the
    // loop past `publish`, and a quiet watch's count must still reach the ending's report.
    let mut outcome = outcome;
    outcome.folded = outcome.folded.saturating_add(seen.take_folded());
    // #470: marked ended BEFORE the terminal emit. That emit is the LAST push the panel and
    // the footer's `run: N mon` receive, and both are computed by the notifier's on_change
    // read of `finished`/`live_count`; marking afterwards left the final published count
    // still including this watcher and nothing pushed a correction, so an ended watch was
    // counted as running for the session's life.
    // #685: settled BEFORE `finished` is published and before the terminal push, so a reader that
    // observes this watcher ended (the push below, `live_count()`) never finds its wait still
    // named. Previously the settle sat AFTER marking finished and AFTER reaping the child — a
    // window in which `live_count() == 0` held while the row still listed the wait, which is the
    // flake the active-waits test hit (`the ended wait no longer appears in the row`). The child
    // is reaped below; the row does not depend on that reap and must not wait for it.
    crate::active_waits::settled(watch.id());
    watch.mark_finished();
    watch.news.fetch_add(1, Ordering::Relaxed);
    emit(&watch, &registry, outcome);
    if let Some(mut child) = child {
        #[cfg(unix)]
        crate::bash::kill_group_of(child.id());
        let _ = child.kill();
        let _ = child.wait();
        #[cfg(unix)]
        crate::bash::untrack_group_of(child.id());
    }
}

/// Hint lines present in the window, for the judge's orientation. Only ever shown, never applied.
fn matched_hints(hints: &[String], text: &str) -> Vec<String> {
    if hints.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let lowered = text.to_lowercase();
    hints
        .iter()
        .filter(|hint| {
            let hint = hint.trim().to_lowercase();
            !hint.is_empty() && lowered.contains(&hint)
        })
        .cloned()
        .collect()
}

/// Publish one collected outcome unless it repeats. A wake is for news alone.
///
/// #915: a repeat is folded rather than merely dropped, and its run is carried forward so the next
/// delivery says how many identical events a quiet or stuck watch emitted. `folded` is also left on
/// the watcher's `latest` for the status row, so the fold is visible without a wake.
fn publish(watch: &Watch, registry: &WatchRegistry, seen: &mut Seen, outcome: WatchOutcome) {
    let outcome = match seen.report(outcome) {
        Report::Deliver(outcome) => outcome,
        Report::Fold {
            mut outcome,
            folded,
        } => {
            outcome.folded = folded;
            *watch
                .latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
            return;
        }
    };
    if outcome.verdict.is_news() {
        watch.news.fetch_add(1, Ordering::Relaxed);
        emit(watch, registry, outcome);
    } else {
        *watch
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
    }
}

/// Publish one outcome to the watcher and its wake.
fn emit(watch: &Watch, registry: &WatchRegistry, outcome: WatchOutcome) {
    *watch
        .latest
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome.clone());
    watch
        .outcomes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(outcome);
    if let Some(notify) = registry
        .notify
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        notify(watch);
    }
}

/// A CI run's OWN stated conclusion, read from its output (#845).
///
/// The goal names the thing the run decided, so the run's own field is the answer; the exit status
/// of the poll command is only a proxy for it, and a bad proxy — `gh run watch` exits non-zero on a
/// successful run often enough that the session was told `done-failure` about a run that had
/// succeeded. A `conclusion=` line beats the exit status, and the status is what the reason says
/// only when no conclusion was printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conclusion {
    /// The run says it finished successfully.
    Success,
    /// The run says it failed, timed out, was cancelled, or started over.
    Failure,
}

/// Read the newest conclusion the window states, if any.
///
/// Scans the output BOTH ways — the `conclusion=success` form a `gh run view` prints and the
/// `Conclusion: success` form a glab summary prints — and takes the LAST match, because a run
/// prints its progress before its verdict and only the verdict is terminal. A `conclusion=`
/// belonging to a step is not mistaken for the run's: the run line carries no `step` key, and a
/// verdict line is read here only when it names one of the known concluding words.
fn stated_conclusion(text: &str) -> Option<Conclusion> {
    fn classify(raw: &str) -> Option<Conclusion> {
        let word: String = raw
            .trim()
            .trim_end_matches(|c: char| c.is_whitespace() || c == '\'' || c == '"' || c == '.')
            .to_lowercase();
        match word.as_str() {
            "success" | "succeeded" | "passed" | "pass" | "ok" => Some(Conclusion::Success),
            "failure" | "failed" | "fail" | "timed_out" | "timeout" | "cancelled" | "canceled"
            | "startup_failure" | "action_required" | "stale" | "skipped" | "neutral" => {
                Some(Conclusion::Failure)
            }
            _ => None,
        }
    }
    let mut found = None;
    for line in text.lines() {
        // `conclusion=success`, `"conclusion": "success"`, `conclusion: success`.
        let lowered = line.to_lowercase();
        // `Conclusion: timed_out` lowercases to the same shape as `conclusion=timed_out`, so the
        // one branch reads both.
        let Some(at) = lowered.find("conclusion") else {
            continue;
        };
        let rest = &lowered[at + "conclusion".len()..];
        let rest = rest.trim_start_matches(|c: char| {
            c.is_whitespace() || c == '=' || c == ':' || c == '"' || c == '\''
        });
        // A step's own conclusion line is not the run's; skip it rather than misreport one
        // step's result as the whole run's.
        if lowered.contains("step") && !lowered.contains("run") {
            continue;
        }
        if let Some(kind) = classify(rest) {
            found = Some(kind);
        }
    }
    found
}

/// The terminal outcome for a command's exit, keeping a judged reason where one fits.
///
/// #845: a conclusion the run stated about ITSELF outranks the exit status of the poll command. The
/// operator's goal is the run's result, and the command is only an instrument for reading it.
fn command_end(ending: Ending, judged: WatchOutcome) -> WatchOutcome {
    let stated = stated_conclusion(&judged.evidence);
    let verdict = match stated {
        Some(Conclusion::Success) => Verdict::DoneSuccess,
        Some(Conclusion::Failure) => Verdict::DoneFailure,
        None => {
            if ending.is_success() {
                Verdict::DoneSuccess
            } else {
                Verdict::DoneFailure
            }
        }
    };
    let reason = match stated {
        Some(Conclusion::Success) => format!(
            "the run concluded success — the watching command ended with {}",
            ending.describe()
        ),
        Some(Conclusion::Failure) => format!(
            "the run concluded a failure — the watching command ended with {}",
            ending.describe()
        ),
        None => {
            if judged.verdict == verdict && !judged.reason.is_empty() {
                format!(
                    "{} — the command then ended with {}",
                    judged.reason,
                    ending.describe()
                )
            } else {
                format!("the command ended with {}", ending.describe())
            }
        }
    };
    WatchOutcome::new(verdict, reason, judged.evidence, judged.look)
}

/// Turn a look into the report that its producer has exited (#869).
///
/// The judge is believed when the log itself states a conclusion; otherwise the exit IS the news —
/// `ended-without-marker`, which is the shape that used to sit out a 30-minute stall window with
/// the producer already dead.
fn producer_exit(judged: WatchOutcome) -> WatchOutcome {
    let (verdict, reason) = match stated_conclusion(&judged.evidence) {
        Some(Conclusion::Success) => (
            Verdict::DoneSuccess,
            "the producer has exited and the log concludes success".to_string(),
        ),
        Some(Conclusion::Failure) => (
            Verdict::DoneFailure,
            "the producer has exited and the log concludes a failure".to_string(),
        ),
        None => (
            Verdict::EndedWithoutMarker,
            "the producer has exited without the goal ever being reported — nothing further is \
             coming, so this is not a stall"
                .to_string(),
        ),
    };
    WatchOutcome::new(verdict, reason, judged.evidence, judged.look)
}

/// Start a watched command: own session, session scratch, confinement, both streams into the log.
fn start_command(watch: &Watch, source: &WatchSource, spec: &SpawnSpec) -> Result<Child, String> {
    let stdout = std::fs::File::create(&source.path).map_err(|err| {
        format!(
            "cannot create the watch log {}: {err}",
            source.path.display()
        )
    })?;
    let stderr = stdout
        .try_clone()
        .map_err(|err| format!("cannot open the watch log twice: {err}"))?;
    let mut command_builder = Command::new(crate::bash::profile_shell());
    // #709: re-assert the scratch temp dir after the shell's startup files have run, or a runner
    // whose rc exports `TMPDIR` hands the watch command the operator's home instead.
    command_builder
        .arg("-c")
        .arg(format!(
            "{}; {}; {}",
            crate::bash::tmpdir_reassert(),
            crate::bash::shim_path_reassert(),
            watch.target
        ))
        .current_dir(&spec.ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // Its own session, so a kill still takes the command's descendants and it holds no tty — the
    // same reason `Bash` and `Monitor` do it.
    #[cfg(unix)]
    crate::bash::apply_own_session(&mut command_builder);
    crate::bash::apply_scratch_tmpdir(&mut command_builder, spec.ctx.scratch_tmpdir.as_deref());
    // #827: a watch that reaches a compiler meets the same floor `Bash` does.
    crate::bash::apply_shim_path(&mut command_builder, spec.ctx.shim_path.as_deref());
    // #385: a watched command is a tool child too, so no secret-bearing variable is inherited.
    crate::child_env::apply_child_env_scrub(&mut command_builder);
    crate::child_oom::apply_oom_adj(&mut command_builder);
    if spec.confined {
        let sandbox = crate::bash::sandbox_spec(&spec.ctx);
        crate::bash::apply_confinement(&mut command_builder, &sandbox)?;
    }
    // The same spawn gate `Bash` and `Monitor` take, so a `^D` in the fork window cannot miss this
    // group.
    #[cfg(unix)]
    let gate = crate::bash::spawn_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let child = command_builder
        .spawn()
        .map_err(|err| format!("cannot start the watched command `{}`: {err}", watch.target))?;
    #[cfg(unix)]
    crate::bash::track_group(child.id());
    // #330: the wait was armed before this fork, so it has no group of its own yet. Attaching one
    // here makes the entry reapable by liveness — without it a watch whose command dies with no
    // verdict keeps being counted for the session's life.
    #[cfg(unix)]
    crate::active_waits::attached(watch.id(), child.id());
    #[cfg(unix)]
    drop(gate);
    Ok(child)
}

/// The judge's words for the source.
fn describe_source(watch: &Watch) -> String {
    match watch.source {
        Source::Job => format!("the output of background job `{}`", watch.target),
        Source::File => format!("the log file `{}`", watch.target),
        Source::Command => format!("the output of the command `{}`", watch.target),
    }
}

/// Cap a window to its newest bytes on a char boundary, so one huge line cannot fill a request.
fn cap_window(text: &str) -> String {
    if text.len() <= WINDOW_BYTES {
        return text.to_string();
    }
    let mut cut = text.len() - WINDOW_BYTES;
    while cut < text.len() && !text.is_char_boundary(cut) {
        cut += 1;
    }
    text[cut..].to_string()
}

/// Wait up to [`STOP_SETTLE`] for a watcher to reach a finished state. For tests and callers that
/// want the stop to have taken effect before they report.
pub fn wait_finished(watch: &Watch) {
    let until = Instant::now() + STOP_SETTLE;
    while !watch.is_finished() && Instant::now() < until {
        std::thread::sleep(TICK);
    }
}

/// The observations a session shows for a finished watcher, as one report block.
///
/// Kept here rather than in the CLI so the wording lives with the verdicts it describes.
#[must_use]
pub fn report_block(watch: &Watch) -> String {
    let mut out = format!(
        "[WatchOutput {}] {} — goal: {}\n",
        watch.id(),
        watch.source().as_str(),
        watch.goal()
    );
    let outcomes = watch.drain();
    if outcomes.is_empty() {
        out.push_str("  (nothing conclusive was recorded)");
        return out;
    }
    for outcome in outcomes {
        // #915: a run of identical no-change events is folded, so the delivery that follows it says
        // how many were absorbed — the fold must never read as if the watch had been silent.
        let folded = if outcome.folded == 0 {
            String::new()
        } else {
            format!(" ({} identical event(s) folded)", outcome.folded)
        };
        out.push_str(&format!(
            "  {} — {}{folded}\n",
            outcome.verdict.as_str(),
            outcome.reason
        ));
        if !outcome.evidence.is_empty() {
            out.push_str(&format!("    {}\n", outcome.quoted_line()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            workspace_root: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            call_id: "w1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn req(text: &str, since: Duration, look: u32) -> (LookRequest, Window) {
        let window = Window {
            text: text.to_string(),
            since_new_output: since,
            restarted: false,
            skipped: false,
            gone: false,
            look,
        };
        let request = LookRequest {
            what: "the log".into(),
            goal: "the run finishes".into(),
            hints: Vec::new(),
            matches: Vec::new(),
            text: window.text.clone(),
            since_new_output: since,
            restarted: false,
            skipped: false,
        };
        (request, window)
    }

    /// A judge that records how often it was asked and returns a fixed verdict.
    struct FakeJudge {
        verdict: Option<Verdict>,
        calls: AtomicU64,
    }

    impl FakeJudge {
        fn new(verdict: Option<Verdict>) -> Arc<Self> {
            Arc::new(Self {
                verdict,
                calls: AtomicU64::new(0),
            })
        }
    }

    impl WatchJudge for FakeJudge {
        fn judge(&self, _request: &LookRequest) -> Option<Judged> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.verdict
                .map(|verdict| Judged::new(verdict, "from the fake judge"))
        }
    }

    fn as_judge(fake: &Arc<FakeJudge>) -> Arc<dyn WatchJudge> {
        Arc::clone(fake) as Arc<dyn WatchJudge>
    }

    #[test]
    fn a_fatal_signature_never_reaches_the_judge() {
        let fake = FakeJudge::new(Some(Verdict::Ignore));
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let (request, window) = req(
            "ok\nTraceback (most recent call last):\n",
            Duration::ZERO,
            1,
        );
        let out = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(out.verdict, Verdict::NeedsAttention, "cheap tier decides");
        assert_eq!(fake.calls.load(Ordering::Relaxed), 0, "judge not asked");
        assert!(out.reason.contains("traceback"));
        assert!(
            out.evidence.contains("Traceback"),
            "the matching line is quoted"
        );
    }

    #[test]
    fn a_fatal_signature_is_reported_once_not_every_look() {
        let mut seen = Seen::default();
        let text = "Traceback: boom\n";
        assert!(fatal_hit(&text.to_lowercase(), &mut seen).is_some());
        assert!(
            fatal_hit(&text.to_lowercase(), &mut seen).is_none(),
            "the same occurrence is not re-reported"
        );
        let two = "Traceback: boom\nTraceback: again\n";
        assert!(
            fatal_hit(&two.to_lowercase(), &mut seen).is_some(),
            "a second occurrence is"
        );
    }

    #[test]
    fn silence_is_stalled_only_past_the_stall_window() {
        let fake = FakeJudge::new(Some(Verdict::Ignore));
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let stall = Duration::from_secs(180);
        let (request, window) = req("", Duration::from_secs(30), 1);
        let early = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            stall,
        );
        assert_eq!(early.verdict, Verdict::Ignore);

        let (request, window) = req("", Duration::from_secs(200), 2);
        let late = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            stall,
        );
        assert_eq!(late.verdict, Verdict::Stalled, "a silent hang is news");
        assert_eq!(fake.calls.load(Ordering::Relaxed), 0, "still no judge call");
    }

    #[test]
    fn a_spent_budget_stalls_by_name_and_never_asks_again() {
        let fake = FakeJudge::new(Some(Verdict::Ignore));
        let mut budget = Budget::new(1);
        let mut seen = Seen::default();
        let (request, window) = req("one\n", Duration::ZERO, 1);
        let first = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(first.verdict, Verdict::Ignore);
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);

        let (request, window) = req("two\n", Duration::ZERO, 2);
        let over = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(over.verdict, Verdict::Stalled);
        assert!(
            over.reason.contains("budget of 1"),
            "the ceiling is named: {}",
            over.reason
        );
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1, "no further spend");
    }

    #[test]
    fn only_the_news_verdicts_wake_and_only_three_end_the_watch() {
        for verdict in [Verdict::Ignore, Verdict::Progress] {
            assert!(!verdict.is_news(), "{verdict:?} is not a wake");
        }
        for verdict in [
            Verdict::NeedsAttention,
            Verdict::DoneSuccess,
            Verdict::DoneFailure,
            Verdict::Stalled,
        ] {
            assert!(verdict.is_news(), "{verdict:?} is a wake");
        }
        assert!(
            !Verdict::NeedsAttention.is_terminal(),
            "the job usually keeps running"
        );
        assert!(
            !Verdict::Stalled.is_terminal(),
            "a spent budget leaves a live job"
        );
        assert!(Verdict::DoneSuccess.is_terminal());
        assert!(Verdict::DoneFailure.is_terminal());
        assert!(Verdict::Stopped.is_terminal());
    }

    #[test]
    fn an_unwired_or_silent_judge_loses_nothing() {
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let (request, window) = req("still going\n", Duration::ZERO, 1);
        let out = run_look(
            &request,
            &window,
            None,
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(out.verdict, Verdict::Ignore);
        assert!(out.reason.contains("next look"));

        let dead = FakeJudge::new(None);
        let (request, window) = req("still going\n", Duration::ZERO, 2);
        let out = run_look(
            &request,
            &window,
            Some(&as_judge(&dead)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(out.verdict, Verdict::Ignore, "no opinion is not a wake");
    }

    #[test]
    fn an_identical_verdict_is_posted_once_and_then_dropped() {
        // #845: an unchanged line is one post, not one post plus a repeat a look later. The old
        // grace re-posted on the second look, so a poll that never changed still stacked the same
        // block into the transcript on every poll.
        let mut seen = Seen::default();
        let ev = "same bytes";
        let out = |look| WatchOutcome::new(Verdict::NeedsAttention, "r", ev, look);
        assert!(matches!(seen.report(out(1)), Report::Deliver(_)));
        assert!(
            matches!(seen.report(out(2)), Report::Fold { folded: 1, .. }),
            "the second identical look is not news"
        );
        assert!(
            matches!(seen.report(out(3)), Report::Fold { folded: 2, .. }),
            "nor is the third, and the run is counted"
        );
    }

    #[test]
    fn ten_unchanged_looks_post_at_most_one_notice() {
        // The issue's own acceptance shape: a stub watcher whose output repeats an unchanged line
        // 10x must not post 10 notices.
        let mut seen = Seen::default();
        let posts = (1..=10)
            .filter(|look| {
                matches!(
                    seen.report(WatchOutcome::new(
                        Verdict::NeedsAttention,
                        "the judge flagged this",
                        "* Post Run actions/checkout@v6",
                        *look,
                    )),
                    Report::Deliver(_)
                )
            })
            .count();
        assert_eq!(posts, 1, "ten identical polls are one notice");
    }

    #[test]
    fn a_change_re_posts_even_when_the_earlier_text_returns() {
        // The blip the old one-look grace protected: A, B, A. A must be posted again on its
        // return, because what matters is that it differs from what is CURRENTLY on the pane.
        let mut seen = Seen::default();
        let out = |ev: &str, look| WatchOutcome::new(Verdict::NeedsAttention, "r", ev, look);
        assert!(matches!(seen.report(out("a", 1)), Report::Deliver(_)));
        assert!(
            matches!(seen.report(out("b", 2)), Report::Deliver(_)),
            "a change is news"
        );
        assert!(
            matches!(seen.report(out("a", 3)), Report::Deliver(_)),
            "the return of a is news"
        );
        assert!(
            matches!(seen.report(out("a", 4)), Report::Fold { .. }),
            "and then it is not"
        );
    }

    #[test]
    fn a_stall_is_not_swallowed_as_a_repeat_of_the_silence_before_it() {
        // The defect: silence carries NO evidence, so an `ignore` and the `stalled` that follows it
        // keyed identically and the stall was dropped as a repeat. The lead then heard only the
        // command's exit and never that it had gone quiet.
        let mut seen = Seen::default();
        let silent = |verdict, look| WatchOutcome::new(verdict, "r", String::new(), look);
        let first = seen.report(silent(Verdict::Ignore, 1));
        assert!(matches!(&first, Report::Deliver(o) if o.verdict == Verdict::Ignore));
        let Report::Deliver(stalled) = seen.report(silent(Verdict::Stalled, 2)) else {
            panic!("the stall is news even one look after an ignore");
        };
        assert_eq!(stalled.verdict, Verdict::Stalled);
    }

    #[test]
    fn the_watcher_cap_reads_a_setting_and_never_closes_on_a_typo() {
        assert_eq!(max_watchers_from_value(None), DEFAULT_MAX_WATCHERS, "unset");
        assert_eq!(max_watchers_from_value(Some("  4  ")), 4, "trimmed");
        assert_eq!(
            max_watchers_from_value(Some("0")),
            DEFAULT_MAX_WATCHERS,
            "zero"
        );
        assert_eq!(
            max_watchers_from_value(Some("lots")),
            DEFAULT_MAX_WATCHERS,
            "unparseable"
        );
    }

    #[test]
    fn rotation_is_detected_and_reread_from_the_start() {
        let dir = crate::scratch::ScratchDir::scratch("jack-watch-rot");
        let path = dir.join("j.log");
        std::fs::write(&path, "a".repeat(200)).unwrap();
        let mut source = WatchSource::new(path.clone(), false, true);
        let (first, _, _) = source.poll().unwrap();
        assert!(first.is_empty(), "an existing file starts at its end");

        std::fs::write(&path, "b".repeat(100)).unwrap();
        let (_text, restarted, _) = source.poll().unwrap();
        assert!(restarted, "a shorter file is a rotation, not silence");
    }

    #[test]
    fn an_absent_log_is_empty_not_an_error() {
        let dir = crate::scratch::ScratchDir::scratch("jack-watch-abs");
        let mut source = WatchSource::new(dir.join("not-yet.log"), false, true);
        let (text, restarted, _) = source.poll().unwrap();
        assert!(text.is_empty() && !restarted);
        assert_eq!(source.pending_lines(), 0);
    }

    #[test]
    fn an_exit_outranks_whatever_was_judged() {
        let judged = WatchOutcome::new(Verdict::Progress, "from the fake judge", "e", 3);
        let failed = command_end(Ending::Exited(Some(2)), judged);
        assert_eq!(failed.verdict, Verdict::DoneFailure);
        assert!(failed.reason.contains("exit code 2"));

        let guessed = WatchOutcome::new(Verdict::DoneSuccess, "it printed DONE", "e", 4);
        let ok = command_end(Ending::Exited(Some(0)), guessed);
        assert_eq!(ok.verdict, Verdict::DoneSuccess);
        assert!(
            ok.reason.contains("it printed DONE"),
            "a corroborating reason is kept"
        );
    }

    #[test]
    fn a_runs_own_conclusion_outranks_the_exit_status() {
        // #845, the operator's repo case: `gh run watch` exited 1 on a run that had SUCCEEDED, and
        // the session was told done-failure. The run's own field is the answer, the command is
        // only the instrument that read it.
        let ev = "✓ v1.34.18\n\t* Post Run actions/checkout@v6\nconclusion=success\n";
        let judged = WatchOutcome::new(Verdict::NeedsAttention, "the judge flagged this", ev, 7);
        let out = command_end(Ending::Exited(Some(1)), judged);
        assert_eq!(out.verdict, Verdict::DoneSuccess);
        assert!(
            out.reason.contains("concluded success"),
            "the reason names the conclusion: {}",
            out.reason
        );

        // And the same the other way round: a clean exit on a run that said it failed.
        let bad = "name: Release\nconclusion=failure\n";
        let judged = WatchOutcome::new(Verdict::NeedsAttention, "flagged", bad, 8);
        let out = command_end(Ending::Exited(Some(0)), judged);
        assert_eq!(out.verdict, Verdict::DoneFailure);
        assert!(out.reason.contains("concluded a failure"));
    }

    #[test]
    fn a_conclusion_is_read_in_the_forms_a_run_prints_it() {
        assert_eq!(
            stated_conclusion("conclusion=success"),
            Some(Conclusion::Success)
        );
        assert_eq!(
            stated_conclusion("\"conclusion\": \"failure\""),
            Some(Conclusion::Failure)
        );
        assert_eq!(
            stated_conclusion("Conclusion: timed_out"),
            Some(Conclusion::Failure)
        );
        // A run's progress line carries a step conclusion too; the LAST verdict wins, so a step's
        // conclusion=success cannot outrank the run's later failure.
        let both = "step 3 conclusion=success\nname: Release\nconclusion=failure\n";
        assert_eq!(stated_conclusion(both), Some(Conclusion::Failure));
        assert_eq!(stated_conclusion("nothing said here"), None);
    }

    #[test]
    fn with_no_conclusion_the_exit_status_speaks() {
        let judged = WatchOutcome::new(Verdict::NeedsAttention, "flagged", "no field", 9);
        assert_eq!(
            command_end(Ending::Exited(Some(1)), judged.clone()).verdict,
            Verdict::DoneFailure
        );
        assert_eq!(
            command_end(Ending::Exited(Some(0)), judged).verdict,
            Verdict::DoneSuccess
        );
    }

    #[test]
    fn a_signal_death_is_not_a_success() {
        assert!(!Ending::Exited(None).is_success());
        assert!(Ending::Exited(Some(0)).is_success());
        assert!(!Ending::Exited(Some(1)).is_success());
    }

    /// Poll until the predicate holds, or time out.
    fn until(mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        check()
    }

    /// A fixture directory, unique per test and removed when the guard drops (#900).
    fn fixture(name: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-watch-{name}"))
    }

    #[tokio::test]
    async fn a_file_watcher_reports_a_traceback_and_stops() {
        let dir = fixture("file");
        let log = dir.join("run.log");
        std::fs::write(&log, "starting\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(&*dir, "s").with_notify(Arc::new(move |watch: &Watch| {
                let _ = tx.send((watch.id().to_string(), watch.latest()));
            }));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(120));
        let ctx = ctx(&dir);

        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log", "goal": "the run finishes"}),
                &ctx,
            )
            .await;
        assert!(
            matches!(armed, Outcome::Ok { .. }),
            "arm succeeds: {armed:?}"
        );

        std::fs::write(
            &log,
            "starting\nTraceback (most recent call last):\n  boom\n",
        )
        .unwrap();
        let (id, latest) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the traceback wakes the session");
        let latest = latest.expect("a verdict rides the wake");
        assert_eq!(latest.verdict, Verdict::NeedsAttention);
        assert!(latest.evidence.contains("Traceback"));

        let stopped = tool.call(json!({"action": "stop", "id": id}), &ctx).await;
        assert!(matches!(stopped, Outcome::Ok { .. }), "stop succeeds");
        assert!(
            until(|| registry.live_count() == 0),
            "the watcher settles after a stop"
        );
    }

    #[tokio::test]
    async fn progress_updates_status_without_a_wake() {
        let dir = fixture("prog");
        let log = dir.join("run.log");
        std::fs::write(&log, "x\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(&*dir, "p").with_notify(Arc::new(move |watch: &Watch| {
                let _ = tx.send(watch.id().to_string());
            }));
        let judge = FakeJudge::new(Some(Verdict::Progress));
        let slot = JudgeSlot::new();
        slot.set(judge.clone());
        let tool =
            WatchOutputTool::new(registry.clone(), slot).with_interval(Duration::from_millis(100));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log", "goal": "the run finishes"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }));

        std::fs::write(&log, "x\nstep 1 ok\n").unwrap();
        // Wait for the JUDGED verdict, not merely for a look: the first look of any watcher aligns
        // the read position and consumes a window without asking anybody, so it publishes `Ignore`.
        assert!(
            until(|| registry.all()[0]
                .latest()
                .is_some_and(|o| o.verdict == Verdict::Progress)),
            "the judge is asked and answers progress"
        );
        let seen = registry.all()[0].latest().unwrap();
        assert_eq!(seen.verdict, Verdict::Progress);
        assert_eq!(
            judge.calls.load(Ordering::Relaxed),
            1,
            "the judge was asked"
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "progress does not wake the session"
        );
    }

    #[tokio::test]
    async fn a_command_watcher_reports_its_exit_code() {
        let dir = fixture("cmd");
        let registry = WatchRegistry::new(&*dir, "c");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(60));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "echo hello; exit 3", "goal": "it finishes"}),
                &ctx,
            )
            .await;
        assert!(
            matches!(armed, Outcome::Ok { .. }),
            "arm succeeds: {armed:?}"
        );
        assert!(
            until(|| registry.all()[0].is_finished()),
            "the watcher ends with the command"
        );
        let outcome = registry.all()[0].latest().unwrap();
        assert_eq!(outcome.verdict, Verdict::DoneFailure);
        assert!(outcome.reason.contains("exit code 3"), "{}", outcome.reason);
        assert!(
            outcome.evidence.contains("hello"),
            "the command's own output is kept: {}",
            outcome.evidence
        );
    }

    #[tokio::test]
    async fn a_successful_command_is_a_done_success() {
        let dir = fixture("cmdok");
        let registry = WatchRegistry::new(&*dir, "co");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(60));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "echo done", "goal": "it finishes"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }));
        assert!(until(|| registry.all()[0].is_finished()));
        assert_eq!(
            registry.all()[0].latest().unwrap().verdict,
            Verdict::DoneSuccess
        );
    }

    /// #242: re-arming a target that is ALREADY watched exactly reuses that watcher instead of
    /// stopping it and starting an identical one — the looks it has made and its age survive, and
    /// the model is shown the existing id rather than a second one for the same wait.
    #[tokio::test]
    async fn arming_the_same_target_again_reuses_the_live_watch() {
        let dir = fixture("dup");
        std::fs::write(dir.join("run.log"), "x\n").unwrap();
        let registry = WatchRegistry::new(dir.path(), "dup");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(200));
        let ctx = ctx(&dir);

        let first = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log",
                       "goal": "the run finishes", "description": "the live one"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = first else {
            panic!("the first arm succeeds: {first:?}");
        };
        let first_id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();

        // The same log, spelled another way: the same watcher, so it is reused.
        let second = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "./run.log",
                       "goal": "the run finishes", "description": "the same wait again"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { content, data } = second else {
            panic!("the second arm succeeds: {second:?}");
        };
        let data = data.expect("the reuse carries data");
        assert_eq!(
            data["id"],
            json!(first_id),
            "the SAME watcher is handed back"
        );
        assert_eq!(data["status"], json!("reused"), "and says so");
        assert_eq!(
            data["reused"],
            json!(first_id),
            "the reused watch is named in the data"
        );
        assert!(
            content.contains("already watching exactly this target"),
            "the reuse is stated: {content}"
        );
        assert!(
            content.contains(&first_id),
            "and the existing watcher is named: {content}"
        );
        assert_eq!(registry.all().len(), 1, "no second row was created");
        assert_eq!(registry.live_count(), 1, "the one watcher is still live");
        assert!(
            registry.live().iter().any(|watch| watch.id() == first_id),
            "the reused watcher is the live one — it was never stopped"
        );
    }

    /// #242: a command RE-TYPED to poll the same pipeline is a second watcher on one resource, so it
    /// replaces the live one. The reported failure was three watchers on pipeline 14146 — a status
    /// `curl`, a jobs `curl` and a converted nap — each waking the session for one event.
    #[tokio::test]
    async fn re_typed_pollers_on_one_pipeline_do_not_double() {
        let dir = fixture("retype");
        let registry = WatchRegistry::new(dir.path(), "retype");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_secs(30));
        let ctx = ctx(&dir);
        let status_poll =
            "curl -sS \"https://host/api/v4/projects/4/pipelines/14146\" | grep status";
        let jobs_poll = "curl -sS \"https://host/api/v4/projects/4/pipelines/14146/jobs\" | cat";

        let first = tool
            .call(
                json!({"action": "arm", "source": "command", "target": status_poll,
                       "goal": "the pipeline finishes", "description": "status"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = first else {
            panic!("the first arm succeeds: {first:?}");
        };
        let first_id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();

        let second = tool
            .call(
                json!({"action": "arm", "source": "command", "target": jobs_poll,
                       "goal": "the pipeline finishes", "description": "jobs"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { content, data } = second else {
            panic!("the second arm succeeds: {second:?}");
        };
        assert_eq!(
            data.expect("the replacement carries data")["replaced"],
            json!(first_id),
            "the same pipeline is one wait: the old watcher is replaced"
        );
        assert!(
            content.contains("Replaced the previous watch on the same target"),
            "the replacement is stated: {content}"
        );
        assert!(
            until(|| registry.live_count() == 1),
            "exactly one poller on the pipeline, not two"
        );
    }

    /// #242: two commands naming DIFFERENT resources are still two waits — folding must not be so
    /// eager that an unrelated poller is stopped for one that watches something else.
    #[tokio::test]
    async fn pollers_on_different_pipelines_are_two_watchers() {
        let dir = fixture("distinct");
        let registry = WatchRegistry::new(dir.path(), "distinct");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_secs(30));
        let ctx = ctx(&dir);

        for pipeline in ["14146", "14147"] {
            let armed = tool
                .call(
                    json!({"action": "arm", "source": "command",
                           "target": format!("curl -sS https://host/api/v4/projects/4/pipelines/{pipeline}"),
                           "goal": "the pipeline finishes"}),
                    &ctx,
                )
                .await;
            assert!(matches!(armed, Outcome::Ok { .. }), "arm: {armed:?}");
        }
        assert_eq!(registry.live_count(), 2, "two pipelines, two watchers");
    }

    /// #242, the operator's exact case: a watch that has ALREADY ended is still a row, and stopping
    /// it must clear it rather than report "no longer live" and leave it on the bar.
    ///
    /// The reported session had `run: 1 mon` for a watch that had already delivered its verdict at
    /// 18:58Z with no live child, and pressing stop printed "could not stop monitor watch-1 — it is
    /// no longer live" three times. Two things were wrong and this pins both: the count read the
    /// row list while stop read the live set, and the stop path (`stop`, live-only) could not clear
    /// an ended row. The count here is `live_count` — the very set the stop path uses — so a
    /// finished watch leaving the count and remaining clearable are one assertion pair.
    ///
    /// The notifier is captured too: a finished watch publishes no further verdict, so clearing one
    /// must repaint by itself or the row sits on the bar until some OTHER watch happens to speak.
    #[tokio::test]
    async fn stopping_an_ended_watch_clears_its_row_and_leaves_the_count() {
        let dir = fixture("ended");
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(dir.path(), "ended").with_notify(Arc::new(move |_watch: &Watch| {
                let _ = tx.send(());
            }));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(60));
        let ctx = ctx(&dir);

        let armed = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "echo done",
                       "goal": "it finishes", "description": "one mon"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = armed else {
            panic!("arm succeeds: {armed:?}");
        };
        let id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            until(|| registry.all()[0].is_finished()),
            "the command runs out"
        );

        // THE DEFECT: ended, so nothing is live, but the row is still there to be shown and cleared.
        assert_eq!(registry.live_count(), 0, "an ended watch is not running");
        assert_eq!(registry.all().len(), 1, "but its row is still on the bar");
        assert!(
            !registry.stop(&id),
            "plain `stop` fails on an ended watch — the operator's error"
        );
        // Drain whatever the finishing arm published, so the repaint check below is the CLEAR's.
        while rx.try_recv().is_ok() {}

        assert!(
            registry.stop_and_clear(&id),
            "the operator's stop still succeeds on an ended watch"
        );
        assert!(registry.all().is_empty(), "and the row is gone");
        assert_eq!(registry.live_count(), 0, "with the count still at zero");
        assert!(
            rx.try_recv().is_ok(),
            "the panel is repainted at the press, without waiting for another watch"
        );

        assert!(
            !registry.stop_and_clear(&id),
            "a second press has nothing left to clear"
        );
    }

    /// #242: on a LIVE watch the clearing stop behaves like a plain stop — the row stays (it is
    /// running until the supervisor sees the flag) and the count does not move.
    #[tokio::test]
    async fn stopping_a_live_watch_leaves_it_live_and_counted() {
        let dir = fixture("live-stop");
        let registry = WatchRegistry::new(dir.path(), "live-stop");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_secs(30));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "sleep 30",
                       "goal": "it finishes"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = armed else {
            panic!("arm succeeds: {armed:?}");
        };
        let id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();

        assert!(registry.stop_and_clear(&id), "the live watch is stoppable");
        assert_eq!(registry.live_count(), 1, "still counted until it ends");
        assert_eq!(registry.all().len(), 1, "and its row is still there");
    }

    /// #91 shape 6, the defect: the row's READER (`vitals`) is compiled in the default build while
    /// the old publisher sat in the `tui`-gated idle loop, so every headless leg compiled the row
    /// with nothing feeding it and clippy called the publisher dead. Arming a watch must therefore
    /// put it in the shared store by itself, and stopping it must take it out again.
    #[tokio::test]
    async fn arming_a_watch_publishes_it_as_a_wait_and_stopping_it_settles_it() {
        let dir = fixture("active-waits");
        std::fs::write(dir.join("a.log"), "x\n").unwrap();
        let registry = WatchRegistry::new(dir.path(), "waits");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(200));
        let ctx = ctx(&dir);
        let label = "the deploy log for the active-waits test";

        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "a.log",
                       "goal": label, "description": label}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }), "the arm: {armed:?}");
        let id = registry.live()[0].id().to_string();

        let shown = crate::active_waits::snapshot().expect("a session is registered");
        assert!(
            shown
                .iter()
                .any(|(what, _)| what == &format!("watch {label}")),
            "the armed wait is named in the row: {shown:?}"
        );

        let stopped = tool.call(json!({"action": "stop", "id": id}), &ctx).await;
        assert!(
            matches!(stopped, Outcome::Ok { .. }),
            "the stop: {stopped:?}"
        );
        assert!(until(|| registry.live_count() == 0), "the stop ends it");
        assert!(
            until(|| {
                crate::active_waits::snapshot()
                    .is_some_and(|waits| !waits.iter().any(|(what, _)| what.contains(label)))
            }),
            "the settled wait is gone from the row"
        );
    }

    /// #470: a watch that has ENDED must stop being counted as running and stop its clock.
    ///
    /// The incident (Jack 0.2.4656, pid 2700539, session db8bf6cc): `status` reported
    /// `watch-2700539-3 finished — ssh (3059s in, 6 look(s), 2 news, judge 0/40): stopped on
    /// request` at 08:30:54Z and `(3840s in, …)` at 08:43:53Z (transcript lines 35304 and 35330),
    /// and watchers that had already delivered were still growing past 4650s. Two halves, both
    /// pinned here:
    ///
    /// * the age came from `Watch::age_secs` (watch_output.rs:993) against the live clock with no
    ///   freeze at the end, so a finished row's elapsed grew for ever;
    /// * the count the footer's `run: N mon` reads (`WatchRegistry::live_count`,
    ///   watch_output.rs:1125) is read by the notifier, and the supervisor set `finished`
    ///   (watch_output.rs:2082) AFTER its terminal `emit` (watch_output.rs:2073) — so the last
    ///   count published still included the ended watcher and no later push corrected it.
    #[tokio::test]
    async fn a_finished_watch_stops_counting_as_running_and_freezes_its_elapsed() {
        let dir = fixture("stale-watch");
        // Every push a session would make: (the live count the footer reads, was the watch ended).
        let pushes: std::sync::Arc<std::sync::Mutex<Vec<(usize, bool)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&pushes);
        let counted = WatchRegistry::new(dir.path(), "stale-watch");
        let counter = counted.clone();
        let registry = counted.with_notify(Arc::new(move |watch: &Watch| {
            let count = counter.live_count();
            if let Ok(mut pushes) = sink.lock() {
                pushes.push((count, watch.is_finished()));
            }
        }));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(200));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "echo done",
                       "goal": "the watcher ends at once"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }), "the arm: {armed:?}");
        assert!(
            until(|| {
                let all = registry.all();
                !all.is_empty() && all.iter().all(|watch| watch.is_finished())
            }),
            "the command exits at once, so the watcher ends"
        );

        // The last push the footer and the panel received must count NOTHING and say finished.
        let last = pushes.lock().unwrap().last().copied();
        assert_eq!(
            last,
            Some((0, true)),
            "the terminal push must not count an ended watch as running: {last:?}"
        );

        // And the finished row's age is frozen: it read `finished` while the clock ran on.
        let watch = registry.all().into_iter().next().expect("the one watch");
        let at_end = watch.age_secs();
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(
            watch.age_secs(),
            at_end,
            "a finished watch's elapsed must not keep growing"
        );
    }

    /// #915: a DIFFERENT target is a different resource and must not stop the first watcher.
    #[tokio::test]
    async fn arming_a_different_target_leaves_the_first_watch_live() {
        let dir = fixture("other");
        std::fs::write(dir.join("one.log"), "x\n").unwrap();
        std::fs::write(dir.join("two.log"), "x\n").unwrap();
        let registry = WatchRegistry::new(dir.path(), "other");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_millis(200));
        let ctx = ctx(&dir);

        let first = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "one.log", "goal": "g"}),
                &ctx,
            )
            .await;
        assert!(
            matches!(first, Outcome::Ok { .. }),
            "the first arm: {first:?}"
        );
        let first_id = registry.live()[0].id().to_string();

        let second = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "two.log", "goal": "g"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = second else {
            panic!("a different target arms: {second:?}");
        };
        assert!(
            data.expect("data")["replaced"].is_null(),
            "nothing was replaced"
        );
        assert_eq!(registry.live_count(), 2, "both watchers stay live");
        assert!(
            registry.live().iter().any(|watch| watch.id() == first_id),
            "the first watcher is untouched"
        );
    }

    #[tokio::test]
    async fn stop_interrupts_a_sleeping_supervisor() {
        let dir = fixture("stop");
        let log = dir.join("run.log");
        std::fs::write(&log, "x\n").unwrap();
        let registry = WatchRegistry::new(&*dir, "st");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new());
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log", "goal": "the run finishes"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = armed else {
            panic!("arm succeeds: {armed:?}");
        };
        let id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();
        let stopped = tool.call(json!({"action": "stop", "id": id}), &ctx).await;
        assert!(matches!(stopped, Outcome::Ok { .. }));
        assert!(until(|| registry.live_count() == 0), "the stop ends it");
        assert_eq!(
            registry.all()[0].latest().unwrap().verdict,
            Verdict::Stopped
        );
    }

    /// #91 shape 6: the row's feed must come from the ARM itself, not from a TUI render loop. This
    /// drives the real tool and asserts the record exists, then that a stop clears it — the two
    /// transitions the row depends on, through the code that actually performs them.
    #[tokio::test]
    async fn arming_a_watch_records_a_wait_and_stopping_it_clears_the_wait() {
        let dir = fixture("waitfeed");
        std::fs::write(dir.join("run.log"), "x\n").unwrap();
        // #685: every push the supervisor makes, paired with whether the active-waits row still
        // named this wait at that instant. `finished` used to be published BEFORE the wait was
        // settled, so a reader that observed the watcher end (`live_count() == 0` below) could
        // still find the wait listed — this records the ordering at the one push that is
        // guaranteed to happen right after the ending.
        let pushes: std::sync::Arc<std::sync::Mutex<Vec<(bool, bool)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&pushes);
        let registry = WatchRegistry::new(&*dir, "wf").with_notify(std::sync::Arc::new(
            move |watch: &Watch| {
                let named = crate::active_waits::snapshot().is_some_and(|waits| {
                    waits.iter().any(|(what, _)| what == "watch the deploy log")
                });
                if let Ok(mut pushes) = sink.lock() {
                    pushes.push((watch.is_finished(), named));
                }
            },
        ));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new());
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log",
                       "goal": "the deploy settles", "description": "the deploy log"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = armed else {
            panic!("arm succeeds: {armed:?}");
        };
        assert!(
            crate::active_waits::snapshot()
                .expect("a session is registered by the arm")
                .iter()
                .any(|(what, _)| what == "watch the deploy log"),
            "the armed wait is named in the row"
        );

        let id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(matches!(
            tool.call(json!({"action": "stop", "id": id}), &ctx).await,
            Outcome::Ok { .. }
        ));
        // Wait on the terminal PUSH, not on `live_count()`. `mark_finished` has to land BEFORE the
        // terminal `emit` (#470 pins the last push to count 0), so the count reaches zero a couple
        // of instructions before the push exists - on a loaded runner, by the whole repaint.
        // Waiting for the count and then demanding a push reads an empty list: that is the flake.
        assert!(
            until(|| { pushes.lock().unwrap().iter().any(|(finished, _)| *finished) }),
            "the watcher ending publishes a terminal push"
        );
        assert_eq!(registry.live_count(), 0, "the stop ends the watcher");
        assert!(
            !crate::active_waits::snapshot()
                .expect("still registered")
                .iter()
                .any(|(what, _)| what == "watch the deploy log"),
            "the ended wait no longer appears in the row"
        );
        // #685: the flake was a reader that legitimately observes the watcher END finding the wait
        // still named, because `finished` was published (and the terminal push sent) before the
        // store was settled. The fix settles the store BEFORE `finished` is published, so the push
        // that first reports the watcher ended must already NOT name its wait. Assert at the push
        // itself, where the ordering is observable and does not depend on a test thread's sleep.
        let ended_pushes: Vec<bool> = pushes
            .lock()
            .unwrap()
            .iter()
            .filter(|(finished, _)| *finished)
            .map(|(_, named)| *named)
            .collect();
        assert!(
            ended_pushes.iter().all(|named| !named),
            "a push reporting the watcher ended must not still name its wait: {ended_pushes:?}"
        );
    }

    /// The same ordering with the window held open, so it does not depend on luck.
    ///
    /// The terminal push is published AFTER the watcher is marked finished (`mark_finished` sits
    /// just before `emit`), so `live_count()` reaches zero first — by a couple of instructions on
    /// an idle box, and by the whole repaint on a loaded runner. Waiting for the count and then
    /// demanding a push therefore reads an empty list under load, which is the flake. A sink that
    /// takes time between the count dropping and its own record reproduces that on every run: here
    /// the wait is on the push, so the sleep cannot outrun it.
    #[tokio::test]
    async fn a_slow_sink_cannot_outrun_the_terminal_push() {
        let dir = fixture("slowpush");
        std::fs::write(dir.join("run.log"), "x\n").unwrap();
        let pushes: std::sync::Arc<std::sync::Mutex<Vec<bool>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&pushes);
        let registry = WatchRegistry::new(&*dir, "sp").with_notify(std::sync::Arc::new(
            move |watch: &Watch| {
                // What a loaded runner's repaint costs between the count and the record. Longer
                // than `until`'s 20 ms poll, so the window cannot be missed by luck.
                std::thread::sleep(Duration::from_millis(60));
                if let Ok(mut pushes) = sink.lock() {
                    pushes.push(watch.is_finished());
                }
            },
        ));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new());
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log", "goal": "g"}),
                &ctx,
            )
            .await;
        let Outcome::Ok { data, .. } = armed else {
            panic!("arm succeeds: {armed:?}");
        };
        let id = data.expect("arm carries data")["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(matches!(
            tool.call(json!({"action": "stop", "id": id}), &ctx).await,
            Outcome::Ok { .. }
        ));
        assert!(
            until(|| pushes.lock().unwrap().iter().any(|finished| *finished)),
            "the watcher ending publishes a terminal push"
        );
        assert_eq!(registry.live_count(), 0, "the stop ends the watcher");
    }

    #[tokio::test]
    async fn a_status_row_shows_the_goal_and_an_unknown_stop_names_what_is_live() {
        let dir = fixture("stat");
        std::fs::write(dir.join("run.log"), "x\n").unwrap();
        let registry = WatchRegistry::new(&*dir, "s2");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new());
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log",
                       "goal": "the deploy settles", "description": "deploy"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }));
        let status = tool.call(json!({"action": "status"}), &ctx).await;
        let Outcome::Ok { content, .. } = status else {
            panic!("status succeeds: {status:?}");
        };
        assert!(content.contains("deploy") && content.contains("watching"));

        let bad = tool
            .call(json!({"action": "stop", "id": "watch-999"}), &ctx)
            .await;
        let Outcome::Error { message, .. } = bad else {
            panic!("an unknown id errors: {bad:?}");
        };
        assert!(
            message.contains("Live:"),
            "the live ids are named: {message}"
        );

        let _ = tool.call(json!({"action": "stop", "id": "x"}), &ctx).await;
    }

    #[tokio::test]
    async fn missing_target_and_bad_input_are_refused_before_arming() {
        let dir = fixture("bad");
        let registry = WatchRegistry::new(&*dir, "b");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new());
        let ctx = ctx(&dir);

        let no_goal = tool
            .call(json!({"action": "arm", "target": "x.log"}), &ctx)
            .await;
        assert!(matches!(no_goal, Outcome::Error { .. }));
        let no_log = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "nope.log", "goal": "g"}),
                &ctx,
            )
            .await;
        assert!(
            matches!(no_log, Outcome::Error { .. }),
            "an absent log is refused"
        );
        let bad_source = tool
            .call(
                json!({"action": "arm", "source": "sock", "target": "t", "goal": "g"}),
                &ctx,
            )
            .await;
        assert!(matches!(bad_source, Outcome::Error { .. }));
        let many_hints = tool
            .call(
                json!({"action": "arm", "source": "command", "target": "true", "goal": "g",
                          "hints": ["a","b","c","d","e","f","g","h","i"]}),
                &ctx,
            )
            .await;
        assert!(matches!(many_hints, Outcome::Error { .. }));
        assert_eq!(registry.live_count(), 0, "nothing was armed");
    }

    #[tokio::test]
    async fn an_unwired_tool_says_so() {
        let tool = WatchOutputTool::unwired();
        let dir = fixture("unwired");
        let out = tool.call(json!({"action": "status"}), &ctx(&dir)).await;
        let Outcome::Error { message, .. } = out else {
            panic!("unwired refuses: {out:?}");
        };
        assert!(message.contains("no watcher registry"));
    }

    /// A background seam whose single job's liveness is a flag the test can flip, so
    /// producer-exit is testable without a live child (#869).
    ///
    /// The flag is shared rather than a `ctx` field because the supervisor clones the whole
    /// context when it arms: replacing `ctx.background` afterwards cannot reach it.
    struct Jobs(PathBuf, Arc<AtomicBool>, bool);
    impl Jobs {
        /// A seam that always reports its job running.
        fn running(dir: PathBuf) -> Self {
            Self(dir, Arc::new(AtomicBool::new(true)), true)
        }
    }
    impl crate::BackgroundShells for Jobs {
        fn output_dir(&self) -> PathBuf {
            self.0.clone()
        }
        fn is_running(&self, _job_id: &str) -> Option<bool> {
            // The bool is whether this seam can answer at all; `false` is the honest `None`.
            self.2.then(|| self.1.load(Ordering::Relaxed))
        }
        fn started(&self, _job: &crate::ShellJob) {}
        fn finished(&self, _completion: crate::ShellCompletion) {}
    }

    #[tokio::test]
    async fn a_job_source_reads_the_job_log() {
        let dir = fixture("job");
        std::fs::write(dir.join("shell-1.log"), "building\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(&*dir, "j").with_notify(Arc::new(move |watch: &Watch| {
                if let Some(latest) = watch.latest() {
                    let _ = tx.send(latest.verdict);
                }
            }));
        let slot = JudgeSlot::new();
        slot.set(FakeJudge::new(Some(Verdict::Progress)));
        let tool =
            WatchOutputTool::new(registry.clone(), slot).with_interval(Duration::from_millis(100));
        let mut ctx = ctx(&dir);
        ctx.background = Some(Arc::new(Jobs::running(dir.path().to_path_buf())));

        let armed = tool
            .call(
                json!({"action": "arm", "target": "shell-1", "goal": "the build finishes"}),
                &ctx,
            )
            .await;
        assert!(
            matches!(armed, Outcome::Ok { .. }),
            "a job id arms: {armed:?}"
        );

        std::fs::write(dir.join("shell-1.log"), "building\nstep 2 ok\n").unwrap();
        // Wait for the judged verdict: the progress write is not fatal, so only the judge can
        // produce it.
        assert!(until(|| registry.all()[0]
            .latest()
            .is_some_and(|o| o.verdict == Verdict::Progress)));
        assert_eq!(
            registry.all()[0].latest().unwrap().verdict,
            Verdict::Progress
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "progress does not wake"
        );

        std::fs::write(dir.join("shell-1.log"), "building\nstep 2 ok\nKilled\n").unwrap();
        let verdict = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("failure wakes");
        assert_eq!(verdict, Verdict::NeedsAttention);
    }

    #[tokio::test]
    async fn a_burst_is_read_without_waiting_the_whole_interval() {
        let dir = fixture("pace");
        let log = dir.join("run.log");
        std::fs::write(&log, "x\n").unwrap();
        let registry = WatchRegistry::new(&*dir, "p2");
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            .with_interval(Duration::from_secs(600))
            .with_line_trigger(3);
        let ctx = ctx(&dir);
        tool.call(
            json!({"action": "arm", "source": "file", "target": "run.log", "goal": "g"}),
            &ctx,
        )
        .await;

        let start = Instant::now();
        std::fs::write(&log, "x\na\nb\nc\nd\n").unwrap();
        assert!(
            until(|| registry.all()[0].counters().0 > 0),
            "a burst is read without waiting the 600 s interval"
        );
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_report_quotes_the_evidence_not_just_the_verdict() {
        let watch = Arc::new(Watch {
            id: "watch-1".into(),
            description: "d".into(),
            target: "t".into(),
            source: Source::Job,
            goal: "the run finishes".into(),
            hints: Vec::new(),
            path: PathBuf::from("/tmp/watched.log"),
            armed_at: epoch_secs(),
            ended_at: AtomicU64::new(0),
            outcomes: Mutex::new(vec![WatchOutcome::new(
                Verdict::DoneFailure,
                "the command ended with exit code 2",
                "line one\nTraceback: boom",
                2,
            )]),
            stopped: AtomicBool::new(false),
            finished: AtomicBool::new(true),
            latest: Mutex::new(None),
            looks: AtomicU64::new(1),
            news: AtomicU64::new(1),
            interval: DEFAULT_INTERVAL,
            stall: DEFAULT_STALL,
            line_trigger: DEFAULT_LINE_TRIGGER,
            max_looks: None,
            budget: Mutex::new(Budget::new(1)),
        });
        let block = report_block(&watch);
        assert!(block.contains("done-failure"));
        assert!(
            block.contains("Traceback: boom"),
            "the line is quoted: {block}"
        );
        let registry = WatchRegistry::new(std::env::temp_dir(), "r");
        registry.lock().push(watch);
        assert_eq!(registry.live_count(), 0, "finished watchers are not live");
    }

    /// #915: a merely quiet job must not wake the turn once an interval forever. The stall tier
    /// re-emits `stalled` on every look past the window, so three quiet looks in a row are ONE
    /// wake — the first — and the fold count rides the report the model eventually reads.
    ///
    /// No model here: the registry and its notify closure are driven directly, because the defect is
    /// in the emit path, not in how a driver renders a report.
    #[tokio::test]
    async fn three_stalled_looks_are_one_wake_naming_the_fold() {
        let dir = fixture("fold-stall");
        std::fs::write(dir.join("run.log"), "starting\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(dir.path(), "fs").with_notify(Arc::new(move |watch: &Watch| {
                let _ = tx.send(watch.id().to_string());
            }));
        let tool = WatchOutputTool::new(registry.clone(), JudgeSlot::new())
            // Short look interval and a zero-ish stall window, so every look after the first is a
            // stall: nothing is ever written again.
            .with_interval(Duration::from_millis(120))
            .with_stall(Duration::from_millis(1));
        let ctx = ctx(&dir);

        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log",
                       "goal": "the run finishes", "description": "a quiet run"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }), "the arm: {armed:?}");

        // Three looks is what the issue measured. Wait for the watcher to have looked three times
        // AND for the fold to have been counted.
        assert!(
            until(|| registry.all().first().is_some_and(|w| {
                w.counters().0 >= 3 && w.latest().is_some_and(|o| o.folded >= 1)
            })),
            "the watcher has looked three times and folded a repeat"
        );

        // Every wake so far must be one, and it must be the FIRST stall.
        let mut wakes = Vec::new();
        while let Ok(id) = rx.recv_timeout(Duration::from_millis(300)) {
            wakes.push(id);
        }
        assert_eq!(
            wakes.len(),
            1,
            "three quiet looks are one wake, not three: {wakes:?}"
        );

        // The fold is not silent: the report the model eventually reads names the run. The count
        // rides the ENDING (the same place a monitor puts its unchanged-window count), so stop the
        // watcher and read the closing report.
        let id = registry.live()[0].id().to_string();
        let stopped = tool.call(json!({"action": "stop", "id": id}), &ctx).await;
        assert!(
            matches!(stopped, Outcome::Ok { .. }),
            "the stop: {stopped:?}"
        );
        assert!(until(|| registry.live_count() == 0), "the stop ends it");

        let block = report_block(&registry.all()[0]);
        assert_eq!(
            block.matches("stalled").count(),
            1,
            "one stalled line in the report, the folded ones are gone: {block}"
        );
        let stopped_line = block
            .lines()
            .find(|line| line.contains("stopped"))
            .unwrap_or_default();
        assert!(
            stopped_line.contains("identical event(s) folded"),
            "the report names the folded count: {block}"
        );
        assert!(
            !stopped_line.contains("(0 identical event(s) folded)"),
            "the count is the real run, not a placeholder: {block}"
        );
    }

    /// #915: the same fold for `needs-attention` — a fatal signature that stays in the window
    /// re-fires on every look, and a repeat with unchanged evidence is not a second wake.
    ///
    /// Driven through `publish` with a real watcher rather than a file on disk: a file source
    /// consumes its bytes, so its second look is an empty window, not the same signature again.
    /// The emit path is what the defect is in.
    #[test]
    fn an_unchanged_needs_attention_is_folded() {
        let dir = fixture("fold-attn");
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(dir.path(), "fa").with_notify(Arc::new(move |watch: &Watch| {
                let _ = tx.send(watch.id().to_string());
            }));
        let watch = Arc::new(Watch {
            id: "watch-attn".into(),
            description: "a crashing run".into(),
            target: "run.log".into(),
            source: Source::File,
            goal: "the run finishes".into(),
            hints: Vec::new(),
            path: dir.join("run.log"),
            armed_at: epoch_secs(),
            ended_at: AtomicU64::new(0),
            outcomes: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            latest: Mutex::new(None),
            looks: AtomicU64::new(0),
            news: AtomicU64::new(0),
            interval: DEFAULT_INTERVAL,
            stall: DEFAULT_STALL,
            line_trigger: DEFAULT_LINE_TRIGGER,
            max_looks: None,
            budget: Mutex::new(Budget::new(1)),
        });
        registry.lock().push(Arc::clone(&watch));

        let mut seen = Seen::default();
        // The same fatal line re-seen on three consecutive looks: identical verdict, identical
        // evidence. Only the first is a wake.
        for look in 1..=3 {
            publish(
                &watch,
                &registry,
                &mut seen,
                WatchOutcome::new(
                    Verdict::NeedsAttention,
                    "`traceback` — a known fatal signature",
                    "Traceback: boom",
                    look,
                ),
            );
        }

        let mut wakes = Vec::new();
        while let Ok(id) = rx.recv_timeout(Duration::from_millis(200)) {
            wakes.push(id);
        }
        assert_eq!(wakes.len(), 1, "the identical attention line woke once");
        assert_eq!(watch.counters().1, 1, "and only one was counted as news");

        // The count rides the ENDING — the same place a monitor puts its unchanged-window count.
        // `report_block` drains the recorded outcomes, so it is only readable once the watch has
        // finished; asking it while the watch is live finds nothing to render.
        assert!(registry.stop(watch.id()), "stopped");
        wait_finished(&watch);
        publish(
            &watch,
            &registry,
            &mut seen,
            WatchOutcome::new(
                Verdict::DoneFailure,
                "the run exited 1",
                "Traceback: boom",
                4,
            ),
        );
        let block = report_block(&watch);
        assert!(
            block.contains("identical event(s) folded"),
            "the folded count is reported: {block}"
        );
    }

    /// #915: `done-*` is never folded — it states how the watch ended, even when its closing
    /// residue repeats the last window's bytes.
    #[test]
    fn a_terminal_verdict_is_never_folded() {
        let mut seen = Seen::default();
        let out = |verdict, ev: &str, look| WatchOutcome::new(verdict, "r", ev, look);
        assert!(matches!(
            seen.report(out(Verdict::Stalled, "", 1)),
            Report::Deliver(_)
        ));
        assert!(matches!(
            seen.report(out(Verdict::Stalled, "", 2)),
            Report::Fold { folded: 1, .. }
        ));
        // The ending repeats the same bytes and is still delivered, carrying the folded run.
        let Report::Deliver(done) = seen.report(out(Verdict::DoneFailure, "", 3)) else {
            panic!("a terminal verdict is never folded");
        };
        assert_eq!(done.folded, 1, "and it carries the run that preceded it");
    }
    #[tokio::test]
    async fn a_watch_on_a_deleted_log_reports_target_gone_and_keeps_watching() {
        let dir = fixture("gone");
        std::fs::write(dir.join("run.log"), "working\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(&*dir, "g").with_notify(Arc::new(move |watch: &Watch| {
                if let Some(latest) = watch.latest() {
                    let _ = tx.send(latest.verdict);
                }
            }));
        let slot = JudgeSlot::new();
        slot.set(FakeJudge::new(Some(Verdict::Ignore)));
        // A long interval and a long stall: before #869 the deletion was only ever reported as
        // `stalled`, and only once the stall window had elapsed.
        let tool = WatchOutputTool::new(registry.clone(), slot)
            .with_interval(Duration::from_millis(50))
            .with_stall(Duration::from_secs(600));
        let ctx = ctx(&dir);
        let armed = tool
            .call(
                json!({"action": "arm", "source": "file", "target": "run.log", "goal": "the run finishes"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }), "arms: {armed:?}");

        std::fs::remove_file(dir.join("run.log")).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("deletion wakes"),
            Verdict::TargetGone
        );
        // Not terminal: a rotation recreates the log and the same watcher picks it back up.
        assert!(registry.all()[0]
            .latest()
            .is_some_and(|o| !o.verdict.is_terminal()));
        std::fs::write(dir.join("run.log"), "rotated\n").unwrap();
        assert!(until(|| registry.all()[0]
            .latest()
            .is_some_and(|o| o.verdict != Verdict::TargetGone)));
    }

    #[tokio::test]
    async fn a_producer_that_exits_without_the_marker_is_reported_at_once() {
        let dir = fixture("producer");
        std::fs::write(dir.join("shell-9.log"), "building\nstep 2 ok\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let registry =
            WatchRegistry::new(&*dir, "pe").with_notify(Arc::new(move |watch: &Watch| {
                if let Some(latest) = watch.latest() {
                    let _ = tx.send(latest.verdict);
                }
            }));
        let slot = JudgeSlot::new();
        // The judge sees only `progress` here, so nothing but the producer's exit can end the watch.
        slot.set(FakeJudge::new(Some(Verdict::Progress)));
        let tool = WatchOutputTool::new(registry.clone(), slot)
            .with_interval(Duration::from_millis(50))
            .with_stall(Duration::from_secs(600));
        let running = Arc::new(AtomicBool::new(true));
        let mut ctx = ctx(&dir);
        ctx.background = Some(Arc::new(Jobs(
            dir.path().to_path_buf(),
            running.clone(),
            true,
        )));
        let armed = tool
            .call(
                json!({"action": "arm", "target": "shell-9", "goal": "the build finishes"}),
                &ctx,
            )
            .await;
        assert!(matches!(armed, Outcome::Ok { .. }), "arms: {armed:?}");

        // The job ends with no conclusion marker in the log at all.
        running.store(false, Ordering::Relaxed);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("the exit wakes"),
            Verdict::EndedWithoutMarker
        );
        assert!(
            until(|| registry.live().is_empty()),
            "a dead producer ends the watch, so the slot is freed"
        );
    }

    /// #668: the incident. A cargo refusal prints `error: …` and the goal's own `########## DONE`
    /// marker in the SAME window, and the model judge read the marker as success (1.00) while the
    /// `failed` check was told not to treat a bare `error:` line as failure. A build/test failure in
    /// the window must therefore beat a judged `DoneSuccess`, deterministically.
    #[test]
    fn a_judged_done_success_over_a_cargo_error_is_a_done_failure() {
        let fake = FakeJudge::new(Some(Verdict::DoneSuccess));
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let text = "error: no library targets found in package `jack-cli`\n########## DONE\n";
        let (request, window) = req(text, Duration::ZERO, 1);
        let out = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(
            out.verdict,
            Verdict::DoneFailure,
            "a cargo refusal in the window is a failure whatever the marker says"
        );
        assert!(
            out.reason.contains("no library targets found"),
            "the reason names the failing signature: {:?}",
            out.reason
        );
        assert_eq!(
            out.quoted_line(),
            "error: no library targets found in package `jack-cli`",
            "the report quotes the failing line, not the DONE marker"
        );
    }

    /// Every build/test failure signature the guard knows, under a judged success and a printed
    /// marker — the shape is one, the spellings are four.
    #[test]
    fn every_build_failure_signature_beats_a_judged_success() {
        for text in [
            "error: could not compile `jack-tools` (lib test) due to 2 previous errors\n########## DONE\n",
            "test result: FAILED. 3 passed; 1 failed; 0 ignored\n########## DONE\n",
            "error: aborting due to 2 previous errors\n########## DONE\n",
        ] {
            let fake = FakeJudge::new(Some(Verdict::DoneSuccess));
            let mut budget = Budget::new(10);
            let mut seen = Seen::default();
            let (request, window) = req(text, Duration::ZERO, 1);
            let out = run_look(
                &request,
                &window,
                Some(&as_judge(&fake)),
                &mut budget,
                &mut seen,
                DEFAULT_STALL,
            );
            assert_eq!(
                out.verdict,
                Verdict::DoneFailure,
                "must be a failure: {text:?}"
            );
        }
    }

    /// The control: a clean run whose tests passed is still a success — "13 passed; 0 failed" is
    /// not a failure signature, so the guard must not turn a real green run red.
    #[test]
    fn a_judged_done_success_with_clean_output_is_still_a_success() {
        let fake = FakeJudge::new(Some(Verdict::DoneSuccess));
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let text = "test result: ok. 13 passed; 0 failed; 0 ignored\n########## DONE\n";
        let (request, window) = req(text, Duration::ZERO, 1);
        let out = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        assert_eq!(
            out.verdict,
            Verdict::DoneSuccess,
            "a clean run is still a success, got {:?} — {:?}",
            out.verdict,
            out.reason
        );
    }

    /// #668 (the issue's second Expected): the judge's verdict and the tail it read are traced, so
    /// the next occurrence is diagnosable from `--debug` instead of from the pane rendering alone.
    #[test]
    fn the_judges_verdict_and_the_tail_it_read_are_traced() {
        // `debug::install` is process-wide and first-wins; this row reads the one shared capture
        // and selects its own line by the unique `what` it gives the request.
        let capture = crate::debug_capture::debug_capture();
        let fake = FakeJudge::new(Some(Verdict::DoneSuccess));
        let mut budget = Budget::new(10);
        let mut seen = Seen::default();
        let marker = "trace-668-tail-marker";
        let text = format!("{marker}\n########## DONE\n");
        let (mut request, window) = req(&text, Duration::ZERO, 1);
        request.what = "watch-668-trace".into();
        let _ = run_look(
            &request,
            &window,
            Some(&as_judge(&fake)),
            &mut budget,
            &mut seen,
            DEFAULT_STALL,
        );
        let lines = capture.lines();
        assert!(
            lines.iter().any(|line| line.contains("watch-output")
                && line.contains("watch-668-trace")
                && line.contains("verdict=done-success")
                && line.contains(marker)),
            "the verdict AND the tail it read must be traced: {lines:?}"
        );
    }

    #[test]
    fn a_command_watch_still_reports_its_own_exit_over_a_missing_log() {
        // The path gate: a command's log is deleted as its child exits, and the exit is the
        // stronger fact — the watcher must say how the run ENDED, not that the file vanished.
        let window = Window {
            text: "done\n".to_string(),
            since_new_output: Duration::ZERO,
            restarted: false,
            skipped: false,
            gone: true,
            look: 2,
        };
        assert!(!window.is_empty(), "the window is judged, not the absence");
        let gone_early = Window::empty(1);
        assert!(!gone_early.gone, "a fresh window starts not-gone");
    }
}
