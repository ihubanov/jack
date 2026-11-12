//! The `Glob` tool (issue #39).
//!
//! Schema and semantics are the **observed** ones (`conformance/fixtures/tools/tools.json`;
//! `docs/spec/tools/tool-set.md` §2): match files by a glob pattern under `path` (default: the
//! call's cwd), return the matching paths **sorted by modification time**. The structured
//! `data` mirrors the observed `toolUseResult`
//! (`{filenames, durationMs, numFiles, truncated}`, jack-spec #46).
//!
//! ## Not yet pinned (see `docs/spec/tools/read-glob.md`)
//!
//! The exact tie-break for equal mtimes and the no-match rendering await the behavior spec;
//! `durationMs` is wall-clock and non-deterministic (tests must not assert it).

use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json` (#304).
const DESCRIPTION: &str = include_str!("descriptions/Glob.txt");

/// The most matches returned in one call (#544).
///
/// A glob over a large tree can match tens of thousands of paths, and every one of them used to be
/// joined into the result with `truncated: false` beside it. 1,000 is generous for a real lookup
/// while keeping one call from dominating the context; anything withheld is counted in the text.
const MAX_RESULTS: usize = 1000;

/// Render a glob result: cap the entries and mark the cut (#544).
///
/// Returns the entries actually shown and the content for the model. The caller derives
/// `truncated` from the shown count, so the structured field and the text cannot disagree.
fn render(filenames: Vec<String>, max: usize) -> (Vec<String>, String) {
    let total = filenames.len();
    let shown: Vec<String> = filenames.into_iter().take(max).collect();
    // §2.2: no match is the literal string `No files found`.
    if shown.is_empty() {
        return (shown, "No files found".to_string());
    }
    let mut content = shown.join("\n");
    if shown.len() < total {
        content.push_str(&format!(
            "\n\n[Glob truncated: showing {} of {total} matches; {} more omitted. Narrow the \
             pattern to see the rest.]",
            shown.len(),
            total - shown.len()
        ));
    }
    (shown, content)
}

/// The `Glob` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct Glob;

impl Glob {
    /// A new `Glob` tool (stateless).
    #[must_use]
    pub fn new() -> Self {
        Glob
    }
}

#[async_trait]
impl Tool for Glob {
    fn name(&self) -> &str {
        "Glob"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["pattern"],
            "properties": {
                "pattern": { "type": "string", "description": "The glob pattern to match files against" },
                "path": { "type": "string",
                          "description": "The directory to search in. If not specified, the current working directory will be used. IMPORTANT: Omit this field to use the default directory. DO NOT enter \"undefined\" or \"null\" - simply omit it for the default behavior. Must be a valid directory path if provided." }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(pattern) = input.get("pattern").and_then(Value::as_str) else {
            return Outcome::error("Glob: missing required `pattern`");
        };
        let base = input
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.cwd.clone());
        // The SCOPE gate (spec cli-surface §3, `--add-dir`): a glob outside the workspace root
        // and every `--add-dir` root is refused in the tool, so a permission bypass cannot widen
        // it. A non-existent base still yields the normal no-match result.
        if base.exists() && !ctx.permits_read(&base) {
            return Outcome::error(format!(
                "Glob: {} is outside the session's workspace. \
                 Restart with --add-dir on the directory to allow searching it.",
                base.display()
            ));
        }

        let started = Instant::now();
        let full = base.join(pattern);
        let mut matched: Vec<(PathBuf, SystemTime)> = Vec::new();
        for entry in glob::glob(&full.to_string_lossy())
            .into_iter()
            .flatten()
            .flatten()
        {
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            matched.push((entry, modified));
        }
        // Sorted by modification time, newest first (the observed capture listed the
        // later-written file first).
        matched.sort_by_key(|entry| std::cmp::Reverse(entry.1));

        let filenames: Vec<String> = matched
            .iter()
            .map(|(path, _)| {
                path.strip_prefix(&base)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        // #544: `truncated` used to be hardcoded `false` while nothing ever truncated — the field
        // asserted a completeness the tool never checked. It now reports a real cut: the result is
        // capped, the model is told how many matched, and `truncated` is true when entries were
        // withheld. An honest cap is better than a false "complete".
        let total = filenames.len();
        let (shown, content) = render(filenames, MAX_RESULTS);
        let truncated = shown.len() < total;
        let num_files = shown.len();
        // #544: the structured shape stays exactly what the reference emits (§2.1/2.2:
        // `filenames`, `durationMs`, `numFiles`, `truncated`). The true total is carried in the
        // content marker instead — a golden fixture compares this object exactly, and inventing a
        // key the reference never sends would falsify it (conformance: invoke-glob-nomatch).
        // #544: a byte bound on top of the entry cap — a deep tree can exceed the threshold even
        // inside `MAX_RESULTS` long paths — so every tool result has one place it spills.
        let content = crate::spill::bound("Glob", &ctx.call_id, content);

        Outcome::Ok {
            content,
            data: Some(json!({
                "filenames": shown,
                "durationMs": started.elapsed().as_millis() as u64,
                "numFiles": num_files,
                "truncated": truncated
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(cwd: &std::path::Path) -> ToolContext {
        ToolContext {
            workspace_root: cwd.to_path_buf(),
            cwd: cwd.to_path_buf(),
            call_id: "glob-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
        }
    }

    #[tokio::test]
    async fn matches_and_sorts_newest_first() {
        let dir = std::env::temp_dir().join(format!("jack-glob-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Write f first, then g, so g is newer.
        std::fs::write(dir.join("f.txt"), "f").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("g.txt"), "g").unwrap();

        let out = Glob
            .call(
                json!({ "pattern": "*.txt", "path": dir.to_str().unwrap() }),
                &ctx(&dir),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "g.txt\nf.txt");
                assert_eq!(data.unwrap()["numFiles"], 2);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn no_match_is_an_empty_result() {
        let dir = std::env::temp_dir().join(format!("jack-glob-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = Glob
            .call(
                json!({ "pattern": "*.nomatch", "path": dir.to_str().unwrap() }),
                &ctx(&dir),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "No files found");
                assert_eq!(data.unwrap()["numFiles"], 0);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_capped_glob_marks_the_cut_and_names_the_true_total() {
        let names: Vec<String> = (0..5).map(|i| format!("f{i}.txt")).collect();
        let (shown, content) = render(names, 2);
        assert_eq!(shown, vec!["f0.txt", "f1.txt"]);
        assert!(
            content.contains("showing 2 of 5 matches; 3 more omitted"),
            "a capped result never reads as complete: {content}"
        );
    }

    #[test]
    fn an_uncapped_glob_carries_no_marker() {
        let (shown, content) = render(vec!["a.txt".to_string()], MAX_RESULTS);
        assert_eq!(shown.len(), 1);
        assert_eq!(content, "a.txt");
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte; an edit or re-wrap moves the count.
        assert_eq!(Glob::new().description().len(), 371);
        assert!(Glob::new()
            .description()
            .starts_with("- Fast file pattern matching tool"));
    }
}
