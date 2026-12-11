//! #545 layer 3 — the **resolver**: redeeming a recall id back to the bytes it replaced.
//!
//! Layer 2 gives every shed payload a stub that names a recall id. This module is the other half:
//! the tool the model calls to turn that id back into content, and the argument validation that
//! stands between them.
//!
//! ## The one hard rule
//!
//! Redemption returns the original **verbatim** (§2.2). It is not a summary, a re-read, or a
//! best-effort reconstruction: a resolver that paraphrases is compaction wearing a new coat, and §4
//! excludes it. This module therefore holds no formatting, truncation or summarising code at all —
//! [`redeem`] calls the store and hands back exactly what it returns, so "verbatim" is structural
//! rather than a property two implementations have to agree on.
//!
//! ## Loud failure
//!
//! An id that does not resolve is an error the model can see and act on, never empty content
//! (§2.3). Empty content is indistinguishable from "the original was empty", which is the silent
//! lie the whole contract exists to forbid. [`redeem`] also rejects an argument that is not shaped
//! like a handle *before* touching the store, so a typo'd tool name or a pasted prose fragment
//! reports as itself rather than as "unknown id".

use crate::recall::{is_recall_id, RecallError, RecallStore, RECALL_ID_PREFIX};

/// The tool name the stub text and the advertised surface must agree on.
pub const RECALL_TOOL_NAME: &str = "recall_shed";

/// What a redemption produced, for the caller that renders the tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redeemed {
    /// The id that was redeemed, echoed so a multi-id answer can be told apart.
    pub id: String,
    /// The original bytes, unmodified.
    ///
    /// An empty string here means the **original really was empty** — not that redemption failed.
    /// The two are never confusable, because every failure is an `Err` and never an `Ok` with a
    /// blank body. That is the invariant §2.3 rests on, so it is stated as the type's contract: use
    /// the `Result`, not `original.is_empty()`, to tell "could not recover" from "recovered nothing".
    pub original: String,
}

/// Validate that `id` is shaped like a handle. `false` means the argument is not a recall id at all
/// — a different failure from "a well-formed id this turn never shed", and the caller says so.
#[must_use]
pub fn looks_like_handle(id: &str) -> bool {
    is_recall_id(id)
}

/// Redeem one id against `store`, verbatim.
///
/// # Errors
///
/// [`RecallError::Unknown`] when this turn never shed `id`; [`RecallError::Unreadable`] when it did
/// but the spooled bytes cannot be read back. Both are loud, and neither ever yields empty content.
pub fn redeem(store: &RecallStore, id: &str) -> Result<Redeemed, RecallError> {
    if !looks_like_handle(id) {
        // Named as `Unknown` deliberately: from the store's point of view the id does not exist,
        // and a separate variant would invite a caller to treat a malformed id as recoverable. The
        // message is the actionable part, and it names the shape.
        return Err(RecallError::Unknown(id.to_string()));
    }
    let original = store.redeem(id)?;
    Ok(Redeemed {
        id: id.to_string(),
        original,
    })
}

/// The error text for an argument that is not a handle at all — names the expected shape, because
/// a model that invented an id needs to know what a real one looks like.
#[must_use]
pub fn malformed_id_message(id: &str) -> String {
    format!(
        "`{id}` is not a recall id. A recall id is `{RECALL_ID_PREFIX}` followed by 16 hex digits, \
         exactly as it appears in the shed stub — copy it from the stub rather than typing one."
    )
}

/// How a tool result should present a redemption (§3: "a marker that this is a redeemed original,
/// not live content, so the model can tell the two apart").
///
/// The marker is a one-line **header** and the original follows it unchanged. Ordering matters: a
/// header the model can skip past is a label, whereas a footer would put text *after* the redeemed
/// bytes and make "verbatim" untrue in the literal sense a test would assert. It names all three
/// facts the model needs to hold the right thing: that these are recalled bytes, not live output;
/// which id produced them; and that the content is unmodified.
#[must_use]
pub fn render_redeemed(redeemed: &Redeemed) -> String {
    format!(
        "[recalled original `{}` — shed content redeemed verbatim, not live tool output]\n{}",
        redeemed.id, redeemed.original
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recall::mint;

    #[test]
    fn a_shed_payload_round_trips_verbatim() {
        let store = RecallStore::new();
        // Bytes chosen to catch any reformatting: blank lines, trailing spaces, non-ASCII, CRLF.
        let original = "line one  \n\n  indented\ttab\r\nunicode: ✓ é 漢字\n";
        let id = store.stash(original);
        let redeemed = redeem(&store, &id).expect("a shed handle resolves");
        assert_eq!(
            redeemed.original, original,
            "redemption must return the original bytes with nothing added, removed or reflowed"
        );
    }

    #[test]
    fn redemption_is_re_citable_through_the_renderer() {
        let store = RecallStore::new();
        let id = store.stash("payload");
        let first = render_redeemed(&redeem(&store, &id).unwrap());
        let second = render_redeemed(&redeem(&store, &id).unwrap());
        assert_eq!(
            first, second,
            "the same handle renders the same bytes twice"
        );
        assert!(
            first.contains("payload"),
            "the rendered result carries the original: {first}"
        );
        assert!(
            first.contains(&id),
            "the rendered result names the id it redeemed: {first}"
        );
    }

    #[test]
    fn an_unknown_handle_fails_loudly_and_never_returns_empty() {
        let store = RecallStore::new();
        let error = redeem(&store, &mint("never shed")).expect_err("unknown id must fail");
        let message = error.to_string();
        assert!(!message.is_empty(), "the error is never an empty string");
        assert!(
            message.contains("cannot be recovered"),
            "the failure states the consequence: {message}"
        );
    }

    #[test]
    fn a_malformed_id_is_rejected_before_the_store() {
        let store = RecallStore::new();
        for bad in ["", "not-an-id", "rc-", "rc-xyz", "rc-0123456789abcde"] {
            assert!(
                redeem(&store, bad).is_err(),
                "`{bad}` is not a handle and must not resolve"
            );
            assert!(
                !looks_like_handle(bad),
                "`{bad}` must not look like a handle"
            );
        }
        let message = malformed_id_message("not-an-id");
        assert!(
            message.contains(RECALL_ID_PREFIX) && message.contains("16 hex"),
            "the message teaches the shape: {message}"
        );
    }

    #[test]
    fn a_large_payload_round_trips_without_truncation() {
        let store = RecallStore::new();
        let original = "x".repeat(512 * 1024);
        let id = store.stash(&original);
        let redeemed = redeem(&store, &id).expect("resolves");
        assert_eq!(
            redeemed.original.len(),
            original.len(),
            "no truncation: a resolver that shortens content is a summariser"
        );
        assert_eq!(redeemed.original, original);
    }
}
