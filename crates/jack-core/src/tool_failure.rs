//! Why a tool call failed, as a bounded class for the `--debug` `tool-call` line (#680).
//!
//! The turn loop already records one line per tool call (#501, `agent.rs`) carrying the tool's
//! name, the call id, `ok`/`error`, the duration and the agent. That line could not say **why** a
//! call failed, so the benchmark's error share of Jack's extra turns (#680, issue note 35481: 55
//! main-loop errors, 34% of the turn gap) was unclassifiable — a nonzero exit, a permission
//! refusal, and a fence that refused the call before it ever ran all read as the same
//! `outcome=error`.
//!
//! The distinction matters because the three demand different fixes. Issue note 35462 is the
//! measured case: 92.6% of subagent errors have a zero duration, i.e. nothing ran, and the fence
//! that refused them is a policy problem — not command reliability, which is what a bare error
//! count suggests.
//!
//! ## What this must never do
//!
//! A tool result can hold a whole file, and a `Bash` failure carries the command's captured output
//! (`bash.rs`: `Exit code {code}\n\n--- command output (stdout+stderr) ---\n…`). A permission
//! refusal carries the command itself (`jack-perm/src/readonly.rs`: `… ({command:?})`). So a class
//! is a **fixed tag**, plus — for a nonzero exit — the exit code parsed out of the leading
//! `Exit code <N>` token and nothing else. No variant borrows or copies a span of the message, so
//! no call here can leak a secret or a command's output, and every tag is a constant length.
//!
//! ## How the class is derived
//!
//! Every refusal the *loop itself* produces leads with a marker or a constant sentence that is
//! ours, not a tool's, so its prefix is a stable contract: `<child-bound>`, `<read-budget>`,
//! `<verification-budget>`, `No such tool available:`, `InputValidationError:`, and
//! `auto-dispatch is armed`. The rest are the runner's own wording, and each is pinned by a test
//! in the owning crate (`bash.rs` `non_zero_exit_is_an_error` pins `Exit code 3`;
//! `runtime.rs` pins `Permission to use Bash has been denied.`), so matching them is not guessing.
//!
//! ## One class the text cannot carry
//!
//! A `PreToolUse` hook deny (#388) has **no** distinguishing text: its reason is whatever the
//! operator's hook script printed — in this tree's own tests that is `"nope"`, `"deny me"`,
//! `"Blocked by hook"` — so [classify_result] could never recognise it, and guessing from
//! "unrecognised text" would relabel a genuine tool error as a hook block. That one class is
//! therefore stamped where the loop hands the refusal back (`Agent::run_tool_guarded`), which is
//! the only place that knows a hook produced it.

/// The bounded class of one failed tool call (#680).
///
/// Rendered into the debug line by [`FailureClass::tag`]. Every variant is a constant word, so the
/// field's width is bounded regardless of what the tool returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureClass {
    /// The command ran and exited nonzero. Carries the code and nothing else.
    NonzeroExit(i32),
    /// The command was killed by its own wall-clock timeout.
    Timeout,
    /// The call was abandoned by a cancellation (#371), before or during execution.
    Cancelled,
    /// The permission engine refused the call.
    Permission,
    /// A read-only or verification sub-agent's fence refused the call: it was refused for being
    /// outside what that role may run at all, not by a per-call permission decision.
    Confinement,
    /// The named file does not exist.
    FileNotFound,
    /// The tool's arguments were missing or malformed, so it could not start.
    InvalidArguments,
    /// The auto-dispatch gate refused a local call while a hand-off was owed (#390, §11.5).
    DispatchRefused,
    /// A `PreToolUse` hook refused the call (#388, #722). Stamped at the hook seam, never
    /// classified from the text: the reason is the operator's own script output and has no prefix
    /// to match. Carries the bounded, log-safe **name** of the hook that refused it, so the
    /// `--debug` line reads `failure=hook-deny:<hook name>` and a watcher can count denies — and
    /// tell two guards apart — from the log alone.
    HookDenied(String),
    /// The tool was not available at all (removed, or never advertised).
    Unavailable,
    /// The child's progress bound stopped the run, so the call was answered without running (#441).
    ChildBound,
    /// The child's read budget was spent, so the read was refused before running (#378).
    ReadBudget,
    /// The verification child's call budget was spent (#390).
    VerificationBudget,
    /// The file tools' read-before-write gate refused the call: the file was never read this
    /// session (#41). Pinned to `jack-tools/src/edit.rs`'s `NOT_READ` sentence.
    FileNotRead,
    /// The file tools refused the call because the file had changed on disk after the read (#887).
    /// Pinned to `edit.rs`'s `STALE` sentence.
    FileStale,
    /// The file tool refused the call because the path is outside the session's readable scope
    /// (#895). Pinned to `edit.rs`'s `OUT_OF_SCOPE` sentence, which opens with the `NOT_READ`
    /// wording and is checked FIRST so it cannot be swallowed by it.
    FileOutOfScope,
    /// A **hard guard** refused the call before it ran: the #419 untrusted-origin guard or the #426
    /// SSH egress guard. Stamped from the producer's own typed flag
    /// ([`crate::agent::ToolOutput::guard_refused`], set from `jack_tools::Outcome::Denied`), never
    /// classified from the text, and deliberately NOT [`Self::Permission`]: a guard refusal is one
    /// no permission mode could have granted.
    ///
    /// It is a refusal class so the #786 wait-convert gate covers it (#800). Before this variant the
    /// guards' prose classified as `other`, so `is_refusal_tag` answered false on exactly the two
    /// refusals that can never be granted, and a `sleep`-shaped command they stopped was converted
    /// to a watcher — executing the command the guard had just refused.
    GuardRefused,
    /// `Edit` refused the call because `old_string` did not match the file as written — not found,
    /// or ambiguous without `replace_all` (`docs/spec/tools/edit-write.md` §4).
    EditNoMatch,
    /// **#997 (C)**: the tool did its job and found nothing to report — a poll with no news, a
    /// watch-stop on an id that had already ended. An `Error` the model reads as one, but no error
    /// OF THE WORK, so [`crate::reasoning::is_refusal_tag`] covers it and the stop gate's axis A
    /// does not block on it.
    ///
    /// Typed by the producer ([`jack_tools::Outcome::quiet`]) and never by the tool's NAME, because
    /// `WatchOutput` also fails for real reasons — a bad `action`, a session with no registry — and
    /// those must still block.
    Quiet,
    /// #939: `Edit`/`Write` refused because the new text spells an entity (`&amp;` & co.) standing
    /// in code, where the raw character was probably meant. Its own class, so the `failure=` field
    /// can be counted — how often the inner literal state misleads the model is a number worth
    /// having before the hint is tuned.
    EntityOutside,
    /// A failure this classifier does not recognise. Carries no text, by design.
    Other,
}

impl FailureClass {
    /// The bounded token for the `failure=` field: a constant word, plus an exit code for
    /// [`FailureClass::NonzeroExit`].
    ///
    /// Lowercase and kebab-cased to match the tags this codebase already emits into the same log
    /// (`degenerate.rs`'s `"invalid-tool-call"`, `child_bound.rs`'s `"child-bound:tool-calls"`).
    #[must_use]
    pub fn tag(&self) -> String {
        match self {
            Self::NonzeroExit(code) => format!("{TAG_NONZERO_EXIT_PREFIX}{code}"),
            Self::Timeout => TAG_TIMEOUT.to_string(),
            Self::Cancelled => TAG_CANCELLED.to_string(),
            Self::Permission => TAG_PERMISSION.to_string(),
            Self::Confinement => TAG_CONFINEMENT.to_string(),
            Self::FileNotFound => TAG_FILE_NOT_FOUND.to_string(),
            Self::InvalidArguments => TAG_INVALID_ARGUMENTS.to_string(),
            Self::DispatchRefused => TAG_DISPATCH_REFUSED.to_string(),
            Self::HookDenied(hook) => format!("{TAG_HOOK_DENY_PREFIX}{hook}"),
            Self::Unavailable => TAG_UNAVAILABLE.to_string(),
            Self::ChildBound => TAG_CHILD_BOUND.to_string(),
            Self::ReadBudget => TAG_READ_BUDGET.to_string(),
            Self::VerificationBudget => TAG_VERIFICATION_BUDGET.to_string(),
            Self::FileNotRead => TAG_FILE_NOT_READ.to_string(),
            Self::FileStale => TAG_FILE_STALE.to_string(),
            Self::FileOutOfScope => TAG_FILE_OUT_OF_SCOPE.to_string(),
            Self::GuardRefused => TAG_GUARD_REFUSED.to_string(),
            Self::EditNoMatch => TAG_EDIT_NO_MATCH.to_string(),
            Self::Quiet => TAG_QUIET.to_string(),
            Self::EntityOutside => TAG_ENTITY_OUTSIDE.to_string(),
            Self::Other => "other".to_string(),
        }
    }
}

/// The tag [`FailureClass::InvalidArguments`] renders — the first tag a recovery situation mapped
/// from (#640), and one of the family [`crate::reasoning::recovery_situation_for`] places in the
/// closed list (#351). Named so the situation mapping in `reasoning` and [`FailureClass::tag`]
/// cannot drift.
pub const TAG_INVALID_ARGUMENTS: &str = "invalid-arguments";
/// The tag [`FailureClass::Timeout`] renders.
pub const TAG_TIMEOUT: &str = "timeout";
/// The stem [`FailureClass::NonzeroExit`] renders before its exit code.
pub const TAG_NONZERO_EXIT_PREFIX: &str = "nonzero-exit:";
/// The tag [`FailureClass::Cancelled`] renders.
pub const TAG_CANCELLED: &str = "cancelled";
/// The tag [`FailureClass::Permission`] renders.
pub const TAG_PERMISSION: &str = "permission";
/// The tag [`FailureClass::Confinement`] renders.
pub const TAG_CONFINEMENT: &str = "confinement";
/// The tag [`FailureClass::FileNotFound`] renders.
pub const TAG_FILE_NOT_FOUND: &str = "file-not-found";
/// The tag [`FailureClass::DispatchRefused`] renders.
pub const TAG_DISPATCH_REFUSED: &str = "dispatch-refused";
/// The stem [`FailureClass::HookDenied`] renders before the hook's name (#722).
///
/// The name that follows is bounded and log-safe by construction — see
/// [`jack_hooks::hook_name`], which sanitises it to `[A-Za-z0-9._-]`, caps its length, and refuses
/// any candidate carrying an `=` or a `/`, so this stays a bounded field whatever the operator's
/// hook is called.
pub const TAG_HOOK_DENY_PREFIX: &str = "hook-deny:";
/// The tag the retired constant-word spelling rendered (#388, before #722 carried the hook's name).
/// Kept because [`crate::reasoning`]'s closed list and its tests name it; no path emits it now.
pub const TAG_HOOK_BLOCKED: &str = "hook-blocked";
/// The tag [`FailureClass::Unavailable`] renders.
pub const TAG_UNAVAILABLE: &str = "unavailable";
/// The tag [`FailureClass::ChildBound`] renders.
pub const TAG_CHILD_BOUND: &str = "child-bound";
/// The tag [`FailureClass::ReadBudget`] renders.
pub const TAG_READ_BUDGET: &str = "read-budget";
/// The tag [`FailureClass::VerificationBudget`] renders.
pub const TAG_VERIFICATION_BUDGET: &str = "verification-budget";
/// The tag [`FailureClass::FileNotRead`] renders (#351).
pub const TAG_FILE_NOT_READ: &str = "file-not-read";
/// The tag [`FailureClass::FileStale`] renders (#351).
pub const TAG_FILE_STALE: &str = "file-stale";
/// The tag [`FailureClass::FileOutOfScope`] renders (#351).
pub const TAG_FILE_OUT_OF_SCOPE: &str = "file-out-of-scope";
/// The tag [`FailureClass::EditNoMatch`] renders (#351).
pub const TAG_EDIT_NO_MATCH: &str = "edit-no-match";
/// The tag [`FailureClass::EntityOutside`] renders (#939).
pub const TAG_ENTITY_OUTSIDE: &str = "entity-outside";
/// The tag [`FailureClass::GuardRefused`] renders (#800). One tag for both hard guards: every reader
/// treats them alike (a refusal, a call that never ran, nothing to wait for), and what distinguishes
/// them for going forward is already carried in the refusal prose each produces.
pub const TAG_GUARD_REFUSED: &str = "guard-refused";
/// The tag [`FailureClass::Quiet`] renders (#997 C). It is in
/// [`crate::reasoning::is_refusal_tag`]'s closed list, which is what keeps the stop gate's axis A
/// off a poll that had nothing to say.
pub const TAG_QUIET: &str = "quiet";

/// Classify one failed tool call from its result text **and the producer's authorship flag** (#702).
///
/// [#375]'s `harness_authored` is the producer's own statement that jack wrote this result, and it
/// is the ONLY thing that decides whether the refusal sentences below may be read at all. Every
/// tool result can hold a whole file or a fetched page, so a `Bash` stdout, a `WebFetch` body or an
/// MCP reply that merely OPENS with a refusal sentence is attacker-controlled text and must not
/// mint a refusal class — `permission_refused`, `is_refusal_tag` and the recovery steer all key on
/// the class, so a forged one would stop the continuation arm and tell the model the call was
/// refused rather than judged.
///
/// A tool's OWN failure shapes (a nonzero exit, a timeout, a runner error) are still read from the
/// text: they are the only evidence there is, and none of them is a refusal class. The file tools'
/// `<tool_use_error>` refusal sentences are NOT in that group — jack wrote them, so they are jack
/// text and are gated on the flag too. The write tools stamp their own byte-pinned refusals
/// `harness_authored`, so a genuine file-tool refusal keeps its class while a `Bash` body echoing
/// the same sentence mints `other`.
#[must_use]
pub fn classify_result(
    message: &str,
    harness_authored: bool,
    refusal: Option<jack_tools::RefusalKind>,
) -> FailureClass {
    // #978: a file tool's TYPED refusal wins over everything the text could say. #976 made the
    // showing refusals ordinary errors (their block carries a stranger's file text), so the
    // authorship flag can no longer be the thing that types them — this is the typed half of the
    // pair, set by the producer beside the flag. Read, never inferred.
    if let Some(kind) = refusal {
        return class_of_refusal(kind);
    }
    if harness_authored {
        return classify(message);
    }
    file_tool_class(message, false)
        .or_else(|| tool_runtime_class(message))
        .unwrap_or(FailureClass::Other)
}

/// The class a typed [`jack_tools::RefusalKind`] stands for (#978).
///
/// A total mapping on purpose: a new kind cannot be added on the tools side and silently classify
/// `other` here, which is the exact drift that would lose the recovery steer.
#[must_use]
pub fn class_of_refusal(kind: jack_tools::RefusalKind) -> FailureClass {
    match kind {
        jack_tools::RefusalKind::NotRead => FailureClass::FileNotRead,
        jack_tools::RefusalKind::OutOfScope => FailureClass::FileOutOfScope,
        jack_tools::RefusalKind::Stale => FailureClass::FileStale,
        jack_tools::RefusalKind::EntityOutside => FailureClass::EntityOutside,
        jack_tools::RefusalKind::NoMatch | jack_tools::RefusalKind::NotUnique => {
            FailureClass::EditNoMatch
        }
        jack_tools::RefusalKind::Quiet => FailureClass::Quiet,
    }
}

/// The refusal sentences that only the harness itself writes, and only when it stamped the result
/// `harness_authored` (#702). `None` when the text is a tool's own.
fn harness_refusal_class(message: &str) -> Option<FailureClass> {
    // The loop's own refusals first: these prefixes are produced by this crate, so they are a
    // contract rather than a guess, and none of them can collide with a tool's own wording.
    if message.starts_with("<child-bound>") {
        return Some(FailureClass::ChildBound);
    }
    if message.starts_with("<read-budget>") {
        return Some(FailureClass::ReadBudget);
    }
    if message.starts_with("<verification-budget>") {
        return Some(FailureClass::VerificationBudget);
    }
    if message.starts_with("No such tool available: ") {
        return Some(FailureClass::Unavailable);
    }
    if message.starts_with("InputValidationError: ") {
        return Some(FailureClass::InvalidArguments);
    }
    if message.starts_with("auto-dispatch is armed") {
        return Some(FailureClass::DispatchRefused);
    }

    // A permission refusal that names a restricted ROLE is a confinement decision — the call was
    // outside what that sub-agent may run at all — rather than a per-call permission verdict. The
    // three fences in this tree are `jack-perm`'s read-only and verification engines and the
    // nested-Jack refusal; each names its role in the sentence, and only the role is inspected,
    // never the command the message also carries.
    if message.starts_with("Permission to use ") {
        let role_fence = message.contains("read-only sub-agents")
            || message.contains("verification sub-agents")
            || message.contains("a worker may not");
        if role_fence {
            return Some(FailureClass::Confinement);
        }
        return Some(FailureClass::Permission);
    }
    None
}

/// The file tools' own refusal sentences, or `None` (#351).
///
/// Byte-pinned in `jack-tools/src/edit.rs` (NOT_READ / OUT_OF_SCOPE / STALE, and the two no-match
/// replies) and shared by `write.rs`/`notebook_edit.rs`. They do NOT carry the `Edit: ` prefix that
/// [`is_file_tool_message`] keys on — they open with `<tool_use_error>` — so they are matched on
/// that opening instead. They were `Other` before #351, which is why `other` was the commonest
/// live failure tag and why `recovery_situation_for` answered `""` on the largest live source.
/// OUT_OF_SCOPE is checked FIRST because its sentence opens with the NOT_READ wording
/// ("File has not been read yet, and it is outside the session's readable scope").
///
/// #715: the `<tool_use_error>` arm is jack-authored refusal text, so it is read ONLY when the
/// producer stamped the result `harness_authored` — the write tools stamp their own byte-pinned
/// refusals. A `Bash` stdout or a fetched body that merely echoes the sentence is attacker-
/// controlled and falls through to `other`. The `Tool: `-prefixed arm is keyed on a tool name plus
/// an OS errno sentence and stays text-derived.
fn file_tool_class(message: &str, harness_authored: bool) -> Option<FailureClass> {
    if harness_authored && message.starts_with("<tool_use_error>") {
        if message.starts_with(
            "<tool_use_error>File has not been read yet, and it is outside the session's readable \
             scope",
        ) {
            return Some(FailureClass::FileOutOfScope);
        }
        if message.starts_with("<tool_use_error>File has not been read yet") {
            return Some(FailureClass::FileNotRead);
        }
        if message.starts_with("<tool_use_error>File has changed on disk since it was read") {
            return Some(FailureClass::FileStale);
        }
        if message.starts_with("<tool_use_error>String to replace not found in file.")
            || (message.starts_with("<tool_use_error>Found ")
                && message.contains("matches of the string to replace"))
        {
            return Some(FailureClass::EditNoMatch);
        }
    }
    if is_file_tool_message(message) {
        if message.contains("missing required") {
            return Some(FailureClass::InvalidArguments);
        }
        if message.contains("No such file or directory") || message.contains("os error 2") {
            return Some(FailureClass::FileNotFound);
        }
    }
    None
}

/// The runner's own failure wording that describes an outcome rather than a refusal: a nonzero
/// exit, a wall-clock timeout, a cancellation. `bash.rs` pins every one of these shapes in its
/// tests, so the matches follow the constructor rather than an observation of one sample.
fn tool_runtime_class(message: &str) -> Option<FailureClass> {
    if let Some(code) = exit_code(message) {
        return Some(FailureClass::NonzeroExit(code));
    }
    if message.starts_with("Bash: command timed out after ") {
        return Some(FailureClass::Timeout);
    }
    if message.starts_with("Bash: command cancelled by the user") || message == "cancelled" {
        return Some(FailureClass::Cancelled);
    }
    None
}

/// Classify one failed tool call from its model-facing result text (#680).
///
/// This is the **harness-authored** entry point: use it on text jack itself wrote (the loop's own
/// refusals, a guard's sentence, a unit test of those strings). Anything a tool produced must go
/// through [`classify_result`], which takes the authorship flag with it (#702) — the refusal ladder
/// below must never fire on a result the harness did not author.
///
/// Pure and bounded: the message is only ever inspected by prefix, and the one value carried out of
/// it — a nonzero exit's code — is parsed from the leading `Exit code <N>` token. No span of the
/// message is returned, so a result body or a refusal naming its command cannot reach the log.
#[must_use]
pub(crate) fn classify(message: &str) -> FailureClass {
    if let Some(class) = harness_refusal_class(message) {
        return class;
    }
    if let Some(class) = file_tool_class(message, true) {
        return class;
    }
    tool_runtime_class(message).unwrap_or(FailureClass::Other)
}

/// The `N` of a leading `Exit code <N>` token, parsed so nothing after it is ever carried.
///
/// `-1` is what `bash.rs` reports when the shell died without an exit status, so a leading `-` is
/// accepted; anything that does not parse is not an exit-code message at all.
fn exit_code(message: &str) -> Option<i32> {
    let rest = message.strip_prefix("Exit code ")?;
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

/// Whether a message came from one of the file tools, whose failures share a `Tool: ` prefix.
fn is_file_tool_message(message: &str) -> bool {
    [
        "Read: ",
        "Edit: ",
        "Write: ",
        "Glob: ",
        "Grep: ",
        "NotebookEdit: ",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
}

// --- #360: exit 1 from a search or compare command is a normal answer, not a failure -----------

/// Commands whose documented exit `1` is a **normal** answer — no match, files differ, condition
/// false — rather than a failure. Exit `2` and above stays an error for every one of them.
///
/// `grep -q foo file` exiting 1 is the search saying "not found", `diff`/`cmp` exiting 1 is the
/// comparison saying "they differ", and `test`/`[` exiting 1 is the condition saying "false".
/// Treating any of those as a failed call fires a `[recovery]` steer for a normal answer. The
/// decision is read off the command word and its documented exit interface, never its output, and
/// the list is deliberately closed: an unknown command's exit 1 is still a failure.
const NO_MATCH_COMMANDS: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "ag", "diff", "cmp", "test", "[",
];

/// Launch-only wrappers that sit in front of the real command, as `(wrapper, value-taking flags,
/// positional-argument count)`. The same shapes `agent.rs` skips for its read/write classifier,
/// repeated here because this module answers the exit-semantics question on its own and must not
/// reach into the agent's private tables.
const COMMAND_WRAPPERS: &[(&str, &[&str], usize)] = &[
    (
        "sudo",
        &["-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U", "-R", "-T"],
        0,
    ),
    ("env", &["-u", "-C", "-S"], 0),
    ("time", &["-f", "-o"], 0),
    ("nohup", &[], 0),
    ("command", &[], 0),
    ("builtin", &[], 0),
    ("setsid", &[], 0),
    ("nice", &["-n", "--adjustment"], 0),
    (
        "ionice",
        &["-c", "-n", "-p", "--class", "--classdata", "--pid"],
        0,
    ),
    ("timeout", &["-s", "-k", "--signal", "--kill-after"], 1),
    (
        "stdbuf",
        &["-i", "-o", "-e", "--input", "--output", "--error"],
        0,
    ),
];

/// Whether a Bash result is actually a search or compare command's documented **no-match** exit 1
/// (#360).
///
/// `grep`, `egrep`, `fgrep`, `rg`, `ag` and `git grep` exit 1 when nothing matched, `diff`, `cmp`
/// and `git diff --exit-code` when the operands differ, and `test`/`[` when the condition is
/// false. Exit code 2 and above is a real error for all of them and stays a failed call.
///
/// `command` is the Bash call's own `command`, `message` its model-facing result text. Only exit
/// code 1 from a command on the closed list answers `true`; every other code, command or shape
/// answers `false`, so a caller keeps classifying the call as failed.
#[must_use]
pub fn is_no_match_exit(command: &str, message: &str) -> bool {
    if exit_code(message) != Some(1) {
        return false;
    }
    match last_command_segment(command) {
        Some(segment) => no_match_command(&segment),
        None => false,
    }
}

/// The last command in a shell line: Bash reports the exit status of the last command it runs, so
/// that is the command whose exit semantics `Exit code <N>` carries. Quote-aware so a quoted
/// separator is data, and redirections (`2>&1`, `&>`) are not mistaken for separators.
pub fn last_command_segment(command: &str) -> Option<String> {
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            current.push(ch);
            if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            '\\' => {
                current.push(ch);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ';' | '\n' => segments.push(std::mem::take(&mut current)),
            // `2>&1` / `>&2` / `&>` are redirections, not background/pipe separators.
            '&' if chars.peek() == Some(&'>') || current.ends_with('>') => current.push(ch),
            '&' | '|' => {
                if chars.peek() == Some(&ch) {
                    chars.next();
                }
                segments.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    segments.push(current);
    segments
        .into_iter()
        .rev()
        .find(|segment| !segment.trim().is_empty())
}

/// Whether one command segment is on the documented no-match list, reading past `VAR=value`
/// assignments and launch wrappers (`sudo`, `env`, `timeout`, …) to the real command word.
fn no_match_command(segment: &str) -> bool {
    let mut words = segment.split_whitespace().peekable();
    loop {
        let Some(word) = words.peek().copied() else {
            return false;
        };
        // `VAR=value grep …`: the assignment is not the command.
        if word.contains('=') && !word.starts_with('-') {
            words.next();
            continue;
        }
        let Some((_, value_flags, positionals)) = COMMAND_WRAPPERS
            .iter()
            .find(|(wrapper, _, _)| *wrapper == word)
        else {
            break;
        };
        words.next();
        while let Some(flag) = words.peek().copied() {
            if !flag.starts_with('-') {
                break;
            }
            let takes_value = value_flags.contains(&flag);
            words.next();
            if takes_value {
                words.next();
            }
        }
        for _ in 0..*positionals {
            words.next();
        }
    }
    let Some(first) = words.next() else {
        return false;
    };
    if NO_MATCH_COMMANDS.contains(&first) {
        return true;
    }
    first == "git" && git_no_match(&words.collect::<Vec<_>>())
}

/// `git grep` exits 1 on no match; `git diff --exit-code` (and its `--quiet` spelling) exits 1
/// when the trees differ. Global options (`git -C dir …`) sit before the sub-command and are
/// skipped; plain `git diff` exits 0 on a difference, so its exit 1 is an error.
fn git_no_match(words: &[&str]) -> bool {
    let mut index = 0;
    while let Some(word) = words.get(index).copied() {
        if !word.starts_with('-') {
            return match word {
                "grep" => true,
                "diff" => words[index + 1..]
                    .iter()
                    .any(|flag| matches!(*flag, "--exit-code" | "--quiet")),
                _ => false,
            };
        }
        let consumes_value = matches!(
            word,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
        );
        index += if consumes_value { 2 } else { 1 };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- #360 part 2: a search or compare command's documented exit 1 is a no-match, not a failure

    /// The runner's model-facing shape for a nonzero exit: `Exit code <N>` optionally followed by
    /// the captured output. `is_no_match_exit` reads only the leading code and never the body.
    fn nonzero(code: i32, output: &str) -> String {
        format!("Exit code {code}\n\n--- command output (stdout+stderr) ---\n{output}")
    }

    #[test]
    fn a_search_or_compare_exit_one_is_a_no_match() {
        // Every documented no-match command, exit 1, with its ordinary output.
        for (command, output) in [
            ("grep -q nomatch file", ""),
            ("grep needle file", ""),
            ("egrep -r needle .", ""),
            ("fgrep needle file", ""),
            ("rg needle src", ""),
            ("ag needle .", ""),
            ("diff a b", "1c1\n< a\n---\n> b\n"),
            ("cmp a b", "a b differ: byte 1, line 1\n"),
            ("test -f missing", ""),
            ("[ -f missing ]", ""),
            ("git grep needle", ""),
            ("git diff --exit-code", "diff --git a/f b/f\n"),
            ("git diff --quiet", ""),
            ("git -C repo grep needle", ""),
            // A wrapper in front of a real search command still names the real command.
            ("env FOO=1 grep -q nomatch file", ""),
            ("sudo timeout 5 grep -q nomatch file", ""),
            // The last command in a chain is the one whose exit status Bash reports.
            ("cd repo; grep -q nomatch file", ""),
            ("true && rg needle src", ""),
        ] {
            assert!(
                is_no_match_exit(command, &nonzero(1, output)),
                "{command:?} exiting 1 is a no-match, not a failure"
            );
        }
    }

    #[test]
    fn an_exit_two_or_more_from_a_search_or_compare_command_is_still_a_failure() {
        // grep's exit 2 is an error (unreadable file, bad pattern); diff's is trouble.
        for (command, code) in [
            ("grep needle file", 2),
            ("rg needle src", 2),
            ("diff a b", 2),
            ("cmp a b", 2),
            ("test -f file", 2),
            ("git grep needle", 128),
            ("git diff --exit-code", 2),
        ] {
            assert!(
                !is_no_match_exit(
                    command,
                    &nonzero(code, "grep: file: No such file or directory")
                ),
                "{command:?} exiting {code} is a real error and must stay a failed call"
            );
        }
    }

    #[test]
    fn an_ordinary_command_exit_one_is_still_a_failure() {
        // The closed list is the safety property: `ls missing` exiting 1 is a failure, not a no-match.
        for command in [
            "ls missing",
            "make test",
            "cargo test",
            "python3 script.py",
            "git status --porcelain",
            "git diff",
            "cat missing",
            "curl http://localhost:3000/",
        ] {
            assert!(
                !is_no_match_exit(command, &nonzero(1, "")),
                "{command:?} exiting 1 is not a documented no-match result"
            );
        }
    }

    #[test]
    fn the_command_is_read_from_the_last_segment_and_quoted_data_is_not_a_separator() {
        // A quoted `;` is data, so the last real command is `echo`, not `grep`.
        assert!(!is_no_match_exit("echo 'a; grep x y'", &nonzero(1, "")));
        // A pipe reports the last command's status: `grep | head` exits head's 0; `true | grep`
        // exits grep's 1 (a no-match).
        assert!(is_no_match_exit("true | grep needle", &nonzero(1, "")));
        assert!(!is_no_match_exit(
            "grep needle file | wc -l",
            &nonzero(1, "")
        ));
        // `2>&1` is a redirection, not a separator followed by command `1`.
        assert!(is_no_match_exit(
            "grep -q needle file 2>&1",
            &nonzero(1, "")
        ));
    }

    #[test]
    fn a_message_without_an_exit_code_is_never_a_no_match() {
        assert!(!is_no_match_exit("grep needle file", "no output"));
        assert!(!is_no_match_exit("grep needle file", "Exit code nope"));
        assert!(!is_no_match_exit("grep needle file", "Exit code -1"));
    }

    /// Every shape below is the ONE the producing code actually writes; the citation in each test
    /// names the constructor, so a change to the wording reds the test that depends on it.
    #[test]
    fn a_nonzero_exit_carries_its_code_and_nothing_else() {
        // `bash.rs`: `Exit code {code}\n\n--- command output (stdout+stderr) ---\n{content}`.
        // The captured output must not reach the log, so the tag stops at the code.
        let class =
            classify("Exit code 3\n\n--- command output (stdout+stderr) ---\nSECRET-OUTPUT-BODY");
        assert_eq!(class, FailureClass::NonzeroExit(3));
        assert_eq!(class.tag(), "nonzero-exit:3");
        assert!(
            !class.tag().contains("SECRET"),
            "the tag must never carry any of the command's output: {}",
            class.tag()
        );
    }

    #[test]
    fn a_silent_nonzero_exit_is_still_a_nonzero_exit() {
        // `bash.rs`: the no-output arm is a bare `Exit code {code}`.
        assert_eq!(classify("Exit code 127"), FailureClass::NonzeroExit(127));
    }

    #[test]
    fn the_timeout_arm_is_its_own_class() {
        // `bash.rs`: `Bash: command timed out after {}ms\n{stdout}{stderr}`.
        let class = classify("Bash: command timed out after 120000ms\ntail of the output");
        assert_eq!(class, FailureClass::Timeout);
        assert_eq!(class.tag(), "timeout");
    }

    #[test]
    fn both_cancellation_shapes_are_the_cancelled_class() {
        // `bash.rs`'s runner and the loop's own #371 synthesized result.
        assert_eq!(
            classify("Bash: command cancelled by the user\npartial output"),
            FailureClass::Cancelled
        );
        assert_eq!(classify("cancelled"), FailureClass::Cancelled);
    }

    #[test]
    fn a_plain_permission_refusal_is_the_permission_class() {
        // `jack-tools/src/runtime.rs` pins this exact sentence.
        assert_eq!(
            classify("Permission to use Bash has been denied."),
            FailureClass::Permission
        );
    }

    #[test]
    fn a_role_fence_refusal_is_the_confinement_class_and_drops_the_command() {
        // `jack-perm/src/readonly.rs` and `verification.rs` both interpolate `({command:?})` into
        // the reason. The class must be confinement, and the command must not survive anywhere in
        // the tag — this is the leak the issue's "never secrets" constraint names.
        let read_only = "Permission to use Bash has been denied: read-only sub-agents may not run \
                         a command that writes or is not recognised as read-only (\"rm -rf \
                         /tmp/SECRET-CMD\").";
        let verification = "Permission to use Bash has been denied: verification sub-agents may \
                            not run this command — writes outside the workspace. (\"make \
                            SECRET-CMD\")";
        for reason in [read_only, verification] {
            let class = classify(reason);
            assert_eq!(class, FailureClass::Confinement, "reason={reason:?}");
            assert!(
                !class.tag().contains("SECRET"),
                "tag leaked: {}",
                class.tag()
            );
        }
    }

    #[test]
    fn a_missing_file_is_the_file_not_found_class() {
        // `read.rs`: `Read: {display}: {err}` with the OS's own errno sentence.
        assert_eq!(
            classify("Read: /w/notes.txt: No such file or directory (os error 2)"),
            FailureClass::FileNotFound
        );
    }

    #[test]
    fn a_missing_argument_is_the_invalid_arguments_class() {
        // `read.rs` and `edit.rs` both spell this refusal the same way.
        assert_eq!(
            classify("Edit: missing required `file_path`"),
            FailureClass::InvalidArguments
        );
        // A direct call to an unloaded pooled tool (§7 / #305, #392).
        assert_eq!(
            classify("InputValidationError: `Grep` is not loaded in this turn"),
            FailureClass::InvalidArguments
        );
    }

    #[test]
    fn a_dispatch_refusal_is_its_own_class() {
        // `dispatch.rs`: `refusal_reason` and `retarget_reason` both open with this sentence.
        assert_eq!(
            classify("auto-dispatch is armed for this turn, so this tool was refused (1 of 3): …"),
            FailureClass::DispatchRefused
        );
    }

    #[test]
    fn an_unavailable_tool_is_its_own_class() {
        // The `recall_shed` removal arm in `run_tool_guarded`.
        assert_eq!(
            classify("No such tool available: recall_shed"),
            FailureClass::Unavailable
        );
    }

    #[test]
    fn the_loops_own_budget_refusals_keep_their_three_classes() {
        // `child_bound.rs` and `read_budget.rs` (both constructors): the markers are our own.
        assert_eq!(
            classify("<child-bound>\nThe child progress bound stopped this run"),
            FailureClass::ChildBound
        );
        assert_eq!(
            classify("<read-budget>\nRead budget spent: 8 read-only tool calls"),
            FailureClass::ReadBudget
        );
        assert_eq!(
            classify("<verification-budget>\nBudget exhausted: this verification run"),
            FailureClass::VerificationBudget
        );
    }

    #[test]
    fn the_file_tools_refusals_get_their_own_classes() {
        // #351: the five `edit.rs` refusal sentences, byte-pinned there (`NOT_READ`/`OUT_OF_SCOPE`/
        // `STALE` and the two no-match replies). Before #351 all five were `Other`, which made
        // `other` the commonest live failure tag and left every Edit refusal with `current=""`.
        assert_eq!(
            classify(
                "<tool_use_error>File has not been read yet. Read it first before writing to \
                 it.</tool_use_error>"
            ),
            FailureClass::FileNotRead
        );
        assert_eq!(
            classify(
                "<tool_use_error>File has changed on disk since it was read (an external edit or \
                 append). Read it again, then re-apply this change — the text you based it on is \
                 no longer what is there.</tool_use_error>"
            ),
            FailureClass::FileStale
        );
        // OUT_OF_SCOPE opens with the NOT_READ wording, so it is checked FIRST and must not be
        // swallowed by the plain not-read arm.
        assert_eq!(
            classify(
                "<tool_use_error>File has not been read yet, and it is outside the session's \
                 readable scope (the workspace root and any --add-dir root), so a Read of it was \
                 refused and re-reading cannot help. Restart with --add-dir on its directory to \
                 read it; --add-dir grants reading only, and the outside-read switch widens \
                 Read/Grep, never a write.</tool_use_error>"
            ),
            FailureClass::FileOutOfScope
        );
        assert_eq!(
            classify(
                "<tool_use_error>String to replace not found in file.\nString: zzz</tool_use_error>"
            ),
            FailureClass::EditNoMatch
        );
        assert_eq!(
            classify(
                "<tool_use_error>Found 3 matches of the string to replace, but replace_all is \
                 false. To replace all occurrences, set replace_all to true. To replace only one \
                 occurrence, please provide more context to uniquely identify the intended \
                 match.</tool_use_error>"
            ),
            FailureClass::EditNoMatch
        );
        // A `<tool_use_error>` that matches NONE of the pinned sentences is still `Other`: the
        // classifier never guesses from the marker alone.
        assert_eq!(
            classify("<tool_use_error>Something the classifier has never seen</tool_use_error>"),
            FailureClass::Other
        );
    }

    /// **#997 (C) RED — run 2**: "'a tool result in this run was an ERROR (from WatchOutput)': a
    /// watch or a poll that found nothing is no error of the work.
    ///
    /// The class is decided by the producer's TYPED refusal, never by the tool's name: `WatchOutput`
    /// also fails for real reasons, and those must still block.
    #[test]
    fn a_quiet_poll_is_not_an_error_of_the_work() {
        let quiet = classify_result(
            "WatchOutput: no running watcher `s1`",
            true,
            Some(jack_tools::RefusalKind::Quiet),
        );
        assert_eq!(quiet, FailureClass::Quiet);
        assert_eq!(quiet.tag(), crate::tool_failure::TAG_QUIET);
        assert!(
            crate::reasoning::is_refusal_tag(&quiet.tag()),
            "axis A must not block on it, so the tag has to be in the refusal list"
        );
        // The control: a genuine WatchOutput misuse is a real error and still blocks.
        let real = classify_result("WatchOutput: missing required `action`", true, None);
        assert!(
            !crate::reasoning::is_refusal_tag(&real.tag()),
            "a malformed call is a real error: {}",
            real.tag()
        );
    }

    #[test]
    fn an_unrecognised_failure_is_other_and_carries_no_text() {
        // The #388 hook-deny arm is the measured case: its reason is the operator's own script
        // output, so there is no prefix to match (module note, "One class the text cannot carry").
        for message in [
            "nope",
            "deny me",
            "Blocked by hook",
            "some tool's own unexpected wording",
        ] {
            let class = classify(message);
            assert_eq!(class, FailureClass::Other, "message={message:?}");
            assert_eq!(class.tag(), "other");
        }
    }

    #[test]
    fn a_successful_result_is_never_classified() {
        // Guard the caller's contract: `classify` is only reachable for `is_error`, so ordinary
        // successful output — including output that happens to start with a tool's name — must
        // not accidentally look like a known failure. `Read: ` alone, with no errno sentence, is
        // not a failure shape.
        assert_eq!(classify("Read: the whole file body"), FailureClass::Other);
        assert_eq!(classify(""), FailureClass::Other);
    }

    #[test]
    fn every_tag_is_a_bounded_constant_width() {
        // The field is a diagnostic; it must not grow with a tool's output size. The longest tag is
        // a nonzero exit's, and even a 32-bit code keeps it under a fixed ceiling.
        let longest = [
            FailureClass::NonzeroExit(i32::MIN),
            FailureClass::VerificationBudget,
        ];
        for class in longest {
            assert!(
                class.tag().len() <= 40,
                "tag too long for a debug field: {}",
                class.tag()
            );
        }
    }
}
