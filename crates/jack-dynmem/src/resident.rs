//! The **resident-memory release** half of #277 — the fix for unbounded per-turn memory growth.
//!
//! The fold ([`crate::virtualize::fold_history`]) shrinks the **wire**: it replaces `older` with a
//! recalled-memory attachment for the duration of one request and returns a *copy*. Nothing ever
//! shrinks the **resident** conversation (`Vec<Message>`), so the live process keeps the full content
//! of every past tool result — including a Read tool's base64 image and a document Read's binary
//! `tool_use_result` — for the whole session. That is the leak measured on the sibling harness
//! (0.9 → 1.5–2.5 GB RSS over 13.5 h, with helper children at 20–34 MB), and Jack's shape is the
//! same: [`crate::virtualize`] doc says the fold is a copy, while `jack-cli`'s interactive loop
//! assigns `history = result.messages` and keeps every byte.
//!
//! # Why the trigger had to become **bytes**-aware
//!
//! The fold trigger counts **tokens**, and the token ruler prices an image or a document block at a
//! flat 2 000 tokens (spec §15.6, [`jack_context`]-side `IMAGE_DOC_TOKENS`) — deliberately, so a
//! 1 MB base64 payload is not mispriced at hundreds of thousands of tokens. That makes the fold
//! trigger *size-blind*: a session that alternates text turns with image Reads never crosses the
//! 16 000-token budget while megabytes accumulate. RSS is a byte quantity, so the release budget
//! here is bytes ([`ResidentLimits::budget_bytes`]); the fold trigger keeps its token ruler, because
//! it answers a different question (how much of the model's window the request consumes) and the
//! operator's spec pins the image constant.
//!
//! # What is released, and what is not
//!
//! Eviction replaces the payload of an **old** `tool_result` block with a small, honest stub that
//! names the evicted size and says the full content is in the session transcript: the leading text
//! ([`ResidentLimits::stub_head_bytes`]) survives so the model still sees what the result began
//! with, an image/document block becomes a one-line text marker, and a document Read's
//! transcript-only `tool_use_result` is dropped from memory. **Message structure is never changed**:
//! no message is removed, roles and tool-use ids stay paired, and the last
//! [`ResidentLimits::keep_recent`] messages are never touched (aligned with the fold's
//! [`crate::virtualize::DEFAULT_TAIL`], so the release boundary and the wire's verbatim tail agree).
//!
//! The **on-disk transcript is untouched**: the caller writes the full turn to the session file
//! before the next turn starts, and the release only ever mutates the in-memory copy. `--resume`
//! therefore replays the complete history.
//!
//! # Fail-open, by construction
//!
//! Below the budget the function is a no-op — the history is byte-identical, the same invariant
//! [`crate::virtualize::should_virtualize`] gives the fold. A zero budget disables the release
//! entirely (the control arm of the #277 test). An already-stubbed payload is skipped, so repeated
//! calls are idempotent.

use serde_json::{json, Value};

use jack_provider::{ContentBlock, Message};

/// Default resident **payload** budget: bytes of tool-result content (text + image/document base64 +
/// a document Read's transcript-only binary) that one session may keep in memory. Above it, the
/// oldest payloads are stubbed. 64 MiB bounds a heavy session without touching recent context.
pub const DEFAULT_RESIDENT_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Default number of trailing messages the release never touches — matches the fold's verbatim tail
/// ([`crate::virtualize::DEFAULT_TAIL`]).
pub const DEFAULT_RESIDENT_KEEP_RECENT: usize = 16;

/// Default number of leading **bytes** of an evicted text result kept as a locator.
pub const DEFAULT_RESIDENT_STUB_HEAD_BYTES: usize = 2_048;

/// Payloads smaller than this are not worth stubbing; the release skips them rather than churn a
/// short result into a marker for a handful of bytes.
pub const MIN_EVICT_BYTES: usize = 512;

/// The prefix every stub carries, so a repeated release pass recognizes (and skips) it.
pub const RESIDENT_EVICTED_TAG: &str = "[jack: elided from resident memory";

/// The release's three knobs. `Default` is the shipped policy
/// ([`DEFAULT_RESIDENT_BUDGET_BYTES`] / [`DEFAULT_RESIDENT_KEEP_RECENT`] /
/// [`DEFAULT_RESIDENT_STUB_HEAD_BYTES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidentLimits {
    /// Byte budget for retained tool-result payloads. `0` disables the release entirely.
    pub budget_bytes: usize,
    /// How many trailing messages are never touched.
    pub keep_recent: usize,
    /// How many leading bytes of an evicted text result to keep as a locator.
    pub stub_head_bytes: usize,
}

impl Default for ResidentLimits {
    fn default() -> Self {
        Self {
            budget_bytes: DEFAULT_RESIDENT_BUDGET_BYTES,
            keep_recent: DEFAULT_RESIDENT_KEEP_RECENT,
            stub_head_bytes: DEFAULT_RESIDENT_STUB_HEAD_BYTES,
        }
    }
}

impl ResidentLimits {
    /// The **disabled** policy — the control arm: the same measurement with the release switched
    /// off, so a bounded-growth assertion can be shown to be non-vacuous.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            budget_bytes: 0,
            ..Self::default()
        }
    }
}

/// What one release pass did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResidentStats {
    /// Retained tool-result payload bytes before the pass.
    pub before_bytes: usize,
    /// Retained tool-result payload bytes after the pass.
    pub after_bytes: usize,
    /// How many messages had at least one payload stubbed.
    pub evicted_messages: usize,
    /// Total payload bytes released.
    pub evicted_bytes: usize,
}

/// The bytes one tool result keeps in memory (its wire content plus the transcript-only
/// `tool_use_result`). Counted **without allocating**: string lengths are summed directly, so
/// measuring a multi-megabyte image does not copy it.
#[must_use]
pub fn block_payload_bytes(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::ToolResult {
            content,
            tool_use_result,
            ..
        } => value_bytes(content) + tool_use_result.as_ref().map_or(0, |v| value_bytes(v) + 16),
        _ => 0,
    }
}

/// The bytes one message keeps in memory as tool-result payload (0 for a message with none).
#[must_use]
pub fn message_payload_bytes(message: &Message) -> usize {
    message.content.iter().map(block_payload_bytes).sum()
}

/// The bytes a whole history keeps in memory as tool-result payload — the quantity the release
/// bounds, and the quantity the #277 measurement records per turn.
#[must_use]
pub fn retained_payload_bytes(history: &[Message]) -> usize {
    history.iter().map(message_payload_bytes).sum()
}

/// Release old tool-result payloads until the history is within `limits.budget_bytes`.
///
/// Oldest-first, never inside the last `limits.keep_recent` messages. A zero budget is a no-op
/// (the disabled control). Message structure is preserved: blocks are rewritten in place, never
/// removed, and tool-use / tool-result pairings are untouched.
pub fn evict_resident_payloads(history: &mut [Message], limits: ResidentLimits) -> ResidentStats {
    let before_bytes = retained_payload_bytes(history);
    let mut stats = ResidentStats {
        before_bytes,
        after_bytes: before_bytes,
        ..ResidentStats::default()
    };
    if limits.budget_bytes == 0 || before_bytes <= limits.budget_bytes {
        return stats;
    }
    let total = history.len();
    let cut = total.saturating_sub(limits.keep_recent);
    let mut running = before_bytes;
    'outer: for message in history.iter_mut().take(cut) {
        let mut touched = false;
        for block in &mut message.content {
            if running <= limits.budget_bytes {
                break 'outer;
            }
            let ContentBlock::ToolResult {
                content,
                tool_use_result,
                ..
            } = block
            else {
                continue;
            };
            let freed = {
                let mut freed = 0usize;
                let payload = value_bytes(content);
                if payload >= MIN_EVICT_BYTES && !value_is_stub(content) {
                    *content = stub_value(content, limits.stub_head_bytes);
                    freed += payload.saturating_sub(value_bytes(content));
                }
                if let Some(binary) = tool_use_result.take() {
                    // Transcript-only (never sent): dropping it from memory costs the model nothing,
                    // so it is released whatever its size.
                    freed += value_bytes(&binary) + 16;
                }
                freed
            };
            if freed > 0 {
                running = running.saturating_sub(freed);
                stats.evicted_bytes += freed;
                if !touched {
                    stats.evicted_messages += 1;
                    touched = true;
                }
            }
        }
    }
    stats.after_bytes = retained_payload_bytes(history);
    stats
}

/// The leading `max_chars` characters of `s`, cut on a char boundary.
fn stub_head(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Rewrite a tool result's wire content into a small, honest stub that keeps its leading text.
fn stub_value(value: &Value, head_chars: usize) -> Value {
    let tag = RESIDENT_EVICTED_TAG;
    match value {
        Value::String(s) => Value::String(stub_text(s, head_chars, s.len())),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| stub_element(item, head_chars))
                .collect(),
        ),
        other => {
            let bytes = value_bytes(other);
            if bytes < MIN_EVICT_BYTES || value_is_stub(other) {
                other.clone()
            } else {
                Value::String(format!(
                    "{tag}: {bytes} bytes — the full result is in the session transcript]"
                ))
            }
        }
    }
}

/// One element of a tool result's content array.
fn stub_element(item: &Value, head_chars: usize) -> Value {
    let tag = RESIDENT_EVICTED_TAG;
    let kind = item.get("type").and_then(Value::as_str);
    match kind {
        Some("image") | Some("document") => {
            let bytes = value_bytes(item);
            json!({
                "type": "text",
                "text": format!(
                    "{tag}: {kind} ({bytes} bytes) — the full result is in the session transcript]"
                ),
            })
        }
        Some("text") => {
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                return item.clone();
            };
            if value_is_stub(item) {
                return item.clone();
            }
            json!({ "type": "text", "text": stub_text(text, head_chars, text.len()) })
        }
        _ => {
            let bytes = value_bytes(item);
            if bytes < MIN_EVICT_BYTES || value_is_stub(item) {
                item.clone()
            } else {
                json!({
                    "type": "text",
                    "text": format!(
                        "{tag}: {bytes} bytes — the full result is in the session transcript]"
                    ),
                })
            }
        }
    }
}

/// A text stub: the first `head_chars` characters, then a marker naming the evicted size.
fn stub_text(text: &str, head_chars: usize, original_bytes: usize) -> String {
    let tag = RESIDENT_EVICTED_TAG;
    let head = stub_head(text, head_chars);
    let elided = original_bytes.saturating_sub(head.len());
    format!("{head}\n{tag}: {elided} bytes — the full result is in the session transcript]")
}

/// Whether this value already carries the eviction marker (so a second pass does not re-stub it).
fn value_is_stub(value: &Value) -> bool {
    fn has_tag(s: &str) -> bool {
        s.contains(RESIDENT_EVICTED_TAG)
    }
    match value {
        Value::String(s) => has_tag(s),
        Value::Array(items) => items.iter().all(value_is_stub),
        Value::Object(map) => map.get("text").and_then(Value::as_str).is_some_and(has_tag),
        _ => false,
    }
}

/// Retained bytes of a JSON value, **approximating the allocation without copying it**: string
/// lengths are summed directly, containers add their keys plus a small node overhead.
fn value_bytes(value: &Value) -> usize {
    match value {
        Value::Null => 0,
        Value::Bool(_) | Value::Number(_) => 8,
        Value::String(s) => s.len(),
        Value::Array(items) => items.iter().map(value_bytes).sum::<usize>() + 16,
        Value::Object(map) => {
            map.iter()
                .map(|(k, v)| k.len() + value_bytes(v))
                .sum::<usize>()
                + 16
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Role;
    use serde_json::json;

    fn limits(budget: usize, keep_recent: usize) -> ResidentLimits {
        ResidentLimits {
            budget_bytes: budget,
            keep_recent,
            stub_head_bytes: 256,
        }
    }

    fn user_text(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
        }
    }

    fn tool_use(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "Read".into(),
                input: json!({ "path": "x" }),
            }],
            is_meta: false,
        }
    }

    fn tool_result(id: &str, text_bytes: usize, image_bytes: usize) -> Message {
        let mut blocks = vec![json!({
            "type": "text",
            "text": "t".repeat(text_bytes),
        })];
        if image_bytes > 0 {
            blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png",
                            "data": "A".repeat(image_bytes) },
            }));
        }
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: Value::Array(blocks),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
        }
    }

    #[test]
    fn below_the_budget_is_byte_identical() {
        let mut h = vec![user_text("hi"), tool_use("t1"), tool_result("t1", 2_000, 0)];
        let before = h.clone();
        let stats = evict_resident_payloads(&mut h, limits(1024 * 1024, 0));
        assert_eq!(h, before);
        assert_eq!(stats.evicted_bytes, 0);
        assert_eq!(stats.before_bytes, stats.after_bytes);
    }

    #[test]
    fn a_zero_budget_disables_the_release() {
        let mut h = vec![tool_use("t1"), tool_result("t1", 4_096, 8_192)];
        let before = h.clone();
        let stats = evict_resident_payloads(&mut h, ResidentLimits::disabled());
        assert_eq!(h, before);
        assert_eq!(stats.evicted_bytes, 0);
    }

    #[test]
    fn old_payloads_shrink_and_the_recent_window_stays_verbatim() {
        let mut h = vec![
            tool_use("old"),
            tool_result("old", 4_096, 8_192),
            tool_use("new"),
            tool_result("new", 4_096, 8_192),
        ];
        let recent = h[2..].to_vec();
        let stats = evict_resident_payloads(&mut h, limits(1_000, 2));
        assert_eq!(h[2..], recent[..], "the keep_recent window is untouched");
        assert!(
            stats.evicted_bytes > 0,
            "the old payload must be released: {stats:?}"
        );
        // The old text keeps its head, then the marker; the image is a one-line text marker.
        let ContentBlock::ToolResult { content, .. } = &h[1].content[0] else {
            panic!("structure preserved");
        };
        let items = content.as_array().expect("array stays an array");
        assert!(items[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("tt"));
        assert!(items[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(RESIDENT_EVICTED_TAG));
        assert_eq!(items[1]["type"], "text");
        assert!(items[1]["text"].as_str().unwrap().contains("image"));
        // Pairing is intact: the tool_use is still there with its id.
        let ContentBlock::ToolUse { id, .. } = &h[0].content[0] else {
            panic!("tool_use preserved");
        };
        assert_eq!(id, "old");
    }

    #[test]
    fn the_document_read_binary_is_released_from_memory() {
        let mut h = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "doc".into(),
                content: json!("see attachment"),
                tool_use_result: Some(
                    json!([{ "type": "pdf", "file": { "data": "A".repeat(65_536) } }]),
                ),
                is_error: false,
            }],
            is_meta: false,
        }];
        let stats = evict_resident_payloads(&mut h, limits(1, 0));
        assert!(
            stats.evicted_bytes >= 65_536,
            "the transcript-only binary must be dropped: {stats:?}"
        );
        let ContentBlock::ToolResult {
            tool_use_result, ..
        } = &h[0].content[0]
        else {
            panic!("structure preserved");
        };
        assert!(tool_use_result.is_none());
    }

    #[test]
    fn a_second_pass_is_idempotent() {
        let mut h = vec![tool_use("t1"), tool_result("t1", 16_384, 65_536)];
        evict_resident_payloads(&mut h, limits(1_000, 0));
        let once = h.clone();
        let stats = evict_resident_payloads(&mut h, limits(1_000, 0));
        assert_eq!(h, once, "an already-stubbed payload is skipped");
        assert_eq!(stats.evicted_bytes, 0);
    }
}
