//! Quiet mode: a second **layout** over the transcript blocks the renderer already keeps.
//!
//! The operator reads their own messages and the answers, and scans everything else. With quiet
//! mode on, each tool call, each reasoning block and each piece of prose that turned out to be
//! narration takes exactly one row; one key expands or collapses one of them in place.
//!
//! Nothing here deletes content. A tool call keeps its arguments and body on its [`ToolMember`], a
//! thought keeps its text, and narration keeps the very rows it was drawn as in
//! [`ProseBlock::held`]. A notice, a warning, an error or a peer's message is a row of its own (dim,
//! orange or red) that expands to the whole message. Only the operator's own messages, the answers
//! and the replies to commands ([`TuiUi::reply`]) stay in full. Turning the mode off restores the
//! ordinary layout from the same blocks, which is what lets it be switched mid-session. With the mode off no row in this module is drawn.
//!
//! **Narration versus answer** needs no marker from the core. Prose is narration exactly when a
//! tool call follows it in the same turn, and that is known the moment the call is requested. So
//! text streams in full, collapses when a call follows it, and whatever is last stays in full. A
//! turn that ends on a tool call gets its last prose back ([`TuiUi::settle_prose`]).

use super::*;
use tool_render::QuietCall;

/// Fold `text` to `width` columns under `lead`, at a space where there is one. Every character
/// except the space a break lands on is kept.
fn fold(lead: &str, text: &str, width: usize) -> Vec<String> {
    let indent = text_width(lead);
    let room = width.saturating_sub(indent).max(1);
    let mut rows = Vec::new();
    let mut rest = text;
    loop {
        let lead = if rows.is_empty() {
            lead.to_string()
        } else {
            " ".repeat(indent)
        };
        if text_width(rest) <= room {
            rows.push(format!("{lead}{rest}"));
            return rows;
        }
        // The longest prefix that fits, and at least one character so the loop always advances.
        let mut end = 0;
        let mut used = 0;
        for (i, c) in rest.char_indices() {
            used += text_width(c.encode_utf8(&mut [0; 4]));
            if used > room && i > 0 {
                break;
            }
            end = i + c.len_utf8();
        }
        let (row, next) = if rest[end..].starts_with(' ') {
            (&rest[..end], &rest[end + 1..])
        } else {
            match rest[..end].rfind(' ').filter(|i| *i > 0) {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (&rest[..end], &rest[end..]),
            }
        };
        rows.push(format!("{lead}{row}"));
        if next.is_empty() {
            return rows;
        }
        rest = next;
    }
}

/// The severity a notice is drawn at. Some launch warnings are sent as plain information and say
/// `warning:` only in their text.
fn severity(level: crate::NoticeLevel, message: &str) -> crate::NoticeLevel {
    let says = |word: &str| {
        message
            .trim_start()
            .get(..word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word))
    };
    match level {
        crate::NoticeLevel::Info if says("error:") => crate::NoticeLevel::Error,
        crate::NoticeLevel::Info if says("warning:") => crate::NoticeLevel::Warn,
        level => level,
    }
}

/// Who a pushed message comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// Jack reporting on the session.
    Notice,
    /// Another session's message.
    Peer,
    /// The answer to something the operator typed or picked, which stays in full.
    Reply,
}

/// Where a message's ordinary rows were written.
pub(super) struct Pushed {
    pub(super) row: usize,
    pub(super) len: usize,
    /// Whether `row` was an earlier notice's, rewritten.
    pub(super) rewrote: bool,
}

/// What an alert row reports.
#[derive(Debug, Clone)]
struct Alert {
    /// The message as its emitter sent it.
    text: String,
    level: crate::NoticeLevel,
    /// How many identical-source notices this row stands for.
    count: usize,
    /// Drawn in its ordinary form for the moment, so [`TuiUi::push_notice`] can recognise it.
    lifted: bool,
}

impl Alert {
    fn tone(&self) -> Tone {
        match self.level {
            crate::NoticeLevel::Error => Tone::Error,
            crate::NoticeLevel::Warn => Tone::Warning,
            crate::NoticeLevel::Info => Tone::Dim,
        }
    }

    /// The one-line text, uncut.
    fn line(&self, label: &str) -> String {
        let text = label.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.count > 1 {
            format!("(\u{d7}{}) {text}", self.count)
        } else {
            text
        }
    }

    /// The message on one row, in its severity's colour.
    fn row(&self, label: &str, open: bool, theme: &Theme, width: usize) -> Line<'static> {
        let mark = match self.level {
            crate::NoticeLevel::Error => '\u{2718}',
            crate::NoticeLevel::Warn => '!',
            crate::NoticeLevel::Info => return label_row(open, &self.line(label), theme, width),
        };
        let text = tool_render::elide_tail(&self.line(label), width.saturating_sub(4));
        Line::from(Span::styled(
            format!("  {mark} {text}"),
            tone_style(self.tone(), theme),
        ))
    }

    /// The whole message, one row per line, folded.
    fn detail(&self, theme: &Theme, width: usize) -> Vec<Line<'static>> {
        self.text
            .lines()
            .flat_map(|line| fold(THINKING_CONT, line, width))
            .map(|row| Line::from(Span::styled(row, tone_style(self.tone(), theme))))
            .collect()
    }
}

/// One sealed assistant text block, or one notice, warning, error or peer message.
#[derive(Debug, Clone)]
pub(super) struct ProseBlock {
    /// First transcript row of the block.
    pub(super) start: usize,
    /// Rows the block currently occupies, its trailing spacer included.
    pub(super) len: usize,
    /// The one-line form: a text's first sentence, a notice without its paths and ids.
    label: String,
    /// A tool call followed this text in the same turn, so it is commentary and not the answer.
    narration: bool,
    /// Set when the block is a message and not assistant text.
    alert: Option<Alert>,
    /// Quiet mode only: the operator expanded this row.
    open: bool,
    /// The rows as originally drawn, held while the transcript shows another form of them.
    held: Option<(Vec<Line<'static>>, Vec<FoldKind>)>,
    /// `(number, offset, rows)` of the code blocks framed inside, so `[copy]` survives a collapse.
    code: Vec<(usize, usize, usize)>,
}

impl ProseBlock {
    /// Whether quiet mode draws this block as a row of its own.
    fn is_row(&self) -> bool {
        self.alert.as_ref().map_or(self.narration, |a| !a.lifted)
    }

    /// Replace what a notice says.
    fn restate(&mut self, message: &str) {
        if let Some(a) = self.alert.as_mut() {
            a.text = message.to_string();
            a.count = 1;
            self.label = crate::notice::shorten(message);
        }
    }

    /// A plain notice whose single row already says everything, so expanding it shows nothing new.
    fn says_all(&self, width: usize) -> bool {
        self.alert.as_ref().is_some_and(|a| {
            a.level == crate::NoticeLevel::Info
                && a.count == 1
                && a.line(&self.label) == a.line(&a.text)
                && text_width(&a.line(&self.label)) + 4 <= width
        })
    }
}

/// One toggleable row inside a quiet tool run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Slot {
    /// Row offset from the run's first row.
    at: usize,
    /// Rows it occupies.
    len: usize,
    /// Which call of the run.
    member: usize,
    /// The reasoning block before that call, or `None` for the call itself.
    pre: Option<usize>,
}

/// Which blocks a [`TuiUi::relayout`] recomputes.
#[derive(Debug, Clone, Copy)]
pub(super) enum Scope {
    All,
    One(BlockRef),
}

impl Scope {
    fn run(self, i: usize) -> bool {
        match self {
            Self::All => true,
            Self::One(BlockRef::Run(r) | BlockRef::Call { run: r, .. }) => r == i,
            Self::One(_) => false,
        }
    }

    fn block(self, which: BlockRef) -> bool {
        match self {
            Self::All => true,
            Self::One(b) => b == which,
        }
    }
}

/// A replacement of one block's rows.
struct Piece {
    start: usize,
    end: usize,
    rows: Vec<Line<'static>>,
    folds: Vec<FoldKind>,
    owner: BlockRef,
}

/// `text` on one row under a disclosure glyph.
fn label_row(open: bool, text: &str, theme: &Theme, width: usize) -> Line<'static> {
    let glyph = if open { OPEN_GLYPH } else { THINK_GLYPH };
    let room = width.saturating_sub(4);
    Line::from(Span::styled(
        format!("  {glyph} {}", tool_render::elide_tail(text, room)),
        tone_style(Tone::Dim, theme),
    ))
}

/// A reasoning block's rows, in whichever layout is in force (`quiet` is the pane width).
pub(super) fn think_rows(
    text: &str,
    collapsed: bool,
    theme: &Theme,
    elapsed: Option<Duration>,
    quiet: Option<usize>,
) -> Vec<Line<'static>> {
    let Some(width) = quiet else {
        return thinking_lines(text, collapsed, theme, elapsed);
    };
    let mut label = tool_render::first_sentence(text);
    if label.is_empty() {
        label = "thought".to_string();
    }
    let mut out = vec![label_row(!collapsed, &label, theme, width)];
    if !collapsed {
        out.extend(thinking_lines(text, false, theme, elapsed));
    }
    out
}

/// One finished call's single row: state marker, tool name, primary target. Never wraps.
fn call_row(call: &QuietCall, theme: &Theme, width: usize) -> Line<'static> {
    let (name, target) = call.fit(width.saturating_sub(4));
    // A call that did not succeed carries its colour across the row, not only on the marker.
    let (name_tone, target_tone) = match call.tone {
        Tone::Error | Tone::Warning => (call.tone, call.tone),
        _ => (Tone::Plain, Tone::Dim),
    };
    let mut spans = vec![
        Span::styled(format!("  {} ", call.mark), tone_style(call.tone, theme)),
        Span::styled(name, tone_style(name_tone, theme)),
    ];
    if !target.is_empty() {
        spans.push(Span::styled(
            format!(" {target}"),
            tone_style(target_tone, theme),
        ));
    }
    Line::from(spans)
}

/// A call's argument rows, uncapped. None when the detail header already spells the only argument.
fn arg_rows(member: &ToolMember, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    if let [only] = member.args.as_slice() {
        let header: String = member
            .header
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        if only
            .split_once(": ")
            .is_some_and(|(_, v)| header.contains(v))
        {
            return Vec::new();
        }
    }
    member
        .args
        .iter()
        .flat_map(|line| fold(tool_render::TOOL_RESULT, line, width))
        .map(|row| Line::from(Span::styled(row, tone_style(Tone::Dim, theme))))
        .collect()
}

/// Push at most `cap` rows, then a row naming how many were left out.
fn push_capped(
    out: &mut Vec<Line<'static>>,
    rows: Vec<Line<'static>>,
    cap: usize,
    what: &str,
    theme: &Theme,
) {
    let hidden = rows.len().saturating_sub(cap);
    out.extend(rows.into_iter().take(cap));
    if hidden > 0 {
        out.push(Line::from(Span::styled(
            format!("    \u{2026} +{hidden} {what}"),
            tone_style(Tone::Dim, theme),
        )));
    }
}

/// Argument rows an in-place expansion shows before it counts the rest.
const ARGS_CAP: usize = 6;

/// The quiet rows of a run: one per call and one per thought, each followed by its detail when it
/// is open.
pub(super) fn quiet_run(
    members: &[ToolMember],
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Slot>) {
    let mut out = Vec::new();
    let mut slots = Vec::new();
    for (m, member) in members.iter().enumerate() {
        for (k, thought) in member.pre.iter().enumerate() {
            let at = out.len();
            out.extend(think_rows(
                &thought.text,
                thought.collapsed,
                theme,
                thought.elapsed,
                Some(width),
            ));
            slots.push(Slot {
                at,
                len: out.len() - at,
                member: m,
                pre: Some(k),
            });
        }
        let at = out.len();
        out.push(call_row(&member.quiet, theme, width));
        if member.open {
            out.push(member.header.clone());
            push_capped(
                &mut out,
                arg_rows(member, theme, width),
                ARGS_CAP,
                "argument lines",
                theme,
            );
            let body = member
                .body
                .iter()
                .flat_map(|row| {
                    let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
                    let style = row.spans.first().map(|s| s.style).unwrap_or_default();
                    tool_render::visual_rows(&text)
                        .into_iter()
                        .map(move |folded| Line::from(Span::styled(folded, style)))
                })
                .collect();
            push_capped(&mut out, body, INLINE_CAP, "lines", theme);
        }
        slots.push(Slot {
            at,
            len: out.len() - at,
            member: m,
            pre: None,
        });
    }
    (out, slots)
}

/// Everything a run holds, uncapped: [`run_full`] plus each call's arguments, which the one-line
/// row may have elided.
pub(super) fn quiet_full(
    members: &[ToolMember],
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for member in members {
        for block in &member.pre {
            out.extend(thinking_lines(&block.text, false, theme, block.elapsed));
        }
        out.push(member.header.clone());
        out.extend(arg_rows(member, theme, width));
        out.extend(member.body.iter().cloned());
    }
    out
}

impl<B: Backend> TuiUi<B> {
    /// Whether quiet mode is on.
    #[must_use]
    pub fn quiet(&self) -> bool {
        self.quiet.load(Ordering::Relaxed)
    }

    /// Turn quiet mode on or off, re-laying the whole transcript, history included.
    pub fn set_quiet(&self, on: bool) {
        if self.quiet.swap(on, Ordering::Relaxed) == on {
            return;
        }
        // Block references name different rows in the two layouts.
        *self.focus.lock().unwrap() = None;
        *self.row_target.lock().unwrap() = None;
        self.measure_quiet();
        self.relayout(Scope::All);
        self.draw();
    }

    /// The pane width quiet rows are cut to, or `None` when the mode is off.
    pub(super) fn quiet_width(&self) -> Option<usize> {
        self.quiet()
            .then(|| match *self.quiet_columns.lock().unwrap() {
                0 => 80,
                w => w as usize,
            })
    }

    /// Record the terminal's width; whether it changed.
    fn measure_quiet(&self) -> bool {
        let Ok(size) = self.terminal.lock().unwrap().size() else {
            return false;
        };
        let mut columns = self.quiet_columns.lock().unwrap();
        let changed = *columns != size.width;
        *columns = size.width;
        changed
    }

    /// Called at the top of every frame, before the terminal lock: a resize re-cuts the rows, so a
    /// narrower pane elides instead of wrapping.
    pub(super) fn sync_quiet_width(&self) {
        if self.quiet() && self.measure_quiet() {
            self.relayout(Scope::All);
        }
    }

    /// Record the assistant text just sealed at `start`, `rows` long.
    pub(super) fn record_prose(&self, start: usize, rows: usize, source: &str) {
        if rows == 0 || source.trim().is_empty() {
            return;
        }
        let mut label = tool_render::first_sentence(source);
        if label.is_empty() {
            label = "text".to_string();
        }
        self.prose_blocks.lock().unwrap().push(ProseBlock {
            start,
            len: rows,
            label,
            narration: false,
            alert: None,
            open: false,
            held: None,
            code: Vec::new(),
        });
    }

    /// Append a message the ordinary way, through `push`, and register the rows it wrote, so quiet
    /// mode can draw it as one coloured, expandable row. A [`Source::Reply`] is not registered
    /// unless its text says it is a warning or an error.
    ///
    /// A notice may rewrite the row before it (a retry, a repeated source), and it recognises that
    /// row by its text, so the last alert is put back into its ordinary form first.
    pub(super) fn push_alert(
        &self,
        source: Source,
        level: crate::NoticeLevel,
        message: &str,
        push: impl FnOnce() -> Pushed,
    ) {
        let level = severity(level, message);
        // A row leaves out absolute paths and raw ids, as the ordinary notice row does; expanding it
        // shows them. A peer's words and an error are shown as they came.
        let label = if source == Source::Peer || level == crate::NoticeLevel::Error {
            message.to_string()
        } else {
            crate::notice::shorten(message)
        };
        // An owed render rewrites everything below the open answer, this row included.
        self.flush_stream_render();
        let tail = self.transcript.lock().unwrap().len();
        let last = {
            let mut blocks = self.prose_blocks.lock().unwrap();
            let i = blocks.len().checked_sub(1);
            i.filter(|i| {
                let b = &mut blocks[*i];
                let at_tail = b.start + b.len == tail;
                b.alert.as_mut().filter(|_| at_tail).is_some_and(|a| {
                    a.lifted = true;
                    true
                })
            })
        };
        if let (Some(i), true) = (last, self.quiet()) {
            self.relayout(Scope::One(BlockRef::Prose(i)));
        }
        let mut changed = Vec::new();
        {
            // Held across the append: startup notices arrive on other threads, and a re-layout in
            // between would move the row this is about to record.
            let mut blocks = self.prose_blocks.lock().unwrap();
            let Pushed { row, len, rewrote } = push();
            let count = self
                .notice_group
                .lock()
                .unwrap()
                .as_ref()
                .map_or(1, |g| g.count);
            if let Some(i) = last {
                let b = &mut blocks[i];
                if let Some(a) = b.alert.as_mut() {
                    a.lifted = false;
                    if rewrote && b.start == row {
                        a.text = message.to_string();
                        a.level = match (a.level, level) {
                            (crate::NoticeLevel::Error, _) | (_, crate::NoticeLevel::Error) => {
                                crate::NoticeLevel::Error
                            }
                            (crate::NoticeLevel::Warn, _) => crate::NoticeLevel::Warn,
                            (_, level) => level,
                        };
                        a.count = count;
                        b.label.clone_from(&label);
                    }
                }
                changed.push(i);
            }
            if !rewrote && (source != Source::Reply || level != crate::NoticeLevel::Info) {
                changed.push(blocks.len());
                blocks.push(ProseBlock {
                    start: row,
                    len,
                    label,
                    narration: false,
                    alert: Some(Alert {
                        text: message.to_string(),
                        level,
                        count: 1,
                        lifted: false,
                    }),
                    open: false,
                    held: None,
                    code: Vec::new(),
                });
            }
        }
        if self.quiet() {
            for i in changed {
                self.relayout(Scope::One(BlockRef::Prose(i)));
            }
        }
    }

    /// Answer something the operator typed or picked. Drawn like any notice, but quiet mode keeps
    /// it in full: it is Jack talking to them, not a report on the session.
    pub fn reply(&self, message: String) {
        self.seal_thinking_block();
        self.push_alert(Source::Reply, crate::NoticeLevel::Info, &message, || {
            self.append_notice(&message)
        });
        self.seal_assistant_block();
        self.draw();
    }

    /// Rewrite the notice at `row`, known to read `written`, when quiet mode holds its ordinary
    /// form. `None` when the row is not held, and otherwise whether it was still that notice.
    pub(super) fn rewrite_held_notice(
        &self,
        row: usize,
        written: &str,
        line: &Line<'static>,
        message: &str,
    ) -> Option<bool> {
        let which = {
            let mut blocks = self.prose_blocks.lock().unwrap();
            let i = blocks
                .iter()
                .position(|b| b.start == row && b.alert.is_some())?;
            let b = &mut blocks[i];
            let old = b.held.as_mut()?.0.first_mut()?;
            let text: String = old.spans.iter().map(|s| s.content.as_ref()).collect();
            if text != written {
                return Some(false);
            }
            *old = line.clone();
            b.restate(message);
            BlockRef::Prose(i)
        };
        self.relayout(Scope::One(which));
        Some(true)
    }

    /// The notice at `row` was rewritten in its ordinary form; keep quiet mode's copy in step.
    pub(super) fn restate_notice(&self, row: usize, message: &str) {
        let mut blocks = self.prose_blocks.lock().unwrap();
        if let Some(b) = blocks.iter_mut().find(|b| b.start == row) {
            b.restate(message);
        }
    }

    /// A tool call follows, so this turn's prose so far was narration.
    pub(super) fn mark_narration(&self) {
        let marked: Vec<usize> = {
            let mut blocks = self.prose_blocks.lock().unwrap();
            let from = (*self.turn_prose.lock().unwrap()).min(blocks.len());
            blocks
                .iter_mut()
                .enumerate()
                .skip(from)
                .filter(|(_, b)| !b.narration && b.alert.is_none())
                .map(|(i, b)| {
                    b.narration = true;
                    i
                })
                .collect()
        };
        if self.quiet() {
            for i in marked {
                self.relayout(Scope::One(BlockRef::Prose(i)));
            }
        }
    }

    /// The turn is over: its last prose is the answer even if a tool call came after it.
    pub(super) fn settle_prose(&self) {
        let restored = {
            let mut blocks = self.prose_blocks.lock().unwrap();
            let mut from = self.turn_prose.lock().unwrap();
            let last = (*from..blocks.len())
                .rev()
                .find(|i| blocks[*i].alert.is_none());
            *from = blocks.len();
            last.filter(|i| std::mem::replace(&mut blocks[*i].narration, false))
        };
        if let (Some(i), true) = (restored, self.quiet()) {
            self.relayout(Scope::One(BlockRef::Prose(i)));
        }
    }

    /// Drop the records of prose at or past `row` — its rows were just removed.
    pub(super) fn forget_prose_from(&self, row: usize) {
        self.prose_blocks.lock().unwrap().retain(|b| b.start < row);
    }

    /// Set every reasoning block absorbed into a run, the half `ctrl+r` cannot otherwise reach.
    pub(super) fn set_absorbed_thinking(&self, collapsed: bool) {
        for run in self.tool_runs.lock().unwrap().iter_mut() {
            for member in &mut run.members {
                for block in &mut member.pre {
                    block.collapsed = collapsed;
                }
            }
        }
    }

    /// Reasoning blocks `taken` moved out of the block table into call `member` of `run`: keep the
    /// focus and the open row pointing at the same content.
    pub(super) fn follow_absorbed(&self, taken: &[usize], run: usize, member: usize) {
        if taken.is_empty() || !self.quiet() {
            return;
        }
        for slot in [&self.focus, &self.row_target] {
            let mut slot = slot.lock().unwrap();
            if let Some(BlockRef::Think(i)) = *slot {
                *slot = Some(match taken.iter().position(|k| *k == i) {
                    Some(pre) => BlockRef::Call {
                        run,
                        member,
                        pre: Some(pre),
                    },
                    None => BlockRef::Think(i - taken.iter().filter(|k| **k < i).count()),
                });
            }
        }
    }

    /// Every toggleable row as `(first row, rows, block)`, in reading order.
    pub(super) fn quiet_anchors(&self) -> Vec<(usize, usize, BlockRef)> {
        let mut out: Vec<(usize, usize, BlockRef)> = self
            .thinking_blocks
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, b)| (b.start, b.len, BlockRef::Think(i)))
            .collect();
        for (r, run) in self.tool_runs.lock().unwrap().iter().enumerate() {
            out.extend(run.slots.iter().map(|s| {
                (
                    run.start + s.at,
                    s.len,
                    BlockRef::Call {
                        run: r,
                        member: s.member,
                        pre: s.pre,
                    },
                )
            }));
        }
        out.extend(
            self.prose_blocks
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .filter(|(_, b)| b.is_row())
                .map(|(i, b)| (b.start, b.len, BlockRef::Prose(i))),
        );
        out.sort_by_key(|(start, _, _)| *start);
        out
    }

    /// The `ctrl+o` key: in quiet mode toggle one row, otherwise the full-screen transcript. While
    /// that view is up the key closes it in either mode.
    pub fn toggle_row_or_transcript(&self) {
        if !self.quiet() || self.transcript_screen() || self.view_is_not_main() {
            self.toggle_transcript_screen();
            return;
        }
        if let Some(which) = self.row_to_toggle() {
            self.toggle_quiet(which);
        }
    }

    fn view_is_not_main(&self) -> bool {
        *self.view.lock().unwrap() != View::Main
    }

    /// The focused row; else the row this key last opened, so a second press closes what the first
    /// one opened even if output arrived in between; else the newest row on screen.
    fn row_to_toggle(&self) -> Option<BlockRef> {
        let anchors = self.quiet_anchors();
        let known = |b: &BlockRef| anchors.iter().any(|(_, _, a)| a == b);
        let focus = *self.focus.lock().unwrap();
        let opened = *self.row_target.lock().unwrap();
        if let Some(which) = focus.filter(known).or(opened.filter(known)) {
            return Some(which);
        }
        // A short notice has nothing more to show, so the key passes over it to a row that does.
        let width = self.quiet_width().unwrap_or(80);
        let said: Vec<BlockRef> = self
            .prose_blocks
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.open && b.says_all(width))
            .map(|(i, _)| BlockRef::Prose(i))
            .collect();
        let anchors: Vec<_> = anchors
            .into_iter()
            .filter(|(_, _, b)| !said.contains(b))
            .collect();
        let offset = *self.scroll_offset.lock().unwrap();
        if let Some(top) = offset {
            let heights = self.heights(self.pane_width());
            let bottom = top + *self.last_view_rows.lock().unwrap() as usize;
            let mut tops = Vec::with_capacity(heights.len());
            let mut acc = 0usize;
            for h in &heights {
                tops.push(acc);
                acc += *h as usize;
            }
            let visible = anchors
                .iter()
                .rev()
                .find(|(row, _, _)| tops.get(*row).is_some_and(|y| (top..bottom).contains(y)));
            if let Some((_, _, which)) = visible {
                return Some(*which);
            }
        }
        anchors.last().map(|(_, _, which)| *which)
    }

    /// Expand or collapse one quiet row in place.
    pub(super) fn toggle_quiet(&self, which: BlockRef) -> bool {
        let opened = match which {
            BlockRef::Think(i) => self.thinking_blocks.lock().unwrap().get_mut(i).map(|b| {
                b.collapsed = !b.collapsed;
                !b.collapsed
            }),
            BlockRef::Prose(i) => self.prose_blocks.lock().unwrap().get_mut(i).map(|b| {
                b.open = !b.open;
                b.open
            }),
            BlockRef::Call { run, member, pre } => {
                let mut runs = self.tool_runs.lock().unwrap();
                runs.get_mut(run)
                    .and_then(|r| r.members.get_mut(member))
                    .and_then(|m| match pre {
                        None => {
                            m.open = !m.open;
                            Some(m.open)
                        }
                        Some(k) => m.pre.get_mut(k).map(|b| {
                            b.collapsed = !b.collapsed;
                            !b.collapsed
                        }),
                    })
            }
            BlockRef::Run(_) => None,
        };
        let Some(opened) = opened else {
            return false;
        };
        *self.row_target.lock().unwrap() = opened.then_some(which);
        self.relayout(Scope::One(which));
        if opened {
            self.reveal(which);
        }
        self.draw();
        true
    }

    /// While following the tail, a long expansion would push its own first row off the top. Pin the
    /// view to that row instead; collapsing brings the tail back and the pin releases itself.
    fn reveal(&self, which: BlockRef) {
        if self.scroll_offset.lock().unwrap().is_some() {
            return;
        }
        let Some(row) = self.block_start(which) else {
            return;
        };
        let heights = self.heights(self.pane_width());
        let top: usize = heights.iter().take(row).map(|h| *h as usize).sum();
        let total: usize = heights.iter().map(|h| *h as usize).sum();
        let view = *self.last_view_rows.lock().unwrap() as usize;
        if total.saturating_sub(view) > top {
            *self.scroll_offset.lock().unwrap() = Some(top);
        }
    }

    /// The transcript line at the top of a pinned main view, and the wrapped row inside it.
    fn pinned_line(&self) -> Option<(usize, usize)> {
        let offset = (*self.scroll_offset.lock().unwrap())?;
        if self.view_is_not_main() {
            return None;
        }
        let mut above = 0usize;
        for (line, h) in self.heights(self.pane_width()).iter().enumerate() {
            let h = *h as usize;
            if above + h > offset {
                return Some((line, offset - above));
            }
            above += h;
        }
        None
    }

    /// Recompute the rows of the blocks in `scope` for the layout in force and splice them in, in
    /// one pass, moving every anchor that addresses a transcript row and holding a pinned view on
    /// the line it was showing.
    pub(super) fn relayout(&self, scope: Scope) {
        let theme = self.theme.lock().unwrap().clone();
        let quiet = self.quiet_width();
        let pinned = self.pinned_line();

        // The lock order of `splice_block`, with the prose table after the runs.
        let mut thoughts = self.thinking_blocks.lock().unwrap();
        let mut runs = self.tool_runs.lock().unwrap();
        let mut proses = self.prose_blocks.lock().unwrap();
        let mut thinking_start = self.thinking_start.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        let mut assistant_start = self.assistant_start.lock().unwrap();
        let mut code_blocks = self.code_blocks.lock().unwrap();

        let mut pieces: Vec<Piece> = Vec::new();
        let mut plain = |start: usize, len: usize, rows: Vec<Line<'static>>, owner: BlockRef| {
            let folds = vec![FoldKind::Line; rows.len()];
            pieces.push(Piece {
                start,
                end: start + len,
                rows,
                folds,
                owner,
            });
        };
        for (i, b) in thoughts.iter().enumerate() {
            let owner = BlockRef::Think(i);
            if scope.block(owner) {
                let rows = think_rows(&b.text, b.collapsed, &theme, b.elapsed, quiet);
                plain(b.start, b.len, rows, owner);
            }
        }
        for (i, run) in runs.iter_mut().enumerate() {
            if scope.run(i) {
                let rows = run_rows(run, &theme, quiet);
                plain(run.start, run.len, rows, BlockRef::Run(i));
            }
        }
        for (i, b) in proses.iter_mut().enumerate() {
            let owner = BlockRef::Prose(i);
            let end = b.start + b.len;
            if !scope.block(owner) || end > t.len() {
                continue;
            }
            let short = quiet.filter(|_| b.is_row());
            let (rows, folds) = match (short, b.held.take()) {
                (None, None) => continue,
                (None, Some(full)) => full,
                (Some(width), held) => {
                    let full = held.unwrap_or_else(|| {
                        b.code = code_blocks
                            .iter()
                            .filter(|c| (b.start..end).contains(&c.start))
                            .map(|c| (c.number, c.start - b.start, c.len))
                            .collect();
                        (t[b.start..end].to_vec(), fr[b.start..end].to_vec())
                    });
                    let mut rows = vec![match &b.alert {
                        Some(alert) => alert.row(&b.label, b.open, &theme, width),
                        None => label_row(b.open, &b.label, &theme, width),
                    }];
                    let mut folds = vec![FoldKind::Line];
                    match &b.alert {
                        Some(alert) if b.open => {
                            rows.extend(alert.detail(&theme, width));
                            folds.resize(rows.len(), FoldKind::Line);
                        }
                        None if b.open => {
                            rows.extend(full.0.iter().cloned());
                            folds.extend(full.1.iter().copied());
                        }
                        _ => {}
                    }
                    b.held = Some(full);
                    (rows, folds)
                }
            };
            pieces.push(Piece {
                start: b.start,
                end,
                rows,
                folds,
                owner,
            });
        }
        pieces.sort_by_key(|p| p.start);
        // A block whose recorded range is not where its rows are must not be written through.
        let mut floor = 0usize;
        pieces.retain(|p| {
            let ok = p.start >= floor && p.end > p.start && p.end <= t.len();
            if ok {
                floor = p.end;
            }
            debug_assert!(ok, "a transcript block's range is stale: {:?}", p.owner);
            ok
        });
        if pieces.is_empty() {
            return;
        }

        // `shift[i]` is how far a row below the first `i` pieces moves.
        let mut shift: Vec<isize> = vec![0];
        for p in &pieces {
            shift.push(shift[shift.len() - 1] + p.rows.len() as isize - (p.end - p.start) as isize);
        }
        let spans: Vec<(usize, usize)> = pieces.iter().map(|p| (p.start, p.end)).collect();
        let moved = |row: usize| -> usize {
            let n = spans.partition_point(|(_, end)| *end <= row);
            // A row inside a rewritten block lands on that block's first row.
            let row = spans.get(n).map_or(row, |(start, _)| row.min(*start));
            (row as isize + shift[n]).max(0) as usize
        };

        for b in thoughts.iter_mut() {
            b.start = moved(b.start);
        }
        for run in runs.iter_mut() {
            run.start = moved(run.start);
        }
        for b in proses.iter_mut() {
            b.start = moved(b.start);
        }
        for c in code_blocks.iter_mut() {
            c.start = moved(c.start);
        }
        *assistant_start = moved(*assistant_start);
        *thinking_start = moved(*thinking_start);
        for entry in self.queued_rows.lock().unwrap().values_mut() {
            entry.row = moved(entry.row);
            entry.notice_row = entry.notice_row.map(&moved);
        }
        for note in self.notice_blocks.lock().unwrap().iter_mut() {
            note.start = moved(note.start);
        }

        let first = pieces[0].start;
        let old_rows = std::mem::take(&mut *t);
        let old_folds = std::mem::take(&mut *fr);
        let mut rows_in = old_rows.into_iter();
        let mut folds_in = old_folds.into_iter();
        let mut at = 0usize;
        for p in pieces {
            t.extend(rows_in.by_ref().take(p.start - at));
            fr.extend(folds_in.by_ref().take(p.start - at));
            rows_in.by_ref().take(p.end - p.start).for_each(drop);
            folds_in.by_ref().take(p.end - p.start).for_each(drop);
            at = p.end;
            let len = p.rows.len();
            t.extend(p.rows);
            fr.extend(p.folds);
            match p.owner {
                BlockRef::Think(i) => thoughts[i].len = len,
                BlockRef::Run(i) => runs[i].len = len,
                BlockRef::Prose(i) => {
                    let b = &mut proses[i];
                    b.len = len;
                    // Framed code follows its rows; hidden, it keeps its number but owns no row.
                    for (number, offset, rows) in &b.code {
                        if let Some(c) = code_blocks.iter_mut().find(|c| c.number == *number) {
                            (c.start, c.len) = match (&b.held, b.open) {
                                (None, _) => (b.start + offset, *rows),
                                (Some(_), true) => (b.start + 1 + offset, *rows),
                                (Some(_), false) => (b.start, 0),
                            };
                        }
                    }
                }
                BlockRef::Call { .. } => {}
            }
        }
        t.extend(rows_in);
        fr.extend(folds_in);

        drop(code_blocks);
        drop(assistant_start);
        drop(fr);
        drop(t);
        drop(thinking_start);
        drop(proses);
        drop(runs);
        drop(thoughts);
        {
            let mut draft = self.draft_span.lock().unwrap();
            *draft = draft.map(|(start, end)| (moved(start), moved(end)));
        }
        // After the transcript is released: `push_notice` takes these two the other way round.
        if let Some(group) = self.notice_group.lock().unwrap().as_mut() {
            group.row = moved(group.row);
        }
        // Its endpoints are row indices, and rows moved (the `splice_block` rule).
        *self.selection.lock().unwrap() = None;
        self.bump_transcript_from(first);
        if let Some((line, inside)) = pinned {
            let line = moved(line);
            let heights = self.heights(self.pane_width());
            let above: usize = heights.iter().take(line).map(|h| *h as usize).sum();
            let height = heights.get(line).map_or(1, |h| *h as usize);
            *self.scroll_offset.lock().unwrap() =
                Some(above + inside.min(height.saturating_sub(1)));
        }
    }

    /// The rows the full-screen view draws in place of collapsed narration and alerts.
    pub(super) fn held_prose(&self, theme: &Theme) -> Vec<(usize, usize, Vec<Line<'static>>)> {
        let width = self.quiet_width().unwrap_or(80);
        self.prose_blocks
            .lock()
            .unwrap()
            .iter()
            .filter_map(|b| {
                let (rows, _) = b.held.as_ref()?;
                let rows = b
                    .alert
                    .as_ref()
                    .map_or_else(|| rows.clone(), |alert| alert.detail(theme, width));
                Some((b.start, b.start + b.len, rows))
            })
            .collect()
    }
}

/// A run's rows in the layout in force, refreshing its slots.
pub(super) fn run_rows(
    run: &mut ToolRun,
    theme: &Theme,
    quiet: Option<usize>,
) -> Vec<Line<'static>> {
    if let Some(width) = quiet {
        let (rows, slots) = quiet_run(&run.members, theme, width);
        run.slots = slots;
        return rows;
    }
    run.slots.clear();
    if run.expanded {
        run.inline.clone()
    } else {
        run.collapsed.clone()
    }
}

#[cfg(test)]
mod tests;
