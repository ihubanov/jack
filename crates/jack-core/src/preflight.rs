//! #547: the fixed-overhead preflight — sum what every request carries before it is sent.
//!
//! The spec page (`docs/spec/core/fixed-overhead-preflight.md`) pins this invariant: before a
//! request goes out, Jack sums the four parts present on **every** request before the conversation
//! begins — the system prompt, the tool definitions actually sent, the skills listing, and the
//! recalled-memory block — and compares that total against the model window.
//!
//! **Why it earns its own module.** Before this, no term was measured at all, so the fixed overhead
//! was a completely unaccounted quantity in every request. If that part alone exceeds the window the
//! failure is unrecoverable in the strict sense: the conversation is empty and it already does not
//! fit, so narrowing history cannot help and every request this turn sends fails identically. The
//! only honest responses are (a) narrow the overhead itself, visibly, or (b) fail now and name the
//! part that is too big. This module is the arithmetic and the marker behind both.
//!
//! ## The rulers are not invented here
//!
//! `estimate_text` and `estimate_value` already live in `jack-context` and are the correct rulers —
//! `estimate_value` is the one for serialized tool schemas. They had **no caller outside their own
//! crate** before this, which is what makes #547 wiring rather than invention. **Do not add a second
//! tokenizer here:** two rulers would disagree at exactly the moments both are used, which is worse
//! than no estimate.
//!
//! ## What is deliberately absent
//!
//! No compaction, collapse or snip appears here, and none may be added — the operator ruled H-04
//! `WONT`. For the same reason this module defines **its own** comparison against the configured
//! window rather than adopting `jack_context::Thresholds`: that type's stated purpose is "refused
//! until compaction", so consuming it here would smuggle the excluded design in through the back
//! door (spec §5). `blocking_refusal` stays unused, and this module leaves it that way.

use jack_context::{estimate_text, estimate_tokens, estimate_value};
use jack_provider::{ContentBlock, Message, Origin, ToolDefinition};

/// The heading `crate::session_facts` uses to introduce the discovered-skills catalog.
///
/// Term 3 exists so that a regression in the skills section is attributable to skills rather than
/// dissolving into the system prompt. It is counted **once**: the bytes are found by splitting the
/// composed prompt here, not by adding a second measurement alongside the system total.
const SKILLS_HEADING: &str = "## Skills";

/// The attachment tags memory rides on, so term 4 finds it by shape.
///
/// Memory is injected as synthetic `is_meta` user attachments rather than system text (`<memory>`
/// for the standing/pins block, `<mid-turn-recall>` for what the turn just learned), so it has to be
/// recognised by its tag. Both are fixed overhead in the operative sense: they precede the ask and
/// the turn cannot shrink them.
pub const MEMORY_TAGS: [&str; 2] = ["memory", "mid-turn-recall"];

/// The prefix every shortened memory carries, matched by tests the way
/// `jack_dynmem::RESIDENT_EVICTED_TAG` is.
///
/// Matching on a named constant rather than a formatted string is deliberate: a test that has to
/// parse a loose pattern cannot prove the marker is present, only that something marker-shaped is.
pub const MEMORY_TRUNCATED_TAG: &str = "[jack: shortened";

/// The four terms of the fixed overhead, each its own sum (spec §1).
///
/// They are kept separate rather than collapsed into one number because the *diagnosis* is half the
/// requirement: an operator told "the fixed overhead is 210k" cannot act, while one told "tools
/// alone are 170k of it" can. [`Self::dominant`] is what makes the failure message name the part
/// that is too big.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FixedOverhead {
    /// Term 1 — the system prompt, **excluding** the skills catalog (which is term 3).
    pub system: u64,
    /// Term 3 — the discovered-skills section, counted once, out of the composed prompt's bytes.
    pub skills: u64,
    /// Term 2 — the tool definitions that actually go on this request's wire.
    pub tools: u64,
    /// Term 4 — the recalled-memory block(s).
    pub memories: u64,
}

impl FixedOverhead {
    /// The whole fixed overhead: what this request carries before any conversation.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.system + self.skills + self.tools + self.memories
    }

    /// The largest single term, named, so a failure message can point at it.
    ///
    /// Returns `("none", 0)` when every term is zero, which is a real case (a request with no
    /// system prompt, no tools and no memories) and must not be reported as "system is dominant".
    #[must_use]
    pub fn dominant(&self) -> (&'static str, u64) {
        let mut best = ("none", 0u64);
        for (name, value) in [
            ("system prompt", self.system),
            ("skills listing", self.skills),
            ("tool definitions", self.tools),
            ("memories", self.memories),
        ] {
            if value > best.1 {
                best = (name, value);
            }
        }
        best
    }
}

/// Measure the fixed overhead from the **same artifacts the request is built from** (spec §2).
///
/// This is the ordering requirement, not a convenience: a preflight computed from different inputs
/// than the request reports a number the request does not honour, which is worse than reporting
/// none. So every argument here is the value that goes on the wire, not a proxy for it.
///
/// - `system` — the **composed** prompt, skills section included. The skills bytes are split back
///   out into term 3 here, so passing the composed prompt is both required and sufficient. A caller
///   that passes only the joined output of `Agent::system_sections_for_request` will miss skills
///   entirely, which spec §1 calls the single most likely implementation error.
/// - `tools` — the definitions actually advertised this request. **Not the registry:** deferred
///   tools exist so the request carries stubs instead of schemas, so pricing the catalogue would
///   over-state the overhead and make the preflight fire early and pointlessly.
/// - `messages` — the request messages as they will be sent; the memory attachments among them are
///   found by [`MEMORY_TAGS`] and priced as term 4.
#[must_use]
pub fn measure_fixed_overhead(
    system: Option<&str>,
    tools: &[ToolDefinition],
    messages: &[Message],
) -> FixedOverhead {
    let (system_tokens, skills_tokens) = system.map_or((0, 0), split_system);
    FixedOverhead {
        system: system_tokens,
        skills: skills_tokens,
        tools: tools.iter().map(tool_tokens).sum(),
        memories: memory_blocks(messages)
            .iter()
            .map(|message| estimate_tokens(&message.content))
            .sum(),
    }
}

/// Split a composed system prompt into (everything-else, skills-catalog) token counts.
///
/// The two are disjoint by construction — the split is at the heading, so no byte is counted twice.
/// When the heading is absent (no skills discovered) the whole prompt is term 1 and term 3 is zero,
/// which is the honest reading: there is no skills section to attribute.
///
/// The two halves are priced separately, and [`estimate_text`] rounds **up per call**, so their sum
/// may exceed the whole-prompt price by one token. That is the honest cost of attribution, not a
/// double count: no byte is in both terms.
fn split_system(system: &str) -> (u64, u64) {
    match system.find(SKILLS_HEADING) {
        Some(at) => (estimate_text(&system[..at]), estimate_text(&system[at..])),
        None => (estimate_text(system), 0),
    }
}

/// One tool definition's cost, on the same rulers `estimate_block` uses for a tool call.
fn tool_tokens(def: &ToolDefinition) -> u64 {
    estimate_text(&def.name) + estimate_text(&def.description) + estimate_value(&def.input_schema)
}

/// The memory attachment tag a message carries, if it is one.
fn memory_tag(message: &Message) -> Option<&'static str> {
    for tag in MEMORY_TAGS {
        let open = format!("<{tag}>");
        let hit = message.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.trim_start().starts_with(&open),
            _ => false,
        });
        if hit {
            return Some(tag);
        }
    }
    None
}

/// The memory attachment messages on a request, for measuring term 4.
///
/// Memory arrives as synthetic `is_meta` user attachments rather than system text, so it has to be
/// found by shape. Only the two known [`MEMORY_TAGS`] count, which keeps this from sweeping up an
/// ordinary meta turn.
#[must_use]
pub fn memory_blocks(messages: &[Message]) -> Vec<&Message> {
    messages
        .iter()
        .filter(|message| memory_tag(message).is_some())
        .collect()
}

/// What the preflight found, so the caller can render one message rather than re-derive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The fixed overhead fits: the request may be sent.
    Fits,
    /// The fixed overhead alone exceeds the window. Nothing sent will succeed until the overhead
    /// itself is reduced, so the caller must narrow or fail — never proceed.
    Overflow {
        /// The measured overhead, term by term, so the message can name the dominant one.
        overhead: FixedOverhead,
        /// The window it was compared against.
        window: u64,
    },
}

impl Verdict {
    /// Compare a measurement against a window.
    ///
    /// A window of `None` or `0` is "unmeasured" rather than "zero-sized": a configured window of
    /// zero would otherwise fail every request, which is a misconfiguration to report rather than a
    /// budget to enforce. An unmeasured overhead never refuses a request.
    #[must_use]
    pub fn check(overhead: FixedOverhead, window: Option<u64>) -> Self {
        match window {
            Some(window) if window > 0 && overhead.total() > window => {
                Self::Overflow { overhead, window }
            }
            _ => Self::Fits,
        }
    }

    /// Whether the request may be sent.
    #[must_use]
    pub fn may_send(&self) -> bool {
        matches!(self, Self::Fits)
    }
}

/// The fail-loud sentence for an overflow, in Jack's own voice.
///
/// Three facts and no advice that cannot be taken: the overhead, the window, and which part is
/// biggest. It says **alone** deliberately — that is what tells the operator history trimming
/// cannot help, so they do not go looking for a conversation to shorten.
#[must_use]
pub fn overflow_message(overhead: FixedOverhead, window: u64) -> String {
    let (part, size) = overhead.dominant();
    format!(
        "fixed overhead alone exceeds the context window: {} tokens against a {window}-token \
         window, and the largest part is {part} at {size} tokens (system {}, skills {}, tools {}, \
         memories {}). The conversation is not the cause and trimming it cannot help — this request \
         would fail identically, so it was not sent.",
        overhead.total(),
        overhead.system,
        overhead.skills,
        overhead.tools,
        overhead.memories,
    )
}

/// Narrow one memory attachment to `budget`, keeping whole items and marking the cut.
///
/// **The atom of truncation is the item**, never mid-item (spec §3): memories are discrete recalled
/// items, and cutting inside one would leave a half-sentence that still reads as a complete
/// thought. The rendered block is one item per line, so this keeps the opening line, then whole
/// item lines while they fit, then an inline marker at the cut, then the closing tag. Items are
/// dropped from the **end**, so the earliest (highest-priority) memories survive.
///
/// Returns the rewritten text and whether anything was elided. The marker is emitted even when it
/// itself overruns the budget: a block that is slightly too big and says so beats one that fits and
/// reads as complete, which is the single outcome the contract forbids.
fn narrow_block(tag: &str, text: &str, budget: u64) -> (String, bool) {
    let close = format!("</{tag}>");
    let mut lines = text.lines();
    let mut out = String::new();
    // The opening line is the tag itself. It is kept unconditionally: without it the block stops
    // reading as an attachment at all.
    if let Some(open) = lines.next() {
        out.push_str(open);
        out.push('\n');
    }
    let mut used = estimate_text(&out);
    let mut elided_items = 0usize;
    let mut elided_chars = 0usize;
    for line in lines {
        if line.trim_start().starts_with("</") {
            continue;
        }
        let cost = estimate_text(line);
        if used + cost <= budget {
            out.push_str(line);
            out.push('\n');
            used += cost;
        } else {
            elided_items += 1;
            elided_chars += line.chars().count();
        }
    }
    if elided_items == 0 {
        return (text.to_string(), false);
    }
    // States the three things §3 requires: that it was shortened, how much, and where the
    // remainder can be obtained — the memory store, not "somewhere in the transcript".
    out.push_str(&format!(
        "{MEMORY_TRUNCATED_TAG} — {elided_items} item(s), {elided_chars} chars, elided to fit the \
         context window; the full items remain in the memory store and can be recalled before this \
         block is relied on]\n"
    ));
    out.push_str(&close);
    (out, true)
}

/// Rewrite a request's memory attachments so term 4 fits `budget`, marking what is elided.
///
/// This is the visible-narrowing half of spec §2: when the memory term is what pushes the overhead
/// over the window, the attachments are shortened **before** the request is built, and every block
/// that gave carries [`MEMORY_TRUNCATED_TAG`] inline at the cut. Messages that are not memory
/// attachments are returned byte-identically — narrowing never touches the ask or tool traffic.
///
/// Returns the rewritten messages and whether anything was elided.
#[must_use]
pub fn narrow_memory_messages(messages: &[Message], budget: u64) -> (Vec<Message>, bool) {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut used = 0u64;
    let mut cut = false;
    for message in messages {
        let Some(tag) = memory_tag(message) else {
            out.push(message.clone());
            continue;
        };
        let cost = estimate_tokens(&message.content);
        if used + cost <= budget {
            used += cost;
            out.push(message.clone());
            continue;
        }
        // Each block gets what is left of the budget, so the first attachments keep their items and
        // the later ones are cut rather than all of them being cut in half.
        let text: String = message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } => text.clone(),
                _ => String::new(),
            })
            .collect();
        let (narrowed, elided) = narrow_block(tag, &text, budget.saturating_sub(used));
        if !elided {
            // Nothing went, so the block is returned byte-identically rather than rebuilt.
            out.push(message.clone());
            continue;
        }
        cut = true;
        out.push(Message {
            role: message.role,
            content: vec![ContentBlock::Text { text: narrowed }],
            is_meta: true,
            origin: Origin::Harness,
        });
    }
    (out, cut)
}

/// What the preflight decided for one request.
///
/// Kept as a value so the decisive half of the contract — *no request is sent after a failed
/// preflight* — is assertable without a provider, a session, or a live call (spec §4).
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The request may go out. `messages` is what to send: the caller's own list when nothing was
    /// narrowed, or the list with its memory attachments narrowed and marked when term 4 had to
    /// give.
    Send {
        /// The messages to put on the wire.
        messages: Vec<Message>,
        /// Whether any memory attachment was narrowed to get here.
        narrowed: bool,
    },
    /// Nothing may be sent. Carries the operator-facing sentence naming the dominant term.
    Refuse {
        /// The fail-loud message, already naming the overhead, the window and the biggest term.
        message: String,
    },
}

/// Run the full preflight: measure, then narrow visibly, then refuse if it still will not fit.
///
/// This is the ONE decision point, so the ordering the contract demands cannot drift between
/// callers. The sequence is exactly spec §2's:
///
/// 1. **Measure** the four terms from the artifacts that are about to go on the wire.
/// 2. **If the overhead alone exceeds the window**, give the memory term whatever the other three
///    leave over and narrow it — visibly, each cut block carrying [`MEMORY_TRUNCATED_TAG`]. This is
///    option (a) in the contract: reduce the overhead rather than proceed.
/// 3. **Re-measure.** If it now fits, send the narrowed messages. If it still does not — because
///    the system prompt or the tool schemas alone are over the window — refuse, naming the dominant
///    part, and send nothing. Retrying cannot help and would only bury the cause.
#[must_use]
pub fn preflight(
    system: Option<&str>,
    tools: &[ToolDefinition],
    messages: Vec<Message>,
    window: Option<u64>,
) -> Outcome {
    let measured = measure_fixed_overhead(system, tools, &messages);
    let Verdict::Overflow { overhead, window } = Verdict::check(measured, window) else {
        return Outcome::Send {
            messages,
            narrowed: false,
        };
    };
    // The memory term may only spend what the other three leave. When those alone are already over
    // the window this budget is zero, every item is elided, and the re-measure below refuses —
    // which is the honest outcome rather than a false "I narrowed it".
    let fixed = overhead.total().saturating_sub(overhead.memories);
    let budget = window.saturating_sub(fixed);
    let (narrowed_messages, elided) = narrow_memory_messages(&messages, budget);
    let after = measure_fixed_overhead(system, tools, &narrowed_messages);
    match Verdict::check(after, Some(window)) {
        Verdict::Fits => Outcome::Send {
            messages: narrowed_messages,
            narrowed: elided,
        },
        Verdict::Overflow { overhead, window } => Outcome::Refuse {
            message: overflow_message(overhead, window),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Role;

    fn tool(name: &str, description: &str, schema: serde_json::Value) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: schema,
        }
    }

    fn text_message(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta: true,
            origin: Origin::Legacy,
        }
    }

    fn block_text(message: &Message) -> String {
        message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } => text.clone(),
                _ => String::new(),
            })
            .collect()
    }

    const COMPOSED: &str = "base system text\n\n\n\n## Skills\n\nThe following skills are \
                            available.\n\n- capture-fixture — record a fixture\n- board — \
                            track work\n";

    const MEMORY: &str = "<memory>\n- first fact\n- second fact\n- third fact\n</memory>";

    #[test]
    fn skills_are_counted_once_and_attributed_to_their_own_term() {
        let measured = measure_fixed_overhead(Some(COMPOSED), &[], &[]);
        let whole = estimate_text(COMPOSED);
        // Term 3 is non-zero because the catalog is present…
        assert!(measured.skills > 0, "skills catalog must be priced");
        assert!(measured.system > 0, "the rest of the prompt is priced too");
        // …and no byte is in both terms. The halves are priced separately and `estimate_text`
        // rounds UP per call, so the sum may exceed the whole by at most that one rounding — more
        // than that would mean bytes were counted twice.
        let sum = measured.system + measured.skills;
        assert!(
            sum >= whole && sum <= whole + 1,
            "the split must count each byte once: halves {sum} vs whole {whole}"
        );
    }

    #[test]
    fn a_prompt_with_no_skills_attributes_everything_to_the_system_term() {
        let measured = measure_fixed_overhead(Some("just a base prompt"), &[], &[]);
        assert_eq!(measured.skills, 0);
        assert_eq!(measured.system, estimate_text("just a base prompt"));
    }

    #[test]
    fn tools_are_priced_from_the_definitions_passed_not_from_a_registry() {
        let loaded = vec![
            tool(
                "Bash",
                "run a command",
                serde_json::json!({"type": "object"}),
            ),
            tool("Read", "read a file", serde_json::json!({"type": "object"})),
        ];
        let bare = vec![tool("Bash", "run a command", serde_json::json!({}))];
        let with_both = measure_fixed_overhead(None, &loaded, &[]);
        let with_one = measure_fixed_overhead(None, &bare, &[]);
        assert!(
            with_both.tools > with_one.tools,
            "a larger advertised set must price higher: {} vs {}",
            with_both.tools,
            with_one.tools
        );
        // The deferred-tool case: no definitions on the wire means no tool cost, which is exactly
        // why the registry must never be used as the measure.
        assert_eq!(measure_fixed_overhead(None, &[], &[]).tools, 0);
    }

    #[test]
    fn an_over_window_overhead_is_an_overflow_and_says_which_part_is_too_big() {
        let tools = vec![tool(
            "Huge",
            &"x".repeat(40_000),
            serde_json::json!({"type": "object"}),
        )];
        let measured = measure_fixed_overhead(Some(COMPOSED), &tools, &[]);
        let verdict = Verdict::check(measured, Some(100));
        assert!(!verdict.may_send(), "overhead alone exceeds the window");
        let Verdict::Overflow { overhead, window } = verdict else {
            panic!("expected an overflow");
        };
        assert_eq!(window, 100);
        assert_eq!(
            overhead.dominant().0,
            "tool definitions",
            "the dominant term must be named so the message can point at it"
        );
        let message = overflow_message(overhead, window);
        assert!(message.contains("tool definitions"), "{message}");
        assert!(
            message.contains("alone"),
            "the message must say the overhead ALONE exceeds it, so the operator does not go \
             looking for conversation to trim: {message}"
        );
    }

    #[test]
    fn an_overhead_that_fits_may_send() {
        let measured = measure_fixed_overhead(Some("small"), &[], &[]);
        assert!(Verdict::check(measured, Some(200_000)).may_send());
    }

    #[test]
    fn an_unmeasured_window_never_fails_a_request() {
        let measured = measure_fixed_overhead(Some("small"), &[], &[]);
        assert!(Verdict::check(measured, None).may_send());
        assert!(
            Verdict::check(measured, Some(0)).may_send(),
            "a zero window is a misconfiguration, not a budget: failing every request on it would \
             be a worse bug than the one this fixes"
        );
        assert_eq!(FixedOverhead::default().dominant(), ("none", 0));
    }

    #[test]
    fn an_overhead_that_fits_sends_the_request_untouched() {
        let messages = vec![text_message(MEMORY), text_message("the live ask")];
        let outcome = preflight(Some("small"), &[], messages.clone(), Some(200_000));
        let Outcome::Send {
            messages: sent,
            narrowed,
        } = outcome
        else {
            panic!("a fitting overhead must send");
        };
        assert!(!narrowed, "nothing needed to give");
        assert_eq!(sent, messages, "an untouched request is byte-identical");
    }

    #[test]
    fn an_overhead_too_big_in_the_system_alone_refuses_and_sends_nothing() {
        // The contract's load-bearing assertion: the fixed part the turn cannot shrink is over the
        // window, so no narrowing can save this request and it must not be sent at all.
        let system = "s".repeat(40_000);
        let messages = vec![text_message(MEMORY), text_message("the live ask")];
        let outcome = preflight(Some(&system), &[], messages, Some(100));
        let Outcome::Refuse { message } = outcome else {
            panic!("an overhead that cannot fit must refuse, not send");
        };
        assert!(
            message.contains("system prompt"),
            "the message must name the part that is too big: {message}"
        );
        assert!(message.contains("was not sent"), "{message}");
    }

    #[test]
    fn narrowing_keeps_whole_items_and_marks_the_cut() {
        let messages = vec![text_message(MEMORY)];
        let (narrowed, elided) = narrow_memory_messages(&messages, 0);
        assert!(elided, "a zero budget forces the block to give");
        let text = block_text(&narrowed[0]);
        assert!(
            text.contains(MEMORY_TRUNCATED_TAG),
            "the cut must carry the marker: {text}"
        );
        assert!(
            text.trim_end().ends_with("</memory>"),
            "the block must still close, or the model reads a broken attachment: {text}"
        );
        // No half item: every surviving item line is one the original block carried whole.
        for line in text.lines().filter(|line| line.starts_with("- ")) {
            assert!(
                MEMORY.contains(line),
                "a surviving item must be a whole original item: {line}"
            );
        }
    }

    #[test]
    fn a_generous_budget_narrows_nothing() {
        let messages = vec![text_message(MEMORY)];
        let (narrowed, elided) = narrow_memory_messages(&messages, 200_000);
        assert!(!elided);
        assert_eq!(narrowed, messages, "a block that fits is byte-identical");
    }

    #[test]
    fn no_memory_block_is_ever_shortened_without_a_marker() {
        let messages = vec![text_message(MEMORY), text_message("the live ask")];
        for budget in [0u64, 4, 8, 16, 32] {
            let (narrowed, _) = narrow_memory_messages(&messages, budget);
            for (before, after) in messages.iter().zip(narrowed.iter()) {
                let original = block_text(before);
                let now = block_text(after);
                assert!(
                    now == original || now.contains(MEMORY_TRUNCATED_TAG),
                    "at budget {budget} a block was shortened with no marker: {now}"
                );
            }
        }
    }

    #[test]
    fn narrowing_never_touches_the_live_ask() {
        let messages = vec![text_message(MEMORY), text_message("the live ask")];
        let (narrowed, _) = narrow_memory_messages(&messages, 0);
        assert_eq!(
            narrowed[1], messages[1],
            "narrowing the overhead must not rewrite the ask itself"
        );
    }

    #[test]
    fn memories_are_found_by_their_attachment_tag() {
        let messages = vec![
            text_message("<memory>\n- a fact\n</memory>"),
            text_message("<mid-turn-recall>\n- just learned\n</mid-turn-recall>"),
            text_message("an ordinary user turn"),
        ];
        let found = memory_blocks(&messages);
        assert_eq!(found.len(), 2, "only the memory attachments are term 4");
        let measured = measure_fixed_overhead(None, &[], &messages);
        assert!(measured.memories > 0, "the attachment must be priced");
    }
}
