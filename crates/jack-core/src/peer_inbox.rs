//! The inbound peer **inbox state** (#876): every delivered peer message becomes its own item
//! with its own identity and state, so the model is never asked to notice a new message by
//! re-reading its own goal.
//!
//! Measured failure (issue #876, note 44265): a peer message arriving mid-turn was delivered and
//! in context, but the model checked it against the work already done, called it "nothing new",
//! and for seven minutes kept heading for a merge the message had explicitly forbidden. Delivery
//! was never the problem — the message had no identity of its own to be judged by.
//!
//! So Jack counts, and the model judges:
//!
//! - every message is **hashed**. Bytes identical to the previous message from the same sender
//!   are a [`Marker::Repeat`] and are shown marked `(repeat of message at HH:MM, unchanged)`; any
//!   other bytes are [`Marker::New`] and are shown marked `NEW — differs from the previous message
//!   from <sender>`. Two identical re-sends therefore cannot be mistaken for two asks, and a
//!   message that differs cannot be dismissed as the old one.
//! - every message carries an **item list**, derived by code from its own lines, so "the message
//!   held three new items" is a fact in the request rather than something the model must re-parse.
//! - offers the **delivery receipt** its sender is owed, which the turn writes back on the socket
//!   the message came from — the sender never has to ask whether it landed.
//!
//! State runs `new → receipted → answered` and only ever moves forward. A message is `answered`
//! when a `SendMessage` goes back to that peer, and an `answered` item stops being presented — so
//! the same item cannot be re-acknowledged step after step.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::mutex::MutexExt;

/// How an inbound message relates to the previous one from the same sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// Different bytes from that sender's previous message (or its first message).
    New,
    /// Byte-identical to that sender's previous message — collapsed, not re-asked.
    Repeat,
}

/// Where an item is in its life. Only ever moves forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemState {
    /// Arrived; not yet presented to the model.
    New,
    /// The delivery receipt went back to the sender; the model has not seen it yet.
    Receipted,
    /// A `SendMessage` went back to that peer. Stops being presented.
    Answered,
}

/// One inbound peer message, with the identity the model judges it by.
#[derive(Debug, Clone)]
pub struct InboxItem {
    /// Arrival order, unique within the session.
    pub id: u64,
    /// The sender's session name (`Frame.from`).
    pub from: String,
    /// The sender's socket path — the `uds:` reply address with the scheme stripped.
    pub from_socket: String,
    /// The message body, verbatim.
    pub text: String,
    /// Stable hash of [`Self::text`]; the duplicate test.
    pub hash: u64,
    /// `HH:MM` at arrival, for the `(repeat of message at HH:MM)` mark and the receipt.
    pub arrived: String,
    /// New or repeat, judged against the sender's previous message.
    pub marker: Marker,
    /// The `HH:MM` of the message this one repeats, when it is a repeat.
    pub repeats: Option<String>,
    /// The item list, one entry per line of the body.
    pub items: Vec<String>,
    /// Where the item is in its life.
    pub state: ItemState,
    /// `HH:MM` the model was first shown this item, or `None` while it has not been.
    pub presented_at: Option<String>,
    /// #876 H1: the sender's `replyTo` was the socket of a live registry entry naming it.
    ///
    /// Recorded at arrival because the drain re-renders a body from stored state on the losing
    /// side of the #803 race, and the tier has to survive that re-render: the frame the model gets
    /// is built from this item, so a flag kept only on the queue would flip a registered peer back
    /// to a stranger whenever the state won.
    pub registered: bool,
}

impl InboxItem {
    /// The `(repeat of message at HH:MM, unchanged)` / `NEW — …` mark the model sees.
    #[must_use]
    pub fn mark(&self) -> String {
        match self.marker {
            Marker::New => format!("NEW — differs from the previous message from {}", self.from),
            Marker::Repeat => format!(
                "(repeat of message at {}, unchanged)",
                self.repeats.as_deref().unwrap_or(&self.arrived)
            ),
        }
    }
}

/// The session's inbound inbox: items in arrival order, behind one shared lock.
///
/// Cheap to clone; every clone is the same inbox. One instance per session, held by the turn (to
/// present items), by the `SendMessage` runner (to mark them answered) and by the inbox listener
/// (to record arrivals and offer the receipt).
#[derive(Debug, Clone, Default)]
pub struct PeerInboxState {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug, Default)]
struct Inner {
    items: Vec<InboxItem>,
    next_id: u64,
}

/// epoch-seconds → `HH:MM` in UTC.
fn hhmm(secs: u64) -> String {
    let minutes = (secs / 60) % (24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn now_hhmm() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|_| "--:--".to_string(), |d| hhmm(d.as_secs()))
}

fn hash_of(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Split a body into its item list: one entry per non-blank line, bullets and numbering kept as
/// they were written. A single-line message is one item. Code counts the lines; the model decides
/// what each one asks for.
fn items_of(text: &str) -> Vec<String> {
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if lines.is_empty() {
        vec![text.trim().to_string()]
    } else {
        lines
    }
}

/// Words that, alone, make a message a pure acknowledgement (#876 note 44200: an outbound message
/// that adds no new content is a pure ack and must be refused rather than re-sent).
const ACK_WORDS: &[&str] = &[
    "received",
    "thanks",
    "thank you",
    "ack",
    "acked",
    "noted",
    "got it",
    "understood",
    "ok",
    "okay",
    "confirmed",
    "cheers",
    "will do",
    "on it",
    "sounds good",
];

impl PeerInboxState {
    /// An empty inbox.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an arriving message and return the item as stored, so the caller can write the
    /// receipt for it. The sender is taken as a stranger; [`Self::record_tiered`] carries the
    /// listener's registry verdict.
    ///
    /// The duplicate test is against that sender's **previous** message only: a repeat is a
    /// re-send of the message just before it, which is the shape the observed loop took. An
    /// identical message after a different one is new — the sender has come back to it.
    #[allow(dead_code)] // #876 H1: production goes through `record_tiered`; tests keep the short form.
    pub fn record(&self, from: &str, from_socket: &str, text: &str) -> InboxItem {
        self.record_tiered(from, from_socket, text, false)
    }

    /// [`Self::record`] with the listener's `replyTo` verdict (#876 H1).
    ///
    /// `registered` is recorded, never re-derived here: the registry lives above this crate. It
    /// has to be stored on the item rather than only on the queue because [`crate::peer_inbox`]'s
    /// state is re-rendered into a frame on the losing side of the #803 race, and a tier that
    /// lived only on the queue would flip a registered peer back to a stranger when the state won.
    pub fn record_tiered(
        &self,
        from: &str,
        from_socket: &str,
        text: &str,
        registered: bool,
    ) -> InboxItem {
        let hash = hash_of(text);
        let mut inner = self.inner.lock_ok();
        let previous = inner
            .items
            .iter()
            .rev()
            .find(|item| item.from_socket == from_socket)
            .map(|item| (item.hash, item.arrived.clone()));
        let (marker, repeats) = match previous {
            Some((prev_hash, prev_at)) if prev_hash == hash => (Marker::Repeat, Some(prev_at)),
            _ => (Marker::New, None),
        };
        let id = inner.next_id;
        inner.next_id += 1;
        let item = InboxItem {
            id,
            from: from.to_string(),
            from_socket: from_socket.to_string(),
            text: text.to_string(),
            hash,
            arrived: now_hhmm(),
            marker,
            repeats,
            items: items_of(text),
            state: ItemState::New,
            presented_at: None,
            registered,
        };
        inner.items.push(item.clone());
        item
    }

    /// Move `id` to [`ItemState::Receipted`] — called once the delivery receipt has gone back.
    pub fn mark_receipted(&self, id: u64) {
        let mut inner = self.inner.lock_ok();
        if let Some(item) = inner.items.iter_mut().find(|item| item.id == id) {
            if item.state == ItemState::New {
                item.state = ItemState::Receipted;
            }
        }
    }

    /// Move every open, **already-presented** item from the peer at `socket` to
    /// [`ItemState::Answered`] — called when a `SendMessage` goes back to that peer. Returns how
    /// many items were closed.
    ///
    /// `presented_at.is_some()` is the guard, and it is load-bearing. A reply goes back in the same
    /// tool round the message may have arrived in, and the fold ran BEFORE that tool executed: so a
    /// message can be answered while it has never been shown. Closing it then marks it answered,
    /// [`Self::unpresented`] excludes answered items, and the model never sees a message the peer
    /// was already told it had answered — the drop is silent, because both states are legal alone.
    /// An unpresented item therefore stays open and is shown on the next round even though a reply
    /// has gone; its reply answered the *peer*, not this item.
    pub fn mark_answered(&self, socket: &str) -> usize {
        let mut inner = self.inner.lock_ok();
        let mut closed = 0;
        for item in inner.items.iter_mut() {
            if item.from_socket == socket
                && item.state != ItemState::Answered
                && item.presented_at.is_some()
            {
                item.state = ItemState::Answered;
                closed += 1;
            }
        }
        closed
    }

    /// Whether the peer at `socket` has ever written to this session. Unlike [`Self::all_answered`]
    /// this is `false` for a peer that never wrote, which is what a caller needs before treating a
    /// bare acknowledgement as redundant.
    #[must_use]
    pub fn has_written(&self, socket: &str) -> bool {
        self.inner
            .lock_ok()
            .items
            .iter()
            .any(|item| item.from_socket == socket)
    }

    /// Whether every item from the peer at `socket` is already [`ItemState::Answered`] — i.e. the
    /// peer has nothing open. Vacuously true for a peer that never wrote.
    #[must_use]
    pub fn all_answered(&self, socket: &str) -> bool {
        let inner = self.inner.lock_ok();
        inner
            .items
            .iter()
            .filter(|item| item.from_socket == socket)
            .all(|item| item.state == ItemState::Answered)
    }

    /// The items still open (not answered), oldest first.
    #[must_use]
    pub fn open(&self) -> Vec<InboxItem> {
        self.inner
            .lock_ok()
            .items
            .iter()
            .filter(|item| item.state != ItemState::Answered)
            .cloned()
            .collect()
    }

    /// The open items the model has **not been shown yet**, oldest first — what one round
    /// presents. Presenting is separate from answering so an item is stated once rather than
    /// re-stated every tool round while it waits to be answered.
    #[must_use]
    pub fn unpresented(&self) -> Vec<InboxItem> {
        self.inner
            .lock_ok()
            .items
            .iter()
            .filter(|item| item.state != ItemState::Answered && item.presented_at.is_none())
            .cloned()
            .collect()
    }

    /// The item with this id, when it is still in the inbox.
    ///
    /// #474: the wake queue holds the same arrival, and this is how the two stores agree on what
    /// the model has already been shown. Keyed by the item's own id: two identical messages from
    /// one sender are two items, and a lookup by their bytes would answer for the wrong one.
    #[must_use]
    pub fn item_by_id(&self, id: u64) -> Option<InboxItem> {
        self.inner
            .lock_ok()
            .items
            .iter()
            .find(|item| item.id == id)
            .cloned()
    }

    /// Mark `ids` as shown to the model, stamping each with the `HH:MM` it was shown at.
    pub fn mark_presented(&self, ids: &[u64]) {
        let mut inner = self.inner.lock_ok();
        let at = now_hhmm();
        for id in ids {
            if let Some(item) = inner.items.iter_mut().find(|item| item.id == *id) {
                item.presented_at.get_or_insert_with(|| at.clone());
            }
        }
    }

    /// A pure acknowledgement: short, and made only of acknowledgement words.
    ///
    /// This is the #876 shape the sender kept receiving — "received, thanks" with nothing added,
    /// which the model then re-sent on the next step because it could not tell whether it landed.
    #[must_use]
    pub fn is_pure_ack(text: &str) -> bool {
        let mut rest = text.trim().to_lowercase();
        for word in ACK_WORDS {
            rest = rest.replace(word, " ");
        }
        let rest: String = rest
            .chars()
            .filter(|c| !matches!(c, ' ' | '.' | ',' | '!' | '-' | '—' | ':' | ';'))
            .collect();
        rest.len() <= 12
    }
}

/// The marker the injected inbox block opens under. Distinct from every other injected prefix
/// (`[planner]`, `[deliver]`, `[companion]`, `[report-back]`) so an operator, a test and the
/// fold can all tell a peer message from harness feedback.
pub const PEER_INBOX_PREFIX: &str = "[peer inbox]";

/// Render the open items as the block the next request carries.
///
/// The standing instruction is in the block itself, not in the session prompt: a mid-turn message
/// is not a restatement of the turn's goal, so the model is told plainly that it is judged as
/// separate work and that a constraint in it changes the next action — the exact judgement the
/// hosted failure got wrong.
#[must_use]
pub fn render(open: &[InboxItem]) -> String {
    let mut out = String::from(
        "[peer inbox] A peer sent these while you were working. They are SEPARATE from the goal of \
         the turn in flight — do not test them against what you have already done and call them \
         \"nothing new\". Judge each by its own mark and items: `NEW` differs from that sender's \
         previous message and carries its own items; `(repeat of …)` is a re-send, unchanged. A \
         new item that adds a constraint (do not X, hold off, wait) must change your NEXT action \
         — check it before continuing the step you were on.\n",
    );
    for item in open {
        out.push_str(&section(item));
    }
    out
}

/// The EXACT text [`render`] emits for one item — its header and every numbered line.
///
/// The fold needs an identity for "this item's block is already in the history", and the item's raw
/// body is not one: `render` splits a multi-line body into numbered lines and prefixes a header, so
/// the raw bytes are not a substring of the block that carries them (#797 review N2). Matching this
/// section instead is exact in both directions — it names the sender, the arrival time, the mark and
/// every line — so a short body like `ok` no longer matches any unrelated user text that happens to
/// contain the word (#797 review N1).
pub fn section(item: &InboxItem) -> String {
    let mut out = format!(
        "\n--- from {} at {} — {}\n{} items:\n",
        item.from,
        item.arrived,
        item.mark(),
        item.items.len()
    );
    for (n, line) in item.items.iter().enumerate() {
        out.push_str(&format!("  {}. {}\n", n + 1, line));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identical_resend_is_marked_a_repeat_and_a_different_one_is_new() {
        let inbox = PeerInboxState::new();
        let a = inbox.record("peerB", "/tmp/b.sock", "server is fixed; do not merge !115");
        assert_eq!(a.marker, Marker::New);
        let same = inbox.record("peerB", "/tmp/b.sock", "server is fixed; do not merge !115");
        assert_eq!(same.marker, Marker::Repeat);
        assert_eq!(same.repeats.as_deref(), Some(a.arrived.as_str()));
        assert!(same.mark().contains("repeat of message at"));

        let b = inbox.record(
            "peerB",
            "/tmp/b.sock",
            "also: take the --now fix as a follow-up",
        );
        assert_eq!(b.marker, Marker::New);
        assert!(b
            .mark()
            .contains("differs from the previous message from peerB"));
        // A different sender's identical bytes are its own first message, not a repeat.
        let other = inbox.record(
            "peerC",
            "/tmp/c.sock",
            "also: take the --now fix as a follow-up",
        );
        assert_eq!(other.marker, Marker::New);
    }

    #[test]
    fn a_message_carries_its_own_item_list() {
        let inbox = PeerInboxState::new();
        let item = inbox.record(
            "peerB",
            "/tmp/b.sock",
            "servers.json is fixed on the host\nplease do not merge !115\n- tell me when it is green",
        );
        assert_eq!(item.items.len(), 3);
        assert!(item.items[1].contains("do not merge"));
    }

    #[test]
    fn answering_moves_items_forward_and_stops_presenting_them() {
        let inbox = PeerInboxState::new();
        inbox.record("peerB", "/tmp/b.sock", "one");
        inbox.record("peerB", "/tmp/b.sock", "two");
        assert_eq!(inbox.open().len(), 2);
        assert!(!inbox.all_answered("/tmp/b.sock"));

        // Both have been SHOWN, so a reply closes both — `mark_answered` only closes what the
        // model has actually seen (see `an_answer_never_swallows_an_item_the_model_has_not_seen`).
        let shown: Vec<u64> = inbox.unpresented().iter().map(|item| item.id).collect();
        inbox.mark_presented(&shown);
        assert_eq!(inbox.mark_answered("/tmp/b.sock"), 2);
        assert!(inbox.open().is_empty());
        assert!(inbox.all_answered("/tmp/b.sock"));
        // Receipting an answered item cannot walk it back.
        inbox.mark_receipted(0);
        assert!(inbox.all_answered("/tmp/b.sock"));
    }

    /// **The #876 drop race.** A message can arrive AFTER the round's fold has run but be
    /// answered in that same round, because the fold precedes the tool call the reply is made
    /// from. Closing it on the reply would mark it answered before it was ever shown, and
    /// [`PeerInboxState::unpresented`] excludes answered items — so the model would never read a
    /// message its sender had already been told it had answered. Silent: both states are legal
    /// on their own.
    #[test]
    fn an_answer_never_swallows_an_item_the_model_has_not_seen() {
        let inbox = PeerInboxState::new();
        // Shown and answered: closed, as before.
        inbox.record("peerB", "/tmp/b.sock", "do not merge !115");
        let shown: Vec<u64> = inbox.unpresented().iter().map(|item| item.id).collect();
        inbox.mark_presented(&shown);

        // Arrives mid-round, after the fold, and is answered before the next one.
        inbox.record("peerB", "/tmp/b.sock", "and wait for my sign-off");
        assert_eq!(inbox.mark_answered("/tmp/b.sock"), 1, "only the shown one");
        // The peer is NOT left with nothing open: the unseen item stays open even though a reply
        // has gone, because its reply answered the peer and not this message. That is the whole
        // point — `all_answered` being false here is what keeps the next ack honest too.
        assert!(
            !inbox.all_answered("/tmp/b.sock"),
            "the unseen item is still open"
        );

        let still = inbox.unpresented();
        assert_eq!(still.len(), 1, "the unseen message must still be presented");
        assert!(still[0].text.contains("sign-off"));
        assert_eq!(still[0].state, ItemState::New, "and it is still open");
        assert!(
            still[0].presented_at.is_none(),
            "never shown, so it was never closed"
        );
    }

    #[test]
    fn an_item_is_presented_once_and_a_later_identical_resend_is_presented_again() {
        let inbox = PeerInboxState::new();
        inbox.record("peerB", "/tmp/b.sock", "do not merge !115");
        let first = inbox.unpresented();
        assert_eq!(first.len(), 1);
        inbox.mark_presented(&[first[0].id]);
        assert!(inbox.unpresented().is_empty());
        assert_eq!(inbox.open().len(), 1, "still open until answered");

        inbox.record("peerB", "/tmp/b.sock", "do not merge !115");
        assert_eq!(inbox.unpresented().len(), 1, "a re-send is shown again");
        // Presented first: only then can the answer close it.
        let resend: Vec<u64> = inbox.unpresented().iter().map(|item| item.id).collect();
        inbox.mark_presented(&resend);
        inbox.mark_answered("/tmp/b.sock");
        assert!(inbox.unpresented().is_empty());
    }

    #[test]
    fn a_pure_acknowledgement_is_recognised() {
        assert!(PeerInboxState::is_pure_ack("Received, thanks."));
        assert!(PeerInboxState::is_pure_ack("got it — noted"));
        assert!(!PeerInboxState::is_pure_ack(
            "Do not merge !115; tell me when it is green."
        ));
    }

    #[test]
    fn the_block_carries_the_mark_the_items_and_the_constraint_rule() {
        let inbox = PeerInboxState::new();
        inbox.record("peerB", "/tmp/b.sock", "do not merge !115\nwait for me");
        let rendered = render(&inbox.open());
        assert!(rendered.starts_with(PEER_INBOX_PREFIX));
        assert!(rendered.contains("NEW — differs from the previous message from peerB"));
        assert!(rendered.contains("2 items:"));
        assert!(rendered.contains("  1. do not merge !115"));
        assert!(rendered.contains("must change your NEXT action"));
    }
}
