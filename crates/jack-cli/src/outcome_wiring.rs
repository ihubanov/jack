//! #695 part B: send SAGE the outcome of each choice the run actually RESOLVED.
//!
//! Part A landed two halves that met nowhere: `jack_sage::outcome::attribute` turned a
//! [`ChoiceResolution`] into one verdict per recalled memory, and
//! `HttpSageTransport::report_memory_outcome` knew how to POST it — but neither had a production
//! caller, so the node's ranking never received a single observation. This module is that caller.
//!
//! ## What is assembled, and from where
//!
//! Every field of a [`ChoiceResolution`] is something the run already recorded, so nothing here
//! infers a fact the harness does not hold:
//!
//! * `lessons` — the record's `matched` list (one entry per recalled lesson), with the effect each
//!   directive had, read off the record's own `removed`, `directives` and `dropped` lists;
//! * `pick` / `picked_by` — the record's `pick` and `source` (its `PickSource`, mirrored into
//!   `jack-sage`'s `PickedBy` because that crate deliberately does not depend on `jack-graph`);
//! * `progressed` — **only** the folded `choice_outcome` witness for that `seq`.
//!
//! `progressed` is the reason this runs after the fact rather than at the choice: the witness is
//! resolved by what the NEXT calls did, so it exists only once the run has moved on. A `seq` with no
//! witness is therefore *not known yet* — "never found out" — and is skipped rather than being
//! reported as a failure nobody observed. That distinction is the whole point of the `Option`
//! returned by `Graph::choice_outcome`.
//!
//! ## Which rule turns a resolution into verdicts (#695)
//!
//! [`CreditMode`], read ONCE per batch from [`jack_sage::outcome::credit_mode`]
//! (`JACK_SAGE_OUTCOME_CREDIT`, default `attempt`). The mode is resolved here and passed down to
//! [`attribute_in`] rather than letting each call read the environment, so one run cannot send half
//! its reports under one rule and half under another if the environment were changed mid-run, and so
//! the decision is visible at the one place that assembles the batch.
//!
//! The verdicts themselves are NOT decided here: this module only mirrors the record's vocabulary
//! into `jack-sage`'s types and hands them over. What each act is worth — the part #695 measured
//! wrong — stays in `outcome.rs`, where both modes live next to the evidence for the default.
//!
//! ## Ranking stays OFF here
//!
//! The recovery tier (`CodeKnown`) does not turn ranking on; it only accumulates outcome data. The
//! send is gated by [`jack_sage::outcome::outcome_ranking_enabled`] (default off), so a launch that
//! did not opt in sends nothing and behaves exactly as before — in **either** credit mode.

use std::time::Instant;

use crate::outcome_tally::{OutcomeTally, ReportVerdict};
use jack_graph::choice::{ChoiceRecord, CodePick, DirectiveVerb, PickSource};
use jack_sage::outcome::{
    attribute_in, ChoiceResolution, CreditMode, DirectiveEffect, ObeyedLesson, OutcomeLedger,
    PickedBy, Report,
};

/// Whether a recall label is Jack's own local lesson id rather than a SAGE memory id.
///
/// The reasoning agent's file-backed lesson store names its lessons `l0`, `l1`, ... (see
/// `jack_core::reasoning`). Those are not memories the node can rank: POSTing one to
/// `/v1/memory/l0/outcome` is what produced 20/20 404s in #369. A report for such a label is
/// skipped rather than sent, and counted in the tally's `skipped_no_memory_id`.
#[must_use]
fn is_local_only_lesson_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('l') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
}

/// What one lesson's directive DID at this choice, and the option it named.
///
/// The record keeps these facts in three separate lists and the lesson id is the only join key, so
/// the lookup order is the precedence: a removal is the strongest fact (the option left the table),
/// then a refused directive, then a directive that stood.
///
/// An `AVOID` that stood without removing anything is [`DirectiveEffect::Stood`], not `Removed`: the
/// last remaining option is never removed (§4/§7.4.2), and a PART is ranked later rather than
/// dropped, so "issued and survived" is a real state that must not be read as a removal.
fn effect_of(record: &ChoiceRecord, lesson_id: &str) -> (DirectiveEffect, Option<String>) {
    if let Some(removal) = record
        .removed
        .iter()
        .find(|removal| removal.lesson_id == lesson_id)
    {
        return (DirectiveEffect::Removed, Some(removal.label.clone()));
    }
    if let Some(dropped) = record
        .dropped
        .iter()
        .find(|dropped| dropped.directive.lesson_id == lesson_id)
    {
        return (
            DirectiveEffect::Silent,
            Some(dropped.directive.label.clone()),
        );
    }
    if let Some(directive) = record
        .directives
        .iter()
        .find(|directive| directive.lesson_id == lesson_id)
    {
        let effect = match directive.verb {
            DirectiveVerb::Prefer => DirectiveEffect::Preferred,
            DirectiveVerb::Avoid => DirectiveEffect::Stood,
        };
        return (effect, Some(directive.label.clone()));
    }
    (DirectiveEffect::Silent, None)
}

/// Mirror the record's `PickSource` into `jack-sage`'s `PickedBy`.
///
/// The two crates are deliberately unrelated (`jack-sage` does not depend on `jack-graph`), so this
/// is where the vocabulary is translated. Two cases need care:
///
/// * a **forced single-option** step has no `PickedBy` mirror at all. Neither code variant is true
///   (nothing was proved, nothing was removed), and crediting a lesson for a step the agent had no
///   freedom to take is exactly the defect #695 removed — so it maps to the "no lesson decided"
///   arm, which cannot credit anyone and cannot blame a removal either;
/// * a record with **no source** did not decide by any rule, so the same arm applies.
///
/// Only [`CreditMode::Choice`] reads this at all; [`CreditMode::Attempt`] makes no claim about which
/// lesson decided the pick, so its verdicts do not change with this field.
fn picked_by(source: Option<PickSource>) -> PickedBy {
    match source {
        Some(PickSource::DecisionCall) => PickedBy::DecisionCall,
        Some(PickSource::Code(CodePick::Completed)) => PickedBy::CodeCompleted,
        Some(PickSource::Code(CodePick::LastRemaining)) => PickedBy::CodeLastRemaining,
        Some(PickSource::Code(CodePick::OnlyOption)) | Some(PickSource::DomainDefault) | None => {
            PickedBy::DomainDefault
        }
        // #752 candidate 3: an exploratory pick was forced by CODE because NO kind on the table had
        // evidence yet. No lesson caused it — that the set said nothing about the kind is exactly
        // why it was forced — so it takes the same "no lesson decided" arm as a forced
        // single-option step: crediting a directive here would bill a PREFER that does not exist,
        // and blaming a removal would fault the AVOID that made the exploration worth doing.
        Some(PickSource::Code(CodePick::Explore)) => PickedBy::DomainDefault,
    }
}

/// Build the resolution for one choice, given the witness that was folded for it.
///
/// The matched list is de-duplicated by lesson id, preserving first-seen order. That is not tidiness:
/// the matcher selects a lesson **per option**, so one lesson can appear twice on the same record,
/// and [`attribute_in`] reads two claimants on the same pick as "not attributable to one directive"
/// and reports everyone `unused`. De-duplicating is what keeps a single lesson's genuine claim single
/// — which matters under [`CreditMode::Choice`] — and it is also what stops one lesson being
/// reported twice under [`CreditMode::Attempt`], where every recalled lesson gets exactly one
/// verdict.
#[must_use]
pub(crate) fn resolution_from_record(record: &ChoiceRecord, progressed: bool) -> ChoiceResolution {
    let mut seen: Vec<&str> = Vec::new();
    let mut lessons: Vec<ObeyedLesson> = Vec::new();
    for matched in &record.matched {
        // #369: a local file-store label (`l0`, `l3`, ...) is not a memory the node can rank;
        // sending it produced 20/20 404s. The tally counts the skip so the silence is visible.
        if is_local_only_lesson_id(&matched.lesson_id) {
            continue;
        }
        if seen.contains(&matched.lesson_id.as_str()) {
            continue;
        }
        seen.push(&matched.lesson_id);
        let (effect, names) = effect_of(record, &matched.lesson_id);
        lessons.push(ObeyedLesson {
            memory_id: matched.lesson_id.clone(),
            effect,
            names,
        });
    }
    // An abstained record may still carry a pick, but the record's own documentation says it is
    // informational only — never acted on. Reporting it as the option taken would attribute an
    // abstention's consequences to whichever lesson argued for that label.
    let pick = if record.abstained {
        None
    } else {
        record.pick.clone()
    };
    ChoiceResolution {
        lessons,
        pick,
        picked_by: picked_by(record.source),
        progressed,
    }
}

/// One verdict per recalled memory, for every choice this run resolved, under `mode`.
///
/// An unresolved `seq` is skipped entirely: the witness is absent, so no claim about progress can be
/// made, and reporting the absence as `false` would charge `hurt` to a lesson for a failure that was
/// never observed.
///
/// `mode` is a parameter rather than an environment read, so a unit test can prove both modes in one
/// process without mutating it.
#[must_use]
pub(crate) fn reports_for(graph: &jack_graph::Graph, mode: CreditMode) -> (Vec<Report>, u64) {
    let mut reports = Vec::new();
    let mut skipped_no_memory_id = 0u64;
    for record in graph.choices() {
        let Some(progressed) = graph.choice_outcome(record.seq) else {
            continue;
        };
        // Count local-only matched lessons once per record, matching the de-duplication in
        // `resolution_from_record`, so a lesson recalled for two options is one skip.
        let mut skipped_seen: Vec<&str> = Vec::new();
        for matched in &record.matched {
            if is_local_only_lesson_id(&matched.lesson_id)
                && !skipped_seen.contains(&matched.lesson_id.as_str())
            {
                skipped_seen.push(&matched.lesson_id);
                skipped_no_memory_id += 1;
            }
        }
        reports.extend(attribute_in(
            mode,
            &resolution_from_record(record, progressed),
        ));
    }
    (reports, skipped_no_memory_id)
}

/// Send every report the node's budget allows, best-effort, after a run has finished.
///
/// Never fails and never stalls the turn over an outcome: a refusal, a `429` and an unreachable node
/// are all values here, logged and moved past. The node's own limits are honoured through
/// [`OutcomeLedger`] rather than re-implemented — the 10 s interval and the per-kind aggregation cap.
///
/// Returns the accepted/refused/skipped tally, which is what the real-binary test counts and the
/// `jack vitals` row reads.
pub(crate) fn report_resolved_choices(
    path: &std::path::Path,
    surface: &crate::sage::SageSurface,
    config_home: &std::path::Path,
) -> OutcomeTally {
    let mut tally = OutcomeTally::default();
    if !jack_sage::outcome::outcome_ranking_enabled() {
        return tally;
    }
    // Resolved once, before any replay: the whole batch is judged by one rule (§695).
    let mode = jack_sage::outcome::credit_mode();
    let graph = match jack_graph::Journal::new(path).replay() {
        Ok(graph) => graph,
        Err(err) => {
            jack_provider::debug::log(&format!(
                "#695: could not replay {} for outcome reports: {err}",
                path.display()
            ));
            return tally;
        }
    };
    let (reports, skipped_no_memory_id) = reports_for(&graph, mode);
    tally.skipped_no_memory_id = skipped_no_memory_id;
    let mut ledger = OutcomeLedger::new();
    for report in reports {
        let Some(admitted) = ledger.admit(&report.memory_id, report.outcome, Instant::now()) else {
            continue;
        };
        match surface.report_outcome(&admitted.memory_id, admitted.outcome) {
            Some(Ok(answer)) => {
                let verdict = ReportVerdict::from_report_text(&answer);
                tally.record(verdict);
                jack_provider::debug::log(&format!(
                    "#695: outcome ({} credit) {} for {} -> {} ({answer})",
                    mode.as_str(),
                    admitted.outcome.as_str(),
                    admitted.memory_id,
                    verdict.as_str(),
                ));
            }
            Some(Err(err)) => {
                tally.record(ReportVerdict::TransportError);
                jack_provider::debug::log(&format!(
                    "#695: outcome ({} credit) {} for {} failed: {err}",
                    mode.as_str(),
                    admitted.outcome.as_str(),
                    admitted.memory_id
                ));
            }
            // No live node on this surface: nothing to send to, and nothing to retry.
            None => break,
        }
    }
    tally.write_to(&crate::outcome_tally::vitals_path(config_home));
    tally
}
