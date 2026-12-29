//! The `Monitor` tool's session sink (#431) — where a monitored script's output becomes a wake.
//!
//! `jack-tools` owns *how* a script is started; this owns *what the session does with its output*.
//! The seam is [`jack_tools::MonitorSink`], and the one implementation here is shared by both live
//! launches (the `-p` turn and the interactive session) so the two cannot relay differently.
//!
//! ## Why the report channel is the destination
//!
//! A monitor window is **not** a subagent report, but it must reach the lead by the same route.
//! Both drivers already relay everything on their [`NotificationChannel`] without the user
//! prompting — `-p` in `relay_background`, the interactive loop in its relay arm — so depositing a
//! window there reuses ONE tested wake path instead of adding a second notification system with
//! its own timing and its own coalescing.
//!
//! ## Why the wake is separate from the queue
//!
//! Depositing is not waking: the interactive driver's idle loop selects on a keystroke, the
//! sub-agent tree, and one `Notify` — nothing polls the channel. So a window that is only deposited
//! waits for the user to type, which is the opposite of "wake me while it is still running". The
//! caller therefore passes the same waker its driver already listens on, and this sink fires it
//! after the deposit.
//!
//! ## What this deliberately does NOT do
//!
//! It registers nothing on [`TaskRegistry`]. `StopWorker` stops a *worker* by setting a token its
//! agent polls at loop boundaries, and a monitor is a detached shell that never polls one — an
//! entry here would be addressed by a key that cancels the wrong thing. The row a watch *does*
//! get is published on this sink instead (#617, [`KIND_MONITOR`]), which is what lets `ctrl+x`
//! stop one by name while `tasks.cancel` stays the child path. It would also make `-p`'s
//! end-of-run wait (the inline loop in `crates/jack-cli/src/turn.rs`, which turns over while
//! `TaskRegistry::running() > 0`) hold the process open for the script's whole life, up to
//! `timeoutSeconds`. A monitor is bounded by [`MonitorTool`]'s own `timeoutSeconds`, which is the
//! control the capture documents.
//!
//! ## The pending count (#467)
//!
//! Because of that, `TaskRegistry::running()` is `0` for a live monitor, and `-p`'s end-of-run wait
//! used to see "nothing to wait for" and exit the instant its turn settled — killing the script
//! *and* the promise the tool result had just made ("You will be woken with its output as it
//! prints, and once more when it exits"). A wake alone could not fix that: the loop never reaches
//! its wait if the predicate is already false.
//!
//! So the sink also counts what it is watching: [`PendingMonitors`] goes up in
//! [`MonitorSink::started`] and down on the event that carries an exit. `-p` folds that count into
//! its end-of-run predicate. Unlike a registry entry it is not a stop handle — it is a *liveness*
//! fact, and it is bounded by the same `timeoutSeconds` the capture already documents: `started`
//! fires only after a successful spawn, and every sampler path ends in an event whose `exit` is
//! `Some`, so the count returns to zero on its own.
//!
//! ## An unchanged window is not a wake (#768)
//!
//! The sampler emits a window whenever the script printed **anything** in the interval, which is the
//! capture's contract ("multiple lines from one window are coalesced"). A script that repeats
//! itself — the documented `until <check>; do sleep 2; done` shape echoing the same line every
//! tick, a `tail -f` that reprints, a poller whose status line has not moved — therefore produced
//! one deposit **and one wake every interval** carrying bytes the lead already had. Each wake
//! interrupts an idle driver to start a relay turn that adds nothing.
//!
//! So a window whose content is identical, in full, to the window just delivered is folded here
//! rather than delivered: no deposit, no wake. The folded run is not silent — the next window that
//! does differ (or the job's ending) names how many unchanged windows were folded before it, so a
//! watch that printed the same line for a minute reads as a quiet watch. A watch that stays quiet
//! past the stall threshold is reported once; see the next section.
//!
//! Three deliberate limits, stated rather than implied:
//!
//! - the comparison is against the **previously delivered** window only, one slot per session and
//!   shared by every clone, because that is the only repeat the sampler can produce (it prints
//!   again, it never prints selectively);
//! - a repeat is compared by **content**, not by arrival — a window that equals itself is folded
//!   even if another watch delivered a window in between, and two watches printing the same bytes
//!   never fold each other, because the id is part of the key;
//! - a **terminal** event is never folded. It states how the job ended, which is the one thing a
//!   lead must be woken for even when the closing residue repeats the last window's content.
//!
//! ## A window that differs only in its clock is the same window (#789)
//!
//! #768 compares **bytes**, which catches only a script that prints a literally identical line. The
//! defect #789 measured is one step out from that: the watch printed a real status line every 15 s
//! and the only thing that moved was the clock inside it.
//!
//! ```text
//! 09:55:06 offline
//! 09:55:16 offline
//! ```
//!
//! Every one of those was "new" to a byte comparison, so every one was delivered and woke the lead:
//! **47 monitor-update rows over 64 window bodies against 4 distinct states** in the session the
//! issue was filed from — 91% of the wakes were redundant. Byte equality alone would have caught 8
//! of the 64.
//!
//! So the comparison is made over a **normalised** copy: the volatile parts of a line — wall clock,
//! elapsed times, durations, PIDs, hex ids, `tx`/`rx` counters, a bare number — are replaced by
//! placeholder tokens before the hash, and the same replacements are applied to both sides. What
//! survives is the STATE, which is the only thing a lead reacts to.
//!
//! The normalisation is deliberately narrow, because a number that is the watch's SUBJECT must still
//! register as a change — `port 22` opening is the whole point of the watch in the issue. The rule
//! is therefore that a number is volatile only when it is *labelled* as one of the volatile kinds
//! (`tx 468`, `pid 9911`, `in 2.3s`) or is a clock/date shape; a bare number is stripped only in a
//! window that ALSO carries a clock (a poller stamping every line), never in a window whose numbers
//! are the payload (`load 4.1 3.8 3.2` compares unchanged against itself and moved when it changes,
//! because the digits are still in the compared text).
//!
//! The log file is untouched by any of this. `tail -f` on the path the tool result names still shows
//! every poll exactly as the script wrote it — the fold is about what the LEAD is told, never about
//! what is recorded. The transcript's own digest of an evicted window likewise still names the log.
//!
//! ## A stalled watch is reported once, then left alone (#768)
//!
//! Folding an unchanged window removes the *wake*, but it also removes the only thing that would
//! ever have told the operator the watch is stuck: the transcript simply goes quiet, and a lead that
//! was promised "you will be woken as it prints" cannot tell a silent watch from a dead one. So the
//! fold carries its own clock. The first repeat starts it; once the same window has been reprinted
//! for `MonitorRelay::stall_after` (default `DEFAULT_STALL_AFTER`, 120 s), the sink delivers **one**
//! report naming the watch and how long it has been quiet, and then folds the rest of that run
//! silently. A watch that prints something new resets the clock, so a recovered poller is delivered
//! normally and can stall again later (and be reported once more).
//!
//! The report is deliberately not a failure: the job is still running, `timeoutSeconds` still bounds
//! it, and the live count still holds the driver. It is the *information* the fold withheld, said
//! once rather than on every interval.
//!
//! A watch that prints **nothing at all** cannot be detected here — there is no window to observe —
//! and is bounded by the `timeoutSeconds` the capture already documents. That limit is stated, not
//! implied: this module never invents a second timer for a job it has heard nothing from.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jack_core::{CompletionNotification, NotificationChannel, SpawnHandle};
use jack_tools::{LiveWatch, MonitorEvent, MonitorJob, MonitorSink};

/// One watch this session is still running (#471), as the sink holds it.
///
/// Not a registry entry (see the module docs): it carries the watch's own process group, which is
/// what a stop signals, and the instant it was armed, which is what the model-facing live set
/// reports as an age. The registry lives here in the sink so the tool, the TUI count and the stop
/// path all read ONE set.
struct LiveEntry {
    id: String,
    description: String,
    command: String,
    process_group: Option<u32>,
    armed: Instant,
    /// The job's own output file, so a live row can open a tail of it (#772).
    output_path: std::path::PathBuf,
}

/// How many monitors this session is still watching (#467).
///
/// Shared by the sink that increments it and the driver whose end-of-run predicate reads it, which
/// is why it is a handle and not a field. See the module docs for why this is not a registry entry.
#[derive(Clone, Debug, Default)]
pub struct PendingMonitors(Arc<AtomicUsize>);

impl PendingMonitors {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monitors still running. `0` means nothing here is holding the driver open.
    #[must_use]
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    fn started(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    /// Decrement, saturating: a terminal event for a job whose `started` was never seen (a sink
    /// constructed mid-flight, as every test below does) must not wrap to `usize::MAX` and hold the
    /// driver open forever.
    ///
    /// `fetch_update` is deprecated in favour of `Atomic::try_update`, but that spelling is still
    /// UNSTABLE on this workspace's declared floor — rustc 1.86 rejects it with E0658
    /// (`atomic_try_update`) — and this module compiles unconditionally, so `msrv-floor` builds it
    /// there. `fetch_update` is the only spelling that compiles at BOTH ends, so the deprecation is
    /// expected here and suppressed at this item rather than followed into an unstable API, which
    /// would trade a lint for a broken MSRV promise. Revisit when the declared floor passes the
    /// rename.
    #[allow(deprecated)]
    fn finished(&self) {
        let _ = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_sub(1))
            });
    }
}

/// How long a watch must reprint the SAME window before it is reported as stalled (#768).
///
/// Two minutes, chosen to match the failure the issue measured: the stuck watch there posted an
/// identical update "roughly every 1-2 minutes" and ran for a quarter of an hour. A shorter value
/// would report an ordinary slow poller (`until curl ...; do sleep 20; done` whose check takes a
/// while) as stuck; a longer one would let the operator's 15-minute loop go a third unreported.
///
/// It is a **threshold on one uninterrupted repeat**, not a total: any new output resets it, so a
/// watch that is merely verbose never trips it, and a watch that stalls once can stall again later
/// and be reported again — both are separate events about a live job, and both are said once.
const DEFAULT_STALL_AFTER: Duration = Duration::from_secs(120);

/// The environment knob for [`DEFAULT_STALL_AFTER`], in seconds (`JACK_MONITOR_STALL_SECS`).
///
/// A separate key from `JACK_STALL_SECS` on purpose: that one bounds a *child's* silence and is read
/// by [`jack_core::tasks`], while this bounds a *monitor's* unchanged windows. Sharing one key would
/// make the two thresholds the same age and a reader could not tell which fired; `0` disables the
/// report, because a caller who wants only the fold must be able to say so.
const STALL_ENV: &str = "JACK_MONITOR_STALL_SECS";

/// One watch's last delivered window, for the #768 fold.
///
/// `hash` is FNV-1a over the window's bytes — the same stable, dependency-free digest
/// `jack_core::companion_steer` uses for tool-call identity, chosen over `DefaultHasher` because
/// this value OUTLIVES nothing but must still be reproducible in a test and across a rebuild.
///
/// `len` is why the pair is kept rather than the hash alone: it is what makes a collision
/// unobservable in practice, since a colliding pair would have to differ in length as well — on the
/// NORMALISED text (#789), which is what is hashed and measured here. `folded` counts the unchanged
/// windows this one has absorbed, so the next delivered report can say how many, and `since` is when
/// that run started — the clock the stall report reads.
struct LastWindow {
    hash: u64,
    len: usize,
    folded: usize,
    /// When the FIRST of the currently-folded repeats arrived. Not the window's own arrival time:
    /// the window may have been delivered a while before it began repeating, and the question the
    /// stall report answers is "how long has it been stuck", not "how long has this window existed".
    since: Instant,
    /// Whether this run of repeats has already been reported as stalled. One report per run, which
    /// is the requirement: the second one would be the very wake-on-every-interval the fold exists
    /// to stop, arriving by a different door.
    reported: bool,
}

/// FNV-1a, 64-bit. Stable across runs and builds (unlike `std::collections::hash_map::DefaultHasher`,
/// whose seed is unspecified), which is what lets a test pin an exact value.
fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Whether a `d{1,2}:dd` clock starts at byte `i`.
///
/// The minute group must be exactly two digits and must END the slot or be followed by a further
/// `:dd` group; that is what keeps `468` and `22` from reading as clocks while letting `09:55` and
/// `09:55:06` both count.
fn is_clock_at(bytes: &[u8], start: usize) -> bool {
    let digits_while = |mut at: usize| {
        let from = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        at - from
    };
    let first = digits_while(start);
    if !(1..=2).contains(&first) || bytes.get(start + first) != Some(&b':') {
        return false;
    }
    let second = digits_while(start + first + 1);
    if second != 2 {
        return false;
    }
    match bytes.get(start + first + 1 + second) {
        None => true,
        Some(b':') => digits_while(start + first + 1 + second + 1) == 2,
        Some(_) => false,
    }
}

/// Whether `slot` is a full ISO-8601 instant (`2026-12-21T09:55:06`, also `… 09:55:06` with the
/// space form), which `date -Is` prints. Checked before the clock rule because its first group is
/// four digits and never matches a `hh:mm` shape, so the `:` fallback would keep the minute and
/// deliver once a minute.
fn is_iso_stamp(slot: &str) -> bool {
    let bytes = slot.as_bytes();
    bytes.len() >= 19
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && matches!(bytes[10], b'T' | b' ')
        && is_clock_at(bytes, 11)
}

/// Replace the volatile parts of `slot` with a placeholder (#789).
///
/// A slot is one whitespace-separated token, so the token boundaries do the delimiting and no regex
/// engine is pulled in. The substitutions are the ones the issue's own transcript needs: the clock
/// that moved on every line, `tx`/`rx` counters, a labelled duration, a PID, a hex id, and — by the
/// position rule [`normalise_window`] applies — a bare number.
fn normalise_slot(slot: &str, strip_bare_numbers: bool) -> String {
    let lower = slot.to_ascii_lowercase();
    // A full ISO instant, which subsumes the clock shapes below.
    if is_iso_stamp(slot) {
        return "<T>".to_string();
    }
    // The clock itself, in either the `hh:mm:ss` or the bare `[hh:mm]` bracket shape.
    if is_clock_at(slot.as_bytes(), 0) || is_clock_at(slot.as_bytes(), 1) {
        return "<T>".to_string();
    }
    // The trailing punctuation a clock keeps when the script wrote `09:55:06,` or `09:55:06:`.
    let trimmed = slot.trim_end_matches([',', ';', ':']);
    if trimmed.len() < slot.len() && is_clock_at(trimmed.as_bytes(), 0) {
        return "<T>".to_string();
    }
    // A duration: numbers followed by a time unit, optionally joined (`2.3s`) or split across two
    // slots (`2.3 s` — the bare-number arm takes the `2.3` and the unit stays as the next token).
    let unit = slot.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if unit.len() < slot.len()
        && !unit.is_empty()
        && unit.chars().all(|c| c.is_ascii_digit() || c == '.')
        && matches!(
            &slot[unit.len()..].to_ascii_lowercase()[..],
            "ms" | "s" | "m" | "h" | "sec" | "secs" | "min" | "mins"
        )
    {
        return format!("<DUR>{}", &slot[unit.len()..]);
    }
    // A labelled counter or id, `=`, `:`, or `#` joined to its number. The label is kept, so `tx 5`
    // and `rx 5` can never fold into each other.
    for label in ['=', ':', '#'] {
        if let Some((head, tail)) = slot.rsplit_once(label) {
            let digits = tail.trim_start_matches(['=', ':', '#']);
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                return format!("{head}{label}<N>");
            }
        }
    }
    // The label on its own is kept as-is (a hex-looking label like `seq` must not reach the HEX arm
    // below). The list is [`VOLATILE_LABELS`], the SAME one the position rule in
    // [`normalise_window`] consults — a second copy here drifted from it once already (#789).
    if VOLATILE_LABELS.contains(&lower.as_str()) {
        return slot.to_string();
    }
    // A labelled number riding the same token as its label (`tx468`, `poll3`). Every candidate is
    // checked for an all-digit suffix rather than taking the first prefix match, so an overlapping
    // label (`up` vs `uptime`) cannot swallow a token that a longer label owns.
    for label in VOLATILE_LABELS {
        if lower.starts_with(label) && lower.len() > label.len() {
            let rest = &slot[label.len()..];
            if rest.chars().all(|c| c.is_ascii_digit()) {
                return format!("{label}<N>");
            }
        }
    }
    // A hex id / pid / short hash: only when it carries a digit AND a hex letter, so a plain word
    // like `added` is not eaten.
    if slot.len() >= 6
        && slot.chars().all(|c| c.is_ascii_hexdigit())
        && slot.chars().any(|c| c.is_ascii_digit())
        && slot.chars().any(|c| c.is_ascii_alphabetic())
    {
        return "<HEX>".to_string();
    }
    // A bare number, only in a window that also carries a clock.
    if strip_bare_numbers && !slot.is_empty() && slot.chars().all(|c| c.is_ascii_digit()) {
        return "<N>".to_string();
    }
    slot.to_string()
}

/// The comparable form of a window (#789): the volatile parts replaced, whitespace collapsed.
///
/// The label the harness prepends is not part of this — the caller hashes only the script's body —
/// and neither is anything else the renderer adds. Two windows normalise equal exactly when a lead
/// would be reading the same state twice.
///
/// Where a bare number may be dropped is decided HERE rather than per slot, because position is the
/// only thing that separates a stamp from a subject: `09:55:06 offline` leads with its clock, and
/// `up, port 22` does not. A bare number is volatile in exactly two places — inside the **leading
/// stamp region**, and **directly after a known volatile label** (`tx 468`).
///
/// The leading region is only a stamp when the window actually carries a clock, a date or an ISO
/// instant somewhere in it. That gate is what keeps a watch whose whole output is a number
/// (`468`, then `936`) from folding forever: with no stamp, the number is the payload.
fn normalise_window(output: &str) -> String {
    let slots: Vec<&str> = output.split_whitespace().collect();
    let stamped = slots
        .iter()
        .any(|slot| is_iso_stamp(slot) || is_clock_at(slot.as_bytes(), 0) || MONTHS.contains(slot));
    let mut normalised = String::with_capacity(output.len());
    // True while we are still inside the line's leading stamp, and while the slot just written was a
    // label whose number ticks — the two positions a bare number may be dropped in.
    let mut leading = true;
    let mut after_volatile_label = false;
    for slot in slots {
        if !normalised.is_empty() {
            normalised.push(' ');
        }
        let stampish = is_stamp_slot(slot);
        let drop_bare = after_volatile_label || (leading && stamped);
        normalised.push_str(&normalise_slot(slot, drop_bare && stampish));
        after_volatile_label = is_volatile_label(slot);
        if !stampish {
            leading = false;
        }
    }
    normalised
}

/// Whether a slot belongs to a line's leading stamp — a clock, an ISO instant, a date, a duration,
/// a volatile label, or a bare number. Everything a poller writes BEFORE it reaches the state.
fn is_stamp_slot(slot: &str) -> bool {
    if slot.is_empty() {
        return false;
    }
    if is_iso_stamp(slot) || is_volatile_label(slot) || MONTHS.contains(&slot) {
        return true;
    }
    if slot
        .chars()
        .all(|c| c.is_ascii_digit() || c == '-' || c == ':' || c == '.' || c == ',')
    {
        return true;
    }
    // A joined duration (`2.3s`), which the normaliser turns into `<DUR>s`.
    let unit = slot.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    unit.len() < slot.len()
        && !unit.is_empty()
        && unit.chars().all(|c| c.is_ascii_digit() || c == '.')
        && matches!(
            &slot[unit.len()..].to_ascii_lowercase()[..],
            "ms" | "s" | "m" | "h" | "sec" | "secs" | "min" | "mins"
        )
}

/// The month abbreviations a syslog stamp opens with (`Jan  3 09:55:06`), so the date half is read
/// as part of the stamp rather than as the state.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A label whose number ticks, so the number after it says nothing about the state (`tx 468`).
///
/// Deliberately not the labels a state hangs off: `port`, `load`, `count` of a fixed thing — those
/// numbers are kept. Kept in one place so the normaliser and the position rule cannot drift apart.
const VOLATILE_LABELS: [&str; 12] = [
    "tx", "rx", "pid", "seq", "poll", "iter", "attempt", "try", "up", "elapsed", "took", "uptime",
];

/// Whether `slot` is a volatile label, with or without its `:` / `=` / `,` separator.
fn is_volatile_label(slot: &str) -> bool {
    let lower = slot.trim_end_matches([':', '=', ',']).to_ascii_lowercase();
    VOLATILE_LABELS.contains(&lower.as_str())
}

impl LastWindow {
    fn new(output: &str, now: Instant) -> Self {
        let normalised = normalise_window(output);
        Self {
            hash: content_hash(normalised.as_bytes()),
            len: normalised.len(),
            folded: 0,
            since: now,
            reported: false,
        }
    }

    /// Whether `output` normalises to the same window this one recorded (#789).
    ///
    /// Not byte equality: a clock, a counter or a PID that moved leaves the body the lead reacts to
    /// unchanged, and waking for it is the defect. The length is compared first because it is
    /// cheaper and it makes a hash collision need a length match too.
    fn same_as(&self, output: &str) -> bool {
        let normalised = normalise_window(output);
        self.len == normalised.len() && self.hash == content_hash(normalised.as_bytes())
    }

    /// Count one folded repeat and say whether THIS is the moment to report the watch as stalled.
    ///
    /// The clock starts at the first repeat of a run, not at the window's delivery, so an intensely
    /// chatty script that happens to repeat itself twice in a row is not aged by the time it took to
    /// produce those windows. `limit` of zero disables the report entirely.
    ///
    /// Returns the repeats absorbed so far and the quiet span to name, once and only once per run.
    /// A caller that has already reported this run gets `None` and folds silently, which is what
    /// keeps the stream bounded however long the watch is stuck.
    ///
    /// The count is RESET when the report is returned, because the report is itself a delivery: the
    /// next window that differs names the repeats since THAT report, not since the last window, so no
    /// window is counted twice across two things the lead reads.
    fn fold_again(&mut self, now: Instant, limit: Duration) -> Option<(usize, Duration)> {
        if self.folded == 0 && !self.reported {
            // The first repeat is the moment the watch became quiet, so the clock starts here.
            self.since = now;
        }
        self.folded += 1;
        if self.reported || limit.is_zero() {
            return None;
        }
        let quiet = now.saturating_duration_since(self.since);
        if quiet < limit {
            return None;
        }
        self.reported = true;
        let absorbed = self.folded;
        // The report accounts for these repeats, so the next delivery must not name them again.
        self.folded = 0;
        Some((absorbed, quiet))
    }
}

/// The stall threshold to use: [`STALL_ENV`] in seconds when it parses, else [`DEFAULT_STALL_AFTER`].
///
/// A malformed value falls back to the default for the same reason `jack_core::tasks`' env readers
/// do: a typo must not silently switch the report off. An explicit `0` is not a typo — it is the
/// documented way to keep the fold and drop the report.
fn stall_after_from_env() -> Duration {
    std::env::var(STALL_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_STALL_AFTER, Duration::from_secs)
}

/// How a monitor event reads to the lead once it is folded into its context.
///
/// The label and the ending are on the first line, so a folded window is attributable without
/// reading the body; the body is the script's own bytes, unmodified — an `until` loop that prints
/// once is the documented pattern, and rewriting that text would break it. `folded` is #768's count
/// of unchanged windows absorbed before this one, and it rides the HEADER so the fold summary
/// carries it even when the fold keeps only the first line.
///
/// `stall` is #768's ONE report for a watch that has reprinted the same window past the threshold.
/// It replaces the `output`/`finished` clause rather than joining it — a stalled watch has neither
/// new output nor an ending to state — so the lead reads `stalled: no new output for 120s` and
/// cannot mistake the report for fresh bytes.
fn render(
    job_description: &str,
    event: &MonitorEvent,
    folded: usize,
    stall: Option<Duration>,
) -> String {
    let ending = match (stall, event.exit) {
        (Some(quiet), _) => format!(" stalled: no new output for {}s", quiet.as_secs()),
        (None, Some(exit)) => format!(" finished: {}", exit.describe()),
        (None, None) => " output".to_string(),
    };
    let quiet = if folded == 0 {
        String::new()
    } else {
        format!(" {folded} unchanged window(s) folded")
    };
    let path = event.output_path.display();
    if stall.is_some() || event.output.is_empty() {
        format!("[monitor \"{job_description}\"{ending}{quiet}] full output: {path}")
    } else {
        format!(
            "[monitor \"{job_description}\"{ending}{quiet}]\n{}\nfull output: {path}",
            event.output.trim_end_matches('\n')
        )
    }
}

/// The session's monitor sink: it places job logs and relays windows onto the report channel.
///
/// Cheap to clone; each clone shares the same channel and the same waker, which is the point — the
/// tool holds one, and a test holds another to observe the same relay.
#[derive(Clone)]
pub struct MonitorRelay {
    dir: PathBuf,
    reports: NotificationChannel,
    /// The driver's own waker, fired after each deposit. Both live launches pass one, so a deposit
    /// wakes its wait instead of waiting for a prompt; `None` is a test or embedder shape, and the
    /// window is still deposited.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// #467: what this session is still watching, so a driver whose predicate is otherwise "nothing
    /// is running" can see a live monitor. Counted here, not registered on `TaskRegistry`.
    pending: PendingMonitors,
    /// #471: the watches themselves, so the model can be told what is live, a duplicate can be
    /// replaced instead of doubled, and the session (Ctrl-K) can stop them by process group.
    live: Arc<Mutex<Vec<LiveEntry>>>,
    /// #768: the last window delivered for each live job, keyed by job id, so an unchanged window is
    /// folded instead of deposited. Shared like `live`, so a clone (the tool's `Arc`, a child's, a
    /// test's) folds against the same record the session has. An entry is dropped when the job's
    /// terminal event is handled — the watch is over, and a re-read of the same id is not a repeat.
    last: Arc<Mutex<HashMap<String, LastWindow>>>,
    /// #768: how long one uninterrupted run of repeats must last before the watch is reported as
    /// stalled, once. [`DEFAULT_STALL_AFTER`] unless [`Self::with_stall_after`] or [`STALL_ENV`] says
    /// otherwise; `Duration::ZERO` disables the report and keeps only the fold.
    stall_after: Duration,
    /// #471: fired with the live watches whenever the set changes, so the TUI's status row can show
    /// how many without polling. `None` where the driver has no renderer to tell (`-p`).
    ///
    /// #617 carries the watches THEMSELVES, not a bare count: the background-task panel lists a
    /// watch under the `description` it was armed with, and a count and a list pushed as two
    /// separate reads could disagree about a watch that ended between them. A caller that wants
    /// only the figure takes `watches.len()` — one snapshot, so the figure and the list can never
    /// describe different sets.
    on_change: Option<Arc<dyn Fn(Vec<LiveWatch>) + Send + Sync>>,
    /// #789: the registry the watch ids are also registered on, so the id the tool result PRINTS is
    /// an id `TaskStop` can resolve.
    ///
    /// `None` is a test or an embedder with no registry; the watch still works, it is just not
    /// stoppable by id. Every live launch passes one through [`Self::with_tasks`].
    tasks: Option<Arc<jack_core::TaskRegistry>>,
}

impl std::fmt::Debug for MonitorRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorRelay")
            .field("dir", &self.dir)
            .field("wakes", &self.wake.is_some())
            .field("pending", &self.pending.count())
            .field(
                "live",
                &self.live.lock().map(|live| live.len()).unwrap_or(0),
            )
            .field(
                "last",
                &self.last.lock().map(|last| last.len()).unwrap_or(0),
            )
            .finish_non_exhaustive()
    }
}

impl MonitorRelay {
    /// A sink writing this session's logs under `config_home` and relaying onto `reports`.
    ///
    /// `wake` is the driver's own waker (`TaskRegistry::on_change`'s callback, or the interactive
    /// loop's `Notify`). Both live launches pass a real one — `-p` through [`Self::new_counting`],
    /// which also shares the pending count — so `None` is only for a test or an embedder that
    /// drains the channel on its own. See the module docs for why this is not a registry entry.
    #[must_use]
    pub fn new(
        config_home: &std::path::Path,
        session_id: &str,
        reports: NotificationChannel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self::new_counting(
            config_home,
            session_id,
            reports,
            wake,
            PendingMonitors::new(),
        )
    }

    /// The same sink, sharing a [`PendingMonitors`] the caller also reads.
    ///
    /// `-p` uses this: it hands one handle to the sink and folds [`PendingMonitors::count`] into
    /// its end-of-run predicate, so a live watch holds the process open (#467). The interactive
    /// driver passes the waker instead and needs no count.
    #[must_use]
    pub fn new_counting(
        config_home: &std::path::Path,
        session_id: &str,
        reports: NotificationChannel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
        pending: PendingMonitors,
    ) -> Self {
        Self {
            dir: jack_tools::session_output_dir(config_home, session_id),
            reports,
            wake,
            pending,
            live: Arc::new(Mutex::new(Vec::new())),
            last: Arc::new(Mutex::new(HashMap::new())),
            // Read HERE rather than at the two live call sites, so a launch cannot forget it and
            // silently lose the knob. A caller that wants a specific threshold overrides it with
            // [`Self::with_stall_after`]; tests do, because a test must not depend on ambient env.
            stall_after: stall_after_from_env(),
            on_change: None,
            tasks: None,
        }
    }

    /// #789: also register each watch on `tasks` under the id the tool result prints.
    ///
    /// The registry is what `TaskStop` resolves through, and the id in the tool result is the only
    /// handle the model has — so the two must be the same string. Ungated (unlike
    /// [`Self::with_stall_after`]) because every live launch passes one.
    #[must_use]
    pub fn with_tasks(mut self, tasks: Arc<jack_core::TaskRegistry>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    /// #768: how long one uninterrupted run of repeats may last before the watch is reported as
    /// stalled, once.
    ///
    /// Test-only by construction: the shipped threshold comes from [`STALL_ENV`] at
    /// [`Self::new`], so production has no reason to override it. Gated to `cfg(test)` because
    /// CI's `cargo clippy -p jack-cli --features tui -- -D warnings` lints `bin`+`lib` WITHOUT
    /// `--all-targets`, where an ungated test-only builder is dead code and reds the job.
    /// `Duration::ZERO` keeps the fold and drops the report — the documented way to say "I only
    /// wanted the wakes stopped".
    #[cfg(test)]
    #[must_use]
    pub fn with_stall_after(mut self, stall_after: Duration) -> Self {
        self.stall_after = stall_after;
        self
    }

    /// #471/#617: tell `on_change` WHICH watches are live whenever that changes.
    ///
    /// The interactive driver wires this to `UiEvent::MonitorsChanged`, whose `count` the status row
    /// draws and whose `rows` the background-task view lists. One snapshot feeds both, so the
    /// figure and the list can never describe different sets.
    #[must_use]
    pub fn with_on_change(mut self, on_change: Arc<dyn Fn(Vec<LiveWatch>) + Send + Sync>) -> Self {
        self.on_change = Some(on_change);
        self
    }

    /// #942 point 5: the ids of the live watches RIGHT NOW, without stopping one.
    ///
    /// `stop_all` answers only the count, and the ctrl+k relay rule needs the IDS: a stopped watch
    /// still owes a terminal report, and that report must be folded rather than open a turn. Read
    /// first, then stop. Reaped on read like [`Self::live`], so a watch whose group already died is
    /// not named.
    #[must_use]
    pub fn live_ids(&self) -> Vec<String> {
        self.live().into_iter().map(|entry| entry.id).collect()
    }

    /// #1044 point 1: the live watches with their labels, for the stop sentence.
    ///
    /// `live_ids` is what the fold needs (an id and nothing else); the sentence needs the
    /// description so a stopped watch can be NAMED rather than counted. Reaped on read, so a watch
    /// whose group already died is not named.
    #[must_use]
    pub fn live_list(&self) -> Vec<LiveWatch> {
        self.live()
    }

    /// Stop every live watch (#471) and return how many were running.
    ///
    /// Ctrl-K reaches this: the key already stops every live child of the session, and a monitor is
    /// one. The process group is signalled rather than a token flipped, because a monitor is a
    /// detached shell that never polls one; the terminal event that follows clears the entry.
    pub fn stop_all(&self) -> usize {
        let entries: Vec<LiveEntry> = match self.live.lock() {
            Ok(mut live) => std::mem::take(&mut *live),
            Err(_) => return 0,
        };
        let count = entries.len();
        for entry in entries {
            // #789: close the registry row too, for the same reason `stop_one` does — a session
            // sweep that left every row live would let the model `TaskStop` a watch the operator
            // already ended and be told it is still running.
            if let Some(tasks) = &self.tasks {
                tasks.finish(&entry.id, jack_core::TaskStatus::Cancelled);
            }
            if let Some(group) = entry.process_group {
                jack_tools::stop_shell_group(group);
            }
        }
        if count > 0 {
            self.notify_change();
        }
        count
    }

    /// Fire the change callback, if the driver asked for one.
    ///
    /// #617: the callback takes the live set (id, label, command, age) rather than a bare figure —
    /// see the `on_change` field for why one snapshot must feed both the count and the panel's rows.
    fn notify_change(&self) {
        if let Some(on_change) = &self.on_change {
            on_change(self.live());
        }
    }

    /// Stop ONE live watch by its job id (#617), reporting whether it was signalled.
    ///
    /// This is the background panel's stop: Ctrl-K ends every watch at once, and the issue is
    /// precisely that an operator with several live pollers had no way to end the dead one. The
    /// signal is the same process-group kill the session-wide stop uses; the terminal event that
    /// follows clears the entry, and this method clears it here too so the panel's list shrinks the
    /// moment the operator presses the key rather than one sampler tick later.
    ///
    /// `false` means nothing was stopped — no such id, or a watch with no process group on this
    /// platform (the same refusal [`MonitorSink::stop`] reports, for the same reason).
    pub fn stop_one(&self, id: &str) -> bool {
        let Ok(mut live) = self.live.lock() else {
            return false;
        };
        let Some(at) = live.iter().position(|entry| entry.id == id) else {
            return false;
        };
        // A watch with no process group cannot be signalled on this platform: no stop is issued,
        // and the entry stays so the duplicate check still sees it.
        let Some(group) = live[at].process_group else {
            return false;
        };
        live.remove(at);
        drop(live);
        // #330: a stopped watch is no longer a wait this session holds. The kill is what ends it,
        // but no exit event need ever arrive for it — the group is signalled, not reported — so the
        // row and the panel entry are cleared here rather than waiting on an event that may not come.
        jack_tools::active_waits::settled(id);
        // #789: and the same is true of its registry row. Closing it HERE rather than leaving it to
        // the terminal event is what makes a stop a stop: the model must not be able to `TaskStop`
        // an id it already stopped and be told it is still running.
        if let Some(tasks) = &self.tasks {
            tasks.finish(id, jack_core::TaskStatus::Cancelled);
        }
        jack_tools::stop_shell_group(group);
        self.notify_change();
        true
    }
}

impl MonitorSink for MonitorRelay {
    fn output_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn started(&self, job: MonitorJob) {
        // Nothing to wake: nothing has printed yet, and the tool result already tells the lead the
        // job started (with its id and log path). But this IS the moment a watch becomes live, and
        // a driver that would otherwise exit now has something to hold for (#467).
        self.pending.started();
        // #789: register the watch under the SAME id the tool result is about to print, so the one
        // handle the model is given is the one `TaskStop` resolves. `register_as` is what makes the
        // id the registry's own rather than a second, unrelated id of its own minting.
        //
        // The stopper is the process-group kill, because the model's `TaskStop` reaches this entry
        // through `TaskRegistry::cancel`, which fires a stopper or a token — and a monitor is a
        // detached shell that polls no token. Without it the row would be cancelled while the
        // script kept printing, which is the reported shape of the defect, not a fix for it.
        if let (Some(tasks), Some(group)) = (&self.tasks, job.process_group) {
            let id = job.id.clone();
            // The stopper does what `stop_one` does, because it IS the same stop arriving by the
            // other door: `TaskStop` reaches a watch through here, and a kill that left the row
            // live would let the model stop the same watch twice and be told it is running.
            let stopper_tasks = Arc::clone(tasks);
            let stopper_id = id.clone();
            tasks.set_stopper(
                id.clone(),
                Arc::new(move || {
                    jack_tools::active_waits::settled(&stopper_id);
                    stopper_tasks.finish(&stopper_id, jack_core::TaskStatus::Cancelled);
                    jack_tools::stop_shell_group(group);
                }),
            );
        }
        if let Some(tasks) = &self.tasks {
            tasks.register_as(
                job.id.clone(),
                jack_core::TaskEntry {
                    id: job.id.clone(),
                    // The command IS the brief for a watch: it is what would be re-run, and it is
                    // what `TaskEntry::label` falls back to when no description was given.
                    brief: job.command.clone(),
                    description: Some(job.description.clone()),
                    agent_type: Some(jack_core::tasks::MONITOR_AGENT_TYPE.to_string()),
                    // Not `background`: the panel already lists a watch through #617's own
                    // `on_change` rows, and a background flag would draw every watch twice.
                    background: false,
                    status: jack_core::TaskStatus::Running,
                    started_at: None,
                    last_activity_at: None,
                    activity: "watching".to_string(),
                    input_tokens: 0,
                    output_tokens: 0,
                },
            );
        }
        // #471: the same moment is when the live set — what the model is told about and what a
        // duplicate check and a stop read — gains this watch.
        // #91 shape 6: the job is now a wait this session is holding. Recorded where it becomes
        // live, so `vitals` names it and its age even in a headless run whose idle loop never
        // publishes a snapshot.
        jack_tools::active_waits::armed(
            "monitor",
            &job.id,
            job.description.clone(),
            job.process_group,
        );
        if let Ok(mut live) = self.live.lock() {
            live.push(LiveEntry {
                id: job.id,
                description: job.description,
                command: job.command,
                process_group: job.process_group,
                armed: Instant::now(),
                output_path: job.output_path,
            });
        }
        self.notify_change();
    }

    /// Every live watch — for the panel, and for the #91 waits row.
    ///
    /// #330: the set is reaped on read. Every arm is settled by its own exit event, but that event
    /// rides the job's monitor thread — if the thread's group is gone and no terminal event ever
    /// lands, the entry would sit here and be counted for the session's life. A job with no process
    /// group is kept: it cannot be probed, so only its event may remove it.
    fn live(&self) -> Vec<LiveWatch> {
        self.live
            .lock()
            .map(|mut live| {
                live.retain(|entry| {
                    entry
                        .process_group
                        .is_none_or(jack_tools::active_waits::group_alive)
                });
                live.iter()
                    .map(|entry| LiveWatch {
                        id: entry.id.clone(),
                        description: entry.description.clone(),
                        command: entry.command.clone(),
                        age_secs: entry.armed.elapsed().as_secs(),
                        output_path: entry.output_path.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stop(&self, id: &str) -> bool {
        let Ok(mut live) = self.live.lock() else {
            return false;
        };
        let Some(at) = live.iter().position(|entry| entry.id == id) else {
            return false;
        };
        // A watch with no process group cannot be signalled on this platform: no stop is issued,
        // and the entry stays so the duplicate check still sees it. The tool then refuses rather
        // than pretending it replaced the poller.
        let Some(group) = live[at].process_group else {
            return false;
        };
        live.remove(at);
        drop(live);
        // #330: a stopped watch is no longer a wait this session holds. The kill is what ends it,
        // but no exit event need ever arrive for it — the group is signalled, not reported — so the
        // row and the panel entry are cleared here rather than waiting on an event that may not come.
        jack_tools::active_waits::settled(id);
        jack_tools::stop_shell_group(group);
        self.notify_change();
        true
    }

    fn event(&self, event: MonitorEvent) {
        let terminal = event.exit.is_some();
        let now = Instant::now();
        // #768: an unchanged window is not a wake. Checked BEFORE anything else so a folded window
        // deposits nothing and wakes nobody — which is the whole point, since the wake (not the
        // deposit) is what interrupts an idle driver. A terminal event always falls through: it
        // states how the job ended, and that is never a repeat even when its residue is.
        let folded = if terminal {
            // The watch is over, so its recorded window has no successor to fold against. Taking the
            // entry (rather than reading it) also bounds the map to the live set. Any unchanged
            // windows folded since the last delivery are reported on the ending.
            self.last
                .lock()
                .ok()
                .and_then(|mut last| last.remove(&event.id))
                .map_or(0, |held| held.folded)
        } else {
            let Ok(mut last) = self.last.lock() else {
                // A poisoned map only costs the fold, never the delivery: a window is still relayed.
                return self.deliver(&event, 0, terminal, None);
            };
            if let Some(held) = last.get_mut(&event.id) {
                if held.same_as(&event.output) {
                    // #768: the fold carries its own clock. `fold_again` counts this repeat and says
                    // whether THIS is the moment the watch has been quiet long enough to be worth one
                    // report — once per run, never again until it prints something new.
                    let stalled = held.fold_again(now, self.stall_after);
                    let count = held.folded;
                    drop(last);
                    if let Some((absorbed, quiet)) = stalled {
                        // #768: the fold has silently withheld the only evidence that the watch is
                        // stuck. Said once, so the lead is not left reading silence as progress.
                        jack_provider::debug::log(&format!(
                            "jack-monitor stall={} quiet={}s folded={absorbed}",
                            event.id,
                            quiet.as_secs()
                        ));
                        // A stall is NOT an ending: `terminal` stays false, so the live count still
                        // holds the driver and `-p` keeps waiting. Its own bytes are not re-sent —
                        // the lead already had them on the last delivery and in the job log — so the
                        // report carries the fact and the count, not a copy of the content.
                        return self.deliver(&event, absorbed, false, Some(quiet));
                    }
                    // #768: `fold=` — the record that a window reached the sink but was NOT
                    // relayed, so a `--debug` log that shows the sampler emitting every interval
                    // can still be told from one where the lead was woken every interval.
                    jack_provider::debug::log(&format!(
                        "jack-monitor fold={} folded={count} bytes={}",
                        event.id,
                        event.output.len()
                    ));
                    return;
                }
                // It differs, so it is delivered and its predecessor's quiet run is reported with it:
                // the fold count then measures the gap to the PREVIOUS DELIVERED window, which is the
                // number of wakes a lead actually skipped. A NEW window also ends any stall: the
                // watch printed something, so the clock restarts and a later stall is a new report.
                let absorbed = held.folded;
                *held = LastWindow::new(&event.output, now);
                drop(last);
                return self.deliver(&event, absorbed, terminal, None);
            }
            // The first window of this job: nothing to be a repeat of.
            last.insert(event.id.clone(), LastWindow::new(&event.output, now));
            drop(last);
            0
        };
        self.deliver(&event, folded, terminal, None);
    }
}

impl MonitorRelay {
    /// Deposit one event on the report channel and wake the driver (#768 split from `event`).
    ///
    /// `folded` is how many unchanged windows were absorbed before it, and `terminal` is passed in
    /// rather than re-derived so the flag the fold, the deposit and the pending count read is one
    /// value computed once. `stall` is `Some(quiet span)` only for the one report a stalled watch
    /// gets: it replaces the body instead of repeating it, and it is never `terminal`.
    fn deliver(
        &self,
        event: &MonitorEvent,
        folded: usize,
        terminal: bool,
        stall: Option<Duration>,
    ) {
        self.reports.notify(CompletionNotification {
            // #65/#431: a monitored script is a SHELL job, and `SpawnHandle::new` hard-defaults to
            // `SpawnKind::Subagent`. Left defaulted, every monitor report was logged with
            // `kind: "subagent"` and folded with the subagent marker, so a resumed session could not
            // tell a watch from a child agent — while a real `run_in_background` shell job deposits
            // through `SpawnHandle::shell` (shell_jobs.rs) and records the truth.
            handle: SpawnHandle::shell(event.id.clone(), event.description.clone()),
            report: render(&event.description, event, folded, stall),
            bound_note: None,
            is_error: event.exit.is_some_and(|exit| exit.is_error()),
            // #463: a window (`exit: None`) is progress; only the event that carries the exit
            // closes the watch. Folding a window as `completed` told the lead the job was over
            // while the script was still printing.
            terminal,
            // #999: the SAME job id can be reported here and by the shell's own completion
            // (`shell_jobs::finished`). A hardcoded `false` let whichever path landed second say the
            // key had not ended the run, so the report un-defered its batch and opened a turn.
            // Every path that reports a job id asks the mark.
            stopped_by_key: jack_graph::workers::stopped_run_held(&event.id),
            brief: None,
        });
        // #552: `deposit=` — the stretch between "the report is queued" and "the driver is told"
        // was the one silent part of this path, so a lane that sat until it was nudged left no
        // record of WHICH step failed and the three candidate modes could not be told apart after
        // the fact. `queued` is read AFTER the deposit, so `queued=true` that the driver never
        // drained names the driver, not the sink.
        jack_provider::debug::log(&format!(
            "jack-monitor deposit={} terminal={terminal} stalled={} queued={}",
            event.id,
            stall.is_some(),
            !self.reports.is_empty()
        ));
        // #467: the watch stops holding the driver the moment its exit is known. Done BEFORE the
        // wake so a driver woken here re-checks its predicate and correctly sees nothing left.
        if terminal {
            self.pending.finished();
            // The job is over, however it ended — the row must stop naming it. Every ending
            // converges here (self-exit, `stop_all`, `stop_one`), so the settle belongs here rather
            // than at each caller.
            jack_tools::active_waits::settled(&event.id);
            // #789: the registry row is closed in the same routine the live entry is dropped in, so a
            // watch that ended on its own stops being a `TaskStop` handle at the same instant it stops
            // being a row. `Exited(None)` is the killed-by-signal shape — the `TaskStop`/`stop_all`
            // ending; anything else is the script reporting its own outcome.
            if let Some(tasks) = &self.tasks {
                let status = match event.exit {
                    Some(jack_tools::MonitorExit::Exited(None)) => jack_core::TaskStatus::Cancelled,
                    _ => jack_core::TaskStatus::Completed,
                };
                tasks.finish(&event.id, status);
            }
            // #471: the watch is no longer live, whether it exited on its own or was stopped.
            if let Ok(mut live) = self.live.lock() {
                live.retain(|entry| entry.id != event.id);
            }
            self.notify_change();
        }
        // Deposited FIRST, woken SECOND: the driver's wake must observe a non-empty queue, or the
        // relay turn it starts would find nothing to narrate.
        if let Some(wake) = &self.wake {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `TaskStopRunner` reaches `run` only through the trait, and `process_group` only through
    // `CommandExt`; both are feature-gated out of the paths that would otherwise import them.
    use jack_core::ToolRunner;
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn event(
        description: &str,
        output: &str,
        exit: Option<jack_tools::MonitorExit>,
    ) -> MonitorEvent {
        MonitorEvent {
            id: "monitor-1".to_string(),
            description: description.to_string(),
            command: "echo hi".to_string(),
            output: output.to_string(),
            output_path: PathBuf::from("/tmp/jobs/monitor-1.log"),
            exit,
        }
    }

    /// A mid-stream window of one named job, for the #768 tests that need TWO watches at once.
    /// `event` pins the id to `monitor-1`, which cannot express "the same bytes from another watch".
    fn window(id: &str, output: &str) -> MonitorEvent {
        MonitorEvent {
            id: id.to_string(),
            description: format!("watch {id}"),
            command: "echo hi".to_string(),
            output: output.to_string(),
            output_path: PathBuf::from(format!("/tmp/jobs/{id}.log")),
            exit: None,
        }
    }

    /// A window is attributable and keeps the script's bytes; the terminal event says how it ended.
    /// This is what the lead actually reads, so it is asserted rather than assumed.
    #[test]
    fn a_window_names_the_job_and_keeps_the_scripts_bytes() {
        let text = render(
            "tail the deploy log",
            &event("tail the deploy log", "line one\nline two\n", None),
            0,
            None,
        );
        assert!(
            text.starts_with("[monitor \"tail the deploy log\""),
            "{text}"
        );
        assert!(text.contains("line one\nline two"), "{text}");
        assert!(!text.contains("line two\n\n"), "the tail newline is folded");
        assert!(text.contains("/tmp/jobs/monitor-1.log"), "{text}");
    }

    #[test]
    fn the_terminal_event_states_the_ending() {
        let done = render(
            "wait for ready",
            &event(
                "wait for ready",
                "",
                Some(jack_tools::MonitorExit::Exited(Some(0))),
            ),
            0,
            None,
        );
        assert!(done.contains("finished: exit code 0"), "{done}");
        let failed = render(
            "wait for ready",
            &event(
                "wait for ready",
                "",
                Some(jack_tools::MonitorExit::TimedOut(60)),
            ),
            0,
            None,
        );
        assert!(failed.contains("finished: killed after 60s"), "{failed}");
    }

    /// The relay deposits on the channel the driver already relays — one window, one report — and
    /// it fires the driver's waker so an idle loop stops waiting.
    #[test]
    fn a_window_reaches_the_channel_and_fires_the_drivers_wake() {
        let reports = NotificationChannel::new();
        let woken = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&woken);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || flag.store(true, Ordering::SeqCst))),
        );
        assert!(reports.is_empty(), "the channel starts empty");
        relay.event(event("watch", "READY-431\n", None));
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 1, "the window was deposited exactly once");
        assert!(woken.load(Ordering::SeqCst), "the driver was woken");
    }

    /// #552: the TERMINAL event reorders two steps — the watch stops holding the driver
    /// (`pending.finished()`) *before* the wake — so the deposit-before-wake ordering has to be
    /// asserted for this path specifically. The window test below cannot catch a regression here:
    /// a window never enters the `finished` branch, so it never exercises the reordering.
    ///
    /// The assertion is taken INSIDE the wake, because that is the only instant at which both
    /// facts are observable: a driver woken here must find a report it can drain, or the relay
    /// turn it starts narrates nothing.
    #[test]
    fn a_terminal_event_deposits_before_it_wakes_the_driver() {
        let reports = NotificationChannel::new();
        let queued_at_wake = Arc::new(Mutex::new(None::<bool>));
        let seen = Arc::clone(&queued_at_wake);
        let channel = reports.clone();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || {
                *seen.lock().unwrap() = Some(!channel.is_empty());
            })),
        );
        relay.event(event(
            "watch",
            "READY\n",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(
            *queued_at_wake.lock().unwrap(),
            Some(true),
            "the driver's wake must observe the already-deposited report; a wake that fires first \
             starts a relay turn that finds nothing to narrate"
        );
        assert_eq!(
            reports.drain().len(),
            1,
            "the terminal event is deposited exactly once"
        );
    }

    /// A turn that is still running must not be interrupted by a wake it cannot service; a sink
    /// given no waker still deposits, so a settling driver finds the window.
    #[test]
    fn without_a_waker_the_window_still_lands_on_the_channel() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event("watch", "hi\n", None));
        assert_eq!(reports.drain().len(), 1);
    }

    /// A failure is marked as one, so the fold says "failed" rather than "completed".
    #[test]
    fn a_failed_monitor_is_marked_as_an_error() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::TimedOut(5)),
        ));
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 1);
        assert!(deposited[0].is_error, "a failure reads as one");
    }

    /// #463: a mid-stream window is NOT a completion.
    ///
    /// The fold renders every report on the report channel with a terminal status word
    /// (`completed`/`failed`), because every other producer on it (a subagent, a background
    /// shell) reports exactly once, on exit. A monitor is the one producer that reports while
    /// the job is still running, so folding a window as "completed" told the lead the watch had
    /// ended on its first sample — the lead stopped waiting for the terminal event while the
    /// script kept printing (the observed #463 shape: six watches, none watched to the end).
    /// The window's own body already says `output`; the folded status must agree.
    #[test]
    fn a_mid_stream_window_is_not_folded_as_a_completed_job() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event("watch the pipeline", "sample one\n", None));
        let pending = reports.drain();
        assert_eq!(pending.len(), 1, "the window was deposited");
        let folded = pending[0].render();
        assert!(
            !folded.contains("completed"),
            "a mid-stream window must not read as a completion (#463): {folded}"
        );
    }

    /// The terminal event still says the job ended — the fix must not turn every report into a
    /// progress note. A clean exit is `completed`; the status word is what closes the watch.
    #[test]
    fn the_terminal_event_is_still_folded_as_a_completed_job() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(event(
            "watch the pipeline",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        let pending = reports.drain();
        assert_eq!(pending.len(), 1, "the terminal event was deposited");
        let folded = pending[0].render();
        assert!(
            folded.contains("completed"),
            "the terminal event closes the watch as completed: {folded}"
        );
        assert!(
            folded.contains("finished: exit code 0"),
            "the terminal event states how it ended: {folded}"
        );
    }

    /// #768: the line an `until` loop reprints every tick used to become a deposit AND a wake every
    /// interval — the lead's idle loop interrupted to narrate bytes it already had. An unchanged
    /// window is now folded: one deposit and one wake for the whole run of identical windows.
    ///
    /// Both halves are asserted because they are separate failures: a fold that still woke the
    /// driver would leave the interrupt (the cost this issue is about), and one that still deposited
    /// would leave the fold invisible in a queue the driver then drains.
    #[test]
    fn an_unchanged_window_is_not_deposited_and_does_not_wake() {
        let reports = NotificationChannel::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        )
        // Pinned far beyond this test's lifetime: the assertion is about the FOLD, and a small
        // threshold (from the ambient env or a sibling test) would make the stall report appear and
        // turn a fold assertion into a timing one.
        .with_stall_after(Duration::from_secs(3_600));
        for _ in 0..5 {
            relay.event(event("poll the queue", "STILL-WAITING\n", None));
        }
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "only the first of five identical windows woke the driver"
        );
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 1, "four unchanged windows were folded");
        assert!(
            deposited[0].report.contains("STILL-WAITING"),
            "the delivered window keeps the script's bytes: {:?}",
            deposited[0].report
        );
        assert!(
            !deposited[0].report.contains("unchanged window"),
            "a window with nothing folded before it carries no fold note: {:?}",
            deposited[0].report
        );
    }

    /// The fold is not silent: the next window that DOES differ names how many unchanged windows
    /// were absorbed before it. That count is the gap to the previous DELIVERED window, which is the
    /// number of wakes the lead actually skipped — a watch that reprinted one line for a minute
    /// must read as quiet, not as stalled.
    #[test]
    fn a_changed_window_is_delivered_and_names_the_windows_it_folded() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None)
            .with_stall_after(Duration::from_secs(3_600));
        relay.event(event("poll the queue", "waiting\n", None));
        assert_eq!(reports.drain().len(), 1, "the first window is delivered");
        relay.event(event("poll the queue", "waiting\n", None));
        relay.event(event("poll the queue", "waiting\n", None));
        assert!(reports.is_empty(), "the two repeats deposited nothing");
        relay.event(event("poll the queue", "ready\n", None));
        let delivered = reports.drain();
        assert_eq!(delivered.len(), 1, "the changed window is delivered");
        assert!(
            delivered[0].report.contains("2 unchanged window(s) folded"),
            "the change names the run it folded: {:?}",
            delivered[0].report
        );
        assert!(
            delivered[0].report.contains("ready"),
            "and carries its own bytes: {:?}",
            delivered[0].report
        );
        // The count rides the HEADER, so it survives a fold that keeps only the first line — the
        // same reason the label and the ending are there.
        let first_line = delivered[0].report.lines().next().unwrap_or_default();
        assert!(
            first_line.contains("2 unchanged window(s) folded"),
            "{first_line:?}"
        );
    }

    /// #789: the observed defect was NOT a byte-identical repeat. The watch printed a real status
    /// line every 15 s and only the CLOCK in it moved:
    ///
    /// ```text
    /// 09:55:06 offline
    /// 09:55:16 offline
    /// ```
    ///
    /// #768's fold compares bytes, so every one of those was "new" and woke the driver — 47 rows
    /// over 64 bodies on the real transcript, against 4 distinct normalised bodies. Normalising the
    /// volatile parts away before comparing is the fix, and the log file is untouched by it.
    ///
    /// Both halves are asserted, as in the byte-identical test: a fold that still woke would leave
    /// the interrupt, and one that still deposited would leave the noise in the queue.
    #[test]
    fn a_window_that_differs_only_by_its_clock_is_folded() {
        let reports = NotificationChannel::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        )
        // Pinned beyond this test's lifetime: the assertion is about the FOLD, and a small ambient
        // threshold would add a stall report and turn a fold assertion into a timing one.
        .with_stall_after(Duration::from_secs(3_600));
        relay.event(event("watch sarah-mac", "09:55:06 offline\n", None));
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "the first window is delivered and wakes"
        );
        // Drain the first delivery, or it sits in the channel and `is_empty()` below cannot hold.
        assert_eq!(reports.drain().len(), 1, "the first window is deposited");
        for clock in ["09:55:16", "09:56:06", "09:56:47", "09:57:37"] {
            relay.event(event(
                "watch sarah-mac",
                &format!("{clock} offline\n"),
                None,
            ));
        }
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "four windows differing only by their clock woke nobody"
        );
        assert!(
            reports.is_empty(),
            "and deposited nothing: {:?}",
            reports.drain()
        );
        // The state DOES change: the new body is delivered and names the run it folded.
        relay.event(event("watch sarah-mac", "09:58:07 online\n", None));
        let delivered = reports.drain();
        assert_eq!(delivered.len(), 1, "the changed state is delivered");
        assert!(
            delivered[0].report.contains("online"),
            "{:?}",
            delivered[0].report
        );
        assert!(
            delivered[0].report.contains("4 unchanged window(s) folded"),
            "the change names the four clock-only windows it folded: {:?}",
            delivered[0].report
        );
    }

    /// #789: a counter that climbs every poll is the same state too — `tx 468` and `tx 936` are one
    /// body. Normalisation must not stop at the clock.
    ///
    /// The guard in the same test is the part that makes this safe to ship: a number that is
    /// genuinely the watch's SUBJECT (a port, a load average) must still register as a change, or
    /// the fold would hide the very transitions the watch exists to report.
    #[test]
    fn a_climbing_counter_is_folded_but_a_changed_subject_is_not() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None)
            .with_stall_after(Duration::from_secs(3_600));
        relay.event(event("watch sarah-mac", "09:57:37 up, tx 468\n", None));
        assert_eq!(reports.drain().len(), 1, "the first window is delivered");
        for head in ["09:57:52", "09:58:07", "09:58:22"] {
            relay.event(event(
                "watch sarah-mac",
                &format!("{head} up, tx 936\n"),
                None,
            ));
        }
        assert!(
            reports.is_empty(),
            "the clock and the counter both moved, so this is the same state: {:?}",
            reports.drain()
        );
        // A different PORT is a different state, and the port is spelled right beside the counter.
        relay.event(event(
            "watch sarah-mac",
            "09:58:37 up, port 22, tx 1404\n",
            None,
        ));
        let delivered = reports.drain();
        assert_eq!(delivered.len(), 1, "the changed subject is delivered");
        assert!(
            delivered[0].report.contains("port 22"),
            "{:?}",
            delivered[0].report
        );
    }

    /// The normaliser itself, at the granularity the sink tests are too coarse to pin: which forms
    /// collapse and which must NOT. Every case here is one the issue's transcript actually contains,
    /// plus the two guards that make the fold safe to ship.
    #[test]
    fn only_the_volatile_parts_of_a_window_are_normalised() {
        let same = |a: &str, b: &str| {
            assert_eq!(
                normalise_window(a),
                normalise_window(b),
                "{a:?} and {b:?} are the same state"
            );
        };
        let differ = |a: &str, b: &str| {
            assert_ne!(
                normalise_window(a),
                normalise_window(b),
                "{a:?} and {b:?} are DIFFERENT states and must not fold"
            );
        };

        // The clock, in every shape a poller stamps it, including a syslog and an ISO instant.
        same("09:55:06 offline", "09:56:47 offline");
        same("09:55 offline", "09:56 offline");
        same("Dec 21 09:55:06 offline", "Dec 21 09:57:37 offline");
        same("2026-12-21T09:55:06 offline", "2026-12-21T09:58:07 offline");
        // Counters, pids, durations and hex ids.
        same("up, tx 468", "up, tx 936");
        same("pid 9911 waiting", "pid 42177 waiting");
        same("took 2.3s", "took 4.8s");
        same("up 3 mins", "up 9 mins");
        same("deadbeef9 ready", "c0ffee12 ready");
        // Whitespace is not state.
        same("a   b\nc", "a b c");

        // The GUARD: a number that is the subject of the watch is a change.
        differ("up, port 22", "up, port 23");
        differ("load 4.1 3.8 3.2", "load 9.9 8.8 7.7");
        differ("offline", "online");
        // The SECOND GUARD, and the reason bare numbers are gated on a stamp: a window that is
        // nothing but a number is pure payload, so it must not fold against itself forever.
        differ("468", "936");
        // A labelled counter still works with no clock at all, because the label is the evidence.
        same("queued tx 1", "queued tx 2");
    }

    /// #463's rule is not weakened by the fold: an ENDING is never a repeat. A job whose closing
    /// residue repeats its last window still delivers, states how it ended, reports the windows it
    /// folded, and still releases the hold `-p`'s end-of-run wait reads.
    #[test]
    fn an_ending_is_never_folded_even_when_its_residue_repeats() {
        let reports = NotificationChannel::new();
        let pending = PendingMonitors::new();
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            None,
            pending.clone(),
        )
        // Pinned beyond this test's lifetime: the assertion is about the ENDING never being folded,
        // and a small ambient threshold would add a stall report the assertions do not expect.
        .with_stall_after(Duration::from_secs(3_600));
        relay.started(job("monitor-1", "until ready; do sleep 1; done", None));
        assert_eq!(pending.count(), 1, "the watch holds the driver");

        relay.event(event("watch monitor-1", "still waiting\n", None));
        assert_eq!(reports.drain().len(), 1, "the first window is delivered");
        relay.event(event("watch monitor-1", "still waiting\n", None));
        assert!(reports.is_empty(), "the repeat deposited nothing");
        assert_eq!(
            pending.count(),
            1,
            "folding a window is not an ending, so it must not release the hold"
        );

        // The closing residue repeats the last window byte for byte, which is exactly the shape a
        // killing timeout produces: the script printed nothing new before it was signalled.
        relay.event(event(
            "watch monitor-1",
            "still waiting\n",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        let delivered = reports.drain();
        assert_eq!(
            delivered.len(),
            1,
            "the ending is delivered whatever it repeats"
        );
        assert!(delivered[0].terminal, "and it is the terminal report");
        assert!(
            delivered[0].report.contains("finished: exit code 0"),
            "the ending states how it ended: {:?}",
            delivered[0].report
        );
        assert!(
            delivered[0].report.contains("1 unchanged window(s) folded"),
            "the ending accounts for the window it folded: {:?}",
            delivered[0].report
        );
        assert_eq!(pending.count(), 0, "the ending still releases the driver");
    }

    /// The record is per job. Two watches printing the same bytes are two facts — each is woken for
    /// its own output — so the comparison can never be against another watch's window.
    #[test]
    fn two_watches_printing_the_same_bytes_do_not_fold_each_other() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(window("m-1", "READY\n"));
        relay.event(window("m-2", "READY\n"));
        let deposited = reports.drain();
        assert_eq!(deposited.len(), 2, "each watch's first window is its own");
        // And each still folds against ITSELF.
        relay.event(window("m-1", "READY\n"));
        relay.event(window("m-2", "READY\n"));
        assert!(reports.is_empty(), "both repeats were folded");
    }

    /// The record is dropped with the watch, so an id that comes round again (a re-armed watch, a
    /// test) is not folded against a dead job's last window — that would swallow a live job's first
    /// output.
    #[test]
    fn a_reused_id_starts_from_a_fresh_window() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None);
        relay.event(window("m-1", "same bytes\n"));
        assert_eq!(reports.drain().len(), 1);
        relay.event(MonitorEvent {
            exit: Some(jack_tools::MonitorExit::Exited(Some(0))),
            ..window("m-1", "same bytes\n")
        });
        assert_eq!(reports.drain().len(), 1, "the ending is delivered");
        relay.event(window("m-1", "same bytes\n"));
        assert_eq!(
            reports.drain().len(),
            1,
            "a window after the ending is not a repeat of it"
        );
    }

    /// The digest is FNV-1a 64, pinned to published vectors. A "simplified" constant would change
    /// what a repeat means between builds, and no behaviour test would notice.
    #[test]
    fn the_content_hash_is_fnv1a_64() {
        assert_eq!(content_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(content_hash(b"abc"), 0xe71f_a219_0541_574b);
    }

    /// #768: the fold's own clock, driven with synthetic instants so the threshold can be crossed
    /// without waiting two minutes. Three separate claims, because each is a different bug:
    ///
    /// 1. the span is measured from the FIRST repeat, not from the window's delivery — a window
    ///    that was delivered long before it began repeating has not been stalled that whole time;
    /// 2. it fires ONCE, so a watch stuck for twenty minutes produces one report and not twenty;
    /// 3. the report states the quiet span, which is the only thing the lead can act on.
    #[test]
    fn the_stall_clock_starts_at_the_first_repeat_and_reports_once() {
        let limit = Duration::from_secs(120);
        let delivered_at = Instant::now();
        let mut held = LastWindow::new("STILL-WAITING\n", delivered_at);
        // The first repeat is where the watch became quiet, so `since` is pinned there — even
        // though the window itself was delivered at `delivered_at`.
        let first_repeat = delivered_at + Duration::from_secs(300);
        assert_eq!(
            held.fold_again(first_repeat, limit),
            None,
            "too early to call it"
        );
        assert_eq!(
            held.fold_again(first_repeat + Duration::from_secs(119), limit),
            None,
            "one second short of the threshold"
        );
        assert_eq!(
            held.fold_again(first_repeat + Duration::from_secs(120), limit),
            Some((3, Duration::from_secs(120))),
            "at the threshold it is reported, naming the repeats it accounts for and how long the \
             watch has been quiet"
        );
        // Said once. This is the half that keeps the stream bounded: without it the report would be
        // the very wake-on-every-interval the fold exists to stop, arriving by a different door.
        for after in [121u64, 600, 3_600] {
            assert_eq!(
                held.fold_again(first_repeat + Duration::from_secs(after), limit),
                None,
                "the stall was already reported; {after}s must fold silently"
            );
        }
        assert_eq!(
            held.folded, 3,
            "the report accounted for the repeats before it, so only the silent ones after it are \
             still counted for the next delivery"
        );
    }

    /// `0` is the documented way to keep the fold and drop the report — the operator who only
    /// wanted the wakes stopped must not start receiving stall notices instead.
    #[test]
    fn a_zero_threshold_keeps_the_fold_and_drops_the_report() {
        let mut held = LastWindow::new("STILL-WAITING\n", Instant::now());
        let late = Instant::now() + Duration::from_secs(100_000);
        assert_eq!(held.fold_again(late, Duration::ZERO), None);
        assert_eq!(
            held.folded, 1,
            "the repeat is still counted, so the next delivery names it"
        );
    }

    /// #768, end to end through the sink: a watch stuck past the threshold delivers ONE report that
    /// says it is stalled, is not an ending, and still holds the driver. The wake count is the point
    /// of the test — six windows must not be six wakes.
    #[test]
    fn a_stalled_watch_is_reported_once_and_still_holds_the_driver() {
        let reports = NotificationChannel::new();
        let pending = PendingMonitors::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            reports.clone(),
            Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
            pending.clone(),
        )
        // A test cannot wait the shipped two minutes; the threshold is a builder for exactly this.
        .with_stall_after(Duration::from_millis(1));
        relay.started(job("monitor-1", "until ready; do sleep 1; done", None));

        let window = || event("watch monitor-1", "STILL-WAITING\n", None);
        relay.event(window());
        assert_eq!(reports.drain().len(), 1, "the window itself is delivered");
        // The first repeat starts the clock; it does not report.
        relay.event(window());
        assert!(reports.is_empty(), "the first repeat is still only a fold");
        std::thread::sleep(Duration::from_millis(5));
        for _ in 0..4 {
            relay.event(window());
        }
        let stalled = reports.drain();
        assert_eq!(
            stalled.len(),
            1,
            "five repeats past the threshold are said once, not five times"
        );
        assert!(
            stalled[0].report.contains("stalled: no new output for"),
            "the report says the watch is stalled: {:?}",
            stalled[0].report
        );
        assert!(
            !stalled[0].report.contains("STILL-WAITING"),
            "the unchanged bytes are not resent — the lead already has them: {:?}",
            stalled[0].report
        );
        assert!(
            !stalled[0].terminal,
            "a stalled watch has not ended, so it must not read as a completion"
        );
        assert_eq!(pending.count(), 1, "and it must not release the driver");
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            2,
            "two wakes for seven windows: the delivery and the one stall report"
        );
    }

    /// A stall is about one run of repeats. When the watch prints something new it has recovered,
    /// and a later stall is a NEW fact about a still-live job — so it is reported again. Without
    /// this, `reported` would latch for the watch's whole life and a second, different stall would
    /// be silent.
    #[test]
    fn the_second_run_of_repeats_is_reported_on_its_own() {
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None)
            .with_stall_after(Duration::from_millis(1));

        // First run of repeats: reported.
        relay.event(event("poll the queue", "waiting\n", None));
        assert_eq!(reports.drain().len(), 1);
        relay.event(event("poll the queue", "waiting\n", None));
        std::thread::sleep(Duration::from_millis(5));
        relay.event(event("poll the queue", "waiting\n", None));
        assert_eq!(reports.drain().len(), 1, "first stall");

        // The watch recovers: new bytes are delivered, and the delivery reads as progress. The
        // folded run was already accounted for by the stall report, so it is NOT named again here.
        relay.event(event("poll the queue", "ready\n", None));
        let recovered = reports.drain();
        assert_eq!(recovered.len(), 1, "the changed window is delivered");
        assert!(
            recovered[0].report.contains("ready"),
            "{:?}",
            recovered[0].report
        );
        assert!(
            !recovered[0].report.contains("stalled"),
            "a recovered watch reads as progress, not a stall: {:?}",
            recovered[0].report
        );

        // Second run of repeats on the NEW window: its own stall, its own single report.
        relay.event(event("poll the queue", "ready\n", None));
        std::thread::sleep(Duration::from_millis(5));
        relay.event(event("poll the queue", "ready\n", None));
        let second = reports.drain();
        assert_eq!(second.len(), 1, "the second run is reported again");
        assert!(
            second[0].report.contains("stalled"),
            "{:?}",
            second[0].report
        );
    }

    /// The job log lives under this session's own directory, so two sessions never share a file.
    #[test]
    fn the_output_dir_is_the_sessions_own() {
        let relay = MonitorRelay::new(
            &std::path::PathBuf::from("/cfg"),
            "sess-1",
            NotificationChannel::new(),
            None,
        );
        assert_eq!(relay.output_dir(), PathBuf::from("/cfg/monitor/sess-1"));
    }

    /// #467: a watch that has started HOLDS the driver, and the event carrying its exit RELEASES
    /// it. This is the predicate `-p`'s end-of-run wait reads; if the count never rose, `-p` would
    /// exit the instant its turn settled and kill the script it had just promised to watch (the
    /// defect this issue was split out for). The release half matters just as much: a count that
    /// never fell would hold `-p` open until `timeoutSeconds` on every monitor, which is the
    /// unbounded hold the registry-avoidance exists to prevent.
    #[test]
    fn a_live_watch_holds_the_driver_and_its_exit_releases_it() {
        let pending = PendingMonitors::new();
        assert_eq!(pending.count(), 0, "nothing is watched before a start");
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        relay.started(MonitorJob {
            id: "monitor-1".to_string(),
            description: "watch the pipeline".to_string(),
            command: "until false; do sleep 1; done".to_string(),
            output_path: PathBuf::from("/tmp/jobs/monitor-1.log"),
            timeout_secs: 60,
            process_group: None,
        });
        assert_eq!(pending.count(), 1, "a started watch holds the driver");

        // A mid-stream window is progress, not an ending — it must NOT release the hold (#463).
        relay.event(event("watch the pipeline", "sample one\n", None));
        assert_eq!(
            pending.count(),
            1,
            "a mid-stream window must not end the watch"
        );

        relay.event(event(
            "watch the pipeline",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 0, "the exit releases the driver");
    }

    /// Two watches are counted independently: one ending does not release the other.
    #[test]
    fn one_watch_ending_does_not_release_another() {
        let pending = PendingMonitors::new();
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        for id in ["monitor-1", "monitor-2"] {
            relay.started(MonitorJob {
                id: id.to_string(),
                description: "watch".to_string(),
                command: "sleep 1".to_string(),
                output_path: PathBuf::from("/tmp/jobs/log"),
                timeout_secs: 60,
                process_group: None,
            });
        }
        assert_eq!(pending.count(), 2);
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 1, "the other watch still holds the driver");
    }

    /// A terminal event with no matching `started` saturates at zero instead of wrapping to
    /// `usize::MAX` — that would hold `-p` open forever, the one unbounded failure this design
    /// must not have.
    #[test]
    fn a_finish_without_a_start_cannot_wrap_the_count() {
        let pending = PendingMonitors::new();
        let relay = MonitorRelay::new_counting(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
            pending.clone(),
        );
        relay.event(event(
            "watch",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert_eq!(pending.count(), 0, "the count saturates, it never wraps");
    }

    fn job(id: &str, command: &str, process_group: Option<u32>) -> MonitorJob {
        MonitorJob {
            id: id.to_string(),
            description: format!("watch {id}"),
            command: command.to_string(),
            output_path: PathBuf::from(format!("/tmp/jobs/{id}.log")),
            timeout_secs: 60,
            process_group,
        }
    }

    /// #330: a monitor whose command has exited leaves the footer figure, not just the panel list.
    ///
    /// The leak the operator caught: the status row counted `monitor_rows`, which deliberately keeps
    /// ended watches so the panel can still name them, so a long-dead watch was drawn as live for
    /// the session's life — "28 mon" on a session with no monitor child at all. The bar now reads
    /// the sink's live count. This test pins both halves: the live figure falls on the exit, and the
    /// wait row (`vitals`' source) is settled with it.
    ///
    /// The store is process-global and this binary runs tests in parallel, so the figure is read as
    /// a DELTA around this relay's own wait — an absolute `1` would assert on whatever a sibling
    /// monitor test happened to be holding. The id is this test's OWN (`monitor-330`), not the
    /// shared `event` helper's pinned `monitor-1`: `armed` no-ops on an id already present, so a
    /// sibling holding `monitor-1` would swallow this test's wait and the count would never rise.
    #[test]
    fn a_monitor_exit_clears_the_count_the_footer_draws() {
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("monitor-330", "until ready; do sleep 1; done", None));
        assert_eq!(relay.live().len(), 1, "the watch is live");
        // This id is unique repo-wide, so the assertion is on THIS wait's presence rather than on
        // the global `live_count`: a sibling test arming its own monitor moves that count, which is
        // what made `before + 1` flake.
        let is_held = || {
            jack_tools::active_waits::snapshot().is_some_and(|shown| {
                shown
                    .iter()
                    .any(|(what, _)| what.contains("watch monitor-330"))
            })
        };
        assert!(is_held(), "the footer's source counts the wait");

        relay.event(MonitorEvent {
            id: "monitor-330".to_string(),
            exit: Some(jack_tools::MonitorExit::Exited(Some(0))),
            ..event("watch monitor-330", "", None)
        });
        assert_eq!(
            relay.live().len(),
            0,
            "the exit clears the live set the footer counts"
        );
        assert!(!is_held(), "and the wait row falls with it");
    }

    /// #471 point 1: the sink — not the renderer — is the session's live set. A started watch is
    /// reported with its id, label and command; the terminal event is what removes it.
    #[test]
    fn a_started_watch_is_live_until_its_terminal_event() {
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        assert!(relay.live().is_empty(), "a fresh session watches nothing");

        // The `event` helper pins the id to `monitor-1`, so the job must carry that id too — an
        // entry stored under one id is never cleared by an event naming another.
        relay.started(job("monitor-1", "until ready; do sleep 1; done", None));
        let live = relay.live();
        assert_eq!(live.len(), 1, "the started watch is live: {live:?}");
        assert_eq!(live[0].id, "monitor-1");
        assert_eq!(live[0].command, "until ready; do sleep 1; done");
        assert_eq!(live[0].description, "watch monitor-1");

        // A mid-stream window does not close the watch (#463's rule, reused here).
        relay.event(event("watch monitor-1", "still waiting\n", None));
        assert_eq!(relay.live().len(), 1, "a window is not an exit");

        relay.event(event(
            "watch monitor-1",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        assert!(relay.live().is_empty(), "the exit clears the live set");
    }

    /// #471 point 4's producer: the live set the TUI draws is pushed on every change, so the
    /// renderer never invents it. A start reports the watch; the exit reports an empty set.
    ///
    /// #617: the callback carries the watches themselves, so the same assertion covers both the
    /// figure (`len()`) and the label the background panel lists — one read, so the two cannot
    /// drift.
    #[test]
    fn the_live_count_is_pushed_on_every_change() {
        let counts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&counts);
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        )
        .with_on_change(Arc::new(move |watches| {
            if let Ok(mut sink) = sink.lock() {
                let labels: Vec<String> = watches
                    .iter()
                    .map(|watch| watch.description.clone())
                    .collect();
                sink.push(labels);
            }
        }));
        relay.started(job("monitor-1", "sleep 5", None));
        relay.event(event(
            "watch monitor-1",
            "",
            Some(jack_tools::MonitorExit::Exited(Some(0))),
        ));
        let seen = counts.lock().map(|c| c.clone()).unwrap_or_default();
        // The carried string is the watch's LABEL (`description`), which is what the background
        // panel lists and what #617 is about — not its command. The `job` helper distinguishes the
        // two on purpose (`description` = "watch monitor-1", `command` = "sleep 5"), so this
        // assertion fails if the push ever starts carrying the command instead.
        assert_eq!(
            seen,
            vec![vec!["watch monitor-1".to_string()], Vec::new()],
            "one push per transition, carrying the labels: {seen:?}"
        );
    }

    /// A watch with no process group cannot be signalled, so the stop path reports failure and
    /// keeps the entry — the tool then refuses a duplicate instead of doubling the poller.
    #[test]
    fn a_watch_with_no_process_group_cannot_be_stopped() {
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 5", None));
        assert!(!relay.stop("m-1"), "nothing to signal on this platform");
        assert_eq!(relay.live().len(), 1, "the watch is still live");
    }

    /// #471 point 2's stop half: stopping the watch on a resource signals ITS process group (not
    /// the session's) and removes it from the live set. The child is real, so the signal is the
    /// evidence — a stub that only deleted an entry would leave it running.
    #[cfg(unix)]
    #[test]
    fn stopping_a_watch_signals_its_own_process_group() {
        use std::os::unix::process::CommandExt as _;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn the watched process");
        let pid = child.id();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 30", Some(pid)));
        relay.started(job("m-2", "sleep 30", None));

        assert!(relay.stop("m-1"), "the watch had a process group to signal");
        let ids: Vec<String> = relay.live().into_iter().map(|w| w.id).collect();
        assert_eq!(ids, vec!["m-2"], "only the stopped watch left the set");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let gone = loop {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = child.kill();
        assert!(gone, "the stopped watch's process group was signalled");
    }

    /// Ctrl-K's primitive: every live watch is stopped and the count is reported, so the notice can
    /// say what it stopped rather than leaving the user to guess.
    #[cfg(unix)]
    #[test]
    fn stop_all_stops_every_live_watch() {
        use std::os::unix::process::CommandExt as _;
        let spawn = || {
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("spawn the watched process")
        };
        let mut one = spawn();
        let mut two = spawn();
        let relay = MonitorRelay::new(
            &std::env::temp_dir(),
            "s1",
            NotificationChannel::new(),
            None,
        );
        relay.started(job("m-1", "sleep 30", Some(one.id())));
        relay.started(job("m-2", "sleep 30", Some(two.id())));

        assert_eq!(relay.stop_all(), 2, "both live watches were stopped");
        assert!(relay.live().is_empty(), "nothing is left live");
        assert_eq!(relay.stop_all(), 0, "a second press has nothing to stop");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let gone = loop {
            let a = matches!(one.try_wait(), Ok(Some(_)));
            let b = matches!(two.try_wait(), Ok(Some(_)));
            if a && b {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = one.kill();
        let _ = two.kill();
        assert!(gone, "both watched process groups were signalled");
    }

    /// #789: the id Jack SHOWED must be the id `TaskStop` resolves.
    ///
    /// The reported defect, verbatim: the model armed a watch, `TaskStop` on the id the tool result
    /// printed came back "no running task with id … — it is unknown or already finished", and the
    /// footer went on showing "1 mon" with the script still printing. Nothing bridged the two: a
    /// monitor was deliberately NOT a `TaskRegistry` row, so `TaskStop` (which only knows the
    /// registry) could never resolve the one id the model is ever given.
    ///
    /// The id the model is told is the one on the `MonitorJob` the tool announces, and it is the
    /// same id every event of that watch carries — so this test takes the id the way the model
    /// does, from the arm announcement, and asserts the two things that were false: the registry
    /// holds it, and `TaskStop` stops it.
    #[tokio::test]
    async fn the_displayed_monitor_id_is_the_one_task_stop_resolves() {
        let tasks = jack_core::TaskRegistry::shared();
        let reports = NotificationChannel::new();
        let relay = MonitorRelay::new(&std::env::temp_dir(), "s1", reports.clone(), None)
            .with_tasks(Arc::clone(&tasks));

        // The watch is announced exactly as the tool announces it; `sleep` gives it a group that
        // really exists to be signalled, so a stop is observable and not merely a token flip.
        #[cfg(unix)]
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn the watched process");
        #[cfg(unix)]
        let job = job("monitor-1", "sleep 30", Some(child.id()));
        #[cfg(not(unix))]
        let job = job("monitor-1", "sleep 30", None);

        relay.started(job);
        let shown = relay
            .live()
            .first()
            .map(|watch| watch.id.clone())
            .expect("the watch is live under the id it announced");

        // The registry must key on the id the model was shown. Before #789 nothing was registered
        // at all, so this is the assertion that carries the defect.
        let registered = tasks.snapshot().into_iter().any(|entry| entry.id == shown);
        assert!(
            registered,
            "the displayed monitor id `{shown}` must be a TaskRegistry entry, or TaskStop has no \
             way to reach it"
        );

        // …and it must resolve through the very tool the model calls.
        let stop = jack_core::TaskStopRunner::new(Arc::clone(&tasks));
        let out = stop
            .run("c1", "TaskStop", &serde_json::json!({ "task_id": shown }))
            .await;
        assert!(
            !out.is_error,
            "TaskStop refused a live monitor id: {}",
            out.content
        );
        assert!(
            out.content.contains(&shown),
            "TaskStop must name the task it stopped: {}",
            out.content
        );

        // The stop must reach the process group, not only the row: a refusal that leaves the
        // script running is the reported shape ("the monitor kept printing").
        #[cfg(unix)]
        {
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            let gone = loop {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            let _ = child.kill();
            assert!(gone, "TaskStop signalled the watch's process group");
        }

        // A finished watch is not still a stop handle, and an id nobody registered stays an
        // explicit refusal — never a silent success.
        let again = stop
            .run("c2", "TaskStop", &serde_json::json!({ "task_id": shown }))
            .await;
        assert!(again.is_error, "a stopped watch is no longer running");
        let unknown = stop
            .run(
                "c3",
                "TaskStop",
                &serde_json::json!({ "task_id": "monitor-nope" }),
            )
            .await;
        assert!(
            unknown.is_error && unknown.content.contains("no running task"),
            "an unknown id stays an explicit refusal: {}",
            unknown.content
        );
    }
}
