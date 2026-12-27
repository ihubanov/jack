//! **#615 — the session-language pin.**
//!
//! The drift is positional, not a model setting: the `# Language` rule sits in the system prompt,
//! thousands of tokens from the generation point, while recalled memory and the mid-turn cue blocks
//! land right next to it. Recency wins. The `#515` guard in [`crate::language_guard`] catches the
//! result **after** the fact and costs one extra model turn per catch; this module is the preventive
//! half — it answers *which language the session is in* so the caller can restate it at the very
//! tail of the request, where nothing outranks it.
//!
//! Two decisions live here, both pure code — no model call, no network, no new dependency:
//!
//! - [`detect`] — the script of one text, by Unicode block. Letter counts only; no dictionary.
//! - [`pin`] — the session's language as the **majority of the user's own messages**, with ties
//!   going to the most recent one, and an explicit configuration winning outright.
//!
//! ## Only the user's own words count
//!
//! The pin is read from the user's own request messages and from nothing else. Recalled memory, tool
//! output and the assistant's own text are **excluded**, because they are precisely the recency
//! bias this feature exists to overcome: the observed drift happened with no Chinese anywhere in the
//! operator's input, so anything but the user's own voice would pin the wrong language back onto
//! it. [`user_messages`] is the transcript-side extractor that enforces that, so the filter has one
//! definition instead of one per caller.
//!
//! ## What "majority" means, and why the window is short
//!
//! [`pin`] votes over the last `PIN_WINDOW` user messages, not the whole transcript. Over a whole
//! session a deliberate language switch would never settle — 100 earlier messages in the old
//! language would outvote any number of new ones for hundreds of turns. A short window gives the two
//! properties the operator asked for: one off-language message (a pasted error, a quoted line)
//! cannot outvote the rest, while a sustained switch wins after three turns.
//!
//! ## Scripts, not languages — and the honest limits
//!
//! Detection is by Unicode block, so it answers *script*: `'L'` Latin, `'H'` CJK, `'C'` Cyrillic,
//! `'A'` Arabic, and [`NO_SIGNAL`] when there are no letters it can classify. The representation is
//! the `char` the `#515` guard already uses ([`crate::language_guard::dominant_script`]), with the
//! same `'L'`/`'H'`/`'C'` letters, so a pin and a detected reply compare directly; `'A'` is added
//! here because Arabic is a script a session can legitimately run in, and the guard folds it into
//! `'L'` (it only needs to separate the scripts it might have to judge).
//! Deliberate coarseness, named rather than hidden:
//!
//! - Latin covers English, French, German, Turkish and the rest — the pin does not tell them apart,
//!   and it does not need to: they are not the drift.
//! - `'H'` is the whole CJK family (Han, Kana, Hangul), reported as one class because a pin only has
//!   to establish "CJK"; telling Chinese from Japanese is not something a block table can do.
//! - Greek, Hebrew, Thai and every other script this table does not name yield [`NO_SIGNAL`] — no
//!   guess — rather than being folded into Latin, which would pin the wrong language silently.
//! - Identifiers and code count as Latin letters. A Cyrillic or CJK user who writes their prose
//!   around English identifiers is classified by their letter majority, exactly as
//!   [`crate::language_guard`] classifies a reply, so the two halves read a session the same way.
//!
//! ## `JACK_LANGUAGE`
//!
//! This module reads **no environment**: the configured language arrives as a resolved script in
//! [`pin`]'s `configured` parameter, so the env read stays at the CLI boundary that already owns it
//! (`jack-cli`'s `session_facts`). [`script_for_language`] is the name-to-script bridge a caller uses
//! to get from the configured **name** (`"Chinese"`, `"Русский"`) to that parameter.

use std::collections::BTreeMap;

use jack_provider::{ContentBlock, Message, Role};

/// What [`detect`] reports when a text carries no letter it can place in a script: empty input,
/// digits and punctuation only, or a script this module does not classify. It is **not** a script,
/// so [`pin`] ignores it rather than voting on it.
pub const NO_SIGNAL: char = '?';

/// How many of the user's most recent messages the majority in [`pin`] is taken over.
///
/// Five, because it gives both properties the operator asked for: one off-language message cannot
/// outvote four (`1` vs `4`), and three messages in a new language do outvote two (`3` vs `2`), so a
/// deliberate switch settles on its third turn. A longer window would delay the switch; a shorter one
/// would let two stray messages re-language the session.
const PIN_WINDOW: usize = 5;

/// The configured language **names** [`script_for_language`] can place without detecting them, each
/// with the script its prose is written in.
///
/// The table is needed because a name is not a script: `"Chinese"` is spelled in Latin letters, so
/// detection alone would answer Latin and pin the session to the language of the word *"Chinese"*
/// instead of to Chinese. Lowercase, because lookup lowercases the configured name first.
const LANGUAGE_SCRIPTS: &[(&str, char)] = &[
    ("arabic", 'A'),
    ("belarusian", 'C'),
    ("bulgarian", 'C'),
    ("cantonese", 'H'),
    ("chinese", 'H'),
    ("croatian", 'L'),
    ("czech", 'L'),
    ("danish", 'L'),
    ("dutch", 'L'),
    ("english", 'L'),
    ("farsi", 'A'),
    ("finnish", 'L'),
    ("french", 'L'),
    ("german", 'L'),
    ("hungarian", 'L'),
    ("indonesian", 'L'),
    ("italian", 'L'),
    ("japanese", 'H'),
    ("kazakh", 'C'),
    ("korean", 'H'),
    ("macedonian", 'C'),
    ("mandarin", 'H'),
    ("norwegian", 'L'),
    ("pashto", 'A'),
    ("persian", 'A'),
    ("polish", 'L'),
    ("portuguese", 'L'),
    ("romanian", 'L'),
    ("russian", 'C'),
    ("serbian", 'C'),
    ("slovak", 'L'),
    ("slovenian", 'L'),
    ("spanish", 'L'),
    ("swedish", 'L'),
    ("turkish", 'L'),
    ("ukrainian", 'C'),
    ("urdu", 'A'),
    ("vietnamese", 'L'),
];

/// The script `text` is written in, by Unicode block: `'L'` Latin, `'H'` CJK, `'C'` Cyrillic, `'A'`
/// Arabic, else [`NO_SIGNAL`].
///
/// The script with the most **letters** wins, matching [`crate::language_guard::dominant_script`] —
/// a Chinese sentence quoting one English identifier is still Chinese. Two rules keep it from
/// guessing: a text whose letters split exactly evenly between scripts is [`NO_SIGNAL`] (an even
/// split is ambiguity, not a majority), and so is a text in a script no class here names.
#[must_use]
pub fn detect(text: &str) -> char {
    let mut counts: BTreeMap<char, usize> = BTreeMap::new();
    for ch in text.chars().filter(|c| c.is_alphabetic()) {
        let script = script_of(ch);
        if script != NO_SIGNAL {
            *counts.entry(script).or_default() += 1;
        }
    }
    let most = counts.values().copied().max().unwrap_or(0);
    // Count how many scripts reach the top count: exactly one is a majority, two or more is an exact
    // split, and no counts at all leaves `most` at zero with no rival.
    let mut winner = NO_SIGNAL;
    let mut rivals = 0;
    for (script, count) in counts {
        if count == most {
            winner = script;
            rivals += 1;
        }
    }
    if rivals == 1 {
        winner
    } else {
        NO_SIGNAL
    }
}

/// The **pinned session language**: the majority of the last `PIN_WINDOW` of `user_messages`, ties
/// resolved to the most recent message, or `configured` when an explicit language is set.
///
/// `user_messages` must be the user's **own** request texts only — see [`user_messages`] for the
/// transcript-side extractor. Recalled memory, tool output and assistant text are not evidence of how
/// the operator speaks and must never reach this function.
///
/// `configured` is the resolved script of the `JACK_LANGUAGE`-equivalent configuration
/// ([`script_for_language`] maps a configured name to it). When it is `Some`, it **wins**: an
/// explicit configuration is not a hypothesis to be outvoted by the transcript. [`NO_SIGNAL`] in
/// that slot means "configured, but no script I can name", and falls back to the inferred majority
/// rather than overriding with nothing.
///
/// `None` means the session has no language yet — no configured value and no message with any usable
/// script — and the caller must not invent one.
#[must_use]
pub fn pin(user_messages: &[&str], configured: Option<char>) -> Option<char> {
    if let Some(script) = configured.filter(|script| *script != NO_SIGNAL) {
        return Some(script);
    }
    let recent = &user_messages[user_messages.len().saturating_sub(PIN_WINDOW)..];
    // script -> (votes, index of the most recent message that voted for it). Both are needed for the
    // same reason: the majority is the vote count, but an exact tie must resolve to the script whose
    // last vote is the NEWER one, so the indices are kept in the same single pass.
    let mut tally: BTreeMap<char, (usize, usize)> = BTreeMap::new();
    for (position, text) in recent.iter().copied().enumerate() {
        let script = detect(text);
        if script == NO_SIGNAL {
            continue;
        }
        let slot = tally.entry(script).or_insert((0, position));
        slot.0 += 1;
        slot.1 = position;
    }
    // `(votes, newest index)`: the vote count picks the majority, and an exact tie falls to the
    // script whose last vote is newer. Iteration order is irrelevant — the tuple decides it.
    let mut best = (0usize, 0usize);
    let mut winner: Option<char> = None;
    for (script, score) in tally {
        if score > best {
            best = score;
            winner = Some(script);
        }
    }
    winner
}

/// The user's own words from a transcript, in order: every text block of every **non-meta user**
/// message, and nothing else.
///
/// Assistant messages, tool calls, tool results and meta user messages are skipped. A meta user
/// message is harness text — a fold marker, a retry nudge, or the recalled-memory attachment — not
/// the operator speaking, and counting it would let a recalled memory (the exact thing that injected
/// the drift in the observed session) vote for the wrong language. One message per text block is
/// deliberate: the blocks are separate utterances and [`pin`] votes per entry.
#[must_use]
pub fn user_messages(messages: &[Message]) -> Vec<&str> {
    let mut own = Vec::new();
    for message in messages {
        if message.role != Role::User || message.is_meta {
            continue;
        }
        for block in &message.content {
            if let ContentBlock::Text { text } = block {
                own.push(text.as_str());
            }
        }
    }
    own
}

/// The script of a configured language **name**, for [`pin`]'s `configured` argument: `None` when the
/// name says nothing about a script this module knows.
///
/// A configuration such as `JACK_LANGUAGE=Chinese` overrides everything, so it has to be turned into
/// a script before [`pin`] can take it — a name is not a script, and `detect("Chinese")` would
/// answer "Latin", which is exactly backwards. Two sources cover it: the `LANGUAGE_SCRIPTS` table
/// of names, and an **endonym** (`中文`, `Русский`, `العربية`), which is written in its own
/// script so [`detect`] answers directly. An unrecognised **Latin** name (`"Esperanto"`)
/// deliberately yields `None` — the honest answer is that this module cannot place it, and the
/// inferred majority decides — rather than assuming Latin or refusing the session.
#[must_use]
pub fn script_for_language(language: &str) -> Option<char> {
    let name = language.trim();
    if name.is_empty() {
        return None;
    }
    let lowered = name.to_lowercase();
    let known = LANGUAGE_SCRIPTS
        .iter()
        .copied()
        .find_map(|(key, script)| (key == lowered.as_str()).then_some(script));
    if let Some(script) = known {
        return Some(script);
    }
    // An unknown name is retried as an ENDONYM: `中文` and `Русский` are written in the very script
    // they configure, so detection answers. A Latin answer is refused, because it is the name's own
    // alphabet rather than the language's — that would silently pin English.
    let detected = detect(name);
    (detected != NO_SIGNAL && detected != 'L').then_some(detected)
}

/// One **inclusive** code-point range: a Unicode block, written as `(first, last)`.
type Block = (u32, u32);

/// CJK: Han (Unified Ideographs, Extensions A–F and the compatibility block), Kana (including the
/// halfwidth block), and Hangul syllables and Jamo — one class, because a pin only has to establish
/// that the session is CJK, and a block table cannot tell Chinese from Japanese.
const CJK: &[Block] = &[
    (0x1100, 0x11FF),
    (0x3040, 0x30FF),
    (0x3130, 0x318F),
    (0x31F0, 0x31FF),
    (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF),
    (0xAC00, 0xD7AF),
    (0xF900, 0xFAFF),
    (0xFF66, 0xFF9D),
    (0x20000, 0x2FA1F),
];

/// Cyrillic: the main block and its supplement, the historic Combining Half Marks, and the
/// Extended-A additions.
const CYRILLIC: &[Block] = &[
    (0x0400, 0x04FF),
    (0x0500, 0x052F),
    (0x2DE0, 0x2DFF),
    (0xA640, 0xA69F),
];

/// Arabic: the main block, its supplement and Extended-A, plus the presentation forms and their
/// supplement, where shaped Arabic text carries its letters.
const ARABIC: &[Block] = &[
    (0x0600, 0x06FF),
    (0x0750, 0x077F),
    (0x08A0, 0x08FF),
    (0xFB50, 0xFDFF),
    (0xFE70, 0xFEFF),
];

/// Latin: ASCII letters, Latin-1 Supplement and Extended-A/B, the IPA extensions, Latin Extended
/// Additional/C/D, the Latin ligatures, and the fullwidth capital and small alphabets.
const LATIN: &[Block] = &[
    (0x0041, 0x005A),
    (0x0061, 0x007A),
    (0x00C0, 0x024F),
    (0x0250, 0x02AF),
    (0x1D00, 0x1DBF),
    (0x1E00, 0x1EFF),
    (0x2C60, 0x2C7F),
    (0xA720, 0xA7FF),
    (0xFB00, 0xFB06),
    (0xFF21, 0xFF3A),
    (0xFF41, 0xFF5A),
];

/// The script class of one letter. Coarse on purpose — see [`detect`].
///
/// Only the four classes a pin has to distinguish are named. Everything else returns [`NO_SIGNAL`]:
/// the point of the table is to be right or silent, never to fold an unrecognised script into Latin.
fn script_of(ch: char) -> char {
    let cp = ch as u32;
    if in_blocks(cp, CJK) {
        'H'
    } else if in_blocks(cp, CYRILLIC) {
        'C'
    } else if in_blocks(cp, ARABIC) {
        'A'
    } else if in_blocks(cp, LATIN) {
        'L'
    } else {
        NO_SIGNAL
    }
}

/// Whether code point `cp` falls in any of `blocks`.
fn in_blocks(cp: u32, blocks: &[Block]) -> bool {
    blocks
        .iter()
        .any(|&(first, last)| (first..=last).contains(&cp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Origin;

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    #[test]
    fn detect_classifies_the_four_scripts() {
        assert_eq!(detect("Deploy the fix, then run the tests."), 'L');
        assert_eq!(detect("请修复这个问题，然后部署。"), 'H');
        assert_eq!(detect("Инсталирай поправката и пусни тестовете."), 'C');
        assert_eq!(detect("أصلح هذا الخطأ ثم شغّل الاختبارات."), 'A');
    }

    #[test]
    fn detect_reports_no_signal_rather_than_guessing() {
        // Empty, whitespace, and digits/punctuation carry no language at all.
        assert_eq!(detect(""), NO_SIGNAL);
        assert_eq!(detect("   \n\t"), NO_SIGNAL);
        assert_eq!(detect("123 4.5 -- !!! ..."), NO_SIGNAL);
        // A script this module does not name is silence, not Latin: "any guess" is how a Latin user's
        // session would get pinned Latin by any text at all.
        assert_eq!(detect("Εγκατάσταση της διόρθωσης."), NO_SIGNAL);
        // An exact split is ambiguity, not a majority.
        assert_eq!(detect("hi 你好"), NO_SIGNAL, "a 2:2 split has no majority");
    }

    #[test]
    fn a_single_off_language_message_does_not_move_the_pin() {
        // Four English messages and ONE Chinese message, and the Chinese one is the MOST RECENT — so
        // this fails if recency alone decides. One slip does not re-language the session.
        let messages = [
            "Deploy the fix please.",
            "Now run the tests.",
            "Ship it after that.",
            "Update the changelog.",
            "请把这个改动部署到生产环境。",
        ];
        assert_eq!(pin(&messages, None), Some('L'));
    }

    #[test]
    fn a_sustained_switch_settles_the_pin_after_a_few_turns() {
        // Two Chinese messages are not yet a switch: the window still holds three English ones.
        let two = [
            "Deploy the fix.",
            "Run the tests.",
            "Ship it.",
            "请修复这个问题。",
            "请运行测试。",
        ];
        assert_eq!(
            pin(&two, None),
            Some('L'),
            "two turns in is not yet a switch"
        );
        // The third new-language turn outvotes the remainders of the old language: 3 vs 2.
        let three = [
            "Deploy the fix.",
            "Run the tests.",
            "Ship it.",
            "请修复这个问题。",
            "请运行测试。",
            "请部署到生产环境。",
        ];
        assert_eq!(pin(&three, None), Some('H'), "a sustained switch settles");
        // And it stays settled once the old language is out of the window entirely.
        let settled = [
            "Ship it.",
            "请修复这个问题。",
            "请运行测试。",
            "请部署到生产环境。",
            "请更新日志。",
            "请重新运行测试。",
        ];
        assert_eq!(pin(&settled, None), Some('H'));
    }

    #[test]
    fn a_tie_resolves_to_the_most_recent_message() {
        // Two English and two Chinese, with the Chinese messages newer.
        let recent_chinese = [
            "Deploy the fix.",
            "Run the tests.",
            "请修复这个问题。",
            "请运行测试。",
        ];
        assert_eq!(pin(&recent_chinese, None), Some('H'));
        // The mirror image: same tie, the English messages newer, so English wins.
        let recent_english = [
            "请修复这个问题。",
            "请运行测试。",
            "Deploy the fix.",
            "Run the tests.",
        ];
        assert_eq!(pin(&recent_english, None), Some('L'));
    }

    #[test]
    fn non_user_content_never_influences_the_pin() {
        let mut messages = vec![
            user("Deploy the fix."),
            // The assistant's own text, in Chinese — never the user's voice.
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "请修复这个问题。".to_string(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            // A tool result carrying a Chinese file's contents.
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: serde_json::json!({"output": "请修复这个问题。"}),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            },
            // A recalled-memory attachment: harness text riding a user role (#228).
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "请修复这个问题。".to_string(),
                }],
                is_meta: true,
                origin: Origin::Legacy,
            },
            user("Run the tests."),
        ];
        assert_eq!(
            user_messages(&messages),
            vec!["Deploy the fix.", "Run the tests."],
            "only the user's own non-meta text is evidence"
        );
        assert_eq!(
            pin(&user_messages(&messages), None),
            Some('L'),
            "assistant text, tool output and recalled memory must not vote"
        );
        // The control: the SAME Chinese text, moved into the user's own slot — three of them now
        // outvote the two English ones, so the pin follows the user's voice and nothing else.
        messages.push(user("请修复这个问题。"));
        assert_eq!(pin(&user_messages(&messages), None), Some('L'));
        messages.push(user("请运行测试。"));
        messages.push(user("请部署。"));
        assert_eq!(pin(&user_messages(&messages), None), Some('H'));
    }

    #[test]
    fn a_configured_language_overrides_the_inferred_majority() {
        let english = ["Deploy the fix.", "Run the tests.", "Ship it."];
        // Configuration is not a hypothesis to be outvoted by the transcript.
        assert_eq!(pin(&english, Some('C')), Some('C'));
        let chinese = ["请修复这个问题。", "请运行测试。", "请部署。"];
        assert_eq!(pin(&chinese, Some('C')), Some('C'));
        // A configured but unplaceable language falls back to the majority instead of overriding it
        // with nothing.
        assert_eq!(pin(&chinese, Some(NO_SIGNAL)), Some('H'));
    }

    #[test]
    fn a_session_with_no_evidence_has_no_pin() {
        assert_eq!(pin(&[], None), None);
        assert_eq!(pin(&["   ", "42 -- !!"], None), None);
    }

    #[test]
    fn a_configured_name_becomes_the_script_it_is_written_in() {
        // The English name of a non-Latin language: `detect` on the NAME would say Latin, so the
        // table is what makes `JACK_LANGUAGE=Chinese` work at all.
        assert_eq!(script_for_language("Chinese"), Some('H'));
        assert_eq!(script_for_language("  Russian "), Some('C'));
        assert_eq!(script_for_language("arabic"), Some('A'));
        assert_eq!(script_for_language("English"), Some('L'));
        // An endonym is written in its own script, so detection answers directly.
        assert_eq!(script_for_language("中文"), Some('H'));
        assert_eq!(script_for_language("Русский"), Some('C'));
        // Nothing configured, and a name this table cannot place: no override either way.
        assert_eq!(script_for_language("   "), None);
        assert_eq!(script_for_language("Esperanto"), None);
    }
}
