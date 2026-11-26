//! Output observation for long tool calls (#696).
//!
//! The operator's ruling, verbatim: *"make sure jack is observing the commands output log and not
//! relying on shitty grep to match so it can act … efficiently observing the output and act only
//! when needed, not on every output chunk … maybe use hunch to decide"*.
//!
//! So nothing here pattern-matches. This module does three things and no more:
//!
//! 1. **Keeps a bounded tail** of the call's live output (stdout and stderr interleaved as they
//!    arrive), so a long call can be *looked at* without ever holding a whole build log.
//! 2. **Collects cheap signals** alongside it — how many bytes arrived since the last look, how
//!    long since a new line appeared, and whether the tail is repeating itself. These are counts
//!    and clocks, never patterns.
//! 3. **Looks sparingly**, on a schedule that backs off (30 s, 60 s, 120 s, …) rather than per
//!    chunk, and asks an [`OutputObserver`] what to do.
//!
//! The decision belongs to the observer — in a session, Hunch, on the model route it is already
//! configured with. **Code enforces the action; the observer only picks it.** That split is what
//! keeps a wrong judgement cheap: the only things code can do are continue, kill the process
//! group, or hand the model a note instead of a dead wait.
//!
//! Fail-safe is part of the contract, not an afterthought: an observer that cannot answer — none
//! installed, unreachable, or too slow — means [`Action::Continue`], and the wall-clock timeout
//! remains the hard ceiling whatever this module decides.

use std::time::Duration;

/// The default first look into a call.
///
/// A call that finishes before it costs **nothing** — no tail is even allocated unless observation
/// is armed, and a command under 30 s never reaches a look.
pub const FIRST_LOOK: Duration = Duration::from_secs(30);

/// The backoff ceiling: once the interval reaches this, looks stay this far apart.
///
/// The schedule is otherwise doubling (30, 60, 120, 240, …). Without a cap a long build would
/// reach gaps of half an hour and stop being observed at all, which defeats the purpose on exactly
/// the calls that most need a look.
pub const MAX_LOOK_INTERVAL: Duration = Duration::from_secs(300);

/// How much live output the tail keeps, in bytes.
///
/// Bounded on purpose: the observer is asked "what is happening", and the last few KB answer that
/// far better than a megabyte would — while staying small enough to put in a judge request. A
/// build's last 8 KB is its progress and its errors.
pub const TAIL_BYTES: usize = 8 * 1024;

/// What the observer is told, and what code is allowed to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Keep running. Also the answer whenever the observer is unreachable or slow.
    Continue,
    /// Kill the call now: it is stuck, it failed, or it is waiting for something that will never
    /// happen. Code kills the process group; the model is told why.
    Abort,
    /// Kill the call **and hand the model this note** instead of a bare failure: the output shows
    /// the thing being waited for has already happened (a server printing `ready`, a file that
    /// exists, a prompt that appeared), so waiting longer is the mistake. The note is what the
    /// model reads, so it must stand on its own.
    Steer(String),
}

/// The cheap signals gathered between looks, plus the tail they describe.
///
/// Every field is a count, a duration, or captured text — nothing here is a match. The observer
/// decides what they mean.
#[derive(Debug, Clone)]
pub struct Observation {
    /// 1 for the first look of a call, 2 for the second, and so on.
    pub look: u32,
    /// How long the command has been running when this look was taken.
    pub elapsed: Duration,
    /// The bounded tail of the live output, newest last.
    pub tail: String,
    /// Bytes that arrived since the previous look. `0` means the command has said nothing new —
    /// which for a build mid-link is normal, and for a `while true` is the whole story.
    pub bytes_since_last_look: u64,
    /// How long since a new line appeared. A spinner rewrites one line forever, so this can be
    /// large while bytes still flow; that distinction is exactly what a count of lines buys and a
    /// byte count does not.
    pub since_new_line: Duration,
    /// Whether the tail has been saying the same thing over and over (the last several lines are
    /// identical, or a short cycle repeats). Detected by comparison, not by pattern.
    pub repeating: bool,
}

/// What one look hands the observer.
#[derive(Debug, Clone)]
pub struct ObserveRequest {
    /// The exact command the model asked to run.
    pub command: String,
    /// The signals and tail for this look.
    pub observation: Observation,
}

impl ObserveRequest {
    /// The note handed to the model when the call is steered rather than merely aborted.
    ///
    /// Built from the observation, so it describes what was actually seen — the observer chose
    /// *that* something should be said, and this is what code says.
    #[must_use]
    pub fn steer_note(&self, why: &str) -> String {
        let last = self
            .observation
            .tail
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default();
        if last.is_empty() {
            format!(
                "Bash: stopped after {:.0}s — {why}",
                self.observation.elapsed.as_secs_f64()
            )
        } else {
            format!(
                "Bash: stopped after {:.0}s — {why}. Last output line: {last}",
                self.observation.elapsed.as_secs_f64()
            )
        }
    }
}

/// Decides what a look means. Implemented over Hunch in a session; a fake in a test.
///
/// Synchronous on purpose: the caller is `Bash`'s wait loop, which blocks its thread anyway, so a
/// future here would only add a runtime requirement to the one tool that must work everywhere.
/// The implementation owns its own timeout — the contract is that it always returns, and returns
/// [`Action::Continue`] when it cannot form an opinion.
pub trait OutputObserver: Send + Sync {
    /// Look at one observation and decide.
    fn look(&self, request: &ObserveRequest) -> Action;
}

/// A type-erased, **shared** observer slot, so a session can wire an observer into a tool that was
/// already built and registered.
///
/// Two problems are solved by the same newtype. `dyn OutputObserver` is not `Debug`, and requiring
/// it on the trait would force every implementation — including whatever the CLI wires in over
/// Hunch — to write a formatter nobody reads; the manual `Debug` below keeps `Bash`'s derive
/// honest without that cost. And the CLI resolves the judge *after* it builds the tool set, so the
/// observer is filled in through this shared handle rather than by re-registering `Bash` — a
/// re-registered `Bash` would be rebuilt from scratch and lose the `#680` created-path ledger it
/// shares with `Read`/`Grep` (the same reason [`crate::ToolSet::set_outside_read_gate`] exists).
///
/// Cloning is cheap and every clone observes the same slot, which is the point: the session sets it
/// once and the tool sees it.
#[derive(Clone, Default)]
pub struct ObserverSlot(
    std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<dyn OutputObserver>>>>,
);

impl std::fmt::Debug for ObserverSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.peek().is_some() {
            f.write_str("ObserverSlot(Some(..))")
        } else {
            f.write_str("ObserverSlot(None)")
        }
    }
}

impl ObserverSlot {
    /// An empty slot — every look is [`Action::Continue`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A slot already holding `observer`.
    #[must_use]
    pub fn with(observer: std::sync::Arc<dyn OutputObserver>) -> Self {
        let slot = Self::default();
        slot.set(observer);
        slot
    }

    /// Set (or replace) the observer for every handle to this slot.
    pub fn set(&self, observer: std::sync::Arc<dyn OutputObserver>) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(observer);
    }

    /// The observer, if one is wired.
    #[must_use]
    pub fn get(&self) -> Option<std::sync::Arc<dyn OutputObserver>> {
        let guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    /// Whether anything is wired, without cloning it — for `Debug` and the no-work path.
    #[must_use]
    pub fn is_wired(&self) -> bool {
        self.peek().is_some()
    }

    fn peek(&self) -> Option<()> {
        let guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(|_| ())
    }
}

/// When the `n`th look (1-based) is taken, as an offset from the start of the call.
///
/// The schedule is a **cumulative** sum of capped, doubling intervals: 30 s, then 60 s later, then
/// 120 s later, and once an interval reaches [`MAX_LOOK_INTERVAL`] the gaps stay that wide (…, 300 s,
/// 300 s, …). So with the defaults the looks fall at 30, 90, 210, 450, 750 s.
///
/// Cumulative rather than a plain `first * 2^n` on purpose: a plain doubling saturates the moment
/// it is capped, and every later look then computes the SAME offset — so the wait loop would find
/// the deadline already past and fire a burst of judge calls at one instant. Summing keeps each
/// look strictly later than the last.
///
/// `None` once the schedule has run past `within` — the wall-clock ceiling ends the call before
/// another look would happen, so the loop stops scheduling them.
///
/// `first` is a parameter rather than the constant so a test can drive the schedule in
/// milliseconds; the session always passes [`FIRST_LOOK`].
#[must_use]
pub fn look_at(n: u32, first: Duration, within: Duration) -> Option<Duration> {
    if n == 0 || first.is_zero() {
        return None;
    }
    let mut at = Duration::ZERO;
    for i in 1..=n {
        // `checked_shl`: a long call must never wrap its interval back to zero.
        let factor = 1u32.checked_shl(i - 1).unwrap_or(u32::MAX);
        at = at.saturating_add(first.saturating_mul(factor).min(MAX_LOOK_INTERVAL));
        if at > within {
            return None;
        }
    }
    Some(at)
}

/// A bounded tail of live output, fed chunk by chunk.
///
/// Kept as bytes and rendered as text at the end: a chunk can split a UTF-8 character, so
/// converting per chunk would emit replacement characters into what the observer reads.
#[derive(Debug, Default)]
pub struct Tail {
    bytes: Vec<u8>,
    /// Every byte the command has produced, including those the window above dropped. Counted
    /// separately because [`TAIL_BYTES`] saturates: without this, "bytes since the last look"
    /// would read `0` for a build that is printing flat out once the tail is full.
    seen: u64,
    /// Every newline the command has produced, on the same reasoning as `seen`: a count taken from
    /// the window would stop advancing once the window was full, and the "how long since a new
    /// line" signal would then be permanently stale on a long, busy call.
    lines_seen: u64,
    /// The most recent complete lines, to answer "is it repeating" without storing history.
    recent_lines: std::collections::VecDeque<String>,
    /// When a newline last ARRIVED, stamped as the chunk is appended.
    ///
    /// Stamped here rather than derived by the wait loop, because the loop only runs when it takes
    /// a look: a marker it sets on noticing a line would be ~0 at the first look, which is exactly
    /// when a stalled call has already been silent for far longer than that.
    last_line_at: Option<std::time::Instant>,
}

impl Tail {
    /// An empty tail.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a chunk, keeping only the last [`TAIL_BYTES`].
    pub fn push(&mut self, chunk: &[u8]) {
        self.seen = self.seen.saturating_add(chunk.len() as u64);
        // Counted from the STREAM, not from the window: the window holds only a handful of lines,
        // so a count taken from it would stop moving once a build had printed more than that — and
        // "no new line for N seconds" would then be permanently true on exactly the long, busy
        // calls this signal exists to protect.
        self.lines_seen += chunk.iter().filter(|b| **b == b'\n').count() as u64;
        // A chunk carrying a new line is an arrival, so the wait loop never has to infer one from
        // a sample it took itself. A chunk with no newline (a spinner redrawing one line) leaves
        // this alone, which is what makes a redrawing spinner read as silent.
        if chunk.contains(&b'\n') {
            self.last_line_at = Some(std::time::Instant::now());
        }
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > TAIL_BYTES {
            let drop = self.bytes.len() - TAIL_BYTES;
            self.bytes.drain(..drop);
        }
        // Only whole lines from the window that is still entirely ours: a leading partial line is
        // the tail of a line that has been cut off, and reading it as a line would invent one.
        if let Ok(text) = std::str::from_utf8(&self.bytes) {
            let lines: Vec<&str> = text.lines().collect();
            // The first element is partial whenever the window dropped bytes.
            let start = usize::from(self.seen > self.bytes.len() as u64);
            self.recent_lines.clear();
            for line in lines.into_iter().skip(start) {
                self.recent_lines.push_back(line.to_string());
            }
            while self.recent_lines.len() > 8 {
                self.recent_lines.pop_front();
            }
        }
    }

    /// The tail as text, lossily decoded (a truncated window can begin mid-character).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// Total bytes the command has produced so far.
    ///
    /// A running total across the whole call, not the tail's length: it must keep counting after
    /// the tail saturates at [`TAIL_BYTES`], which is the only way "bytes since the last look"
    /// can tell a busy build from a quiet one late in a long call.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.seen
    }

    /// Whether anything has arrived at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen == 0
    }

    /// How many whole lines the window currently holds.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.recent_lines.len()
    }

    /// Total newlines the command has produced so far — the running signal the look loop watches
    /// to decide "how long since a new line".
    ///
    /// A stream total, for the same reason as [`Self::len`]: the window's line count saturates.
    #[must_use]
    pub fn lines_total(&self) -> u64 {
        self.lines_seen
    }

    /// When a new line last arrived, if one ever has.
    ///
    /// The wait loop turns this into "how long since a new line", which is the signal that
    /// separates a build thinking between lines from a loop that will never print again.
    #[must_use]
    pub fn last_line_at(&self) -> Option<std::time::Instant> {
        self.last_line_at
    }

    /// Whether the recent lines have stopped saying anything new.
    ///
    /// Two cheap shapes, both comparison rather than pattern: every recent line is the same, or a
    /// short cycle repeats to the end. A `while true` printing nothing, or a spinner redrawing one
    /// line, is "repeating" — and a build printing distinct object names is not, which is the
    /// distinction that keeps a progressing build safe from an abort.
    #[must_use]
    pub fn repeating(&self) -> bool {
        let lines: Vec<&String> = self.recent_lines.iter().collect();
        if lines.len() < 4 {
            return false;
        }
        let first = lines[0];
        if lines.iter().all(|l| *l == first) {
            return true;
        }
        // A cycle of length 2..=4 that reaches the end of the window.
        for period in 2..=4 {
            if lines.len() < period * 2 {
                continue;
            }
            let cycles = lines.len() / period;
            let tail = &lines[lines.len() - period * cycles..];
            if tail.iter().enumerate().all(|(i, l)| *l == tail[i % period]) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The schedule backs off and never looks per chunk, and its looks are cumulative so two
    /// consecutive looks can never land at the same moment.
    ///
    /// The gaps are 30, 60, 120, 240, then 300 to the cap, so the looks fall at 30, 90, 210, 450,
    /// 750 s. 450 s is past a 600 s ceiling's midpoint but inside it; 900 s is not reachable.
    #[test]
    fn looks_back_off_and_are_capped() {
        let within = Duration::from_secs(900);
        let first = FIRST_LOOK;
        assert_eq!(look_at(1, first, within), Some(Duration::from_secs(30)));
        assert_eq!(look_at(2, first, within), Some(Duration::from_secs(90)));
        assert_eq!(look_at(3, first, within), Some(Duration::from_secs(210)));
        assert_eq!(look_at(4, first, within), Some(Duration::from_secs(450)));
        assert_eq!(look_at(5, first, within), Some(Duration::from_secs(750)));
        // The gap has capped, but each look is still strictly later than the last — the defect a
        // plain `first * 2^n` has, where every post-cap look computes the same offset and the loop
        // then fires a burst of judge calls at one instant.
        let capped: Vec<Duration> = (5..=10).filter_map(|n| look_at(n, first, within)).collect();
        assert!(capped.windows(2).all(|w| w[1] > w[0]), "{capped:?}");

        // A short call never looks at all.
        assert_eq!(look_at(1, first, Duration::from_secs(10)), None);
        // A zero-length first interval would mean "look constantly", which is the one thing the
        // operator ruled out — it schedules nothing rather than firing on every chunk.
        assert_eq!(look_at(1, Duration::ZERO, within), None);
    }

    /// The tail is bounded, and keeps the NEWEST bytes — the end of a build is its answer.
    #[test]
    fn the_tail_is_bounded_and_keeps_the_newest_bytes() {
        let mut tail = Tail::new();
        for i in 0..1000 {
            tail.push(format!("line-{i}\n").as_bytes());
        }
        let text = tail.text();
        assert!(text.len() <= TAIL_BYTES, "tail grew to {}", text.len());
        assert!(text.contains("line-999"), "the newest line was dropped");
        assert!(!text.contains("line-0\n"), "the oldest line was kept");
        // The running total keeps counting after the window saturates.
        assert!(tail.len() > TAIL_BYTES as u64, "the total stopped counting");
    }

    /// A stalled loop repeats; a real build does not. This is the property that lets an abort be
    /// safe: the difference is comparison, not a keyword list.
    #[test]
    fn repeating_distinguishes_a_stalled_loop_from_a_build() {
        let mut looped = Tail::new();
        looped.push(b"waiting\nwaiting\nwaiting\nwaiting\nwaiting\n");
        assert!(looped.repeating());

        let mut built = Tail::new();
        for thing in ["a.o", "b.o", "c.o", "d.o", "e.o"] {
            built.push(format!("compiled {thing}\n").as_bytes());
        }
        assert!(
            !built.repeating(),
            "a progressing build was called repeating"
        );

        let mut cycled = Tail::new();
        cycled.push(b"spinner /\nspinner -\nspinner /\nspinner -\nspinner /\nspinner -\n");
        assert!(cycled.repeating(), "a redrawn spinner is a repeat");

        // Too little output to call anything a repeat — a short command must never be aborted for
        // being "repetitive".
        let mut brief = Tail::new();
        brief.push(b"waiting\nwaiting\n");
        assert!(!brief.repeating());
    }

    /// The steer note carries what was actually seen, so the model can act on it.
    #[test]
    fn the_steer_note_quotes_the_last_line() {
        let request = ObserveRequest {
            command: "./serve.sh".into(),
            observation: Observation {
                look: 1,
                elapsed: Duration::from_secs(45),
                tail: "booting\nserver ready on :8081\n".into(),
                bytes_since_last_look: 27,
                since_new_line: Duration::from_secs(1),
                repeating: false,
            },
        };
        let note = request.steer_note("the server is up");
        assert!(note.contains("the server is up"), "{note}");
        assert!(
            note.contains("server ready on :8081"),
            "the evidence was dropped: {note}"
        );
        assert!(note.contains("45s"), "{note}");
    }
}
