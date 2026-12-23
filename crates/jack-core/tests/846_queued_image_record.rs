//! #846: an image attached at the composer must reach the RECORD, the queue and the fold.
//!
//! The operator's report was `[Image #N]` in the transcript with the model answering "I can't
//! read the image". Measured over their real transcript: 48 of 53 dropped image rows arrived at
//! an IDLE composer, 5 mid-turn. So the primary drop is the RECORD writer — `record_prompt` took
//! `&str` and built one `Text` block, which `message_to_wire` then collapsed to a bare string.

use jack_core::session::SessionStore;
use jack_provider::{ContentBlock, Role};

/// A scratch home + cwd pair that is unique per test process.
fn scratch(tag: &str) -> (SessionStore, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("jack-846-{}-{tag}", std::process::id()));
    let home = base.join("home");
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    (SessionStore::new(home, cwd.clone()), cwd)
}

/// The image block the fix must write.
fn block() -> ContentBlock {
    ContentBlock::Image {
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
            .to_string(),
        media_type: "image/png".to_string(),
    }
}

/// RED before the fix: an attached image never reached the transcript, so a `--resume` (and the
/// replay the row is read back from) saw a bare `[Image #1]` string with no picture behind it.
#[test]
fn an_attached_image_is_recorded_as_an_image_block() {
    let (store, _cwd) = scratch("attach");
    let mut session = store.create("s1").unwrap();

    session
        .record_prompt_with_images("[Image #1] what is this?", &[block()])
        .unwrap();

    let history = session.history().unwrap();
    let user = history
        .iter()
        .find(|m| m.role == Role::User)
        .expect("the prompt must be on the record at all");
    assert!(
        user.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. })),
        "the record must carry a real image block, was: {:?}",
        user.content
    );
    // The operator's own words survive beside it, so the turn still reads as they wrote it.
    assert!(
        user.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("[Image #1]"))),
        "the label text must stay beside the block"
    );
    // A lone Text block is collapsed to a bare string by `message_to_wire`; the image must keep
    // the block-array form, which is what makes it survive the round trip.
    let raw = std::fs::read_to_string(session.path()).unwrap();
    assert!(
        raw.contains("\"type\":\"image\""),
        "the stored row must use the block-array shape, was: {raw}"
    );
}

/// The bare-string shape for a prompt with NO images must not regress (spec §4.1).
#[test]
fn a_prompt_without_images_still_stores_a_bare_string() {
    let (store, _cwd) = scratch("plain");
    let mut session = store.create("s2").unwrap();

    session.record_prompt("just words").unwrap();

    let raw = std::fs::read_to_string(session.path()).unwrap();
    assert!(
        raw.contains("\"content\":\"just words\""),
        "a plain prompt keeps the bare-string shape, was: {raw}"
    );
    assert!(!raw.contains("\"type\":\"image\""));
}

/// The SECOND path (5 of the 53 drops): a paste made mid-turn rides a `QueuedPrompt`, so the
/// images must survive enqueue -> peek -> take and leave with the prompt rather than being lost.
#[test]
fn a_queued_prompt_carries_its_images_through_the_queue() {
    use jack_core::{PromptQueue, QueuedImage, QueuedPrompt};

    let queue = PromptQueue::new();
    queue.enqueue(
        QueuedPrompt::new("[Image #1] look").with_images(vec![QueuedImage {
            label: "[Image #1]".to_string(),
            data: "abc".to_string(),
            media_type: "image/png".to_string(),
            bytes: 3,
        }]),
    );

    let peeked = queue.peek_undelivered();
    assert_eq!(peeked.len(), 1);
    assert_eq!(
        peeked[0].images.len(),
        1,
        "the queued prompt must still hold its image"
    );

    let taken = queue
        .take_oldest_undelivered()
        .expect("it is there to take");
    assert_eq!(taken.images.len(), 1, "and must not lose it on the way out");
    assert_eq!(taken.images[0].media_type, "image/png");
}
