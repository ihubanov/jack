//! #680 W1: a byte-identical tool call re-issued with nothing changed since its last run.
//!
//! The architect's round analysis measured this shape in **37 passed trials**: 26 rounds, 563 s of
//! wall clock, spent re-running the same command — `python3 -c 'load_dataset(...)'` four times in
//! `count-dataset-tokens` — where the earlier run had already answered. 46 of those 50 repeats
//! **succeeded**, which is the whole point: the existing stuck detector is errors-based
//! ([`crate::stall_terminate`]), so a run that keeps succeeding at the same call never looks stuck
//! to it. Nothing was failing; the work was simply being redone.
//!
//! ## What this does, and what it deliberately does not
//!
//! It **annotates** and never blocks: the call still runs, the result is still the tool's own, and
//! one line is appended naming the earlier call and quoting its first line. A hard refusal was
//! rejected because the harness cannot know whether the world moved — a file may have changed
//! outside the run, a service may have restarted — so the model is told what is known (this is
//! identical, and here is what it said last time) and left to decide. The note is a hint, not a
//! verdict.
//!
//! ## "Nothing changed since" — which calls count
//!
//! Only a call whose effect is [`CallEffect::Change`](crate::agent) resets the comparison, and the
//! distinction is the one #680 already had to make once for the stall ruler: [`CallEffect::Unknown`]
//! is **not** evidence of a change. This matters concretely, because the motivating call —
//! `python3 -c …` — is an interpreter, so it classifies as `Unknown`. Treating `Unknown` as "maybe
//! changed something" would disable the nudge on precisely the repeats W1 was opened for. So the
//! question asked here is the narrow one: did an edit or a write actually run.
//!
//! "Since" means **strictly after** the earlier call, so the earlier call's own effect does not
//! count against itself: a repeated `Write` is still a repeat.
//!
//! ## One full note, then a reminder
//!
//! The **first** repeat gets the full note. Every later repeat of the same identity gets a short
//! reminder instead, and it *replaces* the note in the result rather than being added beside it — two
//! sentences on one result is the wall of text this module exists to avoid.
//!
//! The first version annotated once per identity and then went silent for the third and later
//! repeats, on the reasoning that repeating the sentence is the same waste moved elsewhere. A 24 h
//! census (#9) showed that reasoning was wrong: `repeat-nudge` fired 739 times while 6,002 redundant
//! tool calls still went out — **2,934 of them byte-identical argued calls, 43.6 M ms, 24.9 % of all
//! tool time**. The note was not being over-read, it was being ignored. Silence on repeats 3..n is
//! exactly where the multi-repeat runs (one `ssh`/cargo check repeated 73 times) live.
//!
//! ## Default ON
//!
//! `JACK_REPEAT_NUDGE` is the operator's switch and `RepeatNudgeSettings::install_default()` is
//! **true**, so a run that sets nothing carries the note. The switch survives as the opt-out: an
//! explicit falsy value restores exactly the run before this module existed, which is what an A/B
//! control arm sets.

use std::collections::HashMap;

/// The operator's switch: `JACK_REPEAT_NUDGE`.
pub const REPEAT_NUDGE_SWITCH: &str = "JACK_REPEAT_NUDGE";

/// How much of the earlier result's first line the note quotes.
///
/// A one-line note is the point: a `Bash` result is the place a whole file or a whole log arrives,
/// and quoting it unmodified would replace a repeated call with a repeated wall of text. 200 bytes
/// is enough to recognise a dataset size, a test's verdict or an error's head, and short enough
/// that the note stays one line in the transcript.
const QUOTE_LIMIT: usize = 200;

/// Whether the repeat nudge is armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RepeatNudgeSettings {
    /// Whether a repeat of an unchanged call gets the note at all.
    pub nudge: bool,
}

impl RepeatNudgeSettings {
    /// The install policy: **ON**, so an install that sets nothing carries the note.
    #[must_use]
    pub fn install_default() -> Self {
        Self { nudge: true }
    }

    /// Resolve from the environment. An explicit [`REPEAT_NUDGE_SWITCH`] wins over the install
    /// default; a falsy value (`0`, `false`, `no`, `off`, `disabled`, empty) leaves it off, and
    /// unset or unrecognised stays on.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get(REPEAT_NUDGE_SWITCH) {
            settings.nudge = promoted(&value);
        }
        settings
    }
}

/// The #76 promotion rule: only an explicit falsy spelling — `0`, `false`, `no`, `off` — is the
/// opt-out; unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// One identity's first occurrence in this run.
#[derive(Debug, Clone)]
struct First {
    /// The call's 1-based ordinal in the run, as the note cites it.
    ordinal: u64,
    /// The first line of the result that occurrence returned.
    first_line: String,
    /// The run-local sequence number that occurrence ran at.
    at_seq: u64,
}

/// Per-run repeat memory.
///
/// Created inside the turn loop and dropped with it, for the reason the stall ruler is: the agent
/// outlives a run (the interactive driver reuses it), and a memory carried across prompts would
/// annotate the next prompt's first call with the previous prompt's result.
#[derive(Debug)]
pub struct RepeatTracker {
    /// Whether anything is recorded at all. Off, [`Self::observe`] answers `None` before touching
    /// the maps, so a disarmed run pays one branch per call.
    armed: bool,
    /// Identity -> its first occurrence this run. The identity is `name\0input`, the same key the
    /// stall ruler's progress check uses, so "the same call" means the same thing in both places.
    seen: HashMap<String, First>,
    /// Identity -> how many times it has repeated so far, so the first repeat can carry the full
    /// note and the rest a reminder. Counted rather than remembered-as-told: `2` is the first
    /// repeat, `3..` gets the reminder.
    repeated: HashMap<String, u32>,
    /// The sequence number of the last call whose effect was a real change.
    changed_seq: u64,
    /// This run's call counter.
    seq: u64,
}

impl RepeatTracker {
    /// A tracker for these settings.
    #[must_use]
    pub fn new(settings: RepeatNudgeSettings) -> Self {
        Self {
            armed: settings.nudge,
            seen: HashMap::new(),
            repeated: HashMap::new(),
            changed_seq: 0,
            seq: 0,
        }
    }

    /// Record one call and answer the note it should carry, if any.
    ///
    /// Called once per call, in call order, once the result is known (`first_line` is the first line
    /// of THIS call's result, kept only if this is the identity's first occurrence).
    ///
    /// * `identity` — `name\0canonical input`, the call's identity.
    /// * `changed` — whether this call's effect was a real change (an edit, a write, a shell command
    ///   known to mutate). `Unknown` must be passed as `false`: see the module doc.
    /// * `first_line` — the first line of this call's result, quoted by the note later.
    ///
    /// The ordinal cited by the note is this tracker's own count of the calls it has seen, which is
    /// the run's call sequence with no second counter for the caller to keep in step.
    pub fn observe(&mut self, identity: &str, changed: bool, first_line: &str) -> Option<String> {
        if !self.armed {
            return None;
        }
        self.seq = self.seq.saturating_add(1);
        let ordinal = self.seq;
        let Some(first) = self.seen.get(identity) else {
            // A first occurrence remembers what it answered, and records its own change so the
            // calls AFTER it are judged against it.
            if changed {
                self.changed_seq = ordinal;
            }
            self.seen.insert(
                identity.to_string(),
                First {
                    ordinal,
                    first_line: first_line.to_string(),
                    at_seq: ordinal,
                },
            );
            return None;
        };
        // "Since its last run" is read BEFORE this call's own change is stamped, so a repeated
        // state-changing call is still a repeat: its identical arguments make it the same write,
        // and excluding it would exempt exactly the calls most worth noting.
        let changed_between = self.changed_seq > first.at_seq;
        if changed {
            self.changed_seq = ordinal;
        }
        // Something actually changed between then and now, so this is not the wasteful shape.
        if changed_between {
            return None;
        }
        // The first repeat carries the full note; every one after it carries the reminder, because
        // the census showed the third-and-later re-issues are where the multi-repeat runs are (#9).
        let times = self.repeated.entry(identity.to_string()).or_insert(0);
        *times = times.saturating_add(1);
        Some(if *times > 1 {
            reminder(first.ordinal)
        } else {
            note(first.ordinal, &first.first_line)
        })
    }
}

/// The one line the model is told.
///
/// Spelled as one sentence with three facts: which call this duplicates, that nothing changed since,
/// and what that call answered — followed by the instruction that makes it actionable.
fn note(ordinal: u64, first_line: &str) -> String {
    format!(
        "identical to call {ordinal} with nothing changed since; its result was {}. \
         Reuse it unless something external changed.",
        quote(first_line)
    )
}

/// The shorter line a third, fourth and later re-issue is told.
///
/// It keeps the marker phrase (`identical to call N`) so one grep finds every note, and keeps the
/// cited ordinal so the model can still find the one run that answered. What it drops is the quoted
/// result: the model has already been shown it on the first repeat, and re-quoting it on every
/// later one is exactly the wall of text this module exists to avoid.
fn reminder(ordinal: u64) -> String {
    format!("still identical to call {ordinal}, still nothing changed since; reuse it.")
}

/// The quoted head of a result, made safe to sit inside a one-line note.
///
/// Newlines and runs of whitespace collapse to single spaces: the quoted text is the first line, but
/// a `Value::String` result can still carry a `\r`, and a note split across lines is no longer the
/// one line this module promises. Truncated on a character boundary so a multi-byte quote cannot be
/// cut mid-character.
fn quote(first_line: &str) -> String {
    let flat: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= QUOTE_LIMIT {
        return flat;
    }
    let head: String = flat.chars().take(QUOTE_LIMIT).collect();
    format!("{head}…")
}

/// The first line of a tool result's text, for the tracker to remember.
///
/// A block array (an image Read) has no single line of text, so its first `text` block is used, and
/// a result with no text at all quotes empty rather than inventing a summary.
#[must_use]
pub fn first_line(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.lines().next().unwrap_or_default().to_string(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .find_map(|block| block.get("text").and_then(serde_json::Value::as_str))
            .map(|text| text.lines().next().unwrap_or_default().to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Attach the note to a model-facing tool result, keeping the result's own shape.
///
/// A string result gains a blank line and the note; a block array gains a trailing text block, which
/// is where an image Read's text belongs. `None` leaves the value untouched, so the annotated and
/// unannotated paths differ by exactly the note.
pub fn append_note(content: &mut serde_json::Value, note: &str) {
    match content {
        serde_json::Value::String(text) => {
            if text.is_empty() {
                *text = note.to_string();
            } else {
                text.push_str("\n\n");
                text.push_str(note);
            }
        }
        serde_json::Value::Array(blocks) => blocks.push(serde_json::json!({
            "type": "text",
            "text": note,
        })),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> RepeatTracker {
        RepeatTracker::new(RepeatNudgeSettings { nudge: true })
    }

    /// The install default is ON (#76): the merged improvement ships and the switch is the opt-out.
    #[test]
    fn the_switch_is_on_unless_opted_out() {
        assert!(RepeatNudgeSettings::install_default().nudge);
        assert!(RepeatNudgeSettings::from_get(|_| None).nudge);
        assert!(
            RepeatNudgeSettings::from_get(|key| (key == REPEAT_NUDGE_SWITCH).then(|| "1".into()))
                .nudge
        );
        assert!(
            !RepeatNudgeSettings::from_get(|key| (key == REPEAT_NUDGE_SWITCH).then(|| "0".into()))
                .nudge,
            "an explicit falsy value is the opt-out"
        );
    }

    /// Every falsy spelling agrees with the rest of the product; anything else stays on.
    #[test]
    fn falsy_spellings_leave_it_off() {
        for value in ["0", "false", "NO", "off"] {
            let owned = value.to_string();
            assert!(
                !RepeatNudgeSettings::from_get(|key| {
                    (key == REPEAT_NUDGE_SWITCH).then(|| owned.clone())
                })
                .nudge,
                "{value:?} must read as off"
            );
        }
        // Empty, blank and every unrecognised word stay ON, exactly like unset (#76).
        for value in ["yes", "1", "on", "nonsense", "disabled", "", "  "] {
            let owned = value.to_string();
            assert!(
                RepeatNudgeSettings::from_get(|key| {
                    (key == REPEAT_NUDGE_SWITCH).then(|| owned.clone())
                })
                .nudge,
                "{value:?} must read as on"
            );
        }
    }

    /// The first call is never annotated: there is nothing to be identical to yet.
    #[test]
    fn the_first_call_is_silent() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Bash\0a", false, "42"), None);
    }

    /// The shape W1 was opened for: same call, nothing changed in between.
    #[test]
    fn a_repeat_with_nothing_changed_is_annotated() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Bash\0a", false, "N=1234"), None);
        let note = tracker
            .observe("Bash\0a", false, "N=1234")
            .expect("a repeat must be annotated");
        assert!(note.starts_with("identical to call 1 with nothing changed since"));
        assert!(note.contains("its result was N=1234"));
        assert!(note.ends_with("Reuse it unless something external changed."));
    }

    /// The `Unknown`-effect case, spelled out: an interpreter's effect is not a change, so a repeat
    /// of `python3 -c …` is still annotated. Treating `Unknown` as a change would make the nudge
    /// dead on the exact pattern the architect measured.
    #[test]
    fn an_undecidable_call_does_not_count_as_a_change() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Bash\0python3 -c x", false, "ok"), None);
        assert!(tracker.observe("Bash\0python3 -c x", false, "ok").is_some());
    }

    /// An edit between the two runs is the case the note must stay silent on: the world moved.
    #[test]
    fn an_edit_between_the_runs_suppresses_the_note() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Bash\0a", false, "old"), None);
        assert_eq!(tracker.observe("Edit\0b", true, "ok"), None);
        assert_eq!(tracker.observe("Bash\0a", false, "old"), None);
    }

    /// The FIRST repeat carries the full note; the third and later carry a reminder, because the
    /// census found the multi-repeat runs (one call 73 times) sit past the second re-issue.
    #[test]
    fn the_first_repeat_gets_the_note_and_later_ones_a_reminder() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Read\0p", false, "body"), None);
        let first = tracker.observe("Read\0p", false, "body").expect("a repeat");
        assert!(
            first.contains("its result was body"),
            "the first repeat quotes it"
        );
        let later = tracker
            .observe("Read\0p", false, "body")
            .expect("a third re-issue must still be annotated");
        assert!(
            later.starts_with("still identical to call 1"),
            "got: {later}"
        );
        assert!(
            !later.contains("body"),
            "the reminder drops the already-sent quote, got: {later}"
        );
        // ... and it keeps being said, one line each time, for as long as the run repeats.
        assert!(tracker.observe("Read\0p", false, "body").is_some());
    }

    /// A repeated write is a repeat: its own change does not count against itself, because "since
    /// its last run" is strictly after that run.
    #[test]
    fn the_first_calls_own_change_does_not_exempt_it() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Edit\0same", true, "updated"), None);
        assert!(tracker.observe("Edit\0same", true, "updated").is_some());
    }

    /// Two different calls do not answer each other's repeats.
    #[test]
    fn distinct_calls_keep_distinct_memories() {
        let mut tracker = armed();
        assert_eq!(tracker.observe("Bash\0a", false, "A"), None);
        assert_eq!(tracker.observe("Bash\0b", false, "B"), None);
        let note = tracker.observe("Bash\0a", false, "A").expect("repeat");
        assert!(note.contains("call 1"));
        let note = tracker.observe("Bash\0b", false, "B").expect("repeat");
        assert!(note.contains("call 2"));
    }

    /// Disarmed by the explicit opt-out, the tracker records nothing and every call is silent.
    #[test]
    fn off_annotates_nothing() {
        let mut tracker = RepeatTracker::new(RepeatNudgeSettings { nudge: false });
        assert_eq!(tracker.observe("Bash\0a", false, "x"), None);
        assert_eq!(tracker.observe("Bash\0a", false, "x"), None);
    }

    /// The quote is one line, bounded, and never split mid-character.
    #[test]
    fn the_quote_is_flat_and_bounded() {
        assert_eq!(quote("a\nb\tc   d"), "a b c d");
        let long = "é".repeat(400);
        let quoted = quote(&long);
        assert!(quoted.ends_with('…'));
        assert_eq!(quoted.chars().count(), QUOTE_LIMIT + 1);
    }

    /// The note lands on a string result as a separate paragraph, and on a block array as a text
    /// block — the two shapes a tool result can take.
    #[test]
    fn the_note_keeps_the_results_own_shape() {
        let mut text = serde_json::Value::String("42 files".into());
        append_note(&mut text, "NOTE");
        assert_eq!(text.as_str().unwrap(), "42 files\n\nNOTE");

        let mut blocks = serde_json::json!([{ "type": "image", "source": {} }]);
        append_note(&mut blocks, "NOTE");
        let blocks = blocks.as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["text"], "NOTE");
    }

    /// An empty result still carries the note rather than a leading blank line.
    #[test]
    fn an_empty_result_gets_the_note_alone() {
        let mut empty = serde_json::Value::String(String::new());
        append_note(&mut empty, "NOTE");
        assert_eq!(empty.as_str().unwrap(), "NOTE");
    }
}
