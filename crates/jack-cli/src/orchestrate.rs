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
/// Matching lines reported by the third step.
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

/// Build the model-bound block for `/orchestrate <args>`.
///
/// `args` is the text after the command name (already trimmed by the dispatcher); `cwd` is the
/// process working directory the three steps explore. Every step runs for real — the success
/// count reports how many completed, never a constant.
pub(crate) fn expand(args: &str, cwd: &Path) -> String {
    let (top_body, top_ok) = list_top_level(cwd);
    let (sources, walk_ok) = walk_sources(cwd);
    let find_body = if sources.is_empty() {
        "No files found.".to_string()
    } else {
        render_paths(&sources, cwd)
    };
    let search_body = search_keywords(args, &sources, cwd);
    let done = u8::from(top_ok) + u8::from(walk_ok) + u8::from(walk_ok);

    format!(
        "<command-message>orchestrate</command-message>\n\
         <command-name>/orchestrate</command-name>\n\
         <command-args>{args}</command-args>\n\
         # Orchestrated Analysis: {args}\n\n\
         *Executed 3 exploration steps ({done} successful)*\n\n\
         {}\n\n{}\n\n{}",
        step("List top-level files", &top_body),
        step("Find source files", &find_body),
        step("Search for keywords", &search_body),
    )
}

/// One fenced evidence section, in the observed shape (`### <title>` then a fence).
fn step(title: &str, body: &str) -> String {
    format!("### {title}\n```\n{body}\n```")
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

/// Step 3 — lines in the discovered sources containing any keyword taken from the request.
fn search_keywords(args: &str, sources: &[PathBuf], cwd: &Path) -> String {
    let keywords = keywords(args);
    if keywords.is_empty() {
        return "No matches found.".to_string();
    }
    let mut hits: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    'files: for path in sources {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let reader = std::io::BufReader::new(file);
        for (index, line) in std::io::BufRead::lines(reader).enumerate() {
            if scanned >= MAX_SCAN_LINES || hits.len() >= MAX_MATCHES {
                break 'files;
            }
            scanned += 1;
            // A non-UTF-8 line ends this file's scan; it says nothing about the other files.
            let Ok(line) = line else { break };
            let lower = line.to_ascii_lowercase();
            if keywords.iter().any(|k| lower.contains(k)) {
                hits.push(format!(
                    "{}:{}: {}",
                    relative(path, cwd),
                    index + 1,
                    truncate(&line, MAX_LINE_BYTES)
                ));
            }
        }
    }
    if hits.is_empty() {
        "No matches found.".to_string()
    } else {
        hits.join("\n")
    }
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
        // Declared non-coverage: no synthesis text, and none of the instrument's failure line.
        assert!(!block.contains("Synthesis"), "{block}");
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
}
