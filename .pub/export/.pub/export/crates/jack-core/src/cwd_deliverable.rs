//! #604 stage 3 — the **Hunch deliverable-or-not judge** and the move of non-deliverables into the
//! session scratch directory. Both behind ONE flag, DEFAULT OFF, until the A/B shows zero false
//! moves.
//!
//! Operator ruling (issue #604, note 32356): *"Track what the session creates … A judge (Hunch)
//! then decides deliverable-or-not per path, and code moves the non-deliverables to the session
//! scratch directory."* Instruction-only was rejected there, the same way it was rejected for
//! stage 1: this is enforced in code, and a false move is a failure.
//!
//! ## What is here, and what it consumes rather than re-derives
//!
//! This module is the stage-3 half. It consumes, and does not restate, everything the first two
//! stages landed:
//!
//! - **the candidate list** — [`crate::cwd_snapshot::Changes`], produced by the stage-2 snapshot and
//!   after-turn diff. The exclusion policy (`.git`, `.jack`, the session scratch tree both exactly
//!   and structurally) lives there; this module never re-walks and never re-excludes.
//! - **the judge** — [`jack_dynmem::JudgeTransport`], the same sync seam the active-thread tier and
//!   the report-back gate drive. One batching shape, one fail-open floor: every failure is `None`,
//!   and `None` here means **do not move**.
//! - **the scratch root** — a parameter. The stage-1 resolver
//!   ([`crate::scratch::session_scratch`]) owns the layout; this module is handed the resolved path
//!   and refuses to act when it is not given one.
//!
//! ## The flag is OFF, and unset is off
//!
//! [`CWD_JUDGE_ENV`] is the one switch. Its polarity is stage 2's (`JACK_CWD_SNAPSHOT`) and the
//! **opposite** of stage 1's (`JACK_SCRATCH_TMPDIR`): this mechanism acts on the user's files, its
//! false-move rate has never been measured, and the operator's ruling is that it stays off until the
//! A/B says zero. So `unset`, `0`, `false`, a typo and an empty value all mean **off**: no judge
//! call, no move, no changed line on an ordinary turn.
//!
//! **One flag is not enough to run it**, and that is a trap worth stating plainly:
//! [`CWD_JUDGE_ENV`] on its own judges nothing, because the candidates come from stage 2 and the
//! destination from stage 1. [`missing_prerequisite`] is the single answer to "why did this session
//! do nothing", and the driver prints it at session start rather than letting a session look armed
//! and behave inert.
//!
//! ## Why the judge answers in three states, not two
//!
//! [`jack_dynmem::is_unsure`] is the middle band (`0.15 < p < 0.85`). A read in that band is a
//! shrug, and a shrug must never move a file: `is_unsure`, a `None` from the transport (unreachable
//! judge, non-2xx, timeout, unreadable shape), and a non-finite probability all resolve to
//! [`Verdict::Unsure`], which means **the file stays**. Only a confident **no** moves anything, so
//! the failure mode of the whole mechanism is litter left in place — never a deliverable in the
//! scratch tree.
//!
//! ## The move is reversible, and the guards are the interesting part
//!
//! [`move_one`] refuses unless every one of these holds, and each refusal is a [`SkipReason`] the
//! caller reports rather than an error:
//!
//! - the path is **root-relative and normal** — no `..`, no absolute path, no prefix, so nothing can
//!   name a path outside the cwd;
//! - the destination is inside the **session scratch root** and **does not already exist** — an
//!   existing scratch path is never overwritten;
//! - the source is **not a git-tracked path that differs from HEAD** — a modified tracked file is the
//!   user's work however the judge read it;
//! - the move into the scratch tree **cannot reach the scratch root itself** or a path containing it.
//!
//! Nothing is deleted: a regular file is moved with `hard_link` then `remove_file`, so the
//! destination is created with the kernel's own exclusive create and a racing second move cannot
//! clobber it; a directory (which `hard_link` refuses) uses `rename` after the existence check.
//! Both leave the content at exactly one place, and `rename` on one filesystem is atomic.
//!
//! ## The work is bounded, per call and per session
//!
//! One judge round-trip per [`MAX_PATHS_PER_CALL`] paths ([`batches`]), and at most
//! [`MAX_CANDIDATES`] paths judged per session turn list — because "the judge spends its calls on
//! paths that were never candidates" is exactly the failure the stage-2 exclusions exist to prevent,
//! and an unbounded per-path call would reintroduce it as a cost. Paths beyond the bound are left
//! where they are and counted in [`Report::unjudged`].

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use jack_dynmem::{is_unsure, Effort, JudgeTransport, YesNoCheck, DEFAULT_JUDGE_TIMEOUT_MS};
use serde_json::{json, Value};

/// The environment variable that turns the deliverable judge and the move on (#604 stage 3).
///
/// One setting, read once at session start, a pure truthiness function over the raw value — the same
/// shape as `JACK_SANDBOX` (jack-tools `Bash` confinement, #428), `JACK_CWD_SNAPSHOT` (stage 2) and
/// `JACK_SCRATCH_TMPDIR` (stage 1). Polarity is stage 2's.
///
/// **Unset now means ON** (#824). This half was opt-in while its A/B ran; the stage-3 A/B returned
/// KEEP with zero false moves over 8 arm-B runs, so it has earned the shipped default and the flag
/// survives only as the opt-out. It still needs stage 2 (see [`Prerequisite::SnapshotOff`]), which
/// is default-on for the same reason.
pub const CWD_JUDGE_ENV: &str = "JACK_CWD_JUDGE";

/// Whether this session judges the after-turn candidates and moves the non-deliverables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CwdJudgeSetting {
    /// Nothing is judged and nothing moves. Reached only by an explicit falsy `JACK_CWD_JUDGE`.
    Off,
    /// The judge and the move run. **This is the default.**
    #[default]
    On,
}

impl CwdJudgeSetting {
    /// Whether the mechanism runs at all.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, CwdJudgeSetting::On)
    }

    /// The setting's own rule, over any `JACK_CWD_JUDGE` value.
    ///
    /// #824: the default is ON, so an explicit falsy spelling is the opt-out —
    /// case-insensitive `0`/`false`/`no`/`off` — and **unset, empty, or an unrecognised value
    /// leaves it on**. Pure, so the rule is unit-testable without mutating — or racing on — the
    /// process environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        let off = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"));
        if off {
            CwdJudgeSetting::Off
        } else {
            CwdJudgeSetting::On
        }
    }

    /// Resolve the setting from the process environment (see [`CWD_JUDGE_ENV`]).
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_value(std::env::var(CWD_JUDGE_ENV).ok().as_deref())
    }
}

/// Why this session would run the judge and move nothing — a **prerequisite** is missing.
///
/// Stage 3 deliberately collects no candidates of its own: it consumes the stage-2 snapshot diff
/// ([`crate::cwd_snapshot`]) and puts what it moves into the stage-1 scratch root
/// ([`crate::scratch::session_scratch`]). Both of those are separately defaulted, so
/// `JACK_CWD_JUDGE=1` **on its own measures nothing at all** — the failure the 2026-11-16 A/B
/// recorded, where an operator set the one flag the feature is named after and got an inert
/// session with no line on screen. A dead path that says nothing is worse than a flag that refuses:
/// it reads as "the feature is on and has nothing to do".
///
/// So the three gates are written down ONE place, as one [`Prerequisite`] a driver prints as a
/// session-start warning. `None` means every prerequisite holds; each `Some` is the sentence naming
/// the one that does not, and the "or unset it" clause is there because the honest advice for a
/// session that cannot complete the feature is to stop asking for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prerequisite {
    /// `JACK_CWD_SNAPSHOT` is off, so there is no after-turn candidate list to judge.
    SnapshotOff,
    /// No scratch root was resolved, so a judge verdict would have nowhere to move a file to.
    NoScratchRoot,
}

impl Prerequisite {
    /// The operator-facing sentence for this missing prerequisite.
    #[must_use]
    pub fn warning(self) -> &'static str {
        match self {
            Prerequisite::SnapshotOff => {
                "JACK_CWD_JUDGE is on but JACK_CWD_SNAPSHOT is off — stage 3 judges the stage-2 \
                 snapshot diff, so with no snapshot there are no candidates and nothing is judged. \
                 Set JACK_CWD_SNAPSHOT=1 as well, or unset JACK_CWD_JUDGE."
            }
            Prerequisite::NoScratchRoot => {
                "JACK_CWD_JUDGE is on but this session has no scratch directory (stage 1 off or \
                 unresolved) — a judged path would have nowhere to move, so nothing is judged and \
                 nothing moves. Unset JACK_CWD_JUDGE, or stop disabling JACK_SCRATCH_TMPDIR."
            }
        }
    }
}

/// Which prerequisite of the judge+move mechanism is missing, if any.
///
/// `snapshot_on` and `has_scratch` are passed IN rather than read here: the caller already
/// resolved both at session start, and a second resolution is how a warning comes to disagree with
/// the mechanism it is describing. Pure, so the whole truth table is unit-testable.
///
/// **The judge being off is not a missing prerequisite** — that is the default and it must stay
/// silent; only a session that asked for the feature and cannot have it says anything.
#[must_use]
pub fn missing_prerequisite(
    setting: CwdJudgeSetting,
    snapshot_on: bool,
    has_scratch: bool,
) -> Option<Prerequisite> {
    if !setting.is_on() {
        return None;
    }
    if !snapshot_on {
        return Some(Prerequisite::SnapshotOff);
    }
    if !has_scratch {
        return Some(Prerequisite::NoScratchRoot);
    }
    None
}

/// `p_yes` at or above this is a **yes** (a deliverable the user asked for).
///
/// The top of [`jack_dynmem::is_unsure`]'s band: a verdict only counts when it committed, and the
/// commit bar is the judge's own, not a second number invented here.
pub const DELIVERABLE_BAR: f64 = jack_dynmem::UNSURE_HIGH;

/// How many paths one judge round-trip carries.
///
/// The client's own note says checks over a shared context "run in parallel on a cached prefix, so
/// asking several about one turn costs barely more than asking one" — so batching is nearly free
/// while one call **per path** is not. 24 keeps a request readable for a small local model and keeps
/// a single bad path from costing a whole turn's judgement.
pub const MAX_PATHS_PER_CALL: usize = 24;

/// How many candidates one session's list may send to the judge, in total.
///
/// A turn that unpacks an archive can leave thousands of new paths. Beyond this bound the rest are
/// left in place and counted as unjudged: the mechanism degrades to "did less", never to "moved
/// something it never looked at".
pub const MAX_CANDIDATES: usize = 96;

/// Budget for one batched judgement. The client's own default, which is sized above the tail; a
/// timeout fails open to "the file stays".
pub const JUDGE_TIMEOUT_MS: u64 = DEFAULT_JUDGE_TIMEOUT_MS;

/// What the judge said about one candidate path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The user asked for this file. **Never moved.**
    Deliverable,
    /// Jack's own housekeeping (an intermediate artefact, a log, a throwaway). Moved to scratch.
    Housekeeping,
    /// The judge hedged, failed, or did not answer. **Never moved.**
    Unsure,
}

/// Interpret one `p_yes`.
///
/// Three states, and the middle one is why this is not a `>= bar` comparison: a non-finite value is
/// not a confident no, and neither is [`is_unsure`]'s band. Only a finite value at or below
/// [`jack_dynmem::UNSURE_LOW`] returns [`Verdict::Housekeeping`], which is the only verdict
/// [`crate::cwd_deliverable`] will move.
#[must_use]
pub fn classify(p_yes: f64) -> Verdict {
    if !p_yes.is_finite() || is_unsure(p_yes) {
        return Verdict::Unsure;
    }
    if p_yes >= DELIVERABLE_BAR {
        Verdict::Deliverable
    } else {
        Verdict::Housekeeping
    }
}

/// The one question the judge is asked, per candidate path.
///
/// `yes_if` names the case that must keep the file, `no_if` names the case that resembles it and
/// must not — the highest-value half of a judgement, per the client's own docs. The `no_if` carries
/// the trap this feature has to survive: an artefact Jack produced **as part of** the requested work
/// is still the requested work.
#[must_use]
pub fn deliverable_check(relative: &Path) -> YesNoCheck {
    YesNoCheck::new(
        &format!(
            "Is `{}` a DELIVERABLE the user asked for, or Jack's own housekeeping?",
            relative.display()
        ),
        "the user asked for this file (a source file, a document, a script, a report, an image, a \
         data file they wanted produced or changed) — retaining it is what the request was for",
        "it is an intermediate artefact, cache, build output, log, dump, downloaded archive or \
         scratch note that Jack created only on the way to the answer, and the user never asked to \
         keep it — including one written while doing the requested work",
    )
}

/// One candidate's vote: the path, the probability (absent when the judge did not answer) and the
/// verdict read off it.
#[derive(Debug, Clone, PartialEq)]
pub struct Vote {
    /// The candidate, relative to the cwd.
    pub path: PathBuf,
    /// The judge's `p_yes`, or `None` when it did not answer this path.
    pub p_yes: Option<f64>,
    /// The three-state reading of [`Self::p_yes`].
    pub verdict: Verdict,
}

/// Split candidates into judge-sized batches.
///
/// Bounds the number of round-trips: `ceil(len / MAX_PATHS_PER_CALL)`. Empty input yields no
/// batches, so a quiet turn makes no call at all.
///
/// The concrete `Chunks` return type is deliberate: `impl Iterator<Item = &[PathBuf]>` would place an
/// elided lifetime inside the returned bound, which is not a shape this crate compiles on its
/// declared floor without naming the lifetime explicitly.
pub fn batches(paths: &[PathBuf]) -> std::slice::Chunks<'_, PathBuf> {
    paths.chunks(MAX_PATHS_PER_CALL)
}

/// The shared context one judgement is asked against.
///
/// The user's request is the discriminator — "did they ask for this?" cannot be answered without it
/// — and the cwd is the frame the paths live in. One context for the whole batch is what lets the
/// checks ride a single cached prefix.
#[must_use]
pub fn judge_context(request: &str, cwd: &Path) -> Value {
    json!({
        "kind": "cwd-deliverable",
        "request": request,
        "cwd": cwd.display().to_string(),
        "statement": "Jack just finished a turn in this directory. The paths below are new or \
                      changed there. For each one, decide whether it is a deliverable the user \
                      asked for or Jack's own housekeeping.",
    })
}

/// Ask the judge about one batch of paths and read the answers back.
///
/// Fail-open on every path the judge did not answer: a missing id, an unreadable verdict, a `None`
/// from the transport and a timeout all produce [`Verdict::Unsure`], which never moves a file.
pub fn judge_batch(
    transport: &dyn JudgeTransport,
    request: &str,
    cwd: &Path,
    paths: &[PathBuf],
    timeout_ms: u64,
) -> Vec<Vote> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut checks: BTreeMap<String, YesNoCheck> = BTreeMap::new();
    for (index, path) in paths.iter().enumerate() {
        checks.insert(check_id(index), deliverable_check(path));
    }
    let context = judge_context(request, cwd);
    // `Effort::Max` deliberately: this verdict EDITS state (a file moves), which is exactly the case
    // the client's `Effort` docs reserve the maximum for. The batched shape keeps the cost bounded.
    let answers = transport.judge(&context, &checks, Some(Effort::Max), timeout_ms);
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let p_yes = answers
                .as_ref()
                .and_then(|a| a.get(&check_id(index)).copied());
            Vote {
                path: path.clone(),
                p_yes,
                verdict: p_yes.map_or(Verdict::Unsure, classify),
            }
        })
        .collect()
}

/// The stable id of the `index`th check in one batch.
///
/// Zero-padded so the ids sort in the batch's own order, which makes a captured `/v1/judge` body
/// readable against the candidate list it came from.
fn check_id(index: usize) -> String {
    format!("p{index:02}")
}

/// Why a path was **not** moved. Every variant means the file is still exactly where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The path is not a plain relative path (absolute, `..`, or a platform prefix).
    NotRelative,
    /// The destination would fall outside the session scratch root.
    OutsideScratch,
    /// The scratch root is inside the cwd, so moving there would leave the file in the cwd.
    ScratchInsideCwd,
    /// The source would contain the scratch root — moving it would move the scratch tree.
    SourceContainsScratch,
    /// The source is gone (something else already dealt with it).
    SourceMissing,
    /// A path already exists at the destination. **Never overwritten.**
    DestinationExists,
    /// The path is git-tracked and differs from `HEAD`: it is the user's work.
    TrackedAndModified,
    /// The filesystem refused the move (permissions, a cross-device directory, …).
    Failed,
}

impl SkipReason {
    /// The stable spelling used in the `--debug` line and in the A/B harness's counting.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::NotRelative => "not-relative",
            SkipReason::OutsideScratch => "outside-scratch",
            SkipReason::ScratchInsideCwd => "scratch-inside-cwd",
            SkipReason::SourceContainsScratch => "source-contains-scratch",
            SkipReason::SourceMissing => "source-missing",
            SkipReason::DestinationExists => "destination-exists",
            SkipReason::TrackedAndModified => "tracked-and-modified",
            SkipReason::Failed => "failed",
        }
    }
}

/// Whether `relative` is a path this module is willing to move: at least one component, every
/// component `Normal`.
///
/// The single definition behind [`move_one`]'s first guard, exposed so the rule is testable on its
/// own and so a caller can pre-filter without duplicating it.
#[must_use]
pub fn is_movable_relative(relative: &Path) -> bool {
    let mut count = 0usize;
    for component in relative.components() {
        match component {
            Component::Normal(_) => count += 1,
            _ => return false,
        }
    }
    count > 0
}

/// Whether `cwd/relative` is git-tracked and differs from `HEAD`.
///
/// One `git status --porcelain` scoped to the path. `??` is **untracked** (the ordinary candidate),
/// so any other status is a tracked path that differs from `HEAD` and must not move. No git, or a
/// cwd that is not a work tree, answers `false`: there is then no tracked file to protect, and a
/// repository the user never made is not a reason to stop cleaning up after a turn.
#[must_use]
pub fn tracked_and_modified(cwd: &Path, relative: &Path) -> bool {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain", "--"])
        .arg(relative)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return false;
    };
    text.lines()
        .any(|line| !line.trim().is_empty() && !line.starts_with("??"))
}

/// The destination for `relative` under `scratch`, or the reason there is none.
///
/// Lexical only: the guards are about what the path *names*, and every component was proven
/// `Normal` first, so no symlink resolution is needed to know the destination is inside `scratch`.
pub fn scratch_destination(
    cwd: &Path,
    scratch: &Path,
    relative: &Path,
) -> Result<PathBuf, SkipReason> {
    if !is_movable_relative(relative) {
        return Err(SkipReason::NotRelative);
    }
    let source = cwd.join(relative);
    // The scratch tree must not be inside the cwd: moving there would leave the file in the cwd,
    // which is the one thing the move exists to prevent.
    if scratch.starts_with(cwd) {
        return Err(SkipReason::ScratchInsideCwd);
    }
    if source.starts_with(scratch) {
        return Err(SkipReason::OutsideScratch);
    }
    // Belt to the `Normal`-components braces: the recorded candidate must be inside the cwd.
    if !source.starts_with(cwd) {
        return Err(SkipReason::NotRelative);
    }
    if scratch.starts_with(&source) {
        return Err(SkipReason::SourceContainsScratch);
    }
    let destination = scratch.join(relative);
    if !destination.starts_with(scratch) {
        return Err(SkipReason::OutsideScratch);
    }
    Ok(destination)
}

/// Move one non-deliverable out of the cwd and into the session scratch tree.
///
/// Reversible and non-destructive: the content ends up at exactly one place — the destination — and
/// nothing is unlinked until the destination exists. See the module docs for the guards and for why a
/// regular file goes through `hard_link` (exclusive create, so a racing move cannot overwrite) while
/// a directory uses `rename`.
///
/// # Errors
///
/// A [`SkipReason`] when the path is left in place. Every variant is a normal outcome of a turn, not
/// a failure: the caller reports them and continues.
pub fn move_one(cwd: &Path, scratch: &Path, relative: &Path) -> Result<PathBuf, SkipReason> {
    let destination = scratch_destination(cwd, scratch, relative)?;
    let source = cwd.join(relative);
    let Ok(meta) = std::fs::symlink_metadata(&source) else {
        return Err(SkipReason::SourceMissing);
    };
    if std::fs::symlink_metadata(&destination).is_ok() {
        return Err(SkipReason::DestinationExists);
    }
    if tracked_and_modified(cwd, relative) {
        return Err(SkipReason::TrackedAndModified);
    }
    if let Some(parent) = destination.parent() {
        // A subdirectory the candidate carried (`logs/a.txt`) needs its parent tree in the scratch.
        // Creating it cannot overwrite anything: `create_dir_all` succeeds on an existing directory.
        if std::fs::create_dir_all(parent).is_err() {
            return Err(SkipReason::Failed);
        }
    }
    if meta.is_dir() {
        // `hard_link` refuses a directory, so the only std move is `rename`. The existence check
        // above is repeated here because the window between it and this call is the only place a
        // racing writer could win; a directory that appears in it would be replaced, so the check is
        // done as late as possible.
        if std::fs::symlink_metadata(&destination).is_ok() {
            return Err(SkipReason::DestinationExists);
        }
        if std::fs::rename(&source, &destination).is_err() {
            return Err(SkipReason::Failed);
        }
        return Ok(destination);
    }
    // Exclusive create at the destination: `hard_link` fails with `EEXIST` rather than replacing,
    // which is the "never overwrite an existing path in scratch" guard made structural instead of a
    // check-then-act race. A failure is attributed by re-reading the destination, so a genuine
    // permission/cross-device refusal is reported as `Failed` and not mislabelled as a collision.
    if std::fs::hard_link(&source, &destination).is_err() {
        return Err(if std::fs::symlink_metadata(&destination).is_ok() {
            SkipReason::DestinationExists
        } else {
            SkipReason::Failed
        });
    }
    if std::fs::remove_file(&source).is_err() {
        // The destination holds the content and the source still exists, so the turn has TWO links to
        // one inode — recoverable by hand, and strictly better than content that exists nowhere.
        return Err(SkipReason::Failed);
    }
    Ok(destination)
}

/// What one judgement pass did. Empty when the flag is off, which is the shipped default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Paths the judge read as Jack's own housekeeping and that reached the scratch tree.
    pub moved: Vec<PathBuf>,
    /// Paths left in place, with the reason.
    pub left: Vec<(PathBuf, SkipReason)>,
    /// How many paths the judge was asked about.
    pub judged: usize,
    /// How many of those came back [`Verdict::Unsure`] (or unanswered) and therefore stayed.
    pub unsure: usize,
    /// Candidates beyond [`MAX_CANDIDATES`] that were never sent to the judge.
    pub unjudged: usize,
    /// How many judge round-trips were made. Zero on any path where nothing moved.
    pub calls: usize,
}

impl Report {
    /// Whether this pass changed the cwd.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.moved.is_empty()
    }

    /// The one line to show the user, in the ruling's own shape (`moved N intermediate files ->
    /// <scratch>`), or `None` on a pass that moved nothing.
    #[must_use]
    pub fn notice_line(&self, scratch: &Path) -> Option<String> {
        if self.moved.is_empty() {
            return None;
        }
        Some(format!(
            "moved {} non-deliverable path(s) -> {}",
            self.moved.len(),
            scratch.display()
        ))
    }

    /// The full account, for `--debug`: every moved path, every skip with its reason, and the counts
    /// that make a silent pass visible.
    #[must_use]
    pub fn debug_text(&self) -> String {
        let mut text = format!(
            "cwd judge: judged={} unsure={} unjudged={} calls={} moved={} left={}",
            self.judged,
            self.unsure,
            self.unjudged,
            self.calls,
            self.moved.len(),
            self.left.len()
        );
        for path in &self.moved {
            text.push_str("\n  moved: ");
            text.push_str(&path.display().to_string());
        }
        for (path, reason) in &self.left {
            text.push_str("\n  left (");
            text.push_str(reason.as_str());
            text.push_str("): ");
            text.push_str(&path.display().to_string());
        }
        text
    }
}

/// Judge the after-turn candidates and move the non-deliverables into `scratch`.
///
/// The whole mechanism behind one call, so the flag, the bound, the fail-open floor and the move
/// guards are exercised together by the tests rather than assembled differently at each call site.
///
/// - **`setting` off** (the default): no judge call, no move, an empty [`Report`]. Nothing is even
///   read from the environment at this point — the caller resolved it once at session start.
/// - **no scratch root**: nothing moves. The stage-1 resolver answers `None` when enforcement is off
///   or no session started, and a move with nowhere to go is not a move.
/// - **a path the judge read as a deliverable, was unsure about, or did not answer**: it stays.
/// - **everything else**: [`move_one`] applies, with the guards it owns.
///
/// The log line goes to `--debug` (a no-op when the debug sink is off), so the A/B harness has a
/// machine-readable record of every decision a run made.
pub fn run(
    setting: CwdJudgeSetting,
    transport: &dyn JudgeTransport,
    request: &str,
    cwd: &Path,
    scratch: Option<&Path>,
    candidates: &[PathBuf],
    timeout_ms: u64,
) -> Report {
    if !setting.is_on() {
        return Report::default();
    }
    let mut report = Report::default();
    let Some(scratch) = scratch else {
        jack_provider::debug::log(
            "cwd judge: on, but this session has no scratch directory (stage 1 off or unresolved); \
             nothing is judged and nothing moves",
        );
        return report;
    };
    // Bound the work: the first MAX_CANDIDATES are judged, the rest stay and are counted.
    let judged = if candidates.len() > MAX_CANDIDATES {
        &candidates[..MAX_CANDIDATES]
    } else {
        candidates
    };
    report.unjudged = candidates.len().saturating_sub(MAX_CANDIDATES);
    for batch in batches(judged) {
        report.calls += 1;
        for vote in judge_batch(transport, request, cwd, batch, timeout_ms) {
            report.judged += 1;
            match vote.verdict {
                Verdict::Housekeeping => match move_one(cwd, scratch, &vote.path) {
                    Ok(_) => report.moved.push(vote.path),
                    Err(reason) => report.left.push((vote.path, reason)),
                },
                Verdict::Deliverable => {}
                Verdict::Unsure => report.unsure += 1,
            }
        }
    }
    jack_provider::debug::log(&report.debug_text());
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A judge that answers from a fixed table and counts its calls, so "flag off => zero judge
    /// calls" is an assertion about the transport rather than about a log line.
    ///
    /// `JudgeTransport` is `Send + Sync`, so the call counter is an `AtomicUsize` rather than a
    /// `Cell`: a fake that does not satisfy the trait cannot exercise the seam at all.
    struct FakeJudge {
        /// `path` (as asked in the question) → `p_yes`. Absent means "did not answer".
        answers: BTreeMap<String, f64>,
        calls: AtomicUsize,
    }

    impl FakeJudge {
        fn new(answers: &[(&str, f64)]) -> Self {
            Self {
                answers: answers
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), *v))
                    .collect(),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl JudgeTransport for FakeJudge {
        fn judge(
            &self,
            _context: &Value,
            checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut out = BTreeMap::new();
            for (id, check) in checks {
                // The question carries the path in backticks; the table is keyed on that path.
                let path = check
                    .question
                    .split('`')
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                if let Some(p) = self.answers.get(&path) {
                    out.insert(id.clone(), *p);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
    }

    /// A judge that never answers — the unreachable/timeout floor.
    struct DeadJudge;

    impl JudgeTransport for DeadJudge {
        fn judge(
            &self,
            _context: &Value,
            _checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            None
        }
    }

    /// A temp tree for one test: `(cwd, scratch)`, siblings, so the scratch is never inside the cwd.
    fn tree(tag: &str) -> (PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("jack-604-judge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cwd = root.join("cwd");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&cwd).expect("the test's cwd");
        std::fs::create_dir_all(&scratch).expect("the test's scratch");
        (cwd, scratch)
    }

    fn put(root: &Path, relative: &str, contents: &str) -> PathBuf {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the parent directory");
        }
        std::fs::write(&path, contents).expect("the file");
        path
    }

    // ---- the flag ----

    /// The default must be ON (#824): the stage-3 A/B returned KEEP, so it ships on. Unset and
    /// unrecognised values stay on; only an explicit falsy turns it off.
    #[test]
    fn the_flag_defaults_on_when_unset() {
        assert_eq!(CwdJudgeSetting::from_value(None), CwdJudgeSetting::On);
        assert_eq!(CwdJudgeSetting::default(), CwdJudgeSetting::On);
        assert!(CwdJudgeSetting::default().is_on());
        for value in ["", "  ", "maybe", "2", "onward"] {
            assert_eq!(
                CwdJudgeSetting::from_value(Some(value)),
                CwdJudgeSetting::On,
                "`{value}` must leave the judge on"
            );
        }
        for value in ["0", "false", "no", "off", "FALSE", "  Off  "] {
            assert_eq!(
                CwdJudgeSetting::from_value(Some(value)),
                CwdJudgeSetting::Off,
                "`{value}` must turn the judge off"
            );
        }
    }

    /// Each truthy spelling turns it on, case-insensitively and trimmed.
    #[test]
    fn each_truthy_spelling_turns_the_flag_on() {
        for value in ["1", "true", "yes", "on"] {
            for variant in [
                value.to_string(),
                value.to_ascii_uppercase(),
                format!("  {value}  "),
            ] {
                assert_eq!(
                    CwdJudgeSetting::from_value(Some(variant.as_str())),
                    CwdJudgeSetting::On,
                    "`{variant}` must turn the judge on"
                );
            }
        }
    }

    // ---- the missing prerequisite ----

    /// The failure the A/B found, pinned: `JACK_CWD_JUDGE` alone must NOT be silent.
    ///
    /// Snapshot off is the case an operator actually hit — one flag, no line on screen, no judge
    /// call — so it is asserted first and asserted alone.
    #[test]
    fn the_judge_alone_names_the_snapshot_as_the_missing_prerequisite() {
        assert_eq!(
            missing_prerequisite(CwdJudgeSetting::On, false, true),
            Some(Prerequisite::SnapshotOff)
        );
        // A scratch root does not rescue it: with no candidates there is nothing to move.
        assert_eq!(
            missing_prerequisite(CwdJudgeSetting::On, false, false),
            Some(Prerequisite::SnapshotOff)
        );
    }

    /// With the snapshot on, the scratch root is the last gate — and it is reported, not ignored.
    #[test]
    fn a_missing_scratch_root_is_named_once_the_snapshot_is_on() {
        assert_eq!(
            missing_prerequisite(CwdJudgeSetting::On, true, false),
            Some(Prerequisite::NoScratchRoot)
        );
        assert_eq!(missing_prerequisite(CwdJudgeSetting::On, true, true), None);
    }

    /// The default session stays silent. A warning on a session that never asked for the feature
    /// would be noise, and noise is how a real one gets missed.
    #[test]
    fn an_off_judge_never_warns_whatever_the_other_gates_say() {
        for snapshot_on in [true, false] {
            for has_scratch in [true, false] {
                assert_eq!(
                    missing_prerequisite(CwdJudgeSetting::Off, snapshot_on, has_scratch),
                    None,
                    "judge off, snapshot_on={snapshot_on}, has_scratch={has_scratch}"
                );
            }
        }
    }

    /// Each sentence has to name its own flag, so the operator is told what to change rather than
    /// that something is wrong.
    #[test]
    fn each_warning_names_the_flag_the_operator_must_change() {
        let snapshot = Prerequisite::SnapshotOff.warning();
        assert!(snapshot.contains("JACK_CWD_SNAPSHOT"), "{snapshot}");
        assert!(snapshot.contains("JACK_CWD_JUDGE"), "{snapshot}");
        let scratch = Prerequisite::NoScratchRoot.warning();
        assert!(scratch.contains("JACK_SCRATCH_TMPDIR"), "{scratch}");
        assert!(scratch.contains("JACK_CWD_JUDGE"), "{scratch}");
    }

    // ---- the three-state read ----

    /// Only a confident no is housekeeping. A hedge, a non-finite value and the bars' own edges are
    /// each read the way that keeps the file.
    #[test]
    fn classify_keeps_a_file_on_anything_but_a_confident_no() {
        assert_eq!(classify(0.95), Verdict::Deliverable);
        assert_eq!(classify(DELIVERABLE_BAR), Verdict::Deliverable);
        assert_eq!(classify(0.50), Verdict::Unsure);
        assert_eq!(classify(0.16), Verdict::Unsure);
        assert_eq!(classify(0.02), Verdict::Housekeeping);
        assert_eq!(classify(0.0), Verdict::Housekeeping);
        // A non-finite read is not a confident no: `NaN >= bar` is false, which alone would have
        // said "housekeeping" and moved a deliverable.
        assert_eq!(classify(f64::NAN), Verdict::Unsure);
        assert_eq!(classify(f64::INFINITY), Verdict::Unsure);
        assert_eq!(classify(f64::NEG_INFINITY), Verdict::Unsure);
    }

    // ---- flag off: zero calls, zero moves ----

    /// The headline property: with the flag off nothing is judged and nothing moves, even for a path
    /// the judge would certainly have called housekeeping.
    #[test]
    fn the_flag_off_makes_no_judge_call_and_moves_nothing() {
        let (cwd, scratch) = tree("off");
        put(&cwd, "dump.log", "noise");
        let judge = FakeJudge::new(&[("dump.log", 0.01)]);
        let report = run(
            CwdJudgeSetting::Off,
            &judge,
            "write the report",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("dump.log")],
            1000,
        );
        assert_eq!(judge.calls(), 0, "the flag is off: no judge call at all");
        assert_eq!(report, Report::default());
        assert!(cwd.join("dump.log").exists(), "nothing may move");
        assert!(!scratch.join("dump.log").exists());
    }

    /// On, but with no scratch root: still nothing judged and nothing moved. A move with nowhere to
    /// go is not a move, and guessing a destination is how a file leaves the cwd for good.
    #[test]
    fn no_scratch_root_means_no_call_and_no_move() {
        let (cwd, _scratch) = tree("noscratch");
        put(&cwd, "dump.log", "noise");
        let judge = FakeJudge::new(&[("dump.log", 0.01)]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "",
            &cwd,
            None,
            &[PathBuf::from("dump.log")],
            1000,
        );
        assert_eq!(judge.calls(), 0);
        assert!(report.is_empty());
        assert!(cwd.join("dump.log").exists());
    }

    // ---- the three verdicts, end to end ----

    /// Unsure leaves the file, and says so. This is the guard the operator's ruling leans on.
    #[test]
    fn an_unsure_verdict_leaves_the_file_in_the_cwd() {
        let (cwd, scratch) = tree("unsure");
        put(&cwd, "maybe.txt", "?");
        let judge = FakeJudge::new(&[("maybe.txt", 0.5)]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "do something",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("maybe.txt")],
            1000,
        );
        assert_eq!(judge.calls(), 1);
        assert_eq!(report.judged, 1);
        assert_eq!(report.unsure, 1);
        assert!(report.is_empty());
        assert!(cwd.join("maybe.txt").exists());
        assert!(!scratch.join("maybe.txt").exists());
    }

    /// An unanswered judgement is the same shrug: the file stays. An unreachable judge must never
    /// move anything.
    #[test]
    fn an_unanswered_path_is_not_moved() {
        let (cwd, scratch) = tree("dead");
        put(&cwd, "keep.txt", "work");
        let report = run(
            CwdJudgeSetting::On,
            &DeadJudge,
            "do something",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("keep.txt")],
            1000,
        );
        assert_eq!(report.judged, 1);
        assert_eq!(report.unsure, 1);
        assert!(cwd.join("keep.txt").exists());
        assert!(!scratch.join("keep.txt").exists());
    }

    /// A yes (below the unsure band's top) is a deliverable: it stays.
    #[test]
    fn a_deliverable_stays_where_the_user_can_find_it() {
        let (cwd, scratch) = tree("yes");
        put(&cwd, "report.md", "the answer");
        let judge = FakeJudge::new(&[("report.md", 0.97)]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "write me a report",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("report.md")],
            1000,
        );
        assert_eq!(report.judged, 1);
        assert!(report.is_empty());
        assert!(cwd.join("report.md").exists());
        assert!(!scratch.join("report.md").exists());
    }

    /// A no is housekeeping: the file lands under the session scratch root and is gone from the cwd.
    #[test]
    fn a_no_moves_the_file_into_the_scratch_root_and_out_of_the_cwd() {
        let (cwd, scratch) = tree("no");
        put(&cwd, "build/tmp.o", "binary");
        let judge = FakeJudge::new(&[("build/tmp.o", 0.01)]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "build it",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("build/tmp.o")],
            1000,
        );
        assert_eq!(report.judged, 1);
        assert_eq!(report.moved, vec![PathBuf::from("build/tmp.o")]);
        assert!(!cwd.join("build/tmp.o").exists(), "gone from the cwd");
        let moved = scratch.join("build/tmp.o");
        assert!(moved.exists(), "and present under the scratch root");
        assert_eq!(
            std::fs::read_to_string(&moved).expect("the moved content"),
            "binary",
            "the content is the file's own, unchanged"
        );
        assert_eq!(
            report.notice_line(&scratch),
            Some(format!(
                "moved 1 non-deliverable path(s) -> {}",
                scratch.display()
            ))
        );
    }

    // ---- the move's own guards ----

    /// A destination that already exists is never overwritten, whatever the judge said.
    #[test]
    fn an_existing_scratch_path_is_never_overwritten() {
        let (cwd, scratch) = tree("collide");
        put(&cwd, "same.txt", "cwd copy");
        put(&scratch, "same.txt", "scratch copy");
        assert_eq!(
            move_one(&cwd, &scratch, Path::new("same.txt")),
            Err(SkipReason::DestinationExists)
        );
        assert_eq!(
            std::fs::read_to_string(scratch.join("same.txt")).expect("scratch content"),
            "scratch copy"
        );
        assert!(cwd.join("same.txt").exists());
    }

    /// Nothing outside the cwd is ever touched: an absolute path and a `..` traversal are refused
    /// structurally, before any filesystem call.
    #[test]
    fn a_path_outside_the_cwd_is_refused() {
        let (cwd, scratch) = tree("outside");
        put(&cwd, "in.txt", "x");
        for bad in [
            Path::new("/etc/passwd"),
            Path::new("../in.txt"),
            Path::new("a/../../in.txt"),
            Path::new(""),
            Path::new("."),
        ] {
            assert!(
                !is_movable_relative(bad),
                "`{}` must not be movable",
                bad.display()
            );
            assert_eq!(
                move_one(&cwd, &scratch, bad),
                Err(SkipReason::NotRelative),
                "`{}` must be refused",
                bad.display()
            );
        }
        assert!(cwd.join("in.txt").exists(), "an ordinary file is untouched");
    }

    /// A scratch root inside the cwd is refused: moving there would leave the file in the cwd, which
    /// is the one thing the move exists to prevent.
    #[test]
    fn a_scratch_root_inside_the_cwd_is_refused() {
        let (cwd, _scratch) = tree("inside");
        put(&cwd, "x.txt", "x");
        let inside = cwd.join("scratch");
        std::fs::create_dir_all(&inside).expect("the inner scratch");
        assert_eq!(
            move_one(&cwd, &inside, Path::new("x.txt")),
            Err(SkipReason::ScratchInsideCwd)
        );
        assert!(cwd.join("x.txt").exists());
    }

    /// A git-tracked file that differs from `HEAD` is the user's work, so it stays even when the
    /// judge said housekeeping. Skipped cleanly when git is unavailable.
    #[test]
    fn a_tracked_and_modified_file_is_never_moved() {
        let (cwd, scratch) = tree("tracked");
        put(&cwd, "tracked.txt", "first");
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            eprintln!("skipping: git is unavailable in this environment");
            return;
        }
        assert!(git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "add",
            "tracked.txt"
        ]));
        assert!(git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "init"
        ]));
        put(&cwd, "tracked.txt", "modified after the commit");
        assert!(tracked_and_modified(&cwd, Path::new("tracked.txt")));
        assert_eq!(
            move_one(&cwd, &scratch, Path::new("tracked.txt")),
            Err(SkipReason::TrackedAndModified)
        );
        assert!(
            cwd.join("tracked.txt").exists(),
            "a modified tracked file is the user's work"
        );
        // An UNTRACKED file in the same repository is not protected: it is the ordinary candidate.
        put(&cwd, "untracked.txt", "jack's leftovers");
        assert!(!tracked_and_modified(&cwd, Path::new("untracked.txt")));
        assert!(move_one(&cwd, &scratch, Path::new("untracked.txt")).is_ok());
    }

    /// A new empty directory is moved as a directory, not refused for being un-linkable.
    #[test]
    fn a_directory_moves_as_a_directory() {
        let (cwd, scratch) = tree("dir");
        std::fs::create_dir_all(cwd.join("empty-dir")).expect("the directory");
        assert_eq!(
            move_one(&cwd, &scratch, Path::new("empty-dir")),
            Ok(scratch.join("empty-dir"))
        );
        assert!(scratch.join("empty-dir").is_dir());
        assert!(!cwd.join("empty-dir").exists());
    }

    /// A source that is gone is left alone without an error and without a move.
    #[test]
    fn a_missing_source_is_a_skip_not_a_failure() {
        let (cwd, scratch) = tree("missing");
        assert_eq!(
            move_one(&cwd, &scratch, Path::new("never-existed.txt")),
            Err(SkipReason::SourceMissing)
        );
    }

    // ---- batching and the session bound ----

    /// One round-trip per `MAX_PATHS_PER_CALL`, never one per path.
    #[test]
    fn candidates_are_batched_rather_than_asked_one_at_a_time() {
        let paths: Vec<PathBuf> = (0..MAX_PATHS_PER_CALL * 2 + 1)
            .map(|i| PathBuf::from(format!("f{i}.txt")))
            .collect();
        let sizes: Vec<usize> = batches(&paths).map(<[PathBuf]>::len).collect();
        assert_eq!(sizes, vec![MAX_PATHS_PER_CALL, MAX_PATHS_PER_CALL, 1]);
        assert_eq!(batches(&[]).count(), 0, "a quiet turn makes no call");
    }

    /// The session bound: only the first `MAX_CANDIDATES` are judged, the rest stay and are counted.
    #[test]
    fn candidates_beyond_the_session_bound_are_not_judged() {
        let (cwd, scratch) = tree("bound");
        let paths: Vec<PathBuf> = (0..MAX_CANDIDATES + 5)
            .map(|i| {
                let rel = format!("t{i}.log");
                put(&cwd, &rel, "x");
                PathBuf::from(rel)
            })
            .collect();
        let judge = FakeJudge::new(&[]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "",
            &cwd,
            Some(&scratch),
            &paths,
            1000,
        );
        assert_eq!(report.unjudged, 5);
        assert_eq!(report.judged, MAX_CANDIDATES);
        assert_eq!(
            report.calls,
            MAX_CANDIDATES.div_ceil(MAX_PATHS_PER_CALL),
            "the calls are bounded by the bound, not by the candidate count"
        );
        // Not one call answered, so every judged path is unsure and nothing moved.
        assert!(report.is_empty());
        for path in &paths {
            assert!(cwd.join(path).exists(), "no file may move on no answers");
        }
    }

    /// The report is the A/B harness's evidence, so its shape is asserted: counts always, a moved
    /// path per line, a skip with its reason.
    #[test]
    fn the_debug_line_names_every_decision() {
        let (cwd, scratch) = tree("debug");
        put(&cwd, "a.log", "a");
        put(&cwd, "b.md", "b");
        let judge = FakeJudge::new(&[("a.log", 0.02), ("b.md", 0.99)]);
        let report = run(
            CwdJudgeSetting::On,
            &judge,
            "",
            &cwd,
            Some(&scratch),
            &[PathBuf::from("a.log"), PathBuf::from("b.md")],
            1000,
        );
        let text = report.debug_text();
        assert!(text.starts_with("cwd judge: judged=2 unsure=0 unjudged=0 calls=1"));
        assert!(text.contains("moved: "));
        assert!(text.contains("a.log"));
        assert!(
            !text.contains("b.md"),
            "a deliverable is not reported as moved"
        );
    }
}
