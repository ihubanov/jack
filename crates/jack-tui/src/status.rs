//! The status row and the structured statusline payload.
//!
//! Four register rows live here (`docs/tui-implementation-plan.md`):
//!
//! - **T-34** — the **structured statusline payload** handed to a user-supplied command. The
//!   field list is `docs/spec/tui/statusline.md`, which reconciles `HARNESS_AGENT_PROMPTS` §7 (the
//!   `statusline-setup` sub-agent's observed contract, `P-28`) with `TUI_ARCHITECTURE_SPEC` §7.2
//!   (`T-34`). **This module implements exactly that list**; where §7.2 supplied a field §7 does
//!   not have (`cost`, `mode`) it is deliberately absent, and the spec page says so.
//! - **T-09** — per-turn metrics: elapsed, output tokens, tokens/sec, time-to-first-token.
//! - **T-32** — a spinner **verb chosen once per turn**, plus elapsed/​tokens/​tokens-per-sec.
//! - **T-33** — a terse **idle** status line when no turn is running.
//!
//! ## Colour
//!
//! This module names **no colour** (T-02): it produces a [`Row`] of [`Segment`]s, each tagged
//! with the [`Token`] it should be drawn in. The drawing edge resolves the token via the theme.
//! `tests` asserts the file names no literal colour type (it must ask the theme instead), so the
//! rule is a property, not a habit — a substring check over the whole file, prose included, which
//! is why this sentence describes the rule without spelling the forbidden token out.
//!
//! ## Hints are derived, never hardcoded
//!
//! The idle row's key hints come from [`keymap`] — the operator's rule (#145): *a hint that
//! advertises a dead key is the mistake he saw*. This module never writes a hint string of its
//! own; if the keymap exposes no hints yet (`T-50` is `jack-tui-pane`'s row), the idle row draws
//! **nothing** rather than a lie — the same choice the old `effort_status_token` made when it
//! stopped drawing `/effort`.
//!
//! **Restorable again (#213).** The token ends in **`/effort`**, and `/effort` is now **intercepted
//! and answered by Jack** — the reason it was withheld (#145: the control did not exist) is gone, so
//! drawing it advertises a command that is real. Wiring it into the status row needs the resolved
//! effort level to reach the renderer (a `TuiUi` setter), which is the remaining step; the widget
//! still matches its pinned string. The `? for shortcuts` hint stays dropped — there is
//! still no shortcuts overlay to open.

use std::cmp::min;

use crate::theme::Token;
use serde::Serialize;

// ---------------------------------------------------------------------------------------------
// T-34 — the statusline payload (`docs/spec/tui/statusline.md` §1)
// ---------------------------------------------------------------------------------------------

/// The model, as the payload spells it: an object, not a bare string
/// (`statusline.md` §2, disagreement 1 — §7 wins: a string loses `id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    /// Model id.
    pub id: String,
    /// Display name.
    pub display_name: String,
}

/// Working directories (`statusline.md` §2, disagreement 2 — §7's three fields; `projectName` is
/// `basename(project_dir)` and `cwd` is `current_dir`, so neither is a separate field).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspace {
    /// Current working directory.
    pub current_dir: String,
    /// Project root.
    pub project_dir: String,
    /// Extra directories added via `/add-dir`.
    pub added_dirs: Vec<String>,
}

/// The active output style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputStyle {
    /// Style name.
    pub name: String,
}

/// Context-window state (`statusline.md` §2, disagreement 3 — §7's six keys; §7.2's `used`/`max`/
/// `pct` are the same quantities under shorter names).
///
/// The `Option`s are the observed schema's `null`-able fields, carried as `null` — **not** dropped
/// and **not** zeroed, because "unknown" and "zero" are different claims.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContextWindow {
    /// Total input tokens so far.
    pub total_input_tokens: u64,
    /// Total output tokens so far.
    pub total_output_tokens: u64,
    /// The window size.
    pub context_window_size: u64,
    /// Current per-request usage, or `null`.
    pub current_usage: Option<serde_json::Value>,
    /// Used percentage, or `null` when it cannot be computed.
    pub used_percentage: Option<f64>,
    /// Remaining percentage, or `null`.
    pub remaining_percentage: Option<f64>,
}

/// Rate-limit windows, when the provider reports them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RateLimits {
    /// The five-hour window.
    pub five_hour: serde_json::Value,
    /// The seven-day window.
    pub seven_day: serde_json::Value,
}

/// Vim editor mode, when vim keys are on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Vim {
    /// `INSERT` or `NORMAL`.
    pub mode: String,
}

/// The active sub-agent, when one is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Agent {
    /// Name.
    pub name: String,
    /// Type.
    #[serde(rename = "type")]
    pub kind: String,
}

/// A git worktree, when in one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Worktree {
    /// Name.
    pub name: String,
    /// Path.
    pub path: String,
    /// Branch.
    pub branch: String,
}

/// **The** statusline payload — exactly the field list in `docs/spec/tui/statusline.md` §1.
///
/// Serialised to the object a `statusLine` command receives on stdin. Field names and
/// shapes are the reconciled contract; an added field is a spec change, made in the spec page first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatuslinePayload {
    /// Unique session id.
    pub session_id: String,
    /// Human-readable session name (`/rename`), if set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Path to the on-disk transcript.
    pub transcript_path: String,
    /// Current working directory.
    pub cwd: String,
    /// The configured model.
    pub model: Model,
    /// Working directories.
    pub workspace: Workspace,
    /// App version.
    pub version: String,
    /// Active output style.
    pub output_style: OutputStyle,
    /// Context-window state.
    pub context_window: ContextWindow,
    /// Rate-limit state, if reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<RateLimits>,
    /// Vim mode, if vim keys are on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vim: Option<Vim>,
    /// The active sub-agent, if one is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// The current git worktree, if in one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
}

impl StatuslinePayload {
    /// The payload as the JSON the formatter receives.
    ///
    /// # Errors
    /// Never in practice (no map keys, no non-string types that can fail); the `Result` mirrors
    /// `serde_json`'s signature so the caller is forced to handle it rather than `unwrap` at a
    /// boundary.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Hand the payload to a user-supplied `statusLine` command as JSON on **stdin**, returning the
/// command's stdout (the row the user wants drawn).
///
/// # Errors
/// A spawn failure or a non-zero exit is reported with the command's own stderr, so a broken
/// formatter is diagnosable rather than silently blank.
pub fn run_statusline_command(
    command: &str,
    payload: &StatuslinePayload,
) -> std::io::Result<String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        stdin.write_all(payload.to_json().unwrap_or_default().as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "statusLine command exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---------------------------------------------------------------------------------------------
// T-09 / T-32 — per-turn metrics and the once-per-turn spinner verb
// ---------------------------------------------------------------------------------------------

/// The clock and the token estimate are revealed only after this long: a quicker turn's row is
/// the verb alone, so numbers never flicker under a turn that is already finishing.
pub const ELAPSED_REVEAL_MS: u64 = 30_000;

/// The verb turns red once this long passes with no new streamed token — the stall cue (~3 s).
pub const STALL_AFTER_MS: u64 = 3_000;

/// Per-turn metrics (T-09). All optional: a value not yet known is `None`, never `0` — a spinner
/// showing `0 tok/s` before the first token is a different (false) claim from "not measured yet".
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TurnMetrics {
    /// Milliseconds since the turn started.
    pub elapsed_ms: u64,
    /// Prompt (input) tokens for the turn's current model call, as the provider reported them.
    pub input_tokens: u64,
    /// Completion (output) tokens for the turn's current model call.
    pub output_tokens: u64,
    /// Milliseconds from submit to the first streamed token, once known.
    pub time_to_first_token_ms: Option<u64>,
    /// Turn-relative instant (ms) of the most recent new token; `None` before the first one. The
    /// stall cue measures silence from here — before any token, silence is measured from the start.
    pub last_token_at_ms: Option<u64>,
    /// Context-window **used percentage** (0–100), i.e. the statusline payload's `used_percentage`
    /// (`docs/spec/tui/statusline.md` §1). `None` until a usage frame arrives **and** the window is
    /// known, so the row draws nothing rather than a fabricated `0%`.
    pub context_used_pct: Option<f64>,
}

impl TurnMetrics {
    /// Output tokens per second, or `None` before it is meaningful (no elapsed time yet).
    #[must_use]
    pub fn tokens_per_sec(&self) -> Option<f64> {
        if self.elapsed_ms == 0 {
            return None;
        }
        Some(self.output_tokens as f64 / (self.elapsed_ms as f64 / 1000.0))
    }

    /// The stall cue: [`STALL_AFTER_MS`] of silence. Before the first token the silence is measured
    /// from the turn's start, so a turn that never streams goes red on the same clock.
    #[must_use]
    pub fn is_stalled(&self) -> bool {
        let last = self.last_token_at_ms.unwrap_or(0);
        self.elapsed_ms.saturating_sub(last) >= STALL_AFTER_MS
    }
}

/// The spinner verbs, chosen **once per turn** (T-32) so the verb does not flicker mid-turn.
///
/// The set is Jack's own — the verbs are not reproduced from any capture; the
/// *stability* is the behaviour (one verb for the life of a turn), and that is what is pinned.
pub const SPINNER_VERBS: [&str; 4] = ["Working", "Thinking", "Reading", "Writing"];

/// Pick a verb for a turn — deterministic in the turn id, so a redraw never changes it (T-32).
#[must_use]
pub fn spinner_verb(turn: u64) -> &'static str {
    SPINNER_VERBS[(turn as usize) % SPINNER_VERBS.len()]
}

/// The spinner's ring (#766, final operator spec 2026-12-04): a dot climbing through ever-larger
/// rings — `.` `ₒ` `∘` `ᵒ` `°` — and back down the other side, so the mark reads as one breathing
/// cell travelling round a small circle. Eight steps, looping.
///
/// `ₒ` is U+2092 (subscript o), `∘` U+2218 (ring operator), `ᵒ` U+1D52 (superscript o), `°` U+00B0
/// (degree). Chosen by the operator watching a live demo of the candidates; the degree sign is NOT
/// the uppercase `O` of the first draft, which read as a different, heavier mark.
const CYCLE: [&str; 8] = [
    ".", "\u{2092}", "\u{2218}", "\u{1d52}", "\u{b0}", "\u{1d52}", "\u{2218}", "\u{2092}",
];

/// The `wave3o` ring: the same climb with an `o` either side of the peak, for a heavier lit cell.
const CYCLE_O: [&str; 10] = [
    ".", "\u{2092}", "\u{2218}", "o", "\u{1d52}", "\u{b0}", "\u{1d52}", "o", "\u{2218}", "\u{2092}",
];

/// The default `wave3` frames: eight steps of the ring, three cells each, cell `i` carrying
/// `cycle[(t + i) % 8]` so the wave rolls left as the breath climbs.
pub const SPINNER_FRAMES: [&str; 8] = [
    ".\u{2092}\u{2218}",
    "\u{2092}\u{2218}\u{1d52}",
    "\u{2218}\u{1d52}\u{b0}",
    "\u{1d52}\u{b0}\u{1d52}",
    "\u{b0}\u{1d52}\u{2218}",
    "\u{1d52}\u{2218}\u{2092}",
    "\u{2218}\u{2092}.",
    "\u{2092}.\u{2092}",
];

/// The `wave1` frames: one cell breathing through the ring.
const FRAMES_1: [&str; 8] = CYCLE;

/// The `wave5` frames: five cells, cell `i` carrying `cycle[(t + i) % 8]`.
const FRAMES_5: [&str; 8] = [
    ".\u{2092}\u{2218}\u{1d52}\u{b0}",
    "\u{2092}\u{2218}\u{1d52}\u{b0}\u{1d52}",
    "\u{2218}\u{1d52}\u{b0}\u{1d52}\u{2218}",
    "\u{1d52}\u{b0}\u{1d52}\u{2218}\u{2092}",
    "\u{b0}\u{1d52}\u{2218}\u{2092}.",
    "\u{1d52}\u{2218}\u{2092}.\u{2092}",
    "\u{2218}\u{2092}.\u{2092}\u{2218}",
    "\u{2092}.\u{2092}\u{2218}\u{1d52}",
];

/// The `wave3o` frames: three cells from the heavier ring, one step of it per frame.
const FRAMES_3O: [&str; 10] = [
    ".\u{2092}\u{2218}",
    "\u{2092}\u{2218}o",
    "\u{2218}o\u{1d52}",
    "o\u{1d52}\u{b0}",
    "\u{1d52}\u{b0}\u{1d52}",
    "\u{b0}\u{1d52}o",
    "\u{1d52}o\u{2218}",
    "o\u{2218}\u{2092}",
    "\u{2218}\u{2092}.",
    "\u{2092}.\u{2092}",
];

/// Which wave the session asked for (#766's setting). Every variant shares the 120 ms step and the
/// same ring; they differ only in width and in whether `o` is used at the peak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spinner {
    /// One cell breathing through the ring (`wave1`).
    Wave1,
    /// Three cells (`wave3`) — the default and the operator's pick.
    Wave3,
    /// Three cells with `o` at the peak (`wave3o`).
    Wave3o,
    /// Five cells (`wave5`).
    Wave5,
    /// Reduced motion: a fixed `.ₒ∘`, never advancing.
    Static,
}

/// The environment variable that selects a [`Spinner`] variant (`JACK_SPINNER`). Unset — or any
/// unrecognised value — is [`Spinner::Wave3`], the operator's default; a bad value therefore costs
/// the default mark rather than the spinner.
pub const SPINNER_ENV: &str = "JACK_SPINNER";

/// The green ramp the operator approved with the demo: 256-colour indices, dark at the floor of the
/// breath rising to acid green at the peak (#766's `SHADES`). Brightness follows the glyph's own
/// height in the ring, so the mark glows as it climbs and dims as it falls.
pub const SPINNER_SHADES: [u8; 9] = [22, 28, 34, 40, 46, 82, 118, 154, 190];

/// The shade held for every cell under reduced motion — the ramp's acid green, mid-length so it
/// reads as the operator's colour rather than either extreme of a fade that is not happening.
pub const SPINNER_STATIC_SHADE: u8 = 118;

impl Spinner {
    /// Parse a setting value. Case- and space-insensitive, because it is typed by a person.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wave1" => Spinner::Wave1,
            "wave3o" => Spinner::Wave3o,
            "wave5" => Spinner::Wave5,
            "static" => Spinner::Static,
            _ => Spinner::Wave3,
        }
    }

    /// The session's variant, from [`SPINNER_ENV`]. A blank value is the default, so an inherited
    /// export can be switched off from the command line the way `NO_COLOR=` disarms `NO_COLOR`.
    #[must_use]
    pub fn from_env() -> Self {
        std::env::var(SPINNER_ENV).map_or(Spinner::Wave3, |v| Spinner::parse(&v))
    }

    /// Whether this variant holds still.
    #[must_use]
    pub fn is_static(self) -> bool {
        self == Spinner::Static
    }

    /// The frames this variant cycles, in order.
    #[must_use]
    pub fn frames(self) -> &'static [&'static str] {
        match self {
            Spinner::Wave1 => &FRAMES_1,
            Spinner::Wave3o => &FRAMES_3O,
            Spinner::Wave5 => &FRAMES_5,
            // `static` shows the first frame of the default and never advances.
            Spinner::Wave3 | Spinner::Static => &SPINNER_FRAMES,
        }
    }

    /// The glyph ring this variant walks, and how many cells wide it is drawn.
    #[must_use]
    fn ring(self) -> (&'static [&'static str], usize) {
        match self {
            Spinner::Wave1 => (&CYCLE, 1),
            Spinner::Wave3o => (&CYCLE_O, 3),
            Spinner::Wave5 => (&CYCLE, 5),
            // `static` shows the first frame of the default and never advances.
            Spinner::Wave3 | Spinner::Static => (&CYCLE, 3),
        }
    }

    /// The frame for a turn `elapsed_ms` in — one step per 120 ms, frozen when `static`.
    ///
    /// Pure in `elapsed_ms`, so a capture harness that pins the clock gets a reproducible frame.
    /// Every frame of one variant is the same cell width, so the row cannot jitter and the verb
    /// after it never shifts.
    #[must_use]
    pub fn frame(self, elapsed_ms: u64) -> &'static str {
        let frames = self.frames();
        if self.is_static() {
            return frames[0];
        }
        frames[(elapsed_ms / 120) as usize % frames.len()]
    }

    /// The mark as (`glyph`, `shade`) per cell — the smooth form, at any instant.
    ///
    /// Two independent clocks run here, which is the whole point of the operator's `0.12 smooth`:
    /// the GLYPH steps in whole 120 ms units, while the SHADE eases continuously along
    /// [`SPINNER_SHADES`] on the fractional remainder, so the mark glows up and dims down between
    /// steps instead of jumping. Brightness follows the glyph's height in the ring: the floor `.`
    /// is the darkest shade and the peak `°` the brightest.
    ///
    /// Both come from `elapsed_ms`, never from a frame counter, so a dropped repaint can never
    /// lose a glyph step — a late frame simply lands further along, where it already should be.
    /// `static` returns one shade for every cell, because a fade that never moves reads as noise.
    #[must_use]
    pub fn cells(self, elapsed_ms: u64) -> Vec<(&'static str, u8)> {
        let (ring, width) = self.ring();
        let n = ring.len();
        if self.is_static() {
            return (0..width)
                .map(|_| (ring[0], SPINNER_STATIC_SHADE))
                .collect();
        }
        let phase = elapsed_ms as f64 / 120.0;
        let step = phase.floor() as usize;
        let frac = phase - phase.floor();
        (0..width)
            .map(|i| {
                let k = (step + i) % n;
                // Distance from the floor of the ring, eased by however far the fade has travelled
                // toward the next cell — the demo's `h`, and the same ramp index it rounds to.
                let h = (1.0 - frac) * min(k, n - k) as f64
                    + frac * min((k + 1) % n, n - (k + 1) % n) as f64;
                let shade = SPINNER_SHADES[(2.0 + h * 1.6).round().clamp(0.0, 8.0) as usize];
                (ring[k], shade)
            })
            .collect()
    }
}

/// The frame a reduced-motion session shows instead of an animation (#766): the whole first frame,
/// so the mark still reads as the same three-cell breathing dot rather than a lone character.
pub const SPINNER_STATIC: &str = SPINNER_FRAMES[0];

/// The spinner frame for a turn that has been running `elapsed_ms`, in the session's variant.
///
/// Every renderer draws this rather than calling [`Spinner::frame`] itself, so the variant is one
/// decision here instead of a rule each surface could forget.
#[must_use]
pub fn spinner_mark(elapsed_ms: u64) -> &'static str {
    Spinner::from_env().frame(elapsed_ms)
}

/// The spinner frame for a turn that has been running `elapsed_ms` — one step per 120 ms.
///
/// Pure in `elapsed_ms` (a capture harness pins the clock, so a pinned frame is reproducible byte
/// for byte). Because every frame is one constant three-cell block, consecutive frames differ in
/// their CONTENT but never in their width — the row does not shift as the breath cycles. This is
/// the DEFAULT variant, unaffected by the environment.
#[must_use]
pub fn spinner_frame(elapsed_ms: u64) -> &'static str {
    Spinner::Wave3.frame(elapsed_ms)
}

/// The verb the row uses while a **tool call is executing** (#437).
///
/// The per-turn verb ([`spinner_verb`]) describes what the *model* is doing, and a foreground
/// command can run for minutes while the model does nothing at all — the row then said
/// `Thinking…` over a live child process (#437: `Thinking… 50m36s`, frozen for 6 minutes). This
/// verb is chosen by **state** (a call is in flight), not by the turn id, so it is still stable:
/// one value for the whole call, so it never flickers between words (T-32's stability, kept).
pub const TOOL_VERB: &str = "Running";

/// The verb the row uses while the main thread is **blocked on a pool round** (#782).
///
/// Same rule as [`TOOL_VERB`]: chosen by state, stable for the whole wait. A round of subtasks runs
/// for the 15-75 minutes the operator froze through while the model is idle for all of it, so the
/// per-turn verb would assert `Thinking…` over a busy pool.
pub const POOL_WAIT_VERB: &str = "Waiting";

// ---------------------------------------------------------------------------------------------
// T-33 / T-32 — the status row model
// ---------------------------------------------------------------------------------------------

/// One piece of a status row: text plus the [`Token`] it is drawn in (never a colour — T-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The text.
    pub text: String,
    /// How it is coloured.
    pub token: Token,
    /// #766: an exact 256-colour index that overrides the token, for a value that is not a *meaning*
    /// but a position on a ramp — the spinner's fade is read off the glyph's height each frame, so
    /// it cannot be a token. `None` (every other row) resolves through the theme as before.
    pub shade: Option<u8>,
}

/// A sub-agent the lead is waiting on (#373): the child's name and how many tool calls it has
/// made so far. A healthy wait currently looks identical to a hang, so the live row names the
/// child and a count that advances with every tool round — a wait that is visibly alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingOn {
    /// The child's name (its agent type — `Explore`, `general-purpose`, …).
    pub name: String,
    /// How many tool calls the child has made since it was spawned.
    pub tools: usize,
    /// #782: how long this wait has run, when the caller knows it. Only a pool wait supplies it —
    /// it is the wait's own span, not the turn's, so a pool entered late in a long turn still reads
    /// its true age. `None` draws no elapsed at all (the single-child row supplies none).
    pub elapsed: Option<std::time::Duration>,
    /// #120 crit 4: the armed round's rows and their state, when the caller has them.
    ///
    /// The count in `name` says the pool is doing *something*; these say *what*. Without them a
    /// three-row round reads identically at every stage of its life and a row stuck for forty
    /// minutes is indistinguishable from a healthy one. Empty draws exactly the #782 row.
    pub rows: Vec<crate::PoolRow>,
}

/// #767: the idle row's lead when the last turn ended and nothing is running. Drawn instead of a
/// bare key-hint line so "the turn is over, the next move is yours" is visible at a glance, which a
/// row identical to a busy session's could not be.
pub const WAITING_FOR_YOU: &str = "waiting for you";

/// #730: the verb the footer row carries while the session is still coming up, before the
/// `jack ready` row lands. Spelled like the live row's verbs (`Working…`, `Thinking…`) so the
/// footer reads as the SAME mark breathing rather than a one-off indicator.
pub const STARTING_VERB: &str = "starting\u{2026}";

/// What the status row is showing.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// #730: the session is still starting — the launch has not reached its `jack ready` row.
    ///
    /// The defect this row fixes: between launch and `jack ready` the footer showed only the idle
    /// chrome, so a launch that spends seconds in SAGE join / MCP connects / index checks looked
    /// frozen or ready when it was neither. Drawn with the live row's own frames, in the same
    /// footer slot, and gone the moment startup settles.
    Starting {
        /// The startup step the launch is waiting on, when it knows one (`joining memory`,
        /// `connecting MCP: <name>`, `checking index`). `None` still draws the mark and the verb,
        /// so a launch that reports no steps is not silent.
        step: Option<String>,
        /// How long the startup has been running, for the spinner frame.
        elapsed_ms: u64,
    },
    /// T-33 — nothing is running.
    Idle {
        /// Key hints, **derived from the keymap**, not written here.
        hints: Vec<Segment>,
        /// #767: the last turn ended and nothing is running — the operator is the next actor.
        ///
        /// Before this the idle row was byte-identical whether the turn finished its work or
        /// stopped too early, so a session that sat idle *by mistake* looked exactly like one that
        /// was done. On, the row leads with `waiting for you`; the flag is cleared the instant a
        /// turn starts, so it can never outlive the state it describes.
        waiting_for_you: bool,
        /// #471: how many background monitors are live. `0` draws nothing, so a session with no
        /// monitors renders exactly as before.
        monitors: usize,
        /// #617: the live watches' own labels, in arm order — the `description` each was armed
        /// with. A count alone told the operator that one poller was alive and not which one, so
        /// several watches on one lane were indistinguishable on this row. Empty draws the count
        /// alone (a caller that has only the figure is not made to invent labels).
        monitor_labels: Vec<String>,
        /// #295 gap 2: how many **detached** children (a `run_in_background` shell or subagent) are
        /// still live. The registry is the source, pushed here by
        /// [`crate::UiEvent::BackgroundTasksChanged`]; `0` draws nothing.
        background_tasks: usize,
        /// #798: the persistent memory-hold marker, `mem: HELD xN`, while the gate is holding
        /// writes. Sticky across turns on purpose: the bug was 1,451 writes held over weeks behind
        /// a one-line-per-turn notice, so the row — not the transcript — has to carry the state.
        /// `None` draws nothing, so a healthy session's row is byte-identical to before.
        memory_hold: Option<String>,
    },
    /// T-09 / T-32 — a turn is in flight.
    Working {
        /// The once-per-turn verb, or [`TOOL_VERB`] while a tool call is executing (#437).
        verb: &'static str,
        /// Live metrics.
        metrics: TurnMetrics,
        /// #437: a tool call is executing right now. The silence of a foreground command is
        /// *explained*, so the stall cue stays quiet while one runs — the row says `Running…` in
        /// the live colour for the whole call instead of turning red at the 3 s mark and reading
        /// like a hang.
        tool_running: bool,
        /// The interrupt key, **derived from the keymap** by the caller (#295 U4), e.g.
        /// `esc to interrupt`. `None` when no interrupt key is bound. A background-work count IS
        /// drawn on this row (see `background_tasks` below): until #295 gap 2 this field's comment
        /// claimed the runtime had no in-flight source for one, which was false — the task registry
        /// records every detached child, so the count was observable all along.
        interrupt: Option<String>,
        /// #373: the sub-agent the lead is waiting on, when one is running — its name and live
        /// tool count, both observed by the renderer (never fabricated).
        ///
        /// Boxed with `pool_wait` below (#120): a [`WaitingOn`] carries its rows as a `Vec`, which
        /// made this variant 321 bytes against the idle row's 89 and tripped
        /// `clippy::large_enum_variant`. The row is built once per frame and dropped — never
        /// stored, never cloned into a collection — so one box per live wait is cheaper than
        /// copying 240-odd bytes of struct on every frame, and it takes both waits out of the
        /// enum's size rather than only one (boxing one alone leaves the enum smaller but still
        /// over the threshold).
        waiting: Option<Box<WaitingOn>>,
        /// #782: the pool the main thread is blocked on, when one is running - how many of its
        /// subtasks it is working, and how many tool calls they have made between them. Takes
        /// precedence over `waiting` in the render: the pool is what the turn is actually blocked
        /// on, and a row naming one child while the main thread waits on a whole round hides the
        /// wait the operator needs to see.
        pool_wait: Option<Box<WaitingOn>>,
        /// #471: how many background monitors are live. The count is the session's (the registry
        /// is the source), pushed here by `UiEvent::MonitorsChanged`; `0` draws nothing.
        monitors: usize,
        /// #617: the live watches' own labels, in arm order — the `description` each was armed
        /// with, drawn after the count so several pollers on one lane are told apart. Empty draws
        /// the count alone.
        monitor_labels: Vec<String>,
        /// #295 gap 2: how many **detached** children (a `run_in_background` shell or subagent) are
        /// still live. The registry is the source, pushed here by
        /// [`crate::UiEvent::BackgroundTasksChanged`]; `0` draws nothing.
        background_tasks: usize,
        /// #798: the persistent memory-hold marker (`mem: HELD xN`), carried on the live row too —
        /// a turn that happens to be running does not make a holding gate look healthy. `None`
        /// draws nothing, so a healthy session's row is byte-identical to before.
        memory_hold: Option<String>,
    },
}

impl Row {
    /// The idle row, carrying hints **passed in by the caller** — which gets them from the keymap.
    ///
    /// This module deliberately does **not** read the keymap itself and does **not** own a hint
    /// string (T-50 is `jack-tui-pane`'s row in `keymap.rs`; the operator's rule: *you consume the
    /// table, it owns the table*). The caller passes the **joined** hint string the keymap derives
    /// (`keymap::idle_hints()` folded to `"<keys> <label>"` joined by ` · `, which jack-tui exposes
    /// as `composer_hints()`); an empty string means the keymap exposes none yet, and this row then
    /// draws **nothing** rather than a hint that might advertise a dead key (#145) — exactly the
    /// choice the old `/effort` token made.
    #[must_use]
    pub fn idle(hints: &str) -> Self {
        if hints.is_empty() {
            return Row::Idle {
                hints: Vec::new(),
                waiting_for_you: false,
                monitors: 0,
                monitor_labels: Vec::new(),
                background_tasks: 0,
                memory_hold: None,
            };
        }
        Row::Idle {
            hints: vec![Segment {
                text: hints.to_string(),
                token: Token::Hint,
                shade: None,
            }],
            waiting_for_you: false,
            monitors: 0,
            monitor_labels: Vec::new(),
            background_tasks: 0,
            memory_hold: None,
        }
    }

    /// #513: the status row between the first paint and the instant the key reader is live. No
    /// key hints are advertised — a binding the tty cannot yet deliver is exactly the dead-key
    /// class #145/T-50 bans — so the row says `starting…` in the hint token instead. The renderer
    /// chooses this row only while its input is inert.
    #[must_use]
    pub fn starting() -> Self {
        Row::Idle {
            hints: vec![Segment {
                text: "starting…".to_string(),
                token: Token::Hint,
                shade: None,
            }],
            waiting_for_you: false,
            monitors: 0,
            monitor_labels: Vec::new(),
            background_tasks: 0,
            memory_hold: None,
        }
    }

    /// #730: the row between launch and `jack ready` — the spinner, `starting…`, and the step the
    /// launch is currently waiting on when it knows one.
    ///
    /// `elapsed_ms` drives the frame exactly as it does on the live row, so the mark advances while
    /// the launch's own timer repaints.
    #[must_use]
    pub fn starting_with(step: Option<&str>, elapsed_ms: u64) -> Self {
        Row::Starting {
            step: step.filter(|s| !s.is_empty()).map(str::to_string),
            elapsed_ms,
        }
    }

    /// #767: mark the idle row as **waiting for the operator** — the last turn ended and nothing is
    /// running. A no-op on the working row (there is nothing to wait for while a turn runs).
    ///
    /// This is the whole of #767's status requirement: "idle" and "idle because a turn stopped too
    /// early" drew the same row, so the operator could not tell done from hung mid-plan.
    #[must_use]
    pub fn waiting_for_you(mut self, waiting: bool) -> Self {
        if let Row::Idle {
            waiting_for_you, ..
        } = &mut self
        {
            *waiting_for_you = waiting;
        }
        self
    }

    /// The working row: the verb is fixed by `turn`, the numbers come from `metrics`, and the
    /// interrupt hint comes from the caller's live keymap (#295 U4).
    #[must_use]
    pub fn working(turn: u64, metrics: TurnMetrics, interrupt: Option<&str>) -> Self {
        Row::Working {
            verb: spinner_verb(turn),
            metrics,
            tool_running: false,
            interrupt: interrupt.map(str::to_string),
            waiting: None,
            pool_wait: None,
            monitors: 0,
            monitor_labels: Vec::new(),
            background_tasks: 0,
            memory_hold: None,
        }
    }

    /// #437: the working row while a tool call is **in flight**. The verb becomes [`TOOL_VERB`] —
    /// `Thinking…` is a claim about the model, and the model is idle while a foreground command
    /// runs — and the stall cue is suppressed for the duration (the executor is silent by nature,
    /// so silence is not a stall). Set from `ToolCallStarted`, cleared by `ToolCallFinished`;
    /// the value is stable for the whole call, so it never flickers (T-32).
    #[must_use]
    pub fn with_tool_running(mut self, running: bool) -> Self {
        if let Row::Working {
            verb, tool_running, ..
        } = &mut self
        {
            if running {
                *verb = TOOL_VERB;
            }
            *tool_running = running;
        }
        self
    }

    /// #373: name the sub-agent the lead is waiting on, if one is running. A no-op on the idle
    /// row — there is no child to wait on when no turn is in flight.
    #[must_use]
    pub fn with_waiting(mut self, waiting: Option<WaitingOn>) -> Self {
        if let Row::Working { waiting: slot, .. } = &mut self {
            // Boxed here, not at the call sites (#120): the renderer keeps passing a plain
            // `WaitingOn` and the indirection stays this module's business.
            *slot = waiting.map(Box::new);
        }
        self
    }

    /// #782: name the pool the main thread is blocked on, if one is running, and put the verb into
    /// [`POOL_WAIT_VERB`] while it is. `name` is the count of subtasks and `tools` the calls they
    /// have made between them, so a healthy wait reads as progress instead of a frozen `Thinking…`.
    ///
    /// The model is idle for the whole wait and the main thread is blocked for the whole wait, so
    /// the per-turn verb would be the same false claim #437 fixed for a foreground command. `turn`
    /// is needed to put that verb BACK when the wait clears mid-turn: the row keeps working
    /// afterwards, and a verb left on `Waiting…` would then be false in the other direction.
    ///
    /// A no-op on the idle row - there is no pool to wait on when no turn is in flight.
    #[must_use]
    pub fn with_pool_wait(mut self, pool_wait: Option<WaitingOn>, turn: u64) -> Self {
        if let Row::Working {
            verb,
            pool_wait: slot,
            tool_running,
            ..
        } = &mut self
        {
            *verb = if pool_wait.is_some() {
                POOL_WAIT_VERB
            } else if *tool_running {
                // A call still in flight outranks the turn's own verb (#437), exactly as it did
                // before this builder ran.
                TOOL_VERB
            } else {
                spinner_verb(turn)
            };
            *slot = pool_wait.map(Box::new);
        }
        self
    }

    /// #471: how many background monitors are live, drawn on either row. `0` draws nothing.
    #[must_use]
    pub fn with_monitors(mut self, monitors: usize) -> Self {
        match &mut self {
            Row::Idle { monitors: slot, .. } | Row::Working { monitors: slot, .. } => {
                *slot = monitors;
            }
            // #730: the starting row is a transient launch state and carries none of these
            // session-level suffixes — a no-op keeps that explicit rather than silent.
            Row::Starting { .. } => {}
        }
        self
    }

    /// #617: the live watches' own labels, drawn after their count on either row.
    ///
    /// The count alone answered "how many" and never "which": with several pollers armed on one
    /// lane the operator could not tell the dead one from the healthy ones, which is the whole
    /// complaint. The labels are the `description` each watch was armed with, in arm order, so the
    /// row and the `ctrl+b` list name the same watches in the same order. An empty list draws the
    /// count alone, so a caller holding only the figure is not made to invent labels.
    #[must_use]
    pub fn with_monitor_labels<I, S>(mut self, labels: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let labels: Vec<String> = labels.into_iter().map(Into::into).collect();
        match &mut self {
            Row::Idle {
                monitor_labels: slot,
                ..
            }
            | Row::Working {
                monitor_labels: slot,
                ..
            } => {
                *slot = labels;
            }
            // #730: a launch-time row carries no session-level monitor suffixes.
            Row::Starting { .. } => {}
        }
        self
    }

    /// #295 gap 2: how many detached children are live, drawn on either row. `0` draws nothing.
    #[must_use]
    pub fn with_background_tasks(mut self, background_tasks: usize) -> Self {
        match &mut self {
            Row::Idle {
                background_tasks: slot,
                ..
            }
            | Row::Working {
                background_tasks: slot,
                ..
            } => {
                *slot = background_tasks;
            }
            // #730: the starting row draws no detached-child count — nothing has been launched
            // yet, and the row is replaced the moment startup settles.
            Row::Starting { .. } => {}
        }
        self
    }

    /// #798: the persistent memory-hold marker (`mem: HELD xN`), drawn on either row. `None`
    /// clears it — which is what a committing write does, so recovery takes the marker down.
    #[must_use]
    pub fn with_memory_hold(mut self, marker: Option<&str>) -> Self {
        match &mut self {
            Row::Idle {
                memory_hold: slot, ..
            }
            | Row::Working {
                memory_hold: slot, ..
            } => {
                *slot = marker.map(str::to_string);
            }
            // #730: the starting row draws no memory-hold marker — the memory layer has not even
            // been joined yet, so a hold reading here would name a state that does not exist.
            Row::Starting { .. } => {}
        }
        self
    }

    /// Render to segments. Pure — the caller draws, resolving each [`Token`] through the theme.
    #[must_use]
    pub fn segments(&self) -> Vec<Segment> {
        match self {
            Row::Idle {
                hints,
                waiting_for_you,
                monitors,
                monitor_labels,
                background_tasks,
                memory_hold,
            } => {
                // #767: the operator is the next actor, so the row says so before the key hints.
                // Drawn ahead of them because it is state, not optional copy — the hints are what
                // the sentence is ABOUT once the operator knows the turn ended.
                let mut segs = Vec::new();
                // #798: the hold marker leads the idle row too. A held session that is sitting
                // idle is exactly the case the bug's weeks-long silence looked like, so the row
                // must not read as quietly finished while writes are stacked up.
                push_memory_hold(&mut segs, memory_hold.as_deref());
                if *waiting_for_you {
                    if !segs.is_empty() {
                        segs.push(Segment {
                            text: " · ".to_string(),
                            token: Token::DimDetail,
                            shade: None,
                        });
                    }
                    segs.push(Segment {
                        text: WAITING_FOR_YOU.to_string(),
                        token: Token::Success,
                        shade: None,
                    });
                    if !hints.is_empty() {
                        segs.push(Segment {
                            text: " · ".to_string(),
                            token: Token::DimDetail,
                            shade: None,
                        });
                    }
                } else if !segs.is_empty() && !hints.is_empty() {
                    segs.push(Segment {
                        text: " · ".to_string(),
                        token: Token::DimDetail,
                        shade: None,
                    });
                }
                segs.extend(hints.clone());
                push_monitors(&mut segs, *monitors, monitor_labels);
                push_background_tasks(&mut segs, *background_tasks);
                segs
            }
            Row::Working {
                verb,
                metrics,
                tool_running,
                interrupt,
                waiting,
                pool_wait,
                monitors,
                monitor_labels,
                background_tasks,
                memory_hold,
            } => {
                // The row opens in Jack's own voice (#319): the accent-coloured wordmark, then the
                // scanline frame with the turn's verb. The verb/frame turn red together (the stall
                // cue) once the turn has gone silent for `STALL_AFTER_MS` — but a running tool call
                // is a reason for silence (#437), so the row stays live for its whole duration.
                // The verb keeps the ordinary live/red cue; the mark is a separate segment so it
                // can carry the acid green the operator picked (#766) instead of the verb's hue.
                // #766: one segment PER CELL, each carrying its own ramp shade, so the fade is
                // drawn from the model rather than re-derived by the renderer. A stalled turn reds
                // every cell, so the cue still travels as one even against the green.
                let stalled = metrics.is_stalled() && !tool_running;
                let live = if stalled {
                    Token::Error
                } else {
                    Token::Spinner
                };
                let variant = Spinner::from_env();
                let mut segs = vec![Segment {
                    text: "jack \u{25b8} ".to_string(),
                    token: Token::SpeakerJack,
                    shade: None,
                }];
                for (glyph, shade) in variant.cells(metrics.elapsed_ms) {
                    segs.push(Segment {
                        text: glyph.to_string(),
                        token: if stalled {
                            Token::Error
                        } else {
                            Token::SpinnerGlyph
                        },
                        // The stall cue is a hue, not a ramp: red the cells and drop the fade.
                        shade: if stalled { None } else { Some(shade) },
                    });
                }
                segs.push(Segment {
                    text: format!(" {verb}…"),
                    token: live,
                    shade: None,
                });
                // A short turn's row stays the verb alone; the clock and the token estimate arrive
                // only after `ELAPSED_REVEAL_MS` (note 14874, U2). The count is the provider's
                // completion total — never an invented `0` before it is reported.
                if metrics.elapsed_ms >= ELAPSED_REVEAL_MS {
                    segs.push(Segment {
                        text: format!(" {}", fmt_elapsed(metrics.elapsed_ms)),
                        token: Token::StatusText,
                        shade: None,
                    });
                    // #295 U2: the prompt count is drawn too, so the row carries the in/out pair
                    // the U2 done-when asks for. A side the provider has not reported yet stays
                    // absent — `↑ 0` before the first usage frame would be a fabricated number,
                    // the same rule that already keeps a `↓ 0` off the row.
                    match (metrics.input_tokens > 0, metrics.output_tokens > 0) {
                        (true, true) => segs.push(Segment {
                            text: format!(
                                " · ↑ {} / ↓ {} tokens",
                                fmt_tokens(metrics.input_tokens),
                                fmt_tokens(metrics.output_tokens)
                            ),
                            token: Token::StatusText,
                            shade: None,
                        }),
                        (true, false) => segs.push(Segment {
                            text: format!(" · ↑ {} tokens", fmt_tokens(metrics.input_tokens)),
                            token: Token::StatusText,
                            shade: None,
                        }),
                        (false, true) => segs.push(Segment {
                            text: format!(" · ↓ {} tokens", fmt_tokens(metrics.output_tokens)),
                            token: Token::StatusText,
                            shade: None,
                        }),
                        (false, false) => {}
                    }
                }
                // T2-5 (#431): the context-window used percentage the statusline payload defines
                // (`used_percentage`). It is known only after a usage frame AND a declared window;
                // until then the field is `None` and the row stays silent — never a fabricated `0%`.
                if let Some(pct) = metrics.context_used_pct {
                    segs.push(Segment {
                        text: format!(" · ctx {}%", fmt_pct(pct)),
                        token: Token::StatusText,
                        shade: None,
                    });
                }
                // #782: the pool outranks a single named child - when the main thread is waiting on
                // a whole round, that is what it is blocked on, and naming one child instead hides
                // the wait the operator needs to see. `waiting` still covers the single-child case
                // and every other caller.
                if let Some(pool) = pool_wait {
                    // `name` is already counted ("3 subtasks"). The wait's OWN elapsed follows the
                    // tool count — the turn's clock says nothing about how long this round has run,
                    // and a pool entered 40 minutes into a turn must not read as 40 minutes old.
                    let noun = if pool.tools == 1 { "tool" } else { "tools" };
                    let mut text =
                        format!(" \u{b7} waiting on {}: {} {noun}", pool.name, pool.tools);
                    if let Some(elapsed) = pool.elapsed {
                        text.push_str(&format!(", {}", fmt_elapsed(elapsed.as_millis() as u64)));
                    }
                    segs.push(Segment {
                        text,
                        token: Token::StatusText,
                        shade: None,
                    });
                    // #120 crit 4: WHAT the round is doing, not just that it is running. The count
                    // above is the frontier's size and never moves during a round, so on its own it
                    // cannot tell a healthy round from one row wedged for forty minutes. The tally
                    // is per-state and the oldest live row is named, which is the row a stall would
                    // show up on. Omitted when the caller has no rows, so the #782 text stands.
                    if !pool.rows.is_empty() {
                        let mut running = 0usize;
                        let mut done = 0usize;
                        let mut failed = 0usize;
                        let mut settling = 0usize;
                        let mut cancelled = 0usize;
                        let mut live: Option<&str> = None;
                        for row in &pool.rows {
                            match row.state {
                                crate::SubtaskState::Running => {
                                    running += 1;
                                    live = live.or(Some(row.label.as_str()));
                                }
                                crate::SubtaskState::Done => done += 1,
                                crate::SubtaskState::Exhausted => failed += 1,
                                // #120 crit 4: a settled row is still a row. Dropping it counted it
                                // nowhere, so a round whose row had stopped and whose verdict was
                                // still behind the capture read `(0 running)` with the row above it
                                // — the tally silently disagreed with the round. Named with the
                                // state's own word rather than a second spelling.
                                crate::SubtaskState::Settled => settling += 1,
                                // And a stopped row is not a finished one: the operator stopped it
                                // and that is what the footer has to say (crit 4 is the Esc path).
                                crate::SubtaskState::Cancelled => cancelled += 1,
                            }
                        }
                        let mut tally = format!(" ({running} running");
                        if done > 0 {
                            tally.push_str(&format!(", {done} done"));
                        }
                        if failed > 0 {
                            tally.push_str(&format!(", {failed} failed"));
                        }
                        if settling > 0 {
                            tally.push_str(&format!(
                                ", {settling} {}",
                                crate::SubtaskState::Settled.as_str()
                            ));
                        }
                        if cancelled > 0 {
                            tally.push_str(&format!(
                                ", {cancelled} {}",
                                crate::SubtaskState::Cancelled.as_str()
                            ));
                        }
                        tally.push(')');
                        segs.push(Segment {
                            text: tally,
                            token: Token::StatusText,
                            shade: None,
                        });
                        if let Some(label) = live {
                            segs.push(Segment {
                                text: format!(" \u{b7} {label}"),
                                token: Token::DimDetail,
                                shade: None,
                            });
                        }
                    }
                } else if let Some(waiting) = waiting {
                    segs.push(Segment {
                        text: format!(
                            " \u{b7} waiting on {} \u{b7} {} tools",
                            waiting.name, waiting.tools
                        ),
                        token: Token::StatusText,
                        shade: None,
                    });
                }
                // #373: a running sub-agent is named on the live row together with the number of
                // tool calls it has made, so a healthy wait reads as progress rather than a frozen
                // line. Both facts are observed (the spawn event and the child's tool events); the
                // row never draws a count it cannot see. Drawn above, in the `else` of the pool.
                push_monitors(&mut segs, *monitors, monitor_labels);
                push_background_tasks(&mut segs, *background_tasks);
                // #798: the hold marker rides the live row as well, so a session that is holding
                // writes does not look healthy merely because a turn happens to be running.
                push_memory_hold(&mut segs, memory_hold.as_deref());
                if let Some(hint) = interrupt {
                    segs.push(Segment {
                        text: format!(" · {hint}"),
                        token: Token::Hint,
                        shade: None,
                    });
                }
                segs
            }
            // #730: the launch-time row. Same speaker prefix, same per-cell scanline frames as the
            // live row, so the mark the operator already knows is the one that breathes here. The
            // verb is `starting…` (never a turn verb — no turn is in flight) and the step, when the
            // launch knows one, follows in the dim detail token so it reads as context rather than
            // a second claim.
            Row::Starting { step, elapsed_ms } => {
                let variant = Spinner::from_env();
                let mut segs = vec![Segment {
                    text: "jack \u{25b8} ".to_string(),
                    token: Token::SpeakerJack,
                    shade: None,
                }];
                for (glyph, shade) in variant.cells(*elapsed_ms) {
                    segs.push(Segment {
                        text: glyph.to_string(),
                        token: Token::SpinnerGlyph,
                        shade: Some(shade),
                    });
                }
                segs.push(Segment {
                    text: format!(" {STARTING_VERB}"),
                    token: Token::Spinner,
                    shade: None,
                });
                if let Some(step) = step {
                    segs.push(Segment {
                        text: format!(" \u{b7} {step}"),
                        token: Token::DimDetail,
                        shade: None,
                    });
                }
                segs
            }
        }
    }
}

/// #471: append the live-monitor count to a row. `0` draws nothing, so an ordinary session's row
/// is byte-identical; one live watch reads `1 monitor`, several read `N monitors`.
///
/// #617: the watches' own labels follow the count — `1 monitor (poll CI)`, `2 monitors (poll CI,
/// watch jobs)` — because the figure told the operator how many pollers were alive and never which
/// one to stop. An empty label list draws exactly the #471 text, so a caller with only the count is
/// unchanged to the byte.
fn push_monitors(segs: &mut Vec<Segment>, monitors: usize, labels: &[String]) {
    if monitors == 0 {
        return;
    }
    let noun = if monitors == 1 { "monitor" } else { "monitors" };
    let named = labels
        .iter()
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
        .collect::<Vec<_>>();
    if named.is_empty() {
        segs.push(Segment {
            text: format!(" · {monitors} {noun}"),
            token: Token::StatusText,
            shade: None,
        });
        return;
    }
    segs.push(Segment {
        text: format!(" · {monitors} {noun} ({})", named.join(", ")),
        token: Token::StatusText,
        shade: None,
    });
}

/// #295 gap 2: append the live background-task count to a row. `0` draws nothing, so an ordinary
/// session's row is byte-identical; one detached child reads `1 background task`, several read
/// `N background tasks`.
fn push_background_tasks(segs: &mut Vec<Segment>, background_tasks: usize) {
    if background_tasks == 0 {
        return;
    }
    let noun = if background_tasks == 1 {
        "task"
    } else {
        "tasks"
    };
    segs.push(Segment {
        text: format!(" · {background_tasks} background {noun}"),
        token: Token::StatusText,
        shade: None,
    });
}

/// #798: append the persistent memory-hold marker to a row. `None` draws nothing, so a healthy
/// session's row is byte-identical to the one before this field existed.
///
/// Leading ` · ` only when something is already on the row — the marker is pushed FIRST on the
/// idle row, where a leading separator would otherwise be orphaned at the row's start.
fn push_memory_hold(segs: &mut Vec<Segment>, marker: Option<&str>) {
    let Some(marker) = marker.map(str::trim).filter(|m| !m.is_empty()) else {
        return;
    };
    let text = if segs.is_empty() {
        marker.to_string()
    } else {
        format!(" · {marker}")
    };
    // `Warning`, not `Error`: a hold is not a lost write — the records are still there to accept.
    // It must still out-rank the ordinary status text, which is why the row carries it at all.
    segs.push(Segment {
        text,
        token: Token::Warning,
        shade: None,
    });
}

/// `950` / `1.2k` / `26.9k` — a compact token count, so a five-digit prompt size does not push the
/// live status row off a narrow terminal. Below 1000 the exact integer is drawn (no rounding).
#[must_use]
pub fn fmt_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// `42` — a whole-percent context figure, clamped to `0..=100` and drawn with no decimal, so a
/// pathological over-count never paints `ctx 130%`.
#[must_use]
pub fn fmt_pct(pct: f64) -> String {
    format!("{:.0}", pct.clamp(0.0, 100.0))
}

/// `1.2s` / `12s` / `2m03s` — a compact, always-one-unit duration.
#[must_use]
pub fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{}.{}s", s, (ms % 1000) / 100)
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

/// A span held as **fractional seconds**, sharing [`fmt_elapsed`]'s minute form: `2m03s` once it
/// reaches a minute, otherwise the caller's own decimal count (`12.4s`, `42s`).
///
/// The surfaces that print a duration — this status row, a tool card's header
/// ([`crate::tool_render`]) and the reasoning pill in `crate::tui` — must not disagree about the
/// same span. Before this they did: a five-minute call drew `300.4s` on its card and `300s` on its
/// pill, while the status row beside them already drew `5m00s`. Each caller keeps its own
/// sub-minute decimals, so only long spans change and every short-span frame stays byte-identical.
#[must_use]
pub fn fmt_span(secs: f64, decimals: usize) -> String {
    let total = secs.max(0.0);
    if total >= 60.0 {
        let whole = total.floor() as u64;
        format!("{}m{:02}s", whole / 60, whole % 60)
    } else {
        format!("{:.*}s", decimals, total)
    }
}

/// The pinned effort token (interactive.md §4), unchanged — kept until `/effort` is dispatchable.
#[must_use]
pub fn effort_status_token(effort_level: &str) -> String {
    format!("● {effort_level} · /effort")
}

/// Build the information header (#190): `jack · <model> · <cwd> · <branch> ✱` — the `✱` marks a
/// dirty tree. Pure, so a test can pin the shape; the runner supplies `cwd` already `~`-abbreviated
/// and may omit the branch (not a repo, or git absent) — then no branch segment is drawn.
#[must_use]
pub fn header_line(model: &str, cwd: &str, branch: Option<(&str, bool)>) -> String {
    let mut parts = vec!["jack".to_string(), model.to_string(), cwd.to_string()];
    if let Some((b, dirty)) = branch {
        parts.push(if dirty {
            format!("{b} \u{2731}")
        } else {
            b.to_string()
        });
    }
    parts.join(" \u{b7} ")
}

/// #771: the one-time feature tips the second status line may show, in reveal order.
///
/// Each ships with a **stable id** so "already shown" is recorded against the id and never the
/// rendered words — rewording a tip later must not re-show it to an operator who has read it. The
/// ids are the file's own contract (a persisted list of them) and must not change once shipped.
/// Order is the deliberate first-run sequence: the full-screen view, the shift+tab chord somebody
/// presses by accident, the abrupt exit keys, the multiline key, completion, then the two views a
/// busy session earns.
pub const TIPS: &[(&str, &str)] = &[
    ("ctrl-o", "ctrl+o opens the full transcript"),
    ("shift-tab", "shift+tab cycles the permission mode"),
    ("ctrl-c", "ctrl+c twice exits; esc interrupts"),
    ("ctrl-j", "ctrl+j adds a newline"),
    ("tab", "tab completes the composer"),
    ("ctrl-t", "ctrl+t shows the plan once there is one"),
    ("ctrl-b", "ctrl+b lists detached work"),
];

/// #771: the single tip to show this frame, if any.
///
/// At most ONE tip at a time, on the first watched frame whose id is not in `shown`, so a fresh
/// session sees one tip per frame rather than a wall of them; the operator acknowledges each by
/// simply letting the next frame arrive. `None` once every tip has been shown — the line then
/// carries only notices and hints. A frame is expected on every keystroke, so the whole list is
/// consumed quickly without any press specifically for it.
///
/// `shown` is the ids already persisted; this function does not mutate it (the caller writes the
/// one it returns, because only the caller owns the store's lock).
#[must_use]
pub fn next_tip(shown: &[String]) -> Option<(&'static str, &'static str)> {
    TIPS.iter()
        .find(|(id, _)| !shown.iter().any(|seen| seen == id))
        .copied()
}

/// #771: one entries list for the context line — the keymap's `hints` as the line's backbone, a
/// pending tip ahead of it, then every notice.
///
/// The hints lead (they are the standing answer to "what can I press"), the tip sits immediately
/// after them so a burst of notices cannot bury the one-time copy, and notices trail as the
/// transient tail. Pure, so the assembly a test pins is the one the renderer draws; an empty
/// result means there is neither a hint, a tip, nor a notice and the row is not painted at all.
#[must_use]
pub fn context_entries(hints: &str, tip: Option<&str>, notices: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(notices.len() + 2);
    if !hints.is_empty() {
        out.push(hints.to_string());
    }
    if let Some(tip) = tip {
        out.push(tip.to_string());
    }
    out.extend(notices.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restores `JACK_SPINNER` when it goes out of scope, so the writer test cannot leave `static`
    /// behind for its neighbours if one of its asserts panics. `spinner_env_guard` is poison-TOLERANT
    /// on purpose — one panic should not red every later holder — but that is worthless if the env it
    /// was protecting stays dirty, so the restore has to survive a panic too.
    struct SpinnerEnv(Option<std::ffi::OsString>);

    impl SpinnerEnv {
        fn take() -> Self {
            Self(std::env::var_os(SPINNER_ENV))
        }
    }

    impl Drop for SpinnerEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(saved) => std::env::set_var(SPINNER_ENV, saved),
                None => std::env::remove_var(SPINNER_ENV),
            }
        }
    }

    /// A row as the operator reads it. Segment text already carries its own ` · `
    /// separator (see `Row::segments`), so this is a plain concatenation, not a re-join.
    fn joined(row: Row) -> String {
        row.segments().into_iter().map(|s| s.text).collect()
    }

    /// Serialises the tests that read `SPINNER_ENV`.
    ///
    /// `Row::segments()` resolves the spinner through `Spinner::from_env()`, so the variable is
    /// process-global state that libtest's threads share: `reduced_motion_freezes_the_breath_at_one_shape`
    /// sets it to `static` and restores it afterwards, and any test pinning a frame's GLYPHS literally
    /// that happens to run inside that window sees `...` instead of the ring and fails (#798, observed
    /// as job 332973). The writer and every glyph-pinning reader take this first.
    static SPINNER_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Hold [`SPINNER_ENV_LOCK`] for the rest of the test. A poisoned lock is recovered: the guarded
    /// state is only the environment, and restoring it is the last thing each holder does.
    fn spinner_env_guard() -> std::sync::MutexGuard<'static, ()> {
        SPINNER_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sample_payload() -> StatuslinePayload {
        StatuslinePayload {
            session_id: "s1".into(),
            session_name: None,
            transcript_path: "/t.jsonl".into(),
            cwd: "/w".into(),
            model: Model {
                id: "m".into(),
                display_name: "M".into(),
            },
            workspace: Workspace {
                current_dir: "/w".into(),
                project_dir: "/w".into(),
                added_dirs: vec![],
            },
            version: "0".into(),
            output_style: OutputStyle {
                name: "default".into(),
            },
            context_window: ContextWindow {
                total_input_tokens: 1,
                total_output_tokens: 2,
                context_window_size: 200_000,
                current_usage: None,
                used_percentage: Some(0.0),
                remaining_percentage: Some(100.0),
            },
            rate_limits: None,
            vim: None,
            agent: None,
            worktree: None,
        }
    }

    /// #771: the tip cursor walks the list once and then stops.
    #[test]
    fn next_tip_hands_out_each_tip_once_then_none() {
        let mut shown: Vec<String> = Vec::new();
        for expected in TIPS {
            let (id, text) = next_tip(&shown).expect("a tip is due while any is unshown");
            assert_eq!((id, text), *expected, "tips are handed out in pinned order");
            shown.push(id.to_string());
        }
        assert_eq!(next_tip(&shown), None, "every tip shown ⇒ nothing left");
        // Matching is on the ID, so a rewording cannot re-show a tip the id already covers.
        assert_eq!(next_tip(&["ctrl-o".to_string()]), TIPS.get(1).copied());
    }

    /// #771: the hints are the backbone, the tip rides right behind them (ahead of every notice so
    /// a burst cannot bury it), and notices trail.
    #[test]
    fn context_entries_lead_with_the_hints_and_keep_the_tip_ahead_of_notices() {
        assert_eq!(
            context_entries(
                "k1 a \u{b7} k2 b",
                Some("a tip"),
                &["n1".into(), "n2".into()]
            ),
            vec!["k1 a \u{b7} k2 b", "a tip", "n1", "n2"]
        );
        // A bar with no hints still shows its tip and notices (the hints can be empty only when
        // the keymap switch is off, which a two-line bar never leaves off — but the shape holds).
        assert_eq!(context_entries("", Some("a tip"), &[]), vec!["a tip"]);
        assert_eq!(context_entries("hints", None, &[]), vec!["hints"]);
        assert!(context_entries("", None, &[]).is_empty());
    }

    /// T-34: the emitted JSON has **exactly** the reconciled field list, and the two fields §7.2
    /// invented (`cost`, `mode`) are **absent** — the spec page's ruling, asserted.
    #[test]
    fn payload_matches_the_reconciled_field_list() {
        let json: serde_json::Value =
            serde_json::from_str(&sample_payload().to_json().unwrap()).unwrap();
        let obj = json.as_object().unwrap();
        for k in [
            "session_id",
            "transcript_path",
            "cwd",
            "model",
            "workspace",
            "version",
            "output_style",
            "context_window",
        ] {
            assert!(obj.contains_key(k), "missing required field {k}");
        }
        // §7.2-only fields must NOT appear.
        assert!(
            !obj.contains_key("cost"),
            "cost is §7.2-only; §7 wins — it must be absent"
        );
        assert!(
            !obj.contains_key("mode"),
            "mode is §7.2-only; §7 wins — it must be absent"
        );
        // model is an OBJECT, not the §7.2 bare string.
        assert!(json["model"].is_object());
        assert_eq!(json["model"]["id"], "m");
        // workspace carries §7's three fields, not §7.2's projectName.
        assert!(json["workspace"].get("added_dirs").is_some());
        assert!(json["workspace"].get("projectName").is_none());
    }

    /// Optional fields drop out rather than emitting null.
    #[test]
    fn optional_fields_are_omitted_when_none() {
        let v: serde_json::Value =
            serde_json::from_str(&sample_payload().to_json().unwrap()).unwrap();
        assert!(v.get("rate_limits").is_none());
        assert!(v.get("worktree").is_none());
    }

    /// T-34 acceptance: a statusline **command actually receives the payload** on stdin.
    ///
    /// The command is portable (`cat`, no interpreter dependency a runner might lack): it echoes
    /// the JSON back, and the test asserts the model field crossed the boundary intact.
    #[test]
    fn statusline_command_receives_the_payload() {
        let out = run_statusline_command("cat", &sample_payload()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["model"]["display_name"], "M");
    }

    /// T-32: the verb is stable across redraws within a turn, and can differ between turns.
    #[test]
    fn spinner_verb_is_stable_per_turn() {
        assert_eq!(spinner_verb(7), spinner_verb(7));
        // Deterministic, and the set is non-trivial (more than one verb exists to choose from).
        assert_eq!(SPINNER_VERBS.len(), 4);
    }

    /// #766 FINAL: the spinner is the operator-approved "without o, 3 cells" breath — a dot climbing
    /// `. ₒ ∘ ᵒ °` and back down, three cells, stepped every 120 ms, no brackets.
    ///
    /// The frames are pinned literally, in order, not derived from the ring: a re-lettered or
    /// re-ordered set must red here rather than quietly shipping a different mark.
    #[test]
    fn spinner_frame_steps_through_the_breath_at_a_constant_width() {
        assert_eq!(
            SPINNER_FRAMES,
            [
                ".\u{2092}\u{2218}",
                "\u{2092}\u{2218}\u{1d52}",
                "\u{2218}\u{1d52}\u{b0}",
                "\u{1d52}\u{b0}\u{1d52}",
                "\u{b0}\u{1d52}\u{2218}",
                "\u{1d52}\u{2218}\u{2092}",
                "\u{2218}\u{2092}.",
                "\u{2092}.\u{2092}",
            ],
            "the operator approved exactly this sequence"
        );
        // The sequence, one 120 ms step apart, pinned in order — the ring rolls left as it climbs.
        let pinned: Vec<&str> = (0..SPINNER_FRAMES.len() as u64)
            .map(|step| spinner_frame(step * 120))
            .collect();
        assert_eq!(pinned, SPINNER_FRAMES, "the breath steps in frame order");
        // Every frame is three cells wide — the whole reason it cannot shift the verb after it —
        // and none is bracketed.
        for frame in SPINNER_FRAMES {
            assert_eq!(frame.chars().count(), 3, "a frame changed width: {frame:?}");
            assert!(
                !frame.contains('[') && !frame.contains(']'),
                "the mark carries no brackets: {frame:?}"
            );
            // The default ring never uses a bare `o`: the degree sign is its peak.
            assert!(
                !frame.contains('o'),
                "the default ring has no `o`: {frame:?}"
            );
        }
        // The glow: brightness follows the glyph's height, so the floor `.` is the DARK end and the
        // peak `°` the bright end. The demo indexes its ramp `round(2 + h*1.6)`, so its two darkest
        // shades are an under-floor margin and the floor itself lands on index 2 — mirrored here
        // rather than re-invented, so the mark matches the approved demo exactly.
        let cells = Spinner::Wave3.cells(0);
        assert_eq!(
            cells[0],
            (".", SPINNER_SHADES[2]),
            "the floor is the darkest shade the formula can reach"
        );
        // Step 4 draws `°ᵒ∘`, so the peak leads the frame at cell 0.
        assert_eq!(
            Spinner::Wave3.cells(4 * 120)[0],
            ("\u{b0}", SPINNER_SHADES[8]),
            "the peak `°` is the brightest"
        );
        // The floor is strictly darker than the peak, so the fade really is a glow.
        assert!(cells[0].1 < Spinner::Wave3.cells(4 * 120)[0].1);
        // The fade moves WITHIN a glyph step without moving the glyph, which is the whole point of
        // the 60 fps render: 60 ms into a step still draws step 0, at a brighter shade.
        assert_eq!(Spinner::Wave3.cells(60)[0].0, cells[0].0, "the glyph holds");
        assert_ne!(Spinner::Wave3.cells(60)[0].1, cells[0].1, "the shade eases");
        // The cycle wraps: the 9th step equals the 1st, so a long turn keeps breathing.
        assert_eq!(spinner_frame(0), spinner_frame(8 * 120));
        // Still pure in `elapsed_ms`: the same millisecond always yields the same frame.
        assert_eq!(spinner_frame(2_400), spinner_frame(2_400));
        // Reduced motion is the whole first frame, not a lone character: the mark keeps its width.
        assert_eq!(SPINNER_STATIC, SPINNER_FRAMES[0]);
        assert_eq!(SPINNER_STATIC.chars().count(), 3);
    }

    /// #766's variants are a setting, and the three non-static ones differ only in width and in
    /// whether `o` is used at the peak. A bad value costs the default, never the spinner.
    #[test]
    fn spinner_variants_are_selected_by_setting_and_keep_the_shared_step() {
        assert_eq!(Spinner::parse("wave1"), Spinner::Wave1);
        assert_eq!(Spinner::parse("wave5"), Spinner::Wave5);
        assert_eq!(Spinner::parse("wave3o"), Spinner::Wave3o);
        assert_eq!(Spinner::parse("static"), Spinner::Static);
        // Case and stray space are forgiven; anything unrecognised is the operator's default.
        assert_eq!(Spinner::parse(" WAVE5 "), Spinner::Wave5);
        assert_eq!(Spinner::parse("nonsense"), Spinner::Wave3);
        // Each variant keeps its own constant width, and only `wave3o` carries the bare `o`.
        for (variant, width) in [
            (Spinner::Wave1, 1usize),
            (Spinner::Wave3, 3),
            (Spinner::Wave3o, 3),
            (Spinner::Wave5, 5),
        ] {
            for frame in variant.frames() {
                assert_eq!(
                    frame.chars().count(),
                    width,
                    "{variant:?} changed width: {frame:?}"
                );
            }
            assert_eq!(
                variant.frames().iter().any(|f| f.contains('o')),
                variant == Spinner::Wave3o,
                "only wave3o uses `o`: {variant:?}"
            );
            // Every variant steps on the same 120 ms clock, so a variant cannot look 1 fps.
            assert_ne!(
                variant.frame(0),
                variant.frame(120),
                "{variant:?} did not step"
            );
        }
    }

    /// #766's reduced-motion option: the `static` variant never changes the glyph AND does not fade,
    /// because a shade that eases over a mark that does not move reads as noise. Unset it animates.
    ///
    /// The test restores the variable before returning, so a stray export from the shell cannot
    /// leak into the other tests in this binary; the reads go through `Spinner::from_env`, which is
    /// where the setting is actually consulted.
    #[test]
    fn reduced_motion_freezes_the_breath_at_one_shape() {
        // The writer side of the race the two `working_row_*` tests lose: hold the guard for the
        // whole mutation so no reader can observe `static` part-way through.
        let _env = spinner_env_guard();
        let _saved = SpinnerEnv::take();
        std::env::set_var(SPINNER_ENV, "static");
        assert_eq!(Spinner::from_env(), Spinner::Static);
        // Four different instants, one cell: the flag beats the clock, and so does the shade.
        let frozen: Vec<&str> = [0u64, 120, 480, 151_000]
            .iter()
            .map(|ms| Spinner::from_env().frame(*ms))
            .collect();
        assert!(
            frozen.iter().all(|f| *f == SPINNER_STATIC),
            "reduced motion still animated: {frozen:?}"
        );
        assert!(
            Spinner::Static
                .cells(151_000)
                .iter()
                .all(|(_, shade)| *shade == SPINNER_STATIC_SHADE),
            "reduced motion must hold one shade, not fade"
        );
        assert_eq!(
            SPINNER_STATIC_SHADE, SPINNER_SHADES[6],
            "the frozen shade is the ramp's acid green, not an arbitrary value"
        );
        // A blank value is the default, the way `NO_COLOR=` disarms `NO_COLOR` — so an inherited
        // export can be switched off from the command line instead of being unset.
        std::env::set_var(SPINNER_ENV, "");
        assert_eq!(
            Spinner::from_env(),
            Spinner::Wave3,
            "a blank value must animate"
        );
        // `_saved` restores the inherited value as it drops, panic or not.
    }

    /// T-09: tok/s is `None` before there is elapsed time, not a false `0.0`.
    #[test]
    fn tokens_per_sec_is_none_until_measurable() {
        assert_eq!(TurnMetrics::default().tokens_per_sec(), None);
        let m = TurnMetrics {
            elapsed_ms: 1000,
            input_tokens: 0,
            output_tokens: 50,
            time_to_first_token_ms: Some(200),
            last_token_at_ms: None,
            context_used_pct: None,
        };
        assert_eq!(m.tokens_per_sec(), Some(50.0));
    }

    /// T-33: with no keymap hints yet, the idle row draws **nothing** — never an invented hint.
    #[test]
    fn idle_row_never_invents_a_hint() {
        // No hints published by the keymap ⇒ the row carries none. The module owns no hint string.
        assert!(Row::idle("").segments().is_empty());
    }

    /// T-33/T-50: when the keymap DOES publish hints, the idle row renders exactly that string, in
    /// the hint token — the row never adds one of its own.
    #[test]
    fn idle_row_renders_exactly_the_hints_it_is_given() {
        let segs = Row::idle("enter submits · ^C interrupt").segments();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "enter submits · ^C interrupt");
        assert_eq!(segs[0].token, Token::Hint);
    }

    /// #513: the pre-input row says `starting…` and advertises NO key binding — the screen is not
    /// ready to accept keys, so a hint naming one would be the dead-key class (#145/T-50).
    #[test]
    fn starting_row_names_the_inert_state_and_no_binding() {
        let segs = Row::starting().segments();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "starting…");
        assert_eq!(segs[0].token, Token::Hint);
    }

    /// #471: the live-monitor count is drawn on either row, and `0` draws nothing — the ordinary
    /// frame must stay exactly what it was, which is the whole point of the zero arm.
    #[test]
    fn the_monitor_count_is_drawn_only_when_one_is_live() {
        let joined =
            |row: Row| -> String { row.segments().iter().map(|s| s.text.as_str()).collect() };
        assert_eq!(
            joined(Row::idle("enter submits").with_monitors(0)),
            "enter submits",
            "no live monitor leaves the idle row untouched"
        );
        let one = joined(Row::idle("enter submits").with_monitors(1));
        assert!(one.contains("1 monitor"), "one reads singular: {one}");
        assert!(!one.contains("1 monitors"), "no plural for one: {one}");

        let two = joined(Row::working(0, TurnMetrics::default(), None).with_monitors(2));
        assert!(
            two.contains("2 monitors"),
            "the working row carries it: {two}"
        );
        let cleared = joined(Row::working(0, TurnMetrics::default(), None).with_monitors(0));
        assert!(
            !cleared.contains("monitor"),
            "a cleared count disappears: {cleared}"
        );
    }

    /// T-32 / #295-U2: under 30 s the row is the verb ALONE — elapsed and the `↑ in / ↓ out`
    /// token pair are added only after `ELAPSED_REVEAL_MS`, so a quick turn never flickers
    /// numbers.
    #[test]
    fn working_row_is_the_verb_alone_before_thirty_seconds() {
        let _env = spinner_env_guard();
        let segs = Row::working(
            0,
            TurnMetrics {
                elapsed_ms: 2_100,
                input_tokens: 12_100,
                output_tokens: 40,
                time_to_first_token_ms: Some(300),
                last_token_at_ms: Some(2_000),
                context_used_pct: None,
            },
            None,
        )
        .segments();
        let joined: String = segs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            joined, "jack \u{25b8} \u{2092}\u{2218}\u{1d52} Working…",
            "verb-only row under 30 s: {joined}"
        );
    }

    /// #295-U2: after 30 s the row adds the elapsed clock, then the token pair `↑ in / ↓ out`.
    /// A side never reported stays absent.
    #[test]
    fn working_row_adds_elapsed_and_tokens_after_thirty_seconds() {
        let _env = spinner_env_guard();
        let segs = Row::working(
            0,
            TurnMetrics {
                elapsed_ms: 31_000,
                input_tokens: 12_100,
                output_tokens: 26_850,
                time_to_first_token_ms: Some(300),
                last_token_at_ms: Some(30_900),
                context_used_pct: None,
            },
            None,
        )
        .segments();
        let joined: String = segs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            joined,
            "jack \u{25b8} \u{2218}\u{1d52}\u{b0} Working… 31.0s · ↑ 12.1k / ↓ 26.9k tokens",
            "revealed row: {joined}"
        );
        // #295 U2: the prompt side alone — a turn whose completion count has not arrived still
        // names its input, never a fabricated `↓ 0`.
        let input_only: String = Row::working(
            0,
            TurnMetrics {
                elapsed_ms: 31_000,
                input_tokens: 8_200,
                ..TurnMetrics::default()
            },
            None,
        )
        .segments()
        .iter()
        .map(|s| s.text.as_str())
        .collect();
        assert_eq!(
            input_only, "jack \u{25b8} \u{2218}\u{1d52}\u{b0} Working… 31.0s · ↑ 8.2k tokens",
            "input-only row: {input_only}"
        );
        // No completion count reported yet ⇒ no estimate, never a fabricated `↓ 0`.
        let none: String = Row::working(
            0,
            TurnMetrics {
                elapsed_ms: 31_000,
                ..TurnMetrics::default()
            },
            None,
        )
        .segments()
        .iter()
        .map(|s| s.text.as_str())
        .collect();
        assert_eq!(
            none, "jack \u{25b8} \u{2218}\u{1d52}\u{b0} Working… 31.0s",
            "no invented estimate: {none}"
        );
    }

    /// #295-U2: the stall cue — after ~3 s with no new token the verb turns red, and one fresh
    /// token restores it. Before the first token the silence is measured from the turn's start.
    #[test]
    fn working_row_turns_the_verb_red_after_three_seconds_of_silence() {
        let verb_token = |last_token_at_ms: Option<u64>| {
            Row::working(
                1,
                TurnMetrics {
                    elapsed_ms: 10_000,
                    last_token_at_ms,
                    ..TurnMetrics::default()
                },
                None,
            )
            .segments()
            // Index 0 is the wordmark, 1..=3 are the spinner's three cells (#766 draws the mark
            // as one segment per cell so each can carry its own fade shade), so the verb is 4.
            .remove(4)
            .token
        };
        assert_eq!(
            verb_token(Some(8_000)),
            Token::Spinner,
            "1 s of silence: live"
        );
        assert_eq!(
            verb_token(Some(7_000)),
            Token::Error,
            "3 s of silence: stalled"
        );
        assert_eq!(verb_token(None), Token::Error, "no token for 10 s: stalled");
        // The cue is time-based, not turn-based: a 2 s turn with no token is not yet stalled.
        assert!(!TurnMetrics {
            elapsed_ms: 2_900,
            ..TurnMetrics::default()
        }
        .is_stalled());
        assert!(TurnMetrics {
            elapsed_ms: 3_000,
            ..TurnMetrics::default()
        }
        .is_stalled());
    }

    /// #295 U4: the working row carries the interrupt hint the caller derived from the keymap.
    #[test]
    fn working_row_carries_the_interrupt_hint() {
        let segs = Row::working(
            1,
            TurnMetrics {
                elapsed_ms: 1000,
                input_tokens: 0,
                output_tokens: 0,
                time_to_first_token_ms: None,
                last_token_at_ms: None,
                context_used_pct: None,
            },
            Some("esc to interrupt"),
        )
        .segments();
        let joined: String = segs.iter().map(|s| s.text.as_str()).collect();
        assert!(
            joined.contains("esc to interrupt"),
            "interrupt hint missing: {joined}"
        );
        assert_eq!(segs.last().unwrap().token, Token::Hint);
    }

    /// #373: a running sub-agent is drawn on the live row as `waiting on <agent> · N tools`, and
    /// the count is the one the row was given — a redraw with a larger count draws the larger one.
    #[test]
    fn working_row_names_the_subagent_and_its_tool_count() {
        let row = |tools: usize| {
            let waiting = WaitingOn {
                name: "Explore".into(),
                tools,
                elapsed: None,
                rows: Vec::new(),
            };
            Row::working(1, TurnMetrics::default(), None).with_waiting(Some(waiting))
        };
        let joined: String = row(0).segments().iter().map(|s| s.text.as_str()).collect();
        assert!(
            joined.contains("waiting on Explore \u{b7} 0 tools"),
            "the row names the child and its count: {joined}"
        );
        let grown: String = row(3).segments().iter().map(|s| s.text.as_str()).collect();
        assert!(
            grown.contains("waiting on Explore \u{b7} 3 tools"),
            "a larger count redraws as-is: {grown}"
        );
        // No child running ⇒ no wait segment at all (the idle and child-free rows stay as they were).
        let none: String = Row::working(1, TurnMetrics::default(), None)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(!none.contains("waiting on"), "no invented wait: {none}");
    }

    /// #782: a pool wait is drawn as `waiting on N subtasks: T tools, <wait's own age>`. The age is
    /// the WAIT's, not the turn's: a pool entered late in a long turn must not read as hours old,
    /// which is the same false claim #373 fixed for a frozen count.
    #[test]
    fn working_row_names_the_pool_wait_with_its_own_elapsed() {
        let row = |subtasks: usize, tools: usize, secs: u64| {
            let pool = WaitingOn {
                name: format!("{subtasks} subtasks"),
                tools,
                elapsed: Some(std::time::Duration::from_secs(secs)),
                rows: Vec::new(),
            };
            Row::working(1, TurnMetrics::default(), None).with_pool_wait(Some(pool), 1)
        };
        let joined: String = row(2, 3, 12)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            joined.contains("waiting on 2 subtasks: 3 tools, 12.0s"),
            "the row names the pool, its tool count and the wait's own age: {joined}"
        );
        // One tool is not `1 tools`.
        let one: String = row(1, 1, 64)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            one.contains("waiting on 1 subtasks: 1 tool, 1m04s"),
            "a single tool stays singular past a minute: {one}"
        );
        // The pool verb, so the row does not read `Thinking…` over a busy pool.
        let verb: String = row(3, 0, 5)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            verb.contains(&format!("{POOL_WAIT_VERB}…")),
            "pool verb: {verb}"
        );
        // The turn's own clock is not substituted for the wait's.
        let long_turn = Row::working(
            1,
            TurnMetrics {
                elapsed_ms: 3_600_000,
                ..TurnMetrics::default()
            },
            None,
        )
        .with_pool_wait(
            Some(WaitingOn {
                name: "4 subtasks".into(),
                tools: 2,
                elapsed: Some(std::time::Duration::from_secs(30)),
                rows: Vec::new(),
            }),
            1,
        );
        let late: String = long_turn
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            late.contains(", 30.0s"),
            "the wait's age is drawn, not the hour-long turn's: {late}"
        );
    }

    /// #120 crit 4: the pool segment says WHAT the round is doing, not only how many rows it is.
    ///
    /// On the #782 text alone a round reads identically at every stage of its life: `3 subtasks` is
    /// the same string before the first row starts and after the last one finishes, so a row wedged
    /// on its first tool call for forty minutes is indistinguishable from a healthy round. The tally
    /// is per-state and the oldest still-running row is named — that is the row a stall shows up on.
    #[test]
    fn working_row_tallies_the_pool_rows_and_names_the_live_one() {
        let pool = |rows: Vec<crate::PoolRow>| WaitingOn {
            name: "3 subtasks".into(),
            tools: 4,
            elapsed: Some(std::time::Duration::from_secs(90)),
            rows,
        };
        let joined: String = Row::working(1, TurnMetrics::default(), None)
            .with_pool_wait(
                Some(pool(vec![
                    crate::PoolRow {
                        id: "a".into(),
                        label: "todo-1".into(),
                        state: crate::SubtaskState::Running,
                    },
                    crate::PoolRow {
                        id: "b".into(),
                        label: "todo-2".into(),
                        state: crate::SubtaskState::Running,
                    },
                    crate::PoolRow {
                        id: "c".into(),
                        label: "todo-3".into(),
                        state: crate::SubtaskState::Done,
                    },
                ])),
                1,
            )
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            joined.contains("(2 running, 1 done)"),
            "the row tallies each state: {joined}"
        );
        assert!(
            joined.contains("\u{b7} todo-1"),
            "the oldest live row is named: {joined}"
        );
        assert!(
            !joined.contains("todo-3"),
            "a finished row is counted, not named: {joined}"
        );

        // A failure is drawn, a settled row gets its own bucket rather than being dropped, and a
        // row the operator stopped is NOT counted as done: a row whose loop has stopped is not
        // running, and counting it nowhere made the tally disagree with the row above it.
        let failed: String = Row::working(1, TurnMetrics::default(), None)
            .with_pool_wait(
                Some(pool(vec![
                    crate::PoolRow {
                        id: "a".into(),
                        label: "todo-1".into(),
                        state: crate::SubtaskState::Exhausted,
                    },
                    crate::PoolRow {
                        id: "b".into(),
                        label: "todo-2".into(),
                        state: crate::SubtaskState::Settled,
                    },
                    crate::PoolRow {
                        id: "c".into(),
                        label: "todo-3".into(),
                        state: crate::SubtaskState::Cancelled,
                    },
                ])),
                1,
            )
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            failed.contains("(0 running, 1 failed, 1 settling, 1 cancelled)"),
            "a failed row is counted, a settled one under its own word, an Esc'd one as \
             cancelled, and none of them reads as running: {failed}"
        );
        assert!(
            !failed.contains("\u{b7} todo-"),
            "no live row, so nothing is named: {failed}"
        );

        // No rows at all draws exactly the #782 text — the shape every single-child wait uses.
        let none: String = Row::working(1, TurnMetrics::default(), None)
            .with_pool_wait(Some(pool(Vec::new())), 1)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            !none.contains('('),
            "an unrowed pool draws no empty tally: {none}"
        );
        assert!(
            none.contains("waiting on 3 subtasks: 4 tools, 1m30s"),
            "the #782 text is unchanged without rows: {none}"
        );
    }

    /// #295-U2: before the provider reports, no token claim is drawn at all (never a false `0`) —
    /// and that holds after the 30 s reveal too, when only the clock appears.
    #[test]
    fn working_row_draws_no_token_count_before_usage() {
        let _env = spinner_env_guard();
        let joined: String = Row::working(1, TurnMetrics::default(), None)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(
            joined, "jack \u{25b8} .\u{2092}\u{2218} Thinking…",
            "verb only: {joined}"
        );
        let late: String = Row::working(
            1,
            TurnMetrics {
                elapsed_ms: ELAPSED_REVEAL_MS,
                ..TurnMetrics::default()
            },
            None,
        )
        .segments()
        .iter()
        .map(|s| s.text.as_str())
        .collect();
        assert!(!late.contains("↓"), "no invented estimate: {late}");
    }

    #[test]
    fn elapsed_formatting() {
        assert_eq!(fmt_elapsed(1200), "1.2s");
        assert_eq!(fmt_elapsed(123_000), "2m03s");
    }

    /// #295: the three surfaces that print a duration agree about it. A span under a minute keeps
    /// each caller's own decimals (`12.4s` on a card, `42s` on a pill); a span of a minute or more
    /// switches to the status row's minute form, so a five-minute call can no longer read `300.4s`
    /// on its card and `300s` on its pill while the row beside it says `5m00s`.
    #[test]
    fn span_formatting_agrees_across_the_surfaces() {
        // Sub-minute: the caller's decimals survive, which is what keeps every pinned frame.
        assert_eq!(fmt_span(0.2, 1), "0.2s");
        assert_eq!(fmt_span(1.5, 1), "1.5s");
        assert_eq!(fmt_span(42.0, 0), "42s");
        assert_eq!(fmt_span(59.9, 1), "59.9s");
        // A minute and over: one minute form, identical to `fmt_elapsed`'s.
        assert_eq!(fmt_span(60.0, 1), "1m00s");
        assert_eq!(fmt_span(123.4, 1), "2m03s");
        assert_eq!(fmt_span(123.0, 0), "2m03s");
        assert_eq!(fmt_span(300.4, 1), "5m00s");
        assert_eq!(fmt_span(300.0, 0), "5m00s");
        // The row's own path already had this shape; the two must not drift apart.
        assert_eq!(fmt_span(123.0, 1), fmt_elapsed(123_000));
        // A negative span (a clock that went backwards) is not a `-0.0s`.
        assert_eq!(fmt_span(-5.0, 1), "0.0s");
    }

    #[test]
    fn token_counts_are_compact() {
        assert_eq!(fmt_tokens(0), "0");
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(1_000), "1.0k");
        assert_eq!(fmt_tokens(26_850), "26.9k");
        assert_eq!(fmt_tokens(1_250_000), "1.2M");
    }

    /// T2-5 (#431): the working row paints the context used percentage the statusline payload
    /// defines — and paints **nothing** when the field is `None` (no usage frame or no window).
    #[test]
    fn working_row_paints_the_context_percentage_only_when_known() {
        let with_pct = Row::working(
            0,
            TurnMetrics {
                context_used_pct: Some(42.0),
                ..TurnMetrics::default()
            },
            None,
        )
        .segments()
        .iter()
        .map(|s| s.text.as_str())
        .collect::<String>();
        assert!(
            with_pct.contains("ctx 42%"),
            "context pct missing: {with_pct}"
        );
        // Unknown ⇒ no claim at all — the same rule the token estimate follows (never a false 0).
        let unknown = Row::working(0, TurnMetrics::default(), None)
            .segments()
            .iter()
            .map(|s| s.text.as_str())
            .collect::<String>();
        assert!(!unknown.contains("ctx"), "no invented pct: {unknown}");
    }

    #[test]
    fn context_percentage_is_whole_and_clamped() {
        assert_eq!(fmt_pct(42.4), "42");
        assert_eq!(fmt_pct(42.6), "43");
        assert_eq!(fmt_pct(-5.0), "0");
        assert_eq!(fmt_pct(130.0), "100");
    }

    #[test]
    fn matches_the_pinned_effort_token() {
        assert_eq!(effort_status_token("high"), "● high · /effort");
    }

    /// #437: while a tool call runs, the row names the COMMAND, not the model.
    ///
    /// The per-turn verb is stable by design (T-32), but it is a claim about what the model is
    /// doing — and a foreground command leaves the model idle for its whole duration. With the
    /// issue's own numbers (`Thinking` for a turn whose id selects it) the row must read
    /// `Running…`. The same call told to `with_tool_running(true)` twice draws the identical row,
    /// so the tool verb does not flicker; clearing it restores the turn's own verb.
    #[test]
    fn a_running_tool_call_renames_the_verb_and_keeps_it_stable() {
        // The spinner style is process-global and a neighbour row sets it: two redraws only match while
        // nobody switches it in between.
        let _env = spinner_env_guard();
        let metrics = TurnMetrics {
            elapsed_ms: 3_036_000, // the issue's `50m36s`
            last_token_at_ms: Some(0),
            ..TurnMetrics::default()
        };
        // `spinner_verb(1)` is "Thinking" — the verb the issue saw frozen over a live child.
        assert_eq!(spinner_verb(1), "Thinking");
        let running = || {
            Row::working(1, metrics, None)
                .with_tool_running(true)
                .segments()
                .into_iter()
                .map(|s| s.text)
                .collect::<String>()
        };
        let row = running();
        assert!(
            row.contains("Running\u{2026}"),
            "a running command is named as such: {row}"
        );
        assert!(
            !row.contains("Thinking\u{2026}"),
            "the model is not thinking while its command runs: {row}"
        );
        // Stable: two redraws of the same in-flight call are byte-identical (no flicker, T-32).
        assert_eq!(
            row,
            running(),
            "the tool verb must not flicker between redraws"
        );
        // The clock keeps counting: at 50m36s the elapsed column is drawn and is not the 0 that a
        // never-recomputed `elapsed_ms` would show.
        assert!(
            row.contains("50m36s"),
            "the elapsed column is drawn from the live metrics: {row}"
        );
        // Cleared (the call finished) ⇒ the turn's own verb returns.
        let after: String = Row::working(1, metrics, None)
            .segments()
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert!(after.contains("Thinking\u{2026}"), "verb restored: {after}");
    }

    /// #767: the idle row must SAY a turn ended. Before this the idle row was byte-identical
    /// whether the last turn finished its work or stopped too early, so a session sitting idle by
    /// mistake looked exactly like a finished one — the reported defect.
    #[test]
    fn an_idle_row_leads_with_waiting_when_the_turn_ended() {
        let plain = joined(Row::idle("enter submits"));
        assert!(
            !plain.contains(WAITING_FOR_YOU),
            "an unqualified idle row must be unchanged: {plain}"
        );

        let waiting = joined(Row::idle("enter submits").waiting_for_you(true));
        assert!(
            waiting.starts_with(WAITING_FOR_YOU),
            "the state leads the row, ahead of the optional hint copy: {waiting}"
        );
        assert!(
            waiting.contains("enter submits"),
            "the hints still follow it: {waiting}"
        );

        // With no hints at all the flag still draws — "waiting for you" with nothing after it, never
        // a dangling separator.
        let bare = joined(Row::idle("").waiting_for_you(true));
        assert_eq!(bare, WAITING_FOR_YOU);

        // The builder is a no-op on the working row: there is nothing to wait for mid-turn.
        let working: String = Row::working(1, TurnMetrics::default(), None)
            .waiting_for_you(true)
            .segments()
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert!(!working.contains(WAITING_FOR_YOU), "working row: {working}");
    }

    /// #437: a tool's silence is explained, so it is not the stall cue. The same 10 s of no token
    /// that turns the verb red turns nothing red while a command is running.
    #[test]
    fn a_running_tool_call_is_not_a_stall() {
        let quiet = TurnMetrics {
            elapsed_ms: 10_000,
            last_token_at_ms: None,
            ..TurnMetrics::default()
        };
        let live: Vec<Segment> = Row::working(1, quiet, None)
            .with_tool_running(true)
            .segments();
        assert_eq!(live[1].token, Token::SpinnerGlyph, "a running call is live");
        // Without a running call the same metrics ARE stalled — the cue still works.
        assert_eq!(
            Row::working(1, quiet, None).segments()[1].token,
            Token::Error,
            "the stall cue is unchanged when no tool runs"
        );
        // A stalled mark is red, so its ramp shade is dropped rather than fighting the hue.
        assert_eq!(
            Row::working(1, quiet, None).segments()[1].shade,
            None,
            "a stalled cell takes the red, not a ramp shade"
        );
    }

    // ---- #798: the persistent memory-hold marker ------------------------------------------

    /// The marker is STATE: it must appear on both row shapes, survive the idle row's rebuild, and
    /// be drawn in the warning hue so it out-ranks the ordinary status text.
    #[test]
    fn the_hold_marker_rides_both_rows_and_never_leads_with_a_separator() {
        let quiet = |ms: u64| TurnMetrics {
            elapsed_ms: ms,
            ..TurnMetrics::default()
        };
        let working =
            joined(Row::working(1, quiet(0), None).with_memory_hold(Some("mem: HELD x3")));
        assert!(working.contains("mem: HELD x3"), "{working}");
        // Never a doubled or orphaned separator around it.
        assert!(!working.contains("· ·"), "{working}");
        assert!(!working.ends_with("· "), "{working}");

        // The marker must carry the warning hue wherever it lands.
        let marker = Row::idle("· phrase")
            .with_memory_hold(Some("mem: HELD x3"))
            .segments()
            .into_iter()
            .find(|s| s.text.contains("mem: HELD"))
            .expect("the marker is drawn");
        assert_eq!(
            marker.token,
            Token::Warning,
            "a hold is a warning, not noise"
        );

        // Pushed FIRST on the idle row, because the bug's failure mode was a row that looked
        // quietly finished; it must not be trailing copy the fitter drops first.
        let idle = joined(Row::idle("mid hint").with_memory_hold(Some("mem: HELD x3")));
        assert!(
            idle.starts_with("mem: HELD"),
            "the marker leads the idle row: {idle}"
        );

        // `None` — the recovered state — leaves the row exactly as it was.
        assert_eq!(
            joined(Row::idle("mid hint").with_memory_hold(None)),
            joined(Row::idle("mid hint"))
        );
        // And a blank marker is not drawn as an empty segment.
        assert_eq!(
            joined(Row::idle("mid hint").with_memory_hold(Some("  "))),
            joined(Row::idle("mid hint"))
        );
    }
}
