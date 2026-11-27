//! #702: never send an effort level the model has just said it does not accept.
//!
//! Jack's default effort is `high`. Some models on the gateway accept only a different set —
//! Qwen3.8-Flash-Next takes `xhigh`/`medium`/`low` and answers `high` with its own 400 — so out of
//! the box every default turn against such a model failed.
//!
//! The rule chosen here is the least magic one the issue offers: **no capability table, and no
//! blind retry.** The rejection itself states the supported set, so the set is read from the
//! provider's own message, the requested level is mapped to the NEAREST supported one, and the call
//! is re-sent exactly once. The mapping is then remembered for that model, so later turns go
//! straight to the accepted level instead of paying another rejected round trip.
//!
//! Everything here is deliberately narrow:
//!
//! - Only a rejection that **names an effort level and states a supported set** is treated as this
//!   failure, so an ordinary 400 for some other reason is untouched.
//! - The set is read only from the part of the message **after** the provider's own cue
//!   (`supported`, `allowed`, `must be one of`, ...). The rejected level is usually named earlier in
//!   the same sentence, and reading the whole message would count it as supported.
//! - At least two levels are required before anything is mapped: one named level is a mention, not
//!   a stated set, and a message with no readable set is never guessed at.
//! - A model that accepts what was asked is never touched — there is no remap and the request body
//!   is byte-identical to before this module existed.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::MutexExt;

/// The effort levels this module knows how to order, weakest first.
///
/// `max` and `xhigh` are the same rung: the CLI spells the top level `max`, a wire states `xhigh`,
/// and for "which accepted value is nearest" they are interchangeable.
const LADDER: [&str; 4] = ["low", "medium", "high", "max"];

/// The phrases a provider uses to introduce the set it accepts. Everything before the first of
/// these is the complaint; everything after it is the evidence.
const SUPPORTED_CUES: [&str; 5] = [
    "supported",
    "allowed",
    "accepts",
    "available",
    "must be one of",
];

/// The rung of `level` on [`LADDER`], or `None` for a value this module does not order.
///
/// [`LADDER`] is the single source of the ordering: `max` is its name for the top rung, and
/// `xhigh` — the spelling a provider states on the wire — is an alias of that same rung, so a
/// stated set of `xhigh`/`medium`/`low` is ordered without a second table to keep in step.
fn rung(level: &str) -> Option<usize> {
    let level = level.trim().to_ascii_lowercase();
    let level = if level == "xhigh" { "max" } else { &level };
    LADDER.iter().position(|rung| *rung == level)
}

/// Case-insensitive level equality, treating `max` and `xhigh` as the same rung.
fn level_eq(a: &str, b: &str) -> bool {
    match (rung(a), rung(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

/// Every effort level the message states as supported, in the provider's own order.
///
/// Only the text **after** the first support cue is read: the rejected level is normally named
/// before it, and counting that back as "supported" would make a failing request look acceptable.
/// A level counts only as a whole token, so `higher` and `xhighx` yield nothing. The provider's own
/// spelling is preserved, because the retry must state a value it demonstrably accepts.
#[must_use]
pub fn supported_levels(message: &str) -> Vec<String> {
    let lower = message.to_ascii_lowercase();
    let Some(start) = SUPPORTED_CUES
        .iter()
        .filter_map(|cue| lower.find(cue))
        .min()
    else {
        // No cue: the message does not state a set. Never infer one from the whole sentence.
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut index = start;
    while index < lower.len() {
        let rest = &lower[index..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        if !first.is_ascii_alphanumeric() {
            index += first.len_utf8();
            continue;
        }
        let end = rest
            .find(|ch: char| !ch.is_ascii_alphanumeric())
            .map_or(lower.len(), |offset| index + offset);
        let token = &lower[index..end];
        if rung(token).is_some() && !out.iter().any(|seen| seen == token) {
            out.push(token.to_string());
        }
        index = end;
    }
    out
}

/// Whether `message` is the rejection this module is for: it states a supported set of at least two
/// levels and the requested level is not among them.
///
/// Both halves are required, which is what keeps an unrelated 400 (a bad tool schema, an oversized
/// prompt) out of this path: those state no set, so nothing here fires.
#[must_use]
pub fn is_effort_rejection(message: &str, requested: &str) -> bool {
    if rung(requested).is_none() {
        return false;
    }
    let levels = supported_levels(message);
    levels.len() >= 2 && !levels.iter().any(|level| level_eq(level, requested))
}

/// The supported level nearest to `requested`, or `None` when the message states nothing to choose
/// from.
///
/// Nearest means the smallest distance on [`LADDER`]. On a tie the **stronger** level wins: effort
/// is a reasoning budget, and quietly lowering it would trade away capability the operator asked
/// for, while raising it only spends tokens on the model's own side. So `high` against
/// `xhigh`/`medium`/`low` picks `xhigh` — one rung away like `medium`, and stronger.
#[must_use]
pub fn nearest_supported(message: &str, requested: &str) -> Option<String> {
    let target = rung(requested)?;
    let mut best: Option<(usize, usize, String)> = None;
    for level in supported_levels(message) {
        let Some(candidate) = rung(&level) else {
            continue;
        };
        let distance = candidate.abs_diff(target);
        let better = match &best {
            Some((best_distance, best_rung, _)) => {
                distance < *best_distance || (distance == *best_distance && candidate > *best_rung)
            }
            None => true,
        };
        if better {
            best = Some((distance, candidate, level));
        }
    }
    best.map(|(_, _, level)| level)
}

/// The per-model memory of an accepted effort.
///
/// Keyed by model id: one session may switch models (`/model`), and a mapping learned for one must
/// never be applied to another.
#[derive(Default)]
pub struct EffortMemory {
    accepted: Mutex<HashMap<String, String>>,
}

impl EffortMemory {
    /// A fresh, empty memory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The level already learned as accepted for `model`, if any.
    #[must_use]
    pub fn accepted_for(&self, model: &str) -> Option<String> {
        self.accepted.lock_ok().get(model).cloned()
    }

    /// Remember that `level` is accepted for `model`.
    pub fn remember(&self, model: &str, level: &str) {
        self.accepted
            .lock_ok()
            .insert(model.to_string(), level.to_string());
    }

    /// The level to send for `model` when `requested` is about to go out: a learned mapping for
    /// that model, or `None` when there is nothing to change.
    ///
    /// Reading this first is what makes the fix cost one rejected call per model rather than one
    /// per turn.
    #[must_use]
    pub fn remap_for(&self, model: &str, requested: &str) -> Option<String> {
        self.accepted_for(model)
            .filter(|level| !level_eq(level, requested))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentence the UAT run produced, close to verbatim.
    const UAT: &str =
        "Unexpected reasoning effort `high`. Supported effort levels: xhigh, medium, low";

    #[test]
    fn the_reported_rejection_reads_its_supported_set() {
        // The rejected `high` is named BEFORE the cue, so it is not read back as supported.
        assert_eq!(supported_levels(UAT), vec!["xhigh", "medium", "low"]);
        assert!(is_effort_rejection(UAT, "high"));
    }

    #[test]
    fn the_nearest_level_is_chosen_and_the_stronger_wins_a_tie() {
        // `high` is one rung from both `xhigh` and `medium`; the stronger rung is taken.
        assert_eq!(nearest_supported(UAT, "high").as_deref(), Some("xhigh"));
        // `low` is its own nearest.
        assert_eq!(nearest_supported(UAT, "low").as_deref(), Some("low"));
        // `max` is the top rung, so the strongest accepted level is right.
        assert_eq!(nearest_supported(UAT, "max").as_deref(), Some("xhigh"));
        // `medium` is accepted as-is; the remap is therefore a no-op.
        assert_eq!(nearest_supported(UAT, "medium").as_deref(), Some("medium"));
        assert!(!is_effort_rejection(UAT, "medium"));
    }

    #[test]
    fn an_ordinary_rejection_is_not_an_effort_rejection() {
        // No effort named and no ladder listed: untouched, so a schema/prompt 400 is not retried.
        assert!(!is_effort_rejection(
            "invalid tool schema: items must be an object",
            "high"
        ));
        // An effort is named but no set is stated: nothing to map to, so no guess either.
        assert!(!is_effort_rejection(
            "Unexpected reasoning effort high",
            "high"
        ));
        // One named level is a mention, not a stated set.
        assert!(!is_effort_rejection("supported effort: xhigh", "high"));
    }

    #[test]
    fn a_level_is_only_read_as_a_whole_token() {
        // `higher`/`xhighx` must not yield levels.
        assert!(supported_levels("supported values: higher, xhighx").is_empty());
        // The cue list is not case-sensitive, and wrapped prose still reads cleanly.
        assert_eq!(
            supported_levels("HTTP 400 - Allowed effort levels are Low and MEDIUM."),
            vec!["low", "medium"]
        );
    }

    #[test]
    fn a_learned_mapping_is_per_model_and_skips_a_matching_level() {
        let memory = EffortMemory::new();
        assert_eq!(memory.remap_for("qwen", "high"), None);
        memory.remember("qwen", "xhigh");
        assert_eq!(memory.remap_for("qwen", "high").as_deref(), Some("xhigh"));
        // A DIFFERENT model is untouched — `/model` must not leak a mapping across models.
        assert_eq!(memory.remap_for("deepseek", "high"), None);
        // Asking for the level already learned needs no remap.
        assert_eq!(memory.remap_for("qwen", "xhigh"), None);
        // The CLI's `max` and the wire's `xhigh` are the same rung.
        assert_eq!(memory.remap_for("qwen", "max"), None);
    }
}
