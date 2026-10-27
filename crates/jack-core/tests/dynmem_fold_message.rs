//! The fold core (#220) on the **real** `jack_provider::Message` — the concrete
//! `impl HistoryItem for Message` (dynmem's `provider-msg` feature) and the exact fail-open
//! sequence from the issue, run over the provider's neutral message type.
//!
//! This is the pure, unwired core: the agent-loop seams (`agent.rs`) are slice 2. Nothing here is
//! added to the live request path.

use jack_dynmem::{fold_history, FoldCache, FoldLimits, FoldOutcome, ThreadKey, DEFAULT_BUDGET};
use jack_provider::{ContentBlock, Message, Role};
use serde_json::json;

fn user_text(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
    }
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
    }
}

fn assistant_tool_use(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: "Bash".into(),
            input: json!({}),
        }],
        is_meta: false,
    }
}

fn user_tool_result(id: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: json!("ok"),
            tool_use_result: None,
            is_error: false,
        }],
        is_meta: false,
    }
}

/// A two-message verbatim tail, so this six-message history actually splits into
/// `older` + `tail`. `FoldLimits::default()` keeps sixteen, which would leave all six
/// items in the tail and correctly return `Unchanged` — the fold never engages.
fn fold_limits() -> FoldLimits {
    FoldLimits {
        tail_count: 2,
        ..FoldLimits::default()
    }
}

/// FOLD, FOLD, and the next turn still resolves its cue — zero fail-open — over real `Message`s.
#[test]
fn fold_twice_on_real_messages_keeps_the_cue() {
    let thread = ThreadKey::main("sess-real");
    let mut cache: FoldCache<Message> = FoldCache::new();

    // One earlier turn supplies `older`. The live turn itself is never split (#333), so its ask
    // and its tool traffic stay in the tail.
    let h1 = vec![
        user_text("an earlier ask"),
        assistant_text("an earlier answer"),
        user_text("wire the fold into the agent loop"),
        assistant_text("on it"),
        assistant_tool_use("t1"),
        user_tool_result("t1"),
        assistant_tool_use("t2"),
        user_tool_result("t2"),
    ];
    let attachment1 = assistant_text("relevant-memories-1"); // synthetic stable-prefix attachment
    let out1 = fold_history(
        &thread,
        &h1,
        DEFAULT_BUDGET + 1,
        fold_limits(),
        |m| m.content.len(),
        Some(attachment1.clone()),
        &mut cache,
    );
    let (prefix, tail) = match out1 {
        FoldOutcome::Folded { prefix, tail } => (prefix, tail),
        other => panic!("first fold should fold, got {other:?}"),
    };
    assert_eq!(prefix, attachment1);

    // The next turn sees [attachment, ...tail] plus its own tool traffic (no text-bearing user).
    let mut h2 = vec![prefix.clone()];
    h2.extend(tail);
    h2.push(assistant_tool_use("t9"));
    h2.push(user_tool_result("t9"));

    let out2 = fold_history(
        &thread,
        &h2,
        DEFAULT_BUDGET + 1,
        fold_limits(),
        |m| m.content.len(),
        Some(assistant_text("relevant-memories-2")),
        &mut cache,
    );
    match out2 {
        FoldOutcome::Folded { prefix, .. } => {
            assert_eq!(
                prefix, attachment1,
                "stable prefix reused verbatim (cache-hot)"
            );
        }
        other => panic!("second fold must not fail open, got {other:?}"),
    }
}

/// A sub-agent sharing the session id is refused: it never folds and never touches the caches.
#[test]
fn sub_agent_thread_is_refused_on_real_messages() {
    let main = ThreadKey::main("sess-real");
    let sub = ThreadKey::sub_agent("sess-real", "agent-1");
    let mut cache: FoldCache<Message> = FoldCache::new();

    // The main thread warms the caches.
    assert!(cache.set_cue(&main, "the main cue"));
    assert!(cache.set_stable_prefix(&main, assistant_text("main-prefix")));

    let h = vec![
        user_text("sub-agent task prompt"),
        assistant_text("working"),
    ];
    let out = fold_history(
        &sub,
        &h,
        DEFAULT_BUDGET + 1,
        FoldLimits::default(),
        |m| m.content.len(),
        Some(assistant_text("sub-prefix")),
        &mut cache,
    );
    assert!(matches!(
        out,
        FoldOutcome::Refused {
            reason: jack_dynmem::FoldRefusal::NonMainThread
        }
    ));
    // The main thread's state is untouched by the refused sub-agent.
    assert_eq!(cache.cue(&main), Some("the main cue"));
    assert_eq!(
        cache.stable_prefix(&main),
        Some(&assistant_text("main-prefix"))
    );
    assert!(cache.cue(&sub).is_none());
    assert!(cache.stable_prefix(&sub).is_none());
}
