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
//! ## The deny set (three rules, each advisory in intent but enforced at the seam)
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
//! 3. **Long in-turn sleep** (#868) — a `sleep` of [`LONG_SLEEP_SECONDS`] or more, bare or inside
//!    a loop that checks a job/CI status. One session held a turn open for 392 minutes on
//!    `sleep 590; <check both pipelines>`. A short pause before reading the session's own build
//!    log (`sleep 5; cat out.log`) is under the bar and untouched.
//!
//! ## The escape marker
//!
//! `# jack:allow-shell` anywhere in the command runs it anyway, for a genuine need. This is the
//! same marker the hook accepted, and it is deliberately greppable in the transcript: an operator
//! reviewing a session can see every command that bypassed the floor.
//!
//! **The marker does not escape the POLL loop** (#915). The loop re-reads and re-decides on its
//! own, so it holds the turn open however it is annotated — an operator who tagged one anyway got a
//! 24-minute in-turn wait that the rule had already told them to end.
//!
//! It DOES still escape a bare ONE-SHOT sleep, and that is the deliberate line: a single command
//! that blocks is a shape a caller may want to keep, because something must still be live to
//! interrupt (`Esc`, `^K`) and a backgrounded `sleep 300` is the operator's own reported shape.
//! The poll rule is tried first, so tagging cannot smuggle a loop back in. The browser rule keeps
//! the escape too, where whether the CLI suits the job is a judgement worth recording. So the
//! escape now means "admit this stand-in, and admit a wait I mean to interrupt" — not "admit any
//! wait".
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

/// **#1024** — the one phrase both foreground spellings carry and neither dispatched spelling does.
///
/// [`redirect_tools_for_reason`] recovers the dispatched answer from the refusal text by testing
/// for this, so the seam that only sees a `Deny { reason }` needs no cell: a reason carrying it came
/// from a runner with no dispatcher. Keeping it a constant is what stops the sentence and the
/// recovery from drifting apart.
pub const NO_DISPATCHER_PHRASE: &str = "There is no background dispatcher here";

/// **#1024** — the same rule where the runner has NO background dispatcher, so `WatchOutput` and
/// `Monitor` are not the route out: `WatchOutput`'s `source: command` and `source: job` both need
/// one, and without it the only thing left is a bounded foreground wait.
pub const POLL_REDIRECT_REASON_FOREGROUND: &str =
    "builtin-redirect-guard: sleep-poll loops in a foreground Bash call are blind to unexpected \
     failures and block the turn (#778). There is no background dispatcher here, so replace the \
     loop with ONE bounded until-loop on the real completion signal (exit code / result file) and \
     read the full output when it ends; give the whole command the longest `timeout` that fits, and \
     report back that it takes longer if it does.";

/// The shortest `sleep` that is worth ending the turn for (#868).
///
/// A minute is the issue's own line and the operator's: the reported lanes slept 120-590 s per
/// call. Below it a sleep is a deliberate pacing pause — the work after it is a second away and a
/// watch would only add round-trips — so `sleep 5; cat out.log` and `sleep 30 && cargo test` stay
/// allowed. At or above it the model is waiting on something that runs without it: the operator's
/// own incident slept 590 s, ten minutes per check, and held ONE turn open for 392 minutes.
pub const LONG_SLEEP_SECONDS: u64 = 60;

/// The refusal text for rule 3 — a foreground sleep that holds the turn open (#868).
///
/// `Schedule` leads the route out: a long sleep is a TIME wait, it has no output to watch, which is
/// precisely what the sleep was standing in for. The inline cases are named so the refusal cannot
/// read as "never sleep" — a local check that finishes within the pause is still fine.
pub const BARE_SLEEP_REDIRECT_REASON: &str =
    "builtin-redirect-guard: a foreground sleep of a minute or more holds the whole turn open \
     (#868). One session sat 392 minutes in `sleep 590` checks it could not act on. End the turn \
     and be woken instead: `Schedule` for a time-based look, `WatchOutput` for output whose \
     progress matters (state the goal in words and let the judge read it), `Monitor` for a \
     condition that prints nothing useful, or `Bash` with `run_in_background` when the wait IS the \
     job. Keep the inline sleep only when the work after it is a second away and local: \
     `sleep 5 && cat out.log` on the session's own build log, or `sleep 30 && cargo test` — a check \
     that runs here. A `sleep 120 && <check>` will still be running when the turn could have ended.";

/// **#1024** — the same rule where the runner has no dispatcher. `Schedule`, `WatchOutput` and
/// `Monitor` are all session tools a helper lacks, so the route out is a longer `timeout` on the
/// foreground command and an honest report; the inline cases stay identical, because they were
/// never about backgrounding.
pub const BARE_SLEEP_REDIRECT_REASON_FOREGROUND: &str =
    "builtin-redirect-guard: a foreground sleep of a minute or more holds the whole turn open \
     (#868). One session sat 392 minutes in `sleep 590` checks it could not act on. There is no \
     background dispatcher here, so fold the wait into the command's own `timeout`: give the \
     command the longest timeout that fits (up to the maximum), and report back that it takes \
     longer if it does. Keep the inline sleep only when the work after it is a second away and \
     local: `sleep 5 && cat out.log` on the session's own build log, or `sleep 30 && cargo test` — \
     a check that runs here.";

/// The tools a refusal wants advertised on the next step: the redirect targets.
///
/// A `Deny` normally leaves the model to work out the alternative. These rules exist because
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
/// The redirect targets for rule 3 (#868): the ways to end the turn with a wake armed. `Schedule`
/// leads, because a long sleep is a TIME wait — it has no output to watch, which is precisely what
/// the sleep was standing in for. `WatchOutput` and `Monitor` are kept for the loop forms.
pub const BARE_SLEEP_REDIRECT_TOOLS: &[&str] = &["Schedule", "WatchOutput", "Monitor"];

/// **#1024** — the poll rule's targets where the runner has no dispatcher: `Monitor` only.
///
/// A helper does get a live `Monitor` sink (the child factory hands it the session's), but its
/// `WatchOutput` is the UNWIRED registration — no registry, no judge — and it has no `Schedule` at
/// all, since that is a session tool. Naming the three would advertise two the helper cannot use.
pub const POLL_REDIRECT_TOOLS_FOREGROUND: &[&str] = &["Monitor"];
/// **#1024** — the sleep rule's targets where the runner has no dispatcher, for the same reason:
/// of the three, only `Monitor` is reachable from a helper.
pub const BARE_SLEEP_REDIRECT_TOOLS_FOREGROUND: &[&str] = &["Monitor"];

/// Which rule refused a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectRule {
    /// A headless browser CLI used for a screenshot / PDF / DOM dump.
    Browser,
    /// A foreground `for`/`while`/`until` loop that sleeps and then reads.
    SleepPoll,
    /// A foreground `sleep` long enough to end the turn for, or a loop pacing one (#868).
    BareSleepWait,
}

impl RedirectRule {
    /// The refusal sentence for this rule.
    ///
    /// #1024: the sleep rules are told by the RUNNER whether it has a dispatcher, because the
    /// sentence they used to ship sent a helper to tools a helper does not have. The browser rule
    /// is unaffected — it names no background tool.
    ///
    /// A parameter, not a process-wide cell: the cell was only ever set inside the block that
    /// builds a tool set, so at the CALL every lead read it as "no dispatcher" and lost the routes
    /// out of its own guidance.
    #[must_use]
    pub fn reason(self, dispatched: bool) -> &'static str {
        match self {
            Self::Browser => BROWSER_REDIRECT_REASON,
            Self::SleepPoll if !dispatched => POLL_REDIRECT_REASON_FOREGROUND,
            Self::SleepPoll => POLL_REDIRECT_REASON,
            Self::BareSleepWait if !dispatched => BARE_SLEEP_REDIRECT_REASON_FOREGROUND,
            Self::BareSleepWait => BARE_SLEEP_REDIRECT_REASON,
        }
    }

    /// The tools this rule wants advertised, so a refusal is not a dead end.
    ///
    /// #1024: same `dispatched` answer as [`Self::reason`], so the sentence and the advertised tool
    /// cannot say different things — a helper is pointed at `Monitor` and nothing it lacks.
    #[must_use]
    pub fn redirect_tools(self, dispatched: bool) -> &'static [&'static str] {
        match self {
            Self::Browser => BROWSER_REDIRECT_TOOLS,
            Self::SleepPoll => {
                if dispatched {
                    POLL_REDIRECT_TOOLS
                } else {
                    POLL_REDIRECT_TOOLS_FOREGROUND
                }
            }
            Self::BareSleepWait => {
                if dispatched {
                    BARE_SLEEP_REDIRECT_TOOLS
                } else {
                    BARE_SLEEP_REDIRECT_TOOLS_FOREGROUND
                }
            }
        }
    }

    /// Whether [`ALLOW_SHELL_MARKER`] still escapes this rule (#915).
    ///
    /// The POLL rule does not: it is the #915 case — a `while pgrep ...; sleep 15; done` loop held a
    /// lane 24 minutes in-turn, and the marker only ever said "trust me", it did not shorten the
    /// loop. A loop keeps re-reading and re-deciding on its own, so end the turn.
    ///
    /// The bare ONE-SHOT sleep does keep the escape, because it is a different shape: a single
    /// command that blocks, which a caller may legitimately WANT to block. The tui_pty gates hold a
    /// live `sleep 300` precisely so the stop chord has something to interrupt, and a backgrounded
    /// `sleep 300` is the operator's own reported shape — without the escape, "start it, I want to
    /// interrupt it" is unexpressible. A comment cannot shorten a sleep either, but here it is not
    /// claiming to: it is recording that the wait is intended.
    ///
    /// Safe against the loop case because `judge` tries the poll rule FIRST, so a tagged loop is
    /// still `SleepPoll` and still refused — the escape cannot smuggle a loop back in.
    ///
    /// The browser rule keeps the escape too, because whether the CLI suits the job is a judgement
    /// the operator records.
    #[must_use]
    pub fn survives_the_marker(self) -> bool {
        match self {
            Self::Browser | Self::BareSleepWait => true,
            Self::SleepPoll => false,
        }
    }
}

/// Judge a `Bash` command against the #778 deny set.
///
/// Returns the rule that refuses it, or `None` when the command is allowed — either because it is
/// not a stand-in, or because it carries [`ALLOW_SHELL_MARKER`] and the rule it hit is one the
/// marker still covers. Pure: no I/O, no environment, so a caller (and a test) can reason about the
/// verdict from the string alone.
#[must_use]
pub fn refused_rule(command: &str) -> Option<RedirectRule> {
    // #915: the marker is a pasted comment, and a pasted comment cannot shorten a wait. It keeps
    // its escape over the STAND-IN rules — an operator may genuinely want to drive the browser
    // themself — but the #868 floor is about the turn being held open, which no comment changes.
    // A lane sat 24 minutes in `while pgrep ...; sleep 15; done  # jack:allow-shell` on the tag.
    if command.contains(ALLOW_SHELL_MARKER) {
        if let Some(rule) = judge_command(command) {
            // The escape holds only for a rule that still allows it; a wait rule keeps refusing.
            if rule.survives_the_marker() {
                return None;
            }
            return Some(rule);
        }
    }
    judge_command(command)
}

/// The rule-set judgement, with no marker involved.
fn judge_command(command: &str) -> Option<RedirectRule> {
    // #868 review: judge the command, not the words inside its arguments — a commit message or an
    // `echo` that merely names a sleep must not count. The marker check above stays on the RAW
    // text, because the marker is a shell comment a user may paste inside a quoted string.
    if let Some(rule) = judge(command) {
        return Some(rule);
    }
    // ...but where the quote IS the command (`bash -c '…'`, `ssh host '…'`), blanking it hid the
    // only copy of the sleep. The stripped form found nothing, so judge those payloads too. The
    // nested quotes are stripped as well, in case the payload has its own.
    quoted_payloads(command)
        .iter()
        .find_map(|payload| judge(payload))
}

/// The deny set, over one already-stripped text.
///
/// Split out so the raw command and each quoted payload are judged by the SAME matchers in the same
/// order — two copies would drift, and the rule that wins for `sleep 600` would stop being the rule
/// that wins for `bash -c 'sleep 600'`.
fn judge(command: &str) -> Option<RedirectRule> {
    // #479: one view for both rules — quotes AND heredoc bodies blanked. It used to be a
    // quote-only strip, so a poll loop written INTO a heredoc (`cat > f <<'EOF' … while … sleep 45
    // … EOF`) read as a live wait and wait-convert armed a watcher on a command that exits at once.
    // `code_only` keeps a body handed to an executor (`bash <<'EOF'`), so those still refuse.
    let stripped = code_only(command);
    if is_headless_browser(&stripped) {
        return Some(RedirectRule::Browser);
    }
    if is_sleep_poll_loop(&stripped) {
        return Some(RedirectRule::SleepPoll);
    }
    // After the poll rule, so a reader loop keeps the more specific text, and only on what is
    // left: a long sleep, or a loop pacing a status check with no reader to watch.
    if is_bare_sleep_wait(command) {
        return Some(RedirectRule::BareSleepWait);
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

/// The quoted spans that ARE commands, so they are judged rather than blanked (#868 review).
///
/// Blanking every quoted span closes the false positives (a commit message, an `echo`) but opened a
/// false negative the review caught: where the quote is the payload, the quote is the command.
/// `bash -c 'sleep 600'`, `sh -c "sleep 900"` and `ssh example-host 'sleep 590'` all became
/// ALLOWED, and each holds the turn exactly as hard as a bare `sleep 600`. So the two shapes that
/// *hand text to another process to run* — a shell's `-c`, and an `ssh` host's command operand —
/// contribute their payload back to the matchers. `git commit -m` and `echo` are absent here on
/// purpose: their argument is a message, not a command.
///
/// The anchors are found in an outside-quote view of `raw` and sliced back out of `raw`, which is
/// what separates the two readings of `-c`: the hand-off in `bash -c 'sleep 600'` is OUTSIDE the
/// quotes, while the mention inside `git commit -m 'use bash -c "sleep 600" later'` is blanked and
/// correctly ignored. The view carries the raw byte offset of every one of its characters rather
/// than assuming the two line up, so a non-ASCII command cannot slice mid-character.
fn quoted_payloads(raw: &str) -> Vec<String> {
    let mut outside = String::with_capacity(raw.len());
    let mut origin = Vec::with_capacity(raw.len());
    let mut quote: Option<char> = None;
    for (at, c) in raw.char_indices() {
        match quote {
            Some(open) => {
                if c == open {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            None => {
                outside.push(c);
                origin.push(at);
            }
        }
    }
    // The raw offset of a position in `outside`; one past the end is the end of `raw`.
    let raw_at = |i: usize| origin.get(i).copied().unwrap_or(raw.len());

    let mut out = Vec::new();
    let mut collect = |anchor_end: usize| {
        if let Some(payload) = quoted_after(&raw[raw_at(anchor_end)..]) {
            out.push(payload);
        }
    };
    // A shell told to run this text: `-c` and its combined twin `-lc`. Both must be a word of their
    // own, or the `-c` inside a longer word would fire, and both must follow a SHELL name — `-c` is
    // not only a shell flag. `grep -c 'sleep 600' notes.txt` has a quoted operand that names a sleep
    // without running one, so an unanchored `-c` re-introduced exactly the false positive the strip
    // above exists to prevent. Anchored the same way `ssh` is anchored below.
    for token in ["-lc", "-c"] {
        let mut from = 0;
        while let Some(found) = outside[from..].find(token) {
            let at = from + found;
            let end = at + token.len();
            from = end;
            let before_ok = outside[..at]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || c == '$');
            let after_ok = outside[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
            if before_ok && after_ok && shell_precedes(&outside, at) {
                collect(end);
            }
        }
    }
    // `ssh <host> '<command>'`. The command is the first quoted span after the host operand, so
    // ssh's own flags are stepped over first — and the value of the ones that take one, or the
    // host would be read as a flag's argument.
    let mut from = 0;
    while let Some(found) = outside[from..].find("ssh") {
        // `found` is RELATIVE to `outside[from..]`, so the cursor has to be rebuilt from `at`.
        // Stepping from `found` alone moves backwards as soon as a second `ssh` sits behind the
        // first (`from` becomes `at - from + 3`), which oscillates between two offsets forever and
        // pushes a payload on every pass — the #905 spin and its 5 GB.
        let at = from + found;
        from = at + "ssh".len();
        if !names_program(&outside, "ssh") {
            continue;
        }
        let mut rest = &outside[from..];
        loop {
            let trimmed = rest.trim_start();
            rest = trimmed;
            if !rest.starts_with('-') {
                break;
            }
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let flag = &rest[..end];
            rest = &rest[end..];
            if matches!(flag, "-o" | "-p" | "-l" | "-i" | "-F" | "-c" | "-J" | "-m") {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                rest = &rest[end..];
            }
        }
        // The host operand, then whatever follows it.
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        collect(outside.len() - rest.len() + end);
    }
    out
}

/// The text of the quoted span that starts `text` after any whitespace, or `None` when the next
/// character is not a quote or the span is never closed.
fn quoted_after(text: &str) -> Option<String> {
    let rest = text.trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let body = &rest[1..];
    let end = body.find(quote)?;
    Some(body[..end].to_string())
}

/// Shells whose `-c` runs the text that follows (#868 review).
const SHELL_BINARIES: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

/// True when the word immediately before `at` is a shell name — so `-c` here is a shell's.
///
/// `-c` alone is a flag of half the toolbox: `grep -c`, `wc -c`, `ls -c`, `git -c`. Only a shell's
/// `-c` hands its operand text to be RUN, which is the whole reason the payload is judged at all.
/// Walk back over the whitespace to the preceding word and compare it by basename, so `/bin/bash`
/// and a shell reached through a path still count.
fn shell_precedes(text: &str, at: usize) -> bool {
    let before = text[..at].trim_end();
    let start = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let word = &before[start..];
    let name = word.rsplit('/').next().unwrap_or(word);
    SHELL_BINARIES.contains(&name)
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
///
/// #868 review: the fleet's own watchers are readers too. The reported shape's own binary was the
/// gap — `while true; do glab api …/jobs; sleep 120; done` reads a job list every round, and with
/// `glab` absent the loop matched neither rule and ran. `sage`, `kubectl` and `docker` are the same
/// shape for the same reason.
const POLL_READERS: &[&str] = &[
    "grep", "tail", "pgrep", "curl", "cat", "wc", "ls", "glab", "sage", "kubectl", "docker",
];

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

/// True when `command` is a **bare** long sleep (#868).
///
/// This is the shape the #778 floor missed, and the one both reported lanes actually used: `sleep
/// 590; glab api …/pipelines/1/jobs` in one call, or `sleep 590` as a call of its own. It has no
/// `for`/`while`/`until` keyword, so [`is_sleep_poll_loop`] never looked at it, and the turn stayed
/// open for the whole nap. A reader is NOT required: a lone `sleep 590` with the check in the next
/// call blocks exactly as hard, and it is the commoner of the two.
///
/// Durations are compared numerically, so `sleep 120` counts and `sleep 30` does not. A fractional
/// operand (`sleep 0.5`) has no leading digit run long enough to matter and is left alone.
fn is_bare_sleep_wait(command: &str) -> bool {
    // A loop the OTHER rule already refuses is that rule's business, and refusing it twice would
    // pick an arbitrary winner. #868 review: the bail used to be "any loop keyword", which let a
    // reader-less loop through BOTH rules — `while true; do sleep 120; done` has a keyword but no
    // reader `is_sleep_poll_loop` accepts, so it was allowed while an identical `sleep 120` on its
    // own was refused. Bailed on the RULE instead, that loop falls here and is refused on the
    // sleep, which is the property that holds the turn open.
    if is_sleep_poll_loop(&code_only(command)) {
        return false;
    }
    // The two reviewed matchers, merged: the LONGEST nap in the command (unit suffixes parsed, and
    // measured on `code_only`, so a `grep` for the word or a sleep inside a WRITTEN heredoc body is
    // not a nap) plus the status-loop arm. `longest_sleep_seconds` subsumes a per-operand scan —
    // "longest >= floor" holds exactly when some operand does — and it is the one arm that is
    // heredoc-aware, so it is the single place the length is read. It takes the RAW text because
    // `code_only` needs the `<<'EOF'` delimiter the quote blanking would have eaten.
    holds_the_turn(command)
}

/// **#90**: how long `command` naps when the floor did **not** refuse it — the wait shape the floor
/// lets through.
///
/// The floor's bar is a single call of 60 s or more, and the block that motivated this sits below
/// it: the lanes polled a CI queue with `sleep 45; gh pr view …`. One of those is a pause, so
/// refusing it outright would churn every caller that pauses; the *second* in a row is a loop, and
/// that is the caller's business to convert. So this reports the nap rather than a verdict and the
/// caller applies the repeat threshold.
///
/// `None` when the floor already refused the command (its own rules own it), and `None` when there
/// is no timed nap at all. Measured on [`code_only`] by [`longest_sleep_seconds`], so a `grep` for
/// the word is not a nap.
///
/// Served even when [`ALLOW_SHELL_MARKER`] is present (#90). The tag escaped this arm once, on the
/// reading that a marked call was the caller's business — but the marker's promise is *"do not
/// refuse this"*, and a wait that is not refused is exactly the wait the repeat threshold needs to
/// see. Letting the tag blank the answer let a model hold the turn for hours by marking every nap,
/// which is the one thing the caller must not be able to opt out of.
pub fn unrefused_nap(command: &str) -> Option<u64> {
    if refused_rule(command).is_some() {
        return None;
    }
    let naps = longest_sleep_seconds(command);
    (naps > 0).then_some(naps)
}

/// The tools a refusal wants advertised, keyed by the refusal text this module itself emitted.
///
/// The dispatch seam sees a `Deny { reason }` and nothing else, so un-deferring the redirect target
/// has to recover the rule from the reason. This recovers the RULE and then asks
/// [`RedirectRule::redirect_tools`], so the choice of target is made in one place only — a second
/// copy of the choice here is a second truth that could drift from it.
///
/// It matches a phrase each rule owns, not the whole reason: #1024 gave the two sleep rules a
/// second, foreground spelling of the same sentence, and a whole-text compare would silently stop
/// advertising a tool for the new one.
///
/// The dispatched/foreground answer is recovered from the text too, so this seam needs no cell: the
/// foreground spelling is the only one that says
/// [`NO_DISPATCHER_PHRASE`](self::NO_DISPATCHER_PHRASE), and the two are mutually exclusive.
#[must_use]
pub fn redirect_tools_for_reason(reason: &str) -> Option<&'static [&'static str]> {
    if !reason.starts_with(BUILTIN_REDIRECT_DENIAL_PREFIX) {
        return None;
    }
    if reason.contains(BROWSER_REDIRECT_REASON) {
        return Some(BROWSER_REDIRECT_TOOLS);
    }
    let rule = if reason.contains("sleep-poll loops in a foreground Bash call") {
        RedirectRule::SleepPoll
    } else if reason.contains("a foreground sleep of a minute or more") {
        RedirectRule::BareSleepWait
    } else {
        return None;
    };
    Some(rule.redirect_tools(!reason.contains(NO_DISPATCHER_PHRASE)))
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
    /// **#1024** — whether the runner this guard is INSTALLED ON has a background dispatcher.
    ///
    /// A value on the engine, stated by whoever builds the runner, and not a process-wide cell: the
    /// cell was only ever set inside the block that builds a tool set, so at the CALL — which is the
    /// only moment this guard is asked — every lead read it as "no dispatcher" and was refused with
    /// the foreground advice. A helper has none, so `false` is the safe default for a guard built
    /// with no dispatcher in sight.
    dispatched: bool,
}

impl BuiltinRedirectEngine {
    /// Constrain `inner` so a shell stand-in for a built-in tool is refused.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self {
            inner,
            enabled: true,
            dispatched: false,
        }
    }

    /// State whether the runner this guard is installed on can start a background job (#1024).
    ///
    /// `true` for a session (it wires a dispatcher), left `false` for a spawned helper (it does
    /// not). The value decides the sleep rules' sentence and the tools a refusal advertises.
    #[must_use]
    pub fn dispatched(mut self, dispatched: bool) -> Self {
        self.dispatched = dispatched;
        self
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
                    // #868: a `run_in_background` call does not hold the turn, so the bare-sleep
                    // rule — whose whole reason is "this blocks the turn" — does not apply to it.
                    // Without this the refusal would tell the model to use the very thing it just
                    // did. The loop and browser rules are unaffected: they are wrong on either
                    // path (a blind poll, and a browser the tools drive better).
                    let backgrounded = request
                        .input
                        .get("run_in_background")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !(backgrounded && rule == RedirectRule::BareSleepWait) {
                        // #915: the marker no longer escapes the POLL rule, so telling the model
                        // to "add the marker" there would be advice that changes nothing for it —
                        // and that rule already names the route out in its own text. The rules the
                        // marker DOES escape (browser, bare one-shot sleep) get the hint.
                        let hint = if rule.survives_the_marker() {
                            format!("  (Genuine need? add the marker `{ALLOW_SHELL_MARKER}`.)")
                        } else {
                            format!(
                                "  (The marker `{ALLOW_SHELL_MARKER}` does not shorten a wait — \
                                 end the turn with a watcher instead.)"
                            )
                        };
                        return Decision::Deny {
                            reason: format!("{}{hint}", rule.reason(self.dispatched)),
                        };
                    }
                }
            }
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

/// Program names that read a job's or CI's status without needing a `grep`/`curl` the poll
/// rule already knows (#868).
const STATUS_READERS: &[&str] = &["gh", "glab", "jack", "kubectl", "docker", "systemctl"];

/// True when the command waits on something that runs without it and holds the turn meanwhile
/// (#868): a `sleep` of at least [`LONG_SLEEP_SECONDS`], or a loop pacing a status check.
///
/// The bar is LENGTH, not shape. `sleep 5; cat out.log` reads a file the session just wrote, a
/// second's pause no watch can beat, so it stays inline. `sleep 590` on a pipeline queued behind
/// other work is hours the turn spends unable to do anything else.
fn holds_the_turn(command: &str) -> bool {
    let naps = longest_sleep_seconds(command);
    if naps >= LONG_SLEEP_SECONDS {
        return true;
    }
    // A loop pacing a status command is the operator's exact shape even when the check uses a
    // program the poll rule's reader set does not name: `sleep 590; gh run view`, not `grep`.
    let loops =
        LOOP_KEYWORDS.iter().any(|kw| names_program(command, kw)) && names_program(command, "do");
    loops && naps > 0 && STATUS_READERS.iter().any(|r| names_program(command, r))
}

/// The LONGEST `sleep <n><unit>` in `command`, in seconds (0 when there is none).
///
/// Measured on [`code_only`], so `grep -n 'sleep 300' x.rs` — a search FOR the word, which runs no
/// nap at all — is not mistaken for a ten-minute wait. Word-boundary matched like
/// [`sleeps_for_a_time`], and the longest rather than the first: a loop body may carry an
/// incidental `sleep 1` and still be waiting on the `sleep 590` beside it.
///
/// A bare number is seconds. The `s`/`m`/`h` suffixes are accepted because `sleep 2m` is the same
/// two minutes as `sleep 120` and reading only the digits would measure it as two seconds.
fn longest_sleep_seconds(command: &str) -> u64 {
    let code = code_only(command);
    let mut longest = 0;
    let mut from = 0;
    while let Some(found) = code[from..].find("sleep") {
        let at = from + found;
        let before_ok = code[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let rest: Vec<char> = code[at + "sleep".len()..].trim_start().chars().collect();
        // The number is the leading digits plus a `.`-led fraction: `sleep 2.5m` is 150 s, and
        // reading only the `2` would measure it as two seconds and let it through.
        let whole = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        let mut end = whole;
        if whole > 0 && rest.get(end) == Some(&'.') {
            let frac = rest[end + 1..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            // A trailing `.` with no digit after it (`sleep 5.`) is not a fraction.
            if frac > 0 {
                end += 1 + frac;
            }
        }
        if before_ok && whole > 0 {
            let scale = match rest.get(end) {
                Some('s') => 1.0,
                Some('m') => 60.0,
                Some('h') => 3600.0,
                _ => 1.0,
            };
            let number: String = rest[..end].iter().collect();
            // Truncated, not rounded, so a sub-second `sleep 0.5` still measures as zero.
            if let Ok(n) = number.parse::<f64>() {
                longest = longest.max((n * scale) as u64);
            }
        }
        from = at + "sleep".len();
    }
    longest
}

/// The commands that RUN a heredoc handed to them, so a `sleep` in the body is still a wait.
///
/// `source` is the same as `.`; `ssh` runs the body on the far host, which still holds this turn.
const HEREDOC_EXECUTORS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh", "source", "ssh"];

/// Words that prefix a command without being it (`sudo bash`, `env FOO=1 bash`).
const HEREDOC_PREFIXES: &[&str] = &["sudo", "env", "command", "exec", "then", "do", "{"];

/// Whether `line` feeds the heredoc it opens to an executor.
///
/// `bash <<'EOF'`, `bash -s <<EOF`, `cat <<'EOF' | bash` and `sudo bash <<'EOF'` all RUN the body,
/// so its `sleep 590` naps this turn and must be measured. `cat > run.sh <<'EOF'` only writes it,
/// which is why the plain write is allowed.
///
/// Each `|`/`&&`/`;` segment is judged on its COMMAND word: the first word that is neither a
/// prefix nor a flag, with any directory stripped. So `sudo bash` and a `| bash` tail are both
/// executors, while `| grep sleep` and a bare `cat >` are not.
fn feeds_an_executor(line: &str) -> bool {
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    let mut word = String::new();
    for c in line.chars() {
        if matches!(c, '|' | '&' | ';') || c.is_whitespace() {
            if !word.is_empty() {
                segments
                    .last_mut()
                    .expect("a segment is always open")
                    .push(std::mem::take(&mut word));
            }
            if !c.is_whitespace() {
                segments.push(Vec::new());
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        segments
            .last_mut()
            .expect("a segment is always open")
            .push(word);
    }
    for words in &segments {
        for candidate in words {
            // A bare `-s`/`-e` is a flag, not the command; only a non-flag word decides.
            if candidate.starts_with('-') {
                continue;
            }
            let base = candidate.rsplit('/').next().unwrap_or(candidate);
            // A redirection (`>`, `>>`, `<<`) is not the command either.
            if base.is_empty() || base.starts_with('<') || base.starts_with('>') {
                continue;
            }
            if HEREDOC_PREFIXES.contains(&base) {
                continue;
            }
            if base == "." || HEREDOC_EXECUTORS.contains(&base) {
                return true;
            }
            break;
        }
    }
    false
}

/// `command` with quoted spans and heredoc BODIES blanked to spaces, so text that only describes a
/// sleep is left out of the measurement (#868).
///
/// `grep -n 'sleep 300' x.rs`, `echo "sleep 590"`, `git commit -m "sleep 590"` and a
/// `cat > run.sh <<'EOF'` whose body says `sleep 590` all run no nap; without this their digits
/// read as one and a Deny holds the turn for a `grep`. The same reason
/// [`heredoc_delimiter`](crate::no_local_build) skips a body: it is DATA, not commands.
fn code_only(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut delimiter: Option<String> = None;
    // #479: the quote state runs ACROSS lines, as it did in the quote-only view this now replaces.
    // `git commit -m "line one
    // sleep 590
    // line three"` is one quoted span, and a per-line reset would read the middle line as code.
    let mut quote: Option<char> = None;
    let mut first = true;
    for line in command.split('\n') {
        if !first {
            out.push('\n');
        }
        first = false;
        if let Some(open) = &delimiter {
            // The terminator (bare, or after the tabs `<<-` strips) is the last body line.
            if line.trim_start_matches('\t') == open {
                delimiter = None;
            }
            out.extend(line.chars().map(|_| ' '));
            continue;
        }
        let (code, opened, carried) = blank_quotes(line, quote);
        quote = carried;
        // A heredoc WRITTEN to a file is data; one handed to a shell is RUN, so its digits still
        // count. `feeds_an_executor` reads the opener, and the body stays code when it does.
        let executed = feeds_an_executor(&code);
        out.push_str(&code);
        if let Some(name) = opened {
            if !executed {
                delimiter = Some(name);
            }
        }
    }
    out
}

/// One line with quoted spans blanked, plus the heredoc delimiter it opens (`<<'EOF'`) if any, plus
/// the quote that is still OPEN at the end of the line (carried into the next one by `code_only`).
fn blank_quotes(line: &str, mut quote: Option<char>) -> (String, Option<String>, Option<char>) {
    let mut out = String::with_capacity(line.len());
    let mut delimiter: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(open) = quote {
            out.push(' ');
            // Inside a double quote a backslash escapes the next character.
            if c == '\\' && open == '"' {
                if chars.next().is_some() {
                    out.push(' ');
                }
            } else if c == open {
                quote = None;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            out.push(' ');
        } else if c == '<' && chars.peek() == Some(&'<') {
            chars.next();
            out.push_str("  ");
            while chars.peek() == Some(&' ') {
                chars.next();
                out.push(' ');
            }
            // `<<-EOF` strips leading tabs from the terminator; the dash is not part of the name.
            if chars.peek() == Some(&'-') {
                chars.next();
                out.push('-');
            }
            // The delimiter is usually written quoted (`<<'EOF'`) so the body stays unexpanded.
            // The quotes are not part of the name, so they are consumed and left out of it.
            let closing = match chars.peek() {
                Some(&q) if q == '\'' || q == '"' => {
                    chars.next();
                    out.push(' ');
                    Some(q)
                }
                _ => None,
            };
            let mut word = String::new();
            while let Some(&next) = chars.peek() {
                // A quoted name ends at its closing quote, which is consumed but not kept.
                if closing == Some(next) {
                    chars.next();
                    out.push(' ');
                    break;
                }
                if closing.is_none()
                    && (next.is_whitespace() || matches!(next, '<' | '>' | ';' | '|' | '&'))
                {
                    break;
                }
                word.push(next);
                chars.next();
                out.push(next);
            }
            // `<<<` is a here-string with no body, and it leaves no word.
            if !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || c == '_') {
                delimiter = Some(word.to_string());
            }
        } else {
            out.push(c);
        }
    }
    (out, delimiter, quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **#90**: the sub-floor nap the floor deliberately lets through is REPORTED, not refused.
    ///
    /// The threshold lives at the caller because one nap is a pause. What matters here is that the
    /// length is measured at all, that the marker still wins, and that a refused command is not
    /// double-counted by the conversion that already owns it.
    #[test]
    fn an_unrefused_nap_is_reported_and_a_refused_one_is_not() {
        assert_eq!(
            unrefused_nap("sleep 45; gh pr view 9 --json state"),
            Some(45)
        );
        assert_eq!(unrefused_nap("sleep 45 && gh pr view 9"), Some(45));
        // The floor's own bar: 60 and up is refused, so the conversion seam owns it.
        assert_eq!(
            refused_rule("sleep 60; ls"),
            Some(RedirectRule::BareSleepWait)
        );
        assert_eq!(unrefused_nap("sleep 60; ls"), None);
        // No nap at all, and a nap named only in a message.
        assert_eq!(unrefused_nap("cargo test -p jack-core"), None);
        assert_eq!(
            unrefused_nap("git commit -m 'avoid sleep 300 in loops'"),
            None
        );
        // #90: the marker no longer outranks the count. It promises "do not refuse", and this
        // function only ever answers about commands that were NOT refused — so a tagged nap is
        // reported like an untagged one, which is what closes the opt-out.
        // #90: the marker no longer outranks the count. It promises "do not refuse", and this
        // function only ever answers about commands that were NOT refused — so a tagged nap is
        // reported like an untagged one, which is what closes the opt-out. Both lengths, because
        // the tag survives the one-shot rule too (`survives_the_marker`), so even a tagged 600 s
        // nap is admitted and must still be reported rather than blanked.
        assert_eq!(unrefused_nap("sleep 45; ls # jack:allow-shell"), Some(45));
        assert_eq!(unrefused_nap("sleep 600; ls # jack:allow-shell"), Some(600));
        // The one wait the tag does NOT survive is the loop, and that is refused, so the floor's
        // own rules own it and nothing is double-counted here.
        assert_eq!(
            unrefused_nap("while true; do sleep 120; cat x; done # jack:allow-shell"),
            None
        );
    }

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

    /// #868: the operator's own incident shape — a `sleep 590` between pipeline checks, which
    /// held one turn open for 392 minutes — is refused as a wait, not silently run.
    #[test]
    fn a_long_sleep_or_a_ci_status_loop_is_refused_as_a_wait() {
        for cmd in [
            "sleep 590",
            "sleep 590; bash /tmp/jack-fleet/glapi '/projects/13/pipelines?per_page=5'",
            "for i in $(seq 1 6); do sleep 120; gh run view 123; done",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::BareSleepWait),
                "must refuse: {cmd}"
            );
        }
        // A status loop whose reader IS in the poll set keeps the more specific poll text; the
        // sleep rule takes the reader-less ones, which is the ordering both merged sides agree on.
        assert_eq!(
            refused_rule("while true; do sleep 300; glab ci status; done"),
            Some(RedirectRule::SleepPoll),
            "`glab` is a poll reader"
        );
    }

    /// The bar is the LENGTH. A pause before reading the session's own log is a second, and a
    /// watch would only add round-trips, so it stays inline.
    #[test]
    fn a_short_sleep_before_reading_the_sessions_own_log_is_allowed() {
        for cmd in [
            "sleep 5",
            "sleep 5; cat out.log",
            "sleep 30 && tail -20 build.log",
        ] {
            assert_eq!(refused_rule(cmd), None, "must allow: {cmd}");
        }
    }

    /// Quoted DATA that merely says `sleep` runs no nap, so it must not be refused: a `grep`
    /// waiting ten minutes on a word it only searches for was the false positive this closes.
    #[test]
    fn a_sleep_only_named_in_quoted_data_is_allowed() {
        for cmd in [
            "grep -n 'sleep 300' crates/jack-perm/src/builtin_redirect.rs",
            "echo \"sleep 590\"",
            "printf 'sleep 590\\n' > s.sh",
            "sed -i 's/sleep 590/sleep 5/' run.sh",
            "git commit -m \"refuse sleep 590 in the guard\"",
            "echo 'sleep 120 > out.log' >> notes.md",
            "git log --grep='sleep 590'",
        ] {
            assert_eq!(refused_rule(cmd), None, "quoted data must allow: {cmd}");
        }
    }

    /// Same for a heredoc BODY: the script is being WRITTEN, not run, so its `sleep 590` naps
    /// nothing this turn. The same reason the local-build floor skips a body (#481).
    #[test]
    fn a_sleep_inside_a_heredoc_body_is_allowed() {
        for cmd in [
            "cat > run.sh <<'EOF'\nsleep 590\nEOF",
            "cat > run.sh <<EOF\nsleep 590; echo done\nEOF",
            "cat > run.sh <<-EOF\nsleep 300\n\tEOF\nbash run.sh",
        ] {
            assert_eq!(refused_rule(cmd), None, "heredoc body must allow: {cmd}");
        }
    }

    /// #479: a heredoc that only WRITES a poll script is not a wait — not even a loop written
    /// inside it. The sleep rule was heredoc-aware, but the poll rule still read the raw text, so
    /// the loop in the body was refused and wait-convert armed a watcher on a command that exits
    /// at once. `cat > /tmp/watch-mr269.sh <<'EOF' … while … sleep 45 … done … EOF; chmod +x …`
    #[test]
    fn a_poll_loop_written_into_a_heredoc_is_not_a_wait() {
        let script = "cat > /tmp/watch-mr269.sh <<'EOF'\n\
#!/bin/sh\n\
while true; do\n\
  s=$(glab api projects/7/pipelines/14339 | head -1)\n\
  echo \"poll: $s\"\n\
  case \"$s\" in success|failed) break;; esac\n\
  sleep 45\n\
done\n\
EOF\n\
chmod +x /tmp/watch-mr269.sh && echo written";
        assert_eq!(
            refused_rule(script),
            None,
            "a heredoc that only writes a poll script waits for nothing: {script}"
        );
        // The other write shapes are data too.
        for cmd in [
            "tee /tmp/poll.sh <<'EOF'\nwhile true; do sleep 30; curl -s u; done\nEOF",
            "cat >> /tmp/poll.sh <<EOF\nfor i in $(seq 1 40); do sleep 45; glab api x; done\nEOF",
        ] {
            assert_eq!(
                refused_rule(cmd),
                None,
                "a written heredoc poll loop must allow: {cmd}"
            );
        }
        // ...and one FED to a shell is still run, so its loop is still refused.
        assert_eq!(
            refused_rule("bash <<'EOF'\nwhile true; do sleep 30; curl -s u; done\nEOF"),
            Some(RedirectRule::SleepPoll),
            "an executed heredoc poll loop must still refuse"
        );
    }

    /// A heredoc handed to a SHELL is run, not merely written, so its `sleep` still naps this
    /// turn and must be measured — the other half of #868 (supervisor review).
    #[test]
    fn a_sleep_in_a_heredoc_fed_to_an_executor_is_measured() {
        for cmd in [
            "bash <<'EOF'\nsleep 590\nEOF",
            "bash -s <<'EOF'\nsleep 590\necho done\nEOF",
            "sh <<EOF\nsleep 300\nEOF",
            "cat <<'EOF' | bash\nsleep 590\nEOF",
            "sudo bash <<'EOF'\nsleep 590\nEOF",
            "ssh host <<'EOF'\nsleep 590\nEOF",
            ". <<'EOF'\nsleep 590\nEOF",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::BareSleepWait),
                "an EXECUTED heredoc must refuse: {cmd}"
            );
        }
        // A short nap in an executed body is still under the bar.
        assert_eq!(refused_rule("bash <<'EOF'\nsleep 5\nEOF"), None);
        // A heredoc the command only WRITES is data, executor list or not.
        for cmd in [
            "cat > run.sh <<'EOF'\nsleep 590\nEOF",
            "tee run.sh <<'EOF'\nsleep 590\nEOF",
            "cat >> notes.md <<'EOF'\nsleep 590\nEOF",
        ] {
            assert_eq!(
                refused_rule(cmd),
                None,
                "a WRITTEN heredoc must allow: {cmd}"
            );
        }
    }

    /// The body is skipped only while it lasts: the command AFTER the terminator is code again,
    /// and a long sleep there is still a wait.
    #[test]
    fn code_after_a_heredoc_terminator_is_measured_again() {
        assert_eq!(
            refused_rule("cat > run.sh <<'EOF'\necho hi\nEOF\nsleep 590"),
            Some(RedirectRule::BareSleepWait)
        );
    }

    /// A heredoc is not a quote: `sleep 5` inside a body stays a five-second pause and must not
    /// shield a real `sleep 590` on the line that opens it.
    #[test]
    fn the_opening_line_of_a_heredoc_is_still_code() {
        assert_eq!(
            refused_rule("sleep 590 && cat > run.sh <<'EOF'\necho hi\nEOF"),
            Some(RedirectRule::BareSleepWait)
        );
    }

    /// `sleep 2m` is the same two minutes as `sleep 120` (supervisor review: parse the spellings,
    /// get the number right). Bare digits are seconds and `1m` is under the bar.
    #[test]
    fn sleep_spellings_are_read_as_seconds() {
        for cmd in [
            "sleep 2m",
            "sleep 120s",
            "sleep 1h",
            "sleep 120",
            // A decimal fraction is part of the number: 150 s, not 2.
            "sleep 2.5m",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::BareSleepWait),
                "must refuse: {cmd}"
            );
        }
        // Only sub-minute values stay a pause; `1m` and `90s` are over the line now.
        for cmd in ["sleep 30s", "sleep 5", "sleep 0.5"] {
            assert_eq!(refused_rule(cmd), None, "must allow: {cmd}");
        }
        assert_eq!(refused_rule("sleep 1m"), Some(RedirectRule::BareSleepWait));
        assert_eq!(refused_rule("sleep 90s"), Some(RedirectRule::BareSleepWait));
        assert_eq!(longest_sleep_seconds("sleep 2m"), 120);
        assert_eq!(longest_sleep_seconds("sleep 1h"), 3600);
        assert_eq!(longest_sleep_seconds("sleep 2.5m"), 150);
        assert_eq!(longest_sleep_seconds("sleep 1.5"), 1);
    }

    /// The advice has to fit the shape that was refused: `sleep N && <check>` is not "the next
    /// step is the session's own file", so the text names a local check as the inline case.
    #[test]
    fn the_reason_distinguishes_a_local_check_from_a_wait() {
        assert!(
            BARE_SLEEP_REDIRECT_REASON.contains("`sleep 30 && cargo test`"),
            "must name a local check as the inline case"
        );
        assert!(BARE_SLEEP_REDIRECT_REASON.contains("`sleep 5 && cat out.log`"));
    }

    /// A loop that READS keeps the more specific poll text even when its nap is long, so the two
    /// rules stay ordered rather than the long one swallowing the poll one.
    #[test]
    fn a_long_loop_that_reads_keeps_the_poll_rule() {
        assert_eq!(
            refused_rule("while true; do sleep 600; grep -E 'PASS|FAIL' ci.log; done"),
            Some(RedirectRule::SleepPoll)
        );
    }

    /// #915 (d): the marker does NOT buy back an in-turn sleep-poll loop. This is the whole point
    /// of the split — the loop is judged before the bare-sleep rule, so a tagged loop stays red
    /// even though a tagged one-shot sleep is allowed.
    #[test]
    fn the_marker_does_not_escape_the_poll_loop() {
        assert_eq!(
            refused_rule("while pgrep -f fetch; do sleep 15; done  # jack:allow-shell"),
            Some(RedirectRule::SleepPoll),
            "the exact shape a lane sat 24 minutes in must still be refused"
        );
        assert!(!RedirectRule::SleepPoll.survives_the_marker());
    }

    /// The reason recovers its redirect tools and names the route out rather than only the fault.
    /// An UNMARKED long sleep is refused; the marker escapes this one-shot rule (#915), because a
    /// foreground command the caller intends to interrupt has to be allowed to block.
    #[test]
    fn the_long_sleep_rule_survives_the_marker_and_recovers_its_tools() {
        assert_eq!(
            refused_rule("sleep 590"),
            Some(RedirectRule::BareSleepWait),
            "an unmarked long sleep must not hold the turn"
        );
        assert_eq!(
            refused_rule("echo $$ > pid; sleep 300  # jack:allow-shell"),
            None,
            "the marker keeps a one-shot sleep the caller wants to interrupt — the tui_pty shape"
        );
        assert!(RedirectRule::BareSleepWait.survives_the_marker());
        assert_eq!(
            redirect_tools_for_reason(BARE_SLEEP_REDIRECT_REASON),
            Some(BARE_SLEEP_REDIRECT_TOOLS)
        );
        assert!(!BARE_SLEEP_REDIRECT_TOOLS.is_empty());
        assert!(
            BARE_SLEEP_REDIRECT_REASON.contains("WatchOutput"),
            "must name the goal-shaped tool"
        );
    }

    /// #1024: the same refusal must advertise only what the RUNNER can reach. The answer is the
    /// argument, so both arms are exercised here with no ambient state between them.
    #[test]
    fn the_advertised_tools_follow_the_dispatcher() {
        assert_eq!(
            RedirectRule::BareSleepWait.redirect_tools(true),
            BARE_SLEEP_REDIRECT_TOOLS,
            "a lead keeps the tools that can arm a wake"
        );
        assert_eq!(
            RedirectRule::SleepPoll.redirect_tools(true),
            POLL_REDIRECT_TOOLS
        );
        assert_eq!(
            RedirectRule::BareSleepWait.redirect_tools(false),
            BARE_SLEEP_REDIRECT_TOOLS_FOREGROUND
        );
        assert_eq!(
            RedirectRule::SleepPoll.redirect_tools(false),
            POLL_REDIRECT_TOOLS_FOREGROUND
        );
        for name in BARE_SLEEP_REDIRECT_TOOLS_FOREGROUND {
            assert_eq!(
                *name, "Monitor",
                "a helper can reach only `Monitor`; `{name}` is absent or unwired for it"
            );
        }
        // The foreground spelling is a DIFFERENT string, and the matcher recovers the answer from it:
        // it lands on the helper's list, without anybody telling it which runner refused.
        assert_eq!(
            redirect_tools_for_reason(BARE_SLEEP_REDIRECT_REASON_FOREGROUND),
            Some(BARE_SLEEP_REDIRECT_TOOLS_FOREGROUND)
        );
        assert_eq!(
            redirect_tools_for_reason(POLL_REDIRECT_REASON_FOREGROUND),
            Some(POLL_REDIRECT_TOOLS_FOREGROUND)
        );
    }

    /// `longest_sleep_seconds` takes the LONGEST nap: a loop body carrying an incidental `sleep 1`
    /// beside the real `sleep 590` must not measure as one second.
    #[test]
    fn the_longest_nap_is_the_one_measured() {
        assert_eq!(longest_sleep_seconds("sleep 1; sleep 590"), 590);
        assert_eq!(longest_sleep_seconds("sleep 0.5"), 0);
        assert_eq!(longest_sleep_seconds("no naps here"), 0);
        assert_eq!(longest_sleep_seconds("sleep 60"), LONG_SLEEP_SECONDS);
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

    /// #868: the boundary itself. Below the line a sleep is a pacing pause; at it, it is a wait.
    ///
    /// Pinned on the constant's own value so moving the line is a deliberate act with a test to
    /// update, and pinned at 59/60/61 rather than "some short one / some long one", because an
    /// off-by-one here is one minute of a held turn away from the issue this rule answers.
    #[test]
    fn the_long_sleep_boundary_is_one_minute() {
        assert_eq!(LONG_SLEEP_SECONDS, 60);
        assert_eq!(refused_rule("sleep 59"), None, "59 s is still a pause");
        assert_eq!(
            refused_rule("sleep 60"),
            Some(RedirectRule::BareSleepWait),
            "60 s is the operator's line"
        );
        assert_eq!(refused_rule("sleep 61"), Some(RedirectRule::BareSleepWait));
        // The reported shape, verbatim from the issue: a nap then a manual re-check.
        assert_eq!(
            refused_rule("sleep 590; glab api pipelines/9/jobs"),
            Some(RedirectRule::BareSleepWait)
        );
        // And a fractional one is judged as the seconds it is.
        assert_eq!(refused_rule("sleep 0.5"), None);
    }

    /// #868 review, blocking: a loop with no reader used to be a TOTAL miss.
    ///
    /// The reported shape's own binary — a reader-less `while true; do glab api …/jobs; sleep 120;
    /// done` — has a loop keyword, so the old bail turned it away, and it had no reader from the
    /// `POLL_READERS` set, so the poll rule did not want it either. It was allowed by both. Bailed
    /// on the RULE instead, it now falls to the bare-sleep rule on its own `sleep`.
    #[test]
    fn a_loop_with_no_reader_is_still_refused() {
        // The gap had two halves and both are closed here, so both are pinned.
        //
        // Half one: the fleet's own watchers ARE readers, so these loops are recognised as polls and
        // reach the poll rule now that the verbs are listed. The reported shape's own binary is
        // `glab`, the first case. (Refusing is what matters; which rule wins is the second half.)
        for cmd in [
            "while true; do glab api pipelines/9/jobs; sleep 120; done",
            "while true; do sleep 120; glab api projects/13/merge_requests/1; done",
            "until [ ! -f ready ]; do sleep 90; kubectl get pod j1; done",
            "for i in 1 2 3; do sleep 100; docker ps --filter status=created; done",
            "while true; do sleep 300; sage recall x; done",
            // The pre-existing reader set still works, unchanged.
            "while true; do sleep 120; grep -c x out.log; done",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::SleepPoll),
                "the fleet's own read verbs are readers: {cmd}"
            );
        }
        // Half two: a loop with NO reader at all — `echo` is not one — must still be caught, and by
        // the bare-sleep rule on its own sleep. This is exactly what the old "bail on any loop
        // keyword" let through: it satisfied neither rule and ran.
        for cmd in [
            "while true; do sleep 120; done",
            "until false; do sleep 100; done",
            "for i in 1 2 3; do sleep 300; echo $i; done",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::BareSleepWait),
                "a truly reader-less loop must still be refused: {cmd}"
            );
        }
        // A short reader-less loop stays allowed: with no reader, only the sleep length decides.
        assert_eq!(
            refused_rule("until false; do sleep 5; echo tick; done"),
            None
        );
    }

    /// #868 review: the operand's unit counts, so `2m` is not read as 2 seconds.
    ///
    /// The old parser took only the leading digits: 2 from `2m`, 1 from `1.5m`, and `90s` reached
    /// the floor only by accident of its digits. Each of these is over a minute and must refuse.
    #[test]
    fn a_sleep_unit_suffix_is_parsed_not_truncated() {
        for cmd in [
            "sleep 2m",
            "sleep 1.5m",
            "sleep 90s",
            "sleep 1h",
            "sleep 600; git log --oneline -5",
        ] {
            assert_eq!(
                refused_rule(cmd),
                Some(RedirectRule::BareSleepWait),
                "must refuse: {cmd}"
            );
        }
        // A short unit is still short: 30 s stays a pause, 1 m does not.
        assert_eq!(refused_rule("sleep 30s"), None);
        assert_eq!(refused_rule("sleep 1m"), Some(RedirectRule::BareSleepWait));
    }

    /// #868 review: quoted text must not trigger — a word in a message is not a word in the
    /// command.
    ///
    /// The false positive refused a commit that only *documents* a sleep; the same hole was a false
    /// negative, because `--grep 'for now'` supplied the loop keyword that bailed the bare-sleep
    /// rule for the `sleep 600` in front of it.
    #[test]
    fn quoted_text_does_not_trigger() {
        // False positives: a message mentioning a sleep, and an echo of one.
        assert_eq!(
            refused_rule("git commit -m 'avoid sleep 300 in loops'"),
            None
        );
        assert_eq!(refused_rule("echo 'sleep 600'"), None);
        // False negative: the sleep is real, the `for` is inside a quoted grep pattern.
        assert_eq!(
            refused_rule("sleep 600; git log --grep 'for now'"),
            Some(RedirectRule::BareSleepWait),
            "the quoted `for` must not bail the real sleep"
        );
        // The marker is matched on the raw text, so it IS seen inside a quoted string — but a
        // quoted sleep is not a wait (`echo` runs nothing), so this row stays allowed for the
        // quoting, not for the marker (#915).
        assert_eq!(refused_rule("echo 'sleep 600' # jack:allow-shell"), None);
        // #868 review: `-c` is not only a shell flag. grep/wc/ls `-c` carry an operand that NAMES a
        // sleep without running one, so anchoring `-c` to a shell is what keeps these allowed.
        assert_eq!(refused_rule("grep -c 'sleep 600' notes.txt"), None);
        assert_eq!(refused_rule("wc -c 'sleep 900'"), None);
        assert_eq!(refused_rule("ls -c 'sleep 600'"), None);
    }

    /// #868 review: where the quote IS the command, the quote must still be judged.
    ///
    /// Blanking every span closed the false positives above and opened this false negative: a shell
    /// told to `-c` a sleep, and an `ssh` host given one, both became ALLOWED while a bare
    /// `sleep 600` was denied — and each holds the turn exactly as hard. The payload is re-judged
    /// only when the stripped form finds NOTHING, so these stay caught and `commit -m` stays ignored.
    #[test]
    fn a_quoted_payload_is_judged_as_a_command() {
        for cmd in [
            "bash -c 'sleep 600'",
            "sh -c \"sleep 900\"",
            "ssh example-host 'sleep 590'",
            // The combined flag form, and a payload that is a whole command.
            "bash -lc 'sleep 700'",
            "bash -c 'sleep 600; glab api pipelines/9/jobs'",
            // ssh with its own options in front: the host operand must not be read as a flag value.
            "ssh -o BatchMode=yes example-host 'sleep 590'",
            "ssh -p 2222 example-host 'sleep 600'",
            // A browser render handed to a shell is the same shape.
            "bash -c 'chrome --headless --screenshot a.png file:///a.html'",
            // A shell reached through a path, and the other shells in SHELL_BINARIES: the anchor is
            // by basename, so these are not lost to the new guard.
            "/bin/bash -c 'sleep 600'",
            "/usr/bin/env bash -c 'sleep 600'",
            "zsh -c 'sleep 600'",
            "dash -c 'sleep 600'",
            // Behind a pipe and inside a compound command: the word before `-c` is still the shell.
            "echo go | bash -c 'sleep 600'",
            "cd /tmp && bash -c 'sleep 600'",
        ] {
            assert!(
                refused_rule(cmd).is_some(),
                "a quoted payload must still be refused: {cmd}"
            );
        }
        // The rule that wins matches the payload, so `-c` and the bare form agree.
        assert_eq!(
            refused_rule("bash -c 'sleep 600'"),
            refused_rule("sleep 600")
        );
        // A message-carrying quote stays ignored, which is what the fallback must not undo.
        assert_eq!(
            refused_rule("git commit -m 'avoid sleep 300 in loops'"),
            None
        );
        assert_eq!(
            refused_rule("git commit -m 'use bash -c \"sleep 600\" later'"),
            None
        );
        // A short payload is still short.
        assert_eq!(refused_rule("bash -c 'sleep 5'"), None);
        // The marker is still READ here (raw text) and still escapes the one-shot sleep rule, so a
        // tagged quoted payload is admitted — the escape is a statement about wanting to block, not
        // about the payload being short.
        assert_eq!(refused_rule("bash -c 'sleep 600' # jack:allow-shell"), None);
        // A tagged quoted LOOP is still refused: the poll rule is judged first.
        assert_eq!(
            refused_rule("bash -c 'while pgrep -f x; do sleep 15; done' # jack:allow-shell"),
            Some(RedirectRule::SleepPoll)
        );
    }

    /// #905: `refused_rule` must TERMINATE, on the shapes the issue notes recorded.
    ///
    /// On `0.2.2929` a Bash call a hook had denied, whose command piped stdin into `ssh`, wedged
    /// the whole session: one thread at 100% CPU, no further log line, 5 GB allocated in 40 s, and
    /// Esc could not stop it. The trigger is the command TEXT, not the denial — the hook deny makes
    /// `refused_here` false, so `poll_nudge::observe` still asks `refused_rule`, which is where the
    /// scan runs.
    ///
    /// The spin is [`quoted_payloads`]: its `ssh` walk advances `from` to `found + "ssh".len()`,
    /// but `found` is an offset RELATIVE to `outside[from..]`, so `from` becomes `at - from + 3`
    /// rather than `at + 3`. With more than one `ssh` it walks backwards and oscillates between two
    /// offsets forever, pushing a payload on every pass.
    ///
    /// Guarded by a thread and `recv_timeout`: the spin is a synchronous `while let`, so a
    /// `tokio::time::timeout` on the same runtime could never fire.
    #[test]
    fn the_ssh_payload_walk_terminates_on_the_905_shapes() {
        const DENY_REASON: &str = "hook blocked: do not pipe stdout into a build host that mounts \
             /work";
        let cases = [
            // Verbatim from notes 45838/45849.
            "cat f | ssh host \"cat > /work/x\"",
            "cd /work/project && git archive HEAD 2>/dev/null | \
             ssh -o ConnectTimeout=10 example-host 'cat > /work/x.tar'",
            // The multi-`ssh` form: the second anchor lands close behind the first, which is what
            // makes the backwards step oscillate.
            "ssh a 'cat > /work/x' && ssh b 'cat > /work/y'",
            "ssh -o BatchMode=yes a 'true' | ssh b 'true' | ssh c 'true'",
        ];
        for command in cases {
            let (tx, rx) = std::sync::mpsc::channel();
            let owned = command.to_string();
            std::thread::spawn(move || {
                let _ = tx.send((refused_rule(&owned), refused_rule(DENY_REASON)));
            });
            let verdict = rx.recv_timeout(std::time::Duration::from_secs(10));
            assert!(
                verdict.is_ok(),
                "refused_rule did not return for {command:?} — #905: the quoted `ssh` payload walk \
                 never advances its cursor"
            );
        }
    }

    /// #868: a backgrounded bare sleep is NOT refused by the engine — the call does not hold the
    /// turn, which is the rule's entire premise. The loop and browser rules still apply on that
    /// path, because they are wrong either way.
    #[tokio::test]
    async fn a_backgrounded_bare_sleep_is_not_refused() {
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
        let call = |cmd: &str, bg: bool| PermissionRequest {
            call_id: "c1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": cmd, "run_in_background": bg }),
        };

        let engine = BuiltinRedirectEngine::new(Arc::new(AllowAll));
        // Backgrounded: allowed, because the notify-at-exit path is the route out.
        assert_eq!(
            engine.evaluate(&call("sleep 590", true), &ctx).await,
            Decision::Allow,
            "a backgrounded sleep does not hold the turn"
        );
        // The same command in the foreground is the refusal.
        assert!(matches!(
            engine.evaluate(&call("sleep 590", false), &ctx).await,
            Decision::Deny { .. }
        ));
        // Absent the flag it is foreground, which is the pre-#868 shape.
        let no_flag = PermissionRequest {
            call_id: "c2".into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": "sleep 590" }),
        };
        assert!(matches!(
            engine.evaluate(&no_flag, &ctx).await,
            Decision::Deny { .. }
        ));
        // A backgrounded loop is still refused: a blind poll is wrong even unheld.
        assert!(matches!(
            engine
                .evaluate(
                    &call("for i in 1 2 3; do sleep 30; grep x out.log; done", true),
                    &ctx
                )
                .await,
            Decision::Deny { .. }
        ));
        // And a backgrounded browser render too, for the same reason.
        assert!(matches!(
            engine
                .evaluate(&call("chrome --headless --screenshot a.png", true), &ctx)
                .await,
            Decision::Deny { .. }
        ));
    }

    /// A denied command names the route out and carries the marker that reverses it, or the model
    /// is refused with nothing to act on.
    #[test]
    fn a_refusal_says_how_to_proceed_and_how_to_bypass() {
        let reason = RedirectRule::Browser.reason(true);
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
        assert!(!RedirectRule::SleepPoll.redirect_tools(true).is_empty());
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
