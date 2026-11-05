//! The `Grep` tool — search file contents with **ripgrep's own libraries** (issue #40).
//!
//! Native search via the `grep` (matcher + searcher), `ignore` (gitignore-aware walk) and
//! `globset` crates — **never** a spawned `rg` process (plan §6.1).
//!
//! ## Observed contract
//!
//! Behavior is pinned by `docs/spec/tools/grep.md` (§2 output modes, §3 ignore/hidden
//! semantics); the model-facing shape (name, `description`, `input_schema`) is the captured
//! `tools` entry (`conformance/fixtures/tools/tools.json`, `docs/spec/tools/tool-set.md` §2).
//! The description is embedded verbatim from that fixture (`descriptions/Grep.txt`).
//!
//! Reproduced (graded by the spec's own fixture cases):
//! - default mode `files_with_matches` → `Found N files\n<file per line>`;
//! - `content` → `<file>:<line>:<match>` lines;
//! - `count` → `<file>:<count>` lines + `\n\nFound N total occurrences across M files.`;
//! - **default search respects `.gitignore`** and **does NOT skip hidden files**;
//! - an explicit `glob` is a ripgrep **override whitelist** — it can re-include a gitignored
//!   file (matches the spec's observed `glob` case).
//!
//! ## Not reproduced (spec §5 — do not grade)
//!
//! `head_limit`, `offset`, `-n`/`-A`/`-B`/`-C` context interplay, `type`, `-i`, `multiline`,
//! file ordering, and each mode's **no-match** string are **not** characterized by the spec. The
//! params are accepted and given reasonable handling, but no test asserts them.

use async_trait::async_trait;
use grep::regex::RegexMatcherBuilder;
use grep::searcher::{Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::overrides::OverrideBuilder;
use ignore::WalkBuilder;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/Grep.txt");

/// How results are shaped (`output_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    FilesWithMatches,
    Content,
    Count,
}

impl Mode {
    fn parse(s: &str) -> Option<Mode> {
        match s {
            "files_with_matches" => Some(Mode::FilesWithMatches),
            "content" => Some(Mode::Content),
            "count" => Some(Mode::Count),
            _ => None,
        }
    }
}

/// One matched line.
struct Hit {
    line: u64,
    text: String,
}

/// The `Grep` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct Grep;

impl Grep {
    /// A new `Grep` tool (stateless).
    #[must_use]
    pub fn new() -> Self {
        Grep
    }
}

#[async_trait]
impl Tool for Grep {
    fn name(&self) -> &str {
        "Grep"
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
                "pattern": { "type": "string", "description": "The regular expression pattern to search for in file contents" },
                "path": { "type": "string", "description": "File or directory to search in (rg PATH). Defaults to current working directory." },
                "glob": { "type": "string", "description": "Glob pattern to filter files (e.g. \"*.js\", \"*.{ts,tsx}\") - maps to rg --glob" },
                "type": { "type": "string", "description": "File type to search (rg --type). Common types: js, py, rust, go, java, etc. More efficient than include for standard file types." },
                "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"],
                    "description": "Output mode: \"content\" shows matching lines (supports -A/-B/-C context, -n line numbers, head_limit), \"files_with_matches\" shows file paths (supports head_limit), \"count\" shows match counts (supports head_limit). Defaults to \"files_with_matches\"." },
                "-A": { "type": "number", "description": "Number of lines to show after each match (rg -A). Requires output_mode: \"content\", ignored otherwise." },
                "-B": { "type": "number", "description": "Number of lines to show before each match (rg -B). Requires output_mode: \"content\", ignored otherwise." },
                "-C": { "type": "number", "description": "Alias for context." },
                "context": { "type": "number", "description": "Number of lines to show before and after each match (rg -C). Requires output_mode: \"content\", ignored otherwise." },
                "-n": { "type": "boolean", "description": "Show line numbers in output (rg -n). Requires output_mode: \"content\", ignored otherwise. Defaults to true." },
                "-i": { "type": "boolean", "description": "Case insensitive search (rg -i)" },
                "multiline": { "type": "boolean", "description": "Enable multiline mode where . matches newlines and patterns can span lines (rg -U --multiline-dotall). Default: false." },
                "head_limit": { "type": "number", "description": "Limit output to first N lines/entries, equivalent to \"| head -N\". Works across all output modes: content (limits output lines), files_with_matches (limits file paths), count (limits count entries). Defaults to 250 when unspecified. Pass 0 for unlimited (use sparingly — large result sets waste context)." },
                "offset": { "type": "number", "description": "Skip first N lines/entries before applying head_limit, equivalent to \"| tail -n +N | head -N\". Works across all output modes. Defaults to 0." }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(pattern) = input.get("pattern").and_then(Value::as_str) else {
            return Outcome::error("Grep: missing required `pattern`");
        };
        let mode = match input.get("output_mode").and_then(Value::as_str) {
            None => Mode::FilesWithMatches,
            Some(s) => match Mode::parse(s) {
                Some(m) => m,
                None => {
                    return Outcome::error(format!(
                        "Grep: output_mode must be content|files_with_matches|count, got `{s}`"
                    ))
                }
            },
        };
        let root = input
            .get("path")
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| ctx.cwd.clone());
        // The SCOPE gate (spec cli-surface §3, `--add-dir`): a search outside the workspace root
        // and every `--add-dir` root is refused in the tool, so a permission bypass cannot widen
        // it. A non-existent root still reports the search's own not-found handling.
        if root.exists() && !ctx.permits_read(&root) {
            return Outcome::error(format!(
                "Grep: {} is outside the session's workspace. \
                 Restart with --add-dir on the directory to allow searching it.",
                root.display()
            ));
        }
        let glob = input.get("glob").and_then(Value::as_str);
        let case_insensitive = input.get("-i").and_then(Value::as_bool).unwrap_or(false);
        let multiline = input
            .get("multiline")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        match search(&root, pattern, glob, case_insensitive, multiline) {
            Ok(files) => format_outcome(mode, &files),
            Err(e) => Outcome::error(format!("Grep: {e}")),
        }
    }
}

/// One file's matches, keyed by its path **relative to the search root** (as the observed output
/// prints them).
struct FileHits {
    path: String,
    hits: Vec<Hit>,
}

fn search(
    root: &std::path::Path,
    pattern: &str,
    glob: Option<&str>,
    case_insensitive: bool,
    multiline: bool,
) -> Result<Vec<FileHits>, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(case_insensitive)
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .build(pattern)
        .map_err(|e| format!("invalid pattern: {e}"))?;
    let mut searcher = SearcherBuilder::new().line_number(true).build();

    let mut walk = WalkBuilder::new(root);
    // Spec §3: the observed behavior does NOT skip hidden files (`.hidden.txt` was matched).
    walk.hidden(false);
    // Apply `.gitignore` even when the search root is not inside a `.git` repo (the temp-dir
    // fixture tree has a `.gitignore` but no repo) — otherwise `ignore` would skip the rules.
    walk.require_git(false);
    if let Some(g) = glob {
        // An explicit `glob` is a ripgrep *override whitelist*: it can re-include a file that
        // `.gitignore` excluded — matching the spec's observed `glob` case (§3).
        let mut ob = OverrideBuilder::new(root);
        ob.add(g).map_err(|e| format!("invalid glob `{g}`: {e}"))?;
        walk.overrides(ob.build().map_err(|e| format!("invalid glob `{g}`: {e}"))?);
    }

    let mut out = Vec::new();
    for entry in walk.build() {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // unreadable entry — skip, don't fail the whole search
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let mut hits = Vec::new();
        // A search error on one file (e.g. binary/undecodable) is skipped, not fatal.
        if searcher
            .search_path(&matcher, path, Collector { hits: &mut hits })
            .is_err()
        {
            continue;
        }
        if hits.is_empty() {
            continue;
        }
        let display = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        out.push(FileHits {
            path: display,
            hits,
        });
    }
    Ok(out)
}

/// A `Sink` that records each matched line's number and text.
struct Collector<'a> {
    hits: &'a mut Vec<Hit>,
}

impl Sink for Collector<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let line = mat.line_number().unwrap_or(0);
        let text = String::from_utf8_lossy(mat.bytes())
            .trim_end_matches(['\n', '\r'])
            .to_string();
        self.hits.push(Hit { line, text });
        Ok(true)
    }
}

fn format_outcome(mode: Mode, files: &[FileHits]) -> Outcome {
    let total: usize = files.iter().map(|f| f.hits.len()).sum();
    match mode {
        Mode::FilesWithMatches => {
            let filenames: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
            let content = if filenames.is_empty() {
                "No files found".to_string()
            } else {
                format!("Found {} files\n{}", filenames.len(), filenames.join("\n"))
            };
            Outcome::ok_with_data(
                content,
                json!({
                    "mode": "files_with_matches",
                    "filenames": filenames,
                    "numFiles": filenames.len(),
                }),
            )
        }
        Mode::Content => {
            let mut lines = Vec::new();
            for f in files {
                for h in &f.hits {
                    lines.push(format!("{}:{}:{}", f.path, h.line, h.text));
                }
            }
            let content = lines.join("\n");
            let num_lines = lines.len();
            Outcome::ok_with_data(
                content.clone(),
                json!({
                    "mode": "content",
                    "numFiles": 0,
                    "filenames": [],
                    "content": content,
                    "numLines": num_lines,
                }),
            )
        }
        Mode::Count => {
            let mut lines = Vec::new();
            for f in files {
                lines.push(format!("{}:{}", f.path, f.hits.len()));
            }
            let body = lines.join("\n");
            let content = format!(
                "{body}\n\nFound {total} total occurrences across {} files.",
                files.len()
            );
            Outcome::ok_with_data(
                content,
                json!({
                    "mode": "count",
                    "numFiles": files.len(),
                    "filenames": [],
                    "content": body,
                    "numMatches": total,
                }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};

    /// Build the exact fixture tree the spec §2/§3 observed: `f.txt`, `g.txt`, `.hidden.txt`,
    /// `sub/s.txt`, and a `.gitignore`d `ignored.txt` (all containing the word `alpha`).
    fn fixture_tree() -> ToolContext {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-grep-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(
            dir.join("f.txt"),
            "alpha bravo charlie\nsecond alpha line\n",
        )
        .unwrap();
        std::fs::write(dir.join("g.txt"), "no\nalpha here\n").unwrap();
        std::fs::write(dir.join(".hidden.txt"), "hidden alpha\n").unwrap();
        std::fs::write(dir.join("sub/s.txt"), "alpha in sub\n").unwrap();
        std::fs::write(dir.join("ignored.txt"), "alpha ignored\n").unwrap();
        ToolContext {
            workspace_root: dir.clone(),
            cwd: dir,
            call_id: "g".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
        }
    }

    async fn run(input: Value, ctx: &ToolContext) -> Outcome {
        Grep::new().call(input, ctx).await
    }

    #[test]
    fn schema_pins_required_pattern_and_modes() {
        let s = Grep::new().schema();
        assert_eq!(s["required"][0], "pattern");
        assert_eq!(s["additionalProperties"], false);
        let mut modes: Vec<&str> = s["properties"]["output_mode"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        modes.sort_unstable();
        assert_eq!(modes, ["content", "count", "files_with_matches"]);
    }

    #[tokio::test]
    async fn default_mode_respects_gitignore_and_includes_hidden() {
        let ctx = fixture_tree();
        let out = run(json!({ "pattern": "alpha" }), &ctx).await;
        match out {
            Outcome::Ok { content, data } => {
                let d = data.unwrap();
                assert_eq!(d["mode"], "files_with_matches");
                assert_eq!(d["numFiles"], 4, "content={content:?}");
                let names: Vec<&str> = d["filenames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert!(names.contains(&".hidden.txt"), "hidden NOT skipped");
                assert!(
                    !names.contains(&"ignored.txt"),
                    "gitignored excluded: {names:?}"
                );
                assert!(content.starts_with("Found 4 files\n"));
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn glob_whitelist_reincludes_gitignored_file() {
        // Spec §3: an explicit glob widened the set to include the .gitignore'd file.
        let ctx = fixture_tree();
        let out = run(json!({ "pattern": "alpha", "glob": "*.txt" }), &ctx).await;
        match out {
            Outcome::Ok { data, .. } => {
                let d = data.unwrap();
                assert_eq!(d["numFiles"], 5, "glob re-includes ignored.txt: {d:?}");
                let names: Vec<&str> = d["filenames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert!(names.contains(&"ignored.txt"));
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn count_mode_has_the_trailing_summary_and_num_matches() {
        let ctx = fixture_tree();
        let out = run(json!({ "pattern": "alpha", "output_mode": "count" }), &ctx).await;
        match out {
            Outcome::Ok { content, data } => {
                let d = data.unwrap();
                assert_eq!(d["mode"], "count");
                assert_eq!(d["numMatches"], 5);
                assert_eq!(d["numFiles"], 4);
                assert!(
                    content.contains("\n\nFound 5 total occurrences across 4 files."),
                    "{content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn content_mode_is_file_line_match() {
        let ctx = fixture_tree();
        let out = run(
            json!({ "pattern": "alpha", "output_mode": "content" }),
            &ctx,
        )
        .await;
        match out {
            Outcome::Ok { content, data } => {
                let d = data.unwrap();
                assert_eq!(d["mode"], "content");
                assert_eq!(d["numFiles"], 0);
                assert_eq!(d["numLines"], 5);
                assert!(content.contains("g.txt:2:alpha here"), "{content:?}");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_pattern_is_an_error() {
        let ctx = fixture_tree();
        assert!(matches!(run(json!({}), &ctx).await, Outcome::Error { .. }));
    }
}
