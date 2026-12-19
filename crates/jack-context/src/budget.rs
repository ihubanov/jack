//! #546: the payload budget — how many bytes of image or pasted text a request may carry.
//!
//! `docs/spec/core/image-paste-budget.md` §2 pins the two decisions this module owns:
//!
//! - **The unit is decoded BYTES, not tokens.** The token estimate prices an embedded image at a
//!   flat [`crate::IMAGE_DOC_TOKENS`] regardless of payload length, so it cannot bound anything:
//!   a 4 KB PNG and a 40 MB PNG both cost 2 000 tokens. Enforcing a budget on the estimate would
//!   be decorative for exactly the payloads it exists to catch. The estimate answers "what does
//!   this cost the model"; this budget answers "how much are we willing to send".
//! - **The number is overridable from the environment**, following `JACK_CONTEXT_WINDOW`, because
//!   the right budget depends on the deployed model.
//!
//! The default below is **uncalibrated** and says so: no measurement exists in the tree for "how
//! many bytes a deployed provider will accept", and a page that invented a figure would be
//! guessing. It is deliberately conservative and one env var away from being changed.

/// The decoded-byte budget a single payload may carry before it is spilled to disk.
///
/// **Uncalibrated** (see the module doc): chosen to be under the per-image limits the major
/// providers document, not derived from a measurement. Override with
/// [`PAYLOAD_BUDGET_ENV`] to match a deployed model.
pub const PAYLOAD_BUDGET_BYTES: u64 = 5 * 1024 * 1024;

/// The environment variable that overrides [`PAYLOAD_BUDGET_BYTES`], in decoded bytes.
pub const PAYLOAD_BUDGET_ENV: &str = "JACK_PAYLOAD_BUDGET_BYTES";

/// The text that marks a payload which was not sent. Named so tests and callers assert on the same
/// bytes the model sees rather than on a literal duplicated at each assertion — the pattern
/// `elide::ELIDED_TAG` and `resident::RESIDENT_EVICTED_TAG` already set.
pub const PAYLOAD_SPILL_TAG: &str = "[payload not sent";

/// The sentence that **ends** every marker.
///
/// Paired with [`PAYLOAD_SPILL_TAG`] so a caller can delimit one marker inside a larger prompt
/// without re-deriving its shape: the interactive driver quotes a bounded paste back to the
/// operator at submit time (§3), and it locates that marker by scanning from the tag to this
/// trailer. Both are constants here for the reason the tag is — a literal copied into a second
/// crate would drift from the text the model actually reads.
pub const PAYLOAD_SPILL_TRAILER: &str = "so do not assume you have seen it.";

/// Parse a budget from its raw env value, rejecting a value that would make the budget useless.
///
/// `None` for an absent, unparsable, or **zero** value: a zero budget would spill every image and
/// every paste, which is a misconfiguration rather than a policy, and silently accepting it would
/// disable the feature in the most confusing possible way.
#[must_use]
pub fn parse_budget(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

/// The effective payload budget: [`PAYLOAD_BUDGET_ENV`] when set and valid, else
/// [`PAYLOAD_BUDGET_BYTES`].
#[must_use]
pub fn payload_budget_from_env() -> u64 {
    parse_budget(std::env::var(PAYLOAD_BUDGET_ENV).ok().as_deref()).unwrap_or(PAYLOAD_BUDGET_BYTES)
}

/// The **wire** size of a decoded payload: base64 is 4/3 of the input, rounded up.
///
/// Named because the gap between the two forms is where an off-by-a-third bug lives: a budget
/// stated in bytes means something different before and after encoding, so the form is always
/// said out loud.
#[must_use]
pub fn wire_bytes(decoded: u64) -> u64 {
    decoded.div_ceil(3) * 4
}

/// How far over `budget` a decoded payload is, or `None` when it fits.
///
/// Strictly **over**: a payload exactly at the budget is allowed, so the boundary is not a cliff
/// where the number the operator configured is itself refused.
#[must_use]
pub fn excess_over_budget(decoded: u64, budget: u64) -> Option<u64> {
    decoded.checked_sub(budget).filter(|&over| over > 0)
}

/// The marker that stands in a request where a payload was not sent.
///
/// Carries the four fields `docs/spec/core/image-paste-budget.md` §3 requires: **what it was**,
/// **how big it was**, **where it came from**, and **why it was cut**. Dimensions are deliberately
/// absent — `read_image` never decodes the image, so width×height is not available and this must
/// not write a field it cannot fill.
///
/// `location` is the caller's sentence naming the on-disk copy. It must not promise the model a
/// retrieval the tree cannot perform: §3 records that no shipped tool is a resolver, so a paste
/// (whose spill is ordinary text a later `Read` *can* open) may say "use Read on that path", while
/// an image (whose source file hits this same budget again) may not.
#[must_use]
pub fn spill_marker(kind: &str, decoded: u64, budget: u64, location: &str) -> String {
    format!(
        "{PAYLOAD_SPILL_TAG}: {kind} — {decoded} bytes decoded ({wire} bytes on the wire), \
         over the {budget}-byte payload budget. {location} The payload itself was NOT sent, \
         so do not assume you have seen it.",
        wire = wire_bytes(decoded)
    )
}

/// A stable **recall handle** for a spilled payload: `jack-payload://<name>`.
///
/// The handle is what the model can quote back to correlate a marker with the file holding the
/// bytes, and it is deliberately a *scheme-tagged identifier* rather than a bare path: when the
/// resolver lands (#545) it is the string that becomes retrievable, and until then nothing in the
/// tree has to change to make it one. It must therefore never be rendered as "available on
/// request" — `spill_location` states what is actually possible today.
#[must_use]
pub fn recall_handle(name: &str) -> String {
    format!("jack-payload://{name}")
}

/// Write a payload that is over budget to `path`, returning whether it landed.
///
/// The caller builds the marker with [`spill_marker`] and decides what `location` may promise. This
/// function does the write and **reports failure rather than swallowing it**: the marker must say
/// "this copy is lost" when the file could not be written, because a marker that promises a path
/// with nothing behind it is worse than one that admits the loss — the same rule `elide` states.
#[must_use]
pub fn spill_payload(path: &std::path::Path, payload: &[u8]) -> bool {
    // #578: the spill is plain text (a pasted operator payload) under the config home, so BOTH the
    // directory and the file are created owner-only — `create_dir_all` + `std::fs::write` applied
    // the umask and left them 0755/0644 on a fresh machine.
    jack_config::write_private(path, payload).is_ok()
}

/// The `location` sentence for a spill that did (or did not) land, kept beside [`spill_marker`] so
/// every call site tells the model the same thing.
///
/// `redeemable` is the caller's honest answer to "can a later tool call reach these bytes". A paste
/// spilled as plain text is paged by `Read`; a `Read` image whose **source file** is the payload is
/// not, because reading it again meets this same budget.
#[must_use]
pub fn spill_location(path: &std::path::Path, wrote: bool, redeemable: bool) -> String {
    if !wrote {
        return format!(
            "It could NOT be saved to {} — this copy is lost.",
            path.display()
        );
    }
    if redeemable {
        format!(
            "The full payload is at {} (use Read on that path; it accepts offset and limit to page \
             through it).",
            path.display()
        )
    } else {
        format!(
            "A copy was written to {}, but reading it again meets this same budget — treat this as \
             provenance, not as the content.",
            path.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §2's central point: the budget is on the decoded payload, and the wire form is named so a
    /// reader cannot mistake one for the other.
    #[test]
    fn the_wire_form_is_a_third_larger_and_the_marker_names_both() {
        assert_eq!(wire_bytes(3), 4);
        assert_eq!(wire_bytes(4), 8, "partial triples round up");
        assert_eq!(wire_bytes(0), 0);

        let marker = spill_marker("image/png", 4_096, 1_024, "It is at /tmp/x.png.");
        assert!(
            marker.contains("4096 bytes decoded") && marker.contains("5464 bytes on the wire"),
            "the marker names the unit of both numbers: {marker}"
        );
    }

    /// The boundary is inclusive: a payload exactly at the budget fits. A cliff there would mean
    /// the configured number is itself refused.
    #[test]
    fn a_payload_exactly_at_the_budget_fits_and_one_byte_over_does_not() {
        assert_eq!(excess_over_budget(1_024, 1_024), None);
        assert_eq!(excess_over_budget(1_023, 1_024), None);
        assert_eq!(excess_over_budget(1_025, 1_024), Some(1));
    }

    /// A zero or unparsable override is a misconfiguration, not a policy: it must fall back to the
    /// default instead of spilling every payload.
    #[test]
    fn a_zero_or_unparsable_override_falls_back_to_the_default() {
        assert_eq!(parse_budget(Some("0")), None, "zero would spill everything");
        assert_eq!(parse_budget(Some("")), None);
        assert_eq!(parse_budget(Some("lots")), None);
        assert_eq!(parse_budget(Some("2048")), Some(2_048));
        assert_eq!(
            parse_budget(Some(" 2048 ")),
            Some(2_048),
            "surrounding space is tolerated"
        );
        assert_eq!(
            payload_budget_from_env(),
            parse_budget(std::env::var(PAYLOAD_BUDGET_ENV).ok().as_deref())
                .unwrap_or(PAYLOAD_BUDGET_BYTES)
        );
    }

    /// §3: the marker carries the four fields and does not invent dimensions.
    #[test]
    fn the_marker_says_what_it_was_how_big_where_and_why() {
        let marker = spill_marker(
            "pasted text",
            9_000,
            1_000,
            "The full text is at /tmp/paste-1.txt (use Read on that path).",
        );
        assert!(marker.contains("pasted text"), "what it was: {marker}");
        assert!(marker.contains("9000 bytes"), "how big: {marker}");
        assert!(marker.contains("/tmp/paste-1.txt"), "where: {marker}");
        assert!(
            marker.contains("over the 1000-byte payload budget"),
            "why: {marker}"
        );
        assert!(
            !marker.contains("width") && !marker.contains("height"),
            "dimensions are unavailable, so they must not be promised: {marker}"
        );
    }

    /// #578 HIGH 2: a spilled payload under the config home is plain text — the file must be 0600
    /// in a 0700 directory whatever the umask, not the world-readable 0644/0755 the old
    /// `create_dir_all` + `std::fs::write` produced.
    #[cfg(unix)]
    #[test]
    fn a_spilled_payload_lands_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-spill578-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("tool-output").join("paste.txt");

        assert!(spill_payload(&path, b"pasted secret text"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "pasted secret text"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "the spill file must be 0600"
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "the spill directory must be 0700"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
