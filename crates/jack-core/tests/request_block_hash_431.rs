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
//!
//! #431 follow-up: one `system=` hash cannot say WHICH section of the system prompt moved, and the
//! largest remaining cache-tail bucket is the system prompt itself (it moves on 38.6% of the calls
//! that still create >60k cache tokens, and the proven cause is the clock the teammates block
//! pushes per live child). The line therefore also carries one `sec_<name>=` hash per system-prompt
//! section — NAMES AND HASHES ONLY, never a byte of the section text — and this test asserts the
//! three properties that make those fields usable: they are present for the sections that exist,
//! they are stable across identical requests, and changing ONE section moves that section's hash
//! and no other.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TaskEntry, TaskStatus, TurnOutcome};
use jack_provider::debug::DebugSink;
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

const ASK: &str = "the release archive gate rejects our bundle every time; work out why";
const CHANGED_ASK: &str = "a different question entirely: name the default log level";

/// An ask carrying no alphabetic script, so the response-language pin resolves NOTHING and the
/// language section is the configured anchor verbatim — which makes the anchor body itself
/// watchable in the "no section text is ever logged" row below.
const SCRIPTLESS_ASK: &str = "431 646 658 663 54000 61000";

/// Distinctive bodies for the three system-prompt sections this test configures directly. Each is
/// a string that appears ONLY in a section body, so any occurrence in a debug line is a leak.
const PROMPT_BODY: &str = "PROMPT-BODY-9f3a-do-not-log-me";
const ANCHOR_BODY: &str = "ANCHOR-BODY-7c1e-do-not-log-me";
const ACTIVITY_A: &str = "ACTIVITY-A-5d2b-do-not-log-me";
const ACTIVITY_B: &str = "ACTIVITY-B-1e77-do-not-log-me";

/// The section names the builder pushes, in push order. `sec_teammates` and `sec_stubs` are NOT
/// among them: the live-team roster and the deferred-tools stub block both ride the per-call tail
/// (#431), so neither ever reaches the system prompt.
const SECTION_FIELDS: [&str; 5] = [
    "sec_prompt",
    "sec_memory",
    "sec_directive",
    "sec_route",
    "sec_language",
];

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// #431 follow-up: one recalled item, so the fold has a replacement for the `older` history it
/// drops (an empty recall makes `fold_history` return `Unchanged`, and a fixture that cannot fold
/// would leave the seat hashes absent for the wrong reason).
struct OneHitRecall;

impl jack_dynmem::RecallDeps for OneHitRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        vec![jack_dynmem::RecalledItem {
            id: "recall:431-probe".into(),
            text: RECALL_TEXT.into(),
            source: jack_dynmem::RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<jack_dynmem::RecalledItem> {
        Vec::new()
    }
}

/// The recalled item's body — distinctive, so the name-and-hash-only row below can assert it never
/// reaches the line.
const RECALL_TEXT: &str = "RECALL-BODY-431-do-not-log-me";

/// The window this fold fixture pins: the fold engages above `window / 2` and caps the verbatim
/// tail at `window / 4`, so the fold below is owed to THIS setting.
const FOLD_WINDOW: usize = 4_000;

fn read_file_tool() -> jack_provider::ToolDefinition {
    jack_provider::ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": { "file_path": { "type": "string" } },
            "required": ["file_path"]
        }),
    }
}

/// A history the fold is owed on: an earlier exchange plus a long tool tail whose tokens exceed
/// both the fold budget and the tail cap.
fn foldable_history() -> Vec<Message> {
    let read = "filler line that stands in for a large file read\n".repeat(150);
    let mut history = vec![user("an earlier ask")];
    history.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text {
            text: "an earlier answer".into(),
        }],
        is_meta: false,
        origin: Origin::Operator,
    });
    for i in 0..12 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "report.md" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(read.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user("and now a fresh ask"));
    history
}

/// Run one folding turn and return its `request block-hash` line plus every line it emitted.
async fn fold_block_hash_line(sink: &LineRecorder) -> (String, Vec<String>) {
    let before = sink.len();
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("done")));
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-431-fold".into()),
            context_window: Some(FOLD_WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall))
    .with_tools(
        vec![read_file_tool()],
        Box::new(jack_core::testing::StubToolRunner::returning("line 1")),
    );
    let result = agent
        .run(foldable_history())
        .await
        .expect("the fold turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let all = sink.lines_since(before);
    let lines = sink.block_hash_lines_since(before);
    assert_eq!(
        lines.len(),
        1,
        "one block-hash line per model call; got {lines:?}"
    );
    (lines.into_iter().next().expect("one line"), all)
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

    /// Every line emitted since `from`, in emission order.
    fn lines_since(&self, from: usize) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .skip(from)
            .cloned()
            .collect()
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

/// Run one turn with a system prompt and a language anchor this test owns, optionally with one
/// LIVE teammate registered on the agent's own registry, and return the `request block-hash` line
/// plus every line the turn emitted.
async fn sectioned_block_hash_line(
    sink: &LineRecorder,
    activity: Option<&str>,
) -> (String, Vec<String>) {
    let before = sink.len();
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("done")));
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            system: Some(PROMPT_BODY.into()),
            language_anchor: Some(ANCHOR_BODY.into()),
            ..Default::default()
        },
    );
    if let Some(activity) = activity {
        // #431's proven suspect: the teammates block renders one line per LIVE child into the
        // lead's system prompt, and that line carries a clock (`elapsed_secs`) — so a live child
        // makes the whole system block move, which is the bucket this probe has to be able to see.
        agent.tasks().register(TaskEntry {
            id: "section-probe-1".into(),
            brief: "watch the archive gate".into(),
            description: Some("gate-watcher".into()),
            agent_type: Some("Explore".into()),
            background: false,
            status: TaskStatus::Running,
            started_at: None,
            last_activity_at: None,
            activity: activity.into(),
            input_tokens: 0,
            output_tokens: 0,
        });
    }
    let result = agent
        .run(vec![user(SCRIPTLESS_ASK)])
        .await
        .expect("the turn completes");
    if activity.is_none() {
        assert_eq!(result.outcome, TurnOutcome::EndTurn);
    }

    let all = sink.lines_since(before);
    let lines = sink.block_hash_lines_since(before);
    assert_eq!(
        lines.len(),
        1,
        "one block-hash line per model call; got {lines:?}"
    );
    (lines.into_iter().next().expect("one line"), all)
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

fn has_field(fields: &[(String, String)], key: &str) -> bool {
    fields.iter().any(|(k, _)| k == key)
}

/// Every `sec_` field on the line, as `(name, value)` in emission order.
fn section_fields(fields: &[(String, String)]) -> Vec<(String, String)> {
    fields
        .iter()
        .filter(|(k, _)| k.starts_with("sec_"))
        .cloned()
        .collect()
}

/// Assert `key` is a short hex hash on this line.
fn assert_short_hex(fields: &[(String, String)], key: &str) {
    let value = field(fields, key);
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

fn assert_absent<'a>(lines: impl IntoIterator<Item = &'a String>, needle: &str, where_: &str) {
    for line in lines {
        assert!(
            !line.contains(needle),
            "{where_}: the section body {needle:?} must never reach a debug line; got {line:?}"
        );
    }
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
        assert_short_hex(&parsed, key);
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

    // ---- #431 follow-up: the per-section hashes of the system prompt ----

    // Row 1 — the sections that EXIST carry a hash field, and the ones that do not are absent.
    // A default `AgentConfig` configures a system prompt and arms auto-dispatch (`DispatchMode::
    // Always`, so the directive is pushed), and this helper also sets a language anchor. With no
    // memory capture, no tool selector, no live teammate and no route, exactly `sec_prompt`,
    // `sec_directive` and `sec_language` are pushed, so exactly those three are named.
    let (sectioned, all_lines) = sectioned_block_hash_line(&sink, None).await;
    let sectioned_fields = fields(&sectioned);
    for key in ["sec_prompt", "sec_directive", "sec_language"] {
        assert!(
            has_field(&sectioned_fields, key),
            "the block-hash line must name the section {key}: {sectioned}"
        );
        assert_short_hex(&sectioned_fields, key);
    }
    for key in ["sec_memory", "sec_stubs", "sec_teammates", "sec_route"] {
        assert!(
            !has_field(&sectioned_fields, key),
            "no {key} section is pushed on this request, so the line must not carry one: \
             {sectioned}"
        );
    }

    // The pre-existing fields keep their names AND their order, and every per-section hash rides
    // AFTER `n=`, so the whole old line is still a prefix of the new one and a reader that parses
    // `system= tools= msg0..msg3= n=` is unaffected.
    let keys: Vec<&str> = sectioned_fields
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    let legacy = ["system", "tools", "msg0", "msg1", "msg2", "msg3", "n"];
    assert_eq!(
        &keys[..legacy.len()],
        &legacy[..],
        "the pre-#431 fields must keep their names and their order: {sectioned}"
    );
    assert!(
        keys[legacy.len()..]
            .iter()
            .all(|key| SECTION_FIELDS.contains(key)),
        "only named section fields may follow n=, got {:?}: {sectioned}",
        &keys[legacy.len()..]
    );

    // Row 2 — STABILITY: two identical requests print identical SECTION hashes too. A per-section
    // probe whose sections jitter on an unchanged request would be noise, not evidence.
    let (sectioned_again, _) = sectioned_block_hash_line(&sink, None).await;
    assert_eq!(
        section_fields(&sectioned_fields),
        section_fields(&fields(&sectioned_again)),
        "identical requests must print identical per-section hashes: {sectioned} vs \
         {sectioned_again}"
    );

    // Row 3 — LOAD-BEARING: the live teammate is the proven suspect (one line per live teammate,
    // carrying a tick clock). Since #431 it rides the per-call tail instead of the system prompt, so
    // changing it must leave the system hash alone — that IS the fix — while every section hash also
    // holds (the roster is no longer a section at all).
    let (with_teammate_a, teammate_a_lines) =
        sectioned_block_hash_line(&sink, Some(ACTIVITY_A)).await;
    let (with_teammate_b, teammate_b_lines) =
        sectioned_block_hash_line(&sink, Some(ACTIVITY_B)).await;
    let a = fields(&with_teammate_a);
    let b = fields(&with_teammate_b);
    assert!(
        !has_field(&a, "sec_teammates") && !has_field(&b, "sec_teammates"),
        "the roster is tail-carried now, so no sec_teammates section may be named: \
         {with_teammate_a} vs {with_teammate_b}"
    );
    for (key, value) in section_fields(&a) {
        assert_eq!(
            value,
            field(&b, &key),
            "changing the live teammate must NOT move {key}: {with_teammate_a} vs \
             {with_teammate_b}"
        );
    }
    assert_eq!(
        field(&a, "system"),
        field(&b, "system"),
        "the live teammate's clock must no longer rewrite the system prompt at all — that is the \
         prefix the cache matches: {with_teammate_a} vs {with_teammate_b}"
    );

    // Row 4 — NAMES AND HASHES ONLY. No section body reaches ANY line this process emits, and the
    // block-hash line in particular carries no fragment of the prompt, the anchor or the teams
    // block — a `--debug` file is a document that gets pasted into reports.
    assert_absent(&all_lines, PROMPT_BODY, "the configured system prompt body");
    assert_absent(
        &all_lines,
        ANCHOR_BODY,
        "the configured language anchor body",
    );
    assert_absent(&all_lines, "<teammates>", "the rendered teams block");
    assert_absent(&all_lines, ACTIVITY_A, "the live teammate's activity");
    assert_absent(&all_lines, ACTIVITY_B, "the live teammate's activity");
    assert_absent(
        &teammate_a_lines,
        ACTIVITY_A,
        "the live teammate's activity",
    );
    assert_absent(
        &teammate_b_lines,
        ACTIVITY_B,
        "the live teammate's activity",
    );
    assert_absent(&teammate_a_lines, "<teammates>", "the rendered teams block");

    // ---- #431 follow-up: the fold seats and the recalled-block identity ----

    // Row 5 — the two SEAT hashes exist on a folded request and nowhere else. `msg0..msg3=` can say
    // a slot moved; only these say where the fold cut and what the tail ends on.
    let (folded, fold_all) = fold_block_hash_line(&sink).await;
    assert!(
        fold_all
            .iter()
            .any(|line| line.starts_with("jack-fold: folded")),
        "the fixture must actually fold, or the seat hashes are absent for the wrong reason; \
         sink saw: {fold_all:?}"
    );
    let folded_fields = fields(&folded);
    for key in ["fold_anchor", "tail_end", "recall_block"] {
        assert_short_hex(&folded_fields, key);
    }
    assert_ne!(
        field(&folded_fields, "fold_anchor"),
        field(&folded_fields, "tail_end"),
        "the anchor (last message left out) and the tail end (newest kept) must be different \
         messages: {folded}"
    );

    // Row 6 — a request that did NOT fold carries neither seat, so an absent field reads as
    // "no fold", never as "the seats held".
    for key in ["fold_anchor", "tail_end"] {
        assert!(
            !has_field(&parsed, key),
            "an unfolded request must carry no {key}: {first}"
        );
    }

    // Row 7 — the recalled item's ids ride BOTH id hashes (one item: sorted and emission order
    // coincide, so the two agree here by construction — the three-way discrimination between a set
    // change, a reorder and a field change is unit-tested where the ids can be varied).
    for key in ["recall_set", "recall_seq"] {
        assert_short_hex(&folded_fields, key);
    }
    assert_eq!(
        field(&folded_fields, "recall_set"),
        field(&folded_fields, "recall_seq"),
        "with one recalled item the sorted set and the emission order are the same sequence: \
         {folded}"
    );

    // Row 8 — NAMES AND HASHES ONLY, the same rule as Row 4: the recalled item's TEXT must never
    // reach a line, only the hash of the block that carries it.
    assert_absent(&fold_all, RECALL_TEXT, "the recalled item's body");

    // Row 9 — #431 cause probe: this folded request is the FIRST this agent sends, so there is no
    // baseline to compare against and the line says so (`recall_break=first`) rather than implying
    // a comparison that never happened. It also tells a moved `recall_block` apart from a re-fold
    // or a re-query on the lines that follow.
    assert_eq!(
        field(&folded_fields, "recall_break"),
        "first",
        "the first request of an agent must carry recall_break=first: {folded}"
    );
}
