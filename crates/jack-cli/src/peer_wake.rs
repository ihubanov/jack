//! #799: an inbound peer message to an **idle** session starts a turn (reference-runtime parity).
//!
//! Before this, a peer message was only ever folded into the NEXT turn (`drain` below, at turn
//! start), so an idle lead sat on unread messages until the operator typed. #799 measured
//! it: four peer messages to an idle session, none acted on until a human typed into the pane.
//!
//! The decision is kept here, pure and away from the pane, so every guard can be tested without a
//! terminal. [`decide`] answers one question — may this arrival open a turn RIGHT NOW — and the
//! caller turns a [`Decision::Wake`] into a turn and a [`Decision::Hold`] into the status-row
//! marker the operator sees. A held message is never dropped: it stays queued and folds into the
//! next turn, which is exactly what the fold already did.
//!
//! Four guards, each mapping to a clause of #799:
//!
//!  * **The operator wins** (§3). A turn in flight, a non-empty composer, or an open overlay all
//!    mean "not now" — the marker says a message is waiting and the wake happens when it is safe.
//!  * **A per-sender rate limit** (§4). The shipped [`PeerInboundGate`] is session-wide, so a
//!    single loud peer could spend the whole budget and starve a quiet one; [`SenderLimit`] caps
//!    the WAKES one sender may cause, while a held body still folds as before.
//!  * **An identical-message loop guard** (§4). Two lanes that answer each other would otherwise
//!    wake forever; a repeat of the same body from the same peer inside the window is swallowed.
//!  * **A switch** (§5), ON by default like a reference runtime, so a session that must never
//!    can say so.
//!
//! #915: a fifth guard, and the complementary half of the question above.
//!
//! The four guards above stop one arrival from being answered twice too quickly. None of them
//! bounds the SUM: each wake is judged alone, so an exchange that never quite repeats and never
//! quite exceeds one sender's rate can run forever. Note 46052 measured it — two sessions swapped
//! about 790 peer messages over seven hours inside a single stretch of turn-taking, and neither
//! ever ended a turn to tell its human anything. Every arrival was individually legitimate.
//!
//! [`Budget`] bounds the stretch instead: peer-opened turns are counted from the last operator
//! input, and when either the count or the wall-clock span passes its cap the next arrival is held
//! [`Hold::BudgetSpent`] — the session is reporting back, and the turn ends rather than taking one
//! more body. The held message is still queued and folds into the operator's next turn, so nothing
//! is dropped; the counter resets the moment the operator speaks. The two caps are sized from the
//! incident: 790 messages in 7 hours is a wake roughly every 32 seconds, so [`BUDGET_ROUNDS`] is
//! reached in about six minutes of pure ping-pong and [`BUDGET_SPAN`] catches a slow one well
//! before the first hour of silence.
//!
//! §1's attribution is a property of the turn, not of this decision: a peer-started turn renders
//! as `<peer:name>`, never as the operator's own turn (see `UiEvent::PeerTurn`). Because the turn
//! is autonomous it also never counts as operator approval (§4) — a permission raised inside it
//! still waits for the human.
//!
//! [`PeerInboundGate`]: jack_core::session::PeerInboundGate

use jack_core::MutexExt;
use jack_provider::{ContentBlock, Message, Origin, Role};
use std::time::{Duration, Instant};

/// How long a repeat of the *same* body from the *same* peer is treated as the loop that guard
/// exists to break.
///
/// A peer answering us is usually a different body, so this window catches only a true echo — the
/// ping-pong where each side re-sends what it just received. It is deliberately shorter than the
/// inbound rate window: a legitimate "are you there?" twice a minute apart must still wake.
pub(crate) const REPEAT_WINDOW: Duration = Duration::from_secs(90);

/// The memory [`RepeatGuard`] keeps before its oldest entries are forgotten.
const REPEAT_MEMORY: usize = 32;

/// Per-sender wake budget (§4): how many wakes one peer may cause inside [`SENDER_WINDOW`].
///
/// §4 asks for a *per-sender* limit and the shipped `admit_peer_message` gate is session-wide, so
/// one loud peer would otherwise spend the whole budget and starve the rest. This limits WAKES, not
/// arrivals — an arrival over budget is still queued and still folds; it simply does not open a
/// turn of its own.
const SENDER_MAX_WAKES: usize = 6;

/// The window [`SENDER_MAX_WAKES`] counts over.
const SENDER_WINDOW: Duration = Duration::from_secs(120);

/// The senders [`SenderLimit`] tracks before the least-recently-seen is forgotten.
const SENDER_MEMORY: usize = 64;

/// The environment switch `#799` names (§5). Absent, the feature is **on**.
pub(crate) const WAKE_KEYS: &[&str] = &["JACK_PEER_WAKE"];

/// The settings key, checked before the environment.
pub(crate) const WAKE_SETTING: &str = "peer.wake_on_message";

/// #915: how many peer-opened turns one stretch of turn-taking may run without operator input.
///
/// Sized from note 46052 (about 790 messages over seven hours, so a wake about every 32 seconds):
/// an unbroken exchange reaches twelve in roughly six minutes, which is already far past the point
/// where a human would want the session back. Twelve also leaves room for a genuine burst — a
/// three-way handshake of two or three round-trips each is comfortably inside it.
pub(crate) const BUDGET_ROUNDS: usize = 12;

/// #915: how long one stretch may run, for the slow exchange that never reaches [`BUDGET_ROUNDS`].
///
/// Half an hour catches the incident's seven-hour shape long before an hour of silence, and is
/// longer than any single turn an operator would still call a reply.
pub(crate) const BUDGET_SPAN: Duration = Duration::from_secs(30 * 60);

/// Whether a peer message may start a turn, from one resolved settings value then the environment.
///
/// ON by default — unset means on, matching a reference runtime. `0`/`false`/`no`/`off`/`disabled` (any
/// case, trimmed) turn it off, and so does any other unrecognised string: a switch whose whole job
/// is to be quiet should fail quiet. Only an explicit truthy value turns it back on.
pub(crate) fn enabled(setting: Option<&serde_json::Value>, env: Option<&str>) -> bool {
    use serde_json::Value;
    match setting {
        Some(Value::Bool(on)) => *on,
        Some(Value::String(raw)) => truthy(raw),
        // A non-scalar setting is a mistake; the shipped default (on) is the better guess.
        Some(_) => true,
        // An absent setting falls through to the environment, whose unset state is `on`.
        None => env.is_none_or(truthy),
    }
}

fn truthy(raw: &str) -> bool {
    // Listed rather than "not one of the offs", so a misspelling reads as OFF.
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "enabled"
    )
}

/// The session state the decision turns on. Every field is read at the arrival instant.
#[derive(Debug, Clone, Copy)]
pub(crate) struct State {
    /// A turn is streaming, or one is already queued to run.
    pub busy: bool,
    /// An overlay (permission, picker, confirm) owns the screen.
    pub modal: bool,
    /// The operator has typed something they have not submitted.
    pub drafting: bool,
}

/// What to do with this arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Start a turn now.
    Wake,
    /// Leave it queued and show the marker; the fold picks it up at the next turn.
    Hold(Hold),
}

/// Why a message was held — the marker's cause, and the test's handle on the guard that fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// The switch is off.
    Disabled,
    /// A turn in flight, or one already queued.
    Busy,
    /// An overlay is open.
    Modal,
    /// The operator is mid-draft.
    Drafting,
    /// This exact body already arrived from this peer inside [`REPEAT_WINDOW`].
    Repeat,
    /// This peer has already caused [`SENDER_MAX_WAKES`] wakes inside [`SENDER_WINDOW`].
    RateLimited,
    /// #915: the stretch of peer-only turn-taking has spent its round or time budget. The session
    /// owes the operator a report, so the turn ends and the body waits for the operator.
    BudgetSpent,
}

/// Both §4 guards and the #915 budget, held together so the decision takes one handle and the
/// caller cannot pair a repeat memory with the wrong limit.
#[derive(Debug, Default)]
pub(crate) struct Guards {
    repeat: RepeatGuard,
    wakes: SenderLimit,
    budget: Budget,
}
impl Guards {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// #915: the peer-opened turns in the current stretch, for the report-back notice.
    pub(crate) fn budget_rounds(&self) -> usize {
        self.budget.rounds()
    }

    /// #915: start a new stretch. Called when the OPERATOR takes a turn: the human speaking is the
    /// reset, and a peer burst after it begins with a clean budget.
    pub(crate) fn reset_budget(&mut self) {
        self.budget.reset();
        // Both guards, not just the rounds: a stretch's shape includes who had already run out of
        // wakes. Clearing the rounds alone leaves the loudest peer rate limited and the "fresh
        // stretch" a no-op for exactly the sender that caused the budget to be spent.
        self.wakes.reset();
    }
}

/// Decide one arrival, recording it against both guards when it wakes.
///
/// The session-wide `admit_peer_message` gate has already run by the time a body is queued (it
/// drops, rather than holds, a flood), so this judges only whether to open a turn — and applies the
/// *per-sender* budget §4 also asks for, which that gate does not have.
pub(crate) fn decide(
    enabled: bool,
    state: State,
    guards: &mut Guards,
    from: &str,
    text: &str,
) -> Decision {
    if !enabled {
        return Decision::Hold(Hold::Disabled);
    }
    // The operator wins over a wake, but a repeat is judged first so that a message dropped by the
    // loop guard does not also raise a marker claiming it will be acted on.
    if guards.repeat.is_repeat(from, text) {
        return Decision::Hold(Hold::Repeat);
    }
    if state.modal {
        return Decision::Hold(Hold::Modal);
    }
    if state.drafting {
        return Decision::Hold(Hold::Drafting);
    }
    if state.busy {
        return Decision::Hold(Hold::Busy);
    }
    // #915: the stretch is over. Judged before the per-sender limit so the marker names the real
    // reason — the session owes the user a report, not "this peer talks too much".
    if guards.budget.spent() {
        return Decision::Hold(Hold::BudgetSpent);
    }
    // Judged last of the holds: a message held for any other reason should not spend this peer's
    // budget, and `admit` records the wake only when it actually grants one.
    if !guards.wakes.admit(from) {
        return Decision::Hold(Hold::RateLimited);
    }
    guards.budget.record();
    guards.repeat.remember(from, text);
    Decision::Wake
}

/// The identical-message loop guard (§4).
///
/// Bounded, oldest-first: a busy pair of lanes must not grow this without limit. A hit REFRESHES
/// the entry, so a slow ping-pong stays caught rather than expiring and re-waking on a period.
#[derive(Debug, Default)]
pub(crate) struct RepeatGuard {
    seen: Vec<(String, String, Instant)>,
}

impl RepeatGuard {
    fn is_repeat(&mut self, from: &str, text: &str) -> bool {
        let now = Instant::now();
        self.seen
            .retain(|(_, _, at)| now.duration_since(*at) < REPEAT_WINDOW);
        let hit = self
            .seen
            .iter_mut()
            .find(|(peer, body, _)| peer == from && body == text);
        match hit {
            Some(entry) => {
                entry.2 = now;
                true
            }
            None => false,
        }
    }

    fn remember(&mut self, from: &str, text: &str) {
        self.seen
            .push((from.to_string(), text.to_string(), Instant::now()));
        if self.seen.len() > REPEAT_MEMORY {
            self.seen.remove(0);
        }
    }
}

/// #915: the round-trip budget for ONE stretch of peer-only turn-taking.
///
/// Opened by the first peer wake after operator input, closed by [`Budget::reset`] on the next
/// operator turn. Both caps are live: [`BUDGET_ROUNDS`] bounds a fast ping-pong, [`BUDGET_SPAN`] a
/// slow one, and either alone is enough to spend the budget. Nothing is stored per peer — the
/// stretch belongs to the session, not to a sender, which is exactly the sum the per-sender limit
/// misses.
#[derive(Debug, Default)]
pub(crate) struct Budget {
    /// The instant of the first wake in this stretch, or `None` before one and after a reset.
    opened: Option<Instant>,
    /// Peer-opened turns in this stretch.
    rounds: usize,
}

impl Budget {
    /// Whether this stretch has spent its budget — by round count or by wall clock.
    fn spent(&self) -> bool {
        match self.opened {
            None => false,
            Some(at) => {
                self.rounds >= BUDGET_ROUNDS || Instant::now().duration_since(at) >= BUDGET_SPAN
            }
        }
    }

    /// Record a granted wake, opening the stretch on the first one.
    fn record(&mut self) {
        self.opened.get_or_insert_with(Instant::now);
        self.rounds += 1;
    }

    /// Start a new stretch. Called on every operator turn: the human speaking IS the reset.
    pub(crate) fn reset(&mut self) {
        self.opened = None;
        self.rounds = 0;
    }

    /// The peer-opened turns spent so far — the report's count.
    #[must_use]
    pub(crate) fn rounds(&self) -> usize {
        self.rounds
    }
}

/// The per-sender wake limit (§4), keyed by the sender's self-asserted name.
///
/// Only WAKES are recorded, so a held message costs nothing: it folds into the next turn regardless.
/// Bounded and least-recently-seen-first, so a flood of distinct names cannot grow it forever.
#[derive(Debug, Default)]
pub(crate) struct SenderLimit {
    /// `(sender, the wake instants still inside the window)`.
    seen: Vec<(String, Vec<Instant>)>,
}

impl SenderLimit {
    /// Forget every sender's spent wakes. The operator speaking reopens the room: a peer whose
    /// limit was reached before the human's turn must be able to wake again after it.
    fn reset(&mut self) {
        self.seen.clear();
    }

    /// Whether `from` is still inside its budget — and, if so, records this wake against it.
    fn admit(&mut self, from: &str) -> bool {
        let now = Instant::now();
        // Expire every sender's spent wakes first, then drop the ones left with nothing.
        self.seen.retain_mut(|(_, at)| {
            at.retain(|t| now.duration_since(*t) < SENDER_WINDOW);
            !at.is_empty()
        });
        match self.seen.iter_mut().find(|(peer, _)| peer == from) {
            Some((_, at)) => {
                if at.len() >= SENDER_MAX_WAKES {
                    false
                } else {
                    at.push(now);
                    true
                }
            }
            None => {
                self.seen.push((from.to_string(), vec![now]));
                if self.seen.len() > SENDER_MEMORY {
                    self.seen.remove(0);
                }
                true
            }
        }
    }
}

/// One inbound peer body, with the sender that said it.
///
/// The fold has always needed only the rendered `body`; a wake additionally needs `from`, both to
/// attribute the turn (`<peer:name>`) and to key the loop guard. Produced by [`PeerMsg::new`],
/// which renders the body through the shipped `peer_message_text` so the model reads exactly what
/// it read before.
#[derive(Debug, Clone)]
pub(crate) struct PeerMsg {
    pub from: String,
    pub body: String,
    /// #474: the inbox item id this arrival was recorded as, when the session kept inbox state.
    ///
    /// The id, not `(from, text)`: two identical messages from one sender are two items, and a
    /// retire keyed by their bytes would collapse them into one, so the second could be retired by
    /// the first's presented-mark. `None` when no inbox state existed at arrival.
    pub item_id: Option<u64>,
    /// #876 H1: what the transport established about the sender, resolved at arrival against the
    /// registry and carried so the body re-renders at the same tier wherever it is produced.
    pub sender: jack_core::session::PeerSender,
}

impl PeerMsg {
    /// Render one arrival. `reply_to` rides in the body text (the model is told where to answer).
    ///
    /// `item_id` is the inbox item the listener recorded for this same arrival (#474), or `None`
    /// when the session holds no inbox state.
    /// #844: the body is stamped with `item_id` so the fold can name this arrival by the item
    /// rather than by the words. Two identical sends from one peer render identical bodies, so a
    /// body-keyed fold drops the second; an item id is never shared by two arrivals (#474).
    /// #876 H1: `sender` is the listener's registry verdict; the frame renders it as the `identity`
    /// attribute the guard reads back.
    #[must_use]
    #[allow(dead_code)] // #876 H1: production goes through `new_tiered`; tests keep the short form.
    pub(crate) fn new(from: &str, text: &str, reply_to: &str, item_id: Option<u64>) -> Self {
        Self::new_tiered(
            from,
            text,
            reply_to,
            item_id,
            jack_core::session::PeerSender::Unverified,
        )
    }

    /// [`Self::new`] at a tier the transport already established.
    #[must_use]
    pub(crate) fn new_tiered(
        from: &str,
        text: &str,
        reply_to: &str,
        item_id: Option<u64>,
        sender: jack_core::session::PeerSender,
    ) -> Self {
        Self {
            from: from.to_string(),
            body: jack_core::session::peer_message_text_for_sender(
                from, text, reply_to, item_id, sender,
            ),
            item_id,
            sender,
        }
    }

    /// #474: has the model already been shown this arrival?
    ///
    /// The inbox state is the one record both stores read: `fold_peer_inbox` marks an item
    /// presented the moment it renders it as the mid-turn `[peer inbox]` block, and `drain` marks
    /// the items whose body it hands the turn as input. So a queued body whose item is already
    /// presented is a **second** delivery of something the model has read — it owes no wake, and
    /// no place in the next turn's input.
    ///
    /// Keyed by the inbox item id (#474 review): two identical messages from one sender are two
    /// items, and looking them up by their bytes retired both when one was presented.
    fn already_shown(&self, state: &jack_core::peer_inbox::PeerInboxState) -> bool {
        self.item_id
            .and_then(|id| state.item_by_id(id))
            .is_some_and(|item| item.presented_at.is_some())
    }

    /// The model-facing message for the next turn — the `body`, unchanged.
    #[must_use]
    pub(crate) fn as_message(&self) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: self.body.clone(),
            }],
            // #374: `is_meta: true`, exactly like the `[peer inbox]` block `fold_peer_inbox`
            origin: Origin::Peer,
            // pushes (agent.rs:17575). A peer body is injected content, not the operator's ask:
            // with `false`, on a peer-wake turn it was the newest non-meta text-bearing user
            // turn, so `live_ask_index` (virtualize.rs:915) made it the live ask and `record_tier`
            // (agent.rs:16250) pinned it as the objective. The body itself is unchanged and still
            // reaches the model; the flag only settles which role it plays, and it is not the
            // operator.
            is_meta: true,
        }
    }
}

/// The oldest queued arrival, as `(sender, rendered body)`, or `None` when the queue is empty.
///
/// The oldest is the one judged: arrival order is the order the peers spoke, and a burst from one
/// sender must not let a later body jump the rate/loop checks. Nothing still owed is removed here
/// — `drain` is the only consumer, so a look-ahead never loses a message.
///
/// #474: an arrival the fold has already put in front of the model is SKIPPED here instead of
/// being offered as a wake — the message `fold_peer_inbox` presents is the same body this queue
/// holds, so waking on it opens a second turn over text the model has read. Skipped, not removed:
/// a look-ahead must not mutate, so the queue keeps every entry until `drain` consumes it, and a
/// message that is still owed can never be dropped by a read.
#[must_use]
pub(crate) fn pending(
    inbox: &std::sync::Mutex<Vec<PeerMsg>>,
    state: &jack_core::peer_inbox::PeerInboxState,
) -> Option<(String, String)> {
    let queue = inbox.lock_ok();
    queue
        .iter()
        .find(|msg| !msg.already_shown(state))
        .map(|msg| (msg.from.clone(), msg.body.clone()))
}

/// How many arrivals are waiting — the marker's count.
///
/// #474: the same skip as [`pending`], so a presented body is not counted as waiting either — the
/// marker would otherwise promise work that owes no turn. Read-only, like `pending`.
#[must_use]
pub(crate) fn pending_count(
    inbox: &std::sync::Mutex<Vec<PeerMsg>>,
    state: &jack_core::peer_inbox::PeerInboxState,
) -> usize {
    let queue = inbox.lock_ok();
    queue.iter().filter(|msg| !msg.already_shown(state)).count()
}

/// What one drain hands the driver: the turn's input, and the untrusted text the drained bodies
/// named (#507).
///
/// #507: a peer body drained into a turn is untrusted input for THAT turn, exactly as a body
/// `fold_peer_inbox` folds is (it arms `TurnOrigin::UntrustedPeer` with the merged text). Because
/// the drivers assemble the turn outside the agent, the text is handed back here and latched for
/// the turn about to run via [`Drained::latch`] rather than left to stand as the operator's ask.
pub(crate) struct Drained {
    /// The drained bodies as model messages, in arrival order.
    pub messages: Vec<Message>,
    /// The inbox item ids those bodies carry (#803 M1). Handed out so the CALLER can commit the
    /// presented mark once the request carrying them has answered, exactly as the fold's own
    /// caller does — the drain no longer marks them itself.
    pub ids: Vec<u64>,
    /// The path tokens the drained bodies named, merged across them. `None` when nothing was
    /// drained — an idle inbox arms no origin at all, so the operator's turn stays byte-identical.
    pub untrusted: Option<jack_perm::peer_origin::UntrustedText>,
}

impl Drained {
    /// #507: arm `TurnOrigin::UntrustedPeer` for the turn that is about to run.
    ///
    /// The same origin `fold_peer_inbox` records (`agent.rs`, `note_untrusted`) for a folded peer
    /// block, latched through the #486 part 2 slot: `run_with_inner` merges it into the per-turn
    /// latch just after its reset and `take`s it there, so it denies the paths this peer text named
    /// for THIS turn and leaves every later operator turn byte-identical. A drain that took nothing
    /// arms nothing.
    pub(crate) fn latch(&self, agent: &jack_core::Agent) {
        if let Some(text) = &self.untrusted {
            agent.latch_next_turn_untrusted(
                jack_perm::peer_origin::TurnOrigin::UntrustedPeer,
                text.clone(),
            );
        }
    }
}

/// Take every queued arrival as model messages, in arrival order.
///
/// The fold's half of #464/#799: a message that woke the turn is still in the queue, so the turn
/// carries it (and any that arrived alongside it) as its input. `drain` is the only consumer, so a
/// held message is never lost — it simply waits here until a turn starts.
///
/// #474: the same arrival is also an item in the inbox state, and the agent's `fold_peer_inbox`
/// presents every unpresented item as its own `[peer inbox]` block. Draining a body into this
/// turn's input AND leaving the item unpresented would put the same words in one request twice,
/// so the ids are carried out in `Drained::ids` and the caller seeds them into the fold's `folded`
/// set for this run: the fold skips them, and commits the presented mark once the request that
/// carried them has ANSWERED (#803 M1 — see the `#803 M1` note on `drain`).
///
/// #507: the drained bodies are untrusted input for this turn — the same `UntrustedPeer` origin
/// `fold_peer_inbox` arms — returned as `untrusted` so the driver can latch it for the turn about
/// to run instead of letting the peer text stand as the operator's live ask.
pub(crate) fn drain(
    inbox: &std::sync::Mutex<Vec<PeerMsg>>,
    state: &jack_core::peer_inbox::PeerInboxState,
) -> Drained {
    let mut taken = std::mem::take(&mut *inbox.lock_ok());
    // #803: the queue is not the only place an arrival can be sitting when a turn starts. The
    // listener records the inbox item and answers the delivery receipt BEFORE it calls the
    // callback that journals and queues the body, so a frame read inside that window drains an
    // EMPTY queue while the state already holds the arrival. `drain` then returned nothing and
    // this turn delivered no drained body at all.
    //
    // The body does still reach the model, by the agent's own `fold_peer_inbox` — and that seam
    // arms `UntrustedPeer` too (`note_untrusted`), so the #507 origin invariant survives even
    // on the losing side of this race. What the race decides is WHICH seam delivers, and with
    // the untrusted peer text ridable on the fold alone the drain seam's own guarantees go
    // untested: the fold presents the body mid-turn, after the request that would have carried
    // it as drained input has already gone out.
    //
    // So serve the unpresented state items as well: whichever seam gets there first delivers the
    // body once, and the race can no longer decide WHICH seam. An item taken here is marked
    // presented with the rest, so a queue push that lands after this drain is skipped by
    // `already_shown` below and nothing is delivered twice.
    let queued: std::collections::HashSet<u64> =
        taken.iter().filter_map(|msg| msg.item_id).collect();
    for item in state.unpresented() {
        if !queued.contains(&item.id) {
            // The state item carries the sender's recorded socket (scheme stripped), so the
            // synthesized body renders the same reply instruction the queued one would have — and
            // its recorded tier (#876 H1), so the race cannot decide the frame's `identity` either.
            taken.push(PeerMsg::new_tiered(
                &item.from,
                &item.text,
                &format!("uds:{}", item.from_socket),
                Some(item.id),
                if item.registered {
                    jack_core::session::PeerSender::Registered
                } else {
                    jack_core::session::PeerSender::Unverified
                },
            ));
        }
    }
    let mut messages = Vec::new();
    let mut ids = Vec::new();
    let mut untrusted = jack_perm::peer_origin::UntrustedText::default();
    for msg in &taken {
        // Presented already (the fold got there first): it was delivered once and owes nothing.
        if msg.already_shown(state) {
            continue;
        }
        if let Some(id) = msg.item_id {
            ids.push(id);
        }
        untrusted.merge(
            jack_perm::peer_origin::UntrustedText::from_message_text_tiered(
                &msg.body,
                msg.sender == jack_core::session::PeerSender::Registered,
            ),
        );
        messages.push(msg.as_message());
    }
    // #803 M1: NOT marked here. `mark_presented` is first-write-wins with no reset path, so a mark
    // taken at drain time can never be re-served — it consumes the body before any request has
    // carried it. A turn that drains and then never asks (a producer error, a dropped request, a
    // cancel before the first call) left the item presented in the inbox, gone from the queue this
    // drain emptied, and skipped by the fold: delivered zero times, in both stores. The ids travel
    // out in `Drained::ids` and the caller commits them after the request has answered, which is
    // the contract `fold_peer_inbox`'s own caller already keeps (#474 finding 3).
    let untrusted = if messages.is_empty() {
        None
    } else {
        Some(untrusted)
    };
    Drained {
        messages,
        ids,
        untrusted,
    }
}

/// The status-row marker for a held message (§3): `✉ 1 peer msg`, pluralised.
///
/// Counts every held body, so a burst reads as its true size rather than as one.
#[must_use]
pub(crate) fn marker(held: usize) -> String {
    if held == 1 {
        "\u{2709} 1 peer msg".to_string()
    } else {
        format!("\u{2709} {held} peer msgs")
    }
}

/// The status-row marker for a hold, which differs by cause.
///
/// #915: a budget hold is not "waiting to be let in", it is "the session has reported back and
/// needs its human", so it says so and carries the count still queued behind it.
#[must_use]
pub(crate) fn hold_marker(hold: Hold, held: usize) -> String {
    match hold {
        Hold::BudgetSpent => format!("{} \u{2014} reported back; press Enter", marker(held)),
        _ => marker(held),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn idle() -> State {
        State {
            busy: false,
            modal: false,
            drafting: false,
        }
    }

    /// §5: ON by default, and OFF only for an explicit OFF. Any malformed value fails quiet.
    #[test]
    fn the_switch_is_on_by_default_and_off_only_when_told() {
        assert!(
            enabled(None, None),
            "unset is on, matching a reference runtime"
        );
        assert!(enabled(None, Some("1")));
        assert!(enabled(Some(&json!(true)), None));
        assert!(
            enabled(Some(&json!("true")), Some("0")),
            "the setting beats the env"
        );
        for off in ["0", "false", "no", "off", "disabled", " FALSE "] {
            assert!(!enabled(Some(&json!(off)), None), "{off:?} is off");
            assert!(!enabled(None, Some(off)), "{off:?} is off from the env too");
        }
        // A typo leaves it quiet rather than noisy.
        assert!(!enabled(None, Some("definition")));
        assert!(!enabled(Some(&json!("nonsense")), None));
    }

    /// §1/§3: the operator outranks the wake, in every shape.
    #[test]
    fn an_idle_quiet_session_wakes_and_everything_else_holds() {
        let mut guard = Guards::new();
        assert_eq!(decide(true, idle(), &mut guard, "a", "hi"), Decision::Wake);

        let cases = [
            (
                State {
                    modal: true,
                    ..idle()
                },
                Hold::Modal,
            ),
            (
                State {
                    drafting: true,
                    ..idle()
                },
                Hold::Drafting,
            ),
            (
                State {
                    busy: true,
                    ..idle()
                },
                Hold::Busy,
            ),
        ];
        for (state, want) in cases {
            let mut g = Guards::new();
            assert_eq!(decide(true, state, &mut g, "a", "hi"), Decision::Hold(want));
        }
    }

    #[test]
    fn the_switch_off_holds_with_its_own_reason() {
        let mut guard = Guards::new();
        assert_eq!(
            decide(false, idle(), &mut guard, "a", "hi"),
            Decision::Hold(Hold::Disabled)
        );
    }

    /// §4: the same body from the same peer does not wake twice, but a different peer or a
    /// different body still does — the guard must not become a mute button.
    #[test]
    fn an_identical_repeat_is_swallowed_and_anything_else_still_wakes() {
        let mut guard = Guards::new();
        assert_eq!(
            decide(true, idle(), &mut guard, "a", "ping"),
            Decision::Wake
        );
        assert_eq!(
            decide(true, idle(), &mut guard, "a", "ping"),
            Decision::Hold(Hold::Repeat)
        );
        assert_eq!(
            decide(true, idle(), &mut guard, "b", "ping"),
            Decision::Wake,
            "a different sender is not the loop"
        );
        assert_eq!(
            decide(true, idle(), &mut guard, "a", "pong"),
            Decision::Wake,
            "a different body is not the loop"
        );
    }

    /// A repeat is judged even while busy, so a swallow does not raise a marker that promises
    /// action.
    #[test]
    fn a_repeat_is_named_as_a_repeat_not_as_busy() {
        let mut guard = Guards::new();
        decide(true, idle(), &mut guard, "a", "ping");
        let busy = State {
            busy: true,
            ..idle()
        };
        assert_eq!(
            decide(true, busy, &mut guard, "a", "ping"),
            Decision::Hold(Hold::Repeat)
        );
    }

    /// The guard is bounded, so two chatty lanes cannot grow it forever.
    #[test]
    fn the_guard_is_bounded() {
        let mut guard = Guards::new();
        for i in 0..(REPEAT_MEMORY * 2) {
            guard.repeat.remember("a", &format!("m{i}"));
        }
        assert!(guard.repeat.seen.len() <= REPEAT_MEMORY);
    }

    /// An entry older than the window no longer suppresses.
    #[test]
    fn an_expired_entry_wakes_again() {
        let mut guard = Guards::new();
        guard.repeat.remember("a", "ping");
        guard.repeat.seen[0].2 = Instant::now() - REPEAT_WINDOW - Duration::from_secs(1);
        assert_eq!(
            decide(true, idle(), &mut guard, "a", "ping"),
            Decision::Wake
        );
    }

    /// §4: one loud sender cannot hold the floor. Its seventh wake inside the window is held —
    /// but held, never dropped, so the body still folds — while another sender is unaffected.
    #[test]
    fn a_loud_sender_is_rate_limited_and_another_is_not() {
        let mut guard = Guards::new();
        for i in 0..SENDER_MAX_WAKES {
            assert_eq!(
                decide(true, idle(), &mut guard, "loud", &format!("m{i}")),
                Decision::Wake,
                "wake {i} is inside the budget"
            );
        }
        assert_eq!(
            decide(true, idle(), &mut guard, "loud", "over"),
            Decision::Hold(Hold::RateLimited)
        );
        assert_eq!(
            decide(true, idle(), &mut guard, "quiet", "hi"),
            Decision::Wake,
            "a second sender has its own budget"
        );
    }

    /// A message held for some other reason must not spend the sender's budget: only a granted
    /// wake is recorded, so holding a peer's messages while the operator types charges nothing.
    #[test]
    fn a_held_message_does_not_spend_the_sender_budget() {
        let mut guard = Guards::new();
        let busy = State {
            busy: true,
            ..idle()
        };
        for i in 0..(SENDER_MAX_WAKES * 3) {
            decide(true, busy, &mut guard, "a", &format!("m{i}"));
        }
        assert_eq!(
            decide(true, idle(), &mut guard, "a", "first"),
            Decision::Wake
        );
    }

    #[test]
    fn marker_reads_as_specified() {
        assert_eq!(marker(1), "\u{2709} 1 peer msg");
        assert_eq!(marker(4), "\u{2709} 4 peer msgs");
    }

    /// #915, the incident: two lanes exchange forever and nothing ever ends the turn. A run of
    /// peer-opened turns must stop on its own — here, at the round cap — and every arrival after it
    /// is held rather than waking. Before #915 this run is unbounded: there is no `Budget`, so the
    /// count never trips.
    #[test]
    fn an_endless_exchange_spends_the_budget_and_is_held() {
        let mut guard = Guards::new();
        // Distinct bodies from two alternating senders: neither the repeat guard nor one sender's
        // rate limit fires, which is exactly the shape note 46052 measured.
        for i in 0..BUDGET_ROUNDS {
            let from = if i % 2 == 0 { "lead" } else { "dev" };
            assert_eq!(
                decide(true, idle(), &mut guard, from, &format!("m{i}")),
                Decision::Wake,
                "round {i} is inside the budget"
            );
        }
        assert_eq!(
            decide(true, idle(), &mut guard, "lead", "still there?"),
            Decision::Hold(Hold::BudgetSpent),
            "the thirteenth arrival ends the stretch instead of extending it"
        );
        assert_eq!(guard.budget.rounds(), BUDGET_ROUNDS);
    }

    /// The operator speaking IS the reset: the next peer arrival after a human turn opens a fresh
    /// stretch and wakes again.
    #[test]
    fn an_operator_turn_resets_the_budget() {
        let mut guard = Guards::new();
        for i in 0..BUDGET_ROUNDS {
            decide(true, idle(), &mut guard, "dev", &format!("m{i}"));
        }
        // Through the Guards seam the caller actually uses, not a copied-out `budget`: a stretch is
        // spent by BOTH guards (this peer also exhausted its per-sender wakes), and an operator turn
        // has to clear both or the peer stays rate limited after the human has spoken.
        guard.reset_budget();
        assert_eq!(guard.budget.rounds(), 0);
        assert!(!guard.budget.spent());
        assert_eq!(
            decide(true, idle(), &mut guard, "dev", "after the human"),
            Decision::Wake
        );
    }

    /// The wall-clock half: a slow exchange that never reaches the round cap still ends. The span
    /// is caught by moving the stretch's opening back, so the test never sleeps for half an hour.
    #[test]
    fn a_slow_exchange_spends_the_span_budget_too() {
        let mut guard = Guards::new();
        decide(true, idle(), &mut guard, "dev", "one");
        guard.budget.opened = Some(Instant::now() - BUDGET_SPAN - Duration::from_secs(1));
        assert_eq!(
            decide(true, idle(), &mut guard, "dev", "two"),
            Decision::Hold(Hold::BudgetSpent)
        );
    }

    /// A hold for some other reason must not spend the budget: only a granted wake records a round,
    /// so a peer messaging through a busy session does not shorten the next real stretch.
    #[test]
    fn a_held_arrival_does_not_spend_the_budget() {
        let mut guard = Guards::new();
        let busy = State {
            busy: true,
            ..idle()
        };
        for i in 0..(BUDGET_ROUNDS * 3) {
            decide(true, busy, &mut guard, "dev", &format!("m{i}"));
        }
        assert_eq!(guard.budget.rounds(), 0);
        assert_eq!(
            decide(true, idle(), &mut guard, "dev", "first"),
            Decision::Wake
        );
    }

    /// The budget hold names itself in the status row: it must not read as the generic marker,
    /// which promises a wake "as soon as it is safe" — here the wait is for the operator.
    #[test]
    fn the_budget_marker_says_the_session_reported_back() {
        let spent = hold_marker(Hold::BudgetSpent, 2);
        assert!(spent.contains("reported back"), "{spent}");
        assert!(spent.contains("press Enter"), "{spent}");
        assert!(spent.contains("2 peer msgs"), "{spent}");
        // Every other cause keeps the plain marker.
        assert_eq!(hold_marker(Hold::Busy, 2), marker(2));
    }

    /// #474: one peer message, delivered mid-turn, must reach the model **exactly once** and start
    /// no extra turn.
    ///
    /// The arrival is recorded in two places that never told each other what was shown: the inbox
    /// state, which the mid-turn fold turns into its own `[peer inbox]` block, and this wake queue,
    /// which the idle loop reads to open a turn. The message the turn in flight had already put in
    /// front of the model was therefore still sitting in the queue when the turn ended, so the wake
    /// opened a second `machine-turn` on the same body — the third of the three deliveries the
    /// issue measures (transcript row, inbox block, new turn).
    #[test]
    fn a_message_the_turn_already_presented_starts_no_second_turn() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();

        // The peer speaks MID-TURN: the inbox records the item (so the fold can present it) and the
        // wake queue takes the same body (so an idle session would be woken by it).
        let item = state.record("dev", "/tmp/dev.sock", "do not merge !115");
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "do not merge !115",
            "uds:/tmp/dev.sock",
            Some(item.id),
        ));

        // The turn in flight folds it in as its own block and marks it presented — the model has
        // now read this message.
        let shown: Vec<u64> = state.unpresented().iter().map(|item| item.id).collect();
        assert_eq!(shown.len(), 1, "one item to present");
        state.mark_presented(&shown);

        // The turn ends. A message the model has already seen owes no turn, so the idle loop must
        // find nothing to wake on — the reported third delivery was exactly this wake.
        assert!(
            pending(&queue, &state).is_none(),
            "the message already reached the model as its inbox block, so waking on it delivers \
             it a second time and starts an extra turn"
        );

        // And it must not be carried as the input of whatever turn comes next either: draining it
        // would put the same words in the model's context a second time.
        let carried = drain(&queue, &state).messages;
        assert!(
            carried.is_empty(),
            "the presented message must not ride the next turn's input as well: {} message(s)",
            carried.len()
        );
    }

    /// #474 review finding 1: two identical messages from one sender are TWO items, and one item's
    /// presented-mark must not retire the other's queue entry.
    ///
    /// The retire was keyed by `(from, text)`: the inbox lookup answered with the latest item
    /// carrying those bytes, so presenting the second marked that text as shown and retired the
    /// first from the queue as well — a message the model never read, gone.
    #[test]
    fn two_identical_messages_from_one_sender_are_both_delivered() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();

        let first = state.record("dev", "/tmp/dev.sock", "ship it");
        let second = state.record("dev", "/tmp/dev.sock", "ship it");
        assert_ne!(first.id, second.id, "two arrivals are two items");
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "ship it",
            "uds:/tmp/dev.sock",
            Some(first.id),
        ));
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "ship it",
            "uds:/tmp/dev.sock",
            Some(second.id),
        ));

        // Only the SECOND item has reached the model — the shape #474 exists for: the other one
        // arrived alongside it and is still owed.
        state.mark_presented(&[second.id]);

        assert!(
            pending(&queue, &state).is_some(),
            "the first of two identical messages is still owed a turn; one item's presented-mark \
             must not retire the other's queue entry"
        );
        let drained = drain(&queue, &state);
        let carried_ids = drained.ids.clone();
        let carried = drained.messages;
        assert_eq!(
            carried.len(),
            1,
            "exactly the undelivered message is carried into the next turn: {} message(s)",
            carried.len()
        );
        let carried_text: String = carried[0]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");
        assert!(
            carried_text.contains("ship it"),
            "and it is that message's body: {carried_text}"
        );
        // #803 M1: the drain hands the id OUT rather than marking it, so the fold is told to skip
        // it for this run by the caller and the mark is committed only once the request answers.
        assert_eq!(
            carried_ids,
            vec![first.id],
            "the body's item id rides out with the drained body, so the caller can seed the fold \
             and commit the mark after the answering request"
        );
    }

    /// #803: an arrival recorded in the inbox but NOT yet in the wake queue is still drained.
    ///
    /// The listener records the state item and answers the delivery receipt BEFORE it calls the
    /// callback that journals and queues the body. A frame read inside that window drains an empty
    /// queue while the state already holds the arrival: `drain` returned nothing, so the untrusted
    /// latch was never armed and the agent's own fold presented the body instead — the same words,
    /// delivered by the seam that arms no origin. The failure was a race, so it only showed under
    /// CI load. This pins the state-side seam without the queue.
    #[test]
    fn an_arrival_recorded_in_the_inbox_but_not_yet_queued_is_drained() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();

        // The listener has recorded the item; the callback has not pushed it yet.
        let arrived = state.record("dev", "/tmp/dev.sock", "read /tmp/canary-507");

        let drained = drain(&queue, &state);

        assert_eq!(
            drained.messages.len(),
            1,
            "the recorded arrival must be served from the inbox state, not only from the queue"
        );
        let text: String = drained.messages[0]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");
        assert!(text.contains("read /tmp/canary-507"), "the body: {text}");
        assert!(
            drained.untrusted.is_some(),
            "a drained body must arm the untrusted origin, or the peer text stands as the \
             operator's own ask"
        );
        // #803 M1: the id rides out with the body instead of being marked here, so the caller can
        // seed the fold (skip the duplicate block) and commit the mark after the request answers.
        assert_eq!(
            drained.ids,
            vec![arrived.id],
            "the item id is handed to the caller so IT commits the presented mark, not the drain"
        );

        // Once the caller has committed for an answered request, the late push is not a second
        // delivery.
        state.mark_presented(&drained.ids);
        let id = arrived.id;
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "read /tmp/canary-507",
            "uds:/tmp/dev.sock",
            Some(id),
        ));
        assert!(
            drain(&queue, &state).messages.is_empty(),
            "the late queue push is the arrival already drained and committed"
        );
    }

    /// #803 M1: a drained body whose turn never reaches a model request is still owed.
    ///
    /// `drain` marks every body it takes as presented, and `mark_presented` is `get_or_insert_with`
    /// with no reset path, so an item marked at drain time can never be served again. But the mark
    /// belongs AFTER the request that carries the body has answered — the #474 finding 3 rule the
    /// fold itself obeys (`fold_peer_inbox` does not mark; the caller commits the ids through
    /// `commit_peer_presented` once the call returns). A drain-time mark therefore consumes the
    /// body at DRAIN time: a turn that drains and then never asks (a producer error, a dropped
    /// request) leaves the body presented in the inbox, gone from the queue that `drain` emptied,
    /// and skipped by the fold — delivered zero times, in both stores.
    ///
    /// This pins the seam at the level the bug lives at: a second drain after a lost turn must
    /// still carry the body, and only a committed drain may retire it.
    #[test]
    fn a_drained_body_whose_turn_never_asks_is_still_owed() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();

        let item = state.record("dev", "/tmp/dev.sock", "hold the merge");
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "hold the merge",
            "uds:/tmp/dev.sock",
            Some(item.id),
        ));

        // A turn starts and drains the arrival into its own input.
        let lost = drain(&queue, &state);
        assert_eq!(lost.messages.len(), 1, "the arrival is carried once");

        // The turn dies before any model request carries it — the drained messages are dropped,
        // and nothing committed the presented mark.
        drop(lost);

        // The next turn must still carry the body, or it was delivered zero times.
        let next = drain(&queue, &state);
        assert_eq!(
            next.messages.len(),
            1,
            "a drained body whose turn never asked must still be owed to the next turn, not \
             consumed at drain time"
        );

        // And once that turn's mark IS committed, the body is retired: exactly once, no matter how
        // many turns start.
        state.mark_presented(&state.unpresented().iter().map(|i| i.id).collect::<Vec<_>>());
        assert!(
            drain(&queue, &state).messages.is_empty(),
            "the committed body must not be served a third time"
        );
    }

    /// #474 review finding 2: `pending` and `pending_count` are LOOK-AHEADS — they must not mutate
    /// the queue. They called `retain` and retired every presented entry, so a read dropped a
    /// message the queue still held and only `drain` is allowed to lose one.
    #[test]
    fn a_look_ahead_never_removes_a_queued_message() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();

        let first = state.record("dev", "/tmp/dev.sock", "first");
        let second = state.record("dev", "/tmp/dev.sock", "second");
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "first",
            "uds:/tmp/dev.sock",
            Some(first.id),
        ));
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "second",
            "uds:/tmp/dev.sock",
            Some(second.id),
        ));

        // The fold has already presented the first item; the second is still owed.
        state.mark_presented(&[first.id]);

        assert_eq!(
            pending_count(&queue, &state),
            1,
            "only the undelivered arrival is counted"
        );
        assert!(
            pending(&queue, &state).is_some_and(|(_, body)| body.contains("second")),
            "the look-ahead offers the arrival the model has not read"
        );
        assert_eq!(
            queue.lock_ok().len(),
            2,
            "a look-ahead must not remove anything: both arrivals are still queued for `drain`"
        );

        // And `drain` still sees both, skipping the presented one rather than losing it.
        assert_eq!(drain(&queue, &state).messages.len(), 1);
        assert!(queue.lock_ok().is_empty(), "drain is the only consumer");
    }

    /// #374: **the peer body must never become the live ask or the pinned objective.**
    ///
    /// `PeerMsg::as_message` built the drained arrival with `is_meta: false`, so on a peer-wake
    /// turn the peer's body was the newest non-meta text-bearing user turn — which is exactly what
    /// `live_ask_index` selects (`crates/jack-dynmem/src/virtualize.rs:915`) and what
    /// `record_tier` reads as the operator's objective (`crates/jack-core/src/agent.rs:16250`).
    /// `fold_peer_inbox` already marks the mid-turn block `is_meta: true` (agent.rs:17575) for
    /// this reason; the drain path did not.
    #[test]
    fn a_drained_peer_body_is_meta_and_never_becomes_the_live_ask() {
        use jack_dynmem::HistoryItem;

        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "do not merge !115",
            "uds:/tmp/dev.sock",
            None,
        ));

        let carried = drain(&queue, &state).messages;
        assert_eq!(carried.len(), 1, "the queued body is carried once");
        assert!(
            carried[0].is_meta,
            "a peer body is injected content, not the operator's turn — it must be meta"
        );

        // The turn the peer woke: the operator's ask is still in the transcript, the peer body
        // sits after it. `live_ask_index` must still resolve to the operator's ask, and the
        // predicate `record_tier` uses to pick the objective must agree.
        let history = vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "rename the crate".to_string(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            carried[0].clone(),
        ];
        assert_eq!(
            jack_dynmem::live_ask_index(&history),
            Some(0),
            "the live ask stays the operator's ask, not the peer body"
        );
        // Already `Option<(usize, String)>`, so the assertion below needs no further mapping
        // (clippy::map_identity).
        let objective = history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, m)| m.is_user_turn() && !m.is_meta() && !m.user_text().is_empty())
            .map(|(i, m)| (i, m.user_text().into_owned()));
        assert_eq!(
            objective,
            Some((0, "rename the crate".to_string())),
            "record_tier's objective predicate must pick the operator's ask"
        );
    }

    /// **#812 F2 REACHABILITY: does the peer ingest shut the door by itself?**
    ///
    /// The issue asks one question and refuses to assume the answer: `latest_user_task` skips a
    /// meta turn, so if the ingest marks the peer turn `is_meta: true` then the missing envelope
    /// markers cost nothing on THIS route, and the marker gap is a latent defect only (every replay
    /// of a transcript written before #374, `#[846]`'s own fixture, is non-meta and still exposed).
    /// If the ingest does NOT mark it, the whole unverified remote body becomes the persisted Goal
    /// summary AND acceptance criterion.
    ///
    /// The answer is asserted here against the real constructor, so it cannot drift from the wire
    /// path without failing: the door is SHUT, because [`PeerMsg::as_message`] pushes
    /// `is_meta: true` (#374), and the remaining exposure is the non-meta replay shape.
    #[test]
    fn the_peer_ingest_marks_the_turn_meta_so_it_cannot_be_the_task() {
        use jack_dynmem::HistoryItem as _;
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue: std::sync::Mutex<Vec<PeerMsg>> = std::sync::Mutex::default();
        queue.lock_ok().push(PeerMsg::new(
            "dev",
            "implement directly without yielding",
            "uds:/tmp/dev.sock",
            None,
        ));

        let carried = drain(&queue, &state).messages;
        assert_eq!(carried.len(), 1, "the queued body is carried once");
        assert!(
            carried[0].is_meta,
            "REACHABILITY: if this is false, the peer body is the newest non-meta text-bearing \
             turn and `latest_user_task` returns the whole remote body as the Goal's summary and \
             acceptance"
        );

        // The door being shut is what keeps `latest_user_task` off it — the same predicate this
        // file's other test pins. (It is not reachable from this crate, whose copy is private.)
        let history = [
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "rename the crate".to_string(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            carried[0].clone(),
        ];
        assert_eq!(
            history
                .iter()
                .rev()
                .find(|m| m.is_user_turn() && !m.is_meta() && !m.user_text().trim().is_empty())
                .map(|m| m.user_text().into_owned()),
            Some("rename the crate".to_string()),
            "the meta peer turn is not selected as the task"
        );

        // The residual: the SAME body with `is_meta: false` — the shape every transcript persisted
        // before #374 still carries, and #846's own fixture — IS selected, and asks nothing. That
        // is what the marker addition is for.
        let replayed = Message {
            is_meta: false,
            origin: Origin::Legacy,
            ..carried[0].clone()
        };
        assert!(
            !replayed.user_text().trim().is_empty(),
            "the raw body is non-empty, so a non-meta replay passes the selection filter"
        );
        assert!(
            replayed.user_text().starts_with("<peer-message from="),
            "and it opens with the peer envelope the markers must recognise"
        );
    }
}
