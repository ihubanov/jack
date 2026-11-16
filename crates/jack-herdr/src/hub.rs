//! The **sequence / replay** core (spec §6).
//!
//! `seq` is **monotonic and gapless per connection** — it is what makes reconnect-and-replay
//! work. A client's `hello.from_seq` requests replay of `seq > from_seq` then live; `ready.seq` is
//! the **high-water mark** and must **not** advance a client's replay cursor.
//!
//! This is the in-memory bookkeeping the AF_UNIX server (a follow-up slice of #87) fans out from:
//! a bounded buffer of the seq'd frames, the high-water mark, and the replay window for a given
//! `from_seq`. It is deliberately transport-free so it is testable without a socket.
//!
//! ## Observed (§6, `herdr/agent-stream-hitl.log`)
//!
//! `from_seq=0` → replayed `seq 1..8`; `from_seq=6` → replayed only `seq 7,8`.

use crate::AgentFrame;
use std::collections::VecDeque;

/// The sequence number a frame carries — **only** the seq'd variants (spec §5/§7).
///
/// `ready`, `participants`, `pong`, `error`, and `bye` are **not seq'd** and therefore never
/// buffered or replayed.
///
/// `pong` belongs in that non-seq'd arm and **only** there: a pong is per-connection, so making it
/// seq'd would both assign it a number and push it into the replay window, where another
/// subscriber's catch-up would receive an acknowledgement it never asked for (#178).
#[must_use]
pub fn frame_seq(frame: &AgentFrame) -> Option<u64> {
    match frame {
        AgentFrame::Frame { seq, .. }
        | AgentFrame::PermissionRequest { seq, .. }
        | AgentFrame::PermissionResolved { seq, .. }
        | AgentFrame::QuestionRequest { seq, .. }
        | AgentFrame::QuestionResolved { seq, .. } => Some(*seq),
        AgentFrame::Ready { .. }
        | AgentFrame::Participants { .. }
        | AgentFrame::Pong
        | AgentFrame::Error { .. }
        | AgentFrame::Bye { .. } => None,
    }
}

/// A bounded buffer of seq'd frames, for replay (§6).
///
/// The server records each outgoing seq'd frame here; a client's `from_seq` selects the window.
/// Bounded so a long session does not grow without limit (the oldest frames evict first).
#[derive(Debug)]
pub struct Hub {
    frames: VecDeque<AgentFrame>,
    capacity: usize,
}

impl Hub {
    /// A hub retaining at most `capacity` seq'd frames.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// Record an outgoing frame. Only **seq'd** frames are buffered; others (`ready`, `bye`, …)
    /// are ignored here (they are sent live but never replayed).
    pub fn record(&mut self, frame: AgentFrame) {
        if frame_seq(&frame).is_none() {
            return;
        }
        if self.frames.len() >= self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    /// The **high-water mark** — the greatest buffered `seq`, or `0` if none. This is what a
    /// `ready.seq` reports (§6); it is **not** a replay cursor.
    #[must_use]
    pub fn high_water(&self) -> u64 {
        self.frames.iter().filter_map(frame_seq).max().unwrap_or(0)
    }

    /// The frames a client asking for `from_seq` should receive on replay: every buffered seq'd
    /// frame with `seq > from_seq` (§6). Gapless within the retained window.
    #[must_use]
    pub fn replay_from(&self, from_seq: u64) -> Vec<&AgentFrame> {
        self.frames
            .iter()
            .filter(|f| frame_seq(f).is_some_and(|s| s > from_seq))
            .collect()
    }

    /// How many seq'd frames are currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the buffer is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame(seq: u64) -> AgentFrame {
        AgentFrame::Frame {
            seq,
            ts: seq,
            author: None,
            msg: json!({"type": "assistant"}),
        }
    }

    #[test]
    fn non_seq_frames_are_not_buffered() {
        let mut hub = Hub::new(8);
        hub.record(AgentFrame::Bye {
            reason: "done".into(),
        });
        hub.record(AgentFrame::Error {
            code: "busy".into(),
            reference: None,
            message: "busy".into(),
        });
        assert!(hub.is_empty(), "ready/bye/error are never replayable");
    }

    /// A `pong` is per-connection, so it must never enter the replay buffer: a seq'd pong would
    /// be handed to another subscriber's catch-up as an acknowledgement it never asked for (#178).
    #[test]
    fn pong_is_never_buffered_or_seqd() {
        assert_eq!(frame_seq(&AgentFrame::Pong), None, "pong is not seq'd");
        let mut hub = Hub::new(8);
        hub.record(AgentFrame::Pong);
        assert!(hub.is_empty(), "a pong is never replayable");
        assert_eq!(
            hub.high_water(),
            0,
            "a pong never advances the high-water mark"
        );
    }

    #[test]
    fn high_water_is_the_max_seq_not_a_cursor() {
        let mut hub = Hub::new(16);
        for seq in 1..=8 {
            hub.record(frame(seq));
        }
        assert_eq!(hub.high_water(), 8);
    }

    #[test]
    fn replay_matches_the_captured_windows() {
        // §6: from_seq=0 replays all held frames; from_seq=6 replays only seq>6.
        let mut hub = Hub::new(16);
        for seq in 1..=8 {
            hub.record(frame(seq));
        }
        assert_eq!(hub.replay_from(0).len(), 8, "from_seq=0 -> seq 1..8");
        let tail: Vec<u64> = hub
            .replay_from(6)
            .iter()
            .filter_map(|f| frame_seq(f))
            .collect();
        assert_eq!(tail, vec![7, 8], "from_seq=6 -> seq 7,8");
        assert!(
            hub.replay_from(8).is_empty(),
            "from_seq=high-water -> live-only"
        );
    }

    #[test]
    fn buffer_is_bounded_and_evicts_oldest() {
        let mut hub = Hub::new(3);
        for seq in 1..=5 {
            hub.record(frame(seq));
        }
        assert_eq!(hub.len(), 3);
        let seqs: Vec<u64> = hub
            .replay_from(0)
            .iter()
            .filter_map(|f| frame_seq(f))
            .collect();
        assert_eq!(seqs, vec![3, 4, 5], "oldest evicted");
        assert_eq!(hub.high_water(), 5);
    }
}
