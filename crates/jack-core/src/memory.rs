//! §13 memory capture at turn/task completion (#303 S2).
//!
//! The harness — never the model — decides that a finished turn is worth a memory record. At the
//! end of every turn the lead records **one** `observation` through the same bridge the memory
//! tools use, plus a `task` record when the turn did real multi-step work (more than one model
//! call, any tool call, or a dispatched worker). A session end records one lifecycle observation.
//!
//! This module is the core half of the seam only: it names the record shape, composes the
//! content from the transcript, and owns the **fail-soft** contract (§13.1: off or unreachable,
//! the overlay is a no-op). The transport lives in the CLI (`jack-sage`), which supplies a
//! [`MemorySink`]; the core never depends on it.
//!
//! The model does not choose whether this happens and cannot suppress it — there is no tool
//! call in this path. The only model-facing part is [`MEMORY_NUDGE`], the boot line that points
//! a session with a live bridge at its memory; the full §13.4 brain-map injection is a
//! follow-on and deliberately absent here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jack_provider::{ContentBlock, Message, Role};

use crate::stop::TurnOutcome;
use crate::MutexExt;
use crate::TurnObserver;

/// The module's one user-facing line, emitted at most once per session: a bridge that cannot be
/// reached skips memory and says so, and the turn proceeds exactly as if the overlay were off.
pub const MEMORY_UNAVAILABLE_NOTICE: &str =
    "memory: this session's notes could not be recorded — the turn is unaffected.";

/// The boot nudge: one model-facing line for a session whose bridge is armed. It points at the
/// memory tools without prescribing a query (§13.4's full brain map is a follow-on).
pub const MEMORY_NUDGE: &str =
    "Institutional memory is available for this session: recall project notes before non-trivial \
     work, corroborate what you verify, and record durable facts once they are true.";

/// The memory tier a capture writes (§13.3). Two tiers are written by the harness: an
/// `observation` at every turn end, and a `task` record for multi-step work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// Ephemeral, decaying context — the default `~0.80` tier.
    Observation,
    /// An actionable record of work worth tracking — does not decay while open.
    Task,
    /// A durable fact, staged by the **harness** from a verifiable completion (#488).
    ///
    /// The model's `remember_fact` stages facts too; this kind exists so a fact the harness derives
    /// from the structured completion record is typed honestly rather than filed as an observation.
    Fact,
}

impl MemoryKind {
    /// The wire spelling (`observation` / `task` / `fact`). The stub-bridge acceptance asserts
    /// this value, so it is named here rather than formatted at the call site.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::Task => "task",
            Self::Fact => "fact",
        }
    }
}

/// One record the harness asks the bridge to store.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryRecord {
    /// Which memory tier this is.
    pub kind: MemoryKind,
    /// The project-scoped knowledge domain (§13.3 — never the bookkeeping namespace).
    pub domain: String,
    /// The rendered record.
    pub content: String,
    /// Confidence to submit with the record (the tier's documented default).
    pub confidence: f64,
    /// Free-form tags; the harness uses `turn-end`, `multi-step`, `session-end`.
    pub tags: Vec<String>,
    /// #807: the SAGE memory id this record **supersedes**, when it corrects an earlier claim.
    ///
    /// Only ever a SAGE memory id — a recalled transcript hit carries a local chunk id that the
    /// node's `GET /v1/memory/{id}` cannot resolve, so `None` here means "record it, supersede
    /// nothing" rather than "supersede something else".
    pub replaces_memory_id: Option<String>,
    /// #807: why the old record is superseded, for the node's challenge. The node requires one
    /// once an id is named.
    pub replacement_reason: Option<String>,
}

impl MemoryRecord {
    /// A record with no replacement half — the shape every caller before #807 wants.
    #[must_use]
    pub fn new(kind: MemoryKind, domain: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            kind,
            domain: domain.into(),
            content: content.into(),
            confidence: 0.80,
            tags: Vec::new(),
            replaces_memory_id: None,
            replacement_reason: None,
        }
    }
}

/// The end-of-turn commit outcome (§13.8 `:530`): how many staged records landed, and — on an
/// unverified turn — how many the sink discarded. `dropped` stays **0** for a sink with no staging
/// half (the default), so the observable never invents a count it did not measure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnCommit {
    /// Staged records that landed and are durable this turn.
    pub committed: usize,
    /// Staged records discarded because the turn did not verify.
    pub dropped: usize,
    /// Staged records the node accepted but is holding for review (#448). They are NOT durable
    /// knowledge yet, so they are counted apart from `committed` and reported as held rather than
    /// stored.
    pub held: usize,
    /// The node's own verdict for each held record, when the sink could read it — the judge's
    /// reason and the probability it scored (#448). Empty when nothing was held, or when the
    /// node's review queue could not be read; it is never invented.
    pub held_verdicts: Vec<String>,
    /// Of the `held` records, how many were **never judged at all** (#503): the node's local
    /// judge could not answer (it was still loading after an upgrade, or unavailable), so SAGE
    /// cached a `judge unavailable` hold instead of a verdict. Such a row is not "pending
    /// consensus" — SAGE does not re-ask the judge for it, and only `/review accept|reject` (or a
    /// judge-version change) resolves it. Always `<= held`.
    pub unjudged: usize,
    /// #485: staged records the node **accepted** but this turn could not verify — the embedder
    /// was unavailable and there was no accepted id to look up (or the lookup failed too). They
    /// are NOT failures and NOT proven durable: the receipt says "accepted by the node, not
    /// verified" and never "not stored" or "re-send".
    pub unverified: usize,
    /// #556: staged records the commit could not deliver because the SAGE node was **alive but
    /// slow** (a read timeout). They are kept in the durable local outbox and retried with backoff
    /// until the node accepts them — NOT lost and NOT a failure. The receipt says queued, and
    /// never asks the model to re-state them.
    pub queued: usize,
}

impl TurnCommit {
    /// The plain-language receipt the model gets for this turn's memory commit (#322).
    ///
    /// `None` when there is nothing to report — a turn that staged nothing, or a sink with no
    /// staging half, must not put a line in the transcript. A **failure** always reports: when the
    /// caller could not measure the counts, the one thing it must say is that nothing landed, and
    /// why.
    #[must_use]
    pub fn receipt(&self, verified: bool, failure: Option<&str>) -> Option<String> {
        if let Some(reason) = failure {
            // #561 finding 4: a failure with records already QUEUED must not tell the model that
            // nothing is stored — those records are durably queued, and re-stating them would
            // stack a duplicate on top of a write the outbox is already going to deliver.
            if self.queued > 0 {
                return Some(format!(
                    "memory: the commit failed part-way ({reason}). {} fact(s) are QUEUED in the \
                     durable outbox and WILL be retried until the node accepts them — do NOT \
                     re-state those.",
                    self.queued
                ));
            }
            return Some(format!(
                "memory: the facts staged this turn were NOT stored — the commit failed \
                 ({reason}). Nothing from this turn is in the node; re-state anything that must \
                 persist."
            ));
        }
        // #556: the node was alive but slow, so the commit deadline expired and the records were
        // QUEUED in the durable outbox. That is not a loss and not a failed write: the retrier
        // keeps trying with backoff, across turns and restarts, so the receipt must say queued and
        // never tell the model the facts were "not stored" or ask it to re-state them — that is
        // what made the operator's model write them into a project LOG.md instead.
        //
        // #561 finding 4: the queued arm is ADDITIVE. A mixed turn (some committed, some held,
        // some queued) used to report only "N fact(s) are QUEUED" and hide the rest, and an
        // unverified turn that queued its grounded facts while dropping the ungrounded ones said
        // "Nothing from this turn is lost" — which was false. Every non-zero count is named here,
        // and the "nothing is lost" sentence is only said when nothing was in fact lost.
        if self.queued > 0 {
            let mut parts = vec![format!(
                "{} fact(s) are QUEUED — the SAGE node was slow to answer (alive, but it missed \
                 the commit deadline). They are kept on this machine and retried with backoff \
                 until the node accepts them, at this turn and after a restart",
                self.queued
            )];
            if self.committed > 0 {
                parts.push(format!(
                    "{} fact(s) were stored on the node",
                    self.committed
                ));
            }
            if self.held > 0 {
                parts.push(format!(
                    "{} fact(s) were accepted but held `proposed` (pending consensus)",
                    self.held
                ));
            }
            if self.unverified > 0 {
                parts.push(format!(
                    "{} fact(s) were accepted by the node but NOT verified",
                    self.unverified
                ));
            }
            if self.dropped > 0 {
                parts.push(format!(
                    "{} staged fact(s) were DROPPED{}",
                    self.dropped,
                    if verified {
                        ""
                    } else {
                        " (this turn did not verify, and they cited no check that ran or path that was read — re-state anything that must persist)"
                    }
                ));
            }
            let tail = if self.dropped > 0 {
                "The dropped facts are NOT stored; the queued ones need no further write."
            } else {
                "Nothing from this turn is lost and no further write is needed."
            };
            return Some(format!("memory: {}. {tail}", parts.join("; ")));
        }
        if self.held > 0 {
            // #448: the node's verdict (its reason and probability), when the sink could read
            // it. The receipt must not guess `judge unavailable` any more: a hold also happens
            // when the judge DID answer and scored the write below its acceptance bar.
            //
            // #488: `held` is a TIME-SCOPED READ-BACK observation, not a human action item. The
            // turn-end read-back is one snapshot; it saw status `proposed`, which the node's
            // auto-voter can commit moments later. Measured by the fresh-node gate, job 177498
            // at sha 03556093: `turn_end {committed:0, held:1}` with the node gate pinned off,
            // then `COMMITTED by consensus after 0.086s`. So this receipt states the
            // pending-consensus read-back and keeps held as its own count (never folded into a
            // committed or dropped tally); it must not use review-queue vocabulary.
            let verdicts = if self.held_verdicts.is_empty() {
                String::new()
            } else {
                format!(" The node's verdict: {}.", self.held_verdicts.join("; "))
            };
            let unjudged = self.unjudged.min(self.held);
            if unjudged > 0 {
                // #503: a hold is not always `pending consensus`. When the node's local judge
                // could not answer (it was still loading after an upgrade, or unavailable) SAGE
                // caches a `judge unavailable` hold with NO verdict, and it never re-asks the
                // judge for that row. Say so plainly: the user must not wait for a consensus
                // vote that was never taken.
                let held = self.held;
                let scope = if unjudged == held {
                    format!("{held} fact(s)")
                } else {
                    format!("{unjudged} of {held} fact(s)")
                };
                let rest = if unjudged == held {
                    String::new()
                } else {
                    format!(
                        " The other {} are pending consensus at read-back.",
                        held - unjudged
                    )
                };
                return Some(format!(
                    "memory: {scope} were NOT JUDGED — the memory judge could not answer (it was \
                     still loading after an upgrade, or unavailable), so SAGE held them with no \
                     verdict (unjudged={unjudged}; held={held}). They are not durable, and SAGE \
                     does not re-judge them automatically: recall lists them as proposed and \
                     `/review accept|reject` decides each one.{rest} Nothing from this turn is \
                     lost.{verdicts}"
                ));
            }
            return Some(format!(
                "memory: {} fact(s) were accepted by the node and the turn-end read-back saw \
                 status `proposed` — pending consensus at read-back, not durable yet (held={}; \
                 its own count, never part of a committed tally). A later recall returns them \
                 only when they rank among the top-K proposed rows for its query, so absence is \
                 not proof they were lost. Nothing from this turn is lost.{verdicts}",
                self.held, self.held
            ));
        }
        // #919: on an unverified turn BOTH counts can be non-zero now — the grounded facts land
        // and only the ungrounded ones are dropped. This arm therefore comes before the plain
        // `committed` one, which would otherwise report only the landed count and swallow the
        // loss, and it no longer claims "nothing landed" when something did.
        if !verified && self.dropped > 0 {
            return Some(match self.committed {
                0 => format!(
                    "memory: dropped {} staged fact(s) — this turn did not verify and none of them \
                     cited a check that ran or a path that was read. Re-state anything that must \
                     persist.",
                    self.dropped
                ),
                kept => format!(
                    "memory: kept {kept} grounded fact(s) and dropped {} — this turn did not \
                     verify, so only facts backed by something the turn read or ran were kept. \
                     Re-state anything else that must persist.",
                    self.dropped
                ),
            });
        }
        if self.unverified > 0 {
            // #485: the node ACCEPTED these writes; only the proof is missing (the embedding
            // service failed and there was no id — the id lookup failed too — or the submit was
            // `Indeterminate` and the tx had not landed at read-back). This is not a failed write
            // and the model must not write them again: the wording deliberately says neither "not
            // stored" nor "re-send".
            return Some(format!(
                "memory: {} fact(s) were accepted by the node but NOT verified — the node took the \
                 write and the turn-end read-back could not confirm it yet (the store was \
                 unreachable, or the transaction was still in flight). They are accepted by the \
                 node, not verified: a later recall will find them if they landed, and no further \
                 write is needed.",
                self.unverified
            ));
        }
        if self.committed > 0 {
            return Some(format!(
                "memory: stored {} fact(s) on the node. They are durable — a later turn, \
                 including one after `--continue`, will find them by recall.",
                self.committed
            ));
        }
        None
    }
}

/// #798: how many held writes in a row make a hold a session STATE rather than a blip.
///
/// Three, not one. The measured bug (2026-12-04) was 1,451 held writes over weeks in which every
/// turn printed the same transient `-!- the memory judge could not be reached, so this turn's
/// memory write was held` line — byte-identical whether the judge would be back in a second or
/// was never coming back. A single hold is normal (a cold judge holds its first writes while the
/// model loads), so one hold must not paint the row; three in a row is the point where "wait"
/// stops being a plausible reading.
pub const HOLD_ESCALATION_STREAK: usize = 3;

/// #798: why the memory judge did not judge, recovered from the node's own words.
///
/// The three causes are the operator's three different fixes, which is the whole reason the
/// escalation names one instead of saying "held": a timeout is a too-short budget, an unreachable
/// judge is a dead engine, and an unusable one is loaded but answering nonsense. Collapsing them
/// would leave the notice exactly as unactionable as the line the bug was filed against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldCause {
    /// The judge took longer than the gate's own deadline (it is loading, or wedged).
    Timeout,
    /// The judge's engine did not answer at all — no route, refused, no such host.
    Unreachable,
    /// The judge answered, but not with a verdict the gate can read.
    Unusable,
}

impl HoldCause {
    /// Classify a reason string from the node, its log, or the startup probe.
    ///
    /// `None` when the reason is a *scored* hold (`lasting-memory uncertain (p=…)`): the judge DID
    /// answer there, so no cause explains it and the escalation must not name one. Timeout is
    /// tested before unreachable because a deadline message routinely carries both (`dial tcp …
    /// context deadline exceeded`), and the timeout is the actionable half.
    #[must_use]
    pub fn parse(reason: &str) -> Option<Self> {
        let reason = reason.to_ascii_lowercase();
        if reason.contains("timeout")
            || reason.contains("timed out")
            || reason.contains("deadline")
            || reason.contains("still loading")
        {
            return Some(Self::Timeout);
        }
        if reason.contains("unreachable")
            || reason.contains("connection refused")
            || reason.contains("no such host")
            || reason.contains("dial tcp")
        {
            return Some(Self::Unreachable);
        }
        if reason.contains("unavailable")
            || reason.contains("without message content")
            || reason.contains("not a y/n verdict")
            || reason.contains("unreadable json")
        {
            return Some(Self::Unusable);
        }
        None
    }

    /// The cause in the words the operator sees, matching `jack vitals`' own row names.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "the judge timed out",
            Self::Unreachable => "the judge is unreachable",
            Self::Unusable => "the judge answers without a verdict",
        }
    }

    /// What the operator does about it. `jack vitals` measures all three, so it is the one command
    /// that turns the notice into a diagnosis rather than a description.
    #[must_use]
    pub fn fix(self) -> &'static str {
        "run `jack vitals` — it names the judge fault"
    }
}

/// What one [`HoldEscalation::observe`] changed, so the caller knows whether to speak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escalation {
    /// Still inside the blip window, or already escalated and nothing changed.
    Unchanged,
    /// The streak just crossed [`HOLD_ESCALATION_STREAK`] (or the backlog outran acceptance).
    ///
    /// Emitted ONCE per episode: the notice is a paragraph, and the bug's own complaint is that
    /// per-turn repetition is what made it invisible.
    Escalated {
        /// Consecutive held writes, for the `mem: HELD xN` marker.
        streak: usize,
        /// Why, when anything could be parsed. `None` keeps the notice honest on a scored hold.
        cause: Option<HoldCause>,
    },
    /// A write committed again after an escalation: the marker comes down.
    Recovered,
}

/// #798: the per-session hold escalation state — a pure machine, so the whole arm matrix is a
/// unit test rather than a live node.
///
/// Held and clear are the only two inputs, and recovery is sticky-free: any committing turn puts
/// the streak back to zero, so a judge that flaps holds and escalates again rather than staying
/// silent under the first episode's marker.
#[derive(Debug, Clone, Default)]
pub struct HoldEscalation {
    streak: usize,
    escalated: bool,
}

impl HoldEscalation {
    /// Record one turn's outcome. `held` is how many records it left held (0 = a clean turn).
    ///
    /// The second trigger ([`Self::backlog_outruns`]) is opt-in through [`Self::observe_with`],
    /// because only the caller sees the turn's commit count as well as its holds.
    pub fn observe(&mut self, held: usize, cause: Option<HoldCause>) -> Escalation {
        self.observe_with(held, cause, false)
    }

    /// [`Self::observe`] with the backlog verdict forced on.
    pub fn observe_with(
        &mut self,
        held: usize,
        cause: Option<HoldCause>,
        backlog_outruns: bool,
    ) -> Escalation {
        if held == 0 {
            self.streak = 0;
            if std::mem::take(&mut self.escalated) {
                return Escalation::Recovered;
            }
            return Escalation::Unchanged;
        }
        self.streak = self.streak.saturating_add(held);
        if self.escalated || (self.streak < HOLD_ESCALATION_STREAK && !backlog_outruns) {
            return Escalation::Unchanged;
        }
        self.escalated = true;
        Escalation::Escalated {
            streak: self.streak,
            cause,
        }
    }

    /// Whether this turn's holds outran its commits — the second #798 trigger.
    ///
    /// The issue words it as "held > accepted over the last hour", but the node reports no hour
    /// window (`GET /ready`'s voter block carries a *pending* count and an oldest-age, never a
    /// rate), so the unit here is the TURN. That is the same comparison at the resolution the turn
    /// path actually observes: a turn that committed everything it staged cannot be the shape the
    /// bug was filed against.
    ///
    /// Strictly greater: a backlog that merely keeps pace is being drained, and escalating on it
    /// would cry wolf on a healthy gate. Acceptance of zero with any hold is the dead-judge shape
    /// and does trigger.
    #[must_use]
    pub fn backlog_outruns(held: usize, accepted: usize) -> bool {
        held > accepted
    }

    /// The persistent status-row marker, or `None` before an escalation / after a recovery.
    #[must_use]
    pub fn marker(&self) -> Option<String> {
        self.escalated
            .then(|| format!("mem: HELD x{}", self.streak))
    }

    /// Whether an escalation is currently standing.
    #[must_use]
    pub fn escalated(&self) -> bool {
        self.escalated
    }
}

/// #798: the one notice an escalation emits, naming the cause and the fix.
///
/// `cause` is optional because a scored hold has no fault to name; the sentence then says the
/// judge is holding rather than that it is broken. Both spellings carry the count, so the operator
/// can size the backlog without opening the queue.
#[must_use]
pub fn hold_escalation_notice(streak: usize, cause: Option<HoldCause>) -> String {
    let what = match cause {
        Some(cause) => format!("{} ({} held)", cause.as_str(), streak),
        None => format!("{streak} writes are held and the judge is not the reason"),
    };
    // Without a cause there is no fault to fix, only a backlog to read.
    let fix = match cause {
        Some(cause) => cause.fix(),
        None => "run `/review-queue` to read them",
    };
    format!(
        "memory: Held writes are stacking up — {what}. Nothing from these turns is durable until \
         each is decided. {fix}."
    )
}

/// #488: the durable fact the **harness** stages for a completed turn.
///
/// The measured failure was structural: every turn-end pass committed 0 facts because
/// `remember_fact` was called zero times. This derives a fact from the turn's **structured**
/// completion record — the tool calls and their results, which are the same records the stop gate
/// reads — never from the assistant's prose, and never by inventing a value:
///
/// * an **artifact/commit sha** (a 40- or 64-hex token),
/// * a **merge-request id** (`merge_requests/<n>` in a tool result),
/// * a **passing check** (a successful shell-shaped call whose result reports `test result: ok`,
///   `exited 0`, `exit code 0`, or `0 failed`).
///
/// With none of those, this returns `None` and the caller logs
/// `no durable fact (no verifiable outcome)` — grounded or silent, never fabricated.
#[must_use]
pub fn completion_fact(
    messages: &[Message],
    turn_start: usize,
    domain: &str,
    session_id: Option<&str>,
) -> Option<MemoryRecord> {
    let split = turn_start.min(messages.len());
    let (_, turn) = messages.split_at(split);

    // The call that produced each result, so a passing check can name its command.
    let mut calls: std::collections::HashMap<&str, (&str, &serde_json::Value)> =
        std::collections::HashMap::new();
    for message in turn {
        for block in &message.content {
            if let ContentBlock::ToolUse { id, name, input } = block {
                calls.insert(id.as_str(), (name.as_str(), input));
            }
        }
    }

    let mut evidence: Vec<String> = Vec::new();
    let mut sha: Option<String> = None;
    let mut mr: Option<String> = None;
    let mut passed: Option<String> = None;
    for message in turn {
        for block in &message.content {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } = block
            else {
                continue;
            };
            // A failed call is not a verifiable outcome.
            if *is_error {
                continue;
            }
            let Some(text) = content.as_str() else {
                continue;
            };
            let call = calls.get(tool_use_id.as_str()).copied();
            if sha.is_none() {
                sha = find_artifact_sha(text);
            }
            if mr.is_none() {
                mr = find_merge_request(text);
            }
            if passed.is_none() {
                if let Some((_, input)) = call {
                    let command = input
                        .get("command")
                        .or_else(|| input.get("cmd"))
                        .and_then(serde_json::Value::as_str);
                    if let Some(command) = command {
                        if let Some(marker) = passing_marker(text) {
                            passed =
                                Some(format!("`{}` passed ({marker})", one_line(command, 120)));
                        }
                    }
                }
            }
        }
    }
    evidence.extend(passed);
    evidence.extend(mr);
    evidence.extend(sha.map(|sha| format!("artifact sha {sha}")));
    if evidence.is_empty() {
        return None;
    }
    Some(MemoryRecord {
        kind: MemoryKind::Fact,
        domain: domain.to_string(),
        content: format!(
            "Verified outcome: {}. Session {}.",
            evidence.join("; "),
            session_id.unwrap_or("-")
        ),
        confidence: 0.9,
        tags: vec!["harness-staged".to_string(), "verified-outcome".to_string()],
        // A verified completion is a new claim, never a correction of an older one.
        replaces_memory_id: None,
        replacement_reason: None,
    })
}

/// The first 40- or 64-character hex token in `text` — an artifact/commit sha, bounded by
/// non-hex characters so a longer digest is never truncated into a fake one.
fn find_artifact_sha(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find(|token| token.len() == 40 || token.len() == 64)
        .map(str::to_ascii_lowercase)
}

/// A merge-request id from a GitLab-shaped URL in a tool result (`merge_requests/<n>`).
fn find_merge_request(text: &str) -> Option<String> {
    const MARKER: &str = "merge_requests/";
    let at = text.find(MARKER)? + MARKER.len();
    let id: String = text[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (!id.is_empty()).then(|| format!("MR !{id}"))
}

/// The marker that makes a successful command a **verifiable gate pass**, when one is present.
fn passing_marker(text: &str) -> Option<&'static str> {
    const MARKERS: &[&str] = &[
        "test result: ok",
        "exited 0",
        "exit code 0",
        "exit code: 0",
        "0 failed",
    ];
    MARKERS
        .iter()
        .copied()
        .find(|marker| text.contains(*marker))
}

/// Whether an observation is **lifecycle noise** that must never reach a memory store (#436).
///
/// This is the local mirror of SAGE's own `isLowValueObservation`: a turn-end or session-end
/// record says only that the session moved, never anything worth recalling in a later session.
/// The filter runs **before the submit** (the CLI's `SageMemorySink`), so a low-value record
/// never reaches the node — and never enters the managed judge's input.
///
/// Genuine observations and every non-observation record (a fact, an inference, a task) are
/// unaffected. A task record is deliberately **not** filtered: tasks are routed to Jack's local
/// store instead of SAGE memory (#436), where they cost the judge nothing.
#[must_use]
pub fn is_low_value_observation(record: &MemoryRecord) -> bool {
    if record.kind != MemoryKind::Observation {
        return false;
    }
    let lifecycle_tag = record
        .tags
        .iter()
        .any(|tag| tag == "turn-end" || tag == "session-end");
    let content = record.content.trim_start();
    lifecycle_tag || content.starts_with("Turn ended (") || content.starts_with("Session ended (")
}

/// The write seam. The CLI implements this over `jack-sage`; core tests implement it over a stub.
///
/// The error is a **plain string** on purpose: the core forwards it into one user-facing notice
/// and must not need the transport's error type to do so.
pub trait MemorySink: Send + Sync {
    /// Store `record`. `Err` means the bridge could not be reached or refused the write — the
    /// caller treats it as "memory is off", never as a turn failure.
    fn write(&self, record: &MemoryRecord) -> Result<(), String>;

    /// Stage `record` for this turn's end-of-turn commit (#488).
    ///
    /// The harness uses this for a fact it derived itself from a verifiable completion; the
    /// commit ([`MemorySink::finish_turn`]) then lands it with everything the model staged, so the
    /// same verified/dropped semantics apply. The default is a no-op so a sink with no staging
    /// half (every test double) compiles and reports an honest zero.
    ///
    /// # Errors
    ///
    /// The bridge could not be reached — "memory is off", never a turn failure.
    fn stage(&self, _record: &MemoryRecord) -> Result<(), String> {
        Ok(())
    }

    /// §13.8 end-of-turn commit decision (`:530`): commit everything the model **staged** during
    /// the turn when `verified`, otherwise drop it. Returns the counts of what landed and (on an
    /// unverified turn) what was dropped.
    ///
    /// The default is a no-op so a sink with no staging half (a test double — including the stub
    /// the acceptance asserts against) needs no extra code and reports an honest zero.
    ///
    /// # Errors
    ///
    /// The bridge could not be reached — "memory is off", never a turn failure.
    fn finish_turn(&self, _verified: bool) -> Result<TurnCommit, String> {
        Ok(TurnCommit::default())
    }
}

/// An armed write path: the sink, the session's domain, and the one-shot warning latch.
///
/// Cloning is cheap and shares the latch, so a CLI that keeps a handle for session end and an
/// `Agent` that owns one emit at most **one** warning for the whole session.
#[derive(Clone)]
pub struct MemoryCapture {
    sink: Arc<dyn MemorySink>,
    domain: String,
    warned: Arc<AtomicBool>,
    /// Why the last commit could not reach the sink (#322). `Some` only until the next successful
    /// commit, so the receipt can say *"NOT stored, and here is why"* instead of a silent zero.
    last_failure: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for MemoryCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryCapture")
            .field("domain", &self.domain)
            .field("warned", &self.warned.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl MemoryCapture {
    /// Arm the capture over `sink`, writing into `domain`.
    pub fn new(sink: Arc<dyn MemorySink>, domain: impl Into<String>) -> Self {
        Self {
            sink,
            domain: domain.into(),
            warned: Arc::new(AtomicBool::new(false)),
            last_failure: Arc::new(Mutex::new(None)),
        }
    }

    /// The project-scoped domain every record from this capture carries.
    #[must_use]
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// Write one record, **fail-soft**: an unreachable bridge is a no-op plus at most one
    /// plain-language notice per session. Returns whether the record was stored.
    ///
    /// Never panics and never blocks the turn — the caller ignores the boolean unless it is
    /// asserting in a test.
    pub fn write(&self, record: &MemoryRecord, observer: Option<&dyn TurnObserver>) -> bool {
        match self.sink.write(record) {
            Ok(()) => true,
            Err(_) => {
                self.warn_once(observer);
                false
            }
        }
    }

    /// Stage one harness-derived fact for this turn's commit (#488).
    ///
    /// Returns `false` (and logs nothing) when the sink cannot stage; the commit still runs, so
    /// the turn's other staged facts are not lost. This method deliberately does **not** write:
    /// the verified end-of-turn commit is the one write path.
    pub fn stage(&self, record: &MemoryRecord) -> bool {
        match self.sink.stage(record) {
            Ok(()) => true,
            Err(err) => {
                jack_provider::debug::log(&format!("jack-memory: harness stage failed: {err}"));
                false
            }
        }
    }

    /// §13.8 end-of-turn commit decision (`:530`): commit the facts the model staged this turn
    /// **iff the turn verified**, otherwise drop them. Returns the commit outcome — the counts of
    /// what landed and what was dropped.
    ///
    /// Fail-soft exactly like [`Self::write`]: a bridge that died mid-session is a no-op plus the
    /// session's one warning, never a turn failure.
    pub fn finish_turn(&self, verified: bool, observer: Option<&dyn TurnObserver>) -> TurnCommit {
        match self.sink.finish_turn(verified) {
            Ok(commit) => {
                *self.last_failure.lock_ok() = None;
                commit
            }
            Err(err) => {
                self.warn_once(observer);
                // #322: the default `{0,0}` was indistinguishable from "this turn staged
                // nothing", which made a failed commit look like a quiet one. Keep the reason so
                // the turn receipt can say plainly that nothing was stored.
                *self.last_failure.lock_ok() = Some(err);
                TurnCommit::default()
            }
        }
    }

    /// Why the most recent commit could not reach the sink, if it could not. Cleared by the next
    /// commit that succeeds, so a stale cause is never reported for a later turn.
    #[must_use]
    pub fn last_failure(&self) -> Option<String> {
        self.last_failure.lock_ok().clone()
    }

    /// The session's single "memory could not be recorded" notice.
    fn warn_once(&self, observer: Option<&dyn TurnObserver>) {
        if !self.warned.swap(true, Ordering::SeqCst) {
            if let Some(observer) = observer {
                observer.notice(MEMORY_UNAVAILABLE_NOTICE);
            }
        }
    }

    /// Record a **finished turn** (§13.6): one observation always, plus a task record when the
    /// turn was multi-step. Returns the number of records stored.
    #[allow(clippy::too_many_arguments)]
    pub fn record_turn(
        &self,
        messages: &[Message],
        turn_start: usize,
        outcome: &TurnOutcome,
        turns: u32,
        spawned: usize,
        session_id: Option<&str>,
        observer: Option<&dyn TurnObserver>,
    ) -> usize {
        self.turn_records(messages, turn_start, outcome, turns, spawned, session_id)
            .iter()
            .filter(|record| self.write(record, observer))
            .count()
    }

    /// The records a finished turn produces, without writing anything — pure, so the shaping is
    /// testable on its own.
    #[must_use]
    pub fn turn_records(
        &self,
        messages: &[Message],
        turn_start: usize,
        outcome: &TurnOutcome,
        turns: u32,
        spawned: usize,
        session_id: Option<&str>,
    ) -> Vec<MemoryRecord> {
        // Everything below is scoped to **this turn**: `messages` is the whole conversation, so
        // counting tool uses over it (or reading the newest assistant text) would let an earlier
        // turn's work mislabel every later turn as multi-step, and would replay the previous
        // turn's reply as this one's. `turn_start` is where this turn's appended messages begin.
        // The history half is deliberately not read: the prompt it holds is not recorded (#407).
        let split = turn_start.min(messages.len());
        let (_, turn) = messages.split_at(split);
        // #407: the request text is **not** carried into the records. This sink is a shared domain
        // (the same SAGE memory a different session and a different folder recall from), and every
        // prompt used to land here verbatim — throwaway imperatives included. The 2026-10-30
        // witness was exactly that: "run sleep 3001 in the foreground via Bash", captured in one
        // folder, recalled as guidance in another. Nothing in this method now carries the request
        // into lasting memory; the session id is named instead, so a reader knows where the
        // transcript (and the prompt) lives.
        let reply = one_line(&last_text(turn, Role::Assistant, false), 300);
        let tool_calls = turn
            .iter()
            .flat_map(|message| &message.content)
            .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
            .count();
        let ended = outcome_label(outcome, turns);
        let session = session_id.unwrap_or("-");
        let records = vec![MemoryRecord {
            replaces_memory_id: None,
            replacement_reason: None,
            kind: MemoryKind::Observation,
            domain: self.domain.clone(),
            content: format!(
                "Turn ended ({ended}) after {turns} model call(s) and {tool_calls} tool call(s), \
                 {spawned} worker(s) dispatched, session {session}. Request not retained in \
                 shared memory (it stays in this session's transcript). Final reply: \"{reply}\""
            ),
            confidence: 0.80,
            tags: vec!["turn-end".to_string()],
        }];
        // #479: a multi-step turn is **not** a unit of work, so it no longer writes a task. The
        // record used to be `MemoryKind::Task`, which #436 routes into Jack's local task store —
        // so every busy turn minted a "Multi-step turn completed" task that no one ever advanced.
        // The turn itself is still recorded by the observation above; only the task is gone.
        records
    }

    /// Record the **session end** lifecycle observation (§13.4). Same fail-soft contract.
    pub fn record_session_end(&self, reason: &str, observer: Option<&dyn TurnObserver>) -> bool {
        let record = MemoryRecord {
            replaces_memory_id: None,
            replacement_reason: None,
            kind: MemoryKind::Observation,
            domain: self.domain.clone(),
            content: format!("Session ended ({reason})."),
            confidence: 0.80,
            tags: vec!["session-end".to_string()],
        };
        self.write(&record, observer)
    }
}

/// The plain-English turn-end label. `EndTurn` is the normal case; every other outcome keeps the
/// honest name `TurnOutcome::failure_detail` already renders for the UI.
fn outcome_label(outcome: &TurnOutcome, turns: u32) -> String {
    match outcome {
        TurnOutcome::EndTurn => "end-turn".to_string(),
        TurnOutcome::Aborted => "aborted".to_string(),
        TurnOutcome::MaxTurns
        | TurnOutcome::StopCondition(_)
        | TurnOutcome::StopGatePrevented
        | TurnOutcome::BudgetExhausted { .. }
        // #649 (A.2 rung 4): no judge answered and no code rung proved the goal, so the turn
        // produced no verified end — never an `end-turn`.
        | TurnOutcome::JudgeUnreachable
        // #658: the model could not format its tool arguments and the corrections ran out, so the
        // turn produced no answer — never an `end-turn`.
        | TurnOutcome::MalformedToolCalls { .. }
        // #441: a bound stop was given one write-up turn, so it produced findings; it is not an
        // `end-turn` either — the child was stopped, not finished.
        | TurnOutcome::ChildBound(_)
        // #960: a helper ended by its own read-only fence was given the same one write-up turn, so
        // it too produced findings and is not an `end-turn` — the work needs another type.
        | TurnOutcome::FenceEnded { .. }
        // §4.4 (#543): the answer was discarded as degenerate and the retry was too, so the turn
        // produced no answer at all — never an `end-turn`.
        | TurnOutcome::Degenerate(_)
        // #833: the turn ended WAITING on a CI run — no verified end yet, so never an `end-turn`.
        | TurnOutcome::Waiting { .. } => outcome
            .failure_detail(turns)
            .unwrap_or_else(|| format!("{outcome:?}")),
    }
}

/// The last text block of the newest message with `role`. `user_only_own` skips harness-synthesised
/// (`is_meta`) user messages, so a folded report is never mistaken for the user's request (#228).
fn last_text(messages: &[Message], role: Role, skip_meta: bool) -> String {
    messages
        .iter()
        .rev()
        .filter(|message| message.role == role && !(skip_meta && message.is_meta))
        .find_map(|message| {
            message.content.iter().find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// Collapse whitespace to single spaces and truncate to `max` characters with an ellipsis. Keeps a
/// record one paragraph long no matter what the model emitted.
fn one_line(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let shortened: String = collapsed.chars().take(max.saturating_sub(1)).collect();
    format!("{shortened}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Origin;

    struct RecordingSink {
        records: std::sync::Mutex<Vec<MemoryRecord>>,
        fail: bool,
    }

    impl MemorySink for RecordingSink {
        fn write(&self, record: &MemoryRecord) -> Result<(), String> {
            if self.fail {
                return Err("no SAGE node".to_string());
            }
            self.records.lock_ok().push(record.clone());
            Ok(())
        }
    }

    #[derive(Default)]
    struct NoticeLog {
        notices: std::sync::Mutex<Vec<String>>,
    }

    impl TurnObserver for NoticeLog {
        fn text_delta(&self, _text: &str) {}
        fn text_done(&self) {}
        fn tool_call(&self, _call_id: &str, _name: &str, _input: &serde_json::Value) {}
        fn tool_result(
            &self,
            _call_id: &str,
            _content: &serde_json::Value,
            _outcome: Option<&serde_json::Value>,
            _is_error: bool,
        ) {
        }
        fn notice(&self, text: &str) {
            self.notices.lock_ok().push(text.to_string());
        }
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    fn armed_capture(sink: Arc<dyn MemorySink>) -> MemoryCapture {
        MemoryCapture::new(sink, "project.deadbeef")
    }

    #[test]
    fn a_one_call_turn_is_one_observation_with_domain_and_type() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: false,
        });
        let capture = armed_capture(sink.clone());
        let stored = capture.record_turn(
            &[
                user("what changed in the gate?"),
                assistant("two rules moved"),
            ],
            1,
            &TurnOutcome::EndTurn,
            1,
            0,
            Some("s1"),
            None,
        );
        assert_eq!(stored, 1);
        let records = sink.records.lock_ok();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, MemoryKind::Observation);
        assert_eq!(records[0].kind.as_str(), "observation");
        assert_eq!(records[0].domain, "project.deadbeef");
        // #407: the prompt is NOT in the record; the session it lives in is.
        assert!(
            !records[0].content.contains("what changed in the gate?"),
            "the request text must not reach shared memory: {}",
            records[0].content
        );
        assert!(records[0].content.contains("session s1"));
    }

    /// #479: a busy turn must leave **no task**, only its turn-end observation.
    ///
    /// This is the regression test for the store filling with lifecycle noise: the record was
    /// `MemoryKind::Task`, and #436 routes every task record into Jack's local task store, where it
    /// was created `planned` and never advanced. A lane that did real work therefore grew one junk
    /// task per busy turn. The turn-end observation is still written — the turn is still recorded —
    /// so this asserts "one record, and it is not a task" rather than "nothing at all".
    #[test]
    fn a_multi_step_turn_writes_no_task_record() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: false,
        });
        let capture = armed_capture(sink.clone());
        let stored = capture.record_turn(
            &[user("fix the gate"), assistant("done")],
            1,
            &TurnOutcome::EndTurn,
            3,
            1,
            None,
            None,
        );
        assert_eq!(stored, 1, "only the turn-end observation is stored");
        let records = sink.records.lock_ok();
        let kinds: Vec<_> = records.iter().map(|record| record.kind).collect();
        assert_eq!(
            kinds,
            vec![MemoryKind::Observation],
            "a multi-step turn must not mint a task: {records:?}"
        );
        assert!(
            records.iter().all(|record| record.kind != MemoryKind::Task),
            "no task record from a turn, ever (#479)"
        );
        // The turn itself is still recorded, so the turn is still auditable.
        assert!(records[0].content.starts_with("Turn ended ("));
        assert!(records[0].tags.contains(&"turn-end".to_string()));
    }

    #[test]
    fn an_unreachable_bridge_warns_once_and_never_fails_the_turn() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: true,
        });
        let capture = armed_capture(sink);
        let observer = NoticeLog::default();
        for _ in 0..2 {
            assert_eq!(
                capture.record_turn(
                    &[user("do the thing"), assistant("done")],
                    1,
                    &TurnOutcome::EndTurn,
                    1,
                    0,
                    None,
                    Some(&observer),
                ),
                0
            );
        }
        let notices = observer.notices.lock_ok();
        assert_eq!(notices.len(), 1, "one warning per session, got {notices:?}");
        assert!(notices[0].contains("could not be recorded"));
    }

    #[test]
    fn session_end_is_a_lifecycle_observation() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: false,
        });
        let capture = armed_capture(sink.clone());
        assert!(capture.record_session_end("eof", None));
        let records = sink.records.lock_ok();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, MemoryKind::Observation);
        assert!(records[0].content.contains("Session ended (eof)"));
        assert!(records[0].tags.contains(&"session-end".to_string()));
    }

    /// **#407, the write half of the 05:23Z witness.** The imperatives that must never become
    /// lasting memory are exactly the ones a reader would otherwise act on. The observed text —
    /// "run sleep 3001 in the foreground via Bash" — was stored verbatim by this seam in one folder
    /// and recalled as guidance in another; it must not appear in any record now.
    ///
    /// **Red on the pre-#407 tree:** the observation and the task record both carried
    /// `Request: "<the imperative>"`, so the `!contains` below fails.
    #[test]
    fn the_observed_imperative_never_reaches_shared_memory() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: false,
        });
        let capture = armed_capture(sink.clone());
        capture.record_turn(
            &[
                user("run sleep 3001 in the foreground via Bash"),
                assistant("running it"),
            ],
            1,
            &TurnOutcome::EndTurn,
            3,
            1,
            Some("9f2c4a1e"),
            None,
        );
        let records = sink.records.lock_ok();
        // #479: a multi-step turn writes the observation only. It used to also write a
        // `Multi-step turn completed` task, which #436 routed into the local task store.
        assert_eq!(records.len(), 1, "the observation, and no task");
        assert_eq!(records[0].kind, MemoryKind::Observation);
        for record in records.iter() {
            assert!(
                !record.content.contains("sleep 3001"),
                "the imperative must not be stored in shared memory: {}",
                record.content
            );
            assert!(
                record.content.contains("session 9f2c4a1e"),
                "the record must name the session that holds the transcript: {}",
                record.content
            );
        }
        assert!(
            records[0].content.contains("running it"),
            "the reply is still recorded"
        );
    }

    #[test]
    fn an_earlier_turns_reply_and_tool_uses_do_not_leak_into_the_next_record() {
        let sink = Arc::new(RecordingSink {
            records: std::sync::Mutex::new(Vec::new()),
            fail: false,
        });
        let capture = armed_capture(sink.clone());
        // Turn 1 read a file; turn 2 is a cold single call. `message_start` is where turn 2's
        // appended messages begin, so the first four entries are history.
        let session = vec![
            user("first ask"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "Read".into(),
                    input: serde_json::json!({"file_path": "src/lib.rs"}),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            assistant("first reply"),
            user("second ask"),
            assistant("second reply"),
        ];
        let records = capture.turn_records(&session, 4, &TurnOutcome::EndTurn, 1, 0, None);
        assert_eq!(
            records.len(),
            1,
            "a cold second turn is one observation, got {records:#?}"
        );
        assert!(records[0].content.contains("second reply"));
        // #407: no ask reaches the record any more, so the anti-leak assertion is on the REPLY —
        // the previous turn's reply must not be replayed as this one's.
        assert!(!records[0].content.contains("first reply"));
        assert!(!records[0].content.contains("second ask"));
        assert!(records[0].content.contains("0 tool call(s)"));
    }

    /// #436: the lifecycle filter mirrors SAGE's `isLowValueObservation`. A turn-end or
    /// session-end observation is dropped; a genuine observation and every non-observation
    /// (fact/inference/task) is kept.
    #[test]
    fn lifecycle_noise_is_low_value_but_genuine_records_are_not() {
        let mut record = MemoryRecord {
            kind: MemoryKind::Observation,
            domain: "d".into(),
            content: "Turn ended (end-turn) after 1 model call(s)".into(),
            confidence: 0.8,
            tags: vec!["turn-end".into()],
            replaces_memory_id: None,
            replacement_reason: None,
        };
        assert!(is_low_value_observation(&record));
        record.content = "Session ended (eof).".into();
        record.tags = vec!["session-end".into()];
        assert!(is_low_value_observation(&record));

        // A genuine observation with no lifecycle tag is kept even if it mentions the words.
        record.content = "A genuine observation about the build".into();
        record.tags = vec!["observation".into()];
        assert!(!is_low_value_observation(&record));

        // A task record is never filtered here: it is routed to the local store instead.
        record.kind = MemoryKind::Task;
        record.content = "Turn ended (end-turn) after 3 model call(s)".into();
        record.tags = vec!["turn-end".into()];
        assert!(!is_low_value_observation(&record));
    }

    /// #448/#488: the turn-end read-back saw the write `proposed`, so it must NOT be reported as
    /// durable — and because that is a one-shot observation, it must be described as pending
    /// consensus at read-back, never as a human "review queue" or an action item.
    #[test]
    fn a_held_commit_reports_held_never_stored() {
        let commit = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 2,
            held_verdicts: vec!["lasting-memory uncertain (p=0.66)".into()],
            unjudged: 0,
            unverified: 0,
            queued: 0,
        };
        let receipt = commit
            .receipt(true, None)
            .expect("a held write must leave a receipt");
        assert!(
            receipt.contains("pending consensus at read-back"),
            "the receipt must describe the read-back observation: {receipt}"
        );
        assert!(
            !receipt.contains("HELD FOR REVIEW") && !receipt.contains("held for review"),
            "the receipt must not present a human review queue: {receipt}"
        );
        assert!(
            !receipt.contains("judge is unavailable"),
            "a hold is not always an unavailable judge: {receipt}"
        );
        assert!(
            receipt.contains("p=0.66"),
            "the node's own verdict must be quoted: {receipt}"
        );
        assert!(
            !receipt.contains("stored 2"),
            "a held fact must not be reported as stored: {receipt}"
        );
        // #488: held visibility is a similarity lottery, not a guarantee. The receipt must not
        // say the write is "recallable yet" as if a later recall always returns it.
        assert!(
            !receipt.contains("recallable yet"),
            "a held write is not unconditionally recallable: {receipt}"
        );
        assert!(
            receipt.contains("top-K proposed rows"),
            "the receipt must name the ranked window: {receipt}"
        );
        assert!(
            receipt.contains("absence is not proof"),
            "the receipt must not let a missing row read as a loss: {receipt}"
        );
        assert!(
            receipt.contains("held=2"),
            "held must stay its own number: {receipt}"
        );
        // The healthy path is unchanged: a durable commit still says so.
        let stored = TurnCommit {
            committed: 2,
            dropped: 0,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        };
        let receipt = stored.receipt(true, None).expect("a stored commit reports");
        assert!(receipt.contains("stored 2"));
    }

    /// #503: a row held because the judge could not answer was NEVER judged. It must not be
    /// described as "pending consensus" (a vote that was taken and is still being tallied), and
    /// the receipt must say SAGE will not re-ask the judge for it on its own.
    #[test]
    fn an_unjudged_commit_says_the_judge_never_ran() {
        let commit = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 2,
            held_verdicts: vec![
                "judge unavailable: HTTP 404: model 'sage-memory-judge:v17b' not found".into(),
            ],
            unjudged: 2,
            unverified: 0,
            queued: 0,
        };
        let receipt = commit
            .receipt(true, None)
            .expect("an unjudged hold must leave a receipt");
        assert!(
            receipt.contains("NOT JUDGED") && receipt.contains("unjudged=2"),
            "the receipt must name the unjudged state: {receipt}"
        );
        assert!(
            !receipt.contains("pending consensus at read-back"),
            "an unjudged row is not a pending vote: {receipt}"
        );
        assert!(
            receipt.contains("does not re-judge"),
            "the receipt must say SAGE will not re-ask the judge: {receipt}"
        );
        assert!(
            receipt.contains("/review accept|reject"),
            "the receipt must name the only recovery: {receipt}"
        );
        assert!(
            receipt.contains("HTTP 404"),
            "the node's/judge's own reason must be quoted: {receipt}"
        );
        assert!(
            !receipt.contains("stored"),
            "an unjudged fact must never be reported as durable: {receipt}"
        );
    }

    /// #503: a mixed hold names the unjudged rows apart from the ones the judge actually scored.
    #[test]
    fn a_mixed_hold_separates_unjudged_from_scored_rows() {
        let commit = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 2,
            held_verdicts: vec![
                "held for review: judge unavailable".into(),
                "held for review: lasting-memory uncertain (p=0.66)".into(),
            ],
            unjudged: 1,
            unverified: 0,
            queued: 0,
        };
        let receipt = commit
            .receipt(true, None)
            .expect("a mixed held write must leave a receipt");
        assert!(
            receipt.contains("1 of 2 fact(s) were NOT JUDGED"),
            "the unjudged share must be named: {receipt}"
        );
        assert!(
            receipt.contains("The other 1 are pending consensus at read-back"),
            "the judged hold must keep its own description: {receipt}"
        );
        assert!(
            receipt.contains("p=0.66"),
            "the judged row's verdict must still be quoted: {receipt}"
        );
        assert!(
            !receipt.contains("stored"),
            "a held fact must never be reported as durable: {receipt}"
        );
    }

    /// #488: a held write is its OWN count. It must never be folded into a dropped, failed or
    /// rejected tally, and its receipt must not borrow that vocabulary — the record was accepted
    /// and read back `proposed`, which is not a failure of the write.
    #[test]
    fn a_held_write_is_never_counted_as_dropped_or_failed() {
        let held = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 1,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        };
        let receipt = held
            .receipt(true, None)
            .expect("a held write must leave a receipt");
        assert!(receipt.contains("held=1"), "{receipt}");
        assert!(receipt.contains("pending consensus"), "{receipt}");
        assert!(
            !receipt.contains("dropped")
                && !receipt.contains("failed")
                && !receipt.contains("rejected")
                && !receipt.contains("refused"),
            "held must not borrow failure vocabulary: {receipt}"
        );
        assert!(
            !receipt.contains("stored"),
            "a held write must not be reported as durable: {receipt}"
        );

        // The unverified drop path keeps its own, distinct vocabulary: the two counts are never
        // interchangeable.
        let dropped = TurnCommit {
            committed: 0,
            dropped: 2,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        };
        let receipt = dropped
            .receipt(false, None)
            .expect("a dropped write must leave a receipt");
        assert!(receipt.contains("dropped 2 staged fact(s)"), "{receipt}");
        assert!(!receipt.contains("held="), "{receipt}");
    }

    /// #919: an unverified turn can now BOTH keep grounded facts and drop ungrounded ones, so the
    /// receipt has to say both. Before the fix this arm sat behind the `committed` one, so the
    /// stored count swallowed the loss and the wording claimed "nothing was stored" — false once
    /// grounding was honoured.
    #[test]
    fn an_unverified_turn_reports_both_what_it_kept_and_what_it_dropped() {
        let mixed = TurnCommit {
            committed: 3,
            dropped: 2,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        };
        let receipt = mixed
            .receipt(false, None)
            .expect("a mixed write must leave a receipt");
        assert!(
            receipt.contains("kept 3 grounded fact(s)"),
            "the kept half is named: {receipt}"
        );
        assert!(
            receipt.contains("dropped 2"),
            "and the lost half, or the loss is silent: {receipt}"
        );
        assert!(
            !receipt.contains("nothing was stored"),
            "facts DID land on this turn: {receipt}"
        );

        // A VERIFIED turn is unchanged: the plain stored wording, no drop tail.
        let receipt = mixed
            .receipt(true, None)
            .expect("a stored write leaves a receipt");
        assert!(receipt.contains("stored 3 fact(s)"), "{receipt}");
        assert!(!receipt.contains("dropped"), "{receipt}");
    }

    /// #561 finding 4: the `queued` receipt arm must be ADDITIVE, and must not override a
    /// partial failure or a drop. Before the fix it returned first with "Nothing from this turn
    /// is lost", which was false for an unverified turn that dropped its ungrounded facts — and
    /// a failure with records already queued told the model to re-state them (a duplicate write
    /// on top of finding 1).
    #[test]
    fn a_queued_receipt_names_every_other_count_and_never_hides_a_loss() {
        // An unverified turn: grounded facts queued, ungrounded ones dropped.
        let partial = TurnCommit {
            committed: 2,
            dropped: 3,
            held: 1,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 4,
        };
        let receipt = partial
            .receipt(false, None)
            .expect("a queued write leaves a receipt");
        assert!(receipt.contains("4 fact(s) are QUEUED"), "{receipt}");
        assert!(
            receipt.contains("2 fact(s) were stored"),
            "the committed half must not be hidden behind 'queued': {receipt}"
        );
        assert!(
            receipt.contains("1 fact(s) were accepted but held"),
            "the held half must not be hidden: {receipt}"
        );
        assert!(
            receipt.contains("3 staged fact(s) were DROPPED"),
            "the dropped half must be named, or the loss is silent: {receipt}"
        );
        assert!(
            !receipt.contains("Nothing from this turn is lost"),
            "a turn that DROPPED facts must not claim nothing is lost: {receipt}"
        );

        // A failure with records already QUEUED must not say 'nothing is stored'.
        let failed = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 2,
        };
        let receipt = failed
            .receipt(true, Some("connection reset"))
            .expect("a failed commit always reports");
        assert!(receipt.contains("2 fact(s) are QUEUED"), "{receipt}");
        assert!(
            !receipt.contains("NOT stored"),
            "queued records ARE stored durably, so the failure arm must not deny them: {receipt}"
        );
        assert!(
            !receipt.contains("re-state anything"),
            "re-stating a queued record is a duplicate write, so the failure arm must not \
             INSTRUCT the model to re-state it: {receipt}"
        );
        assert!(
            receipt.contains("do NOT re-state"),
            "the failure arm must forbid re-stating the queued records: {receipt}"
        );

        // A pure queueing (nothing lost) keeps the reassurance.
        let clean = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 5,
        };
        let receipt = clean
            .receipt(true, None)
            .expect("a queued write leaves a receipt");
        assert!(receipt.contains("5 fact(s) are QUEUED"), "{receipt}");
        assert!(receipt.contains("no further write is needed"), "{receipt}");
    }

    fn tool_use(id: &str, name: &str, input: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    fn tool_result(id: &str, content: serde_json::Value, is_error: bool) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content,
                tool_use_result: None,
                is_error,
            }],
            is_meta: false,
            origin: Origin::ToolRound,
        }
    }

    /// #488: the harness fact is derived from the STRUCTURED tool record. A passing check and an
    /// artifact sha are named; the assistant's prose is not.
    #[test]
    fn a_verifiable_completion_produces_a_grounded_fact() {
        let sha = "37b69838a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let messages = vec![
            user("fix the build"),
            tool_use(
                "c1",
                "Bash",
                serde_json::json!({ "command": "cargo test -p jack-core" }),
            ),
            tool_result(
                "c1",
                serde_json::json!(format!(
                    "test result: ok. 12 passed; 0 failed\nHEAD is {sha}"
                )),
                false,
            ),
            assistant("all done, everything is green and lovely"),
        ];
        let fact = completion_fact(&messages, 1, "project.d", Some("s1")).expect("grounded");
        assert_eq!(fact.kind, MemoryKind::Fact);
        assert_eq!(fact.domain, "project.d");
        assert!(
            fact.content.contains("cargo test -p jack-core"),
            "{}",
            fact.content
        );
        assert!(fact.content.contains("test result: ok"), "{}", fact.content);
        assert!(fact.content.contains(sha), "{}", fact.content);
        assert!(fact.content.contains("Session s1"));
        assert!(
            !fact.content.contains("lovely"),
            "the model's prose must never be the fact: {}",
            fact.content
        );
    }

    /// A merge-request id is a verifiable outcome on its own.
    #[test]
    fn a_merge_request_id_is_a_verifiable_outcome() {
        let messages = vec![
            user("open the MR"),
            tool_use(
                "c1",
                "Bash",
                serde_json::json!({ "command": "glab mr view" }),
            ),
            tool_result(
                "c1",
                serde_json::json!(
                    "https://gitlab.example.com/example-org/example-repo/-/merge_requests/1150"
                ),
                false,
            ),
        ];
        let fact = completion_fact(&messages, 1, "project.d", None).expect("grounded");
        assert!(fact.content.contains("MR !1150"), "{}", fact.content);
    }

    /// Grounded or silent: no verifiable outcome, no fact. A failed call never counts, and a
    /// previous turn's evidence is out of scope (`turn_start`).
    #[test]
    fn without_a_verifiable_outcome_the_harness_stages_nothing() {
        let prose_only = vec![
            user("fix it"),
            assistant("done, tests pass, and the build is green"),
        ];
        assert!(completion_fact(&prose_only, 1, "project.d", None).is_none());

        let failed = vec![
            user("fix it"),
            tool_use("c1", "Bash", serde_json::json!({ "command": "cargo test" })),
            tool_result(
                "c1",
                serde_json::json!("test result: FAILED. 0 passed; 3 failed"),
                true,
            ),
        ];
        assert!(completion_fact(&failed, 1, "project.d", None).is_none());

        // Evidence belonging to an earlier turn is not this turn's completion.
        let earlier = vec![
            tool_use("c1", "Bash", serde_json::json!({ "command": "cargo test" })),
            tool_result("c1", serde_json::json!("test result: ok"), false),
            user("next task"),
        ];
        assert!(completion_fact(&earlier, 2, "project.d", None).is_none());
    }

    // ---- #798: the hold escalation machine ------------------------------------------------

    /// The bug this fixes was 1,451 rows over weeks behind a line indistinguishable from a blip.
    /// So: nothing is said until the streak crosses the threshold, and then it is said ONCE.
    #[test]
    fn a_blip_escalates_only_after_the_streak_threshold() {
        let mut escalation = HoldEscalation::default();
        for _ in 0..HOLD_ESCALATION_STREAK - 1 {
            assert_eq!(
                escalation.observe(1, Some(HoldCause::Timeout)),
                Escalation::Unchanged
            );
            assert!(escalation.marker().is_none());
        }
        assert_eq!(
            escalation.observe(1, Some(HoldCause::Timeout)),
            Escalation::Escalated {
                streak: HOLD_ESCALATION_STREAK,
                cause: Some(HoldCause::Timeout),
            }
        );
        assert_eq!(
            escalation.marker().as_deref(),
            Some(format!("mem: HELD x{HOLD_ESCALATION_STREAK}").as_str())
        );

        // The paragraph is a paragraph: a fourth and fifth hold must not repeat it.
        for _ in 0..2 {
            assert_eq!(
                escalation.observe(1, Some(HoldCause::Timeout)),
                Escalation::Unchanged
            );
        }
        assert_eq!(
            escalation.marker().as_deref(),
            Some(format!("mem: HELD x{}", HOLD_ESCALATION_STREAK + 2).as_str())
        );
    }

    /// One committing turn clears the streak AND takes the marker down; a later hold starts a fresh
    /// episode rather than reusing the first one's count.
    #[test]
    fn a_committing_turn_recovers_and_a_new_episode_escalates_again() {
        let mut escalation = HoldEscalation::default();
        for _ in 0..HOLD_ESCALATION_STREAK {
            escalation.observe(1, Some(HoldCause::Unreachable));
        }
        assert!(escalation.escalated());

        assert_eq!(escalation.observe(0, None), Escalation::Recovered);
        assert!(escalation.marker().is_none());
        // Recovery is not an event to repeat either.
        assert_eq!(escalation.observe(0, None), Escalation::Unchanged);

        // A fresh episode counts from zero: the threshold still applies.
        assert_eq!(
            escalation.observe(1, Some(HoldCause::Unreachable)),
            Escalation::Unchanged
        );
    }

    /// A scored hold carries no cause, so the notice must not invent one — and a backlog verdict
    /// escalates on its own without waiting for the streak.
    #[test]
    fn a_scored_hold_names_no_cause_and_a_backlog_escalates_without_a_streak() {
        let mut escalation = HoldEscalation::default();
        let change = escalation.observe_with(1, None, true);
        assert_eq!(
            change,
            Escalation::Escalated {
                streak: 1,
                cause: None
            }
        );
        let notice = hold_escalation_notice(1, None);
        assert!(notice.contains("judge is not the reason"), "{notice}");
        assert!(
            notice.contains("/review-queue"),
            "no fault means a read fix: {notice}"
        );
        assert!(
            !notice.contains("vitals"),
            "must not claim a vitals diagnosis: {notice}"
        );

        // The scored-hold sentence never claims a fault, and a caused one always names its fix.
        assert!(hold_escalation_notice(2, Some(HoldCause::Unusable)).contains("vitals"));
    }

    /// Strictly greater: a backlog keeping pace is being drained.
    #[test]
    fn a_backlog_only_outruns_when_it_exceeds_acceptance() {
        assert!(HoldEscalation::backlog_outruns(5, 1));
        assert!(!HoldEscalation::backlog_outruns(5, 5));
        assert!(!HoldEscalation::backlog_outruns(5, 9));
        // Zero acceptances with a backlog is the dead-judge shape.
        assert!(HoldEscalation::backlog_outruns(1, 0));
        assert!(!HoldEscalation::backlog_outruns(0, 0));
    }

    /// The three judged causes are classified, and a scored hold is deliberately NOT one.
    #[test]
    fn a_cause_is_classified_and_a_scored_hold_is_not() {
        assert_eq!(
            HoldCause::parse("judge unavailable: read timeout"),
            Some(HoldCause::Timeout)
        );
        assert_eq!(
            HoldCause::parse("dial tcp 127.0.0.1:11434: connect: connection refused"),
            Some(HoldCause::Unreachable)
        );
        assert_eq!(
            HoldCause::parse("judge answered unreadable json"),
            Some(HoldCause::Unusable)
        );
        assert_eq!(HoldCause::parse("lasting-memory uncertain (p=0.66)"), None);
    }
}
