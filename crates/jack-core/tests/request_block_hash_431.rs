//! #431: the per-request block-hash probe.
//!
//! The provider's prompt cache matches a byte prefix of the serialized request, and `--debug`
//! showed ~62k cache-creation tokens on almost every call. The fix for the diagnosis is a single
//! `--debug` line naming — by short stable hash, no bodies — the system prompt, the tools block
//! and the first four shaped messages, so the operator reads off which block moved first.
//!
//! The probe is only usable if its hashes are STABLE: two identical requests must print identical
//! hashes (otherwise a diff over a real log is noise), and a change to one component must move
//! that component's hash (otherwise the probe cannot see the break it exists to find). This test
//! drives the real agent loop twice with the same ask and once with a changed ask, and reads the
//! emitted lines off the installed debug sink.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::debug::DebugSink;
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason};

const ASK: &str = "the release archive gate rejects our bundle every time; work out why";
const CHANGED_ASK: &str = "a different question entirely: name the default log level";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

/// Records every `--debug` line this process emits, so the probe is asserted where it is emitted.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

impl LineRecorder {
    fn len(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// The `request block-hash` lines emitted since `from`, in emission order.
    fn block_hash_lines_since(&self, from: usize) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .skip(from)
            .filter(|line| line.starts_with("request block-hash "))
            .cloned()
            .collect()
    }
}

/// Run one turn with `ask` and return the FIRST `request block-hash` line the sink saw.
async fn first_block_hash_line(sink: &LineRecorder, ask: &str) -> String {
    let before = sink.len();
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("done")));
    let agent = Agent::new(Box::new(stub), AgentConfig::default());
    let result = agent
        .run(vec![user(ask)])
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let lines = sink.block_hash_lines_since(before);
    assert_eq!(
        lines.len(),
        1,
        "one block-hash line per model call; got {lines:?}"
    );
    lines.into_iter().next().expect("one line")
}

/// Turn a line into `(field-name, value)` pairs after the leading `request block-hash ` prefix.
fn fields(line: &str) -> Vec<(String, String)> {
    line.strip_prefix("request block-hash ")
        .expect("the line carries the block-hash prefix")
        .split_whitespace()
        .map(|pair| {
            let (key, value) = pair.split_once('=').expect("each token is key=value");
            (key.to_string(), value.to_string())
        })
        .collect()
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("missing field {key}"))
}

#[tokio::test]
async fn request_block_hashes_are_stable_for_identical_requests_and_move_when_one_block_changes() {
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test owns the integration binary's debug sink"
    );

    // Two identical requests: every hash field (and `n=`) must be identical.
    let first = first_block_hash_line(&sink, ASK).await;
    let second = first_block_hash_line(&sink, ASK).await;
    assert_eq!(
        first, second,
        "identical requests must print identical block hashes for a log diff to be meaningful"
    );

    // The line must carry all seven named blocks plus `n=`, with short hex values.
    let parsed = fields(&first);
    for key in ["system", "tools", "msg0", "msg1", "msg2", "msg3"] {
        let value = field(&parsed, key);
        assert_eq!(
            value.len(),
            8,
            "field {key} must be a short hex hash, got {value:?}"
        );
        assert!(
            value.chars().all(|c| c.is_ascii_hexdigit()),
            "field {key} must be hex, got {value:?}"
        );
    }
    let n: usize = field(&parsed, "n")
        .parse()
        .expect("the n field is the shaped request's message count");
    assert!(n >= 1, "the shaped request carries at least the ask");

    // Change the ask (which the shaped request hoists to message 0): system and tools are
    // untouched, but the message hash must move.
    let changed = first_block_hash_line(&sink, CHANGED_ASK).await;
    let changed_fields = fields(&changed);
    assert_eq!(
        field(&parsed, "system"),
        field(&changed_fields, "system"),
        "changing the ask must not move the system hash"
    );
    assert_eq!(
        field(&parsed, "tools"),
        field(&changed_fields, "tools"),
        "changing the ask must not move the tools hash"
    );
    assert_ne!(
        field(&parsed, "msg0"),
        field(&changed_fields, "msg0"),
        "changing the ask must move the msg0 hash: {first} vs {changed}"
    );

    // Every missing slot hashes to the same fixed marker, so a short request's line is
    // reproducible and cannot be mistaken for content.
    let slot = |index: usize| field(&parsed, &format!("msg{index}")).to_string();
    let missing_slots: Vec<usize> = (0..4).filter(|index| *index >= n).collect();
    if missing_slots.len() >= 2 {
        let marker = slot(missing_slots[0]);
        for index in &missing_slots[1..] {
            assert_eq!(
                slot(*index),
                marker,
                "every missing slot must hash to one fixed marker"
            );
        }
    }
}
