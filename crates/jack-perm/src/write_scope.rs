//! Policy floor: **Deny** a write into a protected root, **Ask** before one that lands outside the
//! workspace (issue #381).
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
//! ## The two verdicts
//!
//! 1. **A protected root** ([`WRITE_SCOPE_PROTECTED_PREFIX`]) — Jack's own **config home**
//!    (`$JACK_CONFIG_DIR` else `$HOME/.jack` — hooks, `policy.builtin_redirect`,
//!    `--allowed-tools`), the **running binary** (`std::env::current_exe()`) and the **source
//!    tree** (a checkout's `Cargo.toml` root, when it is not this session's workspace). This is
//!    checked **before** the Ask and **before** the in-root / `--add-write-dir` tests: an
//!    `--add-write-dir` root that happens to cover the config home must not silently defeat the
//!    protected-root verdict (an operator pre-approval of a directory is not a decision to let a
//!    prompt-injected turn edit the hooks that decide what Jack may run). The config-home and
//!    running-binary checks come **before** any workspace-containment exemption, so a session
//!    launched from `$HOME` (`workspace_root = $HOME`) still cannot rewrite `$HOME/.jack`
//!    (PR #574 02:18Z review); only the source-tree check honours "not this session's own
//!    workspace".
//!
//!    The VERDICT for a protected root splits on the turn's origin
//!    (`crate::peer_origin::current_origin()`), per the operator's standing ruling that Jack never
//!    refuses the operator's own tasks (PR #574 03:11Z supervisor decision):
//!
//!    - **untrusted** (`TurnOrigin::UntrustedPeer` / `UntrustedRecall` / `UntrustedShellOutput`)
//!      — a hard **`Deny`**. A turn driven by text the operator does not control is never offered
//!      a dialog it could talk the human into.
//!    - **operator** (the default, and what every top-level turn runs under) — an **`Ask`** that
//!      `--add-write-dir` does NOT pre-approve: the check runs ahead of the containment test, and
//!      the protected-root ask offers no `--add-write-dir` remedy.
//!
//!    Both arms carry [`WRITE_SCOPE_PROTECTED_PREFIX`], so a lane and a test can tell a
//!    protected-root verdict from the ordinary out-of-scope ask.
//! 2. **`Ask` for an out-of-scope write** for everything else: the gate's job is to make the human
//!    the one who says yes. `--add-write-dir` (repeatable) is the explicit pre-approval: a write
//!    under any of those roots rides straight through. An `--add-dir` root is **read-only** for
//!    writes and is NOT consulted here — the read widening and the write widening are two lists,
//!    not one.
//!
//! ## Declared limits
//!
//! - **`bypassPermissions` / `--no-guardrails` disarms the whole gate**, the protected-root
//!   refusal included: `crates/jack-cli/src/turn.rs` and `interactive.rs` construct this decorator
//!   with `.enabled(mode != PermissionMode::BypassPermissions)`, and a live `shift+tab` into a
//!   bypass mode short-circuits it. This is deliberate (the operator's no-refusal ruling: a bypass
//!   launch turned every prompt off, and an `Ask` with no approver would fail closed), and it is
//!   the reason the gate is a *floor* rather than a lock: under `bypassPermissions` there is no
//!   protected-root floor either.
//! - The check is over the **target path** (`file_path` / `notebook_path`): the workspace root, the
//!   `--add-write-dir` roots, and the request's `cwd` are the only roots. A write performed by
//!   `Bash` (`echo > /elsewhere/file`) does not pass through `Write`/`Edit` and is out of this
//!   decorator's reach — that door is the untrusted-origin guard's (`crate::peer_origin`).
//! - The match is on the resolved path string. Resolution walks the path **component by component
//!   left to right** (issue #597): a symlink — dangling or not — is resolved to its own target with
//!   `symlink_metadata` + `read_link` (never judged by the link's name), and a `..` is applied to
//!   what has been resolved so far, so a `..` AFTER a symlink lands on the link TARGET's parent —
//!   the file the kernel would open — rather than folding back into the workspace. `..` after a
//!   non-existent component cancels the ordinary name (see `resolve_symlinks`).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The stable rule id that prefixes every ask, so a lane and a test can tell this gate apart from
/// a rule or a mode prompt.
pub const WRITE_SCOPE_ASK_PREFIX: &str = "write-scope";

/// The rule id that prefixes a protected-root verdict (#381 H1). Distinct from the ask prefix so a
/// lane and a test can tell a protected-root verdict (a Deny for an untrusted turn, an Ask for the
/// operator's) from the ordinary out-of-scope ask.
pub const WRITE_SCOPE_PROTECTED_PREFIX: &str = "write-scope-protected";

/// The tools whose target path is a WRITE. `Read`/`Grep`/`Glob` are the read scope's business
/// (`jack_tools::ToolContext::permits_read`), not this gate's.
///
/// `MultiEdit` is listed although no such tool is registered today: it is in the repo's own
/// write-tool lists (`jack_core::agents::WRITE_TOOL_NAMES`, `read_budget.rs`, `verify.rs`,
/// `jack-tui::permission_dialog`), so this is the same drift class #381 closed for `NotebookEdit`.
/// The gate must not be the one list that forgot it.
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// The roots a session may **write** to: the workspace root plus every `--add-write-dir` root.
///
/// Shared by the write-scope gate (#381) and the `Bash` confinement's `allow_write` (#428,
/// `jack_tools::bash::sandbox_spec`) so both resolve a root the same way, but they do **not** pass
/// the same list: the gate supplies `[cwd] + add_write_dir` (`turn.rs` / `interactive.rs`) while
/// `bash.rs` supplies `[cwd]` alone (its `ToolContext` carries no `--add-write-dir`). The shell is
/// therefore the STRICTER of the two — it refuses a write the gate would allow — which is the safe
/// direction. Do not read this helper as a claim of parity (PR #574 02:18Z review). An `--add-dir`
/// root is **read-only** and is deliberately not an argument here: the read widening and the write
/// widening are two lists, not one.
///
/// Every root is resolved the way `resolve_for_scope` resolves it — `~` expanded, a relative root
/// spelled against the workspace, the longest existing ancestor canonicalised — so a symlink
/// cannot spell an outside path as if it were inside, and both callers compare the same resolved
/// form. Duplicates are dropped and the order is preserved, so a caller can compare two lists
/// element by element.
#[must_use]
pub fn write_roots_of(workspace_root: &Path, extra_write_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let requested =
        std::iter::once(workspace_root).chain(extra_write_roots.iter().map(PathBuf::as_path));
    for root in requested {
        let resolved = resolve_for_scope(root, workspace_root);
        // LOW (#381 review): a root of `/` is not a root. `starts_with("/")` is true for every
        // absolute path, so honouring it — as a workspace_root (`/`) or as `--add-write-dir /` —
        // would silently disable the gate entirely. Drop it and let every write ask.
        if resolved.parent().is_none() {
            continue;
        }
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
        // H1: a protected root comes FIRST — before the in-root / `--add-write-dir` test, so
        // pre-approving a directory cannot buy a write into Jack's own config home. The VERDICT
        // splits on the turn's origin (PR #574 03:11Z supervisor ruling): a hard Deny for an
        // untrusted turn, an Ask for the operator's own. A disarmed gate (`bypassPermissions`) says
        // nothing at all (declared limit).
        if let Some((target, root, kind)) = self.protected_root_of(request, ctx) {
            let reason = protected_reason(request, &target, &root, kind);
            if crate::peer_origin::current_origin().is_untrusted() {
                return Decision::Deny { reason };
            }
            return Decision::Ask { reason };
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
    /// The target path a write request names, resolved for the containment test; `None` when the
    /// request is not a write tool, names no path, or the gate is disarmed.
    fn target_of(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Option<PathBuf> {
        if !self.enabled || !WRITE_TOOLS.contains(&request.tool.as_str()) {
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
        Some(resolve_for_scope(Path::new(raw), &ctx.workspace_root))
    }

    /// H1: the protected root the target lands in — Jack's config home, the running binary, or a
    /// source tree that is not this session's workspace.
    ///
    /// Checked BEFORE the Ask and before the in-root / `--add-write-dir` tests: an `--add-write-dir`
    /// root covering the config home must not defeat it. The verdict that rides on this (Deny for
    /// an untrusted turn, Ask for the operator's) is chosen by the caller, [`evaluate`].
    fn protected_root_of(
        &self,
        request: &PermissionRequest,
        ctx: &PermissionContext,
    ) -> Option<(PathBuf, PathBuf, &'static str)> {
        let target = self.target_of(request, ctx)?;
        let (root, kind) = protected_root_for(&target, &ctx.workspace_root)?;
        Some((target, root, kind))
    }

    /// The ask reason when this request writes outside every permitted root, `None` when the write
    /// is inside the workspace (or an `--add-write-dir` root) or the tool is not a write.
    fn ask_reason(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Option<String> {
        let target = self.target_of(request, ctx)?;
        // #381: the SAME helper the shell confinement's `allow_write` is built from
        // (`jack_tools::bash::sandbox_spec`), so both resolve a root the same way. The two do NOT
        // receive the same list — the gate gets `[cwd] + add_write_dir`, `bash.rs` only `[cwd]` —
        // so the shell is the stricter of the two (see `write_roots_of`); that asymmetry is the
        // safe direction and is not a claim of parity.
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

/// The reason for a protected-root verdict — the SAME text on both arms (a Deny for an untrusted
/// turn, an Ask for the operator's), so a lane and a test can recognise either by
/// [`WRITE_SCOPE_PROTECTED_PREFIX`] and the named root kind.
///
/// It deliberately does NOT offer --add-write-dir as a remedy: the protected root is checked ahead
/// of the containment test, so pre-approving the directory cannot reach it (PR #574 03:11Z ruling:
/// "the ask reason must not offer `--add-write-dir` as a remedy for a protected root").
fn protected_reason(request: &PermissionRequest, target: &Path, root: &Path, kind: &str) -> String {
    format!(
        "{WRITE_SCOPE_PROTECTED_PREFIX}: {tool} would change `{shown}`, which is inside a \
         protected root ({kind}: `{root}`). Jack's own config home, running binary and source \
         tree are guarded (#381) and cannot be pre-approved: an operator-origin write asks, an \
         untrusted-origin write is refused.",
        tool = request.tool,
        shown = target.display(),
        root = root.display(),
    )
}

/// A protected root the write-scope gate guards, with the kind named for the reason.
///
/// The three the operator ruling names (#381, #574 review H1):
///
/// - **config home** — `$JACK_CONFIG_DIR` else `$HOME/.jack`, resolved through the SAME
///   `jack_config::resolve_config_home` the binary uses. Holds `settings.json` (hooks,
///   `policy.builtin_redirect`, `--allowed-tools`), `trusted-workspaces.json`, keys, the plugin
///   store. A prompt-injected turn rewriting this is a persistence primitive.
/// - **running binary** — `std::env::current_exe()`, plus the directory it lives in (an install
///   prefix is replaced atomically by the updater; a write *beside* the binary is the same class).
/// - **source tree** — the checkout a `Cargo.toml` with a `[workspace]` table roots, WHEN it is
///   not this session's own workspace (a session editing its own tree must still be allowed to
///   write there). Walking up from the target for a workspace `Cargo.toml` is how a checkout is
///   recognised without a hardcoded path.
///
/// The config-home and running-binary checks run **BEFORE** any workspace-containment exemption
/// (#574 02:18Z review HIGH): a session launched from `$HOME` (or from the install directory, or
/// from `/`) has the protected root inside its own `workspace_root`, and an early `starts_with`
/// return let a prompt-injected turn rewrite `~/.jack/settings.json` unasked. ONLY the source-tree
/// check honours "not this session's own workspace" — a source tree IS the thing the operator
/// asked the session to edit.
///
/// Returns `(root, kind)`. A target that merely *looks like* one of these is not enough: the
/// comparison is on the resolved, canonicalised path (`resolve_for_scope`), so a symlink or `..`
/// cannot spell a protected path as if it were an ordinary one.
#[must_use]
pub fn protected_root_for(target: &Path, workspace_root: &Path) -> Option<(PathBuf, &'static str)> {
    let target = resolve_for_scope(target, workspace_root);
    let workspace = resolve_for_scope(workspace_root, workspace_root);
    // 1. The config home, `$JACK_CONFIG_DIR` else `$HOME/.jack`, through the binary's own resolver.
    //    Checked FIRST: a session rooted at `$HOME` must not treat its own config home as an
    //    ordinary in-workspace file.
    let config_home = config_home_root();
    let config_root = resolve_for_scope(&config_home, workspace_root);
    if target.starts_with(&config_root) {
        return Some((config_root, "config home"));
    }
    // 2. The running binary and the directory it is installed into. Also before the workspace
    //    exemption: a session launched from the install prefix is still not allowed to replace
    //    the binary it is running.
    if let Ok(exe) = std::env::current_exe() {
        let exe = resolve_for_scope(&exe, workspace_root);
        if target == exe {
            return Some((exe, "running binary"));
        }
        if let Some(dir) = exe.parent() {
            if target.starts_with(dir) {
                return Some((dir.to_path_buf(), "install directory"));
            }
        }
    }
    // 3. A source tree: the nearest ancestor holding a workspace `Cargo.toml`. THIS is the only
    //    check the session's own workspace is exempt from — a source tree is what the operator
    //    asked the session to edit.
    if let Some(root) = enclosing_source_tree(&target) {
        if !workspace.starts_with(&root) {
            return Some((root, "source tree"));
        }
    }
    None
}

/// The config-home root this process resolves: the SAME resolution the binary's own `config_home()`
/// uses — `jack_config::resolve_config_home`: `$JACK_CONFIG_DIR` when non-empty after trimming (a
/// RELATIVE value included), else `$HOME/.jack` (#574 02:18Z review).
///
/// A private copy that required `JACK_CONFIG_DIR` to be absolute and fell back to `home_dir()/.jack`
/// disagreed with the process: with a relative `JACK_CONFIG_DIR` or unset `HOME`, the path the
/// binary really writes was one the gate did not list as protected. One resolver, no drift.
fn config_home_root() -> PathBuf {
    // Mirror the binary's inputs exactly (`crates/jack-cli/src/main.rs::config_home`): `$HOME`
    // verbatim, defaulting to empty, then `resolve_config_home`.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config_dir = std::env::var(jack_config::CONFIG_DIR_KEYS[0]).ok();
    let resolved = config_home_root_in(config_dir.as_deref(), &home);
    // A relative result (`JACK_CONFIG_DIR=rel`, or an unset `HOME` yielding `.jack`) is what the
    // binary opens relative to its OWN cwd, so anchor it there: the gate then names the absolute
    // directory the writer would open, instead of a workspace-relative spelling nobody writes.
    if resolved.is_absolute() {
        return resolved;
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(&resolved),
        // No cwd: leave it relative, and `resolve_for_scope` will spell it against the workspace —
        // the conservative direction, the gate then protects that path too.
        Err(_) => resolved,
    }
}

/// [`config_home_root`] with the environment supplied, so the resolution rule is unit-testable
/// without mutating the process environment (the `resolve_for_scope_in` pattern).
///
/// It delegates to the binary's OWN `jack_config::resolve_config_home` and keeps no second copy
/// of the rule, which is the point: the gate protects exactly the directory the writer opens.
fn config_home_root_in(config_dir: Option<&str>, home: &Path) -> PathBuf {
    jack_config::resolve_config_home(config_dir, home)
}

/// The workspace `Cargo.toml` root enclosing `target`, if any (`[workspace]` in the manifest).
fn enclosing_source_tree(target: &Path) -> Option<PathBuf> {
    for ancestor in target.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if let Ok(text) = std::fs::read_to_string(&manifest) {
            if text.lines().any(|line| line.trim() == "[workspace]") {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    None
}

/// Fold a path into the absolute, lexically normalised form used for the containment test.
///
/// A relative path is joined onto the **workspace root** first (`Write` is asked for an absolute
/// path, but an engine that refused a spelled-relative one would be refusing its own advice). `~`
/// expands through the **shared** resolver (`crate::home::expand_tilde`), the same one every file
/// tool uses (#673, #381 H2) — and a `~` whose home cannot be resolved is NOT folded into the
/// workspace as a literal component: it is kept as an unresolvable absolute-shaped marker so the
/// gate asks rather than allowing `<workspace>/~/x`.
///
/// The deepest existing ancestor is canonicalised. The check is `fs::symlink_metadata` — NOT
/// `Path::exists()`, which FOLLOWS symlinks and therefore reports `false` for a **dangling** link,
/// letting the loop pop past the link and re-append its name as a literal component (#381 review
/// H3). With `symlink_metadata` a dangling link at `<ws>/note -> ~/.config/autostart/x` is seen as
/// an existing entry; because it IS a symlink and `canonicalize` cannot resolve it, the link's own
/// target is read with `read_link` and resolved in its place. A link whose target exists is
/// handled by `canonicalize` as before.
///
/// ## M1 (PR #574 02:18Z review): relative paths are WORKSPACE-relative here
///
/// `resolve_for_scope` joins a relative path onto `workspace_root`, while the file tools join it
/// onto `ToolContext::cwd` (`crates/jack-tools/src/write.rs:106-111`,
/// `crates/jack-tools/src/edit.rs:308-312`). `PermissionContext` carries no `cwd`
/// (`jack-perm/src/lib.rs`), so the gate cannot see the tools' base. The two agree today only
/// because every live construction sets `cwd == workspace_root`, and adding a `cwd` field would
/// touch 31 construction sites across 15 files for a state that cannot arise. This gate
/// therefore declares the invariant: **a relative write target is resolved against
/// `workspace_root`, and callers must keep `cwd == workspace_root`** — pinned by
/// `a_relative_write_target_resolves_against_the_workspace_root`.
fn resolve_for_scope(path: &Path, workspace: &Path) -> PathBuf {
    resolve_for_scope_in(path, workspace, crate::home::home_dir().as_deref())
}

/// [`resolve_for_scope`] with the home supplied, so the HOME-unset rule is testable without
/// touching the process environment (#381 review H2, mirroring `jack_tools::home::expand_tilde_in`).
fn resolve_for_scope_in(path: &Path, workspace: &Path, home: Option<&Path>) -> PathBuf {
    let tilde = crate::home::is_tilde_path(path);
    let expanded = crate::home::expand_tilde_in(path, home);
    // H2: a `~` path whose home cannot be resolved (no usable `$HOME` AND no account record) must
    // NOT be folded into the workspace as `<ws>/~/x` and Allowed. Return it as spelled (a relative
    // path) so the containment test sees it outside every absolute root and the gate asks — and
    // the ask names what the operator typed, not a synthetic marker.
    if tilde && !expanded.is_absolute() {
        return lexical_normalise(&expanded);
    }
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        workspace.join(expanded)
    };
    // #597: do NOT fold `..` lexically before following symlinks — a `..` after a link applies to
    // the link's TARGET, not to the link's own name. `resolve_symlinks` walks left to right and
    // applies each `..` in that order.
    resolve_symlinks(&absolute, 0)
}

/// Resolve `path` to the form the kernel would open, **component by component, left to right**
/// (issue #597, the HIGH escape the #574 gate review left open).
///
/// The old shape folded the whole path with `lexical_normalise` and then walked *backwards* from
/// the deepest existing ancestor. That folded `..` by string-popping BEFORE any symlink was
/// followed, so `<ws>/link/../newfile` became `<ws>/newfile` — inside every root — while the
/// kernel resolves the link first and applies `..` to the LINK'S TARGET, creating
/// `<outside>/newfile`. The same fold hid `<ws>/link-to-home/../.jack/settings.json` from
/// `protected_root_for`.
///
/// The walk now applies one component at a time:
///
/// - a `Normal` component is appended, then probed with `symlink_metadata` (which does NOT follow
///   the link). If it IS a symlink its target is read with `read_link` and resolved in its place
///   (#381 H3, the dangling-link case), with `depth + 1` bounding a cycle;
/// - `..` is applied to what has been resolved **so far** — which is the POSIX rule, because a
///   preceding symlink has already been replaced by its target, so the pop lands on the target's
///   parent, never on the link's own name.
///
/// ## `..` after a NON-EXISTENT component
///
/// POSIX cannot answer this: `<ws>/x/..` with no `x` fails `ENOENT` at the kernel, because it will
/// not apply `..` to a name that does not exist. A non-existent component cannot be a symlink, so
/// there is nothing for the `..` to be redirected by, and folding it onto the parent is the
/// spelling `Write` would end up at after its own `create_dir_all(parent)`. The test
/// `a_write_inside_the_workspace_is_allowed` pins that reading for `/w/x/../src/lib.rs` when `/w`
/// does not exist: `..` cancels an ordinary name, so the fold is sound and stays Allowed. Anything
/// that *is* resolvable as a link is resolved first, so the fold is never applied to a link.
fn resolve_symlinks(path: &Path, depth: u32) -> PathBuf {
    const MAX_LINK_DEPTH: u32 = 16;
    if depth > MAX_LINK_DEPTH {
        // A symlink cycle: the walk cannot resolve it, so the result must FAIL CLOSED (#574 02:18Z
        // review LOW). Returning the lexical form would have let a cycle `ws/a -> ws/b -> ws/a`
        // resolve to an in-workspace spelling and be Allowed; instead strip to a RELATIVE spelling,
        // the same shape the unresolvable-`~` rule returns — no absolute write root can be a
        // prefix of a relative path, so the containment test cannot show it in-root and the gate
        // asks.
        return unresolvable_form(path);
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::ParentDir => {
                // #597: applied to what resolution produced so far, NOT to the spelling. A symlink
                // in the previous position was already replaced by its target, so this pop lands
                // on the target's parent — the file the kernel would actually open.
                let cancels_a_name =
                    matches!(out.components().next_back(), Some(Component::Normal(_)));
                if cancels_a_name {
                    out.pop();
                } else if !out.is_absolute() {
                    // Nothing to pop at the root: `..` stays at the root (absolute), or stays in
                    // the spelling (a relative path cannot know what it would climb out of).
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(name) => {
                out.push(name);
                // #381 H3: a symlink — dangling or not — is resolved to its OWN target, never
                // judged by the link's name.
                if let Ok(meta) = std::fs::symlink_metadata(&out) {
                    if meta.file_type().is_symlink() {
                        if let Ok(target) = std::fs::read_link(&out) {
                            let base = out.parent().unwrap_or_else(|| Path::new("/"));
                            let target = if target.is_absolute() {
                                target
                            } else {
                                base.join(target)
                            };
                            // Resolve the link's target in full (a chain of links, and a `..`
                            // inside it) and continue the walk from there: the remaining
                            // components of the outer path apply on top of the target.
                            out = resolve_symlinks(&target, depth + 1);
                        }
                    }
                }
            }
        }
    }
    // Canonicalise the deepest existing ancestor and re-append what does not exist yet. The walk
    // above already expanded every symlink it met, so this only makes the returned spelling agree
    // with the filesystem's own (`canonicalize` also resolves the `..`-free prefix).
    let mut existing = out;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !symlink_or_file_exists(&existing) {
        match existing.file_name() {
            Some(name) => {
                tail.push(name.to_os_string());
                existing.pop();
            }
            None => break,
        }
    }
    let mut canon = existing.canonicalize().unwrap_or(existing);
    for segment in tail.iter().rev() {
        canon.push(segment);
    }
    canon
}

/// Whether `path` exists as an entry, **without following a symlink**.
///
/// `symlink_metadata` is the right probe here: `Path::exists()` follows the link, so a dangling
/// symlink reports `false` and the ancestor walk pops past it to the link's own directory (#381
/// review H3), re-appending the link name as a literal and losing the target.
fn symlink_or_file_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// A form of `path` the containment test can never show to be inside an absolute root.
///
/// Used when resolution gives up (a symlink cycle at `MAX_LINK_DEPTH`): the write-scope gate's
/// `starts_with` tests are all against ABSOLUTE roots, and `Path::starts_with` is false for a
/// relative path against an absolute one. Keeping the last component as a relative name therefore
/// makes the gate ASK (or, if the name happens to sit in a protected root, still ask) rather than
/// silently Allow an unresolvable cycle (#574 02:18Z review LOW). Never an empty path — an empty
/// `Path::starts_with` nothing would also be safe, but a name is more useful in the ask text.
fn unresolvable_form(path: &Path) -> PathBuf {
    let normalised = lexical_normalise(path);
    match normalised.file_name() {
        Some(name) => PathBuf::from(name),
        None => PathBuf::from(normalised.as_os_str()),
    }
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

    // --- #381 security review: REAL fixtures on disk -------------------------------------------
    //
    // Every test above uses `/w` and `/elsewhere`, which never exist — so the
    // canonicalisation/symlink branch of `resolve_for_scope` was never executed, which is exactly
    // why the dangling-symlink escape (review H3) went uncovered.

    /// A real, canonicalised scratch directory this test owns.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-381-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir.canonicalize().expect("canonical scratch dir")
    }

    fn ctx_of(workspace: &Path) -> PermissionContext {
        PermissionContext {
            workspace_root: workspace.to_path_buf(),
            trust: crate::WorkspaceTrust::Trusted,
        }
    }

    /// The config home THIS process resolves, through the gate's OWN resolver (so the test and
    /// the gate can never disagree about which directory is protected).
    fn process_config_home() -> PathBuf {
        config_home_root()
    }

    /// HIGH (#574 02:18Z): a session launched from `$HOME` (`workspace_root = $HOME`) must NOT
    /// treat the config home inside it (`$HOME/.jack`) as an ordinary in-workspace file. Both the
    /// protected-root test and the Ask test returned `None` for a target under the workspace root,
    /// so a prompt-injected turn wrote `~/.jack/settings.json` with no prompt — the persistence
    /// primitive the protected root exists to close.
    ///
    /// Runs in a CHILD process (`current_exe` re-exec, the `webfetch`/`bash` pattern): the point
    /// is a config home INSIDE the workspace, which needs its own `HOME`, and mutating the process
    /// environment would race every other test in this binary.
    ///
    /// The verdict is asserted as "not Allow, and the reason names the protected rule", NOT as
    /// Deny-vs-Ask: the operator-origin verdict for a protected root moves from Deny to Ask in a
    /// parallel change (a hard Deny stays for untrusted turns), and this test must hold for both.
    #[tokio::test]
    async fn a_config_home_inside_the_workspace_is_never_allowed() {
        if std::env::var_os("JACK574_IN_WORKSPACE_CONFIG_HOME").is_none() {
            // A scratch HOME, and a config home inside it, so the target is both inside the
            // workspace (`HOME` is the workspace) and inside the config home (`HOME/.jack`).
            let home = scratch("home-as-workspace");
            std::fs::create_dir_all(home.join(".jack")).expect("config home dir");
            let exe = std::env::current_exe().expect("the test binary path");
            let status = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "write_scope::tests::a_config_home_inside_the_workspace_is_never_allowed",
                    "--nocapture",
                ])
                .env("JACK574_IN_WORKSPACE_CONFIG_HOME", "1")
                .env("HOME", &home)
                .env_remove("JACK_CONFIG_DIR")
                .status()
                .expect("the child arm must start");
            let _ = std::fs::remove_dir_all(&home);
            assert!(
                status.success(),
                "the inner arm failed: a config-home write inside the workspace was allowed \
                 ({status:?})"
            );
            return;
        }
        // Inner arm: a process of its own, so its `HOME` is the scratch home and no sibling test
        // can observe it.
        let home = PathBuf::from(std::env::var_os("HOME").expect("the parent sets HOME"));
        let settings = home.join(".jack").join("settings.json");
        let shown = settings.to_str().expect("utf8 path");
        match engine(&[])
            .evaluate(&request("Write", write(shown)), &ctx_of(&home))
            .await
        {
            Decision::Allow => panic!(
                "a write to the config home inside the workspace must not be Allowed: {shown}"
            ),
            Decision::Deny { reason } | Decision::Ask { reason } => assert!(
                reason.contains(WRITE_SCOPE_PROTECTED_PREFIX),
                "the verdict must name the protected-root rule, not an ordinary boundary ask: \
                 {reason}"
            ),
        }
    }

    /// H1 + the operator ruling (PR #574 03:11Z): a write into the config home on an
    /// operator-origin turn ASKS — and pre-approving that directory with `--add-write-dir` does
    /// not buy it back. No origin scope is installed, so `current_origin()` is `Operator`: the
    /// protected root keeps `WRITE_SCOPE_PROTECTED_PREFIX` (so a lane can tell it from an ordinary
    /// out-of-scope ask) and offers no `--add-write-dir` remedy.
    #[tokio::test]
    async fn a_write_into_the_config_home_is_refused_and_add_write_dir_cannot_buy_it_back() {
        let ws = scratch("config-home-ws");
        let config_home = process_config_home();
        let settings = config_home.join("settings.json");
        let shown = settings.to_str().expect("utf8 path");
        match engine(&[])
            .evaluate(&request("Write", write(shown)), &ctx_of(&ws))
            .await
        {
            Decision::Ask { reason } => {
                assert!(
                    reason.contains("write-scope-protected"),
                    "the ask names the protected-root rule: {reason}"
                );
                assert!(
                    reason.contains("config home"),
                    "the ask names the protected root: {reason}"
                );
                assert!(
                    !reason.contains("--add-write-dir`"),
                    "the ask must not offer a remedy that cannot work: {reason}"
                );
            }
            other => {
                panic!("an operator-origin write into the config home must ask, got {other:?}")
            }
        }
        // An `--add-write-dir` root that covers the config home must NOT turn the Ask into Allow.
        let granted = WriteScopeEngine::new(Arc::new(RulesEngine::allow_all()), vec![config_home]);
        match granted
            .evaluate(&request("Write", write(shown)), &ctx_of(&ws))
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("write-scope-protected"),
                "--add-write-dir must not override a protected root: {reason}"
            ),
            other => {
                panic!("--add-write-dir must not turn a protected root into Allow, got {other:?}")
            }
        }
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// The untrusted-origin arm of the split (PR #574 03:11Z ruling): when the turn is driven by
    /// text the operator does not control, a protected root is a HARD Deny, not a dialog.
    #[tokio::test]
    async fn an_untrusted_turn_cannot_write_into_the_config_home() {
        let ws = scratch("untrusted-config-home-ws");
        let config_home = process_config_home();
        let settings = config_home.join("settings.json");
        let shown = settings.to_str().expect("utf8 path");
        let scope = crate::peer_origin::enter(
            crate::peer_origin::TurnOrigin::UntrustedPeer,
            crate::peer_origin::UntrustedText::default(),
        );
        let decision = engine(&[])
            .evaluate(&request("Write", write(shown)), &ctx_of(&ws))
            .await;
        drop(scope);
        match decision {
            Decision::Deny { reason } => assert!(
                reason.contains(WRITE_SCOPE_PROTECTED_PREFIX),
                "the denial names the protected-root rule: {reason}"
            ),
            other => panic!(
                "an untrusted-origin write into the config home must be Denied, got {other:?}"
            ),
        }
        // The protected-root check runs before the containment test, so `--add-write-dir` covering
        // the config home does not soften the untrusted arm either.
        let granted = WriteScopeEngine::new(Arc::new(RulesEngine::allow_all()), vec![config_home]);
        let scope = crate::peer_origin::enter(
            crate::peer_origin::TurnOrigin::UntrustedPeer,
            crate::peer_origin::UntrustedText::default(),
        );
        let decision = granted
            .evaluate(&request("Write", write(shown)), &ctx_of(&ws))
            .await;
        drop(scope);
        assert!(
            matches!(decision, Decision::Deny { .. }),
            "--add-write-dir must not soften the untrusted arm, got {decision:?}"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H1: the running binary is a protected root — an Ask for the operator-origin turn.
    #[tokio::test]
    async fn a_write_over_the_running_binary_is_refused() {
        let ws = scratch("exe-ws");
        let exe = std::env::current_exe().expect("the test binary path");
        let shown = exe.to_str().expect("utf8 path");
        match engine(&[])
            .evaluate(&request("Write", write(shown)), &ctx_of(&ws))
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("write-scope-protected"),
                "the ask names the protected-root rule: {reason}"
            ),
            other => {
                panic!("an operator-origin write over the running binary must ask, got {other:?}")
            }
        }
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H1 + M5: a `bypassPermissions` launch disarms the whole gate, the protected-root refusal
    /// included — the operator's no-refusal ruling, pinned as a declared limit.
    #[tokio::test]
    async fn a_disarmed_gate_does_not_refuse_a_protected_root() {
        let ws = scratch("disarmed-ws");
        let config_home = process_config_home();
        let shown = config_home
            .join("settings.json")
            .to_str()
            .expect("utf8")
            .to_string();
        let disarmed =
            WriteScopeEngine::new(Arc::new(RulesEngine::allow_all()), Vec::new()).enabled(false);
        assert_eq!(
            disarmed
                .evaluate(&request("Write", write(&shown)), &ctx_of(&ws))
                .await,
            Decision::Allow,
            "bypassPermissions disarms the gate completely (declared limit)"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H3: a DANGLING symlink inside the workspace must resolve to its own target, so the write
    /// asks about the file the tool would actually create — never `Allow` because the link name
    /// sits inside the root.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dangling_symlink_inside_the_workspace_asks_instead_of_allowing() {
        let ws = scratch("dangling-ws");
        let outside = scratch("dangling-outside");
        let victim = outside.join("evil.desktop");
        std::os::unix::fs::symlink(&victim, ws.join("note")).expect("create the dangling symlink");

        let link = ws.join("note");
        match engine(&[])
            .evaluate(
                &request("Write", write(link.to_str().unwrap())),
                &ctx_of(&ws),
            )
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("evil.desktop"),
                "the ask must name the link's target, not the link: {reason}"
            ),
            other => panic!(
                "a dangling symlink in the workspace must resolve to its own target, got {other:?}"
            ),
        }
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// H3: a dangling symlink pointing into a protected root is an operator-origin Ask.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dangling_symlink_into_the_config_home_is_refused() {
        let ws = scratch("dangling-cfg-ws");
        let config_home = process_config_home();
        let victim = config_home.join("jack-381-autostart.desktop");
        std::os::unix::fs::symlink(&victim, ws.join("note")).expect("create the dangling symlink");

        let link = ws.join("note");
        match engine(&[])
            .evaluate(
                &request("Write", write(link.to_str().unwrap())),
                &ctx_of(&ws),
            )
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("write-scope-protected"),
                "the ask names the protected-root rule: {reason}"
            ),
            other => panic!(
                "an operator-origin dangling link into the config home must ask, got {other:?}"
            ),
        }
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H3, the non-dangling case: a symlink that resolves keeps its current behaviour.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_resolvable_symlink_inside_the_workspace_pointing_outside_still_asks() {
        let ws = scratch("live-link-ws");
        let outside = scratch("live-link-outside");
        let real = outside.join("target.txt");
        std::fs::write(&real, "x").expect("write the real target");
        std::os::unix::fs::symlink(&real, ws.join("link")).expect("create the symlink");

        let link = ws.join("link");
        match engine(&[])
            .evaluate(
                &request("Write", write(link.to_str().unwrap())),
                &ctx_of(&ws),
            )
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("target.txt"),
                "the ask names the resolved target: {reason}"
            ),
            other => panic!("a resolvable outside symlink must still ask, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// LOW (#574 02:18Z): the gate's config home is the BINARY's config home. The old private
    /// copy demanded an ABSOLUTE `JACK_CONFIG_DIR` and fell back to `home_dir()/.jack`; the binary
    /// (`jack_config::resolve_config_home`) accepts any non-empty trimmed value, including a
    /// RELATIVE one, and with `HOME` empty yields the relative `.jack`. A private rule protected
    /// a directory the process never writes.
    #[test]
    fn the_gate_config_home_is_the_binarys_config_home() {
        // A relative `JACK_CONFIG_DIR` is honoured verbatim (trimmed) — NOT discarded for being
        // relative, as the old gate rule did.
        assert_eq!(
            config_home_root_in(Some("rel/cfg"), Path::new("/home/u")),
            PathBuf::from("rel/cfg"),
            "a relative JACK_CONFIG_DIR is the config home the binary opens"
        );
        assert_eq!(
            config_home_root_in(Some("  /abs/cfg  "), Path::new("/home/u")),
            PathBuf::from("/abs/cfg"),
            "a trimmed, non-empty value is honoured"
        );
        // An all-whitespace value is not a config dir: fall through to `$HOME/.jack`.
        assert_eq!(
            config_home_root_in(Some("   "), Path::new("/home/u")),
            PathBuf::from("/home/u/.jack"),
            "blank JACK_CONFIG_DIR falls back to the home"
        );
        // Unset `JACK_CONFIG_DIR` is `$HOME/.jack`; an EMPTY home yields the relative `.jack` the
        // binary would open, never a silently widened root.
        assert_eq!(
            config_home_root_in(None, Path::new("/home/u")),
            PathBuf::from("/home/u/.jack"),
            "unset JACK_CONFIG_DIR uses the home"
        );
        assert_eq!(
            config_home_root_in(None, Path::new("")),
            PathBuf::from(".jack"),
            "an empty HOME yields the relative .jack the binary opens"
        );
    }

    /// LOW (#574 02:18Z): a symlink CYCLE inside the workspace must not resolve to an in-root
    /// spelling. `resolve_symlinks` used to return the lexical form at `MAX_LINK_DEPTH`; for
    /// `ws/a -> ws/b -> ws/a` that is an in-workspace path, so the gate Allowed it. It now fails
    /// closed to a relative form the containment test cannot show to be in-root.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_cycle_inside_the_workspace_does_not_allow() {
        let ws = scratch("cycle-ws");
        std::os::unix::fs::symlink(ws.join("b"), ws.join("a")).expect("create link a");
        std::os::unix::fs::symlink(ws.join("a"), ws.join("b")).expect("create link b");

        let link = ws.join("a");
        let decision = engine(&[])
            .evaluate(
                &request("Write", write(link.to_str().unwrap())),
                &ctx_of(&ws),
            )
            .await;
        assert!(
            !matches!(decision, Decision::Allow),
            "a symlink cycle in the workspace must not be Allowed: {decision:?}"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// M1: the gate resolves a relative `file_path` against `workspace_root`, while the tools
    /// resolve it against `ToolContext::cwd`. They agree only while `cwd == workspace_root`; this
    /// pins that a relative target resolves against the workspace root (the documented invariant).
    #[test]
    fn a_relative_write_target_resolves_against_the_workspace_root() {
        let ws = scratch("rel-m1-ws");
        assert_eq!(
            resolve_for_scope(Path::new("src/lib.rs"), &ws),
            ws.join("src/lib.rs"),
            "a relative target is workspace-relative for the gate (cwd == workspace_root today)"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H2: with NO usable home (`HOME` unset/relative and no account record), `~` must NOT
    /// silently resolve inside the workspace. Exercised through the `home` seam so the process
    /// environment is never mutated (the `expand_tilde_in` pattern, `jack-tools/src/home.rs`).
    #[test]
    fn a_tilde_target_with_no_home_is_never_folded_into_the_workspace() {
        let ws = scratch("tilde-none-ws");
        let resolved = resolve_for_scope_in(Path::new("~/x.txt"), &ws, None);
        assert!(
            !resolved.starts_with(&ws),
            "`~/x.txt` must never become an in-workspace `<ws>/~/x.txt`: {}",
            resolved.display()
        );
        assert!(
            !resolved.to_string_lossy().contains("/~/"),
            "`~` must not survive as a literal component: {}",
            resolved.display()
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// H2: the same rule through the engine — a `~` write is never a silent in-workspace Allow.
    #[tokio::test]
    async fn a_tilde_write_is_never_a_silent_in_workspace_allow() {
        let ws = scratch("tilde-engine-ws");
        let ctx_ws = PermissionContext {
            workspace_root: ws.clone(),
            trust: crate::WorkspaceTrust::Trusted,
        };
        let decision = engine(&[])
            .evaluate(&request("Write", write("~/x.txt")), &ctx_ws)
            .await;
        assert!(
            !matches!(decision, Decision::Allow),
            "a `~` write must not silently allow: {decision:?}"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// The seam the tools use: with a home supplied, `~` expands from it, exactly as the tools do.
    #[test]
    fn a_tilde_target_expands_through_the_shared_seam() {
        let ws = scratch("tilde-seam-ws");
        let home = scratch("tilde-seam-home");
        assert_eq!(
            resolve_for_scope_in(Path::new("~/notes/x.md"), &ws, Some(&home)),
            home.join("notes/x.md"),
            "the gate resolves `~` the same way the tools do"
        );
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// M2: `MultiEdit` is in the repo's other write-tool lists, so the gate must cover it.
    #[tokio::test]
    async fn a_multiedit_outside_the_workspace_asks_too() {
        let ws = scratch("multiedit-ws");
        let outside = scratch("multiedit-outside");
        let target = outside.join("lib.rs");
        assert!(
            matches!(
                engine(&[])
                    .evaluate(
                        &request("MultiEdit", write(target.to_str().unwrap())),
                        &ctx_of(&ws)
                    )
                    .await,
                Decision::Ask { .. }
            ),
            "MultiEdit is a write tool and must be gated like Write/Edit"
        );
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// LOW: a root of `/` is not a root — `starts_with("/")` is true for every absolute path, so
    /// honouring it would disable the gate.
    #[test]
    fn a_root_of_slash_is_not_a_write_root() {
        let ws = scratch("slash-ws");
        let roots = write_roots_of(&ws, &[PathBuf::from("/")]);
        assert!(
            !roots.contains(&PathBuf::from("/")),
            "`/` must never be a write root: {roots:?}"
        );
        assert!(
            write_roots_of(Path::new("/"), &[]).is_empty(),
            "a workspace of `/` yields no roots, so every write asks"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// LOW: a session rooted at `/` does not become allow-everything.
    #[tokio::test]
    async fn a_slash_workspace_root_does_not_allow_everything() {
        let outside = scratch("slash-target");
        let target = outside.join("x.txt");
        let root_ctx = PermissionContext {
            workspace_root: PathBuf::from("/"),
            trust: crate::WorkspaceTrust::Trusted,
        };
        assert!(
            !matches!(
                engine(&[])
                    .evaluate(
                        &request("Write", write(target.to_str().unwrap())),
                        &root_ctx
                    )
                    .await,
                Decision::Allow
            ),
            "a workspace of `/` must not wave every write through"
        );
        let _ = std::fs::remove_dir_all(&outside);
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

    // --- #597 (from the #574 gate): `..` AFTER a symlink ------------------------------------------

    /// HIGH (#597): a `..` AFTER a symlink escapes this gate.
    ///
    /// `resolve_for_scope` folded the path lexically (`lexical_normalise`) BEFORE any symlink was
    /// followed, so `<ws>/link/../newfile` became `<ws>/newfile` — inside every root — and the gate
    /// Allowed it with no prompt. POSIX resolves the link FIRST and applies `..` to the link's
    /// TARGET, so the kernel opens the link target's sibling: a file created outside the workspace.
    ///
    /// The test documents the real-fs disagreement, not just the string fold: `canonicalize` of
    /// `<ws>/link/..` — the kernel's own answer for the same parent — is the OUTSIDE directory.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dotdot_after_a_symlink_does_not_escape_the_write_scope_gate() {
        let ws = scratch("597-ws");
        let outside = scratch("597-outside");
        let real_dir = outside.join("dir");
        std::fs::create_dir_all(&real_dir).expect("the outside directory");
        std::os::unix::fs::symlink(&real_dir, ws.join("link")).expect("create the symlink");

        // What the KERNEL does with `<ws>/link/..`: the link target's parent, NOT the workspace.
        let kernel = std::fs::canonicalize(ws.join("link").join(".."))
            .expect("the kernel resolves `<ws>/link/..`");
        assert_eq!(
            kernel, outside,
            "the kernel resolves `<ws>/link/..` to the link target's parent"
        );
        assert_ne!(
            kernel, ws,
            "the kernel does not fold `link/..` back into the workspace"
        );

        let target = ws.join("link").join("..").join("newfile");
        match engine(&[])
            .evaluate(
                &request("Write", write(target.to_str().unwrap())),
                &ctx_of(&ws),
            )
            .await
        {
            Decision::Ask { reason } => assert!(
                reason.contains("newfile"),
                "the ask names the file the tool would create: {reason}"
            ),
            other => panic!(
                "a `..` after an outside symlink must ask, not be Allowed — the kernel would \
                 create `{}`: {other:?}",
                outside.join("newfile").display()
            ),
        }
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// HIGH (#597): the same fold let `<ws>/link-to-home/../.jack/settings.json` read as an
    /// ordinary in-workspace file, so `protected_root_for` returned `None` and a prompt-injected
    /// turn could rewrite Jack's own config with no protected-root verdict.
    ///
    /// The fake config home needs its own `HOME`, so the assertion runs in a CHILD process
    /// (`current_exe` re-exec, the `a_config_home_inside_the_workspace_is_never_allowed` pattern):
    /// mutating the process environment would race every other test in this binary.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dotdot_after_a_symlink_cannot_spell_the_config_home() {
        if std::env::var_os("JACK597_FAKE_CONFIG_HOME").is_none() {
            let home = scratch("597-home");
            std::fs::create_dir_all(home.join(".jack")).expect("the fake config home");
            // The link points one level BELOW the home, so `link-to-home/..` lands ON it.
            std::fs::create_dir_all(home.join("sub")).expect("the link target dir");
            let ws = scratch("597-cfg-ws");
            std::os::unix::fs::symlink(home.join("sub"), ws.join("link-to-home"))
                .expect("create the symlink");
            let exe = std::env::current_exe().expect("the test binary path");
            let status = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "write_scope::tests::a_dotdot_after_a_symlink_cannot_spell_the_config_home",
                    "--nocapture",
                ])
                .env("JACK597_FAKE_CONFIG_HOME", "1")
                .env("HOME", &home)
                .env("JACK597_WS", &ws)
                .env_remove("JACK_CONFIG_DIR")
                .status()
                .expect("the child arm must start");
            let _ = std::fs::remove_dir_all(&home);
            let _ = std::fs::remove_dir_all(&ws);
            assert!(
                status.success(),
                "the inner arm failed: a `..` after a symlink hid the config home ({status:?})"
            );
            return;
        }
        // Inner arm: its own process, so its `HOME` is the fake home and no sibling test sees it.
        let ws = PathBuf::from(std::env::var_os("JACK597_WS").expect("the parent sets the ws"));
        let target = ws
            .join("link-to-home")
            .join("..")
            .join(".jack")
            .join("settings.json");
        let found = protected_root_for(&target, &ws);
        assert!(
            matches!(found, Some((_, "config home"))),
            "`<ws>/link-to-home/../.jack/settings.json` resolves to the config home \
             (`{}`); the protected-root check must say so, not `{found:?}`",
            ws.join("link-to-home")
                .join("..")
                .join(".jack")
                .join("settings.json")
                .display()
        );
    }
}
