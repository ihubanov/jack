//! Policy floor: **Ask** before a write that lands outside the workspace (issue #381).
//!
//! A `Write` or `Edit` whose target is inside the workspace needs no boundary question — that is
//! the session's own tree. A write that lands OUTSIDE it (a sibling checkout, `$HOME/.config/…`,
//! a path handed over by untrusted text) is a different matter: Jack has no business changing a
//! file the operator did not put in front of it without asking. The read side has a scope gate
//! and an `--add-dir` widening (#680); the write side had neither, so an out-of-root `Write`
//! succeeded silently.
//!
//! ## What this is (and is not)
//!
//! This is a [`PermissionEngine`] **decorator** in the family of [`crate::CredentialStoreEngine`]
//! and [`crate::ReadOnlyBashEngine`]: it inspects `request.input`, returns a verdict for the case
//! it owns, and defers every other request to the inner engine unchanged.
//!
//! The verdict for an out-of-scope write is [`Decision::Ask`] — **never a silent allow and never a
//! refusal**. An operator task that writes to `--add-dir` is ordinary work, and a task that names
//! an outside path is still the operator's to approve; the gate's job is to make the human the one
//! who says yes. `--add-write-dir` (repeatable) is the explicit pre-approval: a write under any of
//! those roots rides straight through. An `--add-dir` root is **read-only** for writes and is NOT
//! consulted here — the read widening and the write widening are two lists, not one.
//!
//! ## Declared limits
//!
//! The check is over the **target path** (`file_path` / `notebook_path`): the workspace root, the
//! `--add-write-dir` roots, and the request's `cwd` are the only roots. A write performed by
//! `Bash` (`echo > /elsewhere/file`) does not pass through `Write`/`Edit` and is out of this
//! decorator's reach — that door is the untrusted-origin guard's (`crate::peer_origin`). The match
//! is on the resolved path string: `..` and a resolvable symlink are folded in, a symlink whose
//! ancestor does not exist yet is compared as spelled.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The stable rule id that prefixes every ask, so a lane and a test can tell this gate apart from
/// a rule or a mode prompt.
pub const WRITE_SCOPE_ASK_PREFIX: &str = "write-scope";

/// The tools whose target path is a WRITE. `Read`/`Grep`/`Glob` are the read scope's business
/// (`jack_tools::ToolContext::permits_read`), not this gate's.
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "NotebookEdit"];

/// The roots this session may **write** to: the workspace root plus every `--add-write-dir` root.
///
/// One function, not two, so the write-scope gate (#381) and the `Bash` confinement's
/// `allow_write` (#428, `jack_tools::bash::sandbox_spec`) can never drift apart about where a
/// write may land. An `--add-dir` root is **read-only** and is deliberately not an argument here:
/// the read widening and the write widening are two lists, not one.
///
/// Every root is resolved the way `resolve_for_scope` resolves it — `~` expanded, a relative root
/// spelled against the workspace, the longest existing ancestor canonicalised — so a symlink
/// cannot spell an outside path as if it were inside, and both callers compare the same resolved
/// form. Duplicates are dropped and the order is preserved, so a caller can compare two lists
/// element by element.
#[must_use]
pub fn write_roots_of(workspace_root: &Path, extra_write_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let requested = std::iter::once(workspace_root)
        .chain(extra_write_roots.iter().map(PathBuf::as_path));
    for root in requested {
        let resolved = resolve_for_scope(root, workspace_root);
        if !roots.contains(&resolved) {
            roots.push(resolved);
        }
    }
    roots
}

/// A [`PermissionEngine`] decorator that escalates a **write outside the workspace** to the human
/// (`Decision::Ask`) unless the path is under a `--add-write-dir` root (issue #381).
///
/// Wrap the session's policy engine with this on every entry path — interactive, `-p`, and a
/// subagent — so no write path can reach a file the operator did not approve.
#[derive(Clone)]
pub struct WriteScopeEngine {
    inner: Arc<dyn PermissionEngine>,
    /// The explicit `--add-write-dir` roots: under one of these a write needs no prompt.
    extra_roots: Vec<PathBuf>,
    /// `false` for a launch whose permission mode is `bypassPermissions`/`--no-guardrails`: the
    /// operator turned every prompt off, so asking about a path would convert "bypass" into a
    /// refusal (Ask with no approver fails closed). Defaults to `true`.
    enabled: bool,
}

impl WriteScopeEngine {
    /// Constrain `inner` so an out-of-scope write asks the operator.
    ///
    /// `extra_roots` is the `--add-write-dir` list, never the read scope: an `--add-dir` root is
    /// readable only and stays read-only for writes.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>, extra_roots: Vec<PathBuf>) -> Self {
        Self {
            inner,
            extra_roots,
            enabled: true,
        }
    }

    /// Arm or disarm the gate. Disarmed only where the launch's mode already answers every prompt
    /// (`bypassPermissions`), so the gate can never turn a bypassed write into a refusal.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

#[async_trait]
impl PermissionEngine for WriteScopeEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        let verdict = self.inner.evaluate(request, ctx).await;
        // Deny still beats everything (#381): the credential-store floor, a `JACK_PERM_DENY` rule,
        // the credential floor's own reason and `dontAsk`'s fail-closed arm are all refusals. An
        // out-of-scope path must not upgrade one of them into a prompt.
        if matches!(verdict, Decision::Deny { .. }) {
            return verdict;
        }
        if let Some(reason) = self.ask_reason(request, ctx) {
            return Decision::Ask { reason };
        }
        verdict
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }

    /// Forward the plan-approval latch (#T-43 / #431) to the inner engine.
    ///
    /// A decorator that swallowed this would leave the mode engine's plan gate unlatched on every
    /// launch that wraps it: an approved `ExitPlanMode` would never open the read-only gate, and the
    /// session would stay refused after its own approval. Every other decorator on this chain is
    /// transparent for the same reason, so this one is too.
    fn note_permission_answer(&self, request: &PermissionRequest, approved: bool) {
        self.inner.note_permission_answer(request, approved);
    }
}

impl WriteScopeEngine {
    /// The ask reason when this request writes outside every permitted root, `None` when the write
    /// is inside the workspace (or an `--add-write-dir` root) or the tool is not a write.
    fn ask_reason(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if !WRITE_TOOLS.contains(&request.tool.as_str()) {
            return None;
        }
        let raw = request
            .input
            .get("file_path")
            .or_else(|| request.input.get("notebook_path"))
            .and_then(Value::as_str)?;
        if raw.is_empty() {
            return None;
        }
        let target = resolve_for_scope(Path::new(raw), &ctx.workspace_root);
        // #381: the SAME helper the shell confinement's `allow_write` is built from
        // (`jack_tools::bash::sandbox_spec`), so the gate that asks and the kernel plane that
        // enforces can never disagree about which directories a write may land in.
        let roots = write_roots_of(&ctx.workspace_root, &self.extra_roots);
        if roots.iter().any(|root| target.starts_with(root)) {
            return None;
        }
        Some(format!(
            "{WRITE_SCOPE_ASK_PREFIX}: {tool} would change `{shown}`, which is outside this \
             session's workspace (`{ws}`) and outside any --add-write-dir root (#381). Approve it \
             here, or relaunch with `--add-write-dir` on its directory to pre-approve writes there. \
             --add-dir is read-only for writes.",
            tool = request.tool,
            shown = target.display(),
            ws = ctx.workspace_root.display(),
        ))
    }
}

/// Fold a path into the absolute, lexically normalised form used for the containment test.
///
/// A relative path is joined onto the workspace root first (`Write` is asked for an absolute path,
/// but an engine that refused a spelled-relative one would be refusing its own advice). `~`
/// expands to the running user's home, the same expansion every file tool does (#673). Then the
/// longest EXISTING ancestor is canonicalised so a symlink or a `..` cannot spell an outside path
/// as if it were inside; components past that ancestor are appended back on.
fn resolve_for_scope(path: &Path, workspace: &Path) -> PathBuf {
    let expanded = expand_tilde(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        workspace.join(expanded)
    };
    let normalised = lexical_normalise(&absolute);
    let mut existing = normalised.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => {
                tail.push(name.to_os_string());
                existing.pop();
            }
            None => break,
        }
    }
    let mut canon = existing
        .canonicalize()
        .unwrap_or_else(|_| lexical_normalise(&existing));
    for segment in tail.iter().rev() {
        canon.push(segment);
    }
    lexical_normalise(&canon)
}

/// `~` / `~/…` → the running user's home directory (#673).
fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return home_dir().unwrap_or_else(|| path.to_path_buf());
    }
    if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    path.to_path_buf()
}

/// The running user's home directory, from `HOME` (or `USERPROFILE` on Windows).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty())
}

/// Remove `.` and fold `..` without touching the filesystem.
fn lexical_normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RulesEngine;
    use serde_json::json;

    fn engine(extra: &[&str]) -> WriteScopeEngine {
        WriteScopeEngine::new(
            Arc::new(RulesEngine::allow_all()),
            extra.iter().map(PathBuf::from).collect(),
        )
    }

    fn request(tool: &str, input: Value) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: tool.into(),
            input,
        }
    }

    fn ctx(workspace: &str) -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from(workspace),
            trust: crate::WorkspaceTrust::Trusted,
        }
    }

    fn write(path: &str) -> Value {
        json!({ "file_path": path, "content": "x" })
    }

    async fn verdict(engine: &WriteScopeEngine, tool: &str, input: Value) -> Decision {
        engine.evaluate(&request(tool, input), &ctx("/w")).await
    }

    #[tokio::test]
    async fn a_write_inside_the_workspace_is_allowed() {
        assert_eq!(
            verdict(&engine(&[]), "Write", write("/w/src/lib.rs")).await,
            Decision::Allow
        );
        assert_eq!(
            verdict(&engine(&[]), "Edit", write("/w/src/lib.rs")).await,
            Decision::Allow
        );
        // A path that spells its way out and back in is still inside.
        assert_eq!(
            verdict(&engine(&[]), "Write", write("/w/x/../src/lib.rs")).await,
            Decision::Allow
        );
    }

    #[tokio::test]
    async fn a_write_outside_the_workspace_asks_rather_than_allowing() {
        let decision = verdict(&engine(&[]), "Write", write("/elsewhere/note.md")).await;
        match decision {
            Decision::Ask { reason } => {
                assert!(
                    reason.contains(WRITE_SCOPE_ASK_PREFIX),
                    "reason names the rule: {reason:?}"
                );
                assert!(
                    reason.contains("--add-write-dir"),
                    "reason names the remedy: {reason:?}"
                );
                assert!(
                    reason.contains("--add-dir is read-only"),
                    "reason does not offer the read switch: {reason:?}"
                );
                assert!(
                    reason.contains("/elsewhere/note.md"),
                    "reason names the target: {reason:?}"
                );
            }
            other => panic!("expected Ask, got {other:?}"),
        }
        // `Edit` is the same door.
        assert!(matches!(
            verdict(&engine(&[]), "Edit", write("/elsewhere/note.md")).await,
            Decision::Ask { .. }
        ));
        // And so is an outside NotebookEdit.
        assert!(matches!(
            verdict(
                &engine(&[]),
                "NotebookEdit",
                json!({ "notebook_path": "/elsewhere/n.ipynb" })
            )
            .await,
            Decision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn a_write_under_an_add_write_dir_root_does_not_ask() {
        let e = engine(&["/elsewhere"]);
        assert_eq!(
            verdict(&e, "Write", write("/elsewhere/note.md")).await,
            Decision::Allow
        );
        assert_eq!(
            verdict(&e, "Write", write("/elsewhere/deep/a/b.txt")).await,
            Decision::Allow
        );
        // A sibling whose name merely shares the prefix is NOT inside the root.
        assert!(matches!(
            verdict(&e, "Write", write("/elsewhere2/note.md")).await,
            Decision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn the_read_scope_and_read_tools_are_not_this_gate() {
        // A `Read` outside the workspace is the read scope's business, not the write gate's.
        assert_eq!(
            verdict(&engine(&[]), "Read", write("/elsewhere/note.md")).await,
            Decision::Allow
        );
        assert_eq!(
            verdict(&engine(&[]), "Bash", json!({ "command": "ls" })).await,
            Decision::Allow
        );
    }

    #[tokio::test]
    async fn an_inner_denial_still_wins_inside_the_workspace() {
        let inner = RulesEngine::new(crate::Ruleset {
            rules: vec![crate::PermissionRule {
                tool: "Write".into(),
                action: Decision::Deny {
                    reason: "write denied by inner".into(),
                },
                note: None,
            }],
        });
        let e = WriteScopeEngine::new(Arc::new(inner), Vec::new());
        assert_eq!(
            e.evaluate(&request("Write", write("/w/src/lib.rs")), &ctx("/w"))
                .await,
            Decision::Deny {
                reason: "write denied by inner".into()
            }
        );
        // Outside the workspace a `Deny` from the inner policy STILL wins: the gate asks the human
        // only when nothing under it refused, so it can never upgrade a refusal into a prompt
        // (#381).
        assert_eq!(
            e.evaluate(&request("Write", write("/elsewhere/x")), &ctx("/w"))
                .await,
            Decision::Deny {
                reason: "write denied by inner".into()
            }
        );
    }

    #[tokio::test]
    async fn a_disarmed_gate_defers_to_the_inner_engine() {
        // A `bypassPermissions` launch (`--no-guardrails`) turns every prompt off: an armed gate
        // would ask, and an `Ask` with no approver fails closed — the opposite of bypass.
        let e =
            WriteScopeEngine::new(Arc::new(RulesEngine::allow_all()), Vec::new()).enabled(false);
        assert_eq!(
            e.evaluate(&request("Write", write("/elsewhere/x")), &ctx("/w"))
                .await,
            Decision::Allow
        );
        // An in-workspace write is untouched by the gate whatever the disarm state: the gate
        // only ever speaks about a path OUTSIDE every permitted root.
        assert_eq!(
            WriteScopeEngine::new(Arc::new(RulesEngine::allow_all()), Vec::new())
                .evaluate(&request("Write", write("/w/src/lib.rs")), &ctx("/w"))
                .await,
            Decision::Allow
        );
    }
}
