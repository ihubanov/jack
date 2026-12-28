//! Point 5 of #1020: the budget must be large enough for a tree of this size, or a picture of it is
//! refused on time alone and the whole feature does nothing here.
//!
//! The row is a CEILING, not a stopwatch: on the build host this tree's picture took 65 to 70 ms
//! under a 200 ms budget, and 130 to 170 ms — past the OLD 50 ms budget — before it. An absolute
//! assertion would be flaky on a loaded host, so what is asserted is the outcome a too-small budget
//! cannot give: a picture that is ANSWERED, and a second one that is still answered.
use std::path::Path;

#[test]
fn a_picture_of_this_repository_is_answered() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let scanner = jack_tools::workspace_scan::Scanner::default();
    // Twice: the second picture is the one the memory of an "over" would have refused.
    for attempt in ["before", "after"] {
        let guard = match scanner.begin(&root) {
            Some(guard) => guard,
            None => panic!("{attempt}: the root was found too large to walk"),
        };
        let verdict = scanner.finish(guard);
        assert_eq!(
            verdict,
            jack_tools::workspace_scan::Verdict::Unchanged,
            "{attempt}: nothing was touched, so a fresh picture of an idle tree is unchanged"
        );
    }
}
