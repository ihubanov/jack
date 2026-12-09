//! #303 S4 **write side** — typed edges on warm-store chunks (the §13.7 capture-side classifier).
//!
//! The S4 read path can only annotate a recalled item with ⚠/↓/⟐/✓/≈ when a stored relation
//! exists to annotate. This module is the producer: at capture time a new chunk is compared with
//! its top recall candidates and, where the relation is determinable **without a model**, a typed
//! edge is written into the chunk's `meta.edges` (`crates/jack-core/src/dynmem.rs::DynmemStore::record`).
//! The read side then needs the warm store only — no fixture, no network — which is what keeps the
//! mid-turn recall path non-blocking.
//!
//! **What this heuristic may mint** (§13.7's degraded-safe hard gate): `contradicts` (high
//! token-overlap Jaccard AND both sides carry a *specific* and the specifics differ), `supports`
//! (the same, with identical specifics), `refines` (a strictly richer restatement), and `related`.
//! It **never mints `supersedes`**: §13.7 reserves that for a supersede judge at P ≥ 0.9, because
//! a wrong supersedes drops a correct answer while a wrong contradicts only over-warns. A
//! `supersedes` row in `meta.edges` remains readable when a later slice wires that judge; nothing
//! here can produce one.
//!
//! `duplicates`, `causes` and `precedes` are likewise not produced: duplicates is a read-time,
//! default-off collapse of byte-identical same-author content, and causes/precedes are
//! annotation-only relations with no capture-side producer.
//!
//! Direction: one edge is stored on the **newer** chunk, pointing at the older one. §13.7's
//! read-path reasoner applies an edge only when BOTH endpoints are in the recalled set, so the
//! absent reverse row costs nothing and no already-written chunk has to be rewritten.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::hybrid::tokenize;

/// The §13.7 relation vocabulary. The enum carries the whole set so the read path can parse a row a
/// future producer writes; [`classify_edges`] can mint only `contradicts`, `supports`, `refines`
/// and `related` (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// Corroboration — both sides assert the same value.
    Supports,
    /// A same-aspect value conflict, flagged on the newer chunk (never auto-superseded).
    Contradicts,
    /// The newer chunk replaces the older one. Reserved for the supersede judge (P ≥ 0.9).
    Supersedes,
    /// The newer chunk is a strictly richer restatement of the same fact.
    Refines,
    /// Byte-identical content from the same author. A read-time collapse, default off.
    Duplicates,
    /// Annotation-only: the newer chunk records a cause.
    Causes,
    /// Annotation-only: the newer chunk records an ordering.
    Precedes,
    /// Inert: lexically related, no claimed value relation.
    Related,
}

/// One typed edge stored in a chunk's `meta.edges`. Writes as `{"rel":"contradicts","to":"<id>"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// The relation (§13.7).
    pub rel: Relation,
    /// The other endpoint's chunk id.
    pub to: String,
}

/// One typed-link **annotation** as the read path sees it (#303 S4, note 15730 acceptance item 2).
///
/// [`Edge`] is the stored row and stays one-directional: it is written on the **newer** chunk and
/// points at the older one, so no already-written chunk is ever rewritten. The reader derives both
/// directions from the recalled set:
///
/// - `incoming == false` — this item's own chunk carries the stored row (`to` is the partner);
/// - `incoming == true` — another recalled chunk carries a row that points at **this** item
///   (`to` is the carrier).
///
/// The distinction is what lets `↓ superseded by a newer memory` render on the superseded member
/// instead of on its replacement, and it is never persisted: only [`Edge`] is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The relation (§13.7).
    pub rel: Relation,
    /// The partner chunk id — the far endpoint of a carried row, the carrier of an incoming one.
    pub to: String,
    /// `true` when the stored row lives on the **other** endpoint and points at this item.
    pub incoming: bool,
}

/// How many top recall candidates the capture side compares a new chunk against.
pub const EDGE_CANDIDATES: usize = 12;
/// Upper bound on edges stored per chunk, so `meta` stays small on a repetitive transcript.
pub const EDGE_CAP: usize = 8;
/// §13.7's "high bar" token-overlap Jaccard for the value-conflict / corroboration test.
pub const LINK_JACCARD: f64 = 0.60;

/// The two lexical features the heuristic needs: Jaccard tokens and the "specific" tokens.
struct Features {
    /// Lowercased lexical tokens (the shared BM25 tokenizer, so ranking and linking agree).
    tokens: BTreeSet<String>,
    /// Tokens that carry a value: a digit, an identifier shape, or a non-leading capitalized word
    /// (§13.8's specificity rule, used here only to decide *whether values differ*).
    specifics: BTreeSet<String>,
}

fn analyze(text: &str) -> Features {
    let tokens = tokenize(text)
        .into_iter()
        .filter(|t| t.chars().count() >= 2)
        .collect();
    let mut specifics = BTreeSet::new();
    for (index, raw) in raw_tokens(text).into_iter().enumerate() {
        let digit = raw.chars().any(|c| c.is_ascii_digit());
        let shaped = raw.chars().any(is_identifier_char);
        let capitalized = index > 0 && raw.chars().next().is_some_and(char::is_uppercase);
        if digit || shaped || capitalized {
            specifics.insert(raw.to_lowercase());
        }
    }
    Features { tokens, specifics }
}

/// Tokens that keep identifier punctuation inside them (`v0.2.0`, `127.0.0.1:8097`), with leading
/// and trailing punctuation trimmed so ordinary sentence punctuation is not "identifier shaped".
fn raw_tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !is_token_char(c))
        .map(|t| t.trim_matches(is_identifier_char))
        .filter(|t| !t.is_empty())
        .collect()
}

/// A char that may appear *inside* a token: alphanumeric or identifier punctuation.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || is_identifier_char(c)
}

/// Identifier punctuation — kept inside a token (`v0.2.0`, `127.0.0.1:8097`), trimmed at its edges.
fn is_identifier_char(c: char) -> bool {
    matches!(c, '_' | '.' | '/' | ':' | '@')
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let intersection = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        intersection / union
    }
}

/// One relation between the new chunk and one older candidate, or `None` below the bar.
fn relation(new: &Features, old: &Features) -> Option<Relation> {
    let overlap = jaccard(&new.tokens, &old.tokens);
    let conflict = overlap >= LINK_JACCARD
        && !new.specifics.is_empty()
        && !old.specifics.is_empty()
        && new.specifics != old.specifics;
    if conflict {
        return Some(Relation::Contradicts);
    }
    let corroborates =
        overlap >= LINK_JACCARD && !new.specifics.is_empty() && new.specifics == old.specifics;
    if corroborates {
        return Some(Relation::Supports);
    }
    // A strictly richer restatement refines the older one. This is checked before the overlap bar
    // because a refinement adds tokens by definition, which lowers the Jaccard score.
    if !new.tokens.is_empty()
        && old.tokens.is_subset(&new.tokens)
        && new.tokens.len() > old.tokens.len()
    {
        return Some(Relation::Refines);
    }
    if overlap >= LINK_JACCARD {
        return Some(Relation::Related);
    }
    None
}

/// Classify a new chunk against its top recall candidates and return the edges to store.
///
/// `candidates` is `(id, text)` best-first; the caller takes it from the same scoped search the
/// read path uses, so the producer and the reader see the same pool. Order is preserved and at most
/// [`EDGE_CAP`] edges are returned. Fail-open by shape: no candidates, no tokens, or no relation
/// above the bar all yield an empty vector, never an error.
#[must_use]
pub fn classify_edges<'a>(
    new_text: &str,
    candidates: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<Edge> {
    let new = analyze(new_text);
    if new.tokens.is_empty() {
        return Vec::new();
    }
    let mut edges = Vec::with_capacity(EDGE_CAP);
    for (id, text) in candidates {
        if id.is_empty() || text.is_empty() {
            continue;
        }
        let Some(rel) = relation(&new, &analyze(text)) else {
            continue;
        };
        edges.push(Edge {
            rel,
            to: id.to_string(),
        });
        if edges.len() == EDGE_CAP {
            break;
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(new: &str, old: &str) -> Option<Relation> {
        classify_edges(new, [("old", old)])
            .into_iter()
            .next()
            .map(|e| e.rel)
    }

    #[test]
    fn a_changed_value_at_high_overlap_is_flagged_contradicts() {
        assert_eq!(
            one("the deploy port is 8080", "the deploy port is 9090"),
            Some(Relation::Contradicts)
        );
    }

    #[test]
    fn the_same_value_at_high_overlap_is_supports() {
        assert_eq!(
            one("the deploy port is 8080", "the deploy port is 8080"),
            Some(Relation::Supports)
        );
    }

    #[test]
    fn unrelated_text_mints_no_edge() {
        assert_eq!(
            one(
                "the deploy port is 8080",
                "please water the plants tomorrow"
            ),
            None
        );
    }

    #[test]
    fn a_strictly_richer_restatement_refines() {
        assert_eq!(
            one("deploy port 8080 on host alpha", "deploy port 8080"),
            Some(Relation::Refines)
        );
    }

    #[test]
    fn high_overlap_without_a_value_is_related() {
        assert_eq!(
            one("the quick brown fox jumps", "the quick brown fox runs"),
            Some(Relation::Related)
        );
    }

    #[test]
    fn the_heuristic_never_mints_supersedes() {
        let candidates = [
            ("same", "the deploy port is 8080"),
            ("changed", "the deploy port is 9090"),
            ("richer", "deploy port 8080 on host alpha"),
            ("lexical", "the quick brown fox runs"),
        ];
        let edges = classify_edges("the deploy port is 8080", candidates);
        assert!(!edges.is_empty(), "the fixture must mint at least one edge");
        assert!(
            edges.iter().all(|e| e.rel != Relation::Supersedes),
            "§13.7: the capture heuristic never emits supersedes; got {edges:?}"
        );
    }

    #[test]
    fn the_stored_row_is_rel_plus_the_other_endpoint() {
        let edge = Edge {
            rel: Relation::Contradicts,
            to: "abc".into(),
        };
        assert_eq!(
            serde_json::to_value(&edge).unwrap(),
            serde_json::json!({ "rel": "contradicts", "to": "abc" })
        );
    }
}
