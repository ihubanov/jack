//! The peer wire frames — **byte-compatible** with what the upstream peer tool emits.
//!
//! Observed (`docs/spec/peer/peer-message-frame.md`, `docs/spec/peer/peering.md` §3):
//! the inbox speaks **newline-delimited JSON**, one object per line, each carrying a `type`
//! discriminator. The observed frames, in field order:
//!
//! ```text
//! {"type":"message","from":<name>,"text":<body>,"replyTo":"uds:<sender-sock>","senderBypasses":true}
//! {"type":"receipt","status":"delivered","reason":"default"}
//! {"type":"receipt","status":"error","reason":"unrecognised frame"}
//! {"type":"ping"}
//! {"type":"pong"}
//! ```
//!
//! **Field order matters.** `serde_json` serializes a struct/tagged-enum in declaration order,
//! so the variants below declare fields in the observed order — `to_string` reproduces the exact
//! bytes. A test asserts that against the captured frame.
//!
//! `status` is a plain `String`, not a closed enum: only `delivered`/`error` were observed, and a
//! typed enum would reject an unobserved status the peer might legitimately send. `senderBypasses`
//! defaults to `false` when absent (the value's *meaning* is not established — see the spec's
//! not-reproduced list).

use serde::{Deserialize, Serialize};

/// The `status` of a [`Frame::Receipt`] when a message was accepted.
pub const STATUS_DELIVERED: &str = "delivered";
/// The `status` of a [`Frame::Receipt`] when a frame could not be understood.
pub const STATUS_ERROR: &str = "error";
/// The `reason` of the delivered receipt.
pub const REASON_DEFAULT: &str = "default";
/// The `reason` of the error receipt for an unknown/incomplete frame.
pub const REASON_UNRECOGNISED: &str = "unrecognised frame";

/// One peer wire frame.
///
/// Serialize with [`Frame::to_wire`] to get the exact bytes that go on the socket (including the
/// trailing newline); parse with [`Frame::parse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    /// A health check; the inbox replies [`Frame::Pong`].
    Ping,
    /// The reply to [`Frame::Ping`].
    Pong,
    /// A peer message (spec §2).
    Message {
        /// The sender's session name.
        from: String,
        /// The message body.
        text: String,
        /// `uds:<sender socket path>` — where a reply should be addressed.
        #[serde(rename = "replyTo")]
        reply_to: String,
        /// Observed always `true`; meaning not established (held).
        #[serde(rename = "senderBypasses", default)]
        sender_bypasses: bool,
    },
    /// An acknowledgement or error (spec §3): `status` ∈ {`delivered`, `error`}.
    Receipt {
        /// See [`STATUS_DELIVERED`] / [`STATUS_ERROR`].
        status: String,
        /// A short reason (`default` for delivered; `unrecognised frame` for an unknown type).
        reason: String,
    },
}

impl Frame {
    /// The delivered acknowledgement, `{"type":"receipt","status":"delivered","reason":"default"}`.
    #[must_use]
    pub fn delivered() -> Self {
        Frame::Receipt {
            status: STATUS_DELIVERED.to_owned(),
            reason: REASON_DEFAULT.to_owned(),
        }
    }

    /// A delivered acknowledgement carrying `reason` (#876) — the free-text half of the receipt
    /// that names the item the message landed as, its arrival time and how many items it held.
    /// `status` stays [`STATUS_DELIVERED`], so a peer that only reads the status is unaffected.
    #[must_use]
    pub fn receipt(reason: impl Into<String>) -> Self {
        Frame::Receipt {
            status: STATUS_DELIVERED.to_owned(),
            reason: reason.into(),
        }
    }

    /// The error acknowledgement for an unknown/incomplete frame.
    #[must_use]
    pub fn unrecognised() -> Self {
        Frame::Receipt {
            status: STATUS_ERROR.to_owned(),
            reason: REASON_UNRECOGNISED.to_owned(),
        }
    }

    /// A peer message frame.
    ///
    /// It carries no message id. An id is only worth sending if the same id can be presented twice
    /// for one logical send — and on **our** wire there is no transport retry to do that: a send is
    /// one connection, one write, and at most one `RECEIPT_TIMEOUT`, with any re-send being the
    /// MODEL calling the tool again (`AGENTIC_HARNESS_SPEC.md` §peer: "never auto-retry a send that
    /// reports a timeout"). So the wire stays byte-identical to the observed capture, and the
    /// receiver does not dedupe — two identical messages are two messages (#840 v4 M1).
    ///
    /// The **Official** direction is the exception (#848): there the sender is the remote runtime
    /// and it decides to retry, re-presenting its own `msg_id`, so a real retry does land twice —
    /// deliberately, because a visible duplicate beats the invisible swallow. That path recognises
    /// the id but still does not dedupe on it; the test
    /// `inbox.rs::a_resent_official_envelope_is_delivered_twice` pins it.
    #[must_use]
    pub fn message(
        from: impl Into<String>,
        text: impl Into<String>,
        reply_to: impl Into<String>,
    ) -> Self {
        Frame::Message {
            from: from.into(),
            text: text.into(),
            reply_to: reply_to.into(),
            sender_bypasses: true,
        }
    }

    /// Whether this frame is the delivered receipt.
    #[must_use]
    pub fn is_delivered(&self) -> bool {
        matches!(self, Frame::Receipt { status, .. } if status == STATUS_DELIVERED)
    }

    /// Whether this frame is an error receipt.
    #[must_use]
    pub fn is_error(&self) -> bool {
        matches!(self, Frame::Receipt { status, .. } if status == STATUS_ERROR)
    }

    /// The exact wire bytes: the compact JSON object followed by a newline (`\n`).
    pub fn to_wire(&self) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(self).expect("peer frame serializes");
        bytes.push(b'\n');
        bytes
    }

    /// Parse one line (without its trailing newline) into a frame.
    pub fn parse(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_serializes_byte_compatibly() {
        // The captured frame's field order and byte layout (conformance/fixtures/peer/message-frame.log):
        // A -> B, with the sender's socket address shown in Jack's own namespace.
        let frame = Frame::message(
            "peerC-yj",
            "HELLO-FROM-A-PROBE",
            "uds:/tmp/jack-1000/1129353.sock",
        );
        let wire = frame.to_wire();
        let expected = concat!(
            r#"{"type":"message","from":"peerC-yj","text":"HELLO-FROM-A-PROBE","#,
            r#""replyTo":"uds:/tmp/jack-1000/1129353.sock","senderBypasses":true}"#,
            "\n"
        );
        assert_eq!(String::from_utf8(wire.clone()).unwrap(), expected);
        assert_eq!(wire.len(), 131, "frame is 131 bytes");

        // Round-trips, and parses back from the wire line.
        assert_eq!(Frame::parse(expected.trim_end()).unwrap(), frame);
    }

    #[test]
    fn receipts_match_the_observed_shapes() {
        assert_eq!(
            String::from_utf8(Frame::delivered().to_wire()).unwrap(),
            "{\"type\":\"receipt\",\"status\":\"delivered\",\"reason\":\"default\"}\n"
        );
        assert_eq!(
            String::from_utf8(Frame::unrecognised().to_wire()).unwrap(),
            "{\"type\":\"receipt\",\"status\":\"error\",\"reason\":\"unrecognised frame\"}\n"
        );
        assert!(Frame::delivered().is_delivered());
        assert!(Frame::unrecognised().is_error());
    }

    #[test]
    fn ping_and_pong_are_bare_type_frames() {
        assert_eq!(
            String::from_utf8(Frame::Ping.to_wire()).unwrap(),
            "{\"type\":\"ping\"}\n"
        );
        assert_eq!(
            String::from_utf8(Frame::Pong.to_wire()).unwrap(),
            "{\"type\":\"pong\"}\n"
        );
    }

    #[test]
    fn sender_bypasses_defaults_when_absent() {
        // A message frame missing senderBypasses still parses (default false).
        let parsed =
            Frame::parse(r#"{"type":"message","from":"a","text":"hi","replyTo":"uds:/x"}"#)
                .unwrap();
        match parsed {
            Frame::Message {
                sender_bypasses, ..
            } => assert!(!sender_bypasses),
            other => panic!("expected a message, got {other:?}"),
        }
    }
}
