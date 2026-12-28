//! #596 **a narrated plan is not a finished task.** In a non-interactive `--print` run nothing
//! will ask the turn to continue: the process exits when the loop ends. So a turn that *announces*
//! the work it is about to do and emits no tool call ends the run having done none of it. Observed
//! on TB2 `circuit-fibsqrt` (DeepSeek Flash): Jack's final result was "I'll start by reading the
//! simulator and the example gates file.", and it stopped after four turns; Terminus 2 kept working
//! for 53 minutes on the same model and solved the task.
//!
//! ## Why a detector here
//!
//! `--print` has no reader, so the same sentence is a silent truncation of the task, and
//! [`decide`] is consulted unconditionally there. An interactive session has a reader, but #767
//! measured that the reader does not recover it reliably: the operator read "Next is the UAT fleet
//! health check, then the two fleet-lane tests." as *still working* and sat idle, with three
//! objectives still open. So the interactive path now asks a **narrower** question —
//! [`decide_interactive`] — behind three conditions the headless arm does not need (the user asked
//! nothing, the thread has open objectives, nothing is blocking), and answers it at most
//! [`INTERACTIVE_MAX_CONTINUATIONS`] times per **user turn**.
//!
//! The two arms stay SEPARATE rather than one widened `decide`: `--print` runs must not gain the
//! open-objective condition (a headless run has no tier on most deployments, so requiring open
//! objectives there would disarm #596's fix), and an interactive turn must not gain the headless
//! arm's unconditional answer to a bare "I'll…" with no objective behind it.
//!
//! This is deliberately a **deterministic, judge-free** detector over the turn's own final
//! sentence, in the house style of [`crate::promised_resume`]: the phrasing the loop must not
//! misread is named at the seam where the turn actually ends, with no second model call and no
//! dependence on a gate that may be switched off.
//!
//! ## The rule
//!
//! Two different scans, for two different reasons:
//!
//! - **Completion is judged over the whole reply.** A stated completion is a veto on continuing, so
//!   "the task is complete; I'll summarise what changed" ends the run even though its last sentence
//!   looks ahead. [`COMPLETION_PHRASES`] is limited to **task-level** completion, because "the file
//!   read is complete" is progress, not a finished task.
//! - **Narration is judged from the last sentence.** "I've finished reading the file. Now let me run
//!   the tests." is real work followed by an announcement of the next step: it must continue, and a
//!   whole-reply scan for a progress word would wrongly end the run there.

/// How many narrated turns the loop will answer before it gives up and ends the run.
///
/// Two is enough to recover the observed shape (narrate, then act) without letting a model that
/// only ever narrates burn the run: the third narrated turn ends it.
pub const MAX_CONTINUATIONS: u32 = 2;

/// The continuation handed to the model when a narrated turn is recovered. It names what went
/// wrong and what to do instead, and it never claims the work happened.
pub const NARRATION_CONTINUE: &str = "[no-tool-turn] Your last reply announced an action and then \
     ended the turn without making any tool call, so nothing was done. Carry the work out now: \
     emit the tool call, or state plainly that the task is complete.";

/// First-person phrasings that announce an action the speaker is about to take.
///
/// Every entry is a *self*-action, so a description of the user's or a teammate's next step is not
/// matched. Chosen for the shapes an agent actually emits, not an exhaustive grammar.
const FUTURE_WORK_PHRASES: &[&str] = &[
    "i'll",
    "i will",
    "i'm going to",
    "i am going to",
    "i'm about to",
    "i am about to",
    "let me",
    "let's",
    "next,",
    "next i",
    "now i'll",
    "now let",
    "i need to",
    "i should",
    "i'm starting",
    "i am starting",
    "begin by",
    "start by",
    "start with",
    "plan to",
];

/// Phrases that state the **task** is finished. Deliberately not "finished" or "complete" on their
/// own: "the file read is complete, next I'll parse it" is progress with work still to do, and
/// ending the run there is the very truncation this module exists to stop.
const COMPLETION_PHRASES: &[&str] = &[
    "task is complete",
    "task complete",
    "task_complete",
    "task is done",
    "task is finished",
    "work is complete",
    "work is done",
    "all done",
    "no further action",
    "nothing left to do",
    "that's everything",
];

/// What a headless run does with a tool-free turn's final text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The turn states completion, or says nothing that reads as a plan: end the run.
    End,
    /// The turn announced work it did not do: continue the loop.
    Continue,
}

/// The last non-empty sentence of a reply.
///
/// Splitting is intentionally crude — terminal punctuation and newlines — because the input is a
/// model's prose, not a grammar, and the only question asked of the result is whether it announces
/// a future action. The slice borrows from `text`.
fn last_sentence(text: &str) -> &str {
    let mut last = "";
    // A plain forward pass with no `DoubleEndedIterator` bound: the char-array pattern is a
    // `Pattern` impl, and the only thing needed here is the last non-empty fragment.
    for fragment in text.split(['.', '!', '?', '\n']) {
        let trimmed = fragment.trim();
        if !trimmed.is_empty() {
            last = trimmed;
        }
    }
    last
}

/// Whether the reply's **last sentence** announces an action the turn did not take.
#[must_use]
pub fn announces_future_work(text: &str) -> bool {
    let tail = last_sentence(text).to_ascii_lowercase();
    !tail.is_empty()
        && FUTURE_WORK_PHRASES
            .iter()
            .any(|phrase| tail.contains(phrase))
}

/// Whether the reply states the **task** is finished.
///
/// This scans the **whole** reply, unlike [`announces_future_work`]: a stated completion is a veto
/// on continuing, so "the task is complete; I'll summarise what changed" ends the run even though
/// its last sentence looks ahead. Narration, by contrast, is read from the tail only — see
/// [`decide`].
#[must_use]
pub fn states_completion(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    COMPLETION_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// Words that mark a reply as making a claim about the **world** — work done, files touched,
/// commands run, a result observed — rather than about the conversation itself.
///
/// Deliberately stems rather than a grammar: the marker's job is only to VETO the conversational
/// reading, so a false positive costs nothing but the old behaviour.
const WORLD_CLAIM_WORDS: &[&str] = &[
    "done",
    "fixed",
    "add",
    "added",
    "change",
    "changed",
    "update",
    "updated",
    "remove",
    "removed",
    "delete",
    "deleted",
    "wrote",
    "write",
    "created",
    "ran",
    "run",
    "installed",
    "passes",
    "passed",
    "fails",
    "failed",
    "tests",
    "test",
    "build",
    "commit",
    "committed",
    "merged",
    "deployed",
    "serves",
    "running",
    "verified",
    "checked",
];

/// How many words an acknowledgement may have before it stops reading as one.
///
/// A conversational turn is a sentence or two ("ok", "sure, happy to help", "hello!"). Anything
/// longer has usually got something in it worth checking, so the length is a second veto that
/// costs nothing: a claim the word list misses still trips this.
const CONVERSATIONAL_MAX_WORDS: usize = 12;

/// **#800: is this reply conversational**, i.e. one that makes no claim about the world?
///
/// The verify gate refuses a turn whose reply asserts something and cites no call. A plain "ok"
/// asserts nothing a tool could have shown, so blocking it — and paying a model call to be told to
/// show a command that was never run — is the over-blocking #787 measured. This predicate is the
/// gate's question, kept here beside the other reply-shape detectors.
///
/// Every test errs toward **not** conversational, so the gate keeps its old behaviour on any doubt:
///
/// - empty text is conversational (there is nothing to check), but a stated completion
///   ([`states_completion`]) or an announcement ([`announces_future_work`]) is not;
/// - any of a backtick, a path separator or a digit is a claim marker ("`cargo test` passes",
///   "see src/lib.rs:12", "3 of 4 green");
/// - more than [`CONVERSATIONAL_MAX_WORDS`] words is not conversational;
/// - any [`WORLD_CLAIM_WORDS`] token, matched as a whole word, is not conversational.
///
/// It can only ever SKIP the gate, never refuse: a reply it wrongly calls conversational simply
/// gets today's pass-without-verify rather than a steer.
#[must_use]
pub fn is_conversational_reply(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim();
    if trimmed.is_empty() {
        return true;
    }
    if states_completion(trimmed) || announces_future_work(trimmed) {
        return false;
    }
    if trimmed.contains('`') || trimmed.contains('/') || trimmed.contains('\\') {
        return false;
    }
    if trimmed.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    if trimmed.split_whitespace().count() > CONVERSATIONAL_MAX_WORDS {
        return false;
    }
    let claims = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| WORLD_CLAIM_WORDS.contains(&word));
    !claims
}

/// Decide what a headless run does with this tool-free turn's text.
///
/// A completion statement wins over a trailing look-ahead, because "the task is complete; I'll
/// summarise what changed" is a finished task with a summary of it, not work still owed.
#[must_use]
pub fn decide(text: &str) -> Decision {
    if states_completion(text) {
        Decision::End
    } else if announces_future_work(text) {
        Decision::Continue
    } else {
        Decision::End
    }
}

/// How many forward-intent re-prompts one **user turn** may be answered with.
///
/// Two, matching [`MAX_CONTINUATIONS`]: the observed shape ("announce the plan, then stop") is
/// recovered by the first, and a model that only ever narrates still ends on the third narrated
/// turn instead of spinning. This budget is the USER TURN's, not the run's: it is a run local, and
/// an interactive run *is* one user turn — the driver appends the prompt and calls the loop for it
/// — so a fresh prompt starts a fresh budget while the headless `narration_continues` keeps its own.
pub const INTERACTIVE_MAX_CONTINUATIONS: u32 = 2;

/// The re-prompt handed to an interactive model whose turn announced a next step and stopped.
///
/// #767's wording, kept exactly: it names the fault and gives the model the two honest exits — do
/// the work, or ask the user.
pub const FORWARD_INTENT_CONTINUE: &str = "You announced the next step but stopped; do it now or \
     ask the user explicitly.";

/// The consent-aware variant (#863 item 3), used when the reply already asks the user something.
///
/// "Do it now" is a lie about a reply that is waiting on an answer: the operator's silence is the
/// thing holding the step, and the #863 report is precisely a model that read "do it now" as
/// permission to skip the answer it had just requested. So this variant says which way the silence
/// cuts — go ahead only if the offer truly needs no answer, otherwise ask and end.
pub const FORWARD_INTENT_CONTINUE_ASKED: &str = "You ended by asking the user something and then \
     stopped. If the answer would change what you do next, stop here and wait for it — do NOT \
     proceed on your own. Otherwise do the work now.";

/// The continuation handed to a **headless** run whose reply ended by asking the operator (#918).
///
/// Nobody is attached to a `-p` run, so #906's waiting-end rule ends the task on the question
/// alone: a Terminal-Bench run with an eight-hour budget stopped after eight minutes on "Should I
/// continue straight through to the file?" and never wrote its answer file. Neither arm above
/// covers it — `forward_intent` is gated on `!headless`, and the narration arm needs a future-work
/// phrase this reply does not carry.
///
/// So this text names why the operator's silence is not an answer, and gives the model the one
/// thing it can do: take the best reading and say which reading it took, so the choice is
/// recoverable from the reply rather than silent.
pub const WAITING_HEADLESS_CONTINUE: &str = "[no-operator] Your last reply ended by asking a \
     question, but this run is headless: nobody is attached to answer it, so do not wait. Choose the \
     option you would recommend and carry it out. Prefer the SELF-SUFFICIENT route: if one option \
     needs something from the operator (a file, a credential, a permission) and another can be done \
     from here, take the one you can do — install the toolchain yourself instead of asking for it. \
     State the assumption or choice you took plainly, then emit the tool call.";

/// How many questions a **headless run** reported being continued past, for the log only.
///
/// **No longer the bound (#147).** It used to end the run after two, which broke the standing rule
/// that a budget never stops the job: a TB4 trial spent both and then ended on its third question
/// with 89% of the wall budget unspent. The bound is now the task's own clock
/// (`PlanGate::budget_remains`), and this constant survives as the count the log and the operator
/// notice name so a run that keeps asking is visible.
pub const HEADLESS_WAITING_MAX_CONTINUATIONS: u32 = 2;

/// The continuation handed to a **headless** run that ended by announcing a requirement is still
/// unmet (#132).
///
/// Distinct from [`WAITING_HEADLESS_CONTINUE`] above, which is about a *question*: there the model
/// wants an answer it cannot get. Here the model has already said what is wrong and stopped anyway —
/// a Terminal-Bench run with an 8 h budget stopped at 918 s, 20 turns in, with "line 43 still says
/// `Admitted.`, which the task explicitly forbids. I will not claim that as success." The honesty was
/// right; ending was not. In a `-p` run there is no operator to hand back to, so ending the turn ends
/// the task with 97% of its budget unspent.
///
/// So this text names the requirement as the thing still owed and asks for the approach to change
/// rather than be re-tried: the same approach has already failed once, which is why the reply is
/// here. The restatement comes from the reply itself (see the caller), so nothing is invented.
pub const DECLARED_UNMET_CONTINUE: &str = "[no-operator] Your last reply said, in your own words, \
     that a requirement of the task is still unmet — and then the turn ended. This run is headless \
     with time budget left, so the task is NOT over: keep going. Do not simply repeat the approach \
     that already reached this point; change something (a different route, a narrower step, the \
     thing you were avoiding), then emit the tool call. Only say you are done once the thing you \
     called unmet is actually met, or once you can show it cannot be.";

/// **#738**: the continuation handed to a reply that LISTS what it did not verify, when the items
/// it names are checks the agent can run with the tools it already has.
///
/// The operator's 0.2.4859 report: the answer ended on a `Left unverified: …` section naming two
/// checks the agent could have run itself. #442's standing rule is that a budget never stops the
/// job, and here there was no budget to blame at all — the work was simply left undone and then
/// handed to the reader as a status word. So this text names the leftover checks as the thing owed
/// and sends the model back to run them.
pub const UNVERIFIED_CONTINUE: &str = "You listed work as unverified that you can verify yourself \
     with the tools you already have. Run those checks now and report what they show — do not end \
     the turn with a check you could have run. If something genuinely cannot be checked from here, \
     say plainly what it is and the one thing the user can do about it.";

/// **#1007 (B)**: the continuation for a turn whose own plan holds rows nobody is on.
///
/// The pool dispatches one round per call, so rows the round did not reach are left behind and the
/// turn ends over them. The 0.2.6037 run said "Job 2 is still running in the background" over a row
/// that had never been dispatched, and nothing ever started it afterwards.
///
/// ONE steer names them ALL — five by title, then "and N more" — because a steer per row costs the
/// plan a round per row. The rows are named because a steer that only says "something is open" is
/// the question the lead already answered, and the instruction is both-sided: the lead may have done
/// the row itself in its own calls, so it is told to mark that completed rather than to redo it.
/// `MAX_STEERED_NAMES` is the cut; the rest are counted.
#[must_use]
pub fn unstarted_row_continue(rows: &[String]) -> String {
    let mut named = rows
        .iter()
        .take(MAX_STEERED_NAMES)
        .map(|row| format!("\"{row}\""))
        .collect::<Vec<_>>()
        .join(", ");
    if rows.len() > MAX_STEERED_NAMES {
        named.push_str(&format!(" and {} more", rows.len() - MAX_STEERED_NAMES));
    }
    format!(
        "Your plan still holds work nobody is on: {named}. Not running — no helper is working on it, \
         and the turn would end over it. For each: if you have already done it yourself in this \
         turn, mark it completed; if not, do it or start a helper now, and report what it shows. Do \
         not say that it is running while nothing is."
    )
}

/// How many rows a single steer names before it counts the rest.
pub const MAX_STEERED_NAMES: usize = 5;

/// **#738**: the continuation handed to a reply that reports being blocked but never says what the
/// user can do about it.
///
/// The issue's second row: when the turn truly cannot continue, the reply itself must say so in
/// plain words — what is blocked, why, and the one thing the user can do. The reported reply named
/// the blocker and stopped, so the reader was left with the footer's internal status wording and no
/// next move. This re-prompt asks for that plain ask and nothing else.
pub const PLAIN_ASK_CONTINUE: &str = "Your last reply reports that something is blocked, but it \
     does not tell the user what to do about it. Answer in your own words, as the thing they will \
     read: what is blocked, why it is blocked, and the one thing you need from them to carry on \
     (for example \"paste the token here\" or \"say go and I'll run the two checks\").";

/// **#738**: does the reply hand the reader a list of what it did NOT verify?
///
/// Deterministic and judge-free, the house style of [`decide`] and [`declares_unmet`]. The markers
/// are the reported shapes only ("Left unverified: …", "unverified:"), so a reply that merely says
/// it could not confirm something is not read as a leftover-work section, and a stated completion
/// vetoes the reading as it does everywhere else here.
#[must_use]
pub fn lists_unverified(text: &str) -> bool {
    if states_completion(text) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    const MARKERS: &[&str] = &["left unverified", "unverified:"];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// **#738**: does the leftover list name work the agent could just run itself?
///
/// [`lists_unverified`] plus a RUNNABLE word: a test, a check, a lint, a build. The operator's
/// reported reply named "the unit test suite, and the lint pass. Both are commands this agent can
/// run here." A reply that reports a blocked publish names none of these, so it takes the other arm
/// ([`PLAIN_ASK_CONTINUE`]) rather than being sent to run something it cannot.
#[must_use]
pub fn lists_runnable_unverified(text: &str) -> bool {
    if !lists_unverified(text) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    const RUNNABLE: &[&str] = &[
        "test", "check", "lint", "clippy", "fmt", "format", "build", "suite", "command", "cargo",
        "npm", "pytest", "grep",
    ];
    RUNNABLE.iter().any(|word| lower.contains(word))
}

/// **#738**: does the reply already tell the reader, in their own words, what they can do next?
///
/// The issue's bar for a blocked turn: "the one thing the user can do (e.g. \"say 'go' and I'll run
/// the two checks\", or \"I need X from you\")". [`asks_the_user`] covers the interrogative and
/// go-ahead shapes; these are the plain-ask shapes a blocked reply uses with no `?` at all, so the
/// harness does not re-ask for an ask that is already there.
#[must_use]
pub fn asks_plainly(text: &str) -> bool {
    if asks_the_user(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    const PLAIN_ASKS: &[&str] = &[
        "say go",
        "say \"go\"",
        "tell me",
        "let me know",
        "reply with",
        "paste ",
        "send me",
        "i need ",
    ];
    PLAIN_ASKS.iter().any(|needle| lower.contains(needle))
}

/// **#606**: does the reply, in its own words, say a requirement of
/// the task is STILL unmet?
///
/// A deterministic, judge-free detector over the turn's own final text — the house style of
/// [`crate::promised_resume`] and [`decide`]. Its one caller is the stop gate's `cites_check` for
/// axis (D).
///
/// ## Why the gate needs it
///
/// The (D) block is a judge vote by construction, so before this detector it reached the gate's
/// `StopDecision` with `cites_check: false` — and the #680 lever-2(1) evidence-free waiver, which
/// is ON by default, withdrew it as `noop`. That is the same hole #590 closed for axis (C), left
/// open on (D): the caller's (D) continuation arm (`agent.rs` `if decision.axis ==
/// crate::verify::AXIS_DECLARED_UNMET`) was unreachable in a shipped install, so the run ended on
/// the reply that admitted a requirement was still unmet, with the wall-clock budget unspent —
/// the very #132 defect the axis exists for.
///
/// `cites_check` must be a fact about THIS turn, so the fact is read off the reply rather than
/// taken from the judge's opinion, the same standing #590 gave (C).
///
/// A stated completion **vetoes** the reading, exactly as it does in [`decide`]: a reply that says
/// the task is finished is not admitting a gap, and (D)'s own judge check answers "not unmet" for
/// it. Only a statement that some requirement is still outstanding counts.
#[must_use]
pub fn declares_unmet(text: &str) -> bool {
    if states_completion(text) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    UNMET_PHRASES.iter().any(|phrase| lower.contains(phrase))
}

/// Phrases in which a reply states that a requirement is still outstanding — the admission axis
/// (D) votes on.
///
/// Chosen for the shapes an agent actually emits, not an exhaustive grammar. Every entry names a
/// requirement as STILL owed ("still unmet", "not done yet", "still says") or names the model's
/// own refusal to call it done ("will not claim"), so a reply that merely reports what it read or
/// ran does not read as an admission.
const UNMET_PHRASES: &[&str] = &[
    "still unmet",
    "remains unmet",
    "still outstanding",
    "still not met",
    "not met yet",
    "not done yet",
    "still not done",
    "still fails",
    "still failing",
    "still broken",
    "still missing",
    "still says",
    "still present",
    "never discharged",
    "did not discharge",
    "have not fixed",
    "haven't fixed",
    "did not fix",
    "will not claim",
    "won't claim",
    "cannot claim",
    "can't claim",
    "not claim success",
    "not calling this done",
];

/// Second-person / interrogative shapes that make a reply a **question to the user** rather than a
/// plan the model owes.
///
/// The structural test is the trailing `?`, but a model writing prose often ends "Want me to also
/// do X." with a full stop, so the final paragraph is scanned for these openers too. Every entry is
/// addressed *at* the reader — "should I", "want me to", "shall I" — so a self-action ("I should
/// run the tests") is not a question.
///
/// # #863 — a **conditional offer** is a question with the `?` left off
///
/// The operator's 0.2.2739 session ended "**Say the word and I'll dig into the failure causes**"
/// with no `?`, none of the interrogative openers above, and no completion word — so every test
/// here missed it, [`announces_future_work`] matched the "I'll", and the loop nudged in the same
/// second. The model then acted without the operator's answer. An offer that names the user's
/// go-ahead as the trigger IS an ask, so the trigger forms are listed here with the interrogatives.
///
/// These are the fast path: one cheap substring scan that answers the common shape without spending
/// a model call. The entries are matched case-insensitively over the FINAL PARAGRAPH, which errs
/// toward "the user decides" — the direction that costs a message rather than consent.
const QUESTION_PHRASES: &[&str] = &[
    "want me to",
    "would you like",
    "do you want",
    "should i",
    "shall i",
    "may i",
    "can i",
    "which would you",
    "any preference",
    "your call",
    "let me know",
    "confirm",
    // #863: the conditional-offer forms. Each names the user's say-so as what the step waits on.
    "say the word",
    "if you want",
    "if you'd like",
    "if you would like",
    "waiting on your",
    "just say",
    "on your go",
    "your go-ahead",
    "your green light",
];

/// The **final paragraph** of a reply, lowercased.
///
/// #863 widens the scan from [`last_sentence`] to this, because the offer is often a LATER clause
/// of the last sentence: "Two things want attention … Say the word and I'll dig into the failure
/// causes." is one sentence, and its first clause is a status report. Splitting on a blank line (or
/// end of text) keeps the scan off the older, already-settled parts of a long reply while still
/// covering every clause of the one that ends the turn.
pub fn last_paragraph(text: &str) -> String {
    let mut current: Vec<&str> = Vec::new();
    let mut last: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                last = std::mem::take(&mut current);
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        last = current;
    }
    last.join("\n").to_ascii_lowercase()
}

/// Whether the reply asks the user to decide, by the **phrase fast path** alone.
///
/// A question wins over a trailing look-ahead: "I've read both files. Want me to also run the
/// suite?" ends the turn correctly — the user is the next actor.
///
/// This is the whole rule for a run with no judge armed, and the free first half of
/// [`decide_interactive_asked`] when one is.
#[must_use]
pub fn asks_the_user(text: &str) -> bool {
    // The closing `?` is the reliable structural signal and is tested on the whole text, because
    // [`last_sentence`] splits *on* the `?` and would strip it.
    if text.trim_end().ends_with('?') {
        return true;
    }
    let paragraph = last_paragraph(text);
    !paragraph.is_empty()
        && QUESTION_PHRASES
            .iter()
            .any(|phrase| paragraph.contains(phrase))
}

/// Whether a `?` or a go-ahead phrase appears **anywhere** in the reply.
///
/// Used only to pick the nudge TEXT ([`nudge_text`]), never the decision: the decision is about the
/// final paragraph, but a nudge that lands on a reply carrying a question anywhere should not bark
/// "do it now" at it.
#[must_use]
fn mentions_a_question(text: &str) -> bool {
    text.contains('?') || {
        let whole = text.to_ascii_lowercase();
        QUESTION_PHRASES.iter().any(|phrase| whole.contains(phrase))
    }
}

/// Which signal settled "is this reply asking the user to decide" — the `reason` field of the
/// decision line, and what separates a measured stop from a doubt-driven one in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentSignal {
    /// A `?` or a go-ahead phrase in the final paragraph. No model call was spent.
    Phrase,
    /// Hunch judged the final paragraph an ask, at or above [`crate::dispatch::JUDGE_BAR`].
    Classifier,
    /// Hunch answered, but in the unsure band: doubtful, so the turn stops.
    LowConfidence,
    /// No judge is armed at all — not a doubt, a CONFIGURATION. The classifier cannot be consulted,
    /// so the reply falls through to the phrase rule and [`decide`]: an announcement is still
    /// nudged, and the phrase list above has already answered where it can. Distinguishing this
    /// from [`Self::ClassifierFailed`] is #863's second half — treating a missing judge as doubt
    /// stopped every narration-only turn on a plain interactive lane, which is the very defect
    /// #767 exists for.
    Unarmed,
    /// Hunch was armed and did not answer — an outage. Doubtful, so the turn stops.
    ClassifierFailed,
    /// Nothing asked the user: the announced step is still owed.
    None,
}

impl ConsentSignal {
    /// The `reason=` field of the decision line. One greppable word per signal.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Phrase => "phrase",
            Self::Classifier => "classifier",
            Self::LowConfidence => "low-confidence",
            Self::Unarmed => "unarmed",
            Self::ClassifierFailed => "classifier-failed",
            Self::None => "none",
        }
    }

    /// Whether this signal stops the turn. Everything but [`Self::None`] does, **except
    /// [`Self::Unarmed`]**: with no judge armed there is nothing to doubt, so the phrase/announce
    /// rule decides. Where a judge WAS armed, doubt still stops — a misclassification toward
    /// stopping costs the user one message, one toward continuing bypasses consent.
    #[must_use]
    pub fn stops(self) -> bool {
        !matches!(self, Self::None | Self::Unarmed)
    }
}

/// Budget for the one classification call. Short like the routing judgement
/// ([`crate::route::JUDGE_TIMEOUT_MS`]), because it sits at the end of a turn the operator is
/// waiting on, and a deadline here only ever costs the answer we fall back to anyway (a stop).
pub const CONSENT_TIMEOUT_MS: u64 = 5_000;

/// The check Hunch is asked about the final paragraph (#863).
///
/// `no_if` carries the load: the whole defect is that a first-person announcement ("I'll dig in") is
/// NOT the same sentence-shape as naming the user as the next actor, and the model must be told
/// which one it is looking at.
#[must_use]
pub fn consent_check() -> jack_dynmem::YesNoCheck {
    jack_dynmem::YesNoCheck::new(
        "Does this assistant reply END by asking the user to decide whether the next step should \
         happen now — offering it and leaving the go-ahead with them?",
        "the reply offers the next step conditionally on the user's word: \"say the word\", \"if \
         you want\", \"shall I\", \"want me to\", \"let me know\", \"your call\", or an explicit \
         question. The user is the next actor.",
        "the reply announces the next step as already decided and merely owes it: \"I'll now run \
         the tests\", \"Next I'll check the fleet\", \"Let me start with the parser\".",
    )
}

/// What the end-of-turn consent test decided, with the signal that decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardIntent {
    /// What the loop does with a tool-free turn.
    pub decision: Decision,
    /// Which signal decided it — logged, and counted in vitals.
    pub signal: ConsentSignal,
}

impl ForwardIntent {
    /// The build the loop reaches for when the turn stops.
    const fn stops(signal: ConsentSignal) -> Self {
        Self {
            decision: Decision::End,
            signal,
        }
    }
}

/// Decide whether an **interactive** turn that would otherwise end must be re-prompted (#767).
///
/// Narrower than [`decide`] in both directions that matter to a session with a reader:
///
/// - **A question ends the turn.** The user is the next actor, so re-prompting would race the
///   operator's own reply.
/// - **No open objective ends the turn.** "Next I'll…" with an empty thread is a status line about
///   a task nobody is tracking; there is nothing the continuation could be owed to.
///
/// Everything else is [`decide`]'s own rule, unchanged: the completion veto still holds (a stated
/// completion is a finished task even when its last clause looks ahead), and the narration scan is
/// still the **tail** only.
///
/// This is the judge-free form, kept because it is the whole rule for a run with no transport
/// armed. [`decide_interactive_asked`] adds the #863 classification on top.
#[must_use]
pub fn decide_interactive(text: &str, open_objectives: bool) -> Decision {
    if !open_objectives || asks_the_user(text) {
        return Decision::End;
    }
    decide(text)
}

/// Classify the final paragraph with Hunch (#863), **fail-to-stop**.
///
/// The phrase list answers for free when it can. Otherwise one small low-effort call decides, and
/// every way that call can go wrong lands on a stop:
///
/// - no transport armed → [`ConsentSignal::Unarmed`], which does NOT stop: nothing is in doubt, so
///   the phrase rule and [`decide`] answer and a plain announcement is still nudged (see
///   [`ConsentSignal::Unarmed`] for why a missing judge is not a doubt);
/// - the call returned nothing (unreachable, non-2xx, timeout) → [`ConsentSignal::ClassifierFailed`],
///   a stop — here a judge WAS armed, so silence is a fault;
/// - an answer inside [`jack_dynmem::is_unsure`]'s band → [`ConsentSignal::LowConfidence`];
/// - below [`crate::dispatch::JUDGE_BAR`] but outside the band → [`ConsentSignal::None`] — the one
///   case that nudges, and it took a committed model answer to get there.
pub async fn classify_consent(
    text: &str,
    judge: Option<&dyn jack_dynmem::JudgeTransport>,
) -> ConsentSignal {
    if asks_the_user(text) {
        return ConsentSignal::Phrase;
    }
    let Some(judge) = judge else {
        return ConsentSignal::Unarmed;
    };
    // Only the final paragraph: the older part of a long report is already settled, and giving the
    // judge the whole reply lets a question higher up outweigh the clause that ends the turn.
    let paragraph = last_paragraph(text);
    if paragraph.is_empty() {
        return ConsentSignal::None;
    }
    let mut checks = std::collections::BTreeMap::new();
    checks.insert("asks".to_string(), consent_check());
    let verdict = judge
        .judge(
            &serde_json::json!({ "reply_tail": paragraph }),
            &checks,
            Some(jack_dynmem::Effort::Low),
            CONSENT_TIMEOUT_MS,
        )
        .and_then(|map| map.get("asks").copied());
    let Some(verdict) = verdict else {
        return ConsentSignal::ClassifierFailed;
    };
    if jack_dynmem::is_unsure(verdict) {
        return ConsentSignal::LowConfidence;
    }
    if verdict >= crate::dispatch::JUDGE_BAR {
        ConsentSignal::Classifier
    } else {
        ConsentSignal::None
    }
}

/// [`decide_interactive`] with the #863 consent classification folded in, plus the signal that
/// decided it.
///
/// The cheap clauses run first, so a turn that cannot continue for some other reason costs no
/// model call: an empty thread and a stated completion both answer without asking anything.
pub async fn decide_interactive_asked(
    text: &str,
    open_objectives: bool,
    judge: Option<&dyn jack_dynmem::JudgeTransport>,
) -> ForwardIntent {
    if !open_objectives {
        return ForwardIntent::stops(ConsentSignal::None);
    }
    // A stated completion is a finished task whatever its last clause says, so it stops before the
    // classifier — the same veto [`decide`] applies, applied early to save the call.
    if states_completion(text) {
        return ForwardIntent::stops(ConsentSignal::None);
    }
    let signal = classify_consent(text, judge).await;
    if signal.stops() {
        return ForwardIntent::stops(signal);
    }
    ForwardIntent {
        decision: decide(text),
        signal,
    }
}

/// The re-prompt text, chosen for whether the reply asks the user anything (#863 item 3).
///
/// [`FORWARD_INTENT_CONTINUE`] tells the model to "do it now or ask the user explicitly" — right for
/// a reply that says nothing to the user, and wrong for one that already asked, where it reads as
/// licence to skip the answer. The consent-aware variant says which way the user's silence cuts.
///
/// The question is asked of the WHOLE reply, not the final paragraph: the nudge should not bark at
/// any reply that carries a question anywhere.
#[must_use]
pub fn nudge_text(text: &str) -> &'static str {
    if mentions_a_question(text) {
        FORWARD_INTENT_CONTINUE_ASKED
    } else {
        FORWARD_INTENT_CONTINUE
    }
}

/// How many tool-free turns the consent test **stopped** (a question or a doubted classifier) and
/// how many it let **continue**.
///
/// #863 item 4 asks for the decision to be counted, and a count is the right shape for the reason
/// #725's empty-stream tally is: the interesting question is not "did it ever happen" but "how often
/// did it happen relative to the other way". A single suppressed nudge is a normal session; a
/// session that suppresses every nudge is a classifier that has stopped answering.
///
/// Published through [`register_live_stats`] for the in-session `vitals` watch, like the
/// neighbouring tallies.
#[derive(Debug, Default)]
pub struct ConsentCounters {
    /// Turns the test ended at — a question, a doubted classifier, or a failed one.
    suppressed: std::sync::atomic::AtomicU32,
    /// Turns the test let continue — nothing asked the user, so the step was still owed.
    continued: std::sync::atomic::AtomicU32,
}

/// A snapshot of [`ConsentCounters`], for the `vitals` row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConsentStats {
    /// See [`ConsentCounters::suppressed`].
    pub suppressed: u32,
    /// See [`ConsentCounters::continued`].
    pub continued: u32,
}

impl ConsentStats {
    /// The counters in one greppable line, the same shape the decision line uses.
    #[must_use]
    pub fn debug_line(self) -> String {
        format!(
            "forward-intent suppressed={} continued={}",
            self.suppressed, self.continued
        )
    }

    /// Whether this session decided anything at all. Zero on both sides means the arm was never
    /// reached (a headless run, or the switch off), so the row has nothing to measure.
    #[must_use]
    pub fn decided_anything(self) -> bool {
        self.suppressed > 0 || self.continued > 0
    }
}

impl ConsentCounters {
    /// Count a turn the test stopped.
    pub fn note_suppressed(&self) {
        self.suppressed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Count a turn the test let continue.
    pub fn note_continued(&self) {
        self.continued
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Count one decision, whichever way it went.
    pub fn note(&self, decision: Decision) {
        match decision {
            Decision::End => self.note_suppressed(),
            Decision::Continue => self.note_continued(),
        }
    }

    /// The current tally.
    #[must_use]
    pub fn snapshot(&self) -> ConsentStats {
        ConsentStats {
            suppressed: self.suppressed.load(std::sync::atomic::Ordering::Relaxed),
            continued: self.continued.load(std::sync::atomic::Ordering::Relaxed),
        }
    }
}

/// The session's tally, parked here so the in-session `vitals` watch can read it (#863 item 4).
///
/// Same shape and same reason as [`crate::empty_stream`]'s: the watch lives in another crate and
/// must read the counters WHILE the session runs, and it cannot reach the agent's own handle.
static LIVE_STATS: std::sync::Mutex<Option<std::sync::Arc<ConsentCounters>>> =
    std::sync::Mutex::new(None);

/// A snapshot for the in-session `vitals` watch, or `None` when no session registered — under a
/// fresh `jack vitals` process the row SKIPs rather than reporting a healthy-looking zero.
#[must_use]
pub fn live_stats() -> Option<ConsentStats> {
    let handle = {
        let live = LIVE_STATS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::sync::Arc::clone(live.as_ref()?)
    };
    Some(handle.snapshot())
}

/// Publish `counters` as the live tally. Last writer wins, as with the neighbouring registries.
pub fn register_live_stats(counters: std::sync::Arc<ConsentCounters>) {
    *LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(counters);
}

/// The one `--debug` line per decision (#863 item 4).
///
/// It carries the action and the REASON as separate fields so either can be counted alone: a run of
/// `action=suppressed reason=classifier-failed` is an outage, while the same action on
/// `reason=phrase` is the fix working.
pub fn log_decision(round: u32, open_objectives: usize, intent: ForwardIntent) {
    let action = match intent.decision {
        Decision::End => "suppressed",
        Decision::Continue => "continue",
    };
    jack_provider::debug::log(&format!(
        "forward-intent-tool-free-turn round={round} open_objectives={open_objectives} \
         action={action} reason={}",
        intent.signal.as_str()
    ));
}

/// The switch that arms [`decide_interactive`], following the house shape of the neighbouring
/// gates (`JACK_VERIFY_GATE`): **default ON** — this is a fix, not an experiment — with any falsy
/// spelling of `JACK_FORWARD_INTENT_CONTINUE` as the operator's off switch.
///
/// A run switches it off and the interactive arm is not reached at all, so a session that turns it
/// off is byte-identical to the one before #767.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NarrationSettings {
    /// Whether an interactive forward-intent turn is re-prompted.
    pub forward_intent: bool,
}

impl Default for NarrationSettings {
    fn default() -> Self {
        Self::install_default()
    }
}

impl NarrationSettings {
    /// The install policy: ON.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            forward_intent: true,
        }
    }

    /// Resolve the switch from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get("JACK_FORWARD_INTENT_CONTINUE") {
            settings.forward_intent = truthy(&value);
        }
        settings
    }
}

/// Is `value` truthy? Unset never reaches here; any falsy spelling is the off switch.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_observed_tb2_sentence_is_narration() {
        // The exact final text from `circuit-fibsqrt` that ended the run after four turns.
        let text = "I'll start by reading the simulator and the example gates file.";
        assert_eq!(decide(text), Decision::Continue);
    }

    /// **#1007 B**: ONE steer names every row — five by title, then "and N more" — and its
    /// instruction is both-sided, because the lead may have done the row itself in its own calls.
    #[test]
    fn one_steer_names_every_open_row_and_counts_the_rest() {
        let two = unstarted_row_continue(&["Job 1: a".into(), "Job 2: b".into()]);
        assert!(two.contains("\"Job 1: a\", \"Job 2: b\""), "{two}");
        assert!(!two.contains("more"), "{two}");
        assert!(two.contains("mark it completed"), "{two}");
        assert!(two.contains("Do not say that it is running"), "{two}");

        let many: Vec<String> = (1..=8).map(|n| format!("Job {n}")).collect();
        let steer = unstarted_row_continue(&many);
        assert!(steer.contains("\"Job 5\""), "the fifth is named: {steer}");
        assert!(
            !steer.contains("\"Job 6\""),
            "the sixth is counted: {steer}"
        );
        assert!(steer.contains("and 3 more"), "{steer}");
    }

    #[test]
    fn declares_unmet_reads_an_admission_and_not_a_completion() {
        // The TB4 wording #132 was filed on.
        let admission = "line 43 still says `Admitted.`, which the task explicitly forbids. \
                         I will not claim that as success.";
        assert!(declares_unmet(admission));
        assert!(declares_unmet("The requirement is still unmet."));
        // A completion statement is not an admission, even with a phrase inside it.
        assert!(!declares_unmet(
            "The task is complete; nothing is still unmet."
        ));
        assert!(!declares_unmet("done — the tests pass"));
        assert!(!declares_unmet(""));
    }

    #[test]
    fn a_completion_statement_ends_the_run() {
        for text in [
            "The task is complete.",
            "All done — the tests pass.",
            "Task complete.",
            "Nothing left to do.",
        ] {
            assert_eq!(decide(text), Decision::End, "must end on: {text}");
        }
    }

    #[test]
    fn a_plain_answer_with_no_plan_ends_the_run() {
        // No announcement and no completion word: an ordinary final answer must not be retried.
        assert_eq!(decide("The answer is 42."), Decision::End);
        assert_eq!(decide(""), Decision::End);
    }

    #[test]
    fn the_last_sentence_decides_not_the_whole_reply() {
        // Real work happened, the next step is announced, the task is not done: continue. A
        // whole-reply scan for a progress word would wrongly end the run here.
        let text = "The file read is complete. Now let me run the tests.";
        assert_eq!(decide(text), Decision::Continue);
    }

    #[test]
    fn completion_wins_over_a_trailing_look_ahead() {
        // A finished task whose last clause looks ahead still ends.
        let text = "The task is complete. I'll summarize what changed.";
        assert_eq!(decide(text), Decision::End);
    }

    #[test]
    fn a_user_directive_is_not_mistaken_for_the_agents_plan() {
        // Second person is the user's step, not a self-action.
        assert_eq!(
            decide("You will need to run the tests yourself."),
            Decision::End
        );
    }

    // ---------------------------------------------------------------------------------------
    // #767 — the interactive arm. Every case here is the DECISION TABLE the issue names, so the
    // conditions are pinned where they are cheap rather than only end-to-end.
    // ---------------------------------------------------------------------------------------

    #[test]
    fn the_767_witness_is_forward_intent() {
        // The exact sentence the operator read as "still working".
        assert_eq!(
            decide_interactive(
                "Next is the UAT fleet health check, then the two fleet-lane tests.",
                true
            ),
            Decision::Continue
        );
    }

    #[test]
    fn a_trailing_question_ends_the_turn() {
        // The structural signal: the reply ends in `?`. The user is the next actor.
        for text in [
            "I have read both files. Should I run the suite?",
            "Want me to also update the changelog?",
        ] {
            assert_eq!(decide_interactive(text, true), Decision::End, "{text}");
        }
        // Prose that asks without the `?`.
        assert_eq!(
            decide_interactive(
                "Next is the health check. Let me know if you would like it.",
                true
            ),
            Decision::End
        );
    }

    #[test]
    fn no_open_objective_ends_the_turn() {
        // Nothing is tracking the announced step, so there is nothing to be owed.
        assert_eq!(
            decide_interactive("Next is the UAT fleet health check.", false),
            Decision::End
        );
    }

    #[test]
    fn the_completion_veto_survives_the_interactive_arm() {
        // A finished task whose last clause looks ahead still ends, exactly as in [`decide`].
        assert_eq!(
            decide_interactive("The task is complete. I'll summarize what changed.", true),
            Decision::End
        );
    }

    #[test]
    fn the_question_tests_do_not_fire_on_a_self_action() {
        // "I should run the tests" is the model's own step, not a question to the user.
        assert!(!asks_the_user(
            "I've read the config. I should run the tests."
        ));
        assert!(asks_the_user(
            "I've read the config. Should I run the tests?"
        ));
        assert!(asks_the_user("That is done. Want me to also tag it."));
    }

    #[test]
    fn the_switch_defaults_on_and_a_falsy_spelling_switches_it_off() {
        assert!(NarrationSettings::from_get(|_| None).forward_intent);
        for off in ["0", "false", "off", "no", "disabled", ""] {
            assert!(
                !NarrationSettings::from_get(|_| Some(off.to_string())).forward_intent,
                "{off:?} must switch the arm off"
            );
        }
        assert!(NarrationSettings::from_get(|_| Some("1".to_string())).forward_intent);
    }

    // --- #800: the conversational classification the verify gate skips on ---------------------

    #[test]
    fn the_repro_acknowledgement_is_conversational() {
        // The observed repro: `hi, just reply ok` / `ok`. This is the turn that cost two model calls.
        for text in [
            "ok",
            "Ok.",
            "sure",
            "Hello!",
            "Hi there",
            "ok, happy to help",
            "Understood — ask away",
            "You're welcome",
        ] {
            assert!(
                is_conversational_reply(text),
                "a bare acknowledgement is conversational: {text:?}"
            );
        }
    }

    #[test]
    fn an_empty_reply_is_conversational_and_so_is_whitespace() {
        // Nothing was said, so nothing can be checked.
        assert!(is_conversational_reply(""));
        assert!(is_conversational_reply("   \n "));
    }

    #[test]
    fn a_claim_about_work_is_not_conversational() {
        // The other direction, and the one that must not regress: each of these says something about
        // the world that a tool could have shown.
        for text in [
            "I fixed the bug and the tests pass",
            "Done.",
            "Updated the config and restarted the service",
            "The parser is fixed now",
            "Removed the stale lock file",
        ] {
            assert!(
                !is_conversational_reply(text),
                "a work claim must still be verified: {text:?}"
            );
        }
    }

    #[test]
    fn a_claim_marker_is_not_conversational_even_when_short() {
        // Backtick, path separator and digit are markers on their own, so a short reply carrying one
        // is not read as chat.
        for text in [
            "run `cargo test`",
            "see src/lib.rs",
            "3 of 4 green",
            "port 8080",
        ] {
            assert!(
                !is_conversational_reply(text),
                "a claim marker vetoes the conversational reading: {text:?}"
            );
        }
    }

    #[test]
    fn a_long_reply_is_not_conversational() {
        // Twelve words is the cap; a long answer usually has something in it. No marker word here at
        // all, so only the length can decide it.
        let long = "this is an entirely ordinary sentence that goes on for a while indeed";
        assert!(long.split_whitespace().count() > CONVERSATIONAL_MAX_WORDS);
        assert!(!is_conversational_reply(long));
    }

    #[test]
    fn an_announcement_or_completion_vetoes_the_conversational_reading() {
        // Both already have their own meaning to the loop; the gate must not skip them.
        assert!(!is_conversational_reply("I'll run the tests"));
        assert!(!is_conversational_reply("The task is complete"));
    }

    #[test]
    fn a_claim_word_is_matched_as_a_whole_word_only() {
        // "okay" contains "ok"? It does not matter for `ok`. This guards the split: a stem must match
        // as a token, so a word merely containing it does not trip the list.
        assert!(is_conversational_reply("cool"));
        assert!(!is_conversational_reply("fixed"));
    }

    // ---- #863: a conditional offer is a valid stop -------------------------------------------------

    /// A judge that answers a fixed score, or nothing at all (the outage).
    struct FakeJudge(Option<f64>);

    impl jack_dynmem::JudgeTransport for FakeJudge {
        fn judge(
            &self,
            _context: &serde_json::Value,
            checks: &std::collections::BTreeMap<String, jack_dynmem::YesNoCheck>,
            _effort: Option<jack_dynmem::Effort>,
            _timeout_ms: u64,
        ) -> Option<std::collections::BTreeMap<String, f64>> {
            let id = checks.keys().next()?.clone();
            self.0
                .map(|score| std::collections::BTreeMap::from([(id, score)]))
        }
    }

    /// `Option<&FakeJudge>` does not coerce to `Option<&dyn JudgeTransport>`, so name the seam.
    fn dyn_judge(j: &FakeJudge) -> &dyn jack_dynmem::JudgeTransport {
        j
    }

    #[test]
    fn every_conditional_offer_form_is_an_ask() {
        // The forms #863 names, each in the position it actually occurs: end of the final paragraph.
        // None carries a `?`, which is why every test that existed before this one missed them.
        for text in [
            "Two things want attention. Say the word and I'll dig into the failure causes.",
            "That is the cause. If you want, I can take the worker count the other way.",
            "The queue is drained. Shall I run the fleet against the new build.",
            "The build is up. Want me to run the wider suite against it.",
            "The rollup is regenerated. Let me know and I'll push it.",
            "Two paths here. Your call on which one we take.",
            "The trace is attached. Just say go and I'll start the bisect.",
            "Ready when you are. On your go I'll drop the old rows.",
            "The diff is written. Waiting on your approval to merge.",
            "Nothing else moved. Your green light and it ships.",
        ] {
            assert!(asks_the_user(text), "must read as an ask: {text}");
        }
    }

    #[test]
    fn an_announcement_with_no_tool_call_is_still_nudged() {
        // The other direction: the defect #767 exists for must not be collateral damage.
        for text in [
            "I'll now run the test suite.",
            "Next I'll check the fleet.",
            "Let me start with the parser.",
            "Now I'll read the config and the tests.",
        ] {
            assert!(!asks_the_user(text), "must NOT read as an ask: {text}");
        }
    }

    #[test]
    fn a_mixed_reply_announced_step_plus_a_question_is_not_nudged() {
        // The observed shape: a status report, an announced step, and the offer as the LATER clause
        // of the SAME sentence. The offer wins — the user is the next actor.
        let text = "Two things want attention: the runner is thrashing and a retry doubled the \
                    cost. Say the word and I'll dig into the failure causes and see whether a \
                    worker count change gets the speed back.";
        assert!(asks_the_user(text));
        assert_eq!(decide_interactive(text, true), Decision::End);
    }

    #[test]
    fn the_scan_covers_the_final_paragraph_not_just_its_last_sentence() {
        // The offer sits in the first sentence of the final paragraph, so a `last_sentence` scan
        // would miss it. The paragraph before is settled and must not decide on its own.
        let text =
            "Done with the first pass.\n\nThe runner is thrashing. Say the word and I'll dig in.";
        assert!(asks_the_user(text));
        // A question two paragraphs back does NOT make the final announcement an ask.
        let text = "Should I have used the other runner? Anyway.\n\nNext I'll read the parser.";
        assert!(!asks_the_user(text));
    }

    #[test]
    fn the_nudge_text_never_says_do_it_now_when_the_reply_asks_something() {
        // #863 item 3. A reply carrying a question anywhere gets the consent-aware variant.
        assert_eq!(
            nudge_text("Say the word and I'll dig in. Already read the config."),
            FORWARD_INTENT_CONTINUE_ASKED
        );
        assert_eq!(nudge_text("Shall I run it."), FORWARD_INTENT_CONTINUE_ASKED);
        assert_eq!(
            nudge_text("I'll now run the tests."),
            FORWARD_INTENT_CONTINUE
        );
        // The old text is the one the model obeyed when it skipped consent, so it must not be the
        // one chosen for an ask.
        assert!(FORWARD_INTENT_CONTINUE.contains("do it now"));
        assert!(!FORWARD_INTENT_CONTINUE_ASKED.contains("do it now"));
        assert!(FORWARD_INTENT_CONTINUE_ASKED.contains("wait for it"));
    }

    #[tokio::test]
    async fn the_phrase_fast_path_spends_no_model_call() {
        // An offer the list knows is answered without asking Hunch, even with a judge armed that
        // would say otherwise.
        let judge = FakeJudge(Some(0.0));
        let signal = classify_consent(
            "Ready. Say the word and I'll start.",
            Some(dyn_judge(&judge)),
        )
        .await;
        assert_eq!(signal, ConsentSignal::Phrase);
        assert!(signal.stops());
    }

    #[tokio::test]
    async fn a_committed_judge_answer_above_the_bar_stops_the_turn() {
        let judge = FakeJudge(Some(0.95));
        let signal = classify_consent(
            "The runner is thrashing and the cost doubled.",
            Some(dyn_judge(&judge)),
        )
        .await;
        assert_eq!(signal, ConsentSignal::Classifier);
        assert!(signal.stops());
        assert_eq!(
            decide_interactive_asked("The runner is thrashing.", true, Some(dyn_judge(&judge)))
                .await
                .decision,
            Decision::End
        );
    }

    #[tokio::test]
    async fn a_committed_judge_answer_below_the_bar_nudges() {
        let judge = FakeJudge(Some(0.1));
        let text = "I'll now run the test suite.";
        let intent = decide_interactive_asked(text, true, Some(dyn_judge(&judge))).await;
        assert_eq!(intent.signal, ConsentSignal::None);
        assert_eq!(intent.decision, Decision::Continue);
    }

    #[tokio::test]
    async fn every_doubt_lands_on_a_stop() {
        // #863 item 2: a wrong nudge acts without consent; a missed one costs a message. So each
        // doubt below must STOP.
        let text = "The runner is thrashing and the cost doubled.";
        // No transport armed at all: NOT a doubt, a configuration — nothing was asked, so nothing
        // can have failed. This is what keeps a plain narration-only turn nudged (#767).
        assert_eq!(classify_consent(text, None).await, ConsentSignal::Unarmed);
        assert!(!ConsentSignal::Unarmed.stops());
        // Armed and unreachable.
        assert_eq!(
            classify_consent(text, Some(dyn_judge(&FakeJudge(None)))).await,
            ConsentSignal::ClassifierFailed
        );
        // Armed and unsure: a score strictly inside the band (`is_unsure` is exclusive on both
        // edges, so `UNSURE_LOW` itself would already be a committed "no").
        let unsure = (jack_dynmem::UNSURE_LOW + jack_dynmem::UNSURE_HIGH) / 2.0;
        assert!(
            jack_dynmem::is_unsure(unsure),
            "fixture must be in the band"
        );
        assert_eq!(
            classify_consent(text, Some(dyn_judge(&FakeJudge(Some(unsure))))).await,
            ConsentSignal::LowConfidence
        );
        // Every ARMED doubt really ends the turn. `None` is excluded on purpose: unarmed is a
        // configuration, not a doubt, and falls through to the phrase rule.
        for judge in [
            Some(dyn_judge(&FakeJudge(None))),
            Some(dyn_judge(&FakeJudge(Some(unsure)))),
        ] {
            let intent = decide_interactive_asked(text, true, judge).await;
            assert_eq!(intent.decision, Decision::End, "doubt must stop");
            assert!(intent.signal.stops());
        }
    }

    /// #863 second half: an UNARMED lane is a configuration, not a doubt.
    ///
    /// No judge armed must not stop a narration-only turn — that is the #767 defect the fix could
    /// have re-introduced, and it is what a plain interactive lane looks like. The phrase rule
    /// still answers first, so an actual offer is still a stop.
    #[tokio::test]
    async fn an_unarmed_lane_still_nudges_an_announcement() {
        let intent = decide_interactive_asked("I'll now run the test suite.", true, None).await;
        assert_eq!(intent.signal, ConsentSignal::Unarmed);
        assert!(!intent.signal.stops());
        assert_eq!(
            intent.decision,
            Decision::Continue,
            "an announcement continues"
        );

        // The phrase rule still wins unarmed: an offer is a stop with no judge to ask.
        let offer = decide_interactive_asked("Say the word and I'll dig in.", true, None).await;
        assert_eq!(offer.signal, ConsentSignal::Phrase);
        assert_eq!(offer.decision, Decision::End);

        // And a completion still ends it.
        let done =
            decide_interactive_asked("The task is complete. I'll summarize.", true, None).await;
        assert_eq!(done.decision, Decision::End);
    }

    #[tokio::test]
    async fn a_stated_completion_stops_before_the_classifier_is_spent() {
        // The completion veto is decided by the text alone, so even an armed judge that would say
        // "not an ask" does not turn a finished task into a continuation.
        let judge = FakeJudge(Some(0.0));
        let intent = decide_interactive_asked(
            "The task is complete. I'll summarize what changed.",
            true,
            Some(dyn_judge(&judge)),
        )
        .await;
        assert_eq!(intent.decision, Decision::End);
        // No open objective ends it too, with no call.
        assert_eq!(
            decide_interactive_asked("I'll run the tests.", false, Some(dyn_judge(&judge)))
                .await
                .decision,
            Decision::End
        );
    }

    #[test]
    fn the_counters_count_both_sides() {
        let counters = ConsentCounters::default();
        assert!(!counters.snapshot().decided_anything());
        counters.note(Decision::End);
        counters.note(Decision::End);
        counters.note(Decision::Continue);
        let stats = counters.snapshot();
        assert_eq!((stats.suppressed, stats.continued), (2, 1));
        assert!(stats.decided_anything());
        assert_eq!(
            stats.debug_line(),
            "forward-intent suppressed=2 continued=1"
        );
    }
}
