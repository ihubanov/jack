//! The **resident-memory release** half of #277 — the fix for unbounded per-turn memory growth.
//!
//! The fold ([`crate::virtualize::fold_history`]) shrinks the **wire**: it replaces `older` with a
//! recalled-memory attachment for the duration of one request and returns a *copy*. Nothing ever
//! shrinks the **resident** conversation (`Vec<Message>`), so the live process keeps the full content
//! of every past tool result — including a Read tool's base64 image and a document Read's binary
//! `tool_use_result` — and of every past tool-use **input body** (a `Write`'s `content`, an
//! `Edit`'s replacement text) for the whole session. That is the leak measured on the sibling harness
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
//! Eviction replaces the payload of an **old** block with a small, honest stub that names the
//! evicted size and says the full content is in the session transcript. Two kinds of block carry
//! payload, and the same oldest-first pass releases both:
//!
//! * a `tool_result` — the leading text ([`ResidentLimits::stub_head_bytes`]) survives so the model
//!   still sees what the result began with, an image/document block becomes a one-line text marker,
//!   and a document Read's transcript-only `tool_use_result` is dropped from memory;
//! * a `tool_use` — the large **string values** inside its `input` (a `Write`'s `content`, an
//!   `Edit`'s `old_string`/`new_string`, at any nesting depth) are rewritten the same way, keeping
//!   their head as a locator. **Every key keeps its name and its JSON type** — a stubbed value stays
//!   a string — so the replayed history remains schema-valid for the tool it names.
//!
//! **Message structure is never changed**: no message is removed, roles and the `tool_use` id →
//! `tool_result` pairing stay intact (only a body is rewritten), and the last
//! [`ResidentLimits::keep_recent`] messages are never touched (aligned with the fold's
//! [`crate::virtualize::DEFAULT_TAIL`], so the release boundary and the wire's verbatim tail agree).
//!
//! # The measurement is the release's own unit
//!
//! [`block_payload_bytes`] counts exactly what the pass can free: a `tool_result`'s wire content and
//! transcript-only binary, plus a `tool_use` input's **stubbable string values**. Keys, punctuation
//! and non-string scalars are not counted, because the pass cannot free them. A counted byte that
//! cannot be evicted makes `budget_bytes` unreachable and turns the bound into a permanent false
//! red; an uncounted byte that can be evicted makes the bound blind to real growth. Count unit =
//! evict unit.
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

/// Default resident **payload** budget: bytes of tool payload (a `tool_result`'s text +
/// image/document base64 + a document Read's transcript-only binary, and a `tool_use` input's
/// stubbable string values) that one session may keep in memory. Above it, the oldest payloads are
/// stubbed. 64 MiB bounds a heavy session without touching recent context.
pub const DEFAULT_RESIDENT_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Default number of trailing messages the release never touches — matches the fold's verbatim tail
/// ([`crate::virtualize::DEFAULT_TAIL`]).
pub const DEFAULT_RESIDENT_KEEP_RECENT: usize = 16;

/// Default number of leading **bytes** of an evicted text result kept as a locator.
pub const DEFAULT_RESIDENT_STUB_HEAD_BYTES: usize = 2_048;

/// Payload floor: values smaller than this are not worth stubbing, and the release skips them
/// rather than churn a short result into a marker. It is derived from the **default** stub head so
/// a stub can never be bigger than the value it replaces (#277 R1 defect: a flat 512 floor sat
/// below the stub's own cost, so a 512–2 150-byte payload stubbed *larger*, was tagged, and could
/// never be evicted again). Correctness for any `ResidentLimits::stub_head_bytes` override comes
/// from [`shrink_stub`]'s positive-shrinkage guard, not from this floor.
pub const MIN_EVICT_BYTES: usize = DEFAULT_RESIDENT_STUB_HEAD_BYTES + 256;

/// The prefix every stub carries, so a repeated release pass recognizes (and skips) it.
pub const RESIDENT_EVICTED_TAG: &str = "[jack: elided from resident memory";

/// The release's three knobs. `Default` is the shipped policy
/// ([`DEFAULT_RESIDENT_BUDGET_BYTES`] / [`DEFAULT_RESIDENT_KEEP_RECENT`] /
/// [`DEFAULT_RESIDENT_STUB_HEAD_BYTES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidentLimits {
    /// Byte budget for retained tool payloads (results and tool-use input bodies). `0` disables
    /// the release entirely.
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
    /// Releasable tool-payload bytes before the pass.
    pub before_bytes: usize,
    /// Releasable tool-payload bytes after the pass.
    pub after_bytes: usize,
    /// How many messages had at least one payload stubbed.
    pub evicted_messages: usize,
    /// Total payload bytes released.
    pub evicted_bytes: usize,
}

/// The bytes one block **can still give back** to the release, measured in the release's own unit:
/// [`stub_value`] / [`stub_input_strings`] are literally what computes it. For a `tool_result` that
/// is what stubbing its wire content would free plus the whole transcript-only `tool_use_result`;
/// for a `tool_use` it is the string leaves inside `input` that a stub would shrink.
///
/// The ledger is net of the stub, and it is the **same predicate the pass applies** (#277 R1): a
/// byte counted here is a byte the pass frees, and a byte the pass cannot free (a key, a number, a
/// sub-threshold value) is not counted. Gross counting would make `budget_bytes` unreachable; blind
/// counting (the old `_ => 0`) let the budget read green while memory grew.
#[must_use]
pub fn block_payload_bytes(block: &ContentBlock, stub_head_bytes: usize) -> usize {
    match block {
        ContentBlock::ToolResult {
            content,
            tool_use_result,
            ..
        } => {
            stub_value(content, stub_head_bytes).1
                + tool_use_result.as_ref().map_or(0, |v| value_bytes(v) + 16)
        }
        // #277 R1: a `Write`/`Edit` **input body** is retained for the whole session and used to be
        // counted as zero, so the budget could read green while memory grew.
        ContentBlock::ToolUse { input, .. } => input_payload_bytes(input, stub_head_bytes),
        _ => 0,
    }
}

/// The releasable tool payload of one message (0 for a message with none).
#[must_use]
pub fn message_payload_bytes(message: &Message, stub_head_bytes: usize) -> usize {
    message
        .content
        .iter()
        .map(|block| block_payload_bytes(block, stub_head_bytes))
        .sum()
}

/// The releasable tool payload of a whole history — the quantity the release bounds, and the
/// quantity the #277 measurement records per turn.
#[must_use]
pub fn retained_payload_bytes(history: &[Message], stub_head_bytes: usize) -> usize {
    history
        .iter()
        .map(|message| message_payload_bytes(message, stub_head_bytes))
        .sum()
}

/// Release old tool payloads until the history is within `limits.budget_bytes`.
///
/// Oldest-first, never inside the last `limits.keep_recent` messages. A zero budget is a no-op
/// (the disabled control). Message structure is preserved: blocks are rewritten in place, never
/// removed, and a `tool_use` keeps its id and its pairing with its `tool_result` — only its input
/// **body** is stubbed, the same way a tool result's body is.
pub fn evict_resident_payloads(history: &mut [Message], limits: ResidentLimits) -> ResidentStats {
    let before_bytes = retained_payload_bytes(history, limits.stub_head_bytes);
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
            let freed = match block {
                ContentBlock::ToolResult {
                    content,
                    tool_use_result,
                    ..
                } => {
                    let (stubbed, mut freed) = stub_value(content, limits.stub_head_bytes);
                    if freed > 0 {
                        *content = stubbed;
                    }
                    if let Some(binary) = tool_use_result.take() {
                        // Transcript-only (never sent): dropping it from memory costs the model
                        // nothing, so it is released whatever its size.
                        freed += value_bytes(&binary) + 16;
                    }
                    freed
                }
                // The input **body** is stubbed; the block, its id and its pairing survive.
                ContentBlock::ToolUse { input, .. } => {
                    stub_input_strings(input, limits.stub_head_bytes)
                }
                _ => 0,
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
    stats.after_bytes = retained_payload_bytes(history, limits.stub_head_bytes);
    stats
}

/// The bytes a stub would free from one **string leaf**. `Some` only when the stub is strictly
/// smaller than the text — the single predicate shared by the counter, the eviction pass and
/// `ResidentStats`: a byte counted is a byte the pass frees, both net of the stub.
fn shrink_stub(text: &str, head_chars: usize, original_bytes: usize) -> Option<String> {
    if text.contains(RESIDENT_EVICTED_TAG) {
        return None;
    }
    let tag = RESIDENT_EVICTED_TAG;
    let head = stub_head(text, head_chars);
    let elided = original_bytes.saturating_sub(head.len());
    let stub =
        format!("{head}\n{tag}: {elided} bytes — the full result is in the session transcript]");
    (stub.len() < text.len()).then_some(stub)
}

/// Bytes [`shrink_stub`] would free from this string leaf right now (0 if it is already a stub).
fn string_saving(s: &str, head_chars: usize) -> usize {
    s.len()
        .saturating_sub(shrink_stub(s, head_chars, s.len()).map_or(s.len(), |stub| stub.len()))
}

/// The releasable bytes of a tool-use `input`: its string leaves only. Keys, numbers and
/// sub-threshold values are **not** counted — the pass never rewrites them, and counting a byte it
/// cannot free would make `budget_bytes` unreachable (the #277 R1 ruling: counted ⇒ evictable).
fn input_payload_bytes(input: &Value, head_chars: usize) -> usize {
    match input {
        Value::String(s) => string_saving(s, head_chars),
        Value::Array(items) => items
            .iter()
            .map(|item| input_payload_bytes(item, head_chars))
            .sum(),
        Value::Object(map) => map
            .values()
            .map(|value| input_payload_bytes(value, head_chars))
            .sum(),
        _ => 0,
    }
}

/// Stub the large **string leaves** of a tool-use `input`, in place. A leaf keeps its head as a
/// locator and gains the eviction marker; it stays a `Value::String`, and the surrounding objects
/// keep every key and every type, so the replayed tool call stays schema-valid and the block keeps
/// its id → `tool_result` pairing. Returns the bytes freed.
fn stub_input_strings(input: &mut Value, head_chars: usize) -> usize {
    match input {
        Value::String(s) => {
            let original = s.len();
            let Some(stub) = shrink_stub(s, head_chars, original) else {
                return 0;
            };
            let freed = original - stub.len();
            *s = stub;
            freed
        }
        Value::Array(items) => items
            .iter_mut()
            .map(|item| stub_input_strings(item, head_chars))
            .sum(),
        Value::Object(map) => map
            .values_mut()
            .map(|value| stub_input_strings(value, head_chars))
            .sum(),
        _ => 0,
    }
}

/// The leading `max_chars` characters of `s`, cut on a char boundary.
fn stub_head(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Rewrite a tool result's wire content into a small, honest stub that keeps its leading text.
/// Returns `(value, bytes freed)`. When the rewrite would not be strictly smaller — a short text, a
/// tiny image, an already-stubbed block — the value comes back **unchanged** with 0, so a payload
/// can never be tagged into permanent un-evictability by a stub that grew it (#277 R1).
fn stub_value(value: &Value, head_chars: usize) -> (Value, usize) {
    match value {
        Value::String(s) => match shrink_stub(s, head_chars, s.len()) {
            Some(stub) => {
                let freed = s.len() - stub.len();
                (Value::String(stub), freed)
            }
            None => (value.clone(), 0),
        },
        Value::Array(items) => {
            let mut freed = 0usize;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let (stubbed, saving) = stub_element(item, head_chars);
                freed += saving;
                out.push(stubbed);
            }
            if freed == 0 {
                (value.clone(), 0)
            } else {
                (Value::Array(out), freed)
            }
        }
        other => stub_scalar(other),
    }
}

/// A non-string, non-array tool-result payload: a marker when that is strictly smaller.
fn stub_scalar(value: &Value) -> (Value, usize) {
    let bytes = value_bytes(value);
    if bytes < MIN_EVICT_BYTES || value_is_stub(value) {
        return (value.clone(), 0);
    }
    let marker = Value::String(format!(
        "{RESIDENT_EVICTED_TAG}: {bytes} bytes — the full result is in the session transcript]"
    ));
    let freed = bytes.saturating_sub(value_bytes(&marker));
    if freed == 0 {
        (value.clone(), 0)
    } else {
        (marker, freed)
    }
}

/// One element of a tool result's content array: `(value, bytes freed)`, unchanged when not smaller.
fn stub_element(item: &Value, head_chars: usize) -> (Value, usize) {
    let kind = item.get("type").and_then(Value::as_str);
    let marker = |text: String| json!({ "type": "text", "text": text });
    match kind {
        Some(k @ ("image" | "document")) => {
            let bytes = value_bytes(item);
            let stubbed = marker(format!(
                "{RESIDENT_EVICTED_TAG}: {k} ({bytes} bytes) — the full result is in the session transcript]"
            ));
            let freed = bytes.saturating_sub(value_bytes(&stubbed));
            if freed == 0 {
                (item.clone(), 0)
            } else {
                (stubbed, freed)
            }
        }
        Some("text") => {
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                return (item.clone(), 0);
            };
            let Some(stub) = shrink_stub(text, head_chars, text.len()) else {
                return (item.clone(), 0);
            };
            let stubbed = marker(stub);
            let freed = value_bytes(item).saturating_sub(value_bytes(&stubbed));
            if freed == 0 {
                (item.clone(), 0)
            } else {
                (stubbed, freed)
            }
        }
        _ => {
            let bytes = value_bytes(item);
            if bytes < MIN_EVICT_BYTES || value_is_stub(item) {
                return (item.clone(), 0);
            }
            let stubbed = marker(format!(
                "{RESIDENT_EVICTED_TAG}: {bytes} bytes — the full result is in the session transcript]"
            ));
            let freed = bytes.saturating_sub(value_bytes(&stubbed));
            if freed == 0 {
                (item.clone(), 0)
            } else {
                (stubbed, freed)
            }
        }
    }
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

    /// A `Write` tool call whose input carries a big `content` body — the #277 R1 payload.
    fn write_tool_use(id: &str, body_bytes: usize) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "Write".into(),
                input: json!({
                    "file_path": "/tmp/out.txt",
                    "content": "w".repeat(body_bytes),
                }),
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

    /// What the SHIPPED pass frees from exactly this block, in isolation (budget 1 byte, nothing
    /// kept) — not a second formula that could drift from the first.
    fn isolated_free(block: &ContentBlock) -> usize {
        let mut history = vec![Message {
            role: Role::Assistant,
            content: vec![block.clone()],
            is_meta: false,
        }];
        evict_resident_payloads(&mut history, limits(1, 0)).evicted_bytes
    }

    fn tool_result_block(content: Value, tool_use_result: Option<Value>) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: "t".into(),
            content,
            tool_use_result,
            is_error: false,
        }
    }

    #[test]
    fn the_counter_equals_what_an_isolated_eviction_frees() {
        // #277 R1, point 2: one unit for count, evict and freed. A counted byte the pass cannot
        // free would make `budget_bytes` unreachable; an uncounted byte it can free made this whole
        // class invisible (it used to read 0 for a multi-megabyte Write body).
        let head = 256;
        let already_stubbed = stub_value(&json!("t".repeat(8_192)), head).0;
        let shapes = [
            ("small result", tool_result_block(json!("short"), None)),
            (
                "large result",
                tool_result_block(
                    Value::Array(vec![
                        json!({ "type": "text", "text": "t".repeat(16_384) }),
                        json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": "image/png",
                                        "data": "A".repeat(65_536) },
                        }),
                    ]),
                    Some(json!([{ "type": "pdf", "file": { "data": "A".repeat(4_096) } }])),
                ),
            ),
            (
                "already-stubbed result",
                tool_result_block(already_stubbed, None),
            ),
            (
                "Write with a large content body",
                ContentBlock::ToolUse {
                    id: "w".into(),
                    name: "Write".into(),
                    input: json!({ "file_path": "/tmp/out.txt", "content": "w".repeat(65_536) }),
                },
            ),
            (
                "tool-use with only a small file_path",
                ContentBlock::ToolUse {
                    id: "r".into(),
                    name: "Read".into(),
                    input: json!({ "file_path": "img.png" }),
                },
            ),
        ];
        for (name, block) in &shapes {
            assert_eq!(
                block_payload_bytes(block, head),
                isolated_free(block),
                "{name}: the ledger must equal the pass, not approximate it"
            );
            // And the pass's own books balance: what it says it freed is what the ledger lost.
            let mut h = vec![Message {
                role: Role::Assistant,
                content: vec![block.clone()],
                is_meta: false,
            }];
            let stats = evict_resident_payloads(&mut h, limits(1, 0));
            assert_eq!(
                stats.after_bytes,
                stats.before_bytes - stats.evicted_bytes,
                "{name}: before − freed must equal after: {stats:?}"
            );
        }
        // And the class that used to be invisible is now measured.
        let write = &shapes[3].1;
        assert!(
            block_payload_bytes(write, head) > 60_000,
            "a large Write body must be counted, not zero"
        );
        assert_eq!(message_payload_bytes(&tool_use("s1"), head), 0);
    }

    #[test]
    fn a_stub_that_would_grow_the_payload_is_not_applied() {
        // #277 R1 defect: with a 2 048-char head, the stub builder kept a 600-byte text whole and
        // appended the marker, so the "stub" was larger, freed 0, and STILL tagged the block —
        // after which it could never be evicted. The guard is positive shrinkage, not a size floor.
        let mut h = vec![tool_result("big", 16_384, 0), tool_result("small", 600, 0)];
        let small_before = h[1].content[0].clone();
        let big_head = ResidentLimits {
            budget_bytes: 1,
            keep_recent: 0,
            stub_head_bytes: 2_048,
        };
        let stats = evict_resident_payloads(&mut h, big_head);
        assert!(
            stats.evicted_bytes > 0,
            "the big payload is released: {stats:?}"
        );
        assert_eq!(
            h[1].content[0], small_before,
            "a stub that would grow the value leaves it byte-identical — never tagged"
        );
    }

    #[test]
    fn a_tool_use_input_body_is_stubbed_and_its_schema_survives() {
        let mut h = vec![write_tool_use("w1", 65_536), user_text("hi")];
        let stats = evict_resident_payloads(&mut h, limits(1_000, 0));
        assert!(
            stats.evicted_bytes >= 65_000,
            "the input body must be released: {stats:?}"
        );
        assert_eq!(
            stats.after_bytes, 0,
            "nothing releasable is left: {stats:?}"
        );
        let ContentBlock::ToolUse { id, name, input } = &h[0].content[0] else {
            panic!("the block itself, and its type, survive");
        };
        assert_eq!(id, "w1", "the id still pairs with its tool_result");
        assert_eq!(name, "Write");
        let content = input
            .get("content")
            .expect("a required key is never dropped")
            .as_str()
            .expect("its JSON type is still a string");
        assert!(
            content.starts_with("wwww"),
            "the head survives as a locator"
        );
        assert!(content.contains(RESIDENT_EVICTED_TAG));
        assert_eq!(
            input["file_path"], "/tmp/out.txt",
            "a short sibling key is untouched"
        );
    }

    #[test]
    fn a_second_pass_never_re_stubs_a_tool_use_body() {
        let mut h = vec![write_tool_use("w1", 65_536)];
        evict_resident_payloads(&mut h, limits(1_000, 0));
        let once = h.clone();
        let stats = evict_resident_payloads(&mut h, limits(1_000, 0));
        assert_eq!(h, once, "an already-stubbed input is skipped");
        assert_eq!(stats.evicted_bytes, 0);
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
