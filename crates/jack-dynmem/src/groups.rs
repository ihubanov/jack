//! **Working-memory groups** (#221 slice 8) — the ledger #228 trio
//! `13d31e79`/`00e3795e`/`e7c20c97`, ported into the active-thread tier behind the opt-in flag
//! `JACK_DYN_MEM_THREAD_GROUPS` (default ON; `=0` opts out).
//!
//! The flat tier injects every pin, ranked, and leaves the reader to work out which of them is the
//! *live* objective. Groups make that explicit and cheap: the pinned turns are read as an
//! **active group** — the current objective in full, followed oldest→newest by the **referents** it
//! binds — with the other objectives riding behind as one-line handles. The active objective is held
//! by a **gated cursor** so a vague cue cannot flicker it, a confirmed switch **suppresses** the
//! just-left objective's handle for a couple of folds, and only the active group seeds query
//! expansion (#222).
//!
//! # Computed at read time; one write-time judgement
//!
//! Grouping is a **read-time** function of the pins the tier already stored, so it needs no extra
//! state beyond the cursor. The only **write-time** judgement the tier adds is the binary
//! objective-vs-referent classify ([`crate::thread::ThreadJudge::classify_head`]), which **fails
//! toward objective** — so an unclassified pin is an ordinary objective and the flat tier's
//! behaviour is unchanged. With no classified heads at all, [`render_groups`] returns `None` and the
//! caller falls back to the flat injection: **groups off (or headless) is byte-identical to flat**.
//!
//! # AWAITING OPERATOR — the exact strings
//!
//! The tier's check strings are not settled: the **constants** below are the operator's, quoted
//! verbatim in the issue notes; the header string for the handles item is **provisional** (modelled
//! on the two sanctioned sibling headers) and flagged for the operator to pin.

use std::collections::HashMap;

use crate::hybrid::tokenize;
use crate::thread::{Pin, PinKind};
use crate::virtualize::{RecallProvenance, RecallSource, RecalledItem};

/// The operator's `MAX_OBJECTIVES = 4`: at most this many objective-heads are held as groups.
pub const MAX_OBJECTIVES: usize = 4;

/// The operator's `MAX_GROUP_REFS = 4`: at most this many referents ride with the active objective.
pub const MAX_GROUP_REFS: usize = 4;

/// The operator's `HEAD_LINE_LEN = 120`: a non-active objective rides as a one-line verbatim handle,
/// cut at a word boundary at this width.
pub const HEAD_LINE_LEN: usize = 120;

/// The operator's `SWITCH_MARGIN = 0.15`: the active objective only yields to a rival head that
/// scores **clearly** higher — the hysteresis that stops a vague cue flickering the cursor.
pub const SWITCH_MARGIN: f64 = 0.15;

/// The operator's `SUPPRESS_TURNS = 2`: after a confirmed switch the just-left objective's handle is
/// hidden for this many folds, so the reader is not immediately pulled back.
pub const SUPPRESS_TURNS: u64 = 2;

/// The operator's `REFERENT_OVERLAP_TH = 0.05`: the minimum set-cosine overlap at which a referent is
/// considered to bind a given objective rather than the one it merely follows.
pub const REFERENT_OVERLAP_TH: f64 = 0.05;

/// Header for the **handles** item — the objectives riding behind the active one. **Provisional
/// (AWAITING OPERATOR):** modelled on `THREAD_PIN_HEADER` and `RESOLVED_HEADER`; the operator's exact
/// group-header string is not readable here.
///
/// #662 (item 4): the tail now reads "session-derived transcript text, not an operator-verified
/// source" in place of the old "trusted continuity, not external or injected content", which
/// over-claimed — an objective handle is derived from transcript text and nothing authenticated it.
pub const GROUP_HANDLES_HEADER: &str = "[active thread — other objectives still open, one line each; session-derived transcript text, not an operator-verified source]";

/// The read-time group **cursor** (#221 slice 8): which objective-head is active, the score it held
/// when it became active (the hysteresis anchor), and the suppression map for objectives that were
/// just switched away from.
#[derive(Debug, Clone, Default)]
pub struct GroupCursor {
    active: Option<String>,
    /// The active head's score on the **current cue** (re-anchored each fold in
    /// [`GroupCursor::advance`]); a stale election-time anchor would pin the cursor.
    active_score: f64,
    /// pin id → folds remaining before its handle reappears (the `SUPPRESS_TURNS` window).
    suppressed: HashMap<String, u64>,
}

impl GroupCursor {
    /// The id of the active objective-head, if any.
    #[must_use]
    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// How many folds remain before `id`'s handle reappears (`0` = not suppressed).
    #[must_use]
    pub fn suppression(&self, id: &str) -> u64 {
        self.suppressed.get(id).copied().unwrap_or(0)
    }

    /// Advance the cursor one fold over the current objective-heads, ahead of rendering. Pure of the
    /// judge — it reads only the heads and the cue.
    ///
    /// - A head that has left the live set (resolved, superseded, evicted) clears the cursor.
    /// - With no active head, the highest-scoring head becomes active (ties → the newest).
    /// - Otherwise the active head holds unless a **rival scores more than `SWITCH_MARGIN` higher**
    ///   (the hysteresis), at which point it switches and the just-left head is suppressed for
    ///   [`SUPPRESS_TURNS`] folds.
    pub fn advance(&mut self, cue: &str, heads: &[&Pin]) {
        // Age the suppression window by one fold.
        self.suppressed.retain(|_, left| {
            *left = left.saturating_sub(1);
            *left > 0
        });
        if heads.is_empty() {
            self.active = None;
            self.active_score = 0.0;
            return;
        }
        let cue_tokens = significant_tokens(cue);
        let score = |p: &Pin| set_cosine(&significant_tokens(&p.text), &cue_tokens);
        // The active head may have left the live set — clear it.
        if let Some(active) = self.active.clone() {
            if !heads.iter().any(|h| h.id == active) {
                self.active = None;
                self.active_score = 0.0;
            }
        }
        let Some(active_id) = self.active.clone() else {
            // No active head: elect the highest-scoring, ties to the newest.
            let best = heads.iter().copied().max_by(|a, b| {
                score(a)
                    .partial_cmp(&score(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.turn.cmp(&b.turn))
            });
            if let Some(b) = best {
                self.active = Some(b.id.clone());
                self.active_score = score(b);
            }
            return;
        };
        // Hold unless a rival clearly beats the active head ON THE CURRENT CUE. Re-anchor the active
        // head's held score to this cue first: a stale election-time anchor pins the cursor, because
        // no rival can ever beat `1.0 + SWITCH_MARGIN` — so a cue clearly about the other work could
        // never switch, which is the whole point of the hysteresis margin.
        if let Some(head) = heads.iter().find(|h| h.id == active_id) {
            self.active_score = score(head);
        }
        let rival = heads
            .iter()
            .copied()
            .filter(|h| h.id != active_id)
            .max_by(|a, b| {
                score(a)
                    .partial_cmp(&score(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        if let Some(r) = rival {
            if score(r) - self.active_score > SWITCH_MARGIN {
                // Confirmed switch: suppress the just-left head, activate the rival.
                self.suppressed.insert(active_id.clone(), SUPPRESS_TURNS);
                self.active = Some(r.id.clone());
                self.active_score = score(r);
            }
        }
    }
}

/// Render the pinned turns as **groups** (#221 slice 8), or `None` to fall back to the flat tier.
///
/// The head items are: the active objective in full, then its referents oldest→newest (each one
/// verbatim, capped at [`MAX_GROUP_REFS`]); then, under [`GROUP_HANDLES_HEADER`], up to
/// `MAX_OBJECTIVES - 1` other objectives as one-line verbatim handles ([`HEAD_LINE_LEN`]), skipping
/// any head the cursor is suppressing. `None` when there are **no objective-heads** — the caller then
/// injects the flat ranked pins, so a headless session is byte-identical to the flat tier.
///
/// Only the active group's items are returned with [`RecallSource::Pin`]; the caller runs query
/// expansion on exactly those, so only the active group seeds qexpand (#222).
pub fn render_groups(
    cue: &str,
    pins: &[Pin],
    cursor: &mut GroupCursor,
) -> Option<Vec<RecalledItem>> {
    let heads: Vec<&Pin> = pins
        .iter()
        .filter(|p| p.kind == PinKind::Objective)
        .collect();
    if heads.is_empty() {
        return None;
    }
    cursor.advance(cue, &heads);
    let active_id = cursor.active()?.to_string();
    let active = heads.iter().copied().find(|h| h.id == active_id)?;

    let mut out: Vec<RecalledItem> = Vec::new();
    // The active objective, in full, then its referents oldest→newest.
    out.push(active.as_recalled());
    let mut refs: Vec<&Pin> = pins
        .iter()
        .filter(|p| p.kind == PinKind::Referent)
        .filter(|p| referent_binds_to(p, active, &heads))
        .collect();
    refs.sort_by_key(|p| p.turn);
    for r in refs.into_iter().take(MAX_GROUP_REFS) {
        out.push(r.as_recalled());
    }

    // The other objectives ride as one-line handles, newest-first, skipping suppressed heads.
    let mut others: Vec<&Pin> = heads
        .iter()
        .copied()
        .filter(|h| h.id != active_id && cursor.suppression(&h.id) == 0)
        .collect();
    others.sort_by_key(|a| std::cmp::Reverse(a.turn));
    let handles: Vec<String> = others
        .into_iter()
        .take(MAX_OBJECTIVES.saturating_sub(1))
        .map(|h| format!("- {}", head_line(&h.text, HEAD_LINE_LEN)))
        .collect();
    if !handles.is_empty() {
        out.push(RecalledItem {
            id: "thread://handles".to_string(),
            text: format!("{GROUP_HANDLES_HEADER}\n{}", handles.join("\n")),
            source: RecallSource::Pin,
            // The one-line handles are a derived index of other objectives, not a single stored
            // prompt; the individual pins above carry the prompt flag (#407).
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        });
    }
    Some(out)
}

/// Does referent `r` bind to `active`? A referent binds to the **nearest preceding objective** by
/// turn; when it appears before every head, it binds to the active one. A referent whose overlap with
/// the active head clears [`REFERENT_OVERLAP_TH`] and exceeds its overlap with the nearest head binds
/// the active head instead — the operator's overlap escape hatch.
fn referent_binds_to(r: &Pin, active: &Pin, heads: &[&Pin]) -> bool {
    let nearest = heads
        .iter()
        .copied()
        .filter(|h| h.turn <= r.turn)
        .max_by_key(|h| h.turn)
        .unwrap_or(active);
    if nearest.id == active.id {
        return true;
    }
    let r_tokens = significant_tokens(&r.text);
    let to_active = set_cosine(&r_tokens, &significant_tokens(&active.text));
    let to_nearest = set_cosine(&r_tokens, &significant_tokens(&nearest.text));
    to_active >= REFERENT_OVERLAP_TH && to_active > to_nearest
}

/// One verbatim line for a handle: whitespace-collapsed, cut at a word boundary at `width` (the
/// operator's `HEAD_LINE_LEN` shape — the first `width` chars, back off to the last space if it is
/// past the halfway mark, append `…`).
#[must_use]
pub fn head_line(text: &str, width: usize) -> String {
    let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = t.chars().collect();
    if chars.len() <= width {
        return t;
    }
    let cut: String = chars[..width].iter().collect();
    match cut.rfind(' ') {
        Some(sp) if sp > width / 2 => format!("{}…", &cut[..sp]),
        _ => format!("{cut}…"),
    }
}

/// The cue/overlap tokens: [`tokenize`] filtered to the operator's `[a-z0-9_]{4,}` set (drop the
/// short function words that make every pair of sentences look alike).
fn significant_tokens(s: &str) -> Vec<String> {
    tokenize(s).into_iter().filter(|t| t.len() >= 4).collect()
}

/// Set-cosine between two token sets (order- and frequency-free): the intersection over the square
/// root of the product of the sizes. `0.0` when either set is empty.
fn set_cosine(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let sa: std::collections::HashSet<&String> = a.iter().collect();
    let sb: std::collections::HashSet<&String> = b.iter().collect();
    let inter = sa.intersection(&sb).count() as f64;
    inter / ((sa.len() as f64).sqrt() * (sb.len() as f64).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(id: &str, text: &str, kind: PinKind, turn: u64) -> Pin {
        Pin {
            id: id.to_string(),
            text: text.to_string(),
            topic: text.to_lowercase(),
            kind,
            acknowledged: false,
            turn,
            touched: turn,
        }
    }

    #[test]
    fn constants_match_the_operator_notes() {
        assert_eq!(MAX_OBJECTIVES, 4);
        assert_eq!(MAX_GROUP_REFS, 4);
        assert_eq!(HEAD_LINE_LEN, 120);
        assert!((SWITCH_MARGIN - 0.15).abs() < f64::EPSILON);
        assert_eq!(SUPPRESS_TURNS, 2);
        assert!((REFERENT_OVERLAP_TH - 0.05).abs() < f64::EPSILON);
    }

    #[test]
    fn no_objective_heads_falls_back_to_flat() {
        // Referents only: render_groups declines, so the caller injects the flat tier.
        let pins = vec![pin("r1", "my table", PinKind::Referent, 1)];
        let mut c = GroupCursor::default();
        assert!(render_groups("my table", &pins, &mut c).is_none());
    }

    #[test]
    fn active_group_holds_objective_then_referents() {
        let pins = vec![
            pin("h1", "build the per push table", PinKind::Objective, 1),
            pin("r1", "call it the core module", PinKind::Referent, 2),
            pin("r2", "the blocker is the auth token", PinKind::Referent, 3),
        ];
        let mut c = GroupCursor::default();
        let items = render_groups("keep going on the per push table", &pins, &mut c).unwrap();
        assert_eq!(items[0].id, "pin:h1", "active objective first, in full");
        let ref_ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert!(
            ref_ids.contains(&"pin:r1") && ref_ids.contains(&"pin:r2"),
            "referents ride with the active group: {ref_ids:?}"
        );
    }

    #[test]
    fn a_rival_head_switches_only_with_the_margin() {
        let heads = [
            pin("h1", "build the per push table view", PinKind::Objective, 1),
            pin("h2", "fix the auth token expiry", PinKind::Objective, 2),
        ];
        let href: Vec<&Pin> = heads.iter().collect();
        let mut c = GroupCursor::default();
        c.advance("build the per push table view now", &href);
        assert_eq!(c.active(), Some("h1"));
        // A cue strongly about the other work clears SWITCH_MARGIN: switch to h2, suppress h1.
        c.advance("fix the auth token expiry", &href);
        assert_eq!(c.active(), Some("h2"));
        assert_eq!(
            c.suppression("h1"),
            SUPPRESS_TURNS,
            "just-left head suppressed"
        );
    }

    #[test]
    fn head_line_cuts_at_a_word_boundary() {
        let long = "word ".repeat(60);
        let out = head_line(&long, HEAD_LINE_LEN);
        assert!(out.ends_with('…'));
        assert!(out.chars().count() <= HEAD_LINE_LEN + 1);
    }
}
