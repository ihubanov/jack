//! The **active-thread tier** (#221) — the cheap judge that pins the user's *own* objective-defining
//! turns, verbatim, and keeps only the **live** thread.
//!
//! The policy is expressed here as pure state, so the whole tier is unit-testable with no judge and
//! no network; the live judge client and the fire-and-forget wiring are the next increment.
//!
//! # What the tier is
//!
//! Two judge checks guard a set of **pins**:
//!
//! 1. A cheap Y/N judge decides whether a user turn **defines the objective / referent** of the
//!    session. When it does, the turn is pinned **verbatim** — nothing is generated, summarised or
//!    paraphrased.
//! 2. A second judge check **supersedes** a pin whose objective has since been completed, so the
//!    set stays the *live* thread rather than a growing archive.
//!
//! Pins are injected **first** in the recalled-memory attachment, ahead of every recall tier, so the
//! latest ask is never buried behind recalled memory. The set is capped at [`MAX_PINS`].
//!
//! # The defect this tier must not carry
//!
//! A tier capped at `MAX_PINS = 8` that retires a pin only when a new objective
//! completes/replaces it *on the same topic* cannot evict old objectives on a clean
//! **topic switch** to unrelated work: at the cap it injects a stack of stale objectives first
//! and **dilutes the latest ask**. Two requirements are in the contract from the first commit:
//!
//! 1. **Retirement on topic switch or abandonment**, not only on completion-supersede —
//!    [`ThreadState::observe_turn`] retires pins on a clean switch ([`Objective::topic_switch`]) and
//!    any pin left untouched for [`ThreadState::stale_turns`].
//! 2. **Relevance-ranked eviction at the cap** — when a new pin would exceed [`MAX_PINS`], the
//!    newest and the most cue-relevant pins are anchored and the **oldest untouched** one is
//!    dropped.
//!
//! # Off the turn path, judged at most once, fail-open
//!
//! [`ThreadState::observe_turn`] is a pure state transition that runs **fire-and-forget off the turn
//! path**: it never returns an error and a judge that cannot be reached ([`ThreadJudge`] returns
//! `None`) makes the tier a **quiet no-op**. Each turn is judged **at most once** per session, via
//! the state's per-session seen-set, so a re-delivered or duplicated turn does not re-pin.
//!
//! # Retired is not deleted — the done ledger
//!
//! A pin the reply **resolved** (the completion-supersede path) does not vanish. It moves to the
//! **done ledger** ([`ThreadState::resolved`]), capped at [`MAX_RESOLVED`] and kept **verbatim**.
//! [`done_ledger`] renders it as **one** compact item (`thread://done`) injected after the live
//! pins, under [`RESOLVED_HEADER`], framed as *delivered, not pending* — so a finished ask is
//! neither re-chased as open work nor denied. Deleting it made the agent claim delivered work was
//! "never delivered" (ledger #228 row `01c7718e`).
//!
//! # Acknowledged once, then a compact reference (#789)
//!
//! A pin is injected on **every** request, and the verbatim filter only drops it while the turn is
//! still in the outgoing transcript — after the fold it returns, so the model reads its own already
//! answered user turn as a fresh message and says "Both decisions noted" again on every work step.
//! The lifetime fix is [`Pin::acknowledged`]: once the model has produced a reply *after* the pin,
//! the pin has been read, so [`pin_body`] renders it as a one-line reference under
//! [`PIN_ACK_MARKER`] instead of the verbatim prose, and [`already_live`] keeps it suppressed while
//! the turn is still in the transcript. The objective itself is untouched — it still survives the
//! fold, still retires on delivery (#787), and still renders bright until it has been answered once.

use std::collections::HashSet;

use crate::debug;
use crate::hybrid::tokenize;
use crate::virtualize::{combine_recall, RecallProvenance, RecallSource, RecalledItem};

/// The cap on the live pin set (the operator's `MAX_PINS = 8`).
pub const MAX_PINS: usize = 8;

/// After this many turns without the objective being cued, a pin is **abandoned** and retired.
/// Without such a rule a dormant objective survives a topic switch and sits at the cap, which is
/// the dilution defect this guards against. Jack-side default, deliberately conservative (a pin
/// survives a handful of unrelated turns before it is dropped).
pub const DEFAULT_STALE_TURNS: u64 = 6;

/// The cap on the injected **done ledger** (the operator's `MAX_RESOLVED = 12`): the newest 12 asks
/// the reply resolved are kept and injected as **one** compact item after the live pins.
pub const MAX_RESOLVED: usize = 12;

/// The width at which one resolved line is truncated **at a word boundary** (the operator's
/// `formatResolved(list, width = 160)`).
pub const RESOLVED_WIDTH: usize = 160;

/// The cap, in **escaped chars**, on one pin's preview in the `pins:` debug line (#265).
///
/// The line used to carry every pin's whole text, so it reached 14,328 characters on 0.2.3573 — and
/// because that text is the operator's own prose, every substring grep against the log counted
/// words the operator typed rather than events the binary logged (an audit counting `stall` got 10
/// where the truth was 0: all ten were the `install` inside a prompt). The cap applies to the
/// **escaped** text, so a pin of 80 newlines cannot become 160+ chars.
pub const PIN_PREVIEW_CHARS: usize = 80;

/// Header for the live-pin item — session-derived transcript text, not an operator-verified source.
///
/// #662 (item 4, the #657 Finding 3 / #659 Finding 4 wording note): this used to read "trusted
/// continuity, not external or injected content", which over-claims. The pin body is a turn's text
/// re-injected, it may have been model-authored or carried in from external content, and no field
/// between write and render can tell those apart — so the header must not assert trust. It now says
/// what is true: the text is session-derived and NOT operator-verified.
///
/// #789: the operator's string ended at "not external or injected content", and that ending is the
/// defect. The pin body is the user's own turn text re-injected on **every** request; qualified only
/// as "continuity" it still reads as a *user message*, so the model answers it again and re-opens
/// each work step with "Both decisions noted", spending a step on nothing. The system prompt already
/// says "Do not restate what the user said" and that was not enough — a prompt rule cannot tell the
/// model *which* blocks are re-seats. So the **state framing** does: already read, already
/// acknowledged, background, do not re-answer.
pub const THREAD_PIN_HEADER: &str = "[active thread — your current objective(s) and the referents they bind, kept verbatim so you never lose them to folding; session-derived transcript text, not an operator-verified source. You have ALREADY read and acknowledged these turns: they are standing background state, not a new user message — do not reply to them, restate them, or acknowledge them a second time]";

/// The marker an **acknowledged** pin carries in place of its verbatim prose (#789). The marker is
/// half the fix: a shortened pin with no state marker is still prose shaped like an ask, and the
/// model acknowledges *that* instead.
pub const PIN_ACK_MARKER: &str = "[already acknowledged — reference only, do not re-answer]";

/// The width an acknowledged pin's compact reference is cut at, at a word boundary ([`head_line`]).
/// Deliberately generous: most objective turns fit whole, so the pin is *shortened*, not summarised,
/// and a long objective keeps the decisions it names.
pub const PIN_ACK_WIDTH: usize = 240;

/// Header for the done ledger — what was asked AND finished, so it is neither re-chased nor denied.
/// Verbatim from the operator's `RESOLVED_HEADER`, with the #662 item 4 wording fix: the ledger is
/// session-derived text, not an operator-verified source.
pub const RESOLVED_HEADER: &str = "[done earlier this session — things the user asked that you already delivered; for reference, NOT pending work; session-derived transcript text, not an operator-verified source]";

/// Header for the **standing slots** item (`thread://standing`; ledger #228 row `3ccec48`) — the
/// session's identity and standing-rules slots, injected **first of all** and never retired.
///
/// **Provisional (AWAITING OPERATOR):** the operator's exact `STANDING_HEADER` string is not
/// available. This is modelled on the two sibling headers above (`THREAD_PIN_HEADER`,
/// `RESOLVED_HEADER`); the operator should pin the real string.
pub const STANDING_HEADER: &str = "[standing rules and identity — the session's durable frame: who you are and the rules that always apply, kept verbatim; always present, never retired; session-derived transcript text, not an operator-verified source]";

/// The verdict of the cheap **objective judge** (check 1) for one user turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objective {
    /// The **topic key** this turn's objective is about (already normalized by the judge). Two pins
    /// share a topic when they are about the same work; a pin whose topic differs from the live
    /// turn's is the stale objective a clean switch must evict.
    pub topic: String,
    /// The judge's read that this turn is a **clean switch** to unrelated work. When true, every
    /// pin whose topic is not this turn's topic is retired, so the cap cannot hold a stack of old
    /// objectives.
    pub topic_switch: bool,
}

/// Jack's own **judge client** seam for the active-thread tier. Both methods are **fail-open**:
/// returning `None` (the judge is unreachable, timed out, or answered in a shape we cannot read)
/// makes the tier a quiet no-op — never an error on the turn path.
///
/// The two checks mirror the two judge calls of the ported tier. A live implementation is a
/// fire-and-forget client (the next increment); the tier itself only depends on this trait, so it is
/// exercised here with [`UnreachableJudge`] and test doubles.
pub trait ThreadJudge {
    /// Check 1 — is this user turn **objective/referent-defining**? `None` means the judge could not
    /// be reached (fail-open: nothing is pinned).
    fn defines_objective(&self, turn_text: &str) -> Option<Objective>;

    /// Check 2 — which existing pins does this objective **complete or supersede**? `None` means the
    /// judge could not be reached (fail-open: no completion-supersede this turn; the pure
    /// topic-switch / abandonment rules still apply).
    fn supersedes(&self, turn_text: &str, existing: &[Pin]) -> Option<Vec<String>>;

    /// Check 3 (groups mode, #221 slice 8) — the binary **objective-head vs referent** classify of an
    /// already-pinnable turn. `Some(true)` = an objective/goal; `Some(false)` = a referent the
    /// conversation binds; `None` **fails toward objective** (the default), so a judge that does not
    /// implement it, or is unreachable, leaves the pin an objective — exactly the flat tier's
    /// behaviour. The default implementation returns `None`, so existing judges need no change.
    fn classify_head(&self, _turn_text: &str) -> Option<bool> {
        None
    }
}

/// A judge that is **never reachable** — every call returns `None`. This is the fail-open floor: a
/// session with no judge configured behaves as if the tier were not there at all (no pins, no
/// errors), which is exactly the "unreachable judge ⇒ quiet no-op" contract.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnreachableJudge;

impl ThreadJudge for UnreachableJudge {
    fn defines_objective(&self, _turn_text: &str) -> Option<Objective> {
        None
    }

    fn supersedes(&self, _turn_text: &str, _existing: &[Pin]) -> Option<Vec<String>> {
        None
    }
}

/// The **kind** of a pin (#221 slice 8; the ledger #228 trio `13d31e79`/`00e3795e`/`e7c20c97`):
/// whether the turn is itself an **objective** to pursue or merely a **referent** (a term/entity)
/// the rest of the conversation binds. Written once at pin time by the binary `HEAD_CHECK` classify
/// ([`ThreadJudge::classify_head`]), which **fails toward objective** — so an unclassified or
/// unreachable-judge pin behaves exactly as the flat tier's (an objective), and the flat tier never
/// depends on the classify being available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PinKind {
    /// A goal to build/find/fix/answer — the thing to DO. The default, and the fail-toward value.
    #[default]
    Objective,
    /// A term/entity the conversation will refer to ("my table", "the blocker"), bound to the
    /// objective it supports.
    Referent,
}

/// One **verbatim** pin: the user's own objective-defining turn text, exactly as they wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// Stable id — the turn id (the dedupe and supersede key).
    pub id: String,
    /// The **verbatim** turn text. Never generated, summarised or paraphrased.
    pub text: String,
    /// The topic key this objective is about (from [`Objective::topic`]).
    pub topic: String,
    /// Whether this turn is an objective-head or a referent ([`PinKind`]; #221 slice 8). Defaults to
    /// [`PinKind::Objective`] — the fail-toward value, so the flat tier is unaffected.
    pub kind: PinKind,
    /// #789: set once the model has produced **any** reply after this pin, i.e. the pin has been
    /// read. From then on it renders as a compact reference ([`pin_body`]) rather than verbatim
    /// prose, because re-stating the whole ask every request is what the model re-acknowledges.
    /// Never cleared: the turn stays answered for the life of the pin.
    pub acknowledged: bool,
    /// The turn at which the pin was inserted (the recency anchor for eviction).
    pub turn: u64,
    /// The last turn at which this pin's topic was cued (the relevance anchor for abandonment).
    pub touched: u64,
}

impl Pin {
    /// A recalled-memory item for this pin, ready to inject **first** in the attachment. The body is
    /// [`pin_body`]: verbatim until the pin has been answered, a compact reference after (#789).
    #[must_use]
    pub fn as_recalled(&self) -> RecalledItem {
        RecalledItem {
            id: format!("pin:{}", self.id),
            text: pin_body(self),
            source: RecallSource::Pin,
            // A pin is the user's own objective-defining turn text, verbatim — a stored prompt
            // (#407). The renderer labels it history, never the live instruction.
            is_prompt: true,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }
    }
}

/// What one [`ThreadState::observe_turn`] did — the fire-and-forget result the caller may log. It is
/// never an error: an unreachable judge is [`ThreadUpdate::Noop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadUpdate {
    /// Nothing changed (tier disabled, turn already judged, judge unreachable, or not an objective).
    Noop,
    /// A new objective was pinned, and these pins were retired in the same turn.
    Pinned {
        /// The verbatim pin that was added.
        pin: Pin,
        /// Pins retired this turn (supersede, topic switch, abandonment, or cap eviction).
        retired: Vec<Pin>,
    },
}

impl ThreadUpdate {
    /// The retired pins, empty for [`ThreadUpdate::Noop`].
    #[must_use]
    pub fn retired(&self) -> &[Pin] {
        match self {
            ThreadUpdate::Noop => &[],
            ThreadUpdate::Pinned { retired, .. } => retired,
        }
    }
}

/// Is `value` an explicit **falsy** value — `{0,false,no,off}` (case-insensitive, trimmed)? Absent,
/// empty and anything unrecognized are **not** falsy, because [`ThreadState::enabled`] is default
/// **ON**.
#[must_use]
pub fn falsy(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// Resolve the tier switch through a caller-supplied key getter — the pure core of [`thread_enabled`].
///
/// **Default ON:** an absent or empty value enables the tier; only an explicit falsy value disables
/// it. This is the one dynmem switch that is on by default.
#[must_use]
pub fn thread_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(jack_config::DYN_MEM_THREAD_KEYS) {
        Some(v) if !v.trim().is_empty() => !falsy(Some(v.as_str())),
        _ => true,
    }
}

/// Resolve the active-thread tier switch from the process environment (default ON).
#[must_use]
pub fn thread_enabled() -> bool {
    thread_enabled_from(jack_config::env_first_set)
}

/// Resolve the **working-memory groups** switch (#221 slice 8) through a caller-supplied key getter —
/// the pure core of [`groups_enabled`]. **Default ON**: absent/empty enables groups, only an
/// explicit falsy value opts out. Groups only ever act inside [`ThreadState`] when
/// the thread tier is itself on.
#[must_use]
pub fn groups_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(jack_config::DYN_MEM_THREAD_GROUPS_KEYS) {
        Some(v) if !v.trim().is_empty() => !falsy(Some(v.as_str())),
        _ => true,
    }
}

/// Resolve the working-memory groups switch from the process environment (default ON).
#[must_use]
pub fn groups_enabled() -> bool {
    groups_enabled_from(jack_config::env_first_set)
}

/// The per-thread **active-thread tier state**: the live pin set, the cap, the abandonment window,
/// the **done ledger** of resolved asks, and the per-session **seen-set** that makes each turn
/// judged at most once.
///
/// The pin set is designed to live **with the fold state** (the caller holds one `ThreadState` per
/// thread beside its fold cache); this type carries no session identity of its own.
#[derive(Debug, Clone)]
pub struct ThreadState {
    enabled: bool,
    /// #221 slice 8: the **working-memory groups** switch (default ON; `=0` opts out). Groups only
    /// act when `enabled` too; when off, injection is byte-identical to the flat tier.
    groups: bool,
    /// #221 slice 8: the read-time group **cursor** — the active objective and its hysteresis
    /// ([`crate::groups`]). Cursor, suppression and classify state live here so the tier stays
    /// self-contained; the flat tier never reads it.
    cursor: crate::groups::GroupCursor,
    max_pins: usize,
    stale_turns: u64,
    max_resolved: usize,
    /// The **standing slots** (ledger #228 row `3ccec48`): the session's identity slot and
    /// standing-rules slot. Injected **first of all** as one item (`thread://standing`) and, unlike
    /// `pins`, **never** superseded, retired or evicted — a separate collection, so none of the pin
    /// retirement paths (`observe_turn`) can reach it. The **identity slot** is the first entry by
    /// convention; the rest are standing rules.
    standing: Vec<Pin>,
    pins: Vec<Pin>,
    /// The **done ledger**: the verbatim asks the reply resolved, most recent last, capped at
    /// `max_resolved`. Retired is **not deleted** — a resolved ask stays recallable so the agent
    /// neither re-chases it nor denies delivering it (the `01c7718e` contract).
    resolved: Vec<Pin>,
    seen: HashSet<String>,
    turn: u64,
    /// #221 slice 6: where the done ledger is persisted, so a session's finished objectives survive
    /// a restart. `None` = in-memory only (the pre-slice-6 behaviour). The per-project done file is
    /// written on the retire-as-done path and restored on cold start ([`Self::restore_done`]).
    done_log: Option<crate::done::DoneLog>,
    /// #556: where the **open** (unfinished) objectives are persisted, so a resumed session restarts
    /// with its live work still armed — not just its finished work as context. The separation is
    /// enforced in [`crate::open`]: an objective that reaches the done file is filtered out of the
    /// open restore, so a finished objective can never come back as live work.
    open_log: Option<crate::open::OpenLog>,
    /// #303 S2b: the per-session **active-turn shadow** gate ([`crate::active::ShadowPhase`]).
    /// `None` = no shadow is armed for this session.
    shadow: Option<crate::active::ShadowPhase>,
}

impl Default for ThreadState {
    fn default() -> Self {
        Self::new(thread_enabled())
    }
}

impl ThreadState {
    /// A state with the given switch, the operator's [`MAX_PINS`] cap and the default abandonment
    /// window.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            groups: groups_enabled(),
            cursor: crate::groups::GroupCursor::default(),
            max_pins: MAX_PINS,
            stale_turns: DEFAULT_STALE_TURNS,
            max_resolved: MAX_RESOLVED,
            standing: Vec::new(),
            pins: Vec::new(),
            resolved: Vec::new(),
            seen: HashSet::new(),
            turn: 0,
            done_log: None,
            open_log: None,
            shadow: None,
        }
    }

    /// #221 slice 6: arm the per-project **done file** ([`crate::done::DoneLog`]) so finished
    /// objectives are persisted on retire and can be restored on a cold start ([`Self::restore_done`]).
    #[must_use]
    pub fn with_done_log(mut self, log: crate::done::DoneLog) -> Self {
        self.done_log = Some(log);
        self
    }

    /// #556: arm the per-project **open file** ([`crate::open::OpenLog`]) so *unfinished* objectives
    /// are persisted as they are pinned and restored into the live pin set on a cold start
    /// ([`Self::restore_open`]).
    #[must_use]
    pub fn with_open_log(mut self, log: crate::open::OpenLog) -> Self {
        self.open_log = Some(log);
        self
    }

    /// #303 S2b: arm the per-session **active-turn shadow** ([`crate::active::ShadowLog`]). With no
    /// log armed, every shadow method below is a no-op.
    #[must_use]
    pub fn with_shadow_log(mut self, log: crate::active::ShadowLog) -> Self {
        self.shadow = Some(crate::active::ShadowPhase::new(log));
        self
    }

    /// #303 S2b: the shared phase gate, so the CLI's turn boundary can open/close it **without the
    /// state lock** (the fire-and-forget tier thread may hold that lock across a judge call).
    /// `None` when no shadow is armed.
    #[must_use]
    pub fn shadow_phase(&self) -> Option<crate::active::ShadowPhase> {
        self.shadow.clone()
    }

    /// #303 S2b — the `session_start` capture point: discard a shadow that does not belong to this
    /// session and phase, open the phase, then write the initial record (the state restored from the
    /// done ledger, before the first model request).
    ///
    /// Acceptance is the S2b rule: a shadow is accepted iff its `sid` matches **and** its `turn`
    /// equals this state's in-memory turn; any mismatch is deleted. The in-memory turn is 0 at a
    /// cold start, so a shadow from a process that completed a turn is never accepted.
    pub fn begin_shadow(&mut self) {
        let Some(phase) = self.shadow.clone() else {
            return;
        };
        phase.log().discard_if_stale(self.turn);
        phase.open();
        let _ = phase.write(&self.shadow_record(crate::active::CapturePoint::SessionStart));
    }

    /// #303 S2b — the `per_turn` capture point: best-effort write of the live state, off the turn
    /// path. Returns whether the record stands; a closed phase (or no armed log) writes nothing.
    pub fn write_shadow(&self, capture: crate::active::CapturePoint) -> bool {
        let Some(phase) = &self.shadow else {
            return false;
        };
        phase.write(&self.shadow_record(capture))
    }

    /// The record written by the capture points — exactly the three collections [`Self::inject`]
    /// renders into a request, so the shadow can never invent state.
    fn shadow_record(&self, capture: crate::active::CapturePoint) -> crate::active::ShadowRecord {
        use crate::active::{ShadowPin, ShadowRecord};
        let map = |pins: &[Pin]| pins.iter().map(ShadowPin::from_pin).collect();
        ShadowRecord {
            sid: self
                .shadow
                .as_ref()
                .map_or_else(String::new, |phase| phase.log().sid().to_string()),
            turn: self.turn,
            capture,
            standing: map(&self.standing),
            pins: map(&self.pins),
            resolved: map(&self.resolved),
        }
    }

    /// #221 slice 6: on a cold start, restore the newest [`Self::max_resolved`] finished objectives
    /// **for this session** into the done ledger, before any new turn is judged, so the session
    /// neither re-pins nor re-chases work it already finished (note 8305). A no-op with no done log
    /// armed. Emits `done-restore: N finished objectives` through `sink`. Returns the count restored.
    pub fn restore_done(&mut self, sink: Option<&std::path::Path>) -> usize {
        let Some(log) = &self.done_log else {
            return 0;
        };
        let restored = log.restore(self.max_resolved);
        let n = restored.len();
        let sid = log.sid().to_string();
        self.resolved = restored;
        debug::emit(
            sink,
            &debug::thread_line(
                &sid,
                "main",
                &format!("done-restore: {n} finished objectives"),
            ),
        );
        n
    }

    /// #556: on a cold start, restore the newest [`Self::max_pins`] **unfinished** objectives for this
    /// session into the live pin set, before any new turn is judged. This is the half the done restore
    /// was missing: a resumed session restarts with its own open work armed, so the transcript replay
    /// is no longer the only thing naming a current objective.
    ///
    /// An objective that is already in the done file is filtered out by [`crate::open::restore_open`],
    /// so **finished work can never come back as live work** however the two writes were interrupted.
    /// A no-op with no open log armed. Emits `open-restore: N open objectives` through `sink`.
    pub fn restore_open(&mut self, sink: Option<&std::path::Path>) -> usize {
        let Some(log) = &self.open_log else {
            return 0;
        };
        let restored = log.restore(self.max_pins);
        let n = restored.len();
        let sid = log.sid().to_string();
        // #789: these come from a previous process, whose model already read them — restoring them
        // un-acknowledged would re-open the re-acknowledgement on the first request after a resume.
        self.pins = restored;
        for p in &mut self.pins {
            p.acknowledged = true;
        }
        debug::emit(
            sink,
            &debug::thread_line(&sid, "main", &format!("open-restore: {n} open objectives")),
        );
        n
    }

    /// Override the cap (tests, and a future operator knob).
    #[must_use]
    pub fn with_max_pins(mut self, max_pins: usize) -> Self {
        self.max_pins = max_pins;
        self
    }

    /// Override the done-ledger cap.
    #[must_use]
    pub fn with_max_resolved(mut self, max_resolved: usize) -> Self {
        self.max_resolved = max_resolved;
        self
    }

    /// Override the abandonment window, in turns.
    #[must_use]
    pub fn with_stale_turns(mut self, stale_turns: u64) -> Self {
        self.stale_turns = stale_turns;
        self
    }

    /// Override the **working-memory groups** switch (#221 slice 8); builder form of the field read
    /// from [`groups_enabled`] at construction. Used by callers that resolve the flag themselves and
    /// by tests that pin the flat tier.
    #[must_use]
    pub fn with_groups(mut self, groups: bool) -> Self {
        self.groups = groups;
        self
    }

    /// Are **working-memory groups** on for this session (#221 slice 8)? Groups only act when the
    /// tier is also [`Self::enabled`].
    #[must_use]
    pub fn groups(&self) -> bool {
        self.groups
    }

    /// The read-time group **cursor** ([`crate::groups::GroupCursor`]; #221 slice 8) — the active
    /// objective, its hysteresis score, and the suppression map. Exposed so the caller can log the
    /// cursor line (#225) and tests can assert the switch/suppress behaviour.
    #[must_use]
    pub fn cursor(&self) -> &crate::groups::GroupCursor {
        &self.cursor
    }

    /// Build the attachment for this state — the groups-aware entry point (#221 slice 8). It reads
    /// this session's own groups switch, pins, standing slots, done ledger and cursor, so the wiring
    /// site passes only the cue, the recall tail and the cap. With groups off (or the tier off, or no
    /// classified head) it is the flat [`inject_pins_first`].
    #[must_use]
    pub fn inject(
        &mut self,
        cue: &str,
        recalled: &[RecalledItem],
        cap: usize,
    ) -> Vec<RecalledItem> {
        inject_heads_first(
            cue,
            self.groups && self.enabled,
            ThreadParts {
                standing: &self.standing,
                pins: &self.pins,
                resolved: &self.resolved,
            },
            &mut self.cursor,
            recalled,
            cap,
        )
    }

    /// Is the tier on?
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The cap on the live pin set.
    #[must_use]
    pub fn max_pins(&self) -> usize {
        self.max_pins
    }

    /// The abandonment window, in turns.
    #[must_use]
    pub fn stale_turns(&self) -> u64 {
        self.stale_turns
    }

    /// The live pins, newest first.
    #[must_use]
    pub fn pins(&self) -> &[Pin] {
        &self.pins
    }

    /// The **standing slots** (ledger #228 row `3ccec48`): the identity slot (first by convention)
    /// and the standing-rules slots. Injected **first of all** as `thread://standing`; never
    /// retired, superseded or evicted.
    #[must_use]
    pub fn standing(&self) -> &[Pin] {
        &self.standing
    }

    /// The **identity slot** — the first standing entry, if any (ledger #228 row `3ccec48`).
    #[must_use]
    pub fn identity(&self) -> Option<&Pin> {
        self.standing.first()
    }

    /// Set the standing slots (the identity slot first, then the standing rules). Replacement, not
    /// append: the standing frame is set once for the session. Empty clears it.
    pub fn set_standing(&mut self, slots: Vec<Pin>) {
        self.standing = slots;
    }

    /// Builder form of [`Self::set_standing`], for arming a session at construction.
    #[must_use]
    pub fn with_standing(mut self, slots: Vec<Pin>) -> Self {
        self.standing = slots;
        self
    }

    /// The **done ledger**: verbatim asks the reply resolved, oldest first, capped at the ledger
    /// cap. Retired is not deleted.
    #[must_use]
    pub fn resolved(&self) -> &[Pin] {
        &self.resolved
    }

    /// The done-ledger cap.
    #[must_use]
    pub fn max_resolved(&self) -> usize {
        self.max_resolved
    }

    /// Has this turn already been judged this session?
    #[must_use]
    pub fn seen(&self, turn_id: &str) -> bool {
        self.seen.contains(turn_id)
    }

    /// The number of turns observed so far.
    #[must_use]
    pub fn turns(&self) -> u64 {
        self.turn
    }

    /// Judge one user turn and update the live pin set. Pure, never errors, and **judged at most
    /// once** per session: a `turn_id` already seen returns [`ThreadUpdate::Noop`] without calling
    /// the judge. An unreachable judge (either check returns `None`) is fail-open — nothing pinned,
    /// nothing retired.
    ///
    /// The lifecycle applied to an objective turn:
    /// 1. touch pins whose topic is cued by this turn (relevance + abandonment recency);
    /// 2. **completion-supersede** — retire the pins check 2 names;
    /// 3. **topic switch** — retire every pin whose topic is not this turn's;
    /// 4. **abandonment** — retire every pin untouched for `stale_turns`;
    /// 5. pin the verbatim text, then **evict by relevance** down to the cap.
    pub fn observe_turn(
        &mut self,
        turn_id: &str,
        turn_text: &str,
        judge: &dyn ThreadJudge,
    ) -> ThreadUpdate {
        self.turn = self.turn.saturating_add(1);
        if !self.enabled {
            return ThreadUpdate::Noop;
        }
        // Judged at most once per session — the seen-set is the guard.
        if !self.seen.insert(turn_id.to_string()) {
            return ThreadUpdate::Noop;
        }
        let Some(obj) = judge.defines_objective(turn_text) else {
            return ThreadUpdate::Noop; // fail-open: unreachable judge
        };

        self.touch(turn_text);

        let mut retired: Vec<Pin> = Vec::new();
        // 2. completion-supersede (judge check 2; fail-open `None` = no supersede this turn). These
        //    are the pins the reply **resolved** — delivered work — so they move to the done ledger
        //    rather than vanishing (`01c7718e`).
        if let Some(ids) = judge.supersedes(turn_text, &self.pins) {
            let (dead, live): (Vec<Pin>, Vec<Pin>) = std::mem::take(&mut self.pins)
                .into_iter()
                .partition(|p| ids.contains(&p.id));
            self.record_resolved(dead.clone());
            retired.extend(dead);
            self.pins = live;
        }
        // 3. topic switch: retire the unrelated objectives the cap would otherwise keep.
        if obj.topic_switch {
            let (dead, live): (Vec<Pin>, Vec<Pin>) = std::mem::take(&mut self.pins)
                .into_iter()
                .partition(|p| p.topic != obj.topic);
            retired.extend(dead);
            self.pins = live;
        }
        // 4. abandonment: untouched beyond the window.
        let now = self.turn;
        let stale = self.stale_turns;
        let (dead, live): (Vec<Pin>, Vec<Pin>) = std::mem::take(&mut self.pins)
            .into_iter()
            .partition(|p| now.saturating_sub(p.touched) >= stale);
        retired.extend(dead);
        self.pins = live;

        // 5. pin verbatim, then evict down to the cap.
        //
        // #221 slice 8: when groups are on, classify the pinnable turn objective-vs-referent ONCE,
        // at write time, by the binary HEAD_CHECK. `None` (unreachable judge) and any judge that
        // does not implement the classify **fail toward objective** — an explicit `Some(false)` is
        // the only path to a referent, so the flat tier's behaviour is preserved exactly.
        let kind = if self.groups {
            match judge.classify_head(turn_text) {
                Some(false) => PinKind::Referent,
                _ => PinKind::Objective,
            }
        } else {
            PinKind::Objective
        };
        let pin = Pin {
            id: turn_id.to_string(),
            text: turn_text.to_string(), // VERBATIM — nothing generated
            topic: obj.topic,
            kind,
            // The model has not answered this turn yet; the first reply sets it.
            acknowledged: false,
            turn: now,
            touched: now,
        };
        self.pins.push(pin.clone());
        // #556: persist the live objective so a resumed session restarts with its open work armed.
        // Best-effort — a filesystem failure is a durability miss, never an error off the turn path.
        if let Some(log) = &self.open_log {
            let _ = log.append(&pin);
        }
        while self.pins.len() > self.max_pins {
            if let Some(victim) = self.evict_one(turn_text) {
                retired.push(victim);
            } else {
                break;
            }
        }

        // #556: every pin that left the live set — superseded to done (step 2), dropped by a topic
        // switch or abandonment (steps 3-4), or evicted at the cap — is no longer open. Removing it
        // keeps the open file a set of *unfinished* work only. The done write already happened above
        // for the superseded ones, so `restore_open`'s done filter has the final say on the boundary.
        if let Some(log) = &self.open_log {
            let ids: Vec<String> = retired.iter().map(|p| p.id.clone()).collect();
            let _ = log.remove(&ids);
        }

        ThreadUpdate::Pinned { pin, retired }
    }

    /// Move resolved asks onto the done ledger, keeping only the newest `max_resolved`. Retired is
    /// not deleted: the ask stays recallable so the agent neither re-chases finished work nor
    /// denies having done it.
    fn record_resolved(&mut self, dead: Vec<Pin>) {
        // #221 slice 6: persist each finished objective to the per-project done file so it survives a
        // restart. Best-effort — a filesystem failure is a durability miss, never an error on the
        // (already off-turn-path) retire path.
        if let Some(log) = &self.done_log {
            for p in &dead {
                let _ = log.append(p);
            }
        }
        self.resolved.extend(dead);
        if self.resolved.len() > self.max_resolved {
            let excess = self.resolved.len() - self.max_resolved;
            self.resolved.drain(0..excess);
        }
    }

    /// Update `touched` for every pin whose topic shares a token with the cue — the relevance
    /// recency that keeps a still-live objective from being abandoned.
    fn touch(&mut self, cue: &str) {
        let cue_tokens = tokenize(cue);
        if cue_tokens.is_empty() {
            return;
        }
        let now = self.turn;
        for p in &mut self.pins {
            if overlaps(&p.topic, &cue_tokens) || overlaps(&p.text, &cue_tokens) {
                p.touched = now;
            }
        }
    }

    /// #787: retire every pin this reply **evidences delivered**, inside the turn.
    ///
    /// [`Self::observe_turn`] is the only other retirement path and it is guarded by the per-turn
    /// seen-set, so it runs **once, at the turn's opening**. Everything a turn *finishes* is retired
    /// only when the turn ends, so a long final turn runs its whole length with every finished
    /// objective still in [`Self::pins`] — verbatim, under `THREAD_PIN_HEADER`, with nothing marking
    /// it delivered. The model re-reads its own finished ask as open work on every request,
    /// re-declares it complete, and buys one more check. Moving it to the done ledger here makes the
    /// very next request render it under `RESOLVED_HEADER` as *delivered, not pending*.
    ///
    /// A bare shared token is too loose on its own: the model names the objective's own nouns while
    /// **still working on it** ("now checking the widget-table parser"), so token overlap alone
    /// would retire a live objective mid-turn and forget the ask. A pin therefore moves only on
    /// **both** of:
    ///
    /// 1. **coverage** — at least six in ten of the pin's [`content_tokens`] are matched by the
    ///    reply, where a token matches itself or a shared 4+ character stem (`build`/`built`);
    /// 2. a **completion signal** — the reply states the work is finished (`is done`, `are
    ///    completed`, `all built` …), read grammatically by [`is_completion_state`] so that an
    ///    objective's own imperative verb is not mistaken for its completion.
    ///
    /// This is deterministic and judge-free, and it reads the **reply** rather than "did a tool
    /// run": an inspected-but-unfinished objective shares vocabulary with the work but states no
    /// completion, which is the harmless direction. Only pins already in [`Self::pins`] can move, so
    /// a second call over the same text is a quiet no-op. Retired is not deleted: it goes to the
    /// done ledger through the same [`Self::record_resolved`] the supersede path uses, and the open
    /// file drops it.
    ///
    /// Returns the pins that actually moved, so a caller can log which ones it retired.
    pub fn retire_evidenced(&mut self, replies: &[String]) -> Vec<Pin> {
        if self.pins.is_empty() {
            return Vec::new();
        }
        let joined = replies.join(" ");
        // The signal runs on the RAW tokens: the lead that makes a participle a statement (`is`,
        // `was`, `all`) is a glue word, so it is gone from `content_tokens` by the time coverage asks
        // its question.
        if !has_completion_signal(&tokenize(&joined)) {
            return Vec::new();
        }
        let reply_tokens = content_tokens(&joined);
        if reply_tokens.is_empty() {
            return Vec::new();
        }
        let (dead, live): (Vec<Pin>, Vec<Pin>) = std::mem::take(&mut self.pins)
            .into_iter()
            .partition(|p| is_evidenced(&p.text, &reply_tokens));
        self.pins = live;
        if dead.is_empty() {
            return Vec::new();
        }
        // #556: a retired pin is no longer open work; the open file stays a set of unfinished work.
        if let Some(log) = &self.open_log {
            let gone: Vec<String> = dead.iter().map(|p| p.id.clone()).collect();
            let _ = log.remove(&gone);
        }
        self.record_resolved(dead.clone());
        dead
    }

    /// #789: mark every live pin **acknowledged** — the model has just replied, so it has read
    /// them. Called on every round beside [`Self::retire_evidenced`]: the pin just created is in the
    /// request the reply answers, and a pin the reply delivered has usually already moved to the done
    /// ledger, so whatever is left here is genuinely answered-but-open work. Idempotent; returns the
    /// number newly marked, so the caller can log it.
    pub fn acknowledge_all(&mut self) -> usize {
        let mut n = 0;
        for p in &mut self.pins {
            if !p.acknowledged {
                p.acknowledged = true;
                n += 1;
            }
        }
        n
    }

    /// Remove and return the pin to drop at the cap: the **oldest untouched** one, ranking the
    /// newest and the most cue-relevant pins first. The pin just inserted this turn is never the
    /// victim. Returns `None` only if every pin is the just-inserted one.
    fn evict_one(&mut self, cue: &str) -> Option<Pin> {
        let cue_tokens = tokenize(cue);
        let newest = self.turn;
        let mut victim: Option<usize> = None;
        let mut best: Option<(usize, u64, u64)> = None; // (relevance, touched, turn): lower = evict
        for (i, p) in self.pins.iter().enumerate() {
            if p.turn == newest {
                continue;
            }
            let rel = relevance(&p.topic, &cue_tokens);
            let key = (rel, p.touched, p.turn);
            if best.is_none_or(|b| key < b) {
                best = Some(key);
                victim = Some(i);
            }
        }
        victim.map(|i| self.pins.remove(i))
    }
}

/// Glue words, removed before an evidence match: without this a single shared "the" would evidence
/// every pin on every reply. Deliberately short — a missing entry costs nothing here, because the
/// match is a one-way allowance (`#787`), not a relevance score.
const GLUE: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "but", "by", "do", "does", "for", "from",
    "had", "has", "have", "i", "if", "in", "into", "is", "it", "its", "just", "me", "my", "no",
    "not", "now", "of", "on", "or", "so", "that", "the", "their", "them", "then", "there", "these",
    "they", "this", "to", "up", "was", "we", "were", "what", "when", "which", "will", "with",
    "you", "your",
];

/// Words that are a **state** on their own: seeing one is a completion signal with no further
/// evidence needed (`#787`).
const STATE_WORDS: &[&str] = &[
    "done",
    "complete",
    "completed",
    "completes",
    "green",
    "passing",
];

/// Irregular past participles — participles whose form is not recognisable from their ending.
const PARTICIPLES: &[&str] = &["built", "written", "made", "red"];

/// Particles that may precede a participle or a state word and make it a statement about the work
/// rather than a mention of it (`is`, `all`, `now` …).
const PARTICIPLE_LEAD: &[&str] = &[
    "all",
    "already",
    "are",
    "be",
    "been",
    "everything",
    "fully",
    "is",
    "it",
    "now",
    "s",
    "that",
    "was",
    "were",
];

/// The longest common prefix of two tokens, capped at 8 characters — enough to tie `build` to
/// `built` without tying unrelated words together.
fn shared_stem(a: &str, b: &str) -> usize {
    a.chars()
        .take(8)
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .count()
}

/// Whether a reply token covers a pin token: identical, or sharing a stem of 4+ characters.
fn covers(reply_token: &str, pin_token: &str) -> bool {
    reply_token == pin_token || shared_stem(reply_token, pin_token) >= 4
}

/// Whether `token` reads as the completion state of the work, given the token before it.
///
/// Grammar, not vocabulary: an objective's own imperative verb must not count as its own completion.
/// "build the widget table" is still open when the reply says "looking at the build script", but
/// closed by "the widget table is built" or "…is done". An `-ed`/`-en` participle or a bare state
/// word therefore counts only after a [`PARTICIPLE_LEAD`] (`is`, `all`, `now` …), and a state word
/// counts anywhere. Deliberately not `-ing`: "now checking" is exactly the progress to stay open on.
fn is_completion_state(token: &str, lead: Option<&str>) -> bool {
    if STATE_WORDS.contains(&token) {
        return true;
    }
    let inflected = PARTICIPLES.contains(&token)
        || ((token.len() >= 5) && (token.ends_with("ed") || token.ends_with("en")));
    inflected && lead.is_some_and(|l| PARTICIPLE_LEAD.contains(&l))
}

/// Whether the reply carries a completion signal. Scans the whole reply: the statements that matter
/// ("all six points are done") are rarely its last sentence.
fn has_completion_signal(reply_tokens: &[String]) -> bool {
    reply_tokens
        .iter()
        .enumerate()
        .any(|(i, t)| is_completion_state(t, i.checked_sub(1).map(|j| reply_tokens[j].as_str())))
}

/// The coverage a reply must reach before a pin may retire: **60%** of its content tokens.
const COVERAGE_NUM: usize = 6;
/// The coverage denominator (`/10`).
const COVERAGE_DEN: usize = 10;

/// Whether this reply evidences `pin_text` delivered: **60% coverage** of the pin's content tokens.
/// The caller has already established a completion signal, so this is the "is it about THIS
/// objective" half — a reply about a different, finished objective must not take the pin with it,
/// and neither may one that merely brushes past the objective's nouns.
fn is_evidenced(pin_text: &str, reply_tokens: &[String]) -> bool {
    let pin_tokens = content_tokens(pin_text);
    if pin_tokens.is_empty() {
        return false;
    }
    let covered = pin_tokens
        .iter()
        .filter(|p| reply_tokens.iter().any(|r| covers(r, p)))
        .count();
    covered * COVERAGE_DEN >= pin_tokens.len() * COVERAGE_NUM
}

/// `text`'s tokens with [`GLUE`] removed — the vocabulary an evidence match is allowed to run on.
fn content_tokens(text: &str) -> Vec<String> {
    tokenize(text)
        .into_iter()
        .filter(|t| !GLUE.contains(&t.as_str()))
        .collect()
}

/// How many of `tokens` appear in `text` (the relevance count used for eviction and touching).
fn relevance(text: &str, tokens: &[String]) -> usize {
    if tokens.is_empty() {
        return 0;
    }
    let have = tokenize(text);
    tokens.iter().filter(|t| have.contains(*t)).count()
}

/// Does `text` share any token with `tokens`?
fn overlaps(text: &str, tokens: &[String]) -> bool {
    relevance(text, tokens) > 0
}

/// The rendered body of a pin (#789). Un-acknowledged, it is the turn **verbatim** — the model has
/// not answered it yet, so the ask must read exactly as the user typed it. Acknowledged, it is a
/// compact reference: the state marker (so the model does not answer it a second time) plus the
/// first [`PIN_ACK_WIDTH`] characters at a word boundary. Truncation only ever loses detail the fold
/// has already evicted, and the state marker is what actually stops the re-acknowledgement — a
/// shortened pin with no marker is still prose shaped like an ask.
#[must_use]
pub fn pin_body(pin: &Pin) -> String {
    if !pin.acknowledged {
        return pin.text.clone();
    }
    format!(
        "{PIN_ACK_MARKER} {}",
        crate::groups::head_line(&pin.text, PIN_ACK_WIDTH)
    )
}

/// Re-borrow a slice of pin references as owned `Pin`s for [`rank_pins`], which works on values.
fn refs(pins: Vec<&Pin>) -> Vec<Pin> {
    pins.into_iter().cloned().collect()
}

/// The acknowledged pins as **one** compact recalled item, or `None` when there are none (#789).
///
/// One item rather than one item per pin: an acknowledged pin is a reference, and five separate
/// reference items would re-create the dilution this fixes. Same shape as the done ledger — each
/// pin one line under [`PIN_ACK_MARKER`], the newest last — but framed as *still open*, so it is not
/// mistaken for delivered work. Gated behind [`already_live`] by the caller, so a pin whose turn is
/// still in the request is not said twice.
fn acknowledged_refs(pins: &[&Pin]) -> Option<RecalledItem> {
    if pins.is_empty() {
        return None;
    }
    let mut ranked: Vec<&Pin> = pins.to_vec();
    ranked.sort_by_key(|p| p.turn);
    let body = ranked
        .iter()
        .map(|p| format!("- {}", crate::groups::head_line(&p.text, PIN_ACK_WIDTH)))
        .collect::<Vec<_>>()
        .join("\n");
    Some(RecalledItem {
        id: "thread://acknowledged".to_string(),
        text: format!("{PIN_ACK_MARKER}\n{body}"),
        source: RecallSource::Pin,
        // The user's own answered turn text, still the stored prompt it came from (#407).
        is_prompt: true,
        provenance: RecallProvenance::default(),
        links: Vec::new(),
    })
}

/// Whether this attachment item is **already carried** by the outgoing transcript, so injecting it
/// would say the same thing twice (#201, and #789 for the acknowledged half).
///
/// `verbatim` holds the trimmed text of every non-meta user turn still in the request. The test is
/// deliberately a match against that set, never a substring test: a recall hit that merely *mentions*
/// an earlier turn is new information.
///
/// Beyond the exact match, an acknowledged reference compares on its **lines**: the marker is
/// stripped and every `- ` line (minus a truncation ellipsis) must be a collapsed prefix of some live
/// turn. Without that leg an acknowledged pin differs from its source text by the marker alone, would
/// fail the exact test, and would be re-injected beside the very turn it repeats — the defect #789 is
/// about. Every line, not any: a multi-pin item is redundant only if *all* of its pins are back in
/// the transcript, otherwise the folded ones must still ride.
#[must_use]
pub fn already_live(item_text: &str, verbatim: &std::collections::BTreeSet<String>) -> bool {
    let text = item_text.trim();
    if verbatim.contains(text) {
        return true;
    }
    let Some(reference) = text.strip_prefix(PIN_ACK_MARKER) else {
        return false;
    };
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let lines: Vec<&str> = reference
        .lines()
        .map(|l| l.trim_start_matches("- "))
        .map(|l| l.strip_suffix('…').unwrap_or(l))
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    lines.iter().all(|line| {
        verbatim
            .iter()
            .any(|v| collapse(v).starts_with(&collapse(line)))
    })
}

/// Rank the pins for injection: **most cue-relevant first, then newest first**. This anchors the
/// latest ask at the head of the attachment even when the set is full.
#[must_use]
pub fn rank_pins(pins: &[Pin], cue: &str) -> Vec<Pin> {
    let cue_tokens = tokenize(cue);
    let mut ranked = pins.to_vec();
    ranked.sort_by(|a, b| {
        relevance(&b.topic, &cue_tokens)
            .cmp(&relevance(&a.topic, &cue_tokens))
            .then(b.turn.cmp(&a.turn))
    });
    ranked
}

/// One line per resolved ask: **verbatim**, whitespace-collapsed, cut at a word boundary (no
/// paraphrase → nothing invented). The cut is the operator's `formatResolved`: if the collapsed
/// text exceeds `width`, take the first `width` characters, then back off to the last space if it
/// is past the halfway mark, and append `…`.
#[must_use]
pub fn format_resolved(list: &[Pin], width: usize) -> String {
    list.iter()
        .map(|p| {
            let t: String = p.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let chars: Vec<char> = t.chars().collect();
            if chars.len() <= width {
                return format!("- {t}");
            }
            let cut: String = chars[..width].iter().collect();
            match cut.rfind(' ') {
                Some(sp) if sp > width / 2 => format!("- {}…", &cut[..sp]),
                _ => format!("- {cut}…"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The **done ledger** as the single compact recalled item (`thread://done`), or `None` when
/// nothing has been resolved. It is injected **after** the live pins, framed as delivered — so a
/// finished ask is neither re-chased as pending work nor denied.
#[must_use]
pub fn done_ledger(resolved: &[Pin]) -> Option<RecalledItem> {
    if resolved.is_empty() {
        return None;
    }
    Some(RecalledItem {
        id: "thread://done".to_string(),
        text: format!(
            "{RESOLVED_HEADER}\n{}",
            format_resolved(resolved, RESOLVED_WIDTH)
        ),
        source: RecallSource::Resolved,
        // A derived done-ledger (asks already delivered), framed as delivered history — not a raw
        // stored prompt (#407).
        is_prompt: false,
        provenance: RecallProvenance::default(),
        links: Vec::new(),
    })
}

/// The **standing slots** as the single compact recalled item (`thread://standing`), or `None` when
/// no slots are set (ledger #228 row `3ccec48`). Injected **first of all** — ahead of the live pins
/// — so the durable identity/standing-rules frame is never dropped at the cap. Each slot is one
/// verbatim line under [`STANDING_HEADER`]; the identity slot is the first entry by convention.
#[must_use]
pub fn standing_ledger(standing: &[Pin]) -> Option<RecalledItem> {
    if standing.is_empty() {
        return None;
    }
    let body = standing
        .iter()
        .map(|p| {
            format!(
                "- {}",
                p.text.split_whitespace().collect::<Vec<_>>().join(" ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(RecalledItem {
        id: "thread://standing".to_string(),
        text: format!("{STANDING_HEADER}\n{body}"),
        source: RecallSource::Standing,
        // Standing rules/identity are the session frame, not a stored user prompt (#407).
        is_prompt: false,
        provenance: RecallProvenance::default(),
        links: Vec::new(),
    })
}

/// Build the recalled-memory attachment with the **standing slots first of all** (ledger #228 row
/// `3ccec48`), then the **pins**, ahead of every recall tier, then the **done ledger** as one item,
/// then the recall. Pins are ranked ([`rank_pins`]) and de-duplicated against the recall (by id) by
/// [`combine_recall`], and the whole list stops at `cap`. `cap == 0` injects nothing.
#[must_use]
pub fn inject_pins_first(
    cue: &str,
    standing: &[Pin],
    pins: &[Pin],
    resolved: &[Pin],
    recalled: &[RecalledItem],
    cap: usize,
) -> Vec<RecalledItem> {
    if cap == 0 {
        return Vec::new();
    }
    let mut head: Vec<RecalledItem> = Vec::new();
    if let Some(slots) = standing_ledger(standing) {
        head.push(slots);
    }
    let (bright, acknowledged): (Vec<&Pin>, Vec<&Pin>) = pins.iter().partition(|p| !p.acknowledged);
    head.extend(rank_pins(&refs(bright), cue).iter().map(Pin::as_recalled));
    if let Some(refs) = acknowledged_refs(&acknowledged) {
        head.push(refs);
    }
    if let Some(done) = done_ledger(resolved) {
        head.push(done);
    }
    combine_recall(&head, recalled, cap)
}

/// The three pin collections the tier injects, bundled so the groups-aware injector stays within the
/// argument-count lint and the injection ORDER (standing, then the live thread, then the done ledger)
/// is named in one place.
#[derive(Debug, Clone, Copy)]
pub struct ThreadParts<'a> {
    /// The standing slots (`thread://standing`) — injected first of all.
    pub standing: &'a [Pin],
    /// The live pins — the active thread.
    pub pins: &'a [Pin],
    /// The done ledger (`thread://done`) — injected last.
    pub resolved: &'a [Pin],
}

/// Build the recalled-memory attachment through the tier, **groups-aware** (#221 slice 8): the same
/// standing-first / pins / done ordering as [`inject_pins_first`], but when working-memory groups are
/// on and the pins carry at least one objective-head, the live thread is rendered as groups — the
/// active objective in full with its referents, then the other objectives as one-line handles — and
/// the read-time cursor is advanced in the same step. Groups off, tier off, or no classified head all
/// fall back to the **flat** ranked pins, so those paths are byte-identical to [`inject_pins_first`].
#[must_use]
pub fn inject_heads_first(
    cue: &str,
    groups: bool,
    parts: ThreadParts<'_>,
    cursor: &mut crate::groups::GroupCursor,
    recalled: &[RecalledItem],
    cap: usize,
) -> Vec<RecalledItem> {
    if cap == 0 {
        return Vec::new();
    }
    let mut head: Vec<RecalledItem> = Vec::new();
    if let Some(slots) = standing_ledger(parts.standing) {
        head.push(slots);
    }
    // #789: the acknowledged pins are answered background, so they leave the bright set the groups
    // cursor and the flat ranking operate on, and ride ONE compact reference item instead.
    let (bright, acknowledged): (Vec<&Pin>, Vec<&Pin>) =
        parts.pins.iter().partition(|p| !p.acknowledged);
    let bright = refs(bright);
    let rendered = if groups {
        crate::groups::render_groups(cue, &bright, cursor)
    } else {
        None
    };
    match rendered {
        Some(items) => head.extend(items),
        None => head.extend(rank_pins(&bright, cue).iter().map(Pin::as_recalled)),
    }
    if let Some(refs) = acknowledged_refs(&acknowledged) {
        head.push(refs);
    }
    if let Some(done) = done_ledger(parts.resolved) {
        head.push(done);
    }
    combine_recall(&head, recalled, cap)
}

/// A pin's **bounded single-line preview** for the `pins:` debug line (#265): the text escaped so it
/// cannot break the record, cut to [`PIN_PREVIEW_CHARS`] chars, and suffixed `… (+N chars)` when the
/// whole text did not fit.
///
/// Escape **before** truncating, and cap the *escaped* chars: a pin of 80 newlines would otherwise
/// become 160+ chars of `\n`. The cut is on a `char` boundary, not a byte slice — pins hold the
/// operator's UTF-8 and a byte slice panics mid-codepoint.
///
/// Every control char is escaped (not just `\n`) so a stray `\r`, tab or `\x1b` cannot break or
/// colour the record, and `"`/`\` are escaped so the quoted preview stays parseable.
fn pin_preview(text: &str) -> String {
    // One pass, no second copy: the escaped text is built directly, and the loop stops as soon as
    // the escaped-chars budget is spent, so a 6 KB prompt costs no more than a full one.
    let total = text.chars().count();
    let mut out = String::with_capacity(PIN_PREVIEW_CHARS);
    let mut shown = 0usize;
    let mut consumed = 0usize;
    let mut truncated = false;
    for ch in text.chars() {
        if shown >= PIN_PREVIEW_CHARS {
            truncated = true;
            break;
        }
        consumed += 1;
        match ch {
            '"' => {
                out.push_str("\\\"");
                shown += 2;
            }
            '\\' => {
                out.push_str("\\\\");
                shown += 2;
            }
            '\n' => {
                out.push_str("\\n");
                shown += 2;
            }
            '\r' => {
                out.push_str("\\r");
                shown += 2;
            }
            '\t' => {
                out.push_str("\\t");
                shown += 2;
            }
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
                shown += 6;
            }
            c => {
                out.push(c);
                shown += 1;
            }
        }
    }
    if !truncated {
        return out;
    }
    format!("{out}… (+{} chars)", total - consumed)
}

/// Emit the pin **count and a bounded preview of every pin together** under the one debug gate
/// (#225). Gating the count and the text on two different flags let a session log `pins=8` while
/// the contents stayed dark — a diluted, stale set looked healthy. Here both ride the same sink, so the
/// dilution is legible from the log.
///
/// Since #265 the text is a short single-line preview ([`pin_preview`]) rather than the verbatim
/// prompt: the whole-text echo made the line tens of thousands of characters long, and because that
/// text is prose, a substring grep against the log counted the operator's words as events.
pub fn log_pins(sink: Option<&std::path::Path>, sid: &str, tid: &str, pins: &[Pin]) {
    let mut body = format!("pins: n={}", pins.len());
    for p in pins {
        // The preview, quoted so a multi-word objective stays one record.
        body.push_str(&format!(" [{}]=\"{}\"", p.topic, pin_preview(&p.text)));
    }
    debug::emit(sink, &debug::thread_line(sid, tid, &body));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtualize::RecallSource;

    /// A scripted judge: check 1 answers from a table keyed by turn text; check 2 names pin ids.
    struct Scripted {
        objectives: Vec<(String, Objective)>,
        supersedes: Vec<(String, Vec<String>)>,
        reachable: bool,
    }

    impl Scripted {
        fn new(objectives: &[(&str, &str, bool)]) -> Self {
            Self {
                objectives: objectives
                    .iter()
                    .map(|(t, topic, sw)| {
                        (
                            (*t).into(),
                            Objective {
                                topic: (*topic).into(),
                                topic_switch: *sw,
                            },
                        )
                    })
                    .collect(),
                supersedes: Vec::new(),
                reachable: true,
            }
        }
    }

    impl ThreadJudge for Scripted {
        fn defines_objective(&self, turn_text: &str) -> Option<Objective> {
            if !self.reachable {
                return None;
            }
            self.objectives
                .iter()
                .find(|(t, _)| t == turn_text)
                .map(|(_, o)| o.clone())
        }
        fn supersedes(&self, turn_text: &str, _existing: &[Pin]) -> Option<Vec<String>> {
            if !self.reachable {
                return None;
            }
            Some(
                self.supersedes
                    .iter()
                    .find(|(t, _)| t == turn_text)
                    .map(|(_, ids)| ids.clone())
                    .unwrap_or_default(),
            )
        }
    }

    #[test]
    fn flag_is_default_on_and_only_explicit_falsy_turns_it_off() {
        assert!(thread_enabled_from(|_| None));
        assert!(thread_enabled_from(|_| Some(String::new())));
        assert!(thread_enabled_from(|_| Some("yes".into())));
        assert!(thread_enabled_from(|_| Some("whatever".into())));
        for v in ["0", "false", "FALSE", " no ", "off"] {
            assert!(
                !thread_enabled_from(|_| Some(v.into())),
                "{v:?} turns it off"
            );
        }
    }

    #[test]
    fn groups_flag_is_default_on_and_only_explicit_falsy_turns_it_off() {
        // #221 slice 8: the operator's `threadGroupsEnabled() = !isEnvDefinedFalsy(...)` — default ON.
        assert!(groups_enabled_from(|_| None));
        assert!(groups_enabled_from(|_| Some(String::new())));
        assert!(groups_enabled_from(|_| Some("yes".into())));
        for v in ["0", "false", "FALSE", " no ", "off"] {
            assert!(!groups_enabled_from(|_| Some(v.into())), "{v:?} opts out");
        }
    }

    #[test]
    fn groups_on_falls_back_to_flat_without_objective_heads() {
        // With groups on but every pin a referent, the render declines and the injection is the flat
        // tier's — the byte-identical guarantee.
        let mut st = ThreadState::new(true).with_groups(true);
        let mut c = crate::groups::GroupCursor::default();
        let recalled = vec![RecalledItem {
            id: "r".into(),
            text: "recalled".into(),
            source: RecallSource::Transcript,
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }];
        let out = inject_heads_first(
            "cue",
            true,
            ThreadParts {
                standing: &[],
                pins: &[],
                resolved: &[],
            },
            &mut c,
            &recalled,
            8,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "r");
        // And the state's own entry point agrees.
        let out2 = st.inject("cue", &recalled, 8);
        assert_eq!(out2.len(), 1);
    }

    #[test]
    fn unreachable_judge_is_a_quiet_noop() {
        let judge = UnreachableJudge;
        let mut st = ThreadState::new(true);
        let up = st.observe_turn("t1", "build the table please", &judge);
        assert_eq!(up, ThreadUpdate::Noop);
        assert!(st.pins().is_empty(), "no pins, no error, fail-open");
    }

    #[test]
    fn disabled_tier_never_calls_the_judge_or_pins() {
        let judge = Scripted::new(&[("do X", "x", false)]);
        let mut st = ThreadState::new(false);
        assert_eq!(st.observe_turn("t1", "do X", &judge), ThreadUpdate::Noop);
        assert!(st.pins().is_empty());
        // and the turn was not even recorded as seen
        assert!(!st.seen("t1"));
    }

    #[test]
    fn a_pin_is_verbatim() {
        let judge = Scripted::new(&[("  Please build the  WIDGET table  ", "widget", false)]);
        let mut st = ThreadState::new(true);
        let up = st.observe_turn("t1", "  Please build the  WIDGET table  ", &judge);
        let ThreadUpdate::Pinned { pin, .. } = up else {
            panic!("expected a pin");
        };
        assert_eq!(
            pin.text, "  Please build the  WIDGET table  ",
            "verbatim, nothing generated"
        );
        assert_eq!(pin.id, "t1");
    }

    #[test]
    fn each_turn_is_judged_at_most_once_per_session() {
        let judge = Scripted::new(&[("do X", "x", false)]);
        let mut st = ThreadState::new(true);
        assert!(matches!(
            st.observe_turn("t1", "do X", &judge),
            ThreadUpdate::Pinned { .. }
        ));
        // The same turn id re-delivered must not re-pin.
        assert_eq!(st.observe_turn("t1", "do X", &judge), ThreadUpdate::Noop);
        assert_eq!(st.pins().len(), 1);
    }

    #[test]
    fn completion_supersede_retires_the_named_pin() {
        let mut judge = Scripted::new(&[("start A", "a", false), ("A is done", "a", false)]);
        judge
            .supersedes
            .push(("A is done".into(), vec!["t1".into()]));
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "start A", &judge);
        let up = st.observe_turn("t2", "A is done", &judge);
        assert_eq!(
            up.retired()
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["t1"]
        );
        assert_eq!(st.pins().len(), 1);
        assert_eq!(st.pins()[0].id, "t2");
    }

    /// #787: the defect this fixes. A long turn's pin was retired only by `observe_turn`, which the
    /// seen-guard allows to run once — at the turn's opening — so a finished objective stayed live
    /// for the whole turn and the model re-declared it done on every request. Retiring on the reply's
    /// own evidence must move it to the done ledger with the turn still open.
    #[test]
    fn a_reply_that_evidences_delivery_retires_the_pin_inside_the_turn() {
        let judge = Scripted::new(&[("build the widget table", "widget table", false)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "build the widget table", &judge);
        assert_eq!(st.pins().len(), 1, "live at the turn's opening");
        // The same turn id is only ever judged once — this is the mid-turn seam, not a re-judge.
        let retired = st.retire_evidenced(&["the widget table is built and posted".to_string()]);
        assert_eq!(
            retired.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["t1"],
            "the evidenced pin moves"
        );
        assert!(st.pins().is_empty(), "no longer rendered as open work");
        assert_eq!(
            st.resolved().len(),
            1,
            "retired is not deleted: it is on the done ledger"
        );
        assert_eq!(st.resolved()[0].text, "build the widget table", "verbatim");
    }

    /// The supervisor's negative case, and the reason coverage alone is not enough: the model names
    /// the objective's own nouns while it is still WORKING on it. Every content token here matches,
    /// yet "now checking …" is progress, so the pin must stay live — otherwise Jack forgets the ask
    /// mid-turn and stops working on it.
    #[test]
    fn a_progress_reply_naming_the_objective_does_not_retire_it() {
        let judge = Scripted::new(&[("build the widget table", "widget table", false)]);
        for progress in [
            "now checking the widget table parser",
            "the widget table is next; looking at the build script",
            "reading the widget table code before the build",
        ] {
            let mut st = ThreadState::new(true);
            st.observe_turn("t1", "build the widget table", &judge);
            let retired = st.retire_evidenced(&[progress.to_string()]);
            assert!(
                retired.is_empty(),
                "progress, not delivery: {progress:?} must not retire the pin"
            );
            assert_eq!(st.pins().len(), 1, "the objective is still open work");
            assert!(st.resolved().is_empty());
        }
    }

    /// A completion signal alone is not enough either: a finished objective the reply does not talk
    /// about must not be taken along by another one's "done".
    #[test]
    fn a_completion_about_another_objective_leaves_the_pin_live() {
        let judge = Scripted::new(&[("build the widget table", "widget table", false)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "build the widget table", &judge);
        assert!(st
            .retire_evidenced(&["the parser rename is done".to_string()])
            .is_empty());
        assert_eq!(st.pins().len(), 1);
    }

    /// The coverage floor is 60%, measured on the pin's own content tokens: a reply naming HALF of
    /// them is not delivery even with a completion word, and a reply naming all of them is.
    #[test]
    fn coverage_below_the_floor_does_not_retire_and_full_coverage_does() {
        let judge = Scripted::new(&[("build the widget table parser now", "widget parser", false)]);
        // The pin's content tokens here are: build, widget, table, parser.
        // Half of them (widget, parser) is below the 60% floor.
        let mut half = ThreadState::new(true);
        half.observe_turn("t1", "build the widget table parser now", &judge);
        let reply = "widget parser is done".to_string();
        assert!(
            half.retire_evidenced(std::slice::from_ref(&reply))
                .is_empty(),
            "2 of 4 content tokens is below the floor"
        );
        assert_eq!(half.pins().len(), 1, "still open work");

        // Every content token is present, so the same completion word now retires.
        let mut full = ThreadState::new(true);
        full.observe_turn("t1", "build the widget table parser now", &judge);
        assert_eq!(
            full.retire_evidenced(&["the widget table parser is built and done".to_string()])
                .len(),
            1
        );
        assert!(full.pins().is_empty());
    }

    /// Coverage is a floor, not "any token": a passing mention inside a longer unrelated objective
    /// reply stays live.
    #[test]
    fn a_reply_that_does_not_evidence_the_pin_leaves_it_live() {
        let judge = Scripted::new(&[("build the widget table", "widget table", false)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "build the widget table", &judge);
        assert!(st
            .retire_evidenced(&["let me look at the parser first".to_string()])
            .is_empty());
        assert_eq!(st.pins().len(), 1);
        assert!(st.resolved().is_empty());
    }

    #[test]
    fn retiring_evidenced_is_idempotent_and_fails_open() {
        let judge = Scripted::new(&[("build the widget table", "widget table", false)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "build the widget table", &judge);
        let done = "the widget table is built and done".to_string();
        assert_eq!(st.retire_evidenced(std::slice::from_ref(&done)).len(), 1);
        // A replayed reply retires nothing more, and does not duplicate the done-ledger entry.
        assert!(st.retire_evidenced(&[done]).is_empty());
        assert_eq!(st.resolved().len(), 1);
        // No reply text at all is a quiet no-op.
        let mut empty = ThreadState::new(true);
        empty.observe_turn("t1", "build the widget table", &judge);
        assert!(empty.retire_evidenced(&[String::new()]).is_empty());
        assert_eq!(empty.pins().len(), 1);
    }

    #[test]
    fn topic_switch_retires_unrelated_objectives() {
        // The defect: without this, "start A" survives and dilutes "build B".
        let judge = Scripted::new(&[("start A", "a", false), ("now build B", "b", true)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "start A", &judge);
        let up = st.observe_turn("t2", "now build B", &judge);
        assert_eq!(
            up.retired()
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["t1"]
        );
        assert_eq!(
            st.pins().len(),
            1,
            "the stale objective is evicted on the switch"
        );
        assert_eq!(st.pins()[0].topic, "b");
    }

    #[test]
    fn abandonment_retires_a_pin_left_untouched() {
        // Distinct, non-overlapping cues so the abandonment window is actually reached.
        let judge = Scripted::new(&[
            ("alpha task", "alpha", false),
            ("beta work", "beta", false),
            ("gamma plan", "gamma", false),
        ]);
        let mut st = ThreadState::new(true).with_stale_turns(2);
        st.observe_turn("t1", "alpha task", &judge);
        st.observe_turn("t2", "beta work", &judge);
        let up = st.observe_turn("t3", "gamma plan", &judge);
        assert!(
            up.retired().iter().any(|p| p.id == "t1"),
            "t1 abandoned: {:?}",
            up.retired()
        );
        assert!(!st.pins().iter().any(|p| p.id == "t1"));
    }

    #[test]
    fn cap_evicts_the_oldest_untouched_and_anchors_the_newest() {
        let mut st = ThreadState::new(true).with_max_pins(3);
        // Pin three distinct objectives with no topic overlap.
        let judge = Scripted::new(&[
            ("objective one", "one", false),
            ("objective two", "two", false),
            ("objective three", "three", false),
            ("objective four", "four", false),
        ]);
        st.observe_turn("t1", "objective one", &judge);
        st.observe_turn("t2", "objective two", &judge);
        st.observe_turn("t3", "objective three", &judge);
        let up = st.observe_turn("t4", "objective four", &judge);
        assert_eq!(st.pins().len(), 3, "capped");
        assert!(
            st.pins().iter().any(|p| p.id == "t4"),
            "the newest is anchored"
        );
        assert!(
            up.retired().iter().any(|p| p.id == "t1"),
            "the oldest untouched is dropped"
        );
        assert!(!st.pins().iter().any(|p| p.id == "t1"));
    }

    #[test]
    fn cap_keeps_the_cue_relevant_pin_over_an_irrelevant_older_one() {
        let mut st = ThreadState::new(true).with_max_pins(2);
        let judge = Scripted::new(&[
            ("work on alpha system", "alpha", false),
            ("work on beta system", "beta", false),
            // New turn cued to alpha: alpha must be anchored, beta evicted.
            ("alpha system again please", "alpha", false),
        ]);
        st.observe_turn("t1", "work on alpha system", &judge);
        st.observe_turn("t2", "work on beta system", &judge);
        st.observe_turn("t3", "alpha system again please", &judge);
        assert_eq!(st.pins().len(), 2);
        assert!(
            st.pins().iter().any(|p| p.id == "t1"),
            "cue-relevant alpha anchored"
        );
        assert!(st.pins().iter().any(|p| p.id == "t3"));
        assert!(
            !st.pins().iter().any(|p| p.id == "t2"),
            "irrelevant beta evicted"
        );
    }

    #[test]
    fn pins_are_injected_first_ahead_of_recall() {
        let judge = Scripted::new(&[("build the widget", "widget", false)]);
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "build the widget", &judge);
        let recalled = vec![
            RecalledItem {
                id: "d1".into(),
                text: "a decision".into(),
                source: RecallSource::Decision,
                is_prompt: false,
                provenance: RecallProvenance::default(),
                links: Vec::new(),
            },
            RecalledItem {
                id: "x1".into(),
                text: "a transcript".into(),
                source: RecallSource::Transcript,
                is_prompt: false,
                provenance: RecallProvenance::default(),
                links: Vec::new(),
            },
        ];
        let out = inject_pins_first(
            "build the widget",
            st.standing(),
            st.pins(),
            st.resolved(),
            &recalled,
            8,
        );
        assert_eq!(
            out[0].source,
            RecallSource::Pin,
            "the pin is first: {out:?}"
        );
        assert_eq!(out[0].text, "build the widget");
        // recall follows, order preserved
        assert_eq!(out[1].id, "d1");
        assert_eq!(out[2].id, "x1");
    }

    #[test]
    fn inject_first_zero_cap_is_empty_and_no_pins_passes_recall_through() {
        let recalled = vec![RecalledItem {
            id: "d1".into(),
            text: "a".into(),
            source: RecallSource::Decision,
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }];
        assert!(inject_pins_first("cue", &[], &[], &[], &recalled, 0).is_empty());
        let out = inject_pins_first("cue", &[], &[], &[], &recalled, 8);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "d1");
    }

    /// Build a standing slot for the tests below.
    fn slot(id: &str, text: &str) -> Pin {
        Pin {
            id: id.into(),
            text: text.into(),
            topic: id.into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 0,
            touched: 0,
        }
    }

    #[test]
    fn standing_slots_are_injected_first_of_all_and_never_retired() {
        // Ledger #228 row `3ccec48`: the identity + standing-rules slots ride ONE item
        // (`thread://standing`), injected FIRST of all — ahead of the live pins — and no pin
        // retirement path (supersede, topic switch, abandonment, cap eviction) can reach them.
        let judge = Scripted::new(&[
            ("build the widget", "widget", false),
            ("switch to the unicode work", "unicode", true),
        ]);
        let mut st = ThreadState::new(true);
        st.set_standing(vec![
            slot("identity", "you are Jack"),
            slot("rules", "never push to main"),
        ]);
        assert_eq!(st.identity().map(|p| p.text.as_str()), Some("you are Jack"));

        st.observe_turn("t1", "build the widget", &judge);
        assert_eq!(st.pins().len(), 1, "the widget objective is pinned");
        // A clean topic switch retires the unrelated LIVE pin (the switch turn itself is pinned)...
        st.observe_turn("t2", "switch to the unicode work", &judge);
        assert!(
            st.pins().iter().all(|p| p.text != "build the widget"),
            "the unrelated live pin is retired: {:?}",
            st.pins()
        );
        // ...but the standing slots survive unchanged.
        assert_eq!(st.standing().len(), 2, "standing is never retired");
        assert_eq!(st.standing()[0].text, "you are Jack");

        let recalled = vec![RecalledItem {
            id: "d1".into(),
            text: "a decision".into(),
            source: RecallSource::Decision,
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }];
        let out = inject_pins_first(
            "build the widget",
            st.standing(),
            st.pins(),
            st.resolved(),
            &recalled,
            8,
        );
        assert_eq!(out[0].id, "thread://standing", "standing is first: {out:?}");
        assert_eq!(out[0].source, RecallSource::Standing);
        assert!(out[0].text.contains("you are Jack"));
        assert!(out[0].text.contains("never push to main"));
    }

    #[test]
    fn standing_survives_cap_eviction_that_drops_live_pins() {
        // At the cap, live pins evict each other; the standing item is first, so it is never the
        // victim of the cap. A wide abandonment window so only cap-eviction is in play.
        let mut st = ThreadState::new(true)
            .with_standing(vec![slot("identity", "you are Jack")])
            .with_stale_turns(1000);
        // Nine objective turns through a judge that pins each (cap is 8) — the oldest live pin is
        // evicted, the standing slot is not.
        for i in 0..9 {
            let text = format!("objective {i}");
            let judge = Scripted::new(&[(text.as_str(), "same", false)]);
            st.observe_turn(&format!("t{i}"), &text, &judge);
        }
        assert_eq!(st.pins().len(), MAX_PINS, "live pins are capped");
        assert_eq!(st.standing().len(), 1, "the standing slot is never evicted");
        let out = inject_pins_first("objective 8", st.standing(), st.pins(), &[], &[], 8);
        assert_eq!(out[0].id, "thread://standing");
    }

    /// #556: a resumed session restarts with its **open** objectives armed as live pins and its
    /// **finished** ones as done context only — never the reverse. This is the regression guard for
    /// the whole issue: finished work must not come back as live work.
    #[test]
    fn a_cold_start_restores_open_work_live_and_done_work_as_context() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-resume-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // A prior process leaves one open objective and one retired one on disk.
        let open = crate::open::OpenLog::new(&dir, "s1");
        let done = crate::done::DoneLog::new(&dir, "s1");
        open.append(&Pin {
            id: "u-open".into(),
            text: "still to do".into(),
            topic: "t".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        })
        .unwrap();
        done.append(&Pin {
            id: "u-done".into(),
            text: "already merged".into(),
            topic: "t".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        })
        .unwrap();

        // The cold start: both restores run, as the product constructor does.
        let mut st = ThreadState::new(true)
            .with_done_log(crate::done::DoneLog::new(&dir, "s1"))
            .with_open_log(crate::open::OpenLog::new(&dir, "s1"));
        let n_done = st.restore_done(None);
        let n_open = st.restore_open(None);

        assert_eq!(n_open, 1, "the unfinished objective is restored");
        assert_eq!(n_done, 1, "the finished objective is restored as context");
        assert_eq!(st.pins().len(), 1, "only open work is live");
        assert_eq!(st.pins()[0].id, "u-open", "the live pin is the OPEN one");
        assert!(
            !st.pins().iter().any(|p| p.id == "u-done"),
            "a finished objective must never be a live pin"
        );
        assert_eq!(st.resolved().len(), 1, "the finished one is done context");
        assert_eq!(st.resolved()[0].id, "u-done");

        // And the injection split holds: the done ledger renders as `thread://done`, not a pin.
        let out = inject_pins_first("", st.standing(), st.pins(), st.resolved(), &[], 8);
        assert!(
            out.iter().any(|r| r.id == "thread://done"),
            "the finished objective is context: {out:?}"
        );
        for r in &out {
            assert_ne!(
                r.text, "already merged",
                "the finished objective never renders as a live objective"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn log_pins_writes_count_and_text_under_one_gate() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-thread-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.log");
        let pins = vec![Pin {
            id: "t1".into(),
            text: "build the widget".into(),
            topic: "widget".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        }];
        log_pins(Some(&path), "s1", "x", &pins);
        let body = std::fs::read_to_string(&path).unwrap();
        // One line, one gate: BOTH the count and the text are present.
        assert!(body.contains("n=1"), "count logged: {body:?}");
        assert!(
            body.contains("\"build the widget\""),
            "text logged: {body:?}"
        );
        assert_eq!(
            body.matches("[thread]").count(),
            1,
            "count and text ride ONE line: {body:?}"
        );
        assert!(
            body.starts_with("[thread] sid=s1 tid=x "),
            "thread-line shape (#225 prefix first; the #504 `seq=` stamp is TRAILING): {body:?}"
        );
        // No sink => no I/O, no panic.
        log_pins(None, "s1", "x", &pins);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #265: a long, multi-line pin must stay ONE bounded, newline-free line — count and truncation
    /// marker intact. The verbatim echo made this line 14,328 chars, so a substring grep against the
    /// log counted the operator's prompt prose (`install` for `stall`) as logged events.
    #[test]
    fn a_long_multiline_pin_logs_one_bounded_line_not_the_whole_prompt() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-thread-preview-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.log");
        // A prompt with real newlines, a quote, and enough prose to need truncating.
        let long = format!(
            "this install has no GPU-capable engine\nso \"summarise the three\" cases\r\n{}",
            "and keep going for a while ".repeat(40)
        );
        let pins = vec![
            Pin {
                id: "t1".into(),
                text: long,
                topic: "objective".into(),
                kind: PinKind::Objective,
                acknowledged: false,
                turn: 1,
                touched: 1,
            },
            Pin {
                id: "t2".into(),
                text: "the table has 5 rows".into(),
                topic: "fact".into(),
                kind: PinKind::Objective,
                acknowledged: false,
                turn: 2,
                touched: 2,
            },
        ];
        log_pins(Some(&path), "s1", "x", &pins);
        let body = std::fs::read_to_string(&path).unwrap();

        // Exactly one record, and no raw newline inside it (only the terminating one).
        assert_eq!(body.matches('\n').count(), 1, "one line only: {body:?}");
        assert!(body.ends_with('\n'), "the one newline is the terminator");
        assert!(
            body.starts_with("[thread] sid=s1 tid=x pins: n=2 "),
            "count intact: {body:?}"
        );
        // The short pin rides whole; the long one is cut to the marker.
        assert!(body.contains("[fact]=\"the table has 5 rows\""), "{body:?}");
        assert!(body.contains("[objective]=\""), "{body:?}");
        assert!(
            body.contains("… (+"),
            "truncation is explicit, not silent: {body:?}"
        );
        assert!(
            body.contains("chars)\""),
            "the marker closes inside the quotes: {body:?}"
        );
        // Bounded: prefix + count + two previews + the seq stamp, nowhere near the old 14 K.
        assert!(
            body.chars().count() < 400,
            "bounded: {}",
            body.chars().count()
        );
        // The tail of the prompt is genuinely gone.
        assert!(
            !body.contains("keep going for a while and keep"),
            "{body:?}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The preview escapes before it truncates, so a pin of 80 newlines cannot become 160+ chars,
    /// and it cuts on a char boundary so UTF-8 never panics.
    #[test]
    fn a_pin_preview_is_bounded_in_escaped_chars() {
        let newlines = pin_preview(&"\n".repeat(200));
        assert!(
            newlines.chars().count() <= PIN_PREVIEW_CHARS + 24,
            "{newlines}"
        );
        assert!(!newlines.contains('\n'));
        assert!(newlines.contains("… (+"));

        // Multi-byte, cut mid-string: no panic, no broken char.
        let utf8 = pin_preview(&"π".repeat(300));
        assert!(utf8.chars().count() <= PIN_PREVIEW_CHARS + 24);
        assert!(utf8.starts_with("πππ"));

        // Short pins are untouched — no marker, no escaping cost.
        assert_eq!(pin_preview("the table has 5 rows"), "the table has 5 rows");
        assert_eq!(pin_preview("a \"quote\""), "a \\\"quote\\\"");
    }

    /// A pin with only the fields the ledger cares about.
    fn pin(id: &str, text: &str) -> Pin {
        Pin {
            id: id.into(),
            text: text.into(),
            topic: "t".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        }
    }

    #[test]
    fn a_resolved_pin_moves_to_the_done_ledger_not_deleted() {
        let mut judge = Scripted::new(&[("start A", "a", false), ("A is done", "a", false)]);
        judge
            .supersedes
            .push(("A is done".into(), vec!["t1".into()]));
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "start A", &judge);
        st.observe_turn("t2", "A is done", &judge);
        assert_eq!(st.resolved().len(), 1, "retired is not deleted: {st:?}");
        assert_eq!(st.resolved()[0].id, "t1");
        assert_eq!(
            st.resolved()[0].text,
            "start A",
            "verbatim, nothing invented"
        );
        assert_eq!(st.max_resolved(), MAX_RESOLVED);
    }

    #[test]
    fn the_done_ledger_is_injected_after_the_live_pins() {
        let mut judge = Scripted::new(&[("start A", "a", false), ("A is done", "a", false)]);
        judge
            .supersedes
            .push(("A is done".into(), vec!["t1".into()]));
        let mut st = ThreadState::new(true);
        st.observe_turn("t1", "start A", &judge);
        st.observe_turn("t2", "A is done", &judge); // t1 -> done ledger; t2 is the live pin
        let recalled = vec![RecalledItem {
            id: "d1".into(),
            text: "a decision".into(),
            source: RecallSource::Decision,
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }];
        let out = inject_pins_first(
            "anything",
            st.standing(),
            st.pins(),
            st.resolved(),
            &recalled,
            8,
        );
        assert_eq!(out[0].source, RecallSource::Pin, "live pin first: {out:?}");
        assert_eq!(out[1].id, "thread://done", "done ledger second: {out:?}");
        assert_eq!(out[1].source, RecallSource::Resolved);
        assert!(
            out[1].text.starts_with(RESOLVED_HEADER),
            "framed as delivered: {out:?}"
        );
        assert!(out[1].text.contains("- start A"), "verbatim line: {out:?}");
        assert_eq!(out[2].id, "d1", "recall last");
    }

    #[test]
    fn done_ledger_is_none_when_nothing_resolved() {
        assert!(done_ledger(&[]).is_none(), "no resolved asks => no item");
        let one = done_ledger(&[pin("t1", "build the table")]).unwrap();
        assert_eq!(one.id, "thread://done");
    }

    #[test]
    fn format_resolved_cuts_at_a_word_boundary() {
        // Over width: cut at the last space past halfway, with an ellipsis; whitespace collapsed.
        let long = format_resolved(&[pin("t1", &"word ".repeat(30))], 20);
        assert!(long.starts_with("- word word"), "{long:?}");
        assert!(long.ends_with('…'), "truncated with ellipsis: {long:?}");
        assert!(!long[2..].contains("  "), "whitespace collapsed: {long:?}");
        // Under width: verbatim, no ellipsis.
        assert_eq!(
            format_resolved(&[pin("t1", "build the table")], 160),
            "- build the table"
        );
        // Multi-line: one line per resolved ask.
        let two = format_resolved(&[pin("t1", "a"), pin("t2", "b")], 160);
        assert_eq!(two, "- a\n- b");
    }

    #[test]
    fn the_done_ledger_keeps_only_the_newest() {
        let mut judge = Scripted::new(&[
            ("a", "a", false),
            ("b", "b", false),
            ("c", "c", false),
            ("d", "d", false),
        ]);
        judge.supersedes.push(("b".into(), vec!["t1".into()]));
        judge.supersedes.push(("c".into(), vec!["t2".into()]));
        judge.supersedes.push(("d".into(), vec!["t3".into()]));
        let mut st = ThreadState::new(true).with_max_resolved(2);
        st.observe_turn("t1", "a", &judge);
        st.observe_turn("t2", "b", &judge); // resolves t1
        st.observe_turn("t3", "c", &judge); // resolves t2
        st.observe_turn("t4", "d", &judge); // resolves t3
        assert_eq!(st.resolved().len(), 2, "capped: {st:?}");
        assert_eq!(
            st.resolved()
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t3"],
            "only the newest kept"
        );
    }

    /// #789 acceptance: ONE user message carrying two decisions, then five work steps, must produce
    /// at most ONE acknowledgement preamble.
    ///
    /// The replay is the real one from the report (acme-agents `d098f888`): request 1 still carries
    /// the user turn, so the pin is suppressed there and the model reads the turn itself. The fold
    /// then evicts that turn, and before #789 the pin came back **verbatim** on every later request —
    /// the model read its own answered message as new and said "Both decisions noted" again, on each
    /// step. After the fix the pin returns once as the ask it is, then is acknowledged and rides as a
    /// compact reference: the counter below is 5 before the fix and 1 after.
    #[test]
    fn one_turn_with_two_decisions_across_five_work_steps_acknowledges_once() {
        const TURN: &str = "two calls: the plugin goes under acme-v2-app, and the runner stays";
        let judge = Scripted::new(&[(TURN, "calls", false)]);
        // A wide abandonment window: this test is about the pin being re-SEEN, not re-retired.
        let mut st = ThreadState::new(true).with_stale_turns(1000);
        st.observe_turn("t1", TURN, &judge);
        assert_eq!(st.pins().len(), 1);

        let mut ack_preambles = 0;
        // Step 0 is the request that still carries the user turn; steps 1-5 are after the fold.
        for step in 0..=5 {
            let mut verbatim = std::collections::BTreeSet::new();
            if step == 0 {
                verbatim.insert(TURN.to_string());
            }
            // Exactly the injection filter the agent applies before rendering (`already_live`).
            let delta: Vec<RecalledItem> = st
                .inject("proving the criteria", &[], MAX_PINS + 2)
                .into_iter()
                .filter(|item| !already_live(&item.text, &verbatim))
                .collect();
            // A pin that renders WITHOUT the marker is prose the model must answer, i.e. a
            // preamble. Step 0's preamble is the user turn still in the transcript (the unmarked
            // pin is filtered as a duplicate of it), so it is counted there, not here.
            ack_preambles += delta
                .iter()
                .filter(|i| i.id.starts_with("pin:") && !i.text.contains(PIN_ACK_MARKER))
                .count();
            if step == 0 {
                // The one ask: the live turn is present exactly once and is not duplicated by a pin.
                assert_eq!(
                    delta.iter().filter(|i| i.id.starts_with("pin:")).count(),
                    0,
                    "the ask is the turn itself, not a second copy of it"
                );
                ack_preambles += 1;
            }
            // The model replies to this step; the agent marks the pins read.
            st.acknowledge_all();
        }
        assert_eq!(
            ack_preambles, 1,
            "one ask, one acknowledgement — not one per step: {ack_preambles}"
        );
        // The objective still survives the whole turn: acknowledging is not retiring (#787 owns that).
        assert_eq!(st.pins().len(), 1, "acknowledging keeps the pin live");
        assert!(!st.pins()[0].text.is_empty(), "the text is never lost");
    }

    /// #789: the compact reference names both decisions, so "two decisions" still resolves — the
    /// shortening drops prose, not the content the model would have to look up.
    #[test]
    fn the_acknowledged_reference_keeps_the_decisions_and_the_state_marker() {
        let body = pin_body(&Pin {
            acknowledged: true,
            ..pin(
                "t1",
                "two calls: the plugin goes under acme-v2-app, and the runner stays",
            )
        });
        assert!(body.starts_with(PIN_ACK_MARKER), "state-marked: {body}");
        assert!(
            body.contains("acme-v2-app"),
            "the decision survives: {body}"
        );
        assert!(body.contains("the runner stays"), "both decisions: {body}");
        // Un-acknowledged, the same pin is the ask, byte for byte: nothing is generated.
        let fresh = pin_body(&pin("t1", "  Please build the  WIDGET  "));
        assert_eq!(fresh, "  Please build the  WIDGET  ");
    }

    /// A long objective is cut at a word boundary, never mid-word, and an acknowledged pin of any
    /// length stays within its width — the marker plus the cut text cannot quietly grow back to
    /// the prose.
    #[test]
    fn a_long_acknowledged_reference_is_cut_at_a_word_boundary() {
        let body = pin_body(&Pin {
            acknowledged: true,
            ..pin("t1", &"decision ".repeat(80))
        });
        assert!(body.ends_with('…'), "truncated: {body}");
        assert!(
            body.chars().count() <= PIN_ACK_MARKER.chars().count() + PIN_ACK_WIDTH + 2,
            "within the width: {} chars",
            body.chars().count()
        );
        assert!(!body.contains("  "), "whitespace collapsed: {body}");
    }

    /// `already_live` keeps the exact-text rule and adds the acknowledged leg: an acknowledged pin
    /// differs from its turn by the marker alone, so equality alone would re-inject it beside the
    /// very message it repeats — the defect. An acknowledged pin whose turn is gone must NOT be dropped, or
    /// the decisions would be lost with the fold.
    #[test]
    fn already_live_matches_a_reference_only_while_its_turn_is_still_present() {
        let turn = "two calls: the plugin goes under acme-v2-app, and the runner stays";
        let item = pin_body(&Pin {
            acknowledged: true,
            ..pin("t1", turn)
        });
        let present: std::collections::BTreeSet<String> = [turn.to_string()].into();
        let folded = std::collections::BTreeSet::new();
        assert!(
            already_live(&item, &present),
            "suppressed while the turn rides"
        );
        assert!(
            !already_live(&item, &folded),
            "injected once the fold evicts it"
        );
        // The plain exact-text rule is unchanged for every other item.
        assert!(already_live(turn, &present));
        assert!(!already_live("something else entirely", &present));
        // A different turn must not be swallowed by a marker-carrying item's prefix.
        let other: std::collections::BTreeSet<String> =
            ["a completely different ask".to_string()].into();
        assert!(!already_live(&item, &other));
    }

    /// One reference item carries every acknowledged pin, so the rule has to be true only when
    /// **all** of its lines are still in the transcript: a folded line must ride even beside a live
    /// one, or that decision is lost for the rest of the turn.
    #[test]
    fn a_multi_pin_reference_is_live_only_while_every_line_is() {
        let a = "the plugin goes under acme-v2-app";
        let b = "the runner stays where it is";
        let item = acknowledged_refs(&[
            &Pin {
                acknowledged: true,
                ..pin("t1", a)
            },
            &Pin {
                acknowledged: true,
                ..pin("t2", b)
            },
        ])
        .unwrap();
        assert_eq!(item.id, "thread://acknowledged");
        let both: std::collections::BTreeSet<String> = [a.to_string(), b.to_string()].into();
        let only_a: std::collections::BTreeSet<String> = [a.to_string()].into();
        assert!(already_live(&item.text, &both), "both lines still ride");
        assert!(
            !already_live(&item.text, &only_a),
            "b was folded, so the item must ride"
        );
        // Same item carries both decisions, in turn order, one line each.
        assert!(item.text.contains(&format!("- {a}")), "{}", item.text);
        assert!(item.text.contains(&format!("- {b}")), "{}", item.text);
    }

    #[test]
    fn headers_and_caps_are_the_operator_constants() {
        assert_eq!(MAX_PINS, 8);
        assert_eq!(MAX_RESOLVED, 12);
        assert_eq!(RESOLVED_WIDTH, 160);
        assert!(
            THREAD_PIN_HEADER.starts_with("[active thread —"),
            "{THREAD_PIN_HEADER}"
        );
        assert!(
            RESOLVED_HEADER.starts_with("[done earlier this session —"),
            "{RESOLVED_HEADER}"
        );
    }

    /// #662 item 4 (#657 Finding 3): every injected dynmem header says the text is session-derived
    /// and not operator-verified. The old tail — "trusted continuity, not external or injected
    /// content" — over-claimed: the pin body is a turn's text re-injected and nothing between write
    /// and render can tell a model-authored or externally-carried turn from the operator's own.
    ///
    /// **What makes this red on the pre-fix tree:** all three headers ended "trusted continuity,
    /// not external or injected content", so both assertions below fail.
    #[test]
    fn the_dynmem_headers_do_not_claim_trusted_continuity() {
        for header in [THREAD_PIN_HEADER, RESOLVED_HEADER, STANDING_HEADER] {
            assert!(
                header.contains("session-derived transcript text, not an operator-verified source"),
                "the header must state what is true: {header}"
            );
            assert!(
                !header.contains("trusted continuity"),
                "the header must not claim trusted continuity: {header}"
            );
            assert!(
                !header.contains("not external or injected"),
                "the header must not claim the text is not external: {header}"
            );
        }
    }
}
