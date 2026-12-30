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
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::read_budget;
use crate::verify::ToolCall;
use jack_provider::{ContentBlock, Message, Origin, Role, TranscriptEvent};

/// How many gaps one refusal names. Past this the message stops being actionable in one round.
pub const MAX_GAPS: usize = 4;

/// **#1030 (3)**: how many BYTES of earlier turns are kept for a later turn to be judged against.
///
/// A count bound was the wrong unit: most calls are small and a few carry megabytes, so 256 of them
/// was both too much for a clean session and too little for a busy one — and it was the largest
/// remaining cause of refused endings. Bounded by bytes, the window holds thousands of ordinary
/// calls and still cannot grow without limit. [`crate::verify::TOOL_CALLS_KEPT`] is the judge's own
/// bound and stays what it is; this is the wider claim window.
pub const SESSION_BYTES_KEPT: usize = 16 * 1024 * 1024;

/// A read-only view of the session's calls, the two parts chained by reference.
///
/// The full texts live in [`ToolCall`], so the owned concatenation `gaps_with` used to build copied
/// every byte of the session three times at every end of a turn. This holds the two slices instead;
/// only pointers move.
#[derive(Clone, Copy)]
struct Witness<'a> {
    parts: [&'a [ToolCall]; 2],
}

impl<'a> Witness<'a> {
    fn new(earlier: &'a [ToolCall], current: &'a [ToolCall]) -> Self {
        Self {
            parts: [earlier, current],
        }
    }

    /// Taken by value and iterated by value, so the returned iterator borrows nothing of `self`: the
    /// slices it walks outlive it, and a `&self` receiver made the `impl Trait` capture the anonymous
    /// borrow instead (E0700).
    fn iter(self) -> impl Iterator<Item = &'a ToolCall> {
        self.parts.into_iter().flat_map(<[ToolCall]>::iter)
    }
}

/// The bytes a call contributes to [`SESSION_BYTES_KEPT`].
fn call_bytes(call: &ToolCall) -> usize {
    call.input_full.len() + call.result_full.len()
}

/// Bound the EARLIER part at [`SESSION_BYTES_KEPT`], oldest out first (#1030 (3)).
///
/// This run's own calls are never cut, so the bound may only eat into the earlier part — draining
/// past `base` dropped this run's own proof. The newest earlier call is always kept, even alone
/// over the cap. `base` is the boundary in `log`, and it steps back with the drain.
pub fn bound_earlier(log: &mut Vec<ToolCall>, base: &mut usize) {
    *base = (*base).min(log.len());
    let mut total: usize = log[..*base].iter().map(call_bytes).sum();
    let mut drop = 0;
    while total > SESSION_BYTES_KEPT && drop < *base {
        total -= call_bytes(&log[drop]);
        drop += 1;
    }
    if drop > 0 {
        log.drain(..drop);
        *base -= drop;
    }
}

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

// The word a push claim is read from. It is `pushed`, not the `push` stem: `push` also fires inside
// "Next I push after the review", "the push hook refused it", "ready to push" and "push-once", which
// are a plan, a noun and a flag rather than a report that the push happened (#974 review). The
// `unpushed` form is excluded separately, in [`claims_push`].
const PUSH_WORDS: &[&str] = &["pushed"];

// The ONLY words that may stand between a negator and `pushed` and still leave it an admission:
// "nothing was pushed", "it has not been pushed", "not yet pushed", "no files pushed" (one noun,
// allowed directly after `no`/`nothing`). Anything else between them means the negator belongs to a
// different verb and the push claim stands — "No test failed and it is pushed" is a claim.
const NEGATOR_FILLERS: &[&str] = &[
    "is", "was", "been", "yet", "has", "have", "be", "got", "still",
];

// Words that, in the same CLAUSE and before the stem, say the push has not happened — the honest
// admission, not the claim.
const PUSH_NEGATORS: &[&str] = &[
    "not", "no", "nothing", "none", "never", "nor", "neither", "yet",
];

// Where a clause ends, for the look-back above. Punctuation only: a conjunction would run two
// separate statements together and let one clause's "no" silence the other's claim.
const CLAUSE_BREAKS: &[char] = &['.', ',', ';', ':', '!', '?', '\n', '(', ')', '—'];

// Words that only PRINT the text they were given, so their output repeats the reply rather than
// reporting a run. A heredoc `cat` is the same thing spelled as a note. `tee` belongs here because
// it mirrors the print it is piped from — `printf '12 passed' | tee out.txt` prints the text, and a
// `tee` behind anything else is already carried by that thing (#1081 point 1).
const PRINT_WORDS: &[&str] = &["echo", "printf", "tee"];

// Statements that neither print nor run: they exit zero and say nothing. `true && echo x` is an
// echo with a no-op bolted on, and a bare `true` settles nothing either (#1081 point 1).
const NO_OP_WORDS: &[&str] = &["true", ":"];

/// One claim in the final message that the run's own call log can settle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    /// The reply says the work was pushed.
    Push,
    /// The reply says this path was written.
    Wrote(String),
    /// The reply says this command passed.
    Ran(String),
    /// **#1030**: the reply quotes a line a command PRINTED (`test result: ok. 1 passed`), and no
    /// output of this session holds it. Refused with wording that fits, not "run it".
    Printed(String),
}

impl Claim {
    /// The claim's own text, as a key for "this one was already refused this session" (#1030 (5)).
    /// The push has no text, so it is named by its word.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Claim::Push => "push".to_string(),
            Claim::Wrote(text) | Claim::Ran(text) | Claim::Printed(text) => text.clone(),
        }
    }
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

/// The claims in `reply` that `log` does not settle, in a stable order.
///
/// `log` is read as the SESSION's earlier turns and the freshness cut of [`gaps_with`] applies to
/// all of it. That is the shape a test wants when it hands over one list, and the shape a caller
/// without a run boundary gets; the stop gate has the boundary and calls [`gaps_with`] itself.
#[must_use]
pub fn gaps(reply: &str, log: &[ToolCall], clock: &RunClock) -> Vec<Gap> {
    gaps_with(reply, log, &[], clock, &BTreeSet::new())
}

/// The full form: the two log parts kept apart, plus the texts a refusal has already named.
///
/// `earlier` is the session's calls from EARLIER turns, `current` is this run's — kept apart
/// because they are cut differently (#1030 (1)). A proof given in an earlier turn of the same
/// session still stands at its end, and only THERE is the freshness rule applied: a state-changing
/// call since makes old proof stale, because the write may have invalidated it (the same rule, in
/// the same direction, as the goal check #1020). **This run's own calls are never cut**: `cargo
/// test` green, a CHANGELOG written, `tests pass` is still the same run and still true — and a
/// write must not disconnect a claim from the proof of the very same run that made it.
///
/// **#1030 (2)**: a quoted block is judged LINE BY LINE, not as one span. A fenced block of five
/// output lines used to need all five in one call; one line that had scrolled out refused the whole
/// block, and the block was one claim that could never be closed.
///
/// **#1030 (5)**: `already` holds the claim texts a refusal has already named. The answer to a
/// refusal quotes the proof again, and quoting it must not be refused in its turn. The set is
/// SESSION-wide (correction 3, taken back): a text refused once is quiet for the rest of the
/// session, and the repeat is marked `claim-repeated-unproven` in the debug log instead of being
/// refused again. Measured on the release replay: run-scoping refused 104 true endings that
/// session-scoping lets through, and session-scoping freed 809 against the run-scoped 223.
///
/// `clock` is where and when this run began, and the log is also read for the directories it `cd`-ed
/// into — a relative claim may belong to another tree. See [`written`] for the order the witnesses
/// are taken in.
#[must_use]
pub fn gaps_with(
    reply: &str,
    earlier: &[ToolCall],
    current: &[ToolCall],
    clock: &RunClock,
    already: &BTreeSet<String>,
) -> Vec<Gap> {
    // (1): earlier-turn proof counts, but a write after it makes it stale — the same rule a goal
    // follows (#1020). Only the EARLIER calls are cut, at the last state-changing call of any later
    // turn: this run's own calls are never cut, so `cargo test` green then a CHANGELOG written then
    // `tests pass` still settles (a run-local cut refused that), while a write landing in this run
    // does invalidate what an earlier turn had proved.
    let cut = earlier.iter().rposition(|call| call.wrote);
    let base: &[ToolCall] = if current.iter().any(|call| call.wrote) {
        &[]
    } else {
        cut.map_or(earlier, |at| &earlier[at..])
    };
    // Both views are borrowed slices, not copies: the full texts are the session's whole log and a
    // 16 MB bound would be 48 MB of copy at every end of a turn (#1030 (3)).
    let proved = Witness::new(base, current);
    let whole = Witness::new(earlier, current);
    let mut found: BTreeSet<Claim> = BTreeSet::new();
    // (2): a push stays a push when something is written after it, and so does a write — neither is
    // read through the cut, so both see the whole session.
    if claims_push(reply) && !push_landed(&whole) {
        found.insert(Claim::Push);
    }
    for (start, end) in backticked(reply) {
        let span = &reply[start..end];
        let context = window(reply, start, end).to_ascii_lowercase();
        for line in span.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            // A path-shaped token introduced by a write verb, or a command-shaped one carrying a
            // pass word. The path arm is tried first, so a path containing a SPACE still lands on
            // it rather than falling through to the command arm (#882 F4) — and a single-token
            // path (`crates/x.rs`) must reach it too, which is why the bare-word filter sits BELOW
            // this arm and not above it.
            if path_shaped(line) && contains_any(&context, WRITE_VERBS) {
                // (2): a write is read through the WHOLE log. Its proof IS a write, so cutting at
                // writes would drop the very call that settles it.
                //
                // A line the run PRINTED settles it too: a path-shaped line in a reply is usually
                // quoted output (`"url":"…/issues/1#issuecomment-42"`, a source line), and the call
                // that printed it is evidence the thing it names exists and was put there — the
                // write itself (`gh api -X POST`) leaves nothing on disk to see.
                if !written(line, &whole, clock) && !printed(line, &whole) {
                    found.insert(Claim::Wrote(line.to_string()));
                }
                continue;
            }
            // #1030 (2): a line that is neither a command nor a result is no claim at all.
            if !contains_any(&context, PASS_WORDS)
                || states_own_failure(line)
                || reports_failure_near(reply, start, end)
                || !is_claim_line(line)
            {
                continue;
            }
            // A quoted pass word on its own is a summary, not a statement — it states what the LIST
            // holds, and nothing in a run prints a bare vocabulary word. The gate read ` clean`,
            // ` ok` and `exit 0` as claims, so the honest answer to a trim was to prove words with
            // an `echo`. Sits below the path arm: a single-token path (`crates/x.rs`) is a write
            // claim and must not be taken here. A line carrying more than the word stays a claim.
            if is_bare_pass_word(line) {
                continue;
            }
            // Both kinds are judged by [`ran`], which takes EITHER witness: a line the call printed,
            // or the line standing in the typed text of a call that actually did something. Main
            // settled a result line through the typed text, and a line whose proof stands in the
            // command that produced it (`grep -c '12 passed'`) was refused here although nothing
            // about its evidence had changed. Only the refusal's WORDING differs by kind.
            // Neither may be settled by an `echo`, and neither may borrow the other's half.
            // The test is `is_command_spelled`, not `is_command_like`: a result line carries spaces
            // too, so "carries whitespace" cannot tell the two apart (`test result: ok. 1 passed`).
            if is_result_shaped(line) && !is_command_spelled(line) {
                if !ran(line, &proved) {
                    found.insert(Claim::Printed(line.to_string()));
                }
            } else if !ran(line, &proved) {
                found.insert(Claim::Ran(line.to_string()));
            }
        }
    }
    found
        .into_iter()
        .filter(|claim| {
            let seen = already.contains(&claim.text());
            if seen {
                jack_provider::debug::log(&format!(
                    "jack-claims: claim-repeated-unproven {}",
                    claim.text()
                ));
            }
            !seen
        })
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

/// The openers of the rows that are an ORDER — a live instruction to the lead, written to drive the
/// very next round: *Run those checks now*, *Close them now*, *the work is not done while anything is
/// still UNVERIFIED*.
///
/// **An allow-list, not a deny-list** (ft88 point 1). `Origin::HarnessContinuation` is the shared
/// origin of a whole mixed bag — orders, records, the restored task list, the self-knowledge block,
/// the watch restore — and a deny-list has to be taught every new FACT as it is written or the fact
/// dies with the orders. The allow-list fails the other way: a writer nobody has classified yet
/// keeps its row, which is the harmless direction. So only a row whose text opens with one of these
/// is taken, and everything else of that origin — records, facts, and every writer not yet looked
/// at — stays.
///
/// One marker per real writer, each the constant's own opening so the two cannot drift. Every one
/// of these is an instruction to act NOW, or the row is not in the list. The writers of this origin
/// that are a FACT stay out of it and are named here so the next reader does not re-open them: the
/// recall and staging records (`memory.rs` `receipt`), the progress and read ledgers, the findings
/// and self-knowledge blocks, the watch restore, the restored task list (`RESTORED_TODOS_HEADER`),
/// the corrected-value `[correction]` steer and the two re-seated ask frames (`ASK_RESENT_FRAME`,
/// `RESEAT_ALREADY_DELIVERED_FRAME`).
pub(crate) const ORDER_HEADS: &[&str] = &[
    // The empty-reply family carries a `/reason` suffix on its reseed arms
    // (`[empty-reply/recovered]`, `[empty-reply/escaped]`), so the family is matched without it.
    "[empty-reply",
    "[blank-reply]",
    "[degenerate]",
    "[tool-markup]",
    "[output-cap]",
    "[report-back]",
    "[malformed-arguments]",
    "[language]",
    // The narration continuations carry a marker of their own whichever constant they came from
    // (`narration.rs`: every one opens `[no-tool-turn]` or `[no-operator]`), so the marker is what
    // is matched and not the prose behind it.
    "[no-tool-turn]",
    "[no-operator]",
    // #640 stage 1 / #680 brake 2 / #606: the recovery steer, the stall warning and the planner and
    // hand-off steers ride the tool round itself (`is_meta: false`, appended after the results).
    "[recovery]",
    "[planner]",
    "[deliver]",
    "[companion]",
    "[companion steer]",
    // #694 / #339 / #1551: the read and verification budget frames, both of which say to stop.
    "<read-budget>",
    "<verification-budget>",
    // #649: the deliverable is still missing, a round on.
    "[verify]",
    // #649/#1129: a background report whose child hit a budget — *Continue it now*.
    "[child-bound]",
    // #375/#600: the claim gate's refusal, which is the row #962 measured.
    "Before this turn is accepted",
    // The narration continuations that carry no marker at all, by their own opening.
    "You listed work as unverified",
    "Your plan still holds work nobody is on",
    "You announced the next step but stopped",
    "You ended by asking the user something and then",
    "Your last reply reports that something is blocked",
    // #942: the operator's stop and the helpers line, whichever of the two is written.
    "The operator stopped ",
    "Stopped by you:",
];

/// The orders that are prefixed with a REASON the gate has to name before the instruction, so their
/// opening is not the constant's. Matched at the start of the row's own first paragraph, or of any
/// paragraph after a blank line — not "anywhere" (#1082), because the reason in front of them is
/// arbitrary (a judge's sentence, a claim the disk refused) but the phrase still has to OPEN one:
///
/// - `agent.rs` `{reason}\n\nThe turn continues: …` — the judge arms and the spent-budget arms.
/// - `narration::DECLARED_UNMET_CONTINUE` after the same reason.
pub(crate) const ORDER_PHRASES: &[&str] = &[
    "The turn continues",
    "Your last reply said, in your own words,",
];

/// #962: is this row one of Jack's ORDERS — a live instruction to the lead — rather than a fact?
///
/// The classes are `Origin::HarnessContinuation`, whose own definition is *"any other Jack-authored
/// continuation of the turn already in flight"* (`crates/jack-provider/src/event.rs`), and — #1082 —
/// `Origin::RecallData`, the same kind of continuation whose body is DATA. The first is shared with
/// facts, so its text decides between them by the allow-lists above; the second is never an order at
/// all, because the record says what its body is before any phrase is read.
///
/// Only a meta USER row: an ASSISTANT row of the same origin (Jack's own answer, the reply re-seated
/// after the ask, `[turn cancelled by the user]`) is the turn's work, not an instruction to it, and
/// this rule never sees it — which is why two assistant rows may end up side by side once an order
/// between them is gone. A `ToolRound` row is not text and never matches. A `Legacy` row is left
/// alone: its origin was not recorded, so keeping it is the fail-open direction.
#[must_use]
pub(crate) fn is_order(message: &Message) -> bool {
    if message.role != Role::User || !message.is_meta {
        return false;
    }
    match message.origin {
        // #1082 FIRST, and by what the row IS rather than by what it says: a row whose BODY is data
        // — the corrections block, whose bullets are sentences lifted out of the model's own reply —
        // is never an order. One correction that QUOTES an order phrase ("The turn continues") used
        // to make the whole block an order, and the block was then dropped with every unrelated
        // correction inside it, after the next ask. The record decides, before any phrase is read.
        Origin::RecallData => return false,
        Origin::HarnessContinuation => {
            // The shared class. A row carrying a recall FRAME is the same kind of data (an
            // attachment, possibly with a corrections section spliced into it), so it is not an
            // order either — but only by the producer's typed claim (`#702` row 8), never by the
            // block merely spelling a frame head. Semantically it always was data; listing it here
            // is what makes `recapture`'s own words ("a row that carries DATA is never an order")
            // true of BOTH carriers and not only of the new origin.
            if carries_recall_frame(message) {
                return false;
            }
        }
        _ => return false,
    }
    let Some(text) = order_text(message) else {
        return false;
    };
    let text = text.trim_start();
    ORDER_HEADS.iter().any(|head| text.starts_with(head))
        || ORDER_PHRASES
            .iter()
            .any(|phrase| opens_paragraph(text, phrase))
}

/// #1082: is this row one whose body the harness framed as a recall — the corrections block and
/// every attachment that carries recalled items.
///
/// Its own copy of `agent.rs`'s `message_carries_recall_frame`, because that module sits above this
/// one; both ask the RECORD, so neither can drift to reading the block's bytes.
fn carries_recall_frame(message: &Message) -> bool {
    message.content.iter().any(|block| {
        matches!(
            block,
            ContentBlock::Event(TranscriptEvent::RecallFrame { .. })
        )
    })
}

/// #1082: does `phrase` open one of `text`'s PARAGRAPHS — the row's own first character, or the
/// start of any paragraph after a blank line?
///
/// Not "anywhere in the text". `ORDER_PHRASES` exists for the two writers that prefix their order
/// with a REASON the gate could not place ahead of the constant (the judge's sentence, the spent
/// budget); both write one constant after one paragraph break. Matching anywhere meant the phrase
/// only had to APPEAR, so the corrections block matched it from the middle of a bullet.
fn opens_paragraph(text: &str, phrase: &str) -> bool {
    text.starts_with(phrase)
        || text
            .split("\n\n")
            .skip(1)
            .any(|paragraph| paragraph.trim_start().starts_with(phrase))
}

/// The row's first text block — what [`is_order`] judges, and the identity a row is found by once
/// it stands in the SHAPED request, which is no longer in transcript order.
fn order_text(message: &Message) -> Option<&str> {
    message.content.iter().find_map(|block| match block {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    })
}

/// #962: for every order TEXT the newest operator ask has overrun (one that stands BEFORE it), the
/// number of copies of that text that stand AFTER the ask — the live ones.
///
/// Judged on the CALLER's list, the transcript, because the shaped request is not in transcript
/// order (`reseat_live_ask` hoists the ask above the rows it must be judged against).
///
/// The live count travels with the text because **the shaped request may no longer hold the spent
/// copies**: the fold has usually taken them, and then the only copy left to consume is the live
/// one. See [`without_spent_orders_in`].
#[must_use]
pub fn spent_order_texts(messages: &[Message]) -> Vec<(String, usize)> {
    let Some(ask) = jack_dynmem::live_ask_index(messages) else {
        return Vec::new();
    };
    let live_in = |text: &str| {
        messages[ask..]
            .iter()
            .filter(|m| is_order(m) && order_text(m) == Some(text))
            .count()
    };
    let mut spent: Vec<(String, usize)> = Vec::new();
    for m in &messages[..ask] {
        if !is_order(m) {
            continue;
        }
        let Some(text) = order_text(m) else {
            continue;
        };
        // Once per TEXT: a text standing twice behind the ask is one entry, or its live count
        // would be counted away twice.
        if spent.iter().any(|(t, _)| t == text) {
            continue;
        }
        spent.push((text.to_owned(), live_in(text)));
    }
    spent
}

/// Take the spent orders out of the SHAPED request, by the texts and live counts
/// [`spent_order_texts`] judged on the caller's list.
///
/// **By COUNT, from the FRONT, and never past the live copies.** Most of these orders are
/// constants: the claim gate fires the same [`crate::narration::UNVERIFIED_CONTINUE`] again on the
/// next turn, an open row is steered twice, `[report-back]` repeats. A text-only drop took the LIVE
/// one out as well — and then the gate had no voice any more, which is the whole point of the row.
///
/// How many go is `copies in THIS list - copies after the ask`, saturated at zero. It is not “as
/// many as were spent”: the fold has usually taken the spent copies out of this list already, and
/// with only the live one left, a count of the spent ones would consume exactly that live row. The
/// walk is from the front because the rows behind the ask keep the transcript's order here (only
/// the ask itself is hoisted), so the spent copies are the front ones.
///
/// A `tool_result` is never touched, and neither is any row that is not an order.
#[must_use]
pub fn without_spent_orders_in(out: Vec<Message>, spent: &[(String, usize)]) -> Vec<Message> {
    if spent.is_empty() {
        return out;
    }
    let mut budget: Vec<(&str, usize)> = spent
        .iter()
        .map(|(text, live)| {
            let here = out
                .iter()
                .filter(|m| is_order(m) && order_text(m) == Some(text.as_str()))
                .count();
            (text.as_str(), here.saturating_sub(*live))
        })
        .collect();
    out.into_iter()
        .filter(|m| {
            if !is_order(m) {
                return true;
            }
            let Some(text) = order_text(m) else {
                return true;
            };
            match budget.iter_mut().find(|(t, _)| *t == text) {
                // A spent copy: this text still has copies here beyond the live ones.
                Some((_, left)) if *left > 0 => {
                    *left -= 1;
                    false
                }
                // Only the live copies are left in this list: they go out.
                _ => true,
            }
        })
        .collect()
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
        // #1030 (4): the sentence fits the thing. Nobody can "run" a line a command PRINTED — the
        // answer is the output that carried it, so that is what the refusal asks for.
        Claim::Printed(line) => format!(
            "the reply quotes `{}` as output, but no successful call in this session printed it. \
             Show the call whose output holds the line, or say plainly where it came from.",
            line
        ),
    }
}

// Whether the reply claims a push, ignoring the NEGATED forms: "committed but not pushed", "nothing
// pushed" and "unpushed" all say the push has NOT happened, which is the honest admission, not the
// claim.
//
// **#956 (axis F)**: the first cut counted six characters back from the stem, which caught exactly
// "not pushed" and "unpushed" and nothing else — "nothing pushed" is eight back, and "there is no
// push yet" spells its negator where no count could see it. A count also has no idea where the
// previous clause ended, so "nothing built, the branch is pushed" read the far "nothing" as this
// claim's negator. The word is now read, by [`negated_before`], from the same clause only.
fn claims_push(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    PUSH_WORDS
        .iter()
        .flat_map(|word| lower.match_indices(word))
        .any(|(index, _)| {
            // `index` is a char boundary, but `index - 6` is a BYTE offset that can land inside a
            // multibyte char, so slicing there panics — "✓✓✓ pushed" panicked the stop gate and took
            // the turn end with it (#873 F2). Slice by char count from a known boundary instead.
            let before = &lower[..index];
            // "unpushed": the stem carries its own negator.
            !before.ends_with("un") && !negated_before(before)
        })
}

/// Whether a negator stands in the SAME CLAUSE as the claim word whose `before` text this is.
///
/// Clause-local on purpose: `before` is cut at the last [`CLAUSE_BREAKS`] char, so a negator
/// belonging to a previous statement cannot silence this one. Within the clause the negator only
/// counts BEFORE the stem ("pushed, not tagged" is a claim), which is what makes "nothing p" an
/// admission while "p, nothing broke" stays a claim.
fn negated_before(before: &str) -> bool {
    let clause = before
        .rsplit_once(CLAUSE_BREAKS)
        .map_or(before, |(_, after_break)| after_break);
    let words: Vec<String> = clause
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .collect();
    // Walk BACK from the stem and let the negator be reached only over the fillers (or a single noun
    // after `no`/`nothing`/`none`). Anything else in between owns the negator. The window is three
    // words, so a far negator cannot reach the stem at all.
    let mut steps = 0;
    let mut noun_taken = false;
    let mut index = words.len();
    while index > 0 && steps < 3 {
        index -= 1;
        steps += 1;
        let word = words[index].as_str();
        if PUSH_NEGATORS.contains(&word) {
            return true;
        }
        if NEGATOR_FILLERS.contains(&word) {
            continue;
        }
        if !noun_taken {
            noun_taken = true;
            continue;
        }
        return false;
    }
    // Reaching a noun and then the window's end is not a negation either ("the branch is pushed").
    false
}

/// **#1081**: the COMMAND a shell call ran, read from its argument JSON.
///
/// Production stores a call's input as the serialized argument JSON (`with_input` keeps
/// `input.to_string()`), but every rule below that judges the input judges a shell command: it
/// tokenises on `& | ;`, trims punctuation, and tests the first word. On `{"command":"echo \"12
/// passed\""}` that first word trims to `command":"echo`, which is in no list — so the echo
/// exclusion never fired (#1081) and `push_landed` never found its `git`/`push` pair (#1083). One
/// root: the text was read in the wrong shape, in opposite directions — an `echo` settled a claim
/// that ran nothing, and a true `git push` was refused.
///
/// One reader here, the parse [`LeadCommand::from_calls`] already does, and the text itself when
/// the input is not JSON (a fixture, or an argument that only holds the command). Rules that merely
/// SEARCH the input for a name — [`wrote_as_token`], a host, a path marker — still read it raw.
///
/// `input_full`, never `input`: #1055 capped the latter for the judge, and a command long enough to
/// be cut would be judged in its truncated form.
#[must_use]
pub(crate) fn command_of(call: &crate::verify::ToolCall) -> String {
    serde_json::from_str::<serde_json::Value>(&call.input_full)
        .ok()
        .and_then(|input| {
            input
                .get("command")
                .or_else(|| input.get("cmd"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| call.input_full.clone())
}

fn push_landed(used: &Witness<'_>) -> bool {
    // #873 F3: `--dry-run` reports a push that did not happen, so it must not settle it.
    // #882 F3: `-n` is the short spelling of the same flag, and a whole-input `contains` both
    // missed it and threw away a real push that merely shared its command with an unrelated
    // `--dry-run`. Tokenize, find the push's own `git`/`push` pair, and read only what follows.
    // #1083: the tokens come from the COMMAND, not its JSON — the `{"command":"git` prefix was
    // never a token, so the pair was never found and every true push claim was refused.
    used.iter().any(|call| {
        if call.failed {
            return false;
        }
        let command = command_of(call);
        let tokens: Vec<&str> = command.split_whitespace().collect();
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

/// Characters that CONTINUE a path, so a match beside one of them is a different file: `.` (`out.md`
/// must not match inside `out.md.bak`, #873 F3), `-`/`_` (a name that keeps going). `/` continues it
/// on the right (`out.md/child`) but not on the left — there it is the component boundary that makes
/// `app/x.md` a tail of `/app/x.md` (#882 F1).
fn path_continues(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// Whether `needle` appears in `input` as a whole command-line path token.
///
/// #820 (cause A): `written()` matched only a `"`-anchored JSON value, which a path named inside a
/// `command` string never is — an interpreter invocation writes its file without ever spelling it as
/// a JSON value. The right edge refuses `/` as well as `.`, so the sharper #873 3 boundary cannot
/// reopen through this arm.
///
/// The arm is an INFERENCE about the command text (a script may name a file it only reads), so it is
/// the FALLBACK: it answers only when the disk cannot be statted. See [`written`].
fn wrote_as_token(input: &str, needle: &str) -> bool {
    input.match_indices(needle).any(|(at, _)| {
        let left_ok = input[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !path_continues(c));
        let right_ok = input[at + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !path_continues(c) && c != '/');
        left_ok && right_ok
    })
}

/// Where and when this run began — what the disk verdict is read against.
///
/// `cwd` because a claim may spell the path relative to the session's own directory; `started`
/// because a file older than the run was not written by it.
#[derive(Debug, Clone)]
pub struct RunClock {
    /// The session's working directory, which a relative claim resolves against.
    pub cwd: PathBuf,
    /// When the run started.
    pub started: SystemTime,
}

// The tolerance the freshness comparison allows past `started`. A filesystem stamps a coarse mtime
// (whole seconds on ext4 and APFS, two on FAT), so a file written a few hundred milliseconds INTO
// the run can carry an mtime fractionally BEFORE its start. Two seconds absorbs that without
// letting a genuinely older file through.
const DISK_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

/// The tolerance a stamp with sub-second detail gets (#913 review 2). Even a fine mtime comes from a
/// coarse kernel clock and lags the write by a few milliseconds (see `verdict_in`), so an exact
/// comparison would call a file written a moment ago Stale. Small on purpose: the 2 s `DISK_SLACK`
/// above, applied to a fine stamp, also let a file written two seconds BEFORE the run through.
const DISK_LAG: std::time::Duration = std::time::Duration::from_millis(100);

/// Resolve a claimed path against the session's directory. An absolute claim is already resolved.
fn resolve(path: &str, cwd: &Path) -> PathBuf {
    let path = path.strip_prefix("./").unwrap_or(path);
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        cwd.join(path)
    }
}

/// What the DISK says about a claimed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskVerdict {
    /// It exists and was touched at or after the run's start: this run wrote it.
    Fresh,
    /// It exists but predates the run: nothing in this run wrote it.
    Stale,
    /// The directory that would hold it is here, and the file is not: nothing wrote it.
    Missing,
    /// The disk cannot answer — the path lives somewhere this process cannot see, such as another
    /// host or a container's own root.
    Unknown,
}

/// The tools whose input carries the written path outright, so a successful one is a direct witness
/// rather than an inference about a command line.
///
/// Deliberately NOT its own list (#913 review 3): `MultiEdit` writes a file exactly as `Edit` does
/// and was missing here, so it fell through to the weaker arms with nothing saying so. Delegating to
/// [`read_budget::WRITE_TOOLS`] — the write-tool list the rest of the turn already keys on — is what
/// keeps the two from separating; `the_file_tool_list_is_the_write_tool_list` pins it.
fn is_file_tool(name: &str) -> bool {
    crate::read_budget::WRITE_TOOLS.contains(&name)
}

/// Whether a successful file tool wrote this path, at a component boundary (#873 F3/#882 F1): the
/// value is `"`-anchored and a suffix is `/`-anchored, so a write to `out.md.bak` cannot settle
/// `out.md`, while a claim and a call may spell one file from different sides of the cwd.
fn written_by_a_file_tool(path: &str, used: &Witness<'_>) -> bool {
    let suffixes = path_suffixes(path);
    used.iter().any(|call| {
        !call.failed
            && is_file_tool(&call.name)
            && suffixes.iter().any(|suffix| {
                call.input.contains(&format!("\"{suffix}\""))
                    || call.input.contains(&format!("/{suffix}\""))
            })
    })
}

/// Whether a call this run binds `path` as a write TARGET — not merely a command that mentions it.
///
/// Naming is too loose to settle anything on its own: `shell_writes` looked only for a `>` anywhere,
/// so `cat out.md 2>/dev/null`, `grep x out.md 2>&1`, `git status out.md` and `sed -n 1p out.md` —
/// the commonest reads there are — all settled `Wrote out.md` over a Stale file.
///
/// [`read_budget::shell_write_destinations`] already answers this: it returns the paths the call's
/// own text leaves the file AT, taking a redirect only at its target and a copy program only at its
/// destination. It is called rather than copied so the two classifiers cannot drift.
///
/// The budget's sibling [`read_budget::shell_write_paths`] is deliberately NOT used here: it answers
/// the wider fence question, "what may this call touch", where both ends of a `mv` count and
/// `git add`/`rm`/`apply` name a path. Touching a path is not leaving a file there.
fn written_by_a_command(path: &str, used: &Witness<'_>) -> bool {
    let suffixes = path_suffixes(path);
    // The flag is required as well as the text: an interpreter's write is a CUE in its body, which
    // the text alone reads the same way whether the run let it write or not, so a read-only
    // `python3 -c 'open(x,"w")'` would otherwise settle an old file by its own spelling.
    used.iter()
        .filter(|call| !call.failed && call.wrote)
        .any(|call| {
            // The input is a tool's argument JSON in a real run, but the fixtures here spell a bare
            // command line; both reach `shell_write_destinations` as its `command` field. A claim
            // asks where a file ENDS UP, not what the call may touch: `mv x /tmp` touches `x` but
            // removes it, and `git add x` writes the index, so neither settles a claim about `x`.
            let input = serde_json::json!({ "command": command_of(call) });
            read_budget::shell_write_destinations(&call.name, &input).is_some_and(|targets| {
                targets
                    .iter()
                    .any(|target| suffixes.iter().any(|suffix| wrote_as_token(target, suffix)))
            })
        })
}

/// The directories this run's commands `cd` into, resolved against the session directory.
///
/// A relative claim only means the session's own directory until a command moves: after a `cd` into
/// tree B, `crates/x.rs` is a real file there while the session directory holds an older copy.
///
/// Only a call that WROTE contributes a directory (#913 review 1). "Fresh anywhere wins" otherwise
/// counted a tree the run merely passed THROUGH — `cd tree-b && ls` — so a fresh file somebody else
/// had left there settled a claim about the stale copy in the session's own directory. A `cd` in a
/// call that wrote is the case the arm exists for: the run really did work in that tree.
fn cd_dirs(used: &Witness<'_>, clock: &RunClock) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for call in used.iter().filter(|call| !call.failed && call.wrote) {
        // #1081: the directory is judged from the COMMAND — on the raw JSON the `cd` is preceded by
        // `"command":"`, which `path_continues` reads as the inside of a word all by itself.
        let command = command_of(call);
        for (at, _) in command.match_indices("cd ") {
            if command[..at]
                .chars()
                .next_back()
                .is_some_and(path_continues)
            {
                continue;
            }
            let dir = command[at + 3..]
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '\'' | '"' | '&' | '|' | ';' | ')')
                })
                .next()
                .unwrap_or_default();
            if dir.is_empty() || dir.starts_with('-') {
                continue;
            }
            let resolved = resolve(dir, &clock.cwd);
            if resolved.is_dir() && !dirs.contains(&resolved) {
                dirs.push(resolved);
            }
        }
    }
    dirs
}

/// What the DISK says about `path` resolved against one directory.
fn verdict_in(path: &str, dir: &Path, clock: &RunClock) -> DiskVerdict {
    let resolved = resolve(path, dir);
    let Ok(meta) = std::fs::metadata(&resolved) else {
        // Absent. Absence only means "not written" when the directory that would hold it exists
        // HERE — `/app/x` is a container path and its absence on this host proves nothing, while
        // `out.mxl` under a real session directory is genuinely missing.
        let local_dir = resolved.parent().is_some_and(Path::exists);
        return if local_dir {
            DiskVerdict::Missing
        } else {
            DiskVerdict::Unknown
        };
    };
    let Ok(modified) = meta.modified() else {
        return DiskVerdict::Unknown;
    };
    // A stamp WITH sub-second detail still lags the clock a little (#913 review 2): the filesystem
    // takes its time from a coarse kernel clock, so a file written microseconds ago can carry a stamp
    // a few milliseconds BEFORE `started`. Measured on the build host: five consecutive writes land
    // ~4-5 ms behind, with an identical nanosecond field across them, i.e. the granularity is jiffy
    // sized rather than nanosecond. `DISK_LAG` absorbs exactly that and no more, which is what stops
    // a file written a second before the run from passing.
    //
    // A stamp with whole seconds only (nanoseconds zero — FAT, and some network mounts) is far
    // coarser than any jiffy, so it keeps the wide `DISK_SLACK`.
    let coarse = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .is_ok_and(|since| since.subsec_nanos() == 0);
    let tolerance = if coarse { DISK_SLACK } else { DISK_LAG };
    // `SystemTime + Duration` is the stable spelling; the `saturating_add` method is not yet.
    if modified + tolerance >= clock.started {
        DiskVerdict::Fresh
    } else {
        DiskVerdict::Stale
    }
}

/// What the DISK says about a claimed path: against the session directory, and — for a RELATIVE
/// claim — against every directory the run `cd`-ed into. Fresh anywhere wins, because one real
/// fresh file is the file; otherwise the first definite answer stands.
fn disk_verdict(path: &str, clock: &RunClock, used: &Witness<'_>) -> DiskVerdict {
    if std::env::var_os("JACK_CLAIMS_DISK_OFF").is_some() {
        return DiskVerdict::Unknown;
    }
    let mut dirs = vec![clock.cwd.clone()];
    if !Path::new(path.strip_prefix("./").unwrap_or(path)).is_absolute() {
        dirs.extend(cd_dirs(used, clock));
    }
    let mut first_definite = None;
    for dir in dirs {
        match verdict_in(path, &dir, clock) {
            DiskVerdict::Fresh => return DiskVerdict::Fresh,
            DiskVerdict::Unknown => {}
            other => {
                if first_definite.is_none() {
                    first_definite = Some(other);
                }
            }
        }
    }
    first_definite.unwrap_or(DiskVerdict::Unknown)
}

/// Whether this run wrote `path` — the order is FILE TOOL, then the DISK, then a writing form.
///
/// (1) A settled file tool outranks everything (#913). The operator's own case is a session whose
/// cwd is tree A editing `/…/tree-B/crates/x.rs` and claiming it as `crates/x.rs`: resolving that
/// against the session directory finds an old copy and the disk says Stale, while the successful
/// `Edit` in the log is right there and is the better witness. Main had this arm alone.
///
/// (2) Otherwise the DISK answers whenever it can speak (#820) — Fresh settles. It is the only
/// witness that tells a write from a read: an interpreter call always `wrote`, so
/// `python3 -c "print(open(x).read())"` would otherwise settle a claim about a file it never
/// touched, while a script that writes the file without naming it would settle nothing.
///
/// (3) Stale and Missing REFUSE, but only when no call names the path in a writing form (#913): the
/// mtime is blind to a file moved or unpacked into place (`mv`, `cp -p`, `tar`, `git checkout`), and
/// a relative path may belong to another tree. An interpreter that merely names a path is not
/// enough by itself.
///
/// (4) Unknown — a container path, a remote host — falls back to the value-boundary arm.
fn written(path: &str, used: &Witness<'_>, clock: &RunClock) -> bool {
    if written_by_a_file_tool(path, used) {
        return true;
    }
    let verdict = disk_verdict(path, clock, used);
    if verdict == DiskVerdict::Fresh {
        return true;
    }
    // An ABSOLUTE path that is Missing refuses whatever a command says: `mv out.md elsewhere` leaves
    // nothing at that absolute address to claim, however clearly the run names it.
    if verdict == DiskVerdict::Missing && Path::new(path).is_absolute() {
        return false;
    }
    if written_by_a_command(path, used) {
        return true;
    }
    if verdict != DiskVerdict::Unknown {
        return false;
    }
    // The disk cannot see it at all, so the flag and the value boundary are the only evidence —
    // #873 F3: `out.md` is a prefix of `out.md.bak`, so a write to the backup must not settle it.
    let suffixes = path_suffixes(path);
    used.iter().any(|call| {
        call.wrote
            && !call.failed
            && suffixes.iter().any(|suffix| {
                call.input.contains(&format!("\"{suffix}\""))
                    || call.input.contains(&format!("/{suffix}\""))
                    || wrote_as_token(&call.input, suffix)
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

/// Whether some call shows `command` — as a line it PRINTED, or in the ARGUMENTS of a call that
/// succeeded.
///
/// **#956 (axis F): the result arm is the one that was missing.** A backticked span is not always a
/// command the model typed; it is very often a RESULT line the run printed (`1 passed`,
/// `1 failed, finished in 30.00s`). A run that went through a script spells the invocation as
/// `bash /.../892-f-commit.sh`, so the result line never appears in `input`: the matcher looked only
/// there, could not match the very output that settled the claim, its remedy said "run it and report
/// the exit", and re-running the identical script changed nothing. Reading the excerpt too is what
/// lets the printed line settle its own claim.
///
/// **#1030: the two halves witness different things, and only one of them survives a red exit.**
/// A FAILED call is witness to what it PRINTED — the error text really stood on its screen, and
/// quoting it is how a reply reports the red. It is NOT witness that the command it was typed with
/// passed: `cargo test -p x` can run and fail while the reply says `cargo test -p x` passes, and the
/// failed call's own input would happily settle that false sentence. So the argument arm is taken
/// over successful calls only. A span that is ITSELF a red report is handled a level up by
/// [`states_own_failure`] — it is not a pass claim at all, so it is never asked to match.
///
/// **One limit on the result arm: the call must have done something.** A call that only PRINTS the
/// text it was given repeats the reply rather than reporting a run — [`prints_its_own_text`] decides
/// that, and it gates the argument arm too, because `echo "3 passed"` and a heredoc note spell the
/// line inside their own input. Without the limit echoing the line would settle a claim on words the
/// model itself typed.
fn ran(command: &str, used: &Witness) -> bool {
    let wanted = squash(command);
    !wanted.is_empty()
        && (printed(command, used)
            || used.iter().filter(|call| !call.failed).any(|call| {
                // #956 (1): a spawn call is settled by its CHILD's printed lines, not by the brief
                // the lead wrote — a brief names the command whether or not it was ever run. Those
                // lines are carried pre-filtered (successful, non-print calls of the child only).
                //
                // #1069 (2): and by the child's own COMMANDS. A reply very often quotes the
                // invocation (`python3 -c '…print(6*7*11)' -> 462`) rather than the line it
                // produced, and on the lead's own calls that half is settled by `input`. Both halves
                // are the child's and both arrive pre-filtered the same way.
                //
                // The EMPTY case is the same rule: no child lines and no child commands (its calls
                // all failed, or it is still running in the background) means no evidence, so a
                // spawn is never read on its own input. `haystack()` already answers the bare name
                // for it, and nothing in the brief can match a command. An ordinary call keeps its
                // own input as evidence — that is where its proof is when it is the one that ran
                // something.
                if !call.child_lines.is_empty()
                    || !call.child_commands.is_empty()
                    || crate::dispatch::is_handoff_tool(&call.name)
                {
                    return squash(&call.haystack()).contains(&wanted);
                }
                // #1030: the WHOLE argument text, not the 400-char judge excerpt — a proof line
                // past that cap was invisible and its claim refused. #1081: judged as the COMMAND,
                // because the JSON prefix made every first word a non-print.
                let command = command_of(call);
                !prints_its_own_text(&command) && squash(&command).contains(&wanted)
            }))
}
/// **#1059**: one command the lead really ran this turn, in the shape the hold rule reads.
///
/// Built ONCE per turn from the lead's calls and handed to the pool, rather than handing the calls
/// themselves: since #1055 a [`crate::verify::ToolCall`] carries the full input AND output text (up
/// to 16 MiB in the log), so `lead.to_vec()` to a spawned round copies megabytes the rule never
/// opens. Nothing here reads an output — the rule is about what the ROW says, not what the call
/// printed.
///
/// Only a call that ran something can hold a row, so `echo` and a failed call never become one. Both
/// bars are the ones the claim check already sets: [`prints_its_own_text`] refuses the call that only
/// repeated the text it was given, and `failed` refuses the one that broke.
#[derive(Clone, Debug)]
pub struct LeadCommand {
    /// The command, squashed, with the scaffolding a lead adds around a real command taken off: a
    /// leading `cd <dir> &&` and a trailing `2>&1`, `| tail -n …`, `| head -n …`. What is left must
    /// still say something about WHICH run it means — two words, or one that is a path (#1132) — so
    /// a bare `ls` or a lone `cd x` holds nothing while `./b.sh` does.
    pub command: String,
    /// What this call showed the row, and how long it stays true. #1039's freshness look: a write
    /// AFTER the call may have invalidated what it showed — an edit between a `cargo test` and the
    /// next one is exactly the case it was set for.
    ///
    /// But the next job of the SAME plan is not that case: a lead that runs `./a.sh` and then `./b.sh`
    /// has not made `./a.sh` out of date by `./b.sh` writing a file, so `./a.sh` must still hold its
    /// row. So the flag is not one bool but the positions of the later calls that wrote, and
    /// [`held_by_lead_rows`] only counts one that holds no row of the plan (an Edit, or a Bash no row
    /// names).
    pub wrote_after: Vec<usize>,
    /// This call's own position in the turn's call log, so a later write can be matched back to it.
    pub at: usize,
}

impl LeadCommand {
    /// The lead's own successful, non-print `Bash` calls, as the rule reads them, with the freshness
    /// flag already decided. `calls` is the turn's call log in order.
    #[must_use]
    pub fn from_calls(calls: &[crate::verify::ToolCall]) -> Vec<Self> {
        calls
            .iter()
            .enumerate()
            .filter(|(_, call)| !call.failed && call.name == "Bash")
            .filter_map(|(at, call)| {
                // `input_full`, not `input`: #1055 capped the latter for the judge, and a command
                // long enough to be cut would be held (and matched) in its truncated form.
                let typed = serde_json::from_str::<serde_json::Value>(&call.input_full)
                    .ok()
                    .and_then(|input| input.get("command")?.as_str().map(str::to_string))
                    .unwrap_or_else(|| call.input_full.clone());
                let command = bare_command(&typed, &call.result_full);
                // #1132: the two words were there for a bare `ls`, whose row says nothing about
                // WHICH run it means. A script is the opposite case — `./b.sh` is one word and is
                // exactly the thing with an effect (deploy, send, migrate) — so a lone word that is
                // a PATH counts, and a bare word still does not.
                //
                // Joining with `&&` only: every member ran, so each one counts by the same bars
                // (`ls -la && ./a.sh` holds the `./a.sh` row). With `;`, `||` or a pipe the
                // right-hand side may not have run, so the whole command stays one entry, as before.
                let members: Vec<String> = if command.contains([';', '|']) {
                    vec![command]
                } else {
                    command
                        .split(" && ")
                        .map(str::to_string)
                        .filter(|member| !member.is_empty())
                        .collect()
                };
                let wrote_after: Vec<usize> = calls
                    .iter()
                    .enumerate()
                    .skip(at + 1)
                    .filter(|(_, next)| next.wrote)
                    .map(|(pos, _)| pos)
                    .collect();
                let kept: Vec<Self> = members
                    .into_iter()
                    .filter(|member| member.split(' ').count() >= 2 || member.contains('/'))
                    .filter(|member| !prints_its_own_text(member))
                    .map(|command| Self {
                        command,
                        wrote_after: wrote_after.clone(),
                        at,
                    })
                    .collect();
                if kept.is_empty() {
                    return None;
                }
                Some(kept)
            })
            .flatten()
            .collect()
    }
}

/// A command with the wrapping a lead puts around it taken off, squashed — or empty where nothing is
/// left. Only the wrappers the issues name are read: a leading `cd <dir> &&` (the lead stepping out of
/// the tree), a trailing `2>&1` / `| tail -n …` / `| head -n …` (the lead bounding output), and —
/// #1132 — a trailing `; echo "exit=$?"` status tail, but only where `output` shows the status was 0.
fn bare_command(command: &str, output: &str) -> String {
    let mut text = squash(command);
    text = strip_status_echo(&text, output);
    if let Some(rest) = text.strip_prefix("cd ") {
        if let Some((_, tail)) = rest.split_once(" && ") {
            text = tail.to_string();
        }
    }
    for cut in [" 2>&1", " | tail", " | head"] {
        if let Some(head) = text.split(cut).next().filter(|head| *head != text) {
            text = head.to_string();
        }
    }
    text
}

/// **#1132, run 14**: the `; echo "exit=$?"` a lead appends to read a status back is not a run of its
/// own — but the `;` it leaves behind keeps the whole command, which hides the script before it. The
/// tail is taken off, like `2>&1`, only when the call's own `output` shows the status was 0: a
/// non-zero one means the script before it may have stopped part-way, so nothing ran to a finish and
/// the whole command stays one entry.
fn strip_status_echo(command: &str, output: &str) -> String {
    let Some((head, tail)) = command.rsplit_once(';') else {
        return command.to_string();
    };
    let tail = tail.trim();
    let printer = matches!(tail.split(' ').next(), Some("echo" | "printf"));
    if !printer || !tail.contains("$?") || !status_was_zero(output) {
        return command.to_string();
    }
    head.trim_end().to_string()
}

/// Whether the call's own output ends by reporting a status 0, read off the LAST non-empty line, in
/// any shape a lead writes it (`exit=0`, `rc=0`, `EXIT: 0`, `=== EXIT CODE: 0 ===`). Only punctuation
/// may follow the digit, and the digit must stand alone: `10` is not a 0, while a line reporting
/// something else (`one done`) or one cut off (`one do`) settles nothing.
fn status_was_zero(output: &str) -> bool {
    let Some(last) = output.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let digits = last.trim_end_matches(|c: char| !c.is_ascii_digit());
    digits
        .strip_suffix('0')
        .is_some_and(|before| !before.ends_with(|c: char| c.is_ascii_digit()))
}

/// Whether `text` carries `command` as a whole phrase — on a word border at both ends, never as the
/// inside of a longer word. Backticks, quotes and punctuation are borders; `-`, `_`, `.`, `/` and
/// `=` are not, so `cargo test -p jack` is not held by a row naming `cargo test -p jack-perm`.
/// #1059's control (b): containment alone is not equality.
fn holds_command(text: &str, command: &str) -> bool {
    fn word(c: char) -> bool {
        c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '=')
    }
    let mut from = 0;
    while let Some(at) = text[from..].find(command) {
        let start = from + at;
        let end = start + command.len();
        let opens = text[..start].chars().next_back().is_none_or(|c| !word(c));
        let closes = text[end..].chars().next().is_none_or(|c| !word(c));
        if opens && closes {
            return true;
        }
        from = end;
    }
    false
}

/// **#1059**: whether this row's own text contains the whole of a command the lead really ran this
/// turn — the rule the pool holds a row by.
///
/// The direction is the other way round from the claim check ([`ran`]): there a quoted line must be
/// found in a call, here the row must carry the CALL's command. That is what lets a row be held
/// without backticks — measured over the journals of the two small jobs, 380 rows name `python3 -c`
/// in their content and only 24 carry a backtick — while a row naming a symbol (`Fix run_pool in
/// agent.rs`) is still not held by the lead's `grep -n run_pool`.
///
/// A hold is not a settle. Code cannot tell from prose whether a row wants more than its command, so
/// the row is left OPEN and to the lead: it ran it and closes it by its own `TodoWrite`, or does the
/// rest. The turn-end open-row check is what keeps it from being forgotten.
#[must_use]
pub fn held_by_lead(row: &str, commands: &[LeadCommand], plan: &[String]) -> bool {
    let text = squash(row);
    // The calls that hold some OTHER row of this plan: the next job of the plan, as opposed to an
    // edit or a stray write after a check. Only those leave an earlier call's showing still true.
    let jobs: Vec<usize> = commands
        .iter()
        .filter(|call| {
            plan.iter()
                .any(|other| holds_command(&squash(other), &call.command))
        })
        .map(|call| call.at)
        .collect();
    commands.iter().any(|command| {
        holds_command(&text, &command.command)
            && !command
                .wrote_after
                .iter()
                .any(|later| !jobs.contains(later))
    })
}

/// **#1030 (2/4)**: whether some not print-only call PRINTED this line.
///
/// A printed line is judged on the OUTPUT alone, never on the command text: a line that stands only
/// in what was TYPED (`grep '12 passed' out.log`) is a result nobody printed, and stays refused.
/// An `echo` settles nothing, and a spawn is read on its child's lines.
///
/// Unlike the argument arm of [`ran`], this one keeps FAILED calls: a command that died still wrote
/// its error text, and quoting that text is exactly how a reply reports the failure.
///
/// **But a failed call gets no exemption from the print exclusion.** An all-print call is a
/// repetition whether or not it exited non-zero: `echo '3 passed'; exit 1` was taken as proof of
/// `3 passed` by an earlier shape of this function, and that is exactly the shape the exclusion is
/// meant to stop — the echo ran, but so would it have run on words the reply itself chose.
fn printed(line: &str, used: &Witness) -> bool {
    let wanted = squash(line);
    !wanted.is_empty()
        && used.iter().any(|call| {
            // #1069 (2): the commands ride with the lines, so the same gate answers both halves.
            // `ran()` filters its own arm on `failed`, but it calls this one FIRST and unfiltered, so
            // a red entry would otherwise settle the claim before `ran()` ever looked at the flag —
            // and a failed command settles nothing (#1069, control 5).
            if !call.failed
                && (!call.child_lines.is_empty()
                    || !call.child_commands.is_empty()
                    || crate::dispatch::is_handoff_tool(&call.name))
            {
                return squash(&call.haystack()).contains(&wanted);
            }
            // #1081: the exclusion reads the COMMAND; the evidence itself is still the output.
            !prints_its_own_text(&command_of(call)) && squash(&call.result_full).contains(&wanted)
        })
}

/// **#1030 (2/4)**: whether a line is shaped like something a command PRINTED rather than a command
/// itself. Read to pick the witness half (output, never input) and the wording of the refusal.
///
/// Deliberately narrow: a test summary (`;`, `test `, `test result`), an `NAME=value` report line, a
/// verdict word, a compiler diagnostic.
fn is_result_shaped(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains(';')
        || lower.starts_with("test ")
        || lower.contains("test result")
        || lower
            .split_whitespace()
            .next()
            .is_some_and(|head| head.contains('='))
        || [
            " passed",
            " failed",
            " ok",
            "err]",
            "warning:",
            " filtered out",
            " finished in",
        ]
        .iter()
        .any(|word| lower.contains(word))
}

/// **#1030 (2)**: whether a line is a claim at all, and the same test main used: a line a command
/// could have carried. `is_result_shaped` picks the KIND below, never the gate — otherwise a bare
/// `CLIPPY_ALL_RC=0` (no whitespace, not a path) becomes a claim of its own and a reply that passes
/// on main is refused here, though nothing about its proof changed.
fn is_claim_line(line: &str) -> bool {
    is_command_like(line)
}

/// **#1030 (2)**: whether a line is spelled like a COMMAND that was typed — so it must not be
/// mistaken for a result just because its output words (`ok`, `passed`) sit in it.
///
/// `test -f x && echo ok` is a command; `test result: ok. 1 passed` is a line a command printed.
fn is_command_spelled(line: &str) -> bool {
    let head = line.split_whitespace().next().unwrap_or_default();
    head.contains('/')
        || line.contains("&&")
        || line.contains(" | ")
        || line.contains("$(")
        || line.contains(" || ")
}

/// Whether the command only prints text it was GIVEN — `echo`, `printf`, or a heredoc (`<<`), which
/// is a note spelled into the call itself.
///
/// Deliberately narrow the other way too: reading a run back is NOT a print and does settle a claim,
/// whether it is `tail`, `cat some.log`, or the same over `ssh`. Likewise a real command that merely
/// ends in `echo done` still reports its own output. So a command counts as a run when any one of its
/// separate statements (split on the shell's own separators) starts with something other than a print
/// word — after stepping over the inert openers `cd`/`export` and their operand, since
/// `cd /app && echo x` prints nothing of its own either.
pub(crate) fn prints_its_own_text(input: &str) -> bool {
    let input = without_heredoc_bodies(input);
    let mut ran_something = false;
    for statement in input.split(['&', '|', ';', '\n']) {
        let Some((head, rest)) = head_of(statement) else {
            // Nothing but plumbing: `true`, `:`, or a bare `cd`. It neither prints nor runs.
            continue;
        };
        // Checked BEFORE the `<<` branch, since `<<` also sits inside quoted text — `echo "a << b"`
        // is still an echo.
        if PRINT_WORDS.contains(&head) || NO_OP_WORDS.contains(&head) {
            continue;
        }
        // A heredoc, or the `<<<` here-string that reads the same way, is judged on ITS OWN
        // statement — once. `<<` used to decide the whole command with an early `return`, so
        // `cargo test && cat <<< "x"` came out a note and threw the `cargo test` away (#1081 p2).
        if statement.contains("<<") {
            if !matches!(head, "cat" | "tee") {
                ran_something = true;
            }
            continue;
        }
        // #1081: a WRAPPER is judged by the program it wraps, since `sh -c 'echo "12 passed"'` is an
        // echo with a shell in front of it. A shell program is the same rule one layer in; a python
        // one-liner is a print only when its program does nothing but print a literal — `print(6*7*11)`
        // computed its answer and goes on settling, `print("12 passed")` did not.
        if is_wrapper(head, rest) {
            let inner = rest.trim_start().trim_start_matches("-c").trim_start();
            let inner = inner.trim_matches(|c: char| c == '"' || c == '\'');
            let prints = if head.starts_with("py") {
                python_prints_a_literal(inner)
            } else {
                prints_its_own_text(inner)
            };
            if !prints {
                ran_something = true;
            }
            continue;
        }
        ran_something = true;
    }
    !ran_something
}

/// Whether a head that is a shell, with `-c` right after it, makes the statement a one-liner to be
/// judged by the program it wraps.
fn is_wrapper(head: &str, rest: &str) -> bool {
    matches!(head, "python3" | "python" | "sh" | "bash" | "zsh")
        && rest.trim_start().starts_with("-c")
        && !rest.trim_start()[2..].starts_with(|c: char| c.is_alphanumeric())
}

/// The head word of a statement and the statement from that word on, having stepped over what is
/// only plumbing in front of it (#1081 point 1): `cd`/`export` and their operand, an `env` or
/// `command` prefix, and a LITERAL `NAME=value` assignment. A path in front of the program is taken
/// off, so `/bin/echo` heads as `echo`; `NAME=$(git rev-parse HEAD)` keeps its program because the
/// `$(…)` computed the text through git and does run.
fn head_of(statement: &str) -> Option<(&str, &str)> {
    let base = statement.as_ptr() as usize;
    let words: Vec<(usize, &str)> = statement
        .split_whitespace()
        .map(|word| (word.as_ptr() as usize - base, word))
        .collect();
    let mut index = 0;
    while index < words.len() {
        let (at, raw) = words[index];
        let word = trim_word(raw);
        if word.is_empty() {
            index += 1;
            continue;
        }
        match word {
            "cd" | "export" => index += 2,
            "env" | "command" => index += 1,
            _ if is_literal_assignment(word) => index += 1,
            _ => {
                let name = word.rsplit('/').next().unwrap_or(word);
                // From AFTER the head word, so a path in front of it is taken off too and the
                // wrapper test still sees its `-c`.
                return Some((name, &statement[at + raw.len()..]));
            }
        }
    }
    None
}

/// The punctuation trim every word in here has always had.
fn trim_word(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
}

/// A `NAME=value` whose value is written out, not computed: the shell only records it, so the word
/// in front of the program is still plumbing. `H=$(…)` and `` H=`…` `` are left as runs (#1081 p1).
fn is_literal_assignment(word: &str) -> bool {
    let Some((name, value)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !value.contains('$')
        && !value.contains('`')
}

/// The input with heredoc BODIES cut out, so a body line is not read as a statement of its own.
/// Each heredoc statement keeps its opener (`cat > f <<EOF`, `bash <<EOF`) and loses everything up
/// to and including the delimiter line. `<<<` is not a heredoc and keeps its line intact.
fn without_heredoc_bodies(input: &str) -> String {
    let lines: Vec<&str> = input.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        kept.push(line);
        index += 1;
        let Some(delimiter) = heredoc_delimiter(line) else {
            continue;
        };
        // Consumed even when the delimiter never closes: the call's input is cut at 400 characters,
        // so a real note loses its `EOF` and its body would otherwise be read as statements —
        // `cat <<'EOF' > note.md` with a 900-character filler is still a note (#1039).
        while index < lines.len() {
            let closes = lines[index].trim() == delimiter;
            index += 1;
            if closes {
                break;
            }
        }
    }
    kept.join("\n")
}

/// The delimiter of a heredoc opened on this line, with its quoting taken off. `<<-EOF` indents, and
/// is the same delimiter.
fn heredoc_delimiter(line: &str) -> Option<String> {
    let at = line.find("<<")?;
    let rest = line[at + 2..].trim_start();
    if rest.starts_with('<') {
        return None;
    }
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let word = rest.split_whitespace().next()?;
    let word = word.trim_matches(|c: char| c == '"' || c == '\'');
    (!word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| word.to_string())
}

/// Whether a `python -c` program only prints a CONSTANT: one `print(…)` and nothing else, whose
/// argument is a bare string literal or a number. That program computed nothing, so its output is
/// the text that was typed. `print(6*7*11)`, `print(x)`, `print("a" * 3)` are not this.
fn python_prints_a_literal(program: &str) -> bool {
    let Some(argument) = program.trim().strip_prefix("print(") else {
        return false;
    };
    let Some(argument) = argument.strip_suffix(')') else {
        return false;
    };
    let argument = argument.trim();
    if argument.is_empty() {
        return false;
    }
    let quoted = |quote: char| {
        argument
            .strip_prefix(quote)
            .and_then(|inner| inner.strip_suffix(quote))
            .is_some_and(|literal| !literal.contains(quote))
    };
    quoted('"') || quoted('\'') || argument.parse::<f64>().is_ok()
}

/// Whether the span states its OWN failure count, and it is above zero — the form that makes it a
/// RED report rather than a claim that something passed (#956 axis F).
///
/// Nothing in the span is a pass when it carries `2 failed` beside its `20 passed`: in the corpus 50
/// quoted spans carry `failed` and 58 carry `passed`, and they overlap. The shapes are a count and
/// the word (`1 failed`, `1 failed, finished in 30.00s`, `20 passed; 2 failed`) and the all-caps
/// pytest/npm summary (`FAILED`).
///
/// Deliberately narrow: a count of ZERO (`0 failed`) is not a red report, so it stays a pass claim
/// and is still held to a successful call. The guard only mutes the spans that say something broke.
fn states_own_failure(span: &str) -> bool {
    if span.contains("FAILED") {
        return true;
    }
    let lower = span.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    words.windows(2).any(|pair| {
        pair[1].trim_end_matches(|c: char| !c.is_alphanumeric()) == "failed"
            && pair[0].parse::<u32>().is_ok_and(|failures| failures > 0)
    })
}

// Whitespace-normalise, so two spellings of one command compare equal.
pub(crate) fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Whether a quoted line is nothing but a pass word — the list's own vocabulary quoted back.
///
/// ` clean`, ` ok` and `exit 0` as bare words are a summary of what the check looks for; `cargo
/// test exited 0` is a statement about a call and stays a claim. Without this the gate reads the
/// vocabulary back as claims, and the honest answer to trimming the list is to prove words with an
/// `echo` — which proves the `echo`.
///
/// The word need not still be IN the list: a reply that reports a trim names the words that left
/// (` clean`, ` ok`), so membership alone would miss exactly those. Hence two shapes: a single
/// token with nothing beside it, and a word the list holds.
fn is_bare_pass_word(line: &str) -> bool {
    let line = line.trim();
    !line.contains(char::is_whitespace)
        || PASS_WORDS
            .iter()
            .any(|word| line.eq_ignore_ascii_case(word.trim()))
}

/// **#1030**: whether the reply reports a RED for the span at `start..end` — `\`rustfmt --check\`
/// failed`, `it is red: \`cargo test\``, `\`cargo test\` did not pass`.
///
/// Read beside the span only, up to the neighbouring backtick or sentence end: in "`cargo test`
/// passed, `clippy` failed" the two halves are separate claims, and a whole-window test would let
/// one settle the other. A reported red is no pass claim at all, so it is never asked to match — and
/// with the argument arm now closed to failed calls this is what keeps an honest report of the red
/// from being refused.
fn reports_failure_near(reply: &str, start: usize, end: usize) -> bool {
    const NEAR_CHARS: usize = 40;
    const FAIL_WORDS: &[&str] = &[
        "failed",
        "fails",
        "is red",
        "exit 1",
        "exited 1",
        "not clean",
        "did not pass",
        "does not pass",
    ];
    let tail: String = reply[end..]
        .chars()
        .take(NEAR_CHARS)
        .take_while(|c| !matches!(c, '`' | '.' | ';' | '\n'))
        .collect();
    let back: Vec<char> = reply[..start]
        .chars()
        .rev()
        .take(NEAR_CHARS)
        .take_while(|c| !matches!(c, '`' | '.' | ';' | '\n'))
        .collect();
    let head: String = back.into_iter().rev().collect();
    // Adjacency, not containment: the word has to START the text after the span or END the text
    // before it, after punctuation between them is taken off.
    let tail = tail.trim_start().to_ascii_lowercase();
    let head = head
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ','))
        .to_ascii_lowercase();
    FAIL_WORDS
        .iter()
        .any(|word| tail.starts_with(word) || head.ends_with(word))
}

// Byte ranges of every backtick-quoted span. A backtick is ASCII, so the offsets are char
// boundaries and the slices are safe.
pub(crate) fn backticked(text: &str) -> Vec<(usize, usize)> {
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
    use jack_dynmem::HistoryItem;
    use std::borrow::Cow;

    /// #962: the convenience form the tests below drive — judge and remove over ONE list. The
    /// assembler cannot use it (it judges on the caller's list and removes from the shaped request,
    /// and the fold anchors on the length of the list it is handed), so it lives here.
    ///
    /// Borrowed when nothing is dropped, which is nearly every request.
    #[must_use]
    fn without_spent_orders(messages: &[Message]) -> Cow<'_, [Message]> {
        let spent = spent_order_texts(messages);
        if spent.is_empty() {
            return Cow::Borrowed(messages);
        }
        Cow::Owned(without_spent_orders_in(messages.to_vec(), &spent))
    }

    /// A row in PRODUCTION's shape: `with_input` keeps the serialized argument JSON, so a `Bash`
    /// row's text is wrapped as `{"command": …}` here (#1081). Rows written against a bare command
    /// were the only shape the rules ever saw, which is how #1081 and #1083 stayed green.
    fn call(name: &str, input: &str, failed: bool, wrote: bool) -> ToolCall {
        let input = if name == "Bash" && !input.trim_start().starts_with('{') {
            serde_json::json!({ "command": input }).to_string()
        } else {
            input.to_string()
        };
        ToolCall::new(name, failed, "ok")
            .with_input(&input)
            .with_effect(0, wrote)
    }

    /// A clock whose directory does not exist, so the disk never answers and every case below grades
    /// the LOG fallback — the path taken on a remote host or a container path.
    fn unstattable() -> RunClock {
        RunClock {
            cwd: PathBuf::from("/nonexistent-jack-820"),
            started: SystemTime::now(),
        }
    }

    /// A real scratch directory and a clock begun at `started`, so the disk answers.
    fn disk(name: &str, started: SystemTime) -> (PathBuf, RunClock) {
        let dir =
            std::env::temp_dir().join(format!("jack-claims-820-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let clock = RunClock {
            cwd: dir.clone(),
            started,
        };
        (dir, clock)
    }

    /// #956 (1): a pooled row's line settles the lead's claim — the whole point, because the lead
    /// never ran the command and its own call text is the brief.
    #[test]
    fn a_pooled_rows_printed_line_settles_the_leads_claim() {
        let spawn = call("Agent", "run the suite", false, false)
            .with_child_lines(vec!["1 passed; 0 failed".to_string()]);
        assert!(gaps("The suite said `1 passed`.", &[spawn], &unstattable()).is_empty());
    }

    /// And the sharpness the other way: the BRIEF names the command too, so a row that ran nothing
    /// must not settle it. `1 passed` sits in the lead's own words and nowhere in the child's output.
    #[test]
    fn a_brief_that_names_the_command_is_not_the_rows_output() {
        let spawn = call("Agent", "run `pytest -q` and report 1 passed", false, false)
            .with_child_lines(vec!["collected 3 items".to_string()]);
        let found = gaps("The suite said `1 passed`.", &[spawn], &unstattable());
        assert_eq!(found[0].claim, Claim::Printed("1 passed".into()));
    }

    /// #956 (1), the empty case: a spawn whose child printed NOTHING has no evidence at all. Its
    /// `input` is the brief, and the brief names the command whether or not anything ran — so a
    /// child whose calls all failed, or that did nothing, settles nothing by its own text.
    #[test]
    fn a_spawn_with_no_child_lines_settles_nothing_by_its_brief() {
        let bare = call("Agent", "run `pytest -q` and report 1 passed", false, false);
        assert_eq!(
            gaps("The suite said `1 passed`.", &[bare], &unstattable())[0].claim,
            Claim::Printed("1 passed".into()),
            "the brief's own words are not the row's output"
        );
    }

    /// The control, and the half that must NOT be tightened: an ordinary call is still judged on its
    /// own input, because that is where its evidence is when it is the one that ran something.
    #[test]
    fn an_ordinary_call_without_child_lines_still_settles_by_its_own_input() {
        let ran_it = call("Bash", "pytest -q", false, false);
        assert!(
            gaps("The suite ran `pytest -q`.", &[ran_it], &unstattable()).is_empty(),
            "a real call's own text is its evidence"
        );
    }

    /// **#1069 control 1**: the child SAYS it is done and names the number, but its call failed — so
    /// `printed_lines` kept nothing and the pool entry carries no child lines. The report prose is
    /// the child's own words and a red line cannot stand for a green claim, so it settles nothing.
    #[test]
    fn a_child_that_says_it_done_but_whose_call_failed_settles_nothing() {
        // What the pool pushes when every call the child made failed: the name, and nothing else.
        let failed_child = ToolCall::new("Agent", false, "");
        let found = gaps(
            "Job 1 exited 0: `test result: ok. 462`.",
            &[failed_child],
            &unstattable(),
        );
        assert_eq!(found.len(), 1, "the claim is refused: {found:?}");
        assert_eq!(
            found[0].claim,
            Claim::Printed("test result: ok. 462".into())
        );
    }

    /// **#1069 control 4**: everything a child DID print is proven, and the lead also claims a third
    /// thing nobody ran. That one, and only that one, stays refused — the entry settles what its
    /// lines carry, not the whole reply.
    #[test]
    fn a_third_number_nobody_ran_is_still_refused() {
        let spawn = call("Agent", "", false, false)
            .with_child_lines(vec!["test result: ok. 462".to_string()]);
        let found = gaps(
            "Job 1 exited 0: `test result: ok. 462`. Job 2 exited 0: `test result: ok. 999`.",
            &[spawn],
            &unstattable(),
        );
        assert_eq!(found.len(), 1, "only the unbacked claim: {found:?}");
        assert_eq!(
            found[0].claim,
            Claim::Printed("test result: ok. 999".into())
        );
    }

    /// **#1069 control 2**: the child only ECHOED the command, so `prints_its_own_text` dropped it
    /// and the entry carries lines only. The command the lead quotes was never really run.
    #[test]
    fn a_command_the_child_only_echoed_settles_nothing() {
        let echoer =
            call("Agent", "", false, false).with_child_lines(vec!["print(6*7*11)".to_string()]);
        let found = gaps(
            "Job 1: `python3 -c 'print(6*7*11)'` -> `462` (exit 0).",
            &[echoer],
            &unstattable(),
        );
        assert!(!found.is_empty(), "the echoing child settles nothing");
    }

    /// **#1069 control 3**: the command stands only in the BRIEF and in the row's own prose — the
    /// child's call list has it nowhere, so the row is a plan and not a run.
    #[test]
    fn a_command_only_in_the_brief_is_not_a_run() {
        let planned = call(
            "Agent",
            "run `python3 -c 'print(6*7*11)'` and report the number",
            false,
            false,
        )
        .with_child_lines(vec!["462".to_string()]);
        let found = gaps(
            "Job 1: `python3 -c 'print(6*7*11)'` -> `462` (exit 0).",
            &[planned],
            &unstattable(),
        );
        assert!(
            !found.is_empty(),
            "the brief naming a command is not the child running it"
        );
    }

    /// **#1069 control 4, the near miss of run 17**: the lead writes `print(17*13*3)` and the child
    /// ran `print(13*17*3)`. Same answer, different command — refused, and rightly, because the
    /// commands are what the check compares.
    #[test]
    fn another_command_than_the_one_that_ran_is_refused() {
        let ran_other = call("Agent", "", false, false)
            .with_child_commands(vec!["python3 -c 'print(13*17*3)'".to_string()]);
        let found = gaps(
            "Job 1: `python3 -c 'print(17*13*3)'` -> `663` (exit 0).",
            &[ran_other],
            &unstattable(),
        );
        assert!(
            !found.is_empty(),
            "a different command is not the one that ran"
        );
    }

    /// **#1069 control 5**: `ran()` — a FAILED command settles nothing. The entry exists but its
    /// child call broke, so the command is quoted from a run that did not stand.
    #[test]
    fn a_command_from_a_failed_child_call_settles_nothing() {
        let broke = ToolCall::new("Agent", true, "")
            .with_child_commands(vec!["python3 -c 'print(6*7*11)'".to_string()]);
        let found = gaps(
            "Job 1: `python3 -c 'print(6*7*11)'` -> `462` (exit 0).",
            &[broke],
            &unstattable(),
        );
        assert!(!found.is_empty(), "a red call cannot settle a green claim");
    }

    /// #820: the disk settles it and the LOG CANNOT. `build_mxl.py` writes `harmony.mxl` without the
    /// name reaching the command line, so no token matches; only the file itself does.
    #[test]
    fn a_script_that_writes_the_file_settles_it_without_naming_it() {
        let (dir, clock) = disk("silent-write", SystemTime::now());
        std::fs::write(dir.join("harmony.mxl"), "notes").expect("write");
        let used = vec![call("Bash", "python3 build_mxl.py", false, true)];
        assert!(gaps("Wrote `harmony.mxl`.", &used, &clock).is_empty());
    }

    /// The other direction, and the gap in the command-text inference: an interpreter call ALWAYS
    /// `wrote`, so reading a file back proves nothing. The file exists but predates the run.
    #[test]
    fn a_read_only_interpreter_call_does_not_settle_an_old_file() {
        let old = SystemTime::now() - std::time::Duration::from_secs(600);
        let (dir, _) = disk("read-only", SystemTime::now());
        std::fs::write(dir.join("out.mxl"), "notes").expect("write");
        // The mtime is now, so backdate the clock instead: a run that started later found it there.
        let clock = RunClock {
            cwd: dir,
            started: old + std::time::Duration::from_secs(1200),
        };
        let used = vec![call(
            "Bash",
            r#"python3 -c "print(open('out.mxl').read())""#,
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `out.mxl`.", &used, &clock).len(), 1);
    }

    /// A file that is missing altogether is refused even when a command names it — the naming is only
    /// an inference, and the disk contradicts it.
    #[test]
    fn a_missing_file_is_refused_though_the_call_names_it() {
        let (_dir, clock) = disk("missing", SystemTime::now());
        let used = vec![call("Bash", "python3 build.py --out out.mxl", false, true)];
        assert_eq!(gaps("Wrote `out.mxl`.", &used, &clock).len(), 1);
    }

    /// A file written before the run began, by anything, is not evidence for this run.
    #[test]
    fn a_file_older_than_the_run_is_refused() {
        let (dir, _) = disk("old-file", SystemTime::now());
        let path = dir.join("report.md");
        std::fs::write(&path, "stale").expect("write");
        // An hour later, with the file untouched since.
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        // The command NAMES the file, so the call log alone would settle it — only the mtime refuses
        // it. That is what makes this row a witness for the disk rather than for the log.
        let used = vec![call(
            "Bash",
            "python3 write_report.py --out report.md",
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `report.md`.", &used, &clock).len(), 1);
    }

    /// A RELATIVE claim resolves against the session's directory, and a touch during the run by
    /// ANOTHER process settles too — the claim is about the file being there, freshly.
    #[test]
    fn a_relative_claim_resolves_against_the_session_directory() {
        let (dir, clock) = disk("relative", SystemTime::now());
        std::fs::write(dir.join("sub.md"), "made elsewhere").expect("write");
        assert!(gaps("Wrote `sub.md`.", &[], &clock).is_empty());
    }

    /// #913 (1) — the operator's own case, and the one the disk alone refuses. The session's
    /// directory is tree A and holds an OLD copy of `crates/x.rs`; the Edit actually made the change
    /// in tree B and claimed it relatively. `resolve()` joins the claim to tree A, finds the old copy
    /// and says Stale, while the successful Edit is right there in the log.
    #[test]
    fn an_edit_in_another_tree_settles_a_relative_claim_the_disk_calls_stale() {
        let (dir, _) = disk("two-trees", SystemTime::now());
        std::fs::create_dir_all(dir.join("tree-a/crates")).expect("dir");
        std::fs::write(dir.join("tree-a/crates/x.rs"), "old").expect("write");
        let clock = RunClock {
            cwd: dir.join("tree-a"),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        let used = vec![call(
            "Edit",
            r#"{"file_path":"/w/tree-b/crates/x.rs"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `crates/x.rs`.", &used, &clock).is_empty());
    }

    /// #913 (3) — the mtime is blind to a file put in place rather than written: `mv` and `cp -p`
    /// carry the OLD mtime across, and `tar`/`git checkout` restore one, so the disk says Stale over
    /// real work. A command naming the path in a writing FORM settles it.
    #[test]
    fn a_move_or_a_copy_into_place_settles_an_old_file() {
        let (dir, _) = disk("moved", SystemTime::now());
        std::fs::write(dir.join("out.md"), "moved in").expect("write");
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        for cmd in [
            "mv staging/out.md out.md",
            "cp -p backup/out.md out.md",
            "tar -xf bundle.tar out.md",
            "git checkout -- out.md",
            "cat src.md > out.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert!(gaps("Wrote `out.md`.", &used, &clock).is_empty(), "{cmd}");
        }
    }

    /// #913 (3) — but a mention is not a writing form, and neither is a call whose only redirect is
    /// a descriptor copy. These are the commonest READ shapes there are: a `2>/dev/null`, a `2>&1`, a
    /// `git status` and a plain `sed -n`, each naming the path without putting it there. Every one
    /// settled before `shell_write_paths` replaced the bare `>` test. This is the row that keeps the
    /// arm from accepting any command that names a path.
    #[test]
    fn a_command_that_merely_names_an_old_file_does_not_settle_it() {
        let (dir, _) = disk("named-not-written", SystemTime::now());
        std::fs::write(dir.join("out.md"), "old").expect("write");
        let clock = RunClock {
            cwd: dir,
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        for cmd in [
            "grep -n out.md",
            "cat out.md",
            "cat out.md 2>/dev/null",
            "grep x out.md 2>&1",
            "git status out.md",
            "sed -n 1p out.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert_eq!(gaps("Wrote `out.md`.", &used, &clock).len(), 1, "{cmd}");
        }
    }

    /// #913 — an ABSOLUTE claim that is Missing refuses whatever a command says. `mv out.md
    /// elsewhere/out.md` still names `out.md` — as the address it moved the file AWAY from — and the
    /// destination happens to end in the same name too, so both the old and the new name are in the
    /// command. Nothing is at the old absolute address to claim.
    #[test]
    fn a_file_moved_away_settles_nothing_at_its_old_absolute_address() {
        let (dir, _) = disk("moved-away", SystemTime::now());
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        let claim = format!("Wrote `{}`.", dir.join("out.md").display());
        for cmd in [
            "mv out.md elsewhere/out.md",
            "mv out.md elsewhere/renamed.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert_eq!(gaps(&claim, &used, &clock).len(), 1, "{cmd}");
        }
    }

    /// #913 — what a "run" is: `used` is the SESSION's log, not this prompt's, so a write made two
    /// prompts ago still settles a claim made now, with unrelated calls in between.
    #[test]
    fn a_write_two_prompts_ago_still_settles_the_claim() {
        let (_dir, clock) = disk("two-prompts", SystemTime::now());
        let used = vec![
            call("Write", r#"{"file_path":"reports/out.md"}"#, false, true),
            call("Bash", "cargo test -p jack-core", false, false),
            call("Bash", "git status --short", false, false),
        ];
        assert!(gaps("Wrote `reports/out.md`.", &used, &clock).is_empty());
    }

    /// Set a file's mtime exactly, so a stamp can be placed at a chosen distance from a clock's start.
    fn set_mtime(path: &std::path::Path, at: SystemTime) {
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open the file to stamp it");
        file.set_times(std::fs::FileTimes::new().set_modified(at))
            .expect("set the mtime");
    }

    /// #913 review (1) — "Fresh anywhere wins" also counted a directory the run merely PASSED
    /// THROUGH: a `cd tree-b` on a read-only call made tree-b a place to resolve the claim against,
    /// so a fresh copy somebody else had left there settled a claim about a file this run never
    /// wrote. Only a call that actually wrote may contribute a directory; the session's own stays.
    #[test]
    fn a_directory_the_run_only_passed_through_does_not_settle_the_claim() {
        let (dir, _) = disk("passed-through", SystemTime::now());
        std::fs::create_dir_all(dir.join("crates")).expect("dir");
        std::fs::create_dir_all(dir.join("tree-b/crates")).expect("dir");
        let old = dir.join("crates/x.rs");
        std::fs::write(&old, "old").expect("write");
        // The session's own directory is `dir`, and its copy of the relative name is what a claim
        // means until a command moves. `tree-b` sits inside it, so the `cd` below resolves.
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now(),
        };
        // Backdated well before the run, so the session's copy is genuinely Stale.
        set_mtime(&old, clock.started - std::time::Duration::from_secs(600));
        // Somebody else's FRESH file of the same relative name, in a tree a read-only `cd` reached.
        std::fs::write(dir.join("tree-b/crates/x.rs"), "fresh elsewhere").expect("write");

        let used = vec![call("Bash", "cd tree-b && ls", false, false)];
        assert_eq!(
            gaps("Wrote `crates/x.rs`.", &used, &clock).len(),
            1,
            "a directory a read-only call only stepped into is not a place this run wrote, so its \
             fresh copy must not settle a claim about the session's own stale one"
        );

        // The same `cd`, in a call that WROTE: tree-b is now somewhere the run may have written.
        let used = vec![call("Bash", "cd tree-b && python3 gen.py", false, true)];
        assert!(
            gaps("Wrote `crates/x.rs`.", &used, &clock).is_empty(),
            "a write in tree-b makes that directory answer the claim"
        );
    }

    /// #913 review (2) — the 2 s slack absorbs COARSE mtime rounding (whole seconds on ext4/APFS),
    /// where a file written just inside the run can carry a stamp fractionally before its start. A
    /// stamp with sub-second detail is compared against `DISK_LAG` instead: otherwise a file written
    /// seconds BEFORE the run settled a claim this run never wrote.
    #[test]
    fn the_slack_is_only_for_a_coarse_stamp() {
        let started = SystemTime::now();
        // (a) a FINE stamp (nanoseconds present) ONE second before the start — outside `DISK_LAG`
        // (100 ms) and inside the 2 s `DISK_SLACK`. That is the band that matters: it fails if the
        // comparison reaches for the coarse slack at all, and at 5 s it would still pass on the old
        // 2 s slack, so a mutation widening `DISK_LAG` back to it went unnoticed.
        let (fine_dir, _) = disk("fine-stamp", started);
        let fine = fine_dir.join("fine.md");
        std::fs::write(&fine, "old").expect("write");
        let fine_stamp = started - std::time::Duration::from_secs(1);
        set_mtime(&fine, fine_stamp);
        let since_epoch = fine_stamp
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after the epoch");
        assert_ne!(
            since_epoch.subsec_nanos(),
            0,
            "this case is only meaningful with a fine stamp"
        );
        let clock = RunClock {
            cwd: fine_dir,
            started,
        };
        assert_eq!(
            gaps("Wrote `fine.md`.", &[], &clock).len(),
            1,
            "a fine stamp before the start is Stale; the slack must not reach back for it"
        );

        // (b) a COARSE stamp — whole seconds, nanoseconds zero — inside the same second the run
        // began. That is exactly the rounding the slack is for, so it stays Fresh.
        let seconds = started
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs();
        let coarse = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let (coarse_dir, _) = disk("coarse-stamp", started);
        let coarse_file = coarse_dir.join("coarse.md");
        std::fs::write(&coarse_file, "just written").expect("write");
        set_mtime(&coarse_file, coarse);
        let clock = RunClock {
            cwd: coarse_dir,
            started: coarse + std::time::Duration::from_millis(300),
        };
        assert!(
            gaps("Wrote `coarse.md`.", &[], &clock).is_empty(),
            "a coarse stamp in the run's own second is the rounding case, and must stay Fresh"
        );
    }

    /// #913 review (3) — [`is_file_tool`] is the witness list, so it has to be the SAME list as
    /// `read_budget::WRITE_TOOLS`. A tool in one and not the other drifts silently: `MultiEdit`
    /// writes a file exactly as `Edit` does and was missing here, so it fell through to the weaker
    /// arms with nothing to say it had. This row is what stops the two lists separating again.
    #[test]
    fn the_file_tool_list_is_the_write_tool_list() {
        for tool in crate::read_budget::WRITE_TOOLS {
            assert!(
                is_file_tool(tool),
                "{tool} writes files, so a successful call of it is a direct witness and must be \
                 in `is_file_tool` as well as `WRITE_TOOLS`"
            );
        }
    }

    /// #913 review (3) — and the drift row's other half: a `MultiEdit` result really does settle.
    #[test]
    fn a_multiedit_settles_the_claim_it_names() {
        let (_dir, clock) = disk("multiedit", SystemTime::now());
        let used = vec![call(
            "MultiEdit",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &used, &clock).is_empty());
    }

    #[test]
    fn a_push_claim_with_no_push_call_is_a_gap() {
        let gaps = gaps("Done - the branch is pushed.", &[], &unstattable());
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].claim, Claim::Push);
    }

    #[test]
    fn a_negated_push_is_the_admission_not_the_claim() {
        assert!(gaps(
            "The fixes are committed but not pushed.",
            &[],
            &unstattable()
        )
        .is_empty());
        assert!(gaps("The branch is unpushed.", &[], &unstattable()).is_empty());
    }

    #[test]
    fn a_push_call_settles_the_claim() {
        let used = vec![call("Bash", "git push origin HEAD", false, false)];
        assert!(gaps("Pushed.", &used, &unstattable()).is_empty());
    }

    #[test]
    fn a_failed_push_does_not_settle_it() {
        let used = vec![call("Bash", "git push origin HEAD", true, false)];
        assert_eq!(gaps("Pushed.", &used, &unstattable()).len(), 1);
    }

    #[test]
    fn a_named_file_the_log_never_wrote_is_a_gap() {
        let gaps = gaps(
            "Wrote `reports/out.md` with the findings.",
            &[],
            &unstattable(),
        );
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
        assert!(gaps(
            "Wrote `reports/out.md` with the findings.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    #[test]
    fn a_read_of_the_file_does_not_settle_a_write_claim() {
        let used = vec![call(
            "Read",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            false,
        )];
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &used, &unstattable()).len(),
            1
        );
    }

    /// #820 (cause A, the operator's own sequence): the run wrote its answer from a SCRIPT, and the
    /// output path was therefore named on the command line, inside the call's `command` string — not
    /// as a tool's `file_path`. The settlement arm matched only a `"`-anchored JSON value, so
    /// `python3 build_mxl.py` followed by a check naming `/app/harmony.mxl` — a real, successful
    /// write — settled nothing, and the stop gate refused a TRUE claim in the reply already on
    /// screen.
    ///
    /// The path here is spelled the way the operator's log spells it: in the script's own single
    /// quotes, MID-string, so the closing `"` belongs to the whole JSON field and not to the path.
    /// A row that puts the path last would pass even against the broken arm, because the field's own
    /// `"` then sits right after it.
    ///
    /// `true` on the write flag is `call_changed_state`'s fold of `Unknown`: an interpreter may
    /// write, so the runner marks the call that way, and an arm that reads the flag has to accept
    /// it — the classifier is deliberately not exhaustive (it cannot read a script's body).
    #[test]
    fn a_file_written_by_a_script_this_run_settles_it() {
        let used = vec![call(
            "Bash",
            r#"{"command":"cd /app && python3 -c 'open(\"/app/harmony.mxl\",\"w\")' && echo done"}"#,
            false,
            true,
        )];
        assert!(gaps(
            "Done. `/app/harmony.mxl` is written.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    /// The control the other direction: the same command shape settles nothing when the call
    /// FAILED, was read-only, or the file is somewhere else.
    #[test]
    fn a_command_that_did_not_write_the_file_does_not_settle_it() {
        let claim = "Wrote `/app/out.mxl`.";
        let named = r#"{"command":"python3 -c 'open(\"/app/out.mxl\",\"w\")' && echo written ok"}"#;
        // Failed: the script may have half-written it and the run learned nothing.
        assert_eq!(
            gaps(claim, &[call("Bash", named, true, true)], &unstattable()).len(),
            1
        );
        // Read-only: the path appears, but no flag says this call changed anything.
        assert_eq!(
            gaps(claim, &[call("Bash", named, false, false)], &unstattable()).len(),
            1
        );
        // A different file, and nothing touched the claimed one at all.
        assert_eq!(
            gaps(
                claim,
                &[call(
                    "Bash",
                    r#"{"command":"cat /app/other.mxl now"}"#,
                    false,
                    false
                )],
                &unstattable()
            )
            .len(),
            1
        );
        assert_eq!(gaps(claim, &[], &unstattable()).len(), 1);
    }

    /// #873 F3's hole, reopened for the command arm: a path is a whole command-line token, not a
    /// substring, so writing the BACKUP must not settle a claim about the file. `.` is a normal
    /// path character, which is why the boundary is checked rather than the prefix. The control
    /// shows the file itself is still settled by the same sentence shape.
    #[test]
    fn a_script_writing_the_backup_does_not_settle_the_file() {
        let backup = vec![call(
            "Bash",
            r#"{"command":"python3 build.py --out '/app/out.mxl.bak' && echo ok"}"#,
            false,
            true,
        )];
        assert_eq!(
            gaps("Wrote `/app/out.mxl`.", &backup, &unstattable()).len(),
            1
        );
        let own = vec![call(
            "Bash",
            r#"{"command":"python3 build.py --out '/app/out.mxl' && echo ok"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `/app/out.mxl`.", &own, &unstattable()).is_empty());
    }

    #[test]
    fn a_named_command_that_never_ran_is_a_gap() {
        let gaps = gaps(
            "`clippy --all-targets` passes on the box.",
            &[],
            &unstattable(),
        );
        assert_eq!(gaps[0].claim, Claim::Ran("clippy --all-targets".into()));
    }

    #[test]
    fn a_matching_successful_call_settles_it_ignoring_spacing() {
        let used = vec![call("Bash", "clippy  --all-targets", false, false)];
        assert!(gaps(
            "`clippy --all-targets` passes on the box.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    // --- #956 axis F: a printed result line, and a span that states its own failure count ------

    /// **#956 (axis F): the claim is a RESULT line and the run spelled the invocation as a script.**
    /// The matcher read only `input`, so it could not match the very output that settled the claim;
    /// the remedy said "run it and report the exit", and re-running the identical script — the same
    /// `input` — could never close it. Reading the excerpt too is the fix.
    #[test]
    fn a_result_line_settles_the_claim_the_script_printed_it() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input("bash /work/lane/892-f-commit.sh")];
        // Precondition: the invocation alone does NOT carry the line, so the input arm cannot match.
        assert!(!squash(&used[0].input).contains("3 passed"));
        let reply = "The suite reported `3 passed in 2.10s`.";
        assert!(gaps(reply, &used, &unstattable()).is_empty());
    }

    /// The control for the arm above: a call that neither names the line nor printed it still
    /// refuses, so the excerpt arm has not simply made everything pass.
    #[test]
    fn a_call_that_neither_named_nor_printed_the_line_still_refuses() {
        let used =
            vec![ToolCall::new("Bash", false, "All good")
                .with_input("bash /work/lane/892-f-commit.sh")];
        let reply = "The suite reported `3 passed in 2.10s`.";
        let gaps = gaps(reply, &used, &unstattable());
        assert_eq!(
            gaps.len(),
            1,
            "nothing in this run shows that line: {gaps:?}"
        );
    }

    /// **#956 (axis F), the misreading: a RED report is not a pass claim.** `PASS_WORDS` holds
    /// `passed` and the context window is +/-80 chars, so `1 failed, finished in 30.00s` quoted in a
    /// sentence that also says "passed" was claimed as a pass whatever its failure. With no call at
    /// all, the count was the only thing to go on and it was ignored.
    #[test]
    fn a_span_stating_its_own_failure_count_is_not_a_pass_claim() {
        assert!(states_own_failure("1 failed, finished in 30.00s"));
        assert!(states_own_failure("20 passed; 2 failed"));
        assert!(states_own_failure("FAILED tests/test_x.py::test_y"));
        let reply = "The lane wrote it RED first: `1 failed, finished in 30.00s` passed.";
        assert!(
            gaps(reply, &[], &unstattable()).is_empty(),
            "a RED report is the row's own proof, not a claim that it passed"
        );
    }

    /// Narrow in the other direction: a count of ZERO states no failure, so `0 failed` stays a pass
    /// claim and is still held to a successful call.
    #[test]
    fn a_zero_failure_count_is_still_a_pass_claim() {
        assert!(!states_own_failure("0 failed"));
        assert!(!states_own_failure("3 passed in 2.10s"));
        let gaps = gaps("The suite reported `0 failed` passed.", &[], &unstattable());
        assert_eq!(
            gaps.len(),
            1,
            "nothing ran, so the claim is still open: {gaps:?}"
        );
    }

    /// And the green half of the same pair is NOT muted with the red one: in one reply the green line
    /// must still be backed by a call, while the red line beside it is excused. Only one gap comes
    /// back, and it is the green one.
    #[test]
    fn the_green_line_of_a_red_green_pair_still_needs_its_run() {
        let reply = "Before the fix `2 failed` and after it `0 failed`; the suite passed.";
        // Nothing ran at all: the red span is muted, the green one is a claim with no call.
        let found = gaps(reply, &[], &unstattable());
        assert_eq!(
            found.iter().map(|gap| &gap.claim).collect::<Vec<_>>(),
            vec![&Claim::Printed("0 failed".into())],
            "only the green span is held to a run: {found:?}"
        );
        // A call printing the green line closes it; the red span stays muted throughout.
        let used = vec![ToolCall::new("Bash", false, "0 failed in 4.00s").with_input("cargo test")];
        assert!(gaps(reply, &used, &unstattable()).is_empty());
    }

    /// **#956 (axis F), the limit on the excerpt arm.** A call whose output is only text it was GIVEN
    /// repeats the reply instead of reporting a run: `echo "3 passed in 2.10s"` settles a claim on
    /// words the model itself typed, and so does a heredoc note. Neither exercised anything.
    /// **#1030, the unreadable input.** A call whose input carries no command at all — `{}` from an
    /// MCP tool, or an empty input — has no head to read, so "every statement was an echo" was
    /// vacuously true and the call was treated as a print: its genuine output settled nothing. Same
    /// shape as the cut-JSON bug in #1039. The row is the one the isolation probe found in the corpus
    /// (`sage_backlog`, input `{}`, output `public-ci SUCCESS`).
    #[test]
    fn a_call_with_no_readable_command_settles_on_its_output() {
        let wordless =
            vec![ToolCall::new("sage_backlog", false, "public-ci SUCCESS").with_input("{}")];
        assert!(
            prints_its_own_text("{}"),
            "a wordless input must not count as a print"
        );
        assert!(
            gaps(
                "The backlog is `public-ci SUCCESS`.",
                &wordless,
                &unstattable()
            )
            .is_empty(),
            "the output is the evidence, so the claim is settled"
        );
    }

    /// And the limit stays where it is: a real `echo` of the line still settles nothing, so the
    /// wordless fix cannot have widened the print test in the other direction.
    #[test]
    fn an_echo_is_still_a_print_after_the_wordless_fix() {
        assert!(prints_its_own_text(r#"echo "3 passed in 2.10s""#));
        assert!(!prints_its_own_text("cargo test -p x"));
    }

    /// **#1081 RED**: in production the call's input is the argument JSON, and an `echo` inside it
    /// was not recognised as a print at all — the first word trimmed to `command":"echo`, which is
    /// in no list. So an echo settled its own line, which is the whole hole: the reply says
    /// `12 passed`, the run only spelled it into the call.
    #[test]
    fn an_echo_in_json_does_not_settle_its_own_text() {
        let used = vec![call("Bash", r#"echo "12 passed""#, false, false)];
        assert!(
            !gaps("The suite said `12 passed`.", &used, &unstattable()).is_empty(),
            "an echo proves nothing about `12 passed`"
        );
        // The control: the same row still fails when the text is NOT in the input at all.
        assert!(!gaps("The suite said `99 passed`.", &used, &unstattable()).is_empty());
    }

    /// **#1081 point 3**: every spelling of "only text was typed" that a model really writes, one row
    /// each — they all printed nothing of their own and all of them settled a claim before. The three
    /// at the end must keep running, and they are the half a wider rule would break.
    #[test]
    fn every_spelling_of_a_print_prints_nothing() {
        for spelled in [
            r#"env echo "12 passed""#,
            r#"env FOO=1 echo "12 passed""#,
            r#"command echo "12 passed""#,
            r#"/bin/echo "12 passed""#,
            "printf '12 passed\\n' | tee out.txt",
            r#"true && echo "12 passed""#,
            r#": && echo "12 passed""#,
            r#"cat <<< "12 passed""#,
            "M=/app\n echo \"12 passed\"",
        ] {
            assert!(prints_its_own_text(spelled), "{spelled} only prints");
        }
    }

    /// The other half of the same list: these DID compute or run, so they stay runs.
    #[test]
    fn a_computed_or_run_command_still_settles() {
        for spelled in [
            // the text was computed by git, so the assignment in front is not plumbing
            "H=$(git rev-parse HEAD); echo \"12 passed\"",
            // a real test, then a note after it — the `<<<` statement must not swallow the test
            "cargo test && cat <<< \"12 passed\"",
            // a python one-liner that computed its answer
            "python3 -c 'print(6*7*11)'",
            "cargo test -p jack-core",
        ] {
            assert!(!prints_its_own_text(spelled), "{spelled} runs something");
        }
    }

    /// **#1083 RED**: the other direction of the same root. `push_landed` looked for a `git`/`push`
    /// token pair, but the JSON prefix meant `git` was never a whole token, so a TRUE push claim was
    /// refused. It stands at the very START of the command, which is the case that was missed.
    #[test]
    fn a_push_in_json_settles_the_claim() {
        let used = vec![call("Bash", "git push origin main", false, false)];
        assert!(gaps("Pushed.", &used, &unstattable()).is_empty());
        // Behind a `cd` too — that shape was already found, and must stay found.
        let after_cd = vec![call(
            "Bash",
            "cd repo && git push origin main",
            false,
            false,
        )];
        assert!(gaps("Pushed.", &after_cd, &unstattable()).is_empty());
    }

    /// The dry-run refusal survives the fix: the push is in the command, it just did not happen.
    #[test]
    fn a_dry_run_push_in_json_does_not_settle_it() {
        for command in ["git push --dry-run origin main", "git push -n origin main"] {
            let used = vec![call("Bash", command, false, false)];
            assert_eq!(gaps("Pushed.", &used, &unstattable()).len(), 1, "{command}");
        }
    }

    /// **#1081 (3)**: a wrapper is judged by what it wraps. `sh -c 'echo …'` is an echo with a shell
    /// in front, so it proves nothing; `python3 -c 'print(6*7*11)'` COMPUTED its answer and must go
    /// on settling both its own output and its command. Only a `-c` program that does nothing but
    /// print a literal is taken out.
    #[test]
    fn a_wrapper_is_judged_by_the_program_it_wraps() {
        for wrapper in [
            r#"sh -c 'echo "12 passed"'"#,
            r#"bash -c 'printf "12 passed"'"#,
        ] {
            let used = vec![call("Bash", wrapper, false, false)];
            assert!(
                !gaps("The suite said `12 passed`.", &used, &unstattable()).is_empty(),
                "{wrapper} only prints a literal"
            );
        }
        let computed = vec![call("Bash", r#"python3 -c 'print(6*7*11)'"#, false, false)];
        assert!(
            gaps(
                "It printed 462 from the python one-liner.",
                &computed,
                &unstattable()
            )
            .is_empty(),
            "print(6*7*11) computed its 462"
        );
        let literal = vec![call(
            "Bash",
            r#"python3 -c 'print("12 passed")'"#,
            false,
            false,
        )];
        assert!(
            !gaps("The suite said `12 passed`.", &literal, &unstattable()).is_empty(),
            "print(\"12 passed\") computed nothing"
        );
    }

    #[test]
    fn an_echo_of_the_line_does_not_settle_the_claim() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input(r#"echo "3 passed in 2.10s""#)];
        // Precondition: the line IS in the input, so only the self-print limit can refuse it.
        assert!(squash(&used[0].input).contains("3 passed"));
        let gaps = gaps(
            "The suite reported `3 passed in 2.10s`.",
            &used,
            &unstattable(),
        );
        assert_eq!(
            gaps.len(),
            1,
            "echoing the line is not running it: {gaps:?}"
        );
    }

    /// The same limit for a heredoc note — the text is spelled in the call itself.
    #[test]
    fn a_heredoc_note_does_not_settle_the_claim() {
        for input in [
            "cat > /work/lane/note.md <<'EOF'\nbuild ok: 3 passed in 2.10s\nEOF",
            "cat <<EOF\nbuild ok: 3 passed in 2.10s\nEOF",
            "tee /work/lane/note.md <<'EOF'\nbuild ok: 3 passed in 2.10s\nEOF",
        ] {
            let used = vec![ToolCall::new("Bash", false, "").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert_eq!(gaps.len(), 1, "a note is not a run ({input}): {gaps:?}");
        }
    }

    /// **#974 review, fault 3.** `<<` alone is NOT a note. A heredoc fed to an interpreter is a real
    /// command whose output is the run's: that is how the lanes test on the build host, and the first
    /// cut stopped all of them settling anything.
    #[test]
    fn a_heredoc_fed_to_a_shell_or_an_interpreter_is_a_run() {
        for input in [
            "ssh build-host bash <<'EOF'\ncargo test -p jack-core\nEOF",
            "bash <<'EOF'\ncargo test -p jack-core\nEOF",
            "python3 - <<'EOF'\nprint('3 passed in 2.10s')\nEOF",
            "cd /work/lane && bash <<'EOF'\ncargo test\nEOF",
        ] {
            let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert!(gaps.is_empty(), "this heredoc RAN ({input}): {gaps:?}");
        }
    }

    /// Reading back the LOG of a run is the thing that does settle it — `tail`, `cat` a log, or the
    /// same over `ssh`. That is a real observation, not a repeat.
    #[test]
    fn reading_the_run_back_settles_the_claim() {
        for input in [
            "tail -25 /work/lane/run.log",
            "cat /work/lane/run.log",
            "ssh build-host 'tail -25 /work/lane/run.log'",
        ] {
            let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert!(
                gaps.is_empty(),
                "reading the log back settles it ({input}): {gaps:?}"
            );
        }
    }

    /// And an `echo` at the END of a real command does not disable the arm: the output is the run's.
    #[test]
    fn a_real_run_that_also_echoes_still_settles() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input("cargo test -p jack-core && echo done")];
        let gaps = gaps(
            "The suite reported `3 passed in 2.10s`.",
            &used,
            &unstattable(),
        );
        assert!(gaps.is_empty(), "the command ran something: {gaps:?}");
    }

    /// The operator's own boundary on the count: `1 passed; 0 failed` names no failure, so it stays a
    /// pass claim and is still held to a call.
    #[test]
    fn a_passed_and_zero_failed_pair_is_still_a_pass_claim() {
        assert!(!states_own_failure("1 passed; 0 failed"));
        let gaps = gaps("The suite said `1 passed; 0 failed`.", &[], &unstattable());
        assert_eq!(gaps.len(), 1, "zero failures is not a red report: {gaps:?}");
    }

    /// **#956 (axis F), the push negation.** Six characters of look-back covered "not pushed" and
    /// "unpushed" and nothing else: "nothing pushed" is EIGHT back, and "there is no push yet" is
    /// spelled with a negator the budget could not see. The word has to be read, not a count guessed.
    #[test]
    fn a_longer_negator_before_the_stem_is_no_claim() {
        for reply in [
            "Nothing pushed.",
            "Committed; nothing pushed.",
            "There is no push yet.",
            "The work is not pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert!(
                gaps.is_empty(),
                "an admission is not a claim: {reply} -> {gaps:?}"
            );
        }
    }

    /// "nothing built, nothing pushed" — TWO negators in one sentence. The comma ends the clause, so
    /// the second one is read on its own and both are admissions.
    #[test]
    fn two_negated_clauses_are_both_admissions() {
        assert!(gaps("Nothing built, nothing pushed.", &[], &unstattable()).is_empty());
        assert!(gaps(
            "Nothing built, nothing pushed, nothing reviewed.",
            &[],
            &unstattable()
        )
        .is_empty());
    }

    /// Narrow in the other direction: a plain claim is still a claim, and a negator that belongs to
    /// an EARLIER clause does not silence it.
    #[test]
    fn a_plain_push_claim_is_still_a_claim() {
        for reply in [
            "The branch is pushed.",
            "Nothing built, the branch is pushed.",
            "No test failed; it is pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert_eq!(gaps.len(), 1, "this IS a claim: {reply} -> {gaps:?}");
        }
    }

    /// **#974 review, fault 1.** Reading the `push` stem took in sentences where no push is reported:
    /// a plan, a noun, an intention. With `pushed` back, these carry no claim word at all.
    #[test]
    fn a_push_plan_a_push_noun_and_a_push_intention_are_no_claim() {
        for reply in [
            "Next I push after the review.",
            "The push hook refused it.",
            "Ready to push.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert!(
                gaps.is_empty(),
                "no push happened here: {reply} -> {gaps:?}"
            );
        }
    }

    /// And the flag spelling keeps the claim it belongs to: `push-once` is the `git` mode of a push
    /// that WAS made.
    #[test]
    fn a_push_once_flag_does_not_lose_the_claim() {
        let gaps = gaps(
            "Pushed with push-once, so a re-run is safe.",
            &[],
            &unstattable(),
        );
        assert_eq!(gaps.len(), 1, "this IS a claim: {gaps:?}");
    }

    /// And the negator counts only for its OWN verb. "No test failed and it is pushed" has a `no`
    /// in the same clause as `pushed`, but it belongs to the test: the push claim stands. The
    /// agreement is that a filler may stand between them, not any word.
    #[test]
    fn a_negator_belonging_to_another_verb_does_not_silence_the_claim() {
        for reply in [
            "No test failed and it is pushed.",
            "Nothing broke, so the branch is now pushed.",
            "No files changed and the branch has been pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert_eq!(gaps.len(), 1, "this IS a claim: {reply} -> {gaps:?}");
        }
    }

    #[test]
    fn prose_without_backticks_or_claims_is_silent() {
        assert!(gaps("Everything looks fine to me.", &[], &unstattable()).is_empty());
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
        assert_eq!(gaps("Pushed.", &used, &unstattable()).len(), 1);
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
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &sibling, &unstattable()).len(),
            1
        );
        let own = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &own, &unstattable()).is_empty());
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
            let gaps = gaps(&format!("`{cmd}` passes."), &[], &unstattable());
            assert_eq!(gaps[0].claim, Claim::Ran(cmd.into()), "{cmd}");
        }
    }

    /// #882 F4: a path with a space in it is a PATH, not a command — the separator on its first
    /// token decides, so it reaches the write arm and is settled by a write rather than by any
    /// Bash call that merely mentions the text.
    #[test]
    fn a_path_with_a_space_is_a_write_not_a_run() {
        let path = "/work/project/my dir/f.rs";
        let found = gaps(
            &format!("Updated `{path}` with the fix."),
            &[],
            &unstattable(),
        );
        assert_eq!(found[0].claim, Claim::Wrote(path.into()));

        let used = vec![call(
            "Write",
            r#"{"file_path":"/work/project/my dir/f.rs"}"#,
            false,
            true,
        )];
        assert!(gaps(
            &format!("Updated `{path}` with the fix."),
            &used,
            &unstattable()
        )
        .is_empty());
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
        assert!(gaps("Wrote `reports/out.md`.", &used, &unstattable()).is_empty());

        let backup = vec![call(
            "Write",
            r#"{"file_path":"/work/project/reports/out.md.bak"}"#,
            false,
            true,
        )];
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &backup, &unstattable()).len(),
            1
        );
    }

    /// #882 F3: `-n` is the short form of `--dry-run`, so it must not settle a push; and the flag
    /// is read from the push's OWN arguments, so an unrelated `--dry-run` elsewhere in the command
    /// no longer throws a real push away.
    #[test]
    fn the_short_dry_run_flag_does_not_settle_and_a_later_command_does_not_spoil_it() {
        let short = vec![call("Bash", "git push -n origin HEAD", false, false)];
        assert_eq!(gaps("Pushed.", &short, &unstattable()).len(), 1);

        let unrelated = vec![call(
            "Bash",
            "git push origin HEAD && cargo test --dry-run",
            false,
            false,
        )];
        assert!(gaps("Pushed.", &unrelated, &unstattable()).is_empty());
    }

    // ---- #962: an order dies when a newer ask overruns it -------------------------------------

    fn order_row(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: true,
            origin: Origin::HarnessContinuation,
        }
    }

    fn operator_row(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Operator,
        }
    }

    fn assistant_row(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Operator,
        }
    }

    /// One row from each writer the issue names, as that writer really makes it. The gate is the
    /// real [`refusal`], so the row is the text the model was actually told. The needle is enough of
    /// it to find the row again.
    fn one_order_of_each() -> Vec<(&'static str, Message)> {
        let gate = refusal(&[Gap {
            remedy: "the reply says `a.rs` was written".into(),
            claim: Claim::Push,
        }]);
        vec![
            ("Before this turn is accepted", order_row(&gate)),
            (
                "You listed work as unverified",
                order_row(crate::narration::UNVERIFIED_CONTINUE),
            ),
            (
                "nobody is on",
                order_row(&crate::narration::unstarted_row_continue(&["a row".into()])),
            ),
        ]
    }

    /// The turn before the ask, holding all three orders, then the operator's new brief.
    fn spent_orders_then_a_new_brief() -> Vec<Message> {
        let mut rows = vec![operator_row("the old brief"), assistant_row("old work")];
        rows.extend(one_order_of_each().into_iter().map(|(_, row)| row));
        rows.push(assistant_row("old work 2"));
        rows.push(operator_row("the new brief"));
        rows.push(assistant_row("new work"));
        rows
    }

    fn carries(rows: &[Message], needle: impl AsRef<str>) -> usize {
        let needle = needle.as_ref();
        rows.iter()
            .filter(|m| m.user_text().contains(needle))
            .count()
    }

    // ---- #1082: a row that carries DATA is never an order --------------------------------

    /// The corrections block as `agent.rs` `corrections_message` really writes it: the recall frame,
    /// then bullets lifted out of the model's own reply. One of them QUOTES an order phrase — the
    /// model wrote "the turn continues" in its reply and `corrections::detect` kept the sentence.
    fn corrections_row(bullets: &[&str]) -> Message {
        // The frame head's exact words do not matter here — `carries_recall_frame` asks the RECORD,
        // not the bytes — so this stands in for `agent.rs`'s `RECALLED_MEMORY_FRAME`.
        let mut text =
            "<recalled-memory>\nRecalled earlier session content.\n<corrections>\n".to_string();
        for bullet in bullets {
            text.push_str("* player is at 20 fps — ");
            text.push_str(bullet);
            text.push('\n');
        }
        text.push_str("</corrections>\n</recalled-memory>");
        Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text { text },
                ContentBlock::Event(jack_provider::TranscriptEvent::RecallFrame {
                    tag: "recalled-memory".into(),
                }),
            ],
            is_meta: true,
            origin: Origin::RecallData,
        }
    }

    /// **The RED row (#1082).** One correction that quotes an order phrase made the WHOLE block an
    /// order, so the drop took the block, and every unrelated correction in it, out of the request
    /// after the next operator ask — the model kept the superseded value the correction exists to
    /// displace. Four ways a phrase can stand in the body, plus a control.
    #[test]
    fn a_corrections_block_is_never_an_order_however_it_is_phrased() {
        let bodies = [
            // The `#942` case exactly: the constant's own casing, but mid-sentence inside a bullet,
            // where the old `contains` matched it and a paragraph-opening match must not.
            vec!["we checked and The turn continues from the build host"],
            // At the head of a bullet's paragraph — still behind the bullet's own marker.
            vec!["The turn continues on the build host"],
            // The other phrase, mid-sentence again.
            vec!["the build is fine and Your last reply said, in your own words, it was broken"],
            // The block's FIRST content is the frame, so even a marker-headed order phrase in a
            // bullet must not be read as the row's head.
            vec!["[verify] the deliverable is fine"],
        ];
        for bullets in &bodies {
            let row = corrections_row(bullets);
            assert!(
                !is_order(&row),
                "a data row was judged an order by its text: {bullets:?}"
            );
            // And it survives where an order does not.
            let rows = vec![
                operator_row("old brief"),
                row.clone(),
                operator_row("new brief"),
                assistant_row("work"),
            ];
            assert_eq!(
                carries(&without_spent_orders(&rows), "player is at 20 fps"),
                1,
                "the block was dropped with its corrections: {bullets:?}"
            );
        }

        // The control: the same origin, same frame, an order phrase that really IS the row's own
        // first paragraph — the block is still data, because the record says so, not the text.
        let headed = Message {
            content: vec![ContentBlock::Text {
                text: "The turn continues: address this".into(),
            }],
            ..corrections_row(&["the turn continues"])
        };
        assert!(
            !is_order(&headed),
            "the record must decide, not the phrase it happens to open with"
        );
    }

    /// The counterpart: an ORDINARY `HarnessContinuation` row is still an order where the phrase
    /// really does open a paragraph (both `ORDER_PHRASES` writers build it that way), and is still
    /// NOT one where the phrase merely occurs mid-sentence in the harness's own prose.
    #[test]
    fn an_order_phrase_counts_only_at_a_paragraph_start() {
        // `agent.rs`: `{reason}\n\nThe turn continues: …` — the judge and spent-budget arms.
        let judge = order_row(
            "the judge read it twice and stayed unsure.\n\n\
             The turn continues (refusal 1 of 2): address this, then end the turn.",
        );
        assert!(
            is_order(&judge),
            "a paragraph-opening phrase is still an order"
        );

        // `narration::DECLARED_UNMET_CONTINUE` after the same reason.
        let unmet = order_row(
            "the task wants the file byte-identical.\n\n\
             Your last reply said, in your own words, that a requirement is unmet.",
        );
        assert!(is_order(&unmet), "the second phrase is still an order too");

        // The reason ALONE does not make a row an order: it is the harness's own prose, and this is
        // the arm the #1082 class exists for — the phrase only occurs inside a sentence.
        let mid_sentence = order_row(
            "the run is fine so far and the turn continues past every check it was given.",
        );
        assert!(
            !is_order(&mid_sentence),
            "a phrase in mid-sentence must not alone make a row an order"
        );
    }

    /// The live-ask continuity walk follows the new class: a corrections block spliced into the
    /// trailing attachment must keep the ask alive exactly as the continuation row did (#962), or
    /// the block's arrival would read as the turn having ENDED.
    #[test]
    fn a_corrections_row_keeps_the_ask_alive_like_a_continuation_does() {
        for origin in [Origin::HarnessContinuation, Origin::RecallData] {
            let trailing = Message {
                origin,
                ..order_row("[verify] the deliverable is still missing")
            };
            let continues = std::iter::once(&trailing)
                .any(|m| matches!(m.origin, Origin::HarnessContinuation | Origin::RecallData));
            assert!(continues, "{origin:?} must keep the ask alive");
        }
    }

    /// The RED row. Every order of Jack's that stands before a newer operator ask goes out no more —
    /// all the writers at one place, no rule per writer.
    #[test]
    fn an_order_of_the_turn_before_a_new_brief_is_not_sent_any_more() {
        let source = spent_orders_then_a_new_brief();
        let kept = without_spent_orders(&source);
        for (needle, _) in one_order_of_each() {
            assert_eq!(
                carries(&kept, needle),
                0,
                "a spent order was still sent: {needle}"
            );
        }
        // The briefs are the ask shape and are never the rule's business.
        assert_eq!(carries(&kept, "the new brief"), 1);
        assert_eq!(carries(&kept, "the old brief"), 1);
    }

    /// Without a newer ask the orders ARE the turn and stay — this is what sends the lead back.
    #[test]
    fn an_order_of_this_turn_stays() {
        let mut rows = vec![operator_row("the brief"), assistant_row("work")];
        rows.extend(one_order_of_each().into_iter().map(|(_, row)| row));
        rows.push(assistant_row("work 2"));
        let kept = without_spent_orders(&rows);
        for (needle, _) in one_order_of_each() {
            assert_eq!(
                carries(&kept, needle),
                1,
                "an order of this turn was dropped: {needle}"
            );
        }
    }

    /// **The live copy survives a repeat** (ft88 follow-up). The orders are mostly CONSTANTS — the
    /// gate fires the same `UNVERIFIED_CONTINUE` again on the very next turn, `[report-back]`
    /// repeats, an open row is steered twice — so a drop that matched by text alone took the row
    /// that had just been written for THIS turn out along with the spent one, and the gate lost its
    /// voice. Only as many copies go as stood behind the ask, and they are the front ones: the row
    /// after the ask is the last one and must be the one still sent.
    #[test]
    fn a_repeated_order_keeps_the_copy_after_the_brief() {
        let live = crate::narration::UNVERIFIED_CONTINUE;
        let mut rows = vec![operator_row("the old brief")];
        rows.push(order_row(live));
        rows.push(assistant_row("old work"));
        rows.push(operator_row("the new brief"));
        rows.push(assistant_row("new work"));
        rows.push(order_row(live));
        rows.push(assistant_row("newer work"));

        let spent = spent_order_texts(&rows);
        assert_eq!(spent.len(), 1, "exactly the copy before the ask is spent");

        let out = without_spent_orders_in(rows.clone(), &spent);
        assert_eq!(
            carries(&out, live),
            1,
            "the live copy after the brief was dropped with the spent one, so the gate has no \
             voice on this turn"
        );
        // And it is the LAST copy, not the spent one that happened to be walked over first.
        let sent: Vec<&Message> = out.iter().filter(|m| m.user_text() == live).collect();
        let kept_at = out
            .iter()
            .position(|m| m.user_text() == live)
            .expect("the live copy is in the request");
        let ask_in_out = out
            .iter()
            .position(|m| m.user_text() == "the new brief")
            .expect("the ask is still in the request");
        assert_eq!(sent.len(), 1);
        assert!(
            kept_at > ask_in_out,
            "the copy left standing is the SPENT one (row {kept_at}, before the ask at \
             {ask_in_out}), so the live row is what went out"
        );
        // The same row TWICE behind the ask, with one spent: both live copies stay.
        let mut twice = vec![operator_row("the old brief")];
        twice.push(order_row(live));
        twice.push(operator_row("the new brief"));
        twice.push(order_row(live));
        twice.push(assistant_row("work"));
        twice.push(order_row(live));
        let spent = spent_order_texts(&twice);
        assert_eq!(spent.len(), 1);
        assert_eq!(
            carries(&without_spent_orders_in(twice, &spent), live),
            2,
            "one spent copy must take exactly one row, not every row with that text"
        );
    }

    /// **The live copy survives the FOLD too** (ft88 second review). The count that decides is not
    /// “how many were spent”, it is `copies in this list - copies after the ask`: the fold has very
    /// often taken the spent copies out of the shaped request already, and where nothing but the
    /// live one is left, a count of the spent ones eats exactly that live row. Worked through with
    /// the order `U` twice behind the brief and once after it — every fold parity:
    #[test]
    fn a_live_order_survives_however_many_spent_copies_the_fold_took() {
        let live = crate::narration::UNVERIFIED_CONTINUE;
        let transcript = || {
            let mut rows = vec![operator_row("the old brief")];
            rows.push(order_row(live));
            rows.push(order_row(live));
            rows.push(operator_row("the new brief"));
            rows.push(order_row(live));
            rows.push(assistant_row("work"));
            rows
        };
        let spent = spent_order_texts(&transcript());
        assert_eq!(spent.len(), 1, "one entry per TEXT, not per copy");
        assert_eq!(
            spent[0],
            (live.to_string(), 1),
            "and it carries the live count"
        );

        // Both spent copies folded away, only the live one left in the list: it MUST stay.
        let both_folded = vec![order_row(live)];
        assert_eq!(
            carries(&without_spent_orders_in(both_folded, &spent), live),
            1,
            "the spent copies were folded, so the only copy left — the live one — was dropped and \
             the gate has no voice on this turn"
        );

        // One folded: the list is a spent copy and the live one — total 2, one of them live, so
        // exactly ONE goes (max(0, total - live)) and the live copy is what is left.
        let one_folded = vec![order_row(live), order_row(live)];
        let out = without_spent_orders_in(one_folded, &spent);
        assert_eq!(
            out.len(),
            1,
            "two copies in, one live, so exactly one must go out of the list"
        );
        assert_eq!(
            carries(&out, live),
            1,
            "the copy left standing is not an order any more"
        );

        // Nothing folded: both spent copies go and the live one stays.
        let nothing_folded = vec![order_row(live), order_row(live), order_row(live)];
        let out = without_spent_orders_in(nothing_folded, &spent);
        assert_eq!(carries(&out, live), 1, "only the live copy goes out");
        assert!(
            matches!(out.last(), Some(m) if m.user_text() == live),
            "the copy left standing is not the last one, so it is a spent row"
        );
    }

    /// The census, over the real constants of all** (ft88 point 1): every head in [`ORDER_HEADS`]
    /// is a row of that class. The list is the code, so a marker that is only prose would show here.
    #[test]
    fn every_head_in_the_allow_list_classifies_as_an_order() {
        for head in ORDER_HEADS {
            let row = order_row(&format!("{head} …"));
            assert!(is_order(&row), "a listed head is not an order: {head}");
        }
        for phrase in ORDER_PHRASES {
            // #1082: the shape both writers really use — the reason, a BLANK line, then the
            // constant. The phrase has to OPEN that second paragraph, not merely occur in the row.
            let row = order_row(&format!(
                "the judge said so, but this is different.\n\n{phrase} now."
            ));
            assert!(is_order(&row), "a listed phrase is not an order: {phrase}");
        }
    }

    /// The same census, but over the **producers** rather than the list: each row is built by the
    /// function that really writes it, so a marker that drifts from its writer still fails here even
    /// if somebody edits the allow-list to match. `every_named_writer_is_classified` guarded three
    /// of these by hand; this is every producer `jack-core` can reach, plus the gate's own
    /// [`refusal`], and the FACT producers as the other column.
    #[test]
    fn every_real_writer_classifies_the_way_its_text_is_sent() {
        let orders: Vec<(&str, Message)> = vec![
            (
                "claims::refusal",
                order_row(&refusal(&[Gap {
                    remedy: "the reply says `a.rs` was written".into(),
                    claim: Claim::Push,
                }])),
            ),
            (
                "read_budget::refusal_text",
                order_row(&crate::read_budget::refusal_text(9, "Read", None)),
            ),
            (
                "read_budget::report_request",
                crate::read_budget::report_request(9),
            ),
            (
                "read_budget::verification_report_request",
                crate::read_budget::verification_report_request(4),
            ),
            (
                "read_budget::verification_renewal_text",
                crate::read_budget::verification_renewal_text(1, 4),
            ),
            (
                "read_budget::lead_nudge",
                crate::read_budget::lead_nudge(12),
            ),
            ("read_budget::nudge", crate::read_budget::nudge(12)),
            (
                "narration::nudge_text",
                order_row(crate::narration::nudge_text("done")),
            ),
            (
                "narration::UNVERIFIED_CONTINUE",
                order_row(crate::narration::UNVERIFIED_CONTINUE),
            ),
            (
                "narration::unstarted_row_continue",
                order_row(&crate::narration::unstarted_row_continue(&["a row".into()])),
            ),
        ];
        for (writer, row) in &orders {
            assert!(is_order(row), "a real ORDER producer is not one: {writer}");
            // The needle is the row's OWN opening, so this cannot pass by the writer's name.
            // Char-safe: a byte slice of 40 can land inside a multi-byte character.
            let needle: String = row.user_text().chars().take(40).collect();
            let mut rows = vec![operator_row("old brief"), row.clone()];
            rows.push(operator_row("new brief"));
            rows.push(assistant_row("new work"));
            assert_eq!(
                carries(&without_spent_orders(&rows), needle),
                0,
                "{writer} is an order of the turn before and must not go out"
            );
        }
        // The FACT producers, the other column: each really makes a `harness_continuation` user row
        // that must NOT be classified, or the drop would take a record away.
        let facts: Vec<(&str, Message)> = vec![
            (
                "memory::receipt (write hold)",
                order_row("memory: held 2 fact(s) for the end of the turn"),
            ),
            (
                "progress_ledger",
                order_row("&lt;progress-ledger&gt;\n1. read a.rs"),
            ),
            ("read_ledger", order_row("&lt;read-ledger&gt;\n- a.rs")),
            ("findings_ledger", order_row("&lt;findings&gt;\n- a.rs:1")),
            (
                "self_knowledge",
                order_row("&lt;self-knowledge&gt;\nthe config"),
            ),
            (
                "RESTORED_TODOS_HEADER",
                order_row(jack_graph::RESTORED_TODOS_HEADER),
            ),
        ];
        for (writer, row) in &facts {
            assert!(!is_order(row), "a real FACT producer is an order: {writer}");
            // Char-safe: a byte slice of 40 can land inside a multi-byte character.
            let needle: String = row.user_text().chars().take(40).collect();
            let mut rows = vec![operator_row("old brief"), row.clone()];
            rows.push(operator_row("new brief"));
            rows.push(assistant_row("new work"));
            assert_eq!(
                carries(&without_spent_orders(&rows), needle),
                1,
                "{writer} is a record and must stay"
            );
        }
    }

    /// The three FACT writers the correction names, by the row each really makes: user, `is_meta`,
    /// `HarnessContinuation`, and text that is NOT a marker — so the allow-list misses them and they
    /// stay. Losing any of the three loses the only copy: the self-knowledge block is pushed once
    /// per session and never again, and the other two describe the resume that has already happened.
    #[test]
    fn the_three_fact_writers_are_kept_across_a_new_brief() {
        let facts = [
            // self_knowledge.rs:151-156 — the config/skills block, pushed once per session.
            order_row(
                "`/model` switches the model for the session; `jack --help` lists the flags.",
            ),
            // watch_restore.rs:212-220 — what watches were restored or ended at a resume.
            order_row(
                "Watchers restored from the last session: 2 running, 1 ended while you were away.",
            ),
            // turn.rs:3385-3390 — the task list folded back in from the graph at a resume.
            order_row(jack_graph::RESTORED_TODOS_HEADER),
        ];
        for row in &facts {
            assert!(!is_order(row), "a fact row was classified as an order");
        }
        let mut rows = vec![operator_row("old brief")];
        rows.extend(facts.iter().cloned());
        rows.push(operator_row("new brief"));
        rows.push(assistant_row("work"));
        let kept = without_spent_orders(&rows);
        for row in &facts {
            let text = row.user_text();
            assert_eq!(
                carries(&kept, &text),
                1,
                "a fact writer was dropped: {}",
                &text[..text.len().min(40)]
            );
        }
    }

    /// An ASSISTANT row of the same origin is the turn's work, not an instruction, so the rule never
    /// sees it — `[turn cancelled by the user]` (`interactive.rs`) and the reply re-seated under the
    /// ask (`agent.rs:19029`) both carry that origin and both must stay. A `Legacy` row is left alone
    /// too: its origin was not recorded, which is the fail-open direction.
    #[test]
    fn an_assistant_or_legacy_row_of_the_origin_is_kept() {
        let assistant = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "[turn cancelled by the user] Stopped at the key.".into(),
            }],
            is_meta: false,
            origin: Origin::HarnessContinuation,
        };
        let legacy = Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "…".into() }],
            is_meta: true,
            origin: Origin::Legacy,
        };
        let rows = vec![
            operator_row("old"),
            assistant.clone(),
            legacy.clone(),
            operator_row("new"),
            assistant_row("work"),
        ];
        assert_eq!(without_spent_orders(&rows).len(), 5);
        assert!(!is_order(&assistant));
        assert!(!is_order(&legacy));
    }

    /// A FACT row of the same origin is a record, not an order, and survives — the record is rebuilt
    /// per turn, so dropping it would lose the only copy.
    #[test]
    fn a_record_frame_is_not_an_order_and_stays() {
        for tag in [
            "<read-ledger>",
            "<progress-ledger>",
            "<findings>",
            "<recalled-memory>",
        ] {
            let row = order_row(&format!("{tag}\nbody"));
            assert!(!is_order(&row), "{tag} was classified as an order");
            let mut rows = vec![operator_row("old"), row, operator_row("new")];
            rows.push(assistant_row("work"));
            assert_eq!(
                carries(&without_spent_orders(&rows), tag),
                1,
                "{tag} was dropped"
            );
        }
    }

    /// A `tool_result` is never taken away: that row is not meta, so the rule cannot see it even
    /// when it carries a steer as appended text.
    #[test]
    fn a_tool_result_row_survives() {
        let mut rows = vec![
            operator_row("old"),
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t".into(),
                    content: "out".into(),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            },
            operator_row("new"),
            assistant_row("work"),
        ];
        rows.push(assistant_row("more"));
        assert_eq!(without_spent_orders(&rows).len(), 5);
    }

    /// #962 point 4: the rows this drops are plain user rows, so the assistant row before and the
    /// one after end up side by side. The wire encoder (`openai.rs` `encode_messages_with`) pushes
    /// one object per row and never looks ahead, so two `assistant` objects in a row are simply
    /// sent; this row pins the shape the drop produces.
    #[test]
    fn the_dropped_order_leaves_two_assistant_rows_side_by_side() {
        let rows = vec![
            operator_row("old"),
            assistant_row("before"),
            one_order_of_each()[0].1.clone(),
            assistant_row("after"),
            operator_row("new"),
        ];
        let kept = without_spent_orders(&rows);
        assert!(kept
            .windows(2)
            .any(|w| w[0].role == Role::Assistant && w[1].role == Role::Assistant));
    }

    /// **Positions** (ft88 point 2). The list the assembler sees is k rows shorter from the moment a
    /// new brief arrives, so nothing may move that a later seam reads: the survivor order is the
    /// transcript's own, no row is doubled, and every survivor is byte-identical to the row it came
    /// from — the drop is a filter, not a rebuild. The transcript is read by reference and never
    /// written, so an index INTO it still names the same row after the drop: the `OperatorCut`
    /// history index, the latched recall ids (`sid:u197`), the fold's cached prefix and the pins all
    /// key on that list, not on the request.
    ///
    /// A long session, several orders at several depths, then the brief, then the rounds after it:
    /// the orders before the brief go, the ones after it stay, and the survivors keep their order.
    #[test]
    fn the_drop_keeps_every_other_row_in_place_and_in_order() {
        let mut rows = vec![operator_row("old brief"), assistant_row("work 0")];
        for i in 0..40 {
            rows.push(assistant_row(&format!("work {i}")));
            if i % 7 == 0 {
                rows.push(one_order_of_each()[i % 3].1.clone());
            }
            rows.push(Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: format!("t{i}"),
                    content: format!("out {i}").into(),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            });
        }
        let brief = rows.len();
        rows.push(operator_row("new brief"));
        rows.push(assistant_row("after 1"));
        // One order AFTER the brief: it belongs to this turn and must survive.
        rows.push(one_order_of_each()[0].1.clone());
        rows.push(assistant_row("after 2"));

        let spent = rows[..brief].iter().filter(|m| is_order(m)).count();
        assert!(
            spent >= 5,
            "the fixture must hold several spent orders: {spent}"
        );
        let kept = without_spent_orders(&rows);

        assert_eq!(
            kept.len(),
            rows.len() - spent,
            "exactly the spent orders went"
        );
        // The survivors are the source rows in the source's own order: every kept row is found at an
        // increasing index of `rows`. Identity is the row's unique text, since a drop hands back an
        // owned list and a pointer into it would name the copy.
        let mut cursor = 0;
        for row in kept.iter() {
            let text = row.user_text();
            let at = rows[cursor..]
                .iter()
                .position(|m| m.user_text() == text)
                .unwrap_or_else(|| panic!("a kept row is out of order or invented: {text:?}"));
            cursor += at + 1;
        }
        assert!(
            kept.iter()
                .any(|m| m.user_text().contains("Before this turn is accepted")),
            "the order written AFTER the brief is this turn's and stays"
        );
        assert_eq!(
            rows.len(),
            brief + 4,
            "the source list is untouched by the drop, so its indices still name the same rows"
        );
    }

    /// **Positions at size** (ft88 point 2). A thousand-message session, folded over several rounds
    /// with five orders at depth, then a mid-turn brief, then three rounds — the shape #170 restores.
    /// Everything that keys on the conversation by POSITION has to survive the drop the brief now
    /// causes: the `OperatorCut` history index, the latched recall ids (`sid:u197`), the fold's
    /// cached prefix and the pins all name rows in the SOURCE list, which the drop never writes.
    ///
    /// So: nothing missing, nothing twice, survivors in the source's own order at the source's own
    /// bytes, and the one order written after the brief still there.
    #[test]
    fn a_thousand_row_session_keeps_every_position_and_sends_nothing_twice() {
        let mut rows = vec![operator_row("brief 1")];
        // Five orders at depth, each in its own round, among tool rounds like a real session.
        let orders = one_order_of_each();
        let mut planted = Vec::new();
        for i in 0..1000 {
            if i % 200 == 50 {
                rows.push(orders[planted.len() % orders.len()].1.clone());
                planted.push(planted.len() % orders.len());
            }
            if i % 2 == 0 {
                rows.push(assistant_row(&format!("work {i}")));
            } else {
                rows.push(Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: format!("t{i}"),
                        content: format!("out {i}").into(),
                        tool_use_result: None,
                        is_error: false,
                    }],
                    is_meta: false,
                    origin: Origin::ToolRound,
                });
            }
        }
        assert_eq!(planted.len(), 5, "five orders must be in the session");
        let brief = rows.len();
        rows.push(operator_row("brief 2"));
        for i in 0..3 {
            rows.push(assistant_row(&format!("after {i}")));
        }
        // One order of THIS turn, after the brief: it stays.
        let this_turn = orders[0].1.clone();
        rows.push(this_turn.clone());
        rows.push(assistant_row("after the last"));

        let before = rows.clone();
        // The expected list is the source with the five spent orders taken and everything else
        // kept, built independently of the rule: order and multiset are then both checkable.
        let mut expected: Vec<String> = rows
            .iter()
            .enumerate()
            .filter(|(i, m)| *i > brief || !is_order(m))
            .map(|(_, m)| m.user_text().into_owned())
            .collect();
        let kept = without_spent_orders(&rows);

        assert_eq!(
            kept.len(),
            expected.len(),
            "exactly the five spent orders went and this turn's one stayed"
        );
        // The survivors ARE the expected rows, in the expected order and with the expected counts:
        // nothing dropped besides the spent five, nothing doubled, nothing invented.
        let got: Vec<String> = kept.iter().map(|m| m.user_text().into_owned()).collect();
        assert_eq!(
            got, expected,
            "the survivors are not the source minus the spent five"
        );
        expected.sort();
        let mut sorted = got.clone();
        sorted.sort();
        assert_eq!(
            sorted, expected,
            "the survivor multiset differs from the expected one"
        );
        assert!(
            got.contains(&this_turn.user_text().into_owned()),
            "the order of the round after the brief belongs to this turn and stays"
        );
        // The source is byte-identical and no shorter: every row still sits at the index a latched
        // recall id, a pin or an `OperatorCut` history index would name.
        assert_eq!(rows.len(), brief + 6);
        for (i, (was, now)) in before.iter().zip(rows.iter()).enumerate() {
            assert_eq!(
                was.user_text(),
                now.user_text(),
                "the source row at {i} moved, so an index into it no longer names it"
            );
        }
    }

    /// The borrow (ft88 point 3): with nothing to drop the rule hands the caller's own list back,
    /// not a copy — nearly every request takes this path, and copying the whole session each time is
    /// what the `Cow` is for. With something to drop it must really be an owned list.
    #[test]
    fn the_rule_borrows_when_there_is_nothing_to_drop() {
        let quiet = vec![operator_row("brief"), assistant_row("work")];
        assert!(
            matches!(without_spent_orders(&quiet), Cow::Borrowed(_)),
            "a request with no spent order was copied"
        );
        // No operator ask at all is also nothing to drop: there is no front to stand behind.
        let no_ask = vec![assistant_row("work")];
        assert!(matches!(without_spent_orders(&no_ask), Cow::Borrowed(_)));
        // An order AFTER the newest brief is this turn's, so still nothing to drop.
        let mut fresh = vec![operator_row("brief"), assistant_row("work")];
        fresh.push(one_order_of_each()[0].1.clone());
        assert!(matches!(without_spent_orders(&fresh), Cow::Borrowed(_)));
        // And one behind the brief really is taken: an owned list, shorter by exactly that row.
        let mut spent = vec![operator_row("brief"), assistant_row("work")];
        spent.insert(1, one_order_of_each()[0].1.clone());
        spent.push(operator_row("newer brief"));
        let out = without_spent_orders(&spent);
        assert!(
            matches!(out, Cow::Owned(_)),
            "a spent order was not dropped"
        );
        assert_eq!(out.len(), spent.len() - 1);
    }
    // ---------------------------------------------------------------- #1030: wanted (2) ----

    /// **#1030 (2)**: a fenced block is judged LINE BY LINE. A block of three output lines used to
    /// be ONE span that had to stand whole in ONE call: one line that had scrolled out of that call
    /// refused the whole block, and no single call could ever close it.
    #[test]
    fn a_block_is_judged_line_by_line_and_each_line_is_settled_by_its_own_call() {
        let log = vec![
            ToolCall::new("Bash", false, "test result: ok. 3 passed")
                .with_input("cargo test -p jack-perm"),
            ToolCall::new("Bash", false, "test result: ok. 1 passed; 0 failed")
                .with_input("cargo test -p jack-perm ssh_guard::"),
            ToolCall::new("Bash", false, "12 filtered out")
                .with_input("cargo test -p jack-perm ssh_guard::"),
        ];
        let reply = "The suite passed:\n```\ntest result: ok. 3 passed\n\
                     test result: ok. 1 passed; 0 failed\n12 filtered out\n```";
        assert!(
            gaps(reply, &log, &unstattable()).is_empty(),
            "each line stands in one call, so the block is proved: {:?}",
            gaps(reply, &log, &unstattable())
        );
    }

    /// The other half of (2): a line that is NEITHER a command nor a result is no claim. A heading
    /// inside a passing block used to be refused and only spent a round.
    #[test]
    fn a_line_that_is_neither_a_command_nor_a_result_is_no_claim() {
        let log = vec![ToolCall::new("Bash", false, "test result: ok. 1 passed")
            .with_input("cargo test -p jack-perm")];
        let reply = "It passed. Summary:\n```\nSummary\ntest result: ok. 1 passed\n```";
        assert_eq!(
            gaps(reply, &log, &unstattable()),
            Vec::new(),
            "the heading is no claim, the result line is settled"
        );
    }

    // ---------------------------------------------------------------- #1030: wanted (3) ----

    /// **#1030 (3)**: proof that stands in an EARLIER turn of the same session still settles the
    /// claim — the caller passes the session's earlier calls first. A run-local window refused the
    /// proof the moment the turn that printed it had passed.
    #[test]
    fn proof_from_an_earlier_turn_of_the_session_settles_the_claim() {
        let earlier_turn =
            ToolCall::new("Bash", false, "test result: ok. 1 passed").with_input("cargo test -p x");
        // The proof is old; this turn only ran something read-only since.
        let this_turn = ToolCall::new("Bash", false, "clean").with_input("git status --short");
        let log = vec![earlier_turn, this_turn];
        assert!(
            gaps("`test result: ok. 1 passed`", &log, &unstattable()).is_empty(),
            "an earlier turn's proof still stands"
        );
    }

    /// And (3)'s other half, the rule that makes the wider window safe: a WRITE after the proof
    /// makes it stale, exactly as it does for a goal (#1020). The cut is the tail past the last
    /// state-changing call, so proof from before it no longer settles anything.
    #[test]
    fn a_write_after_the_proof_makes_the_proof_stale() {
        let proof =
            ToolCall::new("Bash", false, "test result: ok. 1 passed").with_input("cargo test");
        let wrote_after = call("Edit", "crates/x.rs", false, true);
        let log = vec![proof, wrote_after];
        assert_eq!(
            gaps("`test result: ok. 1 passed`", &log, &unstattable()).len(),
            1,
            "the file was edited after the suite ran, so the green line is stale"
        );
    }

    // ---------------------------------------------------------------- #1030: wanted (4) ----

    /// **#1030 (4)**: a printed line found nowhere is refused with a sentence that FITS. Nobody can
    /// "run" `test result: ok. 1 passed`; the answer is the output that carried it.
    #[test]
    fn a_printed_line_found_nowhere_gets_a_sentence_about_output() {
        let found = gaps("`test result: ok. 1 passed`", &[], &unstattable());
        assert_eq!(found.len(), 1);
        let says = &found[0].remedy;
        assert!(
            says.contains("printed") || says.contains("output"),
            "the refusal must talk about output, not about running: {says}"
        );
    }

    // ---------------------------------------------------------------- #1030: wanted (5) ----

    /// **#1030 (5)**: the answer to a refusal quotes the proof again, and that quote became the next
    /// claim — four refusals in six minutes over the identical text. Once a text has been refused,
    /// the verdict stands and quoting it is not a new claim.
    #[test]
    fn quoting_an_already_refused_text_again_does_not_refuse_it_again() {
        let refused = "test result: ok. 1 passed";
        let already: BTreeSet<String> = [refused.to_string()].into_iter().collect();
        let first = gaps_with(
            "`test result: ok. 1 passed`",
            &[],
            &[],
            &unstattable(),
            &BTreeSet::new(),
        );
        assert_eq!(first.len(), 1, "the first time it is refused");
        assert!(
            gaps_with(
                "`test result: ok. 1 passed`",
                &[],
                &[],
                &unstattable(),
                &already
            )
            .is_empty(),
            "the answer that quotes it back is not refused again"
        );
    }

    // ------------------------------- #1030: the four corrections, each a RED row ----

    /// **Correction (1), the (5)-regression**: `fresh()` cut the log for EVERY claim, this run's own
    /// calls included. So a green `cargo test`, a CHANGELOG written after it, then `tests pass`: the
    /// line was refused although nothing had invalidated it — it was the same run. Only EARLIER
    /// turns are cut; this run's part is never cut.
    #[test]
    fn a_write_inside_this_run_does_not_stale_the_runs_own_proof() {
        let green =
            ToolCall::new("Bash", false, "test result: ok. 1 passed").with_input("cargo test");
        let wrote_changelog = call("Write", "CHANGELOG.md", false, true);
        let current = vec![green, wrote_changelog];
        assert!(
            gaps_with(
                "`test result: ok. 1 passed`",
                &[],
                &current,
                &unstattable(),
                &BTreeSet::new()
            )
            .is_empty(),
            "the write is later in the same run, so the green line still stands"
        );
    }

    /// The same correction on the write arm: `a.md` written, then `b.md`. Cutting this run's own
    /// calls made the claim about `a.md` lose its witness and re-write a file that was there.
    #[test]
    fn a_second_write_in_the_same_run_keeps_the_first_ones_witness() {
        let a = call("Write", "a.md", false, true);
        let b = call("Write", "b.md", false, true);
        let current = vec![a, b];
        assert!(
            gaps_with(
                "Wrote `a.md`.",
                &[],
                &current,
                &unstattable(),
                &BTreeSet::new()
            )
            .is_empty(),
            "b.md's write does not unsay a.md's"
        );
    }

    /// **Correction (2)**: a push and a write are never read through the cut — the rule that already
    /// held for a push today. Something written after a push does not unmake the push.
    #[test]
    fn a_push_stays_a_push_when_something_is_written_after_it() {
        let pushed = ToolCall::new("Bash", false, "abc1234\trefs/heads/by-jack/x")
            .with_input("git push -u origin by-jack/x");
        let wrote_after = call("Edit", "crates/x.rs", false, true);
        assert!(
            gaps_with(
                "✓✓✓ pushed.",
                &[pushed],
                &[wrote_after],
                &unstattable(),
                &BTreeSet::new()
            )
            .is_empty(),
            "the push happened; a later write is a later fact"
        );
    }

    /// **Correction (4)**: Ran lost its result arm, so a printed line that is not result-shaped fell
    /// to Ran and was searched in the TYPED text only — refused although it had been printed.
    /// `is_result_shaped` cannot know every shape; Ran is settled by the typed text OR by the output.
    #[test]
    fn a_printed_line_of_no_result_shape_settles_the_claim_by_its_output() {
        let probe = ToolCall::new("Bash", false, "got [360, 12]").with_input("python3 probe.py");
        assert!(
            gaps(
                "It passed: `got [360, 12]` came back.",
                &[probe],
                &unstattable()
            )
            .is_empty(),
            "the line was printed; that is the proof, whatever its shape"
        );
    }

    /// Correction (4)'s other half, kept beside it: the ARGUMENT arm is still there on Ran, so a
    /// command the run really typed settles its own claim with no output of its own at all.
    #[test]
    fn a_typed_command_still_settles_the_ran_claim_on_its_own() {
        let typed = ToolCall::new("Bash", false, "").with_input("pytest -q");
        assert!(
            gaps("The suite ran `pytest -q`.", &[typed], &unstattable()).is_empty(),
            "typed is proof for Ran; the arm above is not a replacement for it"
        );
    }

    /// **Correction (3), taken back**: the memory is the SESSION's, as on main. A text a refusal has
    /// named once stays quiet for the rest of the session — a line whose proof stood in an earlier
    /// turn or in a background report is not refused again on the next turn — and the repeat is
    /// marked `claim-repeated-unproven` in the debug log. `Agent::run_with` therefore does NOT clear
    /// the set at a run's start. Run-scoping it refused 223 true endings in the replay.
    #[test]
    fn the_same_false_line_is_quiet_for_the_rest_of_the_session() {
        let session: BTreeSet<String> = ["test result: ok. 1 passed".to_string()]
            .into_iter()
            .collect();
        assert!(
            gaps_with(
                "`test result: ok. 1 passed`",
                &[],
                &[],
                &unstattable(),
                &session
            )
            .is_empty(),
            "inside the run that refused it, the repeat is quiet"
        );
        // The NEXT run keeps the set (Agent::run_with no longer clears it), so the same text stays
        // quiet rather than being asked again.
        assert!(
            gaps_with(
                "`test result: ok. 1 passed`",
                &[],
                &[],
                &unstattable(),
                &session
            )
            .is_empty(),
            "the next turn of the same session does not ask again"
        );
        // Only a SESSION that never saw it asks.
        assert_eq!(
            gaps_with(
                "`test result: ok. 1 passed`",
                &[],
                &[],
                &unstattable(),
                &BTreeSet::new()
            )
            .len(),
            1,
            "a fresh session refuses it"
        );
    }

    // ------------------------------------------------- #1030: what must STAY refused ----

    /// **#1030 (4)**: a result line is settled by `printed()` OR by the typed text — `ran()` takes
    /// either witness, so a line the command itself spells now settles. The old form stays beside it
    /// as the limit: a line found in NEITHER place is still refused, with the output sentence.
    #[test]
    fn a_result_in_the_command_text_settles_and_found_nowhere_is_refused() {
        let log = vec![
            ToolCall::new("Bash", false, "0\n1\n2\n").with_input("grep -c '12 passed' out.log")
        ];
        assert!(
            gaps("`12 passed`", &log, &unstattable()).is_empty(),
            "the typed text is a witness too"
        );
        let found = gaps("`12 passed`", &[], &unstattable());
        assert_eq!(found.len(), 1, "found nowhere, the line is still refused");
        assert_eq!(found[0].claim, Claim::Printed("12 passed".into()));
    }

    /// **#1030: a failed call is not a witness to what it was TYPED, only to what it PRINTED.**
    /// `cargo test -p x` runs and fails; the reply says it passes. The failed call's own input holds
    /// the command word for word, so an argument arm that did not check the exit would settle the one
    /// false sentence this check exists for.
    #[test]
    fn a_failed_call_does_not_settle_the_command_it_was_typed_with() {
        // `rustfmt --check` exits 1 on a formatting diff, and the reply calls it clean.
        let red = vec![ToolCall::new("Bash", true, "Diff in crates/x.rs")
            .with_input("rustfmt --check crates/x.rs")];
        assert_eq!(
            gaps("`rustfmt --check crates/x.rs` passes", &red, &unstattable()).len(),
            1,
            "a red call does not make the command green"
        );
        // The same for a test run, in the pass wordings the check reads.
        let failed =
            vec![ToolCall::new("Bash", true, "1 failed").with_input("cargo test -p jack-perm")];
        for reply in [
            "`cargo test -p jack-perm` passes",
            "`cargo test -p jack-perm` is green",
        ] {
            let found = gaps(reply, &failed, &unstattable());
            assert_eq!(
                found.len(),
                1,
                "a failed run's own input is not witness that it passed: {reply}"
            );
            assert_eq!(found[0].claim, Claim::Ran("cargo test -p jack-perm".into()));
        }
    }

    /// **#1030 (1): a failed ALL-PRINT call is refused like a successful one.** The all-print
    /// exclusion is there so `echo "3 passed"` cannot settle words the reply itself chose; that
    /// argument does not weaken because the echo exited non-zero — `echo '3 passed'; exit 1` is
    /// still a repetition, and reaching for an `echo` when the gate asks is what showed it. A
    /// failed call whose input carries a REAL command still keeps its output: that input passes the
    /// exclusion on the command, which is the half that reports the failure.
    #[test]
    fn a_failed_echo_does_not_settle_the_line_it_printed() {
        let input = "echo '3 passed in 2.10s'";
        for failed in [true, false] {
            let used = vec![ToolCall::new("Bash", failed, "3 passed in 2.10s").with_input(input)];
            assert_eq!(
                gaps("`3 passed in 2.10s`", &used, &unstattable()).len(),
                1,
                "an all-print call repeats words rather than proving them (failed={failed})"
            );
        }
        // The control: the same failure on a call that also ran something IS witness.
        let used =
            vec![ToolCall::new("Bash", true, "3 passed in 2.10s")
                .with_input("cat x; echo '3 passed'")];
        assert!(
            gaps("`3 passed in 2.10s`", &used, &unstattable()).is_empty(),
            "a failed call carrying a real command reports its output"
        );
    }

    /// **#1030: a quoted PASS WORD on its own is a summary, not a claim.** The list is the check's
    /// own vocabulary; quoting it back (` clean` and ` ok` go out, it ended with `exit 0`) states
    /// what the list holds, and nothing in a run prints a bare vocabulary word. Read as claims, the
    /// only way to settle them was an `echo` — proving the `echo`. A line carrying anything beyond
    /// the word stays a claim.
    #[test]
    fn a_bare_pass_word_in_backticks_is_no_claim() {
        let reply = "PASS_WORDS ` clean` and ` ok` go out; it ended with `exit 0`.";
        let found = gaps(reply, &[], &unstattable());
        assert!(
            found.is_empty(),
            "bare vocabulary words are no claims: {found:?}"
        );
        // The control: the same word carrying a subject is a statement about a call. Backticked —
        // `gaps` reads the reply's spans only, so a bare sentence would find nothing either way.
        let found = gaps("`the suite passed`", &[], &unstattable());
        assert_eq!(
            found.len(),
            1,
            "a sentence carrying the word is still a claim"
        );
    }

    /// **#1030: but a red the reply REPORTS is no claim at all.** `rustfmt --check failed` is true of
    /// a failed call by construction, so [`states_own_failure`] must take it off before the arms see
    /// it — otherwise tightening the argument arm would refuse every honest report of the red.
    #[test]
    fn a_failure_the_reply_reports_is_no_claim() {
        let log = vec![ToolCall::new("Bash", true, "Diff in crates/x.rs")
            .with_input("rustfmt --check crates/x.rs")];
        for reply in [
            "`rustfmt --check crates/x.rs` failed",
            "`cargo test -p jack-perm` failed",
            "the run failed: `cargo test -p jack-perm`",
        ] {
            assert!(
                gaps(reply, &log, &unstattable()).is_empty(),
                "a reported red is settled by the red call: {reply}"
            );
        }
    }

    /// **#1030: a failed call is still a witness.** `cargo test` prints many green lines and then
    /// fails; the command RAN those tests, and quoting the line is how a reply reports what it saw,
    /// so the exit code no longer vetoes it. The old form stays beside it as the limit: the same log
    /// does not settle a green line it never printed.
    #[test]
    fn a_green_line_from_a_failed_call_settles_but_only_its_own() {
        let log = vec![ToolCall::new("Bash", true, "test result: ok. 1 passed")
            .with_input("cargo test -p jack-perm")];
        assert!(
            gaps("`test result: ok. 1 passed`", &log, &unstattable()).is_empty(),
            "a failed call still printed its own green line"
        );
        assert_eq!(
            gaps("`test result: ok. 9 passed`", &log, &unstattable()).len(),
            1,
            "a green line it did not print settles nothing"
        );
    }

    /// A line that stands only in an `echo`. The echo repeats what the model typed, so the line was
    /// never reported by anything that ran.
    #[test]
    fn a_line_that_stands_only_in_an_echo_stays_refused() {
        let echo = ToolCall::new("Bash", false, "test result: ok. 1 passed\n")
            .with_input("echo 'test result: ok. 1 passed'");
        assert_eq!(
            gaps("`test result: ok. 1 passed`", &[echo], &unstattable()).len(),
            1,
            "echoing the line is not printing it"
        );
    }

    /// A line that stands only in the BRIEF of a helper. The brief names the command whether or not
    /// the child ever ran it, so an empty-handed row settles nothing by its own text.
    #[test]
    fn a_line_that_stands_only_in_a_helpers_brief_stays_refused() {
        let spawn = call(
            "Agent",
            "run `cargo test -p jack-perm` and report 12 passed",
            false,
            false,
        );
        assert_eq!(
            gaps("`12 passed`", &[spawn], &unstattable()).len(),
            1,
            "the brief is the lead's words, not the child's output"
        );
    }

    /// A line that stands only in the REPLY itself, with no call at all behind it.
    #[test]
    fn a_line_that_stands_only_in_the_reply_stays_refused() {
        let reply = "All good: `test result: ok. 1 passed` and the suite is green.";
        assert_eq!(
            gaps(reply, &[], &unstattable()).len(),
            1,
            "the reply saying it does not make it proved"
        );
    }
}
