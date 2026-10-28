//! #339: the **per-turn read ledger**.
//!
//! The fold (`jack-dynmem`) keeps only a bounded verbatim window of recent tool rounds. That is
//! right for the context budget, but it means the *oldest* read of a long read-then-write turn
//! leaves the request while the turn is still running — and once the only trace of a read is gone,
//! "I never read that range" becomes true from the model's point of view. The live repro
//! (`#339`, main `f0e3b0af`) read `wire.rs` 1-2093 in six ranged reads, wrote the map, then said
//! it had **not** read 1-350 and re-read 1-350 and 351-700.
//!
//! This module rebuilds a compact record of every read the CURRENT turn made, from the **live
//! transcript** (which the fold never mutates), and renders it as one meta message. The request
//! assembler appends it on folded requests only: below the budget nothing is elided, so there is
//! nothing to reconstruct. Because it is derived on every request, it is refreshed after every
//! read and after every write, and it cannot be folded — it is added after the fold has run.
//!
//! It names file + line ranges, which is the supervisor's option 2 on #339: a faithful summary of
//! the turn's reads, not the read content itself.

use std::collections::HashMap;

use jack_provider::{ContentBlock, Message, Role};
use serde_json::Value;

/// The most distinct files one ledger renders. A turn reading more than this is far beyond the
/// measured workload; the overflow line still states that they were read, so the model never gains
/// a "never read" belief from the cap.
const MAX_FILES: usize = 96;

/// What one read covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    /// A whole-file read (the result carried no line numbers and no window was requested).
    Whole,
    /// A window whose end is unknown (`offset` without a usable result).
    From(usize),
    /// An inclusive 1-based line range.
    Range(usize, usize),
}

#[derive(Debug, Clone)]
struct ReadEntry {
    file: String,
    coverages: Vec<Coverage>,
    written: bool,
}

/// The ledger for the turn in flight, or `None` when the turn has read nothing.
pub(crate) fn ledger_message(messages: &[Message]) -> Option<Message> {
    let text = summary(messages)?;
    Some(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
    })
}

/// Render the ledger text. Public-in-crate for the request assembler's tests.
pub(crate) fn summary(messages: &[Message]) -> Option<String> {
    let start = jack_dynmem::live_ask_index(messages)?;
    let results = result_index(&messages[start..]);
    let mut entries: Vec<ReadEntry> = Vec::new();

    for message in &messages[start..] {
        for block in &message.content {
            let ContentBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            // A failed call is not evidence of a read.
            let result = match results.get(id.as_str()) {
                Some((text, false)) => Some(text.as_str()),
                _ => None,
            };
            if is_read_tool(name) {
                let Some(file) = path_of(input) else { continue };
                let coverage = coverage_of(input, result);
                push(&mut entries, file, coverage);
            } else if is_shell_tool(name) {
                if let Some((file, coverage)) = shell_read(input) {
                    push(&mut entries, file, coverage);
                }
            } else if is_write_tool(name) {
                let written =
                    path_of(input).and_then(|file| entries.iter_mut().find(|e| e.file == file));
                if let Some(entry) = written {
                    entry.written = true;
                }
            }
        }
    }
    if entries.is_empty() {
        return None;
    }
    Some(render(&entries))
}

/// `tool_use_id -> (result text, is_error)` for the turn slice.
fn result_index(messages: &[Message]) -> HashMap<&str, (String, bool)> {
    let mut out = HashMap::new();
    for message in messages {
        for block in &message.content {
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } = block
            {
                out.insert(tool_use_id.as_str(), (tool_result_text(content), *is_error));
            }
        }
    }
    out
}

fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool whose name says it reads a file. The live tool is `Read`; test doubles use `read_file`.
fn is_read_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "read" || name.starts_with("read_") || name.ends_with("_read") || name == "readfile"
}

/// A tool that writes or edits a file — the mark the ledger keeps so a post-write "I never read
/// this" is impossible. `Write` and `Edit` both count; both invalidate the read for *editing*
/// purposes but not as evidence that the read happened.
fn is_write_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("write") || name.contains("edit")
}

/// The shell tools whose commands the ledger understands (`cat`, `sed -n`). The #339 report notes
/// the live run fell back to `cat`/`sed -n '318,576p'` when `Read` refused an out-of-workspace
/// path, so the tracker must cover that shape too.
fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "sh" | "exec" | "run_command"
    )
}

fn path_of(input: &Value) -> Option<String> {
    for key in ["file_path", "path", "file", "notebook_path"] {
        if let Some(path) = input.get(key).and_then(Value::as_str) {
            let path = path.trim();
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

fn coverage_of(input: &Value, result: Option<&str>) -> Coverage {
    if let Some(range) = result.and_then(numbered_range) {
        return Coverage::Range(range.0, range.1);
    }
    let offset = input
        .get("offset")
        .and_then(Value::as_u64)
        .map(|n| n.max(1) as usize);
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    match (offset, limit) {
        (Some(start), Some(limit)) if limit > 0 => Coverage::Range(start, start + limit - 1),
        (Some(start), _) => Coverage::From(start),
        // An unnumbered result with no window is a whole-file read.
        (None, _) => Coverage::Whole,
    }
}

/// The first/last numbered line of a `Read` result (`<n>\t<line>`), the tool's own ruler.
fn numbered_range(text: &str) -> Option<(usize, usize)> {
    let mut first = None;
    let mut last = None;
    for line in text.split('\n') {
        let Some((number, _)) = line.split_once('\t') else {
            continue;
        };
        let Ok(number) = number.trim().parse::<usize>() else {
            continue;
        };
        first.get_or_insert(number);
        last = Some(number);
    }
    Some((first?, last?))
}

fn push(entries: &mut Vec<ReadEntry>, file: String, coverage: Coverage) {
    if let Some(entry) = entries.iter_mut().find(|e| e.file == file) {
        entry.coverages.push(coverage);
    } else {
        entries.push(ReadEntry {
            file,
            coverages: vec![coverage],
            written: false,
        });
    }
}

/// A recognised shell read: `cat FILE`, `sed -n 'A,Bp' FILE`, `head -n N FILE`.
fn shell_read(input: &Value) -> Option<(String, Coverage)> {
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)?;
    let tokens: Vec<String> = command
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '\'' || c == '"').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let program = tokens.first()?.rsplit('/').next()?.to_string();
    match program.as_str() {
        "cat" => {
            let file = tokens.iter().skip(1).find(|t| !t.starts_with('-'))?.clone();
            Some((file, Coverage::Whole))
        }
        "sed" => {
            let script = tokens
                .iter()
                .position(|t| t.ends_with('p') && t.contains(','))?;
            let (a, b) = tokens[script].trim_end_matches('p').split_once(',')?;
            let range = Coverage::Range(a.trim().parse().ok()?, b.trim().parse().ok()?);
            let file = tokens
                .iter()
                .skip(script + 1)
                .find(|t| !t.starts_with('-'))?
                .clone();
            Some((file, range))
        }
        "head" => {
            let count = tokens
                .iter()
                .position(|t| t == "-n")
                .and_then(|i| tokens.get(i + 1))
                .and_then(|n| n.parse::<usize>().ok())?;
            let file = tokens
                .iter()
                .skip(1)
                .find(|t| !t.starts_with('-') && t.parse::<usize>().is_err())?
                .clone();
            Some((file, Coverage::Range(1, count.max(1))))
        }
        _ => None,
    }
}

fn render(entries: &[ReadEntry]) -> String {
    let mut out = String::from(
        "<read-ledger>\n\
         Reads you have already made in THIS turn. Do not read a range again just to check \
         whether you read it — this ledger is that check:\n",
    );
    for entry in entries.iter().take(MAX_FILES) {
        out.push_str("- ");
        out.push_str(&entry.file);
        out.push_str(": ");
        out.push_str(&render_coverage(&entry.coverages));
        if entry.written {
            out.push_str(" (read, then written by you)");
        }
        out.push('\n');
    }
    if entries.len() > MAX_FILES {
        out.push_str(&format!(
            "- (+{} more files, all read earlier this turn)\n",
            entries.len() - MAX_FILES
        ));
    }
    out.push_str("</read-ledger>");
    out
}

fn render_coverage(coverages: &[Coverage]) -> String {
    if coverages.contains(&Coverage::Whole) {
        return "whole file".to_string();
    }
    let mut ranges: Vec<(usize, usize)> = coverages
        .iter()
        .filter_map(|c| match c {
            Coverage::Range(a, b) => Some((*a, *b)),
            _ => None,
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut parts: Vec<String> = merged
        .into_iter()
        .map(|(a, b)| {
            if a == b {
                format!("line {a}")
            } else {
                format!("lines {a}-{b}")
            }
        })
        .collect();
    for coverage in coverages {
        if let Coverage::From(start) = coverage {
            parts.push(format!("from line {start}"));
        }
    }
    if parts.is_empty() {
        "read".to_string()
    } else {
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(role: Role, body: &str, is_meta: bool) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text {
                text: body.to_string(),
            }],
            is_meta,
        }
    }

    fn call(id: &str, name: &str, input: Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            }],
            is_meta: false,
        }
    }

    fn result(id: &str, content: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                content: Value::String(content.to_string()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
        }
    }

    fn numbered(start: usize, end: usize) -> String {
        (start..=end)
            .map(|n| format!("{n}\tline {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn merges_the_ranges_of_a_multi_chunk_read_and_marks_the_write() {
        let messages = vec![
            text(Role::User, "map wire.rs then write it", false),
            call(
                "r1",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1, "limit": 350}),
            ),
            result("r1", &numbered(1, 350)),
            call(
                "r2",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 351, "limit": 350}),
            ),
            result("r2", &numbered(351, 700)),
            call(
                "w1",
                "Write",
                serde_json::json!({"file_path": "/w/wire.rs"}),
            ),
            result("w1", "wrote 33 entries"),
        ];
        let text = summary(&messages).expect("a turn that read has a ledger");
        assert!(
            text.contains("- /w/wire.rs: lines 1-700 (read, then written by you)"),
            "{text}"
        );
    }

    #[test]
    fn a_write_does_not_erase_the_read_that_preceded_it() {
        // The exact live symptom: the oldest chunk is folded away and a later write makes the
        // model say it never read it. The ledger is built from the transcript, not the request.
        let messages = vec![
            text(Role::User, "read six chunks then write", false),
            call(
                "r1",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1, "limit": 350}),
            ),
            result("r1", &numbered(1, 350)),
            call(
                "r2",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 351, "limit": 350}),
            ),
            result("r2", &numbered(351, 700)),
            call(
                "r3",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 701, "limit": 350}),
            ),
            result("r3", &numbered(701, 1050)),
            call(
                "r4",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1051, "limit": 350}),
            ),
            result("r4", &numbered(1051, 1400)),
            call(
                "r5",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1401, "limit": 350}),
            ),
            result("r5", &numbered(1401, 1750)),
            call(
                "r6",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1751, "limit": 343}),
            ),
            result("r6", &numbered(1751, 2093)),
            call(
                "w1",
                "Write",
                serde_json::json!({"file_path": "/w/wire.rs"}),
            ),
            result("w1", "wrote"),
        ];
        let text = summary(&messages).unwrap();
        assert!(text.contains("lines 1-2093"), "{text}");
        assert!(text.contains("written by you"), "{text}");
    }

    #[test]
    fn reads_before_the_live_ask_are_not_this_turn() {
        let messages = vec![
            text(Role::User, "earlier turn", false),
            call("old", "Read", serde_json::json!({"file_path": "/w/old.rs"})),
            result("old", &numbered(1, 10)),
            text(Role::Assistant, "ok", false),
            text(Role::User, "new turn", false),
            call(
                "new",
                "Read",
                serde_json::json!({"file_path": "/w/new.rs", "offset": 1, "limit": 20}),
            ),
            result("new", &numbered(1, 20)),
        ];
        let text = summary(&messages).unwrap();
        assert!(text.contains("/w/new.rs"), "{text}");
        assert!(!text.contains("/w/old.rs"), "{text}");
    }

    #[test]
    fn shell_reads_are_tracked_by_range() {
        let messages = vec![
            text(Role::User, "use sed", false),
            call(
                "s1",
                "Bash",
                serde_json::json!({"command": "sed -n '318,576p' docs/cli.md"}),
            ),
            result("s1", "body"),
            call(
                "c1",
                "Bash",
                serde_json::json!({"command": "cat reports/a.md"}),
            ),
            result("c1", "one\ntwo"),
        ];
        let text = summary(&messages).unwrap();
        assert!(text.contains("docs/cli.md: lines 318-576"), "{text}");
        assert!(text.contains("reports/a.md: whole file"), "{text}");
    }

    #[test]
    fn a_turn_with_no_reads_has_no_ledger() {
        let messages = vec![
            text(Role::User, "just answer", false),
            text(Role::Assistant, "hello", false),
        ];
        assert!(summary(&messages).is_none());
    }

    #[test]
    fn overlapping_ranges_merge() {
        let messages = vec![
            text(Role::User, "read twice", false),
            call(
                "a",
                "Read",
                serde_json::json!({"file_path": "/w/f", "offset": 1, "limit": 350}),
            ),
            result("a", &numbered(1, 350)),
            call(
                "b",
                "Read",
                serde_json::json!({"file_path": "/w/f", "offset": 300, "limit": 100}),
            ),
            result("b", &numbered(300, 399)),
        ];
        let text = summary(&messages).unwrap();
        assert!(text.contains("lines 1-399"), "{text}");
    }
}
