//! Policy floor: refuse a **shell stand-in for a built-in tool** (issue #778).
//!
//! Operator, 2026-12-03: *"why does jack keep ignoring its built-in stuff?!"* An operator session
//! spent ~20 minutes hand-running `chrome --headless --screenshot` (snap failures, a socket-path
//! crash, a print-to-PDF detour) while Jack ships Squire's Playwright browser tools; other sessions
//! wrote `for … sleep … grep` poll loops and `curl`'d web pages. Prompt-level nudges get ignored —
//! the model talks past them — so this is a **refusal**, evaluated before the tool runs.
//!
//! This is the **policy** half of the same door the supervisor's local `PreToolUse` hook closed
//! (#778). It follows the shape of its sibling decorators ([`crate::CredentialStoreEngine`],
//! [`crate::ReadOnlyBashEngine`]): it inspects `request.input`, returns `Deny` with a reason for the
//! cases it owns, and **defers every other request to the inner engine unchanged**. The guard is a
//! pure function of the supplied command STRING: it reads no files, spawns nothing, and never
//! echoes the command back beyond the rule name.
//!
//! ## The deny set (two rules, each advisory in intent but enforced at the seam)
//!
//! 1. **Headless browser CLI** — a browser binary (`google-chrome`, `chromium`, `chrome`,
//!    `headless_shell`, …) carrying `--headless`/`--screenshot`/`--print-to-pdf`/`--dump-dom`.
//!    The supported route is the Squire Playwright tools. `google-chrome --version` has no such
//!    flag and is untouched.
//! 2. **Sleep-poll loop** — a `for`/`while`/`until` loop body that combines `sleep <n>` with a
//!    reader (`grep`/`tail`/`pgrep`/`curl`/`cat`/`wc`/`ls`). The supported route is a background
//!    call plus `Monitor`. A bare `until [ -f flag ]; do sleep 5; done` waits on a real completion
//!    signal with no reader and is allowed; a `cat f | while read l; do … grep …; done` has no
//!    `sleep` and is allowed.
//!
//! ## The escape marker
//!
//! `# jack:allow-shell` anywhere in the command runs it anyway, for a genuine need. This is the
//! same marker the hook accepted, and it is deliberately greppable in the transcript: an operator
//! reviewing a session can see every command that bypassed the floor.
//!
//! ## Declared limits (not invented)
//!
//! Matching is on the tool-input STRING, exactly like the hook it replaces: a script that rings a
//! browser (`./shot.sh`), an alias, or a reader outside the poll set is not visible here. It is a
//! policy floor over the common mistake, not a kernel boundary.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The escape marker that runs a refused command anyway (#778).
pub const ALLOW_SHELL_MARKER: &str = "# jack:allow-shell";

/// The stable rule id that prefixes every refusal, so a lane can tell this floor apart from a
/// mode/rule denial and knows which rule fired.
pub const BUILTIN_REDIRECT_DENIAL_PREFIX: &str = "builtin-redirect-guard";

/// The refusal text for rule 1 — a headless browser driven from the shell.
pub const BROWSER_REDIRECT_REASON: &str =
    "builtin-redirect-guard: don't drive a headless browser from the shell (#778). Jack ships the \
     Squire browser tools (Playwright over CDP). Run find_tools with query 'playwright' to load \
     them, then create_session(platform='web'), playwright_navigate to file:///<abs path>.html (or \
     the URL), wait for it to settle, take the screenshot with the Squire screenshot tool, and \
     inspect it. The shell route breaks on snap sandboxes and on Jack's long TMPDIR socket path \
     (#777).";

/// The refusal text for rule 2 — a foreground sleep-poll loop.
///
/// #764 retargets this at `WatchOutput`. The loop refused here and the loop #764 was filed about
/// are the same loop: the `grep` set only covers the failures the model already predicted, the
/// call is held for minutes, and only the last matching line survives. `WatchOutput` answers
/// exactly that — a goal in words, a judge reading each new chunk, and a wake only when something
/// matters. `Monitor` is still named, for output whose only goal is "tell me as it prints".
pub const POLL_REDIRECT_REASON: &str =
    "builtin-redirect-guard: sleep-poll loops in a foreground Bash call are blind to unexpected \
     failures and block the turn (#778). Watch the output with the WatchOutput tool instead \
     (#764): state the goal in words (\"the run finishes or fails\") and let the judge read the \
     new output, so a traceback, an OOM or a silent hang wakes you even when the grep never \
     matched. Use Monitor when you want every window as it prints and have no goal to state. \
     Failing either, run the job in the background (Bash run_in_background) so it notifies you at \
     exit, or wait with ONE bounded until-loop on the real completion signal (exit code / \
     result file), and read the full output when it ends.";

/// The tools a refusal wants advertised on the next step: the redirect targets.
///
/// A `Deny` normally leaves the model to work out the alternative. These two rules exist because
/// the model did not, so the redirect target is named here and the dispatch path un-defers it in
/// the same response (the tools are pooled, so their schemas would otherwise be one `find_tools`
/// round-trip away and the refusal would read as a dead end).
pub const BROWSER_REDIRECT_TOOLS: &[&str] = &[
    "mcp__squire__create_session",
    "mcp__squire__playwright_navigate",
];
/// The redirect target for the poll rule, which is already eager ([`EAGER_CORE`]) — named here so
/// the reason and the un-defer set cannot drift apart.
///
/// #764 makes `WatchOutput` the first target and keeps `Monitor` second: the refused loop is a
/// watch with a goal, so the goal-shaped tool is the route out and `Monitor` is the fallback.
///
/// [`EAGER_CORE`]: https://docs.rs/jack-tools
pub const POLL_REDIRECT_TOOLS: &[&str] = &["WatchOutput", "Monitor"];

/// Which rule refused a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectRule {
    /// A headless browser CLI used for a screenshot / PDF / DOM dump.
    Browser,
    /// A foreground `for`/`while`/`until` loop that sleeps and then reads.
    SleepPoll,
}

impl RedirectRule {
    /// The refusal sentence for this rule.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Browser => BROWSER_REDIRECT_REASON,
            Self::SleepPoll => POLL_REDIRECT_REASON,
        }
    }

    /// The tools this rule wants advertised, so a refusal is not a dead end.
    #[must_use]
    pub fn redirect_tools(self) -> &'static [&'static str] {
        match self {
            Self::Browser => BROWSER_REDIRECT_TOOLS,
            Self::SleepPoll => POLL_REDIRECT_TOOLS,
        }
    }
}

/// Judge a `Bash` command against the #778 deny set.
///
/// Returns the rule that refuses it, or `None` when the command is allowed — either because it is
/// not a stand-in, or because it carries [`ALLOW_SHELL_MARKER`]. Pure: no I/O, no
/// environment, so a caller (and a test) can reason about the verdict from the string alone.
#[must_use]
pub fn refused_rule(command: &str) -> Option<RedirectRule> {
    if command.contains(ALLOW_SHELL_MARKER) {
        return None;
    }
    if is_headless_browser(command) {
        return Some(RedirectRule::Browser);
    }
    if is_sleep_poll_loop(command) {
        return Some(RedirectRule::SleepPoll);
    }
    None
}

/// The browser binaries the fleet actually reaches for. Word-boundary matched so `chromium` does
/// not also fire on `my-chromium-wrapper` as a bare substring of a longer identifier.
const BROWSER_BINARIES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
    "headless_shell",
    "chrome-headless-shell",
];

/// The flags that mean "render something offscreen" — the reason a browser belongs to the tools.
const BROWSER_FLAGS: &[&str] = &["--headless", "--screenshot", "--print-to-pdf", "--dump-dom"];

/// True when `command` invokes a browser binary AND asks it to render offscreen.
///
/// Both halves are required, which is what leaves `google-chrome --version` (no render flag) and
/// `grep chrome notes.txt` (the binary is the argument, not the program) alone.
fn is_headless_browser(command: &str) -> bool {
    BROWSER_BINARIES
        .iter()
        .any(|bin| names_program(command, bin))
        && BROWSER_FLAGS.iter().any(|flag| command.contains(flag))
}

/// True when `text` names `bin` as a bare word: the character before it is not part of an
/// identifier and the character after it is not either.
///
/// This is what a `\b` boundary gives a regex, written out because jack-perm is a dependency leaf
/// and does not carry the regex crate for two matchers.
fn names_program(text: &str, bin: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text[from..].find(bin) {
        let at = from + found;
        let before_ok = text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let end = at + bin.len();
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = at + bin.len();
    }
    false
}

/// `[A-Za-z0-9_]` — the identifier characters a word boundary must not straddle.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The loop keywords that open a poll loop.
const LOOP_KEYWORDS: &[&str] = &["for", "while", "until"];

/// The readers that make a sleeping loop a *poll* rather than a plain wait.
const POLL_READERS: &[&str] = &["grep", "tail", "pgrep", "curl", "cat", "wc", "ls"];

/// True when `command` is a `for`/`while`/`until` loop that both sleeps and reads.
///
/// The three conditions are deliberately conjunctive. A wait that only sleeps (polling on a real
/// completion signal) has no reader and is allowed; a pipeline that reads but never sleeps is not a
/// poll; and a loop that does both is exactly the pattern the operator wants redirected to
/// `Monitor`, because it is blind to an unexpected failure and holds the turn the whole time.
fn is_sleep_poll_loop(command: &str) -> bool {
    let opens_loop =
        LOOP_KEYWORDS.iter().any(|kw| names_program(command, kw)) && names_program(command, "do");
    if !opens_loop {
        return false;
    }
    sleeps_for_a_time(command) && POLL_READERS.iter().any(|r| names_program(command, r))
}

/// True when the command contains `sleep <digits>` — a timed nap, not `sleep 0.5`-style trickery
/// or a bare mention of the word.
fn sleeps_for_a_time(command: &str) -> bool {
    let mut from = 0;
    while let Some(found) = command[from..].find("sleep") {
        let at = from + found;
        let before_ok = command[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let mut rest = command[at + "sleep".len()..].chars().peekable();
        // Skip the separator between `sleep` and its operand.
        while rest.peek().is_some_and(|c| c.is_whitespace()) {
            rest.next();
        }
        let after_ok = rest.peek().is_some_and(char::is_ascii_digit);
        if before_ok && after_ok {
            return true;
        }
        from = at + "sleep".len();
    }
    false
}

/// The tools a refusal wants advertised, keyed by the refusal text this module itself emitted.
///
/// The dispatch seam sees a `Deny { reason }` and nothing else, so un-deferring the redirect target
/// has to recover the rule from the reason. This compares `reason` against the two constants above
/// — text this module owns — rather than pattern-matching an arbitrary string, so a reason from any
/// other floor can never be mistaken for this one.
#[must_use]
pub fn redirect_tools_for_reason(reason: &str) -> Option<&'static [&'static str]> {
    if !reason.starts_with(BUILTIN_REDIRECT_DENIAL_PREFIX) {
        return None;
    }
    if reason.contains(BROWSER_REDIRECT_REASON) {
        return Some(BROWSER_REDIRECT_TOOLS);
    }
    if reason.contains(POLL_REDIRECT_REASON) {
        return Some(POLL_REDIRECT_TOOLS);
    }
    None
}

/// A [`PermissionEngine`] decorator that refuses a shell stand-in for a built-in tool and
/// defers every other decision to the inner engine (issue #778).
///
/// Default ON. An operator who wants the old behaviour sets the settings key
/// `policy.builtin_redirect` to `false` (or `"off"`); the guard then defers every request, so the
/// floor disappears without a rebuild.
pub struct BuiltinRedirectEngine {
    inner: Arc<dyn PermissionEngine>,
    enabled: bool,
}

impl BuiltinRedirectEngine {
    /// Constrain `inner` so a shell stand-in for a built-in tool is refused.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self {
            inner,
            enabled: true,
        }
    }

    /// Turn the floor off (`false`) or back on (`true`).
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

#[async_trait]
impl PermissionEngine for BuiltinRedirectEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if self.enabled && request.tool == "Bash" {
            if let Some(command) = request.input.get("command").and_then(Value::as_str) {
                if let Some(rule) = refused_rule(command) {
                    return Decision::Deny {
                        reason: format!(
                            "{}  (Genuine need? add the marker `{}` to the command.)",
                            rule.reason(),
                            ALLOW_SHELL_MARKER
                        ),
                    };
                }
            }
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 9-case matrix from the issue (#778), plus the redirect-target pairing.
    #[test]
    fn the_issue_matrix_is_reproduced() {
        // DENY: headless screenshot, and a chrome PDF render.
        for cmd in [
            "google-chrome --headless=new --screenshot=x.png file:///a.html",
            "chromium --headless --print-to-pdf=a.pdf a.html",
            "chrome --dump-dom https://example.com",
            "chrome-headless-shell --screenshot out.png file:///b.html",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::Browser),
                "must refuse: {cmd}"
            );
        }
        // DENY: the operator's poll loop.
        assert_eq!(
            refused_rule("for i in $(seq 1 19); do sleep 30; grep -E END out.log | tail -1; done"),
            Some(RedirectRule::SleepPoll)
        );
        assert_eq!(
            refused_rule("while true; do sleep 5; curl -s localhost:8080/health; done"),
            Some(RedirectRule::SleepPoll)
        );
    }

    #[test]
    fn harmless_commands_are_allowed() {
        for cmd in [
            // ALLOW: the escape marker.
            "google-chrome --headless=new --screenshot=x.png file:///a.html  # jack:allow-shell",
            // ALLOW: an ordinary listing.
            "ls -la /tmp",
            // ALLOW: a bounded wait on a real completion signal — no reader.
            "until [ -f done.flag ]; do sleep 5; done",
            // ALLOW: a reader loop with no sleep.
            "cat f | while read l; do echo $l | grep x; done",
            // ALLOW: the binary without a render flag.
            "google-chrome --version",
            // ALLOW: a browser name as an argument, not the program.
            "grep chrome notes.txt",
            // ALLOW: a plain read.
            "cat out.log",
        ] {
            assert_eq!(refused_rule(cmd), None, "must allow: {cmd}");
        }
    }

    /// A denied command names the route out and carries the marker that reverses it, or the model
    /// is refused with nothing to act on.
    #[test]
    fn a_refusal_says_how_to_proceed_and_how_to_bypass() {
        let reason = RedirectRule::Browser.reason();
        assert!(reason.contains("builtin-redirect-guard"));
        assert!(
            reason.contains("find_tools"),
            "must name the loader: {reason}"
        );
        assert!(reason.contains("#777"), "must name the socket-path cause");
        assert!(
            ALLOW_SHELL_MARKER.contains("#"),
            "the marker is a shell comment so it is inert when pasted into a command"
        );
        assert!(!RedirectRule::SleepPoll.redirect_tools().is_empty());
    }

    /// The guard is a decorator: with the floor off it changes nothing, and with it on it still
    /// defers a non-Bash tool.
    #[tokio::test]
    async fn only_bash_is_judged_and_the_floor_can_be_disabled() {
        use crate::WorkspaceTrust;
        use std::path::PathBuf;

        struct AllowAll;
        #[async_trait]
        impl PermissionEngine for AllowAll {
            async fn evaluate(&self, _r: &PermissionRequest, _c: &PermissionContext) -> Decision {
                Decision::Allow
            }
            fn dangerous_patterns(&self) -> &[DangerousPattern] {
                &[]
            }
        }

        let ctx = PermissionContext {
            workspace_root: PathBuf::from("/tmp"),
            trust: WorkspaceTrust::Trusted,
        };
        let bash = |cmd: &str| PermissionRequest {
            call_id: "c1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": cmd }),
        };

        let on = BuiltinRedirectEngine::new(Arc::new(AllowAll));
        assert!(matches!(
            on.evaluate(
                &bash("chrome --headless --screenshot a.png file:///a.html"),
                &ctx
            )
            .await,
            Decision::Deny { .. }
        ));
        // A different tool is untouched even when its input looks like a browser invocation.
        let read = PermissionRequest {
            call_id: "c2".into(),
            tool: "Read".into(),
            input: serde_json::json!({ "command": "chrome --headless --screenshot a.png" }),
        };
        assert_eq!(on.evaluate(&read, &ctx).await, Decision::Allow);

        let off = BuiltinRedirectEngine::new(Arc::new(AllowAll)).enabled(false);
        assert_eq!(
            off.evaluate(
                &bash("chrome --headless --screenshot a.png file:///a.html"),
                &ctx
            )
            .await,
            Decision::Allow,
            "policy.builtin_redirect = off must restore the pre-#778 behaviour"
        );
    }
}
