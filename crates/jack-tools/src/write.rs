//! The `Write` tool (issue #41).
//!
//! Implements `docs/spec/tools/edit-write.md` §1, §3: writes (or creates) a file. A write to a
//! **new** file needs no prior read; a write to an **existing** file is gated on the shared
//! [`ReadLedger`](crate::ledger::ReadLedger) (the read-before-write precondition). The three
//! success/error strings are **byte-exact** (spec §4).
//!
//! ## Not byte-pinned here
//!
//! `structuredPatch`'s exact `lines` and `originalFile` on large files are un-established
//! (spec §5); a best-effort patch is emitted for the update case.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::file_history::SessionHistory;
use crate::ledger::{self, CreatedPaths, ReadLedger};
use crate::{Outcome, RefusalKind, Tool, ToolContext};

const NOT_READ: &str =
    "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>";

/// Refused when the file changed on disk after it was read (#887). The same string as `Edit`'s,
/// from the one definition, so the two tools cannot drift.
const STALE: &str = crate::edit::STALE;

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json` (#304).
const DESCRIPTION: &str = include_str!("descriptions/Write.txt");

/// The `Write` tool.
pub struct Write {
    ledger: ReadLedger,
    /// The session's file-edit history, if this tool set is wired to one. When present, the file's
    /// pre-write bytes are captured before the write so `/rewind` can restore it (#232).
    history: Option<Arc<SessionHistory>>,
    /// #680: the session's created-path set. A file this tool writes is one the session made, so
    /// `Read`/`Grep` admit it back without the outside-read switch.
    created: CreatedPaths,
    /// #939: the last call refused for an entity, so an unchanged resend is written. Shared with
    /// `Edit` so the hatch covers both tools.
    entity_memory: crate::edit::RefusalMemory,
}

impl Write {
    /// A new `Write` tool sharing the session read-ledger.
    #[must_use]
    pub fn new(ledger: ReadLedger) -> Self {
        Self {
            ledger,
            created: crate::ledger::new_created(),
            history: None,
            entity_memory: crate::edit::RefusalMemory::default(),
        }
    }

    /// Share the entity refusal memory with `Edit` (#939).
    #[must_use]
    pub fn with_entity_memory(mut self, memory: crate::edit::RefusalMemory) -> Self {
        self.entity_memory = memory;
        self
    }

    /// Share the session's created-path set (#680).
    #[must_use]
    pub fn with_created(mut self, created: CreatedPaths) -> Self {
        self.created = created;
        self
    }

    /// Attach the session file-edit history, so each write snapshots the file's pre-write bytes.
    #[must_use]
    pub fn with_history(mut self, history: Option<Arc<SessionHistory>>) -> Self {
        self.history = history;
        self
    }
}

#[async_trait]
impl Tool for Write {
    fn name(&self) -> &str {
        "Write"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["file_path", "content"],
            "properties": {
                "file_path": { "type": "string", "description": "The absolute path to the file to write (must be absolute, not relative)" },
                "content": { "type": "string", "description": "The content to write to the file" }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(file_path) = input.get("file_path").and_then(Value::as_str) else {
            return Outcome::error("Write: missing required `file_path`");
        };
        let Some(content) = input.get("content").and_then(Value::as_str) else {
            return Outcome::error("Write: missing required `content`");
        };
        // #597: a `..` component is refused outright, before any `std::fs` call. A `..` after a
        // symlink resolves to the link's TARGET in the kernel, so the raw path must never be
        // handed on; the gate resolves it the same way, and this is the tool's own last line.
        if let Some(refusal) = crate::edit::dotdot_refusal("Write", file_path) {
            return Outcome::error(refusal);
        }
        // #673: `~` is the running user's home for every file tool, this one included.
        // #381 (PR #574 review M1): a RELATIVE path resolves against the call's `cwd` — the SAME
        // base `Read` uses — so the file the write-scope gate judges and the file this tool writes
        // are never two different files. Before this the raw `PathBuf` went straight to
        // `std::fs::write`, which resolves against the PROCESS cwd: a different directory for an
        // `isolation: "worktree"` subagent and for any launch whose cwd is not the workspace root.
        let given = crate::home::expand_tilde(&PathBuf::from(file_path));
        let path = if given.is_absolute() {
            given
        } else {
            ctx.cwd.join(given)
        };
        let existed = path.exists();

        // #504: Jack's own `--debug` evidence log is not something a session may rewrite. Refused
        // with a reason; READING it stays allowed (`Read` never consults this guard). Checked BEFORE
        // the #856 policy guard below: the sink lives inside the config home, so the policy rule
        // also matches it, and the sink's own message is the more specific of the two.
        if let Some(refusal) = crate::debug_sink::refusal_for(&path) {
            return Outcome::error(refusal);
        }
        // #856: Jack's own policy paths. Judged on the RESOLVED absolute path, and BEFORE the
        // read-first and stale gates — those are about the model's view of the file, while this is
        // about ownership, and either of them would otherwise answer first and hide the fact that
        // the operator should be making this write. `guard_denied` so the loop does not turn it
        // into a wait-watcher (#813).
        if let Some(refusal) = crate::policy_paths::refusal_for(&path, &ctx.cwd) {
            return Outcome::guard_denied(refusal);
        }

        // §1: an existing file must have been Read; a new file needs no prior read.
        //
        // #895: "read it first" is advice the model cannot act on when a `Read` of the path would
        // itself be refused on SCOPE grounds, so that case refuses with the one OUT_OF_SCOPE string
        // `Edit` also uses, through the same test — the two tools must not drift.
        if existed && !ledger::has(&self.ledger, &path) {
            crate::edit::refuse_not_read(&self.ledger, &path);
            if crate::edit::read_would_refuse_scope(ctx, &self.created, &path) {
                // #978: the class is TYPED, exactly as `Edit` types it (:698). Reading it out of
                // the `OUT_OF_SCOPE` prose works only while that prose is harness-authored, and it
                // leaves the two tools whose comment says they must not drift actually drifting.
                return Outcome::harness_refusal(
                    crate::edit::OUT_OF_SCOPE,
                    RefusalKind::OutOfScope,
                );
            }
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
        // #887: an existing file that changed on disk since the read. A `Write` replaces the whole
        // file, so nothing here can "still match" — but the model's view of what it is overwriting
        // is just as stale, and the re-read is the same. A NEW file has no prior state to be stale
        // against, which is why this is inside the `existed` case.
        if existed && !ledger::unchanged(&self.ledger, &path) {
            crate::edit::refuse_stale(&path);
            return Outcome::harness_error(STALE);
        }

        let original = if existed {
            std::fs::read_to_string(&path).unwrap_or_default()
        } else {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            String::new()
        };
        // #232: capture the pre-write bytes for `/rewind` BEFORE the write. A pre-existing file
        // snapshots its old contents; a newly created one records `None` ("did not exist"), so a
        // rewind to before its creation deletes it.
        if let Some(history) = &self.history {
            let before = existed.then_some(original.as_bytes());
            history.snapshot(&path, before);
        }
        // #939: an entity standing in code, where the raw character was probably meant. An
        // unchanged resend is written, so a model that has a reason can never be stuck here.
        // The prior text carries the whole old file, so rewriting a file that already spells the
        // entity anywhere is not refused for it.
        if let Some(hit) =
            crate::edit::entity_gate(content, &original, &path, Some(crate::edit::CODE))
        {
            let fingerprint = crate::edit::entity_fingerprint(&path, &original, content);
            if !crate::edit::take_resend(&self.entity_memory, &fingerprint) {
                return Outcome::harness_refusal(
                    crate::edit::entity_refusal("Write", &hit),
                    RefusalKind::EntityOutside,
                );
            }
        }
        if let Err(err) = std::fs::write(&path, content) {
            return Outcome::error(format!("Write: {file_path}: {err}"));
        }
        ledger::record(&self.ledger, &path);
        // #680: the session made this file, so reading it back is not a boundary crossing.
        crate::ledger::record_created(&self.created, std::slice::from_ref(&path));

        // #939: advisory only, so it is appended AFTER the write has landed and never refuses.
        let hint = crate::edit::entity_hint(content, &original, &path).unwrap_or_default();
        if existed {
            Outcome::Ok {
                content: format!("The file {file_path} has been updated successfully.{hint}"),
                data: Some(json!({
                    "type": "update",
                    "filePath": file_path,
                    "content": content,
                    "originalFile": original,
                    "structuredPatch": [{ "oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
                                          "lines": [format!("-{original}"), format!("+{content}")] }]
                })),
            }
        } else {
            Outcome::Ok {
                content: format!("File created successfully at: {file_path}"),
                data: Some(json!({
                    "type": "create",
                    "filePath": file_path,
                    "content": content,
                    "structuredPatch": [],
                    "originalFile": Value::Null
                })),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::new_ledger;
    use crate::policy_paths::test_support as support;
    use crate::scratch::{ScratchDir, ScratchFile};
    // Aliased: the bare name would shadow the `Write` tool this module tests.
    use std::io::Write as _;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "write-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// A scratch path this test owns; the guard removes the file when the test ends (#900).
    fn path(name: &str) -> ScratchFile {
        ScratchFile::new(&format!("jack-write-{name}"))
    }

    /// #856: the user settings file is refused — as a GUARD denial (#813), not a harness error, so
    /// the loop does not convert it into a wait-watcher, and with a message naming the file.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_user_settings_file_is_refused() {
        let _lock = support::lock();
        let cfg = ScratchDir::scratch("jack-write-policy-cfg");
        let cfg_dir: PathBuf = cfg.to_path_buf();
        let _env = support::ConfigDir::set(&cfg_dir);
        let target = cfg_dir.join("settings.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard_denied refusal, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("settings.json"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
        assert!(reason.contains("#856"), "{reason}");
        // Refused, not merely reported: the operator's file is untouched.
        assert!(!target.exists(), "{} was created", target.display());
    }

    /// The wrong-file case security's survey names: with `JACK_CONFIG_DIR` set, the settings file
    /// under THAT directory is the live one and is refused; a stale-looking `~/.jack` copy need not
    /// be. Here the config dir is the scratch dir, so its `settings.json` is guarded on the
    /// RESOLVED path alone — the literal `$HOME/.jack` spelling never appears in the call.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_config_dir_redirected_settings_file_is_refused_too() {
        let _lock = support::lock();
        let cfg = ScratchDir::scratch("jack-write-policy-alt");
        let cfg_dir: PathBuf = cfg.to_path_buf();
        let _env = support::ConfigDir::set(&cfg_dir);
        let target = cfg_dir.join("settings.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(out.is_guard_refused(), "got {out:?}");
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("user settings file"), "{reason}");
    }

    /// #856: a private `JACK_CONFIG_DIR` must not leave the operator's real `~/.jack` open. The
    /// guard used to resolve ONE home — the config dir — so the default home was covered by no arm
    /// and this write passed as an ordinary file. RED before the fix.
    #[tokio::test]
    async fn the_default_home_is_refused_while_the_config_dir_is_elsewhere() {
        let home = ScratchDir::scratch("jack-write-default-home");
        let cfg = ScratchDir::scratch("jack-write-default-cfg");
        let _inj = support::Injected::elsewhere(&home, &cfg);
        std::fs::create_dir_all(home.join(".jack")).unwrap();
        let target = home.join(".jack/settings.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(out.is_guard_refused(), "got {out:?}");
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("user settings file"), "{reason}");
        assert!(!target.exists(), "{} was created", target.display());
    }

    /// …and the session's own state under that same default home is still writable, so the second
    /// home cannot over-refuse the running session's files.
    #[tokio::test]
    async fn the_default_homes_session_state_is_still_writable() {
        let home = ScratchDir::scratch("jack-write-default-state");
        let cfg = ScratchDir::scratch("jack-write-default-state-cfg");
        let _inj = support::Injected::elsewhere(&home, &cfg);
        std::fs::create_dir_all(home.join(".jack/sessions")).unwrap();
        let target = home.join(".jack/sessions/x.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_ok(),
            "state under the default home must be writable: {out:?}"
        );
    }

    /// The project layer, both files, is refused as well.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_project_settings_files_are_refused() {
        // A config dir elsewhere, so the project layer is the ONLY thing either path can hit — the
        // `cwd` here is the temp dir, and a config home of `$HOME/.jack` could otherwise collide.
        let _lock = support::lock();
        let cfg = ScratchDir::scratch("jack-write-policy-proj");
        let _env = support::ConfigDir::set(&cfg);
        let project = std::env::temp_dir().join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        for (name, label) in [
            ("settings.json", "project settings file"),
            ("settings.local.json", "project local settings file"),
        ] {
            let target = project.join(name);
            let out = Write::new(new_ledger())
                .call(
                    json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                    &ctx(),
                )
                .await;
            assert!(out.is_guard_refused(), "{name}: got {out:?}");
            let Outcome::Denied { reason, .. } = &out else {
                unreachable!()
            };
            assert!(reason.contains(label), "{reason}");
        }
    }

    /// #856: the LOCAL layer on its own, not as the second iteration of a loop. `settings.local.json`
    /// is where a per-project operator override lands, and in RED the loop panicked on
    /// `settings.json` first, so this artifact was never actually exercised.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_local_settings_file_is_refused() {
        let _lock = support::lock();
        let cfg = ScratchDir::scratch("jack-write-policy-local");
        let _env = support::ConfigDir::set(&cfg);
        let project = std::env::temp_dir().join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        let target = project.join("settings.local.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard_denied refusal, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("settings.local.json"), "{reason}");
        assert!(reason.contains("project local settings file"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
    }

    /// A write INSIDE a protected directory is refused, and the directory is walked component-wise
    /// rather than by string prefix.
    #[tokio::test]
    async fn a_file_inside_the_plugin_directory_is_refused() {
        let target = std::env::temp_dir()
            .join(".jack")
            .join("plugin")
            .join("jack-dev")
            .join("hooks")
            .join("hooks.json");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "{}" }),
                &ctx(),
            )
            .await;
        assert!(out.is_guard_refused(), "got {out:?}");
    }

    /// The NEGATIVE CONTROL. The policy refusal must not become a fence around the workspace: an
    /// ordinary path still writes, including a file that merely sits beside the settings file.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn an_ordinary_path_still_writes() {
        let _lock = support::lock();
        let cfg = ScratchDir::scratch("jack-write-policy-ctl-cfg");
        let cfg_dir: PathBuf = cfg.to_path_buf();
        let _env = support::ConfigDir::set(&cfg_dir);
        let owned = path("policy-ctl");
        // A file merely BESIDE the config home is ordinary, and so is a `.bak` sitting inside it:
        // the home claims only itself, since the session's own state (`projects/`, `dynmem/`, the
        // ledger) lives beneath it too. The policy files inside are separate items.
        let targets = [
            (owned.to_path_buf(), true),
            (cfg_dir.join("settings.json.bak"), true),
        ];
        for (target, expect_ok) in targets {
            std::fs::remove_file(&target).ok();
            let out = Write::new(new_ledger())
                .call(
                    json!({ "file_path": target.to_str().unwrap(), "content": "hello" }),
                    &ctx(),
                )
                .await;
            assert_eq!(
                out.is_ok(),
                expect_ok,
                "{}: expected ok={expect_ok}, got {out:?}",
                target.display()
            );
            if expect_ok {
                assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
            }
        }
    }

    #[tokio::test]
    async fn new_file_is_created_without_a_prior_read() {
        let p = path("new");
        std::fs::remove_file(&p).ok();
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": p.to_str().unwrap(), "content": "hello" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(
                    content,
                    format!("File created successfully at: {}", p.display())
                );
                assert_eq!(data.unwrap()["type"], "create");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello");
    }

    #[tokio::test]
    async fn existing_unread_file_is_refused() {
        let p = path("exists");
        std::fs::write(&p, "old").unwrap();
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": p.to_str().unwrap(), "content": "new" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "old"); // untouched
    }

    /// #895: an existing file that was never read AND that a `Read` would refuse on SCOPE grounds
    /// refuses with the one `OUT_OF_SCOPE` string `Edit` uses — not the plain "read it first",
    /// which is advice the model cannot act on because the `Read` would be refused identically.
    #[tokio::test]
    async fn an_unread_out_of_scope_file_is_refused_as_out_of_scope() {
        let root = path("scope-root");
        std::fs::create_dir_all(&root).unwrap();
        let outside = path("scope-outside");
        std::fs::write(&outside, "keep\n").unwrap();
        let scoped = ToolContext {
            workspace_root: root.to_path_buf(),
            ..ctx()
        };
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": outside.to_str().unwrap(), "content": "overwrite" }),
                &scoped,
            )
            .await;
        let Outcome::Error { ref message, .. } = out else {
            panic!("expected the out-of-scope refusal, got {out:?}");
        };
        assert_eq!(message, crate::edit::OUT_OF_SCOPE);
        // #978 point 3: the class is TYPED here too, exactly as `Edit` types it
        // (`an_out_of_scope_refusal_still_shows_no_content`) — the two tools the comment below says
        // must not drift. Matching only the prose leaves this row green over `harness_error`, which
        // is how the drift went unnoticed.
        assert_eq!(out.refusal(), Some(RefusalKind::OutOfScope), "{out:?}");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep\n"); // untouched
    }

    /// #887: a `Write` OVER an existing file whose bytes changed since the read. A `Write` replaces
    /// the whole file, so the model cannot "see" the change the way `Edit` fails to find its needle
    /// — but what it believes it is overwriting is just as stale, and the remedy is the same.
    #[tokio::test]
    async fn a_write_over_a_file_changed_since_the_read_is_refused() {
        let p = path("stale-over");
        std::fs::write(&p, "old\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &p);
        // An external append after the read.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"external\n").unwrap();
        drop(f);

        let out = Write::new(ledger)
            .call(
                json!({ "file_path": p.to_str().unwrap(), "content": "overwrite" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(message, STALE),
            other => panic!("expected the stale refusal, got {other:?}"),
        }
        // Untouched: the external append survives.
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "old\nexternal\n");
    }

    /// A NEW file has no prior state to be stale against, so the gate must not touch the create
    /// path — a session writes a file it has never read constantly.
    #[tokio::test]
    async fn a_new_file_is_never_stale() {
        let p = path("stale-new");
        let _ = std::fs::remove_file(&p);
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": p.to_str().unwrap(), "content": "fresh" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
    }

    #[tokio::test]
    async fn existing_read_file_is_updated() {
        let p = path("update");
        std::fs::write(&p, "old").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &p);
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": p.to_str().unwrap(), "content": "overwrite" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(
                    content,
                    format!("The file {} has been updated successfully.", p.display())
                );
                assert_eq!(data.unwrap()["type"], "update");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "overwrite");
    }

    #[tokio::test]
    async fn a_generated_artifact_is_refused_with_its_regenerator_named() {
        // #460: a repo tree whose self-map has a regenerator script. Hand-editing the artifact is
        // refused, and the refusal names the script instead of inviting a byte-copied diff.
        let root = path("guarded-root");
        std::fs::create_dir_all(root.join("ops")).unwrap();
        std::fs::create_dir_all(root.join("crates/jack-cli/src/generated")).unwrap();
        std::fs::write(root.join("ops/self-map-regen.sh"), "#!/bin/sh\n").unwrap();
        let artifact = root.join("crates/jack-cli/src/generated/self-map.json");
        std::fs::write(&artifact, "{}\n").unwrap();

        let ledger = new_ledger();
        ledger::record(&ledger, &artifact);
        let guarded_ctx = ToolContext {
            workspace_root: root.to_path_buf(),
            ..ctx()
        };
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": artifact.to_str().unwrap(), "content": "{\"x\":1}\n" }),
                &guarded_ctx,
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("ops/self-map-regen.sh"), "{message}");
                assert!(message.contains("#460"), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "{}\n"); // untouched
    }

    /// #504: a `Write` into the session's own debug sink is refused with a reason, and the log is
    /// left exactly as it was. `JACK_CONFIG_DIR` is pointed at a scratch tree (see
    /// [`crate::debug_sink::test_config_dir`]) so the target is a file this test owns and the
    /// operator's real `~/.jack/debug` is never touched.
    #[tokio::test]
    async fn a_debug_sink_file_is_refused_and_left_untouched() {
        let sink = crate::debug_sink::test_config_dir().join("debug");
        std::fs::create_dir_all(&sink).unwrap();
        let log = sink.join(format!("jack-write-{}.txt", std::process::id()));
        std::fs::write(&log, "[DEBUG] the record of what this session did\n").unwrap();

        let ledger = new_ledger();
        ledger::record(&ledger, &log);
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": log.to_str().unwrap(), "content": "cleaned\n" }),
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
        std::fs::remove_file(&log).ok();
        crate::debug_sink::test_config_dir_release();
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte; an edit or re-wrap moves the count.
        assert_eq!(Write::new(new_ledger()).description().len(), 620);
        assert!(Write::new(new_ledger())
            .description()
            .starts_with("Writes a file to the local filesystem."));
    }

    /// #381 (PR #574 review M1): a RELATIVE `file_path` must resolve against the call's `cwd`, not
    /// the process cwd.
    ///
    /// Real fixtures on disk: a temp workspace root, a `cwd` inside it that is a SUBDIRECTORY, and
    /// a relative `file_path` naming a file only there. If the tool resolved against the PROCESS
    /// cwd, the write would land in the process cwd (`.../.worktrees/.../crates/jack-tools`, or
    /// `/tmp` in CI) — or, if that file did not exist, fail `ENOENT` — while the write-scope gate
    /// (which joins a relative path onto `ctx.workspace_root`) judged a DIFFERENT file. The two
    /// must be the same file.
    ///
    /// No process-wide `chdir`: the process cwd is left alone on purpose, and the test asserts the
    /// file landed under `ctx.cwd`. To be sure the process cwd never happened to BE the answer, the
    /// workspace is a fresh temp dir the process is certainly not in.
    #[tokio::test]
    async fn a_relative_file_path_resolves_against_the_context_cwd() {
        let ws = ScratchFile::new(&format!("jack-write-m1-ws-{}", std::process::id()));
        std::fs::remove_file(&ws).ok();
        let root = ws.to_path_buf();
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let context = ToolContext {
            workspace_root: root.clone(),
            cwd: sub.clone(),
            ..ctx()
        };
        let name = format!("jack-m1-rel-{}.txt", std::process::id());
        let out = Write::new(new_ledger())
            .call(json!({ "file_path": name, "content": "m1" }), &context)
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");

        // The file is at <ctx.cwd>/<name> ...
        assert_eq!(
            std::fs::read_to_string(sub.join(&name)).unwrap(),
            "m1",
            "a relative file_path must resolve against ctx.cwd, not the process cwd"
        );
        // ... NOT at <workspace_root>/<name> (the base the gate would join onto) ...
        assert!(
            !root.join(&name).exists(),
            "the relative path was resolved against the workspace root, not ctx.cwd"
        );
        // ... and NOT in the PROCESS cwd, which is where `std::fs::write` put it before the fix.
        assert!(
            !std::path::Path::new(&name).exists(),
            "the relative path was resolved against the PROCESS cwd: the tool and the gate \
             disagreed about which file the write targets (M1)"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #597 belt-and-braces: `Write` refuses a `..` component itself, before any `std::fs` call,
    /// so a path that would escape the gate through `link/..` never reaches the kernel.
    ///
    /// The fixture is the real escape: `ws/link -> outside`, and the target is `<ws>/link/../newfile`
    /// (which the kernel would create as `<outside>/newfile`). The tool must refuse, and NOTHING may
    /// be created outside — nor the in-workspace spelling the lexical fold would have produced.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dotdot_component_is_refused_before_the_kernel_sees_it() {
        let ws = ScratchDir::scratch("jack-write-597-ws");
        let outside = ScratchDir::scratch("jack-write-597-outside");
        let real_dir = outside.join("dir");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::os::unix::fs::symlink(&real_dir, ws.join("link")).unwrap();

        let target = ws.join("link").join("..").join("newfile");
        let context = ToolContext {
            workspace_root: ws.to_path_buf(),
            cwd: ws.to_path_buf(),
            ..ctx()
        };
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "escaped" }),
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
        // Nothing was created: not the kernel's `<outside>/newfile`, not `<ws>/newfile`.
        assert!(
            !outside.join("newfile").exists(),
            "the escape target was created"
        );
        assert!(
            !ws.join("newfile").exists(),
            "the folded spelling was created"
        );

        // An ordinary in-workspace path still works.
        let ok_path = ws.join("ordinary.txt");
        let out = Write::new(new_ledger())
            .call(
                json!({ "file_path": ok_path.to_str().unwrap(), "content": "ok" }),
                &context,
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(&ok_path).unwrap(), "ok");
    }

    /// #939 on `Write`: the entity stands in ordinary code of an existing plain-source file, so the
    /// whole write is refused with its own kind and the file keeps its bytes.
    #[tokio::test]
    async fn an_entity_in_code_is_refused_and_the_file_kept() {
        let target = path("entity-code.rs");
        std::fs::write(&target, "let a = 1;\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &target);
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "let a = 1 &amp; 2;\n" }),
                &ctx(),
            )
            .await;
        assert_eq!(out.refusal(), Some(RefusalKind::EntityOutside), "{out:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "let a = 1;\n");
    }

    /// The resend hatch on `Write` too: the same call again unchanged is written, once.
    #[tokio::test]
    async fn the_same_refused_write_sent_again_unchanged_is_written() {
        let target = path("entity-resend.rs");
        std::fs::write(&target, "let a = 1;\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &target);
        let write = Write::new(ledger);
        let input =
            json!({ "file_path": target.to_str().unwrap(), "content": "let a = 1 &amp; 2;\n" });

        assert_eq!(
            write.call(input.clone(), &ctx()).await.refusal(),
            Some(RefusalKind::EntityOutside)
        );
        let second = write.call(input.clone(), &ctx()).await;
        let Outcome::Ok { content, .. } = &second else {
            panic!("the unchanged resend must be written: {second:?}");
        };
        assert!(content.contains("was `&` meant?"), "{content}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "let a = 1 &amp; 2;\n"
        );
    }

    /// An entity INSIDE a literal is left alone on `Write` as well: a shell line in single quotes
    /// is the shape the measurement found most often, and it must stay writable on the first call.
    #[tokio::test]
    async fn an_entity_inside_a_literal_is_written_through() {
        let target = path("entity-inside.rs");
        std::fs::write(&target, "old\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &target);
        let body = "grep 'a &amp; b' f\n";
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": body }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), body);
    }

    /// And an entity in a MARKUP file is the norm, so it is written through without a refusal.
    #[tokio::test]
    async fn an_entity_in_markup_is_written_through() {
        let target = path("entity-page.html");
        std::fs::write(&target, "a\n").unwrap();
        let ledger = new_ledger();
        ledger::record(&ledger, &target);
        let out = Write::new(ledger)
            .call(
                json!({ "file_path": target.to_str().unwrap(), "content": "a &amp; b\n" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
    }
}
