//! The opt-in `irc` theme's **shapes** (#738): the strings a classic terminal IRC client draws,
//! kept pure so they can be asserted without a terminal.
//!
//! The renderer branches on [`Theme::is_irc`](crate::theme::Theme::is_irc) and asks this module for
//! the line it should build. Nothing here decides *whether* the theme is on — that is the theme's
//! job — so a default session never reaches this code and every existing pinned frame stays
//! byte-identical.
//!
//! Clean-room: these are Jack's own strings and layout conventions (the mockup the operator picked
//! in #738). No other client's art, strings or source is reproduced, and no client is named in any
//! identifier — the theme id is simply `irc`.

/// The nick used when neither `ui.nick` nor the OS supplies one. The spec forbids hard-coding a
/// personal name, so this is a neutral word, not anybody's handle.
pub const FALLBACK_NICK: &str = "operator";

/// Jack's own nick on an `irc` transcript line.
pub const JACK_NICK: &str = "jack";

/// Resolve the operator's nick: the configured `ui.nick` when set and non-blank, else the OS
/// username, else [`FALLBACK_NICK`].
///
/// The caller passes the username so this stays pure and testable — the environment is read at the
/// launch seam, never here, matching the renderer's "never read the environment" rule.
#[must_use]
pub fn nick(configured: Option<&str>, username: Option<&str>) -> String {
    if let Some(n) = configured.map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    if let Some(n) = username.map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    FALLBACK_NICK.to_string()
}

/// The composer prompt: `[<nick>] > `. Short enough that the input row keeps its room, which was
/// the operator's complaint about `operator@jack ❯ `.
#[must_use]
pub fn prompt_label(nick: &str) -> String {
    format!("[{nick}] > ")
}

/// The continuation indent for a **multiline** composer buffer — the exact display width of
/// [`prompt_label`], so a wrapped prompt aligns under its own text. `2` matches [`prompt_label`]'s
/// two trailing cells plus the empty nickname case; callers pass the real label's width.
///
/// #718: the width is measured in DISPLAY columns, not chars. A CJK or emoji nick is one char per
/// glyph and two cells each, so `chars().count()` made the continuation indent shorter than the
/// label it hangs under — and the reply rows built on that indent overflowed the pane by the
/// difference. ASCII (the overwhelmingly common case) skips the width table entirely.
#[must_use]
pub fn prompt_cont(nick: &str) -> String {
    " ".repeat(label_width(&prompt_label(nick)))
}

/// #718: the display width of a label in terminal cells — the measure every `*_cont` indent is
/// built from, and the same measure the renderer folds rows at.
fn label_width(label: &str) -> usize {
    if label.is_ascii() {
        label.len()
    } else {
        unicode_width::UnicodeWidthStr::width(label)
    }
}

/// `hh:mm` out of the session clock.
///
/// The clock the renderer already builds is `HH:MM:SSZ` ([`crate::tui`]'s `header_clock`), and a
/// capture harness can pin it. A clock of any other shape is returned **unchanged** rather than
/// truncated: printing a mangled stamp would be worse than printing the caller's own value, and the
/// pinned frames depend on the exact bytes.
#[must_use]
pub fn hhmm(clock: &str) -> String {
    let bytes = clock.as_bytes();
    if bytes.len() >= 5 && bytes[2] == b':' {
        clock[..5].to_string()
    } else {
        clock.to_string()
    }
}

/// `[hh:mm] ` — the stamp that opens every transcript line.
#[must_use]
pub fn stamp(clock: &str) -> String {
    format!("[{}] ", hhmm(clock))
}

/// The operator's own turn: `[hh:mm] <nick> text`.
#[must_use]
pub fn user_line(clock: &str, nick: &str, text: &str) -> String {
    format!("{}<{nick}> {text}", stamp(clock))
}

/// Jack's turn: `[hh:mm] <jack> text`.
#[must_use]
pub fn assistant_line(clock: &str, text: &str) -> String {
    format!("{}<{JACK_NICK}> {text}", stamp(clock))
}

/// The prefix a reply's **continuation** row carries: the same display width as
/// [`assistant_line`] with empty text, so a wrapped answer hangs under its own lead-in instead of
/// restarting at column 0.
#[must_use]
pub fn assistant_cont(clock: &str) -> String {
    " ".repeat(label_width(&assistant_line(clock, "")))
}

/// #718: the widest prefix an `irc` reply row can carry, in display columns — the `[hh:mm] <jack> `
/// header on the first row, which is wider than the `cont` indent every later row hangs under.
///
/// The renderer lays a markdown table out at the pane minus this, because a table row is exempt
/// from the prose fold and so must already fit behind whichever prefix it lands on.
#[must_use]
pub fn reply_prefix_width(clock: &str, nick: &str) -> usize {
    label_width(&assistant_line(clock, "")).max(label_width(&prompt_cont(nick)))
}

/// The tool-call verb a call is introduced with: `runs` for a shell command, and the plain-English
/// verb for the file kinds. Unknown tools fall back to `runs`, which is honest — the call did run.
#[must_use]
pub fn tool_verb(tool: Option<&str>) -> &'static str {
    match tool {
        Some("Bash") => "runs",
        Some("Read") => "reads",
        Some("Write") => "writes",
        Some("Edit") => "edits",
        Some("Grep") => "greps",
        Some("Glob") => "globs",
        Some("WebFetch") => "fetches",
        Some("WebSearch") => "searches",
        Some("Task") => "dispatches",
        _ => "runs",
    }
}

/// A tool call as one line: `[hh:mm] -:- jack runs: git status   [ok 0.4s]`.
///
/// `verdict` is the caller's already-rendered tag (`[ok 0.4s]`, `[err exit 7]`), or `None` while the
/// call is still running — a running call draws no tag rather than a placeholder verdict it cannot
/// yet know.
#[must_use]
pub fn tool_line(clock: &str, verb: &str, arg: &str, verdict: Option<&str>) -> String {
    let head = format!("{}-:- {JACK_NICK} {verb}: {arg}", stamp(clock));
    match verdict {
        Some(v) => format!("{head}   [{v}]"),
        None => head,
    }
}

/// A system notice: `-!- text`. The classic client's server-message shape, distinct from both a
/// nick line and a tool line so a background report cannot be misread as either.
#[must_use]
pub fn notice_line(text: &str) -> String {
    format!("-!- {text}")
}

/// The ARGUMENT a tool line shows: the call's own summary with the shape prefix stripped, so the
/// line reads `-:- jack runs: git status` rather than `-:- jack runs: $ git status`.
///
/// The summaries are the renderer's existing ones ([`crate::tool_render::card_summary`]): `$ cmd`
/// for a shell call and `» verb path` for a file kind. The shell's `$ ` goes, and so does the
/// bullet plus the kind verb that the `-:- jack runs:` half already says out loud.
#[must_use]
pub fn tool_arg(summary: &str) -> String {
    let text = summary.trim();
    if let Some(rest) = text.strip_prefix("$ ") {
        return rest.trim().to_string();
    }
    if let Some(rest) = text.strip_prefix('\u{00bb}') {
        let rest = rest.trim_start();
        // Drop the leading kind verb when a path follows it: `read src/main.rs` → `src/main.rs`.
        if let Some((_, tail)) = rest.split_once(' ') {
            if !tail.trim().is_empty() {
                return tail.trim().to_string();
            }
        }
        return rest.to_string();
    }
    text.to_string()
}

/// One `irc` status-bar field, bracketed. The brackets are their own token so a theme can hue them
/// apart from the field's text.
#[must_use]
pub fn field(text: &str) -> (String, String, String) {
    ("[".to_string(), text.to_string(), "]".to_string())
}

/// The `[<nick>(+jack)]` field: the operator's nick, and the fact that Jack shares the session.
#[must_use]
pub fn members_field(nick: &str) -> String {
    format!("{nick}(+{JACK_NICK})")
}

/// The `[<session>·<short id>]` field. This is what delivers #737's "show the session name and id"
/// on the `irc` row. A session with no name shows the id alone rather than an empty placeholder.
#[must_use]
pub fn session_field(name: Option<&str>, short_id: &str) -> String {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("{n}\u{b7}{short_id}"),
        None => short_id.to_string(),
    }
}

/// The `[<model short>]` field: the model id with any provider prefix dropped, because the row has
/// one cell budget and the routing half is not what the operator is reading for.
#[must_use]
pub fn model_field(model: &str) -> String {
    let tail = model.rsplit('/').next().unwrap_or(model);
    if tail.is_empty() {
        model.to_string()
    } else {
        tail.to_string()
    }
}

/// The `[Lag 0.4]` field — the last model latency, in seconds to one decimal. `None` before a
/// latency has been observed draws **no field at all**: a fabricated `0.0` would claim a measurement
/// that never happened.
#[must_use]
pub fn lag_field(ms: Option<u64>) -> Option<String> {
    ms.map(|ms| format!("Lag {:.1}", ms as f64 / 1000.0))
}

/// The leading text of the `run:` field (#913). The renderer finds the drawn chip by this prefix to
/// turn it into a click target, so the two cannot drift — a chip renamed here is followed there.
pub const CHIP_PREFIX: &str = "run: ";

/// The `[run: …]` field (#772 §3) — what is running right now, **broken down by kind**.
///
/// A bare total told the operator that *something* was running and never what, so a running tool
/// call, a background shell and a live watch were indistinguishable on the bar. The kinds are the
/// ones the activity panel lists (#772 §1): this turn's calls in flight, sub-agents, background
/// shells and armed monitors. Each is named only while its count is non-zero, so a quiet session
/// draws no field at all and a busy one claims nothing that is not there.
///
/// Compact on purpose (`run: 1 agent, 2 sh, 1 mon` — the shape the issue pins): a bar cell is
/// scarce, so `sh`/`mon` are fixed abbreviations while `agent` keeps its noun and pluralises.
///
/// #819: `schedules` is the one count that is not something *running* — an armed timer waits — and
/// it belongs here anyway, because this is the only bar cell that says the session has live work
/// owed. It is drawn at rest for exactly that reason (the others vanish with nothing running), so a
/// session that promised a later look says so instead of looking idle. `sched` is the abbreviation,
/// like `sh`/`mon`, and it is counted from THIS session's rows only (#820), so another lane's timers
/// never appear as this one's promise.
/// #913: `key` is the LIVE binding for `toggle-background-tasks` (`^B` by default), rendered beside
/// the field so the cell that says work is running also says how to reach it. The idle `tasks` chip
/// and the panel's own close hint already followed the binding; the `run:` cell did not, so the one
/// place the operator looks when they cannot find a running shell named no key at all. `None`
/// (the action unbound) draws the field without a key rather than naming a chord that is dead.
/// #133: `anim` is the clock a leading dot steps on, INSIDE the chip so the whole cell stays one
/// click target; the caller supplies it (the turn's clock while a turn runs, its own otherwise) so
/// the chip and the main spinner step together. `None` — nothing animating, or only a waiting
/// monitor — leaves the field exactly as it was.
#[must_use]
pub fn act_field(
    tools: usize,
    agents: usize,
    shells: usize,
    monitors: usize,
    schedules: usize,
    key: Option<&str>,
    anim: Option<u64>,
) -> Option<String> {
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts: Vec<String> = Vec::new();
    if tools > 0 {
        parts.push(count(tools, "tool", "tools"));
    }
    if agents > 0 {
        parts.push(count(agents, "agent", "agents"));
    }
    if shells > 0 {
        parts.push(format!("{shells} sh"));
    }
    if monitors > 0 {
        parts.push(format!("{monitors} mon"));
    }
    if schedules > 0 {
        parts.push(format!("{schedules} sched"));
    }
    if parts.is_empty() {
        return None;
    }
    let field = format!("run: {}", parts.join(", "));
    // #133: the dots ride INSIDE the chip while a shell or a sub-agent is actually running, so an
    // idle main turn with live background work does not paint a frozen bar. `anim` is the clock the
    // main spinner already steps on, so the two can never beat against each other; `None` — nothing
    // animating, or only a waiting monitor — leaves the chip exactly as it was. The dots go BEFORE
    // `run: ` so the chip's own prefix, which the mouse target is found by, stays at the front.
    let field = match anim {
        Some(ms) => format!("{} {field}", crate::status::spinner_mark(ms)),
        None => field,
    };
    Some(match key {
        Some(key) => format!("{field} ({key})"),
        None => field,
    })
}

/// The `[<spinner> <Verb> <elapsed> ↑in ↓out]` field (#754) — the live turn state as ONE bar field.
///
/// The defect this fixes: under `irc` the bar showed only `[Lag]`/`[Act]`, and `Act` exists only
/// while a tool is in flight, so a long model call painted a completely idle screen — the operator
/// "didn't know if something was happening or not".
///
/// Every number here is **observed**, never invented, and the reveal rules are `status.rs`'s own
/// (`ELAPSED_REVEAL_MS`, `fmt_elapsed`, `fmt_tokens`, `spinner_frame`): this module formats the
/// field but does not re-decide when a figure becomes truthful. A verb alone is correct before the
/// clock is revealed, exactly as on the default row.
///
/// `None` when no turn is in flight, so an idle session's bar is byte-identical to #738's.
#[must_use]
pub fn activity_field(
    verb: &str,
    elapsed_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    stalled: bool,
) -> Option<String> {
    let spinner = crate::status::spinner_mark(elapsed_ms);
    let mut text = format!("{spinner} {verb}");
    // The clock and the token pair arrive only after `ELAPSED_REVEAL_MS`, on the same rule the
    // default row follows — a short turn would otherwise flicker a `0s` at the operator.
    if elapsed_ms >= crate::status::ELAPSED_REVEAL_MS {
        text.push(' ');
        text.push_str(&crate::status::fmt_elapsed(elapsed_ms));
        // Each side is drawn only once the provider has reported it: `↑0` before the first usage
        // frame would be a fabricated measurement.
        match (input_tokens > 0, output_tokens > 0) {
            (true, true) => text.push_str(&format!(
                " \u{2191}{} \u{2193}{}",
                crate::status::fmt_tokens(input_tokens),
                crate::status::fmt_tokens(output_tokens)
            )),
            (true, false) => {
                text.push_str(&format!(
                    " \u{2191}{}",
                    crate::status::fmt_tokens(input_tokens)
                ));
            }
            (false, true) => {
                text.push_str(&format!(
                    " \u{2193}{}",
                    crate::status::fmt_tokens(output_tokens)
                ));
            }
            (false, false) => {}
        }
    }
    // A stalled turn is the one case the bar must shout: a frozen spinner reads as a healthy turn.
    if stalled {
        text.push_str(" !");
    }
    Some(text)
}

/// #760: one 5x5 **solid** block letter of the `irc` startup wordmark.
///
/// Solid fills rather than the line-drawn shadow font the default theme uses — that heavier shape is
/// what makes the `irc` splash read as the 90s-client banner the operator asked for, while the
/// default logo stays untouched. The art is Jack's own: box-drawing text composed here, and no other
/// client's art or strings are reproduced.
const GLYPH_J: [&str; 5] = [
    "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}",
    "   \u{2588}\u{2588}",
    "   \u{2588}\u{2588}",
    "\u{2588}\u{2588} \u{2588}\u{2588}",
    " \u{2588}\u{2588}\u{2588} ",
];
const GLYPH_A: [&str; 5] = [
    " \u{2588}\u{2588}\u{2588} ",
    "\u{2588}\u{2588} \u{2588}\u{2588}",
    "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}",
    "\u{2588}\u{2588} \u{2588}\u{2588}",
    "\u{2588}\u{2588} \u{2588}\u{2588}",
];
const GLYPH_C: [&str; 5] = [
    " \u{2588}\u{2588}\u{2588}\u{2588}",
    "\u{2588}\u{2588}   ",
    "\u{2588}\u{2588}   ",
    "\u{2588}\u{2588}   ",
    " \u{2588}\u{2588}\u{2588}\u{2588}",
];
const GLYPH_K: [&str; 5] = [
    "\u{2588}\u{2588}  \u{2588}",
    "\u{2588}\u{2588} \u{2588} ",
    "\u{2588}\u{2588}\u{2588}  ",
    "\u{2588}\u{2588} \u{2588} ",
    "\u{2588}\u{2588}  \u{2588}",
];

/// The wordmark's width in cells: four 5-wide glyphs and the three single spaces between them.
/// Derived rather than written down, so the renderer's fit test cannot drift from the art.
pub const BANNER_WORDMARK_WIDTH: usize = 4 * 5 + 3;

/// The wordmark's height in rows.
pub const BANNER_WORDMARK_HEIGHT: usize = 5;

/// #760: the `irc` startup wordmark — `JACK` in five rows of solid blocks,
/// [`BANNER_WORDMARK_WIDTH`] cells wide.
///
/// Composed from the glyph constants rather than typed out as five literal rows: a hand-typed row is
/// one missed cell away from a ragged mark, and the width the renderer fits a frame against would
/// then be a claim instead of a fact.
#[must_use]
pub fn wordmark() -> Vec<String> {
    let glyphs = [GLYPH_J, GLYPH_A, GLYPH_C, GLYPH_K];
    (0..BANNER_WORDMARK_HEIGHT)
        .map(|row| glyphs.iter().map(|g| g[row]).collect::<Vec<_>>().join(" "))
        .collect()
}

/// #760: the one-row mark used when the frame is too narrow for [`wordmark`].
pub const BANNER_COMPACT: &str = " \u{2591} JACK \u{2591}";

/// #847: the one-row mark for a header that carries a title beside it.
///
/// The overlay menu's header is a SINGLE line, so the five-row [`wordmark`] has no room there.
/// This returns [`BANNER_COMPACT`] when the header can hold it and still leave the title a
/// readable run, and `None` when it cannot — the caller then draws the title alone rather than
/// letting the mark push it off the frame.
#[must_use]
pub fn fit_wordmark(width: usize) -> Option<&'static str> {
    /// Cells kept free for the title before the mark is dropped.
    const ROOM_FOR_TITLE: usize = 28;
    let needed = BANNER_COMPACT.chars().count() + ROOM_FOR_TITLE;
    (width >= needed).then_some(BANNER_COMPACT)
}

/// #760: the `-!-` info lines old clients printed under their splash — the build, the model, the
/// session and the cwd, then the `/help` hint, in the notice shape this module already gives a
/// system message.
///
/// A value that is blank is **omitted** rather than drawn as a labelled blank: a renderer that was
/// never told the model (the scripted test seam) must not print `-!- model ` with nothing after it.
/// The caller clips to the frame width; this only decides what each line says.
#[must_use]
pub fn banner_info(
    version: &str,
    model: &str,
    session: &str,
    cwd: &str,
    health: Option<&str>,
) -> Vec<String> {
    let mut lines = vec![notice_line(&format!("Jack {version}"))];
    for (label, value) in [("model", model), ("session", session), ("cwd", cwd)] {
        if let Some(v) = Some(value.trim()).filter(|v| !v.is_empty()) {
            lines.push(notice_line(&format!("{label} {v}")));
        }
    }
    // #798: the memory verdict rides ABOVE the `/help` hint, because it is a warning and the hint
    // is the fallback copy. Absent when the judge is healthy, so a good session's banner is
    // byte-identical to the one before this field existed.
    if let Some(line) = health.map(str::trim).filter(|l| !l.is_empty()) {
        lines.push(notice_line(line));
    }
    lines.push(notice_line("type /help for commands"));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #760: the wordmark is the width it advertises on EVERY row — the renderer decides whether a
    /// frame has room from [`BANNER_WORDMARK_WIDTH`], so a ragged row would either clip the mark or
    /// leave a margin the fit test never accounted for.
    #[test]
    fn the_wordmark_is_rectangular_at_the_width_it_advertises() {
        let rows = wordmark();
        assert_eq!(rows.len(), BANNER_WORDMARK_HEIGHT);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(
                row.chars().count(),
                BANNER_WORDMARK_WIDTH,
                "row {i} is not {BANNER_WORDMARK_WIDTH} cells: {row:?}"
            );
        }
        // Solid fills are what separate this mark from the default theme's shadow font.
        assert!(rows.iter().all(|r| r.contains('\u{2588}')));
    }

    /// #760: the info lines carry the facts the issue names, and a fact the renderer does not have
    /// is omitted rather than printed as a labelled blank.
    #[test]
    fn banner_info_names_the_build_and_drops_values_it_does_not_have() {
        let all = banner_info("0.2.0", "DeepSeek-V4.1", "lane-760", "/srv/work/jack", None);
        assert_eq!(all[0], "-!- Jack 0.2.0");
        assert!(all.iter().any(|l| l.contains("model DeepSeek-V4.1")));
        assert!(all.iter().any(|l| l.contains("session lane-760")));
        assert!(all.iter().any(|l| l.contains("cwd /srv/work/jack")));
        assert_eq!(all.last().unwrap(), "-!- type /help for commands");

        // No model and no session known: those lines are ABSENT, never blank labels.
        assert_eq!(
            banner_info("0.2.0", "  ", "", "/tmp", None),
            vec![
                "-!- Jack 0.2.0".to_string(),
                "-!- cwd /tmp".to_string(),
                "-!- type /help for commands".to_string(),
            ]
        );
    }

    /// #798: the memory verdict is drawn ABOVE the `/help` hint (a warning outranks fallback copy),
    /// and a healthy or blank one leaves the banner exactly as it was.
    ///
    /// The value arrives UNPREFIXED (`vitals::memory_health_line`'s own shape) and is wrapped in
    /// the notice prefix here like every other row, so it must not be double-prefixed.
    #[test]
    fn the_memory_health_fact_rides_above_the_help_hint() {
        let warned = banner_info(
            "0.2.0",
            "m",
            "",
            "/tmp",
            Some("memory: judge DOWN — writes will be HELD"),
        );
        let hint = warned
            .iter()
            .position(|l| l.contains("type /help"))
            .expect("the hint is always drawn");
        let verdict = warned
            .iter()
            .position(|l| l.contains("judge DOWN"))
            .expect("the verdict is drawn");
        assert!(
            verdict + 1 == hint,
            "the verdict must sit directly above the hint: {warned:?}"
        );
        assert_eq!(
            warned[verdict], "-!- memory: judge DOWN — writes will be HELD",
            "the row carries exactly one notice prefix"
        );

        // A blank verdict draws nothing, exactly like a healthy one.
        assert_eq!(
            banner_info("0.2.0", "m", "", "/tmp", Some("   ")),
            banner_info("0.2.0", "m", "", "/tmp", None)
        );
    }

    #[test]
    fn nick_prefers_the_setting_then_the_username_then_the_fallback() {
        assert_eq!(nick(Some("bob"), Some("alice")), "bob");
        assert_eq!(nick(None, Some("alice")), "alice");
        assert_eq!(nick(Some("   "), Some("alice")), "alice");
        assert_eq!(nick(None, None), FALLBACK_NICK);
        // A personal name is never hard-coded: with nothing configured and no username, the
        // neutral fallback is used.
        assert_ne!(nick(None, None), "bob");
    }

    #[test]
    fn the_prompt_is_the_short_bracketed_form_the_operator_asked_for() {
        assert_eq!(prompt_label("bob"), "[bob] > ");
        // The continuation indent is exactly the label's width, so a wrapped buffer aligns.
        assert_eq!(
            prompt_cont("bob").chars().count(),
            prompt_label("bob").chars().count()
        );
    }

    /// #718: the indent is the label's width in DISPLAY columns, not its char count.
    ///
    /// A nick with a CJK glyph is one char per glyph and two cells each, so `chars().count()`
    /// produced an indent SHORTER than the label it hangs under; the reply rows built on that
    /// indent then overflowed the pane by the difference. ASCII is unchanged from the test above.
    #[test]
    fn the_continuation_indent_measures_the_label_in_display_columns() {
        let wide = prompt_label("漢字");
        assert_ne!(
            wide.chars().count(),
            unicode_width::UnicodeWidthStr::width(wide.as_str()),
            "this assertion needs a label whose char count differs from its display width"
        );
        assert_eq!(
            prompt_cont("漢字").chars().count(),
            unicode_width::UnicodeWidthStr::width(wide.as_str()),
            "the indent must be as many CELLS as the label, not as many chars"
        );
        // An ASCII nick is one cell a char, so its indent is unchanged by the fix.
        assert_eq!(
            prompt_cont("bob").chars().count(),
            prompt_label("bob").chars().count()
        );
        // The widest reply prefix takes the wider of the header and the indent.
        assert_eq!(
            reply_prefix_width("07:52:00Z", "漢字"),
            unicode_width::UnicodeWidthStr::width(assistant_line("07:52:00Z", "").as_str())
        );
    }

    #[test]
    fn the_stamp_keeps_hours_and_minutes_and_never_mangles_another_shape() {
        assert_eq!(hhmm("07:52:31Z"), "07:52");
        assert_eq!(stamp("07:52:31Z"), "[07:52] ");
        // A pinned clock that is not `HH:MM:SSZ` is passed through rather than truncated.
        assert_eq!(hhmm("pinned"), "pinned");
    }

    #[test]
    fn transcript_lines_match_the_mockup() {
        assert_eq!(user_line("07:52:00Z", "bob", "hey"), "[07:52] <bob> hey");
        assert_eq!(
            assistant_line("07:52:00Z", "Hey! What are we working on?"),
            "[07:52] <jack> Hey! What are we working on?"
        );
        // A reply's continuation row is blank at the same width, so it hangs under its lead-in.
        assert_eq!(
            assistant_cont("07:52:00Z").chars().count(),
            assistant_line("07:52:00Z", "").chars().count()
        );
    }

    #[test]
    fn tool_lines_name_the_verb_and_carry_the_verdict_tag() {
        assert_eq!(
            tool_line("07:53:00Z", "runs", "git status", Some("ok 0.4s")),
            "[07:53] -:- jack runs: git status   [ok 0.4s]"
        );
        assert_eq!(
            tool_line("07:53:00Z", "reads", "src/main.rs", None),
            "[07:53] -:- jack reads: src/main.rs"
        );
        assert_eq!(tool_verb(Some("Bash")), "runs");
        assert_eq!(tool_verb(Some("Read")), "reads");
        assert_eq!(tool_verb(Some("Edit")), "edits");
        assert_eq!(tool_verb(Some("Nonesuch")), "runs");
    }

    #[test]
    fn notices_use_the_server_message_shape() {
        assert_eq!(
            notice_line("monitor poll CI done"),
            "-!- monitor poll CI done"
        );
    }

    #[test]
    fn status_bar_fields_carry_the_session_name_and_id() {
        assert_eq!(members_field("bob"), "bob(+jack)");
        assert_eq!(
            session_field(Some("lane-738"), "5611b955"),
            "lane-738\u{b7}5611b955"
        );
        // No name: the id alone, never an empty placeholder.
        assert_eq!(session_field(None, "5611b955"), "5611b955");
        assert_eq!(session_field(Some("  "), "5611b955"), "5611b955");
        assert_eq!(model_field("DeepSeek-V4.1-Flash"), "DeepSeek-V4.1-Flash");
        assert_eq!(model_field("gpt-4"), "gpt-4");
    }

    #[test]
    fn lag_and_act_fields_are_absent_rather_than_fabricated() {
        assert_eq!(lag_field(Some(400)).as_deref(), Some("Lag 0.4"));
        assert_eq!(lag_field(None), None);
        // Nothing running: no field at all, so a quiet row stays short — with or without a key.
        assert_eq!(act_field(0, 0, 0, 0, 0, None, None), None);
        assert_eq!(act_field(0, 0, 0, 0, 0, Some("^B"), None), None);
    }

    /// #772 §3: the field names WHAT is running, in the compact shape the issue pins
    /// (`run: 1 agent, 2 sh, 1 mon`), and a kind with nothing running is left out rather than drawn
    /// as `0 sh`. The `agent` count pluralises; the `sh`/`mon` abbreviations never do.
    ///
    /// Unkeyed throughout, so this pins the counts alone: the key is #913's axis, graded separately
    /// by `act_field_names_the_live_key_and_omits_an_unbound_one` below.
    #[test]
    fn act_field_breaks_the_total_down_by_kind() {
        assert_eq!(
            act_field(1, 0, 0, 0, 0, None, None).as_deref(),
            Some("run: 1 tool")
        );
        assert_eq!(
            act_field(1, 0, 2, 1, 0, None, None).as_deref(),
            Some("run: 1 tool, 2 sh, 1 mon")
        );
        assert_eq!(
            act_field(0, 1, 0, 0, 0, None, None).as_deref(),
            Some("run: 1 agent")
        );
        assert_eq!(
            act_field(0, 2, 3, 2, 0, None, None).as_deref(),
            Some("run: 2 agents, 3 sh, 2 mon")
        );
        assert_eq!(
            act_field(0, 0, 0, 1, 0, None, None).as_deref(),
            Some("run: 1 mon")
        );
        assert_eq!(
            act_field(0, 0, 1, 0, 0, None, None).as_deref(),
            Some("run: 1 sh"),
            "a single shell is not `1 shs`"
        );
    }

    /// #913: the `run:` cell that says work is running also says HOW to reach it. That cell is the
    /// one place the operator looks when they cannot find a running shell, and it named no key —
    /// while the idle `tasks` chip and the panel's own close hint already followed the binding.
    ///
    /// The key is a parameter rather than read in here, so a rebind renames the cell and an UNBOUND
    /// action drops the key instead of naming a dead chord (the T-50 rule).
    #[test]
    fn act_field_names_the_live_key_and_omits_an_unbound_one() {
        assert_eq!(
            act_field(0, 0, 1, 0, 0, Some("^B"), None).as_deref(),
            Some("run: 1 sh (^B)"),
            "the field says how to reach the panel"
        );
        // A rebind renames it — the drawn key is never the literal `^B`.
        assert_eq!(
            act_field(0, 0, 1, 0, 0, Some("F9"), None).as_deref(),
            Some("run: 1 sh (F9)")
        );
        // Unbound: the counts still draw, and no key is advertised.
        assert_eq!(
            act_field(0, 0, 1, 0, 0, None, None).as_deref(),
            Some("run: 1 sh")
        );
    }

    /// #133: while background work runs the chip carries a moving dot, INSIDE the chip so the whole
    /// cell stays one clickable target. It steps on the caller's clock, so the caller owns cadence;
    /// `None` (nothing animating, or only a waiting monitor) leaves the field as #913 drew it.
    #[test]
    fn act_field_steps_a_dot_only_while_work_animates() {
        // A shell animates: the mark leads the chip, and count and key still read normally.
        let at_0 = act_field(0, 0, 1, 0, 0, Some("^B"), Some(0)).expect("a shell draws");
        assert!(
            at_0.ends_with("run: 1 sh (^B)"),
            "the field must still read as `run: 1 sh (^B)`, got {at_0:?}"
        );
        assert!(
            at_0.starts_with(&format!("{} ", crate::status::spinner_mark(0))),
            "the dot leads the chip, got {at_0:?}"
        );
        // It is a step, not a constant: 120 ms on is the next glyph. Guarded on the marks
        // themselves, because `JACK_SPINNER=static` (set process-wide by a parallel test) pins one
        // glyph and legitimately steps nothing.
        let at_120 = act_field(0, 0, 1, 0, 0, Some("^B"), Some(120)).expect("a shell draws");
        if crate::status::spinner_mark(0) == crate::status::spinner_mark(120) {
            assert_eq!(at_0, at_120, "a static spinner must not step");
        } else {
            assert_ne!(at_0, at_120, "the dot must advance with the clock");
        }
        // A live sub-agent animates exactly like a shell.
        let agent = act_field(0, 1, 0, 0, 0, None, Some(0)).expect("an agent draws");
        assert!(agent.ends_with("run: 1 agent"), "got {agent:?}");
        // A monitor alone draws no dot — a watch can live for hours.
        assert_eq!(
            act_field(0, 0, 0, 1, 0, None, None).as_deref(),
            Some("run: 1 mon")
        );
    }

    /// #819: a schedule is the one kind that is NOT running — it waits. It is therefore the one
    /// kind that draws on an otherwise idle bar, which is the whole point: a session that promised
    /// a later look must not look idle. It rides the run cell rather than a second cell, and it
    /// sits last so the running kinds come first.
    #[test]
    fn act_field_draws_armed_schedules_and_does_so_at_rest() {
        assert_eq!(
            act_field(0, 0, 0, 0, 1, None, None).as_deref(),
            Some("run: 1 sched"),
            "an armed timer draws with nothing running at all"
        );
        assert_eq!(
            act_field(1, 0, 0, 0, 2, None, None).as_deref(),
            Some("run: 1 tool, 2 sched")
        );
        // Pluralises like `agent` rather than staying bare like `sh`/`mon`, since `1 sched` alone
        // would read as a truncation.
        assert_eq!(
            act_field(0, 0, 0, 0, 3, None, None).as_deref(),
            Some("run: 3 sched")
        );
    }

    /// #754: the bar must carry the live turn state, and it must carry **exactly** what the default
    /// row would show — same reveal threshold, same number formatting. A second, friendlier copy of
    /// these rules would drift from `status.rs` and the two surfaces would disagree about one turn.
    #[test]
    fn activity_field_mirrors_the_default_row_reveal_rules() {
        // Under the reveal threshold the field is the spinner and the verb ALONE: a `0.0s` at the
        // start of every turn is the flicker the reveal rule exists to prevent.
        let early = activity_field("Thinking", 2_100, 12_100, 40, false).expect("live field");
        assert_eq!(
            early,
            format!("{} Thinking", crate::status::spinner_mark(2_100)),
            "a short turn must be the spinner and the verb alone: {early:?}"
        );
        // The spinner frame comes from the elapsed clock, so the field MOVES as the turn runs —
        // this is what tells the operator something is happening.
        let a = activity_field("Thinking", 0, 0, 0, false).expect("live field");
        let b = activity_field("Thinking", 240, 0, 0, false).expect("live field");
        assert_ne!(a, b, "the spinner frame did not step with the clock");

        // Past the threshold the clock and both token sides appear, formatted by `status.rs`.
        let late = activity_field("Thinking", 151_000, 73_000, 313, false).expect("live field");
        assert_eq!(
            late,
            format!(
                "{} Thinking 2m31s ↑73.0k ↓313",
                crate::status::spinner_mark(151_000)
            ),
            "the late-turn field does not match the default row's own shapes: {late:?}"
        );

        // A side the provider has not reported stays ABSENT — never a fabricated `↑0`.
        let in_only = activity_field("Reading", 31_000, 500, 0, false).expect("live field");
        assert!(in_only.contains("↑500"), "{in_only:?}");
        assert!(
            !in_only.contains('↓'),
            "a fabricated output count: {in_only:?}"
        );
        let out_only = activity_field("Writing", 31_000, 0, 7, false).expect("live field");
        assert!(out_only.contains("↓7"), "{out_only:?}");
        assert!(
            !out_only.contains('↑'),
            "a fabricated input count: {out_only:?}"
        );
        let neither = activity_field("Working", 31_000, 0, 0, false).expect("live field");
        assert!(
            !neither.contains('↑') && !neither.contains('↓'),
            "{neither:?}"
        );

        // A stalled turn says so: a frozen spinner alone reads as a healthy turn.
        let stalled = activity_field("Thinking", 9_000, 0, 0, true).expect("live field");
        assert!(
            stalled.ends_with('!'),
            "the stall cue is missing: {stalled:?}"
        );
    }
}
