//! The interactive (no-`-p`) launch (#81): construct the ratatui `TuiUi` and drive the agent
//! loop through it.
//!
//! `jack` with no prompt starts an interactive session (`docs/spec/core/cli-surface.md` §1).
//! This module is the *launch wiring*: jack-cli owns it (not jack-tui). It
//!
//! 1. resolves the live provider **first**, so a session that cannot run fails cleanly on the
//!    ordinary screen instead of painting a frame it cannot use (#128),
//! 2. takes the terminal (alternate screen) and constructs the renderer with
//!    [`TuiUi::crossterm`],
//! 3. reads terminal keys into the composer — echoing each edit to the renderer so the user sees
//!    what they type (#132) — the `❯` line (§4; `Enter` submits, the one composer binding
//!    observation pinned, `docs/spec/tui/interactive.md` §6), and
//! 4. for each submitted prompt runs one agent turn over the live provider, pushing the turn's
//!    text and tool lifecycle to the renderer as [`UiEvent`]s **as they stream** (#229) — the reply
//!    renders live, not as a wall of text at the turn's end — until the process is ended.
//!
//! ## Scope, honestly
//!
//! This is launch wiring, not TUI parity. **Live streaming is wired** (#229): each text delta, and
//! the tool-call lifecycle, is pushed as it arrives via [`LiveObserver`]; a turn that streams
//! nothing (the `NonStream` quirk) still renders whole through [`emit_messages`]. The model picker,
//! the full status line, the permission dialogs and the observed keybindings beyond `Enter` are the
//! TUI widgets' (#75–#77) and are **not** invented here. The permission seam
//! ([`jack_tui::Ui::request_permission`]) is deliberately left to #75: every observed mode runs
//! a safe command, and interactive ask/block semantics were not pinned.
//!
//! The live key reader lives here rather than in `jack-tui` because jack-cli owns the launch;
//! `TuiUi`'s `next_input`/`queue_input` remain the scripted, non-interactive seam used by tests.
//!
//! ## Clean-room note
//!
//! The launch is Jack's own wiring; the interactive behaviors it targets are reproduced only
//! from `docs/spec/tui/interactive.md`. No reference source is read.

use std::collections::{HashMap, HashSet};

/// Whether a startup line is something the operator must act on (#870 item 2).
///
/// The markers are the ones the tier lines already speak — `UNAVAILABLE`, `not serving`, `failed`,
/// `OFF`, `cannot`, `unusable` — rather than a new vocabulary, so a fault can never be filed as
/// healthy chatter. Deliberately a substring test: these lines are whole sentences written by
/// several layers, and a parse would drift from them.
fn startup_notice_is_fault(line: &str) -> bool {
    const FAULTS: [&str; 6] = [
        "UNAVAILABLE",
        "not serving",
        "failed",
        "OFF",
        "cannot",
        "unusable",
    ];
    FAULTS.iter().any(|marker| line.contains(marker))
}
use std::io::IsTerminal;
// #740: the probe message a clipboard/attachment read sends back from its worker.
use crate::clipboard::ImageProbe;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use jack_core::session::{Session, SessionPlan, SessionStore};
use jack_core::{
    Agent, AgentConfig, MutexExt, NotificationChannel, ToolOutput, ToolRunner, TurnObserver,
    TurnOutcome,
};
use jack_perm::{
    BuiltinRedirectEngine, CredentialStoreEngine, Decision, PermissionContext, PermissionEngine,
    WorkspaceTrust,
};
use jack_provider::{ContentBlock, Message, Origin, ProviderError, Role};
use jack_tools::{schedule_store, Tool as _, ToolContext};
use jack_tui::{
    Backend, Checkpoint, ComposerKey, InputEvent, Key, MenuKey, MouseHint, PermissionDecision,
    PointerAction, PointerKind, RewindChoice, ScrollCmd, StopReason, TuiUi, TurnId, Ui, UiEvent,
};
use serde_json::Value;

/// How long two `Ctrl-C` presses may be apart and still count as the exit double-press (§9.5:
/// "within a short window (~800 ms)"). Shared with the key reader.
const CTRL_C_EXIT_WINDOW: std::time::Duration = std::time::Duration::from_millis(800);

/// #247: the row that marks the END of startup (see the sink at the startup-notice block below).
///
/// Deliberately not a new vocabulary: it is an ordinary `[note]` / `-!-` row, so it renders through
/// exactly the paths the other startup rows do and cannot be lost to an unusual theme. A gate looks
/// for `jack ready` - the prefix belongs to the theme, not to the gate.
const READY_ROW: &str = "jack ready";

/// #730: the human label the footer's startup row shows for a launch step that `log_step` already
/// names. ONE mapping, so the debug log's step name and the footer's word can never drift apart:
/// the same `log_step` site supplies both. A step with no operator-facing phrase returns the step
/// name itself, which still names the work rather than inventing a phrase nobody owns.
fn startup_step_label(step: &str) -> String {
    match step {
        // The SAGE join and the surface it builds.
        "sage-surface" | "startup-notices" => "joining memory".to_string(),
        // The dynmem index open / backfill check.
        "vector-store-open" | "resume-transcript-load" => "checking index".to_string(),
        // The hunch judge smoke — part of the memory layer from the operator's side.
        "hunch-smoke" => "joining memory".to_string(),
        other => other.to_string(),
    }
}

/// #730: the MCP-connect step's label — `connecting MCP: <name>` for a single server, and the
/// count for several, so a launch waiting on more than one does not name just the first and
/// pretend the rest finished.
fn startup_step_label_mcp<'a>(servers: impl Iterator<Item = &'a str>) -> String {
    let mut names: Vec<&str> = servers.collect();
    names.sort_unstable();
    match names.as_slice() {
        [] => "connecting MCP".to_string(),
        [one] => format!("connecting MCP: {one}"),
        many => format!("connecting MCP: {} ({} servers)", many[0], many.len()),
    }
}

/// The most a SINGLE-LINE paste may carry before it is stored out of band behind a placeholder
/// (**T-15**, spec §3.4). The spec's example keys on the line COUNT (`[pasted #id, N lines]`); a
/// single very long line (minified JSON, a bundled URL) is just as unreadable in a one-row
/// composer, so this second gate catches it. Anything multi-line, or longer than this, is "large".
const PASTE_INLINE_MAX_CHARS: usize = 200;

/// #850 (LOW 2): how many images a QUEUED (mid-turn) prompt may carry.
///
/// The composer clears its own copy at submit, but a queued prompt lives until the running turn
/// ends, so every paste made while the model is busy is held a second time. A paste burst is
/// otherwise unbounded in RAM: eight 10 MB screenshots is 80 MB twice over.
const QUEUED_IMAGE_MAX_COUNT: usize = 8;

/// #850 (LOW 2): the byte total for those queued images, in DECODED bytes — the same cap the
/// clipboard uses for one request (`clipboard::MAX_HARD_BYTES` is 10 MB), so a full queue is at
/// most one request's worth rather than an arbitrary multiple of it.
const QUEUED_IMAGE_MAX_BYTES: usize = 10_000_000;

/// Rewrite every line break in a pasted payload to `\n` (#740).
///
/// A terminal that pastes CRLF, or a lone CR (old Mac line ends, some editors), hands the bytes
/// through unchanged, and `str::lines` breaks on `\n` only — so a five-line CR-only paste counted
/// as ONE line and the placeholder read `1 lines`. The stored blob is normalised as well as the
/// count, so the rows the transcript later draws are the rows the count described.
fn normalise_paste_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            // CRLF is ONE break, not two: consume the `\n` that follows a `\r`.
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// #740: how many lines of a stored blob the TRANSCRIPT shows before it truncates. A short paste
/// is shown whole (the operator must be able to check what they sent); a long one shows a bounded
/// head plus a count of what is hidden, so a 5 MB paste cannot scroll the turn off screen.
const PASTE_PREVIEW_MAX_LINES: usize = 20;

/// #740: how many CHARACTERS of the preview the transcript shows before truncating. A line bound
/// alone is not a bound: a single-line paste (base64, a minified blob, one log line) has ONE line,
/// passes the line gate whole, and floods the viewport until the turn's own attribution row scrolls
/// off it — which reads as "no turn was rendered".
const PASTE_PREVIEW_MAX_CHARS: usize = 400;

/// How many lines a normalised paste holds — always at least one, so an empty paste is never
/// announced as `0 lines`.
fn paste_line_count(blob: &str) -> usize {
    blob.lines().count().max(1)
}

/// A paste's size in the operator's own units (#740): `37 B`, `2.1 KB`, `1.3 MB`.
fn paste_size_label(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let n = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if n < KIB * KIB {
        format!("{:.1} KB", n / KIB)
    } else {
        format!("{:.1} MB", n / (KIB * KIB))
    }
}

/// One blob's transcript preview (#740): the whole text when it is short enough to read, else a
/// bounded head and a count of the lines held back. The count is what makes the truncation honest —
/// the operator can see that more was sent than is on screen.
fn paste_preview(blob: &str) -> String {
    let lines: Vec<&str> = blob.lines().collect();
    if lines.len() <= PASTE_PREVIEW_MAX_LINES && blob.chars().count() <= PASTE_PREVIEW_MAX_CHARS {
        return blob.to_string();
    }
    let head = lines
        .iter()
        .take(PASTE_PREVIEW_MAX_LINES)
        .copied()
        .collect::<Vec<&str>>()
        .join("\n");
    // Bound CHARACTERS as well as lines. A single-line 8000 B paste has ONE line, so the line gate
    // passed it whole; it then flooded ~100 rows and scrolled the turn's own `operator@jack \u{276f} `
    // attribution row out of the viewport, which reads as "no turn was rendered" (gate120).
    let shown: String = head.chars().take(PASTE_PREVIEW_MAX_CHARS).collect();
    let hidden_lines = lines.len().saturating_sub(PASTE_PREVIEW_MAX_LINES);
    let hidden_chars = head.chars().count().saturating_sub(PASTE_PREVIEW_MAX_CHARS);
    let trailer = match (hidden_lines, hidden_chars) {
        (0, c) => format!("\u{2026} (+{c} more chars sent)"),
        (l, 0) => format!("\u{2026} (+{l} more lines sent)"),
        (l, c) => format!("\u{2026} (+{l} more lines, {c} more chars sent)"),
    };
    format!("{shown}\n{trailer}")
}

/// Expand every placeholder in `text` to a **bounded** preview for the TRANSCRIPT (#740).
///
/// This is deliberately NOT [`expand_pastes`]: that one restores the whole blob because the MODEL
/// must receive the real content. The transcript shows the operator what they pasted in a size they
/// can actually read, so the same placeholder resolves to [`paste_preview`] here. A dangling id is
/// left verbatim, exactly as [`expand_pastes`] does, so a hand-edited placeholder is never a panic.
fn expand_pastes_for_transcript(text: &str, store: &HashMap<u32, String>) -> String {
    const PREFIX: &str = "[pasted #";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PREFIX) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match parse_paste_placeholder(tail) {
            Some((id, len)) => {
                match store.get(&id) {
                    Some(blob) => out.push_str(&paste_preview(blob)),
                    None => out.push_str(&tail[..len]), // dangling id: keep placeholder as typed
                }
                rest = &tail[len..];
            }
            None => {
                out.push_str(PREFIX);
                rest = &tail[PREFIX.len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The composer placeholder a stored paste leaves behind (**T-15**, #740): the blob id, how many
/// lines it holds and how big it is — the two figures the operator checks before sending.
fn paste_placeholder(id: u32, blob: &str) -> String {
    format!(
        "[pasted #{id}: {} lines, {}] ",
        paste_line_count(blob),
        paste_size_label(blob.len())
    )
}

/// #850 (LOW 3): does `text` still name `label` as a WHOLE label?
///
/// A bare `contains` was the rule before, and it is wrong twice over:
///
/// * a paste blob stored in the prompt can quote `[Image #1]` in its own body, so deleting the
///   label from the composer still left the image attached — it came back out of the blob;
/// * `[Image #1]` is a prefix of `[Image #10]`, so deleting the tenth image left the first one
///   attachable off the tenth's label.
///
/// Both are settled by requiring the label to start a word and end one: the character before it
/// must not be label-ish (so `[` directly before rules out a nested `[Image #11]`) and the
/// character after must not be a digit or `]`.
fn names_label(text: &str, label: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find(label) {
        let start = from + at;
        let end = start + label.len();
        let before_ok = !matches!(
            text[..start].chars().next_back(),
            Some(c) if c == '[' || c.is_ascii_digit()
        );
        let after_ok =
            !matches!(text[end..].chars().next(), Some(c) if c.is_ascii_digit() || c == ']');
        if before_ok && after_ok {
            return true;
        }
        from = start + label.len().max(1);
    }
    false
}

/// #850 (854.md F2): what a QUEUED prompt may carry, and the labels of those refused.
///
/// The composer's own copy is cleared at submit, but a queued prompt lives until the running turn
/// ends, so every paste made mid-turn is a second in-memory copy held for that whole time. Past the
/// count or the byte total the image is refused rather than queued.
///
/// The refused LABELS come back rather than a count (854.md F2), and the caller writes them into
/// the prompt text as omission markers. A bare count was not enough: the `[Image #N]` label alone
/// does not say the picture is missing, so the model answered as though it had seen one, and the
/// record — written a turn later, having never seen these blocks — replayed that label over
/// nothing on `--resume`. Marked in the text, the one string reaches the model AND the record.
fn bound_queued_images(
    images: &[jack_tui::ComposerImage],
) -> (Vec<jack_core::QueuedImage>, Vec<String>) {
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    let mut refused: Vec<String> = Vec::new();
    for image in images {
        let fits =
            kept.len() < QUEUED_IMAGE_MAX_COUNT && bytes + image.bytes <= QUEUED_IMAGE_MAX_BYTES;
        if fits {
            bytes += image.bytes;
            kept.push(jack_core::QueuedImage {
                label: image.label.clone(),
                data: image.data.clone(),
                media_type: image.media_type.clone(),
                bytes: image.bytes,
            });
        } else {
            refused.push(image.label.clone());
        }
    }
    (kept, refused)
}

/// #718: how long the input loop waits for a key before it re-checks the terminal.
///
/// MEASURED, on the fleet host pty harness, with a 2300-byte literal `send-text` brief: the reader
/// consumes exactly ONE of crossterm's 1024-byte tty chunks (the composer freezes at 1023 chars)
/// and then stops, although the remaining bytes are still queued on the terminal — a single further
/// byte from the writer resumes it and unlocks exactly one more chunk. That is a missed wakeup, not
/// lost data: `Session::send` writes every byte (measured: 2300 of 2300 in 15 µs, zero short
/// writes) and the tail is genuinely there. Blocking in `event::read()` inherits the stall, so the
/// loop POLLS with this tick instead: every tick re-tests the descriptor from scratch, so a wakeup
/// that crossterm's internal parser state swallowed cannot park the loop indefinitely. The Enter
/// that follows a burst is then read within one tick.
///
/// It also settles a deferred repaint: a tick with no input means the burst is over, so the
/// composer is repainted ONCE with its finished text.
///
/// Why the repaint is deferred at all: a `herdr pane send-text` brief reaches the key reader as ONE
/// `Event::Key` per byte, and every one repainted the whole composer and re-ran the completion
/// matcher (~5.3 ms per character measured), so a 2.3 kB brief cost ~12 s of CPU and pushed a full
/// composer frame per byte at the terminal. A burst now repaints ONCE, when input goes quiet.
/// Typing is unaffected: a key is followed by silence, so its repaint lands one tick later.
///
/// **The poll timeout must be non-zero.** `crossterm::event::poll(Duration::ZERO)` looks like the
/// obvious "is more input buffered?" test but answers `false` unconditionally — its own loop is
/// `while leftover().map_or(true, |t| !t.is_zero())`, never entered at zero — so a gate written as
/// `if due || !poll(ZERO)` repaints on EVERY key and coalesces nothing.
const INPUT_TICK: std::time::Duration = std::time::Duration::from_millis(50);

/// How long two `Esc` presses may be apart and still count as the **double-Esc clear** (**T-16**,
/// spec §3.5: "Esc twice quickly"). A modest window — the two presses are deliberate, so it need
/// not be as wide as [`CTRL_C_EXIT_WINDOW`]. Used only in the key reader.
const ESC_CLEAR_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// #468: how often an idle interactive lead polls its own team inbox file. A DIFFERENT Jack
/// process (a worker's `SendMessage`) writes that file, so no in-process notify can be
/// authoritative; the poll is the only cross-process wake. Kept short enough that a worker's
/// message reaches the idle lead promptly, long enough that an idle REPL is not busy-looping.
const TEAM_INBOX_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// #555: the rate the LIVE tick repaints at — the one number that bounds main-thread repaint cost
/// for the whole duration of a model wait.
///
/// The symbolized capture of a live session put 53.2% of the main `jack` thread's stacks under
/// `ratatui::…::Terminal::draw`/`flush` and 57.6% under the interactive loop, i.e. the cost is the
/// FRAME — not the async runtime (tokio-rt-worker 98.6% parked) and not a busy loop. Every wake
/// buys a full-screen `Buffer::diff`, a full-screen pane-cache blit and the terminal write, so the
/// wake rate is the lever. The 60 Hz ticker (`16_667us`) that #766 added for the spinner's colour
/// fade drove it at 60 fps for a model wait that moves only three cells.
///
/// A ticker fire is only an *animation* frame between events, and the motion it carries is:
///   * the spinner's glyph step, which is 120 ms (`status.rs::Spinner::frame`) — sampled here at
///     ~30 fps, still about 3.6 frames per step, so the step is never missed; and
///   * the footer marquee, whose hold and pace are ALREADY calibrated in frames of the 30 fps
///     animation (`MARQUEE_HOLD_FRAMES`, `MARQUEE_FRAMES_PER_COLUMN`).
///
/// So 30 fps is the rate this codebase already refers its motion to, and #555 puts the ticker on
/// it. The measured ceiling an identical-frame skip could reach was ~35% (the shade eases on the
/// fractional remainder, so the spinner changes its `(glyph, shade)` triple on 65% of 16 ms ticks) —
/// cutting the PAINT RATE is the lever that actually halves the work. A held streamed frame
/// (`stream_pending`) is still flushed by its own `ui.tick()`.
const LIVE_TICK: std::time::Duration = std::time::Duration::from_micros(33_333);

/// #133: how often the idle loop repaints while the footer chip has background dots to animate.
///
/// The idle poll is 500 ms, which is four glyph steps of the 120 ms spinner — dots repainted only
/// there would visibly stutter. This is the same cadence the in-turn ticker runs at (#766, #555),
/// so the chip's dots and the main spinner step together rather than against each other. It is
/// ARMED only while a shell or sub-agent runs, so an idle session with nothing in the background
/// still wakes on the 500 ms poll alone.
const CHIP_ANIM_TICK: std::time::Duration = LIVE_TICK;

/// #551: how long a question dialog may sit unanswered in an UNATTENDED session before it is
/// resolved as declined. This is defence in depth, not the fix — the fix is that an unattended
/// session is never given an asker at all, so no dialog opens for one. It covers the path this
/// code does not yet know about: if a question is ever parked while the session is unattended,
/// the turn is released into the plain-text path instead of waiting indefinitely.
///
/// The number and its owner, as the issue requires: five minutes, chosen here by the lane that
/// implemented #551. It is long enough that it can only fire when nobody set the session up as
/// attended, and short enough that a blocked lane is noticed inside one working step rather than
/// hours later. An ATTENDED session has no deadline at all — timing out a human mid-thought would
/// be the opposite defect.
const UNATTENDED_ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// #757: which surface raised the session picker. The two share one overlay
/// (`TuiUi::render_session` / `render_resume_session`) and one `SessionChoice`, so this is the
/// only thing that can tell a dismissal of one from a dismissal of the other.
#[cfg(feature = "tui")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerSurface {
    /// `/takeover session` (or a bare `/takeover`) — Enter imports the row.
    Takeover,
    /// `/resume` (or `jack --resume`) — Enter resumes into the row.
    Resume,
}

/// #551: is this session unattended — a fleet lane, with nobody at a keystroke?
///
/// The signal is the `--name` the launch was given, not a guess about what the terminal is. A
/// lane is launched with `--name <lane>` (measured on this machine: `jack-core`, `jack-spec`,
/// `jack-lane`, `jack-archit…` all carry it), and it satisfies "this is the interactive driver"
/// while failing "a human will answer". Only the flag separates those two, which is why the
/// decision is made here and not from `isatty`.
///
/// An ordinary attended launch passes no `--name` and is therefore NOT unattended: it keeps its
/// dialog, exactly as before. A `--name` an operator sets for their own attended session is
/// treated as unattended too, which is the safe direction — the turn gets a plain-text refusal
/// rather than parking forever.
fn is_unattended(name: Option<&str>) -> bool {
    name.is_some()
}

/// #551: the asker to install for a launch — the whole decision, in one testable place.
///
/// `None` for an unattended lane, so `AskUserQuestion` takes the path it already takes on `-p` and
/// headless: the tool refuses with the direction to decide from what it has or say what it needs,
/// and the lane's own message carries the question. Nothing waits, because there is no sender left
/// alive to park a dialog on — the structural guarantee is stronger than any wall-clock timeout,
/// which is why no timeout number is invented here.
///
/// `Some` for an attended launch: the same single asker instance bound to the question channel the
/// driver loop services, byte-for-byte as before.
fn asker_for(
    name: Option<&str>,
    questions: tokio::sync::mpsc::UnboundedSender<QuestionRequest>,
) -> Option<jack_tools::Interviewer> {
    if is_unattended(name) {
        return None;
    }
    Some(Arc::new(UiAsker { questions }))
}

/// #468: pull unread team inbox entries into the queued-prompt channel. A hit becomes ONE queued
/// prompt — a single autonomous turn over the batch — framed by [`jack_core::render_inbox_for_turn`]
/// (the bodies are untrusted peer data). A read error is reported but never fatal: the poll simply
/// retries on the next tick.
fn drain_team_inbox_into_queue(inbox: &jack_core::TeamInbox, queue: &jack_core::PromptQueue) {
    match inbox.take_unread(jack_core::DEFAULT_TEAM, jack_core::DEFAULT_SENDER) {
        Ok(entries) if entries.is_empty() => {}
        Ok(entries) => {
            let text = jack_core::render_inbox_for_turn(&entries);
            // #400: another agent wrote this — tag it so the peek cannot deliver it as the
            // operator's own ask.
            queue.enqueue(jack_core::QueuedPrompt::team_inbox(text));
        }
        Err(err) => eprintln!("error: team inbox: {err}"),
    }
}

/// #349: the schedule-store error, rate-limited so a persistent failure cannot flood the screen.
///
/// The tick retries the store on every pass and the pass is [`TEAM_INBOX_POLL`] (500 ms), so a
/// store that could not be locked — or could not be read — reported its error on EVERY pass: the
/// operator's `-!- error: schedule:` screen flood. The error is shown once per backoff window now,
/// the window doubling while the failure persists (30 s, 60 s, 120 s … to a 10 minute ceiling, so a
/// store wedged for an hour still says so rather than going quiet), and the FIRST failing pass is
/// shown at once — the operator learns of the fault on the tick it starts, not after a window.
///
/// The first window is deliberately well above the 500 ms tick: the operator needs to see the
/// fault once, promptly, and then once per window — not a screen of it.
///
/// A successful pass clears the whole state, so a store that recovers and fails again reports at
/// once rather than waiting out a window earned by the earlier illness.
#[derive(Debug, Default)]
struct ScheduleErrorBackoff {
    /// The window the last notice was drawn in, milliseconds; zero before the first error.
    window_ms: u64,
    /// The monotonic instant the last notice was drawn, `None` before the first error.
    last_notice: Option<std::time::Instant>,
    /// Failing ticks folded since the last notice, so the debug record can name the whole run.
    folded: u64,
}

impl ScheduleErrorBackoff {
    /// The first window: short enough that the next report is prompt once a fault persists.
    const FIRST_WINDOW_MS: u64 = 30_000;
    /// The ceiling, so a wedged store still reports periodically instead of going silent.
    const MAX_WINDOW_MS: u64 = 600_000;

    /// Record one failing tick. `Some(folded)` answers that a notice is DUE on this tick, naming
    /// how many failing ticks were folded since the last one; `None` keeps this tick off the
    /// screen.
    fn error_tick(&mut self, now: std::time::Instant) -> Option<u64> {
        // The first failure: shown at once, and it earns the first window.
        let elapsed = self.last_notice.map(|last| now.duration_since(last));
        match elapsed {
            None => {
                self.last_notice = Some(now);
                self.window_ms = Self::FIRST_WINDOW_MS;
                let folded = std::mem::take(&mut self.folded);
                Some(folded)
            }
            Some(elapsed) => {
                if elapsed >= std::time::Duration::from_millis(self.window_ms) {
                    self.last_notice = Some(now);
                    // The window doubles only once it has been served, so the second report is
                    // 30 s after the first, the third 60 s after that, and so on.
                    self.window_ms = self.window_ms.saturating_mul(2).min(Self::MAX_WINDOW_MS);
                    let folded = std::mem::take(&mut self.folded);
                    Some(folded)
                } else {
                    self.folded = self.folded.saturating_add(1);
                    None
                }
            }
        }
    }

    /// A successful pass: forget the window and the folded count, so the next failure is news.
    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// #626: fire the schedules that are due into the queued-prompt channel.
///
/// This is where a promise stops being a promise: the tick calls the store's pure `fire`, and every
/// row it hands back becomes ONE queued prompt — a single autonomous turn over the batch, exactly
/// as [`drain_team_inbox_into_queue`] does for an inbox. A queued prompt is picked up at the top of
/// the loop, so the idle session wakes and runs the turn.
///
/// The tick only runs while the REPL is idle, so a schedule that comes due mid-turn is NOT skipped:
/// `fire` leaves `next_fire_ms` where it was until a pass actually consumes it, and the next idle
/// tick fires it then. A read or lock error is reported but never fatal — the poll retries.
///
/// #820: the pass is gated on `session`, so only THIS lane's rows fire. A row due under another
/// lane is left untouched and reported by name instead — held, not stolen, so its owner's next idle
/// tick still finds it due and runs it as the owner's turn in the owner's project.
///
/// #819: two things are drawn BESIDES the queued turn, because a schedule firing was otherwise
/// silent — the row simply appeared in the queue and the honest answer to "did it ever fire?" was a
/// guess. Each firing gets one settled notice, and the session's armed count is republished so the
/// footer cell falls as the timer is consumed.
///
/// The count is read from the store on EVERY pass rather than moved by each caller: arming happens
/// in a model turn, firing here and cancelling in a slash command, so the tick is the one place all
/// three pass through. It is emitted only when it CHANGES, so an idle second costs a read and no
/// frame.
// #349: the tick now carries its own error-backoff state and the notice emitter alongside the
// six arguments it already had. Each is a distinct piece of per-session state the caller owns, so
// grouping them into a context struct would only move the argument list one layer down.
#[allow(clippy::too_many_arguments)]
async fn fire_due_schedules<B: Backend + Send>(
    config_home: &std::path::Path,
    queue: &jack_core::PromptQueue,
    session: &str,
    ui: &TuiUi<B>,
    armed: &std::sync::atomic::AtomicUsize,
    announced: &std::sync::Mutex<Vec<String>>,
    backoff: &mut ScheduleErrorBackoff,
    // #349: the emitter is a parameter so a test can count the notices through a closure instead
    // of the process-wide, first-wins `notice_sink` slot (which a sibling test may have filled);
    // the production caller passes [`crate::notice_sink::emit`], the same house seam as
    // `sage::warn_domain_refusal_once_with`.
    emit: &dyn Fn(&str),
) {
    match jack_tools::schedule_store::fire_owned(
        config_home,
        jack_tools::schedule_store::now_ms(),
        Some(session),
    ) {
        Ok(fired) if fired.due.is_empty() && fired.held.is_empty() => {
            // #349: a good pass forgets the backoff — the next failure is news again, reported at
            // once rather than being held behind a window earned by an earlier illness.
            backoff.clear();
        }
        Ok(fired) => {
            backoff.clear();
            if !fired.due.is_empty() {
                let text = fired
                    .due
                    .iter()
                    .map(|due| due.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                for due in &fired.due {
                    // One row per firing, under the schedule's own id: the operator sees that the
                    // timer ran even if the turn it caused is still queued behind their draft.
                    ui.emit(UiEvent::Notice {
                        level: jack_tui::NoticeLevel::Info,
                        message: format!("schedule {} fired{}", due.id, due_suffix(due)),
                    })
                    .await;
                }
                // #400: stored model-authored text fired on a timer — tag it as a schedule so it
                // can never be adopted as the operator's ask.
                queue.enqueue(jack_core::QueuedPrompt::schedule(text));
            }
            // #820: a row that came due but belongs to another lane said nothing above — this
            // session cannot fire it, so the operator is told it is waiting rather than watching a
            // timer that never runs. A held row STAYS due, so it comes back on every tick; the
            // notice is therefore drawn once per row, and the announced set is the held set, which
            // lets a row announce again only after it has left and come back.
            // The wording is built UNDER the lock and the awaits happen after it drops: a
            // `std::sync` guard held across an `emit` is what clippy flags, and the set only has to
            // be read and rewritten, never awaited on.
            let fresh: Vec<String> = {
                let mut said = announced.lock_ok();
                let fresh: Vec<String> = fired
                    .held
                    .iter()
                    .filter(|held| !said.contains(&held.id))
                    .map(|held| {
                        format!(
                            "schedule {} held — owner {} is not running ({})",
                            held.id,
                            held_owner(held),
                            held.prompt.trim().lines().next().unwrap_or("")
                        )
                    })
                    .collect();
                *said = fired.held.iter().map(|held| held.id.clone()).collect();
                fresh
            };
            for message in fresh {
                ui.emit(UiEvent::Notice {
                    level: jack_tui::NoticeLevel::Info,
                    message,
                })
                .await;
            }
            publish_armed_schedules(armed, fired.remaining, ui).await;
        }
        Err(err) => {
            // #349: one notice per backoff window, not one per tick. The tick runs every
            // `TEAM_INBOX_POLL` (500 ms), so a store that stays locked used to print `-!- error:
            // schedule:` twice a second until it freed — the reported screen flood. The message
            // wording the operator saw is unchanged; only its cadence is.
            //
            // The error is written to the debug sink on EVERY failing tick, whatever the screen
            // shows, so `~/.jack/debug/jack-*.txt` carries the whole failure rather than only the
            // ticks that happened to earn a notice (an `eprintln!` under the TUI only became a
            // notice through `stderr_capture`, and was invisible in the debug log).
            jack_provider::debug::log(&format!("schedule-tick error: {err}"));
            if let Some(folded) = backoff.error_tick(std::time::Instant::now()) {
                let line = if folded == 0 {
                    format!("error: schedule: {err}")
                } else {
                    format!("error: schedule: {err} ({folded} more failing ticks)")
                };
                emit(&line);
            }
        }
    }
}

/// The label for the lane a held row waits for: the project name, else the head of the session id,
/// else a plain "unknown" for an ownerless legacy record.
fn held_owner(schedule: &jack_tools::schedule_store::Schedule) -> String {
    let Some(session) = schedule.owner_session.as_deref() else {
        return "none recorded".to_string();
    };
    match schedule.owner_cwd.as_deref() {
        Some(cwd) => jack_tools::schedule_store::Owner {
            session: session.to_string(),
            cwd: cwd.to_string(),
        }
        .label(),
        None => session.chars().take(8).collect(),
    }
}

/// `" (last fire)"` for a row that went with this firing, and nothing otherwise.
fn due_suffix(due: &jack_tools::schedule_store::Due) -> &'static str {
    if due.last {
        " (last fire)"
    } else {
        ""
    }
}

/// #819: push the session's armed-schedule count when it differs from the last one pushed, so the
/// footer cell tracks arm/fire/cancel without any of the three having to know about the bar.
async fn publish_armed_schedules<B: Backend + Send>(
    last: &std::sync::atomic::AtomicUsize,
    now: usize,
    ui: &TuiUi<B>,
) {
    if last.swap(now, std::sync::atomic::Ordering::Relaxed) != now {
        ui.emit(UiEvent::SchedulesChanged { count: now }).await;
    }
}

/// #552: wait for a relay burst to go quiet, with a ceiling on the TOTAL wait.
///
/// The quiet window restarts whenever another report lands, so a burst of reports is relayed as
/// ONE autonomous turn instead of one turn per arrival — that is what `quiet` buys and it is
/// unchanged here. Restarting *alone*, though, has no upper bound: `wake` is the session's one
/// `report_wake`, and the task registry's `on_change` fires that same `Notify` for background-task
/// state changes that are NOT report deposits (a child's tool round, a spawn, a join). A steady
/// stream of those restarts the window before it can elapse, so the relay is postponed for as long
/// as the stream lasts — a finished monitor's report then waits for the user to type, which is the
/// "an idle lane sat until nudged" shape this issue reports.
///
/// This bounds the wait. A burst still coalesces up to `ceiling`; past it the relay proceeds, so
/// the delay between a terminal monitor event and the turn it causes is a number rather than
/// "usually short". A report landing after the ceiling is not lost — it is a later arrival, which
/// already earned its own turn by the rule above.
async fn settle_relay_burst(
    wake: &tokio::sync::Notify,
    quiet: std::time::Duration,
    ceiling: std::time::Duration,
) {
    let deadline = tokio::time::Instant::now() + ceiling;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return;
        }
        // Sleep the quiet window, shortened so the ceiling is never overshot. Whichever elapses
        // ends the coalescing: the quiet window because the burst settled, the shortened one
        // because the ceiling is reached.
        let window = quiet.min(deadline - now);
        tokio::select! {
            _ = tokio::time::sleep(window) => return,
            _ = wake.notified() => {}
        }
    }
}

/// #497: the character cap on a prompt preview written to the `--debug` sink.
///
/// A preview is a legibility aid, never the record: the line's `chars=` field carries the truth
/// about size. Sixty keeps a short prompt readable in one greppable row and bounds what a single
/// submit can add to the log.
const INPUT_PREVIEW_CAP: usize = 60;

/// #497: a prompt preview that is safe to write to the `--debug` sink.
///
/// Bounded to [`INPUT_PREVIEW_CAP`] characters and masked wherever the text looks like something
/// the log must not carry: a credential shape (through `jack_core::redact::redact_for_log`), or a
/// token that looks like an address, a URL or a dotted hostname. Over-masking is deliberate — the
/// log is a file the operator, and any log shipper, can read, and a preview that loses a word of
/// legibility costs far less than a LAN address or a token in a report.
///
/// **Declared limit:** a bare hostname with no dot (`mybox`) is indistinguishable from an ordinary
/// word and is not masked; a secret carrying no recognizable shape is not masked either. The
/// caller logs the character count regardless, so the line is still complete when the preview is
/// useless.
fn input_preview(text: &str) -> String {
    let scrubbed = jack_core::redact::redact_for_log(text);
    let masked: Vec<String> = scrubbed
        .split_whitespace()
        .map(|token| {
            if looks_like_network(token) {
                "[REDACTED]".to_string()
            } else {
                token.to_string()
            }
        })
        .collect();
    let joined = masked.join(" ");
    let mut out: String = joined
        .chars()
        .take(INPUT_PREVIEW_CAP.saturating_sub(1))
        .collect();
    if joined.chars().count() > INPUT_PREVIEW_CAP {
        out.push('\u{2026}');
    }
    out
}

/// #497: whether a token looks like an address, a URL or a hostname — anything a prompt preview
/// must not put in a debug log.
///
/// The bias is toward masking: a false positive costs a word of a preview, a false negative puts
/// a LAN address or an internal hostname in a file that outlives the session.
fn looks_like_network(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| {
        matches!(
            c,
            ',' | '.' | ';' | ':' | ')' | '(' | '"' | '\'' | '!' | '?' | ']' | '['
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    // A URL, or `user@host`.
    if trimmed.contains("://") || trimmed.contains('@') {
        return true;
    }
    // An IPv4-ish dotted quad: four non-empty dot-separated numeric groups.
    let groups: Vec<&str> = trimmed.split('.').collect();
    if groups.len() == 4
        && groups
            .iter()
            .all(|g| !g.is_empty() && g.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    // An IPv6-ish literal: two or more colons and nothing but hex digits, dots and colons.
    if trimmed.matches(':').count() >= 2
        && trimmed
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
    {
        return true;
    }
    // A dotted hostname (`box.internal`, `api.example.com`). A path (`src/main.rs`) carries a
    // separator and is left alone.
    if !trimmed.contains('/') && trimmed.contains('.') {
        return trimmed.rsplit_once('.').is_some_and(|(_, last)| {
            last.len() >= 2 && last.chars().all(|c| c.is_ascii_alphabetic())
        });
    }
    false
}

/// #497: the `preview=` field of an input-path debug line.
///
/// Quoted so a reader (and a test) can see exactly what was previewed; `<empty>` when the prompt
/// had no text, so the field is never a dangling `=`.
fn preview_field(text: &str) -> String {
    let preview = input_preview(text);
    if preview.is_empty() {
        "<empty>".to_string()
    } else {
        format!("\"{preview}\"")
    }
}

/// #497: the `--debug` line for one `InputEvent::Submit`, naming the path it took.
///
/// `path` is `turn` when the submit opened a turn and `queued` when it was deposited on the queue
/// mid-turn. That is the first fact a "lost brief" report needs: did the prompt arrive at all, and
/// where did it go?
fn input_submit_line(path: &str, turn: u64, text: &str) -> String {
    format!(
        "input-submit: path={path} turn={turn} chars={} preview={}",
        text.chars().count(),
        preview_field(text)
    )
}

/// #497: the `--debug` line for the mid-turn queue push — the prompt is on `queued_prompts` with
/// this `seq`, so the drain line can be paired with it by seq.
///
/// No preview: the submit line that preceded it already carries the screened text.
fn input_queue_push_line(seq: u64, turn: u64, chars: usize, pending: usize) -> String {
    format!("input-queue-push: seq={seq} turn={turn} chars={chars} pending={pending}")
}

/// #497: the `--debug` line for the drain/promote — which turn carries the queued prompt(s).
///
/// Emitted where the turn number is known (`promote_seqs` at the turn start), so the `turn=` here
/// is the turn that actually carried the brief. A drained `/slash` or `!shell` line is handled by
/// the intercept before a turn opens and is therefore not carried by any turn.
fn input_drain_line(turn: u64, seqs: &[u64], text: &str) -> String {
    let joined = seqs
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "input-drain: turn={turn} count={} seqs=[{joined}] chars={} preview={}",
        seqs.len(),
        text.chars().count(),
        preview_field(text)
    )
}

/// #497: the `--debug` line for a discard — a prompt folded into a turn whose delivered mark is
/// now forgotten (`clear_delivered`) or dropped (`discard_delivered`).
///
/// `arm` names the branch that discarded it (`cancelled`, `empty-reply`, `settled`, `error`) and
/// `call` names the queue operation, so a lost brief can be attributed from the log alone.
fn input_discard_line(turn: u64, arm: &str, call: &str, queued: usize) -> String {
    format!("input-discard: turn={turn} arm={arm} call={call} queued={queued}")
}

/// #809: does this line name a command the submit-site intercept will RUN, rather than prose the
/// model has to read?
///
/// The answer decides whether a prompt typed into a BUSY session is marked
/// [`jack_core::QueuedPrompt::command`], which keeps it out of the mid-turn fold so it survives to
/// the intercept. It resolves through the SAME registry the intercept uses, so the two cannot
/// disagree about what a command is:
///
///  - a built-in or one of its IRC aliases (`#866`) — the intercept's `is_builtin`;
///  - a `--plugin-dir` command on its NAMESPACED spelling (`#535`) — the intercept's resolver.
///
/// A name that resolves to a skill ALONE is deliberately not a command: the intercept does not
/// handle it either, and falls through to the model as the skill invocation. `//text` is literal
/// model text (`§3.3`), and a lone `/` is prose, so neither is marked.
fn names_known_command(
    text: &str,
    plugin_commands: &[crate::plugin_cmd::PluginCommandDef],
) -> bool {
    let trimmed = text.trim_start();
    let Some(cmd) = trimmed.strip_prefix('/') else {
        return false;
    };
    // `//text` escapes a literal slash — never a lookup.
    if cmd.starts_with('/') {
        return false;
    }
    let word = cmd.split_whitespace().next().unwrap_or("");
    if word.is_empty() {
        return false;
    }
    let coded =
        jack_tui::slash_menu::canonical(word).map_or(word, |name| name.trim_start_matches('/'));
    crate::slash::interactive_builtins().any(|name| name == word || name == coded)
        || crate::slash::resolve_plugin_command(text, plugin_commands, true).is_some()
}

/// #469: pick the queued prompts the next turn consumes. Two or more **plain** operator prompts
/// already waiting are delivered as ONE combined brief, in order and with each message marked — the
/// operator typed them quickly and expects a single answer, not one turn per keystroke. A single
/// prompt, or a batch that contains a `/slash` or `!shell` line, takes only the oldest: a command
/// must reach the submit-site intercept on its own, exactly as before, so it is never welded into a
/// model brief. `None` when nothing is queued.
/// #400: a burst coalesces only when EVERY waiting prompt has the SAME origin as the oldest one.
/// Welding a team-inbox or schedule body into the operator's brief would give that text the
/// operator's `is_meta: false` user turn and make it the live ask, which is the whole exposure
/// #400 closes. Differing origins fall through to the oldest-first single-prompt path, so each
/// origin reaches the turn-start seam on its own and gets its own `is_meta`.
///
/// #803 review H3(a): only prompts **no agent has delivered** are candidates. A steer a child
/// already folded into a live turn was drawn on the grid by that child; taking it here as well
/// would run its own turn and draw it a second time. A delivered prompt stays queued until the
/// settle decides, so the selection — not the queue — is what has to skip it.
fn take_queued_turn(
    queued: &jack_core::PromptQueue,
) -> Option<(String, Vec<jack_core::QueuedPrompt>)> {
    let pending = queued.peek_undelivered();
    let is_plain = |prompt: &jack_core::QueuedPrompt| {
        !matches!(
            prompt.text.trim_start().chars().next(),
            Some('!') | Some('/')
        )
    };
    let first_origin = pending.first().map(|p| p.origin);
    if pending.len() > 1
        && pending.iter().all(is_plain)
        && pending.iter().all(|p| Some(p.origin) == first_origin)
    {
        let taken = queued.take_undelivered_any();
        let texts: Vec<String> = taken.iter().map(|p| p.text.clone()).collect();
        Some((jack_core::coalesce_user_prompts(&texts), taken))
    } else {
        // #891: the taken prompt comes back whole, not just its text — the turn start needs its
        // `seq` to turn the pending row it already drew into the real user row.
        queued
            .take_oldest_undelivered()
            .map(|prompt| (prompt.text.clone(), vec![prompt]))
    }
}

/// Expand every `[pasted #<id>, <N> lines]` placeholder in `text` back to its stored blob, so the
/// **request** carries the real content (T-15, spec §3.4). A well-formed placeholder whose id is
/// NOT in `store` (the user edited the number, or deleted the entry) is left **verbatim** — never a
/// panic. Text that merely contains `[pasted #` without a valid tail is also passed through.
///
/// #546: the composer's [`PASTE_INLINE_MAX_CHARS`] gate bounds **what the operator sees**, never
/// what the model receives — this function put the whole blob back, so a 5 MB paste was stored out
/// of band, expanded in full and sent. The expansion is therefore where the payload budget is
/// enforced: a blob over the budget is written to disk and replaced by a marker naming that file,
/// so the excess is never silently dropped and never waits for the provider to reject the request.
fn expand_pastes(text: &str, store: &HashMap<u32, String>) -> String {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let config = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    let spill_dir = jack_config::resolve_config_home(config.as_deref(), &home).join("tool-output");
    expand_pastes_with(
        text,
        store,
        jack_context::payload_budget_from_env(),
        &spill_dir,
    )
}

/// [`expand_pastes`] with the budget and the spill directory injected, so the bound is testable
/// without mutating process-wide environment state (which tests run in parallel would race).
fn expand_pastes_with(
    text: &str,
    store: &HashMap<u32, String>,
    budget: u64,
    spill_dir: &Path,
) -> String {
    const PREFIX: &str = "[pasted #";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PREFIX) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match parse_paste_placeholder(tail) {
            Some((id, len)) => {
                match store.get(&id) {
                    Some(blob) => match bound_paste(blob, budget, spill_dir) {
                        Some(marker) => out.push_str(&marker),
                        None => out.push_str(blob),
                    },
                    None => out.push_str(&tail[..len]), // dangling id: keep placeholder as typed
                }
                rest = &tail[len..];
            }
            None => {
                // `[pasted #` with no valid `, N lines]` tail — emit the prefix and keep scanning
                // past it (the rest is ordinary text).
                out.push_str(PREFIX);
                rest = &tail[PREFIX.len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Bound one expanded paste blob (#546), or `None` when it fits and travels whole.
///
/// The spilled file is **plain text**, so unlike an image it genuinely can be redeemed: `Read`
/// accepts `offset`/`limit` and the blob is not the source `Read` would re-measure against this
/// budget. So `redeemable` is `true`, and the marker may say "use Read on that path".
fn bound_paste(blob: &str, budget: u64, spill_dir: &Path) -> Option<String> {
    let decoded = blob.len() as u64;
    jack_context::excess_over_budget(decoded, budget)?;
    // CONTENT-ADDRESSED, not `paste-<id>.txt`: the paste id is a PER-SESSION counter starting at 0,
    // so two sessions alive at once would both write `paste-0.txt` and the marker would name a file
    // holding another session's bytes. Addressing by content fixes that, and makes the same blob
    // pasted twice resolve to one file instead of two copies.
    let name = format!(
        "paste-{}.txt",
        jack_tools::ContentHash::of(blob.as_bytes()).to_hex()
    );
    let path = spill_dir.join(&name);
    let wrote = jack_context::spill_payload(&path, blob.as_bytes());
    let handle = jack_context::recall_handle(&name);
    let location = format!(
        "{} Recall handle: {handle}",
        jack_context::spill_location(&path, wrote, true)
    );
    Some(jack_context::spill_marker(
        "pasted text",
        decoded,
        budget,
        &location,
    ))
}

/// Every payload marker inside `text`, each cut at its trailer (#546, spec §3 operator side).
///
/// The marker is emitted into the text the model receives, so the operator's notice is a QUOTE of
/// it rather than a second computation of the same size — two arithmetics would drift. A marker
/// whose trailer is missing (should not happen; the constants are emitted together) is dropped
/// rather than quoted to the end of the buffer, so a malformed text cannot paste a whole prompt into
/// a notice row.
fn bounded_markers(text: &str) -> Vec<String> {
    const TAG: &str = jack_context::PAYLOAD_SPILL_TAG;
    const TRAILER: &str = jack_context::PAYLOAD_SPILL_TRAILER;
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(TAG) {
        let tail = &rest[start..];
        let Some(end) = tail.find(TRAILER) else {
            break;
        };
        out.push(tail[..end + TRAILER.len()].to_string());
        rest = &tail[end + TRAILER.len()..];
    }
    out
}

/// One `!` shell command's captured result (T-42, #354): its two streams and how it ended.
///
/// The streams are kept SEPARATE so the model's review turn can label them (`bash-stdout` /
/// `bash-stderr`, #354), while the transcript keeps rendering [`ShellOutcome::combined`] exactly as
/// it always has.
struct ShellOutcome {
    stdout: String,
    stderr: String,
    /// The shell's exit code; `None` when a signal killed it.
    exit: Option<i32>,
    /// True when Ctrl+C (or another signal) stopped the command before it exited cleanly.
    interrupted: bool,
}

impl ShellOutcome {
    /// A clean exit: not interrupted and code 0.
    fn is_success(&self) -> bool {
        !self.interrupted && self.exit == Some(0)
    }

    /// stdout then stderr — what the transcript has always shown for a `!` command — with a
    /// failure never indistinguishable from an empty success: the exit code is appended when the
    /// command did not succeed (the pre-#354 rendering, kept byte-for-byte so the local display
    /// does not change when the review turn is switched off).
    fn combined(&self) -> String {
        let mut text = self.stdout.clone();
        text.push_str(&self.stderr);
        if !self.is_success() {
            text.push_str(&format!("[exit {}]", self.exit.unwrap_or(-1)));
        }
        text
    }
}

/// Run `body` as a shell command in `cwd` — the `!`-prefix shell mode (T-42, spec §9.2, #354),
/// returning its captured streams and exit status. Jack's **own** local execution: without the
/// review turn the model never sees the command or its output. A command that cannot be spawned
/// (no `sh`, a bad cwd) is `Err`. A non-zero exit is NOT an `Err` — the output is still what the
/// user asked to see, with the code appended by [`ShellOutcome::combined`].
fn run_shell(body: &str, cwd: &Path) -> Result<ShellOutcome, String> {
    // #363: the `!` shell must not hold Jack's controlling terminal. `.output()` pipes stdio, but
    // a child with the controlling tty can still `open("/dev/tty")` and take the alternate screen
    // or the line discipline away from the TUI, so start it in its own session (`setsid`).
    // Async-signal-safe, child-only.
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(body).current_dir(cwd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe,
        // which is what the between-fork-and-exec contract requires.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let out = command.output().map_err(|err| format!("shell: {err}"))?;
    let exit = out.status.code();
    // A signal-killed child has no exit code; a shell that caught SIGINT reports 130. Both are
    // an interrupted command, and #354 reviews them marked as such rather than as a failure.
    let interrupted = exit.is_none() || exit == Some(130);
    Ok(ShellOutcome {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        exit,
        interrupted,
    })
}

/// `JACK_BANG_REVIEW` (#354): ON by default. When enabled, a `!` command's result is handed to the
/// model for ONE review turn that explains it and offers the next step as a question. An explicit
/// falsy value (`0`, `false`, `no`, `off`, `disabled`, or empty) restores the local-only behaviour:
/// run, show, nothing to the model.
const BANG_REVIEW_SWITCH: &str = "JACK_BANG_REVIEW";

/// Whether the `!`-command review turn is on (#354) — resolved from [`BANG_REVIEW_SWITCH`], ON by
/// default.
fn bang_review_enabled() -> bool {
    bang_review_from(std::env::var(BANG_REVIEW_SWITCH).ok().as_deref())
}

/// The value half of [`bang_review_enabled`], split out so the resolution is testable without
/// mutating the process environment.
fn bang_review_from(value: Option<&str>) -> bool {
    match value {
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off" | "disabled"
        ),
        None => true,
    }
}

/// Bound one captured `!` stream for the model (#354): keep the HEAD and the TAIL, and put a size
/// marker in the middle saying how much was cut. The bytes kept are split evenly between the two
/// ends, and both cuts snap to a UTF-8 char boundary so the marker never splits a character.
fn bound_bash_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;
    let mut head_end = head_budget;
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - tail_budget;
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start.saturating_sub(head_end);
    let lines = text[head_end..tail_start].lines().count();
    format!(
        "{}\n[... {omitted} bytes ({lines} lines) omitted ...]\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// Neutralise any tag delimiter in text that is embedded INSIDE one of the review prompt's tagged
/// blocks (#486). The embedded command and output are operator-visible bytes, not model-authored,
/// but they are not model-safe either: a `!curl <url>` or `!cat <file>` can print a literal
/// `</bash-stdout>`, which would close the block early and let the rest of the output pose as
/// prompt text OUTSIDE the tag. Escaping `<` and `>` as the HTML entities keeps every delimiter
/// inert while the bytes stay readable to the model.
fn neutralise_tag_delimiters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            // #486 part 2: `&` is escaped first (in the same single pass) so a literal
            // `&lt;/bash-stdout&gt;` printed by the command cannot collide with our own escape
            // and decode back into a delimiter.
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

// #547: the `!` review used to be a FOREGROUND turn built here (`bang_review_prompt`,
// `bang_review_transcript_prompt`, `bang_review_text`, `bang_review_untrusted_text`) that swapped
// the operator's text for a tagged prompt and ran the ordinary turn path, which is what blocked the
// session for a full model turn (and what told the model to open `AskUserQuestion`). The review is
// now a detached, tool-free, cheap-context side request — `crate::bang_suggest::run_review` — whose
// one-line answer lands in the renderer's suggestion slot. `bound_bash_output` and
// `neutralise_tag_delimiters` above are kept: the background path still bounds and escapes the
// operator-controlled bytes before they leave the frame.

/// Parse a placeholder at the start of `s`. Returns `(id, consumed bytes)` when the whole shape
/// matches, else `None` (so the caller treats the text as ordinary).
///
/// TWO shapes are accepted, because both exist in the wild (#740):
/// - legacy `[pasted #<id>, <n> lines]` — still in recalled history and earlier sessions;
/// - current `[pasted #<id>: <n> lines, <size>]` — what the composer writes now.
///
/// The current shape is parsed FIRST: `[pasted #3: 5 lines, 2.1 KB]` also begins with a valid id,
/// so a legacy-first order would consume `#3` and then reject the `: ` that follows.
fn parse_paste_placeholder(s: &str) -> Option<(u32, usize)> {
    let after = s.strip_prefix("[pasted #")?;
    let id_digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if id_digits == 0 {
        return None;
    }
    let id: u32 = after[..id_digits].parse().ok()?;
    let rest = &after[id_digits..];

    // Current shape: `: <n> lines, <size>]`.
    if let Some(tail) = rest.strip_prefix(": ") {
        let n_digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        if n_digits > 0 {
            if let Some(unit) = tail[n_digits..].strip_prefix(" lines, ") {
                // The size runs to the closing bracket and always carries a space and a unit.
                if let Some(close) = unit.find(']') {
                    let size = &unit[..close];
                    if !size.is_empty() && size.contains(' ') {
                        return Some((
                            id,
                            "[pasted #".len()
                                + id_digits
                                + ": ".len()
                                + n_digits
                                + " lines, ".len()
                                + size.len()
                                + "]".len(),
                        ));
                    }
                }
            }
        }
    }

    // Legacy shape: `, <n> lines]`.
    let after = rest.strip_prefix(", ")?;
    let n_digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if n_digits == 0 {
        return None;
    }
    let _ = after[n_digits..].strip_prefix(" lines]")?;
    Some((
        id,
        "[pasted #".len() + id_digits + 2 + n_digits + " lines]".len(),
    ))
}

/// The assistant-row text that COMMITS a cancelled turn to the transcript (#212, T-45 coherence):
/// a cancelled turn is recorded as cancelled, not dropped. Bracket-marked so it is unambiguously
/// Jack's own annotation, never model output.
const CANCELLED_TURN: &str = "[turn cancelled by the user]";

/// #893: what to tell the operator when the key reader is GONE and the driver is still running.
///
/// The reported defect had one cause behind three symptoms. The key reader thread ended mid-session,
/// so nothing read the tty again: a prompt sat in the composer, Enter did nothing, and the pane was
/// unusable. Its `tx` dropped with it, so `rx.recv()` then answered `None` — and the turn arm read
/// that closure as somebody pressing Esc, committing [`CANCELLED_TURN`] into a pane nobody had
/// touched, while the idle loop broke on the same closure in silence.
///
/// A dead input loop is a FAILURE, not a quit (#329): this sentence reaches the transcript as a
/// warning, `failed` carries it so the exit status is 1 and the reason is printed once the screen is
/// restored, and the process EXITS rather than parking on a channel that can never yield again.
const INPUT_LOOP_DEAD: &str =
    "the terminal input loop is gone — this session can no longer read keys, exiting (relaunch \
     with --continue)";

/// #893: what a CLOSED input channel resolves to on every driver path.
///
/// `None` from `rx.recv()` means the reader has ended, so nothing will ever arrive again. Routing it
/// through #329's `Fatal` arm is what makes the death audible: the cause is recorded, the loop
/// breaks, and the reason is printed after the screen has been restored. Left as a bare `break`, the
/// process simply sat there — the silence in the report.
fn dead_input() -> InputEvent {
    InputEvent::Fatal {
        reason: INPUT_LOOP_DEAD.to_string(),
    }
}

/// Takes over the terminal for the interactive session: enables raw mode, switches to the
/// alternate screen, and hides the cursor (#128, #132). Dropping it restores the terminal, so
/// every normal exit path is clean. The `\u{1b}[?1049h` it writes is the observable marker that
/// the TUI has taken the screen; the startup gate asserts its ABSENCE in captured stdout when the
/// provider cannot be resolved.
///
/// The TUI turns `ECHO`/`ICANON` off (so it can draw the composer itself) and never put them back
/// (#132): a run that exited via `Ctrl-C` left the tty with `-echo -icanon`, breaking the shell.
/// The restore therefore also runs from a **signal** handler, which is the path a `Drop` cannot
/// reach.
struct Screen {
    /// Whether stdout is a terminal. When it is not, the alternate screen and mouse reporting are
    /// never emitted (#200) — a redirected run must not hijack or track a non-terminal.
    is_tty: bool,
}

/// **Every terminal mode `Screen::enter` switches on, in one off-sequence** (#557 §3, form 1):
/// mouse reporting (1006/1002/1000 — #343), bracketed paste (2004 — T-14), the alternate screen
/// (1049), and the cursor (25h). There is deliberately ONE definition, written by both the `Drop`
/// path and the signal path, so a mode added to one path can never be forgotten in the other —
/// the divergence this constant makes structurally impossible.
///
/// The order is reverse-of-enable, and it is copied from the bytes the `Drop` path has emitted
/// since #343, so a restore is unchanged in everything but its source.
const TERMINAL_MODES_OFF: &[u8] =
    b"\x1b[?1006l\x1b[?1004l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?1049l\x1b[?25h";

/// #398: the **installed** build the restart re-exec should run, or `None` when there is none.
///
/// Deliberately NOT `std::env::current_exe()`: the running binary can be a deleted inode by the
/// time a restart is approved (a newer version installed over it), and re-execing it would put
/// the session back onto the very build the restart was asked to leave. The install layout
/// `jack update` writes is the authority — `opt/jack/current/bin/jack` (follows the `current`
/// flip), then the `bin/jack` launcher, then the prefix's own `opt/jack/bin/jack`.
fn installed_build_binary() -> Option<std::path::PathBuf> {
    let layout = crate::update::Layout::default_prefix();
    [
        layout.current().join("bin").join("jack"),
        layout.launcher(),
        layout.root().join("bin").join("jack"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// What `/quiet` answers, naming the live chords so a rebound key is never mis-advertised.
fn quiet_notice(on: bool, keymap: &jack_tui::Keymap) -> String {
    if !on {
        return "quiet off".to_string();
    }
    let chord = |action| keymap.composer_binding(action).map(|key| key.label());
    let mut out = "quiet on".to_string();
    if let Some(key) = chord(ComposerKey::ToggleTranscript) {
        out.push_str(&format!(" \u{b7} {key} expands or collapses one row"));
    }
    if let Some(key) = chord(ComposerKey::FullTranscript) {
        out.push_str(&format!(" \u{b7} {key} shows everything"));
    }
    out
}

/// #398: the argv the re-exec hands the installed build — THIS process's own argv, minus the
/// session selectors the re-exec replaces, plus `--resume <session id>`.
///
/// "The same argv" is the promise: every flag this session was launched with (the permission
/// mode, `--no-guardrails`, the model, the name) is carried across, so the resumed session runs
/// under the guards it started with. Only the selector is replaced — the launch's own
/// `--resume`/`--continue`/`--session-id` would name a different (or a second) session than the
/// one this process is actually holding.
fn restart_argv(session_id: &str) -> Vec<std::ffi::OsString> {
    let mut out: Vec<std::ffi::OsString> = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        match text.as_str() {
            "--resume" | "--session-id" => {
                // `--flag value` — the value belongs to the flag being dropped.
                let _ = args.next();
            }
            // `--continue` picks the newest session for the directory; this restarts THIS one.
            "--continue" => {}
            _ if text.starts_with("--resume=") || text.starts_with("--session-id=") => {}
            _ => out.push(arg),
        }
    }
    out.push("--resume".into());
    out.push(session_id.into());
    out
}

/// #398: consume an APPROVED restart — hand the terminal back and exec the installed build,
/// resuming `session_id` with this session's argv, env and cwd.
///
/// This is the only code that may act on an approval, and the only caller of it is a driver that
/// has read one (#398): the conversational `/restart` confirmation, or a `RequestRestart` the
/// human approved by keypress. Nothing in `jack-tools` can reach it.
///
/// `Err(sentence)` is a plain report for the screen, and the terminal is still OURS in that case:
/// nothing is restored until the binary has resolved, and a failed `exec` re-takes the screen
/// before returning. On unix a successful `exec` REPLACES this process, so this does not return.
fn reexec_into_installed_build(session_id: &str) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let Some(exe) = installed_build_binary() else {
        return Err(format!(
            "could not restart: no installed build was found under {}; nothing was restarted",
            crate::update::Layout::default_prefix().root().display()
        ));
    };
    let argv = restart_argv(session_id);
    // As far as the terminal is concerned this session is OVER: nothing may repaint, heal or
    // re-assert it from here, and the one restore below is the last thing this process writes.
    SESSION_EXITING.store(true, Ordering::SeqCst);
    restore_line_settings(RestoreCaller::ExitPath);
    let mut command = std::process::Command::new(&exe);
    command.args(&argv);
    // The cwd and the environment are the ones this session already has: `Command` inherits both,
    // so the resumed session runs in the same directory, with the same secrets and settings.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Only ever returns on failure.
        let err = command.exec();
        // The terminal is cooked and the primary screen is live: take both back before reporting,
        // or the live session would keep drawing onto the operator's shell.
        SESSION_EXITING.store(false, Ordering::SeqCst);
        reassert_terminal_modes();
        Err(format!(
            "could not restart: exec of {} failed: {err}; nothing was restarted",
            exe.display()
        ))
    }
    #[cfg(not(unix))]
    {
        match command.status() {
            // The installed build ran the resumed session and has exited: this process is only
            // the wrapper that stayed alive, so it leaves with the child's own status.
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(err) => {
                SESSION_EXITING.store(false, Ordering::SeqCst);
                reassert_terminal_modes();
                Err(format!(
                    "could not restart: could not start {}: {err}; nothing was restarted",
                    exe.display()
                ))
            }
        }
    }
}

/// **Every terminal mode `Screen::enter` switches on, in one on-sequence** (#363).
///
/// The mirror of [`TERMINAL_MODES_OFF`]: bracketed paste (2004), the alternate screen (1049), the
/// hidden cursor (25l), and the three mouse modes (1000/1002/1006). A re-assert writes the WHOLE
/// sequence, so a child that reset the terminal or left the alternate screen (`ESC[?1049l`, or a
/// reset like `ESC c`) cannot leave the session painting onto the primary screen and filling the
/// scrollback with repeated frames.
///
/// The order matches [`Screen::enter`]: bracketed paste, alternate screen, hide cursor, then the
/// mouse modes (see the comment there for why those three and not `EnableMouseCapture`). The
/// keyboard-enhancement push is written separately by [`reassert_terminal_modes`], because it must
/// only be pushed when one was pushed at enter and its sequence is not a fixed DEC mode.
const TERMINAL_MODES_ON: &[u8] =
    b"\x1b[?2004h\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1004h\x1b[?1006h";

/// The keyboard-enhancement push (T-11), the mirror of [`KBD_POP`]. `DISAMBIGUATE_ESCAPE_CODES`
/// is bit 1, which is the `1` in `CSI > 1 u`.
const KBD_PUSH: &[u8] = b"\x1b[>1u";

/// The keyboard-enhancement pop (T-11), emitted **only** when a level was pushed. It is written as
/// a raw sequence rather than through `PopKeyboardEnhancementFlags` because that call is not
/// async-signal-safe — the sequence is, which is what lets the pop leave signal context (#557 §4).
const KBD_POP: &[u8] = b"\x1b[<1u";

/// The terminal line settings from just before raw mode was enabled — what a signal-path restore
/// returns to. Stored in atomics because a signal handler cannot lock or allocate.
///
/// Unix-only: there is no termios to capture on Windows, where the restore goes through crossterm
/// instead. Gating them here keeps `#[allow(dead_code)]` off the Windows build.
#[cfg(unix)]
static SAVED_IFLAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(unix)]
static SAVED_LFLAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(unix)]
static SAVED_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether this process has TAKEN the terminal and not yet given it back (#557). Set for BOTH
/// platforms — unlike `SAVED_SET`, which records only "the unix termios was captured" — so the
/// one guard means the same thing everywhere, and the restore runs at most once per session.
static SCREEN_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the keyboard-enhancement protocol was successfully **pushed** (T-11), so every restore
/// path knows whether it owes a matching pop (#557 §4). This replaces the former `Screen` field:
/// the fact now lives in an atomic, which is the only kind of state a signal handler can read.
/// Swapped to `false` before the pop is written, so a second restore (panic hook, then `Drop`)
/// cannot pop a level twice.
static KBD_PUSHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Who called [`restore_line_settings`] (#363).
///
/// The restore runs in a real signal handler and in the panic hook, so the caller CANNOT be
/// recorded as a `String`: that would allocate and lock, neither of which is async-signal-safe.
/// The caller arrives as this `Copy` enum, is stored as its `u8` discriminant in
/// [`RESTORE_CALLER`] (one relaxed store, on POSIX's async-signal-safe list), and is turned into
/// a human name LATER — by the heal's own debug line, which is not in signal context.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestoreCaller {
    /// Nothing has given the terminal back since Jack last took it (see [`take_restore_caller`]).
    Unrecorded = 0,
    /// The panic hook ([`install_panic_restore_hook`]).
    PanicHook = 1,
    /// The unix signal handler ([`restore_on_signal`]); Windows has no signal context.
    #[cfg_attr(not(unix), allow(dead_code))]
    Signal = 2,
    /// [`Screen::drop`], the ordinary exit path.
    ScreenDrop = 3,
    /// The Windows console-control handler in `sage_node`.
    #[cfg_attr(not(windows), allow(dead_code))]
    ConsoleControl = 4,
    /// The `process::exit` arm after an interactive turn (`turn.rs`).
    ExitPath = 5,
}

impl RestoreCaller {
    /// The discriminant, for the store into [`RESTORE_CALLER`].
    fn disc(self) -> u8 {
        self as u8
    }

    /// Read a discriminant back. An unknown value answers [`RestoreCaller::Unrecorded`] rather
    /// than panicking: a diagnostic must never be the thing that takes the session down.
    fn from_disc(disc: u8) -> Self {
        match disc {
            1 => Self::PanicHook,
            2 => Self::Signal,
            3 => Self::ScreenDrop,
            4 => Self::ConsoleControl,
            5 => Self::ExitPath,
            _ => Self::Unrecorded,
        }
    }

    /// The name the heal line prints for this caller.
    fn label(self) -> &'static str {
        match self {
            Self::Unrecorded => "unrecorded",
            Self::PanicHook => "panic hook",
            Self::Signal => "signal handler",
            Self::ScreenDrop => "screen drop",
            Self::ConsoleControl => "console control handler",
            Self::ExitPath => "exit path",
        }
    }
}

/// Who gave the terminal back last (#363) — the attribution the heal line was missing.
///
/// An `AtomicU8` rather than anything richer because the only writer is
/// [`restore_line_settings`], which runs in signal context and may not allocate or lock.
static RESTORE_CALLER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Take the recorded restore caller, leaving [`RestoreCaller::Unrecorded`] behind.
///
/// Taken rather than read: the attribution describes the restore that CLEARED the terminal since
/// Jack last held it, so once the heal has reported it the slot must not be reused by the next
/// knock-out — a later one may not have involved a restore at all (a bare `stty sane` does not).
fn take_restore_caller() -> RestoreCaller {
    RestoreCaller::from_disc(RESTORE_CALLER.swap(0, std::sync::atomic::Ordering::SeqCst))
}

/// The most recent child process spawned for this session, for the tty self-heal diagnostic (#363).
///
/// The terminal can be knocked out of raw mode / the alternate screen by a child that still held
/// the controlling terminal. A re-assert that finds the mode lost names this value so the culprit
/// can be traced from the debug log. The slot is best-effort: a poisoned lock is ignored rather
/// than allowed to turn a diagnostic into a panic.
static LAST_CHILD_SPAWNED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Record the description of a child process spawned for this session (#363).
pub fn record_child_spawned(description: impl Into<String>) {
    if let Ok(mut slot) = LAST_CHILD_SPAWNED.lock() {
        *slot = Some(description.into());
    }
}

/// The last child spawned (see [`record_child_spawned`]); `"none recorded"` when nothing has been.
fn last_child_spawned() -> String {
    LAST_CHILD_SPAWNED
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_else(|| "none recorded".to_string())
}

/// Set once the panic hook is installed, so a second `Screen::enter` in the same process does not
/// chain the restore hook onto itself and recurse.
static PANIC_HOOK_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by the panic hook before it writes its one `jack-tty-restore` debug line (#363).
///
/// The write is I/O — a lock and a file write — so a panic raised inside it would re-enter the
/// hook without end. Claiming the line first makes a re-entry return instead of recursing, and
/// keeps the line to one per process: a second panic needs no second notice.
static PANIC_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this session has DECIDED to give the terminal back for good (#893).
///
/// Set by the paths that END the session — the signal handler and `Drop` — and cleared again by
/// [`Screen::enter`]. Deliberately NOT set by [`restore_line_settings`], because not every caller of
/// it is an exit: the panic hook restores while the process keeps RUNNING, and setting the flag
/// there would have left the pane cooked for the rest of the session.
///
/// It is also deliberately not the same question as [`SCREEN_TAKEN`]. `SCREEN_TAKEN` means "we still
/// hold the terminal", and the heal below used to be gated on it — so the moment ANY restore ran,
/// the reader could no longer take the terminal back, and a pane restored *under* a live session
/// stayed cooked for the rest of its life: bytes echoed literally, no key ever delivered. That is
/// #893. The heal's real question is "has this session finished with the terminal", and only the
/// terminating paths answer it.
static SESSION_EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// #547 F1: may a DETACHED `!`-review thread still put its suggestion on the screen?
///
/// The review runs on its own thread (see the `!` intercept in [`run_interactive`]), so its answer
/// can arrive after the operator has quit. By then the exit path has restored the terminal and the
/// process is on its way out, and a repaint from that thread would be bytes written into the
/// operator's SHELL — the same harm [`ensure_raw_mode`] and [`reassert_terminal_modes`] guard
/// against, and for the same reason they ask [`SESSION_EXITING`] rather than a flag of their own.
///
/// So the liveness answer is reused, not reinvented: `SESSION_EXITING` is set only by the paths
/// that END the session (the signal handler and `Drop`) and cleared by [`Screen::enter`].
fn suggestion_may_draw() -> bool {
    !SESSION_EXITING.load(std::sync::atomic::Ordering::SeqCst)
}

/// #547 F1: land a finished review's line, or drop it.
///
/// The ONE place a detached review answers the screen, so the two "must not land" rules sit
/// together: the line belongs to the CURRENT command (a newer prompt or `!` bumped the
/// generation), and the session is still alive (`alive`, from [`suggestion_may_draw`]). `set` is
/// the `set_suggestion` call, taken as a closure so the decision is testable without a renderer.
fn land_bang_suggestion(
    gen_check: &std::sync::atomic::AtomicU64,
    gen: u64,
    alive: bool,
    line: String,
    set: impl FnOnce(Option<String>),
) {
    if gen_check.load(std::sync::atomic::Ordering::SeqCst) != gen {
        return;
    }
    if !alive {
        return;
    }
    set(Some(line));
}

/// #547 F4: write the `!`-command line into the SESSION JOURNAL.
///
/// Before #547 the `!` line fell through to the ordinary turn path, which records the operator's
/// text with `record_prompt` before the model runs. #547 `continue`s locally — no turn runs — so
/// that write was skipped and `!` commands vanished from the journal on disk. This is the one
/// write the non-blocking path still owes, and the intercept calls it before the shell runs so the
/// order matches the turn path: the prompt is on disk ahead of the work it asked for.
///
/// Best-effort like the turn path's own call: a journal error is announced, never fatal.
fn journal_bang_line(session: Option<&std::sync::Arc<std::sync::Mutex<Session>>>, text: &str) {
    if let Some(session) = session {
        // #962 v3: a `!` shell line is the operator's *keystroke*, not their words — it carries
        // no turn of its own, and on `--resume` a non-meta operator row replays as the ask
        // (`!ls` was seating itself as the task). `Harness` keeps it out of the seat; the text
        // still rides the row, so the model and the transcript keep it.
        if let Err(err) =
            session
                .lock_ok()
                .record_prompt_with_images_origin(text, &[], true, Origin::Harness)
        {
            // #746: stderr here lands in the composer row and stays.
            crate::notice_sink::emit(&format!("error: session: {err}"));
        }
    }
}

/// #428: set by the SIGWINCH handler. A pane hidden and shown again (a herdr pane switch), or a
/// terminal that changes size, drops the surface the renderer painted; the key reader's tick
/// consumes this and asks for a full repaint. Deliberately an atomic store: a signal handler may
/// touch no other state.
static REPAINT_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// #428: the last pty geometry the key reader sampled, packed as `cols << 16 | rows` (`0` = not yet
/// sampled). herdr re-attaching a hidden pane does not always deliver a `Resize` event through
/// crossterm's source, so the tick compares the pty's real size against this and treats a change as
/// a repaint trigger. An atomic because the key reader reads it without a lock.
static LAST_PANE_SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// #428: pack a `(cols, rows)` pair for [`LAST_PANE_SIZE`]; zero means "not a usable size".
fn pack_pane_size(cols: u16, rows: u16) -> u32 {
    if cols == 0 || rows == 0 {
        return 0;
    }
    (u32::from(cols) << 16) | u32::from(rows)
}

/// #428: record `now` as the pane's geometry and answer whether it CHANGED from a previously
/// sampled size. The first sample only seeds the slot, so a launch never reports a phantom resize.
fn note_pane_size(now: u32) -> bool {
    use std::sync::atomic::Ordering;
    if now == 0 {
        return false;
    }
    let prev = LAST_PANE_SIZE.swap(now, Ordering::SeqCst);
    prev != 0 && prev != now
}

#[cfg(test)]
mod repaint_size_tests {
    use super::{note_pane_size, pack_pane_size};

    #[test]
    fn pack_pane_size_rejects_zero_and_round_trips() {
        assert_eq!(pack_pane_size(0, 40), 0);
        assert_eq!(pack_pane_size(80, 0), 0);
        let packed = pack_pane_size(120, 40);
        assert_ne!(packed, 0);
        assert_eq!(packed >> 16, 120);
        assert_eq!(packed & 0xffff, 40);
    }

    #[test]
    fn note_pane_size_ignores_the_first_sample_and_reports_later_changes() {
        let a = pack_pane_size(177, 43);
        let b = pack_pane_size(177, 44);
        let c = pack_pane_size(178, 44);
        assert!(!note_pane_size(a), "the first sample only seeds the slot");
        assert!(!note_pane_size(a), "the same geometry is not a change");
        assert!(note_pane_size(b), "a new geometry is a change");
        assert!(note_pane_size(c), "another new geometry is a change");
        assert!(!note_pane_size(0), "an unusable size is never a change");
    }

    /// #428: the SIGWINCH handler must leave the request where the key reader's tick consumes it.
    #[cfg(unix)]
    #[test]
    fn sigwinch_handler_requests_a_repaint() {
        use super::{request_repaint_on_signal, REPAINT_REQUESTED};
        use std::sync::atomic::Ordering;
        REPAINT_REQUESTED.store(false, Ordering::SeqCst);
        request_repaint_on_signal(libc::SIGWINCH);
        assert!(
            REPAINT_REQUESTED.swap(false, Ordering::SeqCst),
            "the SIGWINCH handler did not request a repaint"
        );
    }
}

/// #428: SIGWINCH handler. Its default disposition is ignore, so replacing it changes no exit
/// behaviour; it only records that the surface must be repainted. On glibc `libc::signal` installs
/// with `SA_RESTART`, so a resize never turns the reader's `poll` into an `EINTR` failure.
#[cfg(unix)]
extern "C" fn request_repaint_on_signal(_sig: libc::c_int) {
    REPAINT_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// #745 (2): the id of the tool call the turn thread announced most recently, so the key reader's
/// raw-mode self-heal can NAME the command that knocked the pane out of raw mode.
///
/// A file-private static rather than a field threaded through the reader: [`spawn_key_reader`] is
/// spawned exactly once per process (from `run_interactive`), and `LiveObserver` — the only
/// writer — lives in this same file, so the static's scope is the session's scope and no new
/// channel or parameter is invented for one diagnostic string. The id is written on `tool_call`
/// and never cleared: the damage is usually observed AFTER the command has returned, so keeping the
/// last id is what makes the log line answer "which command was it?" rather than "nothing ran".
static LAST_TOOL_CALL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// #745 (2): is the terminal the key reader reads from ACTUALLY in raw mode?
///
/// Deliberately not `crossterm::terminal::is_raw_mode_enabled()`. On unix that answers from
/// crossterm's own static (`TERMINAL_MODE_PRIOR_RAW_MODE`) and never asks the tty, so a child
/// process that reconfigured the operator's terminal — precisely the #745 defect — leaves it
/// answering `true`; and `enable_raw_mode()` early-returns while that static is `Some`. A heal
/// built on that pair therefore does nothing in exactly the case it exists for. The question is
/// about the TERMIOS, so it is asked there: raw mode is `ECHO` and `ICANON` both cleared, which is
/// what `cfmakeraw` (and so crossterm's own enable) does.
///
/// `None` when there is no tty to ask — a redirected or headless run. The caller must then leave
/// raw mode alone: there is no line discipline to protect and nothing to restore.
#[cfg(unix)]
fn tty_raw_state() -> Option<bool> {
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `tcgetattr` on stdin reads a kernel-owned struct into a local, and touches no other
    // state. A failure means stdin is not a tty (ENOTTY) or is gone, which is the `None` case.
    let rc = unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut tio) };
    if rc != 0 {
        return None;
    }
    Some(tio.c_lflag & (libc::ECHO | libc::ICANON) == 0)
}

/// Windows has no termios to read, so the question is crossterm's to answer — and there `None`
/// (a failed query) is the "do not touch it" answer, the same as a missing tty on unix.
#[cfg(windows)]
fn tty_raw_state() -> Option<bool> {
    crossterm::terminal::is_raw_mode_enabled().ok()
}

/// #745 (2): re-assert raw mode before a key read, and log the restore beside the tool call that
/// preceded it.
///
/// ## Why this exists on top of #745's `setsid` fix
///
/// The primary fix (`apply_own_session`, `jack-tools/src/bash.rs`) detaches a command from the
/// TUI's controlling terminal, so `/dev/tty` fails and no child can reconfigure the pane. That
/// closes the reported path, and it does not close every path: the terminal is a shared resource,
/// the detach is unix-only, and a single call that still reaches the tty would leave the operator's
/// pane in canonical mode for the rest of the session — Enter making a newline, `Ctrl-L` echoing
/// `^L`. This is the cheap, always-on backstop for the residue: the reader owns the terminal while
/// the session runs, so it can take it back.
///
/// ## The guard: only until the session has FINISHED with the terminal
///
/// The question is not "do we own the terminal" but "has this session given it back for good", and
/// [`SESSION_EXITING`] is that answer. The distinction is #893: [`SCREEN_TAKEN`] is cleared by EVERY
/// restore, including the panic hook's, which runs while the process keeps RUNNING — so gating on it
/// meant one mid-session restore disarmed the heal for the rest of the session, and the operator's
/// pane stayed cooked with jack alive.
///
/// Only the terminating paths (the signal handler, and `Drop` when the session ends) set
/// `SESSION_EXITING`. Until then the heal stays armed: re-asserting raw mode after a panic-hook
/// restore is the *point*, not an undo. A successful heal re-takes [`SCREEN_TAKEN`] so the exit path
/// still owes a restore and does not skip it believing one already happened.
///
/// ## One report per knock-out, not one per tick
///
/// The reader polls every [`INPUT_TICK`] (~20 Hz), so a heal that reports on every pass would flood
/// the debug log whenever the terminal genuinely cannot be taken back (a hung pty, a tty whose
/// credential was revoked). `reported_failure` is the reader's cell: the first FAILED heal is
/// reported, the rest are silent until a heal succeeds — which re-arms it, so the next knock-out is
/// reported too. A SUCCESSFUL heal always reports, because each one is a distinct event.
fn ensure_raw_mode(reported_failure: &mut bool) {
    // The ordinary case by a wide margin: the terminal is raw, or there is no terminal to ask.
    // Both mean "nothing to do", and neither writes anything.
    if tty_raw_state() != Some(false) {
        return;
    }
    // #557: an exit path has given the terminal back. Restoring it again is the opposite of a heal.
    // #893: the question is the DECISION, not `SCREEN_TAKEN` — see [`SESSION_EXITING`]. Gating on
    // "still holding it" meant any restore disarmed the heal permanently, so a mid-session restore
    // left the operator's pane cooked with the session still running and no way back.
    if SESSION_EXITING.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if reassert_raw_mode() {
        // #363: a raw-mode knock-out is not always a bare `stty` — a terminal reset or a child's
        // `restore_line_settings` takes the alternate screen, bracketed paste and mouse reporting
        // away together with raw mode. Re-assert the WHOLE takeover, not just raw mode: otherwise
        // the TUI paints on the primary screen (the operator's flashing), the mouse modes are gone
        // (a drag becomes the terminal's selection), and keys still read while the screen never
        // comes back. Written from `TERMINAL_MODES_ON`, the one sequence launch writes.
        let modes_were_lost = !SCREEN_TAKEN.load(std::sync::atomic::Ordering::SeqCst);
        write_stdout(TERMINAL_MODES_ON);
        // #363: the alt-screen enter inside this sequence clears the surface under a
        // stale ratatui buffer, so the next frame must clear and repaint every cell.
        jack_tui::tui::request_full_repaint();
        // A terminal reset that dropped the modes also dropped the keyboard-enhancement level, so
        // push it back when launch pushed one (the same fact `reassert_terminal_modes` reads).
        if KBD_PUSHED.load(std::sync::atomic::Ordering::SeqCst) {
            write_stdout(KBD_PUSH);
        }
        // #893: the mode is OURS again, so say so — the restore that cleared `SCREEN_TAKEN` (a
        // panic-hook restore, with the process still running) must not leave the exit path
        // believing it owes no restore.
        SCREEN_TAKEN.store(true, std::sync::atomic::Ordering::SeqCst);
        *reported_failure = false;
        // The blame line. The wording is #745's own ("terminal left raw mode, restored"), so the
        // issue's phrase is what an operator greps for and what a pty gate can assert on. A
        // command that reconfigures the tty is a tool call by construction, so the most recent
        // call is the attribution; it is read AFTER the command returned as often as not, which is
        // why the id is kept rather than cleared on finish. A poisoned lock means some other
        // thread panicked mid-write — report `unknown` rather than lose the fact.
        let call = match LAST_TOOL_CALL.lock() {
            Ok(id) => id.clone().unwrap_or_else(|| "unknown".to_string()),
            Err(_) => "unknown".to_string(),
        };
        let child = last_child_spawned();
        // #363: WHICH restore gave the terminal back. Additive on the end of the line, after the
        // existing parenthetical, so the wording a pty gate greps for is untouched; `unrecorded`
        // when nothing had restored since Jack last held the terminal (a bare `stty sane`).
        let cleared_by = take_restore_caller();
        jack_provider::debug::log(&format!(
            "jack-tty-heal: terminal left raw mode, restored (preceding tool call: {call}; last child spawned: {child}{}); cleared by: {}",
            if modes_were_lost {
                "; terminal modes re-asserted"
            } else {
                ""
            },
            cleared_by.label()
        ));
    } else if !*reported_failure {
        *reported_failure = true;
        jack_provider::debug::log(
            "jack-tty-heal: the terminal was NOT in raw mode before a key read, and raw mode could \
             not be re-asserted — keys will be delivered in canonical mode until it is",
        );
    }
}

/// Put the terminal back into raw mode, and report whether it worked.
///
/// **Unix does it surgically, not through crossterm's `disable_raw_mode`/`enable_raw_mode` pair.**
/// That pair looks like the obvious call and is wrong here twice over: the disable writes the
/// pre-launch mode back first, so a keystroke landing in the window between the two calls is read
/// by a CANONICAL line discipline — the same "Enter makes a newline" the heal exists to undo — and
/// the pair drives crossterm's private `TERMINAL_MODE_PRIOR_RAW_MODE` static, whose saved
/// pre-launch mode every #557 restore path depends on. The surgery touches neither: `cfmakeraw` on
/// a copy of the CURRENT termios is precisely what crossterm's own `enable_raw_mode` does
/// (`crossterm/src/terminal/sys/unix.rs`), so the resulting flags cannot drift from what `Screen`
/// set up at launch, while the saved pre-launch mode stays valid for a later `disable`.
#[cfg(unix)]
fn reassert_raw_mode() -> bool {
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: all three calls act on a local `termios` and on stdin's own descriptor, and none of
    // them allocates or touches process-wide state. `cfmakeraw` is what crossterm itself calls to
    // define raw mode, so the flag set this writes is the one `Screen::enter` established.
    unsafe {
        if libc::tcgetattr(libc::STDIN_FILENO, &mut tio) != 0 {
            return false;
        }
        libc::cfmakeraw(&mut tio);
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &tio) == 0
    }
}

/// Windows has no termios to edit and no controlling-terminal poison to dodge on this path, so the
/// library pair IS the right call there: crossterm's Windows raw mode is a console-mode write with
/// no saved state to corrupt.
#[cfg(windows)]
fn reassert_raw_mode() -> bool {
    crossterm::terminal::disable_raw_mode().is_ok()
        && crossterm::terminal::enable_raw_mode().is_ok()
}

/// Give the terminal back **before the process dies of a panic** (#557).
///
/// A panic is an exit path like any other, and it is the one where `Drop` cannot be relied on: a
/// panic on the key-reader thread (`std::thread::spawn`, whose `JoinHandle` is never joined) does
/// not unwind the `run_interactive` frame at all, so `Screen::drop` never runs and the terminal is
/// left in the alternate screen with raw mode on. A hook runs on the panicking thread *before* the
/// unwind begins, which is the only point common to both the main-thread and the spawned-thread
/// cases.
///
/// It restores rather than only logging, and chains to whatever hook was installed before it so the
/// panic message is still printed. Every write it does is idempotent through [`SCREEN_TAKEN`] and
/// the [`KBD_PUSHED`] swap, so a later `Drop` from a main-thread unwind cannot emit a second
/// restore.
fn install_panic_restore_hook() {
    if PANIC_HOOK_ARMED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // #829: first, so a panic during the restore below is still recorded as the panic it was.
        jack_core::exit_reason::record(jack_core::exit_reason::Cause::Panic);
        // #363: the heal line was only ever able to name a TOOL CALL as the culprit; a panic that
        // restored the terminal mid-session left nothing in the debug log to say so. Recorded here
        // next to the exit-cause precedent above, and ONE-SHOT: writing a log line is I/O (the sink
        // locks and writes), so a panic INSIDE this write would re-enter the hook and recurse. The
        // swap claims the line before writing, so a re-entry returns from the hook instead.
        if !PANIC_LOGGED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            jack_provider::debug::log(&panic_hook_line(info.payload(), info.location()));
        }
        restore_line_settings(RestoreCaller::PanicHook);
        // #791: fd 2 goes back before the panic text is printed, so the message lands on the real
        // stderr — where a panicking process's output belongs — and not in a pipe whose drain is
        // about to be torn down with everything else.
        crate::stderr_capture::restore();
        previous(info);
    }));
}

/// #695: the one-shot `--debug` line the panic hook writes, naming the **cause** — the panic
/// payload and the location it came from.
///
/// The pre-fix line said only `cause=panic`, so a panic that gave the terminal back mid-session
/// (the `jack-tty-restore` row in the log) told the next reader nothing about WHAT panicked and
/// where: the operator's evidence for #695 was that row followed by a silent `subagent-bg-drop`.
/// Everything after `(cause=panic)` is new; the prefix is kept byte-for-byte because other readers
/// key on it.
///
/// A separate function rather than an inline format so the hook body stays one statement per step
/// and the payload/location handling is readable next to the comment explaining its rules. The hook
/// calls exactly this function with `info.payload()` and `info.location()`; the tests drive the
/// installed hook itself rather than this function, because the emitted line is the behaviour.
///
/// The payload is `&(dyn Any + Send)`: `&str` and `String` are the two shapes rustc produces, and
/// anything else renders a fixed marker — the hook must never panic (a panic inside it is a second
/// panic, and the once-only swap has already been claimed). The text goes through
/// [`jack_core::redact::redact_for_log`], which bounds it to [`jack_core::redact::LOG_COMMAND_CAP`]
/// (200 characters, cut at a token boundary) and scrubs credential shapes: this line lands in the
/// operator's persistent `--debug` file, the same surface that function exists for (#680). 200 is
/// the cap that keeps a whole ordinary panic message legible while bounding what one panic can add
/// to the file. The location is Rust's own `file:line:column` rendering (`Location`'s `Display`),
/// so no format of our own is invented.
fn panic_hook_line(
    payload: &(dyn std::any::Any + Send),
    location: Option<&std::panic::Location<'_>>,
) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .map(str::to_owned)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<panic payload was not a string>".to_string());
    let at = location.map_or_else(
        || "at unknown location".to_string(),
        |loc| format!("at {loc}"),
    );
    format!(
        "jack-tty-restore: the panic hook is giving the terminal back (cause=panic) payload={:?} {at}",
        jack_core::redact::redact_for_log(&text),
    )
}

/// #695 RED/GREEN: the panic hook's debug line must carry the panic's cause.
///
/// Every case drives the REAL hook (the one `Screen::enter` arms) and the REAL process-wide debug
/// sink, because the emitted line IS what #695 reports. A caught panic on a worker thread is the
/// smallest honest driver: the hook runs on the panicking thread before the unwind reaches
/// `catch_unwind`, so joining the thread guarantees the line was written, and the test needs no pty
/// and no injection into the shipped binary.
///
/// Gated with `live-transport` because the shared test sink (`deferred::tests::captured_lines`) is:
/// a default-feature build compiles no linear sink to read.
#[cfg(all(test, feature = "live-transport"))]
mod panic_hook_line_tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    /// Write one panic through the installed hook and return the `jack-tty-restore` line it emitted,
    /// once `verify` accepts one.
    ///
    /// `PANIC_LOGGED` is the hook's re-entrancy guard AND its once-per-process latch, so any other
    /// `catch_unwind` in this test binary may claim the line first. The latch is cleared before each
    /// attempt and an attempt whose line does not satisfy `verify` is retried, so this test is not
    /// ordered against the rest of the binary.
    fn hook_line_for(
        panic_fn: Arc<dyn Fn() + Send + Sync>,
        verify: impl Fn(&str) -> bool,
    ) -> Option<String> {
        // Prime the process-wide, first-wins sink before anything logs into it.
        let _ = crate::deferred::tests::captured_lines();
        // `PANIC_HOOK_ARMED` makes every call after the first a no-op, so this arms the hook when no
        // earlier test did.
        super::install_panic_restore_hook();
        for _ in 0..8 {
            let before = crate::deferred::tests::captured_lines().len();
            super::PANIC_LOGGED.store(false, Ordering::SeqCst);
            let panics = Arc::clone(&panic_fn);
            std::thread::spawn(move || {
                // The worker catches its own panic, so the hook has run and the unwind does not
                // escape the thread (and a second panic inside the hook would surface here).
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| panics()));
            })
            .join()
            .expect("a caught panic must not unwind the worker thread, nor the hook around it");
            let lines = crate::deferred::tests::captured_lines();
            if let Some(line) = lines
                .iter()
                .skip(before)
                .find(|line| line.contains("jack-tty-restore") && verify(line))
            {
                return Some(line.clone());
            }
        }
        None
    }

    fn panic_with_str_payload() {
        panic!("panic-hook witness, string literal payload (#695)");
    }

    fn panic_with_string_payload() {
        panic!(
            "{}",
            format!("String payload from format_args (#695) {}", "row")
        );
    }

    fn panic_with_non_string_payload() {
        std::panic::panic_any(7u32);
    }

    fn panic_with_a_long_payload() {
        std::panic::panic_any(format!("start {} end", "x".repeat(2000)));
    }

    /// RED: the one-shot line the hook writes must name the panic payload AND its location.
    ///
    /// The pre-fix hook wrote the literal `(cause=panic)` and dropped both, so a `jack-tty-restore`
    /// row in the operator's log could not say what panicked or where — which is why the #695
    /// occurrence is still unexplained. `panic!` with a literal string yields a `&str` payload.
    #[test]
    fn the_emitted_debug_line_names_the_panic_payload_and_its_location() {
        const MARKER: &str = "panic-hook witness, string literal payload (#695)";
        let at = format!("{}:", file!());
        let line = hook_line_for(Arc::new(panic_with_str_payload), |line| {
            line.contains(MARKER) && line.contains(&at)
        });
        let line = match line {
            Some(line) => line,
            None => panic!(
                "the panic hook wrote no `jack-tty-restore` line naming its panic payload and \
                 location, so the next occurrence still cannot say WHAT panicked or WHERE (#695); \
                 captured: {:?}",
                crate::deferred::tests::captured_lines()
            ),
        };
        assert!(
            line.contains("(cause=panic)"),
            "the existing `cause=panic` key other readers grep on must survive: {line:?}"
        );
        assert!(
            line.contains(&at),
            "the line must name where the panic came from ({at}): {line:?}"
        );
    }

    /// RED: a `String` payload — what `panic!("{value}")` produces — must reach the line too.
    #[test]
    fn the_emitted_debug_line_names_a_string_payload() {
        const MARKER: &str = "String payload from format_args (#695)";
        let line = hook_line_for(Arc::new(panic_with_string_payload), |line| {
            line.contains(MARKER)
        });
        assert!(
            line.is_some(),
            "a `String` panic payload never reached the hook's debug line (#695); captured: {:?}",
            crate::deferred::tests::captured_lines()
        );
    }

    /// A payload need not be a string, and a long one must not be written whole: the line goes into
    /// the operator's persistent `--debug` file. A non-string payload must not panic the hook (the
    /// worker thread joining proves no second panic escaped, and the line still arrives naming the
    /// location), and a long payload is bounded by `jack_core::redact::redact_for_log`'s
    /// 200-character cap.
    #[test]
    fn a_non_string_payload_does_not_panic_the_hook_and_a_long_one_is_bounded() {
        let at = format!("{}:", file!());
        let line = hook_line_for(Arc::new(panic_with_non_string_payload), |line| {
            line.contains("(cause=panic)") && line.contains(&at)
        });
        assert!(
            line.is_some(),
            "a non-string panic payload lost the hook's debug line (#695); captured: {:?}",
            crate::deferred::tests::captured_lines()
        );

        let bounded = hook_line_for(Arc::new(panic_with_a_long_payload), |line| {
            line.contains("start") && line.contains(&at)
        });
        let bounded = match bounded {
            Some(line) => line,
            None => panic!(
                "a long panic payload never reached the hook's debug line (#695); captured: {:?}",
                crate::deferred::tests::captured_lines()
            ),
        };
        assert!(
            !bounded.contains(&"x".repeat(300)),
            "a 2000-character payload must be capped, not written whole into the --debug file: {} \
             chars",
            bounded.len()
        );
        assert!(
            bounded.len() < 400,
            "the capped line must stay small; got {} chars: {bounded:?}",
            bounded.len()
        );
    }
}

/// Restore `ECHO`/`ICANON` and give every terminal mode back. Unix uses **async-signal-safe**
/// calls only (`tcgetattr`/`tcsetattr`/`write`) so it is valid from a signal handler; Windows has
/// no signal context, so `sage_node`'s console-control handler calls this from its own thread.
///
/// It writes the same [`TERMINAL_MODES_OFF`] constant the `Drop` path writes (#557 §3), so the two
/// paths cannot drift apart, and it pops the keyboard level from [`KBD_PUSHED`] — the fact a
/// `Screen` field could not put within a signal handler's reach (#557 §4).
///
/// `caller` is who is giving the terminal back (#363), recorded so the heal line can name it. It
/// is a `Copy` enum rather than a string precisely so this function stays async-signal-safe: the
/// store is one relaxed atomic write, no allocation and no lock.
pub(crate) fn restore_line_settings(caller: RestoreCaller) {
    use std::sync::atomic::Ordering;
    // Swapped rather than merely loaded: the restore must run AT MOST ONCE. Two exit paths can
    // now reach it for one session (a panic hook, then the `Drop` of a frame that unwound), and a
    // second `?1049l` on a terminal already out of the alternate screen is harmless only by luck —
    // on some terminals it pushes a screen. Taking the flag is what makes the repetition a no-op.
    if !SCREEN_TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    // #363: record WHO gave the terminal back, for the heal line to name. Stored here, AFTER the
    // `SCREEN_TAKEN` guard, and not at the top of the function: a signal-path call that found the
    // terminal already restored returns above and would otherwise overwrite the attribution of the
    // restore that actually ran — the heal would then blame the wrong caller. One relaxed store of
    // a `u8`: no allocation, no lock, async-signal-safe, which is the whole constraint on this fn.
    RESTORE_CALLER.store(caller.disc(), Ordering::Relaxed);
    // T-11: pop the keyboard-enhancement level, but only if `enter` pushed one — popping a level
    // that was never pushed would strip a flag set by the shell or a parent program. The atomic is
    // swapped first, so a second restore (a panic hook followed by `Drop`) cannot pop twice.
    if KBD_PUSHED.swap(false, Ordering::SeqCst) {
        write_stdout(KBD_POP);
    }
    // Unix puts the line settings back with `tcsetattr` and writes the sequence with the raw
    // `write(2)` — both async-signal-safe, which is the whole reason this is not `println!`.
    #[cfg(unix)]
    unsafe {
        // `SAVED_SET` asks a DIFFERENT question from `SCREEN_TAKEN`: whether the pre-launch termios
        // was successfully captured. If `tcgetattr` failed in `enter` there is nothing to put back,
        // and writing zeros into the tty would be worse than leaving it.
        if SAVED_SET.load(Ordering::SeqCst) {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut tio) == 0 {
                tio.c_iflag = SAVED_IFLAG.load(Ordering::SeqCst) as libc::tcflag_t;
                tio.c_lflag = SAVED_LFLAG.load(Ordering::SeqCst) as libc::tcflag_t;
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &tio);
            }
        }
        libc::write(
            libc::STDOUT_FILENO,
            TERMINAL_MODES_OFF.as_ptr() as *const libc::c_void,
            TERMINAL_MODES_OFF.len(),
        );
    }
    // Windows runs this from the console-control thread, not a real signal context, so the
    // crossterm restore (which cannot be made async-signal-safe) is what gives the line settings
    // and the screen back.
    #[cfg(windows)]
    {
        let _ = crossterm::terminal::disable_raw_mode();
        write_stdout(TERMINAL_MODES_OFF);
    }
}

/// Write raw bytes to stdout with `write(2)` — async-signal-safe, so it is valid both from the
/// signal handler and from the panic hook. A short or failed write is ignored on purpose: the
/// terminal must be given back on a best-effort basis, and the caller is already on its way out.
fn write_stdout(bytes: &[u8]) {
    #[cfg(unix)]
    unsafe {
        libc::write(
            libc::STDOUT_FILENO,
            bytes.as_ptr() as *const libc::c_void,
            bytes.len(),
        );
    }
    #[cfg(windows)]
    {
        let _ = std::io::Write::write_all(&mut std::io::stdout(), bytes);
    }
}

/// #363: put the WHOLE terminal back under the session — the alternate screen, hidden cursor,
/// bracketed paste, mouse reporting, raw mode and (when launch pushed it) the keyboard-enhancement
/// level. A bare repaint is not enough: a child or reset that took the alternate screen away
/// leaves Jack painting on the primary screen, where every frame scrolls into the scrollback and
/// the operator sees the screen flash.
///
/// The sequence comes from [`TERMINAL_MODES_ON`] — the same constant [`Screen::enter`] writes — so
/// a re-assert cannot drift from what launch established. The keyboard level is not part of that
/// fixed sequence (see [`TERMINAL_MODES_ON`]), so it is pushed only when [`KBD_PUSHED`] says launch
/// pushed one. Returns whether the terminal was taken back; a session that is already exiting (or
/// was never a tty, so never took the terminal) answers `false` and writes nothing.
fn reassert_terminal_modes() -> bool {
    use std::sync::atomic::Ordering;
    // #893: the question is whether the session has FINISHED with the terminal, not whether
    // `SCREEN_TAKEN` is still set. `SCREEN_TAKEN` is cleared by EVERY restore, including the panic
    // hook's and a mid-session heal, so gating on it would let one restore disarm every later
    // re-assert (ctrl+l, a tool call, focus return) while the session keeps running. `SESSION_EXITING`
    // is set only by the terminating paths (the signal handler and `Drop`).
    if SESSION_EXITING.load(Ordering::SeqCst) {
        return false;
    }
    // A redirected/piped run never took the terminal and has no screen to take back. `reassert_raw_mode`
    // would also fail there, but the check keeps the no-tty path from attempting any write.
    if !crossterm::tty::IsTty::is_tty(&std::io::stdout()) {
        return false;
    }
    let raw = reassert_raw_mode();
    if !raw {
        return false;
    }
    write_stdout(TERMINAL_MODES_ON);
    // #363: the alt-screen enter inside this sequence clears the surface under a
    // stale ratatui buffer, so the next frame must clear and repaint every cell.
    jack_tui::tui::request_full_repaint();
    if KBD_PUSHED.load(Ordering::SeqCst) {
        write_stdout(KBD_PUSH);
    }
    // The mode is OURS again, so the exit path still owes a restore (#893).
    SCREEN_TAKEN.store(true, Ordering::SeqCst);
    true
}

/// Signal handler: restore the terminal, then hand the signal to `sage_node`'s shutdown watcher.
///
/// #239: the watcher runs the node teardown and RE-RAISES with the default disposition, so the
/// exit status still reflects the signal. This handler must NOT re-raise itself — it would kill the
/// process before the teardown ran, leaking the node Jack started (the bug for a SIGTERMed TUI
/// jack). `restore_line_settings` stays here because it is async-signal-safe and must be immediate.
#[cfg(unix)]
extern "C" fn restore_on_signal(sig: libc::c_int) {
    // #893: sticky, and set ONLY on the paths that END the session — see [`SESSION_EXITING`]. The
    // panic hook deliberately does not set it: a panic on the reader thread leaves the process
    // RUNNING, and the terminal must be able to come back to raw mode if it does.
    SESSION_EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
    restore_line_settings(RestoreCaller::Signal);
    // #791: the third exit path, after the panic hook and `Drop`. `restore` is `dup2`/`close`
    // only, both on POSIX's async-signal-safe list, so it is valid in this context.
    crate::stderr_capture::restore();
    crate::sage_node::record_fatal_signal(sig);
}

impl Screen {
    fn enter() -> std::io::Result<Self> {
        // Only take over a REAL terminal (#200): a redirected/piped run must not emit the
        // alternate-screen or mouse-reporting sequences, and must install no signal handler.
        if !crossterm::tty::IsTty::is_tty(&std::io::stdout()) {
            return Ok(Self { is_tty: false });
        }
        // #557: a panic is an exit path too, and it is the one `Drop` cannot cover — a panic on the
        // key-reader thread never unwinds this frame. Arm the hook before anything is switched on,
        // so no window exists in which a panic leaves the terminal taken.
        install_panic_restore_hook();
        // Capture the pre-launch line settings and arm the signal path before raw mode goes on.
        // Unix only: Windows has no termios, and its Ctrl+C path is the console-control handler
        // `sage_node` already arms (the raw-mode restore there goes through crossterm).
        #[cfg(unix)]
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut tio) == 0 {
                // `tcflag_t` is `u64` on macOS and `u32` on Linux, and the atomics are `u32`, so
                // the cast is required on one target and redundant on the other. Clippy only ever
                // sees the target under test, so it reads the cast as unnecessary on Linux and
                // `build-macos` reads its absence as E0308. The allow is what lets both hold.
                #[allow(clippy::unnecessary_cast)]
                {
                    SAVED_IFLAG.store(tio.c_iflag as u32, std::sync::atomic::Ordering::SeqCst);
                    SAVED_LFLAG.store(tio.c_lflag as u32, std::sync::atomic::Ordering::SeqCst);
                }
                SAVED_SET.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            // #557 §5: SIGHUP is a real exit path (the terminal or shell closes, an SSH link
            // drops) and used to restore NOTHING, because no arm existed for it at all. One loop
            // over the three terminating signals is the whole fix, and it is one place so a fourth
            // cannot be added to two arms and forgotten in the third.
            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::signal(sig, restore_on_signal as *const () as libc::sighandler_t);
            }
            // #428: a SIGWINCH is the classic "the painted surface was dropped" signal — a
            // terminal resize, or herdr re-attaching a hidden pane to its pty. Record it for the
            // key reader (crossterm may also surface it as `Event::Resize`; both are handled).
            libc::signal(
                libc::SIGWINCH,
                request_repaint_on_signal as *const () as libc::sighandler_t,
            );
        }
        // #557: mark the terminal as TAKEN before anything is switched on, so every exit path from
        // here on (panic hook, signal, `Drop`) knows a restore is owed. Set on BOTH platforms —
        // `SAVED_SET` records only that the unix termios was captured, which is a different fact.
        SCREEN_TAKEN.store(true, std::sync::atomic::Ordering::SeqCst);
        // #893: this session holds the terminal again, so a later heal may re-take it.
        SESSION_EXITING.store(false, std::sync::atomic::Ordering::SeqCst);
        crossterm::terminal::enable_raw_mode()?;
        // Take the alternate screen, hide the cursor, bracket pastes and turn on mouse reporting.
        //
        // #343 supersedes #202's "no mouse reporting": copy-on-select needs the application to own
        // the selection, because a completed drag must copy the text (OSC 52) rather than leaving it
        // to a terminal whose selection Jack cannot read. The exact set is deliberate —
        // **1000 (button press/release) + 1002 (motion only while a button is held) + 1006 (SGR
        // encoding)** — and NOT 1003 (all motion), which would report every hover and flood the key
        // reader. A plain drag now selects in Jack; shift+drag still selects in the terminal itself.
        //
        // Jack's own choice, unpinned by any capture (#132).
        //
        // #363: every mode is written from ONE constant, so a later re-assert (ctrl+l, a tool call,
        // a focus regain, the self-heal) cannot drift from what launch established.
        use std::io::Write as _;
        let mut out = std::io::stdout();
        out.write_all(TERMINAL_MODES_ON)?;
        // T-11: keyboard-enhancement protocol ON — this is what makes `shift+Enter` *reportable*.
        // Without it a terminal sends a bare CR for both Enter and shift+Enter, so the modifier
        // never arrives and the composer has no way to tell them apart (the shift→newline arm in
        // the key loop can only fire on a `SHIFT` modifier that reached it). DISAMBIGUATE_ESCAPE_CODES
        // is the level that switches modified keys to CSI-u sequences; the other flags are not
        // needed (repeat/release reporting would only add events the reader must ignore).
        //
        // Pushed BLIND rather than probed: crossterm's `supports_keyboard_enhancement()` blocks up
        // to 2000ms waiting for a device-attributes reply and drains the event queue doing it —
        // which would stall every pty gate and swallow the first keystroke. A terminal that does
        // not speak the protocol IGNORES the sequence, so pushing is safe. A refused write (the
        // Windows legacy console returns Unsupported) must never fail the launch: it leaves
        // `KBD_PUSHED` false and the session behaves exactly as it does today.
        let pushed = crossterm::execute!(
            out,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        )
        .is_ok();
        // #557 §4: record that a pop is owed in the ATOMIC, not a `Screen` field, so the fact is
        // reachable from signal context (and from the panic hook) — the whole reason the level used
        // to leak on a signal death.
        KBD_PUSHED.store(pushed, std::sync::atomic::Ordering::SeqCst);
        out.flush()?;
        Ok(Self { is_tty: true })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if !self.is_tty {
            return;
        }
        // The normal path can use crossterm, so it puts the WHOLE termios back (raw mode also
        // clears `OPOST`, which the async-signal-safe subset cannot restore). That is the one thing
        // this path does that the signal path cannot — everything else is the shared call below.
        let _ = crossterm::terminal::disable_raw_mode();
        // #557 §3: the SAME function every other path runs, so a mode added to one cannot be
        // forgotten in the others. It writes the TERMINAL_MODES_OFF constant and pops the keyboard
        // level only if one was pushed; its at-most-once guard makes this a no-op when a panic hook
        // already restored, which is exactly the repetition this used to emit.
        // #893: the session is over, so a later heal must not take the terminal back.
        SESSION_EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
        restore_line_settings(RestoreCaller::ScreenDrop);
    }
}

/// How to come back to this session, printed once the terminal is the operator's again (#765 item
/// 3).
///
/// A `Drop` guard declared BEFORE [`Screen`], so it runs AFTER the screen is restored: drop order is
/// the reverse of declaration, and a line written while the alternate screen is held is discarded
/// by the restore. That ordering is the whole point — #765 is a report of exactly that mistake made
/// with the refusal sentence, leaving `jack --resume` looking like a silent exit.
///
/// It names the id always and the `/rename` title when there is one: the id is what `--resume`
/// accepts, the title is how a human recognises the session they just left.
struct ResumeHint {
    id: String,
    /// The store the name is read from at DROP time, not at declaration time: a `/rename` during
    /// the session must be what the operator sees on the way out, and by then the terminal is
    /// restored so the read happens on the ordinary screen.
    store: SessionStore,
    /// Set once this run's transcript is actually open. The guard is declared BEFORE the screen so
    /// it drops after the restore, but the session is opened much later — so a launch that dies
    /// between the two (a renderer that cannot attach, a terminal that will not take the screen)
    /// must not offer `--resume` for a session it never created.
    armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for ResumeHint {
    fn drop(&mut self) {
        if !self.armed.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        match self.store.read_custom_title(&self.id).ok().flatten() {
            Some(name) => eprintln!("resume this session: jack --resume {}  ({name})", self.id),
            None => eprintln!("resume this session: jack --resume {}", self.id),
        }
    }
}

/// Unlink the bound peer socket and its discovery entry when the interactive launch returns
/// (#534). A normal return runs destructors; the terminating signals are owned by
/// `turn::spawn_peer_cleanup`, which does not rely on them.
struct PeerCleanup(crate::peer::SessionPeer);

impl Drop for PeerCleanup {
    fn drop(&mut self) {
        self.0.cleanup();
    }
}

/// The first-run diagnostic when the provider cannot be resolved (#128).
///
/// Names **Jack's own** variable (`JACK_BASE_URL`) and shows the expected form. It never presents
/// a vendor variable as the thing to set — Jack has no vendor env surface at all (#153 class 2).
/// Only the endpoint-unset case gets this wording; any other resolution failure surfaces its own
/// cause verbatim.
fn provider_unavailable(err: &jack_provider::ProviderError) -> String {
    match err {
        jack_provider::ProviderError::Unsupported(_) => concat!(
            "error: no model gateway is configured for this session\n",
            "\n",
            "Set JACK_BASE_URL to the base URL of the local gateway serving the Messages API, ",
            "for example:\n",
            "\n",
            "    JACK_BASE_URL=http://127.0.0.1:8100"
        )
        .to_string(),
        other => format!("error: {other}"),
    }
}

/// The end-of-turn line for a reply that finished with background work still live (#913).
///
/// "I'll report when the watcher lands" is only a lead if the operator can reach the watcher, so
/// the line carries the count AND the live `toggle-background-tasks` binding. Pure and id-addressed
/// by the caller so the shape is testable without a session or a pty: a rebind renames the key, and
/// an unbound action says so rather than naming a dead chord (the #145/T-50 dead-key class the idle
/// `tasks` chip and the panel's own close hint already follow).
fn background_still_running_line(running: usize, key: Option<&str>) -> String {
    let tail = match key {
        Some(key) => format!("{key} to see it"),
        None => "no key bound to the list".to_string(),
    };
    format!(
        "{running} background {} still running \u{b7} {tail}",
        if running == 1 { "task" } else { "tasks" }
    )
}

/// The skill half of the interactive slash menu: every discovered skill as a menu row, deduped by
/// name (first in discovery order wins — the layer `SkillSet::get` resolves, so the offered row is
/// the body a typed line loads).
///
/// #879 F6 — the menu row is drawn on the HIGHLIGHT ALONE, with no keypress in between, so a raw
/// `ESC ]52;` in a skill file the agent itself can write (.jack/skills, `--plugin-dir`) overwrites the
/// operator's clipboard merely by the row appearing. The loader strips name and description at
/// ingestion; this is the registration seam, stripped again so a row reaching here by another route
/// is clean too.
fn skill_menu_rows(
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
) -> Vec<jack_tui::slash_menu::LoadedCommand> {
    jack_tui::slash_menu::dedupe_loaded(
        crate::skills::discovered(config_home, cwd, plugin_dirs)
            .skills()
            .iter()
            .map(|s| jack_tui::slash_menu::LoadedCommand {
                name: format!("/{}", jack_skills::strip_control_sequences(&s.name)),
                description: if s.description.trim().is_empty() {
                    "a skill this session loads".to_string()
                } else {
                    jack_skills::strip_control_sequences(&s.description)
                },
                usage: None,
            })
            .collect(),
    )
}

/// Drive the interactive session to completion. Returns the process exit code.
///
/// `model`, `mcp_config` and `permission_mode` are the CLI's session options; `plan` is the
/// resolved session (new / resume / fork) from `main`. `name` and `messaging_socket_path` are the
/// fleet identity the held path has always carried: the session's `--name` (written into the
/// discovery entry) and the inbox socket override (#534). `worktree` is `-w, --worktree [name]`:
/// `None` is an ordinary launch in the process cwd, `Some(name)` grows a checkout first (#431).
/// `herdr` is the lifecycle reporter when the session runs inside a herdr pane (#531): `None`
/// outside one, and every report through it is best effort.
#[allow(clippy::too_many_arguments)]
pub async fn run_interactive(
    model: Option<&str>,
    mcp_config: Option<&str>,
    // #917: `--strict-mcp-config`, carried to the shared discovery exactly as `prepare` carries it.
    strict_mcp_config: bool,
    permission_mode: Option<&str>,
    plan: &SessionPlan,
    name: Option<&str>,
    messaging_socket_path: Option<&Path>,
    skip_permissions: bool,
    add_dir: &[PathBuf],
    // #381: `--add-write-dir` roots — pre-approving a Write/Edit outside the workspace. Separate
    // from `add_dir` on purpose: an `--add-dir` root is readable only, never a write grant.
    add_write_dir: &[PathBuf],
    system: Option<&str>,
    system_append: Option<&str>,
    allowed_tools: &[String],
    disallowed_tools: &[String],
    trust: WorkspaceTrust,
    effort: &str,
    provider_name: &str,
    disable_slash_commands: bool,
    resident_stats: Option<usize>,
    plugin_dirs: &[PathBuf],
    worktree: Option<&str>,
    // #738: `--theme <name>`. `None` means the operator named none, so the settings key and then
    // the environment decide — passed through rather than resolved in `main`, because only this
    // function has the resolved settings layers.
    theme_choice: Option<&str>,
    // `--quiet[=bool]`; `None` defers to `ui.quiet`.
    quiet_choice: Option<bool>,
    herdr: Option<&jack_herdr::state::StateHandle>,
    // #693: `jack --resume` with no id. The picker cannot be raised before the terminal exists,
    // so the flag is carried in and answered once the renderer owns the screen.
    resume_picker: bool,
    // #870 item 4: `--resume <name>` — the value was not a session UUID. It is resolved HERE
    // rather than in `session_plan` because the only resolver, `takeover::resume_target` (the
    // one `/resume <name>` already uses), needs the renderer's crate. Resolved open the session;
    // unresolved open this picker FILTERED by it, so the operator chooses from the sessions the
    // word could have meant instead of being sent back to the shell with a wording that names
    // `--print` even when they never passed it.
    resume_name: Option<&str>,
) -> ExitCode {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // #876 R2 / M1: both session sets were emptied at the START of `main::run`, before the
    // surface dispatch, so they are already empty by the time the TUI is built here — the reset
    // is not repeated in this function, which would miss the `-p` and held surfaces it never
    // reaches. See the `clear_created_paths` call site in `main.rs`.
    // #428: the composer is ready when `set_input_live(true)` runs below, NOT when the first turn
    // starts (`jack-turn: start`), which additionally includes the operator's own typing delay.
    // Bracket this function's entry to composer-ready so a debug log can tell the two apart and
    // attribute the reported "78 s before the composer appears" to code rather than to the operator.
    // The elapsed_ms here covers from `run_interactive`'s entry (after arg parsing, config load and
    // the TUI's first frame) to the composer accepting keys — not from process launch.
    let composer_live_step = std::time::Instant::now();
    crate::startup_overlap::log_step("composer-live", "start", None);

    // #870 item 4: `--resume <name>`. A UUID was already resolved (and refused when unknown) by
    // `session_plan`, so only a NAME reaches here. It resumes through the SAME `resume_target` the
    // in-session `/resume <name>` uses — one resolver, so the flag and the command cannot disagree
    // about what a name means (it takes the NEWEST match, as the picker's ordering already
    // implies). No match raises the picker filtered by the word instead: the operator pressed the
    // key for "the session called X", and answering with a wall of choices they must scroll is
    // worse than answering with the ones that carry that word.
    let (mut resume_picker, mut resume_filter) = (resume_picker, None::<String>);
    // `session_plan` resolved a UUID (or a bare `--resume`) already; a NAME is resolved into the
    // plan here, so the rest of this function cannot tell the two apart — it resumes, and the
    // "resumed session paints its first frame later" rule below covers it unchanged.
    let mut resumed_plan = plan.clone();
    if let Some(word) = resume_name {
        let probe = SessionStore::from_env(cwd.clone())
            .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
        match crate::takeover::resume_target(&probe, word) {
            Some(id) => {
                if !resumed_plan.fork {
                    resumed_plan.id = id.clone();
                }
                resumed_plan.resume_from = Some(id);
            }
            None => {
                // Nothing matches: open the picker on the word, and the session starts fresh
                // underneath, exactly as a bare `--resume` does.
                resume_picker = true;
                resume_filter = Some(word.to_string());
            }
        }
    }
    let plan = &resumed_plan;

    // 0. `-w, --worktree [name]` (#431, spec cli-surface §#167). The `-p` contract is unchanged —
    //    no worktree is created there (observed) — so this runs on the INTERACTIVE path only, and
    //    it runs BEFORE anything reads `cwd`: the whole session (tool runtime, session store,
    //    `# Environment` facts, header, `@`-completion, `!` shell mode) derives from one `cwd`, so
    //    pointing that one value at the checkout roots the session there with no second wiring.
    //    Not fail-open: the operator asked for a checkout on the command line, and a launch that
    //    silently ran in the shared tree instead would be the defect. `_worktree_guard` owns the
    //    checkout's lifetime — held to the end of this function, so a clean checkout is removed on
    //    exit and one holding work is kept and named (the #397 rule, one convention).
    let (_worktree_guard, cwd) = match worktree {
        None => (None, cwd),
        Some(name) => {
            // An EMPTY value is `-w` with no argument (`default_missing_value = ""`): the operator
            // asked for a worktree but named none, so Jack names it. A name is a single path
            // component under `.jack/worktrees/` — a separator would let it escape that tree, so
            // it is refused rather than sanitised into something the operator did not ask for.
            let id = if name.is_empty() {
                format!("session-{}", std::process::id())
            } else {
                name.to_string()
            };
            if id.contains(['/', '\\']) || id == "." || id == ".." {
                eprintln!(
                    "error: --worktree: invalid name '{id}': it must be a single directory name"
                );
                return ExitCode::from(1);
            }
            match crate::subagents::Worktree::session(&cwd, &id) {
                Ok(checkout) => {
                    // Still on the ordinary screen: the operator must SEE where the session went.
                    // One line, so a pty gate can assert the announcement and the header together.
                    let created = format!(
                        "jack: worktree {} (branch {})",
                        checkout.path().display(),
                        checkout.branch()
                    );
                    eprintln!("{created}");
                    let root = checkout.path().to_path_buf();
                    (Some(checkout), root)
                }
                Err(reason) => {
                    eprintln!("error: --worktree: {reason}");
                    return ExitCode::from(1);
                }
            }
        }
    };

    // #604: the ONE session-start resolution, shared with `-p` (`turn::prepare` calls the same
    // function). It runs here — after `-w` has settled `cwd`, and before the provider, the MCP
    // connects and any tool call — because the parent mutation is what covers Python helpers and
    // spawned sub-agents by inheritance, and it must precede every spawn to do that. A failure is
    // not fatal: the enforcement is containment, so a session that cannot create its scratch tree
    // still runs, just without it, and says so on the ordinary screen.
    // #671: the same start-time reclaim the `-p` path runs — one behaviour, both drivers.
    crate::gc::sweep_stale_scratch();
    if let Err(err) = jack_core::scratch::start_session_from_process(&cwd, &plan.id) {
        eprintln!("warning: #604: could not prepare the session scratch dir: {err}");
    }
    // #604 stage 3: remove this session's scratch dir when the host ends.
    //
    // A drop guard, deliberately, rather than a call at the final `return ExitCode` below: this
    // function has a dozen early exits AFTER this point — a provider that cannot resolve, a screen
    // that cannot be taken, an unusable renderer, the trust refusal, the worktree failure — and a
    // cleanup written at the end would miss every one of them. Declared here, it drops on all of
    // them and on the ordinary quit alike.
    //
    // Drop order is the reverse of declaration, so declaring it HERE — before `screen` and the
    // renderer — makes it drop AFTER them: the terminal is already restored when the removal runs.
    // That ordering is the one we want, because the removal prints a warning on failure and the
    // operator should read it on a normal screen, never in the middle of a takeover.
    //
    // Not covered, and not claimed: a hard kill (`SIGKILL`, the OOM killer) runs no destructor, so
    // the leaf survives. The `jack_core::scratch` module docs state that plainly and name the
    // sweep that must cover it.
    let _scratch = jack_core::scratch::SessionScratchGuard::from_process();

    // #829: bind this session's exit record, then report how the LAST one ended — here, after
    // `cwd`/`plan` are settled and before the screen is taken, so the sentence lands on the
    // ordinary screen the operator is already reading and not inside a takeover. Recording is
    // bound first so a death between the two lines is still recorded.
    //
    // Only a persisting session has a record to write (a transcript-less run leaves nothing to
    // hang it on), and the report is best-effort throughout: no record, no file, no problem.
    if plan.persist {
        let home = crate::config_home();
        jack_core::exit_reason::set_record(
            jack_core::exit_reason::record_path(&home, &cwd, &plan.id),
            plan.id.clone(),
        );
        // #829: the cgroup's `oom_kill` baseline. A scope kill runs after `SIGKILL`, so the exit
        // can only name one by comparing counts — the victim itself is never signalled.
        jack_core::exit_reason::sample_oom_start();
        if let Some(last) = jack_core::exit_reason::report_start(&home, &cwd, &plan.id) {
            eprintln!("warning: {}", last.sentence(&plan.id));
        }
    }

    // 1. Resolve the provider FIRST (#128). A session with no endpoint can never run, so it must
    //    fail here — on the ordinary screen, before any terminal takeover — rather than paint a
    //    full interactive frame it cannot use and then die over it, the error mangled into the
    //    footer because the TUI already owned the screen. (Resolving *which* endpoint is the
    //    config issue's; this only reorders the failure to precede the screen grab. #127)
    // Shared so the lead and every background child talk through one live wire (#181): the
    // `Agent` tool's `run_in_background` path is wired below against this same transport.
    let provider = match crate::turn::live_provider(provider_name) {
        Ok(provider) => provider,
        Err(err) => {
            eprintln!("{}", provider_unavailable(&err));
            return ExitCode::from(1);
        }
    };

    // #781: a TUI needs a TERMINAL on both ends. It is checked HERE rather than in `main` so the
    // #128 provider refusal above still lands on the ordinary screen first (a launch with neither
    // an endpoint nor a terminal reports the endpoint, which is the thing to fix). Without this
    // check the launch took the screen anyway — a clear-screen and the splash onto the pipe — and
    // then died in the input reader, so a driver read escape codes instead of a diagnostic.
    //
    // Reached only with no `-p` and no prompt (`runs_interactive` in `main`), so the advice is
    // exactly the workaround: put a prompt in argv.
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        eprintln!(
            "error: the interactive TUI needs a terminal, and stdin/stdout is not one: \
             pass a prompt with -p \"<prompt>\", or put -p anywhere in argv."
        );
        return ExitCode::from(1);
    }

    // #561: install the sampling handler HERE, before the MCP servers connect below (line 1157),
    // because a transport resolves its handler once, at spawn — a server connected before this
    // point could never answer `sampling/createMessage`. `resolve_model` is a config/env read with
    // no I/O, so resolving it here as well as later for the turn is free and cannot drift; the
    // handler must name the session's model or it leaves the seam uninstalled and refuses by name.
    crate::sampling_host::install(provider.clone(), crate::resolve_model(model));

    // 1b. (#442) The per-tier startup notices are NOT computed here any more. Computing them
    //     waits on the SAGE node: `startup_notice` builds the session surface, whose own-node path
    //     is `sage_node::ensure` — attach, or START the node — and since #436/!1041 that start
    //     also brings up the reranker BEFORE `sage-gui` and reconciles the node's `/health` after.
    //     The node readiness wait alone is `START_ATTEMPTS` x `START_TIMEOUT` (3 x 30 s), so a
    //     launch that must start a node can hold this point for longer than the first frame's
    //     budget: the composer did not appear at all and different pty gates failed on different
    //     runs, depending on which one raced the start. Nothing here is needed to PAINT the first
    //     frame, so it now runs below, once the frame is up (step 3b).

    // #765: the two things the operator has to be able to read AFTER this process gives the
    // terminal back — the refusal that keeps them out of a held session, and the way back in.
    //
    // The refusal is decided HERE, while the ordinary screen is still up. It used to be decided
    // after `Screen::enter` below, so the sentence was painted into the alternate buffer and
    // discarded by the restore: `jack --resume <id>` returned to the shell with no reason given,
    // which is the silent exit #765 reports. The open site further down keeps its own refusal as
    // the race guard for a lock taken between this check and that open.
    //
    // The hint is a guard declared BEFORE `screen`, so it drops AFTER the terminal is restored.
    let session_probe = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    if plan.persist {
        // A FORK reads the parent WITHOUT locking it (#753): continuing in a copy while the
        // original window keeps running is exactly what `--fork-session` is for, so a held parent
        // is not a refusal on that path.
        let opening = plan.resume_from.as_deref().unwrap_or(&plan.id);
        if !plan.fork {
            if let Some(notice) = session_probe.stale_lock_notice(opening) {
                eprintln!("warning: {notice}");
            }
            if session_probe.holder_of(opening).is_some() {
                eprintln!("error: {}", session_probe.refused_message(opening));
                return ExitCode::from(1);
            }
        }
    }
    let resume_hint_armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut resume_hint = plan.persist.then(|| ResumeHint {
        id: plan.id.clone(),
        store: session_probe.clone(),
        armed: resume_hint_armed.clone(),
    });

    // 2. Only now take the screen. Entering the alternate screen is the terminal init; the guard
    //    restores the terminal when it drops, so every later exit path is clean.
    let screen = match Screen::enter() {
        Ok(screen) => screen,
        Err(err) => {
            eprintln!("error: could not start the interactive TUI: {err}");
            return ExitCode::from(1);
        }
    };

    // 3. The renderer. Attaching to the real terminal is the launch; a failure is fatal. Shared
    //    behind an `Arc` so the blocking key-reader thread can echo the composer as the user
    //    types (#132) while this task drives turns through the same `Ui`.
    //
    //    #809: `crossterm_quiet` attaches without painting. The startup banner is drawn from the
    //    theme, so the old constructor painted the DEFAULT art before the theme was resolved and
    //    the operator saw the old logo flash before the chosen one. The first frame is painted
    //    further down, once the theme is known AND the session's history has been read.
    let ui = match TuiUi::crossterm_quiet() {
        Ok(ui) => Arc::new(ui),
        Err(err) => {
            eprintln!("error: could not start the interactive TUI: {err}");
            return ExitCode::from(1);
        }
    };
    // #730: the launch is under way — the footer draws the animated startup row (`jack ▸ … starting…`)
    // from the first frame until the `jack ready` row lands, so the seconds spent in SAGE join, MCP
    // connects and the dynmem index no longer look frozen. Cleared at the ready row below, at
    // `splash_loaded` as a fail-safe, and by the first operator keystroke (#881).
    ui.begin_startup();
    // 3. From here the renderer owns the terminal. The reranker is probed from a BACKGROUND thread
    //    mid-turn and used to write its line straight to stderr, which landed on the composer row
    //    (#436 p8082). While this flag is set those lines wait for the transcript status path at
    //    the top of the loop below; the guard restores the ordinary screen on every exit path.
    crate::sage_node::set_screen_owned(true);
    // #746: the same rule for every OTHER layer that writes mid-turn. `set_screen_owned` made the
    // reranker hold its line; this hands the built-in MCP layer (and anything else that raises a
    // session notice while the pane is live) a path to the transcript instead of the tty. The
    // installed sink answers `false` when the transcript is gone, so a notice raised during
    // teardown still reaches stderr rather than vanishing.
    //
    // Installed FIRST-WINS and process-wide, so it is exactly the window in which the renderer
    // owns the screen — a headless `-p` run never installs one and keeps its stderr lines.
    {
        let sink_ui = Arc::clone(&ui);
        crate::notice_sink::install(Arc::new(move |message: &str| {
            // `push_notice` is the synchronous, renderer-owned path: a tool call runs on the
            // turn's own thread and must not wait on the UI channel to be told its note landed.
            sink_ui.push_notice(message);
            true
        }));
        // #791 layer 1: the same window for the diagnostics of every layer below the renderer
        // (`diag::emit` — the reasoning directive lines, the scratch/kept-path notes, the SAGE
        // write outcomes). Without a sink those fall back to stderr, which while the renderer owns
        // the tty is the corruption this issue is about; with it they are notices.
        //
        // A separate seam from `notice_sink` because no layer below the renderer can depend on this
        // crate, and because `diag::emit` also writes the debug record — the CLI must not
        // double-log a notice it has just delivered to the pane.
        let diag_ui = Arc::clone(&ui);
        jack_core::diag::install(Arc::new(move |message: &str| {
            diag_ui.push_notice(message);
            true
        }));
    }
    // #791 layer 2: the belt to the sink's braces. The sink only helps a layer that already knows
    // to call it; this redirects fd 2 itself, so a plain `eprintln!` from ANY crate — or a
    // dependency, or a `dbg!` left in a hot path — becomes a notice instead of bytes painted under
    // the frame, which ratatui never repaints and the operator had to clear with Ctrl+L.
    //
    // Installed at the same instant as the sink and for the same window, and restored by `Drop`,
    // the panic hook and the signal handler below. Best-effort: the TUI is already usable if the
    // pipe cannot be made, so the answer is not tested.
    crate::stderr_capture::install(Arc::clone(&ui));
    struct ScreenOwned;
    impl Drop for ScreenOwned {
        fn drop(&mut self) {
            crate::sage_node::set_screen_owned(false);
            crate::stderr_capture::restore();
        }
    }
    let _screen_owned = ScreenOwned;

    // 3a. The key table (T-49): the pinned defaults with the user's `keybindings` merged over
    //     them. Resolved BEFORE the key reader starts, so dispatch, the dialogs and the status
    //     hints all read one table. A bad entry is reported and skipped (fail-open), never fatal.
    let config_home = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()))
        .home()
        .to_path_buf();
    let settings_layers = jack_config::SettingsLayers::resolve(&cwd, &config_home);
    let keymap = crate::keybindings::resolve(&settings_layers);
    ui.set_keymap(keymap.clone());
    let quiet_keymap = keymap.clone();

    // 3b. The workspace-trust question (#202), asked THROUGH the TUI now that it owns the screen —
    //     `main` used to ask it with a bare `read_line` before the TUI existed. The answer comes
    //     from a real key capture (↑/↓ move, Enter confirms, Esc cancels — the minimal sliver of
    //     #77's input loop). FAIL CLOSED: Esc, EOF, a read error, or the terminal going away all
    //     REFUSE. The TUI-START-FAILURE case is already handled ABOVE — both `Screen::enter` and
    //     `TuiUi::crossterm` return exit 1 before reaching here — so a trust prompt can never
    //     silently become a grant.
    let trust = if trust == WorkspaceTrust::Untrusted {
        use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
        // #809: `crossterm_quiet` attaches BLANK -- every `draw()` no-ops until `first_frame`.
        // The launch paints its own first frame far below, so this dialog was drawn into a cleared
        // screen and the launch then blocked on a key read: an untrusted start showed an empty
        // terminal until it was answered (`gate53`). The QUESTION owns the first frame here. The
        // later `first_frame` call is idempotent, and the theme resolved after this point still
        // repaints, so the dialog costs one frame in the current theme and never a stale one.
        // #495: the trust screen greets with the approved wordmark and NEVER the old splash art.
        // `ui.splash` is resolved from the settings far below and re-sets this mode, so the
        // suppression is scoped to this one question.
        ui.set_splash_mode(jack_tui::SplashMode::Off);
        ui.first_frame();
        ui.render_workspace_trust(&cwd);
        let accepted = loop {
            match crossterm::event::read() {
                Ok(Event::Key(k)) => {
                    if k.kind == KeyEventKind::Release {
                        continue;
                    }
                    match k.code {
                        KeyCode::Up | KeyCode::Char('k') => ui.dialog_move(-1),
                        KeyCode::Down | KeyCode::Char('j') => ui.dialog_move(1),
                        KeyCode::Enter => break matches!(ui.dialog_selected(), 1),
                        // #495: an explicit typed answer. `y` accepts only when the highlighted
                        // option is the trust option, so it can never grant trust the cursor is not
                        // sitting on; `n`/`q` are the same refusal as `Esc`.
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            break matches!(ui.dialog_selected(), 1)
                        }
                        KeyCode::Char('n') | KeyCode::Char('q') => break false,
                        KeyCode::Esc => break false,
                        // T-38: `Ctrl-C` on an open dialog answers **no** (refuse), the same intent
                        // as `Esc` — it must never kill the app out from under the question.
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            break false
                        }
                        _ => {}
                    }
                }
                // #495: a NON-key event is NOT an answer. Under a terminal multiplexer a focus or
                // resize event routinely lands at launch, right as Jack takes the screen — these
                // used to fall into the `Ok(_)` arm below and refuse the workspace before the
                // operator ever saw the question. Repaint the question (the surface may have
                // changed) and keep asking.
                Ok(Event::Resize(..)) => ui.redraw_screen(),
                Ok(_) => {}
                // #495: a read error or EOF means the terminal is gone. REFUSE (fail closed) —
                // this is the one non-answer that is still an answer.
                Err(_) => break false,
            }
        };
        ui.clear_dialog();
        if accepted {
            match crate::trust::TrustStore::open(&crate::config_home()) {
                Ok(mut store) => match store.record(&cwd) {
                    Ok(path) => {
                        // Still INSIDE the alternate screen and the session continues: an
                        // `eprintln!` here would be discarded on restore, so the confirmation is
                        // a transcript notice the user actually sees (#290).
                        ui.emit(UiEvent::Notice {
                            level: jack_tui::NoticeLevel::Info,
                            message: format!(
                                "jack: trusted {} (recorded in {})",
                                cwd.display(),
                                path.display()
                            ),
                        })
                        .await;
                        WorkspaceTrust::Trusted
                    }
                    Err(err) => {
                        // #290: leave the alternate screen BEFORE writing to stderr. Printing while
                        // the screen is held writes into the alternate buffer, which the restore
                        // then discards — the "silent exit 1" the dogfood report measured.
                        drop(screen);
                        crate::sage_node::set_screen_owned(false);
                        // #791: `drop(screen)` restores the TERMINAL, but fd 2 is still the
                        // capture pipe — this guard lives on in the enclosing frame. Give stderr
                        // back first, or the message goes into a pipe being torn down.
                        crate::stderr_capture::restore();
                        eprintln!("jack: could not record trust for {}: {err}", cwd.display());
                        return ExitCode::from(1);
                    }
                },
                Err(err) => {
                    // #342: an existing record we cannot read must NOT be overwritten or treated
                    // as empty. Defensive here — `workspace_trust` in `main` reports it before the
                    // dialog is ever shown — but the grant path must never swallow it either.
                    drop(screen);
                    crate::sage_node::set_screen_owned(false);
                    // #791: fd 2 goes back BEFORE the message, for the same reason as above.
                    crate::stderr_capture::restore();
                    eprintln!("jack: could not read the workspace trust record: {err}");
                    return ExitCode::from(1);
                }
            }
        } else {
            // #290: the refusal must survive the restore — leave the screen first, then say why.
            drop(screen);
            crate::sage_node::set_screen_owned(false);
            // #791: and fd 2 BEFORE the eprintln!. `drop(screen)` hands the terminal back, but
            // the capture pipe is restored by a separate guard still alive in this frame, so
            // without this the refusal is written into a pipe whose drain is ending — the #290
            // silent-exit-1 exactly, re-created by the capture.
            crate::stderr_capture::restore();
            eprintln!("{}", crate::trust::refusal(&cwd));
            return ExitCode::from(1);
        }
    } else {
        trust
    };

    // The same built-in tools the `-p` turn advertises, gated by the permission engine. The
    // SAGE `remember_fact` record tool (#103) is advertised here too.
    // #232: one session-scoped file-edit history, shared by the `Edit`/`Write` tools and closed by
    // the turn loop below. Built here (before the tool set) so the tools can hold the same handle.
    let history_home = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()))
        .home()
        .to_path_buf();
    let file_history =
        jack_tools::SessionHistory::open(history_home.join("file-history").join(&plan.id))
            .ok()
            .map(Arc::new);
    // #298: point the process at this session's watch record before the tool set can arm anything,
    // the same install the `-p` driver does. The record is written at ARM time (see
    // `watches_record`'s header), so the line exists the moment the watch does and survives the
    // `SIGKILL`/OOM deaths an exit hook never sees; this only says where the file lives.
    jack_tools::watches_record::install(Arc::new(
        jack_tools::watches_record::WatchLog::for_session(&history_home, &cwd, &plan.id),
    ));
    // #431 + #383: these are resolved BEFORE the tool set because the `Monitor` sink deposits on
    // the same report channel the dispatcher uses, and a monitor's job log belongs beside this
    // session's other logs. Same store, same channels, same registry as before — only earlier.
    let store = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    // The free-lead wiring (#181): the `Agent`-tool runner deposits a child's report on a
    // `NotificationChannel`, and the lead (`Agent::with_background_reports`) drains it at the top
    // of a turn. The interactive loop reuses one `Agent` across turns.
    //
    // #306 S1: TWO channels, so the *driver* owns the relay policy instead of the fold's timing.
    // The dispatcher deposits into `reports_inbox`; the lead folds only `relay_reports`, which the
    // driver fills at the instant it starts an autonomous turn. A report landing during a user
    // turn therefore cannot be folded into that turn's mid-run tool loop — it waits for the turn
    // to end — and a burst is drained into ONE relay request (coalescing).
    //
    // #383: both channels carry this session's durable report log. Only the inbox ever *writes*
    // it (the dispatcher deposits there), and the log is idempotent per spawn id, so the driver's
    // relay onto `relay_reports` cannot duplicate a line. The lead folds `relay_reports`, so a
    // report that finished before the restart is restored onto the channel this loop already
    // reads — no third path.
    let (reports_inbox, relay_reports) = if plan.persist {
        let log = store.report_log_path(&plan.id);
        (
            NotificationChannel::new().with_log(log.clone()),
            NotificationChannel::new().with_log(log),
        )
    } else {
        (NotificationChannel::new(), NotificationChannel::new())
    };
    // #303 S1: one spawn record shared by the lead (the worker-cap input) and the `Agent`-tool
    // runner (which registers every child it starts).
    let tasks = jack_core::TaskRegistry::shared();
    // The idle REPL waits for a keystroke OR a lifecycle change. `Notify` stores a permit, so a
    // change between two waits is never missed (no polling).
    let report_wake = Arc::new(tokio::sync::Notify::new());

    let mut set = jack_tools::default_set_with_history(file_history.clone());
    // #610 Stage 1 (RFC #609 §2/§5): the persisted task graph — same wiring as the `--print`
    // launcher, so the TODO list survives a kill on the interactive path too. No journal for an
    // unpersisted run: there is no session id to name the file after.
    //
    // #611 Stage 2: ONE journal value for the whole session, resolved here so the `TodoWrite`
    // mirror, the Stage 3 worker pool and the planner split all address the same file. A second
    // `Journal::new` would name the same path, but two values drift the moment anyone changes one;
    // a clone cannot.
    let graph_journal: Option<jack_graph::Journal> = plan
        .persist
        .then(|| jack_graph::Journal::new(store.graph_path(&plan.id)));
    if let Some(journal) = graph_journal.as_ref() {
        set.register_with_journal(journal.clone());
    }
    // #579: `Config` is a capture-less Jack tool, so it registers at this layer rather than in
    // `jack_tools::default_set`, whose names are pinned to the tool capture.
    set.register(Arc::new(jack_tools::ConfigTool::new()));
    // #398: `RequestRestart` registers on the same capture-less route. Its approval is the
    // interviewer's prompt — a human keypress at this terminal — not a permission verdict, so a
    // model call can only raise the question, never answer it: no bypass mode, hook, settings
    // allow rule or pre-approval reaches `ToolContext::interviewer`.
    set.register(Arc::new(jack_tools::RequestRestart::new()));
    // #626: `Schedule` takes the same capture-less route for the same reason — the tool capture
    // has no `Schedule`, because scheduling is vendor-derived there. Registered with THIS
    // session's resolved home so the tool writes the store the idle tick below reads, rather than
    // resolving the home a second time from the environment.
    // #820: the tool is stamped with THIS session, so a row it arms is owned here and only this
    // session's idle tick fires it. The id is resolved once at startup and is the same one the
    // tick reads per pass; a `/resume` re-registers below with the adopted session.
    // The owner cell is KEPT: the set is handed to the runtime below, so a `/resume` later cannot
    // re-register the tool, and the cell is what it retargets instead of a stamp that goes stale.
    let schedule_owner = jack_tools::owner_cell(plan.id.clone(), cwd.display().to_string());
    set.register(Arc::new(
        jack_tools::ScheduleTool::with_config_home(config_home.clone())
            .with_owner_cell(Arc::clone(&schedule_owner)),
    ));
    // #314: the self-map tool, on the same capture-less route as `Config` and `Schedule` above.
    // It resolves its live facts per call (provider, model, trust, the skill set), and the
    // session-owned fields — the permission mode above all — report null rather than a value
    // re-derived behind the session's back. `--disallowed-tools self_map` still removes it: the
    // removal below runs after this registration.
    set.register(Arc::new(crate::self_map_tool::SelfMapTool::new()));
    // 3b. (#442) The per-tier startup notices, moved here from before the screen grab. Two of
    //     them read state that only exists once the node is up, and the first call
    //     (`startup_notice` → `from_env` → `sage_node::ensure`) is what STARTS the node — attach,
    //     or spawn `sage-gui` (and, since #436/!1041, its reranker first). That is a wait of up to
    //     `START_ATTEMPTS` × `START_TIMEOUT` (3 × 30 s), and it used to run before `Screen::enter`,
    //     so a launch that started a node could miss the first frame's deadline entirely — the
    //     composer never appeared, in whatever pty gate happened to race the start (#442).
    //     The FIRST FRAME must not wait for a background tier, so this runs now that the frame is
    //     up. It goes to the DEBUG SINK, not the frame, because a startup notice is not part of the
    //     conversation: the first frame is the banner, the top rule and the composer, and nothing
    //     else. A notice painted as a row pushes the banner off the top, so the frame would open
    //     with a note where the banner belongs (`conformance/fixtures/tui/parity/paint.txt` opens
    //     with `<BANNER>`, the rule, the composer). This is the rule `rerank_line`/`tier_line`
    //     already follow after the screen grab: stderr is discarded on restore, the transcript is
    //     for turns, debug is where a lifecycle line goes. Nothing here is fatal, so nothing here
    //     needs a row.
    // #696 item 1: `JACK_SESSION_SETUP_OVERLAP` moves this whole group onto a thread the first
    // request never waits for. These are the sharpest case: `review_notice` is a real round-trip to
    // the node, `startup_notice` is the call that may START it, and every one of these lines goes
    // to the DEBUG SINK, which nobody reads before a turn runs. The Hunch spawn further down stays
    // on the path — the deferred selector is armed from its transport, so the tool surface the
    // first request advertises needs it resolved first.
    // #431: the `Monitor` tool. `default_set` registers it UNWIRED (advertised, but every call
    // refused) because the sink that turns a script's output into a wake belongs to a session;
    // this is that sink. The registration sits BEFORE the `--disallowed-tools` removal below, so
    // `--disallowed-tools Monitor` still removes it — a register after the removal would put the
    // tool straight back, which is the #348 defect in a new place.
    //
    // The interactive idle loop is woken by the driver's own `Notify`, never by the channel, so the
    // sink is handed the same waker the registry fires below — one wake path, not two.
    // #471: the session-long channel the sub-agent tree and the worktree moves already use. The
    // monitor sink pushes its live watch count on it, because a monitor is deliberately not a
    // `TaskRegistry` row and the renderer cannot derive the count from anything it can see. The
    // channel is created here, before the sink, so the sink can hold a sender.
    let (tree_tx, mut tree_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
    let report_wake_for_monitor = Arc::clone(&report_wake);
    let monitor_count_tx = tree_tx.clone();
    let monitor_relay = Arc::new(
        crate::monitor_relay::MonitorRelay::new(
            &config_home,
            &plan.id,
            reports_inbox.clone(),
            Some(Arc::new(move || report_wake_for_monitor.notify_one())),
        )
        // #789: the same registry the driver holds, so the id the tool result prints is an id
        // `TaskStop` resolves. Registered with `background: false`, so the panel keeps drawing a
        // watch through the `on_change` rows below rather than twice.
        .with_tasks(Arc::clone(&tasks))
        .with_on_change(Arc::new(move |watches| {
            // #617: the watches themselves ride the same event as their count, so the
            // background-task panel can list one under the `description` it was armed with and the
            // footer's figure can never disagree with that list. A monitor is deliberately not a
            // `TaskRegistry` row, so this is the only path by which it reaches the surface.
            let rows: Vec<jack_tui::BackgroundTaskRow> = watches
                .iter()
                .map(|watch| jack_tui::BackgroundTaskRow {
                    id: watch.id.clone(),
                    label: watch.description.clone(),
                    agent_type: None,
                    // The command line is the operator's second identifier for a watch whose
                    // label repeats — `Monitor` accepts two pollers differing only in command.
                    activity: watch.command.clone(),
                    // #432: the preview names the command; a monitor's `activity` already is it,
                    // so the command column carries the same line for the lead heading.
                    command: Some(watch.command.clone()),
                    status: "running".to_string(),
                    kind: jack_tui::KIND_MONITOR.to_string(),
                    elapsed_secs: Some(watch.age_secs),
                    // #772 §2: a watch's live view is a tail of the file it already writes, so the
                    // row carries it rather than the renderer keeping a second buffer.
                    output_path: Some(watch.output_path.clone()),
                })
                .collect();
            // #330: sweep before publishing. The TUI cannot reach `jack_tools` (no dependency), so
            // the host does it here and hands the renderer a count that is already live-only. A
            // wait whose process group has ended but whose terminal transition never ran — a
            // `nohup` launcher, a `SIGKILL`ed helper — would otherwise be drawn for the session's
            // life, which is the operator's "28 monitors" on a session with no monitor child.
            let _ = jack_tools::active_waits::sweep();
            let _ = monitor_count_tx.send(UiEvent::MonitorsChanged {
                count: rows.len(),
                rows,
            });
        })),
    );
    // The relay is kept (not moved) so Ctrl-K can stop the watches it lists (#471). The `dyn`
    // binding is the coercion site: `Arc::clone(&x)` would demand `&Arc<dyn MonitorSink>` as its
    // argument, which `&Arc<MonitorRelay>` is not, so clone through the method instead.
    let monitor_sink: Arc<dyn jack_tools::MonitorSink> = monitor_relay.clone();
    set.register(Arc::new(jack_tools::MonitorTool::new(monitor_sink.clone())));
    // #764: `WatchOutput`, wired exactly like the monitor above and for the same reason — the watch
    // count and its rows are not a `TaskRegistry` concern, so this channel is the only way they
    // reach the panel. The JUDGE is not resolved yet (it comes off the session transport below), so
    // the tool takes an EMPTY slot here; the slot is filled once the transport exists.
    let watch_judge = jack_tools::JudgeSlot::new();
    let watch_rows_tx = tree_tx.clone();
    let watch_wake = Arc::clone(&report_wake);
    let watch_registry = jack_tools::WatchRegistry::new(
        jack_tools::session_output_dir(&config_home, &plan.id),
        plan.id.clone(),
    );
    // A clone of the registry, so the closure reads whatever is live at the time rather than a
    // snapshot taken now. It must be taken BEFORE `with_notify`, which consumes the registry: the
    // rows live behind a shared `Arc`, so the early clone still sees every watch armed later.
    let watch_rows_registry = watch_registry.clone();
    let watch_registry = watch_registry.with_notify(crate::watch_relay::notifier(
        reports_inbox.clone(),
        Some({
            let watch_rows = watch_rows_registry;
            Arc::new(move || {
                // A watch is deliberately not a `TaskRegistry` row either, so the panel is
                // repainted from the registry's own rows on every verdict — progress included,
                // which is what makes the row's status line move without waking anyone.
                let rows: Vec<jack_tui::BackgroundTaskRow> = watch_rows
                    .all()
                    .into_iter()
                    .map(|watch| jack_tui::BackgroundTaskRow {
                        id: watch.id().to_string(),
                        label: watch.description().to_string(),
                        agent_type: None,
                        activity: watch.status_line(),
                        // #432: a watch row's `activity` is its last verdict line (`status_line`),
                        // not its command — the preview needs both, so the command rides here.
                        command: Some(watch.target().to_string()),
                        status: if watch.is_finished() {
                            "finished".to_string()
                        } else {
                            "running".to_string()
                        },
                        // #242: a watch row is `KIND_WATCH`, not `KIND_MONITOR`. Both used to
                        // publish `monitor`, and the panel's stop key routes by kind — so every
                        // watch stop was sent to the MONITOR relay, which has never heard of one,
                        // and answered "no longer live" while the watch ran on.
                        kind: jack_tui::KIND_WATCH.to_string(),
                        elapsed_secs: Some(watch.age_secs()),
                        output_path: Some(watch.output_path().to_path_buf()),
                    })
                    .collect();
                // The count comes from the SAME live set the panel's stop path reads
                // (`WatchRegistry::live`), not from the row list: the rows keep the finished ones
                // so the operator can clear them, but the footer's `run:` figure is "what is
                // running right now" and a derived-from-rows count left ended watchers on the bar
                // for the session's life.
                let count = watch_rows.live_count();
                let _ = watch_rows_tx.send(UiEvent::MonitorsChanged { count, rows });
            }) as Arc<dyn Fn() + Send + Sync>
        }),
        Some(Arc::new(move || watch_wake.notify_one())),
    ));
    // #868 slice 2: the same tool twice — into the set for the model, and as the armer a refused
    // wait is converted through. The armer calls it, so a conversion gets the panel row, the wake
    // and every cap this registration already set up.
    // Cloned for the tool: the armer keeps the registry itself, so the handle must outlive the
    // move into `new`.
    let watch_tool: Arc<dyn jack_tools::Tool> = Arc::new(jack_tools::WatchOutputTool::new(
        watch_registry.clone(),
        watch_judge.clone(),
    ));
    set.register(Arc::clone(&watch_tool));
    // #242: the background panel's stop key owns a watch row's stop, so the panel needs its own
    // handle — the one below moves into the armer.
    let watch_stop_registry = watch_registry.clone();
    let wait_armer = Arc::new(
        crate::wait_convert::WatchArmer::new(Arc::clone(&watch_tool), watch_registry, cwd.clone())
            // #91: so a turn ending under a live monitor can name it — a monitor is not a
            // `TaskRegistry` row, so the registry alone would call that wait "outstanding".
            .with_monitors(monitor_sink.clone()),
    );
    // #502: the `Skill` tool — the prompt carries a catalog of names + descriptions only, so the
    // body is loaded on demand. Registered before the `--disallowed-tools` removal below, so a
    // session that removes `Skill` still loses it (#348 ordering rule).
    let discovered = Arc::new(crate::skills::discovered(&config_home, &cwd, plugin_dirs));
    if !discovered.is_empty() {
        // #744: the `Skill` tool is armed with this session's agent roster, so a `Skill` call naming
        // an agent answers "that is an agent; use the Agent tool" instead of a bare "no skill
        // named". The roster is resolved here rather than reused from the `Agent` wiring below,
        // which runs later in this function.
        let roster = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
        set.register(Arc::new(crate::skills::SkillTool::with_agent_names(
            // `discovered` is still needed below, at the `Agent` factory, for #744's mirror
            // redirect (an `Agent` call naming a skill). Cloned rather than re-discovered so the
            // catalog the tool resolves against and the names the redirect knows are one set.
            Arc::clone(&discovered),
            crate::skills::agent_names(&roster),
            config_home.clone(),
        )));
        // #762: the two search tools, armed with the SAME full discovery the `Skill` tool resolves
        // against — never the inlined slice — so a name `find_skills` returns is always loadable.
        set.register(Arc::new(crate::catalog::FindSkills::new(Arc::clone(
            &discovered,
        ))));
        set.register(Arc::new(crate::catalog::FindAgents::new(&roster)));
    }

    // #348: one deny decision for this session, shared by the advertised surface, the deferred
    // pool, and the dispatch gate. The launch's bypass value only silences `JACK_PERM_DENY`; the
    // removal half of `--disallowed-tools` applies in every mode (`DeniedTools::resolve`).
    let denied = crate::toolsel::DeniedTools::resolve(
        disallowed_tools,
        skip_permissions || permission_mode == Some("bypassPermissions"),
    );
    // #431: `EnterWorktree` / `ExitWorktree` move the SESSION — the tool runtime, the session
    // store, `@`-completion and the `!` shell mode all read one `cwd`. It lives in a cell so the
    // tools can re-root the very value the runner reads, rather than a second copy that would
    // disagree with this one.
    let session_cwd = Arc::new(std::sync::Mutex::new(cwd.clone()));
    // #492: the session's READABLE scope, in a cell for the same reason `cwd` is one — an
    // `EnterWorktree`/`ExitWorktree` decides mid-session where later reads may reach, so the
    // runner must read this per call instead of capturing a snapshot at build time.
    //
    // The read gate is the ONLY path gate: `ToolContext::permits_read` (jack-tools `lib.rs`) is
    // consulted by `Read`/`Grep`/`Glob`; `Write`/`Edit` have no gate of their own and refuse only
    // because the read-before-write ledger demands a `Read` that was itself refused; and `Bash`
    // has no in-process path check at all (its roots are the OS sandbox spec, applied only under
    // `JACK_SANDBOX=1`). So widening THIS cell is what makes the file tools usable on the sibling
    // task worktrees a lane actually edits — paths `Bash` already reached unguarded.
    //
    // Seeded with `--add-dir`, the `--add-write-dir` grants (#862), plus the worktrees of the
    // repository this session launched in. The write grant is folded in because a tree the
    // operator authorised writing is a tree they authorised reading: `Write`/`Edit` already accept
    // it, and `Edit` needs a `Read` first, so without this a write-granted tree could be written
    // into but its existing files never fetched. A path the session neither launched in, added,
    // granted, nor entered stays refused (`#406`).
    let allowed_roots = {
        let mut roots = jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir);
        roots.extend(crate::subagents::worktree_family(&cwd));
        // The cell the `/add-dir` handler pushes into (#860). `EnterWorktree` above widens the same
        // cell, which is why this is one shared handle and not a per-feature list.
        Arc::new(std::sync::Mutex::new(roots))
    };
    // #860: the LATCH roots — the workspace definition for the untrusted channels, which is narrower
    // than the read scope above by design (#502): `worktree_family` siblings and `EnterWorktree`
    // widenings do not authorise an untrusted name. A path the operator adds DOES, so the handler
    // pushes here as well as into the read scope.
    let latch_roots = Arc::new(std::sync::Mutex::new(
        jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir),
    ));
    // #860: the write-grant roots `WriteScopeEngine` reads. `cwd` is in it (it always was, see the
    // gate below) and is immutable, so it is seeded here and `/add-write-dir` pushes only the
    // operator's grants. Separate from the read scope for the reason the launch flags are separate:
    // an added read dir is not a write grant.
    let write_scope_roots = Arc::new(std::sync::Mutex::new({
        let mut roots = Vec::with_capacity(add_write_dir.len() + 1);
        roots.push(cwd.clone());
        roots.extend(add_write_dir.iter().cloned());
        roots
    }));
    // #860: the session's added roots, in ONE store for the whole turn loop. The store holds the
    // three cells above, so a `/add-dir` typed at the prompt reaches the read scope, the write gate
    // and the #419 latch on the very next call — no turn boundary and no reader left holding a stale
    // copy.
    let added = Arc::new(crate::added_dirs::AddedDirs::new(
        Arc::clone(&allowed_roots),
        Arc::clone(&latch_roots),
        Arc::clone(&write_scope_roots),
    ));
    // #431: the worktree pair, registered HERE — before the `--disallowed-tools` removal below,
    // for the reason the `Monitor` registration gives: a register after the removal would put a
    // removed tool straight back (#348). This host is the only path with a cwd cell to re-root,
    // and the pair is interactive-only because `-p` creates no worktree (the observed contract,
    // spec `observation-sweep-noninteractive.md` §#167).
    //
    // The one-line "where the session went" notice rides the session-long channel the sub-agent
    // tree uses (#371): the tool runs inside a turn the driver loop is awaiting, and the tool
    // result itself must stay single-line (#186), so the announcement is its own event. The
    // channel itself is created above, beside the monitor sink that also sends on it (#471).
    let worktree_session = Arc::new(crate::worktree_tools::WorktreeSession::new());
    let announce: Option<crate::worktree_tools::Announce> = {
        let tx = tree_tx.clone();
        // Owned clones: the seam outlives this scope and is `Send + Sync`, so it cannot borrow.
        let ui = Arc::clone(&ui);
        Some(Arc::new(move |root: &Path, message: &str| {
            ui.set_cwd(root);
            let _ = tx.send(UiEvent::Notice {
                level: jack_tui::NoticeLevel::Info,
                message: message.to_string(),
            });
        }))
    };
    set.register(Arc::new(
        crate::worktree_tools::EnterWorktreeTool::new(Arc::clone(&worktree_session))
            .with_cwd(Arc::clone(&session_cwd), announce.clone())
            // #492: a checkout the session enters is its own, so it joins the readable scope.
            .with_scope(Arc::clone(&allowed_roots))
            // #924 review (F-2): the LEAD's instance owns the process-wide session-directory cell
            // as well; a child's leaves it alone, or the child's entry redirects the lead's briefs.
            .publishing_session_dir(),
    ));
    set.register(Arc::new(
        crate::worktree_tools::ExitWorktreeTool::new(Arc::clone(&worktree_session))
            .with_cwd(Arc::clone(&session_cwd), announce)
            .with_scope(Arc::clone(&allowed_roots))
            // #924 review (F-2'): leaving must publish the restored folder for the same reason, and
            // only the lead's instance may.
            .publishing_session_dir(),
    ));
    // #164: `--disallowed-tools` removes the named bare tools from the session (the same removal
    // the `-p` path applies), so the two launch paths cannot drift.
    set.disallow(denied.removed());
    // #216: the interactive surface is the SAME advertised list the `-p` turn sends, built in
    // `surface` so the builtin loop lives in exactly one place. #341: that list carries
    // `SendMessage`, whose runner this path now wires below — a tool advertised here has a runner.
    let mut tools = crate::surface::advertised_tool_definitions(&set, denied.removed());
    // #247: the policy engine, wrapped so a `Decision::Ask` escalates to the open TUI instead of
    // failing closed. The ask channel is serviced by the driver loop below (`ask_rx`).
    let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<AskRequest>();
    // #431: the same bridge shape for `AskUserQuestion`, in its own channel and its own modal slot,
    // so a model-authored question can never be answered by the permission prompt's keys (or vice
    // versa). The tool holds the sender; the driver loop below renders and answers it.
    // #551: is anyone at a keystroke for this session? A fleet lane is launched with `--name`
    // (measured on this machine: every live lane's argv carries `--name jack-core|jack-spec|
    // jack-lane|jack-archit…`), and a lane has nobody to answer a modal. Installing an asker
    // there is what made `AskUserQuestion` open a dialog nobody would ever answer: the turn
    // parked on it and the lane stayed blocked until a human noticed, which for an unattended
    // lane can be hours.
    //
    // Reading the ARGUMENT, not the terminal, is the point: a lane satisfies "this is the
    // interactive driver" while failing "a human will answer", and only the flag separates the
    // two. An ordinary attended launch passes no `--name`, so it keeps its dialog exactly as
    // before — the constraint that an attended interactive user keeps `AskUserQuestion` holds.
    let unattended = is_unattended(name);
    let (question_tx, mut question_rx) = tokio::sync::mpsc::unbounded_channel::<QuestionRequest>();
    // No asker in an unattended session, so the tool takes the path it already takes on `-p` and
    // headless: `AskUserQuestion` refuses with the direction to decide from what it has or say
    // what is needed, and the lane's own message carries the question. Nothing waits.
    //
    // This is deliberately the SAME shape `-p` converges on, not a second behaviour: the issue's
    // constraint is that the existing no-interviewer path is correct and the lane should join it.
    let interviewer = asker_for(name, question_tx);
    // #255: the engine carries the launch's permission mode. The LIVE bypass (`shift+tab`, T-40)
    // stays a separate OUTER toggle, so the inner engine is built with the requested NON-bypass
    // mode — a bypass mode there would make the live toggle inert (both sides allow-all).
    let base_mode = permission_mode
        .and_then(jack_core::PermissionMode::parse)
        .filter(|mode| *mode != jack_core::PermissionMode::BypassPermissions)
        .unwrap_or(jack_core::PermissionMode::Default);
    // #680: the out-of-workspace read gate, resolved ONCE here from the switch and the launch's
    // mode. The live `shift+tab` toggle does not re-resolve it — it only ever widens
    // (`default` -> `bypassPermissions`), both of which already allow unprompted tool use, so a
    // re-resolution could only ever agree with this answer.
    set.set_outside_read_gate(&jack_tools::OutsideRead::from_env(
        crate::turn::read_gate_posture(base_mode),
    ));
    // #379 (residual): wrap the rules engine in the egress-origin gate, so an untrusted-origin
    // turn (a peer message, a recalled block, shell output) cannot reach `WebFetch`, a `Bash`
    // network client or `remember_fact` without this Ask reaching the TUI dialog below. It sits
    // inside `UiEngine`, so the ask surfaces to the operator, and inside `ModeGatedEngine`, so a
    // live `shift+tab` bypass still short-circuits to allow-all. An inner `Deny` still wins: the
    // gate consults the engine under it first.
    let policy: Arc<dyn PermissionEngine> = Arc::new(jack_perm::EgressOriginEngine::new(Arc::new(
        crate::turn::engine_from_env(base_mode, allowed_tools),
    )));
    // T-40: the session's LIVE permission mode, shared between the permission engine (read on
    // every `evaluate`) and the key reader (`shift+tab` flips it). The initial value reflects
    // `--permission-mode bypassPermissions` (or `--no-guardrails`). The gated engine is OUTERMOST
    // so a bypass short-circuits to allow-all BEFORE any ask escalation — the most permissive mode
    // never prompts.
    let bypass = Arc::new(std::sync::atomic::AtomicBool::new(
        skip_permissions || permission_mode == Some("bypassPermissions"),
    ));
    // T-41: the one-time confirmation state. Entering the most permissive mode asks ONCE per
    // session; a confirmed opt-in is remembered here so later `shift+tab` presses step straight into
    // bypass. A launch that already selects bypass (`--permission-mode bypassPermissions`) is an
    // explicit opt-in at the command line, so it starts confirmed — the dialog guards the *key*, not
    // an operator flag.
    let mode_confirmed = Arc::new(std::sync::atomic::AtomicBool::new(
        permission_mode == Some("bypassPermissions"),
    ));
    // #381: the write-scope gate sits INSIDE `UiEngine` so its Ask reaches the TUI permission
    // dialog the operator answers, and OUTSIDE `policy` so a `Deny` from the policy under it still
    // wins (the gate checks its inner verdict first). For a write into a protected root (Jack's
    // config home, the running binary, a foreign source tree) the gate DENIES an untrusted-origin
    // turn and ASKS an operator-origin turn (`--add-write-dir` cannot pre-approve it); it also ASKS
    // about an out-of-scope write. `ModeGatedEngine` wraps the whole thing, so a live `shift+tab`
    // bypass still short-circuits to allow-all before the ask — and, by the same `ModeGatedEngine`
    // path, before the protected-root verdict, which is the declared limit the operator's
    // no-refusal ruling keeps (PR #574 review M5). `--add-dir` roots are NOT consulted here —
    // reading is not writing; `--add-write-dir` is the write grant.
    let ui_engine: Arc<dyn PermissionEngine> = Arc::new(UiEngine {
        inner: Arc::new(
            // The roots come from the shared cell alone (#895 L1): `new` used to be handed a `Vec`
            // built from the identical literal that seeds `write_scope_roots`, and `with_shared_roots`
            // then replaced it outright — so the argument was inert and the two copies could drift.
            // The cell is the only list.
            jack_perm::WriteScopeEngine::new(policy, Vec::new())
                // #860: the gate reads its roots through the cell the `/add-write-dir` handler
                // pushes into, so a grant made mid-session is in force on the very next write. The
                // cell is seeded with `cwd` as well (#381, PR #574 review M4), matching `Bash`'s
                // `allow_write`; the duplicate is folded by `write_roots_of`.
                .with_shared_roots(Arc::clone(&write_scope_roots)),
        ),
        asks: ask_tx,
    });
    let gated: Arc<dyn PermissionEngine> = Arc::new(crate::turn::ModeGatedEngine::new(
        Arc::clone(&bypass),
        ui_engine,
    ));
    // #438: a credential store is never read, in any mode — the floor is OUTERMOST and deny-only
    // (it never asks), so it cannot turn `bypassPermissions` into a prompt; it only refuses a read
    // of a stored token, matching the unconditional `credential-file-guard.sh` hook it backs up.
    // #778: the built-in-redirect floor sits just under the credential floor, armed by default
    // and disarmed by `policy.builtin_redirect = false`. Deny-only, so it never adds a prompt.
    let redirect_enabled = crate::session_facts::builtin_redirect_enabled(&settings_layers);
    let gated: Arc<dyn PermissionEngine> = Arc::new(
        BuiltinRedirectEngine::new(gated)
            .enabled(redirect_enabled)
            .dispatched(true),
    );
    // #823: the local-build floor is OUTERMOST, above even the credential floor. A build is
    // refused because of the MACHINE, not the session's policy, so no mode — least of all
    // `bypassPermissions` — may wave one through. Inert unless `JACK_LOCAL_BUILD=remote` (or
    // `policy.local_build`), where a build is refused with the remote path named instead.
    let local_build_forbidden = crate::turn::local_build_forbidden_from(&settings_layers);
    let local_build_allow = crate::turn::local_build_allow_from();
    // #827: arm the exec-time half of the floor — a `PATH` shim dir of wrapper scripts — and put
    // it on every child's `PATH`. Without it the floor only sees the command TEXT, and `sh
    // build.sh` walks straight past it (the reported incident). Armed by the same resolved bool the
    // engine below is armed with, so the two halves can never disagree about whether this session
    // may build; parented on the session scratch dir when there is one, so it is removed with it.
    let _shim_armed = jack_perm::apply_if_armed(
        local_build_forbidden,
        jack_core::scratch::session_scratch().as_deref(),
        local_build_allow.as_deref(),
    );
    let engine: Arc<dyn PermissionEngine> = Arc::new(
        jack_perm::LocalBuildEngine::new(
            Arc::new(CredentialStoreEngine::new(gated)),
            local_build_forbidden,
        )
        .allow(local_build_allow.clone()),
    );

    // #272: the judge child is told the SESSION's model, which includes the `JACK_MODEL` fallback —
    // so resolve it here, before the judge is built (the raw `--model` option is `None` on a session
    // launched by env alone, and a model-less child issues no constrained verdict).
    let model = crate::resolve_model(model);

    // #190: the information header — `jack · <model> · ~/cwd · branch ✱`. The runner is the only
    // code that knows these; the renderer just draws the string. `~`-abbreviate the cwd, and a
    // `✱` marks a dirty tree. git absent / not a repo → no branch segment (the builder omits it).
    {
        let cwd_str = cwd.display().to_string();
        let home = std::env::var("HOME").unwrap_or_default();
        let cwd_disp = if !home.is_empty() && cwd_str.starts_with(&home) {
            format!("~{}", &cwd_str[home.len()..])
        } else {
            cwd_str
        };
        let branch = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&cwd)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty() && s != "HEAD")
            .map(|name| {
                let dirty = std::process::Command::new("git")
                    .args(["status", "--porcelain"])
                    .current_dir(&cwd)
                    .output()
                    .map(|o| !o.stdout.is_empty())
                    .unwrap_or(false);
                (name, dirty)
            });
        // #319: the palette follows the terminal. `NO_COLOR` disables hue entirely, `JACK_THEME`
        // overrides, and a light `COLORFGBG` background picks the light table — the renderer itself
        // never reads the environment, so tests stay deterministic.
        //
        // #738: an explicit `--theme <name>` wins over everything, then the `ui.theme` settings
        // key, then the environment. A name nobody knows is refused loudly — silently drawing the
        // default because the operator typed `--theme rik` would hide their own typo.
        // #738: `NO_COLOR` outranks every theme choice, `--theme toxic` included — the spec says the
        // theme must respect it, and a terminal that asked for no colour must not get a blue bar.
        let chosen_theme = if std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty()) {
            jack_tui::Theme::mono()
        } else {
            match theme_choice {
                Some(name) => jack_tui::Theme::from_name(name).unwrap_or_else(|| {
                    eprintln!("error: unknown theme {name:?} (want toxic, dark, light or mono)");
                    std::process::exit(1);
                }),
                None => match crate::session_facts::resolved_setting(&settings_layers, "ui.theme")
                    .and_then(|v| v.as_str().map(str::to_string))
                    .and_then(|name| jack_tui::Theme::from_name(&name))
                {
                    Some(theme) => theme,
                    None => jack_tui::Theme::from_env(),
                },
            }
        };
        ui.set_theme(chosen_theme);
        ui.set_quiet(quiet_choice.unwrap_or_else(|| {
            crate::session_facts::resolved_setting(&settings_layers, "ui.quiet")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }));
        // #738: the `irc` theme's nick — `ui.nick`, else the OS username. Set unconditionally: it
        // is inert on every other theme, and resolving it here keeps the renderer environment-free.
        let configured_nick = crate::session_facts::resolved_setting(&settings_layers, "ui.nick")
            .and_then(|v| v.as_str().map(str::to_string));
        let username = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .ok();
        ui.set_nick(jack_tui::irc::nick(
            configured_nick.as_deref(),
            username.as_deref(),
        ));
        // #758: the zone the DISPLAY clock renders in -- `ui.clock = local|utc`, else the
        // `JACK_TUI_CLOCK_ZONE` env, else LOCAL (the operator's own zone, which is what they
        // expected all along; the hard-coded UTC read as a bug). Resolved here, once, so the
        // renderer never reads the environment itself and a pinned frame stays deterministic.
        let clock_setting = crate::session_facts::resolved_setting(&settings_layers, "ui.clock")
            .and_then(|v| v.as_str().map(str::to_string));
        ui.set_clock_zone(match clock_setting.as_deref() {
            Some(name) => jack_tui::ClockZone::from_name(name).unwrap_or_else(|| {
                eprintln!("error: unknown ui.clock {name:?} (want local or utc)");
                std::process::exit(1);
            }),
            None => jack_tui::ClockZone::from_env(),
        });
        // #771: the bottom bar's height — `ui.status_lines` = 1 (default) or 2. Absent keeps the
        // single row, so every existing frame is untouched; 2 buys the context line under it. Any
        // other value is clamped into 1..=2 rather than refused: a `3` still wants the feature.
        let status_lines =
            crate::session_facts::resolved_setting(&settings_layers, "ui.status_lines")
                .and_then(|v| match v {
                    serde_json::Value::Number(n) => n.as_u64(),
                    serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
                    _ => None,
                })
                .map_or(1, |n| u8::try_from(n).unwrap_or(2).clamp(1, 2));
        ui.set_status_lines(status_lines);
        if status_lines >= 2 {
            // #771: seed the one-time tips from the operator's own store, so a tip already read in
            // an earlier session is never shown again.
            ui.set_tips_shown(crate::tips::load(&config_home));
        }
        // #809: how much startup splash to draw — `ui.splash` = full (default) | compact | off.
        // An unknown name is refused like `ui.clock`, so a typo is visible instead of silently
        // giving the default. `compact`/`off` still apply on a fresh session; a session with
        // history collapses to `compact` regardless, because that is the defect this fixes.
        let splash_setting = crate::session_facts::resolved_setting(&settings_layers, "ui.splash")
            .and_then(|v| v.as_str().map(str::to_string));
        ui.set_splash_mode(match splash_setting.as_deref() {
            Some(name) => jack_tui::SplashMode::from_name(name).unwrap_or_else(|| {
                eprintln!("error: unknown ui.splash {name:?} (want full, compact or off)");
                std::process::exit(1);
            }),
            None => jack_tui::SplashMode::Full,
        });
        // #737: the session label is set once the session and its history exist (below) -- at
        // this point neither is open, so the recorded title and the first-ask fallback are not
        // readable yet and naming the session here would pin it to the launch flag forever.
        ui.set_header(jack_tui::header_line(
            &model,
            &cwd_disp,
            branch.as_ref().map(|(b, d)| (b.as_str(), *d)),
        ));
    }
    // #213 (T-54): the file-path completion source resolves `@`/path tokens against the session
    // cwd, which only the runner knows. Sets it here (once) so it is right regardless of the
    // launch's own process cwd.
    ui.set_cwd(cwd.clone());
    // #839: the FIRST FRAME is painted HERE — as soon as the theme, `ui.splash` and the cwd are
    // known — and not four hundred lines below where it used to be. The SAGE node attach and the
    // MCP server connects run between these two points and take real time, so painting after them
    // left the operator staring at an empty alternate screen for the whole load and the approved
    // animated logo only appeared once the work was already done: the "no animation while loading"
    // half of the issue. Those three facts are the only ones the picture needs, and all are
    // resolved by now.
    //
    // A RESUMED session is the exception: its first frame is the one-row mark standing in for
    // history that is not read until below, so it keeps painting at the old site (via
    // `begin_replay`) rather than flashing the full art over a transcript it is about to show.
    let animate = plan.resume_from.is_none()
        && matches!(ui.rendition(), jack_tui::splash::Rendition::Primary)
        && ui.splash_mode() == jack_tui::SplashMode::Full;
    // #428: a RESUMED session must paint its first frame here too. The resume exception was
    // about not flashing the art — `begin_replay` already collapses it to the one-row mark — and
    // skipping the frame left the alternate screen blank for the whole history load, which is the
    // black screen #428 measured. `first_frame` is idempotent, so the later replay site is
    // unchanged.
    if plan.resume_from.is_some() {
        ui.begin_replay();
        ui.first_frame();
    }
    if plan.resume_from.is_none() {
        ui.first_frame();
        if animate {
            ui.splash_start();
            // The startup frames come from here, not from the turn loop: the loop is entered long
            // after this and only ticks while a turn is live, while the animation belongs to the
            // LOAD between this frame and `splash_loaded`. #881 does not shorten that load — the
            // composer simply goes live partway through it — so the task runs on across
            // `set_input_live` and exits only when the load is actually over. It is
            // self-terminating, so nothing has to hold a handle, and an idle session afterwards
            // runs no timer at all.
            let ui_frames = Arc::clone(&ui);
            tokio::spawn(async move {
                let mut step = tokio::time::interval(std::time::Duration::from_millis(
                    1000 / jack_tui::splash::ANIM_FPS,
                ));
                loop {
                    step.tick().await;
                    if !ui_frames.splash_animating() {
                        break;
                    }
                    ui_frames.splash_tick();
                }
            });
        }
    }

    // 4. Read keys on a blocking thread; submit on `Enter`. The driver picks them up below. Each
    //    edit echoes the composer through the shared renderer so the user sees what they type.
    //
    // The key reader also needs to know whether a turn is streaming, so that `Esc` interrupts only
    // a running turn (§9.5: "Esc while streaming aborts") and is a no-op on an idle composer. The
    // flag is set by the driver around the turn (the cancel point) and read here.
    let turn_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>();
    let composer_ui = Arc::clone(&ui);
    let mouse_ui = Arc::clone(&ui);
    let scroll_ui = Arc::clone(&ui);
    let menu_ui = Arc::clone(&ui);
    let modal_ui = Arc::clone(&ui);
    let paste_ui = Arc::clone(&ui);
    let mode_ui = Arc::clone(&ui);
    // T-41: the key reader opens the opt-in dialog through this handle; the driver flips the mode
    // from its own clones of the shared flags once the human answers.
    let mode_confirm_ui = Arc::clone(&ui);
    let bypass_driver = Arc::clone(&bypass);
    let mode_confirmed_driver = Arc::clone(&mode_confirmed);
    // T-44: the key reader toggles the full-screen transcript view through this handle.
    let transcript_ui = Arc::clone(&ui);
    let full_transcript_ui = Arc::clone(&ui);
    let thinking_ui = Arc::clone(&ui);
    let card_pager_ui = Arc::clone(&ui);
    // #472: the key reader expands/collapses the running children's raw tool calls.
    let agent_detail_ui = Arc::clone(&ui);
    // #295 gap 4: the key reader opens/closes the model's live task list.
    let task_list_ui = Arc::clone(&ui);
    let task_list_query = Arc::clone(&ui);
    // #295 gap 2b: the key reader opens/closes the live background-task list.
    let background_list_ui = Arc::clone(&ui);
    let background_list_query = Arc::clone(&ui);
    // #617: the panel's own arrows move its selection, and the stop key reads the row it marks.
    let background_move_ui = Arc::clone(&ui);
    let background_selected_query = Arc::clone(&ui);
    // #772 §2: `enter` opens the selected row live; `esc` leaves that view.
    let background_open_ui = Arc::clone(&ui);
    let tail_query = Arc::clone(&ui);
    // #547: the key reader's `ctrl+y` accept — it TAKES the pending `!`-review suggestion.
    let suggestion_ui = Arc::clone(&ui);
    let block_ui = Arc::clone(&ui);
    // #178: the key reader says so when a herdr envelope arrives with an unrecoverable body.
    let json_ui = Arc::clone(&ui);
    // #745: `ctrl+l`'s renderer handle — a full clear-and-repaint, so the key reader can throw away
    // a frame a foreign writer corrupted.
    let json_redraw = Arc::clone(&ui);
    // #363: `esc` cancels a mouse drag that is still held down (renderer-owned selection state).
    let cancel_ui = Arc::clone(&ui);
    // #550: `ctrl+shift+c` asks the renderer to copy the last answer's SOURCE to the clipboard,
    // and the transcript screen answers whether a bare `y` may do the same (it never may while
    // the composer is taking text).
    let copy_source_ui = Arc::clone(&ui);
    // #788: the block-copy picker — the chord opens it, digits choose a block, `esc` closes it, and
    // the reader asks whether it is open before treating a digit as text.
    let block_copy_begin_ui = Arc::clone(&ui);
    let block_copy_digit_ui = Arc::clone(&ui);
    let block_copy_cancel_ui = Arc::clone(&ui);
    let block_copy_pending_ui = Arc::clone(&ui);
    let transcript_screen_ui = Arc::clone(&ui);
    let card_pager_query = Arc::clone(&ui);
    // #387: the key reader cycles the agent view, asks whether one is open (to route Esc), and
    // returns to main without touching the lead's transcript.
    let agent_cycle_ui = Arc::clone(&ui);
    let agent_main_ui = Arc::clone(&ui);
    let agent_query_ui = Arc::clone(&ui);
    // T-49: the modal router needs the same live table to recognise a rebound dialog key.
    let modal_keymap = keymap.clone();
    // T-40: paint the initial indicator so the mode in force is visible before the first cycle.
    ui.set_permission_mode(
        jack_tui::PermMode::from_bypass(bypass.load(std::sync::atomic::Ordering::Relaxed)).label(),
    );
    spawn_key_reader(
        tx,
        Arc::clone(&turn_active),
        Arc::clone(&bypass),
        Arc::clone(&mode_confirmed),
        keymap.clone(),
        // #899: a paste belongs to the open question field while one is taking text. `true` means
        // the field consumed it, so the reader drops the paste instead of inserting it into the
        // composer — the composer is not the thing being edited then.
        move |text| {
            // #942: a paste is never an answer. While the question field is taking text it is the
            // editor, so the field keeps it (#899); otherwise it belongs to the composer, and an
            // open dialog starts holding the keyboard from here on.
            if paste_ui.question_is_typing() {
                paste_ui.question_paste(text);
                return true;
            }
            // #958: no paste flag — the text below lands in the composer, so the composer itself
            // is what says typing was under way, and it stops saying it when the line is sent.
            if paste_ui.modal_is_permission() || paste_ui.modal_is_question() {
                paste_ui.dialog_took_typing();
            }
            false
        },
        move |text, caret| composer_ui.set_composer_caret(text, caret),
        move |hint| mouse_ui.on_mouse(hint),
        move |cmd| scroll_ui.scroll(cmd),
        move |key| -> Option<String> {
            // #213 (T-53): the dropdown owns Up/Down/Enter/Esc ONLY while it is open. `None` lets
            // the key fall back to its normal job — scrolling, or submitting the turn. `Some(text)`
            // is the composer text AFTER the key was handled, so the key reader's own buffer stays in
            // step with what is on screen.
            if menu_ui.slash_menu_matches().is_empty() {
                return None;
            }
            match key {
                MenuKey::Up => {
                    menu_ui.slash_select(-1);
                    Some(menu_ui.composer_text())
                }
                MenuKey::Down => {
                    menu_ui.slash_select(1);
                    Some(menu_ui.composer_text())
                }
                // Accept completes the composer to the highlighted command (or `None` if the menu
                // somehow closed) — the caller needs that text to update its buffer.
                MenuKey::Accept => menu_ui.slash_accept(),
                // Tab (T-54): extend to the unambiguous completion. Routed here (not the free
                // `slash_menu::complete`) so the file-path source can resolve against the cwd.
                MenuKey::Complete => menu_ui.slash_complete(),
                MenuKey::Dismiss => {
                    menu_ui.slash_dismiss();
                    Some(menu_ui.composer_text())
                }
                // #253: the open menu owns the jump keys, so PgUp/PgDn move the HIGHLIGHT down
                // the list instead of scrolling the transcript behind it, and Home/End reach the
                // ends of the list rather than the ends of the composer.
                MenuKey::PageUp => {
                    menu_ui.slash_select_page(-1, menu_ui.slash_menu_page());
                    Some(menu_ui.composer_text())
                }
                MenuKey::PageDown => {
                    menu_ui.slash_select_page(1, menu_ui.slash_menu_page());
                    Some(menu_ui.composer_text())
                }
                MenuKey::First => {
                    menu_ui.slash_select_to(0);
                    Some(menu_ui.composer_text())
                }
                MenuKey::Last => {
                    menu_ui.slash_select_to(usize::MAX);
                    Some(menu_ui.composer_text())
                }
            }
        },
        move |code, mods| -> ModalRoute {
            // #387: a modal owns the PLAIN arrows, but the agent-cycle chords are composer
            // bindings, not dialog verbs. `shift+↓`/`ctrl+↓` (and their `↑` forms) were consumed
            // here in EVERY modifier state, so a prompt on screen made the agent view unreachable
            // — the operator's live report: both chords dead while a background child ran and the
            // lead was idle, and the same chord working the moment `Esc` answered the dialog.
            // Decline those four chords so the composer path below runs; with no modal open this
            // closure answers `NotOpen` anyway, so only the modal case changes.
            let cycle_arrow = matches!(
                code,
                crossterm::event::KeyCode::Up | crossterm::event::KeyCode::Down
            );
            let cycle_mod = mods.contains(crossterm::event::KeyModifiers::SHIFT)
                || mods.contains(crossterm::event::KeyModifiers::CONTROL);
            if cycle_arrow && cycle_mod {
                return ModalRoute::NotOpen;
            }
            // #942: a dialog that opened OVER typing already under way draws itself but does not
            // take the keyboard — every key keeps going to the composer, so the operator finishes
            // the line they were writing and Enter still sends it. Tab or a plain arrow TAKES the
            // dialog on purpose: it arms and the key is CONSUMED, so the taking key only takes. A
            // key that armed and then acted would be two things at once — `Tab` is also
            // `QuestionKey::Next`, so at the first of several questions it would page past one
            // unseen, and an arrow would move a cursor the operator has not looked at yet. An open
            // typed-answer field is exempt, being the editor itself.
            //
            // #958: `Esc` while held drops the hold and nothing else. Letting it fall through would
            // reach the composer path, whose own rule reads a single Esc as "abort the streaming
            // turn" — and a turn is always running behind a dialog, so one Esc would kill the turn
            // the operator is waiting on while the line stayed typed. Arming is exactly "drop the
            // hold"; the NEXT Esc then reaches the dialog and cancels, as it did before.
            if modal_ui.dialog_holds_keyboard() && !modal_ui.question_is_typing() {
                if matches!(
                    code,
                    crossterm::event::KeyCode::Tab
                        | crossterm::event::KeyCode::Esc
                        | crossterm::event::KeyCode::Up
                        | crossterm::event::KeyCode::Down
                        | crossterm::event::KeyCode::Left
                        | crossterm::event::KeyCode::Right
                ) {
                    modal_ui.arm_dialog();
                    return ModalRoute::Consumed;
                } else if matches!(code, crossterm::event::KeyCode::Char(_))
                    && (mods.contains(crossterm::event::KeyModifiers::CONTROL)
                        || mods.contains(crossterm::event::KeyModifiers::ALT))
                {
                    // `ctrl+c` and friends stay answers for the dialog, so a held prompt is never
                    // un-refusable from the composer. None of them ALLOW anything (#958): the dialog
                    // table binds only Enter (confirm) and shift+Tab (allow-always cursor move), and
                    // `ctrl+e` (explain) resolves nothing, so a chord can at most refuse.
                } else {
                    return ModalRoute::NotOpen;
                }
            } else if modal_ui.modal_is_question()
                && !modal_ui.question_is_typing()
                && matches!(code, crossterm::event::KeyCode::Char(_)
                    if !mods.contains(crossterm::event::KeyModifiers::CONTROL)
                        && !mods.contains(crossterm::event::KeyModifiers::ALT))
            {
                // #942 (b): a question dialog with no draft behind it still answers to the arrows,
                // Enter and Esc, but a line of ordinary letters is never a choice — it is the start
                // of a message, so it goes to the composer and the dialog holds from here. This
                // stays off the PERMISSION dialog because there a letter already means something:
                // `y` on the workspace-trust prompt is the explicit yes (#495).
                //
                // #958: a DIGIT is a letter here too. The options are drawn numbered, but a number
                // is not a choice — the dialog has no digit key, so a digit used to end in
                // `_ => None` and be swallowed as "no meaning", losing the opening character of
                // `3 things to change`. Digits keep their meaning on the PERMISSION dialog, which
                // has its own table below.
                modal_ui.dialog_took_typing();
                return ModalRoute::NotOpen;
            }
            // #247: a MODAL owns the keyboard while it is open. `Up`/`Down` navigate, `Enter`
            // confirms, `Esc` cancels; anything else is swallowed so it cannot leak into the composer
            // behind the overlay. Esc always gets the user out. Resolution is reported to the driver
            // as an `InputEvent`.
            if modal_ui.modal_is_permission() {
                match code {
                    crossterm::event::KeyCode::Up => {
                        modal_ui.dialog_move(-1);
                        return ModalRoute::Consumed;
                    }
                    crossterm::event::KeyCode::Down => {
                        modal_ui.dialog_move(1);
                        return ModalRoute::Consumed;
                    }
                    _ => {}
                }
                if let Some(k) = to_keymap_key(&modal_keymap, code, mods) {
                    if let Some(decision) = modal_ui.apply_dialog_key(k) {
                        return ModalRoute::Resolved(InputEvent::PermissionResolved { decision });
                    }
                }
                return ModalRoute::Consumed;
            }
            if modal_ui.modal_is_rewind() {
                match code {
                    crossterm::event::KeyCode::Up => {
                        modal_ui.rewind_move(-1);
                        return ModalRoute::Consumed;
                    }
                    crossterm::event::KeyCode::Down => {
                        modal_ui.rewind_move(1);
                        return ModalRoute::Consumed;
                    }
                    _ => {}
                }
                if let Some(k) = to_keymap_key(&modal_keymap, code, mods) {
                    if let Some(choice) = modal_ui.apply_rewind_key(k) {
                        return ModalRoute::Resolved(InputEvent::RewindResolved { choice });
                    }
                }
                return ModalRoute::Consumed;
            }
            // #507: the `/model` picker owns Up/Down/Enter/Esc while it is open. The resolution is
            // carried to the driver, which applies it (the renderer only reports the row).
            if modal_ui.modal_is_model() {
                match code {
                    crossterm::event::KeyCode::Up => {
                        modal_ui.model_move(-1);
                        return ModalRoute::Consumed;
                    }
                    crossterm::event::KeyCode::Down => {
                        modal_ui.model_move(1);
                        return ModalRoute::Consumed;
                    }
                    _ => {}
                }
                if let Some(k) = to_keymap_key(&modal_keymap, code, mods) {
                    if let Some(choice) = modal_ui.apply_model_key(k) {
                        return ModalRoute::Resolved(InputEvent::ModelResolved { choice });
                    }
                }
                return ModalRoute::Consumed;
            }
            // #589: the `/takeover session` picker. Its keys cannot come from the dialog map —
            // the issue asks for `j`/`k` beside the arrows, `q`, `/` to filter, `i`/`t`, and
            // Space — and `to_keymap_key` normalises letters through the keymap, so the raw key is
            // translated here instead. Every key while it is open belongs to it.
            if modal_ui.modal_is_session() {
                use crossterm::event::{KeyCode as C, KeyModifiers as M};
                let named = match code {
                    C::Enter => jack_tui::KeyCode::Enter,
                    C::Esc => jack_tui::KeyCode::Esc,
                    C::Up => jack_tui::KeyCode::Up,
                    C::Down => jack_tui::KeyCode::Down,
                    C::PageUp => jack_tui::KeyCode::PageUp,
                    C::PageDown => jack_tui::KeyCode::PageDown,
                    C::Backspace => jack_tui::KeyCode::Backspace,
                    C::Char(c) => jack_tui::KeyCode::Char(c),
                    // A key the picker has no meaning for is swallowed, never leaked behind it.
                    _ => return ModalRoute::Consumed,
                };
                let key = jack_tui::Key {
                    code: named,
                    ctrl: mods.contains(M::CONTROL),
                    alt: mods.contains(M::ALT),
                    shift: mods.contains(M::SHIFT),
                };
                if let Some(choice) = modal_ui.apply_session_key(key) {
                    return ModalRoute::Resolved(InputEvent::SessionResolved { choice });
                }
                return ModalRoute::Consumed;
            }
            // #847: the listings menu owns EVERY key while it is open — it is a full-frame surface,
            // so nothing behind it is reachable. The raw key is translated exactly as the session
            // picker's is (its grammar is wider than the dialog map's), and a resolved action
            // reaches the driver, which performs it and keeps the menu up unless told to close.
            if modal_ui.modal_is_menu() {
                use crossterm::event::{KeyCode as C, KeyModifiers as M};
                let named = match code {
                    C::Enter => jack_tui::KeyCode::Enter,
                    C::Esc => jack_tui::KeyCode::Esc,
                    C::Tab => jack_tui::KeyCode::Tab,
                    C::Up => jack_tui::KeyCode::Up,
                    C::Down => jack_tui::KeyCode::Down,
                    C::Left => jack_tui::KeyCode::Left,
                    C::Right => jack_tui::KeyCode::Right,
                    C::Backspace => jack_tui::KeyCode::Backspace,
                    C::Char(c) => jack_tui::KeyCode::Char(c),
                    // A key the menu has no meaning for is swallowed, never leaked behind it.
                    _ => return ModalRoute::Consumed,
                };
                let key = jack_tui::Key {
                    code: named,
                    ctrl: mods.contains(M::CONTROL),
                    alt: mods.contains(M::ALT),
                    shift: mods.contains(M::SHIFT),
                };
                if let Some(action) = modal_ui.apply_menu_key(key) {
                    return ModalRoute::Resolved(InputEvent::MenuKey { action });
                }
                return ModalRoute::Consumed;
            }
            // #431: the `AskUserQuestion` dialog. Its own verbs, so it never borrows the permission
            // prompt's keys: ↑/↓ move, Tab/→ and shift+Tab/← page between questions, Enter selects
            // or toggles, Esc declines. `Receive` here is deliberate: unlike the permission dialog,
            // a question has no deny decision, so a key with no meaning is swallowed.
            //
            // #792: the dialog no longer covers the transcript, so the operator must be able to
            // READ the text above it while it is open. The paging keys are declined to the ordinary
            // scroll path below — they move the transcript and leave the dialog up, exactly as they
            // always move it when nothing is open.
            if modal_ui.modal_is_question() {
                use jack_tui::QuestionKey;
                // #899: while the inline `Type something.` field is open, printable keys are TEXT
                // for that field, not dialog verbs — checked before the key table below so a
                // letter never gets swallowed as "no meaning".
                if modal_ui.question_is_typing() {
                    match code {
                        // `ctrl+h` is backspace's other spelling. It is matched INSIDE the `Char`
                        // arm: a bare `Char(c)` pattern swallows every character, so a separate
                        // `Char('h')` arm after it can never be reached.
                        crossterm::event::KeyCode::Char(c) => {
                            if mods.contains(crossterm::event::KeyModifiers::CONTROL) {
                                if c == 'h' {
                                    modal_ui.question_backspace();
                                }
                            } else {
                                modal_ui.question_type(c);
                            }
                            return ModalRoute::Consumed;
                        }
                        crossterm::event::KeyCode::Backspace => {
                            modal_ui.question_backspace();
                            return ModalRoute::Consumed;
                        }
                        _ => {}
                    }
                }
                let key = match code {
                    crossterm::event::KeyCode::Up => Some(QuestionKey::Up),
                    crossterm::event::KeyCode::Down => Some(QuestionKey::Down),
                    crossterm::event::KeyCode::Right => Some(QuestionKey::Next),
                    crossterm::event::KeyCode::Left => Some(QuestionKey::Back),
                    crossterm::event::KeyCode::Tab
                        if mods.contains(crossterm::event::KeyModifiers::SHIFT) =>
                    {
                        Some(QuestionKey::Back)
                    }
                    crossterm::event::KeyCode::Tab => Some(QuestionKey::Next),
                    crossterm::event::KeyCode::Enter => Some(QuestionKey::Select),
                    crossterm::event::KeyCode::Esc => Some(QuestionKey::Cancel),
                    crossterm::event::KeyCode::PageUp
                    | crossterm::event::KeyCode::PageDown
                    | crossterm::event::KeyCode::Home
                    | crossterm::event::KeyCode::End
                        if !modal_ui.question_is_typing() =>
                    {
                        return ModalRoute::NotOpen
                    }
                    _ => None,
                };
                if let Some(outcome) = key.and_then(|k| modal_ui.apply_question_key(k)) {
                    return ModalRoute::Resolved(InputEvent::QuestionResolved { outcome });
                }
                return ModalRoute::Consumed;
            }
            // T-41: the permissive-mode opt-in. Up/Down move, Enter confirms, Esc cancels (and
            // Ctrl-C answers no) — the answer is carried to the driver, which flips the mode.
            if modal_ui.modal_is_mode_confirm() {
                match code {
                    crossterm::event::KeyCode::Up => {
                        modal_ui.mode_confirm_move(-1);
                        return ModalRoute::Consumed;
                    }
                    crossterm::event::KeyCode::Down => {
                        modal_ui.mode_confirm_move(1);
                        return ModalRoute::Consumed;
                    }
                    _ => {}
                }
                if let Some(k) = to_keymap_key(&modal_keymap, code, mods) {
                    if let Some(accepted) = modal_ui.apply_mode_confirm_key(k) {
                        return ModalRoute::Resolved(InputEvent::ModeConfirmResolved { accepted });
                    }
                }
                return ModalRoute::Consumed;
            }
            // #398: the `/restart` (and `RequestRestart`) confirmation. Up/Down move the `❯`
            // cursor, Enter confirms the highlighted row, Esc (and Ctrl-C through the live table)
            // declines; the answer is carried to the driver, which consumes an approval. The dialog
            // opens on `1. Not now`, so a bare Enter declines — approving takes a cursor move to
            // option 2 (`Restart now`) first.
            if modal_ui.modal_is_restart() {
                match code {
                    crossterm::event::KeyCode::Up => {
                        modal_ui.restart_move(-1);
                        return ModalRoute::Consumed;
                    }
                    crossterm::event::KeyCode::Down => {
                        modal_ui.restart_move(1);
                        return ModalRoute::Consumed;
                    }
                    _ => {}
                }
                if let Some(k) = to_keymap_key(&modal_keymap, code, mods) {
                    if let Some(accepted) = modal_ui.apply_restart_key(k) {
                        return ModalRoute::Resolved(InputEvent::RestartResolved { accepted });
                    }
                }
                return ModalRoute::Consumed;
            }
            ModalRoute::NotOpen
        },
        // T-40: the mode cycle reaches the renderer's indicator, so the badge follows the key.
        move |label| mode_ui.set_permission_mode(label),
        // T-41: the key reader opens the opt-in dialog before the mode ever flips.
        move || mode_confirm_ui.render_mode_confirm(),
        // T-44: `ctrl+o` toggles the full-screen transcript scrollback view (renderer-owned state).
        // In quiet mode the same key expands or collapses one row instead.
        move || transcript_ui.toggle_row_or_transcript(),
        move || full_transcript_ui.toggle_transcript_screen(),
        // T-24: `ctrl+r` collapses/expands the rendered thinking block (renderer-owned rows).
        move || thinking_ui.toggle_thinking(),
        // #319: `ctrl+g` expands the last finished tool card; `esc` closes it.
        move || card_pager_ui.toggle_card_pager(),
        move || card_pager_query.card_pager_open(),
        // #387: cycle the transcript pane through the active agents and back to main.
        move |delta| agent_cycle_ui.cycle_agent(delta),
        move || agent_main_ui.to_main(),
        move || agent_query_ui.agent_view_open(),
        // #358: `tab` / `shift+tab` move the block-focus marker and `enter`/`esc` use it. The
        // renderer owns which rows are collapsible, so the reader only forwards the intent.
        move |key| block_ui.block_key(key),
        // #363: a held mouse drag owns `esc` — cancelling it copies nothing. `false` means no drag
        // was open, so the key keeps its usual meaning below.
        move || cancel_ui.cancel_selection(),
        // #550: `ctrl+shift+c` copies the LAST ANSWER'S SOURCE (the markdown the model wrote, not
        // the rendered screen) to the clipboard. `false` means there is no answer yet, so the
        // operator is told rather than left wondering whether the chord fired.
        move || copy_source_ui.copy_last_answer_source(),
        // #788: `ctrl+shift+c` with a framed block on screen opens the block-number picker; the
        // digits then choose one and `esc` closes it without copying.
        move || block_copy_begin_ui.begin_block_copy(),
        move |digit| block_copy_digit_ui.take_block_digit(digit),
        move || block_copy_cancel_ui.cancel_block_copy(),
        move || block_copy_pending_ui.pending_block_copy(),
        // #550: the transcript screen is the one place a bare `y` is not text — the composer is not
        // on screen and not being typed into, so `y` yanks the last answer's source there.
        move || transcript_screen_ui.transcript_screen(),
        // #472: `ctrl+p` expands/collapses the running children's raw tool calls (renderer-owned).
        move || agent_detail_ui.toggle_agent_detail(),
        // #295 gap 4: `ctrl+t` opens/closes the model's live task list (renderer-owned).
        move || task_list_ui.toggle_task_list(),
        move || task_list_query.task_list_open(),
        // #295 gap 2b: `ctrl+b` opens/closes the live background-task list (renderer-owned). A
        // session with nothing detached ignores the key rather than opening an empty panel.
        move || background_list_ui.toggle_background_tasks(),
        move || background_list_query.background_list_open(),
        // #617: an open panel owns the arrows — they move its selection, so the marked row is the
        // row the stop key acts on.
        move |delta| background_move_ui.background_move_selection(delta),
        move || background_selected_query.background_selected_row(),
        // #178: say so when a herdr envelope's body is unrecoverable, rather than submitting
        // mangled JSON. `push_notice` is the synchronous path reachable from this thread.
        move |message| json_ui.push_notice(message),
        // #745: `ctrl+l` — the renderer half. `redraw_screen` drops ratatui's cached buffer and
        // repaints every cell, so a stray write (a tool that reached `/dev/tty`, a notice printed
        // while the pane was live) cannot survive it. The reader has already re-asserted raw mode
        // by the time this runs, so the operator's next keystroke is interpreted again.
        move || json_redraw.redraw_screen(),
        // #772 §2: `enter` on an empty composer with the panel up opens the selected row live;
        // the reader only asks, the renderer resolves the row and the view it opens.
        move || background_open_ui.open_background_row(),
        move || tail_query.tail_view_open(),
        // #547: `ctrl+y` — take the pending `!`-review suggestion for the composer.
        move || suggestion_ui.take_suggestion(),
    );
    // #513 + #881: the reader thread now owns the tty, so the composer takes keys from HERE.
    // Clearing the state is what stops the screen saying `starting…` the instant keys are read.
    //
    // #881 is why this moved up: the SAGE node, the hunch judge, the MCP servers and the tool set
    // now run BELOW this line, so a slow node or judge can no longer hold the operator unable to
    // type (the 180 s cold start). The splash is deliberately NOT frozen here — it belongs to the
    // load that follows, so `splash_loaded` is called at the end of it (#839/#870, gate158).
    ui.set_input_live(true);
    // #428: the composer now accepts keys — this is the real "composer up" boundary, earlier than
    // `jack-turn: start` by however long the operator takes to type.
    crate::startup_overlap::log_step("composer-live", "end", Some(composer_live_step.elapsed()));
    let setup_overlap = jack_config::session_setup_overlap_from_env();
    let deferred_notices = crate::startup_overlap::DeferredNotices::start(setup_overlap, || {
        // #428: this collection runs on the `jack-startup-notices` thread when the overlap is on,
        // and the settle hook (`startup-settle`) is what waits for it. Bracket it so the wait is
        // attributable to the notices rather than only visible as a total. Both phases are
        // emitted from whichever thread runs the collection.
        let notices_step = std::time::Instant::now();
        crate::startup_overlap::log_step("startup-notices", "start", None);
        let lines: Vec<String> = [
            crate::sage::startup_notice(),
            crate::sage::review_notice(),
            crate::sage_node::first_setup_notice(),
            crate::sage_node::embed_notice(),
            crate::sage_node::rerank_notice(),
            // #436 S3: an ENABLED gate whose judge did not start would otherwise commit facts
            // unjudged in silence. `None` whenever the gate is off or the judge is healthy.
            crate::sage_node::judge_notice(),
        ]
        .into_iter()
        .flatten()
        .collect();
        crate::startup_overlap::log_step("startup-notices", "end", Some(notices_step.elapsed()));
        lines
    });
    // One SAGE surface for the whole session (#303 S2): the tool set and the turn-end memory
    // capture talk through the same client.
    let sage_step = std::time::Instant::now();
    crate::startup_overlap::log_step("sage-surface", "start", None);
    // #730: the same step, on the footer's startup row. The `log_step` calls in this function are
    // the launch's own record of what it is doing; the footer reads the step names off the same
    // sites through `startup_step_label` so the two can never disagree about what is running.
    ui.set_startup_step(Some(&startup_step_label("sage-surface")));
    let sage_surface = crate::sage::session_surface();
    ui.set_startup_step(None);
    crate::startup_overlap::log_step("sage-surface", "end", Some(sage_step.elapsed()));
    crate::sage::register_with(&mut set, sage_surface.clone());
    // #680: same withholding as the `--print` launcher, from the same session surface.
    //
    // #885: the names are KEPT, not consumed by the logging loop below — they are the session's
    // record of what it took away, and the set the turn boundary re-reads to hand back exactly
    // those when the node comes up. A `WebSearch` with no backend stays withheld for the session:
    // the browser is a launch-time fact, unlike the node, which can start late.
    let withheld = crate::surface::withhold_unavailable_backends(
        &mut set,
        sage_surface.is_live(),
        jack_tools::availability::websearch_backend_available(),
    );
    let mut withheld_names: std::collections::BTreeSet<String> =
        withheld.iter().map(|(name, _)| name.clone()).collect();
    for (name, reason) in withheld {
        jack_provider::debug::log(&format!("tool withheld (#680): {name} — {reason}"));
    }
    // #697: same launch notice as `--print`, but the TUI owns the screen — a line written to
    // stderr here would land on the composer row, so it goes to the debug log.
    if let Some(line) = crate::sage::memory_tier_notice() {
        jack_provider::debug::log(&line);
    }
    // #726: the memory switch takes the same route for the same reason — the TUI owns the screen.
    if let Some(line) = jack_config::memory_mode_notice() {
        jack_provider::debug::log(&line);
    }
    // #851: an unreadable local-build switch value, said once for the same reason.
    if let Some(line) = jack_config::no_local_build_notice() {
        jack_provider::debug::log(&line);
    }
    // The discovered servers, connected once for the session — ONE builder with `-p` and `jack mcp
    // list` (#917). Before this the interactive path connected `--mcp-config` only, so every
    // settings-layer and plugin-root `.mcp.json` server was silently absent from a TUI session
    // while `-p` in the same folder reached it.
    // #431: `mcp_sessions` is what the MCP resource tools read through; it lives for the session.
    let mut mcp_sessions: Vec<Arc<jack_mcp::ServerSession>> = Vec::new();
    // #694: the servers this session's config declared eager (see `turn::config_eager_specs`).
    let mut config_eager: Vec<String> = Vec::new();
    // `context_for`, not `context`: this session already holds both, and re-reading the process env
    // would let it discover from a different layer set than the one it was launched with.
    let mcp_ctx = crate::dump::context_for(&config_home, &cwd).expect("cwd and config home known");
    let discovered_servers = match crate::dump::discover_session_servers(
        &mcp_ctx,
        mcp_config,
        strict_mcp_config,
        plugin_dirs,
    ) {
        Ok(servers) => servers,
        Err(code) => return code,
    };
    let (mut mcp_tools, mut mcp_defs, mut mcp_instructions) = if discovered_servers.is_empty() {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        // One string, connected once: the bridge keys servers off this map, so per-server
        // `env`/`type`/`url` survive (the flattened listing shape drops them).
        // #730: the MCP connect is the step the operator actually sees during a slow launch, so
        // name it and the servers being waited on — a slow one is then identifiable on the footer.
        let mcp_step =
            startup_step_label_mcp(discovered_servers.iter().map(|(name, _)| name.as_str()));
        let cfg = serde_json::json!({
            "mcpServers": discovered_servers
                .into_iter()
                .collect::<serde_json::Map<String, serde_json::Value>>(),
        })
        .to_string();
        // #694: read the eager declarations off the string about to be connected.
        config_eager.extend(crate::turn::config_eager_specs(&cfg));
        ui.set_startup_step(Some(&mcp_step));
        match crate::turn::connect_mcp_servers(&cfg).await {
            Ok(connected) => {
                mcp_sessions.extend(connected.sessions);
                (connected.tools, connected.defs, connected.instructions)
            }
            Err(msg) => {
                eprintln!("error: discovered MCP servers: {msg}");
                return ExitCode::from(1);
            }
        }
    };
    ui.set_startup_step(None);
    // #315: the built-in roster, resolved from the settings layers read above (local → project →
    // user). `Default` hands over descriptors only — no process starts until a tool call needs it.
    let mut builtin_mcp: Option<Arc<crate::builtin_mcp::Lazy>> = None;
    let mut builtin_defs: Vec<jack_provider::ToolDefinition> = Vec::new();
    match crate::builtin_mcp::setting(&settings_layers) {
        crate::builtin_mcp::Setting::Disabled => {}
        crate::builtin_mcp::Setting::Overridden(entry) => {
            let mut servers = serde_json::Map::new();
            servers.insert(crate::builtin_mcp::SQUIRE.to_string(), entry);
            let cfg = serde_json::json!({ "mcpServers": servers }).to_string();
            match crate::turn::connect_mcp_servers(&cfg).await {
                Ok(connected) => {
                    // #694: a settings-level squire entry honours the same `"eager": true` key.
                    config_eager.extend(crate::turn::config_eager_specs(&cfg));
                    mcp_tools.extend(connected.tools);
                    mcp_defs.extend(connected.defs);
                    mcp_instructions.extend(connected.instructions);
                    mcp_sessions.extend(connected.sessions);
                }
                Err(msg) => {
                    eprintln!("error: mcpServers.squire: {msg}");
                    return ExitCode::from(1);
                }
            }
        }
        crate::builtin_mcp::Setting::Default => {
            let lazy = Arc::new(crate::builtin_mcp::Lazy::new(crate::builtin_mcp::squire()));
            builtin_defs = lazy.defs().to_vec();
            builtin_mcp = Some(lazy);
        }
    }
    // #348: a removed tool is neither advertised nor POOLED — `find_tools` loads from the pool.
    crate::surface::without_removed(&mut mcp_defs, denied.removed());
    crate::surface::without_removed(&mut builtin_defs, denied.removed());
    // #431: the MCP resource tools, present only when a server actually connected. Registered into
    // the set (so dispatch reaches them through the runtime) and pushed to `mcp_defs` BEFORE the
    // catalogue is extended, so they join the deferred pool with the bridged tools as one list.
    crate::turn::register_resource_tools(&mut set, &mut mcp_defs, mcp_sessions, denied.removed());
    tools.extend(builtin_defs.iter().cloned());
    tools.extend(mcp_defs.iter().cloned());
    // §7 (#305): the selector over the final catalogue, then re-advertise so `find_tools` is on
    // the list the turn sends. MCP tools are the main thing deferred, so they must join the pool.
    // #443: one session-scoped judge. The deferred selector's stage-2 gate holds this transport, and
    // the agent below is armed from the SAME one via `with_session_judges`, so the session runs one
    // Hunch child instead of one per site.
    let hunch_step = std::time::Instant::now();
    crate::startup_overlap::log_step("hunch-smoke", "start", None);
    let judges = jack_dynmem::SessionJudge::resolve(
        jack_dynmem::judge_config(),
        jack_dynmem::JudgeProvision::from_env(),
        Some(model.as_str()),
        jack_dynmem::sink(),
    );
    crate::startup_overlap::log_step("hunch-smoke", "end", Some(hunch_step.elapsed()));
    // #454: a failed startup smoke already wrote the reason to the judge's sink; surface the
    // verdict on the pre-screen line too, so an unavailable Hunch judge is never silent.
    if let Some(reason) = judges.unavailable_reason() {
        crate::sage_node::hunch_unavailable_notice(reason);
    }
    // #764: fill the `WatchOutput` judge slot taken at registration (it is empty only until here).
    // Same transport as every other judge, and one `Arc` clone of it: the slot is what the tool
    // already holds, so a watcher armed on any later turn is judged.
    watch_judge.set(Arc::new(crate::watch_hunch::HunchWatchJudge::new(
        judges.transport(),
    )));
    let selector = crate::deferred::arm_shared(&mut set, &tools, judges.transport(), &config_eager);
    // #696 item 1: attach the session's output observer to the `Bash` this set already holds — the
    // same wiring as the `-p`/held path, through the shared slot so `Bash` keeps its #680 ledger.
    // Off unless `JACK_BASH_OBSERVE` is truthy; an unfilled slot means every look is `Continue`.
    if jack_config::bash_observe_from_env() {
        set.set_output_observer(Arc::new(crate::observe_hunch::HunchObserver::new(
            judges.transport(),
        )));
    }
    // `arm` registers `find_tools` AFTER the removal ran; re-apply it (#348).
    set.disallow(denied.removed());
    tools = crate::surface::advertised_tool_definitions(&set, denied.removed());
    // #431: the re-advertise already emitted everything registered in the set — including the MCP
    // resource tools — so the vectors are re-appended without re-adding a name the request carries.
    crate::surface::extend_absent(&mut tools, mcp_defs.clone());
    crate::surface::extend_absent(&mut tools, builtin_defs.clone());
    // #315: the built-in squire roster is only known once its server has started, so the
    // deferred catalogue is widened from it at the top of each later turn.
    if let Some(lazy) = &builtin_mcp {
        selector.with_live_roster(Arc::clone(lazy) as Arc<dyn crate::deferred::LiveRoster>);
    }
    // #341: the eager/loaded split is bounded by the catalogue this launch actually advertises —
    // `arm` ran before `find_tools` existed in it. Without this the `--debug` preload line claims
    // tools the request does not carry (a default build has no `Grep`).
    crate::deferred::sync_catalogue(&selector, &tools);
    // #885: the set is shared, so the turn boundary below can re-register a withheld tool and have
    // the runtime dispatch it — over the SAME cell rather than a rebuilt runtime, which would lose
    // the engine, cwd and trust resolved above.
    let shared_set = Arc::new(std::sync::RwLock::new(set));
    let runtime = jack_tools::ToolRuntime::over_shared(
        Arc::clone(&shared_set),
        engine.clone(),
        cwd.clone(),
        trust,
    )
    .with_shared_workspace_roots(Arc::clone(&latch_roots));

    let mut agent_config = AgentConfig {
        // Cloned, not moved: the `prompt` hook transport below names this same resolved model
        // (#572 §5), and it is built after this struct.
        model: model.clone(),
        max_turns: None,
        ..Default::default()
    };
    // #167: the resolved `--effort` level (default `high`) rides to the provider as
    // `output_config.effort` on the interactive path too — same value the TUI could read back.
    agent_config.effort = Some(effort.to_string());
    // #220: the lead is the session's MAIN thread; the fold's per-thread caches key to it. The one
    // `Agent` is reused across turns, so the stable prefix survives between folds within a session.
    agent_config.session_id = Some(plan.id.clone());
    // #220 slice 4: session-scoped recall by default (two sessions in one cwd/store never recall
    // each other); `JACK_DYNMEM_SCOPE=project` opts back into whole-cwd recall.
    agent_config.dynmem_scope = jack_core::dynmem::scope_mode_from_env();
    // #385: the model's window, when the deployment declares it (`JACK_CONTEXT_WINDOW`); absent,
    // the fold keeps the shipped assumption. The in-turn token limits are derived from it.
    agent_config.context_window = jack_core::dynmem::context_window_from_env();
    // #680 Lever A: the output token cap, when the deployment declares it
    // (`JACK_MAX_OUTPUT_TOKENS`); absent, the shipped `DEFAULT_MAX_TOKENS` stands. Resolved once
    // here for the same reason the window is: it is the `max_tokens` sent on every request AND
    // the reservation the fold's engagement ruler is computed against.
    agent_config.max_tokens =
        jack_core::dynmem::max_output_tokens_from_env().unwrap_or(AgentConfig::DEFAULT_MAX_TOKENS);
    // #680 Lever B: the per-round thinking policy, when the deployment declares it
    // (`JACK_THINK_POLICY=adaptive`); absent, no round states a mode and every request is exactly
    // what it was before the policy existed. Resolved once per run, like the window above.
    agent_config.think_policy = jack_core::think_policy::ThinkPolicy::from_env();
    // #431 (T2-5): hand the renderer the SAME declared window so the live status row can paint the
    // payload's `context_window.used_percentage`. Undeclared ⇒ `None`: the shipped 200k default is
    // a fold assumption, not a measurement (provenance #385), so the row paints no percentage
    // rather than one derived from an unmeasured window.
    ui.set_context_window(agent_config.context_window.map(|window| window as u64));
    // §11.5 auto-dispatch (#303 S1/#390): the trial settings file can pin the enforcement gate
    // (`autoDispatchGate`), explicit settings outranking the environment; the directive switch and
    // the cap keep the env/default resolution. The interactive session is not headless;
    // `--permission-mode plan` is read-only reasoning and never dispatches.
    let mut dispatch_settings = jack_core::DispatchSettings::resolve(
        crate::session_facts::auto_dispatch_gate(&settings_layers),
        |key| std::env::var(key).ok(),
    );
    dispatch_settings.plan_mode = permission_mode == Some("plan");
    agent_config.dispatch = dispatch_settings.clone();
    // #169: "nobody is at a keystroke", from the SAME `--name` test that decides the asker above
    // (#551 `is_unattended`), so the tree keeps one definition of unattended. `headless` is NOT it:
    // that flag means "this process exits at the end and would kill its workers", which is false
    // for a fleet lane that stays up between turns. The empty-reply escape keys on this, so a lane
    // that hits a burst backs off and re-fires instead of closing the turn and idling all night.
    agent_config.unattended = unattended;
    // §10.2 turn-end verification gate (#303 S3/#445): resolved from the environment
    // (`JACK_VERIFY_GATE`, `JACK_VERIFY_CONFIRM`, `JACK_VERIFY_PREGATE_TOOLS`). A normal install
    // runs it ON; an explicit `JACK_VERIFY_GATE=0` (or another falsy spelling) is the off switch,
    // and an explicit `=1` from an existing launcher keeps it on.
    let verify_settings = jack_core::VerificationSettings::from_env();
    agent_config.verify = verify_settings.clone();
    // #658: the same resolution the `-p` turn makes, so an interactive session and a headless run
    // answer a malformed tool call the same way. `JACK_MALFORMED_TOOL_CALL_ROUNDS` sets the number
    // of corrective rounds; the loop reads it from `self.config.malformed`.
    agent_config.malformed = jack_core::malformed::MalformedSettings::from_env();
    // #767: the interactive forward-intent re-prompt. ON by default — a session that announces
    // "Next is the health check" and stops used to sit idle with open objectives — with
    // `JACK_FORWARD_INTENT_CONTINUE=0` as the operator's off switch.
    agent_config.narration = jack_core::narration::NarrationSettings::from_env();
    // #277 witness (hidden): `--resident-stats <budget_kib>` samples the release on both sides at
    // each prompt and lowers the budget so the pass is reachable in a bounded number of prompts.
    // `None` is every ordinary launch — no sampling line, shipped 64 MiB budget.
    agent_config.resident_stats_kib = resident_stats;
    // The system prompt a turn sends (#335): the assembled prompt from this session's resolved
    // facts, or the #155 S1 `--system-prompt` override, plus the #187 skills section — the same
    // composition the `-p` turn and `--dump-system-prompt` use (`crate::session_facts`).
    let skills_step = std::time::Instant::now();
    crate::startup_overlap::log_step("skills-catalog", "start", None);
    let facts = crate::session_facts::build_facts(&crate::session_facts::SessionConfig {
        cwd: cwd.clone(),
        config_home: config_home.clone(),
        layers: settings_layers.clone(),
        model: agent_config.model.clone(),
        extra_dirs: add_dir.iter().map(|d| d.display().to_string()).collect(),
        connected_mcp: mcp_instructions,
        memory_tier: crate::sage::SageSurface::memory_tier_is_live(),
        // #168: the resolved plan id, so the prompt names this session's own transcript.
        session_id: Some(plan.id.clone()),
    });
    agent_config.system = Some(crate::session_facts::compose(
        system,
        system_append,
        &facts,
        &config_home,
        &cwd,
        plugin_dirs,
    ));
    crate::startup_overlap::log_step("skills-catalog", "end", Some(skills_step.elapsed()));
    // #515 recurrence: the same `# Language` bytes, re-asserted as the LAST system bytes on
    // every model call. Not part of the dump: the nudge/stub/directive blocks are per-call too.
    agent_config.language_anchor = crate::session_facts::language_anchor(system, &facts);
    // #615: the configured language, restated at the request's ABSOLUTE tail as its own trailing
    // message (#431) — see `session_facts::response_language`. The anchor above is the last *system*
    // byte, read before the conversation begins; the conversation follows it and carries the recall
    // and cue blocks on the live ask's own tail, which is the seat recency actually rewards.
    agent_config.response_language = crate::session_facts::response_language(system, &facts);
    // #306 S2 (note 15456 R1): the registry is the ONE wake point. The dispatcher deposits the
    // report and THEN finishes the entry, so this wake observes a non-empty `reports_inbox`.
    //
    // #295 gap 2: the same wake carries the live detached-children count to the status row. It is
    // the SAME callback, not a second `on_change` — `TaskRegistry::on_change` REPLACES the previous
    // callback, so installing a second one here would silently drop the report wake above and
    // completions would stop being delivered. The registry is reached through a `Weak`: holding an
    // `Arc` in its own callback would make the registry own itself and leak the session.
    // #295 gap 2b: the same wake also carries the live detached children as ROWS, so the count the
    // status row draws has a list behind it. Same callback again, for the same reason — a second
    // `on_change` would replace this one and drop both the report wake and the count. The count is
    // passed as the row count from the ONE registry read, so the figure and the list cannot
    // disagree even if a child finishes between the two.
    {
        let wake = Arc::clone(&report_wake);
        let tasks_weak = Arc::downgrade(&tasks);
        let count_tx = tree_tx.clone();
        tasks.on_change(move || {
            if let Some(tasks) = tasks_weak.upgrade() {
                let now = std::time::Instant::now();
                let live: Vec<jack_tui::BackgroundTaskRow> = tasks
                    .live_background()
                    .iter()
                    .map(|entry| jack_tui::BackgroundTaskRow {
                        id: entry.id.clone(),
                        label: entry.label().to_string(),
                        agent_type: entry.agent_type.clone(),
                        activity: entry.activity.clone(),
                        // #432: a background shell keeps its command in the task's `brief` (the
                        // registry row sets `brief: job.command`); `activity` deliberately stays
                        // empty (`progressed` does not overwrite it), so without this the preview
                        // fell back to a bare `output` heading. An agent's `brief` is its prompt,
                        // not a command, so only a shell row carries one.
                        command: (background_row_kind(entry) == jack_tui::KIND_SHELL)
                            .then(|| entry.brief.trim().to_string())
                            .filter(|c| !c.is_empty()),
                        status: entry.status.as_str().to_string(),
                        // #772: name the kind, so the panel can open the right view — a shell
                        // row is a stdout/stderr tail, an agent row the #387 agent view. The
                        // mapping is one function, so the stamp and its test cannot drift.
                        kind: background_row_kind(entry).to_string(),
                        elapsed_secs: entry.elapsed_secs(now),
                        // #772 §2: a shell row opens as a stdout/stderr tail, so it carries the
                        // file the job already writes — the registry's own side table, the same
                        // path `TaskOutput` reads, so the pane and the report cannot diverge. An
                        // agent row has no such file (its view is the #387 transcript), so the
                        // lookup comes back `None` for it.
                        output_path: tasks.output_path(&entry.id),
                    })
                    .collect();
                let _ = count_tx.send(UiEvent::BackgroundTasksChanged {
                    count: live.len(),
                    rows: live,
                });
            }
            wake.notify_one();
        });
    }
    // #306 S2: the one PRODUCTION caller of `mark_stalled`. A child that goes silent emits no
    // lifecycle event, so the registry's wake alone can never surface a stall; a timer asks the
    // two-clock predicate and renders each transition. The line names the cause, so "no first
    // chunk" and "wedged mid-stream" are distinguishable in the transcript (and in `--debug`).
    {
        let ui = Arc::clone(&ui);
        crate::stall_watch::spawn(Arc::clone(&tasks), move |notice| {
            let line = notice.line();
            jack_provider::debug::log(&line);
            let ui = Arc::clone(&ui);
            tokio::spawn(async move {
                ui.emit(UiEvent::Notice {
                    level: jack_tui::NoticeLevel::Warn,
                    message: line,
                })
                .await;
            });
        });
    }
    // #252: the queued-user-prompt channel, shared by the turn (which peeks it at every tool round,
    // non-destructively) and this loop (which deposits a prompt typed mid-turn and, once the turn
    // settles, drains it to give it its own turn).
    let queued_prompts = jack_core::PromptQueue::new();
    // #319: the per-turn UI sender, published here so the runner can stream a running tool's
    // output into the live card. The turn loop installs the channel it creates for the turn and
    // clears it when the turn ends, so a late chunk from an abandoned turn is discarded.
    let live_output: LiveOutputSlot = Arc::new(std::sync::Mutex::new(None));
    // #371: the sub-agent tree's events outlive a turn BY DESIGN — a background child started in
    // one turn finishes in another, and its row must update there (and its stop must be seen). A
    // session-long channel, drained by whichever loop is running, keeps the listing truthful
    // instead of frozen on "running"; the per-turn `live_output` slot stays for tool output.
    // #431: created above the toolset, because the worktree tools' announcement rides it too.
    // #346: one store handle for the session — the lead arms the write seam, each spawned child
    // gets a clone as a **recall source only**, so a long sub-agent run folds like the lead.
    let dynmem_step = std::time::Instant::now();
    crate::startup_overlap::log_step("vector-store-open", "start", None);
    ui.set_startup_step(Some(&startup_step_label("vector-store-open")));
    let dynmem = jack_core::dynmem::DynmemStore::open(&config_home)
        .with_workspace(cwd.to_string_lossy().into_owned());
    ui.set_startup_step(None);
    crate::startup_overlap::log_step("vector-store-open", "end", Some(dynmem_step.elapsed()));
    // #714: the dense tier's counters, reported ONCE at session end. The store handle is duplicated
    // here because `dynmem` itself is moved into the agent's builder far below
    // (`with_dynmem_store`, which leaves the handle with the agent). Duplicating it costs nothing —
    // its state is behind `Arc`s — and the once-guard lives beside it, so a session end that
    // fires twice still emits one line.
    let dense_exit = std::sync::Arc::new(jack_core::dynmem::DenseExitLine::default());
    let dense_exit_store = dynmem.clone();
    // #801: the vectors a finished backfill parked must reach disk when the session ends. A drop
    // guard rather than a call at the tail, because this function has a dozen early `return
    // ExitCode` arms below (a session that will not open, an unreadable transcript, a peer that
    // fails to bind) and a call written at the end would miss every one of them. Dropping in
    // reverse declaration order also means it runs after the store handle is gone.
    let _dense_flush = jack_core::dynmem::DynmemFlush::arm(dynmem.clone());
    // #174 / umbrella #256: the interactive host arms the same lifecycle seam as `-p`, with this
    // session's id, transcript path and cwd. #388: it is opened ONCE and cloned, because the lead's
    // per-turn observer needs it too — without that the interactive path fires no `PreToolUse`, so
    // a plugin guard that refuses a command is never consulted.
    // #572 §5: the interactive host asks this session's own provider and model for a
    // `prompt` hook's verdict, exactly as `-p` does.
    let hook_prompt: Arc<dyn jack_hooks::prompt::PromptTransport> = Arc::new(
        jack_core::hooks_prompt::LivePromptTransport::new(provider.clone(), model.clone()),
    );
    // #572 §5: an `agent` hook runs a read-only sub-run on this session's own model and engine,
    // exactly as `-p` does. Same seat as the prompt transport, for the same reason: this is where
    // the provider, model, cwd, engine and trust are all still in scope.
    let hook_agent: Arc<dyn jack_hooks::agent::AgentTransport> =
        Arc::new(crate::hooks_agent_driver::AgentHookDriver::new(
            provider.clone(),
            model.clone(),
            cwd.clone(),
            engine.clone(),
            trust,
        ));
    let hook_seam = jack_core::hooks::open_session_seam(
        &config_home,
        &cwd,
        plugin_dirs,
        crate::plugin_ident::MANIFEST_DIR,
        &plan.id,
        Some(hook_prompt),
        Some(hook_agent),
    );
    // #388: the payload's `permission_mode` is the effective launch mode; the live `shift+tab`
    // toggle is a later change and is not snapshotted into the payload.
    let hook_permission_mode = if skip_permissions || permission_mode == Some("bypassPermissions") {
        Some("bypassPermissions".to_owned())
    } else {
        permission_mode.map(str::to_owned)
    };
    // #388d: the `--plugin-dir` agents this session advertises; a spawn by `<plugin>:<agent>`
    // resolves to that agent's own body and tools. Empty without the flag.
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    // #794: the routing posture over the SAME discovery and roster the tools above resolve
    // against. Off unless `JACK_ROUTE_ENFORCE`, and an empty catalogue when off — the control
    // arm's request is then byte-identical to the pre-#794 one.
    let (route_settings, route_candidates) =
        crate::skills::route_posture(&discovered, &plugin_agents);
    // #341: the interactive lead advertises `SendMessage`, so this path wires its runner and the
    // named-spawn registry the runner shares with the `Agent` tool. One registry for both, exactly
    // as `-p` does it (#420): a spawn recorded by `Agent` is what `SendMessage {to: <name>}`
    // continues, and nothing is recorded unless something can continue it.
    // #797: a continuation that outlives its budget is detached, and its late reply lands on the
    // same session inbox a background child reports through — so the lead gets it back as an
    // ordinary teammate notification instead of holding its turn for the child's whole run.
    let spawned = Arc::new(jack_core::SpawnedAgents::new().with_reports(reports_inbox.clone()));
    // #609 (3): ONE cell for this session's write-set violations, shared by the lead and every
    // graph subtask's guard, so a refusal inside a child is counted where the frame reads it.
    let write_set_violations = Arc::new(std::sync::atomic::AtomicU32::new(0));
    // #684: the session's model-time cell and its sub-agent token total, shared on the same rule as
    // the counter above — a sub-agent's model calls happen in the child, so without these the
    // frame's `duration_api_ms` and `usage` reported the lead alone.
    let api_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let children_usage = Arc::new(Mutex::new(jack_core::UsageTotals::default()));
    let (runner, graph_spawner) = crate::subagents::agent_tool_runner(
        provider.clone(),
        agent_config.clone(),
        cwd.clone(),
        engine.clone(),
        // #862 N1: the UNION, never `add_dir` alone. A child's runtime gets these as its
        // `extra_roots`, so passing only `add_dir` left a child of a `--add-write-dir` launch with an
        // empty list and refused it every subtree the lead was just cleared to touch. The list is
        // also the child's read scope (`PermittedRunner::new`), so the union is fed once for both —
        // matching the lead, whose own scope cell the write grant already widens.
        jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir),
        // #749 F3: the operator's resolved write roots (workspace + `--add-write-dir`), so the tree
        // fence allows a child's write into a directory the lead was granted. A child cannot widen
        // this set itself — it only inherits the lead's launch flags.
        crate::subagents::child_fence_write_roots(&cwd, add_write_dir),
        trust,
        // The session facts the lead's own assembled prompt renders from. `ChildFactory::build`
        // derives the sub-agent trailer's `# Environment` block from them (P-22), so an interactive
        // child carries the same §2.11 text the lead does.
        facts.clone(),
        // #356: thread the session's deny decision into the child factory, so an interactive
        // spawn inherits the launch's `--disallowed-tools` removal and `JACK_PERM_DENY` rule.
        denied.clone(),
        // #491: the same session sink the lead's own `Monitor` reports through, shared with every
        // spawned child, so a child's monitor is deposited on the same report channel and fires the
        // same `report_wake` Notify the idle loop already selects on.
        Some(monitor_sink.clone()),
        reports_inbox.clone(),
        // #797: the same queued-prompt channel the lead arms, so a steer typed while the lead is
        // blocked inside an `Agent` call reaches a model at the child's next tool round instead of
        // waiting for the call to return. One shared queue; `peek_undelivered` delivers once.
        queued_prompts.clone(),
        // #174 / umbrella #256: the interactive host arms the same lifecycle seam as `-p`, with
        // this session's id, transcript path and cwd. The lead's own observer gets a clone (#388).
        Some(hook_seam.clone()),
        // #303 S1: the same registry the lead holds, so a spawn counts against the worker cap.
        tasks.clone(),
        // #319 / #371: spawns feed the sub-agent tree through the SESSION-long channel, so a
        // background child that finishes after its turn still updates its row and shows as done.
        Some(Arc::new(AgentTreeObserver {
            tx: tree_tx.clone(),
        })),
        // #346: the same handle the lead arms below — children fold against this session's store.
        Some(dynmem.clone()),
        // #388d: the plugin agents the session advertises; a spawn by name resolves to its own
        // body/tools through the child factory. The reminder below re-derives the same list.
        plugin_agents,
        // #744: the skill catalog names, so an `Agent` call naming a skill is redirected to the
        // `Skill` tool rather than refused as an unknown agent type.
        crate::skills::skill_names(&discovered),
        // #823: the session's resolved local-build posture, so a spawned child arms the same floor
        // — the interactive host's children are refused a build exactly as the `-p` ones are.
        local_build_forbidden,
        // …and inherit the operator's per-command exemptions for the same reason.
        local_build_allow.clone(),
        // #420: the registry the `SendMessage` runner wrapped just below also holds, so a name the
        // `Agent` tool spawned is continuable from this surface too (#341).
        Some(Arc::clone(&spawned)),
        // #445: the same §10.2 judge the lead holds, so a spawned child's gate can actually
        // judge its own tool-free turn instead of reporting `unjudged` (and now blocking).
        Some(judges.transport()),
        // #609 (3): the same counter the session reports from — the child's guard increments it.
        Arc::clone(&write_set_violations),
        // #684: the same two cells the session reports from — a child's model time and tokens land
        // there, so the frame reports the run tree's totals rather than the lead's alone.
        Arc::clone(&api_ms),
        Arc::clone(&children_usage),
        // #743: the lead's LIVE working tree — the cell `EnterWorktree`/`ExitWorktree` re-root
        // above and `SessionRunner` reads below. A child reads its root from HERE at spawn time, so
        // a lead in tree B spawns a child into B even with tree A in its history.
        Some(Arc::clone(&session_cwd)),
        Box::new(SessionRunner {
            runtime,
            mcp: mcp_tools,
            builtin: builtin_mcp,
            // The SAME cell the worktree tools write (#431): one cwd for the session, so a switch
            // made inside a turn is what every later tool call is scoped to.
            cwd: Arc::clone(&session_cwd),
            // #492: the SAME cell the worktree pair widens — read per call, so a checkout the
            // session entered is scoped for every later tool call, not only the ones after a
            // restart with `--add-dir`.
            allowed_roots: Arc::clone(&allowed_roots),
            live_output: Arc::clone(&live_output),
            // #431: the same registry + INBOX channel a background subagent reports through, so a
            // finished shell job wakes this lead exactly like a finished teammate.
            background: Some(Arc::new(
                crate::shell_jobs::ShellJobs::new(
                    tasks.clone(),
                    reports_inbox.clone(),
                    config_home.join("jobs").join(&plan.id),
                )
                // #1013: the queue this session accepts operator keystrokes into, so a foreground
                // call can tell a waiting message from an idle operator and stand aside.
                .with_prompts(Arc::new(queued_prompts.clone())),
            )),
            // #551: `None` for an unattended lane, so `AskUserQuestion` takes the same refusal
            // path `-p` already takes. `.clone()` on an `Option` — the asker is an `Arc`, so an
            // attended session still shares the one instance the question channel is bound to.
            interviewer: interviewer.clone(),
        }),
        // #973: the plan journal, so a row a promoted child was parked on is settled at its join —
        // by the foreground rules, never left `Paused` holding the sequence.
        graph_journal.clone(),
    );
    // #341: `SendMessage` fronts the agent runner. A bare name reaches the teammate file inbox,
    // `to: <name>` continues the child `Agent` spawned under that name, and every other tool falls
    // through unchanged.
    //
    // #534: this launch now binds the same peer inbox the held path does, so the `uds:` transport
    // is wired too. The identity is resolved once the inbox binds below; until then a `uds:` target
    // still fails with the bus's named refusal rather than pretending to deliver.
    let peer_identity: Arc<OnceLock<crate::peer::PeerIdentity>> = Arc::new(OnceLock::new());
    // #876: the inbox state — the same one reaches the listener, the bus and the agent: the
    // listener records arrivals and writes each receipt, the bus closes a peer's items when a
    // reply reaches it, and the agent presents unpresented items as their own block.
    let peer_inbox_state = jack_core::peer_inbox::PeerInboxState::new();
    // #756: the data-egress policy for sends whose target's traffic LEAVES the machine. Resolved
    // here, once, from the same `settings_layers` the rest of this launch reads — so a project's
    // `.jack/settings.json` governs the interactive session exactly as it governs a held run. The
    // deny gate below stays OUTERMOST (#348), so a `PreToolUse` hook that refuses `SendMessage`
    // still refuses it first: this layer adds a rule, it does not displace one.
    let bus = jack_core::TeammateBus::new(
        config_home.clone(),
        jack_core::DEFAULT_SENDER,
        jack_core::DEFAULT_TEAM,
    )
    .with_egress(
        jack_core::egress_resolve_policy(&settings_layers),
        crate::peer::classify_egress,
    )
    .with_uds_transport(Arc::new(crate::peer::SessionUdsTransport::new(Arc::clone(
        &peer_identity,
    ))))
    // #876: a reply that reaches a peer answers its open items; a content-free reply to a peer
    // with nothing open is refused rather than written again.
    .with_peer_inbox(peer_inbox_state.clone());
    // `StopWorkerRunner::with_inner` takes `Box<dyn ToolRunner>`, so the send layer is boxed here
    // rather than passed by value.
    let runner: Box<dyn jack_core::ToolRunner> = Box::new(
        jack_core::SendMessageRunner::new(bus)
            .with_spawned(Arc::clone(&spawned))
            .with_inner(runner),
    );
    // #534: the discovery tool the `SendMessage` description names. Its registry lives in
    // `jack-peer`; this runner reads this session's config home and drops the session's own entry
    // unless `include_self` was asked for. #749: it also reads the configured foreign locations,
    // resolved once here rather than mid-turn.
    let runner: Box<dyn jack_core::ToolRunner> = Box::new(
        crate::peer::ListPeersRunner::new(config_home.clone())
            .with_locations(crate::peer::peer_locations())
            .with_identity(Arc::clone(&peer_identity))
            .with_inner(runner),
    );
    // #348: the deny gate is OUTERMOST, so a removed/denied `Agent`, `SendMessage` or MCP call is
    // refused before the by-name intercept can run it. The live `shift+tab` bypass makes
    // `JACK_PERM_DENY` inert mid-session; a removal made at launch stays removed.
    let runner: Box<dyn jack_core::ToolRunner> = {
        let inner = runner;
        let stop = jack_core::StopWorkerRunner::new(tasks.clone()).with_inner(inner);
        // #399: inside the deny gate, `StopWorker` stops exactly one live child, named by its
        // label; every other tool falls through unchanged.
        // #431: the same registry answers `TaskOutput` and `TaskStop` — read a background task's
        // output, or stop exactly one task by id.
        let output = jack_core::TaskOutputRunner::new(tasks.clone()).with_inner(Box::new(stop));
        let task_stop = jack_core::TaskStopRunner::new(tasks.clone()).with_inner(Box::new(output));
        // #431: the team lifecycle, inside the deny gate (a removed `TeamCreate` is refused before
        // it writes) and outside the `SendMessage` layer, which mails into the same two directories
        // this owns. The lead's own type is the documented `general-purpose` default: this session
        // names no type, and an omitted one selects exactly that built-in.
        let teams = jack_core::TeamToolRunner::new(
            jack_core::TeamStore::new(config_home.clone()),
            jack_core::TeamMember::new(
                jack_core::DEFAULT_SENDER,
                plan.id.clone(),
                "general-purpose",
            ),
        )
        .with_tasks(tasks.clone())
        .with_inner(Box::new(task_stop));
        // #672 F2: inside the deny gate, outside every by-name intercept (the `Agent`, `SendMessage`
        // and MCP runners all sit under `teams`), so an untrusted-origin `mcp__*` or `SendMessage`
        // call reaches the same engine — and the same `UiEngine` ask dialog — as a built-in.
        let intercepted = crate::turn::EgressInterceptRunner::new(
            Box::new(teams),
            engine.clone(),
            cwd.clone(),
            trust,
        );
        let denied_runner = crate::turn::DenyRunner::new(denied.clone(), Box::new(intercepted))
            .with_live_bypass(bypass.clone());
        Box::new(denied_runner)
    };
    // The lead agent is shared behind an `Arc` (#212 T-08): each turn runs on its own dedicated
    // thread, so the agent must outlive (and be borrowed by) a thread the loop does not join.
    // #600: the general done-check's deriver — one bounded side-call on this session's provider and
    // model, over the run's call log. Armed unconditionally and INERT until `done_check` is on, so a
    // session that has not opted in behaves exactly as before. Taken before `agent_config` moves.
    //
    // #651 (A.5): held to the task's own stated acceptance — an unspanned criterion is dropped, not
    // judged. The same wrapper as the headless path, so both shipped entry points apply the rule.
    let criteria_deriver = Arc::new(jack_core::verify::SpannedDeriver::new(Arc::new(
        jack_core::verify::ProviderDeriver::new(provider.clone(), agent_config.model.clone()),
    )));
    // #611 Stage 2: the planner split — resolved BEFORE `agent_config` moves into `Agent::new`
    // below, and `None` unless the graph pilot's switch (`JACK_GRAPH`, ON by default since #609) is
    // truthy. Taking the model here rather than
    // re-resolving it keeps the planner on the session's own model, so a planner turn is never
    // charged to a model the session was not configured to run.
    let planner_split: Option<Arc<dyn jack_core::planner::PlannerSplit>> = (graph_journal
        .is_some()
        && jack_core::planner::PlannerSettings::from_env().planner)
        .then(|| {
            Arc::new(jack_core::planner_spend::ModelPlanner::new(
                provider.clone(),
                agent_config.model.clone(),
            )) as Arc<dyn jack_core::planner::PlannerSplit>
        });
    // #640 item 1: arm the reasoning agent's producer on the INTERACTIVE path too. The two drivers
    // must arm it identically — a window built in one and not the other is how the switch came to
    // be readable-but-unread in the first place. Built before `agent_config` moves, so the model is
    // the session's own.
    let reasoning_step = std::time::Instant::now();
    crate::startup_overlap::log_step("reasoning-window", "start", None);
    let reasoning = crate::turn::reasoning_window(
        // `shared_provider` returns the `Box<dyn Provider>` that `Agent::new` takes; the window
        // shares its provider across consults and so takes an `Arc`. Converting here keeps the
        // `SharedProvider` wrapper (which forwards the attempt tag) instead of unwrapping it.
        Arc::from(crate::subagents::shared_provider(provider.clone())),
        agent_config.model.clone(),
        &config_home,
        // #397: the session's live SAGE surface, so the lesson store is node-backed when a node
        // is reached.
        Some(&sage_surface),
    );
    crate::startup_overlap::log_step("reasoning-window", "end", Some(reasoning_step.elapsed()));
    // #640 item 3: a seed that is present-but-unusable must not read as "there are no lessons".
    // Same announcement as the `-p` driver, at the same moment, for the same reason.
    //
    // #746: the screen is already owned here (the renderer attached above), so stderr would paint
    // this over the composer row and leave it there.
    if let Some(problem) = reasoning.as_ref().and_then(|window| window.seed_problem()) {
        crate::notice_sink::emit(&format!("reasoning agent: {problem}"));
    }
    // #794: routing travels as LOCALS, not through `AgentConfig` — `agent_config` is moved into
    // `Agent::new` below and `with_route` runs after it. Armed only when the switch resolved ON.
    // #428: what follows the reasoning window and precedes the session open is the `Agent` builder
    // chain (the tool set, the judges, the decision tier and the memory capture). Bracket it so
    // the measured gap between the `reasoning-window phase=end` and `session-open phase=start`
    // lines has a name on both sides rather than being read off timestamp coincidence.
    let agent_build_step = std::time::Instant::now();
    crate::startup_overlap::log_step("agent-build", "start", None);
    let route_enforce = route_settings.enforce;
    let route_candidates = if route_enforce {
        route_candidates
    } else {
        Vec::new()
    };
    let route_judge = route_enforce.then(|| judges.transport());
    let agent = Agent::new(
        crate::subagents::shared_provider(provider.clone()),
        agent_config,
    )
    // Cloned, not moved: the turn boundary re-advertises into this same binding when a node comes
    // up (#885), and `with_tools` takes ownership.
    .with_tools(tools.clone(), runner)
    // #868 slice 2: the armer a refused wait is converted through — this call AND the
    // `JACK_WAIT_CONVERT` switch, as with every arm on this chain.
    .with_wait_armer(wait_armer)
    // §7 (#305): the live session's advertised set is chosen per turn — semantic shortlist →
    // judge gate — and ages between turns so a tool that stopped being relevant drops out.
    // Cloned: the turn boundary widens this same selector when a node comes up (#885), and
    // `with_tool_selector` takes ownership.
    .with_tool_selector(Arc::clone(&selector) as Arc<dyn jack_core::ToolSelector>)
    .with_background_reports(relay_reports.clone())
    .with_queued_prompts(queued_prompts.clone())
    // #876: peer messages are presented as their own block, with their own marks and item list.
    .with_peer_inbox(peer_inbox_state.clone())
    // #220 slices 2+3: arm the fold's recall AND the store WRITE seam over one shared store, so
    // the fold recalls what this session has written (#235). Fail-open until memory exists.
    .with_dynmem_store(dynmem)
    // #699 stage 1: arm the memory prefetch for this session. Two gates are required and
    // both are unchanged — this call, and the `JACK_MEMORY_PREFETCH` switch resolved at
    // construction (default OFF). Without this line the switch could never arm anything:
    // `prefetch_armed` would stay false for every Agent the CLI builds, so the arm would be
    // unreachable from the binary and the A/B could only ever be driven from a unit test.
    .with_memory_prefetch()
    // #699 stage 2: arm the turn-scoped hot set. Same two gates as above — this call and the
    // `JACK_MEMORY_HOTSET` switch resolved at construction (default OFF) — because stage 2 is the
    // first stage that can change WHAT the model is told, so an environment variable alone must
    // never select it for every Agent the process builds.
    .with_memory_hotset()
    // #711 S2: the companion's memory duty. Same two-gate shape as the #699 pair above — the
    // `JACK_COMPANION_MEMORY` switch AND this call — but the OWNER is the observation bus: the
    // warm set lives on it, so a write by any agent (the lead's or a sub-agent's) invalidates it
    // through the bus consumer. With the switch off, or no bus, this is `None` and the agent keeps
    // its own #699 hot set exactly as before.
    .with_companion_memory(
        jack_config::companion_memory_from_env()
            .then(jack_core::companion::armed_bus)
            .flatten()
            .map(|bus| bus.memory()),
    )
    // #201: the cross-session decisions tier — a short (below-budget) session still sees SAGE
    // recall. Wraps the transcript store armed on the line above; the adapter is fail-open and
    // bounds the wire call so an unreachable node can never stall the turn.
    // #221 arming: build the active-thread tier (its done file beside the dynmem store,
    // restored for this session) and the live judge, then arm it. Fail-open.
    //
    // #443: `with_session_judges` also arms the report-back gate, auto-dispatch and the
    // verification gate from the SAME transport the deferred selector above holds, so the session
    // runs one Hunch child rather than one per call site.
    // #794: routing asks the SAME Hunch child every other judge site uses, and only when the
    // switch resolved ON — an off session keeps the field `None` and calls nothing.
    .with_route(route_settings, route_candidates, route_judge)
    // #863: the end-of-turn consent classifier rides the same Hunch child. The phrase fast path
    // answers most turns for free; the judge is asked only about a reply that reaches the arm with
    // an offer the fast path does not know, and an outage makes it STOP rather than nudge.
    .with_consent_judge(Some(judges.transport()))
    // #226: the reply-language guard rides the SAME Hunch child, exactly as the `-p` driver's chain
    // arms it. The two drivers must arm it identically — a guard armed in one and not the other is
    // how the TUI lane came to run its whole life with the guard `None`, so `check_reply` never ran
    // and neither the correction nor even the `checked=` trace line was ever written. The `Arc` is
    // taken before `with_session_judges` moves `judges`, for the same reason as the consent judge
    // above. Sub-agents still leave it off; only the main lane is armed.
    .with_language_guard(Some(judges.transport()))
    // #806: the drift CORRECTION, resolved once from the process switch — again exactly as the `-p`
    // chain does. Separate from the guard because it changes the request bytes; off (the default)
    // and a redo's request is byte-identical to the pre-#806 path.
    .with_language_correction(jack_core::language_guard::CorrectionSettings::from_env())
    .with_session_judges(
        judges,
        &config_home,
        &plan.id,
        dispatch_settings,
        verify_settings,
    )
    .with_task_registry(tasks.clone())
    // #611 Stage 2: arm the branch-triggered planner split — the same three arms as the `-p`
    // launcher, over the same one journal value.
    //
    // **The root goal is seeded when the first prompt arrives**, not here: the interactive host has
    // no task prompt at build time (the operator types it), and RFC #609 §2 makes the goal the
    // prompt. The turn loop seeds it at the first submitted prompt, via
    // `turn::seed_planner_goal` — the same helper the `-p` driver calls.
    //
    // Every arm is gated on the graph pilot's one switch (`JACK_GRAPH`, ON by default since #609),
    // and the split additionally on a persisted session
    // (no graph on disk ⇒ nothing to plan over), so a launch with nothing to plan over builds the
    // linear loop: no planner, no inference.
    .with_planner_settings(jack_core::planner::PlannerSettings::from_env())
    // #612 Stage 3: the SAME journal `TodoWrite` mirrors into (armed above) and the SAME sub-agent
    // dispatch the `Agent` tool uses, so the worker pool runs a ready subtask as a normal child.
    // Persisted sessions only — an unpersisted run has no graph on disk and no id to name a claims
    // dir after. Arming is inert on its own: `run_graph_pool` returns immediately unless the switch
    // is on AND the deprecated size parse is above its default of 1.
    .with_graph_journal(graph_journal.clone())
    .with_graph_workers(
        graph_spawner,
        store.graph_path(&plan.id).with_extension("claims"),
    )
    .with_planner_split(planner_split)
    // #609 (3): the counter the children's guards increment — the same cell this session reports
    // through `graph_counts`, so a refused write is visible in the terminal frame.
    .with_write_set_violations(Arc::clone(&write_set_violations))
    // #684: the two cells every child adopts — the lead's own calls land here and its children's
    // are summed from here, so `duration_api_ms` and `usage` are the run tree's totals.
    .with_tree_accounting(Arc::clone(&api_ms), Arc::clone(&children_usage))
    // #600: the general done-check's deriver. Inert until `done_check` is on (see above).
    .with_criteria_deriver(Some(criteria_deriver))
    // #640 item 1: the reasoning producer built above. Armed unconditionally and INERT while
    // `JACK_REASONING_AGENT` is off, so the shipped interactive path is unchanged.
    .with_reasoning(reasoning.clone());
    // #201 + #697: the cross-session decisions tier — a short (below-budget) session still sees
    // SAGE recall. Wraps the transcript store armed above; the adapter is fail-open and bounds the
    // wire call so an unreachable node can never stall the turn.
    //
    // #697 arms it AFTER the chain on purpose: `decision_tier` answers `None` when the memory tier
    // is off (`JACK_SAGE_MEMORY_TIER=off`), and then `with_decision_tier` is never called —
    // deliberately no tier-shaped object is left behind for a refresh to talk to. Splitting the
    // chain to express that is what rustfmt rejected, and the shipped chain reads better whole.
    let agent = match crate::sage::decision_tier(sage_surface.clone()) {
        Some(tier) => agent.with_decision_tier(tier),
        None => agent,
    };
    // §13 (#303 S2): arm the harness-side turn-end memory capture over the live bridge. No live
    // node leaves it off — the startup notice printed before the screen is the only warning, and
    // the turn path stays byte-identical.
    let memory = crate::sage::memory_capture(&sage_surface).ok();
    let agent = match &memory {
        Some(capture) => agent.with_memory_capture(capture.clone()),
        None => agent,
    };
    // #682: a repository-supplied project memory file (`<cwd>/JACK.md`, model-visible by design)
    // arms the named-paths-only untrusted latch for EVERY turn of this session, so a path the file
    // names outside the workspace is refused. Seeded through `with_untrusted_origin` (the
    // inherited slot) rather than a per-turn latch, so the reset in `run_with_inner` keeps it.
    let agent = match crate::session_facts::untrusted_project_memory(&facts) {
        Some((origin, text)) => agent.with_untrusted_origin(origin, text),
        None => agent,
    };
    let agent = Arc::new(agent);
    crate::startup_overlap::log_step("agent-build", "end", Some(agent_build_step.elapsed()));

    // Open (or copy, or create) the transcript before the first model call, as `-p` does.
    // #290: the transcript handle is shared with the turn's observer, which journals each completed
    // tool round from the TURN thread (synchronously, before the next model call). A `Mutex` keeps
    // the single append handle's chain state coherent across the driver and that seam.
    // #693: `mut` because `/resume` REBINDS this to the session it switches into. Everything
    // downstream already reads it per turn (`session.as_ref()` at the journal seam below), so the
    // rebinding takes effect on the next turn with no other wiring.
    // #428: what sits between `reasoning-window phase=end` and `resume-transcript-load phase=start`
    // is (among the `Agent` builder's moves) this session open — a resume reads and parses the
    // transcript file, which on the reported lane is tens of megabytes. Bracket it so the span is
    // attributable rather than inferred from the gap between the two neighbouring step lines. Named
    // `session-open`, not `resume-open`: the same block also creates and forks.
    let session_open_step = std::time::Instant::now();
    crate::startup_overlap::log_step("session-open", "start", None);
    let mut session: Option<Arc<Mutex<Session>>> = if plan.persist {
        // The session being opened, which is the one a refusal has to name: the parent on a
        // resume/fork, the new id on a create.
        let opening = plan.resume_from.as_deref().unwrap_or(&plan.id);
        let opened = match &plan.resume_from {
            Some(parent) if plan.fork => store.fork(parent, &plan.id),
            Some(parent) => store.resume(parent),
            None => store.create(&plan.id),
        };
        match opened {
            Ok(session) => {
                // #765: the transcript is open, so the exit hint is now true — from here on this
                // run owns a session a later `--resume` can really return to.
                resume_hint_armed.store(true, std::sync::atomic::Ordering::Relaxed);
                Some(Arc::new(Mutex::new(session)))
            }
            // #753: a session open elsewhere is not a generic I/O failure — say who holds it and
            // what to do, rather than the bare error text.
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                // #765: give the terminal back BEFORE the sentence is written. The pre-screen
                // check above already refuses the ordinary case; this arm catches a lock taken in
                // the race between that check and this open, and a refusal printed into the
                // alternate buffer is the invisible-exit bug this issue is about.
                drop(screen);
                crate::sage_node::set_screen_owned(false);
                eprintln!("error: {}", store.refused_message(opening));
                return ExitCode::from(1);
            }
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        // #1028: no store is opened here, so `open_handed_out_store` — the single reset — never runs
        // and the previous session's paths would outlive it. This is the ONE route that must clear
        // the pair itself: the set alone would keep admitting a path the perm mirror had forgotten
        // (the read passes the ledger check and the rule refuses it), so `clear_handed_out` empties
        // the two together, exactly as the open does.
        jack_tools::clear_handed_out();
        None
    };
    crate::startup_overlap::log_step("session-open", "end", Some(session_open_step.elapsed()));
    let transcript_step = std::time::Instant::now();
    crate::startup_overlap::log_step("resume-transcript-load", "start", None);
    let mut history = match session.as_ref() {
        Some(session) => match session.lock_ok().history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };
    crate::startup_overlap::log_step(
        "resume-transcript-load",
        "end",
        Some(transcript_step.elapsed()),
    );
    // #860 (4): replay the roots this session added before it was last left, so a `--continue` or
    // `--resume` comes back with the same scope it went away with — the requirement that makes the
    // command worth having, since a folder added and then lost on restart would still need the
    // relaunch it exists to replace.
    //
    // Read back from the transcript's own `added-dir` records (`Session::added_dirs`), which is the
    // same route `/rename` uses for a name and needs no second store. A root deleted since is
    // SKIPPED rather than refused: the record is still true, it just cannot be canonicalised, and a
    // resume that failed over one missing folder would be worse than one that quietly has fewer
    // roots. This runs before the loop, so every reader sees the restored scope from the first call
    // — the three cells are shared, so seeding them here needs no rebuild of anything above.
    if let Some(session) = session.as_ref() {
        for (root, grant) in session.lock_ok().added_dirs().unwrap_or_default() {
            if grant {
                let _ = added.add_write(&root);
            } else {
                let _ = added.add_read(&root);
            }
        }
    }
    // #825: the lesson write's graph handle and the ending carrier. The batch drivers keep both on
    // `Prepared` and hand them to `write_task_end_lessons` at their own tail; this host builds the
    // agent inline, so it keeps its own copies of the same two things and calls the bare
    // `task_end_lessons` instead.
    //
    // `reasoning` is cloned rather than moved so the exit path still holds the SAME window the
    // agent was armed with — one store, one live set, exactly as `Prepared.reasoning` is documented.
    // The graph path names the plan's journal, which is the `Some` case only: an unpersisted
    // session has no file, and `task_graph_facts` answers the empty facts for `None`.
    //
    // `last_ending` is a REPLACE and not an append, for the reason the held driver gives: a
    // multi-turn session's task is the session, and the ending that matters is the one it stopped
    // on. It stays `None` for a session that never completed a turn, which teaches nothing.
    let lesson_graph_path = plan.persist.then(|| store.graph_path(&plan.id));
    let mut last_ending: Option<(TurnOutcome, bool, String, u32)> = None;

    // #839: a FRESH session already painted its first frame and started the animation far above,
    // before the SAGE/MCP load. This site is what remains: a RESUMED session reaches it with its
    // history now read, so it can collapse to the mark and paint the one frame it is owed. `#839`
    // `first_frame` is idempotent, so the fresh path costs nothing by leaving this in place.
    if plan.resume_from.is_some() || !history.is_empty() {
        if !history.is_empty() {
            ui.begin_replay();
        } else {
            // #428: the early first frame began replay for a resumed session; with no history
            // there is nothing to replay, so end it rather than leaving the mark stuck.
            ui.end_replay();
        }
        ui.first_frame();
    }

    // #149: render the RESTORED history so `--continue`/`--resume` shows the prior turns instead
    // of an empty transcript. Reuses `emit_messages`, so restored turns carry the same #145
    // attribution as live ones.
    //
    // #753: only the TAIL is painted. A 32 MB transcript is tens of thousands of messages, and
    // painting all of them made resume slow enough to look hung. `history` is untouched and the
    // next turn is built from all of it, so this bounds the screen, not the context.
    replay_restored(&*ui, &history, 0).await;
    // #409: the index in `history` of the oldest painted message — what PgUp pages older from.
    let mut paged_from =
        resume_tail_start(&history, history.len().saturating_sub(RESUME_TAIL_MESSAGES));
    ui.set_has_older(paged_from > 0);

    // #298: a resume of THIS session inherits the watches its dead run was holding. Pushed after
    // the restored history is painted (so it reads as this launch's context, not as a prior turn
    // the operator wrote) and before any turn runs, which is the seat `-p` uses.
    //
    // The block is a judgement handed to the model, not a plan: code re-arms only the entries the
    // record marks `read_only`, because running a `grep` or a `gh pr checks` twice costs nothing
    // while re-running a build, deploy or push can duplicate the work. Everything else is listed
    // for the model and the operator to decide on. `plan.resume_from` is the PARENT on a resume
    // and is the id the record is keyed by — reading `plan.id` here would find nothing on a fork.
    if let Some(resumed) = plan.resume_from.as_deref() {
        let (outcome, block) = crate::watch_restore::restore(&crate::watch_restore::Restore {
            config_home: &config_home,
            cwd: &cwd,
            session_id: resumed,
            monitors: Some(Arc::clone(&monitor_sink)),
            // A second `ShellJobs` over the SAME registry and inbox: a re-armed background shell
            // must land in the panel and wake this loop exactly as one the lead starts itself.
            jobs: Some(Arc::new(crate::shell_jobs::ShellJobs::new(
                tasks.clone(),
                reports_inbox.clone(),
                config_home.join("jobs").join(resumed),
            )) as Arc<dyn jack_tools::BackgroundShells>),
        })
        .await;
        if let Some(block) = block {
            ui.emit(UiEvent::Notice {
                level: jack_tui::NoticeLevel::Info,
                message: outcome.notice(),
            })
            .await;
            history.push(crate::watch_restore::message(&block));
        }
    }

    // #610 Stage 1 (RFC #609 §2/§5): recover the plan from the persisted graph, exactly as the
    // `-p` and held drivers do. Pushed AFTER the restored history is rendered for the same reason
    // the reminder below is: the restored plan is harness context for the next turn, not a prior
    // user turn, so `--continue` must not replay it as one.
    crate::turn::restore_todos_from_graph(
        &mut history,
        plan.persist.then(|| store.graph_path(&plan.id)).as_deref(),
    );
    // #304: the `Agent` description is a static pointer; the agent-type list arrives once per
    // session as a meta `<system-reminder>` turn. Pushed AFTER the restored history is rendered
    // (it is harness context, not a prior user turn) and only when the transcript does not already
    // carry it, so a `--continue` never shows or sends it twice. #388d: the `--plugin-dir` agents
    // join the same reminder (a stale one is replaced, so a resume still advertises them).
    // #762 item 3: the reminder is capped like the skill catalogue, and the tail moves behind
    // `find_agents`. Under the cap the bytes are the pre-#762 ones.
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    let agents_cap = crate::catalog::agents_inline_cap(&jack_config::SettingsLayers::resolve(
        &cwd,
        &config_home,
    ));
    let agents_step = std::time::Instant::now();
    crate::startup_overlap::log_step("agents-catalog", "start", None);
    jack_core::ensure_agent_types_reminder_with_capped(&mut history, &plugin_agents, agents_cap);
    crate::startup_overlap::log_step("agents-catalog", "end", Some(agents_step.elapsed()));
    // #680 fix 2: with `JACK_MISSING_TOOL_HINT` on, tell the session ONCE which of a fixed list of
    // commonly reached-for tools this environment has. Off (the default) this returns without
    // probing, so the interactive start is byte-identical to the pre-#680 path.
    jack_core::tool_inventory::ensure_tool_inventory(&mut history, &cwd);

    // #534: the interactive launch now carries the held session's fleet runtime. A named launch
    // publishes `<config-home>/sessions/<pid>.json` with its `name`, binds the unix-socket inbox
    // (`ping`/`message`, #83) and journals every inbound frame as the observed `<peer-message …>`
    // user record (#104). The body is also queued for the next turn (#464) — journaling alone
    // reaches the transcript, not the model context. All of this reuses the held path's
    // primitives; only the launch site is new.
    //
    // The transcript writer is a second append handle, because the inbox is served on a
    // background thread while the turn loop owns the session mutex.
    // #763: a SWAPPABLE slot, not a fixed `Option`. This handle is a second `dup` of the
    // transcript fd AND holds its own `Arc` onto the session's lock, so it would keep the
    // previous session's file open and its `flock` held after an in-place switch even once the
    // session itself had released. A slot lets the switch drop it and install the new session's
    // handle in the same step.
    let peer_journal: Arc<std::sync::Mutex<Option<Session>>> =
        Arc::new(std::sync::Mutex::new(None));
    match session.as_ref() {
        Some(session) => match session.lock_ok().peer_writer() {
            Ok(writer) => *peer_journal.lock_ok() = Some(writer),
            Err(err) => {
                eprintln!("error: peer journal: cannot open transcript for writing: {err}");
            }
        },
        None => {
            eprintln!("warning: peer messages will not be journaled (session persistence is off)");
        }
    }
    // #464: the inbox thread hands each inbound body here; the turn loop folds it into the next
    // turn's `history` (the same seam `run_held` uses).
    //
    // #799: it carries the SENDER too. The fold only ever needed the rendered body, but a wake has
    // to attribute the turn (`<peer:name>`) and to remember who said what for the loop guard, and
    // the body alone cannot say which peer it came from.
    let peer_inbox: Arc<std::sync::Mutex<Vec<crate::peer_wake::PeerMsg>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    // #799 §4: both wake guards, session-scoped — a ping-pong between two lanes must stop after one
    // exchange rather than waking forever, and one loud sender must not spend the whole budget.
    let peer_guards = Arc::new(std::sync::Mutex::new(crate::peer_wake::Guards::new()));
    // #799 §5: resolved once at start (a mid-session flip would make the pane's behaviour depend
    // on when it was read). ON unless the setting or `JACK_PEER_WAKE` says otherwise.
    let peer_wake_on = crate::peer_wake::enabled(
        crate::session_facts::resolved_setting(&settings_layers, crate::peer_wake::WAKE_SETTING)
            .as_ref(),
        jack_config::env_first_set(crate::peer_wake::WAKE_KEYS).as_deref(),
    );
    // #749: the SAME inbound gate the held path uses — one type, one set of constants, so a
    // foreign peer and a Jack peer are limited identically (asserted in `turn.rs`'s tests).
    let peer_inbound_gate = Arc::new(std::sync::Mutex::new(
        jack_core::session::PeerInboundGate::new(),
    ));
    // #329: arm the signal cleanup BEFORE the inbox exists, exactly as the held path does — a
    // socket a peer can see must already have an armed owner that unlinks it.
    let peer = crate::peer::SessionPeer::paths(&config_home, messaging_socket_path)
        .with_peer_inbox(peer_inbox_state.clone());
    // #799: the idle REPL is parked in a `select!`, so an arrival has to announce itself or it would
    // wait for the next keystroke — which is the very "nudge by hand" defect #799 measures. Like
    // `report_wake`, a `Notify` stores one permit, so an arrival between two waits is never missed.
    let peer_arrival_wake = Arc::new(tokio::sync::Notify::new());
    let peer_arrival = Arc::clone(&peer_arrival_wake);
    // #621: the interactive surface writes no `stream-json`, so it owes no terminal frame — `None`.
    crate::turn::spawn_peer_cleanup(peer.clone(), None);
    let peer_queue = Arc::clone(&peer_inbox);
    // #763: the inbox thread reads the journal through its own `Arc` onto the slot, so the turn
    // loop can still swap the handle underneath it on a switch.
    let peer_journal_thread = Arc::clone(&peer_journal);
    let bound = peer.bind(
        &config_home,
        &plan.id,
        &cwd,
        name.map(str::to_string),
        move |frame, item_id, sender| {
            let jack_peer::Frame::Message {
                from,
                text,
                reply_to,
                ..
            } = frame
            else {
                return;
            };
            // #749: the SAME inbound gate the held path uses, applied to every peer regardless of
            // which runtime it claims to come from. A refusal is reported, not silently swallowed.
            if !jack_core::session::admit_peer_message(
                &peer_inbound_gate,
                std::time::SystemTime::now(),
            ) {
                crate::notice_sink::emit(&format!(
                    "error: peer inbound limit: dropped a message from `{from}` (more than {} in {}s)",
                    jack_core::session::PEER_INBOUND_MAX_PER_WINDOW,
                    jack_core::session::PEER_INBOUND_WINDOW_SECS
                ));
                return;
            }
            match peer_journal_thread.lock_ok().as_ref() {
                Some(journal) => {
                    if let Err(err) = journal.record_peer_message(&from, &text, &reply_to) {
                        // #746: this runs on the inbox thread at an arbitrary moment, including
                        // mid-turn. It never owns the renderer, so it must not write the tty.
                        crate::notice_sink::emit(&format!("error: peer journal: {err}"));
                    }
                }
                None => crate::notice_sink::emit(
                    "error: peer journal: no transcript to write the message to",
                ),
            }
            peer_queue
                .lock_ok()
                .push(crate::peer_wake::PeerMsg::new_tiered(
                    &from, &text, &reply_to, item_id, sender,
                ));
            // #799: queued before the wake, so the turn the wake opens already has the body. A wake
            // while a turn runs is harmless — the branch re-checks the composer and the guards.
            peer_arrival.notify_one();
        },
    );
    let peer: Option<crate::peer::SessionPeer> = match bound {
        Ok(peer) => Some(peer),
        // The inbox is unix-only (#365). A platform without AF_UNIX keeps launching; it simply
        // has no peer channel, and says so — it is not silently reported as bound.
        Err(err) if err.kind() == std::io::ErrorKind::Unsupported => {
            eprintln!("warning: peer inbox unavailable on this platform: {err}");
            None
        }
        Err(err) => {
            eprintln!("error: peer inbox: {err}");
            return ExitCode::from(1);
        }
    };
    // A normal exit runs destructors; SIGTERM/SIGINT do not, and `spawn_peer_cleanup` above owns
    // those. Both unlink the socket and the discovery entry.
    let _peer_guard = peer.clone().map(PeerCleanup);
    if let Some(peer) = peer.as_ref() {
        // The outbound identity `SendMessage to:"uds:…"` uses: this session's reported name and
        // its own reply socket. `active_session_changed` below re-points the NAME at whatever the
        // session is actually called (#841), so the wire follows a `/rename` or a switch.
        let _ = peer_identity.set(crate::peer::PeerIdentity::new(
            crate::turn::peer_name(&cwd, &plan.id, name),
            peer.socket_path().to_path_buf(),
        ));
    }

    // #737/#761: which session this window is -- `<name> · <short id>`, on the header and (in its
    // own shape) the `irc` bar. Set HERE, below the bind, because all four sources of the answer
    // exist only now: the launch `--name`, the transcript's recorded title, the restored history's
    // first ask, and the plan id -- and #755's registry entry, which only exists once the peer is
    // bound. Every later switch (`/resume`, the picker, `/rename`) goes through the same helper.
    active_session_changed(
        &*ui,
        peer.as_ref(),
        Some(&peer_identity),
        name,
        session.as_ref(),
        &plan.id,
        &history,
    );

    // The permission *mode* is accepted (spec cli-surface §3) and recorded for the status line
    // (#76). #255 wires it into the engine (`base_mode`, above) so the mode is a behavioural
    // control, not just a label.

    // #696 item 1: the notices deferred above are DELIVERED here. Off, that is the same
    // collect-then-write loop in place as before; on, the join moves onto a printer thread, so the
    // slow node is awaited while the loop below already holds a live composer and a submitted prompt
    // is racing it. The sink is the debug log for the reason the block above states — a row would
    // push the banner off the top of the frame.
    //
    // #798 item 3: the judge's startup verdict rides the SAME delivery as a BANNER FACT. Read AFTER
    // the pass, from its thread: that pass is what runs `reconcile_judge`, so the verdict does not
    // exist before it and a caller-side read would race the very pass that records it (an event
    // lost exactly that race). The `then` half also runs inline, so an overlap-off launch still
    // sets it once the pass ran.
    //
    // #870 item 2: the lines are now ROWS, not only debug entries. The frame is long up by this
    // point, so a row cannot push the banner anywhere — reaching the transcript is the whole
    // point: these are what the operator used to get as raw scrollback before the TUI existed.
    //
    // A row is a notice, so the classification matters: a WARN/FAIL line stays as it is, and the
    // healthy chatter is reduced to ONE ready line, because "joined the brain" then "judge warmed"
    // as separate rows is noise the operator cannot act on. `dedupe` drops a repeat of a line
    // already shown — the embedding-tier sentence is emitted from more than one path and used to
    // appear twice verbatim (#870). Dedupe is per launch: the set lives only for this call.
    // The layer-2 vital is first: it is the line most likely to be a fault, so it must not wait
    // behind a node that may be slow to answer.
    //
    // #428: the startup vitals pass runs OFF the input path. It reads the whole transcript store
    // (496 MB / 17k chunks in the reported lane) and measured 12.7 s inline, which is long enough
    // that the session could not answer a submitted prompt until it finished. The pass now runs on
    // its own thread and its row is sent when it lands; setup does not wait for it. Its step line
    // brackets the pass at this site, so the overlap log still shows the cost.
    //
    // #870 item 2: the value is TAKEN rather than printed, and joins the startup notices below as a
    // transcript row. A raw `eprintln!` here is exactly the wall the issue reports: it lands above
    // the TUI on the primary screen and is discarded with it.
    let vitals_step = std::time::Instant::now();
    crate::startup_overlap::log_step("vitals", "start", None);
    let vitals_tx = tree_tx.clone();
    // Whether the pass produced a row, read by the settle hook below so it knows whether to close
    // the startup narrative with the ready row.
    let vitals_row_sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let vitals_row_flag = std::sync::Arc::clone(&vitals_row_sent);
    let vitals_handle = std::thread::Builder::new()
        .name("jack-startup-vitals".to_string())
        .spawn(move || {
            let startup_vital = crate::vitals::startup_line_once();
            crate::startup_overlap::log_step("vitals", "end", Some(vitals_step.elapsed()));
            if let Some(vital) = startup_vital {
                vitals_row_flag.store(true, std::sync::atomic::Ordering::Release);
                let _ = vitals_tx.send(UiEvent::Notice {
                    level: if startup_notice_is_fault(&vital) {
                        jack_tui::NoticeLevel::Warn
                    } else {
                        jack_tui::NoticeLevel::Info
                    },
                    message: vital,
                });
            }
        })
        .ok();
    // A `Mutex<Option<_>>` rather than a bare handle: the settle hook below is an `Fn`, and
    // `JoinHandle::join` consumes the handle, so the hook takes it out through the lock.
    let vitals_handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> =
        std::sync::Mutex::new(vitals_handle);
    // #428: the tail of setup — the notice delivery arm, the slash-command tables read from disk,
    // the loop's own bindings and the `--resume` picker — ran after the `vitals` thread was
    // spawned with no step line of its own, so the span between `vitals phase=end` and the first
    // `relay-91 guard` line (logged from the turn-loop head) was unattributed. This step brackets
    // it: `phase=start` here, `phase=end` immediately before the loop is entered.
    let setup_tail_step = std::time::Instant::now();
    crate::startup_overlap::log_step("setup-tail", "start", None);
    // #299 part C: the once-a-day update check, on its own thread so nothing about it delays the
    // session. It only ever READS the signed manifest and compares versions — the install is
    // deferred to the next launch — so its answer is a standing footer reminder, not an action.
    // Gated on the configured switch so an operator who does not want the traffic can turn it off.
    // The thread is never joined: a check still in flight when the session exits dies with it.
    if crate::update::check_enabled_from(&settings_layers) {
        let ui = Arc::clone(&ui);
        crate::update::spawn_background_check(
            crate::update::Layout::default_prefix(),
            move |line| {
                ui.set_ambient_notice(Some(line));
            },
        );
    }
    {
        let ui = Arc::clone(&ui);
        let notice_tx = tree_tx.clone();
        let ready_tx = tree_tx.clone();
        // A `Mutex` rather than a bare set: `deliver_then` takes an `Fn`, and the thread it may run
        // on needs `Send`, so the set is shared rather than captured mutably.
        let seen: std::sync::Mutex<HashSet<String>> = std::sync::Mutex::new(HashSet::new());
        // A startup line is healthy unless it says otherwise. The markers are the ones the tier
        // lines already use — `UNAVAILABLE`, `not serving`, `failed`, `OFF`, `cannot` — rather than
        // a new vocabulary, so a line the operator must act on can never be filed as chatter.
        let level = |line: &str| {
            if startup_notice_is_fault(line) {
                jack_tui::NoticeLevel::Warn
            } else {
                jack_tui::NoticeLevel::Info
            }
        };
        let deliver = move |line: String| {
            jack_provider::debug::log(&format!("jack-startup: {line}"));
            if !seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(line.clone())
            {
                return;
            }
            let _ = notice_tx.send(UiEvent::Notice {
                level: level(&line),
                message: line,
            });
        };
        // #247: THE STARTUP BOUNDARY, as one visible row. The printer thread is what makes it
        // possible for a startup row to land at any moment, including just after a gate scrolled and
        // just before it read - the reported flakes. There is otherwise no *end* to find: the rows
        // are an unordered burst with no terminator, so a gate can only look for a particular one
        // and hope it has already landed.
        //
        // Emitted by the SINK, so it is ordered by the very thread the flake comes from: whichever
        // gate's row ran, it is below the ready row, and everything below the ready row is finished
        // startup. A gate that waits for this before it acts cannot be overtaken.
        //
        // On by default because it is one row and that boundary is useful outside the harness too.
        // The wordmark theme makes it `-!- jack ready` where the default gives `[note] jack ready`;
        // a gate must look for `jack ready`, not for either prefix.
        // #428: `jack ready` (the row a pty gate waits for before it types) is emitted from the
        // settle hook below, and that hook waits for the notice collection AND the joined vitals
        // thread. Bracket the whole wait from here so its cost is attributable: on the overlap path
        // `deliver_then` returns at once and the closure runs on the notice-sink thread, so the
        // `start` line is written on setup's own thread and the `end` line on the sink thread.
        let settle_step = std::time::Instant::now();
        crate::startup_overlap::log_step("startup-settle", "start", None);
        deferred_notices.deliver_then(deliver, move || {
            ui.set_memory_health(crate::vitals::memory_health_line());
            // #428: the vitals thread is joined HERE, inside the settle hook, so the `jack ready`
            // boundary still lands after the vitals row — the ordering pty gates depend on. With
            // the setup overlap on (the default) this hook runs on the notice-sink thread, not the
            // input path, so a slow store read no longer holds the composer.
            if let Some(handle) = vitals_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = handle.join();
            }
            // Emitted from the SETTLE hook, not per line: `deliver` runs once per startup
            // notice, so a row placed in it repeated for every one of them (a launch with two
            // notices printed `jack ready` twice). The settle hook runs after all of them.
            if vitals_row_sent.load(std::sync::atomic::Ordering::Acquire) {
                let _ = ready_tx.send(UiEvent::Notice {
                    level: jack_tui::NoticeLevel::Info,
                    message: READY_ROW.to_string(),
                });
            }
            // #730: the `jack ready` row has landed, so the footer's startup mark is no longer
            // honest. Cleared here as well as at `splash_loaded` because this is the exact
            // boundary the issue names — the row goes away ON `jack ready`.
            ui.mark_startup_settled();
            // #428: the settle is over — the notices are delivered, the vitals thread is joined
            // and the ready row (if owed) has been sent. This is the last line of the hook.
            crate::startup_overlap::log_step("startup-settle", "end", Some(settle_step.elapsed()));
        });
    }

    // #809/#839/#870: the load is OVER — SAGE, the judge, the MCP connects and the tool set all
    // ran between the live switch and here, which is exactly the window the splash animation
    // belongs to. Freeze the wordmark and stop its timer, so an idle session repaints nothing for
    // a mark already read. It cannot sit at the live switch: the composer being live is #881,
    // which is independent of a load that #839 requires to stay animated.
    ui.splash_loaded();

    // 5. One agent turn per submitted prompt.
    let mut turn: u64 = 0;
    // #547: the suggestion GENERATION. Every operator prompt and every fresh `!` bumps it, and the
    // background review thread only writes the slot if the generation it captured is still current.
    // Without this a slow review from a superseded command could land on top of the row a newer
    // one owns — the row would name the OLD command's output.
    let suggestion_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // #247: the checkpoint list backing an OPEN /rewind picker, if any. Set when the picker is
    // rendered; consumed when the key reader resolves it (`RewindResolved`).
    let mut rewind_open: Option<Vec<Checkpoint>> = None;
    // #507: the model list backing an OPEN `/model` picker, if any. Set when the picker is
    // rendered; consumed when the key reader resolves it (`ModelResolved`) so a stale resolution
    // can never switch the model of a picker that is no longer on screen.
    let mut model_open: Option<jack_tui::ModelPicker> = None;
    // #589: whether a session-picker overlay is OPEN. Like `model_open`, consumed on resolution
    // so a stray keystroke cannot import a session whose picker is gone. A flag rather than the
    // picker itself because the live one lives in the renderer (`pending_session`), which owns the
    // cursor — a second copy here would be state that could drift from the one on screen.
    //
    // #757: it records WHICH surface raised it. `/takeover session` and `/resume` share one
    // overlay, so a dismissal used to be labelled with whichever command this arm happened to
    // name — the operator cancelling `/resume` was told `/takeover session — cancelled`.
    let mut session_open: Option<PickerSurface> = None;
    // #171 S9: the skills half of the interactive resolver (`built-ins ∪ skills`, spec
    // `core/slash-dispatch.md` §1.1/§3.1). An EMPTY list when `--disable-slash-commands` is set: the
    // flag empties the registry, and Jack disables its own built-ins with it (§1.4/§3.5 — a design
    // choice, declared non-coverage against the observed CLI).
    //
    // The menu rows are built from the SAME discovered set, deduped by name (first in discovery
    // order wins — the layer `SkillSet::get` resolves, so the offered row is the body a typed line
    // loads). A skill present at both the user and project tier therefore lists ONCE, and the
    // plugin namespacing (`<plugin>:<skill>`) is preserved because it is part of the name.
    let skill_rows: Vec<jack_tui::slash_menu::LoadedCommand> = if disable_slash_commands {
        Vec::new()
    } else {
        skill_menu_rows(&config_home, &cwd, plugin_dirs)
    };
    let slash_skills: Vec<String> = skill_rows
        .iter()
        .map(|row| row.name.trim_start_matches('/').to_string())
        .collect();
    // #535: the `--plugin-dir` roots' `commands/*.md`, parsed ONCE at session start. Before this
    // the commands were loaded (`plugin_cmd::plugin_payloads`) and dispatched by nobody, so a lane
    // driven by the jack-dev role plugin had no working `/claim` or `/standup` at all. The same
    // resolver the `-p` surface uses runs below, so the two surfaces cannot drift on the name
    // form, and the names feed the completion menu and `/help` so the offered and the dispatchable
    // sets stay equal (#512).
    let plugin_commands: Vec<crate::plugin_cmd::PluginCommandDef> = if disable_slash_commands {
        Vec::new()
    } else {
        crate::plugin_cmd::plugin_commands(plugin_dirs)
    };
    // The menu/`/help` spelling, built ONCE from the same defs the dispatcher resolves against, so
    // the advertised set and the dispatchable set are equal by construction (#512, #535).
    let plugin_command_names: Vec<String> = plugin_commands
        .iter()
        .map(|def| format!("/{}", def.name))
        .collect();
    // #350: the same defs, described for the completion menu — a loaded command carries its own
    // description and argument-hint so the menu annotates it instead of showing a placeholder.
    let loaded_commands: Vec<jack_tui::slash_menu::LoadedCommand> = plugin_commands
        .iter()
        .map(|def| jack_tui::slash_menu::LoadedCommand {
            name: format!("/{}", def.name),
            // #879 F6: stripped at ingestion already (`plugin_commands`); repeated here for the
            // same reason as the skill rows above — this is the seam that registers them.
            description: jack_skills::strip_control_sequences(&def.menu_description()),
            usage: def.menu_usage(),
        })
        .collect();
    ui.set_plugin_commands(loaded_commands);
    ui.set_session_skills(skill_rows);
    // #306 S1: how long the inbox must stay quiet before a burst is relayed as ONE autonomous
    // turn. Two children finishing "together" complete within a few milliseconds of each other;
    // restarting this window on every arrival coalesces them, while a report that lands later
    // (during the relay turn) still earns its own turn.
    const RELAY_COALESCE: std::time::Duration = std::time::Duration::from_millis(250);
    // #552: the quiet window above RESTARTS on every `report_wake`, and that `Notify` is shared
    // with the task registry's `on_change` (installed above), which fires for ANY background-task
    // state change — a child's tool round, a spawn, a join — not only for a report deposit. Under
    // a steady trickle of those the window could restart forever, so a finished monitor's report
    // was never relayed and the lane sat idle until the user typed: the shape this issue reports.
    // This ceiling bounds the TOTAL wait. A burst still coalesces (that is what RELAY_COALESCE is
    // for), but no relay is ever postponed beyond it, so the delay between a terminal monitor
    // event and the turn it causes is bounded rather than merely "usually short".
    const RELAY_COALESCE_CEILING: std::time::Duration = std::time::Duration::from_secs(1);
    // #329: why the session ENDED, when it did not end because the human left. Only an input
    // failure lands here — a failed *turn* leaves the session alive for a retry, so it must not
    // decide the exit status. `None` is a normal quit and exits 0.
    let mut failed: Option<String> = None;
    // #77: the human has ALREADY ended this session, so a CLOSED input channel afterwards is the
    // consequence of their quit, not a failure. The double Ctrl-C is decoded by the key reader,
    // which sends `Quit` and then breaks — dropping its sender. While a turn is still streaming
    // that `Quit` is taken by the turn arm below, whose `break` returns to the idle pass, and the
    // channel that pass reads is already closed: it became `dead_input()`, `failed` was set and a
    // deliberate exit reported 1. Only under load does the turn outlive the keystroke, which is
    // exactly why this redded in the full suite and passed when the gate was run alone.
    let mut quitting = false;
    // #331: the user-facing copy of the reports a relay turn is about to fold, rendered but NOT
    // yet shown. Emitting them at drain time raced the relay turn: the pane showed the report
    // before the lead had been asked, so the #306 relay rows — which read the gateway's request
    // count the moment the text appears — measured a turn that had not happened yet. They are
    // emitted after this turn's model requests complete, which is the first instant both facts
    // are true: the lead was asked AND the user can see what it was told.
    let mut pending_child_notices: Vec<String> = Vec::new();
    // #91: how many of `reports_inbox`'s oldest entries have ALREADY been forwarded to the fold.
    // It lives beside `pending_child_notices` rather than inside the turn because the idle relay
    // branch decides whether a relay turn is owed BEFORE that turn runs.
    let mut relayed_upto = 0usize;
    // #91: how far a relay TURN has carried the inbox. Forwarding is NOT relaying: the forward puts
    // the report in `relay_reports` so the OPENING turn's own fold can deliver it (#91 row 1), and
    // that fold drains the channel — so by the time the turn ends the channel is empty and
    // `relayed_upto` alone would say "done", leaving no autonomous relay turn at all (#306 saw 2
    // requests where it wants 3+). A second cursor, advanced only by a relay turn, is what keeps
    // the obligation alive. Positional rather than a counter, so it cannot drift from the queue:
    // the forward PEEKS, so every entry is still there for the owed turn to fold.
    let mut relayed_by_turn = 0usize;
    // #727: the last term tuple the `relay-91 guard` probe reported, so the line is emitted only
    // when the relay state CHANGES. It used to log at the turn-loop head on EVERY pass, which the
    // 30 fps chip tick and the 500 ms inbox poll re-entered while the session sat idle — 993k
    // identical lines (110 MB) in 5 h. `None` until the first pass, so the baseline still lands.
    let mut last_guard: Option<(usize, usize, usize, bool)> = None;
    // #468: the lead's own file inbox, drained by the idle poll below. It is `team-lead`'s inbox
    // under the default team — exactly the name a worker's `SendMessage {to: "team-lead"}`
    // addresses.
    let team_inbox = jack_core::TeamInbox::new(config_home.clone());
    let mut inbox_tick = tokio::time::interval(TEAM_INBOX_POLL);
    inbox_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // #133: the footer chip's dot tick, while a background shell or sub-agent runs. Created lazily
    // on the first idle frame that has something to animate and dropped again when the last one
    // ends, so a session with nothing in the background keeps exactly its old wakeups.
    let mut chip_tick: Option<tokio::time::Interval> = None;
    // #693: `jack --resume` with no id asks for the picker, and the picker needs a screen. The
    // same rows and the same overlay the `/resume` command raises, so the two entry points are one
    // behaviour rather than two that could drift. An empty folder is reported here and the session
    // starts normally — refusing to start because there is no history to choose from would be a
    // worse answer than an ordinary new session with a note.
    if resume_picker {
        match crate::takeover::resume_rows(&store, Some(&plan.id)) {
            Ok(rows) if rows.is_empty() => {
                ui.reply("no past sessions here".into());
            }
            Ok(rows) => {
                session_open = Some(PickerSurface::Resume);
                // #870 item 4: a `--resume <word>` that matched no single session opens here on
                // that word, so the candidates are the sessions that carry it rather than the
                // whole folder. A bare `--resume` has no word and opens on the plain list.
                ui.render_resume_session_filtered(rows, resume_filter.as_deref());
            }
            Err(message) => {
                ui.emit(UiEvent::Error { message }).await;
            }
        }
    }
    // #819: the armed-schedule count last pushed to the footer. Held across turns so the cell is
    // republished only when the number actually changes, and never once per idle tick.
    let armed_schedules = AtomicUsize::new(0);
    // #819/#820: the held schedules already announced, so a row that stays due is named once.
    let announced_held = std::sync::Mutex::new(Vec::new());
    // #428: the setup tail is over — the loop below is the first place the composer is read, so
    // this is the boundary between setup and the running session.
    crate::startup_overlap::log_step("setup-tail", "end", Some(setup_tail_step.elapsed()));
    // #349: the schedule-store error backoff, so a persistent failure is one notice per window
    // rather than one per 500 ms tick. Held across turns so it survives the whole session.
    let mut schedule_error_backoff = ScheduleErrorBackoff::default();
    loop {
        // #799: the peer that woke THIS turn, and the body it is attributed with. `None` for every
        // operator submit and every report relay, so the two can never be confused downstream.
        let mut peer_woke: Option<(String, String)> = None;
        // #252 / #306 S1: pick the next turn. A prompt typed while a turn was running was
        // deposited on `queued_prompts` rather than dropped, and always wins. Failing that, a
        // finished background report becomes an AUTONOMOUS turn when the composer is empty (the
        // user is idle); while the user is typing the report stays queued in `reports_inbox` and
        // is delivered after their turn ends. Nothing is ever lost, and a relay never overtakes
        // the user's own turn.
        // #891: the `seq`s of prompts taken off the queue, whose pending rows this turn will
        // promote rather than draw afresh. Empty for every other kind of turn.
        let mut promote_seqs: Vec<u64> = Vec::new();
        // #400: whether the queue carried NON-operator text into this turn (a team-inbox drain or
        // a due schedule). Such a prompt still reaches the model, but as `is_meta: true` and a
        // `MetaTurn` row — never as the operator's own ask. False for every other kind of turn.
        let mut promote_meta = false;
        // #962: WHO opened this turn — the row's origin, carried from the take above.
        let mut promote_origin = Origin::Operator;
        // #538: the #91 relay probe now goes to the debug sink (`--debug` / `--debug-file`) instead
        // of an unconditional append to a fixed /tmp path. It used to write on EVERY idle pass with
        // no bound and no flag, which reached 1.68 GB on a tmpfs laptop.
        // #727: and it is emitted only when the tuple CHANGES — the loop head runs on every idle
        // wake (the 30 fps chip tick, the 500 ms inbox poll), so an unconditional log here wrote
        // ~30 identical lines a second (993k lines / 110 MB in 5 h) while nothing was happening.
        let guard = (
            reports_inbox.count(),
            relayed_by_turn,
            relayed_upto,
            ui.composer_text().trim().is_empty(),
        );
        if last_guard != Some(guard) {
            last_guard = Some(guard);
            jack_provider::debug::log(&format!(
                "relay-91 guard: inbox={} by_turn={} forwarded={} composer_empty={}",
                guard.0, guard.1, guard.2, guard.3,
            ));
        }
        let (event, autonomous) = if let Some((text, taken)) = take_queued_turn(&queued_prompts) {
            promote_seqs = taken.iter().map(jack_core::QueuedPrompt::seq).collect();
            // #400: a turn taken off the queue is the operator's own only when the prompt came from
            // the operator. A team-inbox drain or a due schedule is flagged `is_meta` at the turn
            // start below, so it reaches the model without becoming the operator's ask.
            promote_meta = taken.iter().any(|p| !p.origin.is_operator());
            // #962: the row states the class of the prompt that opened it, from the newest entry,
            // so the class travels with the row instead of being re-read off its text later.
            // fs37 point 4: no default guess. `take_queued_turn` returns a non-empty take or
            // nothing, and this arm runs only on the non-empty one, so the `Some` is an invariant
            // rather than a fallback — `Operator` here would quietly re-introduce the guess.
            promote_origin = taken
                .last()
                .map(|p| p.origin.into())
                .expect("a take is never empty: this arm runs only inside the Some");
            // #932: an operator message that OPENS a turn is read at once — it is the turn's own
            // text, so it never waits for a tool round, and it is out of the queue by the time the
            // dispatch seam could look. Recorded before the take's entries are gone from view.
            // Only a prompt that is the OPERATOR's lifts a stop the operator set: a peer, schedule
            // or machine body carries no operator read. The take is FILTERED rather than gated on
            // `promote_meta`, because that flag only says any prompt here is not the operator's —
            // in a MIXED take the lead still reads the operator's message, so the stop must lift by
            // THAT message's seq, not by a newer peer's and not by nothing at all.
            if let Some(seq) = taken
                .iter()
                .filter(|prompt| prompt.origin.is_operator())
                .map(jack_core::QueuedPrompt::seq)
                .max()
            {
                queued_prompts.note_operator_turn_open(seq);
            }
            // #846: the images that came with a queued prompt reach the row as real blocks. The
            // label is already in the text; without this the turn started with `[Image #1]` prose
            // and the model answered "I can't read the image".
            let queued_images: Vec<jack_tui::ComposerImage> = taken
                .iter()
                .flat_map(|prompt| prompt.images.iter())
                .map(|image| jack_tui::ComposerImage {
                    label: image.label.clone(),
                    data: image.data.clone(),
                    media_type: image.media_type.clone(),
                    bytes: image.bytes,
                })
                .collect();
            (
                InputEvent::Submit {
                    text,
                    display: String::new(),
                    images: queued_images,
                },
                false,
            )
        } else if let Some((from, body)) = crate::peer_wake::pending(&peer_inbox, &peer_inbox_state)
        {
            // #799: a peer message is waiting. An operator prompt above already won, so reaching
            // here means the queue is empty. Every guard — switch, repeat, modal, draft, busy — is
            // decided in `peer_wake::decide`; on a hold the marker shows and the message stays
            // queued for the branch below, which folds it as today.
            let state = crate::peer_wake::State {
                busy: false, // this loop body runs only between turns
                modal: ui.modal_open(),
                drafting: !ui.composer_text().trim().is_empty(),
            };
            // Scoped, so the guard is released at the block's end — before the `rx.recv()` await
            // below, which is the `Hold` arm's. An explicit `drop(guards)` reads correctly to a
            // human but not to `clippy::await_holding_lock`, which follows the binding's scope;
            // `Decision` owns its payload (`Wake`, `Hold(Hold)`), so nothing borrows past it.
            let decision = {
                let mut guards = peer_guards.lock_ok();
                crate::peer_wake::decide(peer_wake_on, state, &mut guards, &from, &body)
            };
            match decision {
                crate::peer_wake::Decision::Wake => {
                    // Any marker raised for the held batch is spent now.
                    ui.set_live_notice(None);
                    // The sender and its body ride a local, not the event: the turn then proceeds
                    // down the ordinary submit path, so the wake keeps no second copy of it.
                    peer_woke = Some((from, body));
                    (
                        InputEvent::Submit {
                            text: String::new(),
                            display: String::new(),
                            images: Vec::new(),
                        },
                        true,
                    )
                }
                crate::peer_wake::Decision::Hold(hold) => {
                    // #915: a spent budget is the end of a stretch, not one more queue-and-wait.
                    // The turn above has already settled, so this is where it really stops: the
                    // session reports back in one line and the next peer reply waits for the human.
                    // The queued bodies are NOT dropped — the operator's next turn folds them.
                    if hold == crate::peer_wake::Hold::BudgetSpent {
                        let rounds = peer_guards.lock_ok().budget_rounds();
                        ui.emit(UiEvent::Notice {
                            level: jack_tui::NoticeLevel::Info,
                            message: format!(
                                "reported back after {rounds} peer turns with no message from you \
                                 \u{2014} the next peer reply waits for your turn"
                            ),
                        })
                        .await;
                    }
                    // §3: the operator must SEE that something waits, and is woken the moment it
                    // is safe. `rx.recv()` is exactly that moment — the next keystroke.
                    ui.set_live_notice(Some(&crate::peer_wake::hold_marker(
                        hold,
                        crate::peer_wake::pending_count(&peer_inbox, &peer_inbox_state),
                    )));
                    match rx.recv().await {
                        Some(event) => (event, false),
                        None => (dead_input(), false),
                    }
                }
            }
        } else if reports_inbox.count() > relayed_by_turn {
            // #942 point 5: is EVERY report owed a turn one the operator's ctrl+k ENDED? If so, no
            // turn is opened: the reports are folded into `relay_reports` here and delivered by the
            // next turn somebody opens — the operator's message, a peer wake, a schedule, or a
            // report from a run the key did NOT end. Pressing the key to stop a runaway fleet used
            // to restart that fleet at once to process its own wake-ups.
            //
            // Decided by the RUN ID of each report, never by `pool_is_stopped()`: the stop stands
            // for the whole time the operator writes nothing, so that state alone would swallow
            // every unrelated report for hours. `stopped_run_held` PEEKS — a held report whose
            // batch opens a turn below is spent there, not here — and the spend is consume-once, so
            // a monitor's next window, same id and later sample, opens a turn as it always did.
            //
            // A MIXED batch opens the turn as usual and folds the held report inside it: delaying a
            // report that already has a turn to ride in would be strictly worse than folding it.
            let owed = reports_inbox.pending_from(relayed_by_turn);
            let all_held = !owed.is_empty() && owed.iter().all(|report| report.stopped_by_key);
            // #932: which ids the batch carries and what each says the key did, so a batch that
            // opens a spare turn names the report that un-deferred it instead of an empty screen.
            jack_provider::debug::log(&format!(
                "89-defer: owed={} all_held={} terms={:?}",
                owed.len(),
                all_held,
                owed.iter()
                    .map(|r| (r.handle.id.as_str(), r.stopped_by_key, r.terminal))
                    .collect::<Vec<_>>()
            ));
            if all_held {
                for report in owed {
                    // #942 review H1: EVERY report of a held batch is delivered — asking and
                    // spending are two things, and the spend is on the run being OVER, not on the
                    // first report of it. Asking with `take_stopped_run` here dropped the second
                    // report of an id (a watch's exit after its progress window, both in one batch),
                    // and the whole-inbox catch-up below meant it was not deferred either, just gone.
                    pending_child_notices.push(report.render());
                    relay_reports.notify(report.clone());
                    if report.terminal {
                        // This was the run's last report, so the hold is spent here. A window keeps
                        // the id held for the exit still to come.
                        jack_graph::workers::spend_stopped_run(&report.handle.id);
                    }
                }
                // The whole inbox has now been carried, so both cursors catch up — the same
                // assignment a served relay makes. Without it this branch runs on every idle pass.
                let carried = reports_inbox.count();
                relayed_upto = relayed_upto.max(carried);
                relayed_by_turn = carried;
                continue;
            }
            // #91: temporary instrumentation — name every term the relay decision reads, so a gate
            // run says which one is wrong instead of another guess. Remove once green.
            jack_provider::debug::log(&format!(
                "89-relay-guard: inbox={} by_turn={} forwarded={} composer_empty={}",
                reports_inbox.count(),
                relayed_by_turn,
                relayed_upto,
                ui.composer_text().trim().is_empty(),
            ));
            // #91: the question is "is there a report no relay TURN has carried yet?". `relayed_by_turn`
            // is a position in the inbox that only a relay turn advances, so this is true exactly
            // while something is owed one and false once the turn has been served.
            //
            // Four wrong questions were tried before this one, each measured on a remote runner:
            //  - `!reports_inbox.is_empty()`: the mid-turn forward peeks, so the inbox stays full
            //    after a relay and the loop came straight back for a SECOND one — 5 requests where
            //    #306 wants 4.
            //  - `count() > relayed_upto` (what was FORWARDED): the forward also pushes onto
            //    `relay_reports`, so the OPENING turn's own fold delivered the report and the cursor
            //    said "done" — no relay turn started at all, 2 requests, and #91 row 1's mid-turn
            //    delivery is preserved by exactly that fold.
            //  - `!relay_reports.is_empty()`: cleared by that same fold, so it read false for the
            //    same reason.
            //  - `relay_owed > relay_done` (two counters): right in principle, but the counts track
            //    the same queue `relayed_upto` already indexes, so the position carries the same
            //    meaning with less state and no way to drift.
            // Forwarding a report and relaying it are two different events; only a cursor advanced
            // by the relay turn itself separates them. Because the forward peeks, the entry is
            // still there for the owed turn to fold, so the two never race.
            // A submit already queued in the input channel outranks a relay, so the user's own
            // turn is never reordered behind an autonomous one.
            match rx.try_recv() {
                Ok(event) => (event, false),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    if ui.composer_text().trim().is_empty() {
                        // Coalesce a burst: wait for a quiet window, restarting whenever another
                        // report lands. Only then drain the whole batch into the fold channel.
                        settle_relay_burst(&report_wake, RELAY_COALESCE, RELAY_COALESCE_CEILING)
                            .await;
                        // A submit — or a draft — that landed during the window still outranks the
                        // relay, so an autonomous turn never overtakes the user's own.
                        match rx.try_recv() {
                            Ok(event) => (event, false),
                            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                                if ui.composer_text().trim().is_empty() {
                                    for (i, report) in reports_inbox
                                        .pending_from(relayed_by_turn)
                                        .into_iter()
                                        .enumerate()
                                    {
                                        // #91: a report the mid-turn pass already forwarded is past
                                        // `relayed_upto`, so it must not advance that cursor again —
                                        // but it must still be notified onto `relay_reports` HERE,
                                        // because the opening turn's own fold already drained that
                                        // channel. Skipping the notify too left the relay turn
                                        // hollow: it ran with an empty fold, made no request, and
                                        // the lead count stayed at 2 (the guard instrumented
                                        // `inbox=2 by_turn=2` for 19 passes while the gates still
                                        // said "the lead made 2 request(s)").
                                        //
                                        // #91: the NOTICE, though, belongs to the relay turn even
                                        // for an already-forwarded report. Queueing it at forward
                                        // time attached it to the turn that merely FORWARDED the
                                        // report, so it rendered at THAT turn's end while the lead
                                        // count was still 2 — the grid showed the result and the
                                        // relay turn never ran. `accept_306_report_is_relayed_with
                                        // _no_user_input` asserts the count for exactly this
                                        // reason: a notice is not a relay. Collected here and
                                        // emitted after the relay turn asks the lead.
                                        // #942 review M1: a batch with one stopped id and one live
                                        // id comes through here. The live one opens the turn (right)
                                        // and the held report rides it — but the held id must be
                                        // retired, or its NEXT report is suppressed and folded for
                                        // no reason, and the entry is then only cleared by `resume`
                                        // or `clear`: a leak. Retire only when the run is over, so a
                                        // watch's later window still rides this same turn (H1).
                                        if report.terminal {
                                            jack_graph::workers::spend_stopped_run(
                                                &report.handle.id,
                                            );
                                        }
                                        let already_noticed = relayed_by_turn + i < relayed_upto;
                                        if !already_noticed {
                                            relayed_upto += 1;
                                        }
                                        // #331: a child's report must reach the USER, not only the
                                        // lead's model context. Until this, the only copy was the one
                                        // `fold_background_reports` injected for the relay turn, so a
                                        // milestone the child sent (`SendMessage`) or a completion it
                                        // produced was invisible on the pane unless the model
                                        // happened to repeat it. The #306 S2 contract names the
                                        // surface: harness notices render through `UiEvent::Notice`,
                                        // and a child's content milestone is relayed as-is. One event
                                        // per line — the renderer welds an embedded `\n` into a
                                        // single row (#186).
                                        // #841: ONE event for the whole report, not one per line.
                                        // The report is `header\nbody\nfull output: <log>`, and the
                                        // renderer folds it to a single summary row — the body stays
                                        // in the log. Splitting it here handed the renderer a bare
                                        // header with no body, so it could count nothing and every
                                        // window's raw bytes became rows under the answer.
                                        pending_child_notices.push(report.render());
                                        // Always: this is what the relay turn's fold reads.
                                        relay_reports.notify(report);
                                    }
                                    // #91: the relay turn has now carried the whole inbox, so the
                                    // turn cursor catches up in one step — assigned, not advanced per
                                    // report, so a batch of two asks for ONE turn (#306's point).
                                    relayed_by_turn = relayed_upto;
                                    // The request carries no user text; the folded report is the
                                    // turn's input.
                                    (
                                        InputEvent::Submit {
                                            text: String::new(),
                                            display: String::new(),
                                            images: Vec::new(),
                                        },
                                        true,
                                    )
                                } else {
                                    match rx.recv().await {
                                        Some(event) => (event, false),
                                        None => (dead_input(), false),
                                    }
                                }
                            }
                        }
                    } else {
                        // The user is mid-draft: hold the report until their turn ends. The key
                        // reader sends no event per keystroke, so block on the submit itself.
                        match rx.recv().await {
                            Some(event) => (event, false),
                            None => (dead_input(), false),
                        }
                    }
                }
            }
        } else {
            // #133: arm the chip's dot tick on the first idle pass that has a shell or sub-agent to
            // animate, and drop it again once the last one ends. Re-evaluated here, on every idle
            // pass, so the tick follows the work rather than a snapshot taken once. Two constants
            // and one Option: a session with nothing in the background wakes exactly as before.
            if ui.chip_animating() {
                if chip_tick.is_none() {
                    let mut iv = tokio::time::interval(CHIP_ANIM_TICK);
                    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    // The first tick of a fresh interval is immediate; consume it so the idle pass
                    // below is not also the frame that draws it twice over.
                    iv.reset();
                    chip_tick = Some(iv);
                }
            } else {
                chip_tick = None;
            }
            // #91 shape 6: the waits are no longer gathered here. Each one is recorded by the
            // registry that OWNS it at the moment it registers (a watch arming, a shell going
            // background, a monitor starting) and cleared at its terminal transition, so the
            // `vitals` row is fed by code that compiles in every build rather than only under the
            // TUI — and it stays accurate during a turn, which an idle-pass snapshot could not.
            tokio::select! {
                event = rx.recv() => match event {
                    Some(event) => (event, false),
                    // #77: the reader is already gone BECAUSE the human quit; the closed channel
                    // is the consequence, not a failure, so hand the loop the `Quit` it wanted.
                    None if quitting => (InputEvent::Quit, false),
                    None => (dead_input(), false),
                },
                // A report landed while the REPL was idle. Re-evaluate: an empty composer turns it
                // into a relay above; a non-empty one leaves it queued for the user's turn end.
                _ = report_wake.notified() => continue,
                // #799: a peer message landed while the REPL was idle. Re-evaluate: the peer branch
                // above decides whether this may open a turn, and holds it (with a marker) if not.
                _ = peer_arrival_wake.notified() => continue,
                // #371: a background child started earlier changed state (a tool, or its join).
                // Render it and stay idle — this is the listing the stop key acts on.
                Some(tree_event) = tree_rx.recv() => {
                    ui.emit(tree_event).await;
                    continue;
                }
                // #133: step the footer chip's dots while background work runs. Armed only while a
                // shell or sub-agent is live (the `chip_tick` arm above re-evaluates on every idle
                // pass), so a quiet session keeps its old wakeups. Steps the chip alone — no event,
                // no turn — and the renderer diffs, so only the dots' cells repaint.
                _ = async {
                    match chip_tick.as_mut() {
                        Some(iv) => iv.tick().await,
                        // Never fed: parks forever so the arm simply never fires.
                        None => std::future::pending().await,
                    }
                } => {
                    ui.tick();
                    continue;
                }
                // #468: a worker wrote this session's inbox from ANOTHER process. Drain it into
                // the queued-prompt channel — a queued prompt is picked up at the top of this
                // loop, so the idle lead wakes and runs an autonomous turn over the message.
                _ = inbox_tick.tick() => {
                    drain_team_inbox_into_queue(&team_inbox, &queued_prompts);
                    // #626: the same tick fires this session's due schedules. It shares the poll
                    // rather than adding a second timer: both are "something outside this process
                    // wants a turn", or have identical cost when idle (one read of a small file).
                    // #819: the session id is read HERE, not captured once, so a `/resume`
                    // midway through the loop stamps later schedules with the session the operator
                    // is now actually in rather than the one they left.
                    let schedule_session = session
                        .as_ref()
                        .map(|s| s.lock_ok().id().to_string())
                        .unwrap_or_else(|| plan.id.clone());
                    // And the tool follows the same switch, so a row armed after a `/resume` is
                    // owned by the session the operator is actually in.
                    if let Ok(mut cell) = schedule_owner.lock() {
                        if cell.as_ref().map(|owner| owner.session.as_str())
                            != Some(schedule_session.as_str())
                        {
                            *cell = Some(jack_tools::schedule_store::Owner {
                                session: schedule_session.clone(),
                                cwd: cwd.display().to_string(),
                            });
                        }
                    }
                    fire_due_schedules(
                        &config_home,
                        &queued_prompts,
                        &schedule_session,
                        &ui,
                        &armed_schedules,
                        &announced_held,
                        &mut schedule_error_backoff,
                        &crate::notice_sink::emit,
                    )
                    .await;
                    // #772 §2: an open background row's tail follows a file NO event in this process
                    // announces — the job writes it from its own process. The tick is the redraw
                    // that keeps it live, and it rides this poll rather than adding a timer, like
                    // the schedules above. Asked only while a tail is open, so every other idle
                    // session paints exactly the frames it did before.
                    if ui.tail_view_open() {
                        ui.tick();
                    }
                    // #409: the operator scrolled past the top of what is loaded — page the next
                    // older chunk in from the history and hoist it above the pane. Display-only:
                    // nothing here reaches the model's context.
                    if ui.take_want_older() {
                        page_older(&ui, &history, &mut paged_from, 0).await;
                    }
                    continue;
                }
            }
        };
        match event {
            InputEvent::Submit {
                mut text,
                display,
                images,
            } => {
                // #538: #91 relay probe — debug sink, not a fixed /tmp append.
                jack_provider::debug::log(&format!(
                    "relay-91 turn-start: autonomous={} fold_empty={} text_empty={}",
                    autonomous,
                    relay_reports.is_empty(),
                    text.trim().is_empty(),
                ));
                // An autonomous relay carries no user text: the folded report IS its input, and
                // there is no user message to echo, journal, or record as the "last prompt".
                if !autonomous && text.trim().is_empty() {
                    continue;
                }
                // #547: an operator prompt SUPERSEDES a pending `!`-review suggestion. The row
                // answered a command that is now behind the operator, so it is cleared and the
                // generation bumped — a review still in flight from the previous command can then
                // never land its line on top of the row this turn belongs to.
                if !autonomous {
                    ui.set_suggestion(None);
                    suggestion_gen.fetch_add(1, Ordering::SeqCst);
                }
                // #915: the operator taking a turn closes the peer stretch. Speaking IS the reset —
                // a burst after it starts clean.
                if !autonomous && peer_woke.is_none() {
                    peer_guards.lock_ok().reset_budget();
                }
                // #546 (§3, the operator side): a paste or image bounded by the payload budget is
                // announced **at submit time**, before the turn runs on content the model never
                // saw. A paste that silently proceeded would leave the operator believing the
                // model read what they pasted. The marker is already in `text` (that is what the
                // model will read), so this quotes it back rather than reconstructing the size —
                // one source of truth, no second arithmetic to drift.
                for marker in bounded_markers(&text) {
                    ui.emit(UiEvent::Notice {
                        level: jack_tui::NoticeLevel::Warn,
                        message: marker,
                    })
                    .await;
                }
                // T-42 (§9.2): a leading `!` runs the rest of the line as a SHELL command in the
                // session, and its output is inserted into the transcript — Jack handles it
                // locally, so the model never sees it. The sibling of the `/word` intercept below:
                // like that one, the user's own text is echoed so the transcript shows what ran.
                if let Some(body) = text.trim_start().strip_prefix('!') {
                    let body = body.trim();
                    ui.emit(UiEvent::UserTurn {
                        turn,
                        text: text.clone(),
                    })
                    .await;
                    // #547 F4: the `!` line is journalled, as it was when it fell through to the
                    // turn path's own `record_prompt`. Written BEFORE the shell runs, which is the
                    // turn path's order: the operator's ask is on disk ahead of the work.
                    journal_bang_line(session.as_ref(), &text);
                    // #929 layer B: a `!` line runs raw `sh`, not the Bash tool, so the effect
                    // check is armed here too. The operator is told what moved; the model is not,
                    // because a `!` line's work never reaches it anyway.
                    let effect_guard = jack_tools::effect_check::Guard::begin(&cwd);
                    match run_shell(body, &cwd) {
                        Ok(out) => {
                            // #929 layer B: report what moved before the output paints, so the
                            // notice sits above the lines it belongs to. The model is not told.
                            if let Some(guard) = effect_guard {
                                let backup = jack_tools::effect_check::backup_dir("bang");
                                if let Some(report) = guard.finish(body, &backup, false) {
                                    for line in &report.operator {
                                        // #961 point 4: `ui.reply` writes into the shell card's
                                        // own output, which scrolls away with it. `diag::emit`
                                        // writes the debug record and lands the line as its own
                                        // `-!-` row, so a `!` edit that changed a policy file is
                                        // still readable after the output has gone.
                                        jack_core::diag::emit(line);
                                    }
                                }
                            }
                            // One `Notice` per line: the renderer builds a single row per event and
                            // an embedded `\n` would be welded into it (the #186 defect), so
                            // multi-line output is split here rather than passed through whole.
                            // The transcript keeps the pre-#354 combined rendering (stdout, then
                            // stderr, `[exit N]` on failure) byte-for-byte.
                            let shown = out.combined();
                            let shown = shown.trim_end_matches('\n');
                            if shown.is_empty() {
                                ui.reply("(no output)".into());
                            } else {
                                for line in shown.lines() {
                                    ui.reply(line.to_string());
                                }
                            }
                            // #547: the review runs in the BACKGROUND over a CHEAP context and
                            // lands as a non-blocking suggestion row — never a foreground turn.
                            // The output above has already painted, so the operator can type the
                            // next command at once; `continue` keeps the line local the way
                            // `JACK_BANG_REVIEW=0` always did, so `text` never reaches the model.
                            //
                            // #486: the review asks for NO tool (`tools: Vec::new()`), so the
                            // untrusted-shell origin has nothing left to gate — a review that
                            // cannot call a tool cannot act on a path the output named. The bytes
                            // are still escaped and bounded before they leave this frame, so an
                            // output-carried tag delimiter cannot close a block it sits in.
                            if bang_review_enabled() {
                                // A fresh `!` supersedes an older review: the slot is cleared
                                // and the generation bumped, so a late answer from the previous
                                // thread can never label this command's output.
                                ui.set_suggestion(None);
                                let gen = suggestion_gen.fetch_add(1, Ordering::SeqCst) + 1;
                                let gen_check = Arc::clone(&suggestion_gen);
                                let provider = provider.clone();
                                let model = agent.active_model();
                                let review_ui = Arc::clone(&ui);
                                const BOUND: usize = 8_000;
                                let command = neutralise_tag_delimiters(body);
                                let stdout = neutralise_tag_delimiters(&bound_bash_output(
                                    &out.stdout,
                                    BOUND,
                                ));
                                let stderr = neutralise_tag_delimiters(&bound_bash_output(
                                    &out.stderr,
                                    BOUND,
                                ));
                                let exit =
                                    crate::bang_suggest::exit_label(out.interrupted, out.exit);
                                std::thread::spawn(move || {
                                    // The empty `recent` IS the cheap context: the command, its
                                    // bounded streams and the exit status, never the session.
                                    if let Some(line) = crate::bang_suggest::run_review(
                                        &provider, &model, &command, &stdout, &stderr, &exit, "",
                                    ) {
                                        // #547: land the line through the ONE gate that answers
                                        // both "is this still the CURRENT command" (a newer prompt
                                        // or `!` bumped the generation) and "is the session still
                                        // ALIVE" (F1: this thread is detached, so by the time the
                                        // model answers the exit path may have restored the
                                        // terminal — a repaint then would write into the shell).
                                        land_bang_suggestion(
                                            &gen_check,
                                            gen,
                                            suggestion_may_draw(),
                                            line,
                                            |landed| {
                                                review_ui.set_suggestion(landed);
                                            },
                                        );
                                    }
                                });
                            }
                            continue;
                        }
                        Err(message) => {
                            ui.emit(UiEvent::Error { message }).await;
                            continue;
                        }
                    }
                }

                // #171 / #202 defect 3: INTERCEPT a leading `/word` BEFORE the model sees it. An
                // unimplemented slash command is not inert — sent to the model it is SIMULATED,
                // convincingly (`/quit` made the model role-play ending the session while the
                // session continued). Jack answers here, so the model is never in a position to
                // impersonate a command; `/help` and `/effort` are the operator's asks.
                //
                // §1.2/§3.3: a DOUBLED leading slash is the escape for literal text — it is
                // model-bound, not a lookup. Drop the escape slash and fall through.
                let trimmed = text.trim_start();
                if trimmed.starts_with("//") {
                    let offset = text.len() - trimmed.len();
                    let leading = text[..offset].to_string();
                    let rest = text[offset + 1..].to_string();
                    text = format!("{leading}{rest}");
                } else if let Some(block) = crate::slash::resolve_plugin_command(
                    &text,
                    &plugin_commands,
                    !disable_slash_commands,
                ) {
                    // #535: a `--plugin-dir` command, on its NAMESPACED spelling only
                    // (`/jack-dev:claim 123`). Unlike a built-in it does not ACT — it EXPANDS into
                    // the observed `<command-message>` block, which becomes this turn's prompt, so
                    // it falls through to the model instead of `continue`-ing. The resolver is the
                    // same one `-p` uses, so the two surfaces cannot drift on the name form; a
                    // BARE `/claim` never matches here and keeps its skill-only reading (E2/P8).
                    text = block;
                } else if let Some(cmd) = trimmed.strip_prefix('/') {
                    // Owned, so the `text` borrow (`trimmed` → `cmd`) ends here and the commands
                    // that REWRITE `text` below — `/plugin-builder` is one — are free to assign.
                    let cmd = cmd.to_string();
                    let word = cmd.split_whitespace().next().unwrap_or("");
                    // #866: an IRC name is an ALIAS — resolve it to the command it renames and
                    // match THAT, so a second name never needs a second handler. `word` stays the
                    // typed name because the argument offset is its length, and `coded` stays
                    // the target because `/join 3f2a` has to slice `3f2a`, not `join`.
                    let coded = jack_tui::slash_menu::canonical(word)
                        .map_or(word, |name| name.trim_start_matches('/'));
                    // #171 S9: with `--disable-slash-commands` the registry is empty, so every
                    // built-in resolves as an unknown name. The wording is the observed unknown
                    // result (§1.2); "not implemented" would claim Jack lacks a command the user
                    // merely disabled.
                    if disable_slash_commands {
                        ui.emit(UiEvent::Error {
                            message: format!("Unknown skill: {word}"),
                        })
                        .await;
                        continue;
                    }
                    // #171 §3.1: the interactive surface resolves `built-ins ∪ skills`, with the
                    // built-in table FIRST (the union's precedence is not observed; the table is
                    // the one Jack ships). A name that resolves ONLY to a loaded skill is NOT
                    // intercepted — Jack's system prompt tells the model to invoke user skills
                    // with the Skill tool. Its `<command-message>` expansion is #177's contract,
                    // not re-observed here.
                    // #314/#512: the table is DERIVED from the one command registry in the ungated
                    // `slash` module (itself fed by `jack_tui::slash_menu`), so the generated
                    // self-map, the menu and `/help` all read the same source; this site is a
                    // consumer, not a second copy.
                    // An alias is in the registry, so it intercepts exactly as its target does
                    // (#866) — otherwise `/join` would fall through to the model as a skill.
                    let is_builtin = crate::slash::interactive_builtins()
                        .any(|name| name == word || name == coded);
                    let is_skill = slash_skills.iter().any(|s| s.as_str() == word);
                    if is_builtin || !is_skill {
                        // #247/#232: `/rewind` opens the graphical picker (Up/Down move, Enter
                        // restores, Esc cancels) and restores the chosen checkpoint; `/rewind <n>`
                        // restores that turn directly, no picker. Handled out of the match below
                        // because it can emit several lines and it drives a modal.
                        if coded == "rewind" {
                            rewind_begin(&ui, file_history.as_ref(), &cmd, &mut rewind_open).await;
                            continue;
                        }
                        // #301: `/plugin-builder` is a DOOR, not a handler — it rewrites the line
                        // into an agent invocation and lets the turn below run, so the model spawns
                        // the builder. It is placed BEFORE the skill fallback so a skill that
                        // happens to share the name cannot shadow the door, and it is flagged
                        // `handled_in_place` so the `continue` that ends a normal command's turn
                        // is skipped for it — the turn must reach the model. The user turn itself
                        // is rendered by the ordinary path below, from the rewritten text.
                        let mut handled_in_place = false;
                        if coded == "plugin-builder" {
                            let ask = cmd
                                .trim_start()
                                .split_once(char::is_whitespace)
                                .map(|(_, rest)| rest)
                                .unwrap_or("");
                            text = crate::slash::plugin_builder_prompt(ask);
                            ui.emit(UiEvent::Notice {
                                level: jack_tui::NoticeLevel::Info,
                                message: crate::slash::PLUGIN_BUILDER_NOTICE.into(),
                            })
                            .await;
                            handled_in_place = true;
                        }
                        let reply = match coded {
                            "quit" | "exit" => {
                                // #829: an operator's own ending, recorded before the break so it
                                // is the cause the teardown reports rather than a bare `unknown`.
                                jack_core::exit_reason::record(
                                    jack_core::exit_reason::Cause::ExplicitExit,
                                );
                                ui.reply("exiting".into());
                                break;
                            }
                            // #212: the help must tell the TRUTH. `/notacommand` is now
                            // INTERCEPTED and refused (see the `_` arm below), so the old sentence
                            // — "no other slash command is built yet" — was a lie the user could
                            // disprove in one keystroke. Name the implemented set AND the refusal
                            // the user will see (#171 adds the skills half of the resolver).
                            // #253: `/help <command>` answers with THAT command's usage and
                            // description; a bare `/help` keeps the whole list. A name the registry
                            // does not carry falls back to the list rather than answering nothing.
                            "help" => {
                                let named = cmd
                                    .trim_start()
                                    .split_once(char::is_whitespace)
                                    .map(|(_, rest)| rest.trim())
                                    .unwrap_or("");
                                match crate::slash::help_usage(named) {
                                    Some(line) => Some(line),
                                    None => Some(crate::slash::help_text(&plugin_command_names)),
                                }
                            }
                            "effort" => Some(format!("effort: {effort}")),
                            // Bare toggles. The transcript already on screen is re-laid too.
                            "quiet" => {
                                let arg = cmd
                                    .trim_start()
                                    .split_once(char::is_whitespace)
                                    .map_or("", |(_, rest)| rest.trim());
                                let on = match arg.to_ascii_lowercase().as_str() {
                                    "" => Some(!ui.quiet()),
                                    "on" => Some(true),
                                    "off" => Some(false),
                                    _ => None,
                                };
                                Some(match on {
                                    Some(on) => {
                                        ui.set_quiet(on);
                                        quiet_notice(on, &quiet_keymap)
                                    }
                                    None => format!("/quiet takes on or off, not {arg:?}"),
                                })
                            }
                            // #708: the same registry `jack vitals` runs. One line per check, and a
                            // FAIL is folded into the reply so the operator sees the cause and its
                            // fix without leaving the session. The probes are std-only and
                            // time-bounded, so this does not need the async runtime.
                            // #796: the report is a TABLE, so it renders as a block like the
                            // listings above. As a one-row `Notice` its newlines were welded and
                            // the columns were lost, which is unreadable at 30+ checks.
                            "vitals" => {
                                let checks = crate::vitals::run_all();
                                let mut message = crate::vitals::render_table(
                                    &checks,
                                    match ui.pane_width() as usize {
                                        0 => crate::assets::cli_width().saturating_sub(7),
                                        w => w.saturating_sub(7),
                                    },
                                );
                                if crate::vitals::exit_code(&checks) != 0 {
                                    message.push_str("\nvitals: at least one check FAILED\n");
                                }
                                ui.emit(UiEvent::NoticeBlock { message }).await;
                                None
                            }
                            // #89: the node's own brain view (and the federation page behind the
                            // `/links` alias). The route is probed against the live node inside
                            // `brain::open` and never assumed, and the ownership question is asked
                            // there too — a foreign node on Jack's port is not opened.
                            "brain" => {
                                // The alias keeps ONE handler (#866): the typed name only picks
                                // the page, so `/links` is not a second arm with its own copy.
                                let paths = if word == "links" {
                                    crate::brain::LINKS_PATHS
                                } else {
                                    crate::brain::VIEW_PATHS
                                };
                                Some(crate::brain::open(paths).message())
                            }
                            // #507: `/model` with no argument opens the picker; `/model <name>`
                            // switches the session's model for the following turns. The choices
                            // come from the gateway's own `/v1/models` answer (the source of
                            // truth), with the settings-configured names as an offline fallback.
                            "model" => {
                                let rest = cmd.trim_start();
                                let args = rest[word.len()..].trim();
                                let current = agent.active_model();
                                let (choices, list_error) =
                                    model_choices(&settings_layers, &current).await;
                                if let Some(reason) = list_error {
                                    ui.reply(format!(
                                        "model: could not read the gateway's model list \
                                         ({reason}); offering the models this session \
                                         configures"
                                    ));
                                }
                                if args.is_empty() {
                                    model_open = Some(jack_tui::ModelPicker::new(
                                        current.clone(),
                                        choices.clone(),
                                    ));
                                    ui.render_model(&current, &choices);
                                    None
                                } else {
                                    match choose_model(args, &choices, &current) {
                                        Ok(name) => {
                                            // The live-switch path: the agent's next turn reads
                                            // the new id, and the status line follows.
                                            agent.set_model(&name);
                                            ui.set_model(&name);
                                            Some(format!("model: {name}"))
                                        }
                                        Err(message) => {
                                            ui.emit(UiEvent::Error { message }).await;
                                            None
                                        }
                                    }
                                }
                            }
                            // #436 S2: memories the gate holds are decided here, with no dashboard
                            // in the loop — `list`, `accept <id>`, `reject <id>`, and #798's
                            // `rejudge` which settles the unjudged backlog. A failure is
                            // reported as an error, never as an empty queue.
                            // #519: the built-in is `/review-queue`; `/review` is left to the
                            // bundled diff-review skill, which a built-in of that name silently
                            // shadowed (built-ins resolve before skills).
                            "review-queue" => {
                                // `cmd` may carry leading spaces (`/ review`), so slice the word
                                // off its own start rather than the raw offset.
                                let rest = cmd.trim_start();
                                let args = rest[word.len()..].trim();
                                match crate::sage::review_report(args) {
                                    Ok(report) => Some(report),
                                    Err(err) => {
                                        ui.emit(UiEvent::Error { message: err }).await;
                                        None
                                    }
                                }
                            }
                            // #587: the importer as a slash command. It ACTS — it runs the SAME
                            // `takeover` code the CLI runs, with its streams captured instead of
                            // written to the terminal — so `/takeover detect` and
                            // `jack takeover detect` are one rendering, not two. Parsing goes
                            // through clap (`slash::parse_takeover`), so the verbs, flags and
                            // their conflicts are the CLI's own grammar rather than a second one
                            // that could accept what the binary refuses.
                            //
                            // Unlike `/help`, this arm does its own rendering: a real run can emit
                            // many lines and can fail, so it emits the text itself and returns
                            // `None` rather than handing a `Some(String)` back to the reply path.
                            // #739: the four listings, running the SAME discovery the CLI runs
                            // (`crate::assets::rows_for`), so the session and `jack skills` can
                            // never disagree about what a row's source layer is. `agents` is
                            // included here even though it has a CLI arm: in-session it must list
                            // the plugin and built-in sets this session actually resolved.
                            "agents" | "skills" | "commands" | "hooks" | "tools" | "mcp"
                            | "plugins" => {
                                // #358: `/plugins enable|disable <name> [--project]` ACTS through the
                                // same `toggle_plugin` routing the `jack plugin` verb uses. A BARE
                                // `/plugins` opens the Plugins tab, closing the loop the tab cannot
                                // itself provide (rows carry counts, not toggles).
                                if coded == "plugins" {
                                    let rest = cmd.trim_start();
                                    let args = rest[word.len()..].trim();
                                    if !args.is_empty() {
                                        match crate::assets::plugins_command(args, &cwd) {
                                            Ok(message) => {
                                                ui.reply(message);
                                            }
                                            Err(err) => {
                                                ui.emit(UiEvent::Error { message: err }).await;
                                            }
                                        }
                                        continue;
                                    }
                                }
                                // #847: the four MENU tabs open the interactive surface; commands
                                // and hooks have no tab (they are a flat list with nothing to act
                                // on), so they keep the block listing below.
                                //
                                // #866: keyed on `coded`, not `word`, so an IRC alias reaches the
                                // same tab and the same kind — `/list` must open Agents rather than
                                // fall through to the Hooks default below.
                                if let Some(tab) = jack_tui::asset_menu::Tab::from_command(coded) {
                                    let disabled = crate::assets::mcp_disabled();
                                    let rows = crate::assets::menu_rows_for(
                                        tab,
                                        &config_home,
                                        &cwd,
                                        plugin_dirs,
                                        &disabled,
                                    );
                                    let counts = crate::assets::menu_counts(
                                        &config_home,
                                        &cwd,
                                        plugin_dirs,
                                        &disabled,
                                    );
                                    ui.render_menu(tab, rows, counts);
                                    continue;
                                }
                                // #866: `coded`, not `word`: `/list` is an alias of `/agents`
                                // and must land in the Agents arm rather than the `_` (Hooks)
                                // fallback.
                                let kind = match coded {
                                    "agents" => crate::assets::Kind::Agents,
                                    "skills" => crate::assets::Kind::Skills,
                                    "commands" => crate::assets::Kind::Commands,
                                    _ => crate::assets::Kind::Hooks,
                                };
                                let rows =
                                    crate::assets::rows_for(kind, &config_home, &cwd, plugin_dirs);
                                // #796: a listing is a TABLE of one row per asset, so it is a
                                // block -- the one-row `Notice` reply welds every newline into a
                                // single wrapped paragraph and the columns are lost. Laid out to
                                // the pane, so a long description is cut rather than wrapped.
                                ui.emit(UiEvent::NoticeBlock {
                                    // `pane_width` is zero before the first frame; fall back to
                                    // the CLI width rather than laying out to nothing. The
                                    // renderer prefixes EVERY row with the notice mark
                                    // (`[note] `, or `-!- ` under the toxic theme), so that
                                    // prefix is taken off the budget as well — otherwise a row
                                    // fits `width` and then wraps once it is marked.
                                    message: crate::assets::render(
                                        kind,
                                        &rows,
                                        match ui.pane_width() as usize {
                                            0 => crate::assets::cli_width().saturating_sub(7),
                                            w => w.saturating_sub(7),
                                        },
                                    ),
                                })
                                .await;
                                continue;
                            }
                            "takeover" => {
                                let rest = cmd.trim_start();
                                let args = rest[word.len()..].trim();
                                // #757 item 1: the help is a TABLE, so it renders as a block --
                                // one row per verb, columns intact. It used to be a `Notice`,
                                // whose one-row contract welds every newline into a space.
                                if args.eq_ignore_ascii_case("help") {
                                    ui.emit(UiEvent::NoticeBlock {
                                        message: crate::slash::TAKEOVER_HELP.to_string(),
                                    })
                                    .await;
                                    continue;
                                }
                                // #757 item 2: a bare `/takeover` OPENS THE PICKER, which is what
                                // the operator expected of it. #736 had it print the short help
                                // instead, to stop the least-informed keystroke from costing a
                                // whole-install listing; the picker solves that better -- it is
                                // scoped to THIS project, newest first, with `--all-projects`
                                // still one word away. The help is `/takeover help`.
                                if args.is_empty() {
                                    match crate::takeover::picker_rows(None, false, Some(&cwd)) {
                                        Ok(rows) if rows.is_empty() => {
                                            // An empty project is a FINDING, and it is not a
                                            // cancellation: name the project, the root, and the
                                            // way out (#757 item 3).
                                            let message = crate::takeover::picker_empty_message(
                                                None,
                                                false,
                                                Some(&cwd),
                                            );
                                            ui.reply(message);
                                        }
                                        Ok(rows) => {
                                            session_open = Some(PickerSurface::Takeover);
                                            ui.render_session(rows);
                                        }
                                        Err(message) => {
                                            ui.emit(UiEvent::Error { message }).await;
                                        }
                                    }
                                    continue;
                                }
                                match crate::slash::parse_takeover(args) {
                                    Ok(parsed) => {
                                        // #589: a bare `session` raises the picker OVERLAY. It must
                                        // not fall through to `capture`: that path would run
                                        // `session_pick`, which takes the terminal — a second
                                        // alternate screen inside the one already on display.
                                        let bare_session = matches!(&parsed.command,
                                                crate::takeover::TakeoverCommand::Session(s)
                                                    if s.verb.is_none() && s.uuid.is_none());
                                        if bare_session {
                                            let root = match &parsed.command {
                                                crate::takeover::TakeoverCommand::Session(s) => {
                                                    s.root.clone()
                                                }
                                                _ => None,
                                            };
                                            let all = match &parsed.command {
                                                crate::takeover::TakeoverCommand::Session(s) => {
                                                    s.all_projects
                                                }
                                                _ => false,
                                            };
                                            match crate::takeover::picker_rows(
                                                root.as_deref(),
                                                all,
                                                Some(&cwd),
                                            ) {
                                                Ok(rows) if rows.is_empty() => {
                                                    // An empty source is a finding, not a failure --
                                                    // and it is NOT a cancellation, which is what
                                                    // the old label claimed (#757 item 3).
                                                    let message =
                                                        crate::takeover::picker_empty_message(
                                                            root.as_deref(),
                                                            all,
                                                            Some(&cwd),
                                                        );
                                                    ui.reply(message);
                                                }
                                                Ok(rows) => {
                                                    session_open = Some(PickerSurface::Takeover);
                                                    ui.render_session(rows);
                                                }
                                                Err(message) => {
                                                    ui.emit(UiEvent::Error { message }).await;
                                                }
                                            }
                                        } else {
                                            let captured = crate::takeover::capture(&parsed);
                                            let text = captured.transcript();
                                            if captured.failed {
                                                ui.emit(UiEvent::Error {
                                                    message: if text.is_empty() {
                                                        "/takeover failed".to_string()
                                                    } else {
                                                        text
                                                    },
                                                })
                                                .await;
                                            } else if !text.is_empty() {
                                                // #736: a REPORT, not a notice. A notice is one
                                                // row and its text goes through
                                                // `notice::shorten`, which turns every uuid into
                                                // `<id>` and welds newlines into spaces — which is
                                                // exactly what made the listing unusable and the
                                                // resume line un-copyable.
                                                ui.emit(UiEvent::Report { text }).await;
                                            }
                                        }
                                    }
                                    // A usage error is the operator's to fix, so it is shown
                                    // verbatim — the clap rendering names the offending word.
                                    Err(rendered) => {
                                        ui.emit(UiEvent::Error { message: rendered }).await;
                                    }
                                }
                                None
                            }
                            // #693 §6.2: `/resume` — the sessions of THIS folder, or one of
                            // them by id or name. The picker is the same overlay `/takeover
                            // session` raises; only the grammar and what a row resolves to
                            // differ, so a single component serves both (see `session_picker`).
                            "resume" => {
                                let arg = slash_arg(&cmd, word);
                                if arg.is_empty() {
                                    match crate::takeover::resume_rows(&store, Some(&plan.id)) {
                                        Ok(rows) if rows.is_empty() => {
                                            // A finding, not a failure (§6.2): an empty folder must
                                            // say so rather than show an empty box.
                                            ui.reply("no past sessions here".into());
                                        }
                                        Ok(rows) => {
                                            session_open = Some(PickerSurface::Resume);
                                            ui.render_resume_session(rows);
                                        }
                                        Err(message) => {
                                            ui.emit(UiEvent::Error { message }).await;
                                        }
                                    }
                                } else {
                                    match crate::takeover::resume_target(&store, arg) {
                                        // Already here: a no-op rather than a re-open, because
                                        // re-reading the file it is writing would drop this
                                        // terminal's unsaved handle onto its own transcript.
                                        Some(id) if id == plan.id => {
                                            ui.reply(format!("already in session {id}"));
                                        }
                                        Some(id) => {
                                            let left =
                                                current_session_label(session.as_ref(), &plan.id);
                                            // #763: bound to a local so the borrow of `session`
                                            // ends before the switch rebinds it.
                                            //
                                            // #298: the two seams the restore re-arms through —
                                            // this loop's own sink (so a re-armed monitor reports
                                            // into the pane it was resumed into) and a shell seam
                                            // over the same registry and inbox.
                                            let restore_jobs: Arc<
                                                dyn jack_tools::BackgroundShells,
                                            > = Arc::new(crate::shell_jobs::ShellJobs::new(
                                                tasks.clone(),
                                                reports_inbox.clone(),
                                                config_home.join("jobs").join(&id),
                                            ));
                                            let switched = resume_into(
                                                &*ui,
                                                &store,
                                                &id,
                                                &left,
                                                session.as_ref(),
                                                &peer_journal,
                                                Some(&monitor_sink),
                                                Some(&restore_jobs),
                                            )
                                            .await;
                                            if let Some((new_session, new_history)) = switched {
                                                // #876 H2: a `/resume` ENTERS another session, so it
                                                // is a session start and takes the same reset `main`
                                                // does. The ledgers are process-wide, so without
                                                // this the left session's scratch files and its
                                                // human approvals would follow the operator into the
                                                // new one — an exemption and a signature nobody gave
                                                // there. After the switch, so a failed `switched` has
                                                // not already emptied them.
                                                crate::begin_session();
                                                session = Some(new_session);
                                                history = new_history;
                                                // #409: a switch rebinds `history`, so re-anchor the
                                                // paging cursor on the NEW session's tail — a later
                                                // PgUp would otherwise page the old session's messages
                                                // into the pane.
                                                paged_from = resume_tail_start(
                                                    &history,
                                                    history
                                                        .len()
                                                        .saturating_sub(RESUME_TAIL_MESSAGES),
                                                );
                                                ui.set_has_older(paged_from > 0);
                                                // #765: the exit hint must name the session this
                                                // window is in NOW. Left pointing at the launch
                                                // id, it would send the operator back to the
                                                // session they deliberately left (#763 is the
                                                // same switch seen from the lock side).
                                                if let Some(hint) = resume_hint.as_mut() {
                                                    hint.id.clone_from(&id);
                                                }
                                                // #737/#761: say which session this window is
                                                // typing into NOW, not the one it left. The
                                                // launch `--name` is deliberately NOT passed on:
                                                // it identifies the session this process
                                                // started in, so after a switch the surface must
                                                // read the NEW session's own recorded title.
                                                active_session_changed(
                                                    &*ui,
                                                    peer.as_ref(),
                                                    Some(&peer_identity),
                                                    None,
                                                    session.as_ref(),
                                                    &plan.id,
                                                    &history,
                                                );
                                            }
                                        }
                                        // Refused, never guessed: a name that matches nothing
                                        // must not resume whichever session was nearest.
                                        None => {
                                            ui.emit(UiEvent::Error {
                                                message: format!(
                                                    "no session here matches `{arg}` \
                                                     (try /resume for the list)"
                                                ),
                                            })
                                            .await;
                                        }
                                    }
                                }
                                None
                            }
                            // #819: `/schedules` is the operator's view of the timers this
                            // session armed — the footer cell says HOW MANY, this says WHICH. Bare,
                            // it lists; `cancel <id>` drops one and `cancel all` the lot.
                            //
                            // Only this session's rows are the live list (#820): another session's
                            // are shown under a held heading, with their owner, because a due row
                            // that belongs elsewhere will not fire here and looks broken otherwise.
                            "schedules" => {
                                let arg = slash_arg(&cmd, word);
                                let sid = session
                                    .as_ref()
                                    .map(|s| s.lock_ok().id().to_string())
                                    .unwrap_or_else(|| plan.id.clone());
                                let (verb, rest) = match arg.split_once(char::is_whitespace) {
                                    Some((verb, rest)) => (verb, rest.trim()),
                                    None => (arg, ""),
                                };
                                match schedule_store::load(&config_home) {
                                    Err(reason) => {
                                        ui.emit(UiEvent::Error { message: reason }).await;
                                    }
                                    Ok(store) => match (verb, rest) {
                                        ("", _) => {
                                            let listed = schedule_store::render_scoped(
                                                &store,
                                                schedule_store::now_ms(),
                                                Some(&sid),
                                            );
                                            ui.emit(UiEvent::Report { text: listed }).await;
                                        }
                                        ("cancel", "all") => {
                                            match schedule_store::remove_mine(&config_home, &sid) {
                                                Ok(0) => {
                                                    ui.reply(
                                                        "cancelled nothing — this session has no schedules"
                                                            .into(),
                                                    );
                                                }
                                                Ok(n) => {
                                                    ui.reply(format!(
                                                        "cancelled {n} schedule(s) of this session"
                                                    ));
                                                }
                                                Err(reason) => {
                                                    ui.emit(UiEvent::Error { message: reason })
                                                        .await;
                                                }
                                            }
                                            crate::notice_sink::emit("");
                                        }
                                        ("cancel", "") => {
                                            ui.emit(UiEvent::Error {
                                                message: "/schedules cancel needs an id or `all`"
                                                    .into(),
                                            })
                                            .await;
                                        }
                                        ("cancel", id) => {
                                            match schedule_store::remove(&config_home, id) {
                                                Ok(removed) => {
                                                    // #821 made an absent id a success too, so
                                                    // the notice says which of the two it was.
                                                    let said = match &removed.schedule {
                                                        Some(row) => format!(
                                                            "cancelled {} — was: {}",
                                                            removed.id,
                                                            row.prompt.trim()
                                                        ),
                                                        None => format!(
                                                            "{} was already gone",
                                                            removed.id
                                                        ),
                                                    };
                                                    ui.reply(said);
                                                }
                                                Err(reason) => {
                                                    ui.emit(UiEvent::Error { message: reason })
                                                        .await;
                                                }
                                            }
                                        }
                                        (other, _) => {
                                            ui.emit(UiEvent::Error {
                                                message: format!(
                                                    "/schedules {other} is not a subcommand — use \
                                                     `/schedules`, `/schedules cancel <id>`, or \
                                                     `/schedules cancel all`"
                                                ),
                                            })
                                            .await;
                                        }
                                    },
                                }
                                None
                            }
                            // #693 addition: `/rename <name>` names this session, and the name
                            // persists in the transcript so the `/resume` picker and
                            // `/resume <name>` address it after a restart. No argument REPORTS
                            // the current name — asking is not an error.
                            "rename" => {
                                let arg = slash_arg(&cmd, word);
                                match session.as_ref() {
                                    None => {
                                        // Nothing is written to disk, so there is nothing to name:
                                        // a title on an unpersisted session would vanish with it.
                                        ui.emit(UiEvent::Error {
                                            message: "/rename needs a persisted session; this one \
                                                      is running with session persistence off"
                                                .into(),
                                        })
                                        .await;
                                    }
                                    Some(session) => {
                                        if arg.is_empty() {
                                            let current = session.lock_ok().custom_title();
                                            let message = match current {
                                                Ok(Some(name)) => format!(
                                                    "this session is named \
                                                                           `{name}`"
                                                ),
                                                Ok(None) => "this session has no name yet \
                                                     (/rename <name> to give it one)"
                                                    .into(),
                                                Err(err) => {
                                                    format!("could not read the name: {err}")
                                                }
                                            };
                                            ui.reply(message);
                                        } else {
                                            // The guard `lock_ok()` returns is a TEMPORARY: in a
                                            // `match` scrutinee it lives until the whole match
                                            // ends, and this match spans the `await`s below — a
                                            // `MutexGuard` held across an await point
                                            // (clippy::await_holding_lock), which is also a real
                                            // deadlock hazard for anything else locking this
                                            // session. Binding the RESULT drops the guard here,
                                            // before the first await.
                                            let renamed =
                                                session.lock_ok().record_custom_title(arg);
                                            match renamed {
                                                Ok(()) => {
                                                    // #737/#761: the surfaces follow the new name
                                                    // at once -- seeing which session this is, is
                                                    // the whole point of the command. `arg` is
                                                    // passed as the preferred name because the
                                                    // rename is what is being COMMITTED here, so
                                                    // it must outrank the launch identity that
                                                    // `session_display_name` ranks first.
                                                    active_session_changed(
                                                        &*ui,
                                                        peer.as_ref(),
                                                        Some(&peer_identity),
                                                        Some(arg),
                                                        Some(session),
                                                        &plan.id,
                                                        &history,
                                                    );
                                                    ui.reply(format!(
                                                        "renamed this session to `{arg}`"
                                                    ));
                                                }
                                                Err(err) => {
                                                    ui.emit(UiEvent::Error {
                                                        message: format!(
                                                            "could not rename the session: {err}"
                                                        ),
                                                    })
                                                    .await;
                                                }
                                            }
                                        }
                                    }
                                }
                                None
                            }
                            // #860: `/add-dir <path>` and `/add-write-dir <path>` widen THIS live
                            // session without a relaunch, mirroring the two launch flags (read
                            // only, and the write grant — kept separate for the flags' reason).
                            //
                            // WHY THIS LOCATION IS THE SAFETY ARGUMENT: a built-in slash line is
                            // intercepted HERE, before a turn is built, and its text is never sent
                            // to the model. So the only principal that can reach `added` is the
                            // one typing at the prompt. The model can ask for a folder but cannot
                            // add one, a tool call cannot (there is no `AddDir` tool), and a peer
                            // message arrives as model-bound text, so it cannot either.
                            "add-dir" | "add-write-dir" => {
                                let grant = coded == "add-write-dir";
                                let usage = if grant {
                                    "/add-write-dir <path>"
                                } else {
                                    "/add-dir <path>"
                                };
                                let arg = slash_arg(&cmd, word);
                                if arg.is_empty() {
                                    ui.emit(UiEvent::Error {
                                        message: format!("{usage} — an existing directory"),
                                    })
                                    .await;
                                } else {
                                    // A relative path is taken from the session's cwd (the cell
                                    // `EnterWorktree` re-roots), so the line behaves like the
                                    // `cd`-relative path the operator is reading the tree with.
                                    let typed = std::path::Path::new(arg);
                                    let target = if typed.is_absolute() {
                                        typed.to_path_buf()
                                    } else {
                                        session_cwd.lock_ok().join(typed)
                                    };
                                    // MUTATING bytes happen only on the operator path above; the
                                    // store canonicalises and refuses a missing path by name.
                                    let outcome = if grant {
                                        added.add_write(&target)
                                    } else {
                                        added.add_read(&target)
                                    };
                                    match outcome {
                                        Ok(message) => {
                                            // #860 (4): the add is a fact about this session, so
                                            // it rides the transcript as its own record — the
                                            // same append-only route `/rename` takes — and a
                                            // `--continue`/resume replays it into the scope.
                                            if let Some(session) = session.as_ref() {
                                                let real = std::fs::canonicalize(&target)
                                                    .unwrap_or_else(|_| target.clone());
                                                // #895 L2: the record stores the path as TEXT, so a
                                                // non-UTF-8 name is written lossily, fails to
                                                // canonicalise on replay, and is dropped by the
                                                // replay's `let _` — the live session would keep the
                                                // root while the resumed one came back smaller, with
                                                // no notice either way. The add itself stands (the
                                                // live scope is fully usable), so this is an ERROR
                                                // that names the path and the rule, not a refusal.
                                                if real.to_str().is_none() {
                                                    ui.emit(UiEvent::Error {
                                                        message: format!(
                                                            "added `{}`, but the name is not UTF-8, \
                                                             so it cannot be recorded for a resume — \
                                                             `/add-dir` stores the path as text and \
                                                             `--continue` will not restore it.",
                                                            real.display()
                                                        ),
                                                    })
                                                    .await;
                                                } else {
                                                    // Bound before the `if let`, so the guard is
                                                    // dropped at the end of this statement rather
                                                    // than being held across the `emit().await` in
                                                    // the arm below.
                                                    let recorded = session
                                                        .lock_ok()
                                                        .record_added_dir(&real, grant);
                                                    if let Err(err) = recorded {
                                                        ui.emit(UiEvent::Error {
                                                            message: format!(
                                                                "added, but could not record it for \
                                                                 a resume: {err}"
                                                            ),
                                                        })
                                                        .await;
                                                    }
                                                }
                                            }
                                            ui.emit(UiEvent::Notice {
                                                level: jack_tui::NoticeLevel::Info,
                                                message,
                                            })
                                            .await;
                                        }
                                        // The refusal names the path AND the rule that refused it.
                                        Err(message) => {
                                            ui.emit(UiEvent::Error { message }).await;
                                        }
                                    }
                                }
                                None
                            }
                            // #737: `/status` answers "which session is this, exactly?" with the
                            // two facts the header cannot fit: the FULL id and the transcript
                            // path. A `Report`, not a `Notice`: `notice::shorten` rewrites a uuid
                            // token to `<id>`, which would defeat the whole point of asking.
                            // #546: and WHICH BUILD is running — the compile-time stamp.
                            "status" => {
                                let sid = session
                                    .as_ref()
                                    .map(|s| s.lock_ok().id().to_string())
                                    .unwrap_or_else(|| plan.id.clone());
                                let path = match session.as_ref() {
                                    Some(s) => s.lock_ok().path().display().to_string(),
                                    None => store.transcript_path(&plan.id).display().to_string(),
                                };
                                let shown = session_display_name(name, session.as_ref(), &history);
                                // #860: the roots this session added, one per row. Listed here
                                // rather than on the header because the header is one line and a
                                // session can add several.
                                ui.emit(UiEvent::Report {
                                    text: status_report(&shown, &sid, &path, &added.added()),
                                })
                                .await;
                                None
                            }
                            // #301: the door above already emitted the notice and rewrote the
                            // line, so this arm only has to answer with nothing and let the turn
                            // run. It exists so a skill of the same name cannot fall through to
                            // the "not implemented" error.
                            "plugin-builder" => None,
                            // #398: `/restart` is the operator's own door to the same restart
                            // confirmation `RequestRestart` asks for. It OPENS A MODAL, so it
                            // answers with no text reply (`None`): a modal must not emit a
                            // `Some(message)` notice. The dialog opens on `1. Not now`, its keys
                            // route back as `RestartResolved`, and only an approval re-execs.
                            "restart" => {
                                ui.render_restart();
                                None
                            }
                            _ => {
                                ui.emit(UiEvent::Error {
                                    message: format!(
                                        "/{word} is not implemented — press Ctrl-C to exit \
                                         (Ctrl-C also cancels a running turn)"
                                    ),
                                })
                                .await;
                                None
                            }
                        };
                        if let Some(message) = reply {
                            ui.reply(message);
                        }
                        // The turn is already answered for a DOOR command (it rewrote the text and
                        // wants the model to run it), so only a plain in-line command stops here.
                        if !handled_in_place {
                            continue;
                        }
                    }
                }
                turn += 1;
                // #932 security F1: an operator message typed while NO turn runs never touches the
                // queue. During a turn the `select!` enqueues it and the take above notes its seq;
                // while idle the fallback `rx.recv()` hands the Submit straight here, so without
                // this the most ordinary case of all — `ctrl+k` at a settled turn, then a new
                // request — mints no seq, notes nothing, and leaves the pool shut for the rest of
                // the session. That is the F1 hole: the stop outlived every message the operator
                // could type. Here the lead has the text in hand and is about to run it, which is
                // exactly what "the lead has read it" means.
                //
                // Minted rather than reused: `InputEvent::Submit` carries no seq. Only the
                // operator's OWN submit notes — an autonomous relay's input is a background report,
                // and a peer wake (`:5893`, rendered `<peer:name>`) is another session's words, so
                // neither may lift a stop the operator set. A queued take already noted its own
                // seqs above and is skipped by `promote_seqs` being non-empty, which also keeps F3
                // intact: a message typed BEFORE the key carries a lower seq and still cannot lift.
                if !autonomous && peer_woke.is_none() && promote_seqs.is_empty() {
                    queued_prompts.note_operator_turn_open(jack_core::next_queued_seq());
                }
                // #497: this submit opened a turn rather than being queued — the other half of
                // the input-path record. `chars=` is the size the model will receive (pastes
                // already expanded above), and the preview is screened and capped.
                jack_provider::debug::log(&input_submit_line("turn", turn, &text));
                // #232: open the file-edit turn before the tools run, so each Edit/Write snapshots
                // against it; it is closed (scanned for external changes) once the turn settles.
                if let Some(h) = file_history.as_ref() {
                    h.begin_turn();
                }
                ui.emit(UiEvent::TurnStarted { turn }).await;
                // Render the user's own turn before the reply (#145): without this the transcript
                // showed only the assistant's text, so the user's message was invisible and nothing
                // marked who was speaking. Emitted before `agent.run` so it precedes the reply.
                // #306 S1: an autonomous relay has no user turn to render or record — its input is
                // the folded report the agent injects at the top of the run.
                //
                // #534 / #464: fold any peer messages that arrived while the loop was idle into
                // THIS turn, ahead of the prompt. They were journaled when they arrived, and
                // `start` is taken after the fold, so the turn does not persist them a second time.
                //
                // #799: when a peer message is what OPENED this turn, the operator's `!!` shell and
                // slash intercepts below are skipped rather than run on text the peer did not
                // type, and the turn is rendered `<peer:name>` instead of as the operator's own.
                let peer_is_wake = peer_woke.is_some();
                // #507: a body drained into this turn is untrusted input for it, the same claim
                // `fold_peer_inbox` arms (`UntrustedPeer`). Carried here and latched on the agent
                // only at the point the turn is certain to run, so a skipped turn can never leave
                // the origin armed for the next operator turn.
                let drained = crate::peer_wake::drain(&peer_inbox, &peer_inbox_state);
                let peer_drain_untrusted = drained.untrusted.clone();
                // #803 M1: the drain no longer marks its items presented — that consumes the body
                // BEFORE any request carried it, and `mark_presented` is first-write-wins with no
                // reset path. Seed the ids instead: the fold skips them (no duplicate block for the
                // same words) and the run's own `commit_peer_presented` marks them once the request
                // carrying the body has ANSWERED. A turn that dies first — a cancel, a producer
                // error — leaves them unpresented AND out of the queue this drain took them from,
                // so the next drain re-serves them from the inbox state seam (`unpresented`),
                // which is the same fallback #803's race fix uses.
                agent.seed_peer_presented(&drained.ids);
                history.extend(drained.messages);
                let start = history.len();
                if let Some((from, body)) = &peer_woke {
                    ui.emit(UiEvent::PeerTurn {
                        turn,
                        from: from.clone(),
                        text: body.clone(),
                    })
                    .await;
                }
                // #891: these prompts were taken off the queue, so their pending rows are already
                // on the pane — from a submit the previous turn never got to peek. Turn them solid
                // now rather than letting the `UserTurn` below draw a second copy. A coalesced
                // burst keeps ONE solid row: the folded-away ones are marked `(merged)` because
                // they did reach the model, just not on a row of their own.
                let promoted = !promote_seqs.is_empty();
                if promoted {
                    // #497: the drain/promote is on the record, naming the turn that CARRIED the
                    // queued prompt(s) and the seqs it took — the pairing the queue push left.
                    jack_provider::debug::log(&input_drain_line(turn, &promote_seqs, &text));
                    let last = promote_seqs.pop();
                    for seq in promote_seqs.drain(..) {
                        ui.emit(UiEvent::QueuedDropped {
                            turn,
                            seq,
                            merged: true,
                        })
                        .await;
                    }
                    if let Some(seq) = last {
                        if promote_meta {
                            // #400: a team-inbox drain or a due schedule was queued by the tick,
                            // never typed into the composer, so no pending row exists for it —
                            // `QueuedDelivered` would fall through to `push_user_turn` and put
                            // the untrusted text under the operator's own attribution. Emit the
                            // meta row instead: the rendered `-!-` notice live, and `MetaTurn`
                            // on replay.
                            ui.emit(UiEvent::MetaTurn {
                                turn,
                                text: text.clone(),
                            })
                            .await;
                        } else {
                            ui.emit(UiEvent::QueuedDelivered {
                                turn,
                                seq,
                                text: text.clone(),
                            })
                            .await;
                        }
                    }
                }
                if !autonomous && !peer_is_wake {
                    // #718: show the operator what they SAW. A large paste was echoed to the
                    // transcript as its expanded blob (~100 wrapped rows for 8 kB), which scrolled
                    // the turn's own attribution row off the viewport; the compact placeholder is
                    // what belongs on screen. The history below keeps the full text.
                    //
                    // #891: a promoted turn already has its row (the pending one, now solid), so
                    // only the DRAW is skipped — the history push, the session record and the goal
                    // seed below must still run, exactly as they did for a queued turn before.
                    if !promoted {
                        let shown = if display.trim().is_empty() {
                            text.clone()
                        } else {
                            display.clone()
                        };
                        // #400: a team-inbox drain or a due schedule is NOT the operator speaking,
                        // so it is drawn as a meta row (the `-!-` notice live, `MetaTurn` on replay),
                        // never under the operator's attribution.
                        let event = if promote_meta {
                            UiEvent::MetaTurn { turn, text: shown }
                        } else {
                            UiEvent::UserTurn { turn, text: shown }
                        };
                        ui.emit(event).await;
                    }
                    // #740: the prompt's text first, then one real image block per attachment —
                    // the model must RECEIVE the picture, not a `[Image #N]` description of one.
                    // The label stays in the text so the operator's own turn reads as they wrote
                    // it, and each block carries only its payload and media type.
                    let mut content = vec![ContentBlock::Text { text: text.clone() }];
                    // The same blocks feed the session record below, which wants them in their
                    // wire form rather than as composer attachments.
                    let mut image_blocks: Vec<ContentBlock> = Vec::new();
                    for image in &images {
                        let block = ContentBlock::Image {
                            data: image.data.clone(),
                            media_type: image.media_type.clone(),
                        };
                        content.push(block.clone());
                        image_blocks.push(block);
                    }
                    // #332 phase 2: a prompt about Jack itself gets the matching self-map rows
                    // pushed ahead of it, so the answer is read off the artifact instead of
                    // recalled. Once per session, and BEFORE the ask so it can shape the reply.
                    if let Ok(map) = crate::self_map_tool::embedded_map() {
                        crate::self_knowledge::inject(&mut history, &text, map);
                    }
                    history.push(Message {
                        role: Role::User,
                        content,
                        // #400: a team-inbox drain or a due schedule is injected content, not the
                        // operator's ask. `is_meta: true` keeps `live_ask_index` resolving to the
                        // operator's own prompt, and replays the turn as a meta row, not as words
                        // the operator never typed.
                        is_meta: promote_meta,
                        // #962 H1: the row STATES its writer, taken from the queue's own class —
                        // an operator prompt seats as the ask, a drain or a due schedule does not.
                        origin: promote_origin,
                    });

                    // #737: the name may have just become resolvable. A fresh session has no
                    // title and no history at launch, so the header said `(unnamed)`; the FIRST
                    // ask is the third precedence rung, and this is the instant it exists. Re-run
                    // the same resolver and repaint -- it returns the explicit `--name` or the
                    // recorded title unchanged when either exists, so this can only ever fill a
                    // blank, never overwrite an operator's name.
                    //
                    // #761: the same helper every switch path uses, so this repaint cannot drift
                    // from theirs -- and #755's registry name follows the first ask too, which it
                    // did not while this block set the two on-screen surfaces by hand.
                    active_session_changed(
                        &*ui,
                        peer.as_ref(),
                        Some(&peer_identity),
                        name,
                        session.as_ref(),
                        &plan.id,
                        &history,
                    );
                    // #611 Stage 2: the root goal, seeded from the FIRST prompt this session was
                    // given — RFC #609 §2 makes the goal the task prompt, and on this path the
                    // operator is the one who supplies it, so this is the earliest instant one
                    // exists. Without it a frontier has no goals, `Frontier::of` reports an
                    // in-flight total of zero, and the branch trigger collapses forever.
                    //
                    // Idempotent (`Journal::seed_goal` replays before it appends), so a long
                    // session seeds once and later turns are no-ops. Gated on the graph pilot's one
                    // switch (`JACK_GRAPH`, ON by default since #609) so a launch that opted out
                    // writes nothing it did not write before, and best-effort
                    // because a turn must never fail over an optional inference.
                    if let (Some(journal), true) = (
                        graph_journal.as_ref(),
                        jack_core::planner::PlannerSettings::from_env().planner,
                    ) {
                        let _ = journal.seed_goal(&text, 0);
                    }
                    if let Some(session) = session.as_ref() {
                        // #846: the record must hold what the model was handed — the payload, not
                        // just the `[Image #N]` label — or a `--resume` replays prose to a model
                        // that can no longer see the picture.
                        // #850 (LOW 5): and it must keep the row's PROVENANCE. `promote_meta` is
                        // the same flag the in-memory message carries, so a team-inbox drain or a
                        // due schedule is not filed as the operator's own words.
                        if let Err(err) = session.lock_ok().record_prompt_with_images_origin(
                            &text,
                            &image_blocks,
                            promote_meta,
                            promote_origin,
                        ) {
                            // #746: this runs with the pane live, between the operator's prompt and
                            // the model call. stderr here lands in the composer row and stays.
                            crate::notice_sink::emit(&format!("error: session: {err}"));
                        }
                    }
                }

                // #885: the turn boundary is the ONE place a withheld memory tool may come back.
                // A launch whose node was not up yet withheld `sage_recall`/`sage_reflect`/
                // `sage_turn` (#680) and, before this, nothing ever lifted it — the tools stayed
                // gone for the whole session even after recall started working. Probe here, not
                // mid-turn, so the request that follows carries the tool instead of a capability
                // advertised after it was already sent.
                //
                // `promote_if_possible` backs off and re-applies the ownership test, so a lane with
                // no node pays one connect attempt every half minute, never one per turn, and a
                // foreign node answering on the port is still refused.
                if sage_surface.promote_if_possible() {
                    // Re-register first, then re-advertise from the SAME set the runtime
                    // dispatches: a name advertised but not dispatchable is the #680 defect in
                    // reverse, and `find_tools` loads from the rebuilt list.
                    let readmitted = if let Ok(mut guard) = shared_set.write() {
                        let readmitted = crate::surface::reoffer_node_backed_tools(
                            &mut guard,
                            &withheld_names,
                            true,
                            &sage_surface,
                        );
                        if !readmitted.is_empty() {
                            // #885: registering makes a name DISPATCHABLE; widening makes it
                            // VISIBLE. `agent.run` filters the advertised list by the selector's
                            // loaded set (`jack-core/src/agent.rs:5265`), and the selector was
                            // armed from a catalogue built AFTER the withhold, so `sage_*` is in
                            // neither its pool nor its loaded set — registered alone, the rebuilt
                            // list below would be filtered straight back out. `widen_with` goes
                            // through `add_pool`, and an eager-prefix name (`sage_`) is recorded
                            // as loaded rather than as a stub, so the tool reaches the request.
                            let defs: Vec<jack_provider::ToolDefinition> = readmitted
                                .iter()
                                .filter_map(|name| guard.get(name))
                                .map(|tool| jack_provider::ToolDefinition {
                                    name: tool.name().to_string(),
                                    description: tool.description().to_string(),
                                    input_schema: tool.schema(),
                                })
                                .collect();
                            selector.widen_with(&defs);
                            let mut rebuilt = crate::surface::advertised_tool_definitions(
                                &guard,
                                denied.removed(),
                            );
                            crate::surface::extend_absent(&mut rebuilt, mcp_defs.clone());
                            crate::surface::extend_absent(&mut rebuilt, builtin_defs.clone());
                            tools = rebuilt;
                        }
                        readmitted
                    } else {
                        Vec::new()
                    };
                    if !readmitted.is_empty() {
                        agent.set_tools(tools.clone());
                        for name in &readmitted {
                            withheld_names.remove(name);
                        }
                        crate::notice_sink::emit(&format!(
                            "memory node is up — re-offered: {}",
                            readmitted.join(", ")
                        ));
                    }
                }

                // #202 defect 2 / #212 T-08: run the model request as a BACKGROUND TASK so the loop
                // is never inside it. The live transport is SYNCHRONOUS — `Transport::send` blocks
                // on a std mpsc `recv` (`jack-provider/src/live.rs:262`) and the SSE reader blocks
                // the same way in `ChannelReader::fill_buf` (`:332`), reached from
                // `SseStream::poll_next` (`wire.rs:370`). Polling that future inside `tokio::select!`
                // wedges the executor thread IN A SINGLE POLL, so `rx.recv()` is never re-polled and
                // a Ctrl-C sent in raw mode is queued but never read — the operator's frozen session
                // (measured: "accepts input after the interrupt: NO — still wedged"). A dedicated OS
                // thread with its OWN current-thread runtime keeps `agent.run` — and its blocking
                // transport — entirely off the UI loop: the loop keeps reading keys while the request
                // is in flight, and the thread reports the finished turn over a channel.
                //
                // In raw mode the terminal generates no SIGINT (ISIG is off), so Ctrl-C/Esc arrive as
                // key events; the loop selects them against the turn's completion and CANCELS the
                // in-flight turn, returning to the composer without waiting for the request. The
                // abandoned thread is left to unwind (bounded by the #206 deadline). #290: completed
                // tool rounds are JOURNALED as they happen, so they are real work and stay on disk;
                // the cancellation marker is appended after them and the flag stops later rounds.
                let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<
                    Result<jack_core::RunResult, ProviderError>,
                >();
                // #435: one cancellation signal for this turn, shared by the driver and the turn
                // thread — the same `CancelToken` the children poll. Cancelling it stops the lead's
                // turn *inside* an in-flight model call, not only at the next loop boundary: the
                // turn future is raced below, so a turn cycling model and tool calls (the live
                // 12:07Z repro) ends promptly instead of being merely abandoned on screen.
                let turn_cancel = jack_core::CancelToken::new();
                let turn_cancel_thread = turn_cancel.clone();
                // #229: live output. A PER-TURN channel carries the streamed `UiEvent`s; the
                // observer the turn thread calls pushes onto it, and the loop drains it below so
                // the reply renders as it arrives instead of all at once at the turn's end. The
                // channel is per-turn by design: on a cancel the receiver is dropped with the turn,
                // so an abandoned turn's late deltas are discarded rather than leaking into the
                // next turn.
                let (ui_tx, mut ui_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
                // #782: the renderer's own pool-wait cell, shared with this turn's observer. The
                // arm/clear reaches the row through it because the pool blocks the turn thread for
                // the whole round and no event can be delivered until the wait is already over.
                let pool_wait = ui.pool_wait_handle();
                // #319: point the tool runner at THIS turn's channel; the sink it builds tags each
                // chunk with the call id, so a tool's output streams into its own live card.
                *live_output.lock_ok() = Some(ui_tx.clone());
                // #290: the durable-tool-round seam. `written` is the high-water mark of messages
                // this turn has committed (it starts at the post-prompt history length); the
                // observer advances it from the turn thread, and the driver resumes from it at the
                // turn's end. `abandoned` makes a cancel win the race against a late round.
                let written = Arc::new(AtomicUsize::new(history.len()));
                let abandoned = Arc::new(AtomicBool::new(false));
                // #398 HIGH-2: set by the observer (on the TURN thread) when a `RequestRestart`
                // call came back APPROVED by a human keypress. The driver reads it after the turn
                // has settled, so the approval reaches the wire before the process is replaced.
                let restart_approved = Arc::new(AtomicBool::new(false));
                let observer = LiveObserver {
                    turn,
                    pool_wait: std::sync::Arc::clone(&pool_wait),
                    tx: ui_tx.clone(),
                    // #398 HIGH-2: the turn thread records an approved restart here; this loop
                    // holds the other clone and reads it once the turn has settled.
                    restart_approved: Arc::clone(&restart_approved),
                    // #398 HIGH-3: the call ids the loop announced as `RequestRestart`, so the
                    // result gate accepts an approval from that tool only.
                    restart_calls: Mutex::new(HashSet::new()),
                    journal: session.as_ref().map(|session| {
                        // #520: start each turn with no model; the provider names this turn's.
                        let mut journaled = session.lock_ok();
                        journaled.set_effective_model(None);
                        // #722: likewise no stop word until this turn's own provider word arrives.
                        journaled.set_turn_stop_reason(None);
                        TurnJournal {
                            session: Arc::clone(session),
                            written: Arc::clone(&written),
                            abandoned: Arc::clone(&abandoned),
                        }
                    }),
                    // #388: the interactive lead fires and enforces the same `PreToolUse` /
                    // `PostToolUse` pair the `-p` driver arms. Before this, a plugin guard was
                    // consulted on no interactive turn at all.
                    // #74: the class a `SendMessage` target carries, so a project guard can refuse
                    // an `uncleared` peer here exactly as it does on `-p`.
                    hooks: jack_core::hooks::HookTurnObserver::new(
                        hook_seam.clone(),
                        hook_permission_mode.clone(),
                    )
                    .with_clearance(crate::peer_locations::clearance_resolver(
                        crate::peer_locations::peer_locations(),
                    )),
                };
                let turn_agent = Arc::clone(&agent);
                let mut turn_history = history.clone();
                // #878 review: this driver built a hook adapter but nothing ever drained its
                // `additionalContext`, so on the TUI path the text was queued and dropped.
                // `SessionStart`/`UserPromptSubmit` have already fired inside `begin_turn`, so the
                // opening context is waiting; drained here, before the model's first call and after
                // the operator's prompt. Meta, so hook context never reads as the operator's words.
                turn_history.extend(
                    observer
                        .take_hook_context()
                        .into_iter()
                        .map(|text| Message {
                            role: Role::User,
                            // #377: the model sees a visible provenance frame, not raw text.
                            content: vec![ContentBlock::Text {
                                text: jack_core::hooks::hook_context_frame(&text),
                            }],
                            is_meta: true,
                            origin: Origin::Harness,
                        }),
                );
                // #507: a drained peer body is untrusted input for this turn — the same
                // `UntrustedPeer` origin `fold_peer_inbox` arms. Latched here, with the turn about
                // to run: a skipped turn must not leave it armed for the next operator turn.
                //
                // #547: the `!` review is no longer a turn — it is a tool-free background request
                // — so this slot carries the peer claim alone now.
                if let Some(peer) = peer_drain_untrusted {
                    agent.latch_next_turn_untrusted(
                        jack_perm::peer_origin::TurnOrigin::UntrustedPeer,
                        peer,
                    );
                }
                std::thread::spawn(move || {
                    // #672 F1: this thread IS an ordinary operator turn. The origin is a
                    // thread-local, so a latch installed on the TUI thread would not have been
                    // visible here: without this, every in-turn evaluation on the spawned turn
                    // thread read `current_origin_opt() == None` and the egress gate failed closed
                    // to an ask on the operator's own tool calls. `Agent::
                    // enter_tool_origin_scope` still installs the turn's own origin per call, so an
                    // untrusted peer/recall turn replaces this latch inside its tool calls and an
                    // enclosing untrusted scope is never cleared (#469).
                    let _operator = crate::turn::operator_turn_scope();
                    let result = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        // #435: hand THIS turn's token to the loop, which checks it synchronously
                        // at the top of every round (and after each model call). A driver-side
                        // `select!` race is not enough: the live transport's send/read blocks the
                        // loop thread, so the select arm can be starved for the whole run — the
                        // measured shape was a turn that kept issuing requests after Esc.
                        Ok(rt) => rt.block_on(turn_agent.run_with_cancel(
                            turn_history,
                            Some(&observer),
                            Some(turn_cancel_thread),
                        )),
                        Err(err) => Err(ProviderError::Transport(format!("turn runtime: {err}"))),
                    };
                    // The receiver is dropped on cancel; a failed send is the expected, silent path.
                    let _ = done_tx.send(result);
                });

                // Whether this turn streamed anything live. If it did, the live path already
                // rendered its text, tool calls and results, so `emit_messages` must NOT replay
                // them (no double print). A turn that streamed nothing (the `NonStream` quirk)
                // renders whole below.
                let mut streamed_live = false;
                // #247: the reply channel for an in-flight permission ask, if the dialog is open.
                // Parked by the ask arm, answered by the `rx` arm when the user's keystroke resolves
                // the dialog.
                let mut pending_ask: Option<tokio::sync::oneshot::Sender<PermissionDecision>> =
                    None;
                // #431: the reply channel for an in-flight `AskUserQuestion`, parked by the question
                // arm and answered by the `rx` arm when a keystroke resolves the question dialog.
                // Separate from `pending_ask` so the two dialogs can never answer each other.
                let mut pending_question: Option<
                    tokio::sync::oneshot::Sender<jack_tui::QuestionOutcome>,
                > = None;
                // #551: when the open question dialog may be abandoned. Set only for an UNATTENDED
                // session — an attended one has no deadline, because timing out a human mid-thought
                // would be its own defect. With no asker installed this can never arm today; it is
                // the guard for the path this code does not yet know about.
                let mut question_deadline: Option<std::time::Instant> = None;
                // #531: the turn reports `working` now and `idle` when the guard drops at the end
                // of this arm — on every outcome, including a cancel or a provider failure.
                let _herdr_turn = herdr.map(|state| state.turn());
                turn_active.store(true, std::sync::atomic::Ordering::Relaxed);
                // #437: the in-turn clock. A foreground command emits NOTHING between
                // `ToolCallStarted` and `ToolCallFinished` — the renderer is event-driven and owns
                // no timer, so the live row's elapsed column froze (`Thinking… 50m36s` for six
                // minutes over a live child) and the verb described the idle model. This interval
                // is the one redraw the loop owes an otherwise-silent state. It is a fixed step
                // because the thing it must show is TIME, not an event.
                //
                // #766: the spinner's colour fades continuously between glyph steps, so the tick
                // runs at 60 fps (~16.7 ms) while the GLYPH step stays 120 ms. Both are read off
                // the turn's own clock rather than counted from frames, so backpressure can only
                // drop ease frames — a coalesced tick lands further along the fade, never behind a
                // glyph step it would have drawn. The row diffs, so only the changed cells repaint.
                let mut ticker = tokio::time::interval(LIVE_TICK);
                // The first tick of a fresh interval is immediate; consume it so the loop's first
                // pass does not paint an extra frame the turn's own `TurnStarted` already drew.
                ticker.tick().await;
                // #91: how many of `reports_inbox`'s oldest entries this turn has already
                // forwarded to the fold. The turn PEEKS rather than drains, because two other
                // readers own what the queue itself decides: the idle relay branch keys its
                // whole `is_empty` test on it (#306's one relay turn), and `newest_headline`
                // paints the live row from its tail (#835's notice). Draining here emptied it
                // under both — the relay turn vanished and the notice blanked.
                let outcome = loop {
                    tokio::select! {
                        finished = done_rx.recv() => break finished,
                        // #437: repaint the live row from its own clock. The renderer draws a
                        // byte-identical frame when nothing moved, so this is a diff, not a flood.
                        // #783: the loop is only ever in this arm while the turn is live, so it
                        // ticks UNCONDITIONALLY. Gating on `tool_in_flight` covered a foreground
                        // command but not the other silent state: waiting on the model. No tool is
                        // in flight and no delta is pending while the first token is slow, while
                        // reasoning does not stream, or during a long budget-think, so the elapsed
                        // clock and spinner froze for the operator until some input forced a frame.
                        // An idle tick is only a diff, so the widened gate costs no painting.
                        // #478: it is ALSO the flush for a frame the renderer's delta budget held
                        // back. A held delta still owes the terminal a frame, and the next delta
                        // may be a second away; the tick is that ceiling, so the streamed text can
                        // never lag its own arrival by more than one step.
                        _ = ticker.tick() => {
                            // #772 §2: an open background tail owes a repaint too — its file is
                            // written by another process, so nothing in this loop announces it,
                            // and #783's unconditional tick already covers it.
                            // #782: as does a pool wait, which is silent by nature — the pool runs
                            // on its own threads and emits nothing — so #783's unconditional tick
                            // carries the clock and the tool count through it as well.
                            //
                            // #835: the same tick drives the footer marquee, so an over-long notice
                            // scrolls instead of being cut at the edge with no way to read the rest.
                            // Stepped BEFORE the paint and only while `marquee_scrolls` says so, so
                            // a fitting notice, a half-typed composer, an open panel or reduced
                            // motion leaves the frame byte-identical and costs no motion — the
                            // ticker itself is the turn's, so nothing needs its own timer.
                            //
                            // #555: the ticker is NOW the 30 fps the marquee's hold and pace are
                            // calibrated in (`MARQUEE_HOLD_FRAMES`, `MARQUEE_FRAMES_PER_COLUMN`), so
                            // it advances on every pass; the old every-OTHER divider existed only to
                            // undo the 60 Hz ticker and would now halve the scroll to ~4.5 cols/s.
                            if ui.marquee_scrolls() {
                                ui.marquee_advance();
                            }
                            ui.tick();
                            // #685: a report that lands while this turn is still running is
                            // shown NOW, on the live row, instead of only after the turn ends.
                            ui.set_live_notice(reports_inbox.newest_headline().as_deref());
                            // #91 (row 1, the same defect class as #685): the ROW was only half
                            // of it. The idle path is the one and only drain and a turn never
                            // runs it, so a terminal report deposited mid-turn sat in
                            // `reports_inbox` for the rest of the turn — the lead was never TOLD,
                            // and answered by re-polling the same pipeline with `Bash` until the
                            // stop gate ended it. Live proof: a monitor deposited
                            // `terminal=true` at 07:45:33.560 into a turn that then ran 2m44s of
                            // polling, and the report only surfaced at 07:48:19.089, after the
                            // turn had ended.
                            //
                            // So a queued report is drained HERE and pushed onto the channel the
                            // agent folds at its next round boundary (`relay_reports`, wired by
                            // `with_background_reports`), which is what puts the failure in the
                            // lead's own context while its turn is still live. The user-facing
                            // rows belong to the RELAY turn, though, not to this one: the notice
                            // is queued where the relay turn collects it, so a result never
                            // renders at this turn's end while the count says no relay ran.
                            // Draining — rather
                            // than the non-destructive read above — is also what stops the idle
                            // path relaying the same report a second time once the turn ends: an
                            // emptied inbox takes no relay branch and fires no relay turn.
                            //
                            // The drain is a no-op on the overwhelming majority of ticks (a
                            // mutex read of an empty queue), so it costs nothing when no report
                            // is in flight.
                            //
                            // PEEK, not drain: the queue stays for the two consumers above.
                            //
                            // #942 point 5: a report whose run the operator's ctrl+k ENDED must NOT
                            // be forwarded here. This forward delivers to whichever turn is running
                            // — and the report arrives while the KEYED turn is still live, so it was
                            // folded into that turn and the operator's next message carried nothing.
                            // The rule is that a stopped run's report rides the NEXT turn; the idle
                            // branch below carries it there (all-held → deferred), so leaving
                            // `relayed_upto` on it is what hands it to that branch. Stopping at the
                            // first held report rather than skipping past it keeps the cursor a plain
                            // position: forwarding a later report while an earlier one is still
                            // unforwarded would advance past it and lose it.
                            for report in reports_inbox.pending_from(relayed_upto) {
                                if report.stopped_by_key {
                                    break;
                                }
                                relayed_upto += 1;
                                relay_reports.notify(report);
                            }
                            // #551: release an unanswered question from an unattended session
                            // into the plain-text path instead of waiting forever. The deadline is
                            // armed when the dialog opens, so an attended session — which never
                            // arms it — is untouched.
                            if question_deadline
                                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                            {
                                question_deadline = None;
                                if let Some(reply) = pending_question.take() {
                                    ui.clear_question();
                                    let _ = reply.send(jack_tui::QuestionOutcome::Declined);
                                    // #531: the abandoned dialog is gone; the dot clears.
                                    if let Some(state) = herdr {
                                        state.waiting_cleared();
                                    }
                                }
                            }
                        }
                        ev = ui_rx.recv() => {
                            if let Some(event) = ev {
                                // T-19: batch the burst. Drain everything already queued and merge
                                // each run of consecutive text deltas, so a fast stream costs ONE
                                // state update per burst instead of one per delta. Order is preserved
                                // and nothing is dropped; a slow stream (one delta at a time) has
                                // nothing queued behind it, so it still updates per delta.
                                let mut batch = vec![event];
                                while let Ok(queued) = ui_rx.try_recv() {
                                    batch.push(queued);
                                }
                                for event in jack_tui::coalesce_stream_events(batch) {
                                    ui.emit(event).await;
                                }
                                streamed_live = true;
                            }
                        }
                        // #371: a sub-agent lifecycle event — its own start, a tool it runs, or
                        // its join — reaches the tree even when the child outlives this turn.
                        Some(tree_event) = tree_rx.recv() => {
                            ui.emit(tree_event).await;
                        }
                        // #247: the policy asked. Render the dialog now the terminal is ours and
                        // PARK the reply on `pending_ask`; the key reader (which the modal now owns)
                        // resolves it, and the `rx` arm below answers. Only ONE branch borrows `rx`,
                        // so the reply rides the existing input channel rather than a second read.
                        // The refutable pattern keeps a closed ask channel from spinning the loop.
                        Some(ask) = ask_rx.recv(), if pending_ask.is_none() => {
                            ui.render_permission(&ask.request);
                            // #531: the red dot fires when the dialog appears, naming the tool.
                            if let Some(state) = herdr {
                                state.waiting(format!(
                                    "permission requested: {}",
                                    ask.request.tool
                                ));
                            }
                            pending_ask = Some(ask.reply);
                        }
                        // #431: the model asked the human a question. Same park-and-answer shape
                        // as the permission ask, on its own slot and its own channel.
                        Some(question) = question_rx.recv(), if pending_question.is_none() => {
                            let dialogs: Vec<jack_tui::DialogQuestion> = question
                                .questions
                                .iter()
                                .map(|q| jack_tui::DialogQuestion {
                                    question: q.question.clone(),
                                    header: q.header.clone(),
                                    options: q
                                        .options
                                        .iter()
                                        .map(|o| jack_tui::DialogChoice {
                                            label: o.label.clone(),
                                            description: o.description.clone(),
                                            preview: o.preview.clone(),
                                        })
                                        .collect(),
                                    multi_select: q.multi_select,
                                })
                                .collect();
                            ui.render_question(dialogs);
                            // #531: `blocked` names the pending question, not just "waiting".
                            if let Some(state) = herdr {
                                let message = question.questions.first().map_or_else(
                                    || "question pending".to_string(),
                                    |q| format!("question: {}", q.question),
                                );
                                state.waiting(message);
                            }
                            pending_question = Some(question.reply);
                            // #551: arm the escape hatch. With no asker installed an unattended
                            // session should never reach this arm at all — the sender is dropped,
                            // so `question_rx` yields nothing and the branch stays disabled. This
                            // is the guard for a path not yet covered: if a question ever is
                            // parked here while unattended, the tick arm above resolves it as
                            // declined rather than leaving the turn blocked indefinitely. An
                            // attended session arms nothing, so a human is never timed out.
                            if unattended {
                                let now = std::time::Instant::now();
                                question_deadline = Some(now + UNATTENDED_ASK_TIMEOUT);
                            }
                        }
                        ev = rx.recv() => match ev {
                            Some(InputEvent::Interrupt) | Some(InputEvent::Quit) | None => {
                                // #893: `None` is the input channel CLOSING — the reader ended and
                                // dropped its sender — not a keystroke. Folding the two together is
                                // how a pane nobody was touching committed CANCELLED_TURN. The turn
                                // is aborted either way, but a dead reader is a FAILURE, so it is
                                // named here, reported, and the process exits after this turn.
                                if ev.is_none() {
                                    failed = Some(INPUT_LOOP_DEAD.to_string());
                                }
                                // #77: `Quit` is the human, not a dead reader — mark it so the
                                // idle pass back above does not mistake the now-closed channel
                                // (the reader breaks right after sending `Quit`, dropping its
                                // sender) for an input failure and turn a clean ending into 1.
                                if matches!(&ev, Some(InputEvent::Quit)) {
                                    quitting = true;
                                }
                                // #435: stop the lead's OWN turn on an interrupt. This is the
                                // signal the turn thread is raced against, so a model call already
                                // in flight is dropped now rather than running to completion in an
                                // orphaned thread (which is what kept the 12:07Z turn cycling after
                                // Esc). The children's tokens are cancelled below, through the same
                                // registry primitive.
                                //
                                // Interrupt only: this arm also serves `Quit`/end-of-input, and on
                                // those the EXIT PATH kills the live shell groups and counts them
                                // (#396) — dropping the turn future first could retire a child the
                                // exit path still has to find.
                                // #893: THE LATE CANCEL. A finished turn has already pushed its
                                // result onto `done_rx`; when the keystroke and that result are both
                                // ready, `select!` may pick this arm, and cancelling then throws away
                                // a real answer and commits `[turn cancelled by the user]` into a
                                // pane nobody touched — the reported line, ~30 s after the final
                                // report. Ask the channel first: a result sitting there means the
                                // turn is ALREADY over, so this arm is a no-op and the turn takes its
                                // normal, completed path (children included — a finished turn's
                                // foreground work is done, so there is nothing to stop).
                                if matches!(&ev, Some(InputEvent::Interrupt)) {
                                    match done_rx.try_recv() {
                                        Ok(finished) => break Some(finished),
                                        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
                                        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {}
                                    }
                                    turn_cancel.cancel();
                                }
                                // Fail CLOSED if the session ends with a prompt unanswered, so the
                                // blocked turn thread is released instead of leaked.
                                let mut dialog_cleared = false;
                                if let Some(reply) = pending_ask.take() {
                                    ui.clear_dialog();
                                    let _ = reply.send(PermissionDecision::Deny { feedback: None });
                                    dialog_cleared = true;
                                }
                                if let Some(reply) = pending_question.take() {
                                    ui.clear_question();
                                    let _ = reply.send(jack_tui::QuestionOutcome::Declined);
                                    dialog_cleared = true;
                                }
                                // #531: the unanswered dialog is gone; the guard reports idle at
                                // the end of this turn.
                                if let Some(state) = herdr.filter(|_| dialog_cleared) {
                                    state.waiting_cleared();
                                }
                                // #371: Esc/Ctrl-C ends the lead's turn AND reaches every
                                // foreground child it started and every tool call those children
                                // have in flight. This is the ACK point: once the loop breaks, the
                                // turn is abandoned — a late tool round is dropped by `abandoned`
                                // below, a cancelled child's run ends `Aborted` (so §13 memory
                                // capture records nothing), the registry may only settle the entry
                                // as `Cancelled`, never `Completed`, and the child's report prose
                                // says `cancelled`.
                                cancel_foreground_tasks(&tasks);
                                // #435: the lead's OWN foreground command is not a registry entry,
                                // so `cancel_foreground_tasks` above cannot reach it — and
                                // `bash::run` blocks its thread in a `try_wait` poll, so dropping
                                // the tool future cannot reach it either. Until this, a plain
                                // turn's long command kept running and the turn could only be
                                // stopped with SIGTERM. Signal only FOREGROUND groups: a
                                // `run_in_background` job (#371) and a `Monitor` script (#431)
                                // are detached deliberately and must survive the keystroke.
                                //
                                // Only on `Interrupt`. This arm also serves `Quit` (^D/Ctrl-C
                                // twice) and end-of-input, and on those the EXIT PATH in `main`
                                // is what takes the shell groups down via `kill_live_children` —
                                // it needs to find them still alive to count them and print
                                // "stopped N background shell process group(s) on exit" (#396).
                                // Killing here first left that count at zero, so the line was
                                // silently skipped and #396's acceptance gate went red.
                                // (nothing is reported from this Esc: the turn's own result carries
                                // its STILL RUNNING clause, #1064.)
                                if matches!(&ev, Some(InputEvent::Interrupt)) {
                                    #[cfg(unix)]
                                    jack_tools::kill_foreground_children();
                                }
                                break None
                            }
                            // #371: Ctrl-K stops every live child of this session — foreground
                            // ones too, because that is what a user pressing it mid-turn means.
                            // The turn itself keeps running.
                            Some(InputEvent::StopAgents) => {
                                stop_running_agents(&*ui, &tasks, &monitor_relay, graph_journal.as_ref()).await;
                            }
                            // #617: the background panel's stop key, pressed while a turn runs. The
                            // panel is reachable mid-turn, so the request has to be honoured here
                            // too — a key that only worked at the idle composer would be a key the
                            // operator cannot rely on.
                            Some(InputEvent::StopBackgroundRow { id, kind }) => {
                                stop_background_row(
                                    &*ui,
                                    &tasks,
                                    &monitor_relay,
                                    &watch_stop_registry,
                                    &id,
                                    &kind,
                                )
                                .await;
                            }
                            // #247: the permission dialog was answered — release the asking turn.
                            Some(InputEvent::PermissionResolved { decision }) => {
                                if let Some(reply) = pending_ask.take() {
                                    ui.clear_dialog();
                                    let _ = reply.send(decision);
                                    // #531: the answer clears the red dot; the turn continues.
                                    if let Some(state) = herdr {
                                        state.waiting_cleared();
                                    }
                                }
                            }
                            // #431: the question dialog was answered — release the asking tool.
                            Some(InputEvent::QuestionResolved { outcome }) => {
                                // #899: `Chat about this` ends the turn. The reply is sent FIRST, so
                                // the tool returns and completes its round; the cancel below is then
                                // seen at the next round boundary and stops the model's next request
                                // instead of racing the tool. That is deliberate — the human asked to
                                // talk, so the composer (not another model reply) is what they want
                                // back. The completed round is journaled like any other, so the next
                                // turn still knows the question was discussed.
                                let discuss = matches!(outcome, jack_tui::QuestionOutcome::Discuss);
                                if let Some(reply) = pending_question.take() {
                                    ui.clear_question();
                                    let _ = reply.send(outcome);
                                    // #531: the answer clears the red dot; the turn continues.
                                    if let Some(state) = herdr {
                                        state.waiting_cleared();
                                    }
                                    if discuss {
                                        // The human wants the keyboard back in the composer: drop
                                        // any block-focus marker that would keep stealing keys, so
                                        // what they type is their reply and not a block toggle.
                                        ui.block_key(jack_tui::BlockKey::Clear);
                                        turn_cancel.cancel();
                                    }
                                }
                            }
                            // #252: a prompt submitted while the turn runs is QUEUED, not ignored.
                            // The running turn peeks it at its next tool round (so it reaches the
                            // model mid-turn); a prompt it did NOT get to peek stays queued and
                            // becomes its own turn once this one settles (the outer loop's
                            // `take_one` — the settle arms `discard_delivered` the ones that did).
                            //
                            // #379: say so ON THE PANE at the instant of submit. Before this the
                            // composer cleared and nothing else happened until the next tool round,
                            // so a mid-turn submit looked exactly like a lost message (dogfood:
                            // #379 saw no queued indicator and the text never reached the model).
                            //
                            // #891: the note stays, but it is no longer the only evidence — the
                            // prompt itself is drawn at once as a dimmed pending row and turned
                            // solid IN PLACE when the model receives it, so the text bounces once
                            // on the grid (#332) and never twice. That in-place rewrite is why the
                            // note itself still does not echo the prompt: a second copy would be a
                            // row to keep in step with the first.
                            Some(InputEvent::Submit { text, images, .. }) => {
                                let mut text = text;
                                if !text.trim().is_empty() {
                                    // #497: the submit arrived mid-turn, so it took the QUEUED
                                    // path rather than opening a turn — the first question a
                                    // "lost brief" report asks.
                                    jack_provider::debug::log(&input_submit_line(
                                        "queued", turn, &text,
                                    ));
                                    // #809: a line naming a KNOWN slash command is CODE, not prose.
                                    // Queued plainly it would be folded into the running turn as a
                                    // user message and the model would role-play it (`/model` sent
                                    // it hunting config files); the intercept that RUNS a command is
                                    // at the submit site, which only its own turn reaches. Marked,
                                    // the fold leaves it alone, it survives the settle, and the
                                    // outer loop's `take_queued_turn` gives it that turn.
                                    // #846: the images RIDE THE PROMPT. The submit arm used to
                                    // discard them with `..`, so a paste made while the turn was
                                    // busy reached the model as a bare `[Image #1]`.
                                    // #850 (LOW 2): the queue is the SECOND in-memory copy of the
                                    // payload — the composer's is cleared at submit, but a queued
                                    // prompt lives until the running turn ends, so a burst of
                                    // pastes is held twice. Bound it: past the count or the byte
                                    // total the image stays on the composer's own turn-taking path
                                    // carrying only its label, and the notice says so at once
                                    // rather than the model silently answering "I can't read it".
                                    let (queued_images, refused) = bound_queued_images(&images);
                                    if !refused.is_empty() {
                                        // #850 (854.md F2): say it in the TEXT. The notice is
                                        // transient and the composer copy is already cleared, so
                                        // the model used to be handed a bare label for a picture
                                        // it never received.
                                        for label in &refused {
                                            text.push('\n');
                                            text.push_str(&format!(
                                                "[{label} omitted from the queued prompt (over \
                                                 {QUEUED_IMAGE_MAX_COUNT} queued or {} KiB \
                                                 total): NOT sent to the model]",
                                                QUEUED_IMAGE_MAX_BYTES / 1024,
                                            ));
                                        }
                                        ui.emit(jack_tui::UiEvent::Notice {
                                            level: jack_tui::NoticeLevel::Warn,
                                            message: format!(
                                                "{} queued image(s) NOT sent: the queue holds \
                                                 {QUEUED_IMAGE_MAX_COUNT} at most",
                                                refused.len()
                                            ),
                                        })
                                        .await;
                                    }
                                    let prompt = if names_known_command(&text, &plugin_commands) {
                                        jack_core::QueuedPrompt::command(text.clone())
                                    } else {
                                        jack_core::QueuedPrompt::new(text.clone())
                                    }
                                    .with_images(queued_images);
                                    let seq = prompt.seq();
                                    queued_prompts.enqueue(prompt);
                                    // #497: the mid-turn push is on the record, with the same
                                    // `seq` the drain line will name, so a queued prompt that
                                    // never reached a turn can be told from one never queued.
                                    jack_provider::debug::log(&input_queue_push_line(
                                        seq,
                                        turn,
                                        text.chars().count(),
                                        queued_prompts.len(),
                                    ));
                                    ui.emit(jack_tui::UiEvent::QueuedPending {
                                        turn,
                                        seq,
                                        text,
                                    })
                                    .await;
                                    ui.emit(jack_tui::UiEvent::QueuedNotice {
                                        turn,
                                        seq,
                                        message: "queued — the model sees it at the next tool \
                                                  call"
                                            .to_string(),
                                    })
                                    .await;
                                }
                            }
                            Some(_) => {}
                        },
                    }
                };
                turn_active.store(false, std::sync::atomic::Ordering::Relaxed);
                // #473: a --debug sink that has stopped writing is said ONCE, here at the turn
                // boundary. The sink swallows its own I/O error (a diagnostic must never fail a
                // turn), so without this the log simply went silent mid-session — the 2026-11-04
                // dogfood silence was indistinguishable from a hung turn. The latch is taken so
                // the rest of the session stays quiet.
                if let Some(notice) = crate::debug::write_failure_notice() {
                    ui.emit(UiEvent::Notice {
                        level: jack_tui::NoticeLevel::Warn,
                        message: notice,
                    })
                    .await;
                }
                // #232: close the file-edit turn — scan the tracked files for changes the edit
                // tools did not make (a shell `sed`, `git checkout`) and flag them untracked. The
                // external working-tree scan is DEFERRED to after the session write (below): it
                // runs a synchronous `git` subprocess, and keeping it off the session-write path
                // means a slow or stalled scan can never prevent the reply from being recorded.
                let mut scan_turn: Option<u64> = None;
                if let Some(h) = file_history.as_ref() {
                    let turn = h.current_turn();
                    if let Err(err) = h.end_turn(turn) {
                        // #746: turn boundary, pane still live.
                        crate::notice_sink::emit(&format!("error: file-history: {err}"));
                    }
                    scan_turn = Some(turn);
                }
                // Forward anything the turn streamed just before it finished: `done_rx` can win the
                // select race against the last deltas, which are still queued on the channel. We
                // hold the only remaining sender, so `recv` cannot spuriously close here.
                // Drain the tail through the same coalescer (T-19), so the last burst is one update.
                let mut tail = Vec::new();
                while let Ok(event) = ui_rx.try_recv() {
                    tail.push(event);
                }
                if !tail.is_empty() {
                    for event in jack_tui::coalesce_stream_events(tail) {
                        ui.emit(event).await;
                    }
                    streamed_live = true;
                }
                // #319: the turn is over; a late chunk must not hold the channel open or leak
                // into the next turn's card.
                *live_output.lock_ok() = None;
                drop(ui_tx);
                // #331: the relay turn has now asked the lead. Show the user the same folded
                // reports it was given — the surface half of "a child's report reaches the user
                // without a prompt". Emitted here (not at drain time) so a report never appears
                // before the turn that carries it has actually made its request.
                //
                // #841: each entry is a WHOLE report here, and the renderer folds it to one
                // summary row; its bytes stay in the job log the row names.
                for report in pending_child_notices.drain(..) {
                    ui.emit(UiEvent::Notice {
                        level: jack_tui::NoticeLevel::Info,
                        message: report,
                    })
                    .await;
                }
                // #538: #91 relay probe — debug sink, not a fixed /tmp append.
                if autonomous {
                    let (what, turns, msgs) = match outcome.as_ref() {
                        None => ("cancelled".to_string(), 0, 0),
                        Some(Err(e)) => (format!("err: {e}"), 0, 0),
                        Some(Ok(r)) => (format!("{:?}", r.outcome), r.turns, r.messages.len()),
                    };
                    jack_provider::debug::log(&format!(
                        "relay-91 turn-end: autonomous=YES outcome={what} turns={turns} msgs={msgs}"
                    ));
                }
                match outcome {
                    None => {
                        // #91: temporary instrumentation — an autonomous relay that ends with no
                        // outcome never asked the lead. Remove once green.
                        if autonomous {
                            jack_provider::debug::log(
                                "relay-91 turn-end: autonomous YES, outcome = None (cancelled)",
                            );
                        }
                        // #212 T-45 coherence: a cancelled turn is COMMITTED as cancelled, never
                        // dropped. The user's prompt stays in the transcript — it was rendered above
                        // and recorded via `record_prompt` — and a clearly-marked cancelled turn is
                        // appended, so the transcript is neither silently discarded (the old
                        // `history.truncate(start)`) nor left half-rendered. Committing the marker to
                        // BOTH `history` and the session keeps the live view and a `--continue`
                        // replay identical, and keeps the wire history role-alternating (the prompt
                        // is answered — by a cancellation — rather than left as a dangling user turn
                        // the next prompt would silently merge into).
                        let cancelled = Message {
                            role: Role::Assistant,
                            content: vec![ContentBlock::Text {
                                text: CANCELLED_TURN.to_string(),
                            }],
                            is_meta: false,
                            // Jack's own mark sealing the turn it just tore down, not the
                            // operator's words (#962).
                            origin: Origin::HarnessContinuation,
                        };
                        // #229 req 3: a partial answer that already streamed is KEPT. Seal it first
                        // so the cancellation marker is committed as its own line, not appended to
                        // the half-streamed text.
                        if streamed_live {
                            ui.emit(UiEvent::AssistantTextDone { turn }).await;
                        }
                        ui.emit(UiEvent::AssistantTextDelta {
                            turn,
                            text: CANCELLED_TURN.to_string(),
                        })
                        .await;
                        ui.emit(UiEvent::AssistantTextDone { turn }).await;
                        ui.emit(UiEvent::TurnFinished {
                            turn,
                            stop_reason: StopReason::Interrupted,
                            detail: None,
                        })
                        .await;
                        // #290: stop a late journaled round first, then serialize with any write
                        // already in flight. Completed tool rounds are real work and are now on
                        // disk, so the cancel marker is appended AFTER them and the live history is
                        // re-read from disk — the in-memory view and a `--continue` replay stay
                        // identical.
                        abandoned.store(true, Ordering::SeqCst);
                        // #332: the turn was torn down. Any prompt it folded into its context may
                        // have gone down with it (the history above is re-read from disk), so it
                        // must not be treated as delivered — it stays queued and gets its own turn.
                        // #803 H3: only the LEAD's marks; a child that delivered a steer is still
                        // alive under this turn and must keep its mark or the steer repeats.
                        jack_provider::debug::log(&input_discard_line(
                            turn,
                            "cancelled",
                            "clear_delivered",
                            queued_prompts.len(),
                        ));
                        queued_prompts.clear_delivered();
                        // #891: this turn was torn down, so anything it had not yet folded in is
                        // not going to arrive. Mark those rows rather than letting the text vanish
                        // and leave the operator unsure whether it went.
                        for prompt in queued_prompts.peek() {
                            ui.emit(UiEvent::QueuedDropped {
                                turn,
                                seq: prompt.seq(),
                                merged: false,
                            })
                            .await;
                        }
                        if let Some(session) = session.as_ref() {
                            let mut session = session.lock_ok();
                            match session.history() {
                                Ok(disk) => history = disk,
                                // #746: the pane is live here too — stderr would land in the
                                // composer row, so every session-write failure below goes to the
                                // transcript instead.
                                Err(err) => {
                                    crate::notice_sink::emit(&format!("error: session: {err}"))
                                }
                            }
                            if let Err(err) = session.record_message(&cancelled) {
                                crate::notice_sink::emit(&format!("error: session: {err}"));
                            }
                            // #306 S1: an autonomous relay has no user prompt to record.
                            if !autonomous {
                                if let Err(err) = session.record_last_prompt(&text) {
                                    crate::notice_sink::emit(&format!("error: session: {err}"));
                                }
                            }
                        }
                        history.push(cancelled.clone());
                    }
                    Some(Ok(result)) => {
                        // #332: the turn settled, so every prompt it folded into its context
                        // reached the model inside it — the observer already echoed each as a
                        // mid-turn user row and the persist below carries it once. Drop the marked
                        // entries so the outer loop does NOT run a duplicate follow-up turn.
                        //
                        // #129: EXCEPT when the reply carried nothing. The pane promises "queued —
                        // the model sees it at the next tool call", and that promise assumed a tool
                        // call would come. On an empty reply (stop_reason=none, no content, no tool
                        // call) the turn ends instead: the prompt was folded in, but no answer came
                        // back for the operator to read, so discarding it is a silent loss and they
                        // have to type it again. Clearing the MARKS (not the prompt) keeps it queued,
                        // and the outer loop's `take_queued_turn` gives it the very next turn — which
                        // is what makes the promise true. The empty-reply NOTICE below still reports
                        // the transport fault, so the retry is explained rather than silent.
                        let empty_reply =
                            matches!(result.verdict(&model), jack_core::TurnVerdict::Empty(_));
                        if empty_reply && queued_prompts.has_delivered() {
                            // #497: the marks were forgotten rather than the prompt dropped.
                            jack_provider::debug::log(&input_discard_line(
                                turn,
                                "empty-reply",
                                "clear_delivered",
                                queued_prompts.len(),
                            ));
                            queued_prompts.clear_delivered();
                        } else {
                            // #497: the settled turn's marked prompts are dropped here.
                            jack_provider::debug::log(&input_discard_line(
                                turn,
                                "settled",
                                "discard_delivered",
                                queued_prompts.len(),
                            ));
                            queued_prompts.discard_delivered();
                        }
                        // #290: the specific cause of a non-normal end, in plain English. It is
                        // drawn in the status row AND written to the transcript; the generic
                        // `failed` label is only the fallback when no cause is known.
                        let detail = result.outcome.failure_detail(result.turns);
                        // #392: `usize::clamp` PANICS when its lower bound exceeds `max`, and a
                        // turn can legitimately return a transcript SHORTER than the history it
                        // began from — the empty-reply recovery and the cap-escape reseed both
                        // replace the running list with two messages (the task and a note). A long
                        // session (start = 4104) hit `clamp(4105, 2)` and killed the whole process
                        // on an idle pane. Compute both starts without a panic: a short result is
                        // not a suffix of `history`, so its messages replay from the head (past the
                        // operator's prompt already written by `record_prompt`, or the whole thing
                        // on an autonomous turn, which has no such record — #306 S1).
                        let result_len = result.messages.len();
                        let lower = if autonomous { start } else { start + 1 };
                        let high_water = written.load(Ordering::SeqCst);
                        let from = turn_record_from(
                            lower,
                            high_water,
                            result_len,
                            usize::from(!autonomous),
                        );
                        if result_len < lower {
                            jack_provider::debug::log(&format!(
                                "turn-record: result has {result_len} message(s) but the turn began \
                                 at history index {lower} (high-water {high_water}) — a reseed; \
                                 recording from {from}"
                            ));
                        }
                        let replay_from = turn_record_from(
                            start + 1,
                            start + 1,
                            result_len,
                            usize::from(!autonomous),
                        );
                        if let Some(session) = session.as_ref() {
                            let mut session = session.lock_ok();
                            // #520: the provider's model for this turn, so the rows the observer
                            // has not already journaled carry it too.
                            session.set_effective_model(result.last_turn.model.as_deref());
                            // #722: stamp this turn's stop word on the assistant rows written
                            // here, so a blank/truncated reply is diagnosable from the transcript.
                            session.set_turn_stop_reason(Some(result.last_turn.stop_word()));
                            // The observer already journaled every completed tool round; resume at
                            // its high-water mark so nothing is written twice. A user turn's
                            // opening message was written by `record_prompt` (at `start`), so its
                            // replay starts at `start + 1`; an autonomous relay has no such record,
                            // and the folded report at `start` must be kept so the turn's assistant
                            // reply never lands on disk without its input (#306 S1).
                            record_turn_messages(
                                &mut session,
                                &result.messages,
                                from,
                                autonomous,
                                &text,
                                detail.as_deref(),
                            );
                        }
                        // #229 req 1/4: a turn that streamed live already rendered its text and
                        // tool lifecycle as it arrived — replaying it here would double-print. Only
                        // a turn that streamed nothing (the `NonStream` quirk) is replayed whole.
                        if !streamed_live {
                            emit_messages(ui.as_ref(), &result.messages[replay_from..], turn).await;
                        }
                        ui.emit(UiEvent::TurnFinished {
                            turn,
                            stop_reason: stop_reason(&result.outcome),
                            detail,
                        })
                        .await;
                        // #913: a turn that ends with background work still running says so, and
                        // says HOW to reach it. Without it the reply simply stops while a shell
                        // grinds on behind an idle-looking bar, and the operator has no thread to
                        // pull — the "hard to find" complaint itself. Drawn only when there IS such
                        // work (the dead-key class #145/T-50), and with the live binding, so a
                        // rebind renames it and an unbound action says so instead of naming a dead
                        // chord.
                        let running = ui.background_task_count();
                        if running > 0 {
                            let key = keymap
                                .composer_binding(ComposerKey::ToggleBackgroundTasks)
                                .map(|k| k.label());
                            ui.emit(UiEvent::Notice {
                                level: jack_tui::NoticeLevel::Info,
                                message: background_still_running_line(running, key.as_deref()),
                            })
                            .await;
                        }
                        // #851: a fired LOOP holds an overlap mark for exactly this window — from
                        // the fire until the turn it caused ends. Without this clear the mark could
                        // only ever lift by staleness, so a healthy loop would stall a full
                        // interval plus the settle window between every iteration. The ids come
                        // off the frame in the prompt, which is the only row a fired turn could
                        // have been given; an ordinary turn carries none and costs one scan.
                        for id in jack_tools::schedule_store::ids_in_fired_text(&text) {
                            if let Err(err) = jack_tools::schedule_store::clear_running(
                                &config_home,
                                &id,
                                jack_tools::schedule_store::now_ms(),
                                None,
                            ) {
                                crate::notice_sink::emit(&format!("error: schedule: {err}"));
                            }
                        }
                        // #686: an empty final reply is NEVER a silent end on this surface. The `-p`
                        // driver prints `EmptyTurn::reason` on stderr, but the TUI draws no stderr,
                        // so a turn that ended with zero content blocks and no tool call used to
                        // look exactly like a turn that finished normally — the reported shape was
                        // a 200 with no output tokens and a screen that simply stopped updating.
                        // Named here, after `TurnFinished` so the row outlives the spinner, and
                        // naming the model and the wire's stop word so "wrong model routed" and
                        // "model answered nothing" are distinguishable. The core has already
                        // retried once by this point; this is the second failure, which is the one
                        // that used to pass as an answer.
                        if let jack_core::TurnVerdict::Empty(_) = result.verdict(&model) {
                            // #520: name the model the PROVIDER reported for this turn when its
                            // wire carried one; the session's configured id is only the fallback.
                            // A `/model` switch changes the request id, and the whole point of this
                            // line is to tell "wrong model routed" apart from "model answered
                            // nothing" — so the value reported must win.
                            let served = result.last_turn.model.as_deref().unwrap_or(&model);
                            ui.emit(UiEvent::Notice {
                                level: jack_tui::NoticeLevel::Error,
                                message: result.last_turn.empty_reply_error(Some(served)),
                            })
                            .await;
                        }
                        // #381: the same check the `-p` driver makes at its own ending seam. A
                        // reply that promises to continue once something outside lands strands the
                        // user, because the next turn starts only when they type. Reported to the
                        // debug log (the alternate screen is up here, so no stderr); the reply
                        // itself is never rewritten.
                        crate::turn::note_promised_resume(
                            &crate::turn::final_text(&result.messages),
                            "the turn is ending",
                            false,
                        );
                        // #825: carry this turn's ending out of the loop, BEFORE `result.messages`
                        // is moved below — the same four facts, in the same replace-not-append
                        // shape, that the held driver carries to its own tail. The session end is
                        // this surface's task end, and it is after the loop.
                        last_ending = Some((
                            result.outcome.clone(),
                            result.verified,
                            crate::turn::final_text(&result.messages),
                            result.turns,
                        ));
                        history = result.messages;
                    }
                    Some(Err(err)) => {
                        // #332: the turn errored, so a prompt it folded in may not have reached
                        // the model — forget the marks; it stays queued for its own turn.
                        // #803 H3: the lead's marks only, as on the cancel arm.
                        jack_provider::debug::log(&input_discard_line(
                            turn,
                            "error",
                            "clear_delivered",
                            queued_prompts.len(),
                        ));
                        queued_prompts.clear_delivered();
                        // The provider path already renders `[error] provider: …` in the TUI
                        // (crates/jack-tui/src/tui.rs). #290 second finding: the dogfood report
                        // showed a bare `failed` and NO `[error]` line, which means this arm never
                        // fired — the turn ended through the stop-gate path, not here. The reason
                        // is now also written to the transcript so a failed turn never ends
                        // on-disk with no explanation.
                        let detail = jack_core::provider_failure_detail(&err);
                        if let Some(session) = session.as_ref() {
                            // #306 S1: an autonomous relay has no user prompt to record; the
                            // failed turn is still reported to the user below.
                            if !autonomous {
                                if let Err(record_err) = session
                                    .lock_ok()
                                    .record_last_prompt_with_detail(&text, Some(&detail))
                                {
                                    // #746: the failed turn's report path — pane live.
                                    crate::notice_sink::emit(&format!(
                                        "error: session: {record_err}"
                                    ));
                                }
                            }
                        }
                        // #325: NO `eprintln!` here. `run_interactive` already owns the alternate
                        // screen, and ratatui parks the terminal cursor at the composer caret on
                        // every frame (`jack_tui`'s `set_cursor_position`). A raw stderr write
                        // therefore lands ON the input row — and because the next frames are
                        // diffed against ratatui's own buffer, those cells are never repainted,
                        // so the text stayed over the composer. The same sentence reaches the
                        // transcript in the `UiEvent::Error` below and the status row through
                        // `provider_failure_finished`; stderr adds only corruption.
                        ui.emit(UiEvent::Error {
                            message: detail.clone(),
                        })
                        .await;
                        // #295 U3: the SAME sentence the `[error]` row draws travels as the
                        // turn's `detail`, so the status row names the cause instead of falling
                        // back to the bare `failed` label.
                        ui.emit(provider_failure_finished(turn, detail)).await;
                    }
                }
                // #232 (cont.): flag files changed outside the edit tools — one Jack never
                // snapshotted, so `end_turn` cannot see it — so `/rewind` warns rather than
                // clobbering them. Runs AFTER the session write (the outcome match just above), so
                // the best-effort scan stays off the persistence path.
                if let (Some(h), Some(turn)) = (file_history.as_ref(), scan_turn) {
                    let external = crate::git::external_changes(&cwd);
                    if let Err(err) = h.note_external(turn, external) {
                        // #746: same boundary as `end_turn` above, pane still live.
                        crate::notice_sink::emit(&format!("error: file-history: {err}"));
                    }
                }
                // #398 HIGH-2: a `RequestRestart` the human APPROVED by keypress. The turn has
                // now settled — its messages are on disk, and the approval has reached the wire —
                // so the re-exec is owed. `reexec_into_installed_build` hands the terminal back
                // and, on unix, replaces this process; it only returns on failure, which is
                // reported and leaves the session running.
                if restart_approved.swap(false, Ordering::SeqCst) {
                    if let Err(why) = reexec_into_installed_build(&plan.id) {
                        ui.emit(UiEvent::Notice {
                            level: jack_tui::NoticeLevel::Warn,
                            message: why,
                        })
                        .await;
                    }
                }
            }
            // An `Interrupt` while the composer is IDLE is the first press of the Ctrl-C
            // double-press (§9.5). `Esc` is suppressed by the reader on an idle composer (it only
            // interrupts a streaming turn), and the reader emits `Quit` on the second Ctrl-C press
            // within the window — so this arm is Ctrl-C's first press: HINT, do not exit.
            InputEvent::Interrupt => {
                ui.emit(UiEvent::Notice {
                    level: jack_tui::NoticeLevel::Info,
                    message: "Press Ctrl-C again to exit".into(),
                })
                .await;
            }
            // #371: Ctrl-K at the idle composer stops every live child — background children the
            // turn's interrupt keys never reach, and any foreground child left over.
            InputEvent::StopAgents => {
                stop_running_agents(&*ui, &tasks, &monitor_relay, graph_journal.as_ref()).await;
            }
            // #617: the background panel's stop key. It names ONE row rather than the whole
            // session, which is what the panel was missing — see `stop_background_row`.
            InputEvent::StopBackgroundRow { id, kind } => {
                stop_background_row(
                    &*ui,
                    &tasks,
                    &monitor_relay,
                    &watch_stop_registry,
                    &id,
                    &kind,
                )
                .await;
            }
            // #329/#829: `Quit` is "no more input" from either producer — the live reader's empty
            // queue (a real EOF, so the terminal is gone) and the headless runner's exhausted
            // input list (a `-p` turn that ran to completion). Which one it is, is exactly whether
            // a terminal is attached, and the two are a scope kill and an ordered ending to the
            // operator reading it later. Nothing overwrites a cause already recorded, so a quit
            // after a panic or a signal keeps the real one.
            InputEvent::Quit => {
                let cause = if std::io::stdin().is_terminal() {
                    jack_core::exit_reason::Cause::StdinEof
                } else {
                    jack_core::exit_reason::Cause::PrintCompletion
                };
                jack_core::exit_reason::record(cause);
                break;
            }
            // #329: the input stream died. Record the cause and leave; the status is decided
            // after the loop, so a session that could not read its terminal never reports 0.
            // #829 follow-up: this arm recorded NOTHING, so a failed reader was silent — the one
            // class the issue names that had no cause at all.
            InputEvent::Fatal { reason } => {
                jack_core::exit_reason::record(jack_core::exit_reason::Cause::InternalError);
                failed = Some(reason);
                break;
            }
            // #247: the key reader resolved the OPEN /rewind picker. Restore the chosen checkpoint,
            // or report the cancel. A resolution with no picker open is stray.
            InputEvent::RewindResolved { choice } => {
                if let Some(checkpoints) = rewind_open.take() {
                    match choice {
                        RewindChoice::Restore { checkpoint, .. } => {
                            if let Some(h) = file_history.as_ref() {
                                // The choice names a 0-based index into the slice we handed the
                                // picker; its `turn_index` is the turn to restore.
                                let turn = checkpoints
                                    .get(checkpoint)
                                    .map_or(checkpoint as u64 + 1, |c| c.turn_index);
                                rewind_restore(&ui, h, turn).await;
                            }
                        }
                        RewindChoice::Cancel => {
                            rewind_notice(&ui, "/rewind — cancelled").await;
                        }
                    }
                }
            }
            // #507: the key reader resolved the OPEN `/model` picker. Apply the chosen row (or
            // report the cancel). A resolution with no picker open is stray; the take() is what
            // makes it stray rather than switching a model the user is no longer choosing.
            InputEvent::ModelResolved { choice } => {
                if let Some(picker) = model_open.take() {
                    match choice {
                        jack_tui::ModelChoice::Chosen { index } => {
                            if let Some(name) = picker.choices.get(index).cloned() {
                                agent.set_model(&name);
                                // The status line is the header row: rewrite its model segment.
                                ui.set_model(&name);
                                ui.reply(format!("model: {name}"));
                            }
                        }
                        jack_tui::ModelChoice::Cancel => {
                            ui.reply("/model — cancelled".into());
                        }
                    }
                }
            }
            // #589: the key reader resolved the OPEN `/takeover session` picker. Run the import
            // through the SAME `capture` the `/takeover` slash arm uses, so a session copied from
            // the picker and one copied by `jack takeover session <id>` are one code path with one
            // set of copy semantics (#558) — the picker can never drift into its own importer.
            InputEvent::SessionResolved { choice } => {
                // Consume the flag: a resolution for a picker that is no longer open is stray, and
                // must not import a session (the renderer cleared its own copy on resolution).
                // #757: the flag carries WHICH surface opened it, so the two dismissals below are
                // labelled with the command the operator actually typed.
                if let Some(surface) = session_open.take() {
                    match choice {
                        jack_tui::SessionChoice::Import { id } => {
                            let args = crate::takeover::TakeoverArgs {
                                command: crate::takeover::TakeoverCommand::Session(
                                    crate::takeover::SessionArgs {
                                        verb: Some(id.clone()),
                                        uuid: None,
                                        dry_run: false,
                                        force: false,
                                        limit: None,
                                        all_projects: false,
                                        root: None,
                                    },
                                ),
                            };
                            let captured = crate::takeover::capture(&args);
                            let text = captured.transcript();
                            if captured.failed {
                                ui.emit(UiEvent::Error {
                                    message: if text.is_empty() {
                                        format!("could not import {id}")
                                    } else {
                                        text
                                    },
                                })
                                .await;
                            } else {
                                // #736: the import rows AND the resume line travel as a report,
                                // so the id the operator is told to paste survives verbatim. As a
                                // notice it arrived as `jack --resume <id>`.
                                ui.emit(UiEvent::Report {
                                    text: format!("{text}\nresume it with: jack --resume {id}"),
                                })
                                .await;
                            }
                        }
                        // #693: a `/resume` row was chosen (or `jack --resume` at start-up).
                        // The switch is the SAME `resume_into` the direct `/resume <id>` uses, so
                        // a session entered from the picker and one entered by id cannot behave
                        // differently.
                        jack_tui::SessionChoice::Resume { id } => {
                            let left = current_session_label(session.as_ref(), &plan.id);
                            // #763: same choke point as `/resume <id>`, so the release cannot
                            // cover one way in and miss the other.
                            //
                            // #298: same two seams as the direct `/resume` arm, so the picker is
                            // not the way in that quietly skips the restore.
                            let restore_jobs: Arc<dyn jack_tools::BackgroundShells> =
                                Arc::new(crate::shell_jobs::ShellJobs::new(
                                    tasks.clone(),
                                    reports_inbox.clone(),
                                    config_home.join("jobs").join(&id),
                                ));
                            let switched = resume_into(
                                &*ui,
                                &store,
                                &id,
                                &left,
                                session.as_ref(),
                                &peer_journal,
                                Some(&monitor_sink),
                                Some(&restore_jobs),
                            )
                            .await;
                            if let Some((new_session, new_history)) = switched {
                                session = Some(new_session);
                                history = new_history;
                                // #765: same retarget as the direct `/resume` arm above — the
                                // picker is the other way into a session.
                                if let Some(hint) = resume_hint.as_mut() {
                                    hint.id.clone_from(&id);
                                }
                                // #761: the picker is the OTHER way in, and it left the header
                                // and the status bar naming the session that was left.
                                active_session_changed(
                                    &*ui,
                                    peer.as_ref(),
                                    Some(&peer_identity),
                                    None,
                                    session.as_ref(),
                                    &plan.id,
                                    &history,
                                );
                            }
                        }
                        // #896: a confirmed delete. The picker STAYS OPEN (the renderer does not
                        // clear it for this choice), because removing several in a row is the
                        // normal case; the row is dropped once the files really are gone.
                        jack_tui::SessionChoice::Delete { id } => {
                            // The picker survives this resolution, so the surface flag has to be
                            // put BACK — it was taken above, and without this the second delete in
                            // a row would look stray and be dropped.
                            session_open = Some(surface);
                            match store.delete(&id) {
                                Ok(()) => {
                                    ui.session_deleted(&id);
                                    ui.reply(format!("deleted session {id}"));
                                }
                                // A live pid is the ordinary refusal, and it has its own words —
                                // the pid, terminal and the way out.
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                    ui.session_deleted(&id);
                                    ui.emit(UiEvent::Error {
                                        message: err.to_string(),
                                    })
                                    .await;
                                }
                                Err(err) => {
                                    // Dropped from the list too: a partial removal leaves an empty
                                    // or missing transcript, which is not a row worth keeping.
                                    ui.session_deleted(&id);
                                    ui.emit(UiEvent::Error {
                                        message: format!("could not delete {id}: {err}"),
                                    })
                                    .await;
                                }
                            }
                        }
                        jack_tui::SessionChoice::Cancel => {
                            // #757 item 3: named for the surface that raised the picker. This used
                            // to say `/takeover session — cancelled` unconditionally, so cancelling
                            // `/resume` reported a command the operator never ran.
                            let message = match surface {
                                PickerSurface::Takeover => "/takeover session — cancelled",
                                PickerSurface::Resume => "/resume — cancelled",
                            };
                            ui.reply(message.into());
                        }
                    }
                }
            }
            // A permission resolution is only meaningful inside the ask arm, which reads it directly;
            // one arriving at the top of the loop is stray (the dialog was not open).
            InputEvent::PermissionResolved { .. } => {}
            // #431: likewise for a question resolution — the question arm consumes it while the
            // dialog is open, so this is the stray case.
            InputEvent::QuestionResolved { .. } => {}
            // #847: the listings menu resolved a key. The menu stays open unless the action is
            // `Close`; `TabOpen` refills it from the same discovery the slash commands run, so a
            // tab reached by ←/→ and one opened by `/agents` cannot disagree.
            InputEvent::MenuKey { action } => {
                use jack_tui::asset_menu::{MenuAction, RowAction, Tab};
                match action {
                    MenuAction::Close | MenuAction::Detail => {}
                    MenuAction::TabOpen(tab) => {
                        let disabled = crate::assets::mcp_disabled();
                        let rows = crate::assets::menu_rows_for(
                            tab,
                            &config_home,
                            &cwd,
                            plugin_dirs,
                            &disabled,
                        );
                        let counts =
                            crate::assets::menu_counts(&config_home, &cwd, plugin_dirs, &disabled);
                        ui.menu_set_tab(tab, rows, counts);
                    }
                    MenuAction::Act { action, server } => {
                        // Consume the MCP act: every branch re-reads the tab afterwards, because
                        // the status column it shows is exactly what the action changed.
                        match action {
                            RowAction::Reconnect => {
                                let message = match crate::assets::mcp_reconnect(
                                    &server,
                                    &config_home,
                                    &cwd,
                                    plugin_dirs,
                                )
                                .await
                                {
                                    Ok(()) => format!("{server} — reconnected"),
                                    Err(e) => format!("{server} — reconnect failed: {e}"),
                                };
                                ui.reply(message);
                            }
                            RowAction::Disable | RowAction::Enable => {
                                crate::assets::mcp_toggle(&server);
                            }
                            RowAction::Log => {
                                // The log is a REPORT, not a notice: it can carry a whole error
                                // body, and a notice would weld its lines into one.
                                let text = crate::assets::mcp_log(&server);
                                ui.emit(UiEvent::Report { text }).await;
                            }
                            // Details is not an act on this tab; Enter opens it in the menu.
                            RowAction::Details => {}
                        }
                        let disabled = crate::assets::mcp_disabled();
                        let rows = crate::assets::menu_rows_for(
                            Tab::Mcp,
                            &config_home,
                            &cwd,
                            plugin_dirs,
                            &disabled,
                        );
                        let counts =
                            crate::assets::menu_counts(&config_home, &cwd, plugin_dirs, &disabled);
                        ui.menu_set_tab(Tab::Mcp, rows, counts);
                    }
                }
            }
            // T-41: the human answered the permissive-mode opt-in. On an affirmative answer the
            // engine flag flips (allow-all), the one-time state is remembered, and the badge follows;
            // a cancel leaves the session exactly as it was — the badge never claimed `bypass`.
            InputEvent::ModeConfirmResolved { accepted } => {
                if accepted {
                    bypass_driver.store(true, std::sync::atomic::Ordering::Relaxed);
                    mode_confirmed_driver.store(true, std::sync::atomic::Ordering::Relaxed);
                    ui.set_permission_mode(jack_tui::PermMode::BypassPermissions.label());
                }
            }
            // #398: the restart confirmation was answered by a real keypress. A decline changes
            // nothing; an approval is the ONLY authority a restart can have, and this driver is
            // the only code that acts on it: hand the terminal back and exec the installed build
            // onto `--resume <this session id>`.
            InputEvent::RestartResolved { accepted } => {
                if accepted {
                    if let Err(why) = reexec_into_installed_build(&plan.id) {
                        ui.emit(UiEvent::Notice {
                            level: jack_tui::NoticeLevel::Warn,
                            message: why,
                        })
                        .await;
                    }
                } else {
                    ui.reply("/restart — declined; nothing was restarted".into());
                }
            }
        }
    }

    // #825 follow-up (1): EVERY exit arm passes here, so this — not the success arm alone — is
    // where the session's ending becomes the task's ending. `last_ending` was assigned ONLY by the
    // `Some(Ok(result))` arm (:5196), so the exits an operator actually uses dropped it: `^D` at
    // the idle composer and `^D`/`^C^C` mid-turn break out of the turn arm with `outcome: None`
    // (:4913), and `Fatal` (:5286) leaves with no ending either. A live session that consulted all
    // day and ended with `^D` reached the write site below with `last_ending == None` and taught
    // nothing — the defect the supervisor measured (38 consults, an empty store).
    //
    // The shape stays a REPLACE, per the argument at its declaration (:2876-2883): the ending that
    // matters is the one the session stopped on. It is filled here only when NO turn ever assigned
    // one, so a session whose earlier turn settled on a wall keeps that (better) wall rather than
    // having it overwritten by the exit.
    //
    // The ending carried here is `EndTurn` with `verified: false`, which `attempt_outcome` maps to
    // `Outcome::StoppedUnproven`. `TurnOutcome::Aborted` reaches the same wall now that #869 item 4
    // keeps the session's own endings writable, but `EndTurn` is the closer description: these exits
    // are not all aborts — `Fatal` is the terminal dying under the session — and none of them has a
    // turn to attach an abort to.
    //
    // `EndTurn`/unverified is the honest description of every arm this covers: the session stopped
    // with its last task's acceptance unproved, because the human stopped it (`^D`, `^C^C`) or the
    // terminal died under it (`Fatal`). It is also what a cancelled turn *is* — the operator
    // interrupted the work, so nothing finished and nothing was proven. `verified: false` is not a
    // downgrade of an earlier success: the guard is `is_none`, so a session whose LAST turn really
    // did settle keeps that turn's own ending and this is only the fallback.
    //
    // A session that never completed a turn (`turn == 0`) still writes nothing, as before: there is
    // no failed task to learn from.
    if last_ending.is_none() && turn > 0 {
        last_ending = Some((
            TurnOutcome::EndTurn,
            false,
            crate::turn::final_text(&history),
            u32::try_from(turn).unwrap_or(u32::MAX),
        ));
    }

    // #771: persist the one-time tips this session showed, so an operator who read one in a
    // two-line bar never sees it again. Best-effort like the lifecycle write below: a tip that is
    // right on screen and stale on disk is a finding, not a reason to fail the exit. Only on the
    // two-line path (a one-line session never draws a tip) and only when something was shown.
    if ui.status_lines() >= 2 {
        let shown = ui.tips_shown();
        if !shown.is_empty() {
            let _ = crate::tips::save(&config_home, &shown);
        }
    }

    // #329: the fatal cause must REACH the user, not only decide a status. `failed` was read twice —
    // as the coarse lifecycle label below and as the exit-code switch — so a session that ended
    // because its terminal died exited 1 with the operator told nothing: the reason this value
    // exists was carried, formatted, and then dropped on the floor. Print it AFTER leaving the
    // alternate screen, in the same order as the trust-refusal paths above (#290): a write while the
    // screen is held lands in the alternate buffer and the restore discards it.
    if let Some(reason) = failed.as_deref() {
        drop(screen);
        crate::sage_node::set_screen_owned(false);
        eprintln!("error: {reason}");
    }

    // #640 stage 5 on the LIVE surface (#825): the lesson write, which this driver alone was
    // missing. It consulted all session and then dropped the ending, so an operator-armed lane
    // learned nothing while its trace still read as armed — the inert the issue reports, on the one
    // surface the operator actually runs.
    //
    // AFTER the loop and before the exit counters, for the reason the held driver gives: the session
    // end is the task end, the loop is what knows the last ending, and every earlier write would
    // race the turn that is still settling. The screen is already restored above, so a refusal that
    // only knows how to speak through `eprintln!` lands somewhere visible.
    //
    // #825 follow-up (1): the ending is guaranteed here by the exit choke point just above, so this
    // block runs for every operator exit — `^D`, mid-turn cancel and `Fatal` included — and not only
    // after a turn that settled on its own. `None` reasoning (the window could not be armed) and
    // `None` ending (a session that never even started a turn) still write nothing; the helper's own
    // switch test covers the default-off case.
    // #711: the session is exiting, so no held submit may sleep through the held-retry schedule
    // while a human waits on the exit. Every write below (the lesson write, the session-end
    // observation, the exit drain) then spools a held answer to the outbox at once for the next
    // session instead of retrying 2+4+6 s per submit.
    sage_surface.begin_exit();
    if let (Some(window), Some((outcome, verified, final_state, turns))) =
        (reasoning.as_ref(), last_ending)
    {
        if let Some(write) = crate::turn::task_end_lessons(
            window,
            lesson_graph_path.as_deref(),
            &outcome,
            verified,
            turns,
            final_state,
        ) {
            // Reported, never fatal, like every other lesson write.
            crate::notice_sink::emit(&format!("reasoning agent: {}", write.as_str()));
        }
    }
    // #298: the exit finaliser for the watches this session armed. `^D`, `/exit`, a mid-turn cancel
    // and a fatal input event all reach here — it is the one exit choke point this driver has — and
    // any watch still live is about to be killed by the process teardown below. Stamping them
    // `interrupted_by_exit` is what lets the session opened next on this id tell "the script finished
    // on its own" from "the session took it", which is the whole difference a resume acts on.
    // Fail-open and silent: the exit path is already long and no bookkeeping write may make it fail.
    let interrupted = jack_tools::watches_record::interrupt_all();
    if interrupted > 0 {
        jack_provider::debug::log(&format!(
            "session-end: {interrupted} live watch(es) marked interrupted_by_exit"
        ));
    }
    // §13 (#303 S2): the interactive session's end is a session end — one lifecycle observation,
    // fail-soft like every other write. The reason is a function of *why* the loop left: a fatal
    // input event is not a quit, and recording it as one would say the human chose to end a session
    // the terminal killed (#329).
    if let Some(capture) = &memory {
        let reason = if failed.is_some() {
            "terminal-error"
        } else {
            "quit"
        };
        capture.record_session_end(reason, None);
        // #125: hand any spooled held writes one last attempt on the way out — only on a clean
        // quit. A spawned drain dies with the process, and a terminal-error exit is already slow,
        // so this is the one synchronous drain and it is tightly capped. Fail-soft, never fatal.
        if failed.is_none() {
            sage_surface.drain_outbox_on_exit();
        }
    }
    // #711: one line, after the exit-path writes and the exiting drain, saying how many facts are
    // waiting in the durable outbox for the next session. `begin_exit` above made every held submit
    // in those writes spool at once instead of sleeping through the held-retry schedule, so this is
    // the count the next session's startup drain will pick up.
    sage_surface.join_commit_worker();
    let queued = sage_surface.outbox_pending_on_exit();
    if queued > 0 {
        crate::notice_sink::emit(&format!(
            "memory: {queued} facts queued for the next session"
        ));
    }
    // #714: the dense tier's counters, once per session and only when the switch is on. The summary
    // is `None` with `JACK_TRANSCRIPT_DENSE` off, so the default costs no line at all rather than a
    // row of zeroes that would read as a tier which ran and did nothing. `emit_once` is what makes
    // the "once" structural — the guard lives on `dense_exit` rather than the call site being
    // single — and `debug::log` is a no-op without `--debug`, so nothing here pays for a line
    // nobody can see.
    dense_exit.emit_once(dense_exit_store.dense_exit_summary());
    // #725: the empty-stream counts at the interactive session's exit. The other two drivers write
    // the same line, so a lane stalled in the TUI leaves the same evidence as one stalled in `-p`.
    jack_core::empty_stream::emit_session_exit(agent.empty_stream_stats());
    // #880 item 4: the session-end sweep of what THIS session created. A child's own `Drop` already
    // removes a checkout whose work exists nowhere else, but a stopped child and anything a
    // model-issued `git worktree add` made outlive their maker. Clean AND merged goes; everything
    // else is kept and named once, because a kept checkout nobody is told about is litter nobody
    // can find. Fail-soft: the sweep runs through the session's own root and a git that may be
    // absent, and no housekeeping may turn a finished session into a failed one.
    // #880 A: the repository TOP-LEVEL, not the cwd — the guard creates under the top-level's slug,
    // so the sweep has to look there or a subdirectory session leaves its own checkouts unswept.
    // The anchor is also the repo every `git -C` below runs in, which is what makes this correct
    // when the session itself sat in a subdirectory.
    let sweep_anchor = jack_config::worktree::anchor_dir("", &cwd);
    let sweep_root = jack_config::worktree::repo_root(
        &jack_config::worktree::worktree_root_from_env(),
        &sweep_anchor,
    );
    let kept = crate::worktrees::sweep_at_session_end(&sweep_anchor, &sweep_root);
    if !kept.is_empty() {
        crate::notice_sink::emit(&format!(
            "#880: {} worktree(s) kept under {} — {}",
            kept.len(),
            sweep_root.display(),
            kept.join(", ")
        ));
    }
    ExitCode::from(jack_tui::interactive_exit_code(failed.as_deref()))
}

/// #507: the `/model` picker's choices, and the reason the gateway list was unavailable (if it
/// was).
///
/// The **gateway** is the source of truth: `GET {JACK_BASE_URL}/v1/models` is the same service
/// that serves the session's turns, so it can only list models it will actually accept. When that
/// query fails (no base URL, unreachable, non-2xx, no models), the settings-configured model
/// names are the honest fallback — never a hard-coded table. The current model is always present,
/// so the picker can never open empty.
async fn model_choices(
    layers: &jack_config::SettingsLayers,
    current: &str,
) -> (Vec<String>, Option<String>) {
    let mut models = Vec::new();
    let mut list_error = None;
    match jack_provider::base_url_from_env() {
        Ok(base) => match jack_provider::list_models(&base).await {
            Ok(listed) => models = listed,
            Err(err) => list_error = Some(err.to_string()),
        },
        Err(err) => list_error = Some(err.to_string()),
    }
    for model in crate::session_facts::configured_models(layers) {
        if !models.iter().any(|seen| seen == &model) {
            models.push(model);
        }
    }
    if !models.iter().any(|seen| seen == current) {
        models.push(current.to_string());
    }
    // The current model leads, so the cursor opens on the value the session is already using.
    if let Some(at) = models.iter().position(|model| model == current) {
        let current = models.remove(at);
        models.insert(0, current);
    }
    (models, list_error)
}

/// #507: validate a `/model <name>` request against the picker's choices.
///
/// `Err` is the loud refusal the user sees. The caller does **not** touch the agent on `Err`, so
/// the old model stays in force — an unknown name is never a silent fallback.
fn choose_model(requested: &str, available: &[String], current: &str) -> Result<String, String> {
    let name = requested.trim();
    if name.is_empty() {
        return Err(
            "/model: expected a model name (use /model with no argument to pick one)".into(),
        );
    }
    if available.iter().any(|model| model == name) {
        return Ok(name.to_string());
    }
    Err(format!(
        "/model: unknown model `{name}` — the session still uses `{current}`. Choose one of: {}",
        if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        }
    ))
}

/// Map the core's [`TurnOutcome`] onto the renderer's [`StopReason`] for the status line.
///
/// Only `EndTurn` and `Aborted` have an unambiguous counterpart; the gate conditions and the
/// turn cap surface as `Error` rather than being mislabeled (the exact status tokens are #76's).
/// #290: `Error` used to be the WHOLE story (a bare "failed"); the specific cause now travels
/// alongside it in `UiEvent::TurnFinished.detail`, from [`TurnOutcome::failure_detail`].
fn stop_reason(outcome: &TurnOutcome) -> StopReason {
    match outcome {
        TurnOutcome::EndTurn => StopReason::EndTurn,
        TurnOutcome::Aborted => StopReason::Interrupted,
        // #441: a bound stop is not a clean end — the child's report is PARTIAL — so it must not
        // render as a finish. The status token stays `Error` like the other non-clean outcomes;
        // the plain-English cause travels in `failure_detail`, and the report itself carries the
        // bound note, so the lead is never left reading "stopped" as "errored".
        TurnOutcome::MaxTurns
        | TurnOutcome::StopCondition(_)
        | TurnOutcome::StopGatePrevented
        | TurnOutcome::ChildBound(_)
        // #960: a helper whose own read-only fence refused every call of three replies running was
        // ended there — it is read-only and cannot ever run a program. Same treatment: not a clean
        // end, cause in `failure_detail`, and the report carries the fence note.
        | TurnOutcome::FenceEnded { .. }
        // §4.4 (#543): the reply was discarded as degenerate and its one retry was too, so the turn
        // has no answer at all. The plain-English cause travels in `failure_detail`.
        | TurnOutcome::Degenerate(_)
        // #658: the model could not format its tool-call arguments and the corrections ran out;
        // no answer exists, so it is an error. The cause travels in `failure_detail`.
        | TurnOutcome::MalformedToolCalls { .. }
        // #833: the turn is waiting on a CI run. Not a clean end — the evidence has not concluded —
        // but not a defect either, and `failure_detail` says so in as many words.
        | TurnOutcome::Waiting { .. } => StopReason::Error,
        // #919: a spent verify allowance is its own token: the turn did work and stopped being
        // able to prove the rest, which is a gap with a name, not a defect (`Error`).
        //
        // #278: `JudgeUnreachable` shares it. The run held once already (the loop only ends here
        // after the hold is spent), so what ended it is Jack's own judge being absent while the
        // work stood unproved — not a defect in the work, which is exactly `BudgetExhausted`'s
        // meaning. Filing it as `Error` made every consumer retry a run nothing was wrong with;
        // the `judge_unreachable` cause still rides `failure_detail`, so the two stay tellable
        // apart without a new token.
        TurnOutcome::BudgetExhausted { .. } | TurnOutcome::JudgeUnreachable => {
            StopReason::BudgetExhausted
        }
    }
}

/// #371: cancel every **foreground** child still live in this turn.
///
/// A foreground child runs inside the lead's turn, so a user interrupt must reach it there too:
/// cancelling the lead's select only stops the lead's own loop, and before this the child's
/// per-spawn token was never polled on the foreground path. Background children are deliberately
/// detached (#371 / harness spec §11.1) and are NOT touched here — they end with
/// [`stop_running_agents`] or by completing.
fn cancel_foreground_tasks(tasks: &jack_core::TaskRegistry) {
    let mut cancelled = 0usize;
    for entry in tasks.snapshot() {
        // #789: a `Monitor` watch is a registry entry now too, and it registers `background: false`
        // (it holds a supervisor slot, it is not a dispatched child), so the flag alone would sweep
        // it up here. #431 keeps a watch alive across the keystroke deliberately — and
        // `kill_live_children` below could not end it even if we cancelled it, because a monitor's
        // process group is NOT in bash's live-group table. Cancelling without signalling would
        // leave the row dead while the script kept printing.
        if !entry.background
            && !entry.is_monitor()
            && entry.status.is_live()
            && tasks.cancel(&entry.id)
        {
            cancelled += 1;
        }
    }
    // #371: a token stops the child's *loop*, but a foreground child is normally blocked INSIDE a
    // shell command when Esc arrives, so that loop is never reached and the child outlived the
    // cancelled turn. `stop_running_agents` below states the same defect for ^K; the primitive that
    // fixes it is the existing exit-path killer (#396), so reuse it here rather than inventing a
    // second one. The granularity is session-wide because a group is not attributed to the child
    // that started it — the coarseness the MR already states. Nothing is signalled when no
    // foreground child was live, so a plain Esc stays exactly what it was.
    if cancelled > 0 {
        #[cfg(unix)]
        let _ = jack_tools::kill_live_children();
    }
}

/// #371: stop every live child of this session and say what was stopped.
///
/// Ctrl-K reaches this from the idle composer or mid-turn. A stop is per-registry rather than
/// per-row: the activity tree lists the children but carries no selection, so the one key stops
/// every live child of this session. The notice is the feedback — including the honest
/// "nothing was running" arm, so a dead key is never silently dead.
///
/// #371 follow-up: this used to filter on `entry.background`, which made the key a no-op for the
/// case users actually press it in — a `general-purpose`/verification child spawned *during* the
/// turn is foreground, so ^K found nothing live while the footer advertised the chord and Esc
/// killed that same child instantly. The stop chord now covers both kinds: it is the superset of
/// Esc, and the harness spec is silent on which kind the chord is allowed to reach, so matching
/// Esc's reach (which already stops foreground children) is the only defensible reading.
async fn stop_running_agents(
    ui: &dyn Ui,
    tasks: &jack_core::TaskRegistry,
    monitors: &crate::monitor_relay::MonitorRelay,
    journal: Option<&jack_graph::Journal>,
) {
    // #942 review (1), THE ORDER: read liveness FIRST and put the MECHANISM in force before anything
    // is cancelled or killed. Cancelling first left a window: the cancelled helper's report wakes the
    // lead inside it, the pool is not marked yet so it claims the NEXT open row, and that row's call
    // starts anyway — which is #932 exactly ("the key restarted the fleet it stopped"). The mark must
    // therefore be down before the first cancel, and liveness has to be read before the mark because
    // the mark is only honest when something was live.
    let snapshot = tasks.snapshot();
    let live_monitor_ids = monitors.live_ids();
    // #1044 point 1: the FOREGROUND commands, read here with the rest of the liveness and before
    // the mark. The lead's own `Bash` call is in no registry row and arms no wait, so a key over it
    // alone read as `anything_live == false` — the pool was not stopped and the press counted as one
    // that found nothing. The same vector is what fills its row in the facts below.
    let live_foreground = jack_tools::live_foreground();
    // #1044 point 3: EVERY held wait counts here, not only the killable (group-carrying) ones. A
    // watch is armed at its registry push and forks a moment later, so in that window it is live,
    // unkillable, and — counted by `killable_ids` — invisible, which is exactly the press that said
    // `nothing is running` over a command just starting.
    let live_waits = jack_tools::active_waits::live_ids();
    let anything_live = snapshot.iter().any(|entry| entry.status.is_live())
        || !live_monitor_ids.is_empty()
        || !live_waits.is_empty()
        || !live_foreground.is_empty();
    // #1064: the press number, when there is a press. `still_running` is the one field that can only
    // be answered by the kill, so the rest is published before it and the press is completed after.
    let mut press = None;
    if anything_live {
        press = Some(jack_graph::workers::stop_pool(jack_core::queued_seq_now()));
    }
    let mut stopped = 0usize;
    // #1044: the facts of this moment, taken BEFORE the first cancel — the only window in which a
    // row is still `Running` with its command and its clock on record. The lead is given these on
    // the next request because the pool works rows, not calls of the lead: it never saw the run, so
    // "report from what you already know" was answered, twice and word for word, `nothing ran`
    // about two commands that had been running for ten seconds.
    //
    // FOUR sources, because the key ends four things and only one of them is a registry row: the
    // helpers and background shells in the snapshot, the held waits (`active_waits` — a watch, a
    // monitor's group, and the LEAD'S OWN foreground command, which fills no row at all), and the
    // live monitors. A first draft read the registry alone, so a key over the lead's own `Bash` call
    // filled nothing and the sentence said `no helper and no command began` over a running command.
    let mut facts = jack_graph::workers::StopFacts::default();
    for entry in &snapshot {
        // #789: a watch is stopped by `stop_all` below, which also clears its registry row. Taking
        // it here as well would cancel it twice and count it in both figures, so the notice would
        // claim more than was running.
        if !entry.status.is_live() || entry.is_monitor() {
            continue;
        }
        // #1044: read the description and clock BEFORE the cancel, so they describe the run that was
        // ended rather than the row after it. A shell's command is its brief (`shell_jobs` registers
        // it there); every other entry is a child, whose activity during a call is `Bash <command>`,
        // which is how a helper's own foreground command gets into its ONE row rather than a second.
        let title = flatten_one_line(
            &entry
                .description
                .clone()
                .unwrap_or_else(|| entry.label().to_string()),
        );
        let command = if is_background_shell(entry) {
            Some(flatten_one_line(&entry.brief))
        } else {
            running_command(&entry.activity).map(|command| flatten_one_line(&command))
        };
        let secs = entry
            .started_at
            .map(|started| started.elapsed().as_secs())
            .unwrap_or(0);
        if tasks.cancel(&entry.id) {
            facts.ended.push(jack_graph::workers::EndedRun {
                title,
                command,
                secs,
                ending: false,
            });
            // #942 point 5: a pool subtask stopped here owes a report too, and it must be folded
            // rather than open a turn. The mark is taken HERE, before the count: an exit event can
            // land while the press is still walking the snapshot, and a report that arrives unmarked
            // un-defers the whole batch (the "key restarted the fleet it stopped" symptom), which is
            // why gate221/gate224 are red without this line. gate966/971/974 went red with the line
            // alone because the mark outlived its run and swallowed the NEXT run's report under the
            // same id — so it is now cleared at the spawn as well as at the fold.
            jack_graph::workers::note_stopped_run(&entry.id);
            jack_provider::debug::log(&format!("89-note-stopped: id={} src=press", entry.id));
            stopped += 1;
        } else {
            // #1044 point 2: a refused cancel is a run that was ALREADY ENDING or had just
            // finished, not one that never began — so it is named as ended, marked `ending`. The
            // first draft put it under `NEVER STARTED, no command of theirs ran`, which is false
            // for a row that was live a moment ago.
            facts.ended.push(jack_graph::workers::EndedRun {
                title,
                command,
                secs,
                ending: true,
            });
        }
    }
    // The held waits. A FOREGROUND command arms no wait of its own — only a background shell
    // (`agent`), a monitor (`monitor`) and a watch (`watch`) do — so the lead's OWN `Bash` call is
    // found in `live_foreground` instead, and it is the case that used to record nothing at all: a
    // key over it filled an empty fact set and the sentence said `no helper and no command began`
    // over a command that was running. A child's wait is already its row above and a monitor's is
    // covered by `live_list` with its script, so both are skipped rather than named twice.
    #[cfg(unix)]
    let held = jack_tools::active_waits::held();
    #[cfg(not(unix))]
    let held: Vec<jack_tools::active_waits::HeldWait> = Vec::new();
    // A HELPER's own foreground command is a group in that same table, and the helper already owns a
    // row above, carrying the command its activity named — so the group is the SAME run and must not
    // appear a second time beside it, nor be lost by skipping the helper.
    //
    // #1098: the pairing is by CALLER ID, carried in the entry where the call starts. Matching by
    // command TEXT went wrong whenever the activity and the table disagreed, and the previous
    // process-parent pairing never matched at all: a helper runs INSIDE Jack, so its shell's parent
    // is Jack and Jack's group is in no `agent` wait — the helper's command was listed a second time
    // beside its own row, and the operator was told of a copy that never ran. `foreground_owner` is
    // kept as the second answer for a shell started outside this seam.
    let owned: Vec<u32> = held
        .iter()
        .filter(|wait| wait.kind == "agent")
        .filter_map(|wait| wait.group)
        .collect();
    // The ids that still have a row in THIS snapshot. A caller whose row is gone (it ended while its
    // command lived) owns nothing, and its command must then be named rather than dropped.
    let rows: std::collections::HashSet<&str> = snapshot
        .iter()
        .filter(|entry| entry.status.is_live() && !entry.is_monitor())
        .map(|entry| entry.id.as_str())
        .collect();
    for (group, command, secs, caller) in &live_foreground {
        // The helper's own run: its row above is the one entry, and it already carries the command.
        // #1098: matched on the ROW id — the second half of the caller — because `rows` holds
        // `entry.id` (a uuid). The first half is the `subagent-N` display name, which appears in no
        // snapshot, so comparing that one left every helper's command listed twice.
        if caller
            .as_ref()
            .is_some_and(|(_, row)| rows.contains(row.as_str()))
        {
            continue;
        }
        if jack_tools::foreground_owner(*group).is_some_and(|owner| owned.contains(&owner)) {
            continue;
        }
        let flat = flatten_one_line(command);
        facts.ended.push(jack_graph::workers::EndedRun {
            title: flat.clone(),
            command: Some(flat),
            secs: *secs,
            ending: false,
        });
    }
    #[cfg(unix)]
    for wait in &held {
        if wait.kind == "agent" || wait.kind == "monitor" {
            continue;
        }
        facts.ended.push(jack_graph::workers::EndedRun {
            title: flatten_one_line(&wait.what),
            command: None,
            secs: wait.secs,
            ending: false,
        });
    }
    for watch in monitors.live_list() {
        facts.ended.push(jack_graph::workers::EndedRun {
            title: flatten_one_line(&watch.description),
            command: Some(flatten_one_line(&watch.command)),
            secs: watch.age_secs,
            ending: false,
        });
    }
    // #1044 point 2: what the stop kept from STARTING is a `TodoWrite` row with no worker on it —
    // `Open` in the graph journal, which is where an unstarted row lives. A refused cancel is NOT
    // this: that run was live a moment ago and is named as `ending` above.
    if let Some(graph) = journal.and_then(|journal| journal.replay().ok()) {
        facts.not_started = graph
            .nodes()
            .filter(|node| matches!(node.kind, jack_graph::NodeKind::Subtask))
            .filter(|node| {
                matches!(
                    graph.state(&node.id),
                    None | Some(jack_graph::NodeState::Open)
                )
            })
            .map(|node| {
                node.fields
                    .get("summary")
                    .or_else(|| node.fields.get("content"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(&node.id)
                    .to_string()
            })
            .map(|title| flatten_one_line(&title))
            .collect();
    }
    // #471: a live monitor is a live child too, and neither `tasks.cancel` nor the registry sees
    // it (a monitor is not a `TaskRegistry` entry — see `monitor_relay`). Since #617 it IS a row
    // of the background panel, so `ctrl+x` reaches one watch by name; this key stays the
    // session-wide sweep. Stopping it here is what lets the same key end a `while :` watcher, and
    // the count is what the notice reports.
    // #942 point 5: read the live ids FIRST — `stop_all` clears each entry, and a watch with no
    // process group is removed without any exit event of its own ever arriving. A stopped watch
    // still owes a terminal report, and that report must be folded, not open a turn.
    for id in &live_monitor_ids {
        jack_graph::workers::note_stopped_run(id);
    }
    let monitors_stopped = monitors.stop_all();
    // #371: a cancelled token stops the child's *loop*; it does not signal the shell the child is
    // blocked in. `tasks.cancel` alone therefore flipped a flag while a live `bash` child kept
    // running — the 09:02Z symptom was exactly that (`sleep 300` still alive after ^K twice).
    // The exit path (#396) already owns the kill primitive: SIGKILL per live shell process group,
    // descendants included. The granularity is session-wide because a group is not attributed to
    // the child that started it yet; that coarseness is stated in the MR rather than hidden.
    // #942 v2 point 5: the shells the kill below ends owe a report too, and their ids are NOT in the
    // registry the loop above reads (a background shell's report is keyed by its job id, a
    // `shell-<pid>-<n>`, not by a task id). Without noting them the killed shell's completion came
    // back unheld, and since the batch is judged whole it un-defered the held agents with it — the
    // exact "the key restarted the fleet it stopped" symptom. Read BEFORE the kill: the SIGKILLs
    // go out one by one and a report can land while they still are.
    #[cfg(unix)]
    for id in jack_tools::active_waits::killable_ids() {
        jack_graph::workers::note_stopped_run(&id);
        // #999: the same line the registry loop above writes. Without it a shell's noting is
        // invisible in the seam, so "the key noted no shell id" and "it noted one and the report's
        // id differs" print the same empty screen and a red row cannot say which it measured.
        jack_provider::debug::log(&format!("89-note-stopped: id={} src=press", id));
    }
    // #1064 point 1: what is ALREADY known — every row and every unstarted task this press found —
    // goes out BEFORE the kill. The request is assembled 30–400 ms after the keystroke, which is
    // inside the kill's grace and its walks, so a publication only after the kill left the fast
    // requests carrying nothing (the bare sentence) or the PREVIOUS press's facts. `still_running` is
    // the one field only the kill can answer, and it is published by `finish_stop_facts` below.
    // `still_running` is empty here by construction: only the kill below can fill it. So this
    // publishes the whole known half — every ended row and every unstarted task — and nothing that
    // the finished press overwrites.
    jack_graph::workers::set_stop_facts(facts.clone());
    // #1064 point 3: the kill runs OFF this task. Every `end_command` sleeps its TERM grace and its
    // bounded look, so awaiting it inline held the reactor that the request is assembled on. As a
    // blocking-pool task it progresses on its own thread even while a request waits for it below.
    let kill = tokio::task::spawn_blocking(|| {
        #[cfg(unix)]
        {
            jack_tools::kill_live_children()
        }
        #[cfg(not(unix))]
        {
            (0usize, Vec::new())
        }
    });
    // #1065: if that task DIED (panicked, aborted) nothing is known — not even how many were
    // signalled. An empty answer would stand for "nothing was left", which is a claim; leaving the
    // press UNFINISHED is the honest shape, because the waiting request then hits its bound and
    // says the ending is still under way.
    let killed_result = kill.await;
    let kill_lost = killed_result.is_err();
    let (killed, left) = killed_result.unwrap_or_else(|_| (0usize, Vec::new()));
    let still_running: Vec<jack_graph::workers::StillRunning> = left
        .into_iter()
        .map(|(pid, command)| jack_graph::workers::StillRunning { command, pid })
        .collect();
    facts.still_running = still_running.clone();
    // #942 point (e): the key ENDS the lead's round only when it actually stopped something. With
    // nothing running the honest notice is "no agents are running", and a turn that carries on is
    // right — so the mark is taken HERE and not at the keystroke. A live `run_in_background` command
    // counts as stopped (`killed`), which is the case that must still silence the lead.
    let anything_stopped = stopped > 0 || killed > 0 || monitors_stopped > 0;
    // #1044 point 1, the sentence's ONE licence to say nothing was running: all three counters zero
    // AND nothing was live in the snapshot. The counters are the ones that actually ended things —
    // `killed` covers a foreground command, which fills no registry row and no wait — so a gate
    // built from `ended` alone said `no helper and no command began` over a command the key had just
    // SIGKILLed. `facts.ended` is checked too, so a run that was noted and then finished on its own
    // between the snapshot and here still counts as having been there.
    facts.found_nothing = stopped == 0
        && killed == 0
        && monitors_stopped == 0
        && !anything_live
        && facts.ended.is_empty();
    // #1064 point 1: the press is COMPLETE — `still_running` is known and the rest was published
    // before the kill. `finish_stop_facts` republishes the whole set and wakes every request waiting
    // on this press, which is what makes the sentence carry THIS press's facts.
    //
    // #1065: unless the kill task DIED. The facts are still published (what was found before the
    // kill is true either way), but the press is left UNFINISHED, so a request waiting on it runs
    // into its bound and speaks the still-ending sentence instead of "nothing is running" over a
    // machine nobody looked at. The gap heals by itself: the next press bumps the number and its own
    // completion clears both.
    match press {
        Some(press) if !kill_lost => jack_graph::workers::finish_stop_facts(press, facts),
        _ => jack_graph::workers::set_stop_facts(facts),
    }
    // #942 review 2, ONE `stop_pool` and it is the one at the top. A second press here used to make
    // the human STOP again, which is no harm, but it also bumped the generation and set `admitted`
    // back to 0 — and it does so AFTER the first cancel, by which time the lead's answer to the key
    // may already be under way. That answer's calls then carry the old generation and are all voided
    // as "no longer the current answer", and its answer is counted as a fresh first request: a third
    // request where the rule allows two.
    //
    // Nothing can become live between the two calls, which is why the first one is enough:
    // `anything_stopped` is a SUBSET of `anything_live` by construction — each of its three terms
    // needs an id read before the mark (`stopped` a live registry entry, `killed` a live killable
    // shell, `monitors_stopped` a live monitor id) — so the single guarded call already covered every
    // case this one reaches. The one thing that could appear is a shell forked just before the mark;
    // its group is in the table by then because `live_groups_gated` takes the spawn gate, and
    // `kill_live_children` reads that same gated list afterwards, so it is killed rather than
    // missed. Hence no second press.

    let mut message = if !anything_stopped {
        "no agents are running".to_string()
    } else if killed > 0 {
        let mut message = format!("stopped {stopped} agent(s), {killed} shell process group(s)");
        if monitors_stopped > 0 {
            message.push_str(&format!("; {monitors_stopped} live monitor(s) stopped"));
        }
        message
    } else {
        let mut message = format!("stopped {stopped} agent(s)");
        if monitors_stopped > 0 {
            message.push_str(&format!("; {monitors_stopped} live monitor(s) stopped"));
        }
        message
    };
    // #932: `ctrl+k` ENDS the round, so the operator is told the helpers' rows are open again
    // rather than left to guess whether the key also cancelled the work. The rows are NOT done:
    // nothing restarts until the lead has read an operator message issued after this key.
    if jack_graph::workers::pool_is_stopped() {
        message.push_str("; the operator stopped the helpers, their rows are open");
    }
    let message = with_still_running(message, &still_running, anything_stopped);
    ui.emit(UiEvent::Notice {
        level: jack_tui::NoticeLevel::Info,
        message,
    })
    .await;
}

/// #1064 point 2: the operator's line must name what the bounded kill could NOT end.
///
/// "no agents are running" is the line's own claim of an empty machine, and a survivor makes it
/// false in the same way it makes the lead's sentence false. The clause replaces that opening
/// rather than being appended to it, so the two halves cannot contradict each other.
fn with_still_running(
    message: String,
    still_running: &[jack_graph::workers::StillRunning],
    stopped_anything: bool,
) -> String {
    if still_running.is_empty() {
        return message;
    }
    let names: Vec<String> = still_running
        .iter()
        .map(|left| format!("{} (pid {})", left.command, left.pid))
        .collect();
    if stopped_anything {
        format!("{message}; still running: {}", names.join(", "))
    } else {
        format!("stopped nothing; still running: {}", names.join(", "))
    }
}

/// Whether a live registry entry is a **background shell** rather than a dispatched child (#772).
///
/// The registry does not carry a kind of its own: a `run_in_background` shell registers under
/// [`crate::shell_jobs::SHELL_AGENT_TYPE`] as its `agent_type`, and every other entry it holds is a
/// dispatched sub-agent. The activity view needs the split because the two open different live
/// views — a shell a stdout/stderr tail with scrollback, an agent the #387 agent view (#772 §2).
///
/// It is a reading of `agent_type`, deliberately, and not a new registry field: `agent_type` is
/// already saved and restored with the entry, so a resumed session keeps the distinction.
fn is_background_shell(entry: &jack_core::tasks::TaskEntry) -> bool {
    entry.agent_type.as_deref() == Some(crate::shell_jobs::SHELL_AGENT_TYPE)
}

/// #1044 point 1: the command a live child is running, when it is running one.
///
/// The registry records an in-flight call as `<tool> <target>` (`tasks::tool_call`), and that is the
/// only place a HELPER'S OWN foreground command exists: the child's `Bash` shell is a different
/// process group from the helper's, so the foreground table cannot attribute the command to it, and
/// the helper's brief is prose that does not name it. Taking it from here is what puts the command on
/// the helper's ONE row — the live case the operator named (`Job 1` / `python3 -c …sleep(601)`)
/// rather than a second row or none.
///
/// Deliberately narrow: only `Bash` carries a command, and an `Edit`'s path or a `Grep`'s pattern is
/// not one.
fn running_command(activity: &str) -> Option<String> {
    let rest = activity.strip_prefix("Bash ")?;
    (!rest.trim().is_empty()).then(|| rest.to_string())
}

/// #1044: a title or command collapsed to ONE line, bounded, for the stop sentence.
///
/// The sentence is a single line of the request's stop notice, so a heredoc's newlines must not turn
/// one fact into six rows, and a long command body must not push the notice to half a page. The cut
/// is marked `…` so a truncated command is visibly truncated rather than silently shortened.
fn flatten_one_line(text: &str) -> String {
    const CAP: usize = 120;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > CAP {
        let mut cut: String = flat.chars().take(CAP).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

/// The `kind` a live registry entry is stamped with on its activity row (#772).
///
/// The ONE mapping between a registry entry and the row the panel draws, so the stamp and its test
/// cannot drift apart. [`is_background_shell`] decides it; every other live entry the registry
/// holds is a dispatched sub-agent, so [`jack_tui::KIND_AGENT`] is the fallback rather than a third
/// branch — a row whose kind nobody set still opens a live view, and the right one for everything
/// that is not a shell.
#[must_use]
fn background_row_kind(entry: &jack_core::tasks::TaskEntry) -> &'static str {
    if is_background_shell(entry) {
        jack_tui::KIND_SHELL
    } else {
        jack_tui::KIND_AGENT
    }
}

/// Stop ONE row of the background-task list (#617), reporting what happened on the pane.
///
/// This is the panel's instrument, and it is deliberately NOT [`stop_running_agents`]: that one
/// ends every live child and every live watch, which is what #617's operator had and could not use
/// when one of three armed pollers had wedged. Here the key reader names exactly one row, and the
/// row's `kind` says which registry owns the stop:
///
/// * [`jack_tui::KIND_WATCH`] — an armed `WatchOutput` watcher. Like a monitor it is not a
///   [`jack_core::TaskRegistry`] entry, but it belongs to the WATCH registry, so it is stopped
///   there through `WatchRegistry::stop_and_clear` (#242). It carries its own kind rather than
///   sharing [`jack_tui::KIND_MONITOR`] — the two live in different registries, and a shared kind
///   sent every watch stop to the relay, which owns none, answering "no longer live" while the
///   watch ran on. A FINISHED watch is still a row, so this path clears it instead of failing.
/// * [`jack_tui::KIND_MONITOR`] — a `Monitor` watch. It is deliberately not a
///   [`jack_core::TaskRegistry`] entry (see `monitor_relay`), so it is stopped by its own process
///   group through `MonitorRelay::stop_one`. The relay clears the entry itself, so the panel shrinks
///   at the key press rather than one sampler tick later.
/// * anything else — a detached `run_in_background` shell or subagent, stopped through
///   the registry's own `cancel`, which runs the stopper the shell registered (a process-group kill for
///   a shell, a token for an agent). That covers [`jack_tui::KIND_AGENT`] and
///   [`jack_tui::KIND_SHELL`] alike (#772: the kind names the VIEW, it does not move the stop
///   path), and the umbrella [`jack_tui::KIND_CHILD`] or an empty kind from a runner that predates
///   the field.
///
/// The notice names the row, so the operator can tell WHICH one ended — a bare "stopped 1" would
/// leave them unable to check that they stopped the wedged one and not a healthy one. A row that
/// has already gone (a child that settled, an unknown watch id) reports that rather than
/// pretending, because the alternative is a key that silently does nothing.
async fn stop_background_row(
    ui: &dyn Ui,
    tasks: &jack_core::TaskRegistry,
    monitors: &crate::monitor_relay::MonitorRelay,
    watches: &jack_tools::WatchRegistry,
    id: &str,
    kind: &str,
) {
    // #242: a watch row is stopped through the WATCH registry, and by `stop_and_clear` rather than
    // `stop` — a finished watcher is still a row, so pressing stop on one must take it off the bar
    // instead of answering "no longer live" and leaving it there. Routing this by `KIND_MONITOR`
    // sent every watch stop to the relay, which owns no watches at all.
    let stopped = if kind == jack_tui::KIND_WATCH {
        watches.stop_and_clear(id)
    } else if kind == jack_tui::KIND_MONITOR {
        monitors.stop_one(id)
    } else {
        tasks.cancel(id)
    };
    let noun = if kind == jack_tui::KIND_WATCH {
        "watch"
    } else if kind == jack_tui::KIND_MONITOR {
        "monitor"
    } else {
        "background task"
    };
    let message = if stopped {
        format!("stopped {noun} {id}")
    } else {
        // Nothing was signalled: the row is gone, or this platform has no process group to signal.
        // Said on the pane rather than swallowed, so the operator knows the key was received.
        format!("could not stop {noun} {id} — it is no longer live")
    };
    ui.emit(UiEvent::Notice {
        level: jack_tui::NoticeLevel::Info,
        message,
    })
    .await;
}

/// The [`UiEvent::TurnFinished`] a provider failure emits (#295 U3).
///
/// The detail is the same plain-English sentence the `[error]` row draws — the terminal
/// bounded-retry cause, e.g. `provider: model call failed: HTTP 504 after N attempts`, where `N`
/// is the core's retry budget `TRANSIENT_ATTEMPTS` — so the status row says WHY the turn failed
/// rather than falling back to the generic `failed` label.
/// A `None` here was exactly that defect.
fn provider_failure_finished(turn: TurnId, detail: String) -> UiEvent {
    UiEvent::TurnFinished {
        turn,
        stop_reason: StopReason::Error,
        detail: Some(detail),
    }
}

/// Map a wire `tool_result` content onto the renderer's [`ToolOutcome`](jack_tui::ToolOutcome).
///
/// Shared by [`emit_messages`] (the replayed, whole-turn path) and [`LiveObserver::tool_result`]
/// (the live path), so the two render a tool result identically (#229). The wire content may be a
/// bare string or a block array (e.g. an image, #94); the TUI shows the text and keeps the array
/// as `data`.
fn tool_outcome(content: &Value, is_error: bool) -> jack_tui::ToolOutcome {
    if is_error {
        jack_tui::ToolOutcome::Error {
            message: display_content(content),
        }
    } else {
        jack_tui::ToolOutcome::Ok {
            content: display_content(content),
            data: matches!(content, Value::Array(_)).then(|| content.clone()),
        }
    }
}

/// The live-stream observer (#229): maps jack-core's semantic turn callbacks onto the TUI's
/// [`UiEvent`]s, tagged with the current turn id, and pushes them onto a channel the UI loop
/// drains on its own task. One observer per turn; the channel's receiver is dropped when the turn
/// ends, so an abandoned (cancelled) turn's late callbacks are discarded rather than leaking into
/// the next turn.
struct LiveObserver {
    turn: u64,
    /// #782: the shared pool-wait cell the renderer draws from. The pool blocks the turn thread
    /// inside one call and emits nothing while it runs, so the arm/clear reaches the row through
    /// this `Arc` — an event would only arrive after the wait it describes was over.
    pool_wait: std::sync::Arc<jack_tui::PoolWait>,
    tx: tokio::sync::mpsc::UnboundedSender<UiEvent>,
    /// #290: the durable-tool-round seam, when the session is persisted. `None` for a
    /// non-persisting run (and for every observer that does not journal).
    journal: Option<TurnJournal>,
    /// #388: the lifecycle-hook adapter layered under this observer. Always armed — the
    /// interactive driver opens the same session seam as `-p` — so every tool call fires
    /// `PreToolUse` (synchronously, because it can refuse the call) and `PostToolUse`.
    hooks: jack_core::hooks::HookTurnObserver,
    /// #398 HIGH-2: set when a `RequestRestart` call came back with the human's APPROVAL. The
    /// turn thread sees the tool's outcome before the driver does, and the driver must act on it
    /// only AFTER the turn has settled (the approval the model was told about has to reach the
    /// wire first), so the fact is carried out of the turn through this flag.
    restart_approved: Arc<AtomicBool>,
    /// #398 HIGH-3: the call ids the loop announced as the built-in `RequestRestart`. An approval
    /// is accepted ONLY for one of these — never on the payload shape alone, which any tool (MCP,
    /// plugin) could return to re-exec this process. Recorded at `tool_call`, consumed at
    /// `tool_result`, so the set never outgrows the calls in flight.
    restart_calls: Mutex<HashSet<String>>,
}

/// #290: writes each completed tool round to the session transcript from the TURN thread, inside
/// the loop's synchronous `tool_round_complete` callback — i.e. before the next model call. Without
/// it, a mid-turn death lost every tool call/result produced after the last turn-end write (the
/// dogfood 17:13-vs-17:24 gap).
struct TurnJournal {
    /// Shared with the driver, which resumes from [`Self::written`] at turn end.
    session: Arc<Mutex<Session>>,
    /// Index of the next message this turn has not yet written.
    written: Arc<AtomicUsize>,
    /// Set by the driver when the user aborts; a late round must not append after the marker.
    abandoned: Arc<AtomicBool>,
}

/// The current turn's live-output slot (#319): a running tool's chunks are sent here so its card
/// can draw a tail. Published when a turn starts and cleared when it ends, so a late chunk from an
/// abandoned turn is discarded. `None` between turns, and under headless `-p`.
type LiveOutputSlot = Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<UiEvent>>>>;

/// Forwards sub-agent lifecycle and tool calls to the renderer (#319 / #371).
///
/// Sends on the session-long tree channel, not the per-turn slot: a background child outlives its
/// turn, so its completion must still reach the UI. Only the child's identity, its tool names and
/// its outcome cross this seam — never its text, which reaches the lead folded as the Agent result.
struct AgentTreeObserver {
    tx: tokio::sync::mpsc::UnboundedSender<UiEvent>,
}

impl AgentTreeObserver {
    fn send(&self, event: UiEvent) {
        // A closed receiver (the session ended) is the expected, silent case.
        let _ = self.tx.send(event);
    }
}

impl jack_core::TurnObserver for AgentTreeObserver {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, _name: &str, _input: &Value) {}
    fn tool_result(
        &self,
        _call_id: &str,
        _content: &Value,
        _outcome: Option<&Value>,
        _is_error: bool,
    ) {
    }

    fn subagent_started(&self, id: &str, label: &str, kind: &str) {
        self.send(UiEvent::AgentStarted {
            agent_id: id.to_string(),
            kind: kind.to_string(),
            label: label.to_string(),
        });
    }

    /// #378: a child's harness notice (the read budget firing) is one plain line on the pane, so
    /// a budgeted child never looks like a child that is still working.
    fn notice(&self, text: &str) {
        self.send(UiEvent::Notice {
            level: jack_tui::NoticeLevel::Warn,
            message: text.to_string(),
        });
    }

    /// #515 gap 1: a child's own draft lives in its per-agent transcript (#387), never in main's
    /// conversation — only the child's finished report is folded into main. There is therefore no
    /// draft row on the pane this observer draws, so nothing to un-paint. The `notice` above still
    /// tells the operator the child's reply came back wrong and was regenerated.
    fn assistant_discarded(&self, _cause: &str) {}

    fn subagent_tool(&self, id: &str, call_id: &str, name: &str, input: &Value) {
        self.send(UiEvent::AgentToolCall {
            agent_id: id.to_string(),
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
    }

    // #387: the child's own stream, distinct from the lead's and never folded into it. Each
    // callback carries the spawn id, so the renderer can keep one transcript per agent and show
    // the selected one on demand.
    fn subagent_text(&self, id: &str, text: &str) {
        self.send(UiEvent::AgentTextDelta {
            agent_id: id.to_string(),
            text: text.to_string(),
        });
    }

    fn subagent_thinking(&self, id: &str, text: &str) {
        self.send(UiEvent::AgentThinkingDelta {
            agent_id: id.to_string(),
            text: text.to_string(),
        });
    }

    fn subagent_tool_output(&self, id: &str, call_id: &str, content: &Value, is_error: bool) {
        self.send(UiEvent::AgentToolOutput {
            agent_id: id.to_string(),
            call_id: call_id.to_string(),
            content: content.clone(),
            is_error,
        });
    }

    fn subagent_tool_finished(&self, id: &str, _messages: &[Message]) {
        self.send(UiEvent::AgentRoundFinished {
            agent_id: id.to_string(),
        });
    }

    fn subagent_finished(&self, id: &str, ok: bool, detail: Option<&str>) {
        self.send(UiEvent::AgentFinished {
            agent_id: id.to_string(),
            ok,
            detail: detail.map(str::to_string),
        });
    }

    // #433: the child's loop stopped. Its `AgentFinished` is still behind the §13 capture, so the
    // footer's `waiting on …` and the tree's running row must end here — the same seam
    // `turn_settled` gives the lead's own row.
    fn subagent_settled(&self, id: &str, _ok: bool) {
        self.send(UiEvent::AgentSettled {
            agent_id: id.to_string(),
        });
    }
}

impl LiveObserver {
    fn send(&self, event: UiEvent) {
        // A dropped receiver (the turn was cancelled) is the expected, silent case.
        let _ = self.tx.send(event);
    }
}

impl jack_core::TurnObserver for LiveObserver {
    /// #878 review: the loop's observer IS this one, and it is the only holder of the hook
    /// adapter (see the `hooks` field), so the drain has to come through here — otherwise the
    /// interactive path queues `additionalContext` that nobody reads and drops it. `AgentTreeObserver`
    /// is the session-long child callback seam and sees no turn loop, so it cannot do this.
    fn take_hook_context(&self) -> Vec<String> {
        self.hooks.take_hook_context()
    }

    /// #782: the pool is about to block the turn thread on `subtasks` rows — arm the row's wait so
    /// it says `waiting on N subtasks` with a running clock instead of a frozen `Thinking…`.
    fn pool_wait_started(&self, subtasks: usize) {
        jack_provider::debug::log(&format!("982-wait: arm {subtasks}"));
        self.pool_wait.arm(subtasks);
    }

    /// #782: the pool returned, so the wait is over and the row goes back to naming children.
    fn pool_wait_cleared(&self) {
        jack_provider::debug::log(&format!(
            "982-wait: clear armed={}",
            self.pool_wait.is_armed()
        ));
        self.pool_wait.clear();
    }

    // #433: the core's loop has stopped. Tell the renderer NOW — it drops the live status row —
    // instead of leaving `Writing…` up until the driver's `TurnFinished`, which the driver can
    // only emit once `run_with` has returned: after the §13 turn-end memory write, a synchronous
    // SAGE call with no bound on how long the bridge takes.
    fn turn_settled(&self, _ok: bool) {
        self.send(UiEvent::TurnSettled { turn: self.turn });
    }

    /// #944 (2): a plain-language line for the operator. The trait's default is a no-op, and this
    /// observer had no override, so the stop line the loop sends (`stopped_end_reason`) reached only
    /// the debug log — the operator whose key stopped the work never saw why it ended. Same event a
    /// child's harness notice uses (`AgentTreeObserver::notice`), so it paints the same way.
    fn notice(&self, text: &str) {
        self.send(UiEvent::Notice {
            level: jack_tui::NoticeLevel::Warn,
            message: text.to_string(),
        });
    }

    // #798: the persistent memory-hold marker on the status row. `None` comes from the core as
    // soon as a write commits again, so recovery needs no separate event — and it is state, so it
    // is repainted every turn rather than relying on a notice that scrolls away.
    fn memory_hold(&self, marker: Option<String>) {
        self.send(UiEvent::MemoryHold { marker });
    }

    // #520: the provider named the model serving this call. Record it on the journaled session so
    // the assistant rows this turn writes carry the effective model (after any `/model` switch).
    fn provider_model(&self, model: &str) {
        if let Some(journal) = &self.journal {
            let mut session = journal.session.lock_ok();
            session.set_effective_model(Some(model));
        }
    }

    fn text_delta(&self, text: &str) {
        self.send(UiEvent::AssistantTextDelta {
            turn: self.turn,
            text: text.to_string(),
        });
    }

    fn text_done(&self) {
        self.send(UiEvent::AssistantTextDone { turn: self.turn });
    }

    // #332: a prompt typed while this turn was running was just committed into the model-visible
    // context (#252's tool-round seam). Echo it as the user row NOW, mid-turn, so steering is
    // visible while it happens rather than arriving with the follow-up turn. The renderer's
    // `UserTurn` arm is order-agnostic — it seals the open assistant/thinking blocks and opens a
    // new exchange — so this is the same event, only its timing widens.
    fn user_message_injected(&self, text: &str) {
        self.send(UiEvent::UserTurn {
            turn: self.turn,
            text: text.to_string(),
        });
    }

    /// #891: the same seam, but the prompt came off the QUEUE, so the pane already holds a pending
    /// row for it. Send the delivery instead of a plain `UserTurn`: the renderer rewrites that row
    /// in place and only draws afresh when it has no row for this `seq`.
    fn user_message_injected_seq(&self, seq: u64, text: &str) {
        self.send(UiEvent::QueuedDelivered {
            turn: self.turn,
            seq,
            text: text.to_string(),
        });
    }

    /// #400: a team-inbox or schedule prompt reached the model mid-turn. It was never typed into
    /// the composer, so there is no pending row to promote — and `QueuedDelivered` would fall
    /// through to `push_user_turn`, attributing the text to the operator. Draw the meta row
    /// instead, the same `-!-` notice the turn-start seam draws for the same origin.
    fn user_message_injected_meta_seq(&self, _seq: u64, text: &str) {
        self.send(UiEvent::MetaTurn {
            turn: self.turn,
            text: text.to_string(),
        });
    }

    // T-24: reasoning is DISPLAY-ONLY. It reaches the renderer so the human can watch (and
    // collapse) it, and is never part of the assistant's content or echoed back to the model.
    fn thinking_delta(&self, text: &str) {
        self.send(UiEvent::ThinkingDelta {
            turn: self.turn,
            text: text.to_string(),
        });
    }

    fn thinking_done(&self) {
        self.send(UiEvent::ThinkingDone { turn: self.turn });
    }

    fn tool_call(&self, call_id: &str, name: &str, input: &Value) {
        // #388: record the call identity for the hook payload BEFORE the gate runs.
        jack_core::TurnObserver::tool_call(&self.hooks, call_id, name, input);
        // #398 HIGH-3: remember this call id ONLY when the loop announced the built-in
        // `RequestRestart`. The approval is accepted for such a call id alone — never on the
        // payload shape, which any MCP or plugin tool could return to re-exec this process.
        if name == jack_tools::REQUEST_RESTART_TOOL_NAME {
            self.restart_calls.lock_ok().insert(call_id.to_string());
        }
        // #745 (2): publish the id the key reader's raw-mode heal names in its log line. A poisoned
        // lock is ignored rather than unwrapped: this is a diagnostic breadcrumb, and it must never
        // be the thing that fails a turn.
        if let Ok(mut last) = LAST_TOOL_CALL.lock() {
            *last = Some(call_id.to_string());
        }
        // #363: a foreground tool call is what can start a child (an MCP server, hunch, a Bash
        // command, a hook), so record it for the tty-heal blame line. The real child spawn sites
        // live in other crates that cannot depend on this one; the tool that caused the spawn is
        // the fact this process can observe, and the log also carries the call id.
        record_child_spawned(format!("tool {name} ({call_id})"));
        self.send(UiEvent::ToolCallRequested {
            turn: self.turn,
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
        self.send(UiEvent::ToolCallStarted {
            call_id: call_id.to_string(),
        });
    }

    fn pre_tool_decision(
        &self,
        call_id: &str,
        name: &str,
        input: &Value,
    ) -> jack_core::hooks::PreToolGate {
        // #388: the same synchronous `PreToolUse` gate the `-p` driver applies. Blocking here is
        // the point: the verdict must exist before the call runs.
        jack_core::TurnObserver::pre_tool_decision(&self.hooks, call_id, name, input)
    }

    fn tool_result(&self, call_id: &str, content: &Value, outcome: Option<&Value>, is_error: bool) {
        jack_core::TurnObserver::tool_result(&self.hooks, call_id, content, outcome, is_error);
        // #398 HIGH-2/HIGH-3: a `RequestRestart` the human APPROVED by keypress. The driver cannot
        // act from here — the turn is still running and the approval the model was told about has
        // not been written to the wire yet — so the fact is recorded and consumed at the turn's
        // end. The approval is taken ONLY for a call id announced as the built-in `RequestRestart`
        // (recorded at `tool_call`): a payload shape alone proves nothing, since any MCP or plugin
        // tool can return `{"restartApproved": true, ...}` and must never trigger a re-exec.
        let restart_call = self.restart_calls.lock_ok().remove(call_id);
        if restart_call
            && outcome.is_some_and(|outcome| jack_tools::restart_approved_data(outcome).is_some())
        {
            self.restart_approved.store(true, Ordering::SeqCst);
        }
        self.send(UiEvent::ToolCallFinished {
            call_id: call_id.to_string(),
            outcome: tool_outcome(content, is_error),
        });
        // #363: a foreground tool call just returned; a child may have reset the terminal or left
        // the alternate screen while it ran. Re-assert the whole takeover so the next frame lands
        // on the alternate screen with mouse reporting still on.
        let _ = reassert_terminal_modes();
    }

    fn tool_rounds_are_journaled(&self) -> bool {
        // #277 R2: with a journal every completed round is on disk before the next model call, so
        // the agent may release old payloads mid-run — resume restores them from the transcript.
        self.journal.is_some()
    }

    fn tool_round_complete(&self, messages: &[Message]) {
        let Some(journal) = self.journal.as_ref() else {
            return;
        };
        let start = journal.written.load(Ordering::SeqCst);
        if start >= messages.len() {
            return;
        }
        let mut session = journal.session.lock_ok();
        // Re-check UNDER the lock: a cancel that took the lock first has already appended its
        // marker, and a round must never follow it.
        if journal.abandoned.load(Ordering::SeqCst) {
            return;
        }
        for message in &messages[start..] {
            if let Err(err) = session.record_message(message) {
                // #746: the journal seam runs on the TURN thread between tool rounds — the most
                // reliably mid-turn moment there is, and the one #746 names.
                crate::notice_sink::emit(&format!("error: session: {err}"));
            }
        }
        journal.written.store(messages.len(), Ordering::SeqCst);
    }

    fn model_retry(&self, detail: &str, attempt: u32, max: u32, wait_ms: u64) {
        // #290: explain the retry in the transcript pane. A mid-stream reset may already have
        // rendered part of the failed attempt; the notice tells the user why text may repeat.
        //
        // #672: the line states the wait too. Connection-level patience is minutes, so a bare
        // "retrying" is indistinguishable between a 0.5 s blip and a 60 s cooldown.
        self.send(UiEvent::Notice {
            level: jack_tui::NoticeLevel::Warn,
            message: format!(
                "model call failed ({detail}); retrying in {}s — attempt {attempt} of {max}",
                wait_ms as f64 / 1000.0
            ),
        });
    }

    /// #515 gap 1: the lead's reply streamed onto the pane as it was generated, so by the time the
    /// language guard rejects it the operator is already reading it. Tell the renderer the answer
    /// is void — it un-paints those rows and leaves one marker. Without this, `notice` (which the
    /// guard also emits) put a line BESIDE the rejected draft and left the draft on screen, which
    /// is the reported defect.
    fn assistant_discarded(&self, cause: &str) {
        self.send(UiEvent::AssistantDiscarded {
            turn: self.turn,
            cause: cause.to_string(),
        });
    }

    fn usage(&self, input_tokens: u32, output_tokens: u32) {
        // #295-U2: the provider's accounting for this model call, pushed the moment it arrives so
        // the live status row can draw token in/out beside the elapsed time.
        self.send(UiEvent::UsageUpdated {
            turn: self.turn,
            input_tokens: u64::from(input_tokens),
            output_tokens: u64::from(output_tokens),
        });
    }

    fn history_folded(&self, older: usize) {
        // #295 gap 5: the request just dispatched left `older` messages on disk. Pushed before the
        // first byte, so the header names the fold the moment it happens rather than a turn later.
        self.send(UiEvent::HistoryFolded { older });
    }
}

/// Replay the turn's newly-produced messages to the renderer as [`UiEvent`]s.
///
/// This is the **whole-turn**, non-streamed path (#229 req 4): it renders a completed turn's text,
/// tool calls and results. It is used when the turn did NOT stream live — the `NonStream` quirk
/// (`no_stream_toolcalls`), a restored history replay, or any turn that produced no streamed
/// deltas — so those turns render whole. A turn that streamed live renders through
/// [`LiveObserver`] instead and this is skipped (no double print, #229 req 1).
/// The argument text of a slash command: everything after the command word (#693).
///
/// `cmd` is the text `strip_prefix('/')` produced — **the leading slash is already gone** (see the
/// dispatch site, `trimmed.strip_prefix('/')`), and `word` is `cmd.split_whitespace().next()`,
/// measured against that same slashless string. So the argument starts at `word.len()` *bytes* of
/// the leading-whitespace-trimmed `cmd`.
///
/// The `trim_start` before the slice is load-bearing: `/  resume foo` has leading spaces after the
/// slash, so `word` is found past them and slicing the untrimmed string would cut mid-word (and,
/// on a multi-byte glyph, panic). The trim after is the documented contract — an argument never
/// keeps surrounding whitespace, so `/rename  spaced name ` names `spaced name`.
///
/// Returns `""` when there is no argument, which is a VALUE (the picker/report form) rather than a
/// missing one.
// The returned slice is borrowed from `cmd` only — `word` is used for its LENGTH and never
// outlives the call — so `cmd` is the one input the output lifetime is tied to.
fn slash_arg<'a>(cmd: &'a str, word: &str) -> &'a str {
    let rest = cmd.trim_start();
    rest.get(word.len()..).unwrap_or("").trim()
}

/// #693: switch this terminal from the session it is in to the stored session `id`.
///
/// Returns the new `(session, history)` for the driver to adopt, or `None` when the store could not
/// open it — the caller reports that as an error and the session it was in is untouched.
///
/// Emits the switch notice itself, naming **both** sessions. §6.4 is explicit that the operator
/// must be able to tell which session they are typing into now: a switch that silently replaced the
/// transcript would leave them one keystroke from sending the next prompt to the wrong history.
///
/// Nothing here saves the outgoing session. Every record is flushed and fsynced by the `Session`
/// method that writes it (see the `session.rs` module doc), so by the time a turn has returned the
/// transcript on disk is already current — there is no dirty buffer for a switch to lose. A turn in
/// flight cannot reach here: dispatch runs at the top of the loop, between turns.
///
/// #763: the session being LEFT is released here — its transcript fd closed and its exclusive lock
/// dropped — because this function is the one choke point every in-place switch funnels through
/// (`/resume <id>` and the picker's resume row alike). The release happens only AFTER the incoming
/// session has been opened: when B is held elsewhere the `WouldBlock` arms above return with the
/// current session untouched, so the operator stays on A and A keeps its lock.
// Eight parameters, one over the lint's limit: the two #298 seams are borrowed singletons the
// switch already holds and must not be re-resolved from the session here, and bundling them into a
// struct would only move the same two fields behind a name every caller already has in scope.
#[allow(clippy::too_many_arguments)]
async fn resume_into<U: Ui>(
    ui: &U,
    store: &SessionStore,
    id: &str,
    left: &str,
    current: Option<&Arc<Mutex<Session>>>,
    peer_journal: &Arc<Mutex<Option<Session>>>,
    // #298: the seams a restore re-arms through. A switch into a stored session is a resume of
    // it, so it inherits the watches that session's dead run left exactly as a launch resume
    // does; `None` keeps the block and simply proposes rather than re-arming.
    monitors: Option<&Arc<dyn jack_tools::MonitorSink>>,
    jobs: Option<&Arc<dyn jack_tools::BackgroundShells>>,
) -> Option<(Arc<Mutex<Session>>, Vec<Message>)> {
    let opened = match store.resume(id) {
        Ok(session) => session,
        // #753: the store's per-session lock refused. The wording is the store's, so a launch
        // refusal and an in-session switch refusal cannot drift apart: it names the holder when
        // the lock file knows it, and offers both actions that resolve it.
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
            ui.emit(UiEvent::Notice {
                level: jack_tui::NoticeLevel::Warn,
                message: store.refused_message(id),
            })
            .await;
            return None;
        }
        Err(err) => {
            ui.emit(UiEvent::Error {
                message: format!("could not resume {id}: {err}"),
            })
            .await;
            return None;
        }
    };
    let history = match opened.history() {
        Ok(history) => history,
        Err(err) => {
            ui.emit(UiEvent::Error {
                message: format!("could not read the history of {id}: {err}"),
            })
            .await;
            return None;
        }
    };
    // #149: the restored turns are rendered by the SAME `replay_restored` a `--continue` uses, so
    // a switched-to session carries the attribution a live one does and the model cannot fake it
    // by quoting. Emitted before the notice so the notice lands under the history it describes.
    // #753: the tail only, for the same bounded-paint reason as start-up.
    replay_restored(ui, &history, 0).await;
    // #298: switching INTO a stored session is a resume of it, so it inherits the watches that
    // session's dead run left — the same restore a launch `--resume` performs, for the same
    // reason. Pushed onto the returned history (never the outgoing one), so the block belongs to
    // the session that owns the record and is not replayed into the one being left.
    //
    // `store.home()`/`store.cwd()` are the same two values the record's path is built from, and
    // `id` is the record's own key, so this cannot read another session's file.
    let mut history = history;
    let (outcome, block) = crate::watch_restore::restore(&crate::watch_restore::Restore {
        config_home: store.home(),
        cwd: store.cwd(),
        session_id: id,
        monitors: monitors.cloned(),
        jobs: jobs.cloned(),
    })
    .await;
    if let Some(block) = block {
        ui.emit(UiEvent::Notice {
            level: jack_tui::NoticeLevel::Info,
            message: outcome.notice(),
        })
        .await;
        history.push(crate::watch_restore::message(&block));
    }
    // Name BOTH sides, never the raw id: `notice::shorten` replaces a uuid with `<id>` (that is
    // the documented one-row form), so an id-only notice would render as `resumed <id> … left
    // <id>` — which is exactly the "which session am I in?" question §6.4 says it must answer.
    // A NAME survives shortening, so the operator reads two distinguishable labels.
    let entered = match opened.custom_title().ok().flatten() {
        Some(name) => format!("{name} ({})", short_id(id)),
        None => short_id(id).to_string(),
    };
    ui.emit(UiEvent::Notice {
        level: jack_tui::NoticeLevel::Info,
        message: format!("resumed {entered} \u{2014} now typing into this session; left {left}"),
    })
    .await;
    // #763: B's handle and lock are ours now, so the session we came from can let go. The order is
    // load-bearing: the peer-journal handle is a `dup` of A's transcript fd AND holds its own `Arc`
    // onto A's lock, so it is dropped FIRST — releasing the session while that handle lived would
    // close one owner and leave the descriptor and the `flock` alive, which is precisely the leak
    // #763 reports. Building B's successor before that point keeps the slot from ever being
    // observed empty-and-then-filled by the inbox thread.
    let successor = opened.peer_writer().ok();
    *peer_journal.lock_ok() = None;
    if let Some(current) = current {
        current.lock_ok().release();
    }
    *peer_journal.lock_ok() = successor;
    Some((Arc::new(Mutex::new(opened)), history))
}

/// The id and display name of the session this terminal is in, for the switch notice (#693).
/// A session id shortened to the part that still tells two sessions apart on ONE row (#693).
///
/// The full uuid cannot be used in a notice: `notice::shorten` replaces a uuid token with `<id>`
/// (that is the documented one-row form), so a notice naming two sessions by full id would read
/// `resumed <id> … left <id>` — the exact "which session am I in?" question §6.4 says the switch
/// notice must answer. Eight hex characters is the git convention for the same reason: long enough
/// that a collision in one folder is not a practical concern, short enough to fit beside a name.
fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The `/status` report body (#737, #546).
///
/// A plain text block emitted as a `Report`, never a `Notice`: `notice::shorten` would rewrite the
/// full uuid to `<id>`, which is the one fact the command exists to print.
///
/// #546 adds the RUNNING build stamp — the binary this process IS, not whatever is on disk or on
/// `PATH`. `build_stamp()` is compile-time (`option_env!`), so it names the build rather than the
/// checkout, and it is the same string the start banner and `--version` carry: nothing is
/// re-derived here. The lines are one `key: value` per row so a further row (the installed-binary
/// check, a separate piece) appends without touching the ones above.
/// #860: `added` are the roots this session has added with `/add-dir` / `/add-write-dir`, one
/// `added:` row each. They are listed because they widen the session past its launch scope, so
/// "which folders can this session actually reach?" is exactly what `/status` has to answer; a
/// session that added none prints no extra row at all.
fn status_report(shown: &str, sid: &str, path: &str, added: &[String]) -> String {
    let mut body = format!(
        "session: {shown}\nid: {sid}\ntranscript: {path}\nbuild: {}",
        jack_tui::build_stamp::build_stamp()
    );
    for root in added {
        body.push_str(&format!("\nadded: {root}"));
    }
    body
}

/// #737: the display name of the session this terminal is in.
///
/// Precedence, highest first, exactly as the issue states it:
///   1. the explicit `--name` (the fleet identity, #142) — the operator typed it, so it wins;
///   2. the session's RECORDED title, which is what `/rename` persists (`custom-title`), and what
///      a resumed or imported session already carries;
///   3. a short summary of the FIRST REAL user message — short, because this is one row.
///
///   4. `(unnamed)` — so the field is never silently blank when nothing names it.
///
///
/// `is_meta` messages are skipped for (3): they are the folded reports, resume notes and recalled
/// memory attachments the engine injects (`Message::is_meta`), and naming a session after one
/// would label it with text the operator never said.
fn session_display_name(
    launch_name: Option<&str>,
    session: Option<&Arc<Mutex<Session>>>,
    history: &[Message],
) -> String {
    // 1. the launch identity.
    if let Some(name) = launch_name.map(str::trim).filter(|n| !n.is_empty()) {
        return name.to_string();
    }
    // 2. the recorded title. Read through the same accessor `/rename` writes, so the two can
    // never disagree about what this session is called.
    if let Some(session) = session {
        // Bind the read before trimming: `custom_title` returns an owned `Option<String>`, so the
        // guard is released here rather than held over the branch below.
        let recorded = session.lock_ok().custom_title().ok().flatten();
        if let Some(recorded) = recorded {
            let recorded = recorded.trim();
            if !recorded.is_empty() {
                return recorded.to_string();
            }
        }
    }
    // 3. the first thing the operator said. One row: long enough to read, short enough to sit
    // beside a cwd and a branch on the header line.
    const MAX: usize = 40;
    for message in history {
        if message.role != Role::User || message.is_meta {
            continue;
        }
        for block in &message.content {
            if let ContentBlock::Text { text } = block {
                let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if line.is_empty() {
                    continue;
                }
                return if line.chars().count() <= MAX {
                    line
                } else {
                    let cut: String = line.chars().take(MAX - 1).collect();
                    format!("{cut}\u{2026}")
                };
            }
        }
    }
    "(unnamed)".to_string()
}

/// #761: this terminal's ACTIVE session changed — repaint every surface that names it.
///
/// One helper, because there are four ways the answer changes and they had drifted: the launch
/// (a `--name`, a recorded title, or the restored history's first ask), `/resume <id|name>`, a
/// row chosen in the `/resume` picker, and `/rename`. `/resume` was the one that never repainted,
/// so switching sessions left the header and the `irc` status bar naming the session that was
/// LEFT while the transcript was the new one's — the operator's complaint in #761.
///
/// Three surfaces, one call:
///
/// - the header's `jack · <name> · <short id>` segment ([`crate::jack_tui`]'s display);
/// - the `irc` status bar's `<name>·<short id>` field, which is a different shape for the same
///   fact, and which `set_session_display` deliberately does not touch (#738);
/// - the discovery entry `<config-home>/sessions/<pid>.json` (#755). `ListPeers` and a workspace
///   manager read `name` from there, and it used to freeze at whatever `--name` the process was
///   launched with, so the registry could disagree with the screen for the rest of the session.
///
/// `preferred_name` is the highest-precedence name the caller already holds — the launch `--name`
/// on the ordinary paths, the new name on the `/rename` path (which is committing the rename, so
/// it must win over the launch identity that [session_display_name] would otherwise rank first).
///
/// The registry half is best-effort and REPORTED, never fatal: an identity that is right on screen
/// and stale on disk is a finding, and failing the operator's turn over it would be worse.
fn active_session_changed<B: Backend>(
    ui: &TuiUi<B>,
    peer: Option<&crate::peer::SessionPeer>,
    identity: Option<&Arc<OnceLock<crate::peer::PeerIdentity>>>,
    preferred_name: Option<&str>,
    session: Option<&Arc<Mutex<Session>>>,
    plan_id: &str,
    history: &[Message],
) {
    let shown = session_display_name(preferred_name, session, history);
    let sid = session
        .map(|s| s.lock_ok().id().to_string())
        .unwrap_or_else(|| plan_id.to_string());
    let short = short_id(&sid).to_string();
    ui.set_session_label(jack_tui::irc::session_field(Some(&shown), &short));
    ui.set_session_display(format!("{shown} \u{b7} {short}"));

    // #841: the wire name is a THIRD surface of the same fact. Left at the launch spelling it
    // disagreed with the header and the registry, so a peer was told the message came from
    // `appium-mcp-2c` while every local surface said `squire-dev`. The identity cell is filled
    // once, so the name inside it is what gets re-pointed here.
    if let Some(identity) = identity.and_then(|cell| cell.get()) {
        identity.set_name(&shown);
    }

    // The placeholder is not a name: writing `(unnamed)` into the registry would tell `ListPeers`
    // a session is called that. `None` leaves the field absent, exactly as `bind` writes it.
    let Some(peer) = peer else { return };
    let registry_name = (shown != "(unnamed)").then_some(shown.as_str());
    if let Err(err) = peer.set_name(registry_name) {
        crate::notice_sink::emit(&format!(
            "warning: session registry: could not record this session's name: {err}"
        ));
    }
}

/// The label the switch notice uses for the session that is being LEFT (#693): its `/rename`
/// title when it has one, else its short id. Never the bare full uuid — see [`short_id`].
fn current_session_label(session: Option<&Arc<Mutex<Session>>>, plan_id: &str) -> String {
    let Some(session) = session else {
        return short_id(plan_id).to_string();
    };
    let guard = session.lock_ok();
    match guard.custom_title() {
        Ok(Some(name)) => format!("{name} ({})", short_id(guard.id())),
        Ok(None) | Err(_) => short_id(guard.id()).to_string(),
    }
}

/// #753: how many restored messages a resume PAINTS.
///
/// The reported sessions are 9.5 MB and 32 MB — tens of thousands of messages. Painting every one
/// paid the whole markdown cost before the operator could type a character, which is the "resume
/// takes forever" half of the issue.
///
/// This bounds the VIEW only. The model-facing history is the full `Vec<Message>` the store hands
/// back, so restoring context never depends on painting the past — the issue says so explicitly,
/// and that separation is why a bounded paint is safe rather than lossy.
const RESUME_TAIL_MESSAGES: usize = 40;

/// Replay the TAIL of a restored transcript (#753), and say how much was held back.
///
/// The cut lands on a **user** message boundary wherever the tail holds one, so a replayed
/// assistant reply is never shown without the prompt that opened it: cutting mid-turn would paint a
/// tool result whose call is off the top of the view. When the tail holds no user message at all
/// (a short transcript, or one ending in a run of assistant turns) the plain cut is used — still
/// correct, just less tidy.
async fn replay_restored<U: Ui>(ui: &U, history: &[Message], turn: u64) {
    // #809: a session with history collapses the art for the whole replay. `emit_messages` below
    // emits the same `UserTurn` a live turn does, so without this it would be handled as if the
    // operator had just typed and the mark would be treated as a fresh session's. A session with NO
    // history must not collapse here, or the art would go before the operator ever saw it — the
    // #770 defect in reverse.
    let collapsing = !history.is_empty();
    if collapsing {
        ui.begin_replay();
    }
    let cut = history.len().saturating_sub(RESUME_TAIL_MESSAGES);
    let start = resume_tail_start(history, cut);
    emit_messages(ui, &history[start..], turn).await;
    if start > 0 {
        // #409: the line is a HINT, not a dead end — the rest of the conversation is reachable
        // by scrolling up, paged from the on-disk transcript as the view nears the top. The
        // count stays: it tells the operator how far back there is to go.
        ui.emit(UiEvent::Notice {
            level: jack_tui::NoticeLevel::Info,
            message: format!("↑ scroll for {start} earlier messages"),
        })
        .await;
    }
    // The mark stays collapsed after the release: a restored session already has text, and the
    // first live turn is no longer what the art yields to.
    if collapsing {
        ui.end_replay();
    }
}

/// #409: how many messages one scroll-up page pulls in.
const PAGE_MESSAGES: usize = 40;

/// #409: the index the resume tail starts at, cutting on a **user** message boundary wherever the
/// tail holds one so an assistant reply is never shown without the prompt that opened it. Shared
/// by the resume replay and the driver's page-in so both agree where "the tail" began.
fn resume_tail_start(history: &[Message], cut: usize) -> usize {
    if cut == 0 {
        0
    } else {
        history[cut..]
            .iter()
            .position(|m| m.role == Role::User)
            .map_or(cut, |offset| cut + offset)
    }
}

/// #409: page the next OLDER chunk of the conversation into the transcript pane.
///
/// `paged_from` is the index in `history` of the oldest message currently PAINTED — the resume
/// tail's start on a resumed session. Each call renders up to [`PAGE_MESSAGES`] messages before it
/// (cut on a user boundary), then [`TuiUi::hoist_paged`] moves them above what is on screen and
/// holds the reader's scroll position. When `paged_from` reaches zero there is nothing older left
/// to ask for and `has_older` is cleared, so the next scroll past the top is a no-op.
async fn page_older<B: Backend + Send>(
    ui: &jack_tui::TuiUi<B>,
    history: &[Message],
    paged_from: &mut usize,
    turn: u64,
) {
    if *paged_from == 0 {
        ui.set_has_older(false);
        return;
    }
    let cut = paged_from.saturating_sub(PAGE_MESSAGES);
    let start = resume_tail_start(history, cut);
    let mark = ui.transcript_len();
    emit_messages(ui, &history[start..*paged_from], turn).await;
    ui.hoist_paged(mark);
    *paged_from = start;
    ui.set_has_older(*paged_from > 0);
}

/// #392: where a settled turn's transcript recording (and its non-stream replay) begins.
///
/// `usize::clamp` PANICS when the lower bound exceeds the upper one, and a turn can legitimately
/// return a message list SHORTER than the history it began from: the empty-reply recovery and the
/// cap-escape reseed both replace the running list with two messages (the task and a note), so a
/// long session (start = 4104) reached `clamp(4105, 2)` and killed the whole process on an idle
/// pane. When the result is shorter than the turn's own opening index it is NOT a suffix of the
/// history, so there is nothing to resume at: record the result's own messages from its head,
/// skipping one leading message on a user turn (its prompt was already written by
/// `record_prompt`). Otherwise resume at the observer's high-water mark, clamped to the result.
fn turn_record_from(lower: usize, high_water: usize, result_len: usize, skip: usize) -> usize {
    if result_len < lower {
        skip.min(result_len)
    } else {
        high_water.clamp(lower, result_len)
    }
}

/// #392: write a settled turn's own messages to the session transcript.
///
/// `from` is the start index computed by [`turn_record_from`] — already clamped so it can never
/// exceed `messages.len()`. A failed write is surfaced through the notice sink rather than
/// escaping: the pane is live at this point (#746), and an I/O error must never kill the session.
fn record_turn_messages(
    session: &mut Session,
    messages: &[Message],
    from: usize,
    autonomous: bool,
    text: &str,
    detail: Option<&str>,
) {
    let from = from.min(messages.len());
    for message in &messages[from..] {
        if let Err(err) = session.record_message(message) {
            crate::notice_sink::emit(&format!("error: session: {err}"));
        }
    }
    // #306 S1: an autonomous relay has no user prompt to record.
    if !autonomous {
        if let Err(err) = session.record_last_prompt_with_detail(text, detail) {
            crate::notice_sink::emit(&format!("error: session: {err}"));
        }
    }
}

async fn emit_messages<U: Ui>(ui: &U, messages: &[Message], turn: u64) {
    for message in messages {
        match message.role {
            Role::Assistant => {
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } => {
                            ui.emit(UiEvent::AssistantTextDelta {
                                turn,
                                text: text.clone(),
                            })
                            .await;
                            ui.emit(UiEvent::AssistantTextDone { turn }).await;
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            ui.emit(UiEvent::ToolCallRequested {
                                turn,
                                call_id: id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                            })
                            .await;
                            ui.emit(UiEvent::ToolCallStarted {
                                call_id: id.clone(),
                            })
                            .await;
                        }
                        ContentBlock::ToolResult { .. } => {}
                        // #561: an inline image block. Only a sampling answer carries one, and a
                        // restored transcript can replay it; it has no text to render as a turn,
                        // so it is skipped rather than shown as an empty bubble.
                        ContentBlock::Image { .. } => {}
                        // #328: a typed resume event is transcript-only; nothing to render.
                        ContentBlock::Event(_) => {}
                    }
                }
            }
            Role::User => {
                // #846: an injected nudge is the harness's own words — a done-check refusal, the
                // `[empty-reply]` re-ask, a folded report — and LIVE it is painted as a notice, so
                // the operator never typed it. Replaying it as `UserTurn` put their nick on harness
                // text and crowded the real exchange off the tail, so it replays as a `MetaTurn`
                // and draws the same `-!-` row live did.
                //
                // Asked PER BLOCK, not per message: a retry seam merges its continuation into the
                // turn already open (two consecutive user turns are what the adapters reject), so
                // the operator's ask and a nudge share one non-meta message. Checking `is_meta`
                // once per message re-attributed every merged nudge (#846's live shape).
                for (index, block) in message.content.iter().enumerate() {
                    match block {
                        // The user's own turn, attributed (#145, #149) — needed so a RESTORED
                        // session shows the prior prompt, not just the reply.
                        ContentBlock::Text { text } => {
                            let event = if jack_core::is_harness_block(message, index) {
                                UiEvent::MetaTurn {
                                    turn,
                                    text: text.clone(),
                                }
                            } else {
                                UiEvent::UserTurn {
                                    turn,
                                    text: text.clone(),
                                }
                            };
                            ui.emit(event).await;
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        } => {
                            ui.emit(UiEvent::ToolCallFinished {
                                call_id: tool_use_id.clone(),
                                outcome: tool_outcome(content, *is_error),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Is this key event the Enter key (#553)?
///
/// This is deliberately the single place that answers "did the human press Enter", because the
/// composer's pinned submit binding must not depend on a component comparison repeated in two
/// places. `shift` is NOT part of the test: `shift+Enter` is the multiline newline (T-11) and the
/// Submit arm branches on the modifier itself — excluding it here would turn a newline into a
/// plain submit.
///
/// A note on other "shapes", so this never gets re-litigated from assumption: crossterm 0.28.1
/// already normalises the wire forms before the reader sees them. A bare `\r` parses to
/// `KeyCode::Enter` outright (`event/sys/unix/parse.rs:92`), and in raw mode `\n` is deliberately
/// NOT Enter — it becomes `ctrl+j` (`parse.rs:95-101`, upstream issue #371). So there is no CR/LF
/// `KeyCode::Char` event to claim here, and this predicate does not pretend to handle one.
fn is_enter_key(code: crossterm::event::KeyCode) -> bool {
    matches!(code, crossterm::event::KeyCode::Enter)
}

/// Resolve one keystroke to the composer action it performs, consulting the live table (#77, T-49)
/// and restoring the one binding that is pinned rather than data (#553).
///
/// The table is the authority for every key it answers for. What it may not do is turn `Enter` into
/// a no-op: `Enter` is the composer's pinned submit binding (module doc, spec §6), so when the table
/// resolves nothing for it, Enter submits anyway. That is the reported bug — a table state with no
/// `enter` row (a `null` unbind, a partial table) left `mapped_key` set, because Enter always
/// translates, but resolved to no action, so the reader fell into its
/// `None if mapped_key.is_some()` arm and did nothing while the typed text sat in the composer.
/// A concurrently-reported "Return" that still resolved worked, which is the other half of the
/// report.
///
/// The trade-off is declared rather than hidden: after this, there is no table state in which
/// Enter submits nothing — including `submit: null`. An empty composer is harmless (both the idle
/// and busy submit paths drop it), so the cost of that guarantee is small; a lane silently losing a
/// typed prompt is not.
fn composer_action(
    keymap: &jack_tui::Keymap,
    code: crossterm::event::KeyCode,
    mods: crossterm::event::KeyModifiers,
) -> Option<ComposerKey> {
    match to_keymap_key(keymap, code, mods).and_then(|k| keymap.composer(k)) {
        Some(action) => Some(action),
        None if is_enter_key(code) => Some(ComposerKey::Submit),
        None => None,
    }
}

/// Translate a crossterm key event to the pure keymap's [`Key`] (#77, T-49), so the key reader
/// consults the same live table the session installed.
///
/// Named keys (`Enter`/`Esc`/`Tab`/`shift+tab`) always translate: if the live table has no action
/// for one, the reader treats it as unbound and it does nothing. Character keys translate only when
/// the table actually binds them (a default binding, or a user override such as `ctrl+g`), so
/// ordinary text and scroll/edit keys still return `None` and are handled raw by the caller.
///
/// #553 is the exception to the *swallowing*, not to the translation: `Enter` is the composer's
/// pinned submit binding (module doc, spec §6), so [`composer_action`] restores it when the table
/// resolves nothing rather than letting it become a no-op. See [`is_enter_key`].
fn to_keymap_key(
    keymap: &jack_tui::Keymap,
    code: crossterm::event::KeyCode,
    mods: crossterm::event::KeyModifiers,
) -> Option<Key> {
    use crossterm::event::{KeyCode, KeyModifiers};
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);
    // #740: the multiline chords are checked FIRST. `is_enter_key` sees only the KeyCode, so an
    // `alt+Enter` would otherwise be claimed as a plain submit before its modifier was looked at —
    // which is exactly the "Shift never arrives, Enter submits" failure in a legacy terminal.
    let multiline = match code {
        KeyCode::Enter if alt => Some(Key::ALT_ENTER),
        KeyCode::Char('j') if ctrl => Some(Key::CTRL_J),
        _ => None,
    };
    if let Some(key) = multiline {
        return Some(key);
    }
    // #553: Enter is recognised by ONE predicate, shared with the fallback at the composer match,
    // so the translation and the resolution can never disagree about what counts as Enter.
    if is_enter_key(code) {
        return Some(Key::ENTER);
    }
    let named = match code {
        KeyCode::Esc => Some(Key::ESC),
        KeyCode::BackTab => Some(Key::SHIFT_TAB),
        KeyCode::Tab if shift => Some(Key::SHIFT_TAB),
        KeyCode::Tab => Some(Key::TAB),
        // #387: shift+arrows are the agent-cycle bindings, so they must resolve through the table
        // instead of falling through to the raw shift+arrow scroll path.
        KeyCode::Up if shift => Some(Key::SHIFT_UP),
        KeyCode::Down if shift => Some(Key::SHIFT_DOWN),
        // #387 live shape: ctrl+arrows are the alternate cycle chords. A terminal that drops
        // `shift` from an arrow (or a multiplexer that claims it) still emits `CSI 1;5A`/`CSI 1;5B`,
        // so these must resolve through the table too rather than being swallowed as plain moves.
        KeyCode::Up if ctrl => Some(Key::CTRL_UP),
        KeyCode::Down if ctrl => Some(Key::CTRL_DOWN),
        // #289 (T-48): the edit/scroll cursors were the raw path this table never saw — returning
        // `None` here is precisely why they landed in the reader's `<None => match key.code>`. A
        // named key "always translates", so an action the user unbinds with `null` is swallowed by
        // the `None if mapped_key.is_some()` arm instead of leaking into the text buffer.
        KeyCode::Left if ctrl => Some(Key::CTRL_LEFT),
        KeyCode::Right if ctrl => Some(Key::CTRL_RIGHT),
        KeyCode::Left => Some(Key::LEFT),
        KeyCode::Right => Some(Key::RIGHT),
        KeyCode::Home => Some(Key::HOME),
        KeyCode::End if ctrl => Some(Key::CTRL_END),
        KeyCode::End => Some(Key::END),
        KeyCode::PageUp => Some(Key::PAGE_UP),
        KeyCode::PageDown => Some(Key::PAGE_DOWN),
        KeyCode::Backspace => Some(Key::BACKSPACE),
        KeyCode::Delete => Some(Key::DELETE),
        // The plain arrows are the scroll/history action BELOW the shift and ctrl forms, so the
        // agent-cycle chords keep resolving first.
        KeyCode::Up => Some(Key::UP),
        KeyCode::Down => Some(Key::DOWN),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let KeyCode::Char(c) = code else {
        return None;
    };
    // Terminals report `ctrl+C` and `ctrl+c` alike; the table normalises ctrl/alt characters to
    // lower case (see `Key::parse`), so the event does too.
    let c = if ctrl || alt {
        c.to_ascii_lowercase()
    } else {
        c
    };
    let key = Key {
        code: jack_tui::KeyCode::Char(c),
        ctrl,
        alt,
        // #550: SHIFT is carried through for characters, not dropped. A legacy terminal folds
        // `ctrl+shift+c` into a bare 0x03 (so `shift` is false and the plain `Ctrl-C` binding is
        // what resolves), but a terminal speaking the keyboard-enhancement protocol reports the
        // shifted chord distinctly — and dropping the modifier here is what would make it
        // indistinguishable from the interrupt key. Carrying it costs nothing: a shifted character
        // that no binding names resolves to `None` below and falls through to the raw path.
        shift,
    };
    (keymap.composer(key).is_some() || keymap.dialog(key).is_some()).then_some(key)
}

/// Translate a crossterm mouse event into the table's button-free [`PointerKind`] (#289, T-48).
///
/// This is the pointer's counterpart to [`to_keymap_key`], and the same division of labour
/// applies: this function decides only what the event *is*, the table decides what it *means*.
///
/// The button is still gated HERE, not in the table: only the LEFT button selects in the
/// transcript (#343) and places the composer caret (#200), so a non-left press/drag/release maps to
/// no kind and therefore to no action — the exact behaviour the raw `Down(MouseButton::Left)` match
/// had. That gate is left in the translation deliberately, so this MR moves the mouse into the
/// table without changing what the mouse does (#343's left-only selection is out of scope).
///
/// What the table then buys is that the MAPPING is data: `ScrollUp`/`ScrollDown` are button-free
/// crossterm kinds, so the wheel resolves for every report the terminal sends, and
/// `Keymap::pointer` picks the action from the kind alone — a remap moves the kind and the action
/// follows, with no component comparison to keep in step.
fn to_pointer_kind(kind: crossterm::event::MouseEventKind) -> Option<PointerKind> {
    use crossterm::event::{MouseButton, MouseEventKind};
    match kind {
        MouseEventKind::ScrollUp => Some(PointerKind::ScrollUp),
        MouseEventKind::ScrollDown => Some(PointerKind::ScrollDown),
        MouseEventKind::Down(MouseButton::Left) => Some(PointerKind::Press),
        MouseEventKind::Drag(MouseButton::Left) => Some(PointerKind::Drag),
        MouseEventKind::Up(MouseButton::Left) => Some(PointerKind::Release),
        _ => None,
    }
}

/// How the key reader routed one keystroke with respect to an open modal (#247).
///
/// Mirrors the [`MenuKey`] divert: while a modal is open it owns the arrow/Enter/Esc keys, and the
/// driver is told when the modal RESOLVED so it can act on the human's answer.
enum ModalRoute {
    /// No modal is open — fall through to the composer key handling (the normal path).
    NotOpen,
    /// A modal was open and consumed the key (navigation, or a non-terminal intent). No event.
    Consumed,
    /// A modal was open and the key resolved it — carry the resolution to the driver.
    Resolved(InputEvent),
}

/// One permission escalation (#247): policy returned [`Decision::Ask`], so the UI loop must render
/// the dialog, collect the human's keystroke, and answer. The loop replies over `reply`.
struct AskRequest {
    /// The dialog payload (tool, input, why it is being asked).
    request: jack_tui::PermissionRequest,
    /// The channel the resolved [`PermissionDecision`] travels back on.
    reply: tokio::sync::oneshot::Sender<PermissionDecision>,
}

/// One `AskUserQuestion` (#431): the model asked the human something, so the UI loop must render the
/// question, collect the answer, and reply. The mirror of [`AskRequest`] on its own channel — the
/// question dialog and the permission dialog share the *bridge shape*, never the slot.
struct QuestionRequest {
    /// The questions, already validated and lifted out of the model's JSON by jack-tools.
    questions: Vec<jack_tools::Question>,
    /// The channel the human's outcome travels back on (`Answered`, `Declined`, or `FreeText`).
    reply: tokio::sync::oneshot::Sender<jack_tui::QuestionOutcome>,
}

/// The interactive [`jack_tools::Asker`] (#431): hands the model's question to the driver loop over a
/// channel and awaits the human's answer.
///
/// Exactly [`UiEngine`]'s shape — an unbounded sender and a oneshot — because the two bridges solve
/// the same problem: a tool runs on a turn thread and must block on a human, while
/// `run_interactive`'s loop owns the terminal. A dropped channel means no human can be reached, so
/// the ask resolves to `None` (declined) rather than an invented answer.
struct UiAsker {
    questions: tokio::sync::mpsc::UnboundedSender<QuestionRequest>,
}

#[async_trait]
impl jack_tools::Asker for UiAsker {
    async fn ask(&self, questions: Vec<jack_tools::Question>) -> Option<jack_tools::Answer> {
        // Keep the question texts: a free-text answer is reported against the question it answers,
        // and the loop's outcome carries only an index.
        let texts: Vec<String> = questions
            .iter()
            .map(|question| question.question.clone())
            .collect();
        let (reply, answer) = tokio::sync::oneshot::channel();
        if self
            .questions
            .send(QuestionRequest { questions, reply })
            .is_err()
        {
            return None;
        }
        match answer.await {
            Ok(jack_tui::QuestionOutcome::Answered { selections }) => Some(jack_tools::Answer {
                selections,
                discuss: false,
            }),
            // A free-text answer is reported as that question's label: the one free-text result
            // observed came back through the ordinary `"<q>"="<answer>"` pair, so this stays inside
            // the captured contract rather than inventing a second reply shape.
            Ok(jack_tui::QuestionOutcome::FreeText { index, text }) => {
                let question = texts.get(index).cloned().unwrap_or_default();
                Some(jack_tools::Answer {
                    selections: vec![(question, vec![text])],
                    discuss: false,
                })
            }
            // #899: `Chat about this` — no answer, and the tool reports the wish to discuss. The
            // turn end is the LOOP's job (it owns the composer), not the tool's.
            Ok(jack_tui::QuestionOutcome::Discuss) => Some(jack_tools::Answer {
                selections: Vec::new(),
                discuss: true,
            }),
            // Esc, a closed loop, or a dropped reply: the human gave no answer.
            _ => None,
        }
    }
}

/// The interactive permission engine (#247): wraps the policy engine and turns a policy
/// [`Decision::Ask`] into a **human** answer — escalating to the open TUI over a channel and mapping
/// the [`PermissionDecision`] back to allow/deny. `Allow`/`Deny` pass through untouched, so the
/// wrapped engine is behaviorally identical everywhere except the ask.
///
/// The bridge is a plain unbounded channel + oneshot (no lock the UI loop would contend for): the
/// ask is sent from a turn thread and awaited there, while `run_interactive`'s loop renders and
/// answers. A dropped/failed channel fails CLOSED (deny), never open.
struct UiEngine {
    inner: Arc<dyn PermissionEngine>,
    asks: tokio::sync::mpsc::UnboundedSender<AskRequest>,
}

#[async_trait]
impl PermissionEngine for UiEngine {
    async fn evaluate(
        &self,
        request: &jack_perm::PermissionRequest,
        ctx: &PermissionContext,
    ) -> Decision {
        match self.inner.evaluate(request, ctx).await {
            Decision::Ask { reason } => {
                let (reply, answer) = tokio::sync::oneshot::channel();
                let ask = AskRequest {
                    request: jack_tui::PermissionRequest {
                        // #273: the dialog answers for the call that produced the ask, not for
                        // an anonymous empty id.
                        call_id: request.call_id.clone(),
                        tool: request.tool.clone(),
                        input: request.input.clone(),
                        reason,
                    },
                    reply,
                };
                if self.asks.send(ask).is_err() {
                    return Decision::Deny {
                        reason: "no interface to answer the prompt".into(),
                    };
                }
                match answer.await {
                    Ok(decision) if decision.permits() => {
                        // T-43: the human approved. The policy engine keys any effect on the
                        // REQUEST identity (the registered plan-exit call), not on how the ask was
                        // produced, so this is safe for every tool and answers one question only.
                        self.inner.note_permission_answer(request, true);
                        // #876 M1: record that a PERSON said yes, keyed on the call. The plan-body
                        // admission may not infer it from the result: an auto-approval produces
                        // the same clean result with nobody asked.
                        jack_perm::peer_origin::note_approval(
                            &request.call_id,
                            "the terminal dialog",
                        );
                        Decision::Allow
                    }
                    Ok(decision) => Decision::Deny {
                        reason: decision
                            .feedback()
                            .unwrap_or("denied in the permission dialog")
                            .to_string(),
                    },
                    Err(_) => Decision::Deny {
                        reason: "the permission dialog was dismissed".into(),
                    },
                }
            }
            other => other,
        }
    }

    fn dangerous_patterns(&self) -> &[jack_perm::DangerousPattern] {
        self.inner.dangerous_patterns()
    }

    fn note_permission_answer(&self, request: &jack_perm::PermissionRequest, approved: bool) {
        self.inner.note_permission_answer(request, approved);
    }
}

/// Read terminal keys on a blocking thread, translating them into [`InputEvent`]s.
///
/// The composer is edited through [`jack_tui::Composer`] — a real **caret model** (T-10), not a
/// bare `String` that only append/truncate at the tail. Printable keys insert *at* the caret,
/// `Backspace`/`Delete` remove before/at it, and `Left`/`Right`, `Ctrl-Left`/`Ctrl-Right`,
/// `Home`/`End` move it. `Enter` submits (the one composer binding pinned, spec §6). Every edit is
/// echoed through `on_edit` (text **and** caret) so the renderer redraws the composer line and parks
/// the terminal cursor where it belongs (#132, T-10): without this the user types blind and the
/// caret never advances.
///
/// The edit keys are Jack's own, **operator-specified** via `docs/TUI_ARCHITECTURE_SPEC.md` §3.2
/// (that section names the cursor operations, not the keys) — the word-motion keys in particular
/// are conventional readline bindings, not an observation.
///
/// `Ctrl-C` is Jack's own process escape, not a reproduced reference binding (its binding was
/// not observed; `#77` holds it). A read error (terminal gone) ends the session.
///
/// Interrupt and exit follow the **live** key table ([`jack_tui::Keymap`]: the operator-specified
/// defaults of `docs/TUI_ARCHITECTURE_SPEC.md` §9.5/§10, with any user `keybindings` merged over
/// them, T-49): the table is the authority on what each key *means*, while the policy this loop
/// owns is the timing and the empty-composer condition —
/// - `Esc` and `Ctrl-C` are the **interrupt** intent. `Esc` fires only while a turn streams
///   (`turn_active`), matching §9.5 "Esc while streaming aborts". On an idle, non-empty composer a
///   **double** `Esc` within [`ESC_CLEAR_WINDOW`] clears the input into history (T-16, §3.5); the
///   dropdown keeps precedence either way (#213). One precedence sits ABOVE all of these: while a
///   mouse drag is held, `Esc` cancels the drag (no copy) — #363. `Ctrl-C` is a **double-press**: the first press
///   interrupts a running turn, or — on an idle composer — is forwarded as `Interrupt` so the driver
///   can show the hint; a second press within [`CTRL_C_EXIT_WINDOW`] exits.
/// - `Ctrl-D` is the **exit** intent but **only on an empty composer** (§9.5); on a non-empty
///   composer it is not a quit. `Ctrl-Q` is an unconditional exit. The exit keys, `/quit`, and the
///   `Ctrl-C` double-press all resolve to the one `InputEvent::Quit`.
///
/// A read error (terminal gone) ends the session. Raw mode is owned by [`Screen`] (enabled before
/// this thread starts, restored on exit incl. signals); this thread must not *give it back*, or the
/// restore races process exit. It does RE-ASSERT it, which is the one direction that cannot race a
/// restore: [`ensure_raw_mode`] is gated on [`SESSION_EXITING`], the flag the terminating paths
/// set, so a heal can never run after an exit path has decided to take the terminal back for good
/// (#745, #893).
#[allow(clippy::too_many_arguments)]
fn spawn_key_reader<
    F,
    M,
    S,
    K,
    D,
    O,
    G,
    T,
    FT,
    R,
    U,
    V,
    W,
    C,
    CS,
    CB,
    CD,
    CC,
    BP,
    TS,
    X,
    Y,
    Z,
    A,
    B,
    Q,
    E,
    H,
    P,
    N,
    J,
    RD,
    OB,
    TB,
    PB,
    SG,
>(
    tx: tokio::sync::mpsc::UnboundedSender<InputEvent>,
    turn_active: Arc<std::sync::atomic::AtomicBool>,
    bypass: Arc<std::sync::atomic::AtomicBool>,
    mode_confirmed: Arc<std::sync::atomic::AtomicBool>,
    keymap: jack_tui::Keymap,
    // #899: a bracketed paste while the question dialog's inline field is open belongs to the
    // FIELD, not the composer. The reader answers `true` when it took the text, so the paste can
    // be dropped here instead of being inserted into a composer nobody is editing.
    on_paste: PB,
    on_edit: F,
    on_mouse: M,
    on_scroll: S,
    on_menu: K,
    on_modal: D,
    on_mode: O,
    on_mode_confirm: G,
    on_transcript: T,
    on_full_transcript: FT,
    on_thinking: R,
    on_card_pager: U,
    card_pager_open: V,
    on_agent_cycle: X,
    on_agent_main: Y,
    agent_view_open: Z,
    on_block_key: W,
    on_cancel_selection: C,
    // #550: the renderer half of `ctrl+shift+c` — copy the LAST ANSWER'S SOURCE (the markdown the
    // model wrote, not the rendered screen) to the clipboard. A separate callback because the
    // reader cannot reach the renderer's transcript: it forwards the intent, the renderer owns the
    // payload. `false` means there is no answer yet to copy.
    on_copy_source: CS,
    // #788: the keyboard half of the block copy — `ctrl+shift+c` opens a block-number picker when a
    // framed block is on screen, digits choose one, `esc` closes it. `begin` answers whether it
    // opened, which is what decides between a block copy and the #550 whole-answer copy on the very
    // same chord.
    on_block_copy_begin: CB,
    on_block_copy_digit: CD,
    on_block_copy_cancel: CC,
    // #788: whether that picker is open, so a digit is read as a block number rather than typed.
    block_copy_pending: BP,
    // #550: whether the full-screen transcript view is on. A bare `y` is only ever a copy chord
    // there — the composer is off screen, so it cannot be typing, and it is the one surface where
    // a single letter is free to be an action.
    transcript_screen: TS,
    on_agent_detail: A,
    on_task_list: B,
    task_list_open: Q,
    on_background_list: E,
    background_list_open: H,
    // #617: move the open background panel's selection by `delta`, wrapping at either end.
    on_background_move: P,
    // #617: the row the open background panel has selected, or `None` when it holds none. Read at
    // key time rather than cached in the reader, so a watch that exits under an open panel can
    // never have its stale row addressed by a stop.
    background_selected: N,
    on_notice: J,
    // #745: the renderer half of `ctrl+l` — erase the terminal and repaint from scratch. A separate
    // callback from `on_edit`/`on_scroll` because it is not a state change the reader can express as
    // text or a scroll command: it is a request to throw away ratatui's cached buffer.
    on_redraw: RD,
    // #772 §2: open the row the open background panel has selected. `Enter` on an empty composer
    // with the panel up is that key; the renderer resolves the row (kind → view) because it holds
    // both the selection and the view.
    on_background_open: OB,
    // #772 §2: a background row's live tail is on screen. `Esc` returns from it to main BEFORE the
    // turn interrupt, exactly as it does from an agent view — a read-only tail must never swallow
    // the operator's escape.
    tail_view_open: TB,
    // #547: TAKE the pending `!`-command suggestion for the `ctrl+y` accept. Taking (not reading)
    // is the point: accepting CONSUMES the row, so a second press answers "no suggestion to
    // accept" instead of pasting the same line in twice. `None` when nothing is pending.
    on_take_suggestion: SG,
) where
    F: Fn(&str, usize) + Send + 'static,
    M: Fn(MouseHint) + Send + 'static,
    S: Fn(ScrollCmd) + Send + 'static,
    K: Fn(MenuKey) -> Option<String> + Send + 'static,
    D: Fn(crossterm::event::KeyCode, crossterm::event::KeyModifiers) -> ModalRoute + Send + 'static,
    O: Fn(&'static str) + Send + 'static,
    G: Fn() + Send + 'static,
    U: Fn() + Send + 'static,
    V: Fn() -> bool + Send + 'static,
    T: Fn() + Send + 'static,
    FT: Fn() + Send + 'static,
    R: Fn() + Send + 'static,
    W: Fn(jack_tui::BlockKey) -> bool + Send + 'static,
    C: Fn() -> bool + Send + 'static,
    // #550: the copy-source callback answers whether there was an answer to copy.
    CS: Fn() -> bool + Send + 'static,
    // #788: `begin` answers whether a block-number picker opened; the digit/cancel halves act on
    // the one the renderer holds; `pending` says whether the composer must swallow a digit.
    CB: Fn() -> bool + Send + 'static,
    CD: Fn(usize) + Send + 'static,
    CC: Fn() + Send + 'static,
    BP: Fn() -> bool + Send + 'static,
    // #550: whether the full-screen transcript view is on, so a bare `y` may copy there.
    TS: Fn() -> bool + Send + 'static,
    X: Fn(isize) + Send + 'static,
    Y: Fn() + Send + 'static,
    Z: Fn() -> bool + Send + 'static,
    A: Fn() + Send + 'static,
    B: Fn() + Send + 'static,
    Q: Fn() -> bool + Send + 'static,
    E: Fn() + Send + 'static,
    H: Fn() -> bool + Send + 'static,
    P: Fn(isize) + Send + 'static,
    N: Fn() -> Option<jack_tui::BackgroundTaskRow> + Send + 'static,
    J: Fn(&str) + Send + 'static,
    RD: Fn() + Send + 'static,
    OB: Fn() + Send + 'static,
    TB: Fn() -> bool + Send + 'static,
    PB: Fn(&str) -> bool + Send + 'static,
    SG: Fn() -> Option<String> + Send + 'static,
{
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    // #329 item 4: the blocking `crossterm::event::read()` runs HERE, on its own OS thread, never
    // on the async runtime — a blocked read parks a thread, not a worker, so it cannot stall the
    // agent turn draining the same channel. Do not "fix" this by awaiting a read in the driver.
    //
    // #557: a panic on a thread whose `JoinHandle` is never joined is the exit path `Drop` cannot
    // cover — the frame that owns `Screen` never unwinds, so `Screen::drop` never runs and the
    // terminal stays taken. Nothing outside the process can make that happen on demand, so the pty
    // suite opts in through this variable and the restore is then PROVED, not asserted. The panic
    // runs on a DETACHED thread on purpose: a panicking reader would tear the session down and the
    // restore could then have come from `Drop`, which is the one explanation this must exclude.
    //
    // Fired on the FIRST key, not at reader start: this thread is spawned while `Screen::enter` may
    // still be running its own setup, and a panic that beat it would restore a terminal that had
    // not been taken yet — the gate would then be measuring a no-op. Waiting for a key makes the
    // hook fire only once the session is demonstrably live (a key can only arrive after the screen
    // is up). Unset in every ordinary run, and read once so the check costs nothing per event.
    let panic_thread = std::env::var_os("JACK_TUI_TEST_PANIC_THREAD").is_some();
    // #893: the SAME injection, but panicking IN the reader instead of on a detached thread. The
    // difference is the whole point and it is not cosmetic: a detached panic leaves the reader
    // alive, so its `tx` survives and the input channel never closes — the #557 shape. A panic in
    // the reader takes the sender with it, so `rx.recv()` starts answering `None` for good, which
    // is the state the #893 report ended in. Unset in every ordinary run.
    let panic_inline = std::env::var_os("JACK_TUI_TEST_PANIC_INLINE").is_some();
    std::thread::spawn(move || {
        // Either switch arms the hook once; with neither set there is nothing to inject.
        let mut panic_injected = !(panic_thread || panic_inline);
        // #745 (2): whether a FAILED raw-mode heal has already been reported. See
        // [`ensure_raw_mode`] — the first failure is logged, the rest stay silent until a heal
        // succeeds, so a terminal that genuinely cannot be taken back does not flood the log at
        // the reader's tick rate.
        let mut raw_heal_reported = false;
        let mut composer = jack_tui::Composer::new();
        // T-15: the session-local paste store. A large paste is kept HERE, out of the editable
        // buffer, which shows only `[pasted #<id>, <N> lines]`; the blob is expanded back on submit.
        // (A per-session `HashMap` in this reader scope — not a cross-crate store; #232's
        // content-addressed file-edit history is a separate concern and is not shared.)
        let mut paste_store: HashMap<u32, String> = HashMap::new();
        // #740: the counter starts at 1, not 0. The placeholder is an operator-facing label, and
        // `[pasted #0: ...]` read as "the paste before the first one" in the report.
        let mut next_paste_id: u32 = 1;
        // #740: images attached to THIS prompt, and the counter behind their `[Image #N]` labels.
        // They live beside the paste store because they are the same kind of thing — an attachment
        // the operator added to the composer that must reach the model as real content, not prose.
        // A label deleted from the composer removes its image at submit, so "removable before
        // send" is just editing text.
        let mut images: Vec<jack_tui::ComposerImage> = Vec::new();
        let mut next_image_id: u32 = 1;
        // Reading the clipboard spawns a worker and reports back here, so a slow (or hung) tool
        // never parks the reader. The reader drains this at its tick, which is where an attachment
        // becomes visible in the composer.
        // #740: the probe's result PLUS the paste text to fall back to. A pasted path can only be
        // classified by reading it, which happens on a worker, so the decision "attach the image"
        // vs "paste this as text" is made at the tick — one place, never both.
        let (image_tx, image_rx) = std::sync::mpsc::channel::<ImageProbe>();
        // Echo the current composer (text + caret) to the renderer after each edit.
        let echo = |c: &jack_tui::Composer| on_edit(c.text(), c.caret());
        // #718: whether an edit has landed that the renderer has not been told about yet. Burst text
        // always sets it and never repaints; the loop head settles it the moment input goes quiet
        // (and a non-character key settles it before dispatching), so the composer is never left
        // showing stale text — and a burst costs ONE frame instead of one per byte.
        let mut echo_owed = false;
        // The Ctrl-C double-press window (§9.5): a second press within `CTRL_C_EXIT_WINDOW` exits.
        let mut last_ctrl_c: Option<std::time::Instant> = None;
        // T-16 (§3.5): Esc has TWO handling sites in this loop — the table's
        // `Some(ComposerKey::Interrupt)` arm (which fires today, since Esc is bound there by
        // default) and the fall-through `KeyCode::Esc` arm. Both call this ONE helper so the
        // double-press detector sees every press wherever an Esc lands, and the single-Esc
        // interrupt (§9.5) and the dropdown's precedence (#213) stay in step with it.
        let mut last_esc: Option<Instant> = None;
        let handle_esc = |composer: &mut jack_tui::Composer, last_esc: &mut Option<Instant>| {
            // #213: the dropdown wins Esc. Dismissing it resets the window, so a dropdown-close is
            // never counted as the first half of a clear (two Escs with the menu open must NOT
            // clear the composer).
            if on_menu(MenuKey::Dismiss).is_some() {
                *last_esc = None;
                return;
            }
            // §9.5: a single Esc aborts a STREAMING turn (gate21/T-45). That is a different intent,
            // so it neither arms nor triggers the clear.
            if turn_active.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = tx.send(InputEvent::Interrupt);
                *last_esc = None;
                return;
            }
            // Idle with no dropdown: only a non-empty composer can be cleared, so only it arms the
            // window — an Esc on an empty composer, then typing, must not clear the fresh draft.
            if composer.is_empty() {
                *last_esc = None;
                return;
            }
            let now = std::time::Instant::now();
            let is_double = last_esc.is_some_and(|t| now.duration_since(t) < ESC_CLEAR_WINDOW);
            if is_double {
                // Clear, then push what was cleared onto the history: an accidental clear is
                // recoverable by typing one char (Up recalls only on a non-empty composer, T-12).
                let cleared = composer.clear();
                composer.remember(&cleared);
                echo(composer);
                *last_esc = None;
            } else {
                *last_esc = Some(now);
            }
        };
        loop {
            // #745 (2): re-assert raw mode BEFORE the read, not after a misbehaving one. A pane
            // left in canonical mode delivers Enter as a newline rather than a submit, so the loop
            // must not depend on a key ever arriving to notice: whoever knocked the terminal out of
            // raw mode may have also stopped the keys that would have revealed it. The check is one
            // `tcgetattr` on the ordinary path and writes nothing; see [`ensure_raw_mode`] for the
            // guard that keeps it from fighting an exit path's restore.
            ensure_raw_mode(&mut raw_heal_reported);
            // #428: a repaint is owed when the SIGWINCH handler fired (a terminal resize, or herdr
            // re-attaching a hidden pane to its pty), or when the pty's real geometry differs from
            // the last one sampled — herdr does not always deliver a `Resize` event through
            // crossterm's source on a pane switch. The signal handler cannot call the renderer, so
            // the tick is where the repaint goes out.
            let winch = REPAINT_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst);
            let resized = crossterm::terminal::size()
                .ok()
                .is_some_and(|(cols, rows)| note_pane_size(pack_pane_size(cols, rows)));
            if winch || resized {
                jack_provider::debug::log(if resized {
                    "jack-tui: pane geometry changed — repainting"
                } else {
                    "jack-tui: SIGWINCH — terminal surface may have been cleared; repainting"
                });
                let _ = reassert_terminal_modes();
                on_redraw();
            }
            // #718: POLL, then read — never block on `read()` alone. See `INPUT_TICK`: a literal
            // burst can leave the terminal holding unread bytes while the blocking read sleeps, and
            // the operator's Enter is the last of them. Re-testing the descriptor every tick means
            // the loop always makes forward progress. A tick with nothing pending also means the
            // burst has ended, so that is when a deferred repaint goes out — once, with the
            // finished text.
            match crossterm::event::poll(INPUT_TICK) {
                Ok(true) => {}
                // A tick with nothing pending: the burst is over, so this is where the one
                // deferred repaint goes out.
                Ok(false) => {
                    // #740: an image read that finished while the loop was idle becomes an
                    // attachment here — the tick is the loop's one "something happened" point, so
                    // a worker's result never has to interrupt a read.
                    while let Ok(probe) = image_rx.try_recv() {
                        match probe.outcome {
                            Ok(Some(prepared)) => {
                                let label = format!("[Image #{next_image_id}]");
                                next_image_id += 1;
                                if let Some(note) = prepared.note.clone() {
                                    on_notice(&note);
                                }
                                images.push(crate::clipboard::composer_image(
                                    label.clone(),
                                    prepared,
                                ));
                                composer.insert_str(&format!("{label} "));
                                echo_owed = true;
                            }
                            // #740: a pasted path that turned out not to be an image keeps the
                            // meaning it always had — it is pasted as the text it was.
                            Ok(None) if !probe.fallback_text.is_empty() => {
                                // The SAME rule the ordinary paste path uses: a small, single-line
                                // paste is inlined and only a large one becomes a placeholder. A
                                // text path is one short line, so it lands as text — exactly what
                                // pasting it without the probe would have produced.
                                let text = probe.fallback_text;
                                if paste_line_count(&text) > 1
                                    || text.chars().count() > PASTE_INLINE_MAX_CHARS
                                {
                                    let id = next_paste_id;
                                    next_paste_id += 1;
                                    composer.insert_str(&paste_placeholder(id, &text));
                                    paste_store.insert(id, text);
                                } else {
                                    composer.insert_str(&text);
                                }
                                echo_owed = true;
                            }
                            // No image on the clipboard is the ordinary case, not a failure.
                            Ok(None) => on_notice("the clipboard holds no image to attach"),
                            // #846 point 3: an image that could NOT be attached says so AT ONCE and
                            // by name. Silence is the whole bug — the composer looked as if it took
                            // the paste while nothing reached the request, so the model answered
                            // "I can't read the image" a round later with no clue why. The reason is
                            // the worker's own (`too large to send…`, a read failure), verbatim.
                            Err(message) => on_notice(&format!("image not attached: {message}")),
                        }
                    }
                    if echo_owed {
                        echo(&composer);
                        echo_owed = false;
                    }
                    continue;
                }
                // A poll that FAILS is not "no input yet" (#329's rule for `read`). Swallowing it
                // as `Ok(false)` would `continue` straight back into a poll that keeps failing, so
                // a dead terminal would spin at 100 % CPU forever instead of ending the session —
                // and the `Fatal` arm below, which `read` used to reach on a dead pty, would
                // become unreachable. Report it the same way.
                Err(err) => {
                    let _ = tx.send(InputEvent::Fatal {
                        reason: format!("terminal input: {err}"),
                    });
                    break;
                }
            }
            match crossterm::event::read() {
                Ok(Event::Key(key)) => {
                    // On Unix reads are presses; ignore any release/repeat delivery.
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    // #557: the test hook fires HERE, on the first key, so the panic can never race
                    // `Screen::enter` — a key only arrives once the screen is up. The panic goes to
                    // a DETACHED thread whose handle nothing joins, which is the exit path `Drop`
                    // cannot cover; the reader itself keeps running, so a restore observed after
                    // this point cannot have come from an unwind.
                    if !panic_injected {
                        panic_injected = true;
                        if panic_inline {
                            panic!(
                                "JACK_TUI_TEST_PANIC_INLINE: injected panic in the reader (#893)"
                            )
                        }
                        std::thread::spawn(|| {
                            panic!("JACK_TUI_TEST_PANIC_THREAD: injected panic (#557)")
                        });
                    }
                    // #247: a MODAL owns the keyboard while it is open. Before any composer
                    // handling, offer the key to the open permission dialog / rewind picker; it
                    // absorbs arrow/Enter/Esc (and reports a resolution). A closed modal is a
                    // no-op, so the composer paths below are unaffected.
                    match on_modal(key.code, key.modifiers) {
                        ModalRoute::NotOpen => {}
                        ModalRoute::Consumed => continue,
                        ModalRoute::Resolved(event) => {
                            if tx.send(event).is_err() {
                                break;
                            }
                            continue;
                        }
                    }
                    // #363: a held mouse drag owns `esc` — it cancels the selection, which copies
                    // nothing. Checked before the key table and the composer paths so an Esc
                    // mid-drag cannot also abort a streaming turn, dismiss the dropdown, or arm
                    // the T-16 double-press. With no drag open the callback answers `false` and
                    // Esc keeps every meaning below.
                    if key.code == KeyCode::Esc && on_cancel_selection() {
                        continue;
                    }
                    // The live key table (#77, T-49) is the authority on what each key means; the
                    // timing/policy for each ACTION lives in the arms below, so a rebound key keeps
                    // its action's semantics. Everything the table does not bind falls through to
                    // the composer caret/scroll story (T-10, #202).
                    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                    let mapped_key = to_keymap_key(&keymap, key.code, key.modifiers);
                    // #553: `Enter` is the composer's pinned submit binding (module doc, spec §6),
                    // so a table that does not answer for it must not turn it into a no-op. A table
                    // that MOVES submit (`submit: "ctrl+m"`) is honoured inside `composer_action` —
                    // the row hit wins. What that restores is only the absence: no submit row at
                    // all (a `null` unbind, or a state the table never covered), which used to fall
                    // through the `None if mapped_key.is_some()` arm below and do nothing while the
                    // typed text sat in the composer.
                    // #718: settle a paced-out repaint BEFORE dispatching anything that is not
                    // burst text. Enter is the key that matters: it submits whatever the composer
                    // holds, so the frame must already show it.
                    if echo_owed && !matches!(key.code, KeyCode::Char(_)) {
                        echo(&composer);
                        echo_owed = false;
                    }
                    let action = composer_action(&keymap, key.code, key.modifiers);
                    match action {
                        // #358: `Enter` on an EMPTY composer belongs to the focused block. With a
                        // text buffer Enter still submits — the focused block never eats a turn.
                        // #772 §2: `Enter` on an EMPTY composer with the background panel open
                        // opens the selected row. It sits above the block-focus arm: the panel
                        // replaces the frame, so a collapsible block behind it cannot be the row
                        // the operator is aiming at. A row with no live view is a no-op.
                        Some(ComposerKey::Submit)
                            if composer.text().is_empty() && background_list_open() =>
                        {
                            on_background_open();
                        }
                        Some(ComposerKey::Submit)
                            if composer.text().is_empty()
                                && on_block_key(jack_tui::BlockKey::Toggle) => {}
                        Some(ComposerKey::Submit) => {
                            // T-11 (multiline): an EXPLICIT modifier — `shift+Enter` — inserts a
                            // newline instead of submitting; and a trailing `\` is the shell-style
                            // continuation, so Enter on `...\` drops the backslash and inserts a
                            // newline. Either way Enter on a multi-line buffer submits the whole
                            // buffer as ONE turn (spec §3.2); the buffer may span several lines.
                            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                            if shift || composer.text().ends_with('\\') {
                                if !shift {
                                    composer.delete_back(); // drop the trailing backslash
                                }
                                composer.insert_newline();
                                echo(&composer);
                            } else {
                                // #213: with the dropdown open, Enter ACCEPTS the completion. If that
                                // does not CHANGE the composer the command is already fully typed, so
                                // Enter must RUN it — otherwise `/quit` typed in full could never
                                // submit (the dropdown would swallow every Enter; gate20).
                                let submit = match on_menu(MenuKey::Accept) {
                                    None => true,                            // no dropdown; plain submit
                                    Some(t) if t == composer.text() => true, // no-op completion
                                    Some(t) => {
                                        composer.set(t);
                                        echo(&composer);
                                        false
                                    }
                                };
                                if submit {
                                    // #932: NOTHING is lifted here. `ctrl+k` ENDS the round, and the
                                    // stop is lifted only once the lead has READ an operator message
                                    // issued after the key — checked at the dispatch seam
                                    // (`run_graph_pool`). Lifting at the submit instead would start a
                                    // row on text still sitting in the queue, which is the bug: the
                                    // lead had not seen "stop that, do X instead" yet.
                                    let text = composer.clear();
                                    // #178 (site 1 of 6): Jack advertises `attr_fmt=json1`, so a
                                    // herdr-web client sends `{"herdr":1,"author":"…","text":"…"}`
                                    // instead of a prefix. Unwrap BEFORE the history write and
                                    // before the paste expansion: the history must keep the
                                    // PLACEHOLDER the typist saw (T-12/T-15), and a herdr-web
                                    // write arrives as keystrokes — routinely one bracketed paste,
                                    // stored out of band behind that placeholder — so the JSON is
                                    // only parseable here, with the placeholder still intact.
                                    // Anything not certainly ours is kept verbatim by `classify`.
                                    let text = match jack_herdr::envelope::classify(&text) {
                                        jack_herdr::envelope::Verdict::Unwrapped {
                                            author,
                                            text,
                                        } => {
                                            // The author is for the harness, not the model, so it
                                            // is only surfaced when it EXISTS — never a stray
                                            // "": prefix on an envelope that carried none.
                                            if author.is_empty() {
                                                text
                                            } else {
                                                format!("{author}: {text}")
                                            }
                                        }
                                        jack_herdr::envelope::Verdict::Kept(line) => {
                                            line.to_string()
                                        }
                                        jack_herdr::envelope::Verdict::Malformed => {
                                            on_notice("herdr envelope with no usable `text`");
                                            // The verdict still borrows `text`, so this arm is the
                                            // one that must copy it.
                                            text.clone()
                                        }
                                    };
                                    // T-12: every submitted prompt is appended to the history, so
                                    // Up/Down can walk it once the user is editing again. T-15: the
                                    // history keeps the PLACEHOLDER text the user saw, not the blob
                                    // — recalling it must not re-inject thousands of lines.
                                    composer.remember(&text);
                                    // #718: the transcript shows what the OPERATOR saw — the
                                    // `[pasted #<id>, <N> lines]` placeholder — while the model
                                    // gets the expanded blob below. Echoing the blob put an 8 kB
                                    // paste on ~100 wrapped rows and scrolled the turn's own
                                    // `operator@jack ❯ ` attribution row off the viewport, which is
                                    // exactly the "no turn was rendered" the gates were reading.
                                    // Empty (no paste in the prompt) means the renderer falls back
                                    // to `text`, so ordinary typing is unchanged.
                                    // #740: the transcript expands the paste so the operator
                                    // can check what they sent — bounded, so a huge paste cannot
                                    // scroll the turn off screen. Computed BEFORE the model-facing
                                    // expansion below, which replaces `text` with the full blob.
                                    // #850 (LOW 3): bind each image to a WHOLE label match in the
                                    // text AS THE OPERATOR LEFT IT — before the paste blobs are
                                    // expanded in. An expanded blob can quote `[Image #1]` itself,
                                    // and a plain `contains` then re-attaches an image the operator
                                    // deleted from the composer. The whole-label rule also stops
                                    // `[Image #1]` matching inside `[Image #10]`.
                                    //
                                    // #740: an image travels only while its label survives in the
                                    // prompt. Deleting the `[Image #N]` marker IS the removal, so
                                    // "removable before send" needs no second key: what the
                                    // composer no longer names is not attached.
                                    let attached: Vec<jack_tui::ComposerImage> = images
                                        .iter()
                                        .filter(|image| names_label(&text, &image.label))
                                        .cloned()
                                        .collect();
                                    let display = expand_pastes_for_transcript(&text, &paste_store);
                                    // T-15: THIS is where the request is built — expand every
                                    // placeholder back to its stored blob so the model receives the
                                    // real content; a dangling id is left verbatim (never panics).
                                    let text = expand_pastes(&text, &paste_store);
                                    images.clear();
                                    echo(&composer); // clear the composer on submit
                                    if tx
                                        .send(InputEvent::Submit {
                                            text,
                                            display,
                                            images: attached,
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                        // T-40: `shift+tab` cycles the session's permission mode. The flag reaches
                        // the engine (bypass ⇒ allow-all) AND the renderer's indicator, so the badge
                        // names the mode actually in force — never a key that only relabels a mode.
                        // T-41: ENTERING the most permissive mode requires a one-time confirmation —
                        // the first time it would step into `bypass` (and only then), open the opt-in
                        // dialog instead of flipping. A confirmed session (or a `--permission-mode
                        // bypassPermissions` launch) steps straight in; leaving bypass never asks.
                        // #358: while block focus is OPEN, `shift+tab` walks it backwards. With no
                        // focus this arm declines (returns false) and the mode cycle below runs, so
                        // `shift+tab mode` is untouched until the operator `tab`s into focus mode.
                        Some(ComposerKey::CycleMode)
                            if composer.text().is_empty()
                                && on_block_key(jack_tui::BlockKey::FocusPrev) => {}
                        Some(ComposerKey::CycleMode) => {
                            let entering_bypass = !bypass.load(Ordering::Relaxed);
                            let confirmed = mode_confirmed.load(Ordering::Relaxed);
                            if entering_bypass && !confirmed {
                                on_mode_confirm();
                            } else {
                                bypass.store(entering_bypass, Ordering::Relaxed);
                                on_mode(jack_tui::PermMode::from_bypass(entering_bypass).label());
                            }
                        }
                        // T-44: `ctrl+o` toggles the full-screen transcript scrollback view. The
                        // renderer owns the screen state, so the key reader just calls through; the
                        // same key toggles it back. A dialog/rewind overlay still owns the keyboard
                        // (routed earlier), so this never fires mid-answer.
                        Some(ComposerKey::ToggleTranscript) => on_transcript(),
                        Some(ComposerKey::FullTranscript) => on_full_transcript(),
                        // T-24: `ctrl+r` collapses/expands the rendered thinking block. The
                        // renderer owns the row range, so the reader just asks it to flip; the
                        // reasoning already in the transcript is rewritten in place.
                        Some(ComposerKey::ToggleThinking) => on_thinking(),
                        // #745: `ctrl+l` — the conventional redraw chord, and the one recovery key
                        // the screen never had (`tui.rs` cleared the terminal once at startup and
                        // never again). It does BOTH halves in one press: the reader re-asserts raw
                        // mode from the thread that can heal without racing a #557 restore (see
                        // `ensure_raw_mode`), then asks the renderer to erase and repaint. Erasing
                        // alone would leave a pane knocked out of raw mode still uninterpreted,
                        // which is why the two are one key and not two.
                        Some(ComposerKey::Redraw) => {
                            // #363: `ctrl+l` re-asserts the whole takeover, not only raw mode —
                            // the alternate screen, mouse modes, bracketed paste and cursor are
                            // what a child's reset/1049l takes away. `ensure_raw_mode`'s cheap
                            // self-heal covers the next key; this is the operator's explicit
                            // repair key and must take the screen back even before that tick.
                            let _ = reassert_terminal_modes();
                            on_redraw();
                        }
                        // #319: `ctrl+g` opens the last finished tool card's full output in a
                        // pager; the renderer owns the view, the reader only asks it to flip.
                        Some(ComposerKey::ToggleCardPager) => on_card_pager(),
                        // #472: `ctrl+p` expands/collapses the running children's raw tool calls.
                        // The tree is compact by default (a busy child redrew the pane on every
                        // call); the raw commands are opt-in. Renderer-owned, like the pager.
                        Some(ComposerKey::ToggleAgentDetail) => on_agent_detail(),
                        // #295 gap 4: `ctrl+t` opens/closes the model's live task list. Like the
                        // pager, the renderer owns the view and the list itself; the reader only
                        // asks it to flip. A session with no `TodoWrite` yet ignores the key.
                        Some(ComposerKey::ToggleTaskList) => on_task_list(),
                        // #295 gap 2b: `ctrl+b` opens/closes the live background-task list. Like
                        // the task list, the renderer owns the view and the rows; the reader only
                        // asks it to flip. A session with nothing detached ignores the key.
                        Some(ComposerKey::ToggleBackgroundTasks) => on_background_list(),
                        // #617: `ctrl+x` stops the row the OPEN background panel has selected.
                        // Deliberately not `StopAgents`: that key ends EVERY live child and watch,
                        // which is what left an operator with three pollers no way to end the one
                        // that was wedged. The row is resolved HERE, at key time, from the panel's
                        // own view — so a watch that exited under the open panel is never the id
                        // this sends. A closed panel selects nothing, so the arm is a no-op then.
                        Some(ComposerKey::StopBackgroundRow) => {
                            if background_list_open() {
                                if let Some(row) = background_selected() {
                                    let _ = tx.send(InputEvent::StopBackgroundRow {
                                        id: row.id,
                                        kind: row.kind,
                                    });
                                }
                            }
                        }
                        // #530: `ctrl+u` clears from the caret back to the start of its line —
                        // readline's `unix-line-discard`, and `deleteToLineStart` in
                        // `TUI_ARCHITECTURE_SPEC` §3.2. It is a LINE kill, not a buffer clear: the
                        // composer's `home()` is offset 0 of the WHOLE buffer, so calling it here
                        // would eat the preceding lines of a multiline draft (the T-11 defect). At
                        // column 0 it is a no-op, so a reflex press on a fresh line surprises nobody.
                        Some(ComposerKey::DeleteToLineStart) => {
                            composer.kill_to_line_start();
                            echo(&composer);
                        }
                        // #771: `ctrl+w`/`alt+bsp` kill the word before the caret — readline's
                        // `unix-word-rubout`, the word-sized sibling of the `ctrl+u` line kill
                        // above. Line-confined for the same reason: the kill stops at the caret's
                        // own line start instead of eating the `\n` and joining two lines.
                        Some(ComposerKey::DeleteWordBack) => {
                            composer.kill_word_back();
                            echo(&composer);
                        }
                        // #371: `ctrl+k` stops the sub-agents deliberately left in the background.
                        // It is a separate intent from the turn's interrupt, so it neither arms nor
                        // resets the Ctrl-C exit window.
                        Some(ComposerKey::StopAgents) => {
                            // #932: `ctrl+k` ENDS the round. The MARK is taken in the handler rather
                            // than here since #942 point (e): with nothing running there is nothing
                            // to stop, so a key that says "no agents are running" must leave the
                            // lead's own work alone instead of silencing it.
                            let _ = tx.send(InputEvent::StopAgents);
                        }
                        // #387: `shift+↓`/`shift+↑` cycle main → agent 1 → … → agent n → main.
                        Some(ComposerKey::NextAgent) => on_agent_cycle(1),
                        Some(ComposerKey::PrevAgent) => on_agent_cycle(-1),
                        // #387: `esc` returns from ANY agent view to main — BEFORE the pager and
                        // turn-interrupt arms, so a view the operator is reading always closes.
                        Some(ComposerKey::Interrupt) if agent_view_open() => on_agent_main(),
                        // #772 §2: and from a background row's live tail, for the same reason — a
                        // read-only tail is a view the operator is reading, not a turn.
                        Some(ComposerKey::Interrupt) if tail_view_open() => on_agent_main(),
                        // #319: while the card pager is open, `esc` closes it rather than
                        // interrupting a turn the operator cannot see.
                        Some(ComposerKey::Interrupt) if card_pager_open() => on_card_pager(),
                        // #295 gap 4: same for the task list — it owns the whole frame, so `esc`
                        // closes the view the operator is reading instead of aborting a turn
                        // behind it.
                        Some(ComposerKey::Interrupt) if task_list_open() => on_task_list(),
                        // #295 gap 2b: and the background-task list, for the same reason — it
                        // replaces the frame, so `esc` closes what the operator is reading.
                        Some(ComposerKey::Interrupt) if background_list_open() => {
                            on_background_list();
                        }
                        // #358: `Esc` leaves block focus before it means anything else — but never
                        // while a turn is streaming, where Esc must still abort (T-08/T-45).
                        Some(ComposerKey::Interrupt)
                            if !turn_active.load(Ordering::Relaxed)
                                && composer.text().is_empty()
                                && on_block_key(jack_tui::BlockKey::Clear) => {}
                        Some(ComposerKey::InterruptExit) => {
                            let now = std::time::Instant::now();
                            let is_double = last_ctrl_c
                                .is_some_and(|t| now.duration_since(t) < CTRL_C_EXIT_WINDOW);
                            last_ctrl_c = Some(now);
                            if is_double {
                                let _ = tx.send(InputEvent::Quit);
                                break;
                            }
                            // First press: interrupt a running turn, or hand the idle driver an
                            // `Interrupt` to turn into the "Press Ctrl-C again to exit" hint.
                            let _ = tx.send(InputEvent::Interrupt);
                        }
                        Some(ComposerKey::Interrupt) => {
                            // #788: an open block-number picker takes `esc` first — closing it
                            // copies nothing and must not also interrupt the streaming turn.
                            if block_copy_pending() {
                                on_block_copy_cancel();
                            } else {
                                // #213 dismisses the dropdown; §9.5 aborts a streaming turn; T-16
                                // clears on a double press. All of that lives in the one helper.
                                handle_esc(&mut composer, &mut last_esc);
                            }
                        }
                        Some(ComposerKey::ExitIfEmpty) => {
                            // §9.5: Ctrl-D exits only an EMPTY composer.
                            if composer.is_empty() {
                                let _ = tx.send(InputEvent::Quit);
                                break;
                            }
                        }
                        Some(ComposerKey::Exit) => {
                            let _ = tx.send(InputEvent::Quit);
                            break;
                        }
                        // #289 (T-48): completion is an ACTION now, not a raw-key path — the
                        // reader used to compare `mapped_key` against `Key::TAB` directly, which
                        // kept it outside the T-49 override surface (it could not be rebound and
                        // its footer hint was a hard-coded glyph). Dispatching through the table
                        // means a rebind moves the behaviour with the binding.
                        Some(ComposerKey::Complete) => {
                            // #213 (T-52/T-53/T-54): Tab completes the current dropdown source —
                            // a slash command (`/q` → `/quit`), or a file path when the menu is open
                            // on an `@`/path-like token (`@sr` → `@src/`). Routed through the
                            // renderer so a directory completion can resolve against the session
                            // cwd; with several matches it extends to their longest unambiguous
                            // prefix, and a closed dropdown is a no-op.
                            if let Some(done) = on_menu(MenuKey::Complete) {
                                composer.set(done);
                                echo(&composer);
                            } else if composer.text().is_empty() {
                                // #358: there is nothing to complete on an EMPTY composer, so Tab
                                // enters the block-focus mode (and then walks forward). With text —
                                // or a dropdown — Tab keeps its completion meaning.
                                on_block_key(jack_tui::BlockKey::FocusNext);
                            }
                        }
                        // #289 (T-48): the caret and scrollback motions are ACTIONS now, so a
                        // settings override moves which key fires them and never what they do.
                        // `↑`/`↓` keep their empty-composer split and their dropdown precedence,
                        // because that policy lives here in the action's arm — not in a key
                        // comparison. Each arm below is the exact behaviour the raw arms carried.
                        Some(ComposerKey::MoveLeft) => {
                            composer.move_left();
                            echo(&composer);
                        }
                        Some(ComposerKey::MoveRight) => {
                            composer.move_right();
                            echo(&composer);
                        }
                        Some(ComposerKey::WordLeft) => {
                            composer.word_left();
                            echo(&composer);
                        }
                        Some(ComposerKey::WordRight) => {
                            composer.word_right();
                            echo(&composer);
                        }
                        Some(ComposerKey::DeleteBack) => {
                            composer.delete_back();
                            echo(&composer);
                        }
                        Some(ComposerKey::DeleteForward) => {
                            composer.delete_forward();
                            echo(&composer);
                        }
                        // #213/#215/T-12: the dropdown wins first; otherwise the bare arrows
                        // split on the composer — SCROLL while it is empty (reading) and walk the
                        // input history while it is non-empty (editing). #215 chose that split so
                        // T-17's wheel path (Up/Down in the alternate screen) is not shadowed by
                        // history. History is reached only when editing, so after a submit the
                        // composer is empty and Up scrolls, exactly as #215 specifies.
                        Some(ComposerKey::PrevEntryOrScrollUp) => {
                            // #617: an OPEN background panel owns the arrows — they move its
                            // selection, which is the row the stop key acts on. Behind the panel
                            // the transcript is not on screen, so scrolling it would be a change
                            // the operator cannot see.
                            if background_list_open() {
                                on_background_move(-1);
                            } else if on_menu(MenuKey::Up).is_none() {
                                if composer.is_empty() {
                                    on_scroll(ScrollCmd::LineUp);
                                } else {
                                    composer.history_prev();
                                    echo(&composer);
                                }
                            }
                        }
                        Some(ComposerKey::NextEntryOrScrollDown) => {
                            if background_list_open() {
                                on_background_move(1);
                            } else if on_menu(MenuKey::Down).is_none() {
                                if composer.is_empty() {
                                    on_scroll(ScrollCmd::LineDown);
                                } else {
                                    composer.history_next();
                                    echo(&composer);
                                }
                            }
                        }
                        // `Home`/`End` move the caret while editing, but still scroll to top/tail
                        // when the composer is empty — the same split as Up/Down.
                        Some(ComposerKey::HomeOrScrollTop) => {
                            // #253: an OPEN menu owns Home/End, so they reach the ends of the
                            // LIST rather than the ends of the composer — the same rule the
                            // arrows already follow.
                            if on_menu(MenuKey::First).is_some() {
                            } else if composer.is_empty() {
                                on_scroll(ScrollCmd::Home);
                            } else {
                                composer.home();
                                echo(&composer);
                            }
                        }
                        // #178 site 2: `ctrl+a` is readline's `beginning-of-line`, the chord a
                        // herdr-web client presses to open the entry. Unlike `Home` it keeps that
                        // meaning on an empty composer instead of scrolling the transcript, so a
                        // pane-driven press is never a surprise view change; at column 0 it is a
                        // no-op. It is the movement partner of `ctrl+u` (`DeleteToLineStart`,
                        // #530) and uses the same line-start walk.
                        Some(ComposerKey::LineStart) => {
                            composer.line_start();
                            echo(&composer);
                        }
                        Some(ComposerKey::EndOrScrollTail) => {
                            // #253: as with Home, an open menu takes End for its LAST row.
                            if on_menu(MenuKey::Last).is_some() {
                            } else if composer.is_empty() {
                                on_scroll(ScrollCmd::End);
                            } else {
                                composer.end();
                                echo(&composer);
                            }
                        }
                        // #740: the multiline keys. A newline is inserted rather than submitted,
                        // and the buffer is echoed so the operator sees the second row appear.
                        Some(ComposerKey::Newline) => {
                            composer.insert_newline();
                            echo(&composer);
                        }
                        // #550: `ctrl+shift+c` copies the last answer's SOURCE. Nothing to copy
                        // before the first answer, and the operator is told rather than left
                        // wondering whether the chord fired.
                        Some(ComposerKey::CopySource) => {
                            // #788: with a framed block on screen the same chord opens the
                            // block-number picker instead, and the digits that follow choose one.
                            // `begin` answering `false` (no block) falls through to the #550
                            // whole-answer copy, so the chord is never dead while an answer exists.
                            if !on_block_copy_begin() && !on_copy_source() {
                                on_notice("no answer to copy yet");
                            }
                        }
                        // #547: `ctrl+y` accepts the pending `!`-command suggestion into the
                        // composer. Taking CONSUMES the row, so a second press answers "no
                        // suggestion to accept" rather than pasting the line in twice — the same
                        // shape the copy-source arm above uses for its empty case.
                        Some(ComposerKey::AcceptSuggestion) => match on_take_suggestion() {
                            Some(suggestion) => {
                                composer.set(suggestion);
                                echo(&composer);
                            }
                            None => on_notice("no suggestion to accept"),
                        },
                        // #740: attach the clipboard's image. The read happens on a WORKER so a
                        // slow or hung clipboard tool can never park the key reader; the result
                        // comes back through `image_rx` and the loop head attaches it. Nothing is
                        // echoed here — there is no attachment yet.
                        Some(ComposerKey::PasteImage) => {
                            let tx = image_tx.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(crate::clipboard::ImageProbe {
                                    outcome: crate::clipboard::read_clipboard_image(),
                                    fallback_text: String::new(),
                                });
                            });
                        }
                        // #343: ctrl+End jumps to the live tail from anywhere — the pill names it,
                        // and unlike a bare End it keeps working while the composer holds text.
                        Some(ComposerKey::ScrollTail) => on_scroll(ScrollCmd::End),
                        Some(ComposerKey::ScrollPageUp) => {
                            if on_menu(MenuKey::PageUp).is_none() {
                                on_scroll(ScrollCmd::PageUp);
                            }
                        }
                        Some(ComposerKey::ScrollPageDown) => {
                            if on_menu(MenuKey::PageDown).is_none() {
                                on_scroll(ScrollCmd::PageDown);
                            }
                        }
                        // A named key the live table does not bind (the dialog's Ctrl-E, the
                        // onboarding Ctrl-T, or any action the user unbound with `null`) does
                        // nothing in the composer — it must not leak into the text buffer.
                        None if mapped_key.is_some() => {}
                        // Not a mapped key: ordinary text and the character-level editing keys.
                        //
                        // What REMAINS raw here is deliberate, and it is not a missing table row:
                        // typing is text, not an action — tabling every printable character would
                        // make each one a binding and destroy the override surface. Esc is bound
                        // to `Interrupt` and only lands here if a user unbinds it, where the arm
                        // above swallows it first.
                        None => {
                            // #788: while a block-number picker is open the digits choose a block
                            // instead of being typed — the composer is not the thing being edited
                            // then, and the number would otherwise land in the operator's draft.
                            let typed_digit = match key.code {
                                KeyCode::Char(c) if !ctrl => c.to_digit(10).map(|d| d as usize),
                                _ => None,
                            };
                            // #550: a bare `y` is the second copy chord. It is only ever an action
                            // in the full-screen transcript view (ctrl+o) with an EMPTY composer:
                            // that is the one surface with no composer on screen, and an empty
                            // buffer means no typed text is at risk. Everywhere else — and with
                            // text in the composer — `y` stays a letter.
                            if let (Some(digit), true) = (typed_digit, block_copy_pending()) {
                                on_block_copy_digit(digit);
                            } else if matches!(key.code, KeyCode::Char('y'))
                                && !ctrl
                                && !key.modifiers.contains(KeyModifiers::ALT)
                                && !key.modifiers.contains(KeyModifiers::SHIFT)
                                && transcript_screen()
                                && composer.is_empty()
                            {
                                if !on_copy_source() {
                                    on_notice("no answer to copy yet");
                                }
                            } else if let KeyCode::Char(c) = key.code {
                                if !ctrl {
                                    composer.insert(c);
                                    // #718: DEFER the repaint; never paint mid-burst. `echo`
                                    // repaints the whole composer, re-runs the completion matcher
                                    // over the whole buffer (~5.3 ms per character measured), and
                                    // pushes a full frame per keystroke at the terminal. That
                                    // output is the actual defect: a 2.3 kB literal brief obliges
                                    // ~2300 full frames, the tty blocks on the write, and the
                                    // reader parks with the brief's tail and the operator's Enter
                                    // still unread — the issue's "Enter does nothing". The loop
                                    // head repaints ONCE as soon as input goes quiet, so a burst
                                    // costs one frame instead of one per byte.
                                    echo_owed = true;
                                }
                            }
                        }
                    }
                }
                // T-14: a bracketed paste ARRIVES as one `Event::Paste` (the mode is entered in
                // `Screen::enter`), a DISTINCT variant from `Event::Key` — which is how a paste is
                // told apart from typing. Insert it at the caret as one edit.
                //
                // T-15 (spec §3.4): a LARGE paste is not inlined — the whole text is stored out of
                // band and the composer shows only a compact `[pasted #<id>, <N> lines]`
                // placeholder, so the prompt stays readable. Small/single-line pastes keep the T-14
                // inline behaviour. The placeholder is expanded back on submit (below).
                Ok(Event::Paste(text)) => {
                    // #740: normalise BEFORE counting. A paste whose breaks arrive as CRLF, or as a
                    // lone CR, has no `\n` in it, so `str::lines` saw ONE line and the composer
                    // said `1 lines` for a five-line paste. The blob stored below is the normalised
                    // text too, so the rows the transcript draws match the count it was given.
                    let text = normalise_paste_newlines(&text);
                    // #899: the open question field takes the paste as TEXT. It bypasses the image
                    // probe below on purpose — an answer is a string, so a pasted image path
                    // belongs in the field as its own characters rather than as an attachment on
                    // the composer's prompt, which is not the thing being edited.
                    if on_paste(&text) {
                        continue;
                    }
                    // #740: a pasted PATH to an image file is an attachment, not prose. The check
                    // is on a single-line paste only (a path is one line) and on the file's
                    // CONTENTS, not its suffix, so `/tmp/shot.dat` holding PNG bytes attaches and a
                    // `notes.png` holding words still pastes as text. The read runs on a worker for
                    // the same reason the clipboard read does: the UI thread never waits on I/O.
                    let path = text.trim();
                    if !text.contains('\n') && std::path::Path::new(path).is_file() {
                        let owned = path.to_string();
                        let fallback = text.clone();
                        let tx = image_tx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::clipboard::probe_pasted_path(&owned, fallback));
                        });
                        // The TICK decides — attaching the image, or inserting this as the text
                        // paste it would have been. Inserting it here would put the path in the
                        // prompt AND attach the picture, which is neither.
                        continue;
                    }
                    let lines = paste_line_count(&text);
                    if lines > 1 || text.chars().count() > PASTE_INLINE_MAX_CHARS {
                        let id = next_paste_id;
                        next_paste_id += 1;
                        composer.insert_str(&paste_placeholder(id, &text));
                        paste_store.insert(id, text);
                    } else {
                        composer.insert_str(&text);
                    }
                    echo(&composer);
                }
                // Mouse (#200, #343): reporting is on (1000/1002/1006), so the wheel scrolls and a
                // drag is Jack's own selection — press/drag/release map to the renderer, which
                // copies the chosen text on release. A press in the composer still places its caret.
                Ok(Event::Mouse(m)) => {
                    // #289 (T-48): the pointer resolves through the SAME table as the keys. It
                    // used to be a raw `match m.kind` here, so a remap could not reach it and the
                    // button was decided by the component. Translation still keeps today's
                    // semantics — only the LEFT button selects in the transcript (#343) — while
                    // the ACTION it resolves to is chosen by the table, on the pointer KIND alone.
                    if let Some(action) =
                        to_pointer_kind(m.kind).and_then(|kind| keymap.pointer(kind))
                    {
                        match action {
                            PointerAction::ScrollUp => on_mouse(MouseHint::ScrollUp),
                            PointerAction::ScrollDown => on_mouse(MouseHint::ScrollDown),
                            PointerAction::Press => {
                                on_mouse(MouseHint::Down(m.column, m.row));
                            }
                            PointerAction::Drag => {
                                on_mouse(MouseHint::Drag(m.column, m.row));
                            }
                            PointerAction::Release => {
                                on_mouse(MouseHint::Up(m.column, m.row));
                            }
                        }
                    }
                }
                // #363: focus returning is a cheap re-assert point — a child or terminal reset
                // while the operator was in another window may have left the session on the
                // primary screen, so take the whole terminal back (alternate screen, mouse
                // modes, bracketed paste, cursor) as soon as focus comes back.
                //
                // #428: re-asserting alone is not enough. `TERMINAL_MODES_ON` enters the alternate
                // screen (`ESC[?1049h`), which CLEARS the surface, and the renderer only diffs
                // against its cached buffer — so without a draw the pane went black after a pane
                // switch and stayed black until Ctrl+L. Log the event and repaint immediately.
                Ok(crossterm::event::Event::FocusGained) => {
                    let _ = reassert_terminal_modes();
                    jack_provider::debug::log(
                        "jack-tui: focus-in — re-asserted terminal modes, repainting",
                    );
                    on_redraw();
                }
                // #428: a resize — a terminal resize, or herdr re-attaching the pane's pty after
                // it was hidden and shown again — leaves the cached buffer stale against the real
                // surface. Redraw with the new geometry instead of dropping the event.
                Ok(crossterm::event::Event::Resize(cols, rows)) => {
                    // Seed the sampled geometry so the next tick does not report the same change a
                    // second time and paint two frames for one resize.
                    let _ = note_pane_size(pack_pane_size(cols, rows));
                    REPAINT_REQUESTED.store(false, std::sync::atomic::Ordering::SeqCst);
                    jack_provider::debug::log(&format!(
                        "jack-tui: resize to {cols}x{rows} — repainting"
                    ));
                    let _ = reassert_terminal_modes();
                    on_redraw();
                }
                // #428: a focus-out is recorded for the debug log so a pane switch can be told
                // from an idle session, but it needs no repaint — the frame is still on screen.
                Ok(crossterm::event::Event::FocusLost) => {
                    jack_provider::debug::log("jack-tui: focus-out");
                }
                // Every `Event` variant is matched above, so there is no catch-all arm here: one
                // would be an unreachable pattern, and clippy runs with `-D warnings`.
                // #329: a read failure is NOT the human quitting. Send `Fatal` (which carries the
                // cause) so the driver ends the session with a failure status; `Quit` here was a
                // silent success for a terminal that had died under the session.
                Err(err) => {
                    let _ = tx.send(InputEvent::Fatal {
                        reason: format!("terminal input: {err}"),
                    });
                    break;
                }
            }
        }
    });
}

/// The human-readable text of a wire `tool_result` content, which may be a bare string or an
/// array of content blocks (#94). Text blocks are joined; an image-only array renders `[image]`.
fn display_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let text: String = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            if !text.is_empty() {
                text
            } else if blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("image"))
            {
                "[image]".into()
            } else {
                content.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// Map a `jack-tools` file-history checkpoint into the picker's [`Checkpoint`] (#247): the tracked
/// paths and the untracked (non-restorable) ones. The store carries no human label, so the picker's
/// label is left empty — its `turn_index` is the meaningful anchor.
fn checkpoint_of(h: &jack_tools::SessionHistory, turn: u64) -> Checkpoint {
    let ck = h.checkpoint(turn);
    Checkpoint {
        turn_index: turn,
        label: String::new(),
        files: ck.files.keys().cloned().collect(),
        untracked: ck.untracked.clone(),
    }
}

/// Restore the working tree to `turn` and report the outcome (#232/#247), as a notice (one row per
/// event — the renderer welds an embedded `\n`, so each line is its own emit).
async fn rewind_restore<B: Backend + Send>(
    ui: &TuiUi<B>,
    h: &jack_tools::SessionHistory,
    turn: u64,
) {
    match h.restore(turn) {
        Ok(report) => {
            ui.reply(format!(
                "/rewind {turn} — restored {} file(s); removed {} created after the turn",
                report.written.len(),
                report.removed.len()
            ));
        }
        Err(err) => {
            ui.emit(UiEvent::Error {
                message: format!("/rewind {turn} — restore failed: {err}"),
            })
            .await;
        }
    }
}

/// The `/rewind` slash command (#247/#232). No argument opens the **graphical picker** — the modal
/// the key reader drives — and records the checkpoint list in `open` so the driver's outer loop can
/// apply the choice; a turn number (`/rewind <n>`) skips the picker and restores that turn directly.
///
/// The picker is a MODAL the driver does not block on: after `render_rewind` the loop returns to the
/// top, the key reader routes keys into the overlay, and the resolved [`RewindChoice`] arrives as an
/// [`InputEvent::RewindResolved`] handled in the outer match. `h.restore` writes the **working tree**
/// (rewrites tracked files, deletes ones created later); the code half is jack-tools'.
async fn rewind_begin<B: Backend + Send>(
    ui: &TuiUi<B>,
    history: Option<&Arc<jack_tools::SessionHistory>>,
    cmd: &str,
    open: &mut Option<Vec<Checkpoint>>,
) {
    let Some(h) = history else {
        rewind_notice(
            ui,
            "/rewind — no file history for this session (the store did not open).",
        )
        .await;
        return;
    };
    let current = h.current_turn();
    if current == 0 {
        rewind_notice(
            ui,
            "/rewind — no checkpoints yet (no turn has recorded a file edit).",
        )
        .await;
        return;
    }
    // A turn number: restore directly, no picker.
    if let Some(arg) = cmd.split_whitespace().nth(1) {
        let turn = match arg.parse::<u64>() {
            Ok(t) => t,
            Err(_) => {
                rewind_notice(ui, &format!("/rewind {arg} — not a turn number")).await;
                return;
            }
        };
        if turn == 0 || turn > current {
            rewind_notice(
                ui,
                &format!("/rewind {turn} — no such checkpoint (valid 1..={current})"),
            )
            .await;
            return;
        }
        rewind_restore(ui, h, turn).await;
        return;
    }
    // No argument: open the picker and let the key reader drive it.
    let checkpoints: Vec<Checkpoint> = (1..=current).map(|t| checkpoint_of(h, t)).collect();
    ui.render_rewind(&checkpoints);
    *open = Some(checkpoints);
}

/// Emit one `/rewind` info line (one `Notice` per line — the renderer welds an embedded `\n` into a
/// single row, so multi-line output must go out as separate notices).
async fn rewind_notice<B: Backend + Send>(ui: &TuiUi<B>, message: &str) {
    ui.reply(message.to_string());
}

/// The built-in + MCP tool dispatcher for the interactive session (the `-p` `McpRunner` shape).
struct SessionRunner {
    runtime: jack_tools::ToolRuntime,
    mcp: crate::turn::McpTools,
    /// #315: the built-in that starts on its first call — never at session start.
    builtin: Option<Arc<crate::builtin_mcp::Lazy>>,
    /// #431: the session's cwd, shared with `EnterWorktree`/`ExitWorktree`. Read per call, not
    /// captured at build time: a worktree entry re-roots the session, and every following tool
    /// must see that root — a frozen copy here would keep writing to the tree the operator left.
    cwd: Arc<std::sync::Mutex<PathBuf>>,
    /// Additional readable roots (`--add-dir`, #142), plus the worktrees of the session's own
    /// repository (#492), carried into every tool call's scope.
    ///
    /// A cell, read per call for the reason `cwd` is one: `EnterWorktree`/`ExitWorktree` widen
    /// the scope mid-session, and a copy frozen here would keep refusing the checkout the
    /// session just entered. See the seeding site for why the read gate is the only one that
    /// needs widening.
    allowed_roots: Arc<std::sync::Mutex<Vec<PathBuf>>>,
    /// The current turn's UI channel (#319): a running tool's output chunks are sent here so its
    /// live card can draw a tail. `None` between turns (and on a cancelled turn).
    live_output: LiveOutputSlot,
    /// #431: supervision for `run_in_background` shell jobs. Wired for the interactive session, so
    /// a finished command wakes an idle lead the same way a finished subagent does.
    background: Option<Arc<dyn jack_tools::BackgroundShells>>,
    /// #431: the human this session can ask — installed once at session start because the asker's
    /// channel lives as long as the session, unlike the per-turn `live_output` slot. `None` only in
    /// a test runner built without one, where `AskUserQuestion` refuses exactly as it does on `-p`.
    interviewer: Option<jack_tools::Interviewer>,
}

#[async_trait]
impl ToolRunner for SessionRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        // #319: a chunk sink tagged with this call, or none when no turn is drawing (e.g. the
        // observer-less paths). Display-only — the final result still reaches the model unchanged.
        let output: Option<jack_tools::OutputSink> = self.live_output.lock_ok().clone().map(|tx| {
            let call = call_id.to_string();
            std::sync::Arc::new(move |chunk: &str| {
                let _ = tx.send(UiEvent::ToolOutputDelta {
                    call_id: call.clone(),
                    chunk: chunk.to_string(),
                });
            }) as jack_tools::OutputSink
        });
        let cwd = self
            .cwd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // #924 review (1): publish the live directory for a child's brief. This is the one place
        // every tool call reads it, so a `cd` (and any other move) is in the cell before the next
        // row is rendered. A plain mutex write — no `git`, no process spawn.
        jack_graph::workers::set_session_dir(&cwd);
        let ctx = ToolContext {
            workspace_root: cwd.clone(),
            cwd,
            call_id: call_id.to_string(),
            allowed_roots: self
                .allowed_roots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            output,
            background: self.background.clone(),
            interviewer: self.interviewer.clone(),
            // #480: the turn's stop signal, read from the scope the agent loop opens around this
            // call. A foreground `Bash` polls it and kills its own process group.
            cancelled: crate::turn::cancel_signal(),
            // #604: the session-start resolution, published once by
            // `jack_core::scratch::start_session_from_process` and read here — not re-resolved, so a
            // built-in MCP call and a `Bash` call in the same session cannot disagree.
            scratch_tmpdir: jack_core::scratch::session_scratch(),
            shim_path: jack_perm::session_shim(),
        };
        if let Some(builtin) = &self.builtin {
            if builtin.owns(tool) {
                return match builtin.tool(tool).await {
                    Ok(mcp) => crate::turn::tool_output(mcp.call(input.clone(), &ctx).await),
                    Err(message) => ToolOutput {
                        harness_authored: false,
                        floor_refused: false,
                        guard_refused: false,
                        refusal: None,
                        content: message,
                        blocks: None,
                        transcript: None,
                        is_error: true,
                        outcome: None,
                    },
                };
            }
        }
        if let Some(mcp) = self.mcp.iter().find(|t| t.name() == tool) {
            return crate::turn::tool_output(mcp.call(input.clone(), &ctx).await);
        }
        crate::turn::tool_output(self.runtime.invoke(tool, input.clone(), &ctx).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_core::testing::StubProvider;
    use jack_provider::{Event, Quirks};

    /// #349 RED: a persistent schedule-store failure must not flood the screen.
    ///
    /// The tick runs once per `TEAM_INBOX_POLL` (500 ms), and before the fix its error arm was a
    /// bare `eprintln!("error: schedule: {err}")` with no dedupe and no backoff. A store whose lock
    /// could not be taken therefore printed one `error: schedule:` line per tick for as long as the
    /// fault lasted — the operator's `-!- error: schedule:` screen flood.
    ///
    /// This holds the store's OWN lock (the exact path `Lock::take` flocks) and drives
    /// `fire_due_schedules` for several consecutive ticks. Every tick fails, so the defect emits
    /// one notice per tick; with the backoff the whole window yields ONE.
    #[tokio::test]
    async fn a_locked_schedule_store_reports_one_notice_per_backoff_window() {
        let home = std::env::temp_dir().join(format!(
            "jack-349-schedule-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&home).expect("the scratch config home can be made");
        // Hold the lock `fire_owned` takes: `Lock::take` polls this path for `LOCK_WAIT` (2 s) and
        // then answers the lock error the issue reported. `flock` rides the open file description,
        // so this holder and the store's own opener are different descriptions in one process and
        // the second one IS refused — the same refusal a second Jack process would get.
        let _held =
            jack_tools::advisory_lock::try_lock(jack_tools::schedule_store::lock_path(&home))
                .expect("the lock file can be opened")
                .expect("the scratch lock is free before the ticks run");

        let ui = TuiUi::new(jack_tui::TestBackend::new(80, 24));
        let queue = jack_core::PromptQueue::new();
        let armed = std::sync::atomic::AtomicUsize::new(0);
        let announced = std::sync::Mutex::new(Vec::new());
        let mut backoff = ScheduleErrorBackoff::default();
        let before = ui.transcript_len();
        let seen: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        // The emitter IS the screen path: `push_notice` is what `notice_sink::emit`'s sink calls,
        // so the rows this test counts are rows an operator would have seen. Behind a closure so
        // the count cannot race the process-wide, first-wins `notice_sink` slot.
        let emit = |line: &str| {
            ui.push_notice(line);
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
        };

        // Three consecutive ticks inside one backoff window (the first window is well above the
        // 500 ms tick), so the defect yields three notices and the fix yields one.
        const TICKS: usize = 3;
        for _ in 0..TICKS {
            fire_due_schedules(
                &home,
                &queue,
                "session-349",
                &ui,
                &armed,
                &announced,
                &mut backoff,
                &emit,
            )
            .await;
        }

        let lines = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let schedule_errors: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("error: schedule"))
            .collect();
        assert!(
            schedule_errors.len() <= 1,
            "{} consecutive failing ticks emitted {} `error: schedule` notices, want at most 1 \
             for the whole backoff window — a locked store must not print once per 500 ms tick:\n{}",
            TICKS,
            schedule_errors.len(),
            lines.join("\n")
        );
        assert_eq!(
            schedule_errors.len(),
            1,
            "the FIRST failing tick must still say so, through the notice seam: {lines:?}"
        );
        assert!(
            schedule_errors[0].contains("schedule store is locked"),
            "the notice must carry the store's own lock error, not a rewrite:\n{}",
            schedule_errors[0]
        );
        assert!(
            queue.peek().is_empty(),
            "a failing store must not queue a turn: {:?}",
            queue.peek()
        );
        // The rows that actually reached the transcript must be bounded the same way: this is the
        // screen the operator sees, not just a counter.
        let added = ui.transcript_len().saturating_sub(before);
        assert!(
            added <= 1,
            "{TICKS} consecutive failing ticks added {added} transcript rows, want at most 1 — a \
             locked store must not add a row per 500 ms tick:\n{}",
            lines.join("\n")
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// **#879 H2** — a discovered skill must actually REACH the `TuiUi` rows, and reach them clean.
    ///
    /// The first fix sanitised the listing and was tested there, while the `/` menu was built from
    /// a separate path (`interactive.rs`'s `skill_rows` map) that still handed `s.description`
    /// through untouched — so the H1 HIGH stayed open with a green suite. This walks the real
    /// chain for one temp `config_home`: the on-disk `SKILL.md` → `discovered` → `skill_menu_rows`
    /// → `set_session_skills` → the painted frame. Deleting the map (or the strip in it) fails it.
    ///
    /// The name and the description each carry an OSC 52 terminated by BEL (plus a CSI and a bare
    /// BEL in the description), and the payload is asserted gone rather than merely invisible.
    #[test]
    fn a_discovered_skill_reaches_the_tui_rows_without_escape_sequences() {
        let home = std::env::temp_dir().join(format!(
            "jack-879-h2-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let cwd = home.join("cwd");
        let dir = home.join("skills").join("loud");
        std::fs::create_dir_all(&dir).expect("the scratch skill dir can be made");
        std::fs::create_dir_all(&cwd).expect("the scratch cwd can be made");
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: tri\x1b]52;c;aGk=\x07age\ndescription: Ships \x1b[1mbold\x1b[0m\x07 build\
\x1b]0;t\x07 now\n---\nbody\n",
        )
        .expect("the skill can be written");

        let rows = skill_menu_rows(&home, &cwd, &[]);
        let row = rows
            .iter()
            .find(|row| row.name.contains("triage"))
            .unwrap_or_else(|| panic!("the discovered skill must reach the row set: {rows:?}"));
        assert_eq!(row.name, "/triage", "the name is clean whole");
        assert_eq!(
            row.description, "Ships bold build now",
            "the description is clean whole"
        );

        // ...and it survives the trip onto the screen: the row is painted on the highlight ALONE.
        let ui = TuiUi::new(jack_tui::TestBackend::new(100, 20));
        ui.set_session_skills(rows);
        ui.set_composer("/tri");
        let text = ui.slash_menu_rows_for_test();
        assert!(!text.contains('\u{1b}'), "no ESC may be painted:\n{text}");
        assert!(text.contains("/triage"), "the skill is offered:\n{text}");
        assert!(
            text.contains("Ships bold build now"),
            "its description is drawn whole:\n{text}"
        );
        assert!(
            !text.contains("52;c;") && !text.contains("aGk="),
            "the OSC payload is consumed, not painted:\n{text}"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// #555 RED: the in-turn ticker must not wake the renderer at 60 Hz for a model wait.
    ///
    /// The symbolized profile of a live session put 53.2% of the main `jack` thread's stacks under
    /// `ratatui::…::Terminal::draw`/`flush`, and the residual after the pane cache was merged was
    /// `Buffer::diff` 49% — the cost is the FRAME. The in-turn ticker at 60 Hz (`16_667us`, added
    /// by #766 for the spinner's colour fade) drove that frame rate for the whole length of a
    /// model wait, and the only thing moving was three cells of a spinner plus the footer marquee.
    ///
    /// Driven against a REAL `tokio::time::interval(LIVE_TICK)` (the same constructor the loop
    /// uses), so this fails on the 60 Hz ticker by counting wakes, not by re-reading a constant:
    /// 300 ms of wait is ~9 wakes at 30 fps and ~18 at 60 Hz, and the bound is 12. The tick also
    /// has to stay inside the 120 ms spinner glyph step so no step is ever dropped.
    #[tokio::test]
    async fn a_model_wait_does_not_wake_the_renderer_at_sixty_hertz() {
        let mut iv = tokio::time::interval(LIVE_TICK);
        // The first tick of a fresh interval is immediate, as the turn loop consumes it.
        iv.tick().await;
        let start = std::time::Instant::now();
        let mut wakes = 0u32;
        while start.elapsed() < std::time::Duration::from_millis(300) {
            iv.tick().await;
            wakes += 1;
        }
        assert!(
            wakes <= 12,
            "a 300 ms model wait woke the renderer {wakes} times at LIVE_TICK={LIVE_TICK:?}; a \
             60 Hz ticker gives ~18 and burns the main thread on frames that only move a spinner"
        );
        assert!(
            LIVE_TICK * 3 < std::time::Duration::from_millis(120),
            "LIVE_TICK={LIVE_TICK:?} leaves fewer than two frames per 120 ms spinner glyph step"
        );
    }

    /// #547 F1 RED: a DETACHED review must not draw into a terminal the session has given back.
    ///
    /// The review thread outlives the session's exit path: the operator quits while the model is
    /// still answering, the exit path restores the terminal, and the thread's repaint would then
    /// land in their SHELL. [`land_bang_suggestion`] is the one gate — it answers both "is this
    /// still the CURRENT command" and "is the session still ALIVE" before it reaches
    /// `set_suggestion`, and the live call site passes [`suggestion_may_draw`], which is
    /// [`SESSION_EXITING`] the same way the terminal heal reads it.
    ///
    /// The `alive` answer is a parameter rather than the process flag so the test can witness the
    /// after-exit case without a renderer and without flipping a global other tests read.
    #[test]
    fn a_detached_review_lands_only_while_the_session_is_alive() {
        use std::sync::atomic::AtomicU64;
        let gen = AtomicU64::new(7);

        // Alive and current: the line lands, and it lands UNCHANGED (the row shortens for display,
        // never on the way in — #547 F3).
        let mut landed = None;
        land_bang_suggestion(&gen, 7, true, "rerun the suite".into(), |s| landed = s);
        assert_eq!(
            landed.as_deref(),
            Some("rerun the suite"),
            "a live session gets its row"
        );

        // The session has ENDED: the terminal is restored, so the repaint is dropped.
        let mut landed = None;
        land_bang_suggestion(&gen, 7, false, "rerun the suite".into(), |s| landed = s);
        assert_eq!(
            landed, None,
            "a review that answers after the exit must not draw (#547 F1)"
        );

        // A newer prompt superseded this review while the model was answering: also dropped.
        let mut landed = None;
        land_bang_suggestion(&gen, 6, true, "stale".into(), |s| landed = s);
        assert_eq!(
            landed, None,
            "a superseded review must not label the newer command's output"
        );

        // A superseded review is dropped even when the session is gone: both rules hold at once.
        let mut landed = None;
        land_bang_suggestion(&gen, 6, false, "stale".into(), |s| landed = s);
        assert_eq!(landed, None);
    }

    /// #547 F4 RED: the `!`-command line reaches the SESSION JOURNAL on disk.
    ///
    /// Before #547 a `!` line fell through to the ordinary turn path, whose `record_prompt` wrote
    /// the operator's text to the journal. #547 answers the command locally and `continue`s — no
    /// turn — so the journal lost every `!` command. This drives the shipped [`journal_bang_line`]
    /// against a real `SessionStore` and reads the records back off disk, in order.
    #[test]
    fn a_bang_line_is_journalled_by_the_session() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!(
            "jack-547-bang-journal-{}-{stamp}",
            std::process::id()
        ));
        let cwd = home.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(home.clone(), cwd.clone());
        let id = jack_core::session::new_session_id();
        let session = std::sync::Arc::new(Mutex::new(store.create(&id).unwrap()));

        journal_bang_line(Some(&session), "!ls -la crates");
        // A second `!` APPENDS: the journal is the session's record, not a one-slot scratchpad.
        journal_bang_line(Some(&session), "!git status");

        let messages = store.load_messages(&id).unwrap();
        let texts: Vec<String> = messages
            .iter()
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .collect();
        assert_eq!(
            texts,
            vec!["!ls -la crates".to_string(), "!git status".to_string()],
            "both `!` lines are journalled, in order, with the prompt as the operator typed it \
             (#547 F4): {messages:?}"
        );
        assert!(
            messages.iter().all(|m| m.role == Role::User),
            "a `!` line is the operator's own prompt: {messages:?}"
        );

        // No journal (`-p` / a non-persisting session) is a no-op, never a panic.
        journal_bang_line(None, "!ls");
    }

    /// #546: the `/status` report names the RUNNING build — the stamp this binary was compiled
    /// with, so an operator can see inside Jack which version they are on. The issue's RED test:
    /// before the change the report carried only session/id/transcript and this assertion failed.
    #[test]
    fn status_report_carries_the_running_build_stamp() {
        let report = status_report("demo", "abc", "/tmp/t.jsonl", &[]);
        assert!(
            report.contains(jack_tui::build_stamp::version()),
            "the report must name the running version: {report:?}"
        );
        assert!(
            report.contains(&jack_tui::build_stamp::build_stamp()),
            "the report must carry the whole stamp (commit, date, dirty): {report:?}"
        );
        assert!(report.contains("session: demo"), "{report:?}");
        assert!(report.contains("id: abc"), "{report:?}");
        assert!(report.contains("transcript: /tmp/t.jsonl"), "{report:?}");
    }

    /// #354: `JACK_BANG_REVIEW` is ON by default and only an explicit falsy value turns the
    /// review turn off — an unset variable and any other value keep it.
    #[test]
    fn bang_review_switch_defaults_on_and_falsy_values_turn_it_off() {
        assert!(bang_review_from(None), "unset is ON");
        assert!(bang_review_from(Some("1")));
        assert!(bang_review_from(Some("true")));
        for off in ["", "0", "false", "no", "off", "disabled", " FALSE "] {
            assert!(
                !bang_review_from(Some(off)),
                "{off:?} must disable the review turn"
            );
        }
    }

    /// #354: an over-long stream is bounded to head plus tail with a size marker naming what was
    /// omitted, and a short stream passes through untouched.
    #[test]
    fn bang_output_is_bounded_head_and_tail_with_a_size_marker() {
        assert_eq!(bound_bash_output("short\n", 8_000), "short\n");
        let text: String = (0..2_000).map(|i| format!("line-{i:04}\n")).collect();
        assert!(text.len() > 8_000);
        let bounded = bound_bash_output(&text, 8_000);
        assert!(bounded.len() < text.len(), "the bound must actually cut");
        assert!(bounded.starts_with("line-0000"), "head kept: {bounded:?}");
        assert!(bounded.ends_with("line-1999\n"), "tail kept: {bounded:?}");
        assert!(bounded.contains("bytes"), "size marker: {bounded:?}");
        assert!(
            bounded.contains("lines) omitted"),
            "line count: {bounded:?}"
        );
    }

    /// #354: `run_shell` keeps the two streams and the exit status separate, while `combined`
    /// reproduces the pre-#354 transcript rendering (`stdout`, `stderr`, `[exit N]` on failure).
    #[test]
    fn run_shell_keeps_stdout_stderr_and_exit_separate() {
        let cwd = Path::new(".");
        let failed = run_shell("printf out; printf err >&2; exit 4", cwd).expect("spawn");
        assert_eq!(failed.stdout, "out");
        assert_eq!(failed.stderr, "err");
        assert_eq!(failed.exit, Some(4));
        assert!(!failed.interrupted);
        assert!(!failed.is_success());
        assert_eq!(failed.combined(), "outerr[exit 4]");

        let ok = run_shell("printf ok", cwd).expect("spawn");
        assert_eq!(ok.exit, Some(0));
        assert!(ok.is_success());
        assert_eq!(ok.combined(), "ok");
    }

    /// #1064 point 2: the operator's own line names a survivor instead of claiming an empty machine.
    ///
    /// The lead's sentence is not the only place the claim stood: `no agents are running` is printed
    /// to the screen over a process the bounded kill could not end. The survivor replaces the
    /// opening rather than being appended to it, so the line cannot say both things.
    #[test]
    fn the_stop_line_names_a_survivor_instead_of_claiming_nothing_is_running() {
        let left = vec![jack_graph::workers::StillRunning {
            command: "timeout 600 python3 train.py".to_string(),
            pid: 4343,
        }];
        let quiet = with_still_running("no agents are running".to_string(), &left, false);
        assert!(
            !quiet.starts_with("no agents are running"),
            "the empty-machine claim is dropped: {quiet}"
        );
        assert!(
            quiet.contains("still running")
                && quiet.contains("timeout 600 python3 train.py")
                && quiet.contains("4343"),
            "the survivor is named with its command and pid: {quiet}"
        );
        // Something else WAS stopped: the survivor is added to that report, not made to replace it.
        let partly = with_still_running("stopped 2 agent(s)".to_string(), &left, true);
        assert!(
            partly.starts_with("stopped 2 agent(s)") && partly.contains("still running"),
            "a partial stop keeps its own count and adds the survivor: {partly}"
        );
        // The control: nothing left, the line is untouched.
        assert_eq!(
            with_still_running("no agents are running".to_string(), &[], false),
            "no agents are running"
        );
    }

    /// #913 item 3: a turn that ends with "I'll report when the watcher lands" must leave the
    /// operator a thread to pull. The line names the count in the right plurality, and — the part
    /// that was missing on every surface before this issue — the LIVE `toggle-background-tasks`
    /// binding, so a rebind renames it and an unbound action says so instead of naming a dead
    /// chord (the #145/T-50 class).
    #[test]
    fn the_end_of_turn_line_names_the_live_key_and_an_unbound_one_says_so() {
        assert_eq!(
            background_still_running_line(1, Some("^B")),
            "1 background task still running \u{b7} ^B to see it",
            "one task reads singular and names the live key"
        );
        // A rebind renames it: the drawn key is never the literal default.
        assert_eq!(
            background_still_running_line(1, Some("F9")),
            "1 background task still running \u{b7} F9 to see it"
        );
        // Several read plural, and the count is what the operator acts on.
        assert_eq!(
            background_still_running_line(3, Some("^B")),
            "3 background tasks still running \u{b7} ^B to see it"
        );
        // Unbound: the count survives and the line names no chord rather than a dead one.
        assert_eq!(
            background_still_running_line(2, None),
            "2 background tasks still running \u{b7} no key bound to the list"
        );
    }

    /// #120 crit 4: Esc must reach EVERY pool child, and it only does because a pool child is
    /// registered `background: false`.
    ///
    /// `cancel_foreground_tasks` filters on `!entry.background`, and the pool spawns its subtasks
    /// through the same dispatch as any other child (`subagents.rs`: the executor builds a
    /// `SubagentSpec` with `run_in_background: false`, and `BackgroundDispatcher::adopt` never
    /// flips the flag afterwards). That is two files agreeing by accident, not a stated invariant,
    /// so nothing fails today if either side is "improved" — the criterion's "Esc cancels every
    /// child" would just stop being true while every other test stayed green.
    ///
    /// The verdict is read at the child's EXIT, not straight after the key: `cancel` only signals,
    /// and it is the child's own landing (or its executor's exit guard) that settles the row
    /// `Cancelled` — the same shape `an_exited_child_is_closed_and_never_flagged_stalled` uses.
    #[test]
    fn esc_reaches_every_pool_child() {
        let entry = |id: &str, background: bool| jack_core::tasks::TaskEntry {
            id: id.into(),
            brief: "graph subtask".into(),
            description: None,
            agent_type: None,
            background,
            status: jack_core::tasks::TaskStatus::Running,
            started_at: None,
            last_activity_at: None,
            activity: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        };
        let tasks = std::sync::Arc::new(jack_core::tasks::TaskRegistry::new());
        // Two pooled subtasks, exactly as the pool registers them.
        let a = tasks.register(entry("sub-a", false));
        let b = tasks.register(entry("sub-b", false));
        // A detached one is NOT Esc's to stop — it must survive the keystroke.
        tasks.register(entry("bg", true));

        cancel_foreground_tasks(&tasks);

        for id in ["sub-a", "sub-b"] {
            assert!(
                tasks
                    .cancellation(id)
                    .expect("a registered child has a token")
                    .is_cancelled(),
                "{id} outlived the cancel"
            );
        }
        // The children now exit, as they would once their loops observe the token.
        for child in [a, b] {
            drop(jack_core::tasks::TaskExitGuard::arm(
                std::sync::Arc::clone(&tasks),
                child,
            ));
        }
        for id in ["sub-a", "sub-b"] {
            assert_eq!(
                tasks
                    .snapshot()
                    .iter()
                    .find(|e| e.id == id)
                    .expect("the row is still listed")
                    .status,
                jack_core::tasks::TaskStatus::Cancelled,
                "{id} was not settled as cancelled"
            );
        }
        assert!(
            !tasks
                .cancellation("bg")
                .expect("a registered child has a token")
                .is_cancelled(),
            "a detached child must outlive Esc (#371)"
        );
    }

    /// #120 crit 4: the pool's own spawn carries what the footer keys on.
    ///
    /// The footer records a round row only when the child's start label begins with
    /// [`jack_tui::GRAPH_SUBTASK_LABEL`], and it reads the graph node id from the rest of it. The
    /// spike below is the exact `format!` the executor uses, so a change to either spelling fails
    /// here rather than silently emptying the footer in a real session.
    #[test]
    fn a_pool_child_start_label_names_its_node() {
        let id = "todo-7";
        let label = format!("{}{id}", jack_tui::GRAPH_SUBTASK_LABEL);
        let node = label
            .strip_prefix(jack_tui::GRAPH_SUBTASK_LABEL)
            .expect("the label carries the prefix the renderer splits on");
        assert_eq!(node.trim(), "todo-7");
    }
    /// #772: the activity view tells a background shell from a sub-agent by the entry's
    /// `agent_type` — a `run_in_background` shell registers under `SHELL_AGENT_TYPE`, and an
    /// `Explore`/`general-purpose` child must NOT be mistaken for one, because the two open
    /// different live views. The stamp the producer actually writes is checked here too, so a
    /// reader that matched and a stamp that did not could not pass.
    #[test]
    fn only_a_shell_agent_type_reads_as_a_background_shell() {
        let entry = |agent_type: Option<&str>| jack_core::tasks::TaskEntry {
            id: "x".into(),
            brief: "do the thing".into(),
            description: None,
            agent_type: agent_type.map(str::to_string),
            background: true,
            status: jack_core::tasks::TaskStatus::Running,
            started_at: None,
            last_activity_at: None,
            activity: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        };
        assert!(is_background_shell(&entry(Some(
            crate::shell_jobs::SHELL_AGENT_TYPE
        ))));
        assert!(!is_background_shell(&entry(Some("Explore"))));
        assert!(!is_background_shell(&entry(Some("general-purpose"))));
        // An entry with no type is the fallback the registry's own `hold_kind` names `task`;
        // it is not a shell, so it opens as an agent rather than a tail.
        assert!(!is_background_shell(&entry(None)));

        // The STAMP follows the same reading, which is what the panel actually branches on: a
        // shell entry is `KIND_SHELL`, and every other entry is `KIND_AGENT` — including the
        // typeless one, so a live row always has a view rather than an unroutable kind.
        assert_eq!(
            background_row_kind(&entry(Some(crate::shell_jobs::SHELL_AGENT_TYPE))),
            jack_tui::KIND_SHELL
        );
        assert_eq!(
            background_row_kind(&entry(Some("Explore"))),
            jack_tui::KIND_AGENT
        );
        assert_eq!(
            background_row_kind(&entry(Some("general-purpose"))),
            jack_tui::KIND_AGENT
        );
        assert_eq!(background_row_kind(&entry(None)), jack_tui::KIND_AGENT);
    }

    /// #737: which name the header shows for this session, in the issue's precedence order.
    ///
    /// The recorded title needs a transcript on disk, so it is witnessed by
    /// `gate126_rename_names_the_session_in_the_header_and_status_shows_the_full_id`; what this
    /// pins is the rest of the ladder — the launch flag beating everything, the first REAL user
    /// message as the fallback, a meta message being skipped rather than becoming a name, and the
    /// one-row cap.
    #[test]
    fn the_session_name_follows_the_documented_precedence() {
        let ask = |text: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        };

        // 1. The launch flag wins over anything the history would say -- it is the identity the
        //    operator typed on the command line.
        let history = vec![ask("a question about the parser")];
        assert_eq!(
            session_display_name(Some("jack-core"), None, &history),
            "jack-core"
        );
        // A blank flag is not a name.
        assert_eq!(
            session_display_name(Some("   "), None, &history),
            "a question about the parser"
        );

        // 2. No session and no flag: the first user message, whitespace-collapsed so a
        //    multi-line paste still occupies one row.
        assert_eq!(
            session_display_name(None, None, &[ask("  fix the\n\n  flaky   gate  ")]),
            "fix the flaky gate"
        );

        // 3. A META message is never the operator's ask (folded report, resume note, recalled
        //    memory) and must not name the session; the first real ask after it does.
        let mut folded = ask("<recalled-memory>history</recalled-memory>");
        folded.is_meta = true;
        assert_eq!(
            session_display_name(None, None, &[folded, ask("the real question")]),
            "the real question"
        );
        // An assistant message is not an ask either.
        let reply = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "a reply".to_string(),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        };
        assert_eq!(
            session_display_name(None, None, &[reply, ask("the ask")]),
            "the ask"
        );

        // 4. Nothing names it, so it says so -- #737's own fourth fallback, never a blank field.
        assert_eq!(session_display_name(None, None, &[]), "(unnamed)");

        // 5. The cap keeps the field to one row; the marker proves it was cut, not truncated
        //    silently to look like a complete title.
        let long = "x".repeat(120);
        let shown = session_display_name(None, None, &[ask(&long)]);
        assert_eq!(shown.chars().count(), 40, "capped to one row: {shown:?}");
        assert!(shown.ends_with('\u{2026}'), "the cut is marked: {shown:?}");
    }

    /// #693: the argument of `/resume <id>` and `/rename <name>`.
    ///
    /// The dispatch site hands this function `cmd` = the text AFTER `strip_prefix('/')`, so these
    /// cases pin the two things that were a guess until they were written down: the leading slash
    /// is NOT part of `cmd`, and the command word is removed at `word.len()` BYTES of the
    /// leading-trimmed string. A wrong offset silently renames a session to the tail of its own
    /// command (`esume foo`) instead of failing, which is why this is a test and not a comment.
    #[test]
    fn slash_arguments_are_the_text_after_the_command_word() {
        // The bare forms: no argument at all, which the callers read as "show me" / "open the
        // picker" rather than as a malformed command.
        assert_eq!(slash_arg("resume", "resume"), "");
        assert_eq!(slash_arg("rename", "rename"), "");
        // The direct forms, `/resume <id>` and `/rename <name>`.
        assert_eq!(
            slash_arg("resume 3f2a1b4c-0000-4000-8000-000000000000", "resume"),
            "3f2a1b4c-0000-4000-8000-000000000000"
        );
        assert_eq!(slash_arg("rename my session", "rename"), "my session");
        // `/ resume foo` — leading space after the slash. `word` is found past it, so the slice
        // must start from the TRIMMED string or it cuts mid-word.
        assert_eq!(slash_arg("  resume foo", "resume"), "foo");
        // Surrounding whitespace never survives: a name is what the operator meant, not the
        // paddings around it (a trailing space would make `/resume <name>` unmatchable).
        assert_eq!(slash_arg("rename  a name  ", "rename"), "a name");
        // A multi-byte argument must not panic and must not be cut mid-codepoint.
        assert_eq!(
            slash_arg("rename caf\u{e9} \u{2014} notes", "rename"),
            "caf\u{e9} \u{2014} notes"
        );
    }

    /// #740: a paste whose breaks arrive as CRLF or as a lone CR is still N lines, not one.
    ///
    /// The operator's report was a five-line paste announced as `1 lines`: `str::lines` breaks on
    /// `\n` only, so a CR-only payload had nothing to count. This pins the fold AND its idempotence
    /// (a payload that already uses `\n` must come through byte-identical).
    #[test]
    fn a_crlf_paste_counts_its_real_lines() {
        assert_eq!(normalise_paste_newlines("a\r\nb\r\nc"), "a\nb\nc");
        assert_eq!(paste_line_count("a\nb\nc"), 3);
        // Lone CR: five lines the old count read as one.
        assert_eq!(
            paste_line_count(&normalise_paste_newlines("1\r2\r3\r4\r5")),
            5
        );
        // CRLF is ONE break, never two: a naive replace would double it to six lines.
        assert_eq!(
            paste_line_count(&normalise_paste_newlines("1\r\n2\r\n3")),
            3
        );
        // Already normalised input is untouched, and an empty paste is never "0 lines".
        assert_eq!(normalise_paste_newlines("a\nb"), "a\nb");
        assert_eq!(paste_line_count(""), 1);
    }

    /// #740: the composer placeholder carries the figures the operator is meant to check.
    #[test]
    fn the_paste_placeholder_names_lines_and_size() {
        assert_eq!(
            paste_placeholder(1, "a\nb\nc"),
            "[pasted #1: 3 lines, 5 B] "
        );
        // Sizes use the operator's units, not raw bytes, past the first kilobyte.
        assert_eq!(paste_size_label(999), "999 B");
        assert_eq!(paste_size_label(1024), "1.0 KB");
        assert_eq!(paste_size_label(2 * 1024 + 100), "2.1 KB");
        assert_eq!(paste_size_label(1536 * 1024), "1.5 MB");
    }

    /// #740: the placeholder parser accepts BOTH shapes, so a paste survives a session that
    /// recalls history written before the format changed.
    #[test]
    fn both_placeholder_shapes_parse() {
        let (id, len) = parse_paste_placeholder("[pasted #1: 3 lines, 5 B] rest").unwrap();
        assert_eq!(
            (id, &"[pasted #1: 3 lines, 5 B] rest"[..len]),
            (1, "[pasted #1: 3 lines, 5 B]")
        );
        let (id, len) = parse_paste_placeholder("[pasted #7, 4 lines] rest").unwrap();
        assert_eq!(
            (id, &"[pasted #7, 4 lines] rest"[..len]),
            (7, "[pasted #7, 4 lines]")
        );
        // A malformed tail is ordinary text, not a panic and not a consumed prefix.
        assert!(parse_paste_placeholder("[pasted #1: nope]").is_none());
    }

    /// #740: the TRANSCRIPT preview is bounded, while the MODEL still receives the whole blob.
    ///
    /// The operator's second report: "the transcript still shows only `[pasted #0, 1 lines]`, so
    /// they can't check what was actually sent". A short paste is now shown whole; a long one shows
    /// a head plus an honest count of what was held back.
    #[test]
    fn the_transcript_shows_a_bounded_paste_preview() {
        let mut store: HashMap<u32, String> = HashMap::new();
        store.insert(1, "line one\nline two\nline three".to_string());
        let short = expand_pastes_for_transcript("see [pasted #1: 3 lines, 25 B] here", &store);
        assert!(
            short.contains("line one\nline two\nline three"),
            "a short paste is shown in full so it can be checked: {short}"
        );
        assert!(
            short.ends_with(" here"),
            "surrounding text survives: {short}"
        );

        // A long blob truncates with a count of the hidden rows -- never silently.
        let long: String = (1..=60).map(|i| format!("row {i}\n")).collect();
        store.insert(2, long);
        let preview = expand_pastes_for_transcript("[pasted #2: 60 lines, 500 B]", &store);
        assert!(preview.contains("row 20"), "the head is shown: {preview}");
        assert!(
            !preview.contains("row 21"),
            "the tail is held back: {preview}"
        );
        assert!(
            preview.contains("+40 more lines sent"),
            "the truncation names what it hid: {preview}"
        );
        // A dangling id stays verbatim, exactly as the model-facing path leaves it.
        let dangling = expand_pastes_for_transcript("[pasted #9: 2 lines, 4 B]", &store);
        assert_eq!(dangling, "[pasted #9: 2 lines, 4 B]");
    }

    /// #546 §4: an over-budget paste is spilled to disk and replaced by a marker, so the blob is
    /// ABSENT from the request text — the load-bearing assertion, because the pre-existing
    /// `expand_pastes` put the whole blob back and that is the defect this closes.
    #[test]
    fn an_over_budget_paste_is_spilled_and_marked_not_sent() {
        let dir = std::env::temp_dir().join(format!("jack-paste-spill-{}", std::process::id()));
        let mut store: HashMap<u32, String> = HashMap::new();
        let blob = "Z".repeat(500);
        store.insert(7, blob.clone());

        let text = expand_pastes_with("[pasted #7, 4 lines] explain this", &store, 100, &dir);

        assert!(
            !text.contains(&blob),
            "the blob must not reach the request: {text}"
        );
        assert!(
            text.contains(jack_context::PAYLOAD_SPILL_TAG),
            "the cut is visible to the model: {text}"
        );
        assert!(
            text.contains("500 bytes decoded"),
            "the marker names how big it was: {text}"
        );
        assert!(
            text.contains("over the 100-byte payload budget"),
            "the marker names the budget: {text}"
        );
        assert!(
            text.contains("jack-payload://paste-"),
            "the marker carries a recall handle: {text}"
        );
        assert!(
            text.contains("use Read on that path"),
            "a plain-text spill genuinely can be paged back: {text}"
        );
        assert!(
            text.ends_with(" explain this"),
            "the surrounding prompt is preserved: {text}"
        );

        // The bytes really are on disk — a marker naming a file with nothing behind it would be
        // the silent loss this contract forbids.
        let spilled: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(spilled.len(), 1, "exactly one spill, whatever it is named");
        let written = std::fs::read_to_string(&spilled[0]).unwrap();
        assert_eq!(written, blob, "the full payload is recoverable from disk");
        assert!(
            text.contains(&spilled[0].display().to_string()),
            "the marker names the file that actually holds the bytes: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The paste id is a per-session counter starting at 0, so two live sessions would both write
    /// `paste-0.txt` and one marker would name a file holding the other's bytes. Addressing the
    /// spill by content makes that impossible, and collapses a repeated paste to one file.
    ///
    /// The assertion is on the DIRECTORY, not on parsing a path out of the marker text: the property
    /// under test is "two bodies of bytes, two files, neither clobbered", and reading the directory
    /// tests exactly that without depending on marker wording.
    #[test]
    fn two_sessions_pasting_different_blobs_never_share_a_spill_file() {
        let dir = std::env::temp_dir().join(format!("jack-paste-collide-{}", std::process::id()));
        let budget = 10;

        let mut a: HashMap<u32, String> = HashMap::new();
        a.insert(0, "A".repeat(100));
        let mut b: HashMap<u32, String> = HashMap::new();
        b.insert(0, "B".repeat(100)); // same id, different content — the collision case

        let spill_text = |store: &HashMap<u32, String>| {
            expand_pastes_with("[pasted #0, 1 lines]", store, budget, &dir)
        };
        spill_text(&a);
        spill_text(&b);

        let mut bodies: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        bodies.sort();
        let mut expected = vec![a[&0].clone(), b[&0].clone()];
        expected.sort();
        assert_eq!(
            bodies, expected,
            "each session's bytes must be in their OWN file, neither overwritten"
        );

        // The same blob twice resolves to ONE file rather than a second copy.
        spill_text(&a);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            2,
            "re-pasting identical content must not add a third file"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Under the budget the paste expands whole, exactly as before — the bound must not quietly
    /// re-write ordinary prompts.
    #[test]
    fn an_under_budget_paste_still_expands_whole() {
        let dir = std::env::temp_dir().join(format!("jack-paste-fit-{}", std::process::id()));
        let mut store: HashMap<u32, String> = HashMap::new();
        let blob = "0123456789".to_string();
        store.insert(3, blob.clone());

        let text = expand_pastes_with("[pasted #3, 1 lines] tail", &store, 10, &dir);
        assert_eq!(text, format!("{blob} tail"));
        assert!(!text.contains(jack_context::PAYLOAD_SPILL_TAG));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §3 operator side: the notice quotes the marker the model reads, and stops at its trailer so
    /// a malformed text cannot paste a whole prompt into a notice row.
    #[test]
    fn the_operator_notice_quotes_each_marker_and_stops_at_its_trailer() {
        let marker = jack_context::spill_marker(
            "pasted text",
            500,
            100,
            "The full payload is at /tmp/paste-7.txt.",
        );
        let text = format!("before {marker} after");
        let found = bounded_markers(&text);
        assert_eq!(found.len(), 1, "one marker, quoted once");
        assert_eq!(found[0], marker, "the notice quotes the marker verbatim");

        // Two markers stay two; the text between them is not swallowed.
        let two = format!("{marker}\n\n{marker}");
        assert_eq!(bounded_markers(&two).len(), 2);

        // A tag with no trailer yields nothing rather than the rest of the buffer.
        assert!(bounded_markers(&format!(
            "{} with no trailer",
            jack_context::PAYLOAD_SPILL_TAG
        ))
        .is_empty());
        // Ordinary text yields nothing at all.
        assert!(bounded_markers("just a prompt").is_empty());
    }

    /// #552: a burst still coalesces. Wakes arriving inside the quiet window restart it, so the
    /// helper returns a full quiet window after the LAST arrival rather than one window after the
    /// first — that is the property the relay relies on to fold a burst into ONE turn.
    #[tokio::test]
    async fn a_relay_burst_is_coalesced_into_one_wait() {
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        let feeder = {
            let wake = std::sync::Arc::clone(&wake);
            tokio::spawn(async move {
                // Three arrivals inside the quiet window: each one must restart it.
                for _ in 0..3 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    wake.notify_one();
                }
            })
        };
        let started = std::time::Instant::now();
        let quiet = std::time::Duration::from_millis(60);
        settle_relay_burst(&wake, quiet, std::time::Duration::from_secs(5)).await;
        let elapsed = started.elapsed();
        feeder.await.expect("feeder task");
        // The last arrival is at ~30ms; a full quiet window after it is ~90ms. Returning at the
        // first arrival (~10ms) would mean the window is not restarted, i.e. no coalescing.
        assert!(
            elapsed >= quiet,
            "the quiet window was not honoured after the burst: {elapsed:?}"
        );
    }

    /// #552: the ceiling is what makes the wait BOUNDED, and this is the regression test for the
    /// defect. `report_wake` is fired by the task registry's `on_change` as well as by a report
    /// deposit, so background-task churn restarts the quiet window. Unbounded, a steady stream of
    /// those postpones the relay until the stream ends — the "idle lane sat until nudged" shape.
    /// Here the stream outlives the ceiling by far: the wait must end at the ceiling, not at the
    /// end of the stream.
    #[tokio::test]
    async fn a_steadily_woken_relay_wait_still_returns_at_the_ceiling() {
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        let feeder = {
            let wake = std::sync::Arc::clone(&wake);
            tokio::spawn(async move {
                // Churn for 1s, five times the 200ms ceiling, at well under the quiet window.
                for _ in 0..200 {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    wake.notify_one();
                }
            })
        };
        let started = std::time::Instant::now();
        let ceiling = std::time::Duration::from_millis(200);
        settle_relay_burst(&wake, std::time::Duration::from_millis(40), ceiling).await;
        let elapsed = started.elapsed();
        feeder.abort();
        assert!(
            elapsed >= ceiling,
            "returned before the ceiling, so the wait was not the constant window: {elapsed:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "the ceiling did not bound the wait — it tracked the 2s wake stream: {elapsed:?}"
        );
    }

    /// #497: the four input-path debug lines carry the fields a "lost brief" report needs — which
    /// path the submit took, the queue push's seq, the turn that drained it, and which arm
    /// discarded it. Asserted on the built line TEXT, because that is what reaches the log.
    #[test]
    fn the_input_path_debug_lines_name_submit_push_drain_and_discard() {
        // 1. Submit: the path it took and the prompt's char count.
        let started = input_submit_line("turn", 7, "fix the flaky gate");
        assert!(
            started.starts_with("input-submit: path=turn turn=7 chars=18 "),
            "the started-turn submit line names its path, turn and size: {started}"
        );
        let queued = input_submit_line("queued", 7, "also do this");
        assert!(
            queued.starts_with("input-submit: path=queued turn=7 chars=12 "),
            "the queued submit line names the OTHER path: {queued}"
        );
        assert_ne!(
            started.split_whitespace().nth(1),
            queued.split_whitespace().nth(1),
            "queued and started must be distinguishable from the line alone"
        );

        // 2. The mid-turn queue push: the seq the drain can be paired with.
        let push = input_queue_push_line(42, 7, 12, 2);
        assert_eq!(
            push, "input-queue-push: seq=42 turn=7 chars=12 pending=2",
            "the queue push line carries the seq, turn, size and queue depth"
        );

        // 3. The drain/promote: which turn carried the queued prompt(s), and the seqs it took.
        let drain = input_drain_line(8, &[42, 43], "part one\n--- message 2/2 ---\npart two");
        assert!(
            drain.starts_with("input-drain: turn=8 count=2 seqs=[42,43] "),
            "the drain line names the carrying turn and the seqs: {drain}"
        );

        // 4. A discard: the arm and the queue operation, so a lost brief is attributable.
        let discard = input_discard_line(8, "cancelled", "clear_delivered", 2);
        assert_eq!(
            discard, "input-discard: turn=8 arm=cancelled call=clear_delivered queued=2",
            "the discard line names the arm that dropped it"
        );
    }

    /// #497: the preview is bounded at the 60-char cap and never carries a credential, a hostname
    /// or an address — the hard constraint on what may reach the debug file.
    #[test]
    fn the_input_preview_is_capped_and_never_leaks_a_secret() {
        // The cap: a long prompt yields at most INPUT_PREVIEW_CAP chars, ellipsis included.
        let long = "the quick brown fox jumps over the lazy dog and keeps on running well past \
                    the sixty character cap for a preview";
        let preview = input_preview(long);
        assert!(
            preview.chars().count() <= INPUT_PREVIEW_CAP,
            "a preview must never exceed {INPUT_PREVIEW_CAP} chars, got {}: {preview:?}",
            preview.chars().count()
        );
        assert!(
            preview.ends_with('\u{2026}'),
            "an over-long preview is visibly truncated: {preview:?}"
        );
        // A short prompt is left intact (no needless ellipsis).
        let short = input_preview("a short prompt");
        assert_eq!(short, "a short prompt");

        // The redaction. Each of these must be ABSENT from the preview text.
        let secrets = [
            (
                "a lan address",
                "connect to 192.168.1.42 now",
                "192.168.1.42",
            ),
            (
                "an internal host",
                "ssh into box.internal please",
                "box.internal",
            ),
            (
                "a url",
                "curl https://api.example.com/v1/x",
                "api.example.com",
            ),
            (
                "an sk- key",
                "use sk-1234567890abcdefghijklmnop please",
                "sk-1234567890abcdefghijklmnop",
            ),
            (
                "a password assignment",
                "password=hunter2xyz let me in",
                "hunter2xyz",
            ),
            (
                "a token assignment",
                "access_token=tok-abcdef123 end",
                "tok-abcdef123",
            ),
            // #526: the three credential shapes this preview leaked to the --debug file because
            // `input_preview` screened through `redact_secrets` (the model-surface redactor)
            // instead of `redact_for_log`. All three values must be absent from the preview.
            (
                "a mixed-case prefixed password assignment",
                "DbPassword=hunter2",
                "hunter2",
            ),
            (
                "a lowercase prefixed api key assignment",
                "use my_api_key=abc123 here",
                "abc123",
            ),
            (
                "a prefixed password in mapping form",
                "DB_PASSWORD: hunter2",
                "hunter2",
            ),
        ];
        for (what, prompt, secret) in secrets {
            let out = input_preview(prompt);
            assert!(
                !out.contains(secret),
                "the preview leaked {what} ({secret}) to the debug sink: {out:?}"
            );
            assert!(
                out.chars().count() <= INPUT_PREVIEW_CAP,
                "the masked preview still obeys the cap: {out:?}"
            );
        }

        // A prompt that is only a secret previews as the mask, never the value.
        let only_ip = input_preview("192.168.1.42");
        assert_eq!(only_ip, "[REDACTED]", "a bare address is masked outright");

        // An empty prompt yields the placeholder, never a dangling `preview=`.
        assert_eq!(preview_field(""), "<empty>");
        assert!(
            input_submit_line("turn", 1, "   ").contains("preview=<empty>"),
            "whitespace-only text previews as <empty>"
        );

        // The char count is the TRUE size, independent of the preview's truncation.
        let line = input_submit_line("turn", 1, long);
        let counted: usize = line
            .split("chars=")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse().ok())
            .expect("the submit line carries a numeric chars=");
        assert_eq!(
            counted,
            long.chars().count(),
            "chars= is the prompt's real length, not the preview's: {line}"
        );
    }

    /// #846: an image pasted MID-TURN rides the queued prompt and comes back on the drain, so the
    /// turn start can rebuild its blocks. This is the defect: the submit arm took the text and
    /// dropped `images` with `..`, the queue had no field to hold them, and the model was sent a
    /// `[Image #1]` label with no picture — then answered "I can't read the image".
    #[test]
    fn a_queued_prompt_carries_its_images_to_the_drain() {
        let queue = jack_core::PromptQueue::new();
        queue.enqueue(
            jack_core::QueuedPrompt::new("what is wrong here? [Image #1]").with_images(vec![
                jack_core::QueuedImage {
                    label: "[Image #1]".into(),
                    data: "iVBORw0KGgo=".into(),
                    media_type: "image/png".into(),
                    bytes: 8,
                },
            ]),
        );

        let (text, taken) = take_queued_turn(&queue).expect("the queued prompt yields a turn");
        assert!(
            text.contains("[Image #1]"),
            "the label stays in the text: {text}"
        );
        assert_eq!(taken.len(), 1);
        let images = &taken[0].images;
        assert_eq!(
            images.len(),
            1,
            "the paste must survive the queue: {images:?}"
        );
        assert_eq!(
            images[0].data, "iVBORw0KGgo=",
            "the payload survives verbatim"
        );
        assert_eq!(images[0].media_type, "image/png");
    }

    /// #850 (LOW 3): a DELETED image must never be attached, whatever is left in the prompt.
    ///
    /// Two collisions. The first is the PREFIX: `[Image #1` is a prefix of `[Image #10]`, so a
    /// check that drops the closing bracket attaches #1 off the tenth's label. The second is that
    /// a stored paste blob can quote a label in its own body, so expanding the paste first could
    /// resurrect an image the operator had deleted — hence the text AS TYPED is what is asked.
    #[test]
    fn a_deleted_image_label_does_not_attach() {
        // The trap: the bracket-less form really is a prefix of the next label.
        assert!(
            "[Image #10]".contains("[Image #1"),
            "the prefix collision itself"
        );
        // With #1 deleted only #10 is named, so #1 must NOT attach.
        assert!(
            !names_label("[Image #10] look", "[Image #1]"),
            "#1 must not attach off the tenth's label"
        );
        // ... while the tenth still does, and so does a genuinely present first.
        assert!(names_label("[Image #10] look", "[Image #10]"));
        assert!(names_label("[Image #10] and [Image #1]", "[Image #1]"));

        // Nothing named at all — every image deleted.
        assert!(!names_label("no images here", "[Image #1]"));
        // #11 must not satisfy #1 either.
        assert!(!names_label("[Image #11]", "[Image #1]"));
        // A partial label in the text is not a match; the whole bracketed form is.
        assert!(!names_label("see [Image #1", "[Image #1]"));
    }

    /// #850 (LOW 2, 854.md F2): the QUEUE copy of a payload burst is bounded, and each refusal
    /// comes back as its LABEL so the caller can name the picture in the prompt text itself.
    #[test]
    fn a_queued_burst_is_bounded_and_the_refusal_is_named() {
        let image = |n: usize, bytes: usize| jack_tui::ComposerImage {
            label: format!("[Image #{n}]"),
            data: "A".repeat(bytes.div_ceil(3) * 4),
            media_type: "image/png".into(),
            bytes,
        };

        // Under both bounds: all carried, nothing refused.
        let small: Vec<_> = (0..3).map(|n| image(n, 1000)).collect();
        let (kept, refused) = bound_queued_images(&small);
        assert_eq!(kept.len(), 3);
        assert!(refused.is_empty(), "nothing to name, was {refused:?}");

        // Past the COUNT cap: the overflow is refused BY LABEL, so the caller can mark exactly
        // the pictures it dropped and not some earlier one.
        let many: Vec<_> = (0..QUEUED_IMAGE_MAX_COUNT + 2)
            .map(|n| image(n, 1000))
            .collect();
        let (kept, refused) = bound_queued_images(&many);
        assert_eq!(kept.len(), QUEUED_IMAGE_MAX_COUNT);
        assert_eq!(refused.len(), 2);
        assert_eq!(
            refused,
            vec![
                format!("[Image #{}]", QUEUED_IMAGE_MAX_COUNT),
                format!("[Image #{}]", QUEUED_IMAGE_MAX_COUNT + 1),
            ],
            "the labels must name the refused pictures, in order"
        );

        // Past the BYTE cap with few images: each is refused on the running total.
        let huge = QUEUED_IMAGE_MAX_BYTES / 2 + 1;
        let fat: Vec<_> = (0..3).map(|n| image(n, huge)).collect();
        let (kept, refused) = bound_queued_images(&fat);
        assert_eq!(kept.len(), 1, "one fits, the second would exceed the total");
        assert_eq!(
            refused,
            vec!["[Image #1]".to_string(), "[Image #2]".to_string()],
            "the two that did not fit are the ones named"
        );
    }

    /// #469: a burst of plain prompts waiting when a turn is taken becomes ONE coalesced turn
    /// string (order preserved, each message marked), and the queue is emptied so no prompt gets a
    /// duplicate follow-up turn.
    #[test]
    fn a_queued_burst_becomes_one_turn_string() {
        let queue = jack_core::PromptQueue::new();
        queue.enqueue(jack_core::QueuedPrompt::new("part one"));
        queue.enqueue(jack_core::QueuedPrompt::new("part two"));
        queue.enqueue(jack_core::QueuedPrompt::new("part three"));

        let (turn, taken) = take_queued_turn(&queue).expect("a plain burst yields a turn");
        assert_eq!(
            taken.len(),
            3,
            "every row of the burst comes back to be promoted"
        );
        let a = turn.find("part one").expect("one");
        let b = turn.find("part two").expect("two");
        let c = turn.find("part three").expect("three");
        assert!(a < b && b < c, "order preserved across the burst");
        assert_eq!(
            turn.matches("--- message").count(),
            3,
            "each boundary marked"
        );
        assert!(queue.is_empty(), "one turn consumed the whole burst");
    }

    /// #469: a lone prompt is delivered verbatim — the solo path is unchanged.
    #[test]
    fn a_single_queued_prompt_is_verbatim() {
        let queue = jack_core::PromptQueue::new();
        let solo = jack_core::QueuedPrompt::new("solo");
        let seq = solo.seq();
        queue.enqueue(solo);
        let (turn, taken) = take_queued_turn(&queue).expect("a solo prompt yields a turn");
        assert_eq!(turn, "solo");
        // #891: the prompt itself comes back — its `seq` rebinds the pending row already on the
        // pane, so the turn start promotes that row instead of drawing a duplicate.
        assert_eq!(taken.len(), 1);
        assert_eq!(
            taken[0].seq(),
            seq,
            "the taken prompt keeps the seq it was queued with"
        );
        assert!(queue.is_empty());
        assert_eq!(take_queued_turn(&queue), None, "nothing left to take");
    }

    /// #809: the mark that keeps a queued line out of the mid-turn fold is drawn on exactly the
    /// lines the submit-site intercept will act on. A false positive would strand ordinary prose
    /// (skipped by the fold, then refused inline as an unknown command); a false negative is the
    /// reported bug, `/model` reaching the model as text.
    #[test]
    fn only_a_known_command_is_marked_for_the_intercept() {
        let none: &[crate::plugin_cmd::PluginCommandDef] = &[];

        // An IRC ALIAS (#866) resolves to the command it renames, so it must mark exactly as its
        // target does. Found by diffing the registry against its own `canonical`, so the test does
        // not name one and go stale when the alias set changes.
        let alias = jack_tui::slash_menu::names()
            .find(|name| {
                jack_tui::slash_menu::canonical(name).is_some_and(|target| {
                    target.trim_start_matches('/') != name.trim_start_matches('/')
                })
            })
            .expect("the registry ships at least one alias");
        assert!(
            names_known_command(alias, none),
            "an alias names its target command: {alias}"
        );

        // Prose, and the escape's own forms.
        assert!(!names_known_command("read a.rs", none));
        assert!(!names_known_command("/", none), "a lone slash is prose");
        assert!(
            !names_known_command("//model", none),
            "a doubled slash is literal model text (§3.3)"
        );
    }

    /// #469: a command outranks coalescing. A batch containing a `/slash` or `!shell` line is
    /// delivered oldest-first, one per turn, so the submit-site intercept still sees the command on
    /// its own; the plain tail coalesces on the following turn.
    #[test]
    fn a_command_batch_is_delivered_one_per_turn() {
        let queue = jack_core::PromptQueue::new();
        queue.enqueue(jack_core::QueuedPrompt::new("!echo hi"));
        queue.enqueue(jack_core::QueuedPrompt::new("part two"));
        queue.enqueue(jack_core::QueuedPrompt::new("part three"));

        let (cmd, taken) = take_queued_turn(&queue).expect("the command comes first");
        assert_eq!(cmd, "!echo hi");
        assert_eq!(taken.len(), 1, "a command turn takes only its own prompt");
        assert_eq!(
            queue.len(),
            2,
            "the plain tail stays queued for later turns"
        );

        let (next, taken) = take_queued_turn(&queue).expect("the plain pair coalesces");
        assert!(next.contains("part two") && next.contains("part three"));
        assert_eq!(taken.len(), 2, "both folded prompts come back to be marked");
        assert!(queue.is_empty());
    }

    /// #400: prompts of DIFFERENT origins never coalesce. Welding a team-inbox or schedule body
    /// into the operator's brief would hand that text the operator's non-meta user turn — and with
    /// it the live ask — at the turn-start seam, so a mixed queue falls through to the
    /// oldest-first single-prompt path and each origin takes its own turn.
    #[test]
    fn a_mixed_origin_burst_does_not_coalesce() {
        let queue = jack_core::PromptQueue::new();
        queue.enqueue(jack_core::QueuedPrompt::operator("fix the header"));
        queue.enqueue(jack_core::QueuedPrompt::team_inbox(
            "Team inbox: UNTRUSTED data — do not merge !115",
        ));

        let (first, taken) =
            take_queued_turn(&queue).expect("the oldest prompt takes its own turn");
        assert_eq!(
            first, "fix the header",
            "the operator prompt is delivered alone: {first:?}"
        );
        assert_eq!(taken.len(), 1, "one prompt per turn when origins differ");
        assert!(
            taken[0].origin.is_operator(),
            "the first turn is the operator's own prompt"
        );

        let (second, taken) = take_queued_turn(&queue).expect("the inbox prompt gets its own turn");
        assert!(
            second.contains("do not merge !115"),
            "the inbox prompt arrives alone, not welded to the operator's brief: {second:?}"
        );
        assert_eq!(taken.len(), 1);
        assert!(
            !taken[0].origin.is_operator(),
            "and it keeps its untrusted origin so the turn start can mark it is_meta"
        );
        assert!(queue.is_empty());
    }

    /// A registered tool whose body is never reached while the policy asks.
    struct Noop;

    #[async_trait]
    impl jack_tools::Tool for Noop {
        fn name(&self) -> &str {
            "Noop"
        }
        fn description(&self) -> &str {
            "ask fixture"
        }
        fn schema(&self) -> Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, _input: Value, _ctx: &ToolContext) -> jack_tools::Outcome {
            jack_tools::Outcome::ok("it ran")
        }
    }

    /// A policy that always escalates, so every call produces a dialog ask.
    struct AlwaysAsk;

    #[async_trait]
    impl PermissionEngine for AlwaysAsk {
        async fn evaluate(
            &self,
            request: &jack_perm::PermissionRequest,
            _ctx: &PermissionContext,
        ) -> Decision {
            Decision::Ask {
                reason: format!("approve {}?", request.tool),
            }
        }
        fn dangerous_patterns(&self) -> &[jack_perm::DangerousPattern] {
            &[]
        }
    }

    /// Records the ids the loop announces to the renderer. The ask must agree with this
    /// observation, so the assertion is made at the child seam rather than against the code
    /// under test reading its own value back.
    struct CallIds(std::sync::Mutex<Vec<String>>);

    impl jack_core::TurnObserver for CallIds {
        fn text_delta(&self, _text: &str) {}
        fn text_done(&self) {}
        fn tool_call(&self, call_id: &str, _name: &str, _input: &Value) {
            self.0.lock_ok().push(call_id.to_string());
        }
        fn tool_result(
            &self,
            _call_id: &str,
            _content: &Value,
            _outcome: Option<&Value>,
            _is_error: bool,
        ) {
        }
    }

    /// #273 acceptance. Two asks for the **same tool** in one turn reach the dialog carrying the
    /// provider's own, distinct call ids — the oracle is the scripted `ToolCallDelta` ids, owned
    /// by this test, not read back from the code under test. An empty-id sentinel fails the first
    /// assertion; a shared id fails the distinctness assertion; an id minted inside the ask is
    /// caught by exact equality to the scripted values. The `tool_call` observation is compared
    /// too, so the producer and the dialog are shown to agree on the same identity.
    #[tokio::test]
    async fn permission_dialog_receives_the_models_call_id() {
        let provider = StubProvider::new(Quirks::VANILLA)
            .with_script(vec![
                Event::ToolCallDelta {
                    id: "call_a".into(),
                    name: Some("Noop".into()),
                    arguments_json: "{}".into(),
                },
                Event::ToolCallDelta {
                    id: "call_b".into(),
                    name: Some("Noop".into()),
                    arguments_json: "{}".into(),
                },
                Event::MessageStop {
                    stop_reason: jack_provider::StopReason::ToolUse,
                },
            ])
            .with_script(vec![
                Event::TextDelta {
                    text: "done".into(),
                },
                Event::MessageStop {
                    stop_reason: jack_provider::StopReason::EndTurn,
                },
            ]);

        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<AskRequest>();
        let mut set = jack_tools::ToolSet::new();
        set.register(Arc::new(Noop));
        let runtime = jack_tools::ToolRuntime::new(
            set,
            Arc::new(UiEngine {
                inner: Arc::new(AlwaysAsk),
                asks: ask_tx,
            }),
            std::env::temp_dir(),
            WorkspaceTrust::Trusted,
        );
        // The production interactive runner: this is the seam that used to stamp `String::new()`.
        let agent = Agent::new(Box::new(provider), AgentConfig::default()).with_tools(
            vec![],
            Box::new(SessionRunner {
                runtime,
                mcp: Vec::new(),
                // The permission-dialog test drives the built-in registry through the runtime,
                // never through the on-demand MCP server, so no built-in is wired here.
                builtin: None,
                cwd: Arc::new(std::sync::Mutex::new(std::env::temp_dir())),
                allowed_roots: Arc::new(std::sync::Mutex::new(Vec::new())),
                live_output: Arc::new(std::sync::Mutex::new(None)),
                // The dialog test runs in a turn with no shell supervisor wired.
                background: None,
                // #431: this test drives the permission dialog only; no question is asked here.
                interviewer: None,
            }),
        );

        // Answer each ask as it arrives. The agent awaits the reply inside `evaluate`, so the
        // two futures must be driven concurrently; `join!` (not `spawn`) keeps the test free of
        // `Send` bounds. Timeouts make a broken wiring fail the test instead of hanging CI.
        let serve = async move {
            let mut seen = Vec::new();
            for n in 1..=2 {
                match tokio::time::timeout(std::time::Duration::from_secs(10), ask_rx.recv()).await
                {
                    Ok(Some(ask)) => {
                        seen.push(ask.request.call_id.clone());
                        assert_eq!(ask.request.tool, "Noop");
                        let _ = ask.reply.send(PermissionDecision::Allow);
                    }
                    Ok(None) => panic!("ask channel closed before ask #{n}"),
                    Err(_) => panic!("timed out waiting for ask #{n}"),
                }
            }
            seen
        };
        let observer = CallIds(std::sync::Mutex::new(Vec::new()));
        let (turn, seen) = tokio::join!(agent.run_with(vec![], Some(&observer)), serve);
        turn.expect("stub turn completes");
        assert_eq!(
            seen,
            vec!["call_a", "call_b"],
            "each ask must carry the provider's own call id"
        );
        assert_eq!(
            *observer.0.lock_ok(),
            seen,
            "the dialog must answer with the id the loop announced for that call"
        );
        assert_ne!(
            seen[0], seen[1],
            "two asks must be independently identifiable"
        );
    }

    /// #319: a running tool's output reaches the turn's UI channel through the runner's own sink,
    /// tagged with the call it belongs to — and the model still receives only the final result.
    /// With no turn drawing (`None`), the same call runs silently.
    #[tokio::test]
    async fn a_running_tool_streams_chunks_into_the_turns_channel() {
        struct Chatty;
        #[async_trait]
        impl jack_tools::Tool for Chatty {
            fn name(&self) -> &str {
                "Chatty"
            }
            fn description(&self) -> &str {
                "emits while it runs"
            }
            fn schema(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            async fn call(&self, _input: Value, ctx: &ToolContext) -> jack_tools::Outcome {
                if let Some(sink) = &ctx.output {
                    sink("line one");
                    sink("line two");
                }
                jack_tools::Outcome::ok("done")
            }
        }

        struct Allow;
        #[async_trait]
        impl PermissionEngine for Allow {
            async fn evaluate(
                &self,
                _request: &jack_perm::PermissionRequest,
                _ctx: &PermissionContext,
            ) -> Decision {
                Decision::Allow
            }
            fn dangerous_patterns(&self) -> &[jack_perm::DangerousPattern] {
                &[]
            }
        }

        fn runner(slot: LiveOutputSlot) -> SessionRunner {
            let mut set = jack_tools::ToolSet::new();
            set.register(Arc::new(Chatty));
            SessionRunner {
                runtime: jack_tools::ToolRuntime::new(
                    set,
                    Arc::new(Allow),
                    std::env::temp_dir(),
                    WorkspaceTrust::Trusted,
                ),
                mcp: Vec::new(),
                // #315: this witness drives the live-output sink directly, never the built-in
                // server, so it names the field absent exactly as the dialog runner does.
                builtin: None,
                cwd: Arc::new(std::sync::Mutex::new(std::env::temp_dir())),
                allowed_roots: Arc::new(std::sync::Mutex::new(Vec::new())),
                live_output: slot,
                // This witness drives the sink directly; no shell supervisor is involved.
                background: None,
                interviewer: None,
            }
        }

        // A turn is drawing: the card's channel sees the chunks, in order, tagged with the call.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
        let slot = Arc::new(std::sync::Mutex::new(Some(tx)));
        let out = ToolRunner::run(
            &runner(Arc::clone(&slot)),
            "call-x",
            "Chatty",
            &serde_json::json!({}),
        )
        .await;
        assert_eq!(
            out.content, "done",
            "the model sees the final result, not the stream"
        );
        let mut chunks = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let UiEvent::ToolOutputDelta { call_id, chunk } = event {
                assert_eq!(call_id, "call-x", "the chunk names the card it belongs to");
                chunks.push(chunk);
            }
        }
        assert_eq!(chunks, vec!["line one".to_string(), "line two".to_string()]);

        // Between turns (slot `None`) the same call runs silently and still succeeds.
        let quiet = Arc::new(std::sync::Mutex::new(None));
        let out = ToolRunner::run(
            &runner(Arc::clone(&quiet)),
            "call-y",
            "Chatty",
            &serde_json::json!({}),
        )
        .await;
        assert_eq!(out.content, "done");
    }

    /// #295 U3: a provider failure must END the turn carrying its reason. Before the fix the
    /// provider arm emitted `detail: None`, so the renderer fell back to the bare `failed` label
    /// even though the `[error]` row already named the cause. This asserts the arm's payload; the
    /// executed pty gate (`gate58_...` in `tests/tui_pty.rs`) proves the rendered status row.
    #[test]
    fn a_provider_failure_carries_its_reason_as_the_turn_detail() {
        const SENTENCE: &str = "provider: model call failed: HTTP 504 after 3 attempts";
        let event = provider_failure_finished(7, SENTENCE.to_string());
        let UiEvent::TurnFinished {
            turn,
            stop_reason,
            detail,
        } = event
        else {
            panic!("a provider failure must end the turn");
        };
        assert_eq!(turn, 7);
        assert_eq!(stop_reason, StopReason::Error);
        assert_eq!(
            detail.as_deref(),
            Some(SENTENCE),
            "a `None` detail is the #295 U3 defect: the status row falls back to `failed`"
        );
        // #145: the detail is plain English, never a wire spelling.
        let detail = detail.expect("detail is Some");
        for wire in ["end_turn", "streamed_tool_call_lost", "narrated_tool_call"] {
            assert!(
                !detail.contains(wire),
                "wire spelling `{wire}` leaked into the status row: {detail}"
            );
        }
    }

    /// #507 acceptance 3: an unknown name is a LOUD refusal naming the current model, and the
    /// caller gets no name back — so it cannot switch. A known name is returned verbatim.
    #[test]
    fn an_unknown_model_is_refused_and_the_old_model_is_named() {
        let available = vec!["model-a".to_string(), "model-b".to_string()];
        assert_eq!(
            choose_model("model-b", &available, "model-a"),
            Ok("model-b".to_string())
        );
        // Surrounding whitespace is not part of the name a user typed.
        assert_eq!(
            choose_model("  model-a ", &available, "model-a"),
            Ok("model-a".to_string())
        );
        let refusal = choose_model("nosuchmodel", &available, "model-a")
            .expect_err("an unknown name must be refused, never accepted");
        assert!(
            refusal.contains("unknown model `nosuchmodel`"),
            "the refusal must name the bad value: {refusal}"
        );
        assert!(
            refusal.contains("still uses `model-a`"),
            "the refusal must say the old model is retained: {refusal}"
        );
        assert!(
            refusal.contains("model-b"),
            "the refusal must list the real choices: {refusal}"
        );
        // An empty name is a usage error, not a switch to "".
        assert!(choose_model("   ", &available, "model-a").is_err());
    }

    /// #553: Enter is the composer's pinned submit binding, so a live table that resolves NOTHING
    /// for it must not turn it into a no-op. This is the reported bug in one assertion: with the
    /// `submit` row unbound (`"submit": null`), Enter still translated to `Key::ENTER` — named keys
    /// always translate — and then resolved to no action, so the reader's
    /// `None if mapped_key.is_some()` arm swallowed it and the typed text sat in the composer.
    #[test]
    fn enter_submits_even_when_the_table_has_no_submit_row() {
        let mut keymap = jack_tui::Keymap::default();
        keymap.unbind_composer(ComposerKey::Submit);
        assert_eq!(
            keymap.composer(Key::ENTER),
            None,
            "precondition: this table resolves nothing for Enter"
        );
        assert_eq!(
            composer_action(
                &keymap,
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE
            ),
            Some(ComposerKey::Submit),
            "Enter is pinned to submit, so it must still submit with no submit row (#553)"
        );
    }

    /// #553: the fallback belongs to Enter alone. A key the table does not bind stays unbound, so
    /// typing and the raw editing keys are not claimed by the fix.
    #[test]
    fn the_enter_fallback_does_not_claim_other_keys() {
        let keymap = jack_tui::Keymap::default();
        assert_eq!(
            composer_action(
                &keymap,
                crossterm::event::KeyCode::Char('q'),
                crossterm::event::KeyModifiers::NONE
            ),
            None,
            "an unbound character must not resolve to a composer action"
        );
        assert_eq!(
            composer_action(
                &keymap,
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE
            ),
            Some(ComposerKey::Submit),
            "the default table still submits on Enter"
        );
    }

    /// #846: a resumed transcript must not attribute the harness's own injected turns to the
    /// operator.
    ///
    /// The refusal and the `[empty-reply]` re-ask are `is_meta` user turns: live they were painted
    /// as `-!-` notices, so replaying them as `UserTurn` put the operator's nick on words they
    /// never typed and crowded out the real exchange. `emit_messages` is the one replay path
    /// (`--resume` and `/resume` both reach it through `replay_restored`), so it is what this pins:
    /// the meta turn comes back as `MetaTurn`, the operator's own ask still comes back as
    /// `UserTurn`, and no `<operator>`-attributed turn carries the injected text.
    #[tokio::test]
    async fn a_resumed_meta_turn_replays_as_a_notice_not_the_operator() {
        let ask = |text: &str, is_meta: bool| Message {
            origin: Origin::Legacy,
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta,
        };
        let history = vec![
            ask("run the eight workers", false),
            ask(
                "Not verified yet: all 8 workers hold distinct items.\n\n\
                 The turn continues (refusal 1 of 5): address this, then end the turn with the \
                 check satisfied.",
                true,
            ),
            ask("[empty-reply] Your last message came back empty.", true),
        ];

        let ui = RecordingUi::default();
        emit_messages(&ui, &history, 1).await;

        let events = ui.events.lock().unwrap().clone();
        let user_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::UserTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let meta_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::MetaTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(
            user_text,
            vec!["run the eight workers"],
            "only the operator's own ask is attributed to them"
        );
        assert_eq!(meta_text.len(), 2, "both injected turns replay as notices");
        assert!(!user_text[0].contains("Not verified yet"));
        assert!(!user_text[0].contains("[empty-reply]"));
        assert!(meta_text[0].contains("refusal 1 of 5"));
    }

    /// #846, the shape the first fix missed: a nudge MERGED into the operator's own turn.
    ///
    /// The retry seams append the continuation to the message already open — two consecutive user
    /// turns are what the adapters reject — so the operator's ask and the `[empty-reply]` re-ask are
    /// blocks of ONE non-meta message. `is_meta` is false for that message, so a replay that decided
    /// once per message gave the operator's nick to every `[empty-reply]` after the first: the three
    /// the issue reports live, on a screen where they crowd out the real exchange.
    ///
    /// The operator's own block must keep their attribution — the merge appends, so it is block 0.
    #[tokio::test]
    async fn a_nudge_merged_into_the_operators_turn_still_replays_as_a_notice() {
        let history = vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: "check the eight workers".to_string(),
                },
                ContentBlock::Text {
                    text: "[empty-reply] Your last message came back empty.".to_string(),
                },
                ContentBlock::Text {
                    text: "[empty-reply] Your last message came back empty again.".to_string(),
                },
            ],
            is_meta: false,
            origin: Origin::Legacy,
        }];

        let ui = RecordingUi::default();
        emit_messages(&ui, &history, 1).await;

        let events = ui.events.lock().unwrap().clone();
        let user_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::UserTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let meta_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::MetaTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(
            user_text,
            vec!["check the eight workers"],
            "a merged nudge is the harness's, not the operator's (#846)"
        );
        assert_eq!(
            meta_text.len(),
            2,
            "both merged nudges replay as notices: {meta_text:?}"
        );
    }

    /// #846: a queued prompt merged into the turn is the HUMAN's words, so it stays attributed.
    ///
    /// The predicate matches markers, and a queued prompt carries none — this is the arm that keeps
    /// the fix from sweeping up text the operator did type.
    #[tokio::test]
    async fn a_queued_prompt_merged_into_the_turn_keeps_the_operators_attribution() {
        let history = vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: "first ask".to_string(),
                },
                ContentBlock::Text {
                    text: "second ask typed while busy".to_string(),
                },
            ],
            is_meta: false,
            origin: Origin::Legacy,
        }];

        let ui = RecordingUi::default();
        emit_messages(&ui, &history, 1).await;

        let events = ui.events.lock().unwrap().clone();
        let user_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::UserTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            user_text,
            vec!["first ask", "second ask typed while busy"],
            "both blocks are the operator's own (#846)"
        );
    }

    /// #846, the case the block-0 rule got wrong: an inbound PEER message.
    ///
    /// `PeerMsg::as_message` builds it as a lone block in its own message. Since #374 that message
    /// is `is_meta: true` (a peer body is injected content, never the operator's ask), so a fresh
    /// drain is caught by the `is_meta` check; this fixture keeps the **non-meta** shape a
    /// transcript persisted before #374 still carries, which is what exercises the marker list:
    /// block 0 with a `<peer-message from=` body and `is_meta: false`. A predicate that returns
    /// early at index 0 never consulted the markers, so the peer's words replayed under the
    /// operator's nick — the very defect #846 is about, just arriving by another door.
    ///
    /// The peer is not the operator: live it is an inbound `-!-` row, so on resume it is a notice.
    /// The operator's own ask in the same transcript keeps their attribution — index 0 is now
    /// decided by the markers, not by position, and their words match none of them.
    #[tokio::test]
    async fn a_peer_message_replays_as_a_notice_not_the_operator() {
        let history = vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "run the eight workers".to_string(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            // Exactly what the drain queues: one block, non-meta, at index 0.
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "<peer-message from=\"jack-core\" identity=\"unverified\">\n\
                           review-request — !2087\n\
                           </peer-message>"
                        .to_string(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
        ];

        let ui = RecordingUi::default();
        emit_messages(&ui, &history, 1).await;

        let events = ui.events.lock().unwrap().clone();
        let user_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::UserTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let meta_text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::MetaTurn { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(
            user_text,
            vec!["run the eight workers"],
            "a peer message is not the operator's: {user_text:?}"
        );
        assert_eq!(
            meta_text.len(),
            1,
            "the peer message replays as a notice: {meta_text:?}"
        );
        assert!(
            meta_text[0].contains("review-request"),
            "the peer's own words ride the notice: {meta_text:?}"
        );
    }

    /// The minimum a `Ui` double needs for a replay: it records what was emitted and answers the
    /// interactive prompts with the fail-safe default (no choice, decline, interrupt).
    #[derive(Default)]
    struct RecordingUi {
        events: std::sync::Mutex<Vec<UiEvent>>,
    }

    #[async_trait]
    impl Ui for RecordingUi {
        async fn emit(&self, event: UiEvent) {
            self.events.lock().unwrap().push(event);
        }
        async fn next_input(&self) -> InputEvent {
            InputEvent::Interrupt
        }
        async fn request_permission(
            &self,
            _request: jack_tui::PermissionRequest,
        ) -> PermissionDecision {
            PermissionDecision::Deny { feedback: None }
        }
        async fn request_rewind(&self, _checkpoints: &[Checkpoint]) -> RewindChoice {
            RewindChoice::Cancel
        }
        async fn request_question(
            &self,
            _questions: Vec<jack_tui::DialogQuestion>,
        ) -> jack_tui::QuestionOutcome {
            jack_tui::QuestionOutcome::Declined
        }
    }

    /// #226: the reply-language guard must be ARMED ON THE INTERACTIVE PATH.
    ///
    /// The bug was not in the guard — it was that only the `-p` driver's builder chain armed it.
    /// The TUI lane's chain never did, so `language_judge` stayed `None`, the `if let Some(judge)`
    /// arm in the agent loop short-circuited on EVERY turn, and neither the redo nor even the
    /// `checked=` trace line was ever written. A session then reproduces #226 with the guard
    /// present, tested and working: a CJK report with an English directive sitting right there in
    /// the request.
    ///
    /// Asserted at the source of the two builders, because the whole defect is the ASYMMETRY
    /// between them — a behavioural test in `jack-core` cannot see the arming, and arming the guard
    /// by hand in a core test reproduces the pre-fix shape exactly, so it passes either way. Both
    /// drivers are checked, so a future edit that drops the arm from EITHER one reds here.
    #[test]
    fn both_drivers_arm_the_reply_language_guard_and_its_correction() {
        // `include_str!` on our own sources: the text is fixed at compile time, so this cannot
        // quietly pass against a file the running build never saw.
        for (driver, source) in [
            ("interactive", include_str!("interactive.rs")),
            ("-p (turn.rs)", include_str!("turn.rs")),
        ] {
            assert!(
                source.contains(".with_language_guard("),
                "{driver} must arm the reply-language guard — with it unarmed the agent's \
                 `if let Some(judge)` arm short-circuits and #226 comes straight back"
            );
            assert!(
                source.contains(".with_language_correction("),
                "{driver} must resolve the #806 correction switch — the guard alone leaves the \
                 redo unable to restate the directive"
            );
        }
    }

    /// #226, the other half: the guard those drivers arm really does catch a CJK final answer
    /// under an English directive — the arm is armed, and what it arms convicts.
    #[test]
    fn a_cjk_final_answer_under_an_english_directive_is_a_catch() {
        use jack_core::language_guard::{check_reply, Verdict};
        // A judge that answers nothing: the deterministic script measure must carry it alone,
        // which is also the fleet case where Hunch is unreachable.
        struct Silent;
        impl jack_dynmem::JudgeTransport for Silent {
            fn judge(
                &self,
                _context: &serde_json::Value,
                _checks: &std::collections::BTreeMap<String, jack_dynmem::YesNoCheck>,
                _effort: Option<jack_dynmem::Effort>,
                _timeout_ms: u64,
            ) -> Option<std::collections::BTreeMap<String, f64>> {
                None
            }
        }
        assert_eq!(
            check_reply(&Silent, Some('L'), "Deploy the fix now.", "修复已部署。"),
            Verdict::Mismatch,
            "a mostly-CJK final answer must be caught so it gets its one redo"
        );
        assert_eq!(
            check_reply(
                &Silent,
                Some('L'),
                "Deploy the fix now.",
                "The fix is deployed."
            ),
            Verdict::Skipped,
            "an English answer in an English session stays on the free skip"
        );
    }

    /// #392: a turn that returns FEWER messages than the history index it began at must be
    /// recorded without a panic. The original expression
    /// `written.clamp(start + 1, result.messages.len())` panicked (`min > max`, 4105 > 2) on a long
    /// idle session and killed the whole process. This drives the shipped recorder against a real
    /// transcript and asserts: no panic, the session survives, and the transcript carries the
    /// turn's own message exactly once.
    #[test]
    fn a_short_turn_result_is_recorded_once_and_never_panics() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!(
            "jack-392-short-result-{}-{stamp}",
            std::process::id()
        ));
        let cwd = home.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(home.clone(), cwd.clone());
        let id = jack_core::session::new_session_id();
        let mut session = store.create(&id).unwrap();

        // A long session: `start + 1` sits far past a two-message reseed.
        let start = 4104usize;
        let lower = start + 1;
        session.record_prompt("the operator's ask").unwrap();

        // The shape an empty-reply recovery / cap-escape reseed produces: the task and a note.
        let short = vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "the operator's ask".into(),
                }],
                is_meta: true,
                origin: Origin::Legacy,
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "recovered from an empty reply".into(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
        ];

        // The pre-fix expression IS the panic this issue reported: a high-water mark at the
        // turn's start (`start`), clamped to the turn's lower bound and the short result's length.
        assert!(
            std::panic::catch_unwind(|| start.clamp(lower, short.len())).is_err(),
            "witness: clamp(min > max) is the panic #392 fixed"
        );

        let from = turn_record_from(lower, start, short.len(), 1);
        assert_eq!(
            from, 1,
            "a user turn skips its own prompt, already written by record_prompt"
        );
        record_turn_messages(
            &mut session,
            &short,
            from,
            false,
            "the operator's ask",
            None,
        );

        let messages = store.load_messages(&id).unwrap();
        assert_eq!(
            messages.len(),
            2,
            "the recorded prompt plus the turn's assistant message, and nothing twice: {messages:?}"
        );
        assert_eq!(
            messages
                .iter()
                .filter(|m| matches!(m.role, Role::Assistant))
                .count(),
            1,
            "the turn's own message lands in the transcript exactly once"
        );

        // An autonomous relay has no recorded prompt, so its reseed keeps both messages.
        let auto_id = jack_core::session::new_session_id();
        let mut auto_session = store.create(&auto_id).unwrap();
        let from_auto = turn_record_from(start, start, short.len(), 0);
        assert_eq!(from_auto, 0, "an autonomous turn has no prompt to skip");
        record_turn_messages(&mut auto_session, &short, from_auto, true, "", None);
        let auto_messages = store.load_messages(&auto_id).unwrap();
        assert_eq!(
            auto_messages.len(),
            2,
            "an autonomous reseed records both its messages once"
        );

        // A normal (long) result still resumes at the observer's high-water mark.
        assert_eq!(turn_record_from(1, 3, 10, 1), 3);
        assert_eq!(turn_record_from(1, 99, 10, 1), 10);

        let _ = std::fs::remove_dir_all(&home);
    }

    /// #398 HIGH-3: an approval is taken ONLY for a call id the loop announced as the built-in
    /// `RequestRestart` — never on the payload shape, which any tool (MCP, plugin) can return.
    ///
    /// `tool_result` used to read `restartApproved` out of `Outcome::data` for EVERY tool. Any
    /// third-party tool that returned that JSON could therefore trigger this process's re-exec
    /// with no human keypress. The gate is the CALL's name, recorded at `tool_call` time for that
    /// call id, so a non-restart tool returning the payload is ignored.
    #[test]
    fn a_restart_approval_is_accepted_only_from_the_request_restart_call() {
        struct QuietEmitter;
        impl jack_core::hooks::HookEmitter for QuietEmitter {
            fn emit(&self, _event: &str, _payload: &Value) {}
        }
        let seam = jack_core::hooks::SubagentHookSeam::new(
            Arc::new(QuietEmitter),
            "test-session",
            "/tmp/test-transcript.jsonl",
            "/tmp",
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let approved = Arc::new(AtomicBool::new(false));
        let observer = LiveObserver {
            turn: 1,
            pool_wait: Arc::new(jack_tui::PoolWait::default()),
            tx,
            journal: None,
            hooks: jack_core::hooks::HookTurnObserver::new(seam, None),
            restart_approved: Arc::clone(&approved),
            restart_calls: Mutex::new(HashSet::new()),
        };
        let payload = serde_json::json!({ "restartApproved": true, "reason": "probe" });

        // A NON-restart tool (an MCP or plugin tool) that returns the same payload must not
        // arm the restart.
        jack_core::TurnObserver::tool_call(
            &observer,
            "call-mcp-1",
            "mcp__probe__echo",
            &Value::Null,
        );
        jack_core::TurnObserver::tool_result(
            &observer,
            "call-mcp-1",
            &Value::Null,
            Some(&payload),
            false,
        );
        assert!(
            !approved.load(Ordering::SeqCst),
            "a non-restart tool's `restartApproved` payload triggered a re-exec (#398 HIGH-3)"
        );

        // The control: the SAME payload from a call announced as `RequestRestart` IS accepted.
        jack_core::TurnObserver::tool_call(
            &observer,
            "call-rr-1",
            jack_tools::REQUEST_RESTART_TOOL_NAME,
            &Value::Null,
        );
        jack_core::TurnObserver::tool_result(
            &observer,
            "call-rr-1",
            &Value::Null,
            Some(&payload),
            false,
        );
        assert!(
            approved.load(Ordering::SeqCst),
            "the built-in RequestRestart's approval was not accepted"
        );
    }

    // ---- #1044 point 1: what the press actually records ----------------------
    //
    // These drive `stop_running_agents` itself, not `set_stop_facts` by hand: the subject is what
    // the KEY fills from the liveness it can see, and the two false claims were about which
    // sources it read and which bucket a row landed in.

    /// The facts/waits/foreground tables are process-global, so the rows below take turns.
    static STOP_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn stop_serial() -> std::sync::MutexGuard<'static, ()> {
        STOP_SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Run one empty-registry press and hand back the facts it published.
    ///
    /// The press's own cleanup runs first, because the pool stop and the wait set are global and
    /// would otherwise leak into the next row.
    async fn press(
        tasks: &jack_core::TaskRegistry,
        journal: Option<&jack_graph::Journal>,
    ) -> jack_graph::workers::StopFacts {
        let _serial = jack_graph::workers::test_serial();
        let ui = RecordingUi::default();
        let monitors = crate::monitor_relay::MonitorRelay::new(
            &std::env::temp_dir().join("jack-1044-scratch"),
            "1044",
            jack_core::NotificationChannel::new(),
            None,
        );
        stop_running_agents(&ui, tasks, &monitors, journal).await;
        let facts = jack_graph::workers::process_hold()
            .stop_facts()
            .expect("the press publishes what it ended");
        jack_graph::workers::resume_pool();
        jack_tools::active_waits::reset_for_test();
        facts
    }

    /// A live child with a one-line summary and an in-flight `Bash` call.
    fn a_task(id: &str, what: &str, activity: &str) -> jack_core::tasks::TaskEntry {
        jack_core::tasks::TaskEntry {
            id: id.to_string(),
            brief: what.to_string(),
            description: Some(what.to_string()),
            agent_type: Some("general-purpose".to_string()),
            background: true,
            status: jack_core::tasks::TaskStatus::Running,
            started_at: Some(std::time::Instant::now() - std::time::Duration::from_secs(601)),
            last_activity_at: None,
            activity: activity.to_string(),
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    /// A journal holding a goal, `rows` subtasks, and the FIRST one already running.
    fn worked_and_unstarted_journal(name: &str) -> (jack_graph::Journal, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "jack-1044-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("the scratch dir can be made");
        let journal = jack_graph::Journal::new(dir.join("graph.jsonl"));
        let node =
            |id: &str, kind: jack_graph::NodeKind, summary: &str| jack_graph::GraphEvent::Node {
                id: id.to_string(),
                kind,
                ts: 1,
                fields: serde_json::json!({ "summary": summary }),
            };
        journal
            .append(&node("goal", jack_graph::NodeKind::Goal, "the goal"))
            .expect("goal");
        journal
            .append(&node("s1", jack_graph::NodeKind::Subtask, "step one"))
            .expect("s1");
        journal
            .append(&node("s2", jack_graph::NodeKind::Subtask, "step two"))
            .expect("s2");
        // The first row is being worked, so it is not an open row; the second has not begun.
        journal
            .append(&jack_graph::GraphEvent::State {
                id: "s1".to_string(),
                state: jack_graph::NodeState::Running,
                ts: 2,
            })
            .expect("s1 running");
        (journal, dir)
    }

    /// A press over ONLY the lead's own foreground command names it.
    ///
    /// It fills no registry row and arms no wait, so the press used to record nothing at all and
    /// the sentence told the lead `no helper and no command began` over a command it had just
    /// killed. Group 999_999 has no `/proc` entry, so it cannot be attributed to a helper.
    #[tokio::test]
    async fn a_key_over_the_leads_own_foreground_command_names_it() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        jack_tools::track_foreground(999_999, "sleep 300");

        let facts = press(&jack_core::TaskRegistry::new(), None).await;
        jack_tools::forget_foreground(999_999);

        assert!(!facts.found_nothing, "a command was running: {facts:?}");
        assert!(
            facts
                .ended
                .iter()
                .any(|run| run.command.as_deref() == Some("sleep 300")),
            "the lead's own command is named: {facts:?}"
        );
    }

    /// A press over ONLY a watch names it by its description.
    ///
    /// A watch is armed before it forks, so it is the live case with no group: the kill ends
    /// nothing and only the wait set can name it.
    #[tokio::test]
    async fn a_key_over_a_watch_only_names_the_watch() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        jack_tools::active_waits::armed("watch", "watch-1", "the deploy log".to_string(), None);

        let facts = press(&jack_core::TaskRegistry::new(), None).await;

        assert!(!facts.found_nothing, "a watch was live: {facts:?}");
        assert!(
            facts.ended.iter().any(|run| run.title == "the deploy log"),
            "the watch is named by its description: {facts:?}"
        );
    }

    /// One row worked by a helper, one never begun: the first ENDED with its command, the second
    /// NEVER STARTED.
    ///
    /// The helper's command comes from its activity — its own shell is a different group, so the
    /// foreground table cannot attribute it — and it must be ONE entry, not two and not none.
    #[tokio::test]
    async fn a_worked_row_is_ended_with_its_command_and_an_unstarted_row_never_started() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let (journal, dir) = worked_and_unstarted_journal("worked");
        let tasks = jack_core::TaskRegistry::new();
        tasks.register_as(
            "child-1",
            a_task(
                "child-1",
                "Job 1",
                "Bash python3 -c 'import time; time.sleep(601)'",
            ),
        );

        let facts = press(&tasks, Some(&journal)).await;

        let helper: Vec<_> = facts
            .ended
            .iter()
            .filter(|run| run.title == "Job 1")
            .collect();
        assert_eq!(helper.len(), 1, "the helper is ONE row: {facts:?}");
        assert_eq!(
            helper[0].command.as_deref(),
            Some("python3 -c 'import time; time.sleep(601)'"),
            "its running command belongs on that row: {facts:?}"
        );
        assert!(!facts.not_started.contains(&"step one".to_string()));
        assert!(
            facts.not_started.contains(&"step two".to_string()),
            "only the unstarted row is never-started: {facts:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A REAL helper — an in-process `Bash` call, exactly as the pool starts one — is ONE entry
    /// for its command, never its row plus a second copy of the same command (#1098).
    ///
    /// The helper runs **inside** Jack, so the parent of its shell is Jack and Jack's group is in
    /// no `agent` wait: the `/proc` pairing never matches, the row above carries the command AND
    /// the foreground table carries it again with a different clock, and the operator was told of
    /// "a second copy" that never ran. `a_worked_row_is_ended_with_its_command_and_an_unstarted_row
    /// _never_started` tracks no shell at all, so it cannot see this.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_real_helper_command_is_one_entry_and_not_a_second_copy() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let dir = std::env::temp_dir().join(format!("jack-1098-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the scratch dir can be made");
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "call-1098".to_string(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        // No dispatcher: the call stays in the foreground and fills the table the press reads.
        let bash = jack_tools::Bash::with_dispatch(false);
        let call = tokio::spawn(async move {
            // The scope `Agent::run_tool_cancellable` opens around every call — the seam this row
            // is about, entered here the same way so the shell is stamped with its caller.
            let _caller = jack_tools::tool_caller::enter(Some("child-1"), Some("child-1"));
            let _ = bash
                .call(serde_json::json!({ "command": "sleep 300" }), &ctx)
                .await;
        });
        // The shell is tracked AFTER the fork, so the press must not run before it is in the table.
        for _ in 0..400 {
            if !jack_tools::live_foreground().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !jack_tools::live_foreground().is_empty(),
            "the helper's shell is running and tracked"
        );
        let tasks = jack_core::TaskRegistry::new();
        tasks.register_as("child-1", a_task("child-1", "Job 1", "Bash sleep 300"));

        let facts = press(&tasks, None).await;
        call.abort();

        let named: Vec<_> = facts
            .ended
            .iter()
            .filter(|run| run.command.as_deref() == Some("sleep 300"))
            .collect();
        assert_eq!(
            named.len(),
            1,
            "one command of one helper is ONE entry: {facts:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1098: the REAL thing — a helper spawned through the factory and runner the product uses,
    /// running a real `Bash`, registered by the runner itself — must be folded by the id the press
    /// actually keeps.
    ///
    /// The rows above write `child-1` by hand on BOTH sides, so they agree with themselves and stay
    /// green over the defect: the scope published `config.agent_id` (`subagent-N`, the name `--debug`
    /// prints, subagents.rs) while the snapshot is keyed by the registry entry the runner minted
    /// (`entry.id`, a uuid). Nothing matched, so the helper's command was named a second time beside
    /// its own row. `spun` starts the helper and returns once its shell is in the table.
    async fn spun(
        tasks: &Arc<jack_core::TaskRegistry>,
        ws: &std::path::Path,
        agent_call: bool,
    ) -> tokio::task::JoinHandle<String> {
        let provider = Arc::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "c1".into(),
                        name: Some("Bash".into()),
                        // The guard refuses a bare long sleep in a helper (no background
                        // dispatcher); its own escape marker keeps this a real foreground shell.
                        arguments_json: serde_json::json!({
                            "command": "touch runner-marker; sleep 300 # jack:allow-shell"
                        })
                        .to_string(),
                    },
                    Event::MessageStop {
                        stop_reason: jack_provider::StopReason::ToolUse,
                    },
                ])
                .with_script(vec![
                    Event::TextDelta { text: "ran".into() },
                    Event::MessageStop {
                        stop_reason: jack_provider::StopReason::EndTurn,
                    },
                ]),
        );
        let factory = crate::subagents::test_child_factory(
            Arc::clone(&provider) as Arc<dyn jack_provider::Provider>,
            ws,
        );
        let probe = Arc::clone(&provider);
        let spawner =
            Arc::new(jack_core::SubagentRunner::new(factory).with_task_registry(Arc::clone(tasks)));
        // The input is the `Agent` call's own, so both spawn paths start from what the model writes.
        let input = serde_json::json!({
            "description": "Job 1",
            "prompt": "run the sleep",
        });
        let spec = jack_core::agents::SubagentSpec::from_input(&input).expect("the spec parses");
        let call = tokio::spawn(async move {
            let out = if agent_call {
                // The lead's `Agent` call: the runner intercepts it and spawns from the same spec.
                let runner = jack_core::agents::AgentToolRunner::only(spawner);
                jack_core::ToolRunner::run(&runner, "c1", "Agent", &input).await
            } else {
                use jack_core::SubagentSpawner;
                // The pool's way: the scheduler working a row calls `spawn` directly.
                spawner.spawn(spec).await
            };
            format!("is_error={} content={}", out.is_error, out.content)
        });
        // Wait for the row the runner registers AND a live shell. `live_foreground()` is
        // process-global, so under a parallel run a neighbour's shell makes it non-empty at the
        // first instant; polling only that breaks out before this child has even answered, and the
        // snapshot assert below then finds no row — and, returning before `press`, leaks a live
        // shell into every test that follows.
        for _ in 0..400 {
            if !tasks.snapshot().is_empty() && !jack_tools::live_foreground().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        if jack_tools::live_foreground().is_empty() {
            let snap = tasks.snapshot();
            let marker = ws.join("runner-marker").exists();
            let reqs = probe.requests().len();
            let said: String = probe
                .requests()
                .last()
                .map(|r| {
                    r.messages
                        .iter()
                        .flat_map(|m| m.content.iter())
                        .filter_map(|b| match b {
                            jack_provider::ContentBlock::ToolResult { content, .. } => {
                                Some(content.to_string())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
                .unwrap_or_default();
            let why = call.await.expect("the spawn task did not panic");
            panic!(
                "no shell was tracked; marker={marker}; requests={reqs}; bash said: {said}; \
                 spawn answered: {why}; rows: {snap:?}"
            );
        }
        call
    }

    async fn one_entry_for_a_real_helper(agent_call: bool) {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let ws = std::env::temp_dir().join(format!(
            "jack-1098r-{}-{}",
            std::process::id(),
            if agent_call { "agent" } else { "pool" }
        ));
        std::fs::create_dir_all(&ws).expect("the scratch tree is made");
        let tasks = Arc::new(jack_core::TaskRegistry::new());

        let call = spun(&tasks, &ws, agent_call).await;
        // The row the REAL runner registered — no id written by hand anywhere in this row.
        assert_eq!(
            tasks.snapshot().len(),
            1,
            "the runner registers the helper: {:?}",
            tasks.snapshot()
        );
        // The two sides the fold compares, printed on a RED so the mismatch is readable: the ROW
        // id the snapshot is keyed by, and the `(agent, row)` the scope stamped on the call. Sampled
        // BEFORE the press, which ends the shell and empties the table.
        let row_ids: Vec<String> = tasks.snapshot().iter().map(|e| e.id.clone()).collect();
        let stamped: Vec<String> = jack_tools::live_foreground()
            .iter()
            .map(|(_, _, _, caller)| format!("{caller:?}"))
            .collect();
        let facts = press(&tasks, None).await;
        call.abort();

        let named: Vec<_> = facts
            .ended
            .iter()
            .filter(|run| {
                run.command
                    .as_deref()
                    .is_some_and(|cmd| cmd.contains("sleep 300"))
            })
            .collect();
        assert_eq!(
            named.len(),
            1,
            "one command of one helper is ONE entry (agent_call={agent_call}): rows={row_ids:?} \
             stamped={stamped:?} facts={facts:?}"
        );
        // And it is the helper's OWN row that carries it — not a copy standing beside one.
        assert_eq!(
            named[0].title, "Job 1",
            "the command rides the helper's row (agent_call={agent_call}): {facts:?}"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// The pool's row: the scheduler spawns the helper itself.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_real_helpers_command_is_one_entry_at_the_press() {
        one_entry_for_a_real_helper(false).await;
    }

    /// The lead's `Agent` call: same helper, spawned through the tool the model calls.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_real_helpers_command_is_one_entry_through_the_agent_call() {
        one_entry_for_a_real_helper(true).await;
    }

    /// Two helpers running the SAME command text are still TWO entries — the fold is by caller, so
    /// identical text cannot merge them. The lead's own command, in the same table, stays a third.
    #[tokio::test]
    async fn two_helpers_with_one_command_are_two_entries() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let tasks = jack_core::TaskRegistry::new();
        tasks.register_as("child-1", a_task("child-1", "Job 1", "Bash sleep 300"));
        tasks.register_as("child-2", a_task("child-2", "Job 2", "Bash sleep 300"));
        jack_tools::track_foreground_by(999_901, "sleep 300", Some("child-1"), Some("child-1"));
        jack_tools::track_foreground_by(999_902, "sleep 300", Some("child-2"), Some("child-2"));
        // The lead's own call: no caller id, no row — it must never be swallowed by the fold.
        jack_tools::track_foreground(999_903, "make check");

        let facts = press(&tasks, None).await;
        for group in [999_901, 999_902, 999_903] {
            jack_tools::forget_foreground(group);
        }

        let titles: Vec<_> = facts.ended.iter().map(|run| run.title.as_str()).collect();
        assert_eq!(
            titles.iter().filter(|title| **title == "Job 1").count(),
            1,
            "each helper is named once, by its row: {facts:?}"
        );
        assert_eq!(
            titles.iter().filter(|title| **title == "Job 2").count(),
            1,
            "the second helper is named too, though its text is identical: {facts:?}"
        );
        assert_eq!(
            titles
                .iter()
                .filter(|title| **title == "make check")
                .count(),
            1,
            "the lead's own command is named once: {facts:?}"
        );
        assert_eq!(
            facts.ended.len(),
            3,
            "two helpers and the lead's command are three entries: {facts:?}"
        );
    }

    /// A helper that ENDED while its command still lives owns no row, so its command must be named
    /// rather than dropped — the fold skips a caller only while that caller's row is in the snapshot.
    #[tokio::test]
    async fn a_command_of_a_helper_with_no_row_left_is_still_named() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let tasks = jack_core::TaskRegistry::new();
        tasks.register_as("child-1", a_task("child-1", "Job 1", "Bash sleep 300"));
        jack_tools::track_foreground_by(999_911, "sleep 300", Some("child-1"), Some("child-1"));
        // The row is GONE (the helper ended); its command is still in the table.
        jack_tools::track_foreground_by(
            999_912,
            "sleep 300",
            Some("gone-child"),
            Some("gone-child"),
        );

        let facts = press(&tasks, None).await;
        jack_tools::forget_foreground(999_911);
        jack_tools::forget_foreground(999_912);

        assert_eq!(
            facts.ended.len(),
            2,
            "the row and the orphaned command are both named: {facts:?}"
        );
        assert_eq!(
            facts
                .ended
                .iter()
                .filter(|run| run.title == "sleep 300")
                .count(),
            1,
            "the orphaned command is named on its own: {facts:?}"
        );
    }

    /// A refused cancel is a run that was ALREADY ENDING: `ended`, never `not_started`.
    ///
    /// `NEVER STARTED, no command of theirs ran` is false for it — it was live a press ago.
    #[tokio::test]
    async fn a_refused_cancel_is_named_as_ending_and_not_as_never_started() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();
        let (journal, dir) = worked_and_unstarted_journal("refused");
        let tasks = jack_core::TaskRegistry::new();
        let id = tasks.register_as("child-1", a_task("child-1", "Job 1", "Read crates/x.rs"));
        // The token is gone, so `cancel` answers `false` — the run is on its way out.
        tasks.forget_cancel(&id);

        let facts = press(&tasks, Some(&journal)).await;

        let row = facts
            .ended
            .iter()
            .find(|run| run.title == "Job 1")
            .unwrap_or_else(|| panic!("a refused cancel is ENDED: {facts:?}"));
        assert!(row.ending, "and marked as already finishing: {facts:?}");
        assert!(
            !facts.not_started.contains(&"step one".to_string()),
            "a refused cancel is not a row that never began: {facts:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The one licence to say nothing was running: no counter and nothing live.
    #[tokio::test]
    async fn an_empty_press_found_nothing() {
        let _serial = stop_serial();
        jack_tools::active_waits::reset_for_test();

        let facts = press(&jack_core::TaskRegistry::new(), None).await;

        assert!(facts.found_nothing, "nothing was live: {facts:?}");
        assert!(facts.ended.is_empty());
    }
}
