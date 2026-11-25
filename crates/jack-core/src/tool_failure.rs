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
//! `"Blocked by hook"` — so [classify] could never recognise it, and guessing from "unrecognised
//! text" would relabel a genuine tool error as a hook block. That one class is therefore stamped
//! where the loop hands the refusal back (`Agent::run_tool_guarded`), which is the only place that
//! knows a hook produced it.

/// The bounded class of one failed tool call (#680).
///
/// Rendered into the debug line by [`FailureClass::tag`]. Every variant is a constant word, so the
/// field's width is bounded regardless of what the tool returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// A `PreToolUse` hook refused the call (#388). Stamped at the hook seam, never classified
    /// from the text: the reason is the operator's own script output and has no prefix to match.
    HookBlocked,
    /// The tool was not available at all (removed, or never advertised).
    Unavailable,
    /// The child's progress bound stopped the run, so the call was answered without running (#441).
    ChildBound,
    /// The child's read budget was spent, so the read was refused before running (#378).
    ReadBudget,
    /// The verification child's call budget was spent (#390).
    VerificationBudget,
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
            Self::Cancelled => "cancelled".to_string(),
            Self::Permission => "permission".to_string(),
            Self::Confinement => "confinement".to_string(),
            Self::FileNotFound => "file-not-found".to_string(),
            Self::InvalidArguments => TAG_INVALID_ARGUMENTS.to_string(),
            Self::DispatchRefused => "dispatch-refused".to_string(),
            Self::HookBlocked => "hook-blocked".to_string(),
            Self::Unavailable => "unavailable".to_string(),
            Self::ChildBound => "child-bound".to_string(),
            Self::ReadBudget => "read-budget".to_string(),
            Self::VerificationBudget => "verification-budget".to_string(),
            Self::Other => "other".to_string(),
        }
    }
}

/// The tag [`FailureClass::InvalidArguments`] renders — the one tag a recovery situation maps from
/// (#640). Named so the situation mapping in `reasoning` and [`FailureClass::tag`] cannot drift.
pub const TAG_INVALID_ARGUMENTS: &str = "invalid-arguments";
/// The tag [`FailureClass::Timeout`] renders.
pub const TAG_TIMEOUT: &str = "timeout";
/// The stem [`FailureClass::NonzeroExit`] renders before its exit code.
pub const TAG_NONZERO_EXIT_PREFIX: &str = "nonzero-exit:";

/// Classify one failed tool call from its model-facing result text (#680).
///
/// Pure and bounded: the message is only ever inspected by prefix, and the one value carried out of
/// it — a nonzero exit's code — is parsed from the leading `Exit code <N>` token. No span of the
/// message is returned, so a result body or a refusal naming its command cannot reach the log.
#[must_use]
pub fn classify(message: &str) -> FailureClass {
    // The loop's own refusals first: these prefixes are produced by this crate, so they are a
    // contract rather than a guess, and none of them can collide with a tool's own wording.
    if message.starts_with("<child-bound>") {
        return FailureClass::ChildBound;
    }
    if message.starts_with("<read-budget>") {
        return FailureClass::ReadBudget;
    }
    if message.starts_with("<verification-budget>") {
        return FailureClass::VerificationBudget;
    }
    if message.starts_with("No such tool available: ") {
        return FailureClass::Unavailable;
    }
    if message.starts_with("InputValidationError: ") {
        return FailureClass::InvalidArguments;
    }
    if message.starts_with("auto-dispatch is armed") {
        return FailureClass::DispatchRefused;
    }

    // The runner's own wording. `bash.rs` pins every one of these shapes in its tests, so the
    // matches below follow the constructor rather than an observation of one sample.
    if let Some(code) = exit_code(message) {
        return FailureClass::NonzeroExit(code);
    }
    if message.starts_with("Bash: command timed out after ") {
        return FailureClass::Timeout;
    }
    if message.starts_with("Bash: command cancelled by the user") || message == "cancelled" {
        return FailureClass::Cancelled;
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
            return FailureClass::Confinement;
        }
        return FailureClass::Permission;
    }

    if is_file_tool_message(message) {
        if message.contains("missing required") {
            return FailureClass::InvalidArguments;
        }
        if message.contains("No such file or directory") || message.contains("os error 2") {
            return FailureClass::FileNotFound;
        }
    }

    FailureClass::Other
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

#[cfg(test)]
mod tests {
    use super::*;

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
