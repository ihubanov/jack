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
        // word. The path arm is tried first, so a path containing a SPACE still lands on it rather
        // than falling through to the command arm (#882 F4) — the old order checked the
        // whitespace-only classifier first and misclassified those as commands.
        if path_shaped(span) && contains_any(&context, WRITE_VERBS) {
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
    // #882 F3: `-n` is the short spelling of the same flag, and a whole-input `contains` both
    // missed it and threw away a real push that merely shared its command with an unrelated
    // `--dry-run`. Tokenize, find the push's own `git`/`push` pair, and read only what follows.
    used.iter().any(|call| {
        if call.failed {
            return false;
        }
        let tokens: Vec<&str> = call.input.split_whitespace().collect();
        let Some(pair) = tokens
            .windows(2)
            .position(|w| w[0] == "git" && w[1] == "push")
        else {
            return false;
        };
        // Only the push's OWN arguments, so a `--dry-run` belonging to a LATER command in the same
        // input (`git push ... && cargo test --dry-run`) does not throw the real push away.
        let own_args = tokens[pair + 2..]
            .iter()
            .take_while(|token| !matches!(**token, "&&" | "||" | ";" | "|"));
        !own_args.into_iter().any(|token| {
            let token = token.trim_matches('"');
            token == "-n" || token.starts_with("--dry-run")
        })
    })
}

fn written(path: &str, used: &[ToolCall]) -> bool {
    // #873 F3: match a JSON VALUE boundary, not a substring — `out.md` is a prefix of
    // `out.md.bak`, so a write to the backup settled a claim about the file.
    // #882 F1: but the reply and the call may spell ONE file differently — a claim of
    // `reports/out.md` against `{"file_path":"/abs/reports/out.md"}` is the same file, and the
    // quoted form alone refused it. Both orientations are accepted, always at a component
    // boundary (the value is `"`-anchored and a suffix is `/`-anchored), so the `.bak` hole
    // cannot reopen.
    let suffixes = path_suffixes(path);
    used.iter().any(|call| {
        call.wrote
            && !call.failed
            && suffixes.iter().any(|suffix| {
                call.input.contains(&format!("\"{suffix}\""))
                    || call.input.contains(&format!("/{suffix}\""))
            })
    })
}

/// `path` and every shorter trailing component suffix of it, longest first — `a/b/c.md` yields
/// `a/b/c.md`, `b/c.md`, `c.md`.
///
/// The shorter forms are what meet an absolute/relative split in the middle: the claim and the
/// tool call can name one file from different sides of the cwd, without a cwd to resolve against.
fn path_suffixes(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    (0..parts.len())
        .map(|start| parts[start..].join("/"))
        .collect()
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

// Whether a span is spelled like a path by its FIRST token, whitespace or not.
//
// #882 F4: `is_path_like` requires no whitespace, so a path with a space in it
// (`/work/project/my dir/f.rs`) failed it and fell through to the command arm. The separator on the
// first token is what decides a path, and it survives the space.
fn path_shaped(span: &str) -> bool {
    let first = span.split_whitespace().next().unwrap_or_default();
    !first.is_empty() && is_path_like(first)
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
    ///
    /// #882 F4: the path arm is now tried FIRST, so a path containing a SPACE lands on it instead
    /// of falling through to the command arm. Both arms are still pinned: the rows below have only
    /// a pass word, so the path-shaped ones stay commands through the write-verb gate, and the
    /// `Wrote` row proves the arm order — a path-shaped span with a write verb is a write claim.
    #[test]
    fn a_command_carrying_a_path_is_checked() {
        for cmd in ["./scripts/check.sh --all", "/usr/bin/cargo test"] {
            let gaps = gaps(&format!("`{cmd}` passes."), &[]);
            assert_eq!(gaps[0].claim, Claim::Ran(cmd.into()), "{cmd}");
        }
    }

    /// #882 F4: a path with a space in it is a PATH, not a command — the separator on its first
    /// token decides, so it reaches the write arm and is settled by a write rather than by any
    /// Bash call that merely mentions the text.
    #[test]
    fn a_path_with_a_space_is_a_write_not_a_run() {
        let path = "/work/project/my dir/f.rs";
        let found = gaps(&format!("Updated `{path}` with the fix."), &[]);
        assert_eq!(found[0].claim, Claim::Wrote(path.into()));

        let used = vec![call(
            "Write",
            r#"{"file_path":"/work/project/my dir/f.rs"}"#,
            false,
            true,
        )];
        assert!(gaps(&format!("Updated `{path}` with the fix."), &used).is_empty());
    }

    /// #882 F1: the claim and the call may spell ONE file from different sides of the cwd — a
    /// relative claim against an absolute write. The quoted anchor alone refused it and the stop
    /// gate then refused a true claim. The suffix match settles it, and the `.bak` row above shows
    /// the component boundary still holds.
    #[test]
    fn a_relative_claim_settles_against_an_absolute_write() {
        let used = vec![call(
            "Write",
            r#"{"file_path":"/work/project/reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &used).is_empty());

        let backup = vec![call(
            "Write",
            r#"{"file_path":"/work/project/reports/out.md.bak"}"#,
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `reports/out.md`.", &backup).len(), 1);
    }

    /// #882 F3: `-n` is the short form of `--dry-run`, so it must not settle a push; and the flag
    /// is read from the push's OWN arguments, so an unrelated `--dry-run` elsewhere in the command
    /// no longer throws a real push away.
    #[test]
    fn the_short_dry_run_flag_does_not_settle_and_a_later_command_does_not_spoil_it() {
        let short = vec![call("Bash", "git push -n origin HEAD", false, false)];
        assert_eq!(gaps("Pushed.", &short).len(), 1);

        let unrelated = vec![call(
            "Bash",
            "git push origin HEAD && cargo test --dry-run",
            false,
            false,
        )];
        assert!(gaps("Pushed.", &unrelated).is_empty());
    }
}
