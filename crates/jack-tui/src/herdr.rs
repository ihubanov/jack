//! The **herdr pane bridge** (issue #88) — publish a Jack session to `herdr-agent-stream/1`.
//!
//! Jack serves the pane protocol (#87) and herdr-web renders the pane; this module is the wire
//! between them: it turns this session's [`UiEvent`]s into **`frame`s** and publishes them over
//! the producer server, so a herdr client can render a Jack pane.
//!
//! ## Pinned contract
//!
//! `docs/spec/herdr/pane-protocol.md` §5/§10/§12: a `frame.msg` is **one whole stream-json
//! message, verbatim** (the #32 shape: `assistant`, `result`, …), so the bridge **reuses**
//! [`crate::stream_json`] rather than reshaping. Only events that map to a message become frames;
//! the rest (turn boundaries, tool lifecycle without a pinned frame shape) are not published.
//!
//! ## Scope
//!
//! The **read-only render path**: `system`/`assistant`/`result` messages. The CLI's herdr launch
//! (bind + advertise via `pane report-metadata`, §2) and client→agent frames (`say`/HITL) are
//! follow-ups. Feature-gated (`herdr`, off by default).

use crate::stream_json::{AssistantEvent, ResultEvent};
use crate::UiEvent;
use jack_herdr::server::Producer;
use std::sync::Mutex;

/// Publishes a session's [`UiEvent`]s as herdr `frame`s over the producer server (#87).
pub struct HerdrPublisher {
    producer: Producer,
    model: String,
    session: String,
    /// Buffered `AssistantTextDelta` text, flushed as one `assistant` message on `AssistantTextDone`.
    assistant_buf: Mutex<String>,
    /// A monotonic source for per-message ids.
    seq: Mutex<u64>,
}

impl HerdrPublisher {
    /// A publisher over `producer`, stamping messages with `model`/`session`.
    #[must_use]
    pub fn new(producer: Producer, model: impl Into<String>, session: impl Into<String>) -> Self {
        Self {
            producer,
            model: model.into(),
            session: session.into(),
            assistant_buf: Mutex::new(String::new()),
            seq: Mutex::new(0),
        }
    }

    fn next_id(&self) -> String {
        let mut n = self.seq.lock().unwrap();
        *n += 1;
        format!("jack-{:08x}", *n)
    }

    /// Publish `event` as a herdr `frame`, if it maps to a stream-json message. Returns the
    /// assigned `seq`, or `None` when the event produces no frame (deltas are buffered).
    pub fn publish(&self, event: &UiEvent) -> Option<u64> {
        let msg = match event {
            UiEvent::AssistantTextDelta { text, .. } => {
                self.assistant_buf.lock().unwrap().push_str(text);
                return None;
            }
            UiEvent::AssistantTextDone { .. } => {
                let text = std::mem::take(&mut *self.assistant_buf.lock().unwrap());
                serde_json::to_value(AssistantEvent::text(
                    text,
                    self.model.clone(),
                    self.session.clone(),
                    self.next_id(),
                ))
                .ok()?
            }
            UiEvent::RunResult {
                session_id,
                result,
                stop_reason,
                num_turns,
                duration_ms,
                duration_api_ms,
                usage,
            } => serde_json::to_value(
                ResultEvent::from_run(
                    session_id.clone(),
                    result.clone(),
                    stop_reason.clone(),
                    *num_turns,
                    *duration_ms,
                    usage.clone(),
                    self.next_id(),
                )
                .with_duration_api_ms(*duration_api_ms),
            )
            .ok()?,
            // No pinned frame shape for these at the seam (turn boundaries, tool lifecycle, ...).
            _ => return None,
        };
        Some(self.producer.publish(msg, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RunUsage, StopReason};
    use jack_herdr::server::Server;
    use jack_herdr::{encode, ClientFrame, PROTO};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    fn tmp_sock() -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "jack-tui-herdr-{}-{}.sock",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn a_turn_streams_assistant_then_result_to_a_subscriber() {
        let path = tmp_sock();
        let server = Server::bind(&path, "jack", "s1").expect("bind");
        let pubr = HerdrPublisher::new(server.producer(), "test-model", "s1");

        // A herdr client connects with hello (live-only).
        let client = UnixStream::connect(&path).expect("connect");
        let mut w = client.try_clone().unwrap();
        w.write_all(
            encode(&ClientFrame::Hello {
                proto: PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().unwrap());
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("\"ready\""), "ready first: {line}");

        // Publish a scripted turn through the bridge.
        pubr.publish(&UiEvent::AssistantTextDelta {
            turn: 1,
            text: "hi".into(),
        });
        pubr.publish(&UiEvent::AssistantTextDone { turn: 1 });
        pubr.publish(&UiEvent::RunResult {
            session_id: "s1".into(),
            result: "hi".into(),
            stop_reason: StopReason::EndTurn,
            num_turns: 1,
            duration_ms: 5,
            // #680: this stub measured nothing, so the frame reports the honest zero.
            duration_api_ms: 0,
            usage: RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
        });

        // The client sees two seq'd frames carrying the #32 stream-json message verbatim.
        let read = |r: &mut BufReader<UnixStream>| {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            serde_json::from_str::<serde_json::Value>(l.trim_end()).unwrap()
        };
        let f1 = read(&mut r);
        assert_eq!(f1["type"], "frame");
        assert_eq!(f1["msg"]["type"], "assistant");
        assert_eq!(f1["msg"]["message"]["content"][0]["text"], "hi");
        let f2 = read(&mut r);
        assert_eq!(f2["msg"]["type"], "result");
        assert_eq!(f2["msg"]["stop_reason"], "end_turn");

        let _ = std::fs::remove_file(&path);
    }
}
