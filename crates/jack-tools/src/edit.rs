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
use crate::{Outcome, Tool, ToolContext};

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
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("html" | "htm" | "xml" | "svg" | "md" | "markdown")
    )
}

/// #939: ONE advisory line when `new_text` spells an entity the text before it did not, in a file
/// whose format does not spell entities on purpose.
///
/// The usual case is a model writing `&amp;` into a `.rs` file where a literal `&` was meant. The
/// FIRST entity found wins, so the line stays one line. It never changes the text and never refuses
/// — the write has already happened by the time this is called.
pub(crate) fn entity_hint(new_text: &str, prior: &str, path: &std::path::Path) -> Option<String> {
    if spells_entities(path) {
        return None;
    }
    const ENTITIES: &[(&str, char)] = &[
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
    ];
    ENTITIES.iter().find_map(|(entity, meant)| {
        (new_text.contains(entity) && !prior.contains(entity))
            .then(|| format!("\nThis text contains `{entity}`: was `{meant}` meant?"))
    })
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
        }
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
                return Outcome::harness_error(OUT_OF_SCOPE);
            }
            refuse_not_read(&self.ledger, &path);
            return Outcome::harness_error(NOT_READ);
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
            return Outcome::harness_error(STALE);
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
            return Outcome::harness_error(NOT_READ);
        }

        let count = original.matches(old_string).count();
        if count == 0 {
            return Outcome::harness_error(format!(
                "<tool_use_error>String to replace not found in file.\nString: {old_string}</tool_use_error>"
            ));
        }
        if count > 1 && !replace_all {
            return Outcome::harness_error(format!(
                "<tool_use_error>Found {count} matches of the string to replace, but replace_all is false. \
                 To replace all occurrences, set replace_all to true. To replace only one occurrence, please \
                 provide more context to uniquely identify the intended match.</tool_use_error>"
            ));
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
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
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
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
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
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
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
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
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
    /// file, gets ONE advisory line. The write still lands and the text itself is untouched.
    #[tokio::test]
    async fn an_entity_in_the_new_text_gets_one_advisory_line() {
        let path = file("hint.rs", "let a = 1 + 2;\n");
        let ledger = new_ledger();
        ledger::record(&ledger, &path);
        let out = Edit::new(ledger)
            .call(
                json!({ "file_path": path.to_str().unwrap(), "old_string": "1 + 2", "new_string": "a &amp; b" }),
                &ctx(),
            )
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("an advisory line never refuses: {out:?}");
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
            Outcome::Error { message, .. } => assert_eq!(message, STALE),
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
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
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
            Outcome::Error { message, .. } => assert_eq!(message, STALE),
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
            Outcome::Error { message, .. } => assert_eq!(message, STALE),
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
            Outcome::Error { message, .. } => assert_eq!(
                message,
                "<tool_use_error>String to replace not found in file.\nString: zzz</tool_use_error>"
            ),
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
}
