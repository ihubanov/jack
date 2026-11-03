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

use std::collections::HashSet;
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
}

impl MemoryKind {
    /// The wire spelling (`observation` / `task`). The stub-bridge acceptance asserts this value,
    /// so it is named here rather than formatted at the call site.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::Task => "task",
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
            return Some(format!(
                "memory: the facts staged this turn were NOT stored — the commit failed \
                 ({reason}). Nothing from this turn is in the node; re-state anything that must \
                 persist."
            ));
        }
        if self.held > 0 {
            // #448: the node's verdict (its reason and probability), when the sink could read
            // it. The receipt must not guess `judge unavailable` any more: a hold also happens
            // when the judge DID answer and scored the write below its acceptance bar.
            let verdicts = if self.held_verdicts.is_empty() {
                String::new()
            } else {
                format!(" The node's verdict: {}.", self.held_verdicts.join("; "))
            };
            return Some(format!(
                "memory: {} fact(s) were accepted but are HELD FOR REVIEW — SAGE's memory judge \
                 did not accept them, so they are not durable or recallable yet. They are kept \
                 for the review surface; nothing from this turn is lost.{verdicts}",
                self.held
            ));
        }
        if self.committed > 0 {
            return Some(format!(
                "memory: stored {} fact(s) on the node. They are durable — a later turn, \
                 including one after `--continue`, will find them by recall.",
                self.committed
            ));
        }
        if !verified && self.dropped > 0 {
            return Some(format!(
                "memory: dropped {} staged fact(s) — this turn did not verify, so nothing was \
                 stored. Re-state anything that should persist.",
                self.dropped
            ));
        }
        None
    }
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
    /// Source ids already written to the task ledger (#303 M4). Shared across clones, so a capture
    /// handle kept for session end and the one on the `Agent` agree on what has been written.
    recorded_objectives: Arc<Mutex<HashSet<String>>>,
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
            recorded_objectives: Arc::new(Mutex::new(HashSet::new())),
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
        // folder, recalled as guidance in another. A prompt reaches lasting memory only through the
        // objective ledger (`record_objective`), which the pin judge gates; here the session id is
        // named instead, so a reader knows where the transcript (and the prompt) lives.
        let reply = one_line(&last_text(turn, Role::Assistant, false), 300);
        let tool_calls = turn
            .iter()
            .flat_map(|message| &message.content)
            .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
            .count();
        let ended = outcome_label(outcome, turns);
        let session = session_id.unwrap_or("-");
        let mut records = vec![MemoryRecord {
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
        if turns > 1 || tool_calls > 0 || spawned > 0 {
            records.push(MemoryRecord {
                kind: MemoryKind::Task,
                domain: self.domain.clone(),
                content: format!(
                    "Multi-step turn completed: {turns} model call(s), {tool_calls} tool call(s), \
                     {spawned} worker(s), session {session}. Request not retained in shared \
                     memory (it stays in this session's transcript)."
                ),
                confidence: 0.90,
                tags: vec!["turn-end".to_string(), "multi-step".to_string()],
            });
        }
        records
    }

    /// Record one **objective** as a task-ledger entry (#303 M4), deduped per `source_id`.
    ///
    /// The active-thread tier names an objective with a stable turn id, so a re-judged turn replay
    /// of the same id cannot write twice. This writes to the configured memory tier — the ledger the
    /// harness reads — not to the SAGE kanban RPC. **Fail-soft**: a sink error is never a turn
    /// failure (same contract as [`Self::write`]); returns whether this call stored a record.
    pub fn record_objective(&self, objective: &str, topic: &str, source_id: &str) -> bool {
        let first_write = {
            let mut recorded = self.recorded_objectives.lock_ok();
            recorded.insert(source_id.to_string())
        };
        if !first_write {
            return false;
        }
        let record = MemoryRecord {
            kind: MemoryKind::Task,
            domain: self.domain.clone(),
            content: format!("Objective: \"{objective}\" (topic {topic})"),
            confidence: 0.90,
            tags: vec!["objective".to_string(), "task-ledger".to_string()],
        };
        self.sink.write(&record).is_ok()
    }

    /// Record the **session end** lifecycle observation (§13.4). Same fail-soft contract.
    pub fn record_session_end(&self, reason: &str, observer: Option<&dyn TurnObserver>) -> bool {
        let record = MemoryRecord {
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
        | TurnOutcome::BudgetExhausted
        // #441: a bound stop was given one write-up turn, so it produced findings; it is not an
        // `end-turn` either — the child was stopped, not finished.
        | TurnOutcome::ChildBound(_) => outcome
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
        fn tool_result(&self, _call_id: &str, _content: &serde_json::Value, _is_error: bool) {}
        fn notice(&self, text: &str) {
            self.notices.lock_ok().push(text.to_string());
        }
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
        }
    }

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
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

    #[test]
    fn a_multi_step_turn_adds_a_task_record() {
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
        assert_eq!(stored, 2);
        let records = sink.records.lock_ok();
        let kinds: Vec<_> = records.iter().map(|record| record.kind).collect();
        assert_eq!(kinds, vec![MemoryKind::Observation, MemoryKind::Task]);
        assert_eq!(records[1].domain, "project.deadbeef");
        assert!(records[1].tags.contains(&"multi-step".to_string()));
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
        assert_eq!(records.len(), 2, "one observation plus the multi-step task");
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

    /// #448: a write the node accepted but its judge holds for review must NOT be reported as
    /// durable knowledge. The held receipt is the turn's honest surface, and it quotes the node's
    /// own verdict rather than assuming the judge was unavailable.
    #[test]
    fn a_held_commit_reports_held_never_stored() {
        let commit = TurnCommit {
            committed: 0,
            dropped: 0,
            held: 2,
            held_verdicts: vec!["lasting-memory uncertain (p=0.66)".into()],
        };
        let receipt = commit
            .receipt(true, None)
            .expect("a held write must leave a receipt");
        assert!(
            receipt.contains("HELD FOR REVIEW"),
            "the receipt must say the facts are held: {receipt}"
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
        // The healthy path is unchanged: a durable commit still says so.
        let stored = TurnCommit {
            committed: 2,
            dropped: 0,
            held: 0,
            held_verdicts: Vec::new(),
        };
        let receipt = stored.receipt(true, None).expect("a stored commit reports");
        assert!(receipt.contains("stored 2"));
    }
}
