//! Teammate addressing: how `SendMessage` routes between a parent and its teammates.
//!
//! Observed (`docs/spec/peer/peering.md` §4, spec
//! `docs/spec/agents/skills-subagents-teams.md` §3.2):
//!
//! - `SendMessage.to` is an address: a bare **teammate name**, `"*"` for a broadcast,
//!   `uds:<socket>` for a local peer, or `bridge:<session>` for a remote peer.
//! - A bare name does **not** go over the peering socket — it appends to a **file-based team
//!   inbox** at `<config-home>/teams/<team>/inboxes/<name>.json`, a JSON **array** of message
//!   objects `{from, text, summary, timestamp, read}`.
//! - The sender defaults to `team-lead` when the session has no `--name`.
//!
//! This is the `jack-agents` layer (the teammate bus); the raw `ping`/`pong` socket is
//! `jack-peer` and is out of scope here. Fixtures: `peer/sendmessage-routing.json`,
//! `peer/team-inbox.json`.
//!
//! The clock is a seam ([`Clock`]) so inbox writes are deterministic under test while the
//! default [`SystemClock`] produces the observed RFC 3339 millisecond timestamps.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use jack_provider::ToolDefinition;
use serde_json::{json, Value};

use crate::agent::{ToolOutput, ToolRunner};
use crate::agents::SpawnedAgents;

/// The team a bare-name message lands in when no team context is set.
pub const DEFAULT_TEAM: &str = "default";

/// The sender name used when a session has no name of its own.
pub const DEFAULT_SENDER: &str = "team-lead";

/// The model-facing name of the teammate-messaging tool.
pub const SEND_MESSAGE_TOOL_NAME: &str = "SendMessage";

/// The model-visible `SendMessage` description: the captured text, unchanged except for the
/// declared voice substitutions (#242 × #304/#307).
pub const SEND_MESSAGE_TOOL_DESCRIPTION: &str = include_str!("descriptions/SendMessage.txt");

/// The `SendMessage` tool as advertised to the model.
///
/// `description` is the captured text (`conformance/fixtures/tools/tools.json`, 1,990 chars) after
/// the declared voice substitutions — not a hand-written summary (#307). The `to` / `summary` /
/// `message` parameter set and the required list mirror the observed reference schema
/// (`conformance/fixtures/agents/tools-agents.json`); the per-property schema prose is still a
/// concise stand-in, and the `message` union keeps only the plain-text branch (the structured
/// `*_request`/`*_response` branches are protocol responses not exercised here).
pub fn send_message_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: SEND_MESSAGE_TOOL_NAME.into(),
        description: SEND_MESSAGE_TOOL_DESCRIPTION.into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "to": {
                    "description": "Recipient: teammate name, \"*\" for broadcast, \
                                    \"uds:<socket-path>\" for a local peer, or \
                                    \"bridge:<session-id>\" for a Remote Control peer",
                    "type": "string"
                },
                "summary": {
                    "description": "A 5-10 word summary shown as a preview in the UI",
                    "type": "string"
                },
                "message": {
                    "anyOf": [
                        { "description": "Plain text message content", "type": "string" },
                        { "type": "object" }
                    ]
                }
            },
            "required": ["to", "message"],
            "additionalProperties": false
        }),
    }
}

/// The `uds:<path>` half of `SendMessage`, injected by the embedder.
///
/// The raw peering socket is `jack-peer`; this crate owns the addressing and the observed
/// result shape, not the socket. An embedder with a bound peer inbox (the held session)
/// supplies an implementation; without one a `uds:` address fails cleanly rather than
/// pretending. See `docs/spec/peer/peer-message-frame.md` §1–§4.
pub trait UdsTransport: Send + Sync {
    /// Deliver `text` to the inbox at `socket_path` (the path **without** the `uds:` prefix),
    /// returning `Ok(())` iff the peer acked the `delivered` receipt.
    ///
    /// The sender name and `replyTo` are the transport's own identity (the bound session's).
    ///
    /// # Errors
    ///
    /// A human-readable reason when no inbox is bound, the peer is unreachable, or it did not
    /// ack delivery.
    fn deliver(&self, socket_path: &str, text: &str) -> Result<(), String>;
}

/// A parsed `SendMessage.to` address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// A teammate, addressed by name — routes to the team inbox.
    Teammate(String),
    /// `"*"` — broadcast to every teammate.
    Broadcast,
    /// `uds:<socket-path>` — a local peer session (the `jack-peer` transport).
    Uds(String),
    /// `bridge:<session-id>` — a remote-control peer session.
    Bridge(String),
}

impl Address {
    /// Parse the observed address forms.
    pub fn parse(to: &str) -> Self {
        if to == "*" {
            Self::Broadcast
        } else if let Some(path) = to.strip_prefix("uds:") {
            Self::Uds(path.to_owned())
        } else if let Some(id) = to.strip_prefix("bridge:") {
            Self::Bridge(id.to_owned())
        } else {
            Self::Teammate(to.to_owned())
        }
    }
}

/// One entry in a teammate's file inbox (observed message shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMessage {
    /// Sender name (defaults to `team-lead`).
    pub from: String,
    /// The message text.
    pub text: String,
    /// A short preview summary.
    pub summary: String,
    /// RFC 3339 timestamp with milliseconds, e.g. `2026-10-04T08:39:43.633Z`.
    pub timestamp: String,
    /// Whether the recipient has read the message.
    pub read: bool,
}

impl TeamMessage {
    /// A new, unread message.
    pub fn new(
        from: impl Into<String>,
        text: impl Into<String>,
        summary: impl Into<String>,
        timestamp: impl Into<String>,
    ) -> Self {
        Self {
            from: from.into(),
            text: text.into(),
            summary: summary.into(),
            timestamp: timestamp.into(),
            read: false,
        }
    }

    /// Serialize to the observed JSON shape.
    pub fn to_json(&self) -> Value {
        json!({
            "from": self.from,
            "text": self.text,
            "summary": self.summary,
            "timestamp": self.timestamp,
            "read": self.read,
        })
    }

    /// Parse one inbox entry, requiring every observed field.
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            from: value.get("from")?.as_str()?.to_owned(),
            text: value.get("text")?.as_str()?.to_owned(),
            summary: value.get("summary")?.as_str()?.to_owned(),
            timestamp: value.get("timestamp")?.as_str()?.to_owned(),
            read: value.get("read").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// A wall clock, injectable so inbox writes are deterministic under test.
pub trait Clock: Send + Sync {
    /// The current time as an RFC 3339 string with milliseconds (`…Z`).
    fn now_rfc3339(&self) -> String;
}

/// The real clock: [`SystemTime`] formatted as RFC 3339 UTC with milliseconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_rfc3339(&self) -> String {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        format_rfc3339(elapsed.as_secs() as i64, elapsed.subsec_millis())
    }
}

/// A clock frozen at a fixed instant — for tests and replay.
#[derive(Debug, Clone)]
pub struct FixedClock(String);

impl FixedClock {
    /// A clock that always reports `timestamp`.
    pub fn new(timestamp: impl Into<String>) -> Self {
        Self(timestamp.into())
    }
}

impl Clock for FixedClock {
    fn now_rfc3339(&self) -> String {
        self.0.clone()
    }
}

/// The file-based team inbox under a config home.
#[derive(Debug, Clone)]
pub struct TeamInbox {
    config_home: PathBuf,
}

impl TeamInbox {
    /// An inbox rooted at `config_home` (`JACK_CONFIG_DIR`, else `~/.jack`).
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
        }
    }

    /// `<config-home>/teams/<team>/inboxes/<name>.json`.
    pub fn inbox_path(&self, team: &str, name: &str) -> PathBuf {
        self.config_home
            .join("teams")
            .join(team)
            .join("inboxes")
            .join(format!("{name}.json"))
    }

    /// `<config-home>/teams/<team>/config.json`.
    pub fn team_config_path(&self, team: &str) -> PathBuf {
        self.config_home
            .join("teams")
            .join(team)
            .join("config.json")
    }

    /// Read a teammate's inbox; an absent file reads as empty.
    pub fn read(&self, team: &str, name: &str) -> io::Result<Vec<TeamMessage>> {
        let path = self.inbox_path(team, name);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&path)?;
        let value: Value = serde_json::from_str(&raw).map_err(|err| {
            io::Error::new(io::ErrorKind::InvalidData, format!("inbox {path:?}: {err}"))
        })?;
        let entries = value
            .as_array()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "inbox is not an array"))?;
        Ok(entries.iter().filter_map(TeamMessage::from_json).collect())
    }

    /// Append `message` to a teammate's inbox, creating directories as needed.
    ///
    /// Returns the path written.
    pub fn append(&self, team: &str, name: &str, message: &TeamMessage) -> io::Result<PathBuf> {
        let path = self.inbox_path(team, name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut entries = self.read(team, name)?;
        entries.push(message.clone());
        let array = Value::Array(entries.iter().map(TeamMessage::to_json).collect());
        let rendered = serde_json::to_string_pretty(&array).map_err(io::Error::other)?;
        std::fs::write(&path, rendered)?;
        Ok(path)
    }
}

/// A [`ToolRunner`] implementing the `SendMessage` teammate-bus path.
///
/// Bare-name messages append to the target's file inbox and return the observed routing
/// result. `uds:`/`bridge:` addresses belong to the peering transport (`jack-peer`) and are
/// reported as not handled here; broadcasts are likewise not implemented.
pub struct SendMessageRunner {
    bus: TeammateBus,
    inner: Option<Box<dyn ToolRunner>>,
    /// #420: the named spawns this session can continue. `None` routes every name to the inbox
    /// (the pre-#420 behaviour).
    spawned: Option<Arc<SpawnedAgents>>,
}

impl SendMessageRunner {
    /// Build a runner over `bus`.
    pub fn new(bus: TeammateBus) -> Self {
        Self {
            bus,
            inner: None,
            spawned: None,
        }
    }

    /// Hand every non-`SendMessage` tool to `inner`, so this runner can front a full tool set.
    pub fn with_inner(mut self, inner: Box<dyn ToolRunner>) -> Self {
        self.inner = Some(inner);
        self
    }

    /// Make the session's named spawns continuable (#420): `SendMessage {to: name}` then resumes
    /// the child the `Agent` tool spawned under that name — the captured description's "The agent
    /// resumes with its full context preserved". A name no spawn owns keeps the inbox route.
    #[must_use]
    pub fn with_spawned(mut self, spawned: Arc<SpawnedAgents>) -> Self {
        self.spawned = Some(spawned);
        self
    }
}

#[async_trait]
impl ToolRunner for SendMessageRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        if tool != SEND_MESSAGE_TOOL_NAME {
            return match &self.inner {
                // The bus path never prompts, but the id still travels with the call so a
                // permission-bearing inner runner can attribute its ask (#273).
                Some(inner) => inner.run(call_id, tool, input).await,
                None => ToolOutput {
                    content: format!("no tool runner configured; cannot run `{tool}`"),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                },
            };
        }
        let to = match input.get("to").and_then(Value::as_str) {
            Some(to) => to,
            None => {
                return ToolOutput {
                    content: "SendMessage requires a `to` address".into(),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                }
            }
        };
        let summary = input
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // `message` may be a plain string or a protocol object; the observed file shape
        // records text, so a structured message is rendered as compact JSON.
        let message = match input.get("message") {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => {
                return ToolOutput {
                    content: "SendMessage requires a `message`".into(),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                }
            }
        };
        // #420: a name this session spawned is **continued**, not mailed. The captured Agent
        // description promises exactly this ("To continue a previously spawned agent, use
        // SendMessage … The agent resumes with its full context preserved"), and before this the
        // name reached only a file inbox no child ever read — a success result for work that could
        // not happen. A name no spawn owns keeps the observed inbox route.
        if let (Some(spawned), Address::Teammate(name)) = (&self.spawned, Address::parse(to)) {
            if let Some(output) = spawned.continue_named(&name, &message).await {
                return output;
            }
        }
        self.bus.send(to, summary, &message)
    }
}

/// The teammate bus: route `SendMessage` to file inboxes under a config home.
pub struct TeammateBus {
    inbox: TeamInbox,
    sender: String,
    team: String,
    clock: Box<dyn Clock>,
    uds: Option<std::sync::Arc<dyn UdsTransport>>,
}

impl TeammateBus {
    /// A bus rooted at `config_home`, sending as `sender` into `team`.
    pub fn new(
        config_home: impl Into<PathBuf>,
        sender: impl Into<String>,
        team: impl Into<String>,
    ) -> Self {
        Self {
            inbox: TeamInbox::new(config_home),
            sender: sender.into(),
            team: team.into(),
            clock: Box::new(SystemClock),
            uds: None,
        }
    }

    /// Override the clock (for deterministic tests/replay).
    pub fn with_clock(mut self, clock: Box<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Route `uds:<path>` addresses through `transport` (the raw peering socket). Without one,
    /// a `uds:` address fails cleanly (the file inbox is a different layer — `peering.md` §4).
    pub fn with_uds_transport(mut self, transport: std::sync::Arc<dyn UdsTransport>) -> Self {
        self.uds = Some(transport);
        self
    }

    /// The inbox store this bus writes through.
    pub fn inbox(&self) -> &TeamInbox {
        &self.inbox
    }

    /// Deliver `message` to the address `to` and return the observed routing result.
    pub fn send(&self, to: &str, summary: &str, message: &str) -> ToolOutput {
        match Address::parse(to) {
            Address::Teammate(name) => {
                let entry = TeamMessage::new(
                    self.sender.clone(),
                    message,
                    summary,
                    self.clock.now_rfc3339(),
                );
                match self.inbox.append(&self.team, &name, &entry) {
                    Ok(_) => ToolOutput {
                        content: json!({
                            "success": true,
                            "message": format!("Message sent to {name}'s inbox"),
                            "routing": {
                                "sender": self.sender,
                                "target": format!("@{name}"),
                                "summary": summary,
                                "content": message,
                            }
                        })
                        .to_string(),
                        blocks: None,
                        transcript: None,
                        is_error: false,
                    },
                    Err(err) => ToolOutput {
                        content: format!("failed to write {name}'s inbox: {err}"),
                        blocks: None,
                        transcript: None,
                        is_error: true,
                    },
                }
            }
            Address::Broadcast => ToolOutput {
                content: "broadcast is not implemented".into(),
                blocks: None,
                transcript: None,
                is_error: true,
            },
            Address::Uds(path) => match &self.uds {
                None => ToolOutput {
                    content: format!(
                        "no peer inbox is bound; cannot route `uds:{path}` from this session"
                    ),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                },
                Some(transport) => match transport.deliver(&path, message) {
                    // The observed sender-side success result for a `uds:` target
                    // (`docs/provenance/peer/82-m6-peer-gate.md`, 2026-10-05): the ack is what
                    // makes it `true` — an unreachable socket yields `{"success":false,…}`.
                    Ok(()) => ToolOutput {
                        content: json!({
                            "success": true,
                            "message": format!("“{summary}” → uds:{path}"),
                        })
                        .to_string(),
                        blocks: None,
                        transcript: None,
                        is_error: false,
                    },
                    Err(err) => ToolOutput {
                        content: json!({ "success": false, "message": err }).to_string(),
                        blocks: None,
                        transcript: None,
                        is_error: true,
                    },
                },
            },
            Address::Bridge(id) => ToolOutput {
                content: format!("bridge routing is handled by the peer transport: {id}"),
                blocks: None,
                transcript: None,
                is_error: true,
            },
        }
    }
}

/// Format a Unix time as RFC 3339 UTC with milliseconds.
fn format_rfc3339(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MutexExt;

    fn fixture(name: &str) -> Value {
        let raw = std::fs::read_to_string(format!(
            "{}/../../conformance/fixtures/peer/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("peer fixture present");
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn addresses_parse_by_prefix() {
        assert_eq!(
            Address::parse("researcher"),
            Address::Teammate("researcher".into())
        );
        assert_eq!(Address::parse("*"), Address::Broadcast);
        assert_eq!(
            Address::parse("uds:/tmp/cc-socks/1234.sock"),
            Address::Uds("/tmp/cc-socks/1234.sock".into())
        );
        assert_eq!(
            Address::parse("bridge:session_01AbCd"),
            Address::Bridge("session_01AbCd".into())
        );
    }

    #[test]
    fn message_json_matches_the_observed_shape() {
        let fixture = fixture("team-inbox.json");
        let shape = &fixture["message_shape"];
        let message = TeamMessage::new(
            shape["from"].as_str().unwrap(),
            shape["text"].as_str().unwrap(),
            shape["summary"].as_str().unwrap(),
            shape["timestamp"].as_str().unwrap(),
        );
        assert_eq!(message.to_json(), *shape);
        assert_eq!(TeamMessage::from_json(shape).unwrap(), message);
    }

    #[test]
    fn inbox_path_matches_the_observed_layout() {
        let inbox = TeamInbox::new("/cfg");
        assert_eq!(
            inbox.inbox_path("default", "fake-peer"),
            PathBuf::from("/cfg/teams/default/inboxes/fake-peer.json")
        );
        assert!(fixture("team-inbox.json")["inbox_path"]
            .as_str()
            .unwrap()
            .ends_with("teams/<team>/inboxes/<name>.json"));
    }

    #[test]
    fn send_appends_to_the_team_inbox() {
        let root = std::env::temp_dir().join(format!("jack-team-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bus = TeammateBus::new(&root, DEFAULT_SENDER, DEFAULT_TEAM)
            .with_clock(Box::new(FixedClock::new("2026-10-04T08:39:43.633Z")));

        let out = bus.send("fake-peer", "hello-from-ref", "hello-from-ref");
        assert!(!out.is_error);

        let entries = bus.inbox().read(DEFAULT_TEAM, "fake-peer").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].from, "team-lead");
        assert_eq!(entries[0].text, "hello-from-ref");
        assert_eq!(entries[0].summary, "hello-from-ref");
        assert_eq!(entries[0].timestamp, "2026-10-04T08:39:43.633Z");
        assert!(!entries[0].read);

        // Append, not replace: a second send grows the array.
        bus.send("fake-peer", "again", "again");
        assert_eq!(
            bus.inbox().read(DEFAULT_TEAM, "fake-peer").unwrap().len(),
            2
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// #399: a lead messages ONE named worker; the other worker sees nothing.
    #[test]
    fn messaging_one_worker_reaches_only_that_worker() {
        let root = std::env::temp_dir().join(format!("jack-team-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bus = TeammateBus::new(&root, DEFAULT_SENDER, DEFAULT_TEAM)
            .with_clock(Box::new(FixedClock::new("2026-10-04T08:39:43.633Z")));

        let out = bus.send("alpha", "stop soon", "wrap up and report");
        assert!(!out.is_error, "{}", out.content);

        let alpha = bus.inbox().read(DEFAULT_TEAM, "alpha").unwrap();
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0].text, "wrap up and report");

        let beta = bus.inbox().read(DEFAULT_TEAM, "beta").unwrap_or_default();
        assert!(
            beta.is_empty(),
            "the other worker must not receive the message"
        );
        assert!(!bus.inbox().inbox_path(DEFAULT_TEAM, "beta").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn routing_result_matches_the_fixture() {
        let root = std::env::temp_dir().join(format!("jack-team-route-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bus = TeammateBus::new(&root, DEFAULT_SENDER, DEFAULT_TEAM)
            .with_clock(Box::new(FixedClock::new("2026-10-04T08:39:43.633Z")));

        let out = bus.send("fake-peer", "hello-from-ref", "hello-from-ref");
        let produced: Value = serde_json::from_str(&out.content).unwrap();
        let expected = &fixture("sendmessage-routing.json")["sendmessage_result"];
        assert_eq!(&produced, expected);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uds_and_broadcast_are_not_the_team_bus() {
        let bus = TeammateBus::new("/cfg", DEFAULT_SENDER, DEFAULT_TEAM);
        assert!(bus.send("uds:/tmp/x.sock", "s", "m").is_error);
        assert!(bus.send("*", "s", "m").is_error);
    }

    /// A transport that records what it was asked to deliver and scripts the outcome.
    struct FakeUds {
        delivered: std::sync::Mutex<Vec<(String, String)>>,
        ok: bool,
    }

    impl UdsTransport for FakeUds {
        fn deliver(&self, socket_path: &str, text: &str) -> Result<(), String> {
            self.delivered
                .lock_ok()
                .push((socket_path.to_string(), text.to_string()));
            if self.ok {
                Ok(())
            } else {
                Err("peer unreachable".into())
            }
        }
    }

    #[test]
    fn uds_routes_through_the_transport_and_reports_the_observed_success() {
        let transport = std::sync::Arc::new(FakeUds {
            delivered: std::sync::Mutex::new(Vec::new()),
            ok: true,
        });
        let bus = TeammateBus::new("/cfg", DEFAULT_SENDER, DEFAULT_TEAM)
            .with_uds_transport(transport.clone());

        let out = bus.send("uds:/tmp/jack-1000/42.sock", "hello", "NONCE-abc");
        assert!(!out.is_error);
        let value: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(value["success"], json!(true));
        assert_eq!(
            value["message"],
            json!("“hello” → uds:/tmp/jack-1000/42.sock")
        );

        let delivered = transport.delivered.lock_ok();
        assert_eq!(
            delivered.as_slice(),
            &[(
                "/tmp/jack-1000/42.sock".to_string(),
                "NONCE-abc".to_string()
            )]
        );

        // An unreachable peer is the observed `{"success":false,…}`, and a failed send is an error.
        let down = std::sync::Arc::new(FakeUds {
            delivered: std::sync::Mutex::new(Vec::new()),
            ok: false,
        });
        let bus = TeammateBus::new("/cfg", DEFAULT_SENDER, DEFAULT_TEAM).with_uds_transport(down);
        let out = bus.send("uds:/tmp/x.sock", "s", "m");
        assert!(out.is_error);
        assert!(out.content.contains("\"success\":false"));
    }

    #[test]
    fn send_message_schema_has_the_observed_required_fields() {
        let def = send_message_tool_definition();
        assert_eq!(def.name, "SendMessage");
        assert_eq!(
            def.input_schema["required"],
            json!(["to", "message"]),
            "the observed required set"
        );
        assert_eq!(def.input_schema["additionalProperties"], json!(false));
    }

    #[test]
    fn send_message_description_is_the_captured_text() {
        // The captured `description` is 1,990 chars / 2,002 bytes; the declared voice
        // substitutions (vendor name → `Jack`) bring it to 1,988 chars / 2,000 bytes (six em
        // dashes cost 3 bytes each, so bytes = chars + 12). Both units are asserted and
        // both are named in the failure messages: the pin is on BYTES so a re-wrap or a
        // silent edit reds here, and the gate (`ops/tool-descriptions-gate.py`) is what
        // proves it is the *capture*, not a paraphrase.
        let def = send_message_tool_definition();
        let bytes = def.description.len();
        let chars = def.description.chars().count();
        assert_eq!(
            bytes, 2_000,
            "shipped BYTES of the captured SendMessage description: expected 2,000 B \
             (the same text is 1,988 CHARS). Got {bytes} B / {chars} chars — if the char \
             count is still 1,988, the encoding changed rather than the content"
        );
        assert_eq!(
            chars, 1_988,
            "shipped CHARACTERS of the captured SendMessage description: expected 1,988 \
             chars (the same text is 2,000 BYTES because six em dashes cost 3 bytes each). \
             Got {chars} chars / {bytes} B"
        );
        assert!(
            def.description
                .starts_with("# SendMessage\n\nSend a message to another agent."),
            "the observed opening is missing"
        );
        // The absence of the captured vendor token is covered by the CHARACTER/BYTE pin above
        // (the one occurrence is exactly the 2 chars 1,990 → 1,988) rather than by a negative
        // literal: the emitted-vendor-name gate refuses ANY vendor name, and a literal written
        // to assert its own absence is still an emitted name. The positive arm below names the
        // declared substitution instead.
        assert!(
            def.description.contains("Local Jack session's socket"),
            "the declared substitution is missing"
        );
    }

    #[test]
    fn rfc3339_formatting_round_trips_known_instants() {
        assert_eq!(format_rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        // 2026-10-04T08:39:43.633Z
        assert_eq!(
            format_rfc3339(1_791_103_183, 633),
            "2026-10-04T08:39:43.633Z"
        );
    }

    #[tokio::test]
    async fn send_message_runner_requires_address_and_message() {
        let bus = TeammateBus::new("/cfg", DEFAULT_SENDER, DEFAULT_TEAM);
        let runner = SendMessageRunner::new(bus);
        let out = runner
            .run("call_1", SEND_MESSAGE_TOOL_NAME, &json!({"to": "x"}))
            .await;
        assert!(out.is_error);
        let out = runner
            .run("call_2", SEND_MESSAGE_TOOL_NAME, &json!({"message": "hi"}))
            .await;
        assert!(out.is_error);
        let out = runner.run("call_3", "Other", &json!({})).await;
        assert!(out.is_error);
    }
}
