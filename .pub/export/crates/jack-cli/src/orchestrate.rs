//! `/orchestrate <args>` — the with-arguments expansion (#177, slice 2).
//!
//! Observed contract (`docs/spec/agents/bundled-commands.md` §4, §5.C; fixture
//! `conformance/fixtures/agents/177-bundled-command-behaviour.txt` §C): after the
//! `<command-message>` / `<command-name>` / `<command-args>` wrapper, the turn carries a second
//! block headed `# Orchestrated Analysis: <args>` with an `*Executed N exploration steps
//! (M successful)*` count and one fenced evidence section per step. The step titles are observed
//! verbatim (`List top-level files`, `Find source files`, `Search for keywords`); the two empty
//! fallbacks (`No files found.`, `No matches found.`) are observed because the capture ran in an
//! empty scratch directory.
//!
//! **Declared divergences** (spec §5.3, not fabricated observations):
//!
//! * The synthesis paragraph is **omitted**. The only captured synthesis line is the instrument
//!   artifact `Synthesis failed (SyntaxError … "event: mes" …)` — the gateway answers with an SSE
//!   stream the sub-call cannot JSON-parse — so the successful synthesis text is unobserved. A
//!   fixed "successful" block would be a green test over fabricated bytes.
//! * The step bodies are **executed against the process cwd**, not replayed from the fixture: the
//!   capture's results are cwd-dependent and were empty. How a non-empty result is *rendered*
//!   (relative paths, `path:line: text` hits, caps) is Jack's own shape and is declared
//!   non-coverage — only the two empty fallbacks above are observed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Files listed by the top-level step before the list is truncated.
const MAX_ENTRIES: usize = 200;
/// Source files reported by the second step before the list is truncated.
const MAX_FILES: usize = 200;
/// Matching lines reported across ALL execute rounds before the output is truncated. Shared, not
/// per-round: a four-round request would otherwise emit four times this many lines while the
/// synthesise phase reported the capped count as if it were the total.
const MAX_MATCHES: usize = 40;
/// Files collected by the walk, bounding both later steps.
const MAX_SCAN_FILES: usize = 2_000;
/// Directory entries visited by the walk (a huge `node_modules`-shaped dir must not hang).
const MAX_WALK_ENTRIES: usize = 50_000;
/// Lines read across all files by the search.
const MAX_SCAN_LINES: usize = 200_000;
/// A matching line is shown up to this many bytes.
const MAX_LINE_BYTES: usize = 200;
/// Depth below the cwd the walk descends.
const MAX_DEPTH: usize = 8;

/// Directories the walk never descends into — build outputs and VCS metadata, not sources.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".cargo",
    ".next",
];

/// File extensions the second step treats as source.
const SOURCE_EXTS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "kt", "kts", "swift", "c",
    "h", "cc", "cpp", "cxx", "hpp", "cs", "rb", "php", "sh", "bash", "zsh", "toml", "json", "yml",
    "yaml", "md",
];

/// Words too common to be useful search keywords; the request's own words are otherwise kept.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "this", "that", "with", "from", "into", "all", "any", "are", "you",
    "your", "has", "have", "was", "were", "not", "but", "can", "will", "its", "our", "out", "use",
    "about", "please", "list", "find", "search", "files", "file", "code", "repo", "document",
];

/// Execute rounds one request may run — one per distinct keyword, bounded (#638).
const MAX_ROUNDS: usize = 4;

/// Build the model-bound block for `/orchestrate <args>` (#177 slice 2, #638).
///
/// `args` is the text after the command name (already trimmed by the dispatcher); `cwd` is the
/// process working directory the steps explore. The work is three named phases:
///
/// 1. **plan** — [`plan`] turns the request into a sorted list of **execute rounds**, one per
///    distinct searchable keyword, capped at [`MAX_ROUNDS`]. A request with no searchable word
///    still plans exactly one round, so the observed three-step shape is preserved.
/// 2. **execute** — the two structural steps (observed) then one search round per planned term.
///    A deep request therefore runs **more than one** execute round; every round searches for
///    real and reports its own hits.
/// 3. **synthesise** — a closing section counting the rounds run and the hits found.
///
/// Only the two step titles, the `Search for keywords` title, the `No files found.` /
/// `No matches found.` fallbacks and the `*Executed N exploration steps*` line shape are observed.
/// The round titles, the extra rounds and the synthesise section are **Jack's own** shape and are
/// declared non-coverage: that synthesis prose was never captured.
pub(crate) fn expand(args: &str, cwd: &Path) -> String {
    // Phase 1 — plan.
    let rounds = plan(args);

    // Phase 2 — execute.
    let (top_body, top_ok) = list_top_level(cwd);
    let (sources, walk_ok) = walk_sources(cwd);
    let find_body = if sources.is_empty() {
        "No files found.".to_string()
    } else {
        render_paths(&sources, cwd)
    };

    let mut sections = vec![
        step("List top-level files", &top_body),
        step("Find source files", &find_body),
    ];
    let mut round_ok: Vec<bool> = Vec::with_capacity(rounds.len());
    let mut hits = 0usize;
    for (index, terms) in rounds.iter().enumerate() {
        let budget = MAX_MATCHES.saturating_sub(hits);
        let (body, found, opened_all) = search_terms(terms, &sources, cwd, budget);
        hits += found;
        round_ok.push(opened_all);
        // Round 1 keeps the observed title; later rounds are named and numbered.
        let title = match terms.first() {
            Some(term) if index > 0 => {
                format!("Search for keywords (round {}: {term})", index + 1)
            }
            _ => "Search for keywords".to_string(),
        };
        sections.push(step(&title, &body));
    }

    // The first round keeps the original rule (scored from the walk when it has nothing to read);
    // any further round is scored only from its own completion.
    let first = completed_steps(top_ok, walk_ok, round_ok[0], sources.len());
    let extra = round_ok[1..].iter().filter(|ok| **ok).count();
    let done = usize::from(first) + extra;
    let total = 2 + rounds.len();

    // Phase 3 — synthesise.
    sections.push(step(
        "Synthesise",
        &format!(
            "{} execute round(s), {hits} match(es) across {} source file(s).",
            rounds.len(),
            sources.len()
        ),
    ));

    format!(
        "<command-message>orchestrate</command-message>\n\
         <command-name>/orchestrate</command-name>\n\
         <command-args>{args}</command-args>\n\
         # Orchestrated Analysis: {args}\n\n\
         *Executed {total} exploration steps ({done} successful)*\n\n\
         {}",
        sections.join("\n\n"),
    )
}

/// The plan phase (#638): the ordered execute rounds for `args`.
///
/// One round per distinct keyword, sorted (`keywords` returns a `BTreeSet`), at most
/// [`MAX_ROUNDS`]. A
/// request with no searchable keyword still plans **one** (empty) round so the observed three-step
/// shape — two structural steps plus a search — is never lost.
fn plan(args: &str) -> Vec<Vec<String>> {
    let mut terms: Vec<Vec<String>> = keywords(args).into_iter().map(|k| vec![k]).collect();
    terms.truncate(MAX_ROUNDS);
    if terms.is_empty() {
        terms.push(Vec::new());
    }
    terms
}

/// One fenced evidence section, in the observed shape (`### <title>` then a fence).
fn step(title: &str, body: &str) -> String {
    format!("### {title}\n```\n{body}\n```")
}

/// Count the steps that completed, one per step, from three distinct flags.
///
/// With no sources the scan had nothing to read, so it is scored from the walk that would have
/// found them — a failed walk is never counted as a successful search. `source_count` is passed
/// as a count rather than a boolean on purpose: an earlier draft took `sources_empty` and the call
/// site handed it `!sources.is_empty()`, which inverted the whole rule and silently scored a
/// deleted cwd as one success. A `usize` cannot be passed backwards.
///
/// This is the seam the flag matrix is pinned against — step failures cannot be provoked portably
/// in CI, where the `test` job runs as root and `chmod 000` does not deny a read.
fn completed_steps(top_ok: bool, walk_ok: bool, search_ok: bool, source_count: usize) -> u8 {
    let search_done = if source_count == 0 {
        walk_ok
    } else {
        search_ok
    };
    u8::from(top_ok) + u8::from(walk_ok) + u8::from(search_done)
}

/// Step 1 — the names directly under `cwd`, sorted; directories carry a trailing `/`.
fn list_top_level(cwd: &Path) -> (String, bool) {
    let entries = match std::fs::read_dir(cwd) {
        Ok(entries) => entries,
        Err(_) => return (String::new(), false),
    };
    let mut names: Vec<String> = Vec::new();
    let mut truncated = false;
    for entry in entries.flatten() {
        if names.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        names.push(if is_dir { format!("{name}/") } else { name });
    }
    names.sort();
    if truncated {
        names.push("...".to_string());
    }
    (names.join("\n"), true)
}

/// Step 2 — source files below `cwd`, sorted and relative; bounded by depth and file count.
fn walk_sources(cwd: &Path) -> (Vec<PathBuf>, bool) {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut visited = 0usize;
    let mut ok = true;
    let mut stack: Vec<(PathBuf, usize)> = vec![(cwd.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                ok = false;
                continue;
            }
        };
        for entry in entries {
            visited += 1;
            if visited > MAX_WALK_ENTRIES || out.len() >= MAX_SCAN_FILES {
                return (finish_sources(out), ok);
            }
            let Ok(entry) = entry else { continue };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if depth < MAX_DEPTH
                    && !name.starts_with('.')
                    && !SKIP_DIRS.contains(&name.as_str())
                {
                    stack.push((path, depth + 1));
                }
            } else if file_type.is_file() && is_source(&path) {
                out.push(path);
            }
        }
    }
    (finish_sources(out), ok)
}

fn finish_sources(mut sources: Vec<PathBuf>) -> Vec<PathBuf> {
    sources.sort();
    sources.truncate(MAX_SCAN_FILES);
    sources
}

fn is_source(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SOURCE_EXTS.contains(&lower.as_str())
}

/// Step 2's body — paths relative to the cwd, at most `MAX_FILES` of them.
fn render_paths(sources: &[PathBuf], cwd: &Path) -> String {
    let mut lines: Vec<String> = sources
        .iter()
        .take(MAX_FILES)
        .map(|p| relative(p, cwd))
        .collect();
    if sources.len() > MAX_FILES {
        lines.push(format!("... ({} more files)", sources.len() - MAX_FILES));
    }
    lines.join("\n")
}

/// One execute round — lines in the discovered sources containing any of `terms`, with the number
/// of hits so the caller can count them for the synthesise phase. `budget` is the SHARED remaining
/// match allowance (see [`MAX_MATCHES`]); the round stops at it so the total stays bounded.
fn search_terms(
    terms: &[String],
    sources: &[PathBuf],
    cwd: &Path,
    budget: usize,
) -> (String, usize, bool) {
    if terms.is_empty() {
        return ("No matches found.".to_string(), 0, true);
    }
    let mut hits: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    let mut opened_all = true;
    'files: for path in sources {
        let Ok(file) = std::fs::File::open(path) else {
            // A file the step could not open leaves the scan incomplete.
            opened_all = false;
            continue;
        };
        let reader = std::io::BufReader::new(file);
        for (index, line) in std::io::BufRead::lines(reader).enumerate() {
            if scanned >= MAX_SCAN_LINES || hits.len() >= budget {
                break 'files;
            }
            scanned += 1;
            // A non-UTF-8 line ends this file's scan; it says nothing about the other files.
            let Ok(line) = line else { break };
            let lower = line.to_ascii_lowercase();
            if terms.iter().any(|k| lower.contains(k)) {
                hits.push(format!(
                    "{}:{}: {}",
                    relative(path, cwd),
                    index + 1,
                    truncate(&line, MAX_LINE_BYTES)
                ));
            }
        }
    }
    let found = hits.len();
    let body = if hits.is_empty() {
        "No matches found.".to_string()
    } else {
        hits.join("\n")
    };
    (body, found, opened_all)
}

/// Lowercased request words of at least three characters, minus stopwords, in stable order.
fn keywords(args: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    for word in args.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let lower = word.to_ascii_lowercase();
        if lower.chars().count() >= 3 && !STOPWORDS.contains(&lower.as_str()) {
            found.insert(lower);
        }
    }
    found.into_iter().collect()
}

fn relative(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// Truncate on a char boundary so the evidence stays valid UTF-8.
fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-orchestrate-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Every step is scored from its own flag, once. The old count summed `walk_ok` twice and
    /// never scored the search, so a failed walk with a successful search still read as a success.
    #[test]
    fn each_step_contributes_its_own_flag_once() {
        // All three complete, files present.
        assert_eq!(completed_steps(true, true, true, 4), 3);
        // The case the old double-count got wrong: walk failed, search still completed.
        assert_eq!(completed_steps(true, false, true, 4), 2);
        // Walk failed and the search found nothing to read.
        assert_eq!(completed_steps(true, false, false, 4), 1);
        // Top-level listing failed but the rest ran.
        assert_eq!(completed_steps(false, true, true, 4), 2);
        // Nothing worked.
        assert_eq!(completed_steps(false, false, false, 4), 0);
    }

    /// An empty cwd has nothing for the search step to read, so it inherits the walk's outcome
    /// rather than claiming a success it could not have had.
    #[test]
    fn an_empty_source_set_scores_the_search_from_the_walk() {
        // The observed empty-cwd case: both scan steps completed, nothing to find.
        assert_eq!(completed_steps(true, true, true, 0), 3);
        // A failed walk leaves the source set empty — it must not read as a successful search.
        assert_eq!(completed_steps(true, false, false, 0), 1);
    }

    /// The wrapper and step headings are the observed bytes; the evidence inside them is what
    /// the steps actually found, and the synthesis paragraph is never emitted.
    #[test]
    fn expansion_wraps_real_step_output_without_a_synthesis_paragraph() {
        let dir = scratch("steps");
        std::fs::write(dir.join("alpha.rs"), "fn main() { /* NEEDLE_TOKEN */ }\n")
            .expect("write alpha");
        std::fs::write(dir.join("notes.txt"), "noise\n").expect("write notes");
        std::fs::create_dir_all(dir.join("sub")).expect("mkdir sub");
        std::fs::write(dir.join("sub/beta.py"), "print('needle_token')\n").expect("write beta");

        let block = expand("find NEEDLE_TOKEN", &dir);

        assert!(
            block.starts_with(
                "<command-message>orchestrate</command-message>\n\
                 <command-name>/orchestrate</command-name>\n\
                 <command-args>find NEEDLE_TOKEN</command-args>\n\
                 # Orchestrated Analysis: find NEEDLE_TOKEN\n\n\
                 *Executed 3 exploration steps (3 successful)*\n\n\
                 ### List top-level files\n```\n"
            ),
            "{block}"
        );
        assert!(block.contains("alpha.rs\nnotes.txt\nsub/"), "{block}");
        assert!(
            block.contains("### Find source files\n```\nalpha.rs\nsub/beta.py\n```"),
            "{block}"
        );
        // Case-insensitive, and the non-source file is not searched.
        assert!(
            block.contains("alpha.rs:1: fn main() { /* NEEDLE_TOKEN */ }"),
            "{block}"
        );
        assert!(
            block.contains("sub/beta.py:1: print('needle_token')"),
            "{block}"
        );
        // Declared non-coverage: no *reference* synthesis prose, and none of the instrument's
        // failure line. Jack's own `Synthesise` heading is present, so the negative is on the
        // observed artifact rather than on the word: "Synthesis" is a prefix of "Synthesise".
        assert!(block.contains("### Synthesise"), "{block}");
        assert!(!block.contains("Synthesis failed"), "{block}");
        assert!(!block.contains("Raw evidence"), "{block}");
        assert!(!block.contains("notes.txt:1:"), "{block}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// In an empty cwd the two observed fallbacks appear byte-for-byte, and the first fence is
    /// empty exactly as the fixture records it.
    #[test]
    fn empty_cwd_matches_the_observed_fallbacks() {
        let dir = scratch("empty");

        let block = expand("list the files in this repo", &dir);

        assert!(
            block.contains("*Executed 3 exploration steps (3 successful)*"),
            "{block}"
        );
        assert!(
            block.contains("### List top-level files\n```\n\n```\n\n### Find source files"),
            "{block}"
        );
        assert!(
            block.contains("### Find source files\n```\nNo files found.\n```"),
            "{block}"
        );
        assert!(
            block.contains("### Search for keywords\n```\nNo matches found.\n```"),
            "{block}"
        );

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// An unreadable directory is a step that did not complete — the count says so instead of
    /// claiming three successes.
    #[test]
    fn an_unreadable_cwd_reduces_the_success_count() {
        let dir = scratch("missing");
        std::fs::remove_dir_all(&dir).expect("remove scratch");

        let block = expand("anything at all", &dir);

        assert!(
            block.contains("*Executed 3 exploration steps (0 successful)*"),
            "{block}"
        );
        assert!(block.contains("No files found."), "{block}");
        assert!(block.contains("No matches found."), "{block}");
    }

    /// A source the search step cannot open is a search that did not complete, and the count
    /// says two rather than three. `File::open` on a path that does not exist fails for any user,
    /// so this holds in CI as root where a permission-based probe would prove nothing.
    #[test]
    fn a_search_that_cannot_open_its_sources_is_scored_incomplete() {
        let dir = scratch("unopenable");
        let unopenable = dir.join("gone.rs");
        let block = {
            let sources = vec![unopenable];
            let terms = vec!["gone".to_string(), "needle".to_string()];
            let (body, found, opened_all) = search_terms(&terms, &sources, &dir, MAX_MATCHES);
            assert!(
                !opened_all,
                "a missing source must not read as a complete scan"
            );
            assert_eq!(found, 0);
            assert_eq!(body, "No matches found.");
            completed_steps(true, true, opened_all, 1)
        };
        assert_eq!(block, 2, "top and walk completed, the search did not");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The whole-block path: the search step never scores a success it did not achieve, and the
    /// rendered count is derived rather than a constant.
    #[test]
    fn a_complete_cwd_reports_all_three_and_the_line_is_derived() {
        let dir = scratch("derived");
        std::fs::write(dir.join("alpha.rs"), "fn needle() {}\n").expect("write alpha");

        let block = expand("find needle", &dir);

        assert!(
            block.contains("*Executed 3 exploration steps (3 successful)*"),
            "{block}"
        );
        assert!(block.contains("alpha.rs:1: fn needle() {}"), "{block}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The wiring, not just the pure count: with nothing to walk and nothing to list, the rendered
    /// line must read zero. An earlier draft passed `!sources.is_empty()` into an empty-set flag,
    /// which inverted the rule and scored this case as one success — the pure tests above still
    /// passed, because they never went through `expand`. This one drives the call site.
    #[test]
    fn a_deleted_cwd_renders_zero_through_the_wiring() {
        let dir = scratch("wiring-gone");
        std::fs::remove_dir_all(&dir).expect("remove scratch");

        let block = expand("find needle", &dir);

        assert!(
            block.contains("*Executed 3 exploration steps (0 successful)*"),
            "{block}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// #638 — the plan phase turns one deep request into one round per searchable word, so a deep
    /// task executes **more than one** round. This is the in-crate half of the acceptance; the
    /// binary witness lives in `tests/slash_dispatch.rs`.
    #[test]
    fn a_deep_request_plans_and_executes_more_than_one_round() {
        let dir = scratch("deep");
        std::fs::write(dir.join("alpha.rs"), "gateway\nprovenance\n").expect("write alpha");

        // Reverse-sorted on purpose: `keywords` returns a `BTreeSet`, so the rounds come out
        // `gateway` then `provenance` whatever order the request used.
        let block = expand("provenance gateway", &dir);

        // Two distinct searchable words, hence two execute rounds. Round 1 keeps the observed
        // title and the second is numbered with its own term.
        assert!(block.contains("### Search for keywords\n"), "{block}");
        assert!(
            block.contains("### Search for keywords (round 2: provenance)"),
            "{block}"
        );
        // Two structural steps + two rounds; the synthesise section is not counted.
        assert!(
            block.contains("*Executed 4 exploration steps (4 successful)*"),
            "{block}"
        );
        assert!(block.contains("2 execute round(s)"), "{block}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A single-word request keeps the observed three-step shape exactly: one round, no numbered
    /// title. The pipeline must not turn a shallow request into a deep one.
    #[test]
    fn a_single_keyword_request_keeps_the_three_step_shape() {
        let dir = scratch("shallow");
        std::fs::write(dir.join("alpha.rs"), "needle\n").expect("write alpha");

        let block = expand("find needle", &dir);

        assert!(
            block.contains("*Executed 3 exploration steps (3 successful)*"),
            "{block}"
        );
        assert!(!block.contains("round 2"), "{block}");
        assert!(block.contains("1 execute round(s)"), "{block}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A request with no searchable word still plans one (empty) round, so the search step and its
    /// observed `No matches found.` fallback never disappear.
    #[test]
    fn a_request_with_no_keyword_still_plans_one_round() {
        assert_eq!(
            plan("list the files in this repo"),
            vec![Vec::<String>::new()]
        );
    }

    /// The plan is bounded, and the bound is applied to the SORTED words, not the written ones: a
    /// very deep request cannot produce an unbounded block.
    #[test]
    fn the_plan_is_capped() {
        // Reverse-sorted input, so this fails if the cap is taken in request order instead.
        let deep = "hotel golf foxtrot echo delta charlie bravo alpha";
        let rounds = plan(deep);
        assert_eq!(rounds.len(), MAX_ROUNDS);
        // Sorted, then capped: the first four alphabetically, never the first four written.
        assert_eq!(rounds[0], vec!["alpha".to_string()]);
        assert_eq!(rounds[MAX_ROUNDS - 1], vec!["delta".to_string()]);
    }
}
