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
//! ## Result order (defined here — NOT observed)
//!
//! Results render in a **total order**: path, then line number, then byte offset in the file (see
//! [`order`]). The spec does not characterize the observed CLI's ordering — §5 records it as "not
//! obviously sorted; possibly mtime" — so this order is Jack's own definition, not a reproduced
//! one. It is chosen so that the same search renders the same bytes on every machine and every
//! filesystem, and so that `offset`/`head_limit` page a stable sequence instead of a
//! walk-order-dependent one. [`order`] runs inside [`search`], at collection, so every mode's
//! renderer sees the ordered sequence **before** the `offset`/`head_limit` window is applied.
//!
//! ## Not reproduced (spec §5 — do not grade)
//!
//! `head_limit`, `offset`, `-n`/`-A`/`-B`/`-C` context interplay, `type`, `-i`, `multiline`,
//! and each mode's **no-match** string are **not** characterized by the spec. The params are
//! accepted and given reasonable handling, but no test asserts them.

use async_trait::async_trait;
use grep::regex::RegexMatcherBuilder;
use grep::searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::overrides::OverrideBuilder;
use ignore::WalkBuilder;
use serde_json::{json, Value};

use crate::outside_read::SessionScope;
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
///
/// `byte` is the line's absolute byte offset in its file. It carries no rendered meaning; it exists
/// to make [`order`] a **total** order. Line number alone does not break every tie: in multiline
/// mode two matches can share a line, and their text can even be identical.
struct Hit {
    line: u64,
    byte: u64,
    text: String,
}

/// The `Grep` tool.
#[derive(Debug, Default, Clone)]
pub struct Grep {
    /// #680: what this instance admits outside the workspace, and the session's written-path
    /// ledger. `Grep` was stateless; this is the one piece of session state it now carries, and
    /// `Grep::new` still means "the pre-#680 rule".
    scope: Option<SessionScope>,
}

impl Grep {
    /// A new `Grep` tool (stateless), admitting nothing outside the workspace.
    #[must_use]
    pub fn new() -> Self {
        Grep { scope: None }
    }

    /// A `Grep` tool admitting what `scope` admits (#680).
    #[must_use]
    pub fn with_scope(scope: SessionScope) -> Self {
        Grep { scope: Some(scope) }
    }

    /// Whether `root` may be searched by this instance: the pre-#680 scope rule, plus — when a
    /// session built this tool — the written-path and switch widenings `scope` carries.
    fn admits(&self, ctx: &ToolContext, root: &std::path::Path) -> bool {
        match &self.scope {
            Some(scope) => scope.admits(ctx, root),
            None => ctx.permits_read(root),
        }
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
        // #673: `~` is the running user's home, expanded before the scope gate — otherwise a
        // `~/…` root was compared against the workspace as a literal `~` component.
        let root = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| crate::home::expand_tilde(std::path::Path::new(p)))
            .unwrap_or_else(|| ctx.cwd.clone());
        // The SCOPE gate (spec cli-surface §3, `--add-dir`): a search outside the workspace root
        // and every `--add-dir` root is refused in the tool, so a permission bypass cannot widen
        // it. A non-existent root still reports the search's own not-found handling.
        // #680: `self.admits` is that rule plus two narrow widenings — a path this session's own
        // tools wrote (always), and any out-of-scope path when `JACK_OUTSIDE_READ` is on. The
        // message shape is unchanged, because it is the one the model and the suites pin.
        if root.exists() && !self.admits(ctx, &root) {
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

        let head_limit = input
            .get("head_limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;

        let outcome = match search(
            &root,
            pattern,
            glob,
            case_insensitive,
            multiline,
            crate::scan::GREP_MAX_BYTES_READ,
        ) {
            // #574: the third element is the bytes this walk actually cost, DELIBERATELY dropped
            // here. `data` is pinned to the captured CLI shape
            // (`conformance/fixtures/tools/grep-tool.json`, `docs/spec/tools/grep.md`), so a new
            // JSON field would drift from the CLI Jack reproduces. It is returned at all so the
            // regression test can assert an exact byte count instead of an RSS bound.
            Ok((files, capped, _)) => format_outcome(mode, &files, head_limit, offset, capped),
            Err(e) => Outcome::error(format!("Grep: {e}")),
        };
        // #544: `head_limit` bounds ENTRIES, not bytes — a page of very long lines can still be
        // oversized — so every result funnels through the same spill decision as Bash's.
        crate::spill::bound_outcome("Grep", &ctx.call_id, outcome)
    }
}

/// One file's matches, keyed by its path **relative to the search root** (as the observed output
/// prints them).
struct FileHits {
    path: String,
    hits: Vec<Hit>,
}

/// Walk `root` and collect every match.
///
/// `max_bytes` is the byte budget this walk may spend. It is a parameter rather than the
/// [`GREP_MAX_BYTES_READ`](crate::scan::GREP_MAX_BYTES_READ) constant so the cap can be exercised
/// by a real walk in a test — a 256 MiB cap cannot be reached by any tree a test may write, and a
/// budget proved only by `ScanBudget`'s own arithmetic is a claim about a type, not about `Grep`.
fn search(
    root: &std::path::Path,
    pattern: &str,
    glob: Option<&str>,
    case_insensitive: bool,
    multiline: bool,
    max_bytes: u64,
) -> Result<(Vec<FileHits>, Option<&'static str>, u64), String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(case_insensitive)
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .build(pattern)
        .map_err(|e| format!("invalid pattern: {e}"))?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        // #574: a NUL in the leading block means the file is not text. `quit` stops at the first
        // match instead of running the whole binary through the matcher, which is what made a
        // broad search read 17.3 GB of build cache. A source file has no NUL, so this cannot hide
        // a real match.
        .binary_detection(BinaryDetection::quit(b'\0'))
        .build();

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
    // #574: skip build caches and VCS stores at any depth, including outside a git repo root.
    // The prune is by DIRECTORY NAME, so hidden FILES stay visible — spec §3 pins that a default
    // search does not skip `.hidden.txt`, and only `.cargo-target`'s name is what excludes it.
    // This runs after the overrides above, so a caller's `glob` cannot re-widen into a pruned
    // directory: a search that names `**/target/*.rs` will not walk a 1.7 GB cache to find it.
    walk.filter_entry(|e| !crate::scan::prune_entry(e.path(), e.file_type()));

    let mut out = Vec::new();
    // #574: set when the walk did not examine everything — a byte cap, a file cap, or a file too
    // large / unstattable to search. The result is then INCOMPLETE, which the model must be told;
    // a capped search that reads as a complete one is the failure mode this whole issue is about.
    let mut capped: Option<&'static str> = None;
    // #574: a hard cap on what ONE call may read. Charged before each file is opened, so the
    // call stops at the cap rather than exceeding it by the size of the next file.
    let mut budget = crate::scan::ScanBudget::new(max_bytes);
    let mut files_visited = 0usize;
    for entry in walk.build() {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // unreadable entry — skip, don't fail the whole search
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if files_visited >= crate::scan::GREP_MAX_FILES {
            capped = Some("the file-count cap");
            break;
        }
        files_visited += 1;
        let path = entry.path();
        // #574: a file too large to be source is skipped without being opened — `grep` upstream
        // does the same. Metadata already travelled with the walk entry, so this costs no syscall
        // on the common path. A skip is NOT silent: the file was not searched, so a result that
        // omitted it must not read as complete (the #544 rule).
        let Ok(meta) = entry.metadata() else {
            // Unstattable: we cannot charge for a size we do not know, and reading it unbudgeted
            // is exactly the hole this fix closes. Skip it and mark the result incomplete.
            capped.get_or_insert("a file whose size could not be read");
            continue;
        };
        let len = meta.len();
        if len > crate::scan::GREP_MAX_FILE_BYTES {
            capped.get_or_insert("a file larger than the per-file cap");
            continue;
        }
        if !budget.take(len) {
            capped = Some("the byte cap");
            break;
        }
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
    // #625: the walk's order is the filesystem's, and `ignore` does not promise one — so the same
    // search returned different bytes on different machines, and an `offset` page picked whatever
    // happened to be walked first. Order ONCE, here, before any renderer or window sees the result.
    order(&mut out);
    // #574: the third element is what this walk actually cost. Returned rather than rendered —
    // see `call()` for why it must not reach the tool's `data` payload.
    Ok((out, capped, budget.used()))
}

/// Put the result in its **defined** total order: files by path, then each file's hits by line, then
/// by byte offset (`docs/spec/tools/grep.md` §5 leaves the observed CLI's order uncharacterized, so
/// this is Jack's definition rather than a reproduction).
///
/// The third key is not decoration. Line number plus path still admits ties — two matches on one
/// line in multiline mode — and an unstable tie-break would make an `offset` page depend on the
/// walk again, which is exactly the bug this order exists to remove. Byte offset within the file is
/// unique per match, so the key `(line, byte)` is a total order over one file's hits, and the path
/// is unique per entry.
///
/// Ordering here rather than at render time is deliberate: `format_outcome` applies the
/// `offset`/`head_limit` window per mode, so ordering after that point would page the unordered
/// result and then sort the page.
fn order(files: &mut [FileHits]) {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for f in files {
        f.hits.sort_by_key(|h| (h.line, h.byte));
    }
}

/// A `Sink` that records each matched line's number and text.
struct Collector<'a> {
    hits: &'a mut Vec<Hit>,
}

impl Sink for Collector<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let line = mat.line_number().unwrap_or(0);
        let byte = mat.absolute_byte_offset();
        let text = String::from_utf8_lossy(mat.bytes())
            .trim_end_matches(['\n', '\r'])
            .to_string();
        self.hits.push(Hit { line, byte, text });
        Ok(true)
    }
}

/// The `head_limit` the schema documents when the caller names none.
const DEFAULT_HEAD_LIMIT: usize = 250;

/// Apply the `offset`/`head_limit` window to one mode's rendered entries (#544).
///
/// `head_limit` is the schema's contract — the first N entries after `offset`, with `0` meaning
/// unlimited and an unstated limit defaulting to [`DEFAULT_HEAD_LIMIT`]. Returns the entries to
/// print and, when anything was withheld, the marker that says so: the totals a caller prints stay
/// TRUE (they describe the whole result) while the marker names the withheld count, so a cut result
/// can never be read as a complete one.
fn window(
    entries: Vec<String>,
    head_limit: Option<usize>,
    offset: usize,
) -> (Vec<String>, Option<String>) {
    let limit = match head_limit {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => DEFAULT_HEAD_LIMIT,
    };
    let total = entries.len();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let shown: Vec<String> = entries[start..end].to_vec();
    let withheld = total - shown.len();
    let marker = (withheld > 0).then(|| {
        format!(
            "[Grep truncated: showing {} of {total} entries; {withheld} more omitted. Pass \
             `offset`/`head_limit` to see the rest.]",
            shown.len()
        )
    });
    (shown, marker)
}

/// Render one mode's matches, honoring `head_limit`/`offset` and marking every cut (#544).
///
/// Before #544 the parameters were schema-only: `call()` never read them and every hit was joined,
/// so a search could return an unbounded result with nothing saying it had been cut.
fn format_outcome(
    mode: Mode,
    files: &[FileHits],
    head_limit: Option<usize>,
    offset: usize,
    capped: Option<&str>,
) -> Outcome {
    let total: usize = files.iter().map(|f| f.hits.len()).sum();
    // #574: a walk that stopped early did not finish. Its marker is deliberately NOT the
    // `[Grep truncated: ...]` string — that one names a `head_limit` cut the caller can undo by
    // paging, while this one names work that never happened and cannot be paged into. It names the
    // REASON, because a file skipped for its size and a walk stopped at a byte cap are different
    // problems with different remedies.
    let scan_mark = capped.map(|reason| {
        format!(
            "[Grep search capped: stopped because of {reason}. The result is INCOMPLETE — \
             narrow the pattern or the path to search the rest.]"
        )
    });
    match mode {
        Mode::FilesWithMatches => {
            let all: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
            let count = all.len();
            let (shown, marker) = window(all, head_limit, offset);
            let mut content = if count == 0 {
                "No files found".to_string()
            } else {
                format!("Found {count} files\n{}", shown.join("\n"))
            };
            if let Some(marker) = marker {
                content.push('\n');
                content.push_str(&marker);
            }
            if let Some(mark) = &scan_mark {
                content.push('\n');
                content.push_str(mark);
            }
            Outcome::ok_with_data(
                content,
                json!({
                    "mode": "files_with_matches",
                    "filenames": shown,
                    "numFiles": count,
                }),
            )
        }
        Mode::Content => {
            let mut all = Vec::new();
            for f in files {
                for h in &f.hits {
                    all.push(format!("{}:{}:{}", f.path, h.line, h.text));
                }
            }
            let (shown, marker) = window(all, head_limit, offset);
            let body = shown.join("\n");
            let num_lines = shown.len();
            let mut content = match marker {
                Some(marker) => format!("{body}\n{marker}"),
                None => body.clone(),
            };
            if let Some(mark) = &scan_mark {
                content.push('\n');
                content.push_str(mark);
            }
            Outcome::ok_with_data(
                content,
                json!({
                    "mode": "content",
                    "numFiles": 0,
                    "filenames": [],
                    "content": body,
                    "numLines": num_lines,
                }),
            )
        }
        Mode::Count => {
            let all: Vec<String> = files
                .iter()
                .map(|f| format!("{}:{}", f.path, f.hits.len()))
                .collect();
            let num_files = all.len();
            let (shown, marker) = window(all, head_limit, offset);
            let body = shown.join("\n");
            let mut content =
                format!("{body}\n\nFound {total} total occurrences across {num_files} files.");
            if let Some(marker) = marker {
                content.push('\n');
                content.push_str(&marker);
            }
            if let Some(mark) = &scan_mark {
                content.push('\n');
                content.push_str(mark);
            }
            Outcome::ok_with_data(
                content,
                json!({
                    "mode": "count",
                    "numFiles": num_files,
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
            scratch_tmpdir: None,
            shim_path: None,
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

    /// #625: `Grep` renders in a DEFINED total order — path, then line, then byte offset — and the
    /// `offset`/`head_limit` window is applied to that ordered sequence, not to the walk.
    ///
    /// The walk's order belongs to the filesystem and `ignore` promises none, so before this the
    /// same search could render different bytes on different machines, and an `offset` page could
    /// show a different set of entries on every run. The files below are written in an order that is
    /// neither alphabetical nor creation-ordered, so a result that merely happens to match would be
    /// a coincidence rather than the order being proved.
    #[tokio::test]
    async fn results_render_in_a_total_order_and_offset_pages_that_order() {
        let dir = std::env::temp_dir().join(format!("jack-grep-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Deliberately not creation-ordered, and every file matches, so any ordering shows up.
        std::fs::write(dir.join("mv-c.txt"), "alpha c1\nalpha c2\n").unwrap();
        std::fs::write(dir.join("mv-a.txt"), "no\nalpha a2\n").unwrap();
        std::fs::write(dir.join("mv-b.txt"), "alpha b1\n").unwrap();

        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "grep-order".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };

        // The whole sequence: files by path, then each file's hits by line.
        let out = run(
            json!({ "pattern": "alpha", "output_mode": "content" }),
            &ctx,
        )
        .await;
        let Outcome::Ok { content, data } = out else {
            panic!("expected Ok, got {out:?}");
        };
        assert_eq!(
            content,
            "mv-a.txt:2:alpha a2\nmv-b.txt:1:alpha b1\nmv-c.txt:1:alpha c1\nmv-c.txt:2:alpha c2",
            "the rendered sequence is the defined order, not the walk's"
        );
        assert_eq!(data.unwrap()["numLines"], 4);

        // And `offset` is a window onto THAT sequence: skipping the first two entries must yield the
        // third and fourth of the ordered result, never a re-walk's first entries.
        let paged = run(
            json!({ "pattern": "alpha", "output_mode": "content", "offset": 2, "head_limit": 2 }),
            &ctx,
        )
        .await;
        let Outcome::Ok { content, .. } = paged else {
            panic!("expected Ok, got {paged:?}");
        };
        let entries: Vec<&str> = content
            .lines()
            .filter(|l| !l.starts_with("[Grep truncated"))
            .collect();
        assert_eq!(
            entries,
            ["mv-c.txt:1:alpha c1", "mv-c.txt:2:alpha c2"],
            "offset pages the ordered sequence, not the walk order: {content:?}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn missing_pattern_is_an_error() {
        let ctx = fixture_tree();
        assert!(matches!(run(json!({}), &ctx).await, Outcome::Error { .. }));
    }

    /// #544: `head_limit` used to be schema-only — `call()` never read it and every hit was joined.
    /// It now bounds the result AND the cut is marked, so a capped page cannot read as the whole
    /// search.
    #[tokio::test]
    async fn head_limit_caps_the_output_and_says_how_much_it_withheld() {
        let ctx = fixture_tree();
        let out = run(
            json!({ "pattern": "alpha", "output_mode": "content", "head_limit": 2 }),
            &ctx,
        )
        .await;
        match out {
            Outcome::Ok { content, data } => {
                // Count RENDERED ENTRIES, not the literal `:alpha`. The fixture's `.hidden.txt`
                // holds `hidden alpha`, which renders as `.hidden.txt:1:hidden alpha` — a matched
                // entry that contains no `:alpha` at all. Counting `:alpha` therefore asserted
                // which entries the page HAPPENED to hold, and went red on main (jobs
                // 261977/262230/262701) whenever `.hidden.txt` landed in it. The order is now
                // defined (#625, [`order`]), so which two entries land here IS fixed — but the
                // subject of this test is the cap, so it counts entry lines and stays about that.
                let marker_prefix = "[Grep truncated";
                let entries = content
                    .lines()
                    .filter(|l| !l.starts_with(marker_prefix))
                    .count();
                assert_eq!(entries, 2, "{content:?}");
                let cut = "showing 2 of 5 entries; 3 more omitted";
                assert!(content.contains(cut), "{content:?}");
                assert_eq!(data.unwrap()["numLines"], 2);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// `head_limit: 0` is the schema's documented "unlimited" escape hatch.
    #[tokio::test]
    async fn head_limit_zero_means_unlimited_and_marks_nothing() {
        let ctx = fixture_tree();
        let out = run(
            json!({ "pattern": "alpha", "output_mode": "content", "head_limit": 0 }),
            &ctx,
        )
        .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    !content.contains("Grep truncated"),
                    "an unlimited search is not marked as cut: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #574 regression: a build cache inside the search root must not be walked at all, and a
    /// multi-hundred-MB binary inside it must never be read.
    ///
    /// This is the shape of the incident: a lane's `--add-dir` held stale worktrees with
    /// `.cargo-target/` caches, a broad `Grep` decoded them, and the process reached 3.8 GB RSS
    /// after reading 17.3 GB. The assertion that matters is the byte count the walk reports: it is
    /// deterministic, whereas an RSS bound is not. It is `search()`'s third return value, read
    /// here directly because `call()` keeps it out of the tool's `data` payload — that shape is
    /// pinned to the captured CLI shape (`conformance/fixtures/tools/grep-tool.json`,
    /// `docs/spec/tools/grep.md`) — and it is asserted as an exact 21 bytes. The binary is created
    /// with `set_len` so the test costs no disk I/O for its size.
    #[tokio::test]
    async fn a_build_cache_is_pruned_and_its_binary_is_never_read() {
        let dir = std::env::temp_dir().join(format!("jack-grep-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".cargo-target/debug/incremental")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("src/real.rs"), "alpha in real source\n").unwrap();

        // A sparse 256 MiB "binary" — its size is what would have cost the read, and `set_len`
        // allocates no blocks for it. If the filesystem refuses, the pruning assertion still runs.
        let blob = dir.join(".cargo-target/debug/incremental/query-cache.bin");
        let made_binary = std::fs::File::create(&blob).and_then(|f| f.set_len(256 * 1024 * 1024));
        if made_binary.is_ok() {
            std::fs::write(dir.join("target/also-big.bin"), b"\0\0\0").unwrap();
        }
        // A file that WOULD contain no match, inside a pruned dir, must not appear either way.
        std::fs::write(dir.join("target/decoy.txt"), "alpha decoy\n").ok();

        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "grep-prune".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let out = run(json!({ "pattern": "alpha" }), &ctx).await;

        match out {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("src/real.rs"),
                    "real source outside a cache must still match: {content:?}"
                );
                let d = data.expect("Grep always returns a data payload");
                let names = d["filenames"].as_array().cloned().unwrap_or_default();
                for name in &names {
                    let name = name.as_str().unwrap_or("");
                    assert!(
                        !name.contains(".cargo-target") && !name.starts_with("target/"),
                        "a build cache was walked: {name:?}"
                    );
                }
                assert!(
                    !content.contains("query-cache.bin"),
                    "the 256 MiB cache binary was reached: {content:?}"
                );
                // The walk stopping at a cap is a different outcome from the prune; on this tiny
                // tree it must NOT have tripped, or the prune is not what kept us small.
                assert!(
                    !content.contains("search capped"),
                    "a 3-file tree must not hit the byte cap: {content:?}"
                );

                // #574: and the count this test's own doc comment has named all along. Arguments
                // mirror `call()`'s for a pattern-only search, so this is the same walk.
                let (walk_files, walk_capped, scanned) = search(
                    &dir,
                    "alpha",
                    None,
                    false,
                    false,
                    crate::scan::GREP_MAX_BYTES_READ,
                )
                .expect("the tree is searchable");
                assert_eq!(
                    walk_files.len(),
                    d["numFiles"].as_u64().unwrap_or(u64::MAX) as usize,
                    "the counted walk must be the same walk the tool call reported"
                );
                assert!(
                    walk_capped.is_none(),
                    "this tree is tiny; nothing may cap it: {walk_capped:?}"
                );
                // `src/real.rs` holds "alpha in real source\n" = 21 bytes, and a correct walk
                // charges NOTHING else: `target/` and `.cargo-target/` are pruned by directory
                // NAME, so the sparse 256 MiB blob and the decoys under them are never opened and
                // never charged. A larger count means a pruned directory was walked or the cache
                // binary was READ; a smaller one means the real source was never searched.
                assert_eq!(
                    scanned, 21,
                    "a correct walk charges 21 bytes (src/real.rs alone), got {scanned}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    /// #574: the byte budget stops a walk that would otherwise read the whole tree, and says so.
    ///
    /// This is the arithmetic half: `ScanBudget` refuses the read that would overshoot, and the
    /// marker that reports a capped search is not the `head_limit` one. The walk-level half — that
    /// `search` actually spends from such a budget — is
    /// [`a_real_walk_stops_at_the_byte_cap_and_reports_itself_incomplete`].
    #[test]
    fn the_byte_budget_stops_the_walk_and_is_reported_as_incomplete() {
        use crate::scan::ScanBudget;
        let mut budget = ScanBudget::new(1000);
        assert!(budget.take(999), "999 of 1000 is within the cap");
        assert!(
            !budget.take(2),
            "the file that would cross the cap is refused, so no single read overshoots"
        );
        assert!(budget.exhausted());

        // And the marker that reports it must not be the `head_limit` marker: a capped search is
        // not a paged one, and the two are told apart by their text.
        let files = vec![FileHits {
            path: "a.txt".into(),
            hits: vec![Hit {
                line: 1,
                byte: 0,
                text: "alpha".into(),
            }],
        }];
        let capped = format_outcome(
            Mode::FilesWithMatches,
            &files,
            None,
            0,
            Some("the byte cap"),
        );
        let plain = format_outcome(Mode::FilesWithMatches, &files, None, 0, None);
        if let (Outcome::Ok { content: c, .. }, Outcome::Ok { content: p, .. }) = (capped, plain) {
            assert!(c.contains("search capped"), "capped result says so: {c:?}");
            assert!(c.contains("INCOMPLETE"), "and says it is incomplete: {c:?}");
            assert!(
                !c.contains("Grep truncated"),
                "a scan cap is not a head_limit cut: {c:?}"
            );
            assert!(
                !p.contains("capped"),
                "an uncapped result carries no such mark: {p:?}"
            );
        } else {
            panic!("expected two Ok outcomes");
        }
    }

    /// #574: a REAL walk spends from the byte budget and stops, reporting itself incomplete.
    ///
    /// The test above proves the arithmetic of `ScanBudget`; this one proves `search` is wired to
    /// it, which is the claim the `GREP_MAX_BYTES_READ` comment makes and which nothing exercised.
    /// The production cap is 256 MiB — unreachable by any tree a test may write — so the budget is
    /// a parameter and this test passes a small one. Every file matches `alpha`, so a result that
    /// names fewer files than exist can only be the cap: a gitignore, prune or binary rule would
    /// show up in the control arm.
    #[test]
    fn a_real_walk_stops_at_the_byte_cap_and_reports_itself_incomplete() {
        let dir = std::env::temp_dir().join(format!("jack-grep-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        const FILES: usize = 6;
        for i in 0..FILES {
            std::fs::write(
                dir.join(format!("f{i}.txt")),
                "alpha bravo charlie delta echo foxtrot golf hotel india juliet\n",
            )
            .unwrap();
        }
        let per_file = std::fs::metadata(dir.join("f0.txt")).unwrap().len();
        // Room for two files and not the third: the charge that would cross the cap is refused.
        let budget = per_file * 2;

        let (files, capped, spent) =
            search(&dir, "alpha", None, false, false, budget).expect("the pattern is valid");

        assert_eq!(
            capped,
            Some("the byte cap"),
            "a walk that could not read the whole tree must say which cap stopped it"
        );
        assert!(
            !files.is_empty(),
            "the files the budget paid for are still searched and reported, not discarded"
        );
        assert!(
            files.len() < FILES,
            "the walk stopped early: {} of {FILES} files searched within {budget} bytes",
            files.len()
        );
        // #574: the cost itself, not just the outcome. The charge for the file that crossed the
        // cap is recorded before it is refused, so the walk spends the budget exactly and never
        // overshoots by the size of the file it was about to read.
        assert_eq!(
            spent, budget,
            "a capped walk stops AT the cap: charged {spent} against a budget of {budget}"
        );

        // Control: the same tree uncapped finds every file, so the shortfall above is the budget
        // and not a quiet exclusion rule.
        let (all, uncapped, uncapped_spent) =
            search(&dir, "alpha", None, false, false, u64::MAX).expect("the pattern is valid");
        assert_eq!(uncapped, None, "an unbounded walk is not capped");
        assert_eq!(
            uncapped_spent,
            per_file * FILES as u64,
            "uncapped, the walk pays for all {FILES} files — and for nothing else"
        );
        assert_eq!(
            all.len(),
            FILES,
            "every file matches `alpha`, so all {FILES} must be found when uncapped"
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}
