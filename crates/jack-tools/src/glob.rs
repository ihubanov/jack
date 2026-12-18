//! The `Glob` tool (issue #39).
//!
//! Schema and semantics are the **observed** ones (`conformance/fixtures/tools/tools.json`;
//! `docs/spec/tools/tool-set.md` §2): match files by a glob pattern under `path` (default: the
//! call's cwd), return the matching paths **sorted by modification time**. The structured
//! `data` mirrors the observed `toolUseResult`
//! (`{filenames, durationMs, numFiles, truncated}`, jack-spec #46).
//!
//! ## Ordering (defined by Jack, #625)
//!
//! Results render in a **total** order: mtime descending — the newest-first behaviour §2.3 of
//! `docs/spec/tools/read-glob.md` records — then path ascending as the tie-break. The spec left ties
//! unestablished (§3), and equal mtimes are common (a fresh checkout writes hundreds of files in
//! one clock tick), so without the tie-break the `MAX_RESULTS` cut selected readdir-dependent
//! entries. The order is stated as *defined* in `docs/spec/tools/read-glob.md`.
//!
//! ## Not yet pinned
//!
//! The no-match rendering aside from the literal `No files found` awaits the behavior spec;
//! `durationMs` is wall-clock and non-deterministic (tests must not assert it).

use std::path::{Path, PathBuf};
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

/// Whether a pattern is anchored outside `base` and so cannot be walked relative to it.
///
/// `glob::glob` accepted anything: an absolute pattern, or one climbing out of `base` with `..`.
/// Those are matched by the old whole-pattern path below, because they name a place the caller
/// chose and a `base`-relative walk cannot express it. Everything else — the ordinary
/// `**/*.rs` case — gets the pruned walk.
fn is_anchored_outside(pattern: &str) -> bool {
    Path::new(pattern).is_absolute() || pattern.split('/').any(|c| c == "..")
}

/// Collect `base`-relative matches by walking `base`, pruning build/VCS dirs and capping the work.
///
/// Returns the matches and whether the cap was reached (so the caller can say the result is
/// incomplete rather than presenting a stopped search as a complete one).
fn collect_matches(
    base: &Path,
    pattern: &str,
    ctx: &ToolContext,
) -> (Vec<(PathBuf, SystemTime)>, bool) {
    // A pattern that points outside `base` is not expressible as a relative walk — fall back to
    // the previous behavior for it. The prune cannot apply there, which is a known and accepted
    // gap. The SCOPE gate above confined the BASE, not the pattern: an absolute pattern or a
    // `..` climb reaches a directory that is not a read root, so every match is filtered through
    // `permits_read` and the scan is bounded like the relative walk (#390).
    if is_anchored_outside(pattern) {
        let full = base.join(pattern);
        let mut matched = Vec::new();
        let mut capped = false;
        for (scanned, path) in glob::glob(&full.to_string_lossy())
            .into_iter()
            .flatten()
            .flatten()
            .enumerate()
        {
            if scanned >= crate::scan::GLOB_MAX_SCANNED {
                capped = true;
                break;
            }
            if !ctx.permits_read(&path) {
                continue;
            }
            let modified = path
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            matched.push((path, modified));
        }
        return (matched, capped);
    }

    // `Pattern::matches_path_with` is used directly rather than `glob::glob`, but the options must
    // reproduce what `glob()` does, because the conformance fixtures were captured against it:
    // `case_sensitive: true` (`MatchOptions::new()`, NOT `default()`) and
    // `require_literal_separator: true`. The latter is not optional here — `glob_with` FORCES it to
    // true regardless of what the caller passes (glob-0.3.4/src/lib.rs:171-175), because a `*`
    // that crossed `/` would make `*.txt` match `sub/a.txt`, which the observed tool never did.
    let Ok(compiled) = glob::Pattern::new(pattern) else {
        return (Vec::new(), false);
    };
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };

    let mut matched = Vec::new();
    let mut scanned = 0usize;
    // An explicit stack instead of recursion: a deep tree must not risk the thread's stack, and a
    // bounded walk is easier to read as a loop with one exit for the cap.
    let mut queue: Vec<PathBuf> = vec![base.to_path_buf()];
    while let Some(dir) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue; // unreadable directory — skip, don't fail the whole glob
        };
        for entry in entries.flatten() {
            if scanned >= crate::scan::GLOB_MAX_SCANNED {
                return (matched, true);
            }
            scanned += 1;
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // #574: the build-cache and VCS prune, by NAME — so a hidden directory that is not a
            // cache (e.g. `.github`) is still walked. A pruned directory is neither descended into
            // nor reported: it is the work this fix removes, not a match the caller lost.
            if file_type.is_dir() && crate::scan::prune_entry(&path, Some(file_type)) {
                continue;
            }
            // `glob::glob` applied no file-type filter, so a pattern with no extension (e.g. `**`)
            // reported matching DIRECTORIES as well as files. That is preserved deliberately: this
            // issue is about bounding the walk, not about changing what an existing pattern
            // returns. (`ffi`'s captured `*.txt` case has no directory matches either way.)
            if let Ok(relative) = path.strip_prefix(base) {
                if compiled.matches_path_with(relative, options) {
                    let modified = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    matched.push((path.clone(), modified));
                }
            }
            if file_type.is_dir() {
                queue.push(path);
            }
        }
    }
    (matched, false)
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
        // #673: `~` is the running user's home, expanded before the scope gate — otherwise a
        // `~/…` base was compared against the workspace as a literal `~` component.
        let base = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| crate::home::expand_tilde(std::path::Path::new(p)))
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
        // #574: a glob walked the WHOLE tree, including `.cargo-target/` caches, and collected
        // every match plus its metadata before sorting — unbounded in both bytes and memory.
        // This walks `base` itself, pruning the shared build/VCS names and stopping at a hard
        // entry cap. `glob::glob` had no way to skip a directory, which is why it is not used
        // for the common (pattern-relative-to-base) case.
        let (matched, capped) = collect_matches(&base, pattern, ctx);

        // #625: a **total** order, so the `MAX_RESULTS` cut below selects the same entries on every
        // machine. mtime descending stays the PRIMARY key — it is the newest-first behaviour
        // `docs/spec/tools/read-glob.md` §2.3 records, worth preserving — and path ascending is the
        // tie-break that fills the gap §3 lists as unestablished.
        //
        // The tie-break is not decoration. Equal mtimes are common rather than rare: a fresh
        // checkout writes hundreds of files inside one clock tick, and without a second key those
        // entries fell through to `read_dir` order — filesystem hash order, which differs between
        // machines and reshuffles as entries are added or removed. That made *which* 1,000 matched
        // readdir-dependent, not merely the order they were listed in.
        //
        // The key is the RENDERED path (relative to `base`, as the model reads it), not `Path`'s
        // component-wise `Ord`, which would order `sub` and `sub.txt` differently from the strings
        // the result actually contains.
        let mut entries: Vec<(String, SystemTime)> = matched
            .into_iter()
            .map(|(path, modified)| {
                let display = path
                    .strip_prefix(&base)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned();
                (display, modified)
            })
            .collect();
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let filenames: Vec<String> = entries.into_iter().map(|(name, _)| name).collect();

        // #544: `truncated` used to be hardcoded `false` while nothing ever truncated — the field
        // asserted a completeness the tool never checked. It now reports a real cut: the result is
        // capped, the model is told how many matched, and `truncated` is true when entries were
        // withheld. An honest cap is better than a false "complete".
        let total = filenames.len();
        let (shown, mut content) = render(filenames, MAX_RESULTS);
        let truncated = shown.len() < total;
        let num_files = shown.len();
        // #574: a walk that hit the entry cap did not finish, so the match set is incomplete.
        // Said in the CONTENT, not the structured `data` — the golden fixtures compare that object
        // exactly and the observed shape has no key for it.
        if capped {
            content.push_str(&format!(
                "\n\n[Glob search capped: stopped after scanning {} entries. The result is \
                 INCOMPLETE — narrow the pattern or the path to see the rest.]",
                crate::scan::GLOB_MAX_SCANNED
            ));
        }
        // #544: the structured shape stays exactly as observed (§2.1/2.2:
        // `filenames`, `durationMs`, `numFiles`, `truncated`). The true total is carried in the
        // content marker instead — a golden fixture compares this object exactly, and inventing a
        // key the observed shape never sends would falsify it (conformance: invoke-glob-nomatch).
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
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[tokio::test]
    async fn matches_and_sorts_newest_first() {
        let dir = crate::scratch::ScratchDir::scratch("jack-glob");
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
    }

    /// #625: equal mtimes are broken by PATH ASCENDING, so the order is total.
    ///
    /// #625 named this case as the untested gap: `matches_and_sorts_newest_first` keeps its two
    /// mtimes apart with a sleep, so the tie path was never executed. Equal mtimes are the common
    /// case in practice, not the exotic one — a fresh checkout writes hundreds of files inside one
    /// clock tick — and without a tie-break those entries fell through to `read_dir` order, which
    /// is filesystem hash order. So the names here are written in an order that is neither
    /// alphabetical nor creation-ordered, and the mtime is then forced EQUAL on all three: only the
    /// path tie-break can produce the expected sequence.
    #[tokio::test]
    async fn equal_mtimes_are_ordered_by_path() {
        let dir = crate::scratch::ScratchDir::scratch("jack-glob-tie");
        // Written c, a, b — so neither creation order nor a coincidental readdir order is ascending.
        for name in ["c.txt", "a.txt", "b.txt"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        // Pin one mtime on all three. `set_times` is the only way to make the tie a fact rather
        // than a timing accident; a sleep can only make mtimes UNequal.
        let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let times = std::fs::FileTimes::new().set_modified(stamp);
        for name in ["c.txt", "a.txt", "b.txt"] {
            let file = std::fs::File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap();
            file.set_times(times).unwrap();
        }

        let out = Glob
            .call(
                json!({ "pattern": "*.txt", "path": dir.to_str().unwrap() }),
                &ctx(&dir),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(
                    content, "a.txt\nb.txt\nc.txt",
                    "equal mtimes must fall back to the path, so the order is total: {content:?}"
                );
                assert_eq!(data.unwrap()["numFiles"], 3);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn no_match_is_an_empty_result() {
        let dir = crate::scratch::ScratchDir::scratch("jack-glob-empty");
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

    /// #574: the walk must not descend into a build cache, and `*.txt` must stay SCOPED to one
    /// path component.
    ///
    /// The second half is not incidental. Matching with `require_literal_separator: false` would
    /// let `*` cross `/`, so `*.txt` would return `sub/s.txt` — which the captured fixture
    /// `read-glob.json` proves the real tool never did (it lists exactly `g.txt` and `f.txt` for a
    /// tree that also holds `sub/s.txt`). Both rules are asserted here because a pruning fix that
    /// silently widened the match set would trade one false result for another.
    #[tokio::test]
    async fn a_build_cache_is_pruned_and_a_star_does_not_cross_a_separator() {
        let dir = crate::scratch::ScratchDir::scratch("jack-glob-prune");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("target/debug")).unwrap();
        std::fs::create_dir_all(dir.join(".cargo-target/debug")).unwrap();
        std::fs::write(dir.join("f.txt"), "f").unwrap();
        std::fs::write(dir.join("g.txt"), "g").unwrap();
        std::fs::write(dir.join("sub/s.txt"), "s").unwrap();
        std::fs::write(dir.join("target/debug/cache.txt"), "c").unwrap();
        std::fs::write(dir.join(".cargo-target/debug/cache.txt"), "c").unwrap();

        // `*.txt` must match the two top-level files and NEITHER the nested `sub/s.txt` NOR any
        // cache entry.
        let out = Glob
            .call(
                json!({ "pattern": "*.txt", "path": dir.to_str().unwrap() }),
                &ctx(&dir),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                let mut names: Vec<&str> = content.lines().collect();
                names.sort_unstable();
                assert_eq!(
                    names,
                    ["f.txt", "g.txt"],
                    "`*` must not cross `/` and no cache file may appear: {content:?}"
                );
                assert_eq!(data.unwrap()["numFiles"], 2);
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        // A recursive pattern reaches the nested source file but STILL not the caches — this is
        // the half that the bug report is about: `**` would otherwise walk every build artefact.
        let out = Glob
            .call(
                json!({ "pattern": "**/*.txt", "path": dir.to_str().unwrap() }),
                &ctx(&dir),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    content.contains("sub/s.txt"),
                    "a recursive pattern still finds real nested source: {content:?}"
                );
                assert!(
                    !content.contains("target/"),
                    "no build-cache entry may be reported: {content:?}"
                );
                assert_eq!(
                    content.matches("cache.txt").count(),
                    0,
                    "the cache files must not appear at all: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #390: a pattern that climbs out of the workspace with `..` must not return outside paths.
    ///
    /// The base passes the scope gate above, but the pattern itself is handed to the
    /// `is_anchored_outside` fallback, which matches the joined path with no per-match
    /// `permits_read` check. So `../outside/*` reaches a directory that is not a read root.
    #[tokio::test]
    async fn an_escaping_pattern_does_not_return_paths_outside_the_workspace() {
        let root = crate::scratch::ScratchDir::scratch("jack-glob-escape");
        let ws = root.join("ws");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("inside.txt"), "i").unwrap();
        std::fs::write(outside.join("secret.txt"), "s").unwrap();

        let out = Glob
            .call(
                json!({ "pattern": "../outside/*", "path": ws.to_str().unwrap() }),
                &ctx(&ws),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    !content.contains("secret.txt"),
                    "a `..` pattern must not return paths outside the workspace: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #390: an absolute pattern must not return paths outside the workspace either.
    #[tokio::test]
    async fn an_absolute_pattern_does_not_return_paths_outside_the_workspace() {
        let root = crate::scratch::ScratchDir::scratch("jack-glob-absolute");
        let ws = root.join("ws");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("inside.txt"), "i").unwrap();
        std::fs::write(outside.join("secret.txt"), "s").unwrap();

        let pattern = format!("{}/**/*", outside.to_str().unwrap());
        let out = Glob
            .call(
                json!({ "pattern": pattern, "path": ws.to_str().unwrap() }),
                &ctx(&ws),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    !content.contains("secret.txt"),
                    "an absolute pattern must not return paths outside the workspace: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #390: a `..` pattern that resolves back INSIDE the workspace still returns its match.
    ///
    /// The result filter is a scope rule, not a pattern ban: `path` is a subdirectory and the
    /// climb lands on a workspace file, so the match is in scope and must survive.
    #[tokio::test]
    async fn a_climb_that_resolves_inside_the_workspace_still_returns_its_match() {
        let root = crate::scratch::ScratchDir::scratch("jack-glob-reenter");
        let ws = root.join("ws");
        let sub = ws.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(ws.join("x.txt"), "x").unwrap();

        let out = Glob
            .call(
                json!({ "pattern": "../x.txt", "path": sub.to_str().unwrap() }),
                &ctx(&ws),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    content.contains("x.txt"),
                    "a climb that stays inside the workspace must still return its match: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }
}
