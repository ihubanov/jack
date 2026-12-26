//! `EnterWorktree` / `ExitWorktree` — the session's own git worktree, mid-session (#431).
//!
//! The model-facing shape (`name`, `description`, `input_schema`) is the capture in
//! `conformance/fixtures/tools/tools.json` (idx 6 and 8) and the two description files beside the
//! other tools. What the pair *does* comes from that captured description; **no invocation capture
//! exists for either tool**, so the observable outcomes here are contract-level, not observed.
//!
//! # Why this lives in `jack-cli` and not `jack-tools`
//!
//! The checkout must follow one convention, and that convention already has one implementation:
//! [`crate::subagents::Worktree`], which `isolation: "worktree"` spawns use (#397) and which the
//! interactive `-w, --worktree` launch uses since !1038. Growing a second one in a second crate
//! would give the machine two worktree layouts. So the state that both tools share is built on
//! `Worktree`, and it is registered into the session's [`ToolSet`] exactly where the `Monitor`
//! sink is wired (the interactive host, which owns a cwd to switch).
//!
//! # Why the interactive path only
//!
//! `-p` creates no worktree (observed: `docs/spec/core/observation-sweep-noninteractive.md`
//! §#167, and the same reason `-w` is a declared non-coverage there). A headless run has no
//! session cwd to re-root and no later turn that would see the switch, so the tools are not
//! registered on that path rather than registered-and-refused.
//!
//! # The current-turn caveat, stated rather than hidden
//!
//! A tool call cannot re-scope the turn that is running it: the agent's `ToolContext` for this
//! turn was built before the call. So `EnterWorktree` re-roots the session for **subsequent**
//! turns and for every tool the session runs afterwards; a later call in the *same* turn still
//! sees the previous cwd. Each result says so, so the model reads where it now is instead of
//! assuming it moved.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jack_tools::{Outcome, Tool, ToolContext};
use serde_json::{json, Value};

use crate::subagents::Worktree;

/// The name the model calls to enter a worktree (captured).
pub const ENTER_WORKTREE: &str = "EnterWorktree";

/// The name the model calls to leave it (captured).
pub const EXIT_WORKTREE: &str = "ExitWorktree";

/// The captured model-facing text, verbatim (see the module docs). Re-exported from `jack-tools`
/// rather than embedded again: the capture check (`ops/tool-descriptions-gate.py`) requires an
/// `include_str!` under `crates/jack-tools/src`, and one copy keeps this text from drifting.
const ENTER_DESCRIPTION: &str = jack_tools::ENTER_WORKTREE_DESCRIPTION;

/// The captured model-facing text, verbatim (see the module docs).
const EXIT_DESCRIPTION: &str = jack_tools::EXIT_WORKTREE_DESCRIPTION;

/// The longest total name the capture allows (it says "max 64 chars total").
const MAX_NAME_CHARS: usize = 64;

/// How a host shows that the session moved: the new root, and the one line to print. Sync and
/// display-only — the interactive host points its renderer at the root and sends the line to its
/// transcript; a test host records it.
pub type Announce = Arc<dyn Fn(&Path, &str) + Send + Sync>;

/// The session's worktree state, shared by the two tools that change it.
///
/// One guard behind one lock: `EnterWorktree` puts a checkout in, `ExitWorktree` takes it out, and
/// both are called from tool bodies that run concurrently with nothing else — but a lock keeps the
/// "already in a worktree" refusal atomic against a second call in the same turn.
pub struct WorktreeSession {
    /// The checkout this session entered, when it is in one. `None` before `EnterWorktree` and
    /// after a `remove`; `Some` after a `keep` only until the session ends (the capture's rule is
    /// that a kept checkout is still left: the session is back on the original directory).
    active: Mutex<Option<Worktree>>,
    /// Where the session was before entering — what `ExitWorktree` restores.
    origin: Mutex<Option<PathBuf>>,
}

impl std::fmt::Debug for WorktreeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `try_lock`, never `lock`: a formatter runs from anywhere (a panic message, a test
        // failure while the guard is held), and a blocking `lock` there would self-deadlock — a
        // `std::sync::Mutex` is not reentrant.
        let active = self
            .active
            .try_lock()
            .map(|guard| guard.is_some())
            .unwrap_or(true);
        f.debug_struct("WorktreeSession")
            .field("active", &active)
            .finish()
    }
}

impl Default for WorktreeSession {
    fn default() -> Self {
        Self::new()
    }
}

impl WorktreeSession {
    /// A session that is not in a worktree.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            origin: Mutex::new(None),
        }
    }

    /// The checkout this session entered, if any.
    fn active(&self) -> MutexGuard<'_, Option<Worktree>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where the session was before it entered.
    fn origin(&self) -> MutexGuard<'_, Option<PathBuf>> {
        self.origin.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `EnterWorktree` — grow a checkout from `ctx.cwd` and re-root the session into it.
pub struct EnterWorktreeTool {
    session: Arc<WorktreeSession>,
    /// The session's cwd, so a successful entry can point the live host at the checkout. `None`
    /// in tests and in any host that owns no cwd cell; the checkout is still grown.
    cwd: Option<Arc<Mutex<PathBuf>>>,
    /// Called with the new root and a one-line message after the switch, so the operator SEES
    /// where the session went (the `-w, --worktree` rule). Display-only: never a decision.
    announce: Option<Announce>,
    /// #492: the session's readable-scope cell. A checkout this session entered is its own, so
    /// the tool widens the read gate to it (and to the origin it came from) on success. `None`
    /// in a host that owns no scope cell; the checkout is still grown and re-rooted.
    scope: Option<Arc<Mutex<Vec<PathBuf>>>>,
    /// #924 review (F-2): whether this instance is the LEAD's and may publish the process-wide
    /// session directory.
    ///
    /// The cell is one for the whole process, and a child is an `Agent` in the same process whose
    /// `EnterWorktree` sets its OWN cwd cell, then wrote this shared one — so a child entering a
    /// worktree redirected the LEAD's next brief into the child's checkout. Only the lead writes
    /// it. `false` in `new()`, so every child-side and test instance is inert until a caller that
    /// is known to be the lead says otherwise.
    publishes_session_dir: bool,
}

impl EnterWorktreeTool {
    /// A tool over `session`, with no cwd cell to re-root (tests, `--dump-tools` style hosts).
    #[must_use]
    pub fn new(session: Arc<WorktreeSession>) -> Self {
        Self {
            session,
            cwd: None,
            announce: None,
            scope: None,
            publishes_session_dir: false,
        }
    }

    /// #924 review (F-2): this instance is the LEAD's, so it owns the process-wide session
    /// directory cell as well as its own. A child's instance leaves it alone.
    #[must_use]
    pub fn publishing_session_dir(mut self) -> Self {
        self.publishes_session_dir = true;
        self
    }

    /// Re-root the shared cwd cell on entry, and hand the new root to `announce` for display.
    #[must_use]
    pub fn with_cwd(mut self, cwd: Arc<Mutex<PathBuf>>, announce: Option<Announce>) -> Self {
        self.cwd = Some(cwd);
        self.announce = announce;
        self
    }

    /// Widen the session's readable scope to a successful entry's root (#492).
    #[must_use]
    pub fn with_scope(mut self, scope: Arc<Mutex<Vec<PathBuf>>>) -> Self {
        self.scope = Some(scope);
        self
    }
}

#[async_trait::async_trait]
impl Tool for EnterWorktreeTool {
    fn name(&self) -> &str {
        ENTER_WORKTREE
    }

    fn description(&self) -> &str {
        ENTER_DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "name": {
                    "description": "Optional name for the worktree. Each \"/\"-separated segment may contain only letters, digits, dots, underscores, and dashes; max 64 chars total. A random name is generated if not provided.",
                    "type": "string"
                }
            },
            "additionalProperties": false
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let requested = match input.get("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(name.clone()),
            Some(other) => {
                return Outcome::error(format!(
                    "{ENTER_WORKTREE}: `name` must be a string, got {other}"
                ))
            }
        };
        let name = match requested {
            Some(name) => match validate_name(&name) {
                Ok(()) => name,
                Err(reason) => return Outcome::error(format!("{ENTER_WORKTREE}: {reason}")),
            },
            None => random_name(),
        };

        // The capture's requirement: "Must not already be in a worktree". Checked against this
        // session's own entry AND against the tree it is standing in, because a session launched
        // with `-w` is in a worktree it never entered through this tool.
        //
        // The guard is taken and DROPPED here, before the git call below: holding it across a
        // subprocess would block `ExitWorktree` (which takes the same lock) for its duration, and a
        // tool that waits on another tool's git call is a deadlock waiting for a slow disk.
        {
            let active = self.session.active();
            if let Some(existing) = active.as_ref() {
                return Outcome::error(format!(
                    "{ENTER_WORKTREE}: this session is already in a worktree ({}); use \
                     {EXIT_WORKTREE} first",
                    existing.path().display()
                ));
            }
        }
        if ctx.cwd.join(".git").is_file() {
            return Outcome::error(format!(
                "{ENTER_WORKTREE}: {} is already a git worktree; the tool enters a worktree from \
                 a primary checkout",
                ctx.cwd.display()
            ));
        }

        // `Worktree::session` is the NOT-fail-open form: a repository that cannot grow a checkout
        // is reported, never silently ignored — the same posture `-w, --worktree` takes, because
        // in both cases somebody asked for isolation and a shared checkout would be the defect.
        let checkout = match Worktree::session(&ctx.cwd, &name) {
            Ok(checkout) => checkout,
            Err(reason) => return Outcome::error(format!("{ENTER_WORKTREE}: {reason}")),
        };
        let path = checkout.path().to_path_buf();
        let branch = checkout.branch().to_string();
        let origin = ctx.cwd.clone();
        // Re-take the lock only to publish the result: the interval above ran no lock, so a second
        // entry racing this one would have been refused by its own check rather than corrupting it.
        {
            let mut active = self.session.active();
            if active.is_some() {
                // Lost the race: do NOT adopt a second checkout over the first. The one just grown
                // is dropped, which removes a clean tree and its branch.
                return Outcome::error(format!(
                    "{ENTER_WORKTREE}: another call entered a worktree first; nothing was changed"
                ));
            }
            *active = Some(checkout);
        }
        *self.session.origin() = Some(origin.clone());

        // #492: the checkout just grown is this session's, so later `Read`/`Grep`/`Glob` — and
        // the `Edit`/`Write` that only need a read the ledger accepted — reach it without
        // `--add-dir`. The origin joins as well: a session launched in a worktree must keep
        // reading the tree it came from for the rest of the session.
        widen_scope(&self.scope, &path);
        widen_scope(&self.scope, &origin);

        // Re-root the live session: the runner reads this cell for every later tool call, so the
        // switch is one write rather than a second wiring. A host with no cell (tests) still gets
        // the checkout in the state and the result below.
        if let Some(cell) = &self.cwd {
            *cell.lock().unwrap_or_else(PoisonError::into_inner) = path.clone();
        }
        // #924 review (1): and the brief's own cell, so a row rendered after this entry is told the
        // worktree rather than the tree the session was launched in.
        //
        // #924 review (F-2): only from the LEAD. A child's `EnterWorktree` sets its own cell above,
        // but the brief's cell is one for the whole process — so a child writing it moved the
        // lead's next brief into the child's checkout.
        if self.publishes_session_dir {
            jack_graph::workers::set_session_dir(&path);
        }
        let moved = format!("jack: worktree {} (branch {branch})", path.display());
        if let Some(announce) = &self.announce {
            announce(&path, &moved);
        }

        Outcome::ok(format!(
            "Entered worktree {} on a new branch {branch} (from HEAD of {}). The session's \
             working directory is now the worktree: later turns and every following tool call run \
             there. A call already running in THIS turn was scoped before the switch and still \
             uses the previous directory. Use {EXIT_WORKTREE} to leave it.",
            path.display(),
            origin.display()
        ))
    }
}

/// `ExitWorktree` — leave the checkout and restore the session's original directory.
pub struct ExitWorktreeTool {
    session: Arc<WorktreeSession>,
    cwd: Option<Arc<Mutex<PathBuf>>>,
    announce: Option<Announce>,
    /// #492: the session's readable-scope cell. Leaving a checkout always restores the origin,
    /// which must stay readable even when the session's own checkout is removed.
    scope: Option<Arc<Mutex<Vec<PathBuf>>>>,
    /// #924 review (F-2'): the same lead-only publish as [`EnterWorktreeTool`]. Leaving restored the
    /// cwd cell but left the published directory pointing INTO the checkout just left, so a brief
    /// rendered between the leave and the next tool call ordered the helper back into a tree the
    /// session had already quit. `false` in `new()`, so child-side and test instances are inert.
    publishes_session_dir: bool,
}

impl ExitWorktreeTool {
    /// A tool over `session`, with no cwd cell to restore (tests).
    #[must_use]
    pub fn new(session: Arc<WorktreeSession>) -> Self {
        Self {
            session,
            cwd: None,
            announce: None,
            scope: None,
            publishes_session_dir: false,
        }
    }

    /// #924 review (F-2'): this instance is the LEAD's, so leaving publishes the restored folder too.
    #[must_use]
    pub fn publishing_session_dir(mut self) -> Self {
        self.publishes_session_dir = true;
        self
    }

    /// Restore the shared cwd cell on exit, and hand the restored root to `announce`.
    #[must_use]
    pub fn with_cwd(mut self, cwd: Arc<Mutex<PathBuf>>, announce: Option<Announce>) -> Self {
        self.cwd = Some(cwd);
        self.announce = announce;
        self
    }

    /// Widen the session's readable scope to the restored origin (#492).
    #[must_use]
    pub fn with_scope(mut self, scope: Arc<Mutex<Vec<PathBuf>>>) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Point the live session back at `root` and say so, if this host has a cwd cell.
    fn restore(&self, root: &Path) {
        // #492: the restored origin is where the session now runs, so it must stay in scope
        // regardless of what happened to the checkout it just left.
        widen_scope(&self.scope, root);
        if let Some(cell) = &self.cwd {
            *cell.lock().unwrap_or_else(PoisonError::into_inner) = root.to_path_buf();
        }
        // #924 review (F-2'): publish the RESTORED folder, for the same reason entry publishes the
        // entered one — a brief rendered after this call must read where the session now runs, and
        // until now the cell still named the checkout just left. Lead only, like entry.
        if self.publishes_session_dir {
            jack_graph::workers::set_session_dir(root);
        }
        if let Some(announce) = &self.announce {
            let moved = format!("jack: left worktree — back in {}", root.display());
            announce(root, &moved);
        }
    }
}

#[async_trait::async_trait]
impl Tool for ExitWorktreeTool {
    fn name(&self) -> &str {
        EXIT_WORKTREE
    }

    fn description(&self) -> &str {
        EXIT_DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "action": {
                    "description": "\"keep\" leaves the worktree and branch on disk; \"remove\" deletes both.",
                    "enum": ["keep", "remove"],
                    "type": "string"
                },
                "discard_changes": {
                    "description": "Required true when action is \"remove\" and the worktree has uncommitted files or unmerged commits. The tool will refuse and list them otherwise.",
                    "type": "boolean"
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let action = match input.get("action").and_then(Value::as_str) {
            Some(action @ ("keep" | "remove")) => action.to_string(),
            Some(other) => {
                return Outcome::error(format!(
                    "{EXIT_WORKTREE}: `action` must be \"keep\" or \"remove\", got {other:?}"
                ))
            }
            None => {
                return Outcome::error(format!(
                    "{EXIT_WORKTREE}: missing required `action` (\"keep\" or \"remove\")"
                ))
            }
        };
        let discard = input
            .get("discard_changes")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // The capture's no-op rule, verbatim: outside an EnterWorktree session "the tool reports
        // that no worktree session is active and takes no action. Filesystem state is unchanged."
        // Two ways to be outside one — nothing was ever entered, or the current tree is a checkout
        // this session did not enter (a `-w` launch, a manually added worktree). The capture is
        // explicit that those are NOT touched, so the second case only SAYS so.
        // Take the checkout and RELEASE the lock before any git subprocess: a guard held across a
        // child process would block the other tool (they share this state) for as long as a slow
        // disk takes, and nothing below needs mutual exclusion — the entry was already claimed here.
        let checkout = {
            let mut active = self.session.active();
            active.take()
        };
        let Some(checkout) = checkout else {
            let outside = if ctx.cwd.join(".git").is_file() {
                format!(
                    " ({} is a worktree, but this session did not enter it through \
                     {ENTER_WORKTREE}; it is left exactly as it is)",
                    ctx.cwd.display()
                )
            } else {
                String::new()
            };
            return Outcome::ok(format!(
                "{EXIT_WORKTREE}: no worktree session is active — nothing was changed{outside}."
            ));
        };

        let path = checkout.path().to_path_buf();
        let branch = checkout.branch().to_string();
        let origin = self
            .session
            .origin()
            .clone()
            .unwrap_or_else(|| ctx.cwd.clone());

        // The capture's refusal: "If the worktree has uncommitted files or commits not on the
        // original branch, the tool will REFUSE to remove it unless discard_changes: true." The
        // listing is what lets the operator (and the model) decide. A refusal changes NOTHING, so
        // the checkout goes back into the state and a retry with `discard_changes: true` still
        // finds an active session.
        if action == "remove" && !discard {
            let refusal = match uncommitted(&path) {
                Some(changes) => Some(format!(
                    "it has changes, and removing it would discard them:\n{changes}"
                )),
                None => commits_not_on_origin(&path, &origin).and_then(|unmerged| {
                    (!unmerged.trim().is_empty()).then(|| {
                        format!(
                            "it has commits that are not on the original branch, and removing it \
                             would drop them:\n{unmerged}"
                        )
                    })
                }),
            };
            if let Some(reason) = refusal {
                // Put it back: a refusal must leave the session in the checkout, so a retry with
                // `discard_changes: true` finds the same active state.
                *self.session.active() = Some(checkout);
                return Outcome::error(format!(
                    "{EXIT_WORKTREE}: refusing to remove {} — {reason}\nThe worktree is kept and \
                     the session is still in it.",
                    path.display()
                ));
            }
        }

        // `keep`: leave the directory and its branch on disk. `remove` on a CLEAN tree delegates to
        // `Drop`, the one remover, which already implements the split this tool needs (a clean
        // checkout removed with its branch, one holding work kept and named — one removal rule for
        // the machine, #397). A dirty tree never reaches here unless `discard_changes` was set, and
        // that path below removes the checkout explicitly.
        let what = if action == "keep" {
            // Not a remover: leaking the guard is what "leave it on disk" means to a `Drop`-based
            // owner. The cleared state is the session's record that it owns no checkout now.
            std::mem::forget(checkout);
            format!("Kept {} and its branch {branch}", path.display())
        } else if discard {
            // The caller said discard, so the explicit remover below is authoritative; the guard
            // must not also decide. Its `Drop` would find no repository at `path` (already removed),
            // read that as dirty, and print a kept-line that lands on the TUI composer.
            std::mem::forget(checkout);
            let removed = remove_checkout(&origin, &path, &branch);
            self.restore(&origin);
            return match removed {
                Ok(()) => Outcome::ok(format!(
                    "Removed {} and its branch {branch}. The session's working directory is {} \
                     again.",
                    path.display(),
                    origin.display()
                )),
                Err(reason) => Outcome::error(format!(
                    "{EXIT_WORKTREE}: the session left the worktree but {reason}; {} is still on \
                     disk. The session's working directory is {} again.",
                    path.display(),
                    origin.display()
                )),
            };
        } else {
            drop(checkout);
            format!("Removed {} and its branch {branch}", path.display())
        };
        // Once the session leaves, it owns no checkout either way — including a kept one, which the
        // capture says the session leaves behind rather than stays in.
        self.session.origin().take();
        self.restore(&origin);
        Outcome::ok(format!(
            "{what}. The session's working directory is {} again. {ENTER_WORKTREE} can be called \
             again to create a fresh worktree.",
            origin.display()
        ))
    }
}

/// Add `root` to the session's readable-scope cell, deduplicated by canonical path (#492).
///
/// A host with no cell (tests, a `--dump-tools` style host) still grows and re-roots the
/// checkout; only the widening is skipped, because there is no scope to widen.
fn widen_scope(scope: &Option<Arc<Mutex<Vec<PathBuf>>>>, root: &Path) {
    let Some(cell) = scope else {
        return;
    };
    let mut roots = cell.lock().unwrap_or_else(PoisonError::into_inner);
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !roots.iter().any(|seen| canonical(seen) == canonical(root)) {
        roots.push(root.to_path_buf());
    }
}

/// Validate `name` against the capture: "/"-separated segments of letters, digits, dots,
/// underscores and dashes, 64 chars total.
///
/// The traversal segments `.` and `..` are refused too. The capture's character rule already
/// permits a lone dot, and a name is joined onto the session's worktree root — a segment that
/// walks out of that root is the one case where the character rule alone is not enough.
fn validate_name(name: &str) -> Result<(), String> {
    let total = name.chars().count();
    if total == 0 {
        return Err(
            "`name` must not be empty (omit it to have Jack name the worktree)".to_string(),
        );
    }
    if total > MAX_NAME_CHARS {
        return Err(format!(
            "`name` is {total} chars; the maximum is {MAX_NAME_CHARS}"
        ));
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(format!(
            "invalid name {name:?}: a \"/\"-separated name has no empty segment"
        ));
    }
    for segment in name.split('/') {
        if segment == "." || segment == ".." {
            return Err(format!(
                "invalid name {name:?}: a `.` or `..` segment would escape the worktree root"
            ));
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        {
            return Err(format!(
                "invalid name {name:?}: each \"/\"-separated segment may contain only letters, \
                 digits, dots, underscores, and dashes"
            ));
        }
    }
    Ok(())
}

/// A name for a call that supplied none, in the captured `wt-`-style shape and unique enough for
/// two sessions on one machine: the pid, then the clock.
fn random_name() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("wt-{}-{now:x}", std::process::id())
}

/// `git status --porcelain` in `path`, or `None` when the tree is clean (or cannot be read, in
/// which case the caller must not pretend it knows).
fn uncommitted(path: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["status", "--porcelain"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let listing = text.trim_end();
    if listing.is_empty() {
        None
    } else {
        Some(listing.to_string())
    }
}

/// Commits on the worktree's HEAD that the original branch does not have.
fn commits_not_on_origin(path: &Path, origin: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["log", "--oneline"])
        .arg(format!("{}..HEAD", origin.display()))
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Remove the checkout and its branch, explicitly (the `discard_changes: true` path).
fn remove_checkout(origin: &Path, path: &Path, branch: &str) -> Result<(), String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(origin)
        .args(["worktree", "remove", "--force"])
        .arg(path)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(origin)
        .args(["branch", "-D", branch])
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "the checkout was removed but deleting branch {branch} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_tools::ToolSet;
    use std::path::Path;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-wt-tools-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            workspace_root: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            call_id: "call-1".to_string(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    /// A repository with one commit — the HEAD `git worktree add` needs.
    fn repo(name: &str) -> Option<PathBuf> {
        let dir = scratch(name);
        if !git(&dir, &["init", "--quiet"]) {
            return None;
        }
        std::fs::write(dir.join("README.md"), "seed\n").unwrap();
        git(&dir, &["add", "README.md"]);
        git(
            &dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-m",
                "seed",
                "--quiet",
            ],
        );
        Some(dir)
    }

    /// Where `EnterWorktree` will actually put the checkout for `repo` (#880).
    ///
    /// The root is managed and keyed by the repository, so `<repo>/.jack/worktrees` is the OLD
    /// flat layout — deriving it by hand is what left these rows reded against the move. This
    /// mirrors the tool: the same `repo_root` over the same root the child gets from the
    /// environment.
    fn checkout_for(repo: &Path, name: &str) -> PathBuf {
        jack_config::worktree::repo_root(&jack_config::worktree::worktree_root_from_env(), repo)
            .join(name)
    }

    /// The declared voice substitutions, read from the same declaration the shared drift test
    /// uses. It is read at RUNTIME, not `include_str!`: the publish export prunes `ops/` (the
    /// declaration names the vendor), so a compile-time embed made the exported tree's test
    /// binaries unbuildable (#304). `None` means the declaration is ABSENT and the caller reports
    /// it and skips — never a vacuous pass.
    fn voice_substitutions() -> Option<Vec<(String, String)>> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ops/tool-voice-substitutions.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#304): {path} is absent (a publish-export tree prunes ops/), so the \
                 declared-substitution drift check cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        let parsed: Value =
            serde_json::from_str(&raw).expect("the voice-substitution declaration parses");
        Some(
            parsed["substitutions"]
                .as_array()
                .expect("the declaration carries a substitutions array")
                .iter()
                .map(|row| {
                    (
                        row["observed"].as_str().expect("observed").to_string(),
                        row["shipped"].as_str().expect("shipped").to_string(),
                    )
                })
                .collect(),
        )
    }

    /// `None` when the capture is absent — a publish-export tree prunes `conformance/`, so absence
    /// is an export and not only a broken checkout. The caller reports the SKIP and returns.
    fn capture() -> Option<std::collections::BTreeMap<String, Value>> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/tools/tools.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 capture comparison cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        let entries: Vec<Value> = serde_json::from_str(&raw).expect("the capture parses");
        Some(
            entries
                .into_iter()
                .filter_map(|entry| Some((entry["name"].as_str()?.to_string(), entry)))
                .collect(),
        )
    }

    /// The advertised shape is the capture's — name, description and schema alike.
    #[test]
    fn both_tools_match_the_captured_definition() {
        let Some(substitutions) = voice_substitutions() else {
            return;
        };
        let Some(observed) = capture() else {
            return;
        };
        let enter = EnterWorktreeTool::new(Arc::new(WorktreeSession::new()));
        let exit = ExitWorktreeTool::new(Arc::new(WorktreeSession::new()));
        for tool in [&enter as &dyn Tool, &exit as &dyn Tool] {
            let entry = observed
                .get(tool.name())
                .unwrap_or_else(|| panic!("the capture has no entry for {}", tool.name()));
            let captured = entry["description"]
                .as_str()
                .expect("a captured description");
            let mut shipped = captured.to_string();
            for (observed, replacement) in &substitutions {
                shipped = shipped.replace(observed, replacement);
            }
            assert_eq!(
                tool.description(),
                shipped,
                "{} drifted from the capture (after the DECLARED voice substitutions)",
                tool.name()
            );
            assert_eq!(
                tool.schema(),
                entry["input_schema"],
                "{} advertised a schema the capture does not have",
                tool.name()
            );
        }
    }

    #[test]
    fn a_name_must_be_segments_of_allowed_characters() {
        for good in ["gate", "a.b_c-d", "outer/inner", "wt-1234-abcdef"] {
            assert!(validate_name(good).is_ok(), "{good} should be valid");
        }
        for bad in [
            "", "a b", "a/b c", "..", "a/../b", "a//b", "a/", "/a", "sp ace", "é",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(validate_name(&"a".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(validate_name(&"a".repeat(MAX_NAME_CHARS + 1)).is_err());
    }

    #[test]
    fn a_generated_name_is_itself_valid() {
        let name = random_name();
        assert!(
            validate_name(&name).is_ok(),
            "{name} must pass the same rule"
        );
    }

    #[test]
    fn registration_replaces_a_name_already_in_the_set() {
        // The interactive host registers these into the set it already built, so the registry —
        // not the assembly order — is what guarantees one tool per name.
        let session = Arc::new(WorktreeSession::new());
        let mut set = ToolSet::new();
        set.register(Arc::new(EnterWorktreeTool::new(session.clone())));
        set.register(Arc::new(ExitWorktreeTool::new(session)));
        assert_eq!(
            set.names().collect::<Vec<_>>(),
            vec![ENTER_WORKTREE, EXIT_WORKTREE]
        );
    }

    #[tokio::test]
    async fn entering_grows_a_checkout_and_moves_the_session_cwd() {
        let Some(dir) = repo("enter") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        let cell = Arc::new(Mutex::new(dir.clone()));
        let session = Arc::new(WorktreeSession::new());
        let tool = EnterWorktreeTool::new(session.clone()).with_cwd(cell.clone(), None);
        let outcome = tool.call(json!({"name": "gate"}), &ctx(&dir)).await;
        let Outcome::Ok { content, .. } = &outcome else {
            panic!("entering a repository's worktree must succeed: {outcome:?}");
        };
        let checkout = jack_config::worktree::repo_root(
            &jack_config::worktree::worktree_root_from_env(),
            &dir,
        )
        .join("gate");
        assert!(checkout.is_dir(), "no checkout at {}", checkout.display());
        assert!(
            checkout.join(".git").is_file(),
            "the checkout is not a linked worktree"
        );
        assert_eq!(
            *cell.lock().unwrap(),
            checkout,
            "the session cwd must move to the checkout"
        );
        assert!(content.contains("Entered worktree"), "unhelpful: {content}");
        // A second entry is refused while one is active (the capture's requirement).
        let again = tool.call(json!({"name": "other"}), &ctx(&dir)).await;
        assert!(
            matches!(again, Outcome::Error { .. }),
            "a second entry must be refused: {again:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #492: the mid-session widening. A successful entry adds BOTH the checkout and the origin
    /// it came from; a successful exit adds the restored origin. Roots are deduplicated by
    /// canonical path, so re-adding one already present leaves a single entry. A tool built
    /// without `.with_scope` (a test or `--dump-tools` host) still enters — the widening is
    /// skipped, never the operation.
    #[tokio::test]
    async fn enter_and_exit_widen_the_read_scope_once() {
        let Some(dir) = repo("scope") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        let canon = |p: &Path| std::fs::canonicalize(p).expect("path exists");
        let count = |roots: &[PathBuf], p: &Path| {
            roots.iter().filter(|seen| canon(seen) == canon(p)).count()
        };
        let cell = Arc::new(Mutex::new(dir.clone()));
        // Seeded the way the interactive host seeds it: the origin is already in scope.
        let scope: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(vec![dir.clone()]));
        let session = Arc::new(WorktreeSession::new());
        let enter = EnterWorktreeTool::new(Arc::clone(&session))
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let outcome = enter.call(json!({"name": "scope"}), &ctx(&dir)).await;
        assert!(
            matches!(outcome, Outcome::Ok { .. }),
            "entering must succeed: {outcome:?}"
        );
        let checkout = checkout_for(&dir, "scope");
        {
            let roots = scope.lock().unwrap();
            assert_eq!(
                count(&roots, &checkout),
                1,
                "the new checkout joins the scope once: {roots:?}"
            );
            assert_eq!(
                count(&roots, &dir),
                1,
                "the origin was already present and must not be duplicated: {roots:?}"
            );
        }
        // Canonical dedup is idempotent, not additive.
        widen_scope(&Some(Arc::clone(&scope)), &checkout);
        widen_scope(&Some(Arc::clone(&scope)), &checkout);
        assert_eq!(
            count(&scope.lock().unwrap(), &checkout),
            1,
            "re-adding a root must not add a second entry"
        );

        // Leaving restores the origin, which stays in scope exactly once.
        let exit = ExitWorktreeTool::new(Arc::clone(&session))
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let left = exit.call(json!({"action": "keep"}), &ctx(&checkout)).await;
        assert!(
            matches!(left, Outcome::Ok { .. }),
            "leaving must succeed: {left:?}"
        );
        assert_eq!(*cell.lock().unwrap(), dir, "the cwd is restored");
        assert_eq!(
            count(&scope.lock().unwrap(), &dir),
            1,
            "the restored origin is in scope once"
        );

        // No scope cell wired: the tool still enters (there is simply nothing to widen).
        let unscoped = EnterWorktreeTool::new(Arc::new(WorktreeSession::new()))
            .with_cwd(Arc::clone(&cell), None);
        let ok = unscoped.call(json!({"name": "plain"}), &ctx(&dir)).await;
        assert!(
            matches!(ok, Outcome::Ok { .. }),
            "a host with no scope cell still enters: {ok:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The per-call context a session builds after a move: `workspace_root`/`cwd` from the shared
    /// cwd cell and `allowed_roots` from the scope cell — exactly what `SessionRunner::run` does.
    fn session_read_ctx(
        cwd: &Arc<Mutex<PathBuf>>,
        scope: &Arc<Mutex<Vec<PathBuf>>>,
    ) -> ToolContext {
        let root = cwd.lock().unwrap().clone();
        ToolContext {
            workspace_root: root.clone(),
            cwd: root,
            call_id: "read-after-move".into(),
            allowed_roots: scope.lock().unwrap().clone(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// Read `path` through the REAL file tool — the same permission path a session's call takes.
    async fn read_through_tool(ctx: &ToolContext, path: &Path) -> Outcome {
        jack_tools::Read::new(jack_tools::new_ledger())
            .call(
                json!({ "file_path": path.to_str().expect("utf-8 temp path") }),
                ctx,
            )
            .await
    }

    /// Assert a `Read` outcome is the spec §3 scope refusal, both halves.
    fn assert_scope_refusal(outcome: &Outcome) {
        let Outcome::Error { message, .. } = outcome else {
            panic!("a path outside the family must be refused: {outcome:?}");
        };
        assert!(
            message.contains("is outside the session's workspace"),
            "the refusal must name the scope rule: {message}"
        );
        assert!(
            message.contains("--add-dir"),
            "the refusal must state the remedy: {message}"
        );
    }

    /// A temp directory beside the repository that is NOT one of its checkouts — the refused
    /// arm's path form.
    fn outside_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-492-outside-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// #492: `EnterWorktree` makes a file inside the NEW checkout readable through the real
    /// `Read` tool, and — the load-bearing half — keeps the ORIGIN readable while
    /// `workspace_root` is the checkout. The negative control uses the same context with an
    /// empty `allowed_roots` and must refuse the origin, so the row cannot pass on the workspace
    /// root alone. `ExitWorktree keep` restores the origin as readable, a path outside the
    /// repository family stays refused throughout, and `keep` leaves the checkout on disk by
    /// contract, so the test removes the temp repository (never the real one) at the end.
    ///
    /// Isolation: the worktree tools mutate the shared cwd/scope CELLS only — nothing in this
    /// tree calls `set_current_dir` or a process-wide cache reset — so these rows are
    /// parallel-safe without a serial gate, each over its own temp repository and its own cells.
    #[tokio::test]
    async fn enter_checkout_is_readable_and_keep_restores_the_origin() {
        let Some(dir) = repo("read-enter-keep") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        std::fs::write(dir.join("origin.md"), "origin\n").unwrap();
        let outside = outside_dir("keep");
        let outside_file = outside.join("outside.md");
        std::fs::write(&outside_file, "outside\n").unwrap();

        let cell = Arc::new(Mutex::new(dir.clone()));
        let scope: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(vec![dir.clone()]));
        let session = Arc::new(WorktreeSession::new());
        let enter = EnterWorktreeTool::new(Arc::clone(&session))
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let entered = enter.call(json!({"name": "reading"}), &ctx(&dir)).await;
        assert!(matches!(entered, Outcome::Ok { .. }), "{entered:?}");
        let checkout = checkout_for(&dir, "reading");
        std::fs::write(checkout.join("inside.md"), "inside\n").unwrap();

        let in_ctx = session_read_ctx(&cell, &scope);
        assert_eq!(in_ctx.cwd, checkout, "the session is in the checkout");
        match read_through_tool(&in_ctx, &checkout.join("inside.md")).await {
            Outcome::Ok { content, .. } => assert_eq!(content, "1\tinside\n2\t"),
            other => panic!("the entered checkout must be readable: {other:?}"),
        }

        // The load-bearing assertion: `workspace_root` is now the CHECKOUT, so the ORIGIN is
        // reachable only because `widen_scope` added it. A snapshot without the widening must
        // refuse the same file — the negative control that stops this row passing vacuously on
        // the workspace root alone.
        match read_through_tool(&in_ctx, &dir.join("origin.md")).await {
            Outcome::Ok { content, .. } => assert_eq!(content, "1\torigin\n2\t"),
            other => panic!("the origin must stay readable from the checkout: {other:?}"),
        }
        let pre_widen = ToolContext {
            allowed_roots: Vec::new(),
            ..in_ctx.clone()
        };
        assert_scope_refusal(&read_through_tool(&pre_widen, &dir.join("origin.md")).await);
        // A path outside the repository family is refused from the checkout too.
        assert_scope_refusal(&read_through_tool(&in_ctx, &outside_file).await);

        let exit = ExitWorktreeTool::new(session)
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let left = exit.call(json!({"action": "keep"}), &ctx(&checkout)).await;
        assert!(matches!(left, Outcome::Ok { .. }), "{left:?}");
        assert!(checkout.is_dir(), "keep leaves the checkout on disk");
        assert_eq!(
            *cell.lock().unwrap(),
            dir,
            "the session is back at the origin"
        );

        let out_ctx = session_read_ctx(&cell, &scope);
        match read_through_tool(&out_ctx, &dir.join("origin.md")).await {
            Outcome::Ok { content, .. } => assert_eq!(content, "1\torigin\n2\t"),
            other => panic!("the origin must be readable after keep: {other:?}"),
        }
        assert_scope_refusal(&read_through_tool(&out_ctx, &outside_file).await);

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #492: `ExitWorktree remove` actually deletes the checkout, restores the origin as
    /// readable, and leaves every path outside the repository family refused.
    #[tokio::test]
    async fn remove_deletes_the_checkout_and_restores_the_origin() {
        let Some(dir) = repo("read-enter-remove") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        std::fs::write(dir.join("origin.md"), "origin\n").unwrap();
        let outside = outside_dir("remove");
        let outside_file = outside.join("outside.md");
        std::fs::write(&outside_file, "outside\n").unwrap();

        let cell = Arc::new(Mutex::new(dir.clone()));
        let scope: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(vec![dir.clone()]));
        let session = Arc::new(WorktreeSession::new());
        let enter = EnterWorktreeTool::new(Arc::clone(&session))
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let entered = enter.call(json!({"name": "reading-rm"}), &ctx(&dir)).await;
        assert!(matches!(entered, Outcome::Ok { .. }), "{entered:?}");
        let checkout = checkout_for(&dir, "reading-rm");
        // No file is written into the checkout: `remove` refuses a dirty tree by contract, and
        // this row must prove the CLEAN removal actually deletes the checkout.

        let exit = ExitWorktreeTool::new(session)
            .with_cwd(Arc::clone(&cell), None)
            .with_scope(Arc::clone(&scope));
        let left = exit
            .call(json!({"action": "remove"}), &ctx(&checkout))
            .await;
        assert!(matches!(left, Outcome::Ok { .. }), "{left:?}");
        assert!(
            !checkout.exists(),
            "remove must delete the checkout at {}",
            checkout.display()
        );
        assert_eq!(
            *cell.lock().unwrap(),
            dir,
            "the session is back at the origin"
        );

        let out_ctx = session_read_ctx(&cell, &scope);
        match read_through_tool(&out_ctx, &dir.join("origin.md")).await {
            Outcome::Ok { content, .. } => assert_eq!(content, "1\torigin\n2\t"),
            other => panic!("the origin must be readable after remove: {other:?}"),
        }
        assert_scope_refusal(&read_through_tool(&out_ctx, &outside_file).await);

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn entering_outside_a_repository_is_refused_not_silently_shared() {
        let dir = scratch("norepo");
        let tool = EnterWorktreeTool::new(Arc::new(WorktreeSession::new()));
        let outcome = tool.call(json!({"name": "gate"}), &ctx(&dir)).await;
        let Outcome::Error { message, .. } = outcome else {
            panic!("a non-repository must be refused: {outcome:?}");
        };
        assert!(
            message.contains("not a git repository"),
            "the refusal must say why: {message}"
        );
        assert!(
            !dir.join(".jack").exists(),
            "a refused entry must not leave a tree"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn exiting_without_a_session_changes_nothing() {
        let dir = scratch("noop");
        let tool = ExitWorktreeTool::new(Arc::new(WorktreeSession::new()));
        let outcome = tool.call(json!({"action": "remove"}), &ctx(&dir)).await;
        let Outcome::Ok { content, .. } = outcome else {
            panic!("the capture says a call outside a session is a no-op: {outcome:?}");
        };
        assert!(
            content.contains("no worktree session is active"),
            "the no-op must say so: {content}"
        );
        assert!(dir.is_dir(), "a no-op must not touch the filesystem");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn removing_a_dirty_checkout_is_refused_until_changes_are_discarded() {
        let Some(dir) = repo("dirty") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        let cell = Arc::new(Mutex::new(dir.clone()));
        let session = Arc::new(WorktreeSession::new());
        let enter = EnterWorktreeTool::new(session.clone()).with_cwd(cell.clone(), None);
        enter.call(json!({"name": "gate"}), &ctx(&dir)).await;
        let checkout = jack_config::worktree::repo_root(
            &jack_config::worktree::worktree_root_from_env(),
            &dir,
        )
        .join("gate");
        std::fs::write(checkout.join("work.txt"), "uncommitted\n").unwrap();

        let exit = ExitWorktreeTool::new(session.clone()).with_cwd(cell.clone(), None);
        let refused = exit
            .call(json!({"action": "remove"}), &ctx(&checkout))
            .await;
        let Outcome::Error { message, .. } = refused else {
            panic!("a dirty checkout must be refused: {refused:?}");
        };
        assert!(
            message.contains("refusing to remove"),
            "the refusal must say why: {message}"
        );
        assert!(
            checkout.is_dir(),
            "a refused removal must keep the checkout"
        );
        assert_eq!(
            *cell.lock().unwrap(),
            checkout,
            "a refusal must not move the cwd"
        );

        // With `discard_changes: true` the same call removes both.
        let removed = exit
            .call(
                json!({"action": "remove", "discard_changes": true}),
                &ctx(&checkout),
            )
            .await;
        assert!(matches!(removed, Outcome::Ok { .. }), "{removed:?}");
        assert!(!checkout.exists(), "the checkout must be gone");
        assert_eq!(*cell.lock().unwrap(), dir, "the cwd must be restored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #924 review (F-2): only the LEAD's tool instance publishes the process-wide session cell. A
    /// child is another `Agent` in the same process, so without the gate its own `EnterWorktree`
    /// rewrote the cell the lead's next brief was rendered from — the lead then ordered the next
    /// helper into the CHILD's checkout.
    #[tokio::test]
    async fn a_childs_enter_does_not_move_the_leads_cell() {
        let Some(dir) = repo("child-publish") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        jack_graph::workers::clear_session_dir();

        // The CHILD shape: the same tool, without `.publishing_session_dir()`.
        let child_cell = Arc::new(Mutex::new(dir.clone()));
        let child = EnterWorktreeTool::new(Arc::new(WorktreeSession::new()))
            .with_cwd(Arc::clone(&child_cell), None);
        let entered = child.call(json!({"name": "child"}), &ctx(&dir)).await;
        assert!(matches!(entered, Outcome::Ok { .. }), "{entered:?}");
        assert!(
            *child_cell.lock().unwrap() != dir,
            "precondition: the child really did move, so this row is not vacuous"
        );
        assert_eq!(
            jack_graph::workers::session_dir(),
            None,
            "and the lead's cell is untouched by it"
        );

        // The LEAD shape publishes, and the cell follows the lead's own move.
        let lead_cell = Arc::new(Mutex::new(dir.clone()));
        let lead = EnterWorktreeTool::new(Arc::new(WorktreeSession::new()))
            .with_cwd(Arc::clone(&lead_cell), None)
            .publishing_session_dir();
        let entered = lead.call(json!({"name": "lead"}), &ctx(&dir)).await;
        assert!(matches!(entered, Outcome::Ok { .. }), "{entered:?}");
        assert_eq!(
            jack_graph::workers::session_dir(),
            Some(lead_cell.lock().unwrap().clone()),
            "the lead's own entry is what a later brief is rendered from"
        );

        jack_graph::workers::clear_session_dir();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn keeping_restores_the_cwd_and_leaves_the_checkout() {
        let Some(dir) = repo("keep") else {
            eprintln!("skipping: no usable git on this machine");
            return;
        };
        let cell = Arc::new(Mutex::new(dir.clone()));
        let session = Arc::new(WorktreeSession::new());
        EnterWorktreeTool::new(session.clone())
            .with_cwd(cell.clone(), None)
            .call(json!({"name": "gate"}), &ctx(&dir))
            .await;
        let checkout = jack_config::worktree::repo_root(
            &jack_config::worktree::worktree_root_from_env(),
            &dir,
        )
        .join("gate");

        let outcome = ExitWorktreeTool::new(session.clone())
            .with_cwd(cell.clone(), None)
            .call(json!({"action": "keep"}), &ctx(&checkout))
            .await;
        let Outcome::Ok { content, .. } = outcome else {
            panic!("keep must succeed: {outcome:?}");
        };
        assert!(content.contains("Kept"), "unhelpful: {content}");
        assert!(checkout.is_dir(), "keep must leave the checkout on disk");
        assert_eq!(*cell.lock().unwrap(), dir, "the cwd must be restored");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
