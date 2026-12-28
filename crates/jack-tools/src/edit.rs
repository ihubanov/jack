//! The `Edit` tool (issue #41).
//!
//! Implements `docs/spec/tools/edit-write.md` §1–§2: an exact string replacement, gated by the
//! read-before-edit precondition (the shared [`ReadLedger`](crate::ledger::ReadLedger)). The
//! three error strings and the success string are **byte-exact** (spec §4).
//!
//! ## The licence is the SHOWN RANGE, not the path (#780 note 44197)
//!
//! A prior `Read` of the path is necessary but not sufficient: the `old_string` must also fall
//! inside what that read actually SHOWED, so a 40-line `offset`/`limit` window cannot license a
//! rewrite 5 000 lines away. `Write` is not sharpened this way — it replaces the whole file — and
//! `NotebookEdit` gates on the path alone. The refusal reuses the pinned `NOT_READ` string (from
//! the model's side it is one fact: text it has not been shown) and `--debug` names both the
//! refused line(s) and the ranges that were shown.
//!
//! ## Not byte-pinned here
//!
//! `structuredPatch`'s exact `lines` for multi-hunk edits is un-established (spec §5); a
//! single-hunk best-effort is emitted. `replace_all: true` shape and overlapping matches are
//! open.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::file_history::SessionHistory;
use crate::ledger::{self, CreatedPaths, Entry, License, ReadLedger};
use crate::{Outcome, RefusalKind, Tool, ToolContext};

const NOT_READ: &str =
    "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>";

/// Refused when the file was never read AND a `Read` of it would be refused on scope (#895).
///
/// The not-read refusal is byte-pinned, so this is a second string rather than an edit of it: a
/// call that lands here would be refused identically by `Read`, and "read it first" is therefore
/// advice the model cannot act on. It names the gate that actually stands in the way and the one
/// way to open it that actually opens it — `--add-dir`. The outside-read switch is named only to
/// say what it does NOT do: it widens `Read`/`Grep` and no write path consults it (#680, #381).
/// Reported through the same `--debug` line as its sibling.
pub(crate) const OUT_OF_SCOPE: &str =
    "<tool_use_error>File has not been read yet, and it is outside the session's readable scope \
     (the workspace root and any --add-dir root), so a Read of it was refused and re-reading \
     cannot help. Restart with --add-dir on its directory to read it; --add-dir grants reading \
     only, and the outside-read switch widens Read/Grep, never a write.</tool_use_error>";

/// Whether `Read` would refuse `path` on SCOPE grounds — i.e. whether "read it first" is advice
/// the caller cannot act on (#895).
///
/// [`ToolContext::permits_read`] is the pre-#680 scope rule alone, and on its own it is the wrong
/// test here: it says nothing about the two narrowings `Read` also honours, so a path this session
/// `Bash`-created or one inside its scratch tree would be called out of scope even though a
/// re-`Read` of it succeeds. Those must fall through to the plain not-read refusal.
///
/// The outside-read switch is *not* consulted: `Edit` holds no gate, but with the gate open the
/// `Read` records unconditionally (#889), so a file that reached here unrecorded was not admitted
/// by it. Where the two disagree the OUT_OF_SCOPE advice is merely suboptimal, never wrong — both
/// strings tell the model to widen its launch.
///
/// `pub(crate)` because `Write` refuses an unread out-of-scope file with the SAME string through
/// this same test (#895): the two tools must not drift on what "a Read would refuse it" means.
pub(crate) fn read_would_refuse_scope(
    ctx: &ToolContext,
    created: &CreatedPaths,
    path: &std::path::Path,
) -> bool {
    if ctx.permits_read(path) {
        return false;
    }
    if crate::ledger::created(created, path) {
        return false;
    }
    !ctx.scratch_tmpdir.as_ref().is_some_and(|scratch| {
        crate::canonical_or_self(path).starts_with(crate::canonical_or_self(scratch))
    })
}

/// Refused when the file moved underneath the model after it was read (#887).
///
/// This string is NOT byte-pinned to the reference — the reference has no such gate — so it is
/// Jack's own. It names the remedy (re-read) and says plainly why, because "your edit was applied
/// to something else" is the fact the model needs and cannot infer from a bare refusal.
pub(crate) const STALE: &str =
    "<tool_use_error>File has changed on disk since it was read (an external edit or append). Read \
     it again, then re-apply this change — the text you based it on is no longer what is there.\
     </tool_use_error>";

/// Refuse a `file_path` that carries a `..` component outright (issue #597, belt-and-braces).
///
/// [`crate::write`] and [`crate::edit`] hand the raw path to `std::fs`, whose resolution is the
/// kernel's POSIX one: a `..` AFTER a symlink applies to the link's TARGET, not the link's own
/// name. The write-scope gate (#381) now resolves the path the same way, but the tools are the
/// last line: a `..` component is never needed for a legitimate write (the schema asks for an
/// absolute path), and a path carrying one is the shape of the #597 escape. Refused here so the
/// tool cannot be steered outside by a path the gate allowed.
///
/// `tool` is the tool name for the message; `file_path` is the spelling the caller passed.
pub(crate) fn dotdot_refusal(tool: &str, file_path: &str) -> Option<String> {
    if !std::path::Path::new(file_path)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(format!(
        "<tool_use_error>{tool}: `{file_path}` carries a `..` component. A `..` after a symlink \
         resolves to the link's TARGET, not to the link's own directory, which is how a path can \
         spell itself outside the file the write-scope gate judged (#597). Name the file you mean \
         with an absolute path and no `..` and call again.</tool_use_error>"
    ))
}

/// Whether the path is a format in which entity spelling is the NORM, so the hint would be noise.
fn spells_entities(path: &std::path::Path) -> bool {
    matches!(
        extension(path).as_deref(),
        Some("html" | "htm" | "xml" | "svg" | "md" | "markdown")
    )
}

/// The only formats that REFUSE. A fixed list, not "everything but markup": in a template, a JSX
/// or a data file an entity is legitimate or at least uncertain, so those keep the hint alone. The
/// template families (`.php`, `.tsx`, `.jsx`, `.vue`, `.twig`, `.erb`), `.txt`/`.json`/`.yaml` and a
/// file with no extension therefore never refuse.
const REFUSING_EXTENSIONS: &[&str] = &[
    "rs", "py", "sh", "bash", "zsh", "js", "mjs", "cjs", "ts", "go", "c", "h", "cc", "cpp", "cxx",
    "hpp", "hh", "java", "rb", "cs", "kt", "kts", "swift", "scala", "dart", "lua", "pl", "pm",
    "ex", "exs", "nim", "zig", "groovy", "fs", "r", "jl", "hs", "ml", "clj", "el", "lisp", "scm",
    "vim", "sql",
];

fn extension(path: &std::path::Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

fn refuses_entities(path: &std::path::Path) -> bool {
    extension(path).is_some_and(|e| REFUSING_EXTENSIONS.contains(&e.as_str()))
}

/// Which comment syntax the format knows. Ruled: a comment counts as INSIDE — an apostrophe or an
/// entity in prose is not code — so both are written through with the hint.
#[derive(Clone, Copy, PartialEq)]
enum Comment {
    Slash,
    Hash,
    Block,
}

fn comments_for(path: &std::path::Path) -> &'static [Comment] {
    match extension(path).as_deref() {
        Some(
            "rs" | "js" | "mjs" | "cjs" | "ts" | "go" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp"
            | "hh" | "java" | "cs" | "kt" | "kts" | "swift" | "scala" | "dart" | "zig" | "groovy"
            | "fs" | "jl",
        ) => &[Comment::Slash, Comment::Block],
        Some(
            "py" | "sh" | "bash" | "zsh" | "rb" | "pl" | "pm" | "ex" | "exs" | "nim" | "r" | "el"
            | "lisp" | "scm" | "vim",
        ) => &[Comment::Hash],
        _ => &[],
    }
}

/// The entities #939 knows, with the character each one was probably meant to be.
const ENTITIES: &[(&str, char)] = &[
    ("&amp;", '&'),
    ("&lt;", '<'),
    ("&gt;", '>'),
    ("&quot;", '"'),
];

/// The first entity `new_text` spells that `prior` did not — the one the hint names.
fn first_new_entity(new_text: &str, prior: &str) -> Option<(&'static str, char)> {
    ENTITIES
        .iter()
        .copied()
        .find(|(e, _)| new_text.contains(e) && !prior.contains(e))
}

/// #939: the one gate both tools ask. `None` when the call is written.
///
/// `start` is the scan state at the point `new_text` begins: `None` when it cannot be decided, and
/// the ruling is that an undecidable place is WRITTEN (with the hint), never refused. `Write` always
/// passes `Some(Inner::Code)`; `Edit` derives it from the file text before the `old_string` match.
pub(crate) fn entity_gate(
    new_text: &str,
    prior: &str,
    path: &std::path::Path,
    start: Option<Inner>,
) -> Option<EntityHit> {
    if !refuses_entities(path) || first_new_entity(new_text, prior).is_none() {
        return None;
    }
    entity_in_code(new_text, path, start?)
}

/// #939: ONE advisory line when `new_text` spells an entity the text before it did not.
///
/// This is INDEPENDENT of the gate: the gate refuses an entity in code, but an entity inside a
/// literal, in a template, or at an undecidable place is written — and the hint is the only warning
/// it gets. Only a markup file, where an entity is the norm, gets no line.
///
/// The FIRST new entity wins, so the line stays one line. It never changes the text and never
/// refuses; the write has already happened by the time this is called.
pub(crate) fn entity_hint(new_text: &str, prior: &str, path: &std::path::Path) -> Option<String> {
    if spells_entities(path) {
        return None;
    }
    let (entity, meant) = first_new_entity(new_text, prior)?;
    Some(format!(
        "\nThis text contains `{entity}`: was `{meant}` meant?"
    ))
}

/// Where the scan stands. `Code` is the only state in which an entity is a mistake; every other
/// state is inside something and written through with the hint.
///
/// `Nested` is the inside of a `$( )` or a backtick span within a double-quoted string: everything
/// there is inside the outer literal. The comment and raw states are inside too — a comment is ruled
/// as inside, and an apostrophe in prose must not open a string.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Inner {
    Code,
    Double,
    Single,
    Backtick,
    Nested,
    LineComment,
    BlockComment,
    /// A raw or triple-quoted run: `q` closes it, once `n` of the `fill` char follow.
    RawOpen {
        q: u8,
        fill: u8,
        n: usize,
    },
}

/// The state a `Write` starts in: a whole-file write replaces the file, so its text begins in code.
pub(crate) const CODE: Inner = Inner::Code;

/// One entity found standing in code.
pub(crate) struct EntityHit {
    /// The entity as it was spelled, for the refusal to name.
    entity: &'static str,
    /// The character it probably stood for.
    meant: char,
    /// The line it stood on, clipped, so the model sees its own text.
    line: String,
}

/// The variable that names the recorded #939 case file, read only by the ignored replay test. It
/// lives here and not inside the test module because the self-map scans a file's PRODUCTION region
/// only, so a name spelled solely under `#[cfg(test)]` can never reach it.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CASES_ENV: &str = "JACK_939_CASES";

/// #939: the first entity in `new_text` that stands in CODE.
///
/// The bytes are walked with a quote state, so an entity inside `'…'`, `"…"`, a backtick span or a
/// `$( )` within one is inside a literal and passes. A backslash escapes the next byte inside a
/// literal — including a line-ending one, which is what carries a continued string over a line — but
/// there is no escape in code.
///
/// The format facts the scan needs, resolved ONCE per call: `extension()` allocates, so asking it
/// again for every byte is what made a 1 MB file take 300 ms.
struct Syntax {
    comments: &'static [Comment],
    raw: Raw,
}

/// Which raw run a format opens, if any.
#[derive(PartialEq)]
enum Raw {
    None,
    Py,
    Rs,
}

fn syntax(path: &std::path::Path) -> Syntax {
    let raw = match extension(path).as_deref() {
        Some("py") => Raw::Py,
        Some("rs") => Raw::Rs,
        _ => Raw::None,
    };
    Syntax {
        comments: comments_for(path),
        raw,
    }
}

/// The scan state of `file_text` at byte `until`, walked from CODE (a file begins in code) with the
/// format's own comment syntax. This is how an `Edit` learns where its new text begins: an edit into
/// the middle of a multi-line string, a raw string or a heredoc starts INSIDE it and must not be
/// refused there. A `Write` has no file to walk — it passes [`CODE`] to `entity_gate` instead.
pub(crate) fn state_at(file_text: &str, until: usize, path: &std::path::Path) -> Inner {
    let bytes = file_text.as_bytes();
    let syn = syntax(path);
    let mut inner = Inner::Code;
    let mut i = 0;
    while i < until.min(bytes.len()) {
        match step(bytes, &mut i, inner, &syn) {
            Some(next) => inner = next,
            None => break,
        }
    }
    // A caller only cares whether it is code, and `Nested`/raw/comment all mean "inside".
    inner
}

/// One scanner step: advances `i` by at least one, returns the state the scan goes on in.
fn step(bytes: &[u8], i: &mut usize, inner: Inner, syn: &Syntax) -> Option<Inner> {
    let c = bytes[*i];
    let next = match inner {
        Inner::Code => {
            if let Some((n, block)) = comment_open(bytes, *i, syn) {
                *i += n;
                return Some(if block {
                    Inner::BlockComment
                } else {
                    Inner::LineComment
                });
            }
            // Python triple quotes and Rust raw strings open a run that may cross lines.
            if let Some((skip, q, fill, n)) = raw_open(bytes, *i, syn) {
                *i += skip;
                return Some(Inner::RawOpen { q, fill, n });
            }
            let next = match c {
                b'"' => Inner::Double,
                b'\'' => Inner::Single,
                b'`' => Inner::Backtick,
                _ => Inner::Code,
            };
            *i += 1;
            next
        }
        Inner::RawOpen { q, fill, n } => {
            if c == q
                && bytes.len() - *i > n
                && bytes[*i + 1..*i + 1 + n].iter().all(|b| *b == fill)
            {
                *i += n + 1;
                return Some(Inner::Code);
            }
            *i += 1;
            Inner::RawOpen { q, fill, n }
        }
        Inner::LineComment => {
            *i += 1;
            if c == b'\n' {
                Inner::Code
            } else {
                Inner::LineComment
            }
        }
        Inner::BlockComment => {
            if bytes[*i..].starts_with(b"*/") {
                *i += 2;
                return Some(Inner::Code);
            }
            *i += 1;
            Inner::BlockComment
        }
        // The shell and Rust both know no escape inside single quotes.
        Inner::Single => {
            *i += 1;
            if c == b'\'' {
                Inner::Code
            } else {
                Inner::Single
            }
        }
        // Inside double quotes a backtick is a markdown code span (a doc comment) or a shell
        // substitution: the ruling counts it as inside either way, so it never closes the string.
        Inner::Double => {
            if c == b'\\' {
                *i += 2;
                return Some(inner);
            }
            if bytes[*i..].starts_with(b"$(") {
                *i += 2;
                return Some(Inner::Nested);
            }
            *i += 1;
            if c == b'"' {
                Inner::Code
            } else {
                inner
            }
        }
        Inner::Backtick => {
            if c == b'\\' {
                *i += 2;
                return Some(inner);
            }
            *i += 1;
            if c == b'`' {
                Inner::Code
            } else {
                inner
            }
        }
        Inner::Nested => {
            *i += 1;
            if c == b')' {
                Inner::Double
            } else {
                Inner::Nested
            }
        }
    };
    Some(next)
}

/// The comment opener at `i`, as the bytes it takes and whether it runs over lines.
fn comment_open(bytes: &[u8], i: usize, syn: &Syntax) -> Option<(usize, bool)> {
    let two = cbytes(bytes, i);
    if two == b"//" && syn.comments.contains(&Comment::Slash) {
        return Some((2, false));
    }
    if two == b"/*" && syn.comments.contains(&Comment::Block) {
        return Some((2, true));
    }
    // A one-byte opener: checked against ONE byte, since `#` never fills the two-byte slice.
    if bytes.get(i) == Some(&b'#') && syn.comments.contains(&Comment::Hash) {
        return Some((1, false));
    }
    None
}

fn cbytes(bytes: &[u8], i: usize) -> &[u8] {
    &bytes[i..(i + 2).min(bytes.len())]
}

/// An opener that runs over lines: Python `'''`/`"""` or a Rust `r"…"`/`r#"…"#`.
/// Returns (bytes to skip, closing char, the repeated char that closes it, how many of those).
fn raw_open(bytes: &[u8], i: usize, syn: &Syntax) -> Option<(usize, u8, u8, usize)> {
    match syn.raw {
        Raw::None => None,
        Raw::Py => {
            let q = *bytes.get(i)?;
            if q != b'"' && q != b'\'' {
                return None;
            }
            // Only a TRIPLE is a run; a single quote is the ordinary state.
            if bytes[i..].starts_with(&[q, q, q]) {
                Some((3, q, q, 2))
            } else {
                None
            }
        }
        Raw::Rs => {
            let mut k = i;
            if bytes.get(k) == Some(&b'b') || bytes.get(k) == Some(&b'c') {
                k += 1;
            }
            if bytes.get(k) != Some(&b'r') {
                return None;
            }
            let mut hashes = 0;
            k += 1;
            while bytes.get(k) == Some(&b'#') {
                hashes += 1;
                k += 1;
            }
            (bytes.get(k) == Some(&b'"')).then(|| (k - i + 1, b'"', b'#', hashes))
        }
    }
}

/// Read ONE state step from `text` at the point `new_text` begins: the state a scan would be in
/// after the text before the `old_string` match. `None` when the match is not in the file, which is
/// the undecidable case the ruling writes.
pub(crate) fn start_state(
    file_text: &str,
    old_string: &str,
    path: &std::path::Path,
) -> Option<Inner> {
    let at = file_text.find(old_string)?;
    Some(state_at(file_text, at, path))
}

/// The first entity in `new_text` that stands in CODE, from state `start`.
pub(crate) fn entity_in_code(
    new_text: &str,
    path: &std::path::Path,
    start: Inner,
) -> Option<EntityHit> {
    let bytes = new_text.as_bytes();
    let syn = syntax(path);
    let mut inner = start;
    let mut i = 0;
    while i < bytes.len() {
        if inner == Inner::Code {
            if let Some((entity, meant)) = ENTITIES
                .iter()
                .find(|(entity, _)| bytes[i..].starts_with(entity.as_bytes()))
                .copied()
            {
                let start = new_text[..i].rfind('\n').map_or(0, |n| n + 1);
                let end = new_text[i..].find('\n').map_or(new_text.len(), |n| i + n);
                return Some(EntityHit {
                    entity,
                    meant,
                    line: new_text[start..end].trim().chars().take(160).collect(),
                });
            }
        }
        inner = step(bytes, &mut i, inner, &syn)?;
    }
    None
}

/// The refusal for an entity in code. Names the offending value and the rule, as every refusal does.
pub(crate) fn entity_refusal(tool: &str, hit: &EntityHit) -> String {
    let entity = hit.entity;
    let meant = hit.meant;
    format!(
        "<tool_use_error>{tool}: the new text spells `{entity}` in code, where the raw `{meant}` was \
         probably meant. Anything outside a literal (`'…'`, `\"…\"`, a backtick span, a `$( )` inside \
         one) counts as code and an entity there is written through as those bytes. Nothing was \
         changed yet.\nLine:\n  {}\nSend the same call again unchanged to write it anyway.\
         \n</tool_use_error>",
        hit.line
    )
}

/// #939: the last call refused for an entity, so the same call sent again unchanged can be written.
///
/// Held in the tool behind a mutex rather than derived from the text: "again" is a fact about the
/// call ORDER, and the model that has a reason must never be able to get stuck on this refusal.
pub(crate) type RefusalMemory = std::sync::Arc<std::sync::Mutex<Option<String>>>;

/// The identity of one call for [`RefusalMemory`]: the path, the old text and the new text.
pub(crate) fn entity_fingerprint(path: &std::path::Path, old: &str, new: &str) -> String {
    format!("{}\u{0}{old}\u{0}{new}", path.display())
}

/// Whether `fingerprint` is the call that was just refused, taking the slot either way.
///
/// Returns true when this is the unchanged resend, and clears the memory so a third identical call
/// is refused again — the hatch is a single retry, not a standing exemption.
pub(crate) fn take_resend(memory: &RefusalMemory, fingerprint: &str) -> bool {
    let Ok(mut slot) = memory.lock() else {
        return false;
    };
    if slot.as_deref() == Some(fingerprint) {
        *slot = None;
        return true;
    }
    *slot = Some(fingerprint.to_string());
    false
}

/// Emit the self-diagnosing `--debug` line for a read-before-write refusal (#780).
///
/// The refusal itself is byte-pinned, so the evidence cannot live in it. This names the path the
/// call asked for, its canonical form, and every path the session HAS recorded — so the next report
/// of this class says whether the key differs (a spelling or symlink mismatch), whether the ledger
/// is empty (a reset, or a tracker on another handle), or whether some unrelated file was recorded.
///
/// `pub(crate)` because `Write` and `NotebookEdit` refuse with the same pinned string and must
/// report it the same way.
pub(crate) fn refuse_not_read(ledger: &ReadLedger, path: &std::path::Path) {
    let canonical = path
        .canonicalize()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<uncanonicalisable: {e}>"));
    let recorded = ledger::recorded(ledger);
    // Bounded: a session may have read a whole tree, and one debug line is not a manifest.
    const SHOWN: usize = 24;
    let mut listing: Vec<String> = recorded
        .iter()
        .take(SHOWN)
        .map(|p| p.display().to_string())
        .collect();
    if recorded.len() > SHOWN {
        listing.push(format!("… {} more", recorded.len() - SHOWN));
    }
    let line = format!(
        "Edit/Write refused (not read this session): asked={} canonical={canonical} recorded={} [{}]",
        path.display(),
        recorded.len(),
        listing.join(", ")
    );
    jack_provider::debug::log(&line);
}

/// Emit the `--debug` line for an edit whose match lies OUTSIDE every window that was read of the
/// file (#780 note 44197).
///
/// The refusal is the same byte-pinned `NOT_READ`, because from the model's point of view it is
/// the same fact — the text it wants to replace is text it has not been shown. The line names the
/// line(s) the refused match sits on and the ranges the session WAS shown, so the next report
/// distinguishes a window that was too narrow from a needle straddling its boundary.
///
/// The lookup is written out here rather than added to `ledger::` as a `shown` accessor: the
/// ledger's `entry_for` is private and this change does not open that module. It repeats the
/// canonical-then-textual key rule of `ledger::has` for the same reason `has` does — a read
/// through a symlink and a check through the real path must land on one entry.
fn refuse_unlicensed_match(
    ledger: &ReadLedger,
    path: &std::path::Path,
    content: &str,
    needle: &str,
) {
    let mut lines: Vec<String> = content
        .match_indices(needle)
        .map(|(index, _)| {
            let start = content[..index].matches('\n').count() + 1;
            let end = start + ledger::line_span(needle) - 1;
            if start == end {
                format!("line {start}")
            } else {
                format!("lines {start}-{end}")
            }
        })
        .collect();
    lines.dedup();
    let shown = {
        let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(&target).or_else(|| guard.get(path)) {
            Some(Entry {
                license: License::Whole,
                ..
            }) => "whole file".to_string(),
            Some(Entry {
                license: License::Ranges(ranges),
                ..
            }) => ranges
                .iter()
                .map(|(from, to)| format!("{from}-{to}"))
                .collect::<Vec<_>>()
                .join(", "),
            None => "none".to_string(),
        }
    };
    let line = format!(
        "Edit refused (match outside the read window): path={} match={} shown={shown} — re-Read \
         the range with offset/limit, or read the whole file.",
        path.display(),
        lines.join(", ")
    );
    jack_provider::debug::log(&line);
}

/// Emit the `--debug` line for a stale-file refusal (#887).
///
/// Same reason as [`refuse_not_read`]: the refusal is byte-pinned to a shape, so the evidence of
/// WHICH file and WHAT changed lives in the debug log. Size and mtime are printed for the read-time
/// stamp and the current one, so a report of this class can say whether the gate fired on a real
/// change or on a timestamp that moved for another reason (a checkout, a touch).
///
/// `pub(crate)` for the same reason as its neighbour: `Write` and `NotebookEdit` refuse identically.
pub(crate) fn refuse_stale(path: &std::path::Path) {
    let now = std::fs::metadata(path)
        .map(|m| {
            format!(
                "len={} mtime={:?}",
                m.len(),
                m.modified().ok().map(|t| t
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0))
            )
        })
        .unwrap_or_else(|e| format!("<unstat-able: {e}>"));
    let line = format!(
        "Edit/Write refused (changed on disk since Read): asked={} now={now}",
        path.display()
    );
    jack_provider::debug::log(&line);
}

/// How many lines either side of the place a refusal shows (#976).
const SHOWN_CONTEXT: usize = 20;
/// Character bound on a shown block, so a minified file cannot flood the result.
const SHOWN_MAX_CHARS: usize = 4_000;
/// How many hit lines are listed when the string is not unique.
const SHOWN_HITS: usize = 10;

/// The 1-based line each occurrence of `needle` starts on.
fn hit_lines(content: &str, needle: &str) -> Vec<usize> {
    content
        .match_indices(needle)
        .map(|(index, _)| content[..index].matches('\n').count() + 1)
        .collect()
}

/// The share of the needle a line must agree with before it counts as "close" (#978 point 3).
const NEAR_BAR_PERCENT: usize = 60;

/// How far two lines agree: the run they share at the start plus the run they share at the end.
///
/// A needle is usually one line with a word changed, so a shared prefix/suffix is the signal. The
/// two runs are capped so an identical pair does not score double, and LEADING WHITESPACE is
/// stripped first — re-indentation is not evidence about the place, and counting it made a single
/// shared `}` at the end reach the bar on a line that had nothing else in common.
fn line_agreement(line: &str, needle: &str) -> usize {
    let needle = needle.trim_start();
    let prefix = line
        .trim_start()
        .chars()
        .zip(needle.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let room = needle.chars().count().saturating_sub(prefix);
    prefix
        + line
            .trim_start()
            .chars()
            .rev()
            .zip(needle.chars().rev())
            .take_while(|(a, b)| a == b)
            .count()
            .min(room)
}

/// The line `needle` most nearly spells, comparing LINE BY LINE with no model (#976 case 2).
///
/// `None` (the caller then falls back to the size and the hint to search) unless one line is
/// clearly the place. #978 point 3: a score above zero used to be enough, so one common character
/// counted as "close" and the block landed on an unrelated line. A place now needs
/// [`NEAR_BAR_PERCENT`] of the needle's own first NON-EMPTY line to agree, and it must be the only
/// line that good — a tie is two places, and picking one of them is a guess.
fn nearest_line(lines: &[&str], needle: &str) -> Option<usize> {
    let needle = needle.lines().find(|line| !line.trim().is_empty())?;
    let bar = (needle.trim_start().chars().count() * NEAR_BAR_PERCENT).div_ceil(100);
    let (mut best, mut best_score, mut tied) = (None, 0usize, false);
    for (index, line) in lines.iter().enumerate() {
        let score = line_agreement(line, needle);
        if score > best_score {
            best = Some(index + 1);
            best_score = score;
            tied = false;
        } else if score == best_score && score > 0 {
            tied = true;
        }
    }
    // #978 point 5: not `then_some(best?)`. That form unwraps eagerly, so the answer quietly depends
    // on `best` being a `Some` whenever the score clears the bar. This form cannot unwrap at all.
    if best_score >= bar && !tied {
        best
    } else {
        None
    }
}

/// What the refusal shows instead of sending the model away empty-handed (#976).
///
/// Returns the block and the 1-based line range that was shown, which the caller records as a read
/// — so the part shown IS read in the same sense a `Read` of it would be, and the very same call
/// can be sent again. A range of `0..=0` is the answer to a string that is not unique or occurs
/// nowhere: there the caller records no window, only the file.
fn place_block(content: &str, old_string: &str) -> (String, usize, usize) {
    let lines: Vec<&str> = content.split('\n').collect();
    let hits = hit_lines(content, old_string);
    if hits.len() > 1 {
        let listed = hits
            .iter()
            .take(SHOWN_HITS)
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let more = match hits.len().checked_sub(SHOWN_HITS) {
            Some(rest) if rest > 0 => format!(" (and {rest} more)"),
            _ => String::new(),
        };
        return (
            format!(
                "Nothing was changed yet. The string occurs {} times, at lines {listed}{more} — \
                 give more context to name one of them, or set `replace_all: true`.\n",
                hits.len()
            ),
            0,
            0,
        );
    }
    let found = hits.first().copied();
    let centre = found.or_else(|| nearest_line(&lines, old_string));
    let Some(centre) = centre else {
        // `split` yields a phantom element after a trailing newline, so a 60-line file would be
        // reported to the model as 61 lines. Count what a numbering would actually show.
        let count = if content.ends_with('\n') {
            lines.len().saturating_sub(1)
        } else {
            lines.len()
        };
        let noun = if count == 1 { "line" } else { "lines" };
        return (
            format!(
                "Nothing was changed yet. The string is not in the file, and no line comes close to \
                 it. The file has {count} {noun} — search for the text you mean (Grep), or pass a \
                 shorter anchor.\n"
            ),
            0,
            0,
        );
    };
    let first = centre.saturating_sub(SHOWN_CONTEXT).max(1);
    // `centre` is inside `1..=lines.len()`, so this cannot underflow.
    let last = (centre + SHOWN_CONTEXT).min(lines.len());
    let mut text = String::new();
    // #976 LOW: `shown_to` starts BELOW the first line, so the "at least one line got in" guard is
    // false before anything is emitted. Seeding it to `first` made the guard true on the very first
    // line, so a first line that alone overflows broke out with `text` still empty — and the block
    // then claimed `lines N-N` while showing nothing at all, licensing a line the model never got.
    let mut shown_to = first.saturating_sub(1);
    // #1022: where the needle starts ON the first shown line and how long its part of that line is,
    // in chars, so an over-long line can be clipped AROUND it. Only the first shown line is ever
    // clipped, so only a match on it needs a column. `found` names the occurrence `content.find`
    // finds first, so the two agree.
    let needle_at = found.filter(|line| *line == first).and_then(|_| {
        let byte = content.find(old_string)?;
        let line_start = content[..byte].rfind('\n').map_or(0, |at| at + 1);
        let start = content[line_start..byte].chars().count();
        let span = old_string
            .split('\n')
            .next()
            .map_or(0, |head| head.chars().count());
        Some((start, span))
    });
    // Whether the WHOLE needle stood in the characters actually shown — false when a clip cut into
    // it. Line numbers alone are not enough once a line can be clipped.
    let mut needle_shown = false;
    let mut used = 0usize;
    for (offset, line) in lines[first - 1..last].iter().enumerate() {
        let number = first + offset;
        let rendered = format!("{number}\t{line}\n");
        let over = used + rendered.chars().count() > SHOWN_MAX_CHARS;
        if over && number > first {
            break;
        }
        if over {
            // The first line is shown even alone over the cap, clipped so the block still cannot
            // flood the result: half a line is a place to correct from, an empty claim is not.
            //
            // #1022: clipped AROUND the needle when it lies in THIS line, some text either side and
            // `…` at each cut. A head-only clip puts the cut at a fixed column, so a needle past it
            // is never shown — and the point of #976 is that the model is handed the place it needs.
            let room = SHOWN_MAX_CHARS.saturating_sub(used);
            let prefix = format!("{number}\t");
            let (clipped, matched) = clip_around(line, needle_at, room, prefix.chars().count());
            text.push_str(&prefix);
            text.push_str(&clipped);
            text.push('\n');
            needle_shown = matched;
            used = SHOWN_MAX_CHARS;
        } else {
            used += rendered.chars().count();
            text.push_str(&rendered);
            if number == centre {
                // An unclipped line shows all of it, so the needle part standing in it is whole.
                needle_shown = true;
            }
        }
        shown_to = number;
    }
    // #978 point 2: the promise is kept only where it is true. `found` means the string IS in the
    // file, so sending the same edit again works; a nearest line means it is NOT, and "send it again"
    // there is a loop — the model re-sends bytes that still do not match.
    //
    // #978 point 5: and only when the WHOLE needle was inside what is shown, or the promise would
    // cover lines that were never displayed. A multi-line needle spanning more than the window is
    // shown as a place to correct from, not as something to resend.
    //
    // #1022: `needle_shown` is the second half of the promise once a line can be clipped. Every
    // UNCLIPPED line sets it, and a clipped one answers whether the needle's part of it survived,
    // so the range test alone (which only counts line numbers) can no longer license a match that
    // the clip dropped.
    let needle_lines = old_string.split('\n').count();
    let whole =
        centre >= first && centre + needle_lines.saturating_sub(1) <= shown_to && needle_shown;
    let advice = if found.is_some() && whole {
        "send the same edit again and it will apply"
    } else if found.is_some() {
        "the text is in the file; correct old_string from this place, then send it again"
    } else {
        "the text is not in the file; this is the closest place, correct old_string from it"
    };
    (
        format!(
            "Nothing was changed yet. This is the file as it is now, lines {first}-{shown_to} — \
             {advice}:\n{text}"
        ),
        first,
        shown_to,
    )
}

/// A line cut to fit `room` chars of block, AROUND the needle when it is in this line (#1022).
///
/// Returns the text and whether the WHOLE needle's part of the line survived. Clipping the head off
/// a long line put the cut at a fixed column, so a match past it was dropped from the block while
/// the line it sits on was still recorded as read — the model was licensed to resend text it had
/// never been shown, which is the whole point of #976. So the match is kept and the cut is made
/// before it, `…` marking each side that lost text. A needle too long to fit in the room shows its
/// kept head and answers `false`.
fn clip_around(
    line: &str,
    needle: Option<(usize, usize)>,
    room: usize,
    prefix: usize,
) -> (String, bool) {
    // The room the line's own text gets, after the `N\t` numbering and one char for an ellipsis.
    let room = room.saturating_sub(prefix);
    let chars: Vec<char> = line.chars().collect();
    // `+ 1` for the trailing newline the caller adds.
    if chars.len() < room {
        return (line.to_string(), true);
    }
    let Some((start, span)) = needle else {
        // No column to aim at: the head is all there is to offer.
        let mut cut: String = chars.iter().take(room.saturating_sub(1)).collect();
        cut.push('…');
        return (cut, false);
    };
    if span + 2 > room {
        // The needle itself does not fit: keep its start, from the line's start.
        let mut cut: String = chars.iter().take(room.saturating_sub(2)).collect();
        cut.push('…');
        return (cut, false);
    }
    // Text kept BEFORE the needle: half the spare room, so there is context on that side and the
    // rest after it. Clamped to what precedes the needle.
    let after = room - span - 2;
    let before = (after / 2).min(start);
    let tail = after - before;
    let mut cut = String::new();
    if before < start {
        cut.push('…');
    }
    cut.extend(chars[start - before..start].iter());
    cut.extend(chars[start..start + span].iter());
    let end = (start + span + tail).min(chars.len());
    cut.extend(chars[start + span..end].iter());
    if end < chars.len() {
        cut.push('…');
    }
    (cut, true)
}

/// Refuse with `prefix`, SHOWING the place (#976).
///
/// What was shown is recorded as a read of exactly that range — the same recording a `Read` of the
/// same window makes — so the very call that was refused can be sent again and succeeds. A block
/// that showed no window (the string is not unique, or nothing is near it) records nothing here:
/// the file is already read, and a window would claim more than was shown.
///
/// #978: returns whether a window was shown. The caller picks the outcome shape from it, because
/// the two cases differ in what the result's bytes ARE: a shown window carries file text and must
/// taint, a hit list is entirely jack's own sentence. The refusal class rides the quiet arm anyway,
/// so the recovery steer does not depend on this answer.
fn refuse_showing(
    ledger: &ReadLedger,
    path: &std::path::Path,
    content: &str,
    old_string: &str,
    prefix: &str,
) -> (String, bool) {
    let (block, first, last) = place_block(content, old_string);
    let shown = first > 0 && last >= first;
    if !shown {
        return (format!("{prefix}\n{block}"), false);
    }
    // #978 point 4: the result is bounded AFTER this point, and the bound keeps only the FRONT of an
    // oversized message — so a block big enough to spill loses its tail while every one of its lines
    // has already been recorded as read, licensing text the model never got. The prefix is what
    // grows unbounded (the no-match arm echoes `old_string` whole), so the room left for the block is
    // what the preview has after it. Measured: the block itself is capped by `SHOWN_MAX_CHARS`
    // (4 000), the spill threshold is 64 KiB and its preview 8 KiB — unreachable without a huge echo,
    // which is exactly the case this covers.
    let whole = prefix.len() + 1 + block.len();
    if whole > crate::spill::SPILL_THRESHOLD_BYTES {
        let room = crate::spill::SPILL_PREVIEW_BYTES.saturating_sub(prefix.len() + 1);
        let kept = clip_lines(&block, room);
        // Only lines whose rendering survived are recorded: a partial last line cannot be resent
        // either.
        let lines = kept.matches('\n').count();
        if lines == 0 {
            return (prefix.to_string(), false);
        }
        let kept_to = first + lines - 1;
        ledger::record_lines(ledger, path, first, kept_to);
        return (format!("{prefix}\n{kept}"), true);
    }
    ledger::record_lines(ledger, path, first, last);
    (format!("{prefix}\n{block}"), shown)
}

/// The longest head of `block` that is whole lines and at most `room` BYTES.
///
/// Bytes, because the spill threshold and its preview are byte counts. A cut mid-line would leave
/// half a rendered line, and the half would be recorded as read with the rest of it: only the
/// `\n`-terminated lines that fit are kept, so the cut always falls on a char boundary too.
fn clip_lines(block: &str, room: usize) -> String {
    let mut end = 0;
    let mut used = 0;
    for line in block.split_inclusive('\n') {
        used += line.chars().count();
        if used > room {
            break;
        }
        end += line.len();
    }
    block[..end].to_string()
}

/// #978 point 1: the outcome for a refusal that MAY have shown a place.
///
/// A shown window carries lines of the file, so its bytes are no longer only jack's: the result must
/// taint and be masked exactly as a `Read` of the same window is, which means it may not be
/// `harness_error` (#965 again — a helper's output is not jack's own words). The class travels
/// beside the flag instead, so `tool_failure` still recognises the refusal.
///
/// A refusal that showed nothing (a hit list, "the string occurs 2 times") carries no file text and
/// is entirely jack's own sentence, so it keeps the quiet arm — but it still carries its CLASS,
/// through [`Outcome::harness_refusal`]. Dropping the class with the flag was the bug the
/// non-unique row caught: `place_block` reports `(_, 0, 0)` for a hit list, so the shown arm never
/// ran and `tool_failure` fell back to the text.
fn refusal_outcome(text: String, shown: bool, kind: RefusalKind) -> Outcome {
    if shown {
        Outcome::refuse(text, kind)
    } else {
        Outcome::harness_refusal(text, kind)
    }
}

/// #978 point 4: whether `Read` itself would refuse this file, so a shown block would be a promise
/// the next `Read` cannot keep.
///
/// The same two limits `Read` applies before it loads anything: the inline byte cap and a binary
/// leading block. Scope is checked by the caller (it has the context); these two need only the path.
fn read_would_refuse_limits(path: &std::path::Path) -> bool {
    use std::io::Read as _;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() > crate::scan::READ_MAX_INLINE_BYTES {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut probe = vec![0u8; crate::scan::BINARY_PROBE_BYTES];
    let Ok(read) = file.read(&mut probe) else {
        return false;
    };
    probe.truncate(read);
    crate::scan::is_binary_prefix(&probe)
}

/// #978 point 4: show the place, or fall back to `plain` when `Read` itself would refuse this file.
///
/// Every showing arm goes through here, not only the not-read one: a stale or a no-match refusal on a
/// binary or over-cap file would otherwise display a garbage or half window AND record it as read,
/// promising the next `Read` more than it can renew. Returns the text and whether anything of the file
/// is in it, which is what decides the taint flag.
fn showing_text(
    ledger: &ReadLedger,
    path: &std::path::Path,
    content: &str,
    old_string: &str,
    plain: &str,
) -> (String, bool) {
    if read_would_refuse_limits(path) {
        return (plain.to_string(), false);
    }
    refuse_showing(ledger, path, content, old_string, plain)
}

/// The `Edit` tool.
///
/// The description's line-prefix guidance is **built** from the same flag that decides whether
/// `Read` numbers its output (#304), so the two tools' guidance cannot disagree.
pub struct Edit {
    ledger: ReadLedger,
    /// #680: the session's created-path set — see `Write::with_created`.
    created: CreatedPaths,
    /// The session's file-edit history, if this tool set is wired to one. When present, the file's
    /// pre-edit bytes are captured before the write so `/rewind` can restore it (#232).
    history: Option<Arc<SessionHistory>>,
    description: String,
    /// #939: the last call refused for an entity, so an unchanged resend is written instead.
    entity_memory: RefusalMemory,
}

impl Edit {
    /// An `Edit` tool described for the captured environment.
    ///
    /// Session code builds the tool with [`Self::with_env`] so the description follows the
    /// session's `Read` mode.
    #[must_use]
    pub fn new(ledger: ReadLedger) -> Self {
        Self::with_env(ledger, &crate::description::DescriptionEnv::captured())
    }

    /// An `Edit` tool whose description is rendered for `env`.
    #[must_use]
    pub fn with_env(ledger: ReadLedger, env: &crate::description::DescriptionEnv) -> Self {
        Self {
            ledger,
            created: crate::ledger::new_created(),
            history: None,
            description: crate::description::edit(env),
            entity_memory: RefusalMemory::default(),
        }
    }

    /// Share the entity refusal memory with `Write`, so an unchanged resend is written through
    /// whichever tool sent it (#939).
    #[must_use]
    pub fn with_entity_memory(mut self, memory: RefusalMemory) -> Self {
        self.entity_memory = memory;
        self
    }

    /// Share the session's created-path set (#680).
    #[must_use]
    pub fn with_created(mut self, created: CreatedPaths) -> Self {
        self.created = created;
        self
    }

    /// Attach the session file-edit history, so each edit snapshots the file's pre-edit bytes.
    #[must_use]
    pub fn with_history(mut self, history: Option<Arc<SessionHistory>>) -> Self {
        self.history = history;
        self
    }
}

#[async_trait]
impl Tool for Edit {
    fn name(&self) -> &str {
        "Edit"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["file_path", "old_string", "new_string"],
            "properties": {
                "file_path": { "type": "string", "description": "The absolute path to the file to modify" },
                "old_string": { "type": "string", "description": "The text to replace" },
                "new_string": { "type": "string", "description": "The text to replace it with (must be different from old_string)" },
                "replace_all": { "type": "boolean", "default": false, "description": "Replace all occurrences of old_string (default false)" }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(file_path) = input.get("file_path").and_then(Value::as_str) else {
            return Outcome::error("Edit: missing required `file_path`");
        };
        let Some(old_string) = input.get("old_string").and_then(Value::as_str) else {
            return Outcome::error("Edit: missing required `old_string`");
        };
        let Some(new_string) = input.get("new_string").and_then(Value::as_str) else {
            return Outcome::error("Edit: missing required `new_string`");
        };
        let replace_all = input
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // #597: a `..` component is refused outright, before any `std::fs` call. A `..` after a
        // symlink resolves to the link's TARGET in the kernel, so the raw path must never be
        // handed on; the gate resolves it the same way, and this is the tool's own last line.
        if let Some(refusal) = dotdot_refusal("Edit", file_path) {
            return Outcome::error(refusal);
        }

        // #673: `~` is the running user's home for every file tool, this one included.
        // #381 (PR #574 review M1): a RELATIVE path resolves against the call's `cwd` — the SAME
        // base `Read` uses — so the file the write-scope gate judges and the file this tool edits
        // are never two different files. Before this the raw `PathBuf` went straight to
        // `std::fs::read_to_string`/`std::fs::write`, which resolve against the PROCESS cwd: a
        // different directory for an `isolation: "worktree"` subagent and for any launch whose cwd
        // is not the workspace root.
        let given = crate::home::expand_tilde(&PathBuf::from(file_path));
        let path = if given.is_absolute() {
            given
        } else {
            ctx.cwd.join(given)
        };
        // #504: Jack's own `--debug` evidence log is not something a session may rewrite. Refused
        // with a reason; READING it stays allowed (`Read` never consults this guard). Checked BEFORE
        // the #856 policy guard below: the sink lives inside the config home, so the policy rule
        // also matches it, and the sink's own message is the more specific of the two.
        if let Some(refusal) = crate::debug_sink::refusal_for(&path) {
            return Outcome::error(refusal);
        }
        // #856: Jack's own policy paths. Before the read-first gate on purpose — "read it first" is
        // advice about the model's view of a file it does not own, and the write is refused either
        // way, so the ownership reason must win or it never shows. `guard_denied`, not
        // `harness_error`: no wait-watcher (#813).
        if let Some(refusal) = crate::policy_paths::refusal_for(&path, &ctx.cwd) {
            return Outcome::guard_denied(refusal);
        }
        if !ledger::has(&self.ledger, &path) {
            // #895: name the gate that actually refused. Out of scope, the `Read` itself was
            // refused and "read it first" is advice that cannot work — the old single message sent
            // lanes round a re-read loop that could never break.
            if read_would_refuse_scope(ctx, &self.created, &path) {
                refuse_not_read(&self.ledger, &path);
                // #978 point 4: this refusal SHOWS nothing (the `Read` itself is refused), so it
                // keeps the flag — but it types its class rather than leaving it to be read out of
                // the `OUT_OF_SCOPE` prose. Out-of-scope is the one file refusal with a permission
                // meaning and it is the one a text match is least able to keep straight.
                return Outcome::harness_refusal(OUT_OF_SCOPE, RefusalKind::OutOfScope);
            }
            refuse_not_read(&self.ledger, &path);
            // #976: show the place instead of sending the model away. A file that cannot be read
            // here keeps the plain refusal; the block is only ever an addition to it.
            let (shown, did_show) = match std::fs::read_to_string(&path) {
                Ok(content) => showing_text(&self.ledger, &path, &content, old_string, NOT_READ),
                Err(_) => (NOT_READ.to_string(), false),
            };
            return refusal_outcome(shown, did_show, RefusalKind::NotRead);
        }
        // #460: a generated artifact is evidence of what its own script produces. Refuse the hand
        // edit and name the script — checked here so the `NOT_READ` strings stay byte-pinned.
        if let Some(refusal) = crate::generated::refusal_for(&path, &ctx.workspace_root) {
            return Outcome::error(refusal);
        }
        // #504: Jack's own `--debug` evidence log is not something a session may rewrite. Refused
        // with a reason; READING it stays allowed (`Read` never consults this guard).
        if let Some(refusal) = crate::debug_sink::refusal_for(&path) {
            return Outcome::error(refusal);
        }
        // #887: a file that changed on disk after the read. An append OUTSIDE the licensed read
        // window moves nothing inside it, so the `old_string` below would still match and the patch
        // would land cleanly on content the model never saw. Deliberately last of the three refusal
        // gates: `NOT_READ` (#41) and the `#460`/`#504` reasons are more specific, and a stale
        // generated artifact must still be told to run its script rather than to re-read.
        if !ledger::unchanged(&self.ledger, &path) {
            refuse_stale(&path);
            // #976: the file changed, so show it AS IT IS NOW — that is exactly the re-read the
            // refusal asks for, and recording it also refreshes the stamp, so the same edit can
            // follow at once instead of the model re-reading the wrong part and failing again.
            let (shown, did_show) = match std::fs::read_to_string(&path) {
                Ok(content) => showing_text(&self.ledger, &path, &content, old_string, STALE),
                Err(_) => (STALE.to_string(), false),
            };
            return refusal_outcome(shown, did_show, RefusalKind::Stale);
        }
        let original = match std::fs::read_to_string(&path) {
            Ok(original) => original,
            Err(err) => return Outcome::error(format!("Edit: {file_path}: {err}")),
        };

        // #780 note 44197: a ranged read licenses an edit INSIDE the window it showed, not the file
        // wholesale. Without this an `offset`/`limit` read of 40 lines licensed a rewrite 5 000
        // lines away, in text the model had never seen.
        if !ledger::licenses(&self.ledger, &path, &original, old_string) {
            refuse_unlicensed_match(&self.ledger, &path, &original, old_string);
            // #976: this is the one refusal where the string IS in the file and the model still
            // cannot send it — the match sits outside the range that was read. So "send it again"
            // is wrong here, and showing the place is what makes a CORRECTED resend possible: the
            // shown window is recorded as a read, so the same edit applies once the model has the
            // text from it.
            let (text, did_show) =
                showing_text(&self.ledger, &path, &original, old_string, NOT_READ);
            return refusal_outcome(text, did_show, RefusalKind::NotRead);
        }

        let count = original.matches(old_string).count();
        if count == 0 {
            // #976 case 2: the near line, or the size and the hint to search. The documented
            // `String: <old_string>` echo is kept as the prefix, so what the model already knows
            // this refusal to look like is unchanged and the block is added underneath it.
            let prefix = format!(
                "<tool_use_error>String to replace not found in file.\nString: {old_string}"
            );
            let (text, did_show) =
                showing_text(&self.ledger, &path, &original, old_string, &prefix);
            return refusal_outcome(
                format!("{text}\n</tool_use_error>"),
                did_show,
                RefusalKind::NoMatch,
            );
        }
        if count > 1 && !replace_all {
            // #976 case 3: the hit lines, up to ten, and the two ways on.
            // #978 item 4: through `showing_text` rather than `refuse_showing` directly. Today the
            // multi-hit branch lists line NUMBERS and shows no content, so it is safe either way —
            // but the day it shows a line, the limits gate must already be in front of it, and
            // `refuse_showing` bypasses that gate.
            let (text, did_show) = showing_text(
                &self.ledger,
                &path,
                &original,
                old_string,
                &format!(
                    "<tool_use_error>Found {count} matches of the string to replace, but replace_all is false. \
                     To replace all occurrences, set replace_all to true. To replace only one occurrence, please \
                     provide more context to uniquely identify the intended match.\nString found:"
                ),
            );
            return refusal_outcome(
                format!("{text}</tool_use_error>"),
                did_show,
                RefusalKind::NotUnique,
            );
        }

        // #939: an entity standing in code, where the raw character was probably meant. The state
        // the new text begins in comes from the FILE, up to the match — an edit into the middle of
        // a multi-line string, a raw string or a heredoc starts inside it and must not be refused.
        // Where that cannot be decided (the match is not found) the call is written, with the hint.
        let start = start_state(&original, old_string, &path);
        if let Some(hit) = entity_gate(new_string, old_string, &path, start) {
            let fingerprint = entity_fingerprint(&path, old_string, new_string);
            if !take_resend(&self.entity_memory, &fingerprint) {
                return Outcome::harness_refusal(
                    entity_refusal("Edit", &hit),
                    RefusalKind::EntityOutside,
                );
            }
        }

        let updated = if replace_all {
            original.replace(old_string, new_string)
        } else {
            original.replacen(old_string, new_string, 1)
        };
        // #232: capture the pre-edit bytes for `/rewind` BEFORE the write. The file exists (it was
        // just read), so the snapshot is `Some`; idempotent within the turn.
        if let Some(history) = &self.history {
            history.snapshot(&path, Some(original.as_bytes()));
        }
        if let Err(err) = std::fs::write(&path, &updated) {
            return Outcome::error(format!("Edit: {file_path}: {err}"));
        }
        // #680: the session made this file, so reading it back is not a boundary crossing. The file
        // already existed (it was read above), which is exactly why this record is about *writes*
        // rather than about existence: the session's own edit is the claim.
        crate::ledger::record_created(&self.created, std::slice::from_ref(&path));
        // #887: re-stamp, or this session's OWN write makes the next edit of the file look stale.
        // `restamp`, not `record`: an edit does not show the whole file, so it must not widen the
        // licence to `Whole` — and `rebase` below only shifts `Ranges`, so widening it here would
        // silently disable the rebase and refuse the next edit in the very window that licensed
        // this one (#780 note 44197).
        ledger::restamp(&self.ledger, &path);

        // Best-effort single-hunk patch (exact multi-hunk `lines` are un-pinned, spec §5).
        let line_no = original
            .find(old_string)
            .map(|idx| original[..idx].matches('\n').count() + 1)
            .unwrap_or(1);
        // #780 note 44197: the ranges recorded for this file are the PRE-edit lines, and this edit
        // has just moved every line after it. Shift the record by what changed and license the
        // rewritten text, or the next edit inside the very window that licensed this one is refused
        // "File has not been read yet" — the re-read loop again, one edit later.
        crate::ledger::rebase(
            &self.ledger,
            &path,
            line_no,
            ledger::line_span(old_string),
            ledger::line_span(new_string),
        );
        // #939: advisory only, so it is appended AFTER the write has landed and never refuses.
        let hint = entity_hint(new_string, old_string, &path).unwrap_or_default();
        Outcome::Ok {
            content: format!("The file {file_path} has been updated successfully.{hint}"),
            data: Some(json!({
                "filePath": file_path,
                "oldString": old_string,
                "newString": new_string,
                "originalFile": original,
                "structuredPatch": [{
                    "oldStart": line_no, "oldLines": 1, "newStart": line_no, "newLines": 1,
                    "lines": [format!("-{old_string}"), format!("+{new_string}")]
                }]
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::new_ledger;
    use std::io::Write;

    /// A scratch file this test owns, removed when the test ends — on the panic path too, so a
    /// failing or killed test leaves nothing behind (#644: nothing of ours accumulates on the root
    /// disk). Now the crate-wide guard (#900), whose `Deref`/`AsRef` keep the call sites reading
    /// as a plain path, exactly as the `PathBuf` they used before did.
    use crate::scratch::ScratchFile;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "edit-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn file(name: &str, contents: &str) -> ScratchFile {
        let path = ScratchFile::new(&format!("jack-edit-{name}"));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path
    }

    /// #856: an Edit of the project settings file is refused as a GUARD denial (#813) before the
    /// read-first gate answers, so the ownership reason is the one the model sees.
    #[tokio::test]
    async fn the_project_settings_file_is_refused() {
        let project = std::env::temp_dir().join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        let target = project.join("settings.json");
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "old_string": "a", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("project settings file"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
    }

    /// #856: a private `JACK_CONFIG_DIR` left the operator's real `~/.jack` covered by no arm,
    /// because the guard resolved one home. RED before the fix: this edit went through.
    #[tokio::test]
    async fn the_default_home_is_refused_while_the_config_dir_is_elsewhere() {
        use crate::policy_paths::test_support as support;
        let home = crate::scratch::ScratchDir::scratch("jack-edit-default-home");
        let cfg = crate::scratch::ScratchDir::scratch("jack-edit-default-cfg");
        let _inj = support::Injected::elsewhere(&home, &cfg);
        std::fs::create_dir_all(home.join(".jack")).unwrap();
        let target = home.join(".jack/settings.json");
        std::fs::write(&target, "{}").unwrap();
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "old_string": "a", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("user settings file"), "{reason}");
        // Refused before the read, so the seeded bytes are untouched.
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
    }

    /// #856: the LOCAL layer on the Edit arm, on its own. It was untested here at all, and as a loop
    /// iteration elsewhere in RED it was shadowed by `settings.json` panicking first.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_local_settings_file_is_refused() {
        let _lock = crate::policy_paths::test_support::lock();
        let cfg = crate::scratch::ScratchDir::scratch("jack-edit-policy-local");
        let _env = crate::policy_paths::test_support::ConfigDir::set(&cfg);
        let project = std::env::temp_dir().join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        let target = project.join("settings.local.json");
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "old_string": "a", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("settings.local.json"), "{reason}");
        assert!(reason.contains("project local settings file"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
    }

    /// #856: the user settings file under a `JACK_CONFIG_DIR` — the wrong-file case, on the Edit arm.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_user_settings_file_is_refused_and_is_not_read_first_advice() {
        let _lock = crate::policy_paths::test_support::lock();
        let cfg = crate::scratch::ScratchDir::scratch("jack-edit-policy-cfg");
        let cfg_dir: PathBuf = cfg.to_path_buf();
        let _env = crate::policy_paths::test_support::ConfigDir::set(&cfg_dir);
        let target = cfg_dir.join("settings.json");
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "old_string": "a", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        // The read-first message must NOT be what answered, or the operator note is lost.
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert_ne!(reason, NOT_READ);
        assert!(reason.contains("#856"), "{reason}");
    }

    #[tokio::test]
    async fn edit_without_a_prior_read_is_refused() {
        let path = file("unread", "present\n");
        let edit = Edit::new(new_ledger());
        let out = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(NOT_READ), "{message}"),
            other => panic!("expected Error, got {other:?}"),
        }
        // The file is untouched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "present\n");
    }

    /// A body of `lines` numbered lines, each distinguishable by its number.
    fn numbered(lines: usize) -> String {
        (1..=lines).map(|n| format!("line{n}\n")).collect()
    }

    /// #780 note 44197: the licence is the WINDOW, so an edit inside the range that was read
    /// proceeds. This is the half a long folded session needs — a ranged re-read followed by the
    /// edit it was made for must not be refused.
    #[tokio::test]
    async fn a_ranged_read_licenses_an_edit_inside_its_window() {
        let path = file("in-window", &numbered(60));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 10, 19);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line15\n", "new_string": "CHANGED\n" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("CHANGED\n"));
        assert!(!after.contains("line15\n"));
        assert!(after.contains("line60\n"), "the rest of the file is intact");
    }

    /// The other half: the same window does not license an edit it never showed. Without this a
    /// 10-line window would license a rewrite anywhere in the file, in unseen text.
    #[tokio::test]
    async fn a_ranged_read_refuses_an_edit_outside_its_window() {
        let path = file("out-of-window", &numbered(60));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 10, 19);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line45\n", "new_string": "CHANGED\n" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(NOT_READ), "{message}"),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), numbered(60));
    }

    /// `replace_all` rewrites EVERY occurrence, so all of them must be inside the window: one
    /// match outside it puts unseen text in the rewrite. The in-window match here would pass the
    /// needle test on its own, which is what makes checking only the first one insufficient.
    #[tokio::test]
    async fn replace_all_is_refused_when_one_match_is_outside_the_window() {
        let body: String = (1..=60)
            .map(|n| match n {
                5 | 50 => "marker\n".to_string(),
                other => format!("line{other}\n"),
            })
            .collect();
        let path = file("replace-all-outside", &body);
        let ledger = new_ledger();
        // Lines 1-30 shown: one `marker` (line 5) is inside, the other (line 50) is not.
        ledger::record_lines(&ledger, &path, 1, 30);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "marker", "new_string": "x", "replace_all": true }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(NOT_READ), "{message}"),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }

    /// Ranges ACCUMULATE: a second read of another part of the file widens what may be edited,
    /// so the gate must consult the whole record rather than only the latest window.
    #[tokio::test]
    async fn an_edit_inside_a_second_accumulated_range_is_licensed() {
        let path = file("accumulated", &numbered(60));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 1, 10);
        ledger::record_lines(&ledger, &path, 40, 50);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line45\n", "new_string": "CHANGED\n" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("CHANGED\n"));
    }

    /// #780 note 44197, the loop the fix must not leave behind: the edit SHIFTS the file, so a
    /// second edit inside the same window is only licensed if the recorded range moved with it.
    /// Without the rebase it is the SUCCESS of the first edit that makes the second refuse.
    #[tokio::test]
    async fn a_second_edit_in_the_window_survives_the_first_edit_shifting_it() {
        let path = file("shifted", &numbered(60));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 10, 40);
        let edit = Edit::new(ledger);

        // One line becomes three: every line after it moves down two.
        let first = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line20\n", "new_string": "a\nb\nc\n" }),
                &ctx(),
            )
            .await;
        assert!(matches!(first, Outcome::Ok { .. }), "{first:?}");

        // The window's old last line is now line 42 and must still be licensed.
        let second = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line40\n", "new_string": "Z\n" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(second, Outcome::Ok { .. }),
            "the window moved with the edit and must still license it: {second:?}"
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("Z\n"));
        assert!(!after.contains("line40\n"));

        // …and the line past the shifted window stays refused: the rebase widened nothing.
        let beyond = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line41\n", "new_string": "Q\n" }),
                &ctx(),
            )
            .await;
        assert!(
            !matches!(beyond, Outcome::Ok { .. }),
            "one line past the shifted window is still unlicensed: {beyond:?}"
        );
    }

    /// A needle straddling the window's last line has an END that was never shown, so it is
    /// refused even though it starts inside — the boundary case the range check must catch.
    #[tokio::test]
    async fn a_needle_straddling_the_window_boundary_is_refused() {
        let path = file("boundary", &numbered(20));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 1, 10);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line10\nline11\n", "new_string": "CHANGED\n" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(NOT_READ), "{message}"),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), numbered(20));
    }

    /// A whole-file read is unaffected by the range tightening: any needle is licensed, including
    /// one at the far end of a file far longer than the window that started all this.
    #[tokio::test]
    async fn a_whole_read_licenses_any_needle() {
        let path = file("whole", &numbered(5_000));
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line5000\n", "new_string": "CHANGED\n" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("CHANGED\n"));
        assert!(!after.contains("line5000\n"), "the far end was rewritten");
    }

    #[tokio::test]
    async fn exact_match_after_read_succeeds() {
        let path = file("ok", "present\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let edit = Edit::new(ledger);
        let out = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "now-present" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert_eq!(
                    content,
                    format!("The file {} has been updated successfully.", path.display())
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "now-present\n");
    }

    /// #939 part 2: a new string that spells an entity the old one did not, in a plain-source
    /// file, gets ONE advisory line. Part 1 refuses the first call, so the line rides the unchanged
    /// resend; the text itself is untouched by the hint.
    #[tokio::test]
    async fn an_entity_in_the_new_text_gets_one_advisory_line() {
        let path = file("hint.rs", "let a = 1 + 2;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let edit = Edit::new(ledger);
        let input = json!({ "file_path": path.to_str().unwrap(), "old_string": "1 + 2", "new_string": "a &amp; b" });
        let first = edit.call(input.clone(), &ctx()).await;
        assert_eq!(
            first.refusal(),
            Some(RefusalKind::EntityOutside),
            "part 1 refuses it first: {first:?}"
        );
        let out = edit.call(input, &ctx()).await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("the resend is written: {out:?}");
        };
        assert!(content.contains("was `&` meant?"), "{content}");
        assert_eq!(
            content.lines().count(),
            2,
            "exactly one added line: {content}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "let a = a &amp; b;\n",
            "the text is written as given, the hint changes nothing"
        );
    }

    /// The mirror: text with no entity gets no extra line, so the hint is not permanent noise.
    #[tokio::test]
    async fn a_new_text_without_an_entity_gets_no_line() {
        let path = file("noent.rs", "let a = 1;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "1", "new_string": "2" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("expected Ok, got {out:?}")
        };
        assert_eq!(
            content.as_str(),
            format!("The file {} has been updated successfully.", path.display())
        );
    }

    /// A file that ALREADY spells the entity is where the model meant it, so no line.
    #[tokio::test]
    async fn an_entity_already_in_the_old_text_gets_no_line() {
        let path = file("hadent.rs", "let a = x &amp;&amp; y;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "&amp;&amp;", "new_string": "&amp;&amp; z" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("expected Ok, got {out:?}")
        };
        assert_eq!(
            content.as_str(),
            format!("The file {} has been updated successfully.", path.display())
        );
    }

    /// In HTML/XML/SVG/Markdown an entity is the NORM, so the hint would be noise and stays off.
    #[tokio::test]
    async fn an_entity_in_a_markup_file_gets_no_line() {
        let path = file("page.html", "a\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "a", "new_string": "a &amp; b" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("expected Ok, got {out:?}")
        };
        assert_eq!(
            content.as_str(),
            format!("The file {} has been updated successfully.", path.display())
        );
    }

    /// #895 repro: a real `Read` THROUGH THE TOOL, sharing the ledger, must license the `Edit`.
    ///
    /// The live loop this pins is `Read` (windowed, `offset`/`limit`) → `Edit` refused, repeated
    /// 69 times on one lane. Recording by hand (`ledger::record`) is what every other test here
    /// does, so none of them would catch a `Read` that fails to record on some path.
    #[tokio::test]
    async fn a_real_windowed_read_licenses_the_edit() {
        let path = file("windowed-license", "present\nkeep\nmore\n");
        let ledger = new_ledger();
        let read = crate::Read::new(ledger.clone());
        let out = read
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 1, "limit": 2 }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "read failed: {out:?}");

        let edit = Edit::new(ledger);
        let out = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { .. } => {}
            other => panic!("a read that succeeded must license the edit, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "changed\nkeep\nmore\n"
        );
    }

    /// #895 acceptance: a file dropped from the read set (as a fold does) and then re-`Read` — the
    /// re-read must re-establish the licence, so the `Edit` after it succeeds.
    ///
    /// The dedup is what made this look unfixable: it answers a repeat `Read` with a note instead of
    /// the file, and the fear was that a dedup-answered read no longer counts. It is not a note
    /// delivered in place of the tool call — the tool still runs and still records — so this pins
    /// the property rather than the mechanism.
    #[tokio::test]
    async fn a_reread_after_the_file_leaves_the_read_set_relicenses_the_edit() {
        let path = file("relicensed", "present\n");
        let ledger = new_ledger();
        let read = crate::Read::new(ledger.clone());

        let first = read
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;
        assert!(
            matches!(first, Outcome::Ok { .. }),
            "read failed: {first:?}"
        );
        assert!(ledger::has(&ledger, &path));

        // The fold: the read set loses the file while the transcript keeps the result.
        ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&crate::canonical_or_self(&path));
        assert!(!ledger::has(&ledger, &path), "the fold dropped the entry");

        // The re-read, which in a live session is the call the dedup annotates.
        let again = read
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;
        assert!(
            matches!(again, Outcome::Ok { .. }),
            "re-read failed: {again:?}"
        );
        assert!(
            ledger::has(&ledger, &path),
            "a dedup-answered re-read must record the file again"
        );

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the re-read must license the edit, got {out:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "changed\n");
    }

    /// #212 acceptance: a RANGED re-read after an out-of-band change refreshes the freshness
    /// record, so the edit the model re-read for proceeds.
    ///
    /// The reported BB84 loop: `Write`, a `Bash` python rewrite, then ranged reads at 03:21:59 and
    /// 03:22:32 and a refusal at 03:22:28 and 03:22:56 with IDENTICAL `now=` values. The stamp was
    /// written only by the vacant arm of `record_lines`, so a re-read of an existing entry widened
    /// the licence and left the pre-rewrite stamp in place — the comparison never moved again. The
    /// file is unchanged since the model's LATEST read, which is what the gate claims to measure.
    #[tokio::test]
    async fn a_ranged_reread_after_an_out_of_band_change_licenses_the_edit() {
        let path = file("ranged-restamp", "one\ntwo\nthree\nfour\nfive\n");
        let ledger = new_ledger();
        crate::Read::new(ledger.clone())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;
        assert!(
            ledger::unchanged(&ledger, &path),
            "the fresh read is the baseline"
        );

        // The out-of-band rewrite, as the issue's `python3 -c … write_text(…)` did: same size, so
        // only the mtime can distinguish it — the case the gate exists for. The mtime is then moved
        // forward explicitly because on this filesystem a same-size rewrite lands inside one
        // timestamp tick often enough to be a coin toss (measured: 13 of 20 iterations left it
        // EQUAL), which would make the baseline assertion flaky rather than wrong.
        std::fs::write(&*path, "one\ntwo\nTHREE\nfour\nfive\n").unwrap();
        let moved = std::fs::metadata(&*path).unwrap().modified().unwrap()
            + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&*path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(moved))
            .unwrap();
        assert!(
            !ledger::unchanged(&ledger, &path),
            "the rewrite must read as stale"
        );

        let again = crate::Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 3, "limit": 1 }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(again, Outcome::Ok { .. }),
            "ranged re-read failed: {again:?}"
        );
        assert!(
            ledger::unchanged(&ledger, &path),
            "a ranged re-read must refresh the stamp, or the refusal is permanent"
        );

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "THREE", "new_string": "three" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the ranged re-read must license the edit, got {out:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "one\ntwo\nthree\nfour\nfive\n"
        );
    }

    /// #212 acceptance, the third: a background `rsync` reading the file touches only its atime and
    /// must never trip the gate. The stamp is mtime + size by design, so an atime move is invisible
    /// to it — asserted rather than assumed, because the whole point of the guard is that unrelated
    /// filesystem activity is not what it measures.
    #[tokio::test]
    async fn a_read_only_pass_that_moves_the_atime_does_not_trip_the_guard() {
        let path = file("atime-pass", "present\n");
        let ledger = new_ledger();
        crate::Read::new(ledger.clone())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;

        // A read-only pass: read the bytes back, then push the ATIME a minute forward while leaving
        // mtime and length exactly as they were — the shape of `rsync` walking the tree.
        let _ = std::fs::read_to_string(&*path).unwrap();
        let meta = std::fs::metadata(&*path).unwrap();
        let mtime = meta.modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&*path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
                    .set_modified(mtime),
            )
            .unwrap();
        assert_eq!(
            std::fs::metadata(&*path).unwrap().modified().unwrap(),
            mtime,
            "the pass must not have moved the mtime"
        );
        assert!(
            ledger::unchanged(&ledger, &path),
            "an atime-only pass must not read as stale"
        );

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "an atime-only pass must not block the edit, got {out:?}"
        );
    }

    /// #895 acceptance, the reverse: a file changed on disk since the read is still refused, and
    /// with the STALE reason — the new arm must not swallow it.
    #[tokio::test]
    async fn a_changed_file_still_refuses_with_the_stale_reason() {
        let path = file("changed-reason", "present\n");
        let ledger = new_ledger();
        crate::Read::new(ledger.clone())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx())
            .await;
        std::fs::write(&*path, "present\nexternally appended\n").unwrap();

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(STALE), "{message}"),
            other => panic!("expected the stale refusal, got {other:?}"),
        }
    }

    /// #895 acceptance: an out-of-scope file that was never read refuses with OUT_OF_SCOPE, naming
    /// the real obstacle — a plain "read it first" sends the model round a loop that cannot end.
    #[tokio::test]
    async fn an_unread_out_of_scope_file_names_the_scope_gate() {
        let root = std::env::temp_dir().join(format!("jack-edit-root-{}", std::process::id()));
        let elsewhere = std::env::temp_dir().join(format!("jack-edit-out-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let path = elsewhere.join("notes.md");
        std::fs::write(&path, "present\n").unwrap();

        let mut ctx = ctx();
        ctx.workspace_root = root.clone();
        ctx.cwd = root.clone();
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx,
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(message, OUT_OF_SCOPE),
            other => panic!("expected the out-of-scope refusal, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    /// #895: the arm must not over-fire. A file inside the session's SCRATCH tree was never read
    /// either, but `Read` admits it, so the refusal is the ordinary not-read one.
    #[tokio::test]
    async fn an_unread_scratch_file_still_gets_the_plain_not_read_refusal() {
        let root = std::env::temp_dir().join(format!("jack-edit-sroot-{}", std::process::id()));
        let scratch =
            std::env::temp_dir().join(format!("jack-edit-scratch-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let path = scratch.join("frame.txt");
        std::fs::write(&path, "present\n").unwrap();

        let mut ctx = ctx();
        ctx.workspace_root = root.clone();
        ctx.cwd = root.clone();
        ctx.scratch_tmpdir = Some(scratch.clone());
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx,
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(NOT_READ), "{message}"),
            other => panic!("expected the plain not-read refusal, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// #887: an append OUTSIDE the read window. The `old_string` still matches — the append moved
    /// nothing inside the window — which is exactly why the pre-#887 Edit accepted it and patched
    /// content the model never saw. The append is 5 lines, as in the issue's probe.
    #[tokio::test]
    async fn an_append_outside_the_read_window_is_refused() {
        let path = file("stale-append", "present\nkeep\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        // The external change: appended at the END, so `present` (line 1) is untouched.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&*path)
            .unwrap();
        f.write_all(b"one\ntwo\nthree\nfour\nfive\n").unwrap();
        drop(f);

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(STALE), "{message}"),
            other => panic!("expected the stale refusal, got {other:?}"),
        }
        // Refused means UNWRITTEN: the append is intact and the edit did not land.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "present\nkeep\none\ntwo\nthree\nfour\nfive\n"
        );
    }

    /// The gate must not fire on a file nobody touched: an unchanged file still edits (#887 is a
    /// refusal to add, not a refusal to work).
    #[tokio::test]
    async fn an_unchanged_file_still_edits() {
        let path = file("stale-unchanged", "present\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "changed\n");
    }

    /// The remedy the refusal names actually works: re-`Read` stamps the file again and the same
    /// edit then applies. This is the half that keeps the gate from being a dead end.
    #[tokio::test]
    async fn a_reread_refreshes_the_stamp_and_the_edit_then_works() {
        let path = file("stale-reread", "present\nkeep\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        std::fs::write(&path, "present\nkeep\nappended\n").unwrap();

        // First attempt: stale.
        let out = Edit::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(out, Outcome::Error { .. }),
            "the stale gate must fire first"
        );

        // Re-read, exactly as the message says, then the SAME edit succeeds.
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "changed\nkeep\nappended\n"
        );
    }

    /// The stamp and the staleness survive a **fold**, and this is the reason the ledger is
    /// process-wide rather than a field on the tool: after a transcript fold the agent is rebuilt
    /// and a NEW `Edit` instance is constructed, but the session — and therefore what it has read —
    /// is continuous. A per-tool stamp would forget the read at exactly the moment the model's
    /// context was compacted, and reinstate the bug.
    #[tokio::test]
    async fn the_stamp_survives_a_fold() {
        let path = file("stale-fold", "present\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        std::fs::write(&path, "present\nappended\n").unwrap();

        // The fold: a brand-new tool over the SAME ledger, no state carried on the instance.
        let folded = Edit::new(ledger.clone());
        let out = folded
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.starts_with(STALE), "{message}"),
            other => panic!("a folded tool must still refuse a stale file, got {other:?}"),
        }
    }

    /// A deleted file is stale too: the bytes the model saw are gone, so an edit still has nothing
    /// to land on. (The `old_string` lookup would refuse anyway; this pins the stamp's answer.)
    #[test]
    fn a_deleted_file_is_not_unchanged() {
        let path = file("stale-deleted", "present\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        assert!(
            ledger::unchanged(&ledger, &path),
            "freshly read is unchanged"
        );
        std::fs::remove_file(&*path).unwrap();
        assert!(
            !ledger::unchanged(&ledger, &path),
            "a deleted file is stale"
        );
    }

    /// Adding a line changes the size, and changing the size alone must be enough — the size half
    /// is what catches a real append even where the timestamp cannot be trusted.
    #[test]
    fn the_stamp_catches_a_size_change_on_its_own() {
        let path = file("stale-size", "present\n");
        let ledger = new_ledger();
        // Stamp it while it is one size, then grow it: mtime may or may not differ by the clock,
        // but the length always does.
        ledger::record(&ledger, &path);
        let before = std::fs::read_to_string(&*path).unwrap();
        std::fs::write(&*path, format!("{before}more\n")).unwrap();
        assert!(!ledger::unchanged(&ledger, &path));
    }

    #[tokio::test]
    async fn absent_old_string_fails_the_documented_way() {
        let path = file("absent", "present\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "zzz", "new_string": "y" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                // The documented two lines still lead, so the shape the model already knows this
                // refusal to have is unchanged; #976 adds the place underneath them.
                assert!(
                    message.starts_with(
                        "<tool_use_error>String to replace not found in file.\nString: zzz\n"
                    ),
                    "the documented prefix: {message}"
                );
                assert!(message.ends_with("</tool_use_error>"), "{message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
        // Nothing written.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "present\n");
    }

    #[tokio::test]
    async fn non_unique_without_replace_all_fails() {
        let path = file("dup", "x\nx\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "x", "new_string": "y" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("Found 2 matches"), "{message}");
                assert!(message.contains("replace_all is false"), "{message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn replace_all_replaces_every_occurrence() {
        let path = file("replaceall", "x\nx\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "x", "new_string": "y", "replace_all": true }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "y\ny\n");
    }

    /// #504: an `Edit` of the session's own debug sink is refused with a reason, and the log is
    /// left exactly as it was. `JACK_CONFIG_DIR` is pointed at a scratch tree (see
    /// [`crate::debug_sink::test_config_dir`]) so the target is a file this test owns and the
    /// operator's real `~/.jack/debug` is never touched.
    #[tokio::test]
    async fn a_debug_sink_file_is_refused_and_left_untouched() {
        let sink = crate::debug_sink::test_config_dir().join("debug");
        std::fs::create_dir_all(&sink).unwrap();
        // Guarded, so the file is removed on the panic path too. The sink DIRECTORY is shared by
        // the three #504 tests in this crate and goes on the last release (see
        // [`crate::debug_sink::test_config_dir_release`]).
        let log = ScratchFile::at(sink.join(format!("jack-edit-{}.txt", std::process::id())));
        std::fs::write(&log, "[DEBUG] the record of what this session did\n").unwrap();

        let ledger = new_ledger();
        ledger::record(&ledger, &log);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": log.to_str().unwrap(), "old_string": "record", "new_string": "redacted" }),
                &ctx(),
            )
            .await;

        match out {
            Outcome::Error { message, .. } => {
                assert!(message.starts_with("<tool_use_error>"), "{message}");
                assert!(message.contains("#504"), "{message}");
                assert!(message.contains("READING it is allowed"), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "[DEBUG] the record of what this session did\n" // untouched
        );
        crate::debug_sink::test_config_dir_release();
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte; an edit or re-wrap moves the count.
        assert_eq!(Edit::new(new_ledger()).description().len(), 1_095);
        assert!(Edit::new(new_ledger())
            .description()
            .starts_with("Performs exact string replacements in files."));
    }

    #[test]
    fn description_is_rendered_from_the_session_environment() {
        // #304: the line-prefix guidance follows the flag that decides whether `Read` numbers
        // its output, so the two tools cannot disagree.
        let raw = crate::description::DescriptionEnv {
            line_prefix: false,
            ..crate::description::DescriptionEnv::captured()
        };
        let rendered = Edit::with_env(new_ledger(), &raw);
        assert!(rendered
            .description()
            .contains("without a line-number prefix"));
        assert!(!rendered
            .description()
            .contains("AFTER the line number prefix"));
        assert!(!rendered.description().contains("{{"));
        assert!(Edit::new(new_ledger())
            .description()
            .contains("AFTER the line number prefix"));
    }

    /// #597 belt-and-braces: `Edit` refuses a `..` component itself, before any `std::fs` call,
    /// so a path that would escape the gate through `link/..` never reaches the kernel.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dotdot_component_is_refused_before_the_kernel_sees_it() {
        let ws = crate::scratch::ScratchDir::scratch("jack-edit-597-ws");
        let outside = crate::scratch::ScratchDir::scratch("jack-edit-597-outside");
        let real_dir = outside.join("dir");
        std::fs::create_dir_all(&real_dir).unwrap();
        // The kernel resolves `ws/link/..` to the LINK TARGET's parent (`outside`), NOT to the
        // link's own directory (`outside/dir`), so `<ws>/link/../target.txt` IS `outside/target.txt`
        // — that is the file the call would open, so it is the one to license and assert untouched.
        let outside_file = outside.join("target.txt");
        std::fs::write(&outside_file, "present\n").unwrap();
        std::os::unix::fs::symlink(&real_dir, ws.join("link")).unwrap();

        let target = ws.join("link").join("..").join("target.txt");
        let context = ToolContext {
            workspace_root: ws.to_path_buf(),
            cwd: ws.to_path_buf(),
            ..ctx()
        };
        // License the outside file in the ledger so the refusal can only be the `..` guard, not
        // NOT_READ.
        let ledger = new_ledger();
        ledger::record(&ledger, &outside_file);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": target.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &context,
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.starts_with("<tool_use_error>"), "{message}");
                assert!(
                    message.contains(".."),
                    "the refusal names the `..`: {message}"
                );
                assert!(
                    message.contains("#597"),
                    "the refusal cites the issue: {message}"
                );
            }
            other => panic!("a `..` file_path must be refused, got {other:?}"),
        }
        // The file behind the link is untouched.
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "present\n");

        // An ordinary in-workspace path still works.
        let ok_path = ws.join("ordinary.txt");
        std::fs::write(&ok_path, "present\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &ok_path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": ok_path.to_str().unwrap(), "old_string": "present", "new_string": "changed" }),
                &context,
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(&ok_path).unwrap(), "changed\n");
    }

    /// #976 case 1: an unread file refuses, but SHOWS the place, and the same edit sent again
    /// then works — one call instead of Read-wrong-part-Edit.
    #[tokio::test]
    async fn an_unread_file_shows_the_place_and_the_same_edit_then_applies() {
        let path = file("show-place", &numbered(60));
        let ledger = new_ledger();
        let call = json!({ "file_path": path.to_str().unwrap(), "old_string": "line30\n", "new_string": "CHANGED\n" });
        let out = Edit::new(ledger.clone()).call(call.clone(), &ctx()).await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        assert!(
            message.starts_with(NOT_READ),
            "the rule still leads: {message}"
        );
        assert!(message.contains("Nothing was changed yet"));
        // About 20 lines either side, numbered, and the file itself untouched.
        assert!(message.contains("30\tline30\n"), "{message}");
        assert!(message.contains("10\tline10\n"), "20 above: {message}");
        assert!(message.contains("50\tline50\n"), "20 below: {message}");
        assert!(
            !message.contains("9\tline9\n"),
            "no more than 20: {message}"
        );
        assert_eq!(std::fs::read_to_string(&*path).unwrap(), numbered(60));

        // The shown part counts as read: the very same call now applies.
        let again = Edit::new(ledger).call(call, &ctx()).await;
        assert!(matches!(again, Outcome::Ok { .. }), "{again:?}");
        assert!(std::fs::read_to_string(&*path)
            .unwrap()
            .contains("CHANGED\n"));
    }

    /// The shown block is bounded, so a minified file cannot flood the result.
    #[tokio::test]
    async fn the_shown_place_is_bounded_in_characters() {
        let wide = format!("{}\n", "x".repeat(200_000));
        let path = file("show-wide", &format!("{wide}anchor\n{wide}"));
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "anchor", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        assert!(
            message.chars().count() < SHOWN_MAX_CHARS + 400,
            "bounded, got {} characters",
            message.chars().count()
        );
    }

    /// #976 LOW: a first shown line that alone overflows the window. `shown_to` started as `first`,
    /// so the cap broke on the very first line with `text` still empty while the block still claimed
    /// `lines N-N` — the model was told "this is the file as it is now, lines N-N" and handed no
    /// line, and the line was licensed as read anyway. Reachable on exactly the files a place is
    /// hardest to find in: minified, generated, or a `centre` that lands on one huge line.
    #[tokio::test]
    async fn a_first_line_over_the_cap_is_still_shown_and_does_not_claim_an_empty_window() {
        // The reported shape: the matching line is itself over the cap. `anchor` sits early in it so
        // it survives the clip.
        let line = format!("anchor{}", "x".repeat(5_000));
        let path = file("show-long-first", &format!("{line}\n"));
        let ledger = new_ledger();

        let out = Edit::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "anchor", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        // It must not claim a window and then show nothing.
        assert!(message.contains("lines 1-1"), "the window: {message}");
        assert!(
            message.contains("1\tanchor"),
            "the claimed line must be IN the block, not only named: {}",
            &message[..message.len().min(300)]
        );
        // Clipped, so one unbounded line still cannot flood the result.
        assert!(
            message.chars().count() < SHOWN_MAX_CHARS + 400,
            "bounded, got {} characters",
            message.chars().count()
        );
        // The needle was shown, so it is licensed for real: the same call applies now.
        let again = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "anchor", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(matches!(again, Outcome::Ok { .. }), "{again:?}");
    }

    /// The other half of the same shape: the match sits LATER than the one line the cap allows, so
    /// it is not licensed and the block must stop promising a resend and send the model to correct
    /// from what it was shown instead.
    #[tokio::test]
    async fn a_match_past_the_one_shown_line_is_not_promised_to_apply() {
        let long = |n: usize| format!("line{n}{}\n", "x".repeat(5_000));
        let content: String = (1..=60).map(long).collect();
        let path = file("show-long-past", &content);

        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line30", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        let head = format!("10\tline10{}", "x".repeat(40));
        assert!(message.contains(&head), "line 10 is shown: {message}");
        let second = format!("11\tline11{}", "x".repeat(40));
        assert!(!message.contains(&second), "and only line 10: {message}");
        assert!(
            !message.contains("send the same edit again and it will apply"),
            "line 30 was never shown: {message}"
        );
        assert!(
            message.contains("correct old_string from this place"),
            "{message}"
        );
    }

    /// #1022: a match at character 4500 of a 5000-character line is SHOWN, and licensed because it
    /// was. The head-only clip cut at the cap, so the match never reached the block while the line
    /// it sat on was recorded as read — the model was told to resend text it had never been given,
    /// which is the very thing #976 exists to stop.
    #[tokio::test]
    async fn a_match_far_down_one_long_line_is_shown_and_then_applies() {
        // The match sits at 4500, well past the 4000 cap, with text either side of it.
        let line = format!("{}anchor{}", "x".repeat(4_500), "y".repeat(3_000));
        let path = file("show-deep-match", &format!("{line}\n"));
        let ledger = new_ledger();
        let out = Edit::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "anchor", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        // `…` is multi-byte, so the head is cut by chars, not bytes.
        let shown: String = message.chars().take(SHOWN_MAX_CHARS + 400).collect();
        assert!(shown.contains("anchor"), "the match itself is shown");
        // Clipped from BOTH sides, which is what tells a cut-around from a cut-at-the-cap.
        assert!(shown.contains("1\t…"), "the cut before the match is marked");
        assert!(
            shown.contains("…\n"),
            "and the cut after it — the tail past the match is dropped"
        );
        assert!(
            message.chars().count() < SHOWN_MAX_CHARS + 400,
            "still bounded, got {} characters",
            message.chars().count()
        );
        // Shown whole, so the same call really does work now.
        let again = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "anchor", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(matches!(again, Outcome::Ok { .. }), "{again:?}");
    }

    /// #1022, the other side: an `old_string` LONGER than the window cannot be shown whole however
    /// the clip is aimed, so the line it sits on must not license a resend.
    #[tokio::test]
    async fn a_needle_longer_than_the_window_is_not_promised_to_apply() {
        let needle = "z".repeat(SHOWN_MAX_CHARS + 2_000);
        let path = file("show-needle-over-window", &format!("{needle}\n"));
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": needle, "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        assert!(
            !message.contains("send the same edit again and it will apply"),
            "only part of it was shown"
        );
        assert!(
            message.contains("correct old_string from this place"),
            "{message}"
        );
        assert!(
            message.chars().count() < SHOWN_MAX_CHARS + 2_500,
            "bounded, got {} characters",
            message.chars().count()
        );
    }

    /// Control for the rows above: an ordinary short-line file still shows its window whole, so the
    /// fix cannot be "always clip to one line".
    #[tokio::test]
    async fn an_ordinary_file_still_shows_its_window_whole() {
        let path = file("show-ordinary", &numbered(60));
        let ledger = new_ledger();
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line30", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        assert!(message.contains("10\tline10\n"), "20 above: {message}");
        assert!(message.contains("50\tline50\n"), "20 below: {message}");
        assert!(
            message.contains("lines 10-50"),
            "the whole window: {message}"
        );
        assert!(
            message.chars().count() < SHOWN_MAX_CHARS,
            "short lines all fit under the cap, got {}",
            message.chars().count()
        );
    }

    /// #976 case 2: the string is not in the file — the nearest line is shown, and with no near
    /// line at all the size and the hint to search are given instead.
    #[tokio::test]
    async fn a_string_that_is_not_in_the_file_shows_the_nearest_line_or_the_size() {
        let path = file("show-near", &numbered(60));
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line30X", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-found refusal");
        };
        assert!(message.contains("30\tline30\n"), "the near line: {message}");

        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "zzzzzzzzzz", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-found refusal");
        };
        assert!(message.contains("60 lines"), "the size: {message}");
        assert!(message.contains("Grep"), "the hint to search: {message}");
    }

    /// #976 case 3: more than one hit lists the hit lines, at most ten, and names the two ways on.
    #[tokio::test]
    async fn several_hits_list_their_lines_up_to_ten() {
        let path = file("show-hits", "present\npresent\npresent\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the non-unique refusal");
        };
        assert!(message.contains("3 times"), "{message}");
        assert!(message.contains("1, 2, 3"), "every hit line: {message}");
        assert!(message.contains("replace_all"), "the way on: {message}");

        // Twelve hits: ten listed, the rest counted.
        let many: String = (0..12).map(|_| "present\n").collect();
        let path = file("show-hits-many", &many);
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the non-unique refusal");
        };
        assert!(message.contains("10"), "ten listed: {message}");
        assert!(
            message.contains("and 2 more"),
            "the rest counted: {message}"
        );
    }

    /// #976 case 4: out of scope the rule of WHO may read is unchanged — today's text, and no
    /// content, because a Read of it would be refused too.
    #[tokio::test]
    async fn an_out_of_scope_refusal_still_shows_no_content() {
        let root = std::env::temp_dir().join(format!("jack-edit-s976-{}", std::process::id()));
        let elsewhere = std::env::temp_dir().join(format!("jack-edit-o976-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let path = elsewhere.join("notes.md");
        std::fs::write(&path, "present\n").unwrap();

        let mut ctx = ctx();
        ctx.workspace_root = root.clone();
        ctx.cwd = root.clone();
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "b" }),
                &ctx,
            )
            .await;
        let Outcome::Error { ref message, .. } = out else {
            panic!("expected the out-of-scope refusal");
        };
        assert!(message.contains(OUT_OF_SCOPE), "{message}");
        // #978: the class is TYPED here, so it survives the prose being reworded and does not need
        // a text match to be recognised. `Write` types the same one (:146).
        assert_eq!(out.refusal(), Some(RefusalKind::OutOfScope), "{out:?}");
        assert!(
            !message.contains("Nothing was changed yet"),
            "no content out of scope: {message}"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    /// #978 point 1: a refusal that SHOWED a place is not jack's own text any more — it carries
    /// lines of the file — so it may not be `harness_authored`, and the refusal class must travel
    /// in `refusal` instead or the recovery steer loses it.
    ///
    /// RED before the fix: all four returned `Outcome::harness_error`, which stamps `true`, so the
    /// block was scrubbed of taint and classified by a text path that only runs for jack's words.
    #[tokio::test]
    async fn a_showing_refusal_is_not_harness_authored_and_keeps_its_class() {
        let path = file("show-typed", &numbered(60));
        let cases = [
            // not read at all
            (
                new_ledger(),
                "line30\n",
                RefusalKind::NotRead,
                "an unread file",
            ),
            // read, but the string is not in it
            (new_ledger(), "line30X\n", RefusalKind::NoMatch, "no match"),
            // read, string occurs twice without `replace_all`
            (
                new_ledger(),
                "line30\n",
                RefusalKind::NotUnique,
                "not unique",
            ),
        ];
        for (ledger, old, kind, what) in cases {
            let ledger = if matches!(kind, RefusalKind::NotRead) {
                ledger
            } else if matches!(kind, RefusalKind::NotUnique) {
                let twice = file("show-typed-dup", "line30\nline30\n");
                ledger::record(&ledger, &twice);
                let out = Edit::new(ledger.clone())
                    .call(
                        json!({ "file_path": twice.to_str().unwrap(), "old_string": old, "new_string": "b" }),
                        &ctx(),
                    )
                    .await;
                assert_eq!(out.refusal(), Some(kind), "{what}: {out:?}");
                // A hit list is line numbers only — no file text — so this arm stays quiet and
                // the class rides `refusal` instead of the flag.
                assert!(
                    out.is_harness_authored(),
                    "{what} showed no file text, so jack wrote every byte: {out:?}"
                );
                continue;
            } else {
                ledger::record(&ledger, &path);
                ledger
            };
            let out = Edit::new(ledger)
                .call(
                    json!({ "file_path": path.to_str().unwrap(), "old_string": old, "new_string": "b" }),
                    &ctx(),
                )
                .await;
            assert_eq!(out.refusal(), Some(kind), "{what}: {out:?}");
            assert!(!out.is_harness_authored(), "{what} must taint: {out:?}");
        }
    }

    /// #978 point 1, the other half: a refusal that showed NOTHING is entirely jack's own sentence,
    /// so it keeps `harness_authored` and the quiet arm.
    #[tokio::test]
    async fn a_refusal_that_showed_nothing_stays_harness_authored() {
        // A one-line file: no window to show on a miss, so no block comes back.
        let path = file("show-plain", "only\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "absent\n", "new_string": "b" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_harness_authored(),
            "nothing was shown, so jack wrote every byte: {out:?}"
        );
    }

    /// #978 point 2: the promise "send the same edit again" belongs to a string that IS in the
    /// file. On a nearest-line guess it is a loop — the model re-sends bytes that still miss.
    #[tokio::test]
    async fn the_resend_promise_is_made_only_where_the_string_is_in_the_file() {
        let path = file("promise", &numbered(60));

        // A string that IS present: the promise holds.
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 1, 10);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line30\n", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the refusal");
        };
        assert!(
            message.contains("send the same edit again and it will apply"),
            "{message}"
        );

        // A string that is NOT present, shown by nearest line: no promise.
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 1, 10);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "line30X\n", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the refusal");
        };
        assert!(
            !message.contains("send the same edit again and it will apply"),
            "a nearest line is not a match: {message}"
        );
        assert!(message.contains("not in the file"), "{message}");
    }

    /// #978 point 5: and it is not promised when the window CUTS the needle — the promise would
    /// cover lines that were never shown. A 60-line needle in a 100-line file is wider than the
    /// shown block, so only its start is visible.
    #[tokio::test]
    async fn a_needle_wider_than_the_window_is_not_promised_to_apply() {
        let path = file("promise-wide", &numbered(100));
        let ledger = new_ledger();
        ledger::record_lines(&ledger, &path, 1, 20);
        let wide: String = (5..=64).map(|n| format!("line{n}\n")).collect();
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": wide, "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the refusal");
        };
        assert!(
            !message.contains("send the same edit again and it will apply"),
            "the needle is wider than the shown window: {message}"
        );
        assert!(
            message.contains("correct old_string from this place"),
            "{message}"
        );
    }

    /// #978 point 3: a line sharing one character is not "close". The bar is a share of the
    /// needle, so `zzzc` no longer lands on a line that only ends in the same letter.
    #[tokio::test]
    async fn one_shared_character_is_not_close_enough() {
        let path = file("near-bar", "abc\nsomething else\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "zzzc", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the refusal");
        };
        assert!(
            message.contains("no line comes close"),
            "one shared letter is not close: {message}"
        );

        // The positive side of the same bar: three of four characters do agree, so it IS shown.
        let path = file("near-bar-hit", "abcd\nelsewhere\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "abcX", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the refusal");
        };
        assert!(message.contains("1\tabcd\n"), "close enough: {message}");
    }

    /// #978 point 4: a file `Read` itself would refuse keeps the plain refusal, because a block
    /// here is a promise the next `Read` cannot renew. Two limits, the same ones `Read` applies.
    #[tokio::test]
    async fn a_file_read_itself_refuses_gets_no_block() {
        // A binary leading block: `Read` answers with an image/binary stub instead of text.
        let path = file("unreadable-bin", "present\n\0binary\n");
        let out = Edit::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "present", "new_string": "b" }),
                &ctx(),
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("expected the not-read refusal");
        };
        assert!(message.starts_with(NOT_READ), "{message}");
        assert!(
            !message.contains("Nothing was changed yet"),
            "no block for a binary file: {message}"
        );

        // The two limit tests themselves, so the over-cap arm is covered without a 16 MiB fixture.
        assert!(read_would_refuse_limits(&path), "a NUL byte is binary");
        let text = file("unreadable-txt", "present\n");
        assert!(!read_would_refuse_limits(&text), "plain text is readable");
    }

    /// #939 part 1, shape 1 — the shape the measurement found most: an entity standing in ORDINARY
    /// CODE of a `.rs` file. Refused, with its own typed kind, naming the offending value and the
    /// rule, showing the model's own line, and nothing written.
    #[tokio::test]
    async fn an_entity_in_code_is_refused_with_its_own_kind() {
        let path = file("refuse-code.rs", "let a = 1 + 2;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "1 + 2", "new_string": "a &amp; b" }),
                &ctx(),
            )
            .await;
        assert_eq!(out.refusal(), Some(RefusalKind::EntityOutside), "{out:?}");
        let Outcome::Error { message, .. } = &out else {
            panic!("expected the refusal, got {out:?}");
        };
        assert!(message.contains("`&amp;`"), "names the value: {message}");
        assert!(
            message.contains("raw `&`"),
            "names what was meant: {message}"
        );
        assert!(message.contains("a &amp; b"), "shows the line: {message}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "let a = 1 + 2;\n",
            "nothing was written"
        );
    }

    /// #939 condition 2: the SAME call sent again UNCHANGED is written, so a model that insists for
    /// a reason can never get stuck. The hint rides on that write, once. The memory is a single
    /// retry and not a standing exemption, so a third identical call is refused again.
    #[tokio::test]
    async fn the_same_refused_call_sent_again_unchanged_is_written() {
        let path = file("resend.rs", "let a = 1 + 2;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let edit = Edit::new(ledger);
        let input = json!({ "file_path": path.to_str().unwrap(), "old_string": "1 + 2", "new_string": "a &amp; b" });

        let first = edit.call(input.clone(), &ctx()).await;
        assert_eq!(
            first.refusal(),
            Some(RefusalKind::EntityOutside),
            "{first:?}"
        );

        let second = edit.call(input.clone(), &ctx()).await;
        let Outcome::Ok { content, .. } = &second else {
            panic!("the unchanged resend must be written: {second:?}");
        };
        assert!(
            content.contains("was `&` meant?"),
            "and says why: {content}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "let a = a &amp; b;\n"
        );

        // A different call now, so the memory must not carry over: the anchor is one the second
        // write left behind, and the new text spells another entity.
        let third = edit
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "b;", "new_string": "b &amp; c;" }),
                &ctx(),
            )
            .await;
        assert_eq!(
            third.refusal(),
            Some(RefusalKind::EntityOutside),
            "one retry, not an exemption: {third:?}"
        );
    }

    /// #939 shapes 2-5 — every place an entity is INSIDE a literal, so it is written through
    /// untouched. Each row is a whole new string, so its opening quote is part of the text.
    #[tokio::test]
    async fn an_entity_inside_a_literal_is_written() {
        let rows = [
            ("single", "echo 'a &amp; b'\n"),
            ("double", "echo \"a &amp; b\"\n"),
            ("backtick", "echo `a &amp; b`\n"),
            // inside `$( )` within double quotes is still inside, even its own code
            ("nested", "echo \"x $(a &amp; b)\"\n"),
            // a literal run on over the line by a trailing bare backslash keeps going
            ("continued", "x = \"abc \\\n&amp; z\"\n"),
        ];
        for (name, new_text) in rows {
            let path = file(&format!("inside-{name}.rs"), "PLACEHOLDER");
            let ledger = new_ledger();
            ledger::record(&ledger, &path);
            let out = Edit::new(ledger)
                .call(
                    json!({ "file_path": path.to_str().unwrap(), "old_string": "PLACEHOLDER", "new_string": new_text }),
                    &ctx(),
                )
                .await;
            assert!(
                matches!(out, Outcome::Ok { .. }),
                "{name}: an entity inside a literal must not refuse: {out:?}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), new_text, "{name}");
        }
    }

    /// Fault 1: the start state comes from the FILE, not from a hard-coded `Code`. An edit landing
    /// in the middle of a multi-line string is inside one and must be written through.
    #[tokio::test]
    async fn an_edit_inside_a_multi_line_string_is_written() {
        let body = "fn f() {\n    let s = \"one\n    two\n    three\";\n}\n";
        let path = file("mid-string.rs", body);
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "    two", "new_string": "    four &amp; five" }),
                &ctx(),
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "inside a multi-line string is inside: {out:?}"
        );
    }

    /// Fault 1, the other side: the same entity in CODE is still refused, so reading the start state
    /// did not simply switch the gate off.
    #[tokio::test]
    async fn an_entity_in_code_after_a_closed_string_is_still_refused() {
        let body = "fn f() {\n    let s = \"x\";\n    let a = 1 + 2;\n}\n";
        let path = file("after-string.rs", body);
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "1 + 2", "new_string": "a &amp; b" }),
                &ctx(),
            )
            .await;
        assert_eq!(out.refusal(), Some(RefusalKind::EntityOutside), "{out:?}");
    }

    /// Fault 1, undecidable: the `old_string` is not in the file, so the start cannot be read and the
    /// call is WRITTEN — with the hint, which is the only warning it gets.
    ///
    /// Rowed on the two functions directly rather than through `Edit::call`: an `old_string` absent
    /// from the file fails with "String to replace not found" before the entity rule is ever asked,
    /// so this state cannot be driven through the tool. `None` and an unmatched `prior` are that
    /// shape: the gate declines and the hint carries the warning.
    #[test]
    fn an_undecidable_start_gives_no_entity_gate_but_the_entity_hint() {
        let path = std::path::Path::new("undecidable.rs");
        assert!(
            entity_gate("a &amp; b", "1 + 2", path, None).is_none(),
            "an unreadable start is written rather than refused"
        );
        let hint = entity_hint("a &amp; b", "1 + 2", path).expect("the hint is the only warning");
        assert!(hint.contains("was `&` meant?"), "with the hint: {hint}");
    }

    /// Fault 2: only the fixed source list refuses. In each of these an entity is right or at least
    /// uncertain, so the call is written and only carries the hint.
    #[tokio::test]
    async fn a_non_source_extension_is_written_with_the_hint() {
        let rows = [
            ("page.php", "a &amp; b"),
            ("view.tsx", "a &amp; b"),
            ("view.jsx", "a &amp; b"),
            ("page.vue", "a &amp; b"),
            ("data.json", "{\"a\": \"&amp;\"}"),
            ("conf.yaml", "k: &amp;"),
            ("notes.txt", "a &amp; b"),
            ("noext", "a &amp; b"),
        ];
        for (name, content) in rows {
            let path = file(name, "PLACEHOLDER");
            let ledger = new_ledger();
            ledger::record(&ledger, &path);
            let out = Edit::new(ledger)
                .call(
                    json!({ "file_path": path.to_str().unwrap(), "old_string": "PLACEHOLDER", "new_string": content }),
                    &ctx(),
                )
                .await;
            let Outcome::Ok { content: msg, .. } = &out else {
                panic!("{name}: a non-source extension is written: {out:?}");
            };
            assert!(
                msg.contains("was `&` meant?"),
                "{name}: and still gets the hint: {msg}"
            );
        }
    }

    /// Fault 3: a comment counts as INSIDE, so an entity in prose is written — and so is an
    /// apostrophe there, which must not open a string.
    #[tokio::test]
    async fn an_entity_in_a_comment_is_written() {
        let rows = [
            ("line-rs", "comments.rs", "// a &amp; b\n"),
            ("block-rs", "blocks.rs", "/* a &amp; b */\n"),
            ("hash-py", "hash.py", "# a &amp; b\n"),
            (
                "apostrophe",
                "apos.rs",
                "// the operator's `cd` &amp; cwd\n",
            ),
        ];
        for (name, file_name, new_text) in rows {
            let path = file(file_name, "PLACEHOLDER");
            let ledger = new_ledger();
            ledger::record(&ledger, &path);
            let out = Edit::new(ledger)
                .call(
                    json!({ "file_path": path.to_str().unwrap(), "old_string": "PLACEHOLDER", "new_string": new_text }),
                    &ctx(),
                )
                .await;
            assert!(
                matches!(out, Outcome::Ok { .. }),
                "{name}: a comment is inside: {out:?}"
            );
        }
    }

    /// Fault 3, said plainly: the scanner knows `//`, `/* */` and `#` and nothing else, so a Rust
    /// LIFETIME (`'a`) opens a single-quote state that only closes at the next apostrophe. It
    /// therefore MISSES — the call is written and the hint is the only warning — and this row pins
    /// that this is a miss and not a refusal.
    #[tokio::test]
    async fn a_lifetime_makes_the_scan_miss_and_the_call_is_still_written() {
        let path = file("lifetime.rs", "fn f<'a>(s: &'a str) {}\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "fn f<'a>", "new_string": "fn f<'a, 'b>(\"x &amp; y\")" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("a miss is a write, never a refusal: {out:?}");
        };
        assert!(content.contains("was `&` meant?"), "{content}");
    }

    /// Fault 4: the hint is NOT the gate. An entity inside a literal is written, and that write
    /// still carries the warning.
    #[tokio::test]
    async fn an_entity_inside_a_literal_still_gets_the_hint() {
        let path = file("hint-literal.rs", "PLACEHOLDER");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "PLACEHOLDER", "new_string": "echo 'a &amp; b'\n" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("inside a literal is written: {out:?}");
        };
        assert!(content.contains("was `&` meant?"), "{content}");
    }

    /// Fault 5: a run that opens a raw/triple/template string and crosses lines is inside.
    #[tokio::test]
    async fn an_entity_inside_a_raw_or_triple_string_is_written() {
        let rows = [
            ("rust-raw", "raw.rs", "let s = r\"one\ntwo &amp; three\";\n"),
            (
                "rust-hashes",
                "hashes.rs",
                "let s = r#\"one\ntwo &amp; three\"#;\n",
            ),
            (
                "py-triple",
                "triple.py",
                "s = \"\"\"one\ntwo &amp; three\"\"\"\n",
            ),
            (
                "py-triple-single",
                "triple2.py",
                "s = '''one\ntwo &amp; three'''\n",
            ),
            (
                "js-template",
                "template.ts",
                "const s = `one\ntwo &amp; three`;\n",
            ),
        ];
        for (name, file_name, new_text) in rows {
            let path = file(file_name, "PLACEHOLDER");
            let ledger = new_ledger();
            ledger::record(&ledger, &path);
            let out = Edit::new(ledger)
                .call(
                    json!({ "file_path": path.to_str().unwrap(), "old_string": "PLACEHOLDER", "new_string": new_text }),
                    &ctx(),
                )
                .await;
            assert!(
                matches!(out, Outcome::Ok { .. }),
                "{name}: a raw run is inside: {out:?}"
            );
        }
    }

    /// Fault 6: the measurement, with THIS code. The 100 cases stay on the machine; each row of the
    /// file is `refused<TAB>start<TAB>new_text` (start empty = undecidable) and the test replays it
    /// through the real gate. Ignored by default, since it needs the file.
    ///
    /// `JACK_939_CASES=<file> cargo test -p jack-tools --lib the_case_file -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs JACK_939_CASES"]
    async fn the_case_file_is_replayed_through_the_gate() {
        let Ok(cases) = std::env::var(CASES_ENV) else {
            panic!("set {CASES_ENV} to the case file");
        };
        let text = std::fs::read_to_string(&cases).unwrap();
        let (mut wrong, mut refused, mut total) = (0, 0, 0);
        for (n, row) in text.lines().enumerate() {
            let mut f = row.split('\t');
            let (Some(expect), Some(start), Some(new)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            total += 1;
            let path = std::path::Path::new("case.rs");
            let from = match start {
                "code" => Some(Inner::Code),
                "double" => Some(Inner::Double),
                "single" => Some(Inner::Single),
                "backtick" => Some(Inner::Backtick),
                _ => None,
            };
            let got = entity_gate(new, "", path, from).is_some();
            if got {
                refused += 1;
            }
            if (got && expect != "refuse") || (!got && expect == "refuse") {
                wrong += 1;
                println!("{:03} WRONG expect={expect} start={start} {new}", n + 1);
                if wrong > 1 {
                    break;
                }
            }
        }
        println!("cases {total}: refuse {refused}, wrong {wrong}");
        assert!(wrong <= 1, "{wrong} wrong of {total}");
    }

    /// The scan must be linear and must always ADVANCE. The endless loop that froze a real session
    /// was a branch that returned without raising `i`; these rows pin the awkward shapes and a time
    /// limit, so a spin or a re-walk shows up here instead of at an operator's Edit.
    fn timed(name: &str, new_text: &str, start: Inner, path: &std::path::Path) {
        let began = std::time::Instant::now();
        let _ = entity_in_code(new_text, path, start);
        // A `start_state` walk as well, which is what `Edit` runs before the scan.
        if let Some(at) = new_text.find('\n') {
            let _ = state_at(new_text, at, path);
        }
        let took = began.elapsed();
        assert!(
            took < std::time::Duration::from_millis(200),
            "{name}: {took:?} is over the 200 ms limit"
        );
    }

    #[test]
    fn the_scan_stays_linear_on_a_megabyte_of_quotes() {
        let text = "\"".repeat(1024 * 1024);
        timed(
            "all quotes",
            &text,
            Inner::Code,
            std::path::Path::new("big.rs"),
        );
    }

    #[test]
    fn the_scan_stays_linear_on_a_megabyte_of_multibyte_text() {
        // 3-byte characters, so every index is a byte and some land mid-character.
        let text = "ä".repeat(350_000);
        timed(
            "multibyte",
            &text,
            Inner::Code,
            std::path::Path::new("big.rs"),
        );
    }

    #[test]
    fn a_text_ending_in_a_backslash_ends_the_walk() {
        let text = format!("{}\\", "\"x".repeat(500_000));
        timed(
            "trailing backslash",
            &text,
            Inner::Double,
            std::path::Path::new("big.rs"),
        );
        timed(
            "trailing backslash, code",
            &text,
            Inner::Code,
            std::path::Path::new("big.rs"),
        );
    }

    #[test]
    fn a_raw_run_left_open_to_the_end_ends_the_walk() {
        let text = format!("r#\"{}", "x".repeat(500_000));
        timed(
            "open raw string",
            &text,
            Inner::Code,
            std::path::Path::new("big.rs"),
        );
    }

    #[test]
    fn an_empty_needle_reads_the_state_at_the_start() {
        let path = std::path::Path::new("empty.rs");
        assert_eq!(start_state("abc\n", "", path), Some(Inner::Code));
        assert_eq!(start_state("\"abc\n", "", path), Some(Inner::Code));
    }

    /// The shortest possible input, and one that opens a run and never closes it.
    #[test]
    fn a_tiny_or_unclosed_text_terminates() {
        for text in [
            "", "\\", "\"", "'", "`", "r#\"", "\"\"\"", "#", "//", "/*", "x",
        ] {
            for start in [Inner::Code, Inner::Double, Inner::Single, Inner::Backtick] {
                let _ = entity_in_code(text, std::path::Path::new("tiny.rs"), start);
                let _ = entity_in_code(text, std::path::Path::new("tiny.py"), start);
            }
        }
    }
}
