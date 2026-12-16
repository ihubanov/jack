//! # jack-herdr — the `herdr-agent-stream/1` **producer** (issue #87)
//!
//! Jack serves this so a herdr client (herdr-web) can render **message-level chat** for a Jack
//! session instead of terminal bytes (plan §5/§7-M6, a crown jewel).
//!
//! ## Contract
//!
//! Pinned by `docs/spec/herdr/pane-protocol.md` (§1–§8) — observed from herdr-web's prose spec +
//! its implementation and **real captured frames** (`conformance/fixtures/herdr/*`).
//! This module is the **wire vocabulary + codec** (the first slice): the typed client/agent frames
//! and newline-delimited JSON, exactly as the spec records them.
//!
//! - **Transport (§3):** `AF_UNIX` `SOCK_STREAM`, **newline-delimited JSON** both directions;
//!   socket mode `0600`; one connection = one subscriber, many allowed.
//! - **Client → agent (§4):** [`ClientFrame`] — `hello` / `say` / `ping` / `interrupt` /
//!   `permission_reply` / `question_reply`.
//! - **Agent → client (§5):** [`AgentFrame`] — `ready` / `frame` / `participants` / `error` /
//!   `bye` + the HITL `permission_request`/`*_resolved` and `question_request`/`*_resolved` (§7).
//! - **Sequencing (§6):** `seq` is monotonic + gapless per connection; `hello.from_seq` selects the
//!   replay window; `ready.seq` is a **high-water mark**, never a replay cursor.
//!
//! ## Not yet here (follow-up slices of #87)
//!
//! The `AF_UNIX` server, connection/`seq`/replay bookkeeping, the HITL state machine (first reply
//! wins, agent-side timeout), the pane-metadata **discovery** (`pane report-metadata`, §2), and the
//! bridge from jack-core's `UiEvent` stream to `frame` messages. This slice is the vocabulary those
//! hang off — the same contract-first shape as `jack-tools`/`jack-tui`.
//!
//! ## Not reproduced (spec §9)
//!
//! The upstream **producer** is not reproduced (an upstream run created no stream socket); the
//! wire is pinned from herdr-web + captured frames. The HITL timeout (`by:"timeout"`) and the
//! `error` frame are **spec-only** (not exercised) — modeled to the spec, marked here, not inferred.

#![deny(missing_docs)]

pub mod envelope;
pub mod hub;
pub mod live_pane;
pub mod registration;
pub mod server;
pub mod shared_view;
pub mod state;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The protocol major version served (`stream_proto` = `"1"`, spec §2/§8).
pub const PROTO: u8 = 1;

/// A frame sent **client → agent** (spec §4).
///
/// One JSON object per line. `id` (optional, client-generated) is echoed by the agent as `ref`
/// on any `error` for that frame — clients may attach it to any variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    /// First frame, required. `from_seq` requests replay of `seq > from_seq` then live; omit for
    /// live-only. (`seq` here is the client's **cursor**, not a high-water mark.)
    Hello {
        /// Protocol major the client speaks.
        proto: u8,
        /// Client identifier (free-form; advisory).
        client: String,
        /// Replay cursor; `None` = live-only.
        #[serde(skip_serializing_if = "Option::is_none")]
        from_seq: Option<u64>,
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// An attributed chat message. `author` is **advisory** (the client authenticates the human).
    Say {
        /// Who sent it (advisory).
        author: String,
        /// The message text.
        text: String,
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Liveness probe; the agent replies `pong`.
    Ping {
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Abort the in-flight turn.
    Interrupt {
        /// Who asked (advisory).
        author: String,
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Answer a `permission_request` (§7). `decision` is `allow`|`deny` in v1.
    PermissionReply {
        /// The request being answered.
        request_id: String,
        /// `allow` or `deny`.
        decision: String,
        /// Who answered (advisory).
        author: String,
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Answer a `question_request` (§7). Answer values are always **arrays**.
    QuestionReply {
        /// The request being answered.
        request_id: String,
        /// Whether the answer was declined.
        declined: bool,
        /// Who answered (advisory).
        author: String,
        /// Answers keyed by the question id (not text); each value is an array.
        answers: BTreeMap<String, Vec<String>>,
        /// Optional correlation id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
}

/// A frame sent **agent → client** (spec §5, §7).
///
/// One JSON object per line. Only the **seq'd** variants (`Frame`, the HITL `*_request` /
/// `*_resolved`) carry a `seq`; `ready` carries the **high-water mark** (§6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentFrame {
    /// First agent frame. `seq` is the current **high-water mark** (do not use as a cursor);
    /// `replay` marks a replayed frame during catch-up.
    Ready {
        /// Protocol major served.
        proto: u8,
        /// Agent identity.
        agent: String,
        /// Session id.
        session: String,
        /// High-water mark of assigned `seq`.
        seq: u64,
        /// Whether this connection is in replay.
        replay: bool,
        /// Known participants (advisory).
        participants: Vec<String>,
        /// Outstanding HITL requests, if any.
        pending: Vec<Value>,
    },
    /// A session message payload. `msg` is one whole `--output-format stream-json` message.
    Frame {
        /// Monotonic, gapless per connection.
        seq: u64,
        /// Timestamp (ms, agent clock).
        ts: u64,
        /// Author for a user message (advisory); omitted for assistant/system.
        #[serde(skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// The `stream-json` message (system/init, assistant, user, result, …).
        msg: Value,
    },
    /// Presence update (advisory).
    Participants {
        /// Current participants.
        list: Vec<String>,
    },
    /// Liveness reply to a client `ping` (§4).
    ///
    /// Bare — no `seq`, no `ref`, no `id` — and measured exactly so:
    /// `{"type":"pong"}` in `conformance/fixtures/herdr/agent-stream-frames.log:9`, and again at
    /// `:19` for a `ping` that *carried* `id":"c1"`. §4:88-89 obliges `ref` only on `error`, so
    /// the correlation id is deliberately **not** echoed here. It is not seq'd and never enters
    /// the replay buffer: a pong is a per-connection acknowledgement, not a session event.
    Pong,
    /// An error (not seq'd). `code` is an open string (`busy` is the v1 one).
    Error {
        /// Error code.
        code: String,
        /// Correlation id echoed from the client frame, if any.
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// Human-readable message.
        message: String,
    },
    /// The session ended.
    Bye {
        /// Why.
        reason: String,
    },
    /// Ask a human to approve an action (§7). Seq'd + replayable.
    PermissionRequest {
        /// Request id the reply must carry.
        request_id: String,
        /// The tool proposed.
        tool: String,
        /// Its proposed input.
        input: Value,
        /// Why permission is asked.
        reason: String,
        /// Agent-side timeout (ms).
        timeout_ms: u64,
        /// Sequence number.
        seq: u64,
        /// Timestamp (ms).
        ts: u64,
    },
    /// A request was answered — dismisses the prompt for **every** viewer. Seq'd.
    PermissionResolved {
        /// The request id.
        request_id: String,
        /// The decision (`allow`|`deny`).
        decision: String,
        /// Who resolved it (an author, or `"timeout"` — agent-side).
        by: String,
        /// Sequence number.
        seq: u64,
    },
    /// Ask a human a structured question (§7). Seq'd + replayable.
    QuestionRequest {
        /// Request id the reply must carry.
        request_id: String,
        /// Agent-side timeout (ms).
        timeout_ms: u64,
        /// Sequence number.
        seq: u64,
        /// The questions (`{id,header,question,multiSelect,options}`).
        questions: Vec<Value>,
    },
    /// A question was answered — dismisses the prompt for **every** viewer. Seq'd.
    QuestionResolved {
        /// The request id.
        request_id: String,
        /// Who resolved it (an author, or `"timeout"`).
        by: String,
        /// Whether it was declined.
        declined: bool,
        /// Sequence number.
        seq: u64,
    },
}

/// Encode a frame as one JSON line (trailing `\n`) — the wire unit (§3).
pub fn encode<T: Serialize>(frame: &T) -> Result<String, serde_json::Error> {
    Ok(format!("{}\n", serde_json::to_string(frame)?))
}

/// Decode one JSON line (no trailing newline required) into a client frame (§4).
pub fn decode_client(line: &str) -> Result<ClientFrame, serde_json::Error> {
    serde_json::from_str(line.trim_end())
}

/// Decode one JSON line into an agent frame (§5).
pub fn decode_agent(line: &str) -> Result<AgentFrame, serde_json::Error> {
    serde_json::from_str(line.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hello_roundtrips_and_is_tagged() {
        let f = ClientFrame::Hello {
            proto: PROTO,
            client: "herdr-web".into(),
            from_seq: Some(0),
            id: None,
        };
        let line = encode(&f).unwrap();
        assert!(line.ends_with('\n'));
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "hello");
        assert_eq!(v["from_seq"], 0);
        assert!(v.get("id").is_none(), "None id is omitted");
        assert_eq!(decode_client(&line).unwrap(), f);
    }

    #[test]
    fn say_accepts_the_captured_shape() {
        // §5/§4 captured: `say{author:"alice",text:"…"}`.
        let f = decode_client(r#"{"type":"say","author":"alice","text":"hi"}"#).unwrap();
        assert_eq!(
            f,
            ClientFrame::Say {
                author: "alice".into(),
                text: "hi".into(),
                id: None
            }
        );
    }

    #[test]
    fn question_reply_answer_values_are_arrays() {
        // §7: answers keyed by question id; values always arrays.
        let f = decode_client(
            r#"{"type":"question_reply","request_id":"q_2b1","declined":false,"author":"alice","answers":{"q1":["Postgres"]}}"#,
        )
        .unwrap();
        match f {
            ClientFrame::QuestionReply { answers, .. } => {
                assert_eq!(answers.get("q1").unwrap(), &vec!["Postgres".to_string()]);
            }
            other => panic!("expected QuestionReply, got {other:?}"),
        }
    }

    #[test]
    fn ready_carries_the_high_water_mark() {
        // §5: ready.seq is the high-water mark; §6: not a replay cursor.
        let f = AgentFrame::Ready {
            proto: PROTO,
            agent: "jack".into(),
            session: "s1".into(),
            seq: 8,
            replay: true,
            participants: vec!["alice".into()],
            pending: vec![],
        };
        let v: Value = serde_json::from_str(&encode(&f).unwrap()).unwrap();
        assert_eq!(v["type"], "ready");
        assert_eq!(v["seq"], 8);
    }

    #[test]
    fn frame_wraps_a_whole_stream_json_message() {
        // §5: `frame.msg` is one whole stream-json message.
        let f = AgentFrame::Frame {
            seq: 2,
            ts: 1,
            author: None,
            msg: json!({"type": "assistant", "message": {"role": "assistant"}}),
        };
        let v: Value = serde_json::from_str(&encode(&f).unwrap()).unwrap();
        assert_eq!(v["type"], "frame");
        assert_eq!(v["msg"]["type"], "assistant");
        assert!(v.get("author").is_none(), "author omitted for assistant");
    }

    #[test]
    fn error_ref_field_serializes_as_ref() {
        let f = AgentFrame::Error {
            code: "busy".into(),
            reference: Some("c17".into()),
            message: "busy".into(),
        };
        let v: Value = serde_json::from_str(&encode(&f).unwrap()).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["code"], "busy");
        assert_eq!(
            v["ref"], "c17",
            "the correlation field is named `ref` on the wire"
        );
    }

    /// §4:83 + the captured fixture. A `pong` is measured bare — `{"type":"pong"}` — and bare
    /// even when the `ping` that provoked it carried `id":"c1"` (`agent-stream-frames.log:18-19`).
    /// `ref` is obliged only on `error` (§4:88-89), so the correlation id is not echoed here, and
    /// the frame carries no `seq`: it is a per-connection ack, never a replayable session event.
    #[test]
    fn pong_is_bare_and_echoes_no_id() {
        assert_eq!(
            encode(&AgentFrame::Pong).unwrap(),
            "{\"type\":\"pong\"}\n",
            "the measured wire shape, byte for byte"
        );
        let v: Value = serde_json::from_str(&encode(&AgentFrame::Pong).unwrap()).unwrap();
        for absent in ["seq", "ref", "id", "ts"] {
            assert!(v.get(absent).is_none(), "pong must not carry `{absent}`");
        }
        assert_eq!(v["type"], "pong");
    }

    #[test]
    fn hitl_permission_roundtrip_shapes() {
        let req = AgentFrame::PermissionRequest {
            request_id: "p_1".into(),
            tool: "Bash".into(),
            input: json!({"command": "rm -rf build/"}),
            reason: "writes outside the sandbox".into(),
            timeout_ms: 120000,
            seq: 9,
            ts: 1,
        };
        assert_eq!(
            serde_json::from_str::<Value>(&encode(&req).unwrap()).unwrap()["type"],
            "permission_request"
        );
        let resolved = AgentFrame::PermissionResolved {
            request_id: "p_1".into(),
            decision: "allow".into(),
            by: "alice".into(),
            seq: 10,
        };
        assert_eq!(
            serde_json::from_str::<Value>(&encode(&resolved).unwrap()).unwrap()["type"],
            "permission_resolved"
        );
    }
}
