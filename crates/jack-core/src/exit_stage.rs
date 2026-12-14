//! **#661 — exit-stage timings, the hold-loop heartbeat, and one line per judge call.**
//!
//! Two facts from the benchmark trials (issue #661, notes 34642/34643/34650) made this module
//! necessary:
//!
//! 1. A trial's stop check accepted the end of turn and the process then stayed up, **silent**, for
//!    518 s until the time limit killed it. The ordered exit path was reconstructed from code
//!    (note 34643), but a reconstruction cannot say WHICH step ate the time on the run in hand.
//! 2. **45 of 47 killed trials left no stream frames at all** — only five lines of startup
//!    warnings — so two weeks of speed questions were answered by inference.
//!
//! These line shapes are the *observation* half of the answer — the `jack-exit` family (a start
//! marker, a stage cost, and one total), plus the hold heartbeat and the judge line:
//!
//! * `jack-exit: stage=<name> started=1` — a **start marker**, written on ENTRY to a blocking stage.
//!   Its only fact is that entry happened, so it carries no duration at all. Together with the
//!   matching `ms=` line it brackets the step: a run killed *inside* the step leaves the marker with
//!   no close, which names the step it died in rather than leaving the reader to infer it from an
//!   absence. Every step named in note 34643 has one.
//! * `jack-exit: stage=<name> ms=<elapsed>` — one per exit stage named in note 34643.
//! * `jack-exit: stage=<name> failed=1 ms=<elapsed>` — the **third ending**: a stage that returned
//!   an error. Without it, a start marker that is never closed is the shape of a *kill*, so a
//!   session write that failed in a handled way would read exactly like a process that died inside
//!   the step. A failed stage therefore closes itself with its own token ([`failed_line`]).
//! * `jack-exit: stage=<name> total_ms=<elapsed>` — the **total** a whole driver took, for the one
//!   figure that is a sum rather than a step (`run-turn-return`). Deliberately a different field
//!   name from `ms=`: a total and a stage cost must never be compared as if they answered the same
//!   question, and a reader who sees `total_ms=` knows the number spans every stage inside it.
//! * `jack-hold: ms=… reports=… tasks=… prompts=… monitors=… live=…` — the hold loop's own break
//!   condition, every 10 s, so a park says *what* it is parked on. `live=` names the entries behind
//!   it, each as `kind[id "label"]`, for **both** kinds that can hold the loop: a registry task and
//!   a live monitor. The label is a bounded, single-line form of the model's `description`, never
//!   the brief, the script, a path or an address ([`live_entry`]).
//! * `jack-judge: site=… class=… outcome=… ms=…` — one per judge call, in the stop check and the
//!   language check.
//!
//! # Behaviour no-op
//!
//! Nothing here decides anything. A start marker is written *before* its step and a stage line
//! *after* the step it names has returned, so neither can change when a step runs, how long it
//! waits, or what the run exits with. Every line goes to [`jack_provider::debug::log`], which is a
//! **no-op unless `--debug`/`--debug-file` installed a sink** (`jack_provider::debug`'s absent
//! case), so an ordinary run pays no I/O for any of it.
//!
//! # Free when the log is off, including the formatting
//!
//! "No I/O" was not the whole cost, and the gap showed up in review: a `debug::log` that discards
//! the line still receives a `String`, so every line site paid a `format!` — and the hold
//! heartbeat paid four registry locks (`tasks.running()`/`live_background()`,
//! `reports.count()`, `prompts.len()`, `monitors.count()`) to build a line that was then dropped
//! unread, every 10 s for the whole life of a park. Each emitter here therefore asks
//! [`enabled`] **before** it formats, and the heartbeat's caller asks it **before** it takes the
//! locks ([`enabled`]'s doc says why the caller and not the emitter). With no sink installed a
//! line site is one relaxed atomic load and a branch; the renderers ([`exit_line`],
//! [`hold_line`], …) stay pure so the shapes remain testable without a sink or a clock.
//!
//! # Why the elapsed is a real elapsed
//!
//! The point of the line is to attribute a 518 s tail. A duration that is budgeted, inferred, or
//! rounded from a counter would answer a different question than the one asked, so each production
//! call site takes an `Instant` immediately before the step and [`log_exit`] reads the clock itself
//! at emit time. [`exit_line`] is pure — it takes a [`Duration`] — only so the *format* is testable
//! without sleeping; production never synthesises the duration.
//!
//! # Secrets
//!
//! A judge line carries a **coarse endpoint class** (`http` / `library` / `none`) and never the URL,
//! the model, or a key. This matters more than it looks: the live transport already logs its own
//! timeout failure with `url={}` on a different sink, and #661's rule is that this module must not
//! add a second, wider channel for the same secret. [`judge_line`] therefore takes a
//! [`jack_dynmem::EndpointClass`] — an **enum**, obtained from the transport itself through
//! [`jack_dynmem::JudgeTransport::endpoint_class`] — so there is no argument through which a URL
//! could reach it.

use std::time::{Duration, Instant};

pub use jack_dynmem::{EndpointClass, JudgeOutcome};

/// How often the hold loop reports what it is waiting on.
///
/// Ten seconds is the supervisor's number (note 34650): fine enough to bracket a 518 s park into
/// ~50 lines, coarse enough that a normal two-second hold writes nothing at all.
pub const HOLD_HEARTBEAT: Duration = Duration::from_secs(10);

/// Whether a debug sink is installed — i.e. whether any line in this module would be written.
///
/// The emitters here check it **before** they format (see [`write`]), so a run without
/// `--debug`/`--debug-file` pays one atomic load and a branch per line site instead of a
/// `format!` for a line the sink would have dropped. The hold heartbeat's caller must check it
/// **earlier still**: its four operands come from registry reads that each take a lock, and
/// `tasks.live_background()` clones every live entry — that is more work than the line it feeds,
/// so `turn.rs` takes the locks only when this says the line will be written.
#[must_use]
pub fn enabled() -> bool {
    jack_provider::debug::enabled()
}

/// Emit one line, building it **only** when the log is open.
///
/// [`jack_provider::debug::log`] discards the string when no sink is installed, but the `format!`
/// that produced it has already run by then — and for the heartbeat, so have four registry locks.
/// A diagnostic nobody can read must cost nothing, so every emitter in this module goes through
/// this one gate rather than each remembering to check.
///
/// Openness is a parameter instead of a call to [`enabled`] inside, so the skip is testable
/// without installing a process-wide sink (that registry is first-wins and shared by every test
/// in the binary): [`tests`] drives both arms of the same code the emitters use.
///
/// Returns whether the line was built and logged.
fn write(open: bool, build: impl FnOnce() -> String) -> bool {
    if !open {
        return false;
    }
    jack_provider::debug::log(&build());
    true
}

/// Render the one exit-stage line, e.g. `jack-exit: stage=git-scan ms=51234`.
///
/// Pure, so the format the next failure is read through is itself testable.
#[must_use]
pub fn exit_line(stage: &str, elapsed: Duration) -> String {
    format!("jack-exit: stage={stage} ms={}", elapsed.as_millis())
}

/// Emit one exit-stage line for a step that started at `start`.
///
/// The elapsed is read from the clock **here**, not passed in, so no call site can report a duration
/// it did not measure.
pub fn log_exit(stage: &str, start: Instant) {
    write(enabled(), || exit_line(stage, start.elapsed()));
}

/// Render a stage line for a step that **failed**, e.g.
/// `jack-exit: stage=session-write failed=1 ms=12`.
///
/// The third ending. A stage has three ways to finish and the log has to tell them apart: it closed
/// (`ms=`), it is still inside its step when the process died (a `started=1` with no close), or it
/// returned an **error** that the caller handled (this shape). Without the third token a failed
/// session write and a killed process leave the same trace — a start marker and nothing else — and
/// #661's question ("which step ate the time, and did the run die there?") gets the wrong answer.
///
/// It still carries ` ms=`, deliberately: a failed step has a real elapsed too, and the pair
/// `failed=1 ms=` is the same measurement as `ms=` plus the one bit that was missing. `failed=` is
/// placed BEFORE `ms=` so the fields stay `stage=`, outcome, duration in that order, matching the
/// judge line's shape.
#[must_use]
pub fn failed_line(stage: &str, elapsed: Duration) -> String {
    format!(
        "jack-exit: stage={stage} failed=1 ms={}",
        elapsed.as_millis()
    )
}

/// Emit the line for a stage that returned an error. See [`failed_line`] for why the shape exists.
///
/// Takes the same `Instant` as [`log_exit`] and reads the clock here for the same reason, so a
/// failed step reports the duration it actually took rather than none at all — an error return is a
/// measurement, not an absence of one.
pub fn log_failed(stage: &str, start: Instant) {
    write(enabled(), || failed_line(stage, start.elapsed()));
}

/// Render a stage **start** marker, e.g. `jack-exit: stage=memory-commit-start started=1`.
///
/// A start marker's only fact is that entry happened, so it carries no duration at all. It takes no
/// [`Duration`] on purpose: an earlier shape passed `Duration::ZERO` here, which contradicted this
/// module's own rule that production never synthesises a duration — and a reader could not tell a
/// real sub-millisecond step from a marker that was never timed. `started=1` says what it is.
#[must_use]
pub fn start_line(stage: &str) -> String {
    format!("jack-exit: stage={stage} started=1")
}

/// Emit a stage start marker. See [`start_line`].
///
/// The pair `start_line` + [`log_exit`] is what makes a kill *inside* a step legible: a run that
/// dies between them leaves the start line with no matching `ms=` line, which names the step it
/// was in rather than leaving the reader to infer it.
pub fn log_start(stage: &str) {
    write(enabled(), || start_line(stage));
}

/// Render the one line that reports a whole driver's **total**, e.g.
/// `jack-exit: stage=run-turn-return total_ms=7341`.
///
/// A distinct field name — `total_ms=`, never `ms=` — because this figure is the sum of every stage
/// inside the driver, not the cost of a step. Reading it beside a stage's `ms=` would invite exactly
/// the comparison it is not.
///
/// **What it actually spans, measured rather than assumed.** `run_turn`'s `started` is taken before
/// the relay loop, so the figure covers the asked turn plus every background relay turn driven
/// inside that one call. It is not a per-session accumulator: `run_turn` is invoked **once per
/// process** (`crates/jack-cli/src/main.rs`), and `run_held` never calls it, so a held session's
/// several user turns are not summed here. The word `total` is about the span within one call, and
/// saying so is the difference between a total and a claim about a session.
#[must_use]
pub fn total_line(stage: &str, elapsed: Duration) -> String {
    format!("jack-exit: stage={stage} total_ms={}", elapsed.as_millis())
}

/// Emit the driver's total line, reading the clock here for the same reason [`log_exit`] does.
pub fn log_total(stage: &str, start: Instant) {
    write(enabled(), || total_line(stage, start.elapsed()));
}

/// Render the one line per **model request round**, e.g. `jack-round: n=3 messages=14 tools=9`.
///
/// MR review item 2 (note 34806): a killed run had no way to say *which round* it died in. The
/// process-wide `jack-exit` stages bracket the turn, and the provider's `model request status=…`
/// line only exists once a request COMPLETES — so a kill that lands while the third request is in
/// flight, waiting on headers, left nothing naming the round. This line is written **before** the
/// request is issued, so its presence is proof the round began and its `n=` is the one in flight.
///
/// `messages` and `tools` are sizes, not contents: the line names no path, no URL and no prompt, on
/// the same terms as the rest of this module.
#[must_use]
pub fn round_line(round: u32, messages: usize, tools: usize) -> String {
    format!("jack-round: n={round} messages={messages} tools={tools}")
}

/// Emit the per-round line. See [`round_line`] for why it is written before the request.
pub fn log_round(round: u32, messages: usize, tools: usize) {
    write(enabled(), || round_line(round, messages, tools));
}

/// Render the one per-judge-call line.
///
/// `site=stop-axis` / `site=stop-confirm` / `site=language` are the three real call sites; the class
/// is an [`EndpointClass`] so no URL can be threaded in, and the outcome is a [`JudgeOutcome`].
///
/// **How `outcome=timed_out` is decided, since the line is read as if it were ground truth:**
/// [`jack_dynmem::JudgeTransport::judge`] returns an `Option`, so `None` collapses unreachable,
/// non-2xx, timeout and unparsed shape into one value and there is no status code at this seam to
/// read. [`JudgeOutcome::classify`] therefore calls a failure `timed_out` when the **measured
/// elapsed reached the call's own budget**, and `unreachable` when it returned sooner. That is an
/// inference from a measurement, not a transport verdict, and it cannot separate a non-2xx that
/// consumed the whole budget from a genuine timeout. The alternative — reporting the timeout we
/// assume — would be a worse trade: a duration that long is the observable fact, and the budget is
/// the only boundary the caller controls.
#[must_use]
pub fn judge_line(
    site: &str,
    class: EndpointClass,
    outcome: JudgeOutcome,
    elapsed: Duration,
) -> String {
    judge_line_reasoned(site, class, outcome, elapsed, None)
}

/// **#278**: the same line with a `reason=` token naming WHY a call produced no verdict.
///
/// `outcome=unreachable ms=7` said a call failed fast and could not say why, so an operator report
/// had to be traced through the code to learn the judge wrapper had returned before making any
/// request. A `None` at this seam collapses "no runtime", "could not spawn the thread", "caller
/// budget elapsed", "non-2xx" and "unparsed reply" into one word; `reason=` is the one field that
/// separates them. It is a short token, never a URL or a message, on #661's terms.
#[must_use]
pub fn judge_line_reasoned(
    site: &str,
    class: EndpointClass,
    outcome: JudgeOutcome,
    elapsed: Duration,
    reason: Option<&str>,
) -> String {
    let base = format!(
        "jack-judge: site={site} class={} outcome={} ms={}",
        class.as_str(),
        outcome.as_str(),
        elapsed.as_millis()
    );
    match reason {
        Some(reason) => format!("{base} reason={reason}"),
        None => base,
    }
}

/// Emit one judge line with a `reason=` token. See [`judge_line_reasoned`].
pub fn log_judge_reasoned(
    site: &str,
    class: EndpointClass,
    outcome: JudgeOutcome,
    elapsed: Duration,
    reason: &str,
) {
    write(enabled(), || {
        judge_line_reasoned(site, class, outcome, elapsed, Some(reason))
    });
}

/// Emit one judge line. See [`judge_line`] for the shape and [`EndpointClass`] for why the class is
/// an enum rather than a string.
pub fn log_judge(site: &str, class: EndpointClass, outcome: JudgeOutcome, elapsed: Duration) {
    write(enabled(), || judge_line(site, class, outcome, elapsed));
}

/// The most characters of a live entry's label the heartbeat carries, before the ellipsis.
pub const LIVE_LABEL_CHARS: usize = 60;

/// The most live entries the heartbeat's `live=` list names before it summarises the rest.
///
/// The label budget bounds ONE entry; this bounds the list. Without it a session with a hundred
/// background children would write a hundred entries every 10 s, which is the same failure the
/// label cap exists to prevent, one level up (`live=` is summarised as `more[N]` past this).
pub const LIVE_ENTRIES_MAX: usize = 8;

/// The longest id the heartbeat echoes.
pub const LIVE_ID_CHARS: usize = 32;

/// The longest kind token the heartbeat echoes.
pub const LIVE_KIND_CHARS: usize = 16;

/// The punctuation a held label may keep. Everything else becomes a word break — see
/// [`held_label`] for why, and for what that deliberately rules out.
///
/// `:` is deliberately NOT here: `scheme://` is the one separator that would let the kept text
/// still read as an address, and a label never needs a colon (`build: the release` reads fine as
/// `build the release`).
const LIVE_LABEL_SAFE: &[char] = &['-', '_', '.', '\'', '(', ')', '!', '?', '+', '&'];

/// One entry of the heartbeat's `live=` list: `<kind>[<id> "<label>"]`.
///
/// **What each field is, and where it comes from.** `kind` is the registry's own vocabulary for
/// the work (`bash` for a background shell, the sub-agent's type for a child, `monitor` for a
/// watch); `id` is the spawn/job id; `label` is the model's short `description` — never the task
/// brief, never the script, never the command line. Callers derive `label` from a description field
/// only ([`crate::tasks::TaskEntry::hold_label`]), which is the real guarantee; this function is the
/// second half of it.
///
/// **What this function rules out by construction.** A `--debug` line is a diagnostic an operator
/// mails or pastes, so it must not become a second, wider channel for the things #661 withheld from
/// the judge line. [`held_label`] therefore keeps only alphanumerics and a short punctuation set:
/// no `/`, `\`, `~` (so no path survives as a path), no `:`-`/`-`-`/` sequence (so no URL does),
/// no `=`, `<`, `>`, `|`, `$`, backtick or quote, and no line break. Everything else becomes a word
/// break, so a label is one parseable `live=` item and can never break the line into several.
///
/// The declared limit: this cannot tell an English word from a bare word that happened to come
/// from a path once its separators are gone (`/etc/passwd` reads `etc passwd`). It removes the
/// *shape* the reader would mistake for a path or an address, and the caller never hands it one to
/// begin with.
#[must_use]
pub fn live_entry(kind: &str, id: &str, label: &str) -> String {
    let kind = token(kind, LIVE_KIND_CHARS).unwrap_or_else(|| "task".to_string());
    let id = token(id, LIVE_ID_CHARS).unwrap_or_else(|| "-".to_string());
    let label = held_label(label);
    if label.is_empty() {
        format!("{kind}[{id}]")
    } else {
        format!("{kind}[{id} \"{label}\"]")
    }
}

/// A bounded, single-token spelling of `raw` (a kind or an id), or `None` when nothing survives.
///
/// Ids and kinds are machine-made, so this is belt-and-braces rather than the main guard: it keeps
/// the line parseable (`live=` items are comma-separated, and the brackets and quote delimit the
/// label) whatever a caller passes. The `max` budget is what keeps a kind a word and an id short.
fn token(raw: &str, max: usize) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(max)
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept)
    }
}

/// The bounded, single-line, path-and-URL-free form of a live entry's label.
///
/// Whitespace and everything outside [`LIVE_LABEL_SAFE`] collapse to one space, leading and
/// trailing spaces are dropped, and the result is cut to at most [`LIVE_LABEL_CHARS`] characters
/// with an ellipsis. A label that is empty after that yields no label at all rather than an empty
/// `""`.
///
/// **The budget covers BOTH the character and the collapsed space before it** (`needed` below).
/// The earlier `taken == LIVE_LABEL_CHARS` test missed the case the supervisor found: with `taken`
/// at 59 and a space pending, the space pushed it to 60 and the character to 61, and the equality
/// never fired again — so a model-written description ran on unbounded. The test is now a `>`
/// against the budget including the separator, and `a_space_on_the_budget_does_not_overflow_it`
/// drives exactly that position.
fn held_label(raw: &str) -> String {
    let mut out = String::new();
    let mut taken = 0usize;
    let mut pending_space = false;
    for c in raw.chars() {
        if c == ' ' || !(c.is_alphanumeric() || LIVE_LABEL_SAFE.contains(&c)) {
            pending_space = !out.is_empty();
            continue;
        }
        let needed = if pending_space { 2 } else { 1 };
        if taken + needed > LIVE_LABEL_CHARS {
            out.push('…');
            break;
        }
        if pending_space {
            out.push(' ');
            taken += 1;
        }
        pending_space = false;
        out.push(c);
        taken += 1;
    }
    out
}

/// Render the hold-loop heartbeat, e.g.
/// `jack-hold: ms=10000 reports=0 tasks=1 prompts=0 monitors=1 live=bash[shell-1 "build the release"],monitor[monitor-1a2b-0 "watch the pipeline"]`.
///
/// The four numbers are the loop's own break condition, in the loop's own order (`turn.rs`'s test:
/// `reports.is_empty() && tasks.running() == 0 && prompts.is_empty() &&
/// monitors.count() == 0`). `live=` names the entries behind the non-zero ones — **both kinds**, a
/// registry task and a live monitor — so a 518 s park says *which* background command or watch held
/// it. Each item is built by [`live_entry`], which is what keeps the list bounded and free of
/// paths, URLs and prompts.
///
/// **The LIST is bounded too** (MR review item 1): the first [`LIVE_ENTRIES_MAX`] entries are
/// named, and the remainder is summarised as `more[N]`. The label budget bounds one entry; a
/// session with a hundred children would otherwise write a hundred bounded entries every 10 s,
/// which is the same unbounded line one level up. The counts on the line are still the true
/// totals, so `more[92]` next to `tasks=100` reads exactly as it should.
#[must_use]
pub fn hold_line(
    elapsed: Duration,
    reports: usize,
    tasks: usize,
    prompts: usize,
    monitors: usize,
    live: &[String],
) -> String {
    let mut line = format!(
        "jack-hold: ms={} reports={reports} tasks={tasks} prompts={prompts} monitors={monitors}",
        elapsed.as_millis()
    );
    if !live.is_empty() {
        line.push_str(" live=");
        let named = live.len().min(LIVE_ENTRIES_MAX);
        line.push_str(&live[..named].join(","));
        if live.len() > named {
            line.push_str(&format!(",more[{}]", live.len() - named));
        }
    }
    line
}

/// Emit the hold-loop heartbeat. See [`hold_line`] for the shape.
///
/// A thin wrapper so the heartbeat's one call site names an emitter rather than reaching for
/// `jack_provider::debug::log` itself — the whole point of this module is that each of the three
/// line shapes has exactly one writer.
///
/// **The caller must check [`enabled`] before it gathers the operands**, not rely on this to skip
/// them: `reports`/`tasks`/`prompts`/`monitors` arrive as numbers, but producing those numbers
/// takes four registry locks and `live` clones every live entry. This gate keeps the `format!` (and
/// the `join`) off a closed log; the locks are the caller's to skip, and `turn.rs` does.
pub fn log_hold(
    elapsed: Duration,
    reports: usize,
    tasks: usize,
    prompts: usize,
    monitors: usize,
    live: &[String],
) {
    write(enabled(), || {
        hold_line(elapsed, reports, tasks, prompts, monitors, live)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_line_names_its_stage_and_a_real_elapsed() {
        // #661: the shape the next failure is read through, pinned. Milliseconds, not seconds, so a
        // sub-second stage is not reported as `0`.
        assert_eq!(
            exit_line("git-scan", Duration::from_millis(51234)),
            "jack-exit: stage=git-scan ms=51234"
        );
        assert_eq!(
            exit_line("memory-commit-done", Duration::ZERO),
            "jack-exit: stage=memory-commit-done ms=0"
        );
        // Every step named in #661 note 34643 that is TIMED must round-trip through the one emitter,
        // so no stage can acquire a bespoke spelling. The three shapes are kept apart on purpose:
        // `run-turn-return` is a total, `memory-commit-start` is a marker, and neither belongs here.
        for stage in [
            "run-with-return",
            "memory-commit-done",
            "session-write",
            "stop-hook",
            "git-scan",
            "result-write",
            "session-end-hook",
            "session-end-write",
            "runtime-shutdown",
            "node-detach",
            "signal-join",
        ] {
            assert_eq!(
                exit_line(stage, Duration::from_millis(1)),
                format!("jack-exit: stage={stage} ms=1")
            );
        }
    }

    #[test]
    fn a_start_marker_carries_no_duration_and_a_total_is_never_spelled_ms() {
        // The two shapes are deliberately not `ms=`. A start marker has no duration to give, and a
        // total must not sit beside a stage cost as if the two answered the same question.
        assert_eq!(
            start_line("memory-commit-start"),
            "jack-exit: stage=memory-commit-start started=1"
        );
        assert!(
            !start_line("memory-commit-start").contains("ms="),
            "a start marker must carry no duration at all"
        );
        // Every TIMED stage on the exit path is bracketed by a start marker, listed here as
        // (start marker, timed stage). Pinned as a set so a rename cannot silently leave a step that
        // is timed but not bracketed — the pair is what makes a kill INSIDE the step legible, and a
        // missing marker degrades that step back to "inferred from an absence".
        //
        // The names are not mechanically `stage + "-start"`: the memory commit emits
        // `memory-commit-start` and closes on `memory-commit-done`, because the step's own name
        // already says what it is, so the list names both halves explicitly.
        for (start, timed) in [
            ("run-with-return-start", "run-with-return"),
            ("memory-commit-start", "memory-commit-done"),
            ("session-write-start", "session-write"),
            // #661 item 5 (note 34806): the held driver is the path the benchmark takes, and its
            // `failed=1` close had no start marker to close — a kill inside the step and a handled
            // error were both invisible. Bracketed now, and pinned here with the `-p` pair above so
            // the two drivers cannot drift apart.
            ("held-session-write-start", "held-session-write"),
            // #661 item 2 (note 34806): the held driver's own steps. Its model run and its
            // background settle had no start marker at all, so a kill inside either one was
            // indistinguishable from a kill between turns; its park had no marker either, so
            // "parked and idle" could not be told from "dead". Pinned as one set with the `-p`
            // pairs above so the two drivers cannot drift apart.
            ("held-run-with-return-start", "held-run-with-return"),
            ("held-settle-start", "held-settle"),
            ("held-stdin-hold-start", "held-stdin-hold"),
            // The two blocking steps the held driver shares with `-p`, added so the pair is not
            // one-sided: `git-scan` runs the same untimed `git` subprocesses and `result-write`
            // is the same unbounded pipe write, and a close with no open would read as a kill.
            ("held-git-scan-start", "held-git-scan"),
            ("held-result-write-start", "held-result-write"),
            ("stop-hook-start", "stop-hook"),
            ("git-scan-start", "git-scan"),
            ("result-write-start", "result-write"),
            ("session-end-hook-start", "session-end-hook"),
            ("session-end-write-start", "session-end-write"),
            ("runtime-shutdown-start", "runtime-shutdown"),
            ("node-detach-start", "node-detach"),
            ("signal-join-start", "signal-join"),
        ] {
            assert_eq!(
                start_line(start),
                format!("jack-exit: stage={start} started=1")
            );
            assert!(
                !start_line(start).contains("ms="),
                "a start marker must carry no duration at all: {start}"
            );
            assert_eq!(
                exit_line(timed, Duration::from_millis(1)),
                format!("jack-exit: stage={timed} ms=1"),
                "the stage a marker brackets must be a timed stage: {timed}"
            );
        }
        assert_eq!(
            total_line("run-turn-return", Duration::from_millis(7341)),
            "jack-exit: stage=run-turn-return total_ms=7341"
        );
        // `total_ms=` contains the substring `ms=`, so assert on the whole token: ` total_ms=` is a
        // different field, and a reader or a grep keyed on `ms=` must not pick a total up as a step.
        assert!(
            !total_line("run-turn-return", Duration::from_millis(7341)).contains(" ms="),
            "a total is never rendered as a stage cost"
        );
    }

    #[test]
    fn a_judge_line_carries_class_outcome_and_ms_and_never_a_url_or_key() {
        // The acceptance for #661 §3: four fields, and NOTHING that could name the endpoint, the
        // model or the credential. Built from the enum, so this is a guarantee about the emitter,
        // not a hope about the caller.
        let line = judge_line(
            "stop-axis",
            EndpointClass::Http,
            JudgeOutcome::TimedOut,
            Duration::from_millis(20000),
        );
        assert_eq!(
            line,
            "jack-judge: site=stop-axis class=http outcome=timed_out ms=20000"
        );
        for forbidden in [
            "http://",
            "https://",
            "8791",
            "9510",
            "127.0.0.1",
            "localhost",
            "sk-",
            "bearer",
            "authorization",
            "token",
            "url",
        ] {
            assert!(
                !line.to_lowercase().contains(forbidden),
                "a judge line must not carry {forbidden:?}: {line}"
            );
        }
        // The class token is the coarse word, never the address it stands for.
        assert!(line.contains("class=http"));
    }

    #[test]
    fn a_reason_token_is_appended_last_and_absent_when_unset() {
        // #278: `outcome=unreachable ms=7` could not say WHY a call failed, so the cause had to be
        // read out of the source. `reason=` is the field that separates "nothing was ever sent"
        // from a refused connection. It is appended AFTER `ms=` so the four #661 fields keep their
        // order and `ms=` is never displaced, and it stays a token — no URL, no message.
        let with_reason = judge_line_reasoned(
            "stop-axis",
            EndpointClass::None,
            JudgeOutcome::Unreachable,
            Duration::from_millis(7),
            Some("no_transport"),
        );
        assert_eq!(
            with_reason,
            "jack-judge: site=stop-axis class=none outcome=unreachable ms=7 reason=no_transport"
        );
        assert!(
            with_reason
                .starts_with("jack-judge: site=stop-axis class=none outcome=unreachable ms=7"),
            "the #661 fields keep their order and position: {with_reason}"
        );
        // Absent means absent: the plain emitter must not grow an empty `reason=` field.
        let without = judge_line(
            "stop-axis",
            EndpointClass::Http,
            JudgeOutcome::Answered,
            Duration::from_millis(12),
        );
        assert!(
            !without.contains("reason="),
            "no reason, no field: {without}"
        );
        assert_eq!(
            without,
            judge_line_reasoned(
                "stop-axis",
                EndpointClass::Http,
                JudgeOutcome::Answered,
                Duration::from_millis(12),
                None,
            )
        );
    }

    #[test]
    fn every_endpoint_class_renders_a_coarse_token_and_never_an_address() {
        // Exactly the vocabulary #661 asked for; no variant may render its own Rust name.
        assert_eq!(EndpointClass::Http.as_str(), "http");
        assert_eq!(EndpointClass::Library.as_str(), "library");
        assert_eq!(EndpointClass::None.as_str(), "none");
        assert_eq!(JudgeOutcome::Answered.as_str(), "answered");
        assert_eq!(JudgeOutcome::TimedOut.as_str(), "timed_out");
        assert_eq!(JudgeOutcome::Unreachable.as_str(), "unreachable");
        assert_eq!(JudgeOutcome::Unusable.as_str(), "unusable");
        assert_eq!(JudgeOutcome::Skipped.as_str(), "skipped");
        for class in [
            EndpointClass::Http,
            EndpointClass::Library,
            EndpointClass::None,
        ] {
            let token = class.as_str();
            assert!(
                token.chars().all(|c| c.is_ascii_lowercase()),
                "the class token must be a coarse lowercase word, not an address: {token}"
            );
            assert!(!token.contains(':') && !token.contains('/'), "{token}");
        }
    }

    #[test]
    fn the_four_outcomes_are_classified_from_the_answer_and_the_elapsed() {
        // A deterministic skip never reaches the transport, so it is its own outcome and is never
        // produced by `classify` — it is reported where the question is declined.
        assert_eq!(JudgeOutcome::Skipped.as_str(), "skipped");
        // An answer is an answer however long it took.
        assert_eq!(
            JudgeOutcome::classify(
                true,
                Duration::from_millis(5),
                Duration::from_millis(20_000)
            ),
            JudgeOutcome::Answered
        );
        assert_eq!(
            JudgeOutcome::classify(
                true,
                Duration::from_millis(19_000),
                Duration::from_millis(20_000)
            ),
            JudgeOutcome::Answered
        );
        // No answer that consumed its whole budget is a timeout — the ~12 s stop check and ~5 s
        // language check the benchmark measured.
        assert_eq!(
            JudgeOutcome::classify(
                false,
                Duration::from_millis(20_000),
                Duration::from_millis(20_000)
            ),
            JudgeOutcome::TimedOut
        );
        assert_eq!(
            JudgeOutcome::classify(
                false,
                Duration::from_millis(20_001),
                Duration::from_millis(20_000)
            ),
            JudgeOutcome::TimedOut
        );
        assert_eq!(
            JudgeOutcome::classify(
                false,
                Duration::from_millis(5_000),
                Duration::from_millis(5_000)
            ),
            JudgeOutcome::TimedOut
        );
        // A failure that returned faster than its budget could not have timed out.
        assert_eq!(
            JudgeOutcome::classify(
                false,
                Duration::from_millis(3),
                Duration::from_millis(20_000)
            ),
            JudgeOutcome::Unreachable
        );
        assert_eq!(
            JudgeOutcome::classify(false, Duration::ZERO, Duration::from_millis(20_000)),
            JudgeOutcome::Unreachable
        );
    }

    #[test]
    fn a_heartbeat_names_the_four_break_conditions_and_the_live_entries() {
        // #661 §2 / MR review item 4: the line has to say WHICH of the four held the loop, and name
        // the entry where it can — by KIND, by id, and by a bounded label, for a registry task and
        // for a live monitor alike. The order is the loop's own break-test order.
        let line = hold_line(
            Duration::from_millis(10_000),
            0,
            1,
            0,
            2,
            &[
                live_entry("bash", "shell-1", "build the release"),
                live_entry("monitor", "monitor-1a2b-0", "watch the pipeline"),
            ],
        );
        assert_eq!(
            line,
            "jack-hold: ms=10000 reports=0 tasks=1 prompts=0 monitors=2 \
             live=bash[shell-1 \"build the release\"],monitor[monitor-1a2b-0 \"watch the pipeline\"]"
        );
        // A quiet tick still reports all four zeros (an honest zero, never an omitted field).
        assert_eq!(
            hold_line(Duration::from_millis(10_000), 0, 0, 0, 0, &[]),
            "jack-hold: ms=10000 reports=0 tasks=0 prompts=0 monitors=0"
        );
        // A held report and a held prompt are named too — the two conditions that are a count of
        // entries rather than a registry.
        assert_eq!(
            hold_line(
                Duration::from_millis(20_000),
                1,
                0,
                3,
                1,
                &[String::from("reports[1]")],
            ),
            "jack-hold: ms=20000 reports=1 tasks=0 prompts=3 monitors=1 live=reports[1]"
        );
    }

    #[test]
    fn a_live_entry_carries_a_kind_an_id_and_a_bounded_label() {
        // MR review item 4, the shape itself: kind, id, then the label in quotes. The kind is what
        // tells a task from a monitor, so the reader is not left guessing which of the four
        // break conditions an entry belongs to.
        assert_eq!(
            live_entry("bash", "shell-2", "tail the deploy log"),
            "bash[shell-2 \"tail the deploy log\"]"
        );
        assert_eq!(
            live_entry("monitor", "monitor-7f3a-1", "watch the pipeline"),
            "monitor[monitor-7f3a-1 \"watch the pipeline\"]"
        );
        // An entry with no usable label is still attributable — by kind and id, with no empty `""`.
        assert_eq!(live_entry("bash", "shell-2", "   "), "bash[shell-2]");
        assert_eq!(live_entry("bash", "shell-2", "///"), "bash[shell-2]");
        // A label is cut to the budget, so one long description cannot fill the line.
        let long = "a".repeat(LIVE_LABEL_CHARS + 40);
        let cut = live_entry("bash", "shell-2", &long);
        assert!(
            cut.chars().count() <= LIVE_KIND_CHARS + LIVE_ID_CHARS + LIVE_LABEL_CHARS + 8,
            "the label is bounded: {cut}"
        );
        assert!(cut.ends_with("…\"]"), "a cut label says it was cut: {cut}");
    }

    #[test]
    fn a_live_entry_can_never_carry_a_path_a_url_or_a_second_line() {
        // The whole point of the sanitising half: this line is pasted into reports, so it must not
        // become a wider channel than the judge line for the shapes #661 withheld. A path loses its
        // separators, a URL loses its scheme punctuation, and a multi-line label stays one line.
        // The fixture deliberately avoids a real-looking home directory: the publish gate's CLASS
        // scan treats `/home/<name>/` as an internal-class value and would RED the whole tree for a
        // test string, which is a cost this row does not need to pay — any multi-segment path
        // exercises the same sanitising.
        let path = live_entry(
            "bash",
            "shell-2",
            "cat /etc/passwd and /srv/app/keys/id_rsa",
        );
        assert!(!path.contains('/'), "no path separator survives: {path}");
        assert!(!path.contains('\\'), "no Windows path separator: {path}");

        let url = live_entry("bash", "shell-2", "curl https://user:pw@internal.example/x");
        for forbidden in [':', '/', '@', '='] {
            assert!(
                !url.contains(forbidden),
                "a URL's `{forbidden}` must not survive: {url}"
            );
        }

        let multiline = live_entry("monitor", "m-1", "first line\nsecond line\rthird\tfourth");
        assert!(
            !multiline.contains('\n') && !multiline.contains('\r') && !multiline.contains('\t'),
            "a multi-line label stays one line: {multiline:?}"
        );
        assert!(multiline.contains("first line second line"), "{multiline}");

        // Metadata is sanitised too, so a caller cannot smuggle a separator into the line through
        // a kind or an id and split one `live=` item into two.
        assert_eq!(
            live_entry("ba,sh", "shell,1", "ok"),
            "bash[shell1 \"ok\"]",
            "a comma cannot reach the list separator"
        );
        // An id or kind that is ALL punctuation degrades to a readable placeholder, never to an
        // empty bracket pair.
        assert_eq!(live_entry("", "", "ok"), "task[- \"ok\"]");
    }

    #[test]
    fn a_space_on_the_budget_does_not_overflow_it() {
        // MR review item 1 (note 34806), the exact position the supervisor found: with `taken` one
        // short of the budget and a space pending, the old `taken == LIVE_LABEL_CHARS` test did not
        // fire — the space pushed the count to the budget and the letter to one PAST it, and the
        // equality never fired again. So a model-written description could run on for ever.
        //
        // Build a label whose last word starts with the budget already spent: N single-letter words
        // give N letters plus N-1 spaces, then one more word that needs a space AND a letter.
        let words: Vec<&str> = vec!["a"; LIVE_LABEL_CHARS];
        let long = words.join(" ");
        let label = held_label(&long);
        assert!(
            label.chars().count() <= LIVE_LABEL_CHARS + 1,
            "the budget holds even at the space-then-letter boundary: {} chars: {label}",
            label.chars().count()
        );
        assert!(
            label.ends_with('…'),
            "an over-budget label is cut, and says so"
        );
        // The same input through the public entry point respects the same bound.
        let entry = live_entry("bash", "shell-2", &long);
        let body = entry
            .split_once('"')
            .map(|(_, rest)| rest.trim_end_matches("\"]").to_string())
            .unwrap_or_default();
        assert!(
            body.chars().count() <= LIVE_LABEL_CHARS + 1,
            "a live entry's label is bounded at the boundary too: {entry}"
        );
    }

    #[test]
    fn the_live_list_is_bounded_and_summarises_the_remainder() {
        // MR review item 1: the label budget bounds ONE entry; the list needs its own bound, or a
        // session with a hundred children writes a hundred entries every 10 s.
        let many: Vec<String> = (0..LIVE_ENTRIES_MAX + 3)
            .map(|i| live_entry("bash", &format!("shell-{i}"), "work"))
            .collect();
        let line = hold_line(Duration::from_millis(10_000), 0, many.len(), 0, 0, &many);
        // The counts stay true totals, so `more[3]` beside `tasks=11` still adds up.
        assert!(line.contains("tasks=11"), "{line}");
        assert!(
            line.contains(&format!("shell-{}", LIVE_ENTRIES_MAX - 1)),
            "{line}"
        );
        // The first entry past the bound is NOT named; the remainder is one short summary.
        assert!(
            !line.contains(&format!("shell-{LIVE_ENTRIES_MAX}\"")),
            "the list stops at the bound: {line}"
        );
        assert!(
            line.ends_with("more[3]"),
            "the remainder is summarised: {line}"
        );
        // Exactly at the bound there is nothing to summarise — no trailing `more[0]`.
        let exact = &many[..LIVE_ENTRIES_MAX];
        let line = hold_line(Duration::from_millis(10_000), 0, exact.len(), 0, 0, exact);
        assert!(
            !line.contains("more["),
            "no empty summary at the bound: {line}"
        );
    }

    #[test]
    fn a_failed_stage_closes_its_start_marker_with_its_own_token() {
        // MR review item 5 (note 34806): `session-write-start` had no closing line on its error
        // return, so a handled session-write failure and a process killed inside the step left the
        // SAME trace — a start marker and nothing after it. Three endings must be distinguishable.
        assert_eq!(
            failed_line("session-write", Duration::from_millis(12)),
            "jack-exit: stage=session-write failed=1 ms=12"
        );
        // A failure is still a measurement: it carries the real elapsed, never a zero stand-in.
        assert!(failed_line("session-write", Duration::from_millis(12)).contains(" ms=12"));
        // The token is what separates "returned an error" from "closed normally" and from "never
        // closed". Assert the three shapes differ at the field that carries that meaning.
        let ok = exit_line("session-write", Duration::from_millis(12));
        let failed = failed_line("session-write", Duration::from_millis(12));
        let started = start_line("session-write-start");
        assert!(failed.contains(" failed=1 "), "{failed}");
        assert!(
            !ok.contains("failed="),
            "a clean close is not a failure: {ok}"
        );
        assert!(ok.contains("stage=session-write ms=12"), "{ok}");
        assert!(
            !started.contains("failed="),
            "a start marker says nothing about the ending it will have: {started}"
        );
        assert_ne!(ok, failed);
        assert_ne!(failed, started);
        // The stage name is the same one its start marker brackets, so a reader can pair them.
        assert!(failed.contains("stage=session-write "), "{failed}");
        assert!(started.contains("stage=session-write-start "), "{started}");
    }

    #[test]
    fn a_closed_log_never_formats_the_line_at_all() {
        // MR review item 5: `debug::log` discards the string, but the `format!` that made it has
        // already run — and for the heartbeat, so have four registry locks. The gate must therefore
        // sit BEFORE the format, not inside `debug::log`.
        //
        // Both arms are driven through `write`, the one gate every emitter in this module uses, so
        // this is a test of the shared path rather than of one call site. It is deliberately not a
        // `debug::enabled()` test: that registry is process-wide and first-wins, shared with every
        // other test in this binary, so asserting on it here would make this test's result depend
        // on which test installed a sink first.
        let mut built = 0usize;

        // The closed arm: the builder must NOT run. A `format!` here would be the exact cost the
        // review asked us to remove, so counting the calls is counting the work.
        let wrote = write(false, || {
            built += 1;
            exit_line("git-scan", Duration::from_millis(5))
        });
        assert!(!wrote, "a closed log reports that it wrote nothing");
        assert_eq!(built, 0, "a closed log must never build the line");

        // The open arm: it builds exactly once and reports the write. (No sink is installed here,
        // so the line is dropped by jack-provider — this asserts the gate, not the sink.)
        let wrote = write(true, || {
            built += 1;
            start_line("git-scan-start")
        });
        assert!(wrote, "an open log reports that it logged");
        assert_eq!(built, 1, "an open log builds the line exactly once");
    }
}
