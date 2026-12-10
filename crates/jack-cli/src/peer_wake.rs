//! #799: an inbound peer message to an **idle** session starts a turn (reference-runtime parity).
//!
//! Before this, a peer message was only ever folded into the NEXT turn (`turn::drain_peer_messages`
//! at turn start), so an idle lead sat on unread messages until the operator typed. #799 measured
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
//! §1's attribution is a property of the turn, not of this decision: a peer-started turn renders
//! as `<peer:name>`, never as the operator's own turn (see `UiEvent::PeerTurn`). Because the turn
//! is autonomous it also never counts as operator approval (§4) — a permission raised inside it
//! still waits for the human.
//!
//! [`PeerInboundGate`]: jack_core::session::PeerInboundGate

use jack_core::MutexExt;
use jack_provider::{ContentBlock, Message, Role};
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
}

/// Both §4 guards, held together so the decision takes one handle and the caller cannot pair a
/// repeat memory with the wrong limit.
#[derive(Debug, Default)]
pub(crate) struct Guards {
    repeat: RepeatGuard,
    wakes: SenderLimit,
}

impl Guards {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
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
    // Judged last of the holds: a message held for any other reason should not spend this peer's
    // budget, and `admit` records the wake only when it actually grants one.
    if !guards.wakes.admit(from) {
        return Decision::Hold(Hold::RateLimited);
    }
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
}

impl PeerMsg {
    /// Render one arrival. `reply_to` rides in the body text (the model is told where to answer).
    #[must_use]
    pub(crate) fn new(from: &str, text: &str, reply_to: &str) -> Self {
        Self {
            from: from.to_string(),
            body: jack_core::session::peer_message_text(from, text, reply_to),
        }
    }

    /// The model-facing message for the next turn — the `body`, unchanged.
    #[must_use]
    pub(crate) fn as_message(&self) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: self.body.clone(),
            }],
            is_meta: false,
        }
    }
}

/// The oldest queued arrival, as `(sender, rendered body)`, or `None` when the queue is empty.
///
/// The oldest is the one judged: arrival order is the order the peers spoke, and a burst from one
/// sender must not let a later body jump the rate/loop checks. Nothing is removed here — `drain`
/// is still the only consumer, so a look-ahead never loses a message.
#[must_use]
pub(crate) fn pending(inbox: &std::sync::Mutex<Vec<PeerMsg>>) -> Option<(String, String)> {
    inbox
        .lock_ok()
        .first()
        .map(|msg| (msg.from.clone(), msg.body.clone()))
}

/// How many arrivals are waiting — the marker's count.
#[must_use]
pub(crate) fn pending_count(inbox: &std::sync::Mutex<Vec<PeerMsg>>) -> usize {
    inbox.lock_ok().len()
}

/// Take every queued arrival as model messages, in arrival order.
///
/// The fold's half of #464/#799: a message that woke the turn is still in the queue, so the turn
/// carries it (and any that arrived alongside it) as its input. `drain` is the only consumer, so a
/// held message is never lost — it simply waits here until a turn starts.
pub(crate) fn drain(inbox: &std::sync::Mutex<Vec<PeerMsg>>) -> Vec<Message> {
    std::mem::take(&mut *inbox.lock_ok())
        .iter()
        .map(PeerMsg::as_message)
        .collect()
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
}
