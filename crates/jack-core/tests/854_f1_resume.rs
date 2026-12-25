//! #850 (854.md F1): the image budget belongs to the TRANSCRIPT, not to a handle.
//!
//! The bug: `Session::open` zeroed both counters, so every `--resume` (and every `--fork-session`,
//! which opens a byte copy of the parent the same way) handed out a whole fresh 32 MiB on top of a
//! file that had already spent it. The cap then bounded only the file's growth RATE. Measured by
//! security at 35,100,000 decoded bytes against a 33,554,432 budget after one resume.
//!
//! The fix seeds both counters from the records being opened. These tests pin that: the settled
//! total must survive a resume and a fork, and must still leave room for an ordinary image.

use jack_core::session::{
    Session, SessionStore, IMAGE_RECORD_BUDGET_BYTES, IMAGE_RECORD_MAX_IMAGE_BYTES,
};
use jack_provider::ContentBlock;

/// A scratch home + cwd pair that is unique per test.
fn scratch(tag: &str) -> SessionStore {
    let base = std::env::temp_dir().join(format!("jack-854-{}-{tag}", std::process::id()));
    let home = base.join("home");
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    SessionStore::new(home, cwd)
}

/// A VALID base64 payload that decodes to `size` bytes.
fn payload(size: usize) -> String {
    let chars = size.div_ceil(3) * 4;
    "A".repeat(chars)
}

fn image(size: usize) -> ContentBlock {
    ContentBlock::Image {
        data: payload(size),
        media_type: "image/png".to_string(),
    }
}

fn decoded_len(data: &str) -> usize {
    data.len() / 4 * 3
}

/// Decoded bytes of every image still on the record.
fn on_record(session: &Session) -> usize {
    session
        .history()
        .unwrap()
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Image { data, .. } => Some(decoded_len(data)),
            _ => None,
        })
        .sum()
}

/// Each of these is under the per-image cap on its own, so only the session BUDGET can refuse them.
const EACH: usize = 3_900_000;

/// Fill a session until the budget refuses, then stop. Nine of these is ~35 MiB against 32 MiB.
fn fill(session: &mut Session) {
    for i in 0..9 {
        session
            .record_prompt_with_images(&format!("[Image #{i}] shot {i}"), &[image(EACH)])
            .unwrap();
    }
}

/// MEDIUM (F1): a resume must CONTINUE the budget, not refill it.
#[test]
fn a_resume_does_not_refill_the_image_budget() {
    let store = scratch("resume");
    let mut session = store.create("resumesession").unwrap();
    fill(&mut session);

    // The fill alone already held: nothing here is over the budget.
    let after_fill = on_record(&session);
    assert!(
        after_fill <= IMAGE_RECORD_BUDGET_BYTES,
        "the fill itself must respect the budget, was {after_fill} against {IMAGE_RECORD_BUDGET_BYTES}"
    );
    assert!(after_fill > 0, "the fill must actually file something");

    // Drop the handle and resume the same transcript, exactly as `--resume` does.
    drop(session);
    let mut resumed = store.resume("resumesession").unwrap();

    // The resumed handle starts where the file left off, not at zero.
    assert_eq!(
        on_record(&resumed),
        after_fill,
        "resume must not change what is on the record"
    );

    // One more image past the spent budget is refused, and says so.
    resumed
        .record_prompt_with_images("[Image #9] after resume", &[image(EACH)])
        .unwrap();

    let total = on_record(&resumed);
    assert!(
        total <= IMAGE_RECORD_BUDGET_BYTES,
        "the budget must follow the transcript across a resume: {total} against {IMAGE_RECORD_BUDGET_BYTES}"
    );

    let text: String = resumed
        .history()
        .unwrap()
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("image omitted from record"),
        "the refusal must be recorded in words, was: {text}"
    );
    // The operator's own label survives, so the transcript still reads as what they sent.
    assert!(text.contains("[Image #9]"));
}

/// MEDIUM (F1), the other entry point: `--fork-session` opens a byte copy of the parent, so it
/// refilled the budget identically.
#[test]
fn a_fork_does_not_refill_the_image_budget() {
    let store = scratch("fork");
    let mut session = store.create("forksession").unwrap();
    fill(&mut session);
    let after_fill = on_record(&session);

    let mut forked = store.fork("forksession", "forksession2").unwrap();
    assert_eq!(
        on_record(&forked),
        after_fill,
        "a fork copies the parent's records, so it copies its spend"
    );

    forked
        .record_prompt_with_images("[Image #9] after fork", &[image(EACH)])
        .unwrap();
    let total = on_record(&forked);
    assert!(
        total <= IMAGE_RECORD_BUDGET_BYTES,
        "the budget must follow the records across a fork: {total} against {IMAGE_RECORD_BUDGET_BYTES}"
    );
}

/// The fix must not be too eager: a resumed session with room left still files an ordinary image,
/// and the recount tracks only IMAGE blocks (a text-only prompt spends nothing).
#[test]
fn a_resumed_session_still_files_while_it_has_room() {
    let store = scratch("room");
    let mut session = store.create("roomsession").unwrap();
    fill(&mut session);
    drop(session);

    let mut resumed = store.resume("roomsession").unwrap();
    let before = on_record(&resumed);

    // A text-only prompt spends nothing.
    resumed
        .record_prompt_with_images("[no image]", &[])
        .unwrap();
    assert_eq!(on_record(&resumed), before);

    // A small image under the remaining room is still filed, not refused.
    let small = 64 * 1024;
    assert!(IMAGE_RECORD_MAX_IMAGE_BYTES > small);
    resumed
        .record_prompt_with_images("[Image #1] small", &[image(small)])
        .unwrap();
    // `payload` rounds up to a whole base64 group, so the DECODED size is what lands on the
    // record and what the counter charges — not the nominal `small`.
    let spent = decoded_len(&payload(small));
    assert_eq!(
        on_record(&resumed),
        before + spent,
        "an image that fits the room left must still be filed"
    );
}
