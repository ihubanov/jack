//! The recall-by-id handle (#545) — a stable id on every shed payload, and a store that redeems it.
//!
//! ## The rule this implements
//!
//! "Never drop history unless recall returned a replacement" (`#545`). A shed without a
//! retrievable handle is information the model can no longer ask for, so every automated shed must
//! leave a token the model can see *and* a mechanism that resolves it.
//!
//! The contract is `docs/spec/core/recall-by-id-handle.md`. This module is the mechanism §2 option
//! (b): an id the model cites, resolved by a tool. It is deliberately **not** a path into a
//! temporary file (§1 forbids a handle whose backing may not survive), and it is deliberately not
//! `sage_recall`, which searches memory by meaning and cannot redeem an id (§2).
//!
//! ## Why the id is content-addressed
//!
//! §1 requires the handle be stable in three senses: across a provider retry, across a fold
//! re-cut, and for as long as the content is redeemable. A counter minted at serialisation fails
//! the first; an index into the tail fails all three and silently re-points at a *different* item
//! after the next `tail.remove(0)` (`virtualize.rs:1010`) — the worst available failure, because it
//! resolves successfully to the wrong bytes.
//!
//! Deriving the id from the payload itself gives all three for free: the same bytes always mint the
//! same id, so a retry and a re-cut cannot change it, and two identical shed payloads collapsing to
//! one entry is harmless (the content is the same, so redemption is correct either way). §1 warns
//! that a content hash is not a handle "unless something actually indexes by it" — this store is
//! that index, which is why the form is legitimate here.
//!
//! ## Scope
//!
//! A `RecallStore` is **turn-scoped**, matching the stub's own claim (§1: "stable for as long as it
//! is redeemable — not one moment longer, and the stub must not imply longer"). The caller owns one
//! for as long as the folded history that cites it is live.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Every handle begins with this, so a model (and a test) can recognize one by sight, and so a
/// resolver can reject a non-handle argument without a lookup.
pub const RECALL_ID_PREFIX: &str = "rc-";

/// Why a redemption failed. Never an empty string: §2 requires that an unresolvable id produce a
/// loud, actionable error, because empty content is indistinguishable from "the original was
/// empty" — the silent-lie pattern this contract exists to forbid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecallError {
    /// No entry for this id. Carries the id so the message the model sees can name it.
    Unknown(String),
}

impl std::fmt::Display for RecallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(id) => write!(
                f,
                "recall id `{id}` is not in this turn's shed store — it was never shed here, \
                 or the turn that shed it has ended. The content cannot be recovered; do not \
                 assume it was empty."
            ),
        }
    }
}

impl std::error::Error for RecallError {}

/// One shed payload and the id that redeems it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallEntry {
    /// The stable handle the model cites.
    pub id: String,
    /// The **original, unsummarised** bytes. §2 requires redemption return these verbatim; a
    /// resolver that summarises is compaction in a new coat and is excluded by §4.
    pub original: String,
}

/// The turn's shed store. Interior mutability because the eviction pass reaches a `&mut` block
/// rather than an owned store, and because the resolver tool redeems through a shared handle.
#[derive(Debug, Default)]
pub struct RecallStore {
    entries: Mutex<BTreeMap<String, String>>,
}

impl RecallStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint the stable id for `payload` and keep its bytes, returning the id.
    ///
    /// Idempotent: stashing the same payload twice is one entry, and the id is the same both times
    /// (that is the content-addressing contract, not an accident).
    pub fn stash(&self, payload: &str) -> String {
        let id = mint(payload);
        let mut guard = self.lock();
        guard
            .entry(id.clone())
            .or_insert_with(|| payload.to_string());
        id
    }

    /// The original bytes for `id`, verbatim and re-citable (the same id redeemed twice returns the
    /// same bytes). Fails loudly on an unknown id.
    pub fn redeem(&self, id: &str) -> Result<String, RecallError> {
        let guard = self.lock();
        guard
            .get(id)
            .cloned()
            .ok_or_else(|| RecallError::Unknown(id.to_string()))
    }

    /// How many payloads are held — for the diagnostic line and for tests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether the store holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Every entry, oldest id first (a `BTreeMap` orders by id, which is content-derived).
    #[must_use]
    pub fn entries(&self) -> Vec<RecallEntry> {
        self.lock()
            .iter()
            .map(|(id, original)| RecallEntry {
                id: id.clone(),
                original: original.clone(),
            })
            .collect()
    }

    /// A poisoned lock is recovered rather than panicked on: the store is a cache of bytes that
    /// were already shed, and a panic here would take down the turn for a diagnostic side-channel.
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Whether `id` is shaped like a handle this store could have issued. Used by the resolver to
/// reject a non-handle argument before touching the map, and by the stub renderer's tests.
#[must_use]
pub fn is_recall_id(id: &str) -> bool {
    id.strip_prefix(RECALL_ID_PREFIX)
        .is_some_and(|rest| rest.len() == 16 && rest.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The stable id for a payload: FNV-1a over the bytes, so no dependency is added and the value is
/// identical on every platform and every run.
///
/// Public because the **stub renderer** mints the id at stub time without holding the store: the id
/// is a pure function of the bytes, so the eviction pass can name a handle before the original is
/// moved into the store. That is what keeps `shrink_stub` pure and its signature unchanged.
#[must_use]
pub fn mint(payload: &str) -> String {
    format!("{RECALL_ID_PREFIX}{:016x}", fnv1a(payload.as_bytes()))
}

/// FNV-1a, 64-bit. Chosen because it is a handful of lines with no crate dependency and no MSRV
/// concern; it is a content *index* here, not a security primitive.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_stable_for_the_same_payload() {
        let store = RecallStore::new();
        let a = store.stash("full tool output");
        let b = store.stash("full tool output");
        assert_eq!(
            a, b,
            "the same bytes must mint the same id (retry/re-cut stability)"
        );
        assert!(is_recall_id(&a));
    }

    #[test]
    fn redemption_returns_the_original_bytes_verbatim() {
        let store = RecallStore::new();
        let original = "line one\nline two\n\u{1f600} unicode tail";
        let id = store.stash(original);
        assert_eq!(
            store.redeem(&id).expect("a stashed id must redeem"),
            original,
            "redemption must be byte-for-byte, never a summary"
        );
    }

    #[test]
    fn redemption_is_re_citable() {
        let store = RecallStore::new();
        let id = store.stash("payload");
        let first = store.redeem(&id).unwrap();
        let second = store.redeem(&id).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn an_unknown_id_fails_loudly_and_never_returns_empty() {
        let store = RecallStore::new();
        let err = store.redeem("rc-0000000000000000").unwrap_err();
        assert_eq!(err, RecallError::Unknown("rc-0000000000000000".to_string()));
        let message = err.to_string();
        assert!(
            message.contains("not in this turn's shed store"),
            "the error must be actionable, got: {message}"
        );
        assert!(
            !message.is_empty(),
            "an empty answer is indistinguishable from an empty original"
        );
    }

    #[test]
    fn an_empty_payload_is_still_distinguishable_from_an_unknown_id() {
        let store = RecallStore::new();
        let id = store.stash("");
        assert_eq!(store.redeem(&id).unwrap(), "");
        assert!(store.redeem("rc-1111111111111111").is_err());
    }

    #[test]
    fn entries_are_listed_with_their_originals() {
        let store = RecallStore::new();
        let id = store.stash("abc");
        let out = store.entries();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, id);
        assert_eq!(out[0].original, "abc");
    }
}
