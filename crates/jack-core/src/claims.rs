// #820 (cause A, the mechanical half): before a turn ends done, the stop gate checks the claims it
// can settle without asking a judge - a named run that exited 0, a named file that was written, a
// push that landed - and refuses the ending ONCE when the run's own call log does not show one.
//
// #820's evidence is operator sessions where the stop gate said ok and the operator's next turn
// named a concrete miss: a branch committed but unpushed, a red pipeline the gate called clean, a
// proof that had never been run. The subjective arm asserts "no confident failure" and lets them
// through, so the miss only surfaces a turn later.
//
// Generality (#824): nothing here knows a task, a prompt, a verifier or a benchmark. The claim
// vocabulary is the ordinary words a reply uses for a check it ran (passes, exited 0), a file it
// touched (wrote, created) and a push (pushed).
//
// Only a claim that is SPELLABLE is checked. A claim is taken only from a backtick-quoted token
// with a write or pass word around it, so the detector reads the shapes a reply really uses and
// stays silent on prose. A false positive costs one correction round and a false negative is the
// status quo, so every set here is deliberately narrow.

use std::collections::BTreeSet;

use crate::verify::ToolCall;

/// How many gaps one refusal names. Past this the message stops being actionable in one round.
pub const MAX_GAPS: usize = 4;

// Words that claim a file was written. Read in the context around a path-shaped token.
const WRITE_VERBS: &[&str] = &[
    "wrote", "written", "created", "saved", "updated", "edited", "appended", "added to",
];

// Words that claim a named command passed. Read in the same context.
const PASS_WORDS: &[&str] = &[
    "passes",
    "passed",
    "exited 0",
    "exit 0",
    "went green",
    "is green",
    "succeeded",
];

// Words that claim a push landed.
const PUSH_WORDS: &[&str] = &["pushed"];

/// One claim in the final message that the run's own call log can settle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    /// The reply says the work was pushed.
    Push,
    /// The reply says this path was written.
    Wrote(String),
    /// The reply says this command passed.
    Ran(String),
}

/// A claim the reply made and the log does not back. The model's next round is asked to close it.
/// `remedy` is the check itself, with no task knowledge in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    /// What the reply claimed.
    pub claim: Claim,
    /// The check that would settle it, in the model's own terms.
    pub remedy: String,
}

/// The claims in `reply` that `used` does not settle, in a stable order.
///
/// `used` is the RUN's log, not this turn's slice: a push or a write made earlier in the same run
/// still backs a claim made at its end, and the wider window is the direction that avoids refusing
/// a run which really did the work.
#[must_use]
pub fn gaps(reply: &str, used: &[ToolCall]) -> Vec<Gap> {
    let mut found: BTreeSet<Claim> = BTreeSet::new();
    if claims_push(reply) && !push_landed(used) {
        found.insert(Claim::Push);
    }
    for (start, end) in backticked(reply) {
        let span = &reply[start..end];
        let context = window(reply, start, end).to_ascii_lowercase();
        // A path-shaped token introduced by a write verb, or a command-shaped one carrying a pass
        // word. The two arms are exclusive, so a path is never also read as a command.
        if is_path_like(span) && contains_any(&context, WRITE_VERBS) {
            if !written(span, used) {
                found.insert(Claim::Wrote(span.to_string()));
            }
        } else if is_command_like(span) && contains_any(&context, PASS_WORDS) && !ran(span, used) {
            found.insert(Claim::Ran(span.to_string()));
        }
    }
    found
        .into_iter()
        .take(MAX_GAPS)
        .map(|claim| Gap {
            remedy: remedy_for(&claim),
            claim,
        })
        .collect()
}

/// The corrective message: per gap, the claim, that the log does not back it, and the two honest
/// exits - close it, or say plainly that it is still open and cannot be closed here.
#[must_use]
pub fn refusal(gaps: &[Gap]) -> String {
    let mut text = String::from(
        "Before this turn is accepted, back each completion claim with the check that settles it. \
         This run's own call log does not show them, so the reply is the only evidence there is:\n",
    );
    for gap in gaps {
        text.push_str("\n- ");
        text.push_str(&gap.remedy);
    }
    text.push_str(
        "\n\nClose them now, or state plainly which ones are still open and why they cannot be \
         closed here.",
    );
    text
}

fn remedy_for(claim: &Claim) -> String {
    match claim {
        Claim::Push => {
            "the reply says the work was pushed, but no successful `git push` ran in this \
                        run. Push it, or say plainly that the branch is still local."
                .to_string()
        }
        Claim::Wrote(path) => format!(
            "the reply says `{}` was written, but no call in this run changed it. Write it, or \
             correct the claim.",
            path
        ),
        Claim::Ran(command) => format!(
            "the reply says `{}` passed, but no successful call ran it in this run. Run it and \
             report the exit, or say plainly that it was not run.",
            command
        ),
    }
}

// Whether the reply claims a push, ignoring the NEGATED forms: "committed but not pushed" and
// "unpushed" both say the push has NOT happened, which is the honest admission, not the claim.
fn claims_push(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    PUSH_WORDS.iter().any(|word| {
        lower.match_indices(word).any(|(index, _)| {
            // #873 F2: `index` is a char boundary, but `index - 6` is a BYTE offset
            // that can land inside a multibyte char, so slicing there panics —
            // "✓✓✓ pushed" panicked the stop gate and took the turn end with it.
            // `lower[..index]` is always a boundary, so take the last 6 CHARS of it.
            let back: String = lower[..index].chars().rev().take(6).collect::<String>();
            let back: String = back.chars().rev().collect();
            // "unpushed": the letter straight before the stem is the `un`.
            !back.contains("not ") && !back.ends_with('n')
        })
    })
}

fn push_landed(used: &[ToolCall]) -> bool {
    // #873 F3: `--dry-run` reports a push that did not happen, so it must not settle it.
    used.iter().any(|call| {
        !call.failed && call.input.contains("git push") && !call.input.contains("--dry-run")
    })
}

fn written(path: &str, used: &[ToolCall]) -> bool {
    // #873 F3: match the JSON VALUE, not a substring — `out.md.bak` contains `out.md`, so a
    // write to the backup settled a claim about the file.
    let quoted = format!("\"{path}\"");
    used.iter()
        .any(|call| call.wrote && !call.failed && call.input.contains(&quoted))
}

fn ran(command: &str, used: &[ToolCall]) -> bool {
    let wanted = squash(command);
    !wanted.is_empty()
        && used
            .iter()
            .any(|call| !call.failed && squash(&call.input).contains(&wanted))
}

// Whitespace-normalise, so two spellings of one command compare equal.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

// Byte ranges of every backtick-quoted span. A backtick is ASCII, so the offsets are char
// boundaries and the slices are safe.
fn backticked(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut open: Option<usize> = None;
    for (index, byte) in text.bytes().enumerate() {
        if byte != b'`' {
            continue;
        }
        match open {
            None => open = Some(index + 1),
            Some(start) => {
                if index > start {
                    spans.push((start, index));
                }
                open = None;
            }
        }
    }
    spans
}

// The text CONTEXT_CHARS either side of a span, clamped to char boundaries. The write verb usually
// precedes its path and the pass word usually follows its command, so both sides are read.
fn window(text: &str, start: usize, end: usize) -> &str {
    const CONTEXT_CHARS: usize = 80;
    let mut low = start.saturating_sub(CONTEXT_CHARS);
    while !text.is_char_boundary(low) {
        low -= 1;
    }
    let mut high = (end + CONTEXT_CHARS).min(text.len());
    while !text.is_char_boundary(high) {
        high += 1;
    }
    &text[low..high]
}

// A token spelled like a filesystem path: no whitespace, and a separator or an extension.
fn is_path_like(span: &str) -> bool {
    !span.is_empty()
        && !span.contains(char::is_whitespace)
        && (span.contains('/') || span.contains('\\') || has_extension(span))
}

fn has_extension(span: &str) -> bool {
    span.rsplit(['/', '\\'])
        .next()
        .is_some_and(|base| !base.starts_with('.') && base.contains('.'))
}

// A token spelled like a command: whitespace-separated words.
//
// #873 F4: it must NOT also require the absence of a separator. A command that names a path —
// `./scripts/check.sh --all`, `/usr/bin/cargo test` — carries whitespace, so the path classifier
// (which requires none) did not take it either, and it was matched by neither arm: never checked,
// silently. Dropping the veto cannot steal a path from the arm above, because that arm needs a
// span with NO whitespace and this one requires whitespace.
fn is_command_like(span: &str) -> bool {
    span.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, input: &str, failed: bool, wrote: bool) -> ToolCall {
        ToolCall::new(name, failed, "ok")
            .with_input(input)
            .with_effect(0, wrote)
    }

    #[test]
    fn a_push_claim_with_no_push_call_is_a_gap() {
        let gaps = gaps("Done - the branch is pushed.", &[]);
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].claim, Claim::Push);
    }

    #[test]
    fn a_negated_push_is_the_admission_not_the_claim() {
        assert!(gaps("The fixes are committed but not pushed.", &[]).is_empty());
        assert!(gaps("The branch is unpushed.", &[]).is_empty());
    }

    #[test]
    fn a_push_call_settles_the_claim() {
        let used = vec![call("Bash", "git push origin HEAD", false, false)];
        assert!(gaps("Pushed.", &used).is_empty());
    }

    #[test]
    fn a_failed_push_does_not_settle_it() {
        let used = vec![call("Bash", "git push origin HEAD", true, false)];
        assert_eq!(gaps("Pushed.", &used).len(), 1);
    }

    #[test]
    fn a_named_file_the_log_never_wrote_is_a_gap() {
        let gaps = gaps("Wrote `reports/out.md` with the findings.", &[]);
        assert_eq!(gaps[0].claim, Claim::Wrote("reports/out.md".into()));
    }

    #[test]
    fn a_write_call_settles_it() {
        let used = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md` with the findings.", &used).is_empty());
    }

    #[test]
    fn a_read_of_the_file_does_not_settle_a_write_claim() {
        let used = vec![call(
            "Read",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            false,
        )];
        assert_eq!(gaps("Wrote `reports/out.md`.", &used).len(), 1);
    }

    #[test]
    fn a_named_command_that_never_ran_is_a_gap() {
        let gaps = gaps("`clippy --all-targets` passes on the box.", &[]);
        assert_eq!(gaps[0].claim, Claim::Ran("clippy --all-targets".into()));
    }

    #[test]
    fn a_matching_successful_call_settles_it_ignoring_spacing() {
        let used = vec![call("Bash", "clippy  --all-targets", false, false)];
        assert!(gaps("`clippy --all-targets` passes on the box.", &used).is_empty());
    }

    #[test]
    fn prose_without_backticks_or_claims_is_silent() {
        assert!(gaps("Everything looks fine to me.", &[]).is_empty());
    }

    /// #873 F2 (security review of #867, MEDIUM): the 6-byte look-back sliced MID-CHARACTER.
    ///
    /// `match_indices` yields byte offsets and `index - 6` was only clamped at zero, so a multibyte
    /// char in the six bytes before `pushed` put the slice boundary inside it and panicked — a
    /// panic in the stop gate takes the turn end with it. Banners are exactly the shape that does
    /// this, and the negation control keeps the rule working through the same path.
    #[test]
    fn a_multibyte_banner_does_not_panic_the_push_claim() {
        assert!(claims_push("✓✓✓ pushed."));
        assert!(claims_push("✓✓✓ pushed all three commits."));
        assert!(!claims_push("✓✓✓ unpushed."));
        assert!(!claims_push("the work is committed but not pushed."));
    }

    /// #873 F3: a `--dry-run` push reports a push that did not happen, so it must not settle.
    #[test]
    fn a_dry_run_push_does_not_settle_the_claim() {
        let used = vec![call("Bash", "git push --dry-run origin HEAD", false, false)];
        assert_eq!(gaps("Pushed.", &used).len(), 1);
    }

    /// #873 F3: `out.md` is a prefix of `out.md.bak`, so substring containment let a write to the
    /// BACKUP settle a claim about the file. The value match is exact; the control shows a write to
    /// the file itself still settles it.
    #[test]
    fn a_write_to_a_prefix_sibling_does_not_settle_the_claim() {
        let sibling = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md.bak"}"#,
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `reports/out.md`.", &sibling).len(), 1);
        let own = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &own).is_empty());
    }

    /// #873 F4: a command carrying a path was matched by NEITHER classifier — the path arm needs a
    /// span with no whitespace and the command arm vetoed any separator — so it was silently never
    /// checked. Pinned in both spellings.
    #[test]
    fn a_command_carrying_a_path_is_checked() {
        for cmd in ["./scripts/check.sh --all", "/usr/bin/cargo test"] {
            let gaps = gaps(&format!("`{cmd}` passes."), &[]);
            assert_eq!(gaps[0].claim, Claim::Ran(cmd.into()), "{cmd}");
        }
    }
}
