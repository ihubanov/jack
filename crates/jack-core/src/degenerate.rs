//! §4.4 degenerate-output rung (#543): a detector for replies that are unusable as an answer.
//!
//! The operator ruling (2026-11-12, #380 note 28459) replaced the old "force one compaction and
//! retry" rung — which named H-04, now `WONT` — with a narrower one: a degenerate reply is
//! **detected, discarded from the conversation, never written to memory, and retried once**. This
//! module is only the first half: it *classifies*. The loop in [`crate::agent`] owns the discard,
//! the single retry and the visible stop, because those need the transcript and the observer.
//!
//! ## The six classes (spec §2) and the thresholds pinned here
//!
//! The ruling fixes behaviour, not numbers (spec §6), so every threshold below is the implementer's
//! choice, stated as a named constant with the reasoning next to it. They are deliberately
//! conservative: a false positive discards a good answer and spends a model call, so each rule is
//! narrow enough that ordinary prose cannot trip it.
//!
//! ## What is deliberately NOT detected here
//!
//! Two shapes already have their own one-shot handlers earlier in the loop, and duplicating them
//! here would double-handle one fault (`retry once` must stay once):
//!
//! - an **unparseable tool-call markup fragment** in the text channel — #398 owns it;
//! - a **marker-only** reply (text that is nothing but tool-call markers) — #417 owns it;
//! - a **whitespace-only final message** with a content block — #384 owns it (its `BlankReply`
//!   verdict is asserted by an existing test, so this rung must not steal the case);
//! - an **empty turn that stopped on `max_tokens`** — #313 owns it.
//!
//! The `Empty` class below therefore means exactly "no content blocks at all", which is the shape
//! none of the above already covers.

use jack_provider::{ContentBlock, StopReason};

/// One of the six degenerate classes named in the operator ruling (spec §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegenerateClass {
    /// The reply's language is not the session's declared language.
    WrongLanguage,
    /// The same sentence repeats past [`REPETITION_MIN_REPEATS`], or the reply is mostly a loop.
    RepetitionLoop,
    /// Control/chat-template sentinels leaked into user-visible text.
    StraySpecialTokens,
    /// The stream ended with no stop reason and the text stops mid-sentence.
    CutOff,
    /// A tool call whose arguments did not parse.
    InvalidToolCall,
    /// No content blocks at all — no text and no tool call.
    Empty,
}

impl DegenerateClass {
    /// Every class, in the ruling's order.
    ///
    /// A caller that must **enumerate** them takes them from here rather than restating the six, so
    /// a seventh class added above cannot leave that list silently short. #640 §5 builds the
    /// recovery domain's closed situation list from exactly this.
    pub const ALL: [Self; 6] = [
        Self::WrongLanguage,
        Self::RepetitionLoop,
        Self::StraySpecialTokens,
        Self::CutOff,
        Self::InvalidToolCall,
        Self::Empty,
    ];

    /// The stable tag written to the debug log and carried by the outcome. Deliberately a wire-ish
    /// spelling, because this is diagnostic detail for an operator reading a log — never UI text
    /// (the #145 rule: user-facing prose comes from [`Self::plain_english`]).
    #[must_use]
    pub fn log_tag(self) -> &'static str {
        match self {
            Self::WrongLanguage => "wrong-language",
            Self::RepetitionLoop => "repetition-loop",
            Self::StraySpecialTokens => "stray-special-tokens",
            Self::CutOff => "cut-off",
            Self::InvalidToolCall => "invalid-tool-call",
            Self::Empty => "empty",
        }
    }

    /// The phrase a **lesson cue** uses when it names this situation (#640 §5.4).
    ///
    /// The class is the code-known recovery situation, and the situation-match rule (§5.1) works by
    /// parsing a cue back to one of this closed list. It lives here, beside [`Self::log_tag`], so the
    /// vocabulary and the detector cannot drift: a seventh class added above brings its own phrase
    /// through this match, which the compiler forces rather than a test.
    #[must_use]
    pub fn situation_phrase(self) -> &'static str {
        match self {
            Self::WrongLanguage => "wrong language",
            Self::RepetitionLoop => "repetition loop",
            Self::StraySpecialTokens => "special tokens",
            Self::CutOff => "cut off",
            Self::InvalidToolCall => "invalid tool call",
            Self::Empty => "empty reply",
        }
    }

    /// The one-line, plain-English cause the user sees when the retry is degenerate too. It names
    /// what was wrong without naming a wire spelling, and without quoting the reply (the reply is
    /// logged, never rendered).
    #[must_use]
    pub fn plain_english(self) -> &'static str {
        match self {
            Self::WrongLanguage => "the model answered in a language the session does not use",
            Self::RepetitionLoop => "the model repeated itself without answering",
            Self::StraySpecialTokens => {
                "the reply contained raw chat-template control tokens instead of an answer"
            }
            Self::CutOff => "the reply stopped mid-sentence and never finished",
            Self::InvalidToolCall => "the model issued a tool call whose arguments were malformed",
            Self::Empty => "the model returned an empty reply",
        }
    }
}

/// How many times the SAME sentence must recur before the reply is called a repetition loop.
///
/// `3` — twice is an ordinary rhetorical repetition ("no, no" / a repeated bullet), three identical
/// sentences is a decoding loop. Combined with [`REPETITION_MIN_TOTAL_CHARS`] so a short answer
/// that says the same word three times is never caught.
pub const REPETITION_MIN_REPEATS: usize = 3;

/// The reply must carry at least this many characters before repetition is judged at all. A terse
/// answer has little text to loop over, and discarding one would be a bad trade.
pub const REPETITION_MIN_TOTAL_CHARS: usize = 200;

/// A reply must carry at least this many characters before a missing stop reason is read as a
/// cut-off. A short reply with no trailing punctuation is far more likely to be a terse answer
/// ("Done", "42") than a truncated stream.
pub const CUTOFF_MIN_CHARS: usize = 40;

/// The share (in percent) of alphabetic characters that must belong to a non-Latin script before
/// an English session calls the reply "wrong language". Half the text is a strong signal; a reply
/// that merely quotes a foreign phrase stays under it.
pub const NON_LATIN_SHARE_PERCENT: usize = 50;

/// Minimum alphabetic characters before the language test runs at all, so a legitimate one-word
/// foreign name (a file path, a proper noun) is never enough on its own.
pub const LANGUAGE_MIN_ALPHA_CHARS: usize = 20;

/// The chat-template / control sentinels counted as class 3. Kept to the `<|…|>` family plus
/// `[INST]`/`<<SYS>>`, which no ordinary prose about code carries. A raw end-of-turn marker in the
/// visible text means the template leaked, which is a formatting failure and not an answer.
const SPECIAL_TOKENS: &[&str] = &[
    "<|im_start|>",
    "<|im_end|>",
    "<|endoftext|>",
    "<|eot_id|>",
    "<|start_header_id|>",
    "<|end_header_id|>",
    "<|assistant|>",
    "<|user|>",
    "<|system|>",
    "<|end|>",
    "[INST]",
    "[/INST]",
    "<<SYS>>",
];

/// Sentence terminators. A reply that ends with one of these is a finished thought even when the
/// stream supplied no stop reason, so it is never a cut-off.
const TERMINATORS: &[char] = &[
    '.', '!', '?', ':', ';', ')', ']', '}', '"', '\'', '`', '>', '*', '_', '|', '-', '…',
];

/// What actually ENDS a sentence, for the repetition test. Deliberately narrower than
/// [`TERMINATORS`]: that list answers "could this text be finished?" and so includes every
/// non-alphanumeric tail character, but a *sentence* is not ended by `_`, `-` or `|` — those occur
/// INSIDE identifiers, hyphenated words and table pipes.
///
/// Splitting on them was a measured false positive (#543 regression, caught by the `tui_pty` gate
/// that renders a 60-line numbered list): `SCROLL_00`…`SCROLL_59` fragmented at each `_` into 120
/// one-word "sentences", the fragment `scroll` repeated 60 times, and the whole reply was discarded
/// as a `RepetitionLoop`. A numbered or bulleted list is exactly the shape legitimate answers take,
/// so counting intra-token punctuation as a sentence break turned the detector against the output
/// it is supposed to protect.
const SENTENCE_BREAKS: &[char] = &['.', '!', '?', ':', ';', ')', ']', '}', '…'];

/// A repeated fragment must be at least this long to count as a looped SENTENCE. A decoding loop
/// repeats a whole thought; a bare word recurring (`scroll`, `the`, `ok`) is a list being scanned,
/// not a model stuck. Kept well under the shortest sentence [`REPETITION_MIN_TOTAL_CHARS`] would
/// admit, so the real loop case is unaffected.
const REPETITION_MIN_SENTENCE_CHARS: usize = 16;

/// A bounded preview of the reply's visible text, for the discard log (spec §3.6: the class at
/// minimum, the text bounded is preferable). Truncation is by `char` count, never by byte, so a
/// multi-byte reply cannot be sliced mid-character.
#[must_use]
pub fn preview(blocks: &[ContentBlock], limit: usize) -> String {
    let text = visible_text(blocks);
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(limit).collect();
    if trimmed.chars().count() > limit {
        out.push('…');
    }
    out
}

/// Join the turn's visible text. Tool-call and tool-result blocks are not prose and are skipped.
fn visible_text(blocks: &[ContentBlock]) -> String {
    let mut out = String::new();
    for block in blocks {
        if let ContentBlock::Text { text } = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

/// Whether any block is a tool call.
fn has_tool_use(blocks: &[ContentBlock]) -> bool {
    blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
}

/// Whether the blocks carry readable answer text. A whitespace-only text block is NOT an answer,
/// but it is also not this module's `Empty` class (that case belongs to #384).
fn has_readable_text(blocks: &[ContentBlock]) -> bool {
    blocks.iter().any(|block| match block {
        ContentBlock::Text { text } => !text.trim().is_empty(),
        _ => false,
    })
}

/// Whether a short text is in a non-Latin writing system. Counts alphabetic characters only, so
/// digits, punctuation, paths and code do not dilute the share.
fn non_latin_share(text: &str) -> usize {
    let mut alpha = 0usize;
    let mut non_latin = 0usize;
    for ch in text.chars() {
        if !ch.is_alphabetic() {
            continue;
        }
        alpha += 1;
        // ASCII letters and the Latin-1/Latin-Extended planes are the Latin script. Everything
        // else that is alphabetic (Greek, Cyrillic, Hebrew, Arabic, CJK, Hangul, Devanagari, …)
        // counts against the share.
        let cp = ch as u32;
        let latin = ch.is_ascii_alphabetic()
            || (0x00C0..=0x024F).contains(&cp)
            || (0x1E00..=0x1EFF).contains(&cp);
        if !latin {
            non_latin += 1;
        }
    }
    (non_latin * 100).checked_div(alpha).unwrap_or(0)
}

/// Whether the text carries a chat-template sentinel.
fn has_special_token(text: &str) -> bool {
    SPECIAL_TOKENS.iter().any(|token| text.contains(token))
}

/// Split into sentences for the repetition test. Splits on [`SENTENCE_BREAKS`] and newlines, then
/// normalises (trim + collapse inner whitespace + lowercase) so a loop that varies only in spacing
/// or capitalisation is still recognised.
///
/// A break only counts where a sentence can actually END: at end of text, or immediately before
/// whitespace. Punctuation *inside* a token (`x.rs`, `a:b`, `1.5`) is part of the token, not a
/// boundary. Splitting there fragmented a legitimate #318 findings report — 80 lines of
/// `crates/jack-core/src/x.rs:N finding …` became 80 copies of the fragment `crates/jack-core/src`,
/// cleared [`REPETITION_MIN_REPEATS`], and the child's whole report was discarded as a
/// `RepetitionLoop`. This is the same false-positive class as the `SCROLL_00` numbered list above,
/// from the punctuation that survived that fix.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, ch) in chars.iter().copied().enumerate() {
        let ends_here = chars.get(i + 1).is_none_or(|next| next.is_whitespace());
        if ch == '\n' || (SENTENCE_BREAKS.contains(&ch) && ends_here) {
            let normalised = normalise(&current);
            if !normalised.is_empty() {
                out.push(normalised);
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let normalised = normalise(&current);
    if !normalised.is_empty() {
        out.push(normalised);
    }
    out
}

fn normalise(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// How many DISTINCT sentences a decoding loop may cycle through.
///
/// `3` — a stuck model emits one sentence again and again, or alternates two or three of them. A
/// report that repeats a caveat between its findings is NOT periodic — a new sentence sits between
/// every pair of occurrences — so it never looks like a loop.
///
/// #751: the loop test used to count occurrences GLOBALLY — a single sentence of 16+ chars recurring
/// three times ANYWHERE in a reply of 200+ chars was discarded as a `RepetitionLoop`. A 5,294-token
/// `agent:verification` report that stated the same caveat under three findings was therefore
/// discarded whole (its retry too), and the lead was handed a 58-char progress line instead of the
/// verdict it had spent 600 s producing. A report that repeats a caveat between distinct findings is
/// not a loop; a model cycling through the same one to three sentences is.
pub const REPETITION_MAX_CYCLE: usize = 3;

/// Whether the reply carries a decoding loop: a PERIODIC RUN of sentences — of period at most
/// [`REPETITION_MAX_CYCLE`], carrying one sentence of at least [`REPETITION_MIN_SENTENCE_CHARS`]
/// — that is at least [`REPETITION_MIN_REPEATS`] cycles long.
///
/// Periodicity is what separates a decoding loop from a report (#751): a caveat repeated under
/// distinct findings breaks the period on the very next sentence, so it can never count, while a
/// model emitting the same sentence again and again (or alternating it with one or two others)
/// matches the period at every position. The scan starts at every sentence, so a loop that begins
/// after a long preamble is still caught.
fn is_repetition_loop(text: &str) -> bool {
    let sentences = sentences(text);
    for start in 0..sentences.len() {
        for period in 1..=REPETITION_MAX_CYCLE {
            if start + period * REPETITION_MIN_REPEATS > sentences.len() {
                break;
            }
            let cycle = &sentences[start..start + period];
            if !cycle
                .iter()
                .any(|sentence| sentence.chars().count() >= REPETITION_MIN_SENTENCE_CHARS)
            {
                continue;
            }
            let span = sentences[start..]
                .iter()
                .enumerate()
                .take_while(|(i, sentence)| *sentence == &cycle[i % period])
                .count();
            if span >= period * REPETITION_MIN_REPEATS {
                return true;
            }
        }
    }
    false
}

/// Classify a finished turn.
///
/// Returns `Some(class)` when the reply is unusable as an answer, `None` when it is a normal reply
/// (including any normal tool-call turn). `declared_language` is the session's own language name;
/// `None` and `Some("english")`/`Some("en")` both mean the Jack default, English.
///
/// The order matters: the most specific structural faults are tried first, so a reply that is both
/// an empty turn and a cut-off is reported as empty (the more actionable cause).
#[must_use]
pub fn classify(
    blocks: &[ContentBlock],
    stop_reason: Option<&StopReason>,
    declared_language: Option<&str>,
    unparsed_tool_arguments: bool,
) -> Option<DegenerateClass> {
    let text = visible_text(blocks);

    // (3) Stray special tokens: a structural leak, checked before anything reads the text.
    if has_special_token(&text) {
        return Some(DegenerateClass::StraySpecialTokens);
    }

    // (5) Invalid tool call: the assembler's own parse flag. A null `input` is NOT the signal — the
    // assembler stores `Null` for an unparseable call and for a legitimately argument-free one
    // alike, so reading `input.is_null()` here would discard every no-argument tool call. Argument
    // *schema* validation and unknown tool names are left to the dispatch path, which already
    // refuses and nudges them (#392) — detecting them here too would double-handle one fault.
    if unparsed_tool_arguments {
        return Some(DegenerateClass::InvalidToolCall);
    }

    // (6) Empty: no content blocks at all. A whitespace-only text block is #384's case, and a
    // zero-block turn stopped on `max_tokens` is #313's, both handled earlier in the loop.
    if blocks.is_empty() {
        return Some(DegenerateClass::Empty);
    }

    let has_text = has_readable_text(blocks);
    let has_call = has_tool_use(blocks);

    // A tool-call turn is a normal loop step, never a degenerate final answer.
    if has_call {
        return None;
    }

    if !has_text {
        // Blocks present but none readable and no call: the whitespace-only shape. #384 owns it.
        return None;
    }

    let trimmed = text.trim();

    // (4) Cut-off: no stop reason at all, long enough to be a real answer, and it does not end on a
    // terminator. A reply that ended mid-sentence without the wire saying why was truncated.
    if stop_reason.is_none()
        && trimmed.chars().count() >= CUTOFF_MIN_CHARS
        && !trimmed.ends_with(TERMINATORS)
    {
        return Some(DegenerateClass::CutOff);
    }

    // (1) Wrong language: only for a session whose declared language is English (the Jack default).
    // A deployment that declares another language is not judged against Latin at all, because this
    // module has no per-language model to compare against.
    let english_session = declared_language.is_none_or(|language| {
        let lowered = language.trim().to_lowercase();
        lowered.is_empty() || lowered == "english" || lowered == "en"
    });
    if english_session {
        let alpha = trimmed.chars().filter(|c| c.is_alphabetic()).count();
        if alpha >= LANGUAGE_MIN_ALPHA_CHARS && non_latin_share(trimmed) >= NON_LATIN_SHARE_PERCENT
        {
            return Some(DegenerateClass::WrongLanguage);
        }
    }

    // (2) Repetition loop: a short periodic run of sentences repeating back-to-back three times
    // inside a reply long enough to have looped. Periodicity is what separates a decoding loop from
    // a long report that states the same caveat under several findings (#751).
    if trimmed.chars().count() >= REPETITION_MIN_TOTAL_CHARS && is_repetition_loop(trimmed) {
        return Some(DegenerateClass::RepetitionLoop);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text { text: s.into() }]
    }

    fn call(name: &str, input: serde_json::Value) -> Vec<ContentBlock> {
        vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: name.into(),
            input,
        }]
    }

    /// An ordinary answer is never degenerate — the control that keeps the rung from eating good
    /// replies. This is the test that must fail if any threshold is loosened carelessly.
    #[test]
    fn an_ordinary_answer_is_not_degenerate() {
        let blocks = text(
            "The teardown bound is the sum of three product constants. I raised it to 20 s and the \
             report now names the child's exit state.",
        );
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), None, false),
            None,
            "a normal English answer must pass"
        );
    }

    /// A normal tool-call turn is a loop step, not a final answer.
    #[test]
    fn a_tool_call_turn_is_not_degenerate() {
        let blocks = call("Read", serde_json::json!({"path": "src/main.rs"}));
        assert_eq!(
            classify(&blocks, Some(&StopReason::ToolUse), None, false),
            None
        );
    }

    /// **The control that stops this rung eating every no-argument tool call.** The assembler stores
    /// `Value::Null` for an argument-free call as well as for an unparseable one, so the detector
    /// reads the assembler's parse flag, not the input. Here the input is `Null` and the flag is
    /// `false`: that is a legitimate call, and it must pass.
    #[test]
    fn a_no_argument_tool_call_is_not_invalid() {
        let blocks = call("Board", serde_json::Value::Null);
        assert_eq!(
            classify(&blocks, Some(&StopReason::ToolUse), None, false),
            None,
            "a zero-argument tool call stores Null input but is not malformed"
        );
    }

    // ---- one asserted case per class (D7) ------------------------------------------------------

    /// Class 1 — wrong language: an English session receiving predominantly CJK text.
    #[test]
    fn class_wrong_language_is_detected() {
        let blocks = text("このファイルには答えが書かれていません。もう一度確認してください。");
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::WrongLanguage)
        );
        // The control: the same session accepting an English answer.
        assert_eq!(
            classify(
                &text("That file contains no answer. Please check it again."),
                Some(&StopReason::EndTurn),
                None,
                false
            ),
            None
        );
    }

    /// A session that DECLARES a non-English language is not judged against Latin, because this
    /// module has no per-language model to compare against.
    #[test]
    fn a_non_english_session_is_not_judged_for_language() {
        let blocks = text("このファイルには答えが書かれていません。もう一度確認してください。");
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), Some("japanese"), false),
            None
        );
    }

    /// Class 2 — repetition loop: one sentence three times inside a long reply.
    #[test]
    fn class_repetition_loop_is_detected() {
        let sentence = "I will now read the configuration file to check the setting.";
        let padded = format!(
            "{sentence} {sentence} {sentence} {sentence} and then I will report back to you with \
             the value that I find in the configuration file after reading it carefully."
        );
        assert!(
            padded.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {} chars",
            padded.chars().count()
        );
        assert_eq!(
            classify(&text(&padded), Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::RepetitionLoop)
        );
    }

    /// The control: a SHORT answer that repeats a word is not a loop — the length floor is the
    /// guard, and this proves it holds.
    #[test]
    fn a_short_repeated_answer_is_not_a_loop() {
        assert_eq!(
            classify(
                &text("No. No. No."),
                Some(&StopReason::EndTurn),
                None,
                false
            ),
            None
        );
    }

    /// The regression that a CI gate found before any user did: a NUMBERED LIST is not a loop.
    ///
    /// `SCROLL_00`..`SCROLL_59` fragment at each `_` into 120 one-word "sentences", of which
    /// `scroll` recurs 60 times — over `REPETITION_MIN_REPEATS` and well over the length floor. The
    /// reply was therefore discarded as a `RepetitionLoop`, the retry consumed the next scripted
    /// reply, and `gate62_output_during_a_selection_does_not_move_the_view` failed with the token it
    /// expects to be absent on screen. A list of distinct items sharing a prefix is the ordinary
    /// shape of a legitimate answer, so this must classify as a normal reply.
    #[test]
    fn a_numbered_list_is_not_a_repetition_loop() {
        let list: String = (0..60).map(|n| format!("SCROLL_{n:02}\n")).collect();
        assert!(
            list.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {} chars",
            list.chars().count()
        );
        assert_eq!(
            classify(&text(&list), Some(&StopReason::EndTurn), None, false),
            None,
            "a numbered list of distinct items must not be discarded as a decoding loop"
        );
    }

    /// The same regression class, from the punctuation the numbered-list fix left behind: a findings
    /// report whose lines all share a `path/file.rs:N` prefix is NOT a loop.
    ///
    /// This is the #318 report shape (`crates/jack-core/src/agents.rs:4640`). Splitting on the `.` in
    /// `x.rs` and the `:` before the number made every one of 80 lines yield the identical fragment
    /// `crates/jack-core/src`, so the repetition count reached 80 — far over
    /// [`REPETITION_MIN_REPEATS`], and the reply cleared [`REPETITION_MIN_TOTAL_CHARS`] easily. The
    /// child's entire findings report was discarded as a `RepetitionLoop`, the retry had nothing
    /// left to say, and `a_research_size_report_reaches_the_lead_whole` failed with the empty-report
    /// sentinel. A path-qualified list is the ordinary shape of an Explore answer.
    #[test]
    fn a_path_qualified_findings_report_is_not_a_repetition_loop() {
        let findings = (1..=80)
            .map(|i| format!("crates/jack-core/src/x.rs:{i} finding number {i} with a reason"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            findings.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {} chars",
            findings.chars().count()
        );
        assert_eq!(
            classify(&text(&findings), Some(&StopReason::EndTurn), None, false),
            None,
            "a path-qualified findings report must not be discarded as a decoding loop"
        );
    }

    /// Class 3 — stray special tokens: a chat-template sentinel in the visible text.
    #[test]
    fn class_stray_special_tokens_are_detected() {
        let blocks = text("The answer is 42.<|im_end|>");
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::StraySpecialTokens)
        );
    }

    /// Prose that merely *mentions* markup is not a leak — the control that keeps an answer about
    /// tool-call syntax from being discarded.
    #[test]
    fn prose_about_markup_is_not_a_leak() {
        let blocks =
            text("The markers `</invoke>` and `</calls>` are not chat-template sentinels.");
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), None, false),
            None
        );
    }

    /// Class 4 — cut-off: no stop reason, long text, and it stops mid-sentence.
    #[test]
    fn class_cut_off_is_detected() {
        let blocks = text(
            "The configuration lives in the settings file and the value you want is under the \
             section called",
        );
        assert_eq!(
            classify(&blocks, None, None, false),
            Some(DegenerateClass::CutOff)
        );
    }

    /// The control: the same truncated text WITH a stop reason is a finished (if terse) answer,
    /// because the wire said the turn ended.
    #[test]
    fn a_finished_reply_is_not_a_cut_off() {
        let blocks = text(
            "The configuration lives in the settings file and the value you want is under the \
             section called",
        );
        assert_eq!(
            classify(&blocks, Some(&StopReason::EndTurn), None, false),
            None
        );
    }

    /// Class 5 — invalid tool call: the assembler reported that a call's arguments did not parse.
    #[test]
    fn class_invalid_tool_call_is_detected() {
        let blocks = call("Read", serde_json::Value::Null);
        assert_eq!(
            classify(&blocks, Some(&StopReason::ToolUse), None, true),
            Some(DegenerateClass::InvalidToolCall)
        );
    }

    /// Class 6 — empty: no content blocks at all.
    #[test]
    fn class_empty_reply_is_detected() {
        assert_eq!(
            classify(&[], Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::Empty)
        );
    }

    /// #384's whitespace-only case is left alone: it has its own one-shot nudge and its own verdict,
    /// so this rung must not steal it.
    #[test]
    fn a_whitespace_only_reply_is_left_to_the_blank_reply_path() {
        assert_eq!(
            classify(&text("\n"), Some(&StopReason::EndTurn), None, false),
            None
        );
    }

    /// #751: a long verification REPORT that states the same caveat under three different findings is
    /// NOT a repetition loop.
    ///
    /// The live shape: a 5,294-token `agent:verification` report contained the same sentence at
    /// three separate findings. The detector counted occurrences GLOBALLY, called it a
    /// `RepetitionLoop`, discarded the whole reply (and its retry), and the lead was handed a
    /// 58-character progress line instead of the verdict it had spent 600 s producing. The caveat
    /// recurs, but between any two occurrences sits a NEW sentence — a decoding loop repeats the
    /// same one to three sentences back to back, and only periodicity tells the two apart.
    #[test]
    fn a_long_report_that_repeats_a_caveat_under_distinct_findings_is_not_a_loop() {
        let caveat =
            "This finding is unverified because the test binary could not be run here today.";
        let report = (1..=6)
            .map(|n| {
                format!(
                    "## Finding {n}: the boundary check accepts an out-of-range index\n\n\
                     The `match` arm at line {n}00 never rejects `n = {n}`, so the slice panics \
                     when the sequence is empty.\n\n{caveat}\n"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            report.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {} chars",
            report.chars().count()
        );
        assert_eq!(
            classify(&text(&report), Some(&StopReason::EndTurn), None, false),
            None,
            "a report that repeats a caveat between distinct findings must not be discarded"
        );
    }

    /// The control for the #751 fix: a REAL decoding loop — one sentence emitted again and again —
    /// is still discarded, and so is a two-sentence alternation. Periodicity must not make the
    /// detector blind to an actual loop.
    #[test]
    fn a_periodic_loop_is_still_detected() {
        let sentence = "I will now read the configuration file to check the setting.";
        let noise = "The run is otherwise proceeding through the remaining verification steps.";
        let looped = format!(
            "{sentence} {sentence} {sentence} {noise} and then I will report back with the value."
        );
        assert!(
            looped.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {}",
            looped.chars().count()
        );
        assert_eq!(
            classify(&text(&looped), Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::RepetitionLoop),
            "the same sentence repeated back to back is still a loop"
        );
        let alternating = format!(
            "{sentence} {noise} {sentence} {noise} {sentence} {noise} the end of the reply here."
        );
        assert!(
            alternating.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "{}",
            alternating.chars().count()
        );
        assert_eq!(
            classify(&text(&alternating), Some(&StopReason::EndTurn), None, false),
            Some(DegenerateClass::RepetitionLoop),
            "a two-sentence cycle is still a loop"
        );
    }

    /// #751: a STRUCTURED verification REPORT is not a repetition loop — the RED this test pins
    /// is the old global-count detector, not the periodicity one.
    ///
    /// The live #751 reply was a verification child's findings document: a heading per finding,
    /// then the SAME per-entry template — the command it ran, the output it observed, and one
    /// standing caveat. Every per-entry field recurs in the document, so the old detector (which
    /// counted a 16+ char sentence's occurrences GLOBALLY, anywhere in the reply) hit
    /// [`REPETITION_MIN_REPEATS`] on the first repeated field and discarded the whole report as a
    /// `RepetitionLoop`. Against that detector this test FAILS (RED), which is what it exists to
    /// show.
    ///
    /// With the periodicity detector it PASSES: the per-finding heading is a sentence of its own
    /// in the stream [`sentences`] builds, so the longest repeating cycle spans a whole entry plus
    /// its distinct heading — well above [`REPETITION_MAX_CYCLE`] — and the detector never fires.
    /// Identical fields are the report's SHAPE (every finding ran the same command), not a
    /// decoding loop.
    #[test]
    fn a_structured_verification_report_is_not_a_repetition_loop() {
        let report = (1..=8)
            .map(|n| {
                format!(
                    "## Finding {n}\n\
                     Command run: cargo test -p jack-core --lib\n\
                     Output observed: test result ok, zero failed\n\
                     UNVERIFIED: the integration suite cannot run in this environment today.\n"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            report.chars().count() >= REPETITION_MIN_TOTAL_CHARS,
            "the fixture must clear the length floor: {} chars",
            report.chars().count()
        );
        assert_eq!(
            classify(&text(&report), Some(&StopReason::EndTurn), None, false),
            None,
            "a structured verification report whose per-entry fields repeat must not be \
             discarded as a decoding loop"
        );
    }
}
