//! The `Edit` tool (issue #41).
//!
//! Implements `docs/spec/tools/edit-write.md` §1–§2: an exact string replacement, gated by the
//! read-before-edit precondition (the shared [`ReadLedger`](crate::ledger::ReadLedger)). The
//! three error strings and the success string are **byte-exact** (spec §4).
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
use crate::ledger::{self, CreatedPaths, ReadLedger};
use crate::{Outcome, Tool, ToolContext};

const NOT_READ: &str =
    "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>";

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

        // #673: `~` is the running user's home for every file tool, this one included.
        let path = crate::home::expand_tilde(&PathBuf::from(file_path));
        if !ledger::has(&self.ledger, &path) {
            refuse_not_read(&self.ledger, &path);
            return Outcome::error(NOT_READ);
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
        let original = match std::fs::read_to_string(&path) {
            Ok(original) => original,
            Err(err) => return Outcome::error(format!("Edit: {file_path}: {err}")),
        };

        let count = original.matches(old_string).count();
        if count == 0 {
            return Outcome::error(format!(
                "<tool_use_error>String to replace not found in file.\nString: {old_string}</tool_use_error>"
            ));
        }
        if count > 1 && !replace_all {
            return Outcome::error(format!(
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

        // Best-effort single-hunk patch (exact multi-hunk `lines` are un-pinned, spec §5).
        let line_no = original
            .find(old_string)
            .map(|idx| original[..idx].matches('\n').count() + 1)
            .unwrap_or(1);
        Outcome::Ok {
            content: format!("The file {file_path} has been updated successfully."),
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
    /// disk). `Deref`/`AsRef` keep the call sites reading as a plain path, exactly as the `PathBuf`
    /// they used before did.
    struct ScratchFile(PathBuf);

    impl std::ops::Deref for ScratchFile {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for ScratchFile {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for ScratchFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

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
        let path = std::env::temp_dir().join(format!("jack-edit-{}-{name}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        ScratchFile(path)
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
            Outcome::Error { message } => assert_eq!(message, NOT_READ),
            other => panic!("expected Error, got {other:?}"),
        }
        // The file is untouched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "present\n");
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
            Outcome::Error { message } => assert_eq!(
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
            Outcome::Error { message } => {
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
        // the three #504 tests in this crate and is deliberately left in place (see
        // [`crate::debug_sink::test_config_dir`]): removing it here would race the other two.
        let log = ScratchFile(sink.join(format!("jack-edit-{}.txt", std::process::id())));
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
            Outcome::Error { message } => {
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
}
