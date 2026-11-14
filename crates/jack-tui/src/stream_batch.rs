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
//!
//! Reasoning gets the same treatment (**T-24**): a burst of [`UiEvent::ThinkingDelta`]s is merged per
//! turn exactly like answer text. Both streams grow the same block one chunk at a time, so batching
//! only the answer left the thinking path paying one full re-render per reasoning chunk.

use crate::{TurnId, UiEvent};

/// Which stream a delta run belongs to, and the turn it is for.
///
/// Answer text and reasoning grow *different* blocks, so they are separate runs even within one
/// turn: merging a thinking chunk into answer text would splice reasoning into the answer. Runs of
/// the two kinds flush each other, which keeps their interleaving — and therefore the order the
/// renderer sees — exactly as the provider emitted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Answer(TurnId),
    Thinking(TurnId),
}

/// Push the pending run, if any, as the single event it stands for.
fn flush(out: &mut Vec<UiEvent>, pending: &mut Option<(Tag, String)>) {
    if let Some((tag, text)) = pending.take() {
        out.push(match tag {
            Tag::Answer(turn) => UiEvent::AssistantTextDelta { turn, text },
            Tag::Thinking(turn) => UiEvent::ThinkingDelta { turn, text },
        });
    }
}

/// Merge consecutive same-stream deltas for the same turn into one.
///
/// Order is preserved. Every non-delta event passes through untouched AND flushes the current run, so
/// a tool call, an assistant-text-done or a notice that lands between deltas is never reordered
/// across them; a delta whose stream or turn differs also flushes (text from two turns — or a
/// thinking chunk and an answer chunk — never merges). A run of a single delta, the slow-stream case,
/// is returned unchanged.
#[must_use]
pub fn coalesce_stream_events(events: Vec<UiEvent>) -> Vec<UiEvent> {
    let mut out: Vec<UiEvent> = Vec::with_capacity(events.len());
    let mut pending: Option<(Tag, String)> = None;
    for ev in events {
        let (tag, text) = match ev {
            UiEvent::AssistantTextDelta { turn, text } => (Tag::Answer(turn), text),
            UiEvent::ThinkingDelta { turn, text } => (Tag::Thinking(turn), text),
            other => {
                flush(&mut out, &mut pending);
                out.push(other);
                continue;
            }
        };
        match &mut pending {
            Some((cur, buf)) if *cur == tag => buf.push_str(&text),
            Some(_) => {
                flush(&mut out, &mut pending);
                pending = Some((tag, text));
            }
            None => pending = Some((tag, text)),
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
        let out =
            coalesce_stream_events(vec![delta(1, "Hel"), delta(1, "lo, "), delta(1, "world")]);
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
        let out = coalesce_stream_events(vec![delta(1, "before"), done(1), delta(1, "after")]);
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

    fn think(turn: TurnId, text: &str) -> UiEvent {
        UiEvent::ThinkingDelta {
            turn,
            text: text.to_string(),
        }
    }

    /// The concatenated text of every thinking delta in `evs`, in order.
    fn thoughts(evs: &[UiEvent]) -> Vec<(TurnId, String)> {
        evs.iter()
            .filter_map(|e| match e {
                UiEvent::ThinkingDelta { turn, text } => Some((*turn, text.clone())),
                _ => None,
            })
            .collect()
    }

    /// T-24: reasoning coalesces exactly like answer text — a burst is one state update, not N.
    #[test]
    fn a_burst_of_thinking_deltas_for_one_turn_becomes_a_single_delta() {
        let out = coalesce_stream_events(vec![
            think(1, "Let me "),
            think(1, "check the "),
            think(1, "file."),
        ]);
        assert_eq!(out.len(), 1, "the whole burst is one state update: {out:?}");
        assert_eq!(thoughts(&out), vec![(1, "Let me check the file.".to_string())]);
        assert!(deltas(&out).is_empty(), "no answer text was invented");
    }

    /// A thinking burst merges; the answer that follows it does NOT merge into it. Reasoning and the
    /// answer are different blocks, so splicing them would put reasoning inside the answer.
    #[test]
    fn thinking_and_answer_never_merge_into_one_delta() {
        let out = coalesce_stream_events(vec![
            think(1, "reasoning"),
            delta(1, "answer"),
        ]);
        assert_eq!(out.len(), 2, "two streams stay two events: {out:?}");
        assert_eq!(thoughts(&out), vec![(1, "reasoning".to_string())]);
        assert_eq!(deltas(&out), vec![(1, "answer".to_string())]);
        // Order is preserved: the reasoning block comes first, as the provider emitted it.
        assert!(matches!(out[0], UiEvent::ThinkingDelta { .. }));
        assert!(matches!(out[1], UiEvent::AssistantTextDelta { .. }));
    }

    /// Two turns' reasoning never merges, the same rule the answer path keeps.
    #[test]
    fn thinking_of_different_turns_never_merges() {
        let out = coalesce_stream_events(vec![think(1, "a"), think(2, "b")]);
        assert_eq!(
            thoughts(&out),
            vec![(1, "a".to_string()), (2, "b".to_string())],
            "two turns stay two deltas: {out:?}"
        );
    }

    /// Two reasoning bursts separated by a non-delta event stay two events, so the event between
    /// them is not reordered across the merged text.
    #[test]
    fn a_thinking_burst_either_side_of_an_event_is_not_merged_across_it() {
        let out = coalesce_stream_events(vec![
            think(2, "x"),
            think(2, "y"),
            UiEvent::ThinkingDone { turn: 2 },
            think(2, "z"),
            think(2, "w"),
        ]);
        assert_eq!(
            thoughts(&out),
            vec![(2, "xy".to_string()), (2, "zw".to_string())]
        );
        assert!(
            out.iter()
                .any(|e| matches!(e, UiEvent::ThinkingDone { turn: 2 })),
            "the separating event survives: {out:?}"
        );
    }
}
