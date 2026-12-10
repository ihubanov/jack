//! Detect and remove provider-emitted **tool-call markup** from assistant text (#398).
//!
//! Some models behind an OpenAI-compatible gateway (observed: DeepSeek) sometimes spell a
//! tool call in the *text* channel instead of the wire's structured `tool_calls` channel:
//!
//! ```text
//! <function_calls>
//! <invoke name="bash"><parameter name="cmd">ls</parameter></invoke>
//! </function_calls>
//! ```
//!
//! Text is opaque at the decoder, so such a span is otherwise stored verbatim in the
//! transcript — and, on resume, re-read as if it were received input. This module scans an
//! **assembled** text block (the whole block, so a span split across streamed deltas is seen
//! intact) and either
//!
//! * **parses** a well-formed `<invoke>`/`<parameter>` pair into a tool call, or
//! * **strips** recognised markup from the visible text,
//!
//! and reports `malformed` when markup was present but could not be parsed (unbalanced or
//! stray tags). The caller drops such a turn, says so, and retries — a fragment is never
//! stored as text.
//!
//! Only the specific tag vocabulary below is recognised; ordinary prose that merely contains
//! `<`, `>`, or an unknown tag is left untouched.

use serde_json::{Map, Value};

/// The tag vocabulary a model uses to spell a tool call in text. The optional namespace
/// prefix `antml:` is accepted on any of them.
const KNOWN: [&str; 3] = ["function_calls", "invoke", "parameter"];

/// One tool call recovered from text markup.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MarkupCall {
    /// The tool name from the `<invoke name="…">` attribute.
    pub name: String,
    /// The call input, built from the `<parameter name="…">value</parameter>` children.
    pub input: Value,
}

/// The result of scanning one assembled text block.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Scan {
    /// The text with every recognised markup span removed.
    pub cleaned: String,
    /// Well-formed calls recovered from the text.
    pub calls: Vec<MarkupCall>,
    /// `true` when markup was present but could not be parsed, so the caller should drop the
    /// turn and retry rather than store a partial fragment.
    pub malformed: bool,
}

/// A parsed markup tag: its name, whether it is a close tag, the raw attribute text, and the
/// byte index just past its `>`.
struct Tag {
    close: bool,
    name: String,
    attrs: String,
    end: usize,
}

/// Consume a DeepSeek `DSML` namespace prefix at `i` — `|DSML|` in EITHER bar spelling — and
/// return the index just past the following whitespace (#417).
///
/// The bars are the model's own namespace delimiter: U+FF5C `\u{FF5C}` on the wire, and plain
/// ASCII `|` when something in the chain transliterates it. Spaces are accepted on BOTH sides of
/// the namespace because the observed form carries one (`|DSML| parameter`) while the tag name is
/// attached on the other (`<|DSML|parameter`), and a transliterating proxy is free to normalise
/// either. Case is folded: the model writes `DSML`, a proxy may not.
///
/// Narrow by construction — it only fires when a bar, a `dsml` and another bar are all present —
/// so an ordinary `<invoke>` never pays for it.
fn skip_dsml_namespace(text: &str, start: usize) -> Option<usize> {
    fn bar(text: &str, at: usize) -> Option<usize> {
        let ch = text[at..].chars().next()?;
        matches!(ch, '|' | '\u{FF5C}').then_some(at + ch.len_utf8())
    }
    fn spaces(text: &str, mut at: usize) -> usize {
        while matches!(text[at..].chars().next(), Some(' ' | '\t')) {
            at += 1;
        }
        at
    }
    let mut i = bar(text, start)?;
    i = spaces(text, i);
    if !text[i..].get(..4)?.eq_ignore_ascii_case("dsml") {
        return None;
    }
    i = spaces(text, i + 4);
    i = bar(text, i)?;
    // The space BEFORE the tag name belongs to this spelling, so it is skipped here.
    Some(spaces(text, i))
}

/// Parse a recognised markup tag starting at `start` (which must be a `<`). Returns `None` if
/// this is not a tag (or not one of [`KNOWN`]) — the caller then treats the `<` as text.
fn parse_tag(text: &str, start: usize) -> Option<Tag> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    let close = bytes.get(i) == Some(&b'/');
    if close {
        i += 1;
    }
    // Optional namespace prefix; both `<invoke …>` and `<antml:invoke …>` are accepted.
    if text[i..].starts_with("antml:") {
        i += "antml:".len();
    }
    // #417: and the DSML namespace in any spelling, so a complete call written that way becomes a
    // real call with executable arguments instead of unparseable prose.
    if let Some(after) = skip_dsml_namespace(text, i) {
        i = after;
    }
    let name_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    let name = &text[name_start..i];
    if !KNOWN.contains(&name) {
        return None;
    }
    // A recognised tag name without a closing `>` is a truncated fragment; treat it as absent
    // so the caller can flag it malformed rather than swallow the rest of the block.
    let gt = text[i..].find('>')?;
    let end = i + gt + 1;
    Some(Tag {
        close,
        name: name.to_string(),
        attrs: text[i..i + gt].to_string(),
        end,
    })
}

/// Read a `key="value"` (or `key='value'`) attribute from a tag's attribute text.
fn attribute(attrs: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let pos = attrs.find(&needle)?;
    let after = attrs[pos + needle.len()..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

/// Consume text from `from` up to the matching `</name>` tag, returning the inner text and
/// the index just past the close tag.
fn read_until_close(text: &str, from: usize, name: &str) -> Option<(String, usize)> {
    let mut i = from;
    while i < text.len() {
        if text.as_bytes()[i] == b'<' {
            if let Some(tag) = parse_tag(text, i) {
                if tag.close && tag.name == name {
                    return Some((text[from..i].to_string(), tag.end));
                }
                // Any other tag inside the span is skipped whole (no nesting is expected).
                i = tag.end;
                continue;
            }
        }
        let ch = text[i..].chars().next()?;
        i += ch.len_utf8();
    }
    None
}

/// Build a call's JSON object from the `<parameter name="…">value</parameter>` children of an
/// `<invoke>` body. Whitespace between parameters is allowed; any other content is malformed.
fn parse_parameters(body: &str) -> Option<Map<String, Value>> {
    let mut map = Map::new();
    let mut i = 0;
    while i < body.len() {
        if body.as_bytes()[i] == b'<' {
            if let Some(tag) = parse_tag(body, i) {
                if !tag.close && tag.name == "parameter" {
                    let name = attribute(&tag.attrs, "name")?;
                    let (value, end) = read_until_close(body, tag.end, "parameter")?;
                    map.insert(name, Value::String(value));
                    i = end;
                    continue;
                }
                if tag.close && tag.name == "parameter" {
                    // A stray close tag: not a valid call body.
                    return None;
                }
                // Any other recognised tag inside the body is not a parameter list.
                return None;
            }
        }
        let ch = body[i..].chars().next()?;
        if !ch.is_whitespace() {
            return None;
        }
        i += ch.len_utf8();
    }
    Some(map)
}

/// Parse a well-formed `<invoke name="…">…</invoke>` starting at `start`, returning the call
/// and the index just past the closing tag.
fn parse_invoke(text: &str, start: usize) -> Option<(MarkupCall, usize)> {
    let open = parse_tag(text, start)?;
    if open.close || open.name != "invoke" {
        return None;
    }
    let name = attribute(&open.attrs, "name")?;
    let (body, end) = read_until_close(text, open.end, "invoke")?;
    let input = parse_parameters(&body)?;
    Some((
        MarkupCall {
            name,
            input: Value::Object(input),
        },
        end,
    ))
}

/// Scan one assembled text block, separating recovered tool calls from the visible text.
pub(crate) fn scan(text: &str) -> Scan {
    let mut out = Scan::default();
    let mut i = 0;
    while i < text.len() {
        if text.as_bytes()[i] == b'<' {
            if let Some(tag) = parse_tag(text, i) {
                match (tag.close, tag.name.as_str()) {
                    // The wrapper around `invoke` elements carries no information of its own.
                    (_, "function_calls") => {
                        i = tag.end;
                    }
                    (false, "invoke") => match parse_invoke(text, i) {
                        Some((call, end)) => {
                            out.calls.push(call);
                            i = end;
                        }
                        // An unterminated invoke swallows the rest of the block: whatever
                        // followed its open tag is the call's body, never visible prose.
                        None => {
                            out.malformed = true;
                            break;
                        }
                    },
                    // A close tag outside an `invoke` is a stray fragment; skip it alone.
                    (true, _) => {
                        out.malformed = true;
                        i = tag.end;
                    }
                    // A `parameter` outside an `invoke` is the observed leak: a truncated
                    // call whose open tag never closed. Its value is call payload, not text.
                    (false, "parameter") => {
                        out.malformed = true;
                        match read_until_close(text, tag.end, "parameter") {
                            Some((_, end)) => i = end,
                            // No close beneath it: the rest of the block is its value.
                            None => break,
                        }
                    }
                    _ => {
                        out.cleaned.push('<');
                        i += 1;
                    }
                }
                continue;
            }
        }
        let ch = match text[i..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        out.cleaned.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// #417: a looser marker vocabulary than [`KNOWN`] — what a model emits when it **narrates** a
/// tool call instead of issuing one. Observed on the wire (session 11202186, build g86a69197) as
/// the *entire* reply `\n</ invoke>\n</calls>`: a space inside the close tag, and the shorter
/// `calls` wrapper. Neither is recognised by [`scan`], so the reply used to be stored as the final
/// answer.
const NARRATED: [&str; 6] = [
    "function_calls",
    "function_call",
    "calls",
    "invoke",
    "invocation",
    "parameter",
];

/// A marker-shaped token found by [`parse_narrated_marker`]: the index just past its `>`, and
/// whether it was a close tag (needed so the caller can track how deep inside a marker the prose
/// sits).
struct NarratedMarker {
    end: usize,
    close: bool,
}

/// Consume one **marker-shaped** token at `start` (which must be a `<`).
///
/// Looser than [`parse_tag`] on purpose: the close slash may be followed by spaces (`</ invoke>`)
/// and the vocabulary includes the narrated forms ([`NARRATED`]). A well-formed open tag carries
/// attributes, so everything up to the first `>` is skipped. `None` for anything that is not one
/// of these tokens — so ordinary prose is never consumed.
fn parse_narrated_marker(text: &str, start: usize) -> Option<NarratedMarker> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    let close = bytes.get(i) == Some(&b'/');
    if close {
        i += 1;
    }
    // The observed shape had a space between the slash and the name: `</ invoke>`.
    while bytes.get(i) == Some(&b' ') || bytes.get(i) == Some(&b'\t') {
        i += 1;
    }
    if text[i..].starts_with("antml:") {
        i += "antml:".len();
    }
    // #417 occurrence 1 (session 4d2a2f45, build g9b657897): DeepSeek spells its own markup with
    // the namespace between U+FF5C bars — `<\u{FF5C}DSML\u{FF5C} parameter …>`,
    // `</\u{FF5C}DSML\u{FF5C} invoke>`. The bars are not ASCII, so without this the name scan
    // consumes zero chars, the token is refused, and the whole reply reads as prose.
    // The space before the name is skipped inside the helper, scoped to that spelling on purpose:
    // a general skip would let `<antml: invoke>` parse where it never did before — widening a fix
    // whose whole value is narrowness. `< invoke>` already parsed at base, via the skip above.
    if let Some(after) = skip_dsml_namespace(text, i) {
        i = after;
    }
    let name_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    let name = &text[name_start..i];
    if !NARRATED.contains(&name) {
        return None;
    }
    let gt = text[i..].find('>')?;
    Some(NarratedMarker {
        end: i + gt + 1,
        close,
    })
}

/// #417: `true` when `text` is a tool-call marker **structure** and nothing else — marker tokens
/// outside, whitespace, and any prose that sits *inside* a marker body.
///
/// This is the shape of a reply that narrates a call that never arrived on the structured channel:
/// there is nothing to show and no call to run, so the reply is not a final answer. Two observed
/// fragments define it — the bare `\n</ invoke>\n</calls>` (session 11202186, build g86a69197) and
/// `<\u{FF5C}DSML\u{FF5C} parameter …>…</…>` wrapping prose between open and close (session
/// 4d2a2f45, build g9b657897), where the "whitespace only" body rule is false but the surrounding
/// text is still all markers.
///
/// Prose *outside* a marker fails this test — including prose that quotes one, e.g. `the tag is
/// </calls>` — so an ordinary answer that mentions markup is never withheld. Whitespace alone
/// also fails (that is the blank-reply case, #384).
///
/// The marker depth must also be balanced at the end: an opener with no matching close would
/// otherwise swallow every later character as "inside the body", so a truncated narration would
/// hide the model's real answer and, if reproduced, end the turn blank. Requiring a level end
/// shows that fragment as text instead — both recorded witnesses land at depth 0.
pub(crate) fn is_bare_marker_reply(text: &str) -> bool {
    let mut i = 0;
    let mut saw_marker = false;
    let mut depth = 0usize;
    while i < text.len() {
        if let Some(marker) = parse_narrated_marker(text, i) {
            saw_marker = true;
            if marker.close {
                depth = depth.saturating_sub(1);
            } else {
                depth += 1;
            }
            i = marker.end;
            continue;
        }
        let ch = text[i..].chars().next().expect("i is a char boundary");
        if !ch.is_whitespace() && depth == 0 {
            return false;
        }
        i += ch.len_utf8();
    }
    // A balanced end state (see the doc comment): an unclosed opener is shown, not swallowed.
    saw_marker && depth == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ordinary_prose_is_untouched() {
        let text = "Use `a < b` and an <em>unknown</em> tag; nothing here is a tool call.";
        let scan = scan(text);
        assert_eq!(scan.cleaned, text);
        assert!(scan.calls.is_empty());
        assert!(!scan.malformed);
    }

    #[test]
    fn a_well_formed_invoke_becomes_a_call_and_leaves_no_markup() {
        let text = "Let me check.\n<function_calls>\n\
                    <invoke name=\"bash\"><parameter name=\"cmd\">ls -l</parameter></invoke>\n\
                    </function_calls>";
        let scan = scan(text);
        assert_eq!(scan.calls.len(), 1);
        assert_eq!(scan.calls[0].name, "bash");
        assert_eq!(scan.calls[0].input, json!({ "cmd": "ls -l" }));
        assert!(!scan.malformed);
        assert!(!scan.cleaned.contains("invoke"));
        assert!(!scan.cleaned.contains("parameter"));
        assert!(scan.cleaned.starts_with("Let me check."));
    }

    #[test]
    fn multiple_parameters_become_a_json_object() {
        let text = "<invoke name=\"edit\">\
                    <parameter name=\"path\">a.rs</parameter>\
                    <parameter name=\"old\">x</parameter></invoke>";
        let scan = scan(text);
        assert_eq!(scan.calls.len(), 1);
        assert_eq!(scan.calls[0].input, json!({ "path": "a.rs", "old": "x" }));
    }

    #[test]
    fn the_antml_namespace_is_accepted() {
        let text = "<antml:invoke name=\"read\">\
                    <antml:parameter name=\"path\">a.rs</antml:parameter></antml:invoke>";
        let scan = scan(text);
        assert_eq!(scan.calls.len(), 1);
        assert_eq!(scan.calls[0].name, "read");
        assert_eq!(scan.calls[0].input, json!({ "path": "a.rs" }));
        assert!(!scan.malformed);
    }

    #[test]
    fn a_stray_parameter_close_is_stripped_and_malformed() {
        // The observed leak: the reply ends with a bare `</parameter>` / `</invoke>` tail.
        let text = "done, kledger </parameter>";
        let scan = scan(text);
        assert!(scan.malformed);
        assert!(scan.calls.is_empty());
        assert!(!scan.cleaned.contains("</parameter>"));
        assert!(scan.cleaned.starts_with("done"));
    }

    #[test]
    fn a_truncated_invoke_is_malformed_and_fully_removed() {
        // An open tag with no close: the fragment must not be stored as text.
        let text = "tail <invoke name=\"bash\"><parameter name=\"cmd\">ls";
        let scan = scan(text);
        assert!(scan.malformed);
        assert!(!scan.cleaned.contains("<invoke"));
        assert!(!scan.cleaned.contains("<parameter"));
        assert_eq!(scan.cleaned, "tail ");
    }

    #[test]
    fn an_unterminated_invoke_drops_the_rest_of_the_block() {
        // No closing tag at all: the body is call payload, so none of it may reach the text.
        let text = "tail <invoke name=\"bash\">rm -rf /";
        let scan = scan(text);
        assert!(scan.malformed);
        assert_eq!(scan.cleaned, "tail ");
    }

    #[test]
    fn an_invoke_without_a_name_is_malformed() {
        let text = "<invoke><parameter name=\"x\">1</parameter></invoke>";
        let scan = scan(text);
        assert!(scan.malformed);
        assert!(scan.calls.is_empty());
        assert!(!scan.cleaned.contains("parameter"));
    }

    #[test]
    fn a_function_calls_wrapper_alone_is_dropped() {
        let text = "hi <function_calls></function_calls> there";
        let scan = scan(text);
        assert!(!scan.malformed);
        assert!(scan.calls.is_empty());
        assert_eq!(scan.cleaned, "hi  there");
    }

    #[test]
    fn the_recorded_narrated_reply_is_marker_only() {
        // #417: the whole reply recorded in session 11202186 (build g86a69197). The space inside
        // `</ invoke>` and the `calls` wrapper are why #398's parser never saw markup here.
        assert!(is_bare_marker_reply("\n</ invoke>\n</calls>"));
        assert!(is_bare_marker_reply("</invoke>"));
        assert!(is_bare_marker_reply(
            " <function_calls>\n<invoke name=\"bash\"></invoke></function_calls> "
        ));
    }

    #[test]
    fn the_ff5c_dsml_occurrence_is_marker_only() {
        // #417 occurrence 1, byte-for-byte from the issue body (session 4d2a2f45, build
        // g9b657897): the namespace sits between U+FF5C fullwidth bars, and prose sits *inside*
        // the `<parameter>` body. Occurrence 2's shape above is ASCII and its body is empty, so
        // neither the name scan nor the "whitespace only" body rule had to be true here.
        let text = "<\u{FF5C}DSML\u{FF5C} parameter name=\"cancel\" string=\"true\">\
                    The user interrupted the tool calls.</\u{FF5C}DSML\u{FF5C} parameter>\n\
                    </\u{FF5C}DSML\u{FF5C} invoke>\n\
                    </\u{FF5C}DSML\u{FF5C} calls>";
        assert!(is_bare_marker_reply(text));
        // The tail fragment of the same spelling, alone.
        assert!(is_bare_marker_reply("</\u{FF5C}DSML\u{FF5C} invoke>"));
        // A5: prose *outside* a marker is still prose, even when it quotes the U+FF5C form.
        assert!(!is_bare_marker_reply(
            "This reply carries a <\u{FF5C}DSML\u{FF5C} parameter> marker."
        ));
    }

    /// #417 regression: the fullwidth-bar DSML form from the 0.2.2960 report, byte-for-byte, must
    /// become a REAL call with executable arguments — not prose, and not merely a "marker only"
    /// reply that gets retried. `parse_tag` learned the namespace for this: without it the call
    /// could never execute and the retry would hand the same shape back.
    #[test]
    fn the_fullwidth_dsml_form_parses_into_a_real_call() {
        let text = "<\u{FF5C}DSML\u{FF5C} invoke name=\"bash\">\
                    <\u{FF5C}DSML\u{FF5C} parameter name=\"command\">ls -l</\u{FF5C}DSML\u{FF5C} parameter>\
                    </\u{FF5C}DSML\u{FF5C} invoke>";
        let scan = scan(text);
        assert_eq!(scan.calls.len(), 1, "the call must be recovered: {scan:?}");
        assert_eq!(scan.calls[0].name, "bash");
        assert_eq!(scan.calls[0].input["command"], "ls -l");
        assert_eq!(scan.cleaned, "");
        assert!(!scan.malformed);
    }

    /// #417: the same namespace with the bars TRANSLITERATED to ASCII, which a proxy in the chain
    /// can produce. Byte comparison against U+FF5C alone would miss it.
    #[test]
    fn the_ascii_bar_dsml_form_parses_identically() {
        let text = "<|DSML| invoke name=\"bash\"><|DSML| parameter name=\"command\">ls -l</|DSML| parameter></|DSML| invoke>";
        let scan = scan(text);
        assert_eq!(
            scan.calls.len(),
            1,
            "ASCII bars must parse the same: {scan:?}"
        );
        assert_eq!(scan.calls[0].input["command"], "ls -l");
    }

    /// #417: spaces on either side of the namespace, and a lower-case `dsml`. The observed wire
    /// form has a space before the NAME; a normalising proxy is free to add one anywhere.
    #[test]
    fn namespace_spacing_and_case_are_tolerated() {
        for text in [
            "<| DSML | invoke name=\"bash\"><| DSML | parameter name=\"x\">1</| DSML | parameter></| DSML | invoke>",
            "<|dsml|invoke name=\"bash\"><|dsml|parameter name=\"x\">1</|dsml|parameter></|dsml|invoke>",
        ] {
            let scan = scan(text);
            assert_eq!(scan.calls.len(), 1, "spacing/case must parse: {text:?}");
            assert_eq!(scan.calls[0].input["x"], "1");
        }
    }

    /// #417: the PARTIAL form — a truncated call whose parts never close. It must be flagged
    /// malformed (so the turn retries with a correction) and must not leak its payload as prose.
    #[test]
    fn a_truncated_dsml_call_is_malformed_and_not_shown() {
        let text = "<\u{FF5C}DSML\u{FF5C} parameter name=\"command\">ls -l";
        let scan = scan(text);
        assert!(scan.malformed, "a truncated DSML call is a fault: {scan:?}");
        assert!(scan.calls.is_empty());
        assert_eq!(scan.cleaned, "");
    }

    /// #417: the broken form — an opener with no close at all. Unbalanced, so it is SHOWN rather
    /// than withheld (a shown fragment beats a swallowed answer).
    #[test]
    fn a_broken_dsml_opener_stays_visible() {
        let text = "<|DSML| invoke name=\"bash\">ls -l";
        assert!(!is_bare_marker_reply(text));
    }

    /// #417: a namespace cut short must answer `None`, never panic — the helper now runs on every
    /// `<` from `parse_tag`, so these are the shapes a truncated stream actually ends on.
    #[test]
    fn a_truncated_namespace_is_refused_without_panicking() {
        for text in [
            "<|",
            "<|D",
            "<|DSM",
            "<|DSML",
            "<|DSML|",
            "<|DSML| ",
            "<\u{FF5C}DSML",
        ] {
            let scan = scan(text);
            assert!(scan.calls.is_empty(), "{text:?} is not a call: {scan:?}");
            let _ = is_bare_marker_reply(text);
        }
    }

    /// #417: both spellings of a bare marker fragment are marker-only.
    #[test]
    fn both_bar_spellings_are_marker_only_alone() {
        assert!(is_bare_marker_reply("</\u{FF5C}DSML\u{FF5C} invoke>"));
        assert!(is_bare_marker_reply("</|DSML| invoke>"));
        assert!(is_bare_marker_reply("\n<|DSML| calls>\n</|DSML| calls>\n"));
    }

    #[test]
    fn an_unclosed_marker_does_not_swallow_the_answer() {
        // #417 (a): a truncated narration must not hide the model's real answer. The opener has no
        // matching close, so the depth ends unbalanced and the fragment is shown as text rather
        // than withheld — a shown truncated marker beats a swallowed answer retried into a blank
        // turn.
        assert!(!is_bare_marker_reply(
            "<\u{FF5C}DSML\u{FF5C} parameter name=\"cancel\" string=\"true\">yes, the fix is in."
        ));
    }

    #[test]
    fn the_namespace_space_is_only_accepted_after_the_ff5c_bars() {
        // #417 (b): the whitespace skip before the name is scoped to the U+FF5C spelling, so a
        // space right after the `antml:` prefix stays prose — as it was before this fix.
        assert!(!is_bare_marker_reply("<antml: invoke>"));
    }

    #[test]
    fn prose_a_word_or_whitespace_is_never_marker_only() {
        // The #416 shape ("Excel", or a sentence) and the #384 shape (whitespace) must not be
        // caught: this predicate exists to keep a *marker-only* reply from ending the turn.
        assert!(!is_bare_marker_reply("Excel"));
        assert!(!is_bare_marker_reply("the tag is </calls>"));
        assert!(!is_bare_marker_reply("   \n\t"));
        assert!(!is_bare_marker_reply(""));
        assert!(!is_bare_marker_reply("</unknown>"));
    }
}
