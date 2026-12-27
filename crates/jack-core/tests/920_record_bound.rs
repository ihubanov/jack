//! #920: the record budget covered PASTED images only.
//!
//! `admit_image` — the per-image cap, the count cap and the session budget from #850 — was called
//! only by the operator path. `record_message`, which every loop-produced message takes (a tool
//! result, an MCP sampling answer), checked none of them and charged no counter. Measured: one
//! `record_message` with a 12 MiB image filed 12 MiB against a 4 MiB cap, and 159 such images
//! arrived inside tool results in a fortnight of real sessions.
//!
//! These tests pin the three things the fix owes: the same named marker on this path, a TOOL
//! allowance that the operator's own images cannot be starved by, and a resume that continues both
//! allowances instead of refilling or conflating them.
//!
//! The rows that pin the gap are RED before the fix: both producers file over-cap images, neither
//! allowance stops, and a resume refills the tool half. The rest are the pins that must not go
//! eager — an under-cap image still files, and the operator's own image survives a spent tool
//! allowance — which pass on both trees by design.

use jack_core::session::{
    Session, SessionStore, IMAGE_RECORD_MAX_IMAGE_BYTES, IMAGE_RECORD_TOOL_BUDGET_BYTES,
    IMAGE_RECORD_TOOL_MAX_COUNT,
};
use jack_provider::{ContentBlock, Message, Origin, Role};
use serde_json::json;

/// A scratch home + cwd pair that is unique per test process.
fn scratch(tag: &str) -> SessionStore {
    let base = std::env::temp_dir().join(format!("jack-920-{}-{tag}", std::process::id()));
    let home = base.join("home");
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    SessionStore::new(home, cwd)
}

/// A VALID base64 payload of (about) `size` decoded bytes; four characters carry three, so the
/// writer's own validator wants the rounded-up multiple of four.
fn payload(size: usize) -> String {
    let chars = size.div_ceil(3) * 4;
    "A".repeat(chars)
}

/// The stored shape of an image block, as a provider hands it back inside a tool result.
fn image_item(size: usize) -> serde_json::Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "media_type": "image/png", "data": payload(size) },
    })
}

/// A tool result carrying `images` images of `size` decoded bytes each, as the loop records one.
fn tool_result(images: &[usize]) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "tu_1".to_string(),
            content: serde_json::Value::Array(images.iter().map(|n| image_item(*n)).collect()),
            tool_use_result: None,
            is_error: false,
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// An MCP sampling answer: a top-level image on an ASSISTANT message, which is the other producer
/// `record_message` serves and which used to be filed whole.
fn sampling_answer(size: usize) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Text {
                text: "shot attached".to_string(),
            },
            ContentBlock::Image {
                data: payload(size),
                media_type: "image/png".to_string(),
            },
        ],
        is_meta: false,
        origin: Origin::Legacy,
    }
}

/// The text inside every recorded tool result, concatenated — where an omission note would land.
fn tool_result_text(session: &Session) -> String {
    session
        .history()
        .unwrap()
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .flat_map(|v| match v {
            serde_json::Value::Array(items) => items,
            _ => Vec::new(),
        })
        .filter_map(|item| {
            item.get("text")
                .and_then(|t| t.as_str())
                .map(str::to_string)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every image block recorded INSIDE a tool result — the filed payloads, not the notes.
fn recorded_tool_images(session: &Session) -> usize {
    session
        .history()
        .unwrap()
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .flat_map(|v| match v {
            serde_json::Value::Array(items) => items,
            _ => Vec::new(),
        })
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("image"))
        .count()
}

/// Top-level image blocks recorded on the assistant rows — the sampling-answer payloads.
fn recorded_answer_images(session: &Session) -> usize {
    session
        .history()
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .flat_map(|m| m.content.iter())
        .filter(|b| matches!(b, ContentBlock::Image { .. }))
        .count()
}

/// Top-level image blocks recorded on the operator's own rows, the budget that must survive.
fn recorded_prompt_images(session: &Session) -> usize {
    session
        .history()
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.content.iter())
        .filter(|b| matches!(b, ContentBlock::Image { .. }))
        .count()
}

/// Every text block of the assistant rows, concatenated.
fn answer_text(session: &Session) -> String {
    session
        .history()
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// ITEM 1+2: a tool image past the per-image cap is not filed, the SAME named marker takes its
/// place, and the caller's own message keeps its image — the live request is untouched.
#[test]
fn a_tool_image_above_the_cap_is_filed_as_a_note_not_a_payload() {
    let store = scratch("tool-cap");
    let mut session = store.create("toolcapsession").unwrap();

    let too_big = IMAGE_RECORD_MAX_IMAGE_BYTES + 3;
    let sent = tool_result(&[too_big]);
    session.record_message(&sent).unwrap();

    assert_eq!(
        recorded_tool_images(&session),
        0,
        "an image past the per-image cap must not be written on the tool path either"
    );
    let text = tool_result_text(&session);
    assert!(
        text.contains("image omitted from record"),
        "the omission must be recorded in words, was: {text}"
    );

    // The live request keeps the whole picture: only the RECORD is bounded.
    let ContentBlock::ToolResult { content, .. } = &sent.content[0] else {
        panic!("the caller's own message must still be a tool result");
    };
    assert_eq!(
        content.as_array().map(Vec::len),
        Some(1),
        "record_message must not mutate the caller's message"
    );
    assert!(
        content[0].get("data").is_none() && content[0].get("source").is_some(),
        "the caller keeps the image, not the note: {content}"
    );
}

/// ITEM 1+2, the other producer: an MCP sampling answer above the cap is bounded the same way.
#[test]
fn a_sampling_answer_above_the_cap_is_filed_as_a_note() {
    let store = scratch("sampling-cap");
    let mut session = store.create("samplingsession").unwrap();

    session
        .record_message(&sampling_answer(IMAGE_RECORD_MAX_IMAGE_BYTES + 3))
        .unwrap();

    assert_eq!(
        recorded_answer_images(&session),
        0,
        "a sampling answer is recorded by the same path and must be bounded"
    );
    let text = answer_text(&session);
    assert!(
        text.contains("image omitted from record"),
        "the marker must be in its slot, was: {text}"
    );
    assert!(
        text.contains("shot attached"),
        "the answer's own text must survive, was: {text}"
    );
}

/// Under the cap both producers still file the payload, so the bound is not merely eager.
#[test]
fn an_image_under_the_cap_is_still_filed_on_both_paths() {
    let store = scratch("under-cap");
    let mut session = store.create("undercapsession").unwrap();

    session.record_message(&tool_result(&[1024])).unwrap();
    session.record_message(&sampling_answer(1024)).unwrap();

    assert_eq!(
        recorded_tool_images(&session),
        1,
        "a small tool image is filed"
    );
    assert_eq!(
        recorded_answer_images(&session),
        1,
        "a small answer image is filed"
    );
}

/// ITEM 3: tool images must not eat the operator's budget. The tool allowance is spent to its
/// last byte, and the operator's own paste is still filed afterwards.
#[test]
fn spent_tool_images_do_not_refuse_the_operators_own_image() {
    let store = scratch("separate");
    let mut session = store.create("separatesession").unwrap();

    // Fill the TOOL allowance past its byte budget with ordinary under-cap tool images.
    let each = 3 * 1024 * 1024;
    let per_call = IMAGE_RECORD_TOOL_BUDGET_BYTES / each + 1;
    for _ in 0..per_call {
        session.record_message(&tool_result(&[each])).unwrap();
    }
    let filed_before = recorded_tool_images(&session);
    assert!(
        filed_before < per_call,
        "the tool allowance must actually stop: {filed_before} of {per_call}"
    );

    // The operator's own image, well under every cap, must still be filed.
    session
        .record_prompt_with_images(
            "[Image #1] mine",
            &[ContentBlock::Image {
                data: payload(1024 * 1024),
                media_type: "image/png".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(
        recorded_prompt_images(&session),
        1,
        "a spent tool allowance must not refuse the operator's paste"
    );
}

/// ITEM 3 across a resume: the recount must split the two, so tool images already on the record
/// cannot refill the tool allowance or eat the operator's.
#[test]
fn a_resume_keeps_the_two_allowances_apart() {
    let store = scratch("resume-split");
    let mut session = store.create("resumesplitsession").unwrap();

    let each = 3 * 1024 * 1024;
    let per_call = IMAGE_RECORD_TOOL_BUDGET_BYTES / each + 1;
    for _ in 0..per_call {
        session.record_message(&tool_result(&[each])).unwrap();
    }
    let filed_before = recorded_tool_images(&session);

    drop(session);
    let mut resumed = store.resume("resumesplitsession").unwrap();

    // The tool allowance continues where the file left off, not from zero.
    resumed.record_message(&tool_result(&[each])).unwrap();
    assert_eq!(
        recorded_tool_images(&resumed),
        filed_before,
        "the spend must follow the transcript: a resume must not refill the tool allowance"
    );

    // And the operator still has their own, untouched.
    resumed
        .record_prompt_with_images(
            "[Image #2] still mine",
            &[ContentBlock::Image {
                data: payload(1024 * 1024),
                media_type: "image/png".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(
        recorded_prompt_images(&resumed),
        1,
        "tool images on the record must not consume the operator's allowance after a resume"
    );
}

/// ITEM 3, the count half: the tool count cap stops tiny images on its own, and still leaves the
/// operator's own image room.
#[test]
fn the_tool_count_cap_stops_tiny_images_and_spares_the_operator() {
    let store = scratch("tool-count");
    let mut session = store.create("toolcountsession").unwrap();

    for _ in 0..IMAGE_RECORD_TOOL_MAX_COUNT + 2 {
        session.record_message(&tool_result(&[64])).unwrap();
    }
    assert_eq!(
        recorded_tool_images(&session),
        IMAGE_RECORD_TOOL_MAX_COUNT,
        "the tool count cap must hold at {IMAGE_RECORD_TOOL_MAX_COUNT}"
    );

    session
        .record_prompt_with_images(
            "[Image #1] mine",
            &[ContentBlock::Image {
                data: payload(64),
                media_type: "image/png".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(
        recorded_prompt_images(&session),
        1,
        "a full tool count must not refuse the operator's paste"
    );
}

/// The tool path re-validates rather than trusting the payload (LOW 4's reason on the operator
/// side): a truncated or unsupported image is recorded as a note here too, not filed broken.
#[test]
fn a_malformed_tool_image_is_not_filed() {
    let store = scratch("malformed");
    let mut session = store.create("malformedsession").unwrap();

    // A length not divisible by four is truncated base64; the media type is one we cannot send.
    session
        .record_message(&Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "tu_1".to_string(),
                content: serde_json::Value::Array(vec![
                    json!({ "type": "image", "source": { "type": "base64",
                            "media_type": "image/png", "data": "AAA" } }),
                    json!({ "type": "image", "source": { "type": "base64",
                            "media_type": "image/tiff", "data": payload(300) } }),
                ]),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        })
        .unwrap();

    assert_eq!(recorded_tool_images(&session), 0, "neither is fileable");
    let text = tool_result_text(&session);
    assert!(
        text.contains("image omitted from record"),
        "both must leave a note, was: {text}"
    );
    assert!(
        text.contains("not valid base64") && text.contains("unsupported media type"),
        "the note must name each cause, was: {text}"
    );
}

/// ITEM 4, the double-charge: a sampling answer is an image on an ASSISTANT row, so only the TOOL
/// recount may charge it. The operator recount runs over the same records; without a role guard it
/// counts the answer too, and a resume then spends the operator's budget on pictures they never
/// pasted — here its whole COUNT cap, so their own next paste is refused.
#[test]
fn a_resume_does_not_charge_a_sampling_answer_to_the_operator() {
    let store = scratch("answer-double");
    let mut session = store.create("answerdoublesession").unwrap();

    // Spend the tool allowance to its own count cap with sampling answers, using tiny images so
    // only the COUNT is in play and the operator's byte budget could not explain a refusal.
    for _ in 0..IMAGE_RECORD_TOOL_MAX_COUNT + 8 {
        session.record_message(&sampling_answer(1024)).unwrap();
    }
    assert_eq!(
        recorded_answer_images(&session),
        IMAGE_RECORD_TOOL_MAX_COUNT,
        "the tool count cap must stop the answers"
    );
    assert_eq!(
        recorded_prompt_images(&session),
        0,
        "the operator pasted nothing, so nothing belongs on their rows yet"
    );

    drop(session);
    let mut resumed = store.resume("answerdoublesession").unwrap();

    // Their allowance is untouched by the answers, so their first paste must still be filed.
    resumed
        .record_prompt_with_images(
            "[Image #1] mine",
            &[ContentBlock::Image {
                data: payload(1024),
                media_type: "image/png".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(
        recorded_prompt_images(&resumed),
        1,
        "a sampling answer on the record must not be charged to the operator as well after a resume"
    );
}
