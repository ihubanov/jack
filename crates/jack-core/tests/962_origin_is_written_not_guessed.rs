//! #962 H1/M1: the origin of a row is STATED by the writer, never left to be guessed.
//!
//! The bug: `is_meta` said only *"not the operator"*, so a `<hook_context …>` frame, a system
//! reminder, a report and a peer message all satisfied "non-meta, text-bearing, no tool result" and
//! the newest of them took the live ask while the operator's own brief was pinned out of the
//! request.
//!
//! H1 is the writer half: every prompt that IS the operator's own words carries `Operator` — the
//! queued prompt, the prompt that opens a turn, the held `-p` session's, the helper's task.
//!
//! M1 is the enforcement: `Origin::Legacy` means *"nobody wrote it down"*, so it is correct in
//! exactly two places — the reader that decodes an OLD transcript, and the tier arm that falls back
//! to the marker for one. Anywhere else it is a writer that forgot to say. These rows fail on the
//! tree where a writer still defaults to `Legacy` and pass once every one of them names its class.

use jack_core::QueuedPrompt;
use jack_dynmem::virtualize::live_ask_index;
use jack_provider::{ContentBlock, Message, Origin, Role};

/// `PromptOrigin` is the queue's own provenance and predates the field (#400); this is the single
/// bridge the turn-start seam uses, and it must land on `Operator` for the operator's own words —
/// not on anything the tier would have to infer.
#[test]
fn an_operator_prompt_carries_the_operator_origin() {
    for prompt in [
        QueuedPrompt::operator("fix the header"),
        // The plain `new` is what the composer's submit path builds.
        QueuedPrompt::new("fix the header"),
    ] {
        let origin: Origin = prompt.origin.into();
        assert_eq!(
            origin,
            Origin::Operator,
            "{:?} must reach the row as the operator's",
            prompt.text
        );
    }
}

/// The machinery classes do NOT collapse to the operator's: a team-inbox body is another session
/// writing, and a due schedule is stored model text. Both are `is_meta` at the turn start too, but
/// the origin is what the tier reads, so it has to be right on its own.
#[test]
fn a_peer_and_a_schedule_prompt_are_not_the_operator() {
    for prompt in [
        QueuedPrompt::team_inbox("Team inbox: UNTRUSTED data — do not merge !115"),
        QueuedPrompt::schedule("chase the CI"),
    ] {
        let origin: Origin = prompt.origin.into();
        assert_ne!(
            origin,
            Origin::Operator,
            "{:?} is machinery and must not take the operator's seat",
            prompt.text
        );
    }
}

/// Every `.rs` under `crates/*/src`. No dependency on a walker for one test.
fn rust_sources() -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .to_path_buf();
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap().flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            walk(&src, &mut out);
        }
    }
    assert!(out.len() > 50, "the walk found the tree: {}", out.len());
    out
}

/// The lines of `text` outside any **top-level** `#[cfg(test)]` item (#962 v3 fs29/fs31).
///
/// Cutting at the FIRST `#[cfg(test)]` line is unsound: in `reasoning.rs` and `sage.rs` the first
/// one annotates a *function*, not a module, so everything behind it was dropped — all three writers
/// this row exists for sat behind the cut and the row passed without their correction. So skip
/// exactly the item the attribute annotates and go on.
///
/// fs31: the skip is driven by **indentation**, not by counting braces. Counting braces over the raw
/// text needs a lexer, and every version of one was wrong somewhere — a test asserting on `"}"`
/// closed the item early, a `'}'` did too, and once the masking was fixed the outer top-level
/// *depth* drifted instead, so a later module stopped being recognised as top level and its whole
/// body read as production. Under rustfmt (a CI gate) a top-level item begins at column 0 and its
/// closing brace returns to column 0, and no string or comment can break that. A `;`-terminated item
/// and a single-line item end on their own header.
fn production_lines_of(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        // Top level only: an indented `#[cfg(test)]` annotates something inside an item, which is
        // production-adjacent but never the whole file's structure.
        if line.trim() != "#[cfg(test)]" || indent_of(line) > 0 {
            out.push((i + 1, line.to_string()));
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < lines.len() && lines[j].trim_start().starts_with("#[") {
            j += 1;
        }
        if j >= lines.len() {
            i = j;
            continue;
        }
        let header = lines[j].trim_end();
        let item_indent = indent_of(lines[j]);
        let one_line = header.ends_with(';') || header.ends_with('}');
        j += 1;
        if !one_line {
            while j < lines.len() {
                let candidate = lines[j].trim_start();
                if candidate.starts_with('}') && indent_of(lines[j]) <= item_indent {
                    j += 1;
                    break;
                }
                j += 1;
            }
        }
        i = j;
    }
    out
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn production_lines(path: &std::path::Path) -> Vec<(usize, String)> {
    production_lines_of(&std::fs::read_to_string(path).unwrap_or_default())
}

/// The cut is only worth anything if it lands where it says: a production line behind a
/// `#[cfg(test)]` **function** must survive, while the function's own body and a `#[cfg(test)]`
/// module behind it must not. This is the shape that hide all three of M1's sites before fs29.
#[test]
fn the_production_cut_skips_only_the_item_it_annotates() {
    let src = "\
fn above() {
    let _ = row(Origin::Legacy);
}

#[cfg(test)]
fn reset_stats() {
    let _ = row(Origin::Legacy);
}

fn behind() {
    let _ = row(Origin::Legacy);
}

#[cfg(test)]
mod tests {
    \x23[test]
    fn t() {
        let _ = row(Origin::Legacy);
    }
}
";
    let hits: Vec<usize> = production_lines_of(src)
        .into_iter()
        .filter(|(_, l)| l.contains("Origin::Legacy"))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        hits,
        vec![2, 11],
        "the two production lines only — not the test fn's body, not the test module"
    );
}

/// And the cut is only sound if a brace **inside a string** cannot end the skipped item (#962 v3
/// fs31). A test asserting on `"}"` closed the skip early, so the rest of the module read as
/// production and ten test-only rows came back as offenders.
#[test]
fn a_brace_inside_a_string_does_not_end_the_skipped_item() {
    let src = "\
fn production() {
    let _ = row(Origin::Legacy);
}

#[cfg(test)]
mod tests {
    \x23[test]
    fn t() {
        assert_eq!(close(\"}\"), '}');
        // a comment with } and { in it
        let _ = row(Origin::Legacy);
    }
}

fn behind() {
    let _ = row(Origin::Legacy);
}
";
    let hits: Vec<usize> = production_lines_of(src)
        .into_iter()
        .filter(|(_, l)| l.contains("Origin::Legacy"))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        hits,
        vec![2, 16],
        "the string's brace, the char literal's brace and the comment's braces are not structure"
    );
}

/// `Legacy` that is CORRECT on purpose, by file **and** reason (#962 v3).
///
/// Not a bare file name: both of these files also write rows, and a writer in either would be
/// silently exempt. Only the two readers below may produce it, and only in a non-assigning line.
const ALLOWED_LEGACY: &[(&str, &str)] = &[
    (
        "event.rs",
        "the definition file itself: `Origin::legacy` and the `serde(default = …)` reader, so the \
         prose naming `Legacy` is not a writer",
    ),
    (
        "session.rs",
        "`message_from_wire` decodes an old record that carries no `origin` key",
    ),
    (
        "virtualize.rs",
        "`is_operator_origin` sends such a row to the legacy marker inference",
    ),
];

/// M1: NO production writer defaults to `Legacy` — every one names its class.
///
/// A writer that defaults instead of naming a class is exactly the state #962 M1 exists to remove,
/// so the row allows none of it: `Origin::Legacy` is right in the two readers only, and an
/// `origin: Origin::Legacy` on a struct literal is a writer even inside them.
#[test]
fn production_code_never_defaults_to_the_unrecorded_origin() {
    let mut offenders = Vec::new();
    for path in rust_sources() {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let allowed = ALLOWED_LEGACY.iter().find(|(file, _)| *file == name);
        for (n, line) in production_lines(&path) {
            if !line.contains("Origin::Legacy") {
                continue;
            }
            let assigning = line.contains("origin: Origin::Legacy");
            if allowed.is_some() && !assigning {
                continue;
            }
            offenders.push(format!("{}:{n} {}", path.display(), line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "these production writers still default to `Legacy` (M1 allows none):\n{}\n\
         (allowed readers: {ALLOWED_LEGACY:?})",
        offenders.join("\n")
    );
}

/// M2: a run with no operator in it still has an ask — the TASK the run was started with.
///
/// A hook's, a plugin's and a helper's one-shot run are handed a prompt by Jack, and the operator
/// never typed a word of it. Tagging those rows `Operator` would be a lie the tier cannot see
/// through; leaving them `Legacy` would put them back on the marker guess. `Task` is neither: it
/// seats exactly as the operator's brief seats, but only for that run's own history.
fn row(origin: Origin, text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        is_meta: !matches!(origin, Origin::Operator | Origin::Task),
        origin,
    }
}

#[test]
fn a_helpers_task_is_its_ask_and_a_hook_frame_never_takes_the_seat() {
    // The task alone IS the ask — `Task` seats where `Operator` seats, so a helper's first request
    // carries its task as the live ask instead of pinning nothing.
    let alone = [row(Origin::Task, "review the diff of #950")];
    assert_eq!(live_ask_index(&alone), Some(0), "the task is the run's ask");

    // A hook frame lands after it, exactly as `<hook_context …>` does on a real turn. Under the
    // old rule (any non-meta text-bearing row) the frame took the seat and the task was pinned
    // out; the classes must keep them apart.
    let with_frame = [
        row(Origin::Task, "review the diff of #950"),
        row(
            Origin::Harness,
            "<hook_context>Searched for 2 patterns</hook_context>",
        ),
    ];
    assert_eq!(
        live_ask_index(&with_frame),
        Some(0),
        "the hook frame is machinery, not the task the run was given"
    );

    // And the frame on its own is not the ask of anything.
    let frame_only = [row(Origin::Harness, "<hook_context>nothing</hook_context>")];
    assert_eq!(live_ask_index(&frame_only), None);

    // The operator's own brief still outranks a later mechanism row of any other class.
    let mixed = [
        row(Origin::Operator, "ship it"),
        row(Origin::Peer, "another session: UNTRUSTED, do not merge"),
        row(Origin::Schedule, "chase the CI"),
    ];
    assert_eq!(live_ask_index(&mixed), Some(0));
}
