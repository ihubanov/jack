//! #927: the image bytes are filed ONCE — in the content block, never again in the side field.
//!
//! Measured on 14 days of real transcripts: 159 tool results carried an image in `content` and 124
//! carried the SAME image again in the transcript-only side field (`toolUseResult`), 38.3 MB of it.
//! `bound_tool_images` passed `tool_use_result` through untouched, so a REFUSED 12 MiB image was
//! still filed there whole — in the very file the refusal was meant to bound.
//!
//! These rows measure the FILE, not only the block, because the block was already bounded and the
//! defect lived entirely in the second copy.
//!
//! RED before the fix: the refused image stays whole in the side field, and an admitted one appears
//! twice. The resume row is the guard that the single remaining copy is the one a reader reaches.

use jack_core::session::{Session, SessionStore, IMAGE_RECORD_MAX_IMAGE_BYTES};
use jack_provider::{ContentBlock, Message, Origin, Role};
use serde_json::json;

/// A scratch home + cwd pair that is unique per test process.
fn scratch(tag: &str) -> SessionStore {
    let base = std::env::temp_dir().join(format!("jack-927-{}-{tag}", std::process::id()));
    let home = base.join("home");
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    SessionStore::new(home, cwd)
}

/// A VALID base64 payload of (about) `size` decoded bytes; four characters carry three.
fn payload(size: usize) -> String {
    "A".repeat(size.div_ceil(3) * 4)
}

/// The side field as the bridge writes it: the SAME base64, with metadata beside it.
fn side_field(data: &str, size: usize) -> serde_json::Value {
    json!({
        "type": "image",
        "file": {
            "base64": data,
            "type": "image/png",
            "originalSize": size,
            "dimensions": { "originalWidth": 1280, "originalHeight": 720 },
        },
    })
}

/// A tool result carrying one image, in BOTH copies — the shape that doubled the bytes.
fn doubled_result(size: usize) -> Message {
    let data = payload(size);
    let item = json!({
        "type": "image",
        "source": { "type": "base64", "media_type": "image/png", "data": data },
    });
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "tu_1".to_string(),
            content: serde_json::Value::Array(vec![item]),
            tool_use_result: Some(side_field(&data, size)),
            is_error: false,
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// The bytes `record_message` actually put on disk for `id`.
fn file_bytes(store: &SessionStore, id: &str) -> usize {
    std::fs::metadata(store.transcript_path(id))
        .map(|m| m.len() as usize)
        .unwrap_or(0)
}

/// How many times `needle` occurs in the written record.
fn occurrences(store: &SessionStore, id: &str, needle: &str) -> usize {
    let text = std::fs::read_to_string(store.transcript_path(id)).unwrap_or_default();
    text.matches(needle).count()
}

/// The side field recorded for the one tool result on the record.
fn recorded_side(session: &Session) -> Option<serde_json::Value> {
    session
        .history()
        .unwrap()
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_result, ..
            } => tool_use_result.clone(),
            _ => None,
        })
}

/// The image blocks inside the recorded tool result — the one copy that must survive.
fn recorded_images(session: &Session) -> usize {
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

/// RED: a 12 MiB image is past the per-image cap, so the block becomes a note — and the side field
/// must not keep the 16 MiB of base64 the refusal just spared. Measured on the FILE.
#[test]
fn a_refused_over_cap_image_does_not_stay_in_the_record_file() {
    let store = scratch("refused");
    let id = "refusedsession";
    let mut session = store.create(id).unwrap();

    session
        .record_message(&doubled_result(IMAGE_RECORD_MAX_IMAGE_BYTES * 3))
        .unwrap();
    drop(session);

    assert_eq!(
        recorded_images(&store.resume(id).unwrap()),
        0,
        "it is refused"
    );

    // One copy of a 12 MiB image is ~16 MiB of base64. If the side field keeps it too, the file
    // cannot be under 2 MiB.
    let bytes = file_bytes(&store, id);
    assert!(
        bytes < 2 * 1024 * 1024,
        "a refused image must leave the file, was {bytes} bytes"
    );
}

/// RED: an admitted image is in the file ONCE — inside the content block — while the side field
/// keeps its metadata and drops the payload.
#[test]
fn an_admitted_image_is_in_the_file_once_and_its_side_keeps_metadata() {
    let store = scratch("admitted");
    let id = "admittedsession";
    let mut session = store.create(id).unwrap();

    let size = 512 * 1024;
    session.record_message(&doubled_result(size)).unwrap();
    drop(session);

    let needle = payload(size);
    assert_eq!(
        occurrences(&store, id, &needle),
        1,
        "the payload must appear once, not once per copy"
    );

    let side = recorded_side(&store.resume(id).unwrap()).expect("the side field must survive");
    let file = side.get("file").expect("with its file object");
    assert!(
        file.get("base64").is_none(),
        "the side copy must not carry the bytes: {file}"
    );
    assert_eq!(
        file.get("type").and_then(|t| t.as_str()),
        Some("image/png"),
        "the media type is kept as metadata"
    );
    assert_eq!(
        file.pointer("/dimensions/originalWidth")
            .and_then(serde_json::Value::as_u64),
        Some(1280),
        "the dimensions are kept as metadata"
    );
    assert!(
        file.get("bytes")
            .and_then(serde_json::Value::as_u64)
            .is_some(),
        "the decoded size is kept as metadata: {file}"
    );
}

/// The guard on the single remaining copy: a resume still shows the image, so dropping the side
/// base64 did not drop the picture.
#[test]
fn a_resume_still_shows_an_admitted_tool_image() {
    let store = scratch("resume");
    let id = "resumesession";
    let mut session = store.create(id).unwrap();
    session.record_message(&doubled_result(64 * 1024)).unwrap();
    drop(session);

    let resumed = store.resume(id).unwrap();
    let history = resumed.history().unwrap();
    let has_payload = history.iter().flat_map(|m| m.content.iter()).any(|b| {
        matches!(b, ContentBlock::ToolResult { content, .. }
            if content.to_string().contains("base64"))
    });
    assert!(has_payload, "the resumed record must still carry the image");
    assert_eq!(recorded_images(&resumed), 1, "exactly one copy of it");
}

/// The SECOND copy site: a result with no side field had its whole wire content array copied into
/// `toolUseResult`, so the bytes were filed twice there as well.
#[test]
fn a_content_only_image_is_not_copied_into_the_side_field() {
    let store = scratch("content-only");
    let id = "contentonlysession";
    let mut session = store.create(id).unwrap();

    let size = 256 * 1024;
    let data = payload(size);
    let mut sent = doubled_result(size);
    if let ContentBlock::ToolResult {
        tool_use_result, ..
    } = &mut sent.content[0]
    {
        *tool_use_result = None;
    }
    session.record_message(&sent).unwrap();
    drop(session);

    assert_eq!(
        occurrences(&store, id, &data),
        1,
        "no side field means the content block is the only copy"
    );
    let side = recorded_side(&store.resume(id).unwrap()).expect("a side field is still written");
    assert_eq!(
        side.get("type").and_then(|t| t.as_str()),
        Some("image"),
        "it records the result was an image: {side}"
    );
    assert!(
        side.get("content").is_none(),
        "the content array must not be copied wholesale: {side}"
    );
}
