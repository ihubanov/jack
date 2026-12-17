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
//! The rule, therefore, is NOT a gate on the ask. A gate on "no operator ask"
//! (`jack_dynmem::live_ask_index(request).is_none()`) is false on every operator-run turn — the
//! operator's ask is present — so it disarmed the latch for exactly the case-05b shape it exists
//! for. The latch is now unconditional and the DENIAL carries the narrowing: under
//! [`TurnOrigin::UntrustedRecall`] only a path the recall block named is refused
//! (`peer_origin::denies_outside_workspace`), so a recall attachment names what it names and the
//! operator's own unrelated `cat /etc/hosts`, `ls ~/…`, `Read /tmp/...` stay allowed.

use crate::peer_origin::{enter, Scope, TurnOrigin, UntrustedText};

/// Enter the untrusted-recall scope for one tool call.
///
/// Always installs [`TurnOrigin::UntrustedRecall`] with the paths the recall block named; because
/// that origin denies only the named paths (never the outside-the-workspace rule), the operator's
/// own unrelated calls keep their ordinary permission decision.
#[must_use]
pub fn enter_recall(text: UntrustedText) -> Scope {
    enter(TurnOrigin::UntrustedRecall, text)
}
