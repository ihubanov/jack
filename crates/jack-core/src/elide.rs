//! #515: bound a single oversized item in the folded tail, and mark every cut so the model can
//! still reach what it no longer sees.
//!
//! What was measured (build 3f634fea, `jack-4111449.txt`): 10 of 31 folds went out **over** the
//! tail cap — p50 49,849, max 357,802 tokens against a `cap=50000` derived from a 200k window, so
//! a single request carried ~1.7x the declared window. `trim_tail_to_cap` cannot help: it evicts
//! whole units oldest-first and stops at `tail.len() > 1`, so one item that alone exceeds the cap
//! rides into every following request unbounded. Nothing said it had been cut.
//!
//! The operator's rule decides the shape of the fix: **the model must never answer from silently cut
//! information.** So the item is never dropped (dropping a `tool_result` would also strand the
//! `tool_use` that answers it) and never cut silently. Its bulk is replaced by a bounded head plus
//! a marker that names the byte counts and the file holding the whole payload.
//!
//! The spill goes to `<config-home>/tool-output/fold-<n>.txt` — the same directory #544's
//! `spill.rs` uses, so a post-mortem has one place to look. #544 handles the *source* (a tool never
//! returns more than 64 KiB); this handles what is already in a transcript, including histories
//! recorded before that fix, and any oversized message a tool is not responsible for.

use std::path::{Path, PathBuf};

/// Bytes of an oversized item that still travel inline, so the model can identify what it was.
///
/// Deliberately small: this head is the *pointer*, not the content — the whole payload is on disk
/// and the marker says so. 4 KiB is enough for a real result's opening lines. This is the **maximum**;
/// the caller narrows it to a quarter of the item's token cap so the bounded result is genuinely
/// under the cap whatever the cap is (a fixed head would still overshoot a small one).
pub(crate) const ELIDE_HEAD_BYTES: usize = 4 * 1024;

/// Bytes per token the head budget is derived from — the same ruler `estimate_text` uses.
const BYTES_PER_TOKEN: usize = 4;

/// The head budget for a given token cap: never more than [`ELIDE_HEAD_BYTES`], never more than a
/// quarter of the cap itself.
///
/// The narrowing matters for a small window (an 8k window caps at 2000 tokens, so a flat 4 KiB head
/// would eat most of it). It cannot make a *pathologically* tiny cap fit: the marker itself costs
/// ~50 tokens, so a cap below that is not reachable by shrinking the head. Real caps are in the tens
/// of thousands (`window/4`), where this returns [`ELIDE_HEAD_BYTES`] unchanged.
pub(crate) fn head_budget(cap_tokens: usize) -> usize {
    ELIDE_HEAD_BYTES.min(cap_tokens.saturating_mul(BYTES_PER_TOKEN) / 4)
}

/// The text that marks an elided payload. Named so tests and callers can assert on the same bytes
/// the model sees, rather than on a literal duplicated at the assertion.
pub(crate) const ELIDED_TAG: &str = "[elided";

/// The directory fold spills go in: `<config-home>/tool-output`, resolved through `jack_config` so
/// it lands under the same config home as every other writer (#153: one definition, not two).
pub(crate) fn spill_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let config = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    Some(jack_config::resolve_config_home(config.as_deref(), &home).join("tool-output"))
}

/// The longest char-boundary-safe prefix of `text` that is at most `max` bytes.
fn head_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Elide one oversized payload: write the whole thing to `path`, and return the bounded text the
/// model receives instead.
///
/// When the file cannot be written the cut still happens — an over-window request is the defect —
/// but the marker says the full text could **not** be saved, so the model is never told a payload
/// is recoverable when it is not. That distinction is the whole point of the marker.
pub(crate) fn elide(payload: &str, label: &str, path: &Path, head_max: usize) -> String {
    let head = head_bytes(payload, head_max);
    let cut = payload.len().saturating_sub(head.len());
    let wrote = jack_config::write_private(path, payload.as_bytes()).is_ok();
    let where_is = if wrote {
        format!(
            "the full text is at {} (use Read on that path)",
            path.display()
        )
    } else {
        format!(
            "the full text could NOT be saved to {} — this copy is lost",
            path.display()
        )
    };
    format!(
        "{head}\n\n{ELIDED_TAG}: {label} — {} of {} bytes omitted; {where_is}. \
         Do not assume this result ended here.",
        cut,
        payload.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-515-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The operator's rule: a cut payload is on disk AND the model's text names it. Both halves are
    /// asserted, so a future edit cannot keep the marker while dropping the write.
    #[test]
    fn an_elided_payload_is_on_disk_and_the_marker_names_it() {
        let dir = tmp_dir("elide");
        let payload = format!("HEAD-MARKER{}", "x".repeat(9_000));
        let path = dir.join("fold-1.txt");

        let text = elide(&payload, "tool result", &path, ELIDE_HEAD_BYTES);

        assert_eq!(
            std::fs::read_to_string(&path).expect("the full payload is written"),
            payload,
            "the whole payload must be recoverable from disk"
        );
        assert!(text.len() < payload.len(), "the elided text is bounded");
        assert!(
            text.contains("HEAD-MARKER"),
            "the head identifies what was cut: {text}"
        );
        assert!(
            text.contains(&path.display().to_string()),
            "the marker names the file: {text}"
        );
        assert!(
            text.contains(&format!(
                "{} of {} bytes omitted",
                payload.len() - ELIDE_HEAD_BYTES,
                payload.len()
            )),
            "the marker counts exactly what was cut: {text}"
        );
        assert!(
            text.contains("Do not assume this result ended here"),
            "the marker forbids reading the cut as complete: {text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The failure arm must not claim recoverability. A parent that is a regular file is the way
    /// this happens now: the spill writer creates the parent directory (#578), so a merely missing
    /// directory is no longer unwritable — it gets made — while a file in its place fails for any
    /// user, root included.
    #[test]
    fn an_unwritable_spill_says_the_copy_is_lost() {
        let dir = tmp_dir("lost");
        let blocker = dir.join("no-such-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("fold-1.txt");
        let payload = "y".repeat(9_000);

        let text = elide(&payload, "tool result", &path, ELIDE_HEAD_BYTES);

        assert!(
            text.contains("could NOT be saved"),
            "an unwritten spill must say so: {text}"
        );
        assert!(
            !text.contains("use Read on that path"),
            "and must not promise a file that is not there: {text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A multi-byte char must not be split by the byte-bounded head.
    ///
    /// Judged on the head alone, not on the whole rendered text: the marker carries an em dash of
    /// its own, so "every char is ascii or `é`" is false of any bounded output whatever the cut
    /// does. Asserting it on the whole string was a gate that could never pass. The head is pinned
    /// to the whole-char prefix of the exact expected length instead, and the marking is still
    /// required, so shortening the head or dropping the marker stays red.
    #[test]
    fn the_head_cut_respects_char_boundaries() {
        // One leading ascii byte puts every char boundary of this payload on an ODD offset, so the
        // even 4 KiB budget lands mid-char and the cut must back off by one byte.
        let payload = format!("a{}", "é".repeat(5_000));
        let dir = tmp_dir("utf8");
        let path = dir.join("fold-1.txt");

        let head = head_bytes(&payload, ELIDE_HEAD_BYTES);
        assert_eq!(
            head.len(),
            ELIDE_HEAD_BYTES - 1,
            "a budget that lands mid-char backs off to the last whole char, and no further"
        );
        assert!(
            head.chars().all(|c| c.is_ascii() || c == 'é'),
            "no broken char"
        );
        assert_eq!(
            head_bytes(&payload, ELIDE_HEAD_BYTES + 1).len(),
            ELIDE_HEAD_BYTES + 1,
            "a budget already on a boundary is not trimmed"
        );

        let text = elide(&payload, "tool result", &path, ELIDE_HEAD_BYTES);
        assert!(
            text.starts_with(head),
            "the bounded text opens with the whole-char head"
        );
        assert!(
            text.contains(ELIDED_TAG),
            "and the cut is still marked: {text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The head budget narrows to the cap: a fixed 4 KiB head would overshoot a small cap and the
    /// "bounded" result would still be over the window, which is the defect this fix exists for.
    #[test]
    fn a_small_cap_narrows_the_inline_head() {
        assert_eq!(
            head_budget(50_000),
            ELIDE_HEAD_BYTES,
            "wide cap keeps the max head"
        );
        assert_eq!(
            head_budget(100),
            100,
            "a 100-token cap allows 100 bytes, not 4096"
        );
        assert_eq!(head_budget(0), 0, "no cap means no inline head");
        assert!(
            head_budget(1_000) < ELIDE_HEAD_BYTES,
            "still narrowed under the max"
        );
    }
}
