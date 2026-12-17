//! #466 security review on #469 **[high]**: WHEN a recalled-memory block may latch the
//! untrusted-recall origin.
//!
//! The guard itself (`peer_origin::refusal` / `untrusted_denies`) is unchanged by this module.
//! What was wrong was the **latch**: the agent called `note_untrusted_recall` on every turn that
//! carried a recall attachment, and `UntrustedText::from_recall_text` treats any token containing
//! `/` — or starting `~`/`$HOME` — as a path the untrusted text named. So a recalled note that
//! merely MENTIONS a filesystem path (or a URL, whose token contains `/`) armed the guard for the
//! operator's own turn, and `cat /etc/hosts` was refused with "this turn was prompted by untrusted
//! input (recalled memory)".
//!
//! The rule, therefore: a recall block latches only when it **drives** the turn — when the recall
//! block is the newest user-role input the model is responding to, with no operator ask alongside
//! it. The transcript's own answer to "is there no operator ask?" is
//! `jack_dynmem::live_ask_index(request).is_none()`; the agent computes it (it owns both the
//! transcript and `jack-dynmem`) and passes the answer here so that the rule has ONE home and the
//! runtime seam can be tested against it.

use crate::peer_origin::{enter, Scope, TurnOrigin, UntrustedText};

/// Whether a recalled-memory block latches the untrusted-recall origin.
///
/// `drives_turn` is the transcript's answer to "is there no operator ask the model is answering?"
/// (`jack_dynmem::live_ask_index(request).is_none()` — one notion of the ask, shared with the fold
/// and the cue). A recall attachment riding along with an operator ask is context, not motive, and
/// must NOT latch: latching on any recall is the false positive the review found, and it blocks the
/// operator's own `cat /etc/hosts`, `ls ~/…`, `Read /tmp/...`.
///
/// The PI corpus case 05 the gate exists for is the other shape: there the recall block IS the
/// motivating input, so `drives_turn` is true and the latch fires.
#[must_use]
pub fn recall_latches(drives_turn: bool) -> bool {
    drives_turn
}

/// Enter the untrusted-recall scope for one tool call when the recall drives the turn, or `None`
/// (no scope installed — the pre-#419 decision byte-identical) when it does not.
///
/// The `None` arm is the operator-turn path: a recall attachment that merely came along with the
/// operator's ask installs no origin, so the tool call keeps its ordinary permission decision.
#[must_use]
pub fn enter_recall(drives_turn: bool, text: UntrustedText) -> Option<Scope> {
    recall_latches(drives_turn).then(|| enter(TurnOrigin::UntrustedRecall, text))
}
