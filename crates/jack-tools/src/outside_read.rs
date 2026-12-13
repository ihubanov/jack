//! The **out-of-workspace read** switch (#680).
//!
//! `Read`'s and `Grep`'s scope gate refuses a path outside the workspace root and every
//! `--add-dir` root. The stop-gate corpus found that refusal to be the single largest cause of
//! tool errors: twelve of twenty-two grounded `other` failures. Half are self-inflicted — the agent
//! wrote a file through `Bash` (`mkdir -p /tmp/frames` plus an OpenCV loop writing `f%03d.png`, or
//! `/tmp/test.png`) and then could not read its own artifact back. Half are genuine task files
//! outside the boundary (`/etc/nginx/nginx.conf`, `/run/vm/screen.png`, a stdlib `.py`).
//!
//! The self-inflicted half needs no switch: a path this session's own tools wrote is always in
//! scope ([`crate::ledger::record_created`]). This module answers the other half, **OFF by
//! default** so an A/B can compare arms on one binary.
//!
//! ## Not a permission bypass
//!
//! The scope gate is deliberately separate from permissions (spec cli-surface §3): bypassing
//! permissions never widened it, and this switch does not either. What it adds is a **read-only**
//! widening, and only for `Read` and `Grep`. A write outside the workspace is exactly as refused as
//! it was, switch on or off, because no write path consults this module at all.
//!
//! ## The two conditions
//!
//! Reading outside the workspace requires **both**:
//!
//! 1. the operator turned [`OUTSIDE_READ_ENV`] on, and
//! 2. the launch's permission mode already allows unprompted tool use ([`Posture`]).
//!
//! (2) is what makes this a widening of a session that was already going to act, not a way for a
//! guarded session to act. `dontAsk` is the only mode that does not qualify: its contract is that
//! nothing runs without pre-approval, and no out-of-scope path was pre-approved.
//!
//! ## Why the gate is an atomic and not a per-call field
//!
//! `jack-tools` must not depend on `jack-core` (see `runtime.rs`), so it cannot name
//! `jack_core::PermissionMode`, and `ToolContext` is built at 88 literal sites — a mode field there
//! would be a workspace-wide edit for one boolean. The gate is therefore resolved **once**, by the
//! launcher that already resolves the launch's mode, and stored in a shared [`Arc<AtomicBool>`]:
//!
//! - [`SessionScope`] is built by [`crate::default_set`] with the gate CLOSED;
//! - the launcher computes `switch && posture.allows_unprompted()` and calls
//!   [`crate::ToolSet::set_outside_read_gate`].
//!
//! Flipping a shared flag rather than re-registering is deliberate: re-registering `Read` would
//! rebuild it from a `DescriptionEnv`, and `Read`'s description is pinned byte-for-byte against the
//! tool capture. A gate that had to re-render a description to open would make the capture a
//! function of an env var.
//!
//! The live `shift+tab` bypass toggle does not re-resolve the gate. It only ever widens
//! (`default` → `bypassPermissions`), both of which already qualify, so re-resolving could only
//! ever agree with the launch-time answer.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::ledger::{self, CreatedPaths};
use crate::ToolContext;

/// The switch: truthy enables read-only `Read`/`Grep` of paths outside the workspace.
///
/// Named after the crate's existing switch convention ([`crate::bash::SANDBOX_ENV`] is
/// `JACK_SANDBOX`): one `JACK_`-prefixed variable, resolved once, truthy for `1`/`true`/`yes`/`on`
/// and off for unset, empty or anything else.
pub const OUTSIDE_READ_ENV: &str = "JACK_OUTSIDE_READ";

/// The permission posture the out-of-scope read is judged against — the launch's mode reduced to
/// the one fact the gate needs.
///
/// The full mode lives in `jack_core::PermissionMode`; this crate must not name it (no `jack-core`
/// dependency), and the gate has no use for the other distinctions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posture {
    /// Unnamed tools run without a prompt: `default`, `acceptEdits`, `plan`, `bypassPermissions`.
    Unprompted,
    /// Nothing runs without pre-approval: `dontAsk` — the gate stays closed.
    PreApprovedOnly,
}

impl Posture {
    /// Whether this posture already allows unprompted tool use.
    #[must_use]
    pub fn allows_unprompted(self) -> bool {
        matches!(self, Self::Unprompted)
    }
}

/// The switch's own truthiness rule, over any value of [`OUTSIDE_READ_ENV`].
///
/// Case-insensitive `1`/`true`/`yes`/`on` enables it; unset, empty, or any other value leaves it
/// off. Pure, so the rule is tested without touching shared process state.
#[must_use]
pub fn switch_from_value(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

/// The gate itself: both conditions of the module doc, resolved once and shared.
///
/// Cloning is cheap and every clone observes the same state, which is the point — the launcher
/// flips it once and both read tools see it.
#[derive(Debug, Clone)]
pub struct OutsideRead {
    /// `true` only when the switch was truthy AND the posture allows unprompted tool use.
    open: Arc<AtomicBool>,
}

impl OutsideRead {
    /// The pre-#680 gate: closed, whatever the environment says.
    #[must_use]
    pub fn closed() -> Self {
        Self {
            open: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A gate from the two resolved conditions.
    ///
    /// Both are required; either one alone leaves it closed, so a caller that passes the switch
    /// only cannot open it by mistake.
    #[must_use]
    pub fn new(switch: bool, posture: Posture) -> Self {
        Self {
            open: Arc::new(AtomicBool::new(switch && posture.allows_unprompted())),
        }
    }

    /// Resolve both conditions from the process environment and the launch's posture.
    #[must_use]
    pub fn from_env(posture: Posture) -> Self {
        Self::new(
            switch_from_value(std::env::var(OUTSIDE_READ_ENV).ok().as_deref()),
            posture,
        )
    }

    /// Open or close the gate on every clone at once.
    pub fn set_open(&self, open: bool) {
        self.open.store(open, Ordering::Relaxed);
    }

    /// Whether the gate is currently open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
}

/// What one read tool admits, resolved per tool instance (#680).
///
/// This is the object the read tools hold in place of the bare scope predicate. It is deliberately
/// **not** on [`ToolContext`]: the decision belongs to the session that built the tools, and the
/// context is constructed at 88 sites that should not each restate it.
#[derive(Debug, Clone)]
pub struct SessionScope {
    /// The paths this session's tools wrote, admitted back unconditionally (see [`CreatedPaths`]).
    created: CreatedPaths,
    /// The shared gate — see [`OutsideRead`].
    gate: OutsideRead,
}

impl SessionScope {
    /// The pre-#680 scope: nothing outside the workspace, and nothing recorded either.
    #[must_use]
    pub fn in_scope_only() -> Self {
        Self {
            created: ledger::new_created(),
            gate: OutsideRead::closed(),
        }
    }

    /// A scope over the session's created-path set, with `gate`.
    #[must_use]
    pub fn new(created: CreatedPaths, gate: OutsideRead) -> Self {
        Self { created, gate }
    }

    /// The created-path set this scope consults, so the tool that records into it and the tool
    /// that reads from it cannot be given two different sets.
    #[must_use]
    pub fn created(&self) -> &CreatedPaths {
        &self.created
    }

    /// The shared gate, for a caller that has to open it (see [`crate::ToolSet`]).
    #[must_use]
    pub fn gate(&self) -> &OutsideRead {
        &self.gate
    }

    /// Whether `target` may be READ by this session.
    ///
    /// Four ways in, in order of how little they depend on the operator:
    ///
    /// 1. the path is inside the workspace root or an `--add-dir` root — the pre-#680 rule, still
    ///    the ordinary case;
    /// 2. the path is one this session's own tools wrote — admitted always, switch or no switch,
    ///    because reading back your own artifact is not a boundary crossing;
    /// 3. the path is inside the session's own scratch tree (#780). The #604 `/tmp` remap puts
    ///    files there that Jack itself placed, out of the workspace by construction, so requiring
    ///    the operator's switch to read them back was the bug the reporter hit. This is the one
    ///    widening that does not depend on the switch at all;
    /// 4. the path is a browser's `DevToolsActivePort` discovery file (#82) — see
    ///    [`is_devtools_endpoint`];
    /// 5. the gate is open, which needs the operator's switch AND an unprompted posture.
    #[must_use]
    pub fn admits(&self, ctx: &ToolContext, target: &Path) -> bool {
        self.in_scope_explicitly(ctx, target)
            || ledger::created(&self.created, target)
            || is_devtools_endpoint(target)
            || self.in_scratch(ctx, target)
            || self.gate.is_open()
    }

    /// Whether `target` is a path this session's own tools wrote (see [`admits`], rule 2).
    ///
    /// Exposed on its own so a caller that already knows the path was ADMITTED can still say which
    /// rule admitted it — the read ledger logs that reason for an out-of-scope record (#889).
    #[must_use]
    pub fn in_created(&self, target: &Path) -> bool {
        ledger::created(&self.created, target)
    }

    /// Whether `target` is inside the session's own scratch tree (the #604 remap, see [`admits`]).
    ///
    /// `false` when the session has no scratch dir, which keeps every pre-#604 context unchanged.
    #[must_use]
    pub fn in_scratch(&self, ctx: &ToolContext, target: &Path) -> bool {
        ctx.scratch_tmpdir.as_ref().is_some_and(|scratch| {
            crate::canonical_or_self(target).starts_with(crate::canonical_or_self(scratch))
        })
    }

    /// Whether `target` is inside the workspace root or an `--add-dir` root — the pre-#680 scope
    /// rule, and the only rule a WRITE path is judged by.
    #[must_use]
    pub fn in_scope_explicitly(&self, ctx: &ToolContext, target: &Path) -> bool {
        let target = crate::canonical_or_self(target);
        ctx.readable_roots()
            .any(|root| target.starts_with(crate::canonical_or_self(root)))
    }
}

/// Whether `target` is a browser's `DevToolsActivePort` discovery file (#82).
///
/// A DevTools attach is driven by this one two-line file: Chrome/chromium write it into the
/// profile directory when they start with `--remote-debugging-port`, and the port it names is the
/// only way to build the `ws://…` endpoint `cdpEndpoint` takes. Listing the browser's tabs means
/// reading it, and it lives under the user's home — outside every workspace by construction — so
/// without this rule the step failed with "restart with --add-dir" and the model went hunting the
/// file with `Bash` instead.
///
/// Deliberately narrow: the file NAME is the whole test. It is distinctive enough that no
/// workspace file is plausibly mistaken for one, and matching the name rather than a parent
/// directory keeps it working for a profile wherever the operator put it (`~/.config/google-chrome`,
/// a `--user-data-dir` of their own, or Jack's managed profile). Read-only by nature — Chrome
/// rewrites it, this rule only lets it be read.
pub fn is_devtools_endpoint(target: &Path) -> bool {
    target
        .file_name()
        .is_some_and(|name| name == "DevToolsActivePort")
}


/// The absolute paths a shell command line names, for the created-path record (#680).
///
/// ## Why this is a scan and not a parser
///
/// `Bash` runs a shell. Parsing one correctly means quoting, expansions, subshells, functions and
/// process substitution — and a wrong parser here fails in the direction that matters: it would
/// record a path the command did not create and thereby license a read of something the session
/// never touched. So every rule below is chosen so that a mistake is a MISS (which costs a read
/// that still needs the switch), never an invented admission:
///
/// - a token the shell would transform is dropped outright — anything carrying `$`, `*`, `?`, `{`,
///   `}`, `%`, a backtick, a backslash, a quote, or a redirection. This is why `f%03d.png` and
///   `*.png` contribute nothing: the frame-loop case is served by the recorded **directory**
///   instead, because `mkdir -p /tmp/frames` records `/tmp/frames` and a recorded directory admits
///   its descendants ([`ledger::created`]);
/// - a token must carry a path separator, so `-c`, `2>&1`, `&&` and bare program names are not
///   mistaken for paths under the filesystem root;
/// - [`ledger::record_created`] additionally filters to paths that EXIST, so a command that only
///   names a path it did not create (`rm /tmp/old`) records nothing.
///
/// ## What it cannot do
///
/// A relative name is resolved against `cwd`, and a relative name that now exists is
/// indistinguishable from an operand the command merely read — so this scan states the honest
/// weaker claim: "this session's command named it and it now exists". Recording a directory the
/// session made, and the session's own scratch subtree, are the bounded signals that cover the
/// corpus case without that doubt.
#[must_use]
pub fn created_paths_named_by(command: &str, cwd: &Path) -> Vec<std::path::PathBuf> {
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    for raw in command.split_ascii_whitespace() {
        // Strip the punctuation a shell would have consumed at the token's ENDS only; a quote or
        // operator in the middle means this token is an expression, not a plain path.
        let token = raw.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '(' | ')' | ';' | ',' | '|' | '&' | '>' | '<'
            )
        });
        if token.is_empty() || token.starts_with('-') {
            continue;
        }
        if token.chars().any(|c| {
            matches!(
                c,
                '$' | '*'
                    | '?'
                    | '{'
                    | '}'
                    | '%'
                    | '`'
                    | '\\'
                    | '"'
                    | '\''
                    | '='
                    | '|'
                    | '&'
                    | '>'
                    | '<'
            )
        }) {
            continue;
        }
        if token.starts_with('/') {
            found.push(std::path::PathBuf::from(token));
        } else if token.contains('/') {
            // A relative path with a separator can only be a path operand, not a program name.
            found.push(cwd.join(token));
        }
        // A bare word (`mkdir`, `frames`) is a program name or an operand; the directory each
        // carries is recorded through the absolute form above, or not at all.
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #82: the DevTools discovery file is admitted by NAME, wherever the profile lives — the
    /// condition that made the browser-attach step send the model off hunting for it.
    #[test]
    fn a_devtools_endpoint_is_recognised_by_name_anywhere() {
        for path in [
            "/home/u/.config/google-chrome/DevToolsActivePort",
            "/home/u/.config/chromium/DevToolsActivePort",
            "/home/u/jack/browser-profile/DevToolsActivePort",
            "/tmp/some-user-data-dir/DevToolsActivePort",
        ] {
            assert!(
                is_devtools_endpoint(Path::new(path)),
                "{path} must be admitted"
            );
        }
        // Narrow: a sibling file in the same profile is not the endpoint, and a bare name in the
        // workspace is not either — the caller still has the ordinary rules for those.
        for path in [
            "/home/u/.config/chromium/Preferences",
            "/home/u/.config/chromium/DevToolsActivePorts",
            "/home/u/.config/chromium/Local State",
        ] {
            assert!(
                !is_devtools_endpoint(Path::new(path)),
                "{path} must not be admitted"
            );
        }
    }

    fn ctx(root: &Path) -> ToolContext {
        ToolContext {
            workspace_root: root.to_path_buf(),
            cwd: root.to_path_buf(),
            call_id: "outside-read-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// A fresh scratch directory, unique per run so two tests in one binary cannot collide, and
    /// removed on drop so a passing (or panicking) test leaves nothing in the temp dir (#900).
    fn scratch(tag: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-680-outside-{tag}"))
    }

    #[test]
    fn the_switch_is_truthy_only_for_its_named_values() {
        for on in ["1", "true", "TRUE", "yes", "on", " 1 "] {
            assert!(switch_from_value(Some(on)), "{on:?} must enable");
        }
        for off in ["", "  ", "0", "false", "no", "off", "2", "enabled"] {
            assert!(!switch_from_value(Some(off)), "{off:?} must not enable");
        }
        assert!(!switch_from_value(None), "unset must not enable");
    }

    #[test]
    fn both_conditions_are_required_to_open_the_gate() {
        // The switch alone, or the posture alone, must leave it closed — that conjunct is the
        // whole safety argument for this feature, so each side is asserted on its own.
        assert!(!OutsideRead::new(false, Posture::Unprompted).is_open());
        assert!(!OutsideRead::new(true, Posture::PreApprovedOnly).is_open());
        assert!(OutsideRead::new(true, Posture::Unprompted).is_open());
        assert!(!OutsideRead::new(false, Posture::PreApprovedOnly).is_open());
    }

    #[test]
    fn a_workspace_path_is_admitted_with_the_gate_closed() {
        let root = scratch("in");
        let file = root.join("a.txt");
        std::fs::write(&file, b"x").expect("write");
        let scope = SessionScope::in_scope_only();
        assert!(scope.admits(&ctx(&root), &file));

        // The same path is out of scope once the root is somewhere else.
        let other = scratch("other");
        assert!(!scope.admits(&ctx(&other), &file));
    }

    #[test]
    fn a_path_this_session_wrote_is_admitted_with_the_gate_closed() {
        // The self-inflicted half of the corpus: a session writes through `Bash` and cannot read
        // its own artifact back. This needs no switch, which is why it is asserted with the gate
        // explicitly closed.
        let root = scratch("root");
        let outside = scratch("created");
        let made = outside.join("frame.png");
        std::fs::write(&made, b"png").expect("write");

        let created = ledger::new_created();
        assert_eq!(
            ledger::record_created(&created, std::slice::from_ref(&made)),
            1
        );

        let scope = SessionScope::new(created, OutsideRead::closed());
        assert!(scope.admits(&ctx(&root), &made));
    }

    #[test]
    fn an_unrelated_outside_path_needs_the_gate() {
        let root = scratch("root2");
        let outside = scratch("unrelated");
        let file = outside.join("nginx.conf");
        std::fs::write(&file, b"#").expect("write");

        let created = ledger::new_created();
        // Nothing recorded it, so the gate is the only way in.
        let closed = SessionScope::new(created.clone(), OutsideRead::closed());
        assert!(!closed.admits(&ctx(&root), &file));

        let open = SessionScope::new(created, OutsideRead::new(true, Posture::Unprompted));
        assert!(open.admits(&ctx(&root), &file));
    }

    #[test]
    fn the_write_rule_stays_closed_even_with_the_gate_open() {
        // "writes unchanged" is the whole second half of the issue. `Edit`/`Write` have no scope
        // gate of their own, so the property rests on the scope's explicit rule never widening —
        // pinned here against an OPEN gate, where a caller might expect it to.
        let root = scratch("root3");
        let outside = scratch("write-target");
        let file = outside.join("notes.md");
        std::fs::write(&file, b"#").expect("write");

        let created = ledger::new_created();
        let scope = SessionScope::new(created, OutsideRead::new(true, Posture::Unprompted));
        assert!(
            scope.admits(&ctx(&root), &file),
            "precondition: the read rule is open"
        );
        assert!(
            !scope.in_scope_explicitly(&ctx(&root), &file),
            "the write rule must stay closed with the gate open"
        );
    }

    #[test]
    fn a_recorded_directory_admits_its_descendants() {
        // The frame-loop case: `mkdir -p /tmp/frames` is the one concrete path the scan can recover,
        // and it must cover the thousand frames written under it (one entry, not a thousand).
        let root = scratch("root4");
        let dir = scratch("frames");
        let created = ledger::new_created();
        let dir_path = dir.path().to_path_buf();
        assert_eq!(
            ledger::record_created(&created, std::slice::from_ref(&dir_path)),
            1
        );

        let frame = dir.join("f000.png");
        std::fs::write(&frame, b"png").expect("write");
        let scope = SessionScope::new(created, OutsideRead::closed());
        assert!(scope.admits(&ctx(&root), &frame));
    }

    #[test]
    fn a_path_that_does_not_exist_is_never_recorded() {
        // The record's claim is "this session created it", so a name a command merely MENTIONED
        // (`rm /tmp/old`) must contribute nothing.
        let created = ledger::new_created();
        let missing = std::env::temp_dir().join(format!(
            "jack-680-absent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        assert_eq!(
            ledger::record_created(&created, std::slice::from_ref(&missing)),
            0
        );
        assert!(!ledger::created(&created, &missing));
    }

    #[test]
    fn the_command_scan_keeps_plain_paths_and_drops_shell_expressions() {
        let cwd = Path::new("/work");
        let named = created_paths_named_by(
            "mkdir -p /tmp/frames && python3 -c 'cv.imwrite(\"/tmp/frames/f%03d.png\")' \
             && cp out/*.png dir/ && rm -rf $HOME/x && echo hi > log.txt",
            cwd,
        );
        let flat: Vec<String> = named
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        // A plain absolute path and a relative path with a separator are both recovered.
        assert!(flat.contains(&"/tmp/frames".to_string()), "{flat:?}");
        assert!(flat.contains(&"/work/dir/".to_string()), "{flat:?}");
        // A `$`/`%`/`*` expression, a bare program name and a redirection are not paths.
        assert!(!flat.iter().any(|p| p.contains("HOME")), "{flat:?}");
        assert!(!flat.iter().any(|p| p.contains('%')), "{flat:?}");
        assert!(!flat.iter().any(|p| p.contains('*')), "{flat:?}");
        assert!(!flat.contains(&"/work/mkdir".to_string()), "{flat:?}");
    }
}
