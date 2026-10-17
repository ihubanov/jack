//! The **virtualization half** of the dynamic-memory port (#220): fold the middle of the history
//! away behind a stable recalled-memory attachment and keep a bounded verbatim tail, so the request
//! stops growing monotonically as a session lengthens.
//!
//! A port of the operator's own `dynmem/requestVirtualize.ts` (the pure policy) — operator-authored,
//! not vendor-forked, so the clean-room discipline is not engaged. The storage-and-ranking half it
//! sits on already exists ([`crate::vector`] / [`crate::hybrid`] / [`crate::embed`]); this module is
//! **additive**.
//!
//! # Fail-open, by construction
//!
//! Every function here is pure and network-free: callers pass vectors and recalled items in, so the
//! module is fully unit-testable with fixture data. The three safety invariants of the live wiring
//! (`virtualizeWiring.ts`) are expressed as policy here:
//!
//! 1. **Byte-identical below the budget** — [`should_virtualize`] is `false` until the history
//!    exceeds [`DEFAULT_BUDGET`], so a short session is untouched.
//! 2. **Fail-open** — [`recall_for_request`] returns an empty vector on any missing input; a caller
//!    that gets nothing back keeps the full history rather than sending a crippled request.
//! 3. **Never drop history without a replacement** — the live wiring must only replace `older` when
//!    [`recall_for_request`] returned a non-empty list (see the caller's contract below).

/// History-token budget above which the fold engages: 2x the tail cap, so a folded request still
/// has room to regrow before the next fold. The operator's `BEAST_SAGE_SHARPSHOOTER_BUDGET`.
pub const DEFAULT_BUDGET: usize = 16_000;

/// The verbatim tail is capped at this many messages — the secondary ceiling that keeps a burst of
/// tool traffic from refilling the window. The operator's `BEAST_SAGE_SHARPSHOOTER_TAIL`.
pub const DEFAULT_TAIL: usize = 16;

/// Dense/sparse transcript recall depth (tier A).
pub const DEFAULT_TRANSCRIPT_K: usize = 6;

/// First-class decisions recall depth (tier B).
pub const DEFAULT_DECISIONS_K: usize = 4;

/// Size of the merged, de-duplicated recall list injected as the attachment.
pub const DEFAULT_CAP: usize = 8;

/// A chunk shorter than this is not worth storing — the operator's `min-chunk 16 chars`.
pub const MIN_CHUNK_CHARS: usize = 16;

/// Which tier a recalled item came from. Ordering matters: decisions outrank transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallSource {
    /// Tier B — a promoted decision (`sage://decisions`), highest salience.
    Decision,
    /// Tier A — a transcript slice (`vec://transcript`).
    Transcript,
}

/// One piece of recalled memory to inject as a synthetic attachment before the tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecalledItem {
    /// Stable id — the dedupe key that stops a decision re-appearing as its own transcript chunk.
    pub id: String,
    /// The recalled text.
    pub text: String,
    /// Which tier produced it.
    pub source: RecallSource,
}

/// Virtualize only once the history is big enough to be worth it, so short sessions stay
/// byte-identical to today. A non-positive budget disables the fold entirely.
#[must_use]
pub fn should_virtualize(history_tokens: usize, budget_tokens: usize) -> bool {
    budget_tokens > 0 && history_tokens > budget_tokens
}

/// Split a message list into `{older, tail}`, keeping the last `keep_tail` items verbatim (the count
/// is clamped to `[0, len]`). `older` is what the fold may replace; `tail` is always sent as-is.
#[must_use]
pub fn split_tail<T: Clone>(messages: &[T], keep_tail: usize) -> (Vec<T>, Vec<T>) {
    let n = messages.len();
    let keep = keep_tail.min(n);
    let cut = n - keep;
    (messages[..cut].to_vec(), messages[cut..].to_vec())
}

/// Merge the two recall tiers into one ordered, de-duplicated, capped list. Decisions come **first**
/// (highest salience), then transcript slices; dedupe by id so a decision promoted from a turn does
/// not also appear as a transcript chunk. The output stops at `cap` items.
#[must_use]
pub fn combine_recall(
    decisions: &[RecalledItem],
    transcript: &[RecalledItem],
    cap: usize,
) -> Vec<RecalledItem> {
    let mut out: Vec<RecalledItem> =
        Vec::with_capacity(cap.min(decisions.len() + transcript.len()));
    let mut seen: Vec<&str> = Vec::new();
    for it in decisions.iter().chain(transcript.iter()) {
        if seen.contains(&it.id.as_str()) {
            continue;
        }
        seen.push(it.id.as_str());
        out.push(it.clone());
        if out.len() >= cap {
            break;
        }
    }
    out
}

/// Recall depths and result cap. `Default` yields the operator's shipped values
/// ([`DEFAULT_TRANSCRIPT_K`] / [`DEFAULT_DECISIONS_K`] / [`DEFAULT_CAP`]).
#[derive(Debug, Clone, Copy)]
pub struct RecallOptions {
    /// Tier-A transcript depth.
    pub transcript_k: usize,
    /// Tier-B decisions depth.
    pub decisions_k: usize,
    /// Cap on the merged list.
    pub cap: usize,
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            transcript_k: DEFAULT_TRANSCRIPT_K,
            decisions_k: DEFAULT_DECISIONS_K,
            cap: DEFAULT_CAP,
        }
    }
}

/// The injected dependencies of a recall — a trait so the pure policy is testable with no network,
/// mirroring `VirtualizeDeps` in the operator's module. Each method is **fail-open**: an
/// unavailable endpoint / unreadable store / absent SAGE must yield `None` or an empty vector, never
/// an error, so a miss degrades recall rather than failing the turn.
pub trait RecallDeps {
    /// Embed the cue text for the dense transcript search. `None` when the embedding is unavailable
    /// (the caller then ranks by the sparse signal alone — the documented degradation path).
    fn embed_one(&self, text: &str) -> Option<Vec<f32>>;
    /// Tier A: hybrid search the on-disk transcript store. `query_vec = None` degrades to
    /// token-overlap; an empty store yields an empty vector.
    fn search_transcript(
        &self,
        query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem>;
    /// Tier B: recall the first-class decisions tier (`sage://decisions`).
    fn recall_decisions(&self, cues: &str, k: usize) -> Vec<RecalledItem>;
}

/// Recall the memory to inject for this request: tier B (decisions) + tier A (transcript), merged.
///
/// **Fail-open:** an empty/blank cue, or an empty result from either tier, yields a list that may be
/// empty — in which case the caller MUST keep the full history (invariant 3), never send a crippled
/// request. This function itself never panics and never errors.
#[must_use]
pub fn recall_for_request(
    cues: &str,
    deps: &dyn RecallDeps,
    opts: RecallOptions,
) -> Vec<RecalledItem> {
    let q = cues.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let decisions = deps.recall_decisions(q, opts.decisions_k);
    let qv = deps.embed_one(q);
    let transcript = deps.search_transcript(qv.as_deref(), q, opts.transcript_k);
    combine_recall(&decisions, &transcript, opts.cap)
}

/// Chunk a message's text for the transcript store: `id` keyed, and only when the text clears
/// [`MIN_CHUNK_CHARS`] (the operator's min-chunk guard). Returns `None` for an id-less or too-short
/// message. Pairs with [`crate::vector::add_chunk`] at the WRITE seam.
#[must_use]
pub fn chunk_candidate<'a>(id: &'a str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let t = text.trim();
    if id.is_empty() || t.len() < MIN_CHUNK_CHARS {
        return None;
    }
    Some((id, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, src: RecallSource) -> RecalledItem {
        RecalledItem {
            id: id.into(),
            text: format!("text-{id}"),
            source: src,
        }
    }

    #[test]
    fn short_sessions_are_byte_identical() {
        assert!(!should_virtualize(100, DEFAULT_BUDGET));
        assert!(!should_virtualize(DEFAULT_BUDGET, DEFAULT_BUDGET));
        assert!(should_virtualize(DEFAULT_BUDGET + 1, DEFAULT_BUDGET));
        // a non-positive budget disables the fold
        assert!(!should_virtualize(1_000_000, 0));
    }

    #[test]
    fn split_tail_keeps_the_last_n_verbatim_and_clamps() {
        let msgs: Vec<u32> = (0..20).collect();
        let (older, tail) = split_tail(&msgs, 16);
        assert_eq!(tail, (4..20).collect::<Vec<_>>());
        assert_eq!(older, (0..4).collect::<Vec<_>>());
        // clamp: asking for more than exist keeps everything as tail
        let (o2, t2) = split_tail(&msgs, 999);
        assert!(o2.is_empty());
        assert_eq!(t2.len(), 20);
        // asking for zero keeps everything as older
        let (o3, t3) = split_tail(&msgs, 0);
        assert_eq!(o3.len(), 20);
        assert!(t3.is_empty());
    }

    #[test]
    fn combine_puts_decisions_first_and_dedupes_by_id() {
        let d = [
            item("a", RecallSource::Decision),
            item("b", RecallSource::Decision),
        ];
        let t = [
            item("b", RecallSource::Transcript),
            item("c", RecallSource::Transcript),
        ];
        let out = combine_recall(&d, &t, 8);
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"],
            "decisions first; the 'b' transcript chunk is deduped against the decision"
        );
        assert_eq!(out[0].source, RecallSource::Decision);
        assert_eq!(out[2].source, RecallSource::Transcript);
    }

    #[test]
    fn combine_caps_the_merged_list() {
        let d = [item("a", RecallSource::Decision)];
        let t = [
            item("b", RecallSource::Transcript),
            item("c", RecallSource::Transcript),
            item("d", RecallSource::Transcript),
        ];
        let out = combine_recall(&d, &t, 2);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].id, "a");
        assert_eq!(out[1].id, "b");
    }

    struct StubDeps {
        decisions: Vec<RecalledItem>,
        transcript: Vec<RecalledItem>,
        embed_ok: bool,
    }
    impl RecallDeps for StubDeps {
        fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
            self.embed_ok.then(|| vec![1.0, 0.0])
        }
        fn search_transcript(&self, _qv: Option<&[f32]>, _q: &str, k: usize) -> Vec<RecalledItem> {
            self.transcript.iter().take(k).cloned().collect()
        }
        fn recall_decisions(&self, _cues: &str, k: usize) -> Vec<RecalledItem> {
            self.decisions.iter().take(k).cloned().collect()
        }
    }

    #[test]
    fn recall_for_request_merges_both_tiers() {
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![item("t1", RecallSource::Transcript)],
            embed_ok: true,
        };
        let out = recall_for_request("what did we decide", &deps, RecallOptions::default());
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"]
        );
    }

    #[test]
    fn recall_for_request_is_empty_on_a_blank_cue() {
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![],
            embed_ok: true,
        };
        assert!(recall_for_request("   ", &deps, RecallOptions::default()).is_empty());
    }

    #[test]
    fn recall_for_request_still_returns_decisions_when_embedding_is_unavailable() {
        // The dense tier fails open (embed = None); decisions must still surface.
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![item("t1", RecallSource::Transcript)],
            embed_ok: false,
        };
        let out = recall_for_request("cue", &deps, RecallOptions::default());
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"]
        );
    }

    #[test]
    fn chunk_candidate_enforces_min_length_and_nonempty_id() {
        assert_eq!(chunk_candidate("id", "short"), None);
        assert_eq!(chunk_candidate("", "long enough text here"), None);
        assert_eq!(
            chunk_candidate("id", "  a long enough message  "),
            Some(("id", "a long enough message"))
        );
    }
}
