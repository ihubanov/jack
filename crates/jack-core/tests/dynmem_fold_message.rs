//! The fold core (#220) on the **real** `jack_provider::Message` — the concrete
//! `impl HistoryItem for Message` (dynmem's `provider-msg` feature) and the exact fail-open
//! sequence from the issue, run over the provider's neutral message type.
//!
//! This is the pure, unwired core: the agent-loop seams (`agent.rs`) are slice 2. Nothing here is
//! added to the live request path.

use jack_dynmem::{
    fold_history, last_user_text, FoldCache, FoldLimits, FoldOutcome, ThreadKey, DEFAULT_BUDGET,
};
use jack_provider::{ContentBlock, Message, Origin, Role};
use serde_json::json;

fn user_text(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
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
        origin: Origin::Operator,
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
        origin: Origin::Operator,
    }
}

/// A two-message verbatim tail, so these eight-message histories actually split into
/// `older` + `tail`. #434: the shipped limits bound the tail by **tokens** (a quarter of the
/// window), and a handful of tiny messages fits that cap whole — nothing to fold, correctly
/// `Unchanged`. These fixtures dial the cap off (`tail_token_cap: 0`) so `tail_count` is the bound
/// and the count-cut path is what is exercised.
fn fold_limits() -> FoldLimits {
    FoldLimits {
        tail_count: 2,
        tail_token_cap: 0,
        ..FoldLimits::default()
    }
}

/// FOLD, FOLD, and the next turn still resolves its cue — zero fail-open — over real `Message`s.
#[test]
fn fold_twice_on_real_messages_keeps_the_cue() {
    let thread = ThreadKey::main("sess-real");
    let mut cache: FoldCache<Message> = FoldCache::new();

    // One earlier turn supplies `older`. The cut lands on the newest round (#333), which moves the
    // message that OPENED the live turn — "wire the fold into the agent loop" — into `older`; #337
    // re-inserts it at the head of the folded tail, and the assertion below pins exactly that. (An
    // earlier version of this comment claimed the ask "stays in the tail": it did not, and that
    // false premise is how the live defect survived a green suite.)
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
        FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail),
        other => panic!("first fold should fold, got {other:?}"),
    };
    assert_eq!(prefix, attachment1);
    // #337 arm A on the real message type: the folded tail carries the live ask, verbatim. #1026:
    // the pin now puts the adapter's "already delivered" FRAME above the ask, as one pair, so the
    // ask is the SECOND row of the tail and the frame is the first. The row looks one place further
    // and then proves the thing that matters on its own: the frame is harness memory, and the cue a
    // later fold resolves is the operator's words, never the frame's.
    let frame = tail.first().expect("a fold returns a non-empty tail");
    let first = tail.get(1).expect("the ask follows its frame in the tail");
    assert_eq!(frame.role, Role::User, "the frame is a user row too");
    assert!(
        frame.is_meta,
        "the tail is led by the harness frame, not by the ask"
    );
    assert_eq!(first.role, Role::User, "the folded tail carries the ask");
    assert!(!first.is_meta, "the ask is not harness memory");
    assert!(
        matches!(
            &first.content[..],
            [ContentBlock::Text { text }] if text.as_str() == "wire the fold into the agent loop"
        ),
        "the pinned ask is the live ask verbatim: {tail:?}"
    );
    assert!(
        !tail.first().is_some_and(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("wire the fold")))
        }),
        "the frame never stands for the ask: it carries the harness wording, not the brief"
    );

    // The next turn sees [attachment, ask, ...tail] plus its own tool traffic. Since #337 the ask
    // is carried, so this second fold resolves a FRESH cue rather than the cache; the cache arm is
    // witnessed by `fold_twice_keeps_the_cue_alive_zero_failopen` in jack-dynmem.
    let mut h2 = vec![prefix.clone()];
    h2.extend(tail);
    h2.push(assistant_tool_use("t9"));
    h2.push(user_tool_result("t9"));

    // #337 — the premise the fix rests on: on the folded request the cue resolves to the LIVE ask,
    // so the per-thread cue cache is never the path that answers the turn. `last_user_text` is the
    // FIRST arm of `resolve_cue`; without the pin it would be empty here (the tail is tool traffic)
    // and the cache — an earlier turn's cue — would answer instead. Fail-capable: remove the
    // fold-seam re-insertion and this is `""`.
    assert_eq!(
        last_user_text(&h2),
        "wire the fold into the agent loop",
        "the folded request still resolves its cue from the live ask, not from the cache"
    );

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

/// #346: a sub-agent sharing the session id **folds** on the real message type, under its own
/// key — the old refusal is gone, and the main thread's cache is untouched by construction.
#[test]
fn sub_agent_thread_folds_under_its_own_key_on_real_messages() {
    let main = ThreadKey::main("sess-real");
    let sub = ThreadKey::sub_agent("sess-real", "agent-1");
    let mut cache: FoldCache<Message> = FoldCache::new();

    // The main thread warms the caches.
    assert!(cache.set_cue(&main, "the main cue"));
    assert!(cache.set_stable_prefix(&main, assistant_text("main-prefix")));

    // A long sub-agent run: past the budget with real `older` to replace.
    let h = vec![
        user_text("sub-agent task prompt"),
        assistant_text("working"),
        assistant_tool_use("s1"),
        user_tool_result("s1"),
        assistant_tool_use("s2"),
        user_tool_result("s2"),
    ];
    let out = fold_history(
        &sub,
        &h,
        DEFAULT_BUDGET + 1,
        fold_limits(),
        |m| m.content.len(),
        Some(assistant_text("sub-prefix")),
        &mut cache,
    );
    let (prefix, tail) = match out {
        FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail),
        other => panic!("a sub-agent thread must fold, got {other:?}"),
    };
    assert_eq!(prefix, assistant_text("sub-prefix"));
    // #337 applies to the child too: its task prompt leads the intact part of the kept tail. #1026:
    // the pin puts the frame above it, so the prompt is the second row — and the cache assertion
    // below proves the frame never became the child's cue.
    assert!(
        tail.first().is_some_and(|m| m.is_meta),
        "the folded tail is led by the harness frame, not the prompt: {tail:?}"
    );
    assert!(
        matches!(
            &tail.get(1).expect("the prompt follows its frame in the tail").content[..],
            [ContentBlock::Text { text }] if text.as_str() == "sub-agent task prompt"
        ),
        "the folded tail must carry the sub-agent's task prompt under its frame: {tail:?}"
    );
    // The sub-agent's caches were written — under its OWN key only.
    assert_eq!(cache.cue(&sub), Some("sub-agent task prompt"));
    assert_eq!(
        cache.stable_prefix(&sub),
        Some(&assistant_text("sub-prefix"))
    );
    assert_eq!(cache.folds(&sub), 1);
    // ... and the main thread's state is untouched by construction (namespaced keys).
    assert_eq!(cache.cue(&main), Some("the main cue"));
    assert_eq!(
        cache.stable_prefix(&main),
        Some(&assistant_text("main-prefix"))
    );
    assert_eq!(cache.folds(&main), 0);
}
