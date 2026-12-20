//! The permission dialog (issue #75) — the `Ui::request_permission` presentation.
//!
//! ## What is pinned, and what is not
//!
//! This reproduces the two dialog variants **observed** in `docs/spec/tui/interactive.md`
//! §5 (a `Write`/`Edit` call) and §5.1 (a mutating `Bash` call), captured cell-exact under a
//! PTY in `--permission-mode default`. The pinned strings — the header, title, question,
//! the three option labels, and the footer — are asserted byte-for-byte by the tests below.
//!
//! The dialog is **tool-specific** (§5.1): the question, the "allow-always" label, the body,
//! and the footer all vary by tool. Only `Write`/`Edit` and `Bash` were observed, so only they
//! are reproduced; any other tool falls back to the *generic* question with **allow-always
//! omitted** — its label was never observed, so it is **held, not invented** (§7 discipline).
//!
//! Precisely pinned (tests):
//! - `Write`/`Edit`: header `● Write(<basename>)`, title `Create file`, question
//!   `Do you want to create <basename>?`, options `Yes` / `Yes, allow all edits during this
//!   session (shift+tab)` / `No`, footer `Esc to cancel · Tab to amend`.
//! - `Bash`: header `● Bash(<command>)`, title `Bash command`, question
//!   `Do you want to proceed?`, options `Yes` / `Yes, and always allow access to <dir>/ from
//!   this project` / `No`, footer `Esc to cancel · Tab to amend · ctrl+e to explain`.
//!
//! The **body preview** is tool-distinct (T-36, spec §8.1): a `Write` (a new file) shows the
//! numbered new-file content preview the §5 capture pinned; an `Edit` (a replacement in an
//! existing file) shows a **diff** — replaced lines `-`, replacement lines `+`. The §5 capture
//! drove a `Write`, so an edit was never observed; only the preview is added and the title/
//! question stay as observed. The diff marker idiom is the repo's own (`Edit`'s `structuredPatch`
//! in `crates/jack-tools/src/edit.rs`; the transcript diff `push_diff_line`, #74).
//!
//! The **plan-exit** approval (#263, T-43): under `plan` mode the registered `ExitPlanMode` call
//! is an *ask*, and its dialog previews the plan the human is approving — read from the call's own
//! `input.plan`. The carrier is the same one the producer uses: Jack has no plan file, so the plan
//! travels on the request (`crates/jack-tools/src/exit_plan.rs`, the producer landed in #263/!561).
//! The `plan` key name is **UNPINNED**, and !561 deliberately did not pin it: the registered
//! producer's schema declares only the optional `allowedPrompts` and admits `plan` solely through
//! its top-level `additionalProperties: {}`, so the key is model-authored text rather than a
//! declared parameter — no code site spells it, so renaming it would not even fail to compile.
//! (The other occurrence outside this file is the core test fixture, `turn.rs`'s `exit_plan()`
//! inside `mod engine_tests`, which carries no authority over the key either.) The dialog
//! therefore binds to `input` loosely: `plan` when it is a string, the request's `reason` when it
//! is absent, and a missing plan is never an error path. No capture ever produced this dialog, so every string is
//! **Jack's own voice**, and the preview is capped at [`PLAN_PREVIEW_LINES`] with an explicit
//! `… N more lines` marker: the shared overlay clips rather than scrolls (T-39), so an uncapped
//! plan would push the question and the options off the frame.
//!
//! **Not reproduced** (§7): the live key capture that selects an option — that is the input
//! loop of #77. This module owns the *presentation* and the choice→decision mapping; #77 wires
//! keys to it.

use crate::{PermissionDecision, PermissionRequest};
use std::path::Path;

/// The plan-exit preview shows at most this many plan lines (#263). The shared dialog overlay is
/// height-clamped, not scrollable (T-39), so the body must leave room for the question, the two
/// options and the footer on a 24-row terminal; the rest is announced by a marker line rather than
/// silently dropped.
const PLAN_PREVIEW_LINES: usize = 12;

/// One rendered permission dialog, built from a [`PermissionRequest`].
///
/// `lines()` is the exact frame content (for drawing); `resolve()` maps a chosen option to the
/// [`PermissionDecision`] the loop gets back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDialog {
    /// Header line, e.g. `● Write(jack-perm-probe.txt)` or `● Bash(touch /tmp/x)`.
    pub header: String,
    /// Title line, e.g. `Create file` or `Bash command`.
    pub title: String,
    /// Body lines shown under the title (path + diff preview, or command + description).
    pub body: Vec<String>,
    /// The question line, e.g. `Do you want to create x.txt?` / `Do you want to proceed?`.
    pub question: String,
    /// Option labels, in order (index 1..=n); the last is always deny.
    pub options: Vec<String>,
    /// Footer keybinding hint.
    pub footer: String,
}

impl PermissionDialog {
    /// Build the dialog for `req`, choosing the variant by tool name (spec §5 / §5.1).
    pub fn from_request(req: &PermissionRequest) -> Self {
        match req.tool.as_str() {
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => Self::write_like(req),
            "Bash" => Self::bash(req),
            "EnterPlanMode" => Self::plan_enter(req),
            "ExitPlanMode" => Self::plan_exit(req),
            _ => Self::generic(req),
        }
    }

    /// Build the **workspace-trust** question (#202), shaped from the observed `!289` fixture
    /// (`conformance/fixtures/tui/pty/workspace-trust.txt`): a framed, numbered selector with a
    /// `❯` chevron, default on option 1, `Enter`/`↓`/`Esc` bound as observed.
    ///
    /// The **framing, options and footer are the observed shape**; the body and warning are
    /// **Jack's own voice** — the body names no vendor product (`#146`/`#154`). Options: `1`
    /// trusts (the session proceeds), `2` exits.
    pub fn workspace_trust(cwd: &std::path::Path) -> Self {
        // #495: the trust screen greets with the APPROVED wordmark (#839 / #760) — the same
        // `irc::wordmark()` the `irc` splash draws, taken from the same source so the two can never
        // diverge — and no older logo or banner art. The body is plain text, so the mark travels as
        // its rows; `wordmark()` builds them from the glyph constants, so the mark is never ragged.
        let mut body: Vec<String> = crate::irc::wordmark();
        body.push(String::new());
        body.push(cwd.display().to_string());
        body.push(String::new());
        body.push(
            "Quick safety check: is this a project you created, or one you trust? If not, take \
             a moment to review what is in this folder first."
                .to_string(),
        );
        body.push(String::new());
        body.push("Jack will be able to read, edit and execute files here.".to_string());
        Self {
            header: "Accessing workspace:".to_string(),
            title: String::new(),
            body,
            question: String::new(),
            options: vec![
                "1. Yes, I trust this folder".to_string(),
                "2. No, exit".to_string(),
            ],
            footer: "Enter to confirm \u{b7} Esc to cancel".to_string(),
        }
    }

    /// Build the **permissive-mode opt-in** question (T-41): the one-time confirmation asked when
    /// `shift+tab` would enter the most permissive mode (`bypassPermissions`;
    /// `docs/TUI_ARCHITECTURE_SPEC.md` §9.1: "entering the most permissive mode requires confirming
    /// a one-time dialog").
    ///
    /// No capture ever produced this dialog, so — like the trust prompt's body —
    /// **every string here is Jack's own voice**, not a reproduced observation. The framing and the
    /// `❯` selector reuse the observed shape ([`Self::workspace_trust`]). Option `1` accepts (the
    /// session then runs tools without asking), option `2` keeps asking; `Esc` cancels.
    pub fn permissive_optin() -> Self {
        Self {
            header: "Enable bypass permissions?".to_string(),
            title: String::new(),
            body: vec![
                "In this mode Jack runs every tool without asking first \u{2014} file edits, shell \
                 commands, and anything the ruleset would otherwise prompt for."
                    .to_string(),
                String::new(),
                "Only enable this in a workspace you trust.".to_string(),
            ],
            question: String::new(),
            options: vec![
                "1. Yes, run everything without asking".to_string(),
                "2. No, keep asking".to_string(),
            ],
            footer: "Enter to confirm \u{b7} Esc to cancel".to_string(),
        }
    }

    /// The **1-based** option index of the restart dialog's DECLINE row (`1. Not now`), which is
    /// also the row [`Self::restart_confirm`] opens on, so a bare `Enter` answers no (#398).
    pub const RESTART_DECLINE_INDEX: usize = 1;

    /// The **1-based** option index of the restart dialog's APPROVAL row (`2. Restart now`).
    ///
    /// #398 MEDIUM: the approval is deliberately NOT option `1`. The dialog opens on option 1, and
    /// `Enter` selects the highlighted row, so an approval on option 1 would let a stray (or
    /// doubled) `Enter` re-exec the process. Approving must take a deliberate cursor move first;
    /// the `restart_confirm_dialog_is_a_two_option_yes_no` test pins these numbers to the strings
    /// the dialog actually draws, so renumbering the rows without them fails a test.
    pub const RESTART_APPROVE_INDEX: usize = 2;

    /// Build the **restart** confirmation (#398): the one question put in front of a human before
    /// the process re-execs onto the installed build with `--resume`.
    ///
    /// Like the trust and mode-opt-in dialogs, **every string here is Jack's own voice** — no
    /// capture exists — and the framing and `❯` selector reuse [`Self::workspace_trust`]'s shape.
    ///
    /// #398 MEDIUM: option `1` is the DECLINE (`Not now`) and option `2` is the approval
    /// (`Restart now`). The dialog opens on option 1, so a stray `Enter` — or a double-`Enter` —
    /// answers No; approving takes a deliberate cursor move first. `Esc` cancels and is a **no**
    /// too. Nothing here re-execs anything: the session's restart path is the only code that acts
    /// on the answer.
    pub fn restart_confirm() -> Self {
        Self {
            header: "Restart Jack?".to_string(),
            title: String::new(),
            body: vec![
                "Jack stops this process and starts the installed build again, resuming this \
                 session where it left off."
                    .to_string(),
                String::new(),
                "A restart is needed for a newly installed build to take effect.".to_string(),
            ],
            question: String::new(),
            options: vec![
                "1. Not now, keep this process".to_string(),
                "2. Restart now".to_string(),
            ],
            footer: "Enter to confirm \u{b7} Esc to cancel".to_string(),
        }
    }

    /// §5 — the `Write`/`Edit` "create file" dialog.
    ///
    /// `NotebookEdit` shares this shape because it writes a file, but its path lives in
    /// `notebook_path` (#591), so the field is resolved by falling back rather than assumed to be
    /// `file_path` — otherwise a notebook approval would ask about a file named "".
    fn write_like(req: &PermissionRequest) -> Self {
        let path = str_field(&req.input, "file_path")
            .or_else(|| str_field(&req.input, "notebook_path"))
            .unwrap_or_default();
        let basename = Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&path);

        let mut body = vec![format!(" {path}")];
        match (
            str_field(&req.input, "content"),
            str_field(&req.input, "old_string"),
            str_field(&req.input, "new_string"),
        ) {
            // `Write`: a new-file preview — each content line, numbered (the observed §5 shape).
            (Some(content), _, _) => {
                for (i, line) in content.lines().enumerate() {
                    body.push(format!("{:>3} {}", i + 1, line));
                }
            }
            // `Edit` (T-36, spec §8.1): a file-edit approval previews the change as a **diff** —
            // the replaced lines marked `-`, their replacement marked `+`. Same idiom as the
            // `Edit` tool's own `structuredPatch` (`crates/jack-tools/src/edit.rs`) and the
            // transcript diff (`push_diff_line`, #74). **Operator-specified**: the observed §5
            // capture drove a *Write* (create a new file), so an edit-of-an-existing-file was
            // never observed; only the preview is added, and the title/question stay as observed.
            (None, Some(old), Some(new)) => {
                for line in old.lines() {
                    body.push(format!(" -{line}"));
                }
                for line in new.lines() {
                    body.push(format!(" +{line}"));
                }
            }
            _ => {}
        }

        Self {
            header: format!("● {}({})", req.tool, basename),
            title: "Create file".to_string(),
            body,
            question: format!("Do you want to create {basename}?"),
            options: vec![
                "1. Yes".to_string(),
                "2. Yes, allow all edits during this session (shift+tab)".to_string(),
                "3. No".to_string(),
            ],
            footer: "Esc to cancel · Tab to amend".to_string(),
        }
    }

    /// §5.1 — the mutating-`Bash` dialog.
    fn bash(req: &PermissionRequest) -> Self {
        let command = str_field(&req.input, "command").unwrap_or_default();
        let description = str_field(&req.input, "description").unwrap_or_default();

        let mut body = vec![String::new(), format!("   {command}")];
        if !description.is_empty() {
            body.push(format!("   {description}"));
        }

        // The allow-always option is rendered **per command shape** (§5.2). The `<dir>` is the
        // command path's parent directory (verified path-derived: with cwd `/tmp/x` and command
        // `touch /var/tmp/f`, the label shows `tmp/` — the path's parent — not the cwd).
        let dir = first_absolute_path_parent(&command).unwrap_or_else(|| ".".to_string());
        let option2 = match command.split_once(" && ") {
            // Compound (§5.2): `… allow access to <dir>/ and <first-subcommand> commands`.
            Some((first, _)) => format!("2. Yes, and allow access to {dir}/ and {first} commands"),
            // Single (§5.1): `… always allow access to <dir>/ from this project`.
            None => format!("2. Yes, and always allow access to {dir}/ from this project"),
        };
        Self {
            header: format!("● Bash({command})"),
            title: "Bash command".to_string(),
            body,
            question: "Do you want to proceed?".to_string(),
            options: vec!["1. Yes".to_string(), option2, "3. No".to_string()],
            footer: "Esc to cancel · Tab to amend · ctrl+e to explain".to_string(),
        }
    }

    /// #263 (T-43) — the plan-exit approval: the plan the model wants approved, from the call's
    /// own `input.plan`. No capture produced this dialog, so every string is Jack's own voice; the
    /// approve answer is a plain `Allow` (there is no rule to remember, so no allow-always middle
    /// option), and `Esc`/`2. No` denies, which leaves the plan engine read-only.
    ///
    /// `plan` is an undeclared convention, not a schema property — the producer (#263/!561)
    /// declares only `allowedPrompts` and merely permits extras — so the body degrades instead of
    /// failing: the plan when present, the request's own `reason` when the key is absent or not a
    /// string, and a plain statement when neither carries text.
    fn plan_exit(req: &PermissionRequest) -> Self {
        let mut body = Vec::new();
        match str_field(&req.input, "plan") {
            Some(plan) => {
                let lines: Vec<&str> = plan.lines().collect();
                let shown = lines.len().min(PLAN_PREVIEW_LINES);
                body.extend(lines[..shown].iter().map(|line| format!("  {line}")));
                if lines.len() > shown {
                    body.push(format!("  … {} more line(s)", lines.len() - shown));
                }
            }
            // The pinned description tells the model the plan lives in a plan file Jack does not
            // have; a call that arrives without one is still answerable, and says so.
            None => {
                let reason = req.reason.trim();
                body.push(if reason.is_empty() {
                    "  (no plan text accompanied this request)".to_string()
                } else {
                    format!("  {reason}")
                });
            }
        }
        Self {
            header: "● ExitPlanMode".to_string(),
            title: "Plan".to_string(),
            body,
            question: "Do you want to approve this plan and start implementing?".to_string(),
            options: vec!["1. Yes".to_string(), "2. No".to_string()],
            footer: "Esc to cancel · Tab to amend".to_string(),
        }
    }

    /// The **plan-entry** question (#431). `EnterPlanMode` takes no parameters, so there is nothing
    /// to preview: the body states what approving does (the session becomes read-only until a plan
    /// is approved) and why it is being asked (the engine's own reason). Declared as Jack's own
    /// voice — the pinned CLI's entry dialog copy is unobserved, so nothing observed is claimed.
    fn plan_enter(req: &PermissionRequest) -> Self {
        let mut body = Vec::new();
        let reason = req.reason.trim();
        if !reason.is_empty() {
            body.push(format!("  {reason}"));
        }
        body.push(String::new());
        body.push("  Jack will read and search only; edits and mutating commands are".to_string());
        body.push("  refused until you approve a plan with ExitPlanMode.".to_string());
        Self {
            header: "● EnterPlanMode".to_string(),
            title: "Plan mode".to_string(),
            body,
            question: "Do you want to plan first, in read-only mode?".to_string(),
            options: vec!["1. Yes".to_string(), "2. No".to_string()],
            footer: "Esc to cancel · Tab to amend".to_string(),
        }
    }

    /// Any other tool: the *generic* question, **allow-always omitted** (its label is unobserved,
    /// so it is held rather than invented — §7). Options renumber because there is no middle one.
    fn generic(req: &PermissionRequest) -> Self {
        let mut body = Vec::new();
        if let Some(obj) = req.input.as_object() {
            for (k, v) in obj {
                body.push(format!("   {k}: {v}"));
            }
        }
        Self {
            header: format!("● {}(…)", req.tool),
            title: req.tool.clone(),
            body,
            question: "Do you want to proceed?".to_string(),
            options: vec!["1. Yes".to_string(), "2. No".to_string()],
            footer: "Esc to cancel · Tab to amend".to_string(),
        }
    }

    /// The frame content, one string per line — header, title, body, question, options, footer.
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![self.header.clone(), self.title.clone()];
        out.extend(self.body.iter().cloned());
        out.push(self.question.clone());
        out.extend(self.options.iter().cloned());
        out.push(String::new());
        out.push(self.footer.clone());
        out
    }

    /// The single-line `❯`-cursor rendering of the options (the selection idiom of §5).
    pub fn options_with_cursor(&self, selected: usize) -> Vec<String> {
        self.options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                if i + 1 == selected {
                    format!("❯ {o}")
                } else {
                    format!("  {o}")
                }
            })
            .collect()
    }

    /// Whether this dialog offers an "allow always" middle option.
    pub fn has_allow_always(&self) -> bool {
        self.options.len() >= 3
    }

    /// Map a chosen option (1-based) to the decision the loop receives.
    ///
    /// Option 1 = allow once, option 2 = allow always (only when present), anything else
    /// (the final `No`, or cancelling) = deny with no feedback.
    pub fn resolve(&self, choice: usize) -> PermissionDecision {
        match choice {
            1 => PermissionDecision::Allow,
            2 if self.has_allow_always() => PermissionDecision::AllowAlways,
            _ => PermissionDecision::Deny { feedback: None },
        }
    }
}

fn str_field(input: &serde_json::Value, key: &str) -> Option<String> {
    input.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

/// The parent directory name of the first absolute path token in `command`, as `<name>/`
/// (spec §5.1 observed `tmp/` for `touch /tmp/…`). Returns `None` if no absolute path is found.
fn first_absolute_path_parent(command: &str) -> Option<String> {
    for token in command.split_whitespace() {
        if token.starts_with('/') {
            let p = Path::new(token);
            if let Some(name) = p
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|s| s.to_str())
            {
                return Some(name.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_req() -> PermissionRequest {
        PermissionRequest {
            call_id: "c1".into(),
            tool: "Write".into(),
            input: json!({"file_path": "/tmp/jack-perm-probe.txt", "content": "hello"}),
            reason: "not auto-approved".into(),
        }
    }

    #[test]
    fn write_dialog_matches_spec_section_5() {
        let d = PermissionDialog::from_request(&write_req());
        // Pinned §5 strings, byte-for-byte.
        assert_eq!(d.header, "● Write(jack-perm-probe.txt)");
        assert_eq!(d.title, "Create file");
        assert_eq!(d.question, "Do you want to create jack-perm-probe.txt?");
        assert_eq!(
            d.options,
            vec![
                "1. Yes",
                "2. Yes, allow all edits during this session (shift+tab)",
                "3. No",
            ]
        );
        assert_eq!(d.footer, "Esc to cancel · Tab to amend");
        // basename only (not the full path) in the question; full path in the body.
        assert!(d
            .body
            .iter()
            .any(|l| l.trim() == "/tmp/jack-perm-probe.txt"));
        assert!(d.body.iter().any(|l| l.contains("1 hello")));
    }

    /// #591 — `NotebookEdit` writes a notebook, so its approval is the write-shaped dialog, and
    /// the path it names lives in `notebook_path` (not `file_path`). Routing it to the write
    /// dialog without that field would ask the human about a file named "".
    #[test]
    fn notebook_edit_dialog_names_the_notebook_path() {
        let req = PermissionRequest {
            call_id: "n1".into(),
            tool: "NotebookEdit".into(),
            input: json!({
                "notebook_path": "/tmp/analysis.ipynb",
                "cell_id": "cell-2",
                "new_source": "print(1)"
            }),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.header, "● NotebookEdit(analysis.ipynb)");
        // The full notebook path is shown, and the basename (not the empty string) in the question.
        assert!(
            d.body.iter().any(|l| l.trim() == "/tmp/analysis.ipynb"),
            "{:?}",
            d.body
        );
        assert_eq!(d.question, "Do you want to create analysis.ipynb?");
    }

    #[test]
    fn write_dialog_options_render_the_cursor_on_the_selection() {
        let d = PermissionDialog::from_request(&write_req());
        let opts = d.options_with_cursor(1);
        assert_eq!(opts[0], "❯ 1. Yes");
        assert_eq!(
            opts[1],
            "  2. Yes, allow all edits during this session (shift+tab)"
        );
        assert_eq!(opts[2], "  3. No");
    }

    /// T-36 (spec §8.1): an `Edit` (a replacement in an existing file) previews the change as a
    /// **diff** — replaced lines `-`, replacement lines `+` — not the numbered new-file preview a
    /// `Write` shows. The §5 capture drove a `Write`, so the title/question stay as observed.
    #[test]
    fn edit_dialog_previews_the_change_as_a_diff() {
        let req = PermissionRequest {
            call_id: "e1".into(),
            tool: "Edit".into(),
            input: json!({
                "file_path": "/tmp/jack-edit-probe.txt",
                "old_string": "let x = 1;\nlet y = 2;",
                "new_string": "let x = 3;"
            }),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.header, "● Edit(jack-edit-probe.txt)");
        // The path is still shown.
        assert!(d
            .body
            .iter()
            .any(|l| l.trim() == "/tmp/jack-edit-probe.txt"));
        // Each replaced line is marked `-`, each replacement line `+` (the repo's diff idiom).
        assert!(
            d.body.iter().any(|l| l.trim() == "-let x = 1;"),
            "{:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.trim() == "-let y = 2;"),
            "{:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.trim() == "+let x = 3;"),
            "{:?}",
            d.body
        );
        // It is a diff, not the numbered new-file preview a `Write` renders.
        assert!(
            !d.body.iter().any(|l| l.starts_with("  1 ")),
            "an edit is not a new-file preview: {:?}",
            d.body
        );
        // The observed §5 title/question are unchanged (the Edit variant adds only the preview).
        assert_eq!(d.title, "Create file");
        assert_eq!(d.question, "Do you want to create jack-edit-probe.txt?");
    }

    #[test]
    fn bash_dialog_matches_spec_section_5_1() {
        let req = PermissionRequest {
            call_id: "c2".into(),
            tool: "Bash".into(),
            input: json!({"command": "touch /tmp/jack-perm-probe-touched",
                          "description": "Create empty probe file in /tmp"}),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.header, "● Bash(touch /tmp/jack-perm-probe-touched)");
        assert_eq!(d.title, "Bash command");
        assert_eq!(d.question, "Do you want to proceed?");
        assert_eq!(
            d.options,
            vec![
                "1. Yes",
                "2. Yes, and always allow access to tmp/ from this project",
                "3. No",
            ]
        );
        assert_eq!(d.footer, "Esc to cancel · Tab to amend · ctrl+e to explain");
        assert!(d
            .body
            .iter()
            .any(|l| l.contains("touch /tmp/jack-perm-probe-touched")));
        assert!(d
            .body
            .iter()
            .any(|l| l.contains("Create empty probe file in /tmp")));
    }

    #[test]
    fn bash_allow_always_dir_is_path_derived_not_cwd() {
        // Captured with cwd `/tmp/x`: a command touching `/var/tmp/...` shows `tmp/` — the
        // path's parent — not the cwd (`x`). Locks the derivation as path-based.
        let req = PermissionRequest {
            call_id: "c4".into(),
            tool: "Bash".into(),
            input: json!({"command": "touch /var/tmp/jack-perm-probe-var2"}),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(
            d.options[1],
            "2. Yes, and always allow access to tmp/ from this project"
        );
    }

    #[test]
    fn bash_compound_command_uses_the_allow_and_commands_form() {
        // §5.2: a compound command renders a distinct option 2.
        let req = PermissionRequest {
            call_id: "c5".into(),
            tool: "Bash".into(),
            input: json!({"command": "touch /var/tmp/jack-perm-probe-var && ls -la /var/tmp/jack-perm-probe-var"}),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(
            d.options[1],
            "2. Yes, and allow access to tmp/ and touch /var/tmp/jack-perm-probe-var commands"
        );
    }

    #[test]
    fn choice_maps_to_the_three_decisions() {
        let d = PermissionDialog::from_request(&write_req());
        assert!(d.resolve(1).permits());
        assert_eq!(d.resolve(2), PermissionDecision::AllowAlways);
        assert_eq!(d.resolve(3), PermissionDecision::Deny { feedback: None });
        // cancelling (anything out of range) is deny, fail-closed.
        assert_eq!(d.resolve(0), PermissionDecision::Deny { feedback: None });
        assert_eq!(d.resolve(9), PermissionDecision::Deny { feedback: None });
    }

    #[test]
    fn allow_always_is_absent_for_an_unobserved_tool() {
        let req = PermissionRequest {
            call_id: "c3".into(),
            tool: "WebFetch".into(),
            input: json!({"url": "http://x"}),
            reason: "not auto-approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert!(!d.has_allow_always());
        assert_eq!(d.question, "Do you want to proceed?");
        assert_eq!(d.options, vec!["1. Yes", "2. No"]);
        // with no allow-always, choice 2 is deny, not allow-always.
        assert_eq!(d.resolve(2), PermissionDecision::Deny { feedback: None });
    }

    /// #431: the plan-ENTRY ask has its own frame — it is not the generic `● EnterPlanMode(…)`
    /// dump, and it must not inherit the exit's "approve this plan" question (there is no plan yet:
    /// the tool takes no parameters). It states what approving does and offers the same one-shot
    /// yes/no, since there is no rule to allow-always.
    #[test]
    fn plan_enter_dialog_asks_for_read_only_mode_and_has_no_plan_to_preview() {
        let req = PermissionRequest {
            call_id: "e1".into(),
            tool: "EnterPlanMode".into(),
            input: json!({}),
            reason: "EnterPlanMode asks to work read-only until you approve a plan.".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.header, "● EnterPlanMode");
        assert_eq!(d.title, "Plan mode");
        assert!(
            d.body.iter().any(|l| l.contains("read-only")),
            "the entry dialog must state the read-only posture: {:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.contains("ExitPlanMode")),
            "the entry dialog must name how the plan is approved: {:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.contains(req.reason.as_str())),
            "the engine's own reason is shown, not discarded: {:?}",
            d.body
        );
        assert!(
            !d.question.contains("approve this plan"),
            "entering must not ask to approve a plan that does not exist yet: {}",
            d.question
        );
        assert!(!d.has_allow_always(), "there is no rule to allow-always");
        assert_eq!(d.options, vec!["1. Yes", "2. No"]);
        assert_eq!(d.resolve(1), PermissionDecision::Allow);
        assert_eq!(d.resolve(2), PermissionDecision::Deny { feedback: None });
    }

    /// #263 (T-43): the plan-exit ask previews the plan from the call's own `input.plan`, and its
    /// approve answer is a plain `Allow` — there is no allow-always middle option to remember.
    #[test]
    fn plan_exit_dialog_previews_the_plan_and_approves_once() {
        let req = PermissionRequest {
            call_id: "p1".into(),
            tool: "ExitPlanMode".into(),
            input: json!({"plan": "PLANPROBE_STEP_ONE\nPLANPROBE_STEP_TWO"}),
            reason: "ExitPlanMode requires the plan to be approved".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.header, "● ExitPlanMode");
        assert_eq!(d.title, "Plan");
        // The plan's own lines are the body — not the generic escaped `key: value` rendering.
        assert!(
            d.body.iter().any(|l| l.contains("PLANPROBE_STEP_ONE")),
            "{:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.contains("PLANPROBE_STEP_TWO")),
            "{:?}",
            d.body
        );
        assert!(
            !d.body.iter().any(|l| l.contains("\\n")),
            "the plan must not be a single escaped line: {:?}",
            d.body
        );
        assert!(!d.has_allow_always(), "there is no rule to allow-always");
        assert_eq!(d.options, vec!["1. Yes", "2. No"]);
        assert_eq!(d.resolve(1), PermissionDecision::Allow);
        assert_eq!(d.resolve(2), PermissionDecision::Deny { feedback: None });
    }

    /// #263: a plan longer than the preview cap is truncated with an explicit marker — the shared
    /// overlay clips rather than scrolls (T-39), so the question and options must stay on screen.
    #[test]
    fn plan_exit_dialog_caps_a_long_plan_and_says_how_many_lines_are_hidden() {
        let plan: String = (1..=PLAN_PREVIEW_LINES + 3)
            .map(|i| format!("PLANPROBE_LINE_{i}\n"))
            .collect();
        let req = PermissionRequest {
            call_id: "p2".into(),
            tool: "ExitPlanMode".into(),
            input: json!({ "plan": plan }),
            reason: String::new(),
        };
        let d = PermissionDialog::from_request(&req);
        assert!(
            d.body.iter().any(|l| l.contains("PLANPROBE_LINE_1")),
            "{:?}",
            d.body
        );
        let first_hidden = format!("PLANPROBE_LINE_{}", PLAN_PREVIEW_LINES + 1);
        assert!(
            !d.body.iter().any(|l| l.contains(first_hidden.as_str())),
            "lines past the cap must not be rendered: {:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.contains("3 more line(s)")),
            "the hidden count is stated, not silently dropped: {:?}",
            d.body
        );
    }

    /// #263: a call with no plan text is still answerable and says so — the pinned description
    /// assumes a plan file Jack does not have (`jack-tools::exit_plan`, landed in !561).
    #[test]
    fn plan_exit_dialog_without_plan_text_says_so() {
        let req = PermissionRequest {
            call_id: "p3".into(),
            tool: "ExitPlanMode".into(),
            input: json!({}),
            reason: String::new(),
        };
        let d = PermissionDialog::from_request(&req);
        assert_eq!(d.options, vec!["1. Yes", "2. No"]);
        assert!(
            d.body.iter().any(|l| l.contains("no plan text")),
            "{:?}",
            d.body
        );
    }

    /// #263: `plan` is an undeclared convention (the producer permits extras), so an absent key falls back
    /// to the request's own `reason` — a non-string `plan` must not render as escaped JSON, and a
    /// missing plan must never be an error path.
    #[test]
    fn plan_exit_dialog_without_plan_key_degrades_to_the_reason() {
        let req = PermissionRequest {
            call_id: "p4".into(),
            tool: "ExitPlanMode".into(),
            input: json!({ "plan": 42 }),
            reason: "PLANPROBE_REASON_TEXT".into(),
        };
        let d = PermissionDialog::from_request(&req);
        assert!(
            d.body.iter().any(|l| l.contains("PLANPROBE_REASON_TEXT")),
            "{:?}",
            d.body
        );
        assert!(
            !d.body.iter().any(|l| l.contains("plan text accompanied")),
            "the reason must replace the placeholder, not join it: {:?}",
            d.body
        );
        assert_eq!(d.resolve(1), PermissionDecision::Allow);
        assert_eq!(d.resolve(2), PermissionDecision::Deny { feedback: None });
    }

    /// #398: the restart confirmation is a framed two-option yes/no — keep this process (index 1)
    /// or restart (index 2) — with the shared Enter/Esc footer. Index 1 is the DECLINE so a bare
    /// `Enter` on the highlighted row can never approve a restart. No capture exists, so the
    /// content is **Jack's own voice**, and it carries no vendor product name (#146/#154).
    ///
    /// The two index constants are pinned HERE, against the option strings, so the answer logic in
    /// `TuiUi::apply_restart_key` can never drift from what the dialog actually draws: renumbering
    /// the rows without moving the constants fails this test.
    #[test]
    fn restart_confirm_dialog_is_a_two_option_yes_no() {
        let d = PermissionDialog::restart_confirm();
        assert_eq!(d.options.len(), 2);
        assert_eq!(d.footer, "Enter to confirm \u{b7} Esc to cancel");
        assert!(
            d.options[0].starts_with("1. Not now"),
            "option 1 keeps this process: {:?}",
            d.options
        );
        assert!(
            d.options[1].starts_with("2. Restart now"),
            "option 2 restarts: {:?}",
            d.options
        );
        // The constants the answer path uses name the rows the dialog actually draws, 1-based.
        let decline = PermissionDialog::RESTART_DECLINE_INDEX;
        let approve = PermissionDialog::RESTART_APPROVE_INDEX;
        assert_eq!(decline, 1, "the decline row must stay the one opened on");
        assert_eq!(approve, 2, "the approval row must not be option 1");
        assert!(
            d.options[decline - 1].starts_with("1. Not now"),
            "RESTART_DECLINE_INDEX pointed at {:?}",
            d.options[decline - 1]
        );
        assert!(
            d.options[approve - 1].starts_with("2. Restart now"),
            "RESTART_APPROVE_INDEX pointed at {:?}",
            d.options[approve - 1]
        );
        let all = format!("{} {:?} {:?}", d.header, d.body, d.options);
        assert!(
            all.contains("installed build"),
            "the body names what a restart gets you: {all}"
        );
    }

    /// #202: the workspace-trust dialog carries the OBSERVED shape (framed selector, two numbered
    /// options, the Enter/Esc footer) and **Jack's own voice** — no vendor name (#146/#154).
    #[test]
    fn workspace_trust_dialog_matches_the_fixture_shape() {
        let d = PermissionDialog::workspace_trust(std::path::Path::new("/tmp/x"));
        assert_eq!(d.header, "Accessing workspace:");
        assert_eq!(
            d.options,
            vec!["1. Yes, I trust this folder", "2. No, exit"]
        );
        assert_eq!(d.footer, "Enter to confirm \u{b7} Esc to cancel");
        assert!(
            d.body.iter().any(|l| l == "/tmp/x"),
            "the workspace path is shown: {:?}",
            d.body
        );
        assert!(
            d.body.iter().any(|l| l.contains("Quick safety check")),
            "the safety paragraph is present: {:?}",
            d.body
        );
        // Jack's own voice: the body carries Jack's own phrasing, not a vendor product's (#146/#154).
        let all = format!("{} {:?}", d.header, d.body);
        assert!(
            all.contains("Jack will be able to read"),
            "Jack's own voice in the dialog: {all}"
        );
    }

    /// T-41: the permissive-mode opt-in is a framed two-option yes/no — accept (index 1) or keep
    /// asking (index 2) — with the shared Enter/Esc footer. No observed strings exist for it, so the
    /// content is **Jack's own voice**.
    #[test]
    fn permissive_optin_dialog_is_a_two_option_yes_no() {
        let d = PermissionDialog::permissive_optin();
        assert_eq!(d.options.len(), 2);
        assert_eq!(d.footer, "Enter to confirm \u{b7} Esc to cancel");
        assert!(
            d.options[0].starts_with("1. Yes"),
            "option 1 accepts the opt-in: {:?}",
            d.options
        );
        assert!(
            d.options[1].starts_with("2. No"),
            "option 2 keeps asking: {:?}",
            d.options
        );
        let all = format!("{} {:?}", d.header, d.body);
        assert!(
            all.contains("without asking"),
            "the dialog names what bypass means: {all}"
        );
    }
}
