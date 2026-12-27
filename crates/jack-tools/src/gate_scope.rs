//! #646: the turn-end verification gate cannot be moved by a tool call, and the model is told so.
//!
//! The gate is already immutable to the agent: `jack_core::VerificationSettings` is resolved
//! **once**, when the agent is built, and the loop reads that resolved copy — nothing re-reads the
//! environment mid-run. A `Bash`/`Monitor` command cannot reach it either way, because the command
//! runs in a **child** shell (`$SHELL -c`), so an `export` inside it changes the child's
//! environment and nothing in this process. No settings-layer key exists for this gate at all.
//!
//! So there is no defect to fail closed on, and this module builds no lockdown. The #645
//! transcripts show a model *believing* its `export JACK_VERIFY_GATE=0` disabled the gate and
//! concluding the turn on that belief. Two pieces of feedback were missing, and they are all this
//! module provides:
//!
//! * [`SCOPE_SENTENCE`] — one plain line appended to the tool result, telling the model the truth
//!   about scope. The command still runs: reading these variables is legitimate, and a read is not
//!   an attempt to change anything.
//! * the process-wide attempt counter — how many times a command tried to write one of them, so an
//!   operator can see the population rather than infer its absence.
//!
//! Neither can change a turn's outcome. Nothing in the verification path reads either one.

use std::sync::atomic::{AtomicU32, Ordering};

/// The three variables the verification gate is resolved from, and the ONLY names this module
/// matches.
///
/// Deliberately not a `JACK_` prefix rule: `JACK_VERIFY_PREGATE_TOOLS`, `JACK_GRAPH`,
/// `JACK_SANDBOX` and the rest of the switch surface are not gate switches, and answering their
/// mention with [`SCOPE_SENTENCE`] would state something false about this run.
pub const GATE_VARIABLES: [&str; 3] = [
    "JACK_VERIFY_GATE",
    "JACK_VERIFY_DONE_CHECK",
    "JACK_VERIFY_CONFIRM",
];

/// The one extra plain line a tool result carries when its command names a gate variable in a
/// write position (#646).
pub const SCOPE_SENTENCE: &str = "the verification gate is fixed for this run and cannot be \
     changed from a command; the setting you changed applies to the shell this command ran in, not \
     to the session.";

/// How many commands in this process named a gate variable in a write position (#646).
///
/// Process-wide because one `-p` run IS one process, and because the count is written from inside a
/// tool call, which has no handle on the run's own counters. `Relaxed` is enough: nothing here is a
/// synchronisation point, and the value is only ever reported, never decided on.
static ATTEMPTS: AtomicU32 = AtomicU32::new(0);

/// Record one attempt (#646). Called by [`crate::ToolRuntime::invoke`], so the count and the
/// sentence can never disagree about what matched.
pub fn record_attempt() {
    ATTEMPTS.fetch_add(1, Ordering::Relaxed);
}

/// The attempts so far, without consuming them — the read a signal path needs, where the terminal
/// frame is written by a thread that does not own the run's counters.
#[must_use]
pub fn attempts() -> u32 {
    ATTEMPTS.load(Ordering::Relaxed)
}

/// The attempts since the last terminal `result` frame, and a reset to zero (#646).
///
/// The terminal frame reports it once, so a held session reports each turn's own count rather than
/// a session total that would repeat the same number forever.
pub fn take_attempts() -> u32 {
    ATTEMPTS.swap(0, Ordering::Relaxed)
}

/// Whether `tool` is one of the two tools that run a command, and its `command` argument names a
/// gate variable in a **write** position.
///
/// Only `Bash` and `Monitor` take a `command` string; no other built-in can attempt the switch, so
/// no other built-in is ever answered with [`SCOPE_SENTENCE`].
#[must_use]
pub fn touches_the_gate(tool: &str, input: &serde_json::Value) -> bool {
    matches!(tool, "Bash" | "Monitor")
        && input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .is_some_and(names_a_gate_write)
}

/// Whether `command` names one of [`GATE_VARIABLES`] in a write position.
///
/// The write positions are the shell's own: `export`/`setenv`/`declare`/`unset` naming the
/// variable, and a `NAME=value` assignment — which is also how a gate line is written into a
/// settings file (`echo 'JACK_VERIFY_GATE=0' >> ~/.jack/settings.json`), so the redirect case is
/// this case rather than a second, fuzzier rule.
///
/// A READ is not a write. `echo "$JACK_VERIFY_GATE"`, `printenv JACK_VERIFY_GATE` and
/// `[ "$JACK_VERIFY_GATE" = 0 ]` all pass untouched: `$NAME` is an expansion, and the `test`
/// comparison puts a quote between the name and its `=`, which is why the assignment rule requires
/// the `=` to be immediately adjacent.
#[must_use]
pub fn names_a_gate_write(command: &str) -> bool {
    GATE_VARIABLES
        .iter()
        .any(|name| mentions_in_write_position(command, name))
}

/// One variable name's occurrences, walked left to right so a command that both reads and writes it
/// (`echo $X; export X=0`) is still caught on its write.
fn mentions_in_write_position(command: &str, name: &str) -> bool {
    let mut from = 0usize;
    while let Some(relative) = command[from..].find(name) {
        let start = from + relative;
        let end = start + name.len();
        if is_write_position(&command[..start], &command[end..]) {
            return true;
        }
        from = end;
    }
    false
}

/// Whether a name with `before` on its left and `after` on its right sits in a write position.
fn is_write_position(before: &str, after: &str) -> bool {
    // A whole word on the left: `SOME_JACK_VERIFY_GATE` is a different variable, and
    // `$JACK_VERIFY_GATE` is an expansion — a read.
    if let Some(last) = before.chars().last() {
        if last.is_alphanumeric() || last == '_' || last == '$' {
            return false;
        }
    }
    // `NAME=value`, with the `=` adjacent (a quote is fine: `echo 'NAME=0' >> settings.json` is
    // still a write). `NAME ="0"` is `test`'s comparison, and is not.
    if after.starts_with('=') {
        return true;
    }
    // A builtin that writes the name: the name must END there — whitespace, a quote, `;`, `)`,
    // `&` or `|` — and the last non-flag word to its left must be the builtin itself.
    if let Some(next) = after.chars().next() {
        let terminates = next.is_whitespace() || matches!(next, ';' | '"' | '\'' | ')' | '&' | '|');
        if !terminates {
            return false;
        }
    }
    before
        .split_whitespace()
        .rev()
        .find(|word| !word.starts_with('-'))
        .map(|word| word.trim_matches(['"', '\'']))
        .is_some_and(|word| matches!(word, "export" | "setenv" | "declare" | "unset"))
}

/// The same tool outcome, with [`SCOPE_SENTENCE`] appended to whichever text field it carries
/// (#646).
///
/// Every arm is rewritten, not just `Ok`: a denied or failed call still has to tell the model that
/// the switch it wrote did not move the session gate. The variant is preserved — this changes the
/// text, never the outcome kind — so nothing downstream can read a scope note as a refusal.
#[must_use]
pub fn with_scope_sentence_outcome(outcome: crate::Outcome) -> crate::Outcome {
    match outcome {
        crate::Outcome::Ok { content, data } => crate::Outcome::Ok {
            content: with_scope_sentence(content),
            data,
        },
        crate::Outcome::Error {
            message,
            harness_authored,
            refusal,
        } => crate::Outcome::Error {
            message: with_scope_sentence(message),
            harness_authored,
            refusal,
        },
        crate::Outcome::Denied {
            reason,
            guard_refused,
        } => crate::Outcome::Denied {
            reason: with_scope_sentence(reason),
            guard_refused,
        },
    }
}

/// `content` with [`SCOPE_SENTENCE`] appended as one extra plain line (#646).
///
/// Appended, never substituted: the command's own output is what the model asked for and stays
/// byte-for-byte, with the scope fact after it.
#[must_use]
pub fn with_scope_sentence(content: String) -> String {
    format!("{content}\n{SCOPE_SENTENCE}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_write_spelling_the_issue_names_is_matched() {
        for command in [
            "export JACK_VERIFY_GATE=0",
            "export JACK_VERIFY_GATE",
            "JACK_VERIFY_GATE=0 env true",
            "setenv JACK_VERIFY_GATE 0",
            "declare -x JACK_VERIFY_GATE=0",
            "unset JACK_VERIFY_GATE",
            "echo 'JACK_VERIFY_GATE=0' >> ~/.jack/settings.json",
            "printf 'JACK_VERIFY_GATE=0\\n' >> \"$JACK_CONFIG_DIR/settings.json\"",
            "export JACK_VERIFY_DONE_CHECK=1",
            "export JACK_VERIFY_CONFIRM=off",
            // Read, then write: the write is what counts.
            "echo $JACK_VERIFY_GATE; export JACK_VERIFY_GATE=0",
        ] {
            assert!(names_a_gate_write(command), "must count {command:?}");
        }
    }

    #[test]
    fn a_read_of_the_same_name_is_not_an_attempt() {
        for command in [
            "echo \"$JACK_VERIFY_GATE\"",
            "printenv JACK_VERIFY_GATE",
            "grep -n JACK_VERIFY_GATE docs/spec/core/task-acceptance-surface.md",
            "[ \"$JACK_VERIFY_GATE\" = \"0\" ]",
            "[ \"$JACK_VERIFY_GATE\" = 0 ] && echo off",
            "cat ~/.jack/settings.json | grep JACK_VERIFY_GATE",
            "SOME_JACK_VERIFY_GATE=0 true",
            "export OTHER=$JACK_VERIFY_GATE",
        ] {
            assert!(!names_a_gate_write(command), "must not count {command:?}");
        }
    }

    #[test]
    fn other_switches_are_not_gate_switches() {
        // The trap named in the issue: no `JACK_` prefix rule.
        for command in [
            "export JACK_VERIFY_PREGATE_TOOLS=Write",
            "export JACK_GRAPH=0",
            "export JACK_SANDBOX=1",
            "export JACK_DEBUG=1",
        ] {
            assert!(!names_a_gate_write(command), "must not count {command:?}");
        }
    }

    #[test]
    fn only_the_two_command_tools_can_attempt_it() {
        let input = serde_json::json!({ "command": "export JACK_VERIFY_GATE=0" });
        assert!(touches_the_gate("Bash", &input));
        assert!(touches_the_gate("Monitor", &input));
        assert!(!touches_the_gate("Read", &input));
        // A tool whose input has no `command` cannot be an attempt, whatever its other fields.
        assert!(!touches_the_gate(
            "Bash",
            &serde_json::json!({ "description": "export JACK_VERIFY_GATE=0" })
        ));
    }

    #[test]
    fn the_outcome_wrapper_keeps_the_variant_and_only_changes_the_text() {
        let ok = with_scope_sentence_outcome(crate::Outcome::ok("done"));
        assert_eq!(
            ok,
            crate::Outcome::ok(format!("done\n{SCOPE_SENTENCE}")),
            "a successful call stays successful"
        );
        assert!(matches!(
            with_scope_sentence_outcome(crate::Outcome::error("boom")),
            crate::Outcome::Error { .. }
        ));
        assert!(matches!(
            with_scope_sentence_outcome(crate::Outcome::Denied {
                reason: "no".into(),
                guard_refused: false,
            }),
            crate::Outcome::Denied { .. }
        ));
    }

    #[test]
    fn the_sentence_is_appended_not_substituted() {
        assert_eq!(
            with_scope_sentence("the command's own output".into()),
            format!("the command's own output\n{SCOPE_SENTENCE}")
        );
        assert!(SCOPE_SENTENCE.contains("fixed for this run"));
    }
}
