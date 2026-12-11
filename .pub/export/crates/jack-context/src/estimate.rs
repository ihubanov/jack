//! Token-estimation fallback (spec §15.6).
//!
//! When the endpoint returns **no `usage`** and a token-count probe is unavailable or fails
//! (the probe returns `null` and **never throws**), the harness estimates cost locally:
//!
//! - **default** ~4 bytes/token, conservative (it drives compaction timing, so it must not
//!   *under*-count);
//! - **dense structured text** ~2 bytes/token (many single-char tokens);
//! - **images / documents** a flat [`IMAGE_DOC_TOKENS`] each — the constant deliberately matches
//!   the micro-compaction image cap, so a 1 MB embedded document is not mis-estimated at hundreds
//!   of thousands of tokens;
//!
//! and **structured blocks are summed per block**: text by length, tool calls by name plus
//! stringified input, and tool results **recurse** into their content.

use jack_provider::ContentBlock;
use serde_json::Value;

/// Default bytes-per-token for ordinary text (spec §15.6). Conservative on purpose: the estimate
/// drives compaction timing, so over-counting is safer than under-counting.
pub const DEFAULT_BYTES_PER_TOKEN: u64 = 4;

/// Bytes-per-token for **dense structured text** (serialized JSON, code-like content).
pub const DENSE_BYTES_PER_TOKEN: u64 = 2;

/// Flat token cost for an image or document block. **Do not change this** — it deliberately
/// matches the micro-compaction image cap (spec §15.6).
pub const IMAGE_DOC_TOKENS: u64 = 2_000;

/// Estimate the tokens of a message's content blocks, summing per block (spec §15.6).
///
/// Text by [`estimate_text`]; tool calls by name plus [`estimate_dense`] of the stringified
/// input; tool results by [`estimate_value`] **recurse**; images/documents a flat
/// [`IMAGE_DOC_TOKENS`].
#[must_use]
pub fn estimate_tokens(blocks: &[ContentBlock]) -> u64 {
    blocks.iter().map(estimate_block).sum()
}

/// One block's cost. A tool result's `content` is what the **model** sees and is what recurses;
/// the transcript-only `tool_use_result` (e.g. a document Read's binary block) is never sent, so
/// it is not counted.
fn estimate_block(block: &ContentBlock) -> u64 {
    match block {
        ContentBlock::Text { text } => estimate_text(text),
        ContentBlock::ToolUse { name, input, .. } => {
            estimate_text(name) + estimate_dense(&input.to_string())
        }
        ContentBlock::ToolResult { content, .. } => estimate_value(content),
        // #561: an inline image in a sampling request costs the same flat estimate as any other
        // image block on the wire — it is bytes to a vision model, not text it can read.
        ContentBlock::Image { .. } => IMAGE_DOC_TOKENS,
        // #328: a typed resume event is transcript-only and never sent, so it costs nothing on
        // the wire.
        ContentBlock::Event(_) => 0,
    }
}

/// Estimate the tokens of ordinary `text` at the default rate ([`DEFAULT_BYTES_PER_TOKEN`]),
/// rounding **up** (conservative).
#[must_use]
pub fn estimate_text(text: &str) -> u64 {
    tokens_for(text.len() as u64, DEFAULT_BYTES_PER_TOKEN)
}

/// Estimate the tokens of **dense structured** `text` ([`DENSE_BYTES_PER_TOKEN`]), rounding up.
#[must_use]
pub fn estimate_dense(text: &str) -> u64 {
    tokens_for(text.len() as u64, DENSE_BYTES_PER_TOKEN)
}

/// Recurse into a JSON value the way a tool result's content is described in spec §15.6: strings
/// as text, arrays element-wise, a `text` block by its text, an image/document block a flat
/// [`IMAGE_DOC_TOKENS`], other objects/containers as dense stringified text.
#[must_use]
pub fn estimate_value(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::Bool(_) | Value::Number(_) => 1,
        Value::String(s) => estimate_text(s),
        Value::Array(items) => items.iter().map(estimate_value).sum(),
        Value::Object(_) => match value.get("type").and_then(Value::as_str) {
            // An embedded image or document is a flat cost, NOT priced by payload length.
            Some("image") | Some("document") => IMAGE_DOC_TOKENS,
            // A text content block recurses to its text, not to its stringified JSON envelope.
            Some("text") => value
                .get("text")
                .and_then(Value::as_str)
                .map_or(0, estimate_text),
            // Anything else is structured data: price it as dense stringified text.
            _ => estimate_dense(&value.to_string()),
        },
    }
}

/// `bytes ÷ per_token`, rounded **up** — the estimate must not under-count.
fn tokens_for(bytes: u64, per_token: u64) -> u64 {
    bytes.div_ceil(per_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_rate_rounds_up_and_is_zero_for_empty() {
        assert_eq!(estimate_text(""), 0);
        assert_eq!(estimate_text("abcd"), 1); // 4 bytes / 4
        assert_eq!(estimate_text("abcde"), 2); // 5 bytes -> ceil -> 2 (conservative)
        assert_eq!(estimate_text(&"a".repeat(400)), 100);
    }

    #[test]
    fn dense_rate_is_twice_as_dense() {
        assert_eq!(estimate_dense("abcd"), 2); // 4 / 2
        assert_eq!(estimate_dense("abcde"), 3); // ceil(5/2)
        assert_eq!(estimate_dense(""), 0);
    }

    #[test]
    fn image_block_is_a_flat_two_thousand() {
        let img = json!({ "type": "image", "source": { "type": "base64", "data": "AAAA" } });
        assert_eq!(estimate_value(&img), IMAGE_DOC_TOKENS);
        // A 1 MB-ish payload is NOT priced by length.
        let big = json!({ "type": "image", "source": { "data": "A".repeat(1_000_000) } });
        assert_eq!(estimate_value(&big), IMAGE_DOC_TOKENS);
        // A document block too.
        assert_eq!(
            estimate_value(&json!({ "type": "document" })),
            IMAGE_DOC_TOKENS
        );
    }

    #[test]
    fn tool_call_is_name_plus_dense_input() {
        let blocks = [ContentBlock::ToolUse {
            id: "t1".into(),
            name: "Read".into(),           // 4 bytes -> 1
            input: json!({ "path": "x" }), // `{"path":"x"}` 12 bytes -> dense 6
        }];
        assert_eq!(estimate_tokens(&blocks), 1 + 6);
    }

    #[test]
    fn tool_result_recurses_into_its_content() {
        // A result whose content is an array: a small text block + an image block.
        let blocks = [ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: json!([
                { "type": "text", "text": "abcd" },          // 4 bytes -> 1
                { "type": "image", "source": {} },           // flat 2000
            ]),
            tool_use_result: None,
            is_error: false,
        }];
        assert_eq!(estimate_tokens(&blocks), 1 + IMAGE_DOC_TOKENS);
    }

    #[test]
    fn hand_computed_mixed_fixture() {
        // Text(1) + ToolUse(1 + 6) + ToolResult(text 1 + image 2000) = 2009.
        let blocks = [
            ContentBlock::Text {
                text: "abcd".into(),
            }, // 1
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "Read".into(),           // 1
                input: json!({ "path": "x" }), // 6
            },
            ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: json!([
                    { "type": "text", "text": "efgh" },      // 1
                    { "type": "image", "source": {} },       // 2000
                ]),
                tool_use_result: None,
                is_error: false,
            },
        ];
        assert_eq!(estimate_tokens(&blocks), 2009);
    }

    #[test]
    fn a_plain_string_tool_result_is_priced_as_text() {
        let blocks = [ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: json!("abcd"), // 4 bytes -> 1
            tool_use_result: None,
            is_error: false,
        }];
        assert_eq!(estimate_tokens(&blocks), 1);
    }
}
