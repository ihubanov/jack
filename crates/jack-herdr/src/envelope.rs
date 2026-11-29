//! The **`attr_fmt=json1` ingress envelope** — unwrap what herdr-web types into the composer
//! (#178, site 1 of 6).
//!
//! Jack advertises `attr_fmt=json1` ([`crate::registration::ATTR_FMT_KEY`]), so a herdr-web
//! client that sees that token stops gluing an author prefix onto the line and sends one JSON
//! object instead (`send-queue.ts` — the envelope is only ever sent to a pane that ASKED):
//!
//! ```text
//! {"herdr":1,"author":"alice","text":"hi"}
//! ```
//!
//! The key is `author` because `herdr-agent-stream/1` already calls it that (`send-queue.ts`:
//! "two transports carrying the same fact should not disagree about its name"), and `herdr: 1` is
//! the sentinel that names the format. Note the key is for the **harness, not the model** —
//! unwrapped, the model never sees the author, which is the whole point. So Jack must unwrap, or
//! the model reads JSON where a sentence should be.
//!
//! ## Only what is certainly ours
//!
//! A composer can legitimately hold JSON that is not an envelope, and the readline path below is
//! reached for **every** submit, envelope or not. The rule is therefore: unwrap only on positive
//! evidence (the sentinel), and hand back the original bytes untouched on anything else. A
//! `"alice: hi"` prefix line, a bare `{`, a JSON array and a JSON object without the sentinel are
//! all `Kept` verbatim — a wrong unwrap destroys a prompt, a missed one only shows an author to
//! the model.
//!
//! A `herdr` key holding some other number is also `Kept`, not unwrapped: that is a different
//! dialect, and guessing at its body shape would be worse than leaving it.
//!
//! ## The one malformed case worth naming
//!
//! `herdr: 1` **with a `text` that is missing or not a string** is [`Verdict::Malformed`]. The
//! body is unrecoverable, so the prompt would otherwise be lost, and a caller can say so. An
//! empty `author` is not malformed — only the attribution is missing, not the message.

use serde_json::Value;

/// The sentinel key that names the format.
pub const SENTINEL_KEY: &str = "herdr";
/// The only sentinel value this module accepts.
pub const SENTINEL_VALUE: u64 = 1;
/// The author field.
pub const AUTHOR_KEY: &str = "author";
/// The message body field.
pub const TEXT_KEY: &str = "text";

/// What a submitted line turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict<'a> {
    /// A well-formed envelope: the author and the message, split.
    Unwrapped {
        /// The authenticated author. Empty when the envelope carried none.
        author: String,
        /// The message body — what the model must read.
        text: String,
    },
    /// Not ours (or a dialect we do not claim). Submit the bytes exactly as they arrived.
    Kept(&'a str),
    /// Our sentinel, but the body is unrecoverable: the `text` is missing or not a string.
    Malformed,
}

/// Classify one submitted line.
///
/// `line` is returned borrowed in [`Verdict::Kept`], so the untouched path costs nothing. Only the
/// outer whitespace is ignored for *detection* — the kept bytes are the original ones.
#[must_use]
pub fn classify(line: &str) -> Verdict<'_> {
    let trimmed = line.trim();
    // Cheap reject before parsing: every envelope starts with `{`.
    if !trimmed.starts_with('{') {
        return Verdict::Kept(line);
    }
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) else {
        return Verdict::Kept(line);
    };
    match map.get(SENTINEL_KEY).and_then(Value::as_u64) {
        Some(SENTINEL_VALUE) => {}
        // Absent, or a value from another dialect.
        _ => return Verdict::Kept(line),
    }
    let Some(text) = map.get(TEXT_KEY).and_then(Value::as_str) else {
        return Verdict::Malformed;
    };
    let author = map
        .get(AUTHOR_KEY)
        .and_then(Value::as_str)
        .unwrap_or_default();
    Verdict::Unwrapped {
        author: author.to_string(),
        text: text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{classify, Verdict};

    #[test]
    fn the_captured_envelope_unwraps() {
        // Exactly what send-queue.ts's `wrap` builds for fmt=json1.
        let line = r#"{"herdr":1,"author":"alice","text":"hi"}"#;
        assert_eq!(
            classify(line),
            Verdict::Unwrapped {
                author: "alice".into(),
                text: "hi".into()
            }
        );
    }

    #[test]
    fn surrounding_whitespace_is_ignored_for_detection() {
        assert_eq!(
            classify("  {\"herdr\":1,\"author\":\"a\",\"text\":\"hi\"}\n"),
            Verdict::Unwrapped {
                author: "a".into(),
                text: "hi".into()
            }
        );
    }

    #[test]
    fn a_missing_author_still_unwraps() {
        // Only the attribution is lost, not the message.
        assert_eq!(
            classify(r#"{"herdr":1,"text":"hi"}"#),
            Verdict::Unwrapped {
                author: String::new(),
                text: "hi".into()
            }
        );
    }

    #[test]
    fn a_non_string_author_does_not_lose_the_message() {
        assert_eq!(
            classify(r#"{"herdr":1,"author":7,"text":"hi"}"#),
            Verdict::Unwrapped {
                author: String::new(),
                text: "hi".into()
            }
        );
    }

    #[test]
    fn the_prefix_dialect_is_kept_verbatim() {
        // `alice: hi` is what a non-json1 pane gets; it must pass through byte-identical.
        assert_eq!(classify("alice: hi"), Verdict::Kept("alice: hi"));
    }

    #[test]
    fn json_without_the_sentinel_is_kept_verbatim() {
        for line in [
            r#"{"hello":"world"}"#,
            r#"{"herdr":2,"author":"a","text":"hi"}"#, // a dialect we do not claim
            r#"{"herdr":"1","author":"a","text":"hi"}"#, // string, not a number
            r#"["herdr",1]"#,
        ] {
            assert_eq!(classify(line), Verdict::Kept(line), "{line}");
        }
    }

    #[test]
    fn malformed_json_is_kept_not_eaten() {
        for line in ["{", "{\"herdr\":1,", "{}", "snake"] {
            assert_eq!(classify(line), Verdict::Kept(line), "{line}");
        }
    }

    #[test]
    fn our_sentinel_without_a_usable_body_is_malformed() {
        for line in [
            r#"{"herdr":1}"#,
            r#"{"herdr":1,"author":"a"}"#,
            r#"{"herdr":1,"author":"a","text":7}"#,
            r#"{"herdr":1,"author":"a","text":null}"#,
        ] {
            assert_eq!(classify(line), Verdict::Malformed, "{line}");
        }
    }

    #[test]
    fn an_empty_body_is_still_an_unwrap() {
        // An empty message is legitimate; only a MISSING/non-string one is malformed.
        assert_eq!(
            classify(r#"{"herdr":1,"author":"a","text":""}"#),
            Verdict::Unwrapped {
                author: "a".into(),
                text: String::new()
            }
        );
    }

    #[test]
    fn multiline_bodies_survive() {
        // A multi-line paste is wrapped inside the string, so the escapes must round-trip.
        let line = r#"{"herdr":1,"author":"a","text":"one\ntwo"}"#;
        assert_eq!(
            classify(line),
            Verdict::Unwrapped {
                author: "a".into(),
                text: "one\ntwo".into()
            }
        );
    }
}
