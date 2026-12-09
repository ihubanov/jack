//! **P-12 — memory / persistent-instruction files.**
//!
//! The harness's persistent instruction files (Jack's `JACK.md` convention) are injected here
//! **verbatim** — no reformatting, no summarising, no paraphrase. `docs/HARNESS_AGENT_PROMPTS.md`
//! §2.10 is explicit that this section has *no fixed wording*: it is whatever those files contain.
//! The only thing Jack adds is a one-line **source marker** per file so the model can attribute a
//! rule to the file it came from when it cites one back to the user.
//!
//! **Dynamic** — the files are per-workspace, so the section is per-session and must sit below the
//! cache boundary (P-02). It renders **empty** when no file is in scope, so the assembled prompt is
//! byte-identical to before for a session with no memory files.

use super::Facts;

/// Render the memory section: each file's contents verbatim, each introduced by its path.
///
/// Empty (hence skipped by the assembler) when [`Facts::memory_files`] is empty.
#[must_use]
pub fn render(f: &Facts) -> String {
    if f.memory_files.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (index, file) in f.memory_files.iter().enumerate() {
        if index > 0 {
            out.push_str("\n\n");
        }
        // Jack's own marker wording (the register ruling: Jack's text, not a copy of the harness).
        let path = &file.path;
        out.push_str(&format!("Contents of {path}:\n\n"));
        out.push_str(file.contents.trim_end());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{Facts, MemoryFile};

    #[test]
    fn absent_when_no_memory_files() {
        assert_eq!(render(&Facts::default()), "");
    }

    #[test]
    fn injects_file_contents_verbatim_with_a_path_marker() {
        let facts = Facts {
            memory_files: vec![MemoryFile {
                path: "/w/JACK.md".into(),
                contents: "Always run `cargo fmt`.\nNever commit on main.".into(),
            }],
            ..Default::default()
        };
        let got = render(&facts);
        assert!(got.starts_with("Contents of /w/JACK.md:\n\n"));
        // the body is verbatim — an exact substring, not a reflow.
        assert!(
            got.contains("Always run `cargo fmt`.\nNever commit on main."),
            "got: {got}"
        );
    }

    #[test]
    fn every_file_is_present_in_order() {
        let facts = Facts {
            memory_files: vec![
                MemoryFile {
                    path: "/u/JACK.md".into(),
                    contents: "user rule".into(),
                },
                MemoryFile {
                    path: "/w/JACK.md".into(),
                    contents: "project rule".into(),
                },
            ],
            ..Default::default()
        };
        let got = render(&facts);
        let user = got.find("user rule").expect("user rule present");
        let project = got.find("project rule").expect("project rule present");
        assert!(user < project, "files render in precedence order");
    }
}
