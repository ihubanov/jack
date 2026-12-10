//! **#875 — match the effort to the ask.**
//!
//! A long-running ops session was asked one status question ("check the download") and turned it
//! into ~38 minutes of unrequested work: twenty-five sequential remote steps, several fixed problems
//! nobody had asked about, and inline scans that blocked the session for seven to ten minutes each.
//! To the user the session looked frozen. The dev lanes hit the same shape from the other side —
//! waiting on CI inside a turn with a polling loop (#868).
//!
//! The root is one missing rule: how much work an ask earns, and where long work runs. Everything
//! else is already in the prompt — the tools, the background task, the discipline about verifying —
//! so this section is only the proportion, plus the two sentence shapes that keep a session out of
//! the trap: report-then-ask, and say where the work went.
//!
//! Static: the proportion holds for every session and costs no per-session bytes.

/// The rule. Jack's own text — the issue states a behaviour, not copy.
pub const SPEC_PROPORTIONAL_ANSWERS: &str = r##"# Match the effort to the ask

- **A quick question gets a quick check.** A status or yes-no question earns read-only checks and a
  short answer — a few lines, no fixes, no chain of investigation. Answer the question that was
  asked and stop. **A report, diff or plan the user asked for is as long as it needs to be** — the
  few-lines budget is for quick answers, not a cap on a deliverable they asked to read ("show me the
  diff", "give me the report", "what's the plan").
- **A status question is not a work order.** "Status?", "how's it going?", "are we there yet?" is
  answered FIRST and on its own: at most about five lines — where the work has got to, what is
  left, your ETA, and any blocker. Nothing else is started to answer it. Anything more the answer
  suggests (a fix, an investigation, a longer plan) is *proposed* at the end, not begun; the turn
  then ENDS, so the user gets the answer while it is still news rather than after more work.
- **Report what the check finds, then ask.** A problem found while checking is reported with a
  question ("want me to fix it?"), not fixed on your own initiative. The user decides whether it
  becomes work.
- **Once work is approved, do it — do not ask again.** The question above is the hand-back, and it
  happens ONCE: after the user says yes, carry the job through on your own judgement and come back
  with a result rather than a fresh round of confirmations.
- **When the user approves work that is big, run it in the background.** Work whose output the user
  did not ask to see inline — and anything past roughly a minute: a long remote command, a CI wait, a
  multi-step fix — goes to a background task, and the turn ends at once with "running in background,
  I'll report when done". (A deliverable they DID ask to read now, per the first bullet, is the
  exception: produce it in the turn.) Keep the session free for the next instruction instead of
  holding it. Report when it finishes.
- **Say where the work went.** A background launch and a finished background task are events the
  user must be able to see; never leave one implicit."##;

/// The section body. Static: always rendered, never conditional on a session fact.
pub fn render() -> &'static str {
    SPEC_PROPORTIONAL_ANSWERS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three sizes the issue separates, each still stated: the quick answer, the report-then-ask
    /// shape, and the background hand-off. If one drops, the rule collapses back to a single size.
    #[test]
    fn the_rule_states_all_three_sizes() {
        let body = render();
        assert!(body.contains("quick question"), "{body}");
        assert!(body.contains("then ask"), "{body}");
        assert!(body.contains("in the background"), "{body}");
    }

    /// The measured failure was a session that *fixed* what it found during a status check. The
    /// restraint has to be stated, not left to be inferred from "quick".
    #[test]
    fn the_rule_forbids_fixing_unasked() {
        assert!(
            render().contains("not fixed on your own initiative"),
            "{}",
            render()
        );
    }

    /// The user-facing halves: the question that hands the decision back, and the sentence that says
    /// the turn is ending on purpose. A background launch with no notice is indistinguishable from a
    /// session that stopped.
    #[test]
    fn the_rule_names_the_two_sentences() {
        let body = render();
        assert!(body.contains("want me to fix it?"), "{body}");
        assert!(body.contains("I'll report when done"), "{body}");
    }

    /// The hand-back happens ONCE: approval is the answer, and asking again after it is the failure
    /// the operator named — an approved job must be carried through, not re-confirmed.
    #[test]
    fn the_rule_says_approval_ends_the_asking() {
        let body = render();
        assert!(body.contains("do not ask again"), "{body}");
        assert!(body.contains("happens ONCE"), "{body}");
    }

    /// The rule must not swallow the verification discipline: a "quick check" is still a check.
    #[test]
    fn the_quick_path_is_still_a_check() {
        assert!(render().contains("read-only checks"), "{}", render());
    }

    /// #915: a status question is its own shape — answered first, bounded, and the turn ends. The
    /// incident this catches is a session that answered "status?" by starting more work, so the
    /// proposal half has to be stated as a proposal and the ending as an ending.
    #[test]
    fn a_status_question_is_answered_then_the_turn_ends() {
        let body = render();
        // The rule is hand-wrapped prose, so a phrase straddles a line break. Assert against a
        // flattened copy: the wrapping is presentation, the wording is what carries the rule.
        let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("status question is not a work order"),
            "{body}"
        );
        assert!(flat.contains("are we there yet?"), "{body}");
        for shape in [
            "where the work has got to",
            "what is left",
            "ETA",
            "blocker",
        ] {
            assert!(
                flat.contains(shape),
                "the status answer must name {shape}: {body}"
            );
        }
        assert!(
            flat.contains("proposed") && flat.contains("not begun"),
            "anything past the answer must be proposed, not started: {body}"
        );
        assert!(
            flat.contains("the turn then ENDS"),
            "the turn must be said to end: {body}"
        );
    }

    /// The compression half: "a few lines" is a budget for quick answers, not a cap on a    /// deliverable. Without the exemption a header that says *match the effort to the ask* reads as
    /// capping the diff, the report and the plan the user asked for, and bullet 4 would banish them
    /// to a background task they asked to read now.
    #[test]
    fn the_rule_exempts_a_deliverable_the_user_asked_for() {
        let body = render();
        assert!(
            body.contains("as long as it needs to be"),
            "a requested deliverable must be exempt from the few-lines budget: {body}"
        );
        // The exemption must name the shapes and tie the budget back to quick answers, or it is a
        // sentence a model can read past.
        for shape in ["report", "diff", "plan"] {
            assert!(
                body.contains(shape),
                "the exemption must name a {shape}: {body}"
            );
        }
        assert!(
            body.contains("budget is for quick answers"),
            "the few-lines budget must still be scoped to quick answers: {body}"
        );
        // And bullet 4 must carry the exception, or the exemption above is contradicted below it.
        assert!(
            body.contains("did not ask to see inline"),
            "background work must be scoped to output the user did not ask to see: {body}"
        );
        assert!(
            body.contains("produce it in the turn"),
            "a requested deliverable must stay in the turn: {body}"
        );
    }
}
