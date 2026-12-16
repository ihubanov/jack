//! **#168 — where this session's own transcript is.**
//!
//! "Read your own history" is a common, trust-critical request, and it used to be answered by
//! searching: a `~/.jack/ledger/*.jsonl` grep (those are **token accounting**, not transcripts, so
//! a project-name grep always reads 0 hits), then a detour into a sibling tool's private store
//! under the home directory, and only then a broad `find`. Two minutes of flailing for a path the
//! session already knows.
//!
//! This section states the session id and the transcript path outright, so the first tool call
//! opens the right file. It also names the two wrong answers explicitly — a boundary a model can
//! only respect if it has been told it — because "the JSONL files under the config home" is a
//! natural and wrong guess.
//!
//! **Dynamic** — the path is per-session — and placed immediately after `# Environment`, whose
//! subject it extends: the environment says where the work happens, this says where the record of
//! it is.
//!
//! Empty `transcript_path` → the section is absent (an unpinned dump or a unit `Facts`).

use super::Facts;

/// The sibling tool's store directory, as it appears under a home directory.
///
/// Built from the loader's own constant rather than respelled: the directory name is a captured
/// identifier that the publish-voice gate refuses, so naming it once here keeps the rest of this
/// module, and the tests below, free of the literal.
#[must_use]
pub fn sibling_store_dir() -> String {
    format!("`~/{}/`", jack_skills::COMPAT_SKILL_DIR)
}

/// Render the self-location section, or empty when this session has no resolved transcript.
#[must_use]
pub fn render(f: &Facts) -> String {
    let path = f.transcript_path.trim();
    if path.is_empty() {
        return String::new();
    }
    let session = f.session_id.trim();
    let session = if session.is_empty() {
        "(not recorded)".to_string()
    } else {
        format!("`{session}`")
    };
    // The metrics directory and the sibling tool's store: the two things a self-history search
    // reaches for first and must not settle on. The ledger path is the session's own resolved one,
    // so the section points at the directory actually written.
    let ledger = f.ledger_dir.trim();
    let ledger = if ledger.is_empty() {
        "the config home's `ledger/` directory".to_string()
    } else {
        format!("`{ledger}`")
    };
    let sibling = sibling_store_dir();
    format!(
        "# Your Own Transcript\n\n\
         This session's id is {session}. Its transcript — the full record of this conversation — \
         is:\n`{path}`\n\n\
         Read that file directly when asked about your own history; it is resolved from the \
         session id and cwd, so there is nothing to search for.\n\n\
         Two neighbours are NOT this transcript:\n\
         - {ledger} holds token-accounting metrics (token counts, turn numbers, timestamps), not \
         conversation. A grep for a project name there always reads 0.\n\
         - {sibling} belongs to another agent application — its private store, not this one's. It \
         can hold a stale session and is never yours."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn absent_without_a_transcript_path() {
        assert_eq!(render(&Facts::default()), "");
        let blank = Facts {
            session_id: "s1".into(),
            transcript_path: "  ".into(),
            ..Default::default()
        };
        assert_eq!(render(&blank), "");
    }

    #[test]
    fn names_the_transcript_and_both_wrong_answers() {
        let facts = Facts {
            session_id: "1a2b".into(),
            transcript_path: "/home/u/.jack/projects/-w/1a2b.jsonl".into(),
            ledger_dir: "/home/u/.jack/ledger".into(),
            ..Default::default()
        };
        let got = render(&facts);
        assert!(got.starts_with("# Your Own Transcript\n"), "got: {got}");
        assert!(got.contains("This session's id is `1a2b`."), "got: {got}");
        assert!(
            got.contains("`/home/u/.jack/projects/-w/1a2b.jsonl`"),
            "the transcript path is stated outright: {got}"
        );
        assert!(
            got.contains("`/home/u/.jack/ledger` holds token-accounting metrics"),
            "the metrics boundary is named: {got}"
        );
        assert!(
            got.contains(&format!(
                "{} belongs to another agent application",
                sibling_store_dir()
            )),
            "the sibling store boundary is named: {got}"
        );
    }

    /// A session id that was never recorded is said so, never left blank: an empty backtick pair
    /// reads as a path bug.
    #[test]
    fn an_unrecorded_session_id_is_named_as_such() {
        let facts = Facts {
            transcript_path: "/home/u/.jack/projects/-w/x.jsonl".into(),
            ..Default::default()
        };
        assert!(render(&facts).contains("This session's id is (not recorded)."));
    }
}
