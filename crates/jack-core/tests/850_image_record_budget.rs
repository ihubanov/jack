//! #850: the session RECORD is bounded, re-validated and keeps its provenance.
//!
//! Follow-up to #846, which made the image reach the record at all. That turned an unbounded
//! problem into a live one: nothing capped the writer, so a session grew a jsonl that `--resume`
//! re-reads and re-sends, one image costing up to ~13.3 MB of base64. The fix caps the RECORD and
//! leaves the LIVE request alone — the picture is still sent, only the filed copy is bounded, and
//! the omission is written beside the label so the transcript says so.

use jack_core::session::{SessionStore, IMAGE_RECORD_MAX_COUNT, IMAGE_RECORD_MAX_IMAGE_BYTES};
use jack_provider::{ContentBlock, Role};

/// A scratch home + cwd pair that is unique per test process.
fn scratch(tag: &str) -> SessionStore {
    let base = std::env::temp_dir().join(format!("jack-850-{}-{tag}", std::process::id()));
    let home = base.join("home");
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    SessionStore::new(home, cwd)
}

/// A VALID base64 payload whose decoded size is (about) `size` bytes. Four characters carry three
/// bytes, so the length is rounded up to a multiple of four; the writer's own validator checks
/// exactly that shape.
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

/// Every text block of the recorded user row, concatenated — where an omission note would land.
fn recorded_text(session: &jack_core::session::Session) -> String {
    session
        .history()
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn recorded_image_count(session: &jack_core::session::Session) -> usize {
    session
        .history()
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.content.iter())
        .filter(|b| matches!(b, ContentBlock::Image { .. }))
        .count()
}

/// MEDIUM: over the per-image record cap the payload is NOT filed, the note names the size, and the
/// operator's own label text survives — so the transcript still reads as what they sent.
#[test]
fn an_over_cap_image_is_filed_as_a_note_not_a_payload() {
    let store = scratch("cap");
    let mut session = store.create("capsession").unwrap();

    let too_big = IMAGE_RECORD_MAX_IMAGE_BYTES + 1;
    session
        .record_prompt_with_images("[Image #1] what is this?", &[image(too_big)])
        .unwrap();

    assert_eq!(
        recorded_image_count(&session),
        0,
        "an image past the per-image cap must not be written"
    );
    let text = recorded_text(&session);
    assert!(
        text.contains("[Image #1]"),
        "the operator's label must stay, was: {text}"
    );
    assert!(
        text.contains("image omitted from record"),
        "the omission must be recorded in words, was: {text}"
    );
    // The note carries the size, so a reader knows what was too large.
    assert!(
        text.contains("MiB") || text.contains("KiB") || text.contains(" B"),
        "the note must name the size, was: {text}"
    );
}

/// MEDIUM: the failed-downscale case. `clipboard::prepare` attaches an over-budget image at FULL
/// size when nothing can shrink it (no ffmpeg/ImageMagick), and refuses outright past the 10 MB
/// hard cap — so the record must never be handed a 10 MB original to file.
#[test]
fn an_image_that_could_not_be_downscaled_is_not_filed_at_full_size() {
    let store = scratch("nodescale");
    let mut session = store.create("nodescalesession").unwrap();

    // The worst live case: at the hard cap, unshrunk, so the request carries it whole.
    let huge = 10_000_000;
    session
        .record_prompt_with_images("[Image #1] unshrunk", &[image(huge)])
        .unwrap();

    assert_eq!(recorded_image_count(&session), 0);
    // The note names the size, so the transcript says how big the thing it did not keep was.
    assert!(recorded_text(&session).contains("image omitted from record"));

    // A slightly-smaller failed downscale still exceeds the RECORD cap, and is still refused, so
    // the boundary is the record cap rather than the clipboard's.
    let store = scratch("nodescale2");
    let mut session = store.create("nodescalesession2").unwrap();
    session
        .record_prompt_with_images("[Image #1] unshrunk", &[image(5_000_000)])
        .unwrap();
    assert_eq!(recorded_image_count(&session), 0);
}

/// An image just UNDER the per-image cap is still filed: the cap must not be so eager that it
/// throws away the ordinary case.
#[test]
fn an_image_under_the_cap_is_still_filed() {
    let store = scratch("undercap");
    let mut session = store.create("undercapsession").unwrap();

    session
        .record_prompt_with_images("[Image #1] small", &[image(64 * 1024)])
        .unwrap();

    assert_eq!(recorded_image_count(&session), 1);
    assert!(!recorded_text(&session).contains("omitted"));
}

/// MEDIUM: the per-session BUDGET. Once it is spent, later images are noted, not filed, and the
/// note still names each one's size.
#[test]
fn the_session_budget_stops_filing_and_says_so() {
    let store = scratch("budget");
    let mut session = store.create("budgetsession").unwrap();

    // Just under the per-image cap, so every one of these would be filed on its own merit: only
    // the session budget can refuse them. Nine of them is ~35 MiB against a 32 MiB budget.
    let each = 3_900_000;
    for i in 0..9 {
        session
            .record_prompt_with_images(&format!("[Image #{i}] shot {i}"), &[image(each)])
            .unwrap();
    }

    let filed = recorded_image_count(&session);
    assert!(
        filed > 0 && filed < 9,
        "the budget must file the early ones and stop later: filed {filed} of 9"
    );
    let text = recorded_text(&session);
    assert!(
        text.contains("image omitted from record"),
        "the refused images must be noted, was: {text}"
    );
    // The labels of the refused ones are still there, so nothing the operator wrote is lost.
    assert!(text.contains("[Image #8]"));
}

/// The COUNT cap, beside the byte budget, so a flood of tiny images cannot walk in.
#[test]
fn the_session_count_cap_stops_filing_tiny_images() {
    let store = scratch("count");
    let mut session = store.create("countsession").unwrap();

    let many: Vec<ContentBlock> = (0..=IMAGE_RECORD_MAX_COUNT).map(|_| image(4096)).collect();
    session
        .record_prompt_with_images("[Image #0] flood", &many)
        .unwrap();

    assert_eq!(
        recorded_image_count(&session),
        IMAGE_RECORD_MAX_COUNT,
        "exactly the cap is filed, the overflow is not"
    );
    assert!(recorded_text(&session).contains("image omitted from record"));
}

/// LOW 4: the payload and the media type are re-validated at the write, not trusted.
#[test]
fn a_payload_that_is_not_base64_is_not_filed() {
    let store = scratch("badb64");
    let mut session = store.create("badb64session").unwrap();

    let bad = ContentBlock::Image {
        // A space and a `!` are outside the base64 alphabet, and the length is not a multiple of
        // four: the shape a truncation or a stray decode would leave.
        data: "iVBORw0KGgo!! AAA".to_string(),
        media_type: "image/png".to_string(),
    };
    session
        .record_prompt_with_images("[Image #1] broken", &[bad])
        .unwrap();

    assert_eq!(recorded_image_count(&session), 0);
    let text = recorded_text(&session);
    assert!(text.contains("not valid base64"), "was: {text}");
    // The label still reaches the model, so the turn is not silent about the attachment.
    assert!(text.contains("[Image #1]"));
}

/// LOW 4: an unsupported media type is refused at the write.
#[test]
fn an_unsupported_media_type_is_not_filed() {
    let store = scratch("badtype");
    let mut session = store.create("badtypesession").unwrap();

    let odd = ContentBlock::Image {
        data: payload(1024),
        media_type: "image/tiff".to_string(),
    };
    session
        .record_prompt_with_images("[Image #1] odd", &[odd])
        .unwrap();

    assert_eq!(recorded_image_count(&session), 0);
    assert!(recorded_text(&session).contains("unsupported media type"));
}

/// An empty payload is not an image, whatever the media type claims.
#[test]
fn an_empty_payload_is_not_filed() {
    let store = scratch("empty");
    let mut session = store.create("emptysession").unwrap();

    let empty = ContentBlock::Image {
        data: String::new(),
        media_type: "image/png".to_string(),
    };
    session
        .record_prompt_with_images("[Image #1] nothing", &[empty])
        .unwrap();

    assert_eq!(recorded_image_count(&session), 0);
    assert!(recorded_text(&session).contains("empty payload"));
}

/// LOW 5: a meta prompt (team-inbox drain, due schedule) must be RECORDED as meta, or a `--resume`
/// replays it as the operator's own words.
#[test]
fn a_meta_prompt_keeps_its_provenance_on_the_record() {
    let store = scratch("meta");
    let mut session = store.create("metasession").unwrap();

    session
        .record_prompt_with_images_meta("[Image #1] from the inbox", &[image(1024)], true)
        .unwrap();

    let history = session.history().unwrap();
    let user = history
        .iter()
        .find(|m| m.role == Role::User)
        .expect("the prompt is on the record");
    assert!(user.is_meta, "the meta flag must survive the write");
    // And an ordinary prompt is still not meta.
    session.record_prompt("my own words").unwrap();
    let history = session.history().unwrap();
    let last = history
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
        .expect("the second prompt is recorded");
    assert!(!last.is_meta, "an operator prompt stays the operator's");
}

/// Two images in ONE prompt: the counters are per session, so the second must be judged on the
/// state the first left — never both admitted on the same starting figure.
#[test]
fn two_images_in_one_prompt_both_count() {
    let store = scratch("pair");
    let mut session = store.create("pairsession").unwrap();

    let each = 3_900_000;
    // Kick the session most of the way to the budget, then send a burst: if the counter were only
    // applied once per call, all of the burst would be filed.
    for i in 0..8 {
        session
            .record_prompt_with_images(&format!("[Image #{i}] fill"), &[image(each)])
            .unwrap();
    }
    session
        .record_prompt_with_images("burst", &[image(each), image(each), image(each)])
        .unwrap();

    let filed = recorded_image_count(&session);
    assert!(
        filed < 11,
        "the burst must be judged on the running total, filed {filed} of 11"
    );
}
