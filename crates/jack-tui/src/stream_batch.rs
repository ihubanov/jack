//! T-19 — coalesce rapid streamed deltas into ONE renderer state update (spec §4.2, §13.4).
//!
//! The interactive turn loop drains the per-turn [`UiEvent`] channel and hands each event to the
//! renderer. A fast provider can queue a burst of [`UiEvent::AssistantTextDelta`]s between two
//! drains; emitting each one re-renders the whole streaming block, so N deltas cost N redraws of
//! the *same* growing tail. [`coalesce_stream_events`] merges each **run** of consecutive deltas for
//! the same turn into a single delta, so the renderer performs one state update per burst.
//!
//! The "short window" is the burst already sitting on the channel when the loop drains it — whatever
//! arrived during the previous render. This adds NO latency to a slow stream: a provider that yields
//! one delta at a time (the 300 ms scripted stream in `tui_pty.rs::gate24`) still gets one update per
//! delta, because nothing else is ever queued behind it.

use crate::{TurnId, UiEvent};

/// Push the pending delta run, if any, as a single [`UiEvent::AssistantTextDelta`].
fn flush(out: &mut Vec<UiEvent>, pending: &mut Option<(TurnId, String)>) {
    if let Some((turn, text)) = pending.take() {
        out.push(UiEvent::AssistantTextDelta { turn, text });
    }
}

/// Merge consecutive [`UiEvent::AssistantTextDelta`]s for the same turn into one.
///
/// Order is preserved. Every non-delta event passes through untouched AND flushes the current run, so
/// a tool call, an assistant-text-done or a notice that lands between deltas is never reordered
/// across them; a delta whose turn differs also flushes (text from two turns never merges). A run of
/// a single delta — the slow-stream case — is returned unchanged.
#[must_use]
pub fn coalesce_stream_events(events: Vec<UiEvent>) -> Vec<UiEvent> {
    let mut out: Vec<UiEvent> = Vec::with_capacity(events.len());
    let mut pending: Option<(TurnId, String)> = None;
    for ev in events {
        match ev {
            UiEvent::AssistantTextDelta { turn, text } => match &mut pending {
                Some((t, buf)) if *t == turn => buf.push_str(&text),
                Some(_) => {
                    flush(&mut out, &mut pending);
                    pending = Some((turn, text));
                }
                None => pending = Some((turn, text)),
            },
            other => {
                flush(&mut out, &mut pending);
                out.push(other);
            }
        }
    }
    flush(&mut out, &mut pending);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(turn: TurnId, text: &str) -> UiEvent {
        UiEvent::AssistantTextDelta {
            turn,
            text: text.to_string(),
        }
    }

    fn done(turn: TurnId) -> UiEvent {
        UiEvent::AssistantTextDone { turn }
    }

    /// The concatenated text of every delta in `evs`, in order.
    fn deltas(evs: &[UiEvent]) -> Vec<(TurnId, String)> {
        evs.iter()
            .filter_map(|e| match e {
                UiEvent::AssistantTextDelta { turn, text } => Some((*turn, text.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_burst_of_deltas_for_one_turn_becomes_a_single_delta() {
        let out = coalesce_stream_events(vec![
            delta(1, "Hel"),
            delta(1, "lo, "),
            delta(1, "world"),
        ]);
        assert_eq!(out.len(), 1, "the whole burst is one state update: {out:?}");
        assert_eq!(deltas(&out), vec![(1, "Hello, world".to_string())]);
    }

    #[test]
    fn a_single_delta_is_returned_unchanged() {
        let out = coalesce_stream_events(vec![delta(1, "solo")]);
        assert_eq!(out.len(), 1);
        assert_eq!(deltas(&out), vec![(1, "solo".to_string())]);
    }

    #[test]
    fn deltas_of_different_turns_never_merge() {
        let out = coalesce_stream_events(vec![delta(1, "a"), delta(2, "b")]);
        assert_eq!(
            deltas(&out),
            vec![(1, "a".to_string()), (2, "b".to_string())],
            "two turns stay two deltas: {out:?}"
        );
    }

    #[test]
    fn a_non_delta_event_between_deltas_flushes_and_keeps_order() {
        let out = coalesce_stream_events(vec![
            delta(1, "before"),
            done(1),
            delta(1, "after"),
        ]);
        // The middle event survives, and it separates the two runs.
        assert_eq!(out.len(), 3);
        assert!(matches!(out[0], UiEvent::AssistantTextDelta { .. }));
        assert!(matches!(out[1], UiEvent::AssistantTextDone { .. }));
        assert!(matches!(out[2], UiEvent::AssistantTextDelta { .. }));
        assert_eq!(
            deltas(&out),
            vec![(1, "before".to_string()), (1, "after".to_string())],
            "an event between deltas must flush, not be merged across"
        );
    }

    #[test]
    fn a_later_burst_for_the_same_turn_is_not_merged_across_the_gap() {
        // Two bursts of the same turn, separated by a tool-call-ish event, stay two deltas.
        let out = coalesce_stream_events(vec![
            delta(3, "x"),
            delta(3, "y"),
            done(3),
            delta(3, "z"),
            delta(3, "w"),
        ]);
        assert_eq!(
            deltas(&out),
            vec![(3, "xy".to_string()), (3, "zw".to_string())]
        );
    }

    #[test]
    fn non_delta_events_pass_through_untouched() {
        let out = coalesce_stream_events(vec![done(1), done(2)]);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0], UiEvent::AssistantTextDone { turn: 1 }));
        assert!(matches!(out[1], UiEvent::AssistantTextDone { turn: 2 }));
    }

    #[test]
    fn empty_input_is_empty_output() {
        assert!(coalesce_stream_events(vec![]).is_empty());
    }
}
