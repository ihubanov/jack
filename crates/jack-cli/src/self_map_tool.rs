//! The `self_map` tool (#314): the generated map plus the live overlay.
//!
//! The generator (`crate::selfmap`) writes one canonical artifact, `generated/self-map.json`,
//! read from the code that registers every row. This module is the tool half: it **embeds** that
//! artifact with `include_str!` (no filesystem read at call time), serves an index or one section
//! faithfully, and adds the runtime facts a static map cannot carry.
//!
//! # Static and live are never merged
//!
//! With no `section` the tool returns an index: each section's name, one-line summary, byte size,
//! and whether it carries live fields. With a `section` it returns
//! `{schema, section, data, live, truncated, omitted}` where `data` is copied **verbatim** from the
//! embedded artifact and `live` is collected at call time. Keeping the two in separate fields is
//! the point: an agent can tell a generated fact from a runtime one instead of trusting a blend.
//!
//! # The live fields (§4 of the spec)
//!
//! `version`, `provider`, `model`, `permission_mode`, `trust`, `cwd`, `session`, loaded `skills`,
//! loaded plugin `commands`, `features`, `counters`, and `mcp_tools`. `build` is **`null`**: no
//! git or build sha is embedded today, and the map must not invent one.
//!
//! A live field whose source is not reachable from a tool call is reported `null` rather than
//! guessed, and the call still succeeds. `permission_mode` is the honest example: the mode is
//! owned by the running session and has no cached value a tool can read, so an unpinned call
//! reports `null` and the session's wiring can pin the real value.
//!
//! # Determinism, and why this file carries no environment-name literal
//!
//! The artifact is a byte-compared, generated file. The generator records every environment-name
//! literal as a `(name, path)` row, so writing a fresh one here would add a row and red the drift
//! gate for a change that merely names a variable. This module therefore reads the declared key
//! constants (`jack_config::PROVIDER_KEYS`, `MODEL_KEYS`) and the crate helpers (`config_home`,
//! the trust store, the skill loader) and introduces no literal of its own.
//!
//! # Redaction
//!
//! The live overlay is the one place per-call values reach the model, so it is redacted before it
//! leaves: credential-looking keys become `<redacted>`, free text is scrubbed with the shared
//! `jack_core` scrubber, and the operator's home path is replaced with `~`. Redaction is
//! fail-closed — a benign key matching a credential word is redacted too — because leaking one
//! real value is worse than hiding a harmless one. The static `data` half is not redacted: it is
//! generated from code with no per-user value in it.

use std::path::PathBuf;
use std::sync::OnceLock;

use async_trait::async_trait;
use jack_config::SettingsLayers;
use jack_perm::WorkspaceTrust;
use jack_tools::{Outcome, Tool, ToolContext};
use serde_json::{json, Value};

/// The tool name the model calls.
pub const SELF_MAP: &str = "self_map";

/// The generated artifact, embedded at compile time (§1: no filesystem read at call time).
const EMBEDDED: &str = include_str!("generated/self-map.json");

/// The pseudo-section that selects the whole live overlay.
const LIVE: &str = "live";

/// The index cap from §3.
const INDEX_CAP: usize = 4 * 1024;
/// The one-section cap from §3.
const SECTION_CAP: usize = 32 * 1024;
/// The whole-response cap from §3.
const RESPONSE_CAP: usize = 64 * 1024;

/// How many measure-and-trim passes a bounding loop may take. The batch estimate re-measures each
/// pass, so one is enough in practice; this is the stop that turns a pathological value into a
/// named error rather than an endless loop.
const MAX_TRIM_PASSES: usize = 8;

/// What a redacted value becomes. A literal the model can recognise, never a plausible empty
/// string: an empty secret and an absent one must not look the same.
const REDACTED: &str = "<redacted>";

/// The pinned one-line description. Its first line is what the artifact records as the summary,
/// and it deliberately avoids the standalone tool verbs `Read`, `Write` and `Bash` so the
/// `--dump-tools` fixtures' negative lookaheads stay true.
const DESCRIPTION: &str = "Show Jack's own generated map: an index of sections, one section's rows copied verbatim from the embedded artifact, and the live overlay collected at call time. Static and live stay in separate fields.";

/// One section, with the summary the index shows. The **keys** are the artifact's section names;
/// [`tests::the_section_table_matches_the_artifact`] reds if the artifact gains or loses a section
/// without this table following.
const SECTION_SUMMARIES: &[(&str, &str)] = &[
    (
        "agents",
        "sub-agent types with when-to-use, model, prompt and allowlist",
    ),
    (
        "commands",
        "interactive built-ins, the bundled orchestrate command, and the non-interactive rule",
    ),
    (
        "config",
        "config home, the four layer paths, the trust record, and the scanned environment names",
    ),
    (
        "crates",
        "workspace members with features and in-tree path edges, plus the workspace version",
    ),
    (
        "dynmem",
        "the dynamic-memory transcript tier: stores, the backend and scope switches, and the toggle defaults",
    ),
    (
        "hooks",
        "hook events, their firing order, the payload fields, and the accepted-but-unsupported event",
    ),
    (
        "hunch",
        "the dynmem judge: bundle pin, probe modes, judge defaults, and its switches",
    ),
    (
        "keybindings",
        "the default composer chords per action, spelled for `keybindings.composer`",
    ),
    (
        "mcp_servers",
        "the MCP-server manifest rows: declared, not proof that a server is up",
    ),
    (
        "permissions",
        "the decision, workspace-trust, mode and rule-field vocabulary",
    ),
    (
        "plugin_loading",
        "the plugin root order, the consumed entries, and what Jack does NOT support",
    ),
    (
        "project_layout",
        "the project `.jack/` tier: directories, files, and what sits inside a plugin root",
    ),
    (
        "providers",
        "the provider quirks; adapter names stay in code by policy",
    ),
    (
        "sage",
        "the SAGE memory client: memory-mode arms, recall outcomes, wire, and its switches",
    ),
    (
        "settings_layers",
        "the four settings layers in declared order, and the trust record",
    ),
    (
        "skills",
        "bundled skill names, the skill file name, and the load-layer labels",
    ),
    (
        "stop_conditions",
        "turn outcomes and stop conditions with their plain-English text",
    ),
    (
        "subcommands",
        "the top-level subcommands the parser accepts, with each visible command's about, its long flags and their help, and its verbs",
    ),
    (
        "tools",
        "the registered tool rows, the eager core, and each tool's one-line summary",
    ),
];

/// The sections that carry live fields (§2's "Static / live" column). `tools` carries the live MCP
/// roster, `permissions` the resolved mode and trust, `config` the resolved layer paths, and
/// `skills`/`commands` the loaded sets. The rest are static.
const LIVE_SECTIONS: &[&str] = &["commands", "config", "permissions", "skills", "tools"];

/// The two output spellings §3 accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Text,
}

impl Format {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// One MCP tool the running session has bridged. `None` in the collector means "no roster is
/// reachable from here", which is reported as `null`, not as an empty list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    /// The bridged tool name (`mcp__<server>__<tool>`).
    pub name: String,
    /// Its one-line summary.
    pub summary: String,
}

impl McpTool {
    /// The JSON row for this tool.
    fn to_json(&self) -> Value {
        json!({"name": self.name, "summary": self.summary})
    }
}

/// The live facts a session can supply. Every field is optional so a caller can pin exactly what
/// it knows and leave the rest `null`.
///
/// The production path ([`SelfMapTool::new`]) resolves what it can from the environment and the
/// call's context and leaves the session-owned fields unset. Tests and an embedder use
/// [`SelfMapTool::with_live_state`] to pin a hermetic value.
#[derive(Debug, Clone, Default)]
pub struct LiveState {
    /// The resolved provider adapter name, when one is configured.
    pub provider: Option<String>,
    /// The resolved model id.
    pub model: Option<String>,
    /// The session's effective permission mode (wire spelling). Session-owned: `None` unpinned.
    pub permission_mode: Option<String>,
    /// The workspace trust posture: `trusted` or `untrusted`.
    pub trust: Option<String>,
    /// The call's working directory.
    pub cwd: Option<PathBuf>,
    /// A session descriptor, e.g. `{"latest_transcript": "…"}`.
    pub session: Option<Value>,
    /// The plugin command names the session loaded.
    pub plugin_commands: Option<Vec<String>>,
    /// The skill names the session loaded.
    pub skills: Option<Vec<String>>,
    /// The MCP tools the session bridged.
    pub mcp_tools: Option<Vec<McpTool>>,
    /// Run counters, when a run handle is reachable.
    pub counters: Option<Value>,
}

impl LiveState {
    /// The MCP roster as JSON: an array, or `null` when no roster is reachable.
    fn mcp_tools_json(&self) -> Value {
        match &self.mcp_tools {
            None => Value::Null,
            Some(tools) => Value::Array(tools.iter().map(McpTool::to_json).collect()),
        }
    }

    /// The working directory as a string, or `null`.
    fn cwd_string(&self) -> Option<String> {
        self.cwd.as_ref().map(|path| path.display().to_string())
    }
}

/// The `self_map` tool.
///
/// `pinned` is the test/embed seam, matching the shape `ConfigTool::layers` and
/// `ScheduleTool::config_home` use: `None` resolves live at call time, `Some` reports exactly the
/// state the caller pinned so a test needs no `std::env::set_var` and no session.
#[derive(Debug, Clone, Default)]
pub struct SelfMapTool {
    pinned: Option<LiveState>,
}

impl SelfMapTool {
    /// The production form: live facts resolve per call from the environment and the call's
    /// context, and session-owned fields report `null`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_live_state(None)
    }

    /// A tool whose live overlay is pinned. Tests and an embedder that owns its own session use
    /// this; the production form delegates here with `None`, so there is one construction path.
    #[must_use]
    pub fn with_live_state(pinned: Option<LiveState>) -> Self {
        Self { pinned }
    }

    /// The live state for this call: the pinned value verbatim, or a fresh resolution.
    fn collect(&self, ctx: &ToolContext) -> LiveState {
        match &self.pinned {
            Some(state) => state.clone(),
            None => resolve_live(ctx),
        }
    }
}

/// Resolve the live facts reachable from a tool call.
///
/// `permission_mode`, `plugin_commands`, `counters` and `mcp_tools` are **not** reachable here:
/// they live on the running session and its tool runtime, not on the call context. They stay
/// `None` (reported `null`) rather than being re-derived into a value that might disagree with the
/// session that actually ran.
fn resolve_live(ctx: &ToolContext) -> LiveState {
    let home = crate::config_home();
    let trust =
        crate::trust::TrustStore::open(&home)
            .ok()
            .map(|store| match store.trust_for(&ctx.cwd) {
                WorkspaceTrust::Trusted => "trusted".to_string(),
                WorkspaceTrust::Untrusted => "untrusted".to_string(),
            });
    // #168: the newest transcript AND its absolute path, so the live overlay answers "where is my
    // history" directly instead of leaving the model to build the path itself.
    let session = jack_core::session::SessionStore::from_env(ctx.cwd.clone())
        .ok()
        .and_then(|store| {
            let id = store.latest_session_id()?;
            let path = store.transcript_path(&id).display().to_string();
            Some(json!({"latest_transcript": id, "transcript_path": path}))
        });
    // The loaded set is a live read by design: it answers "what can this session actually load",
    // which the bundled-name list in the artifact deliberately does not claim.
    let skills = {
        let discovered = crate::skills::discovered(&home, &ctx.cwd, &[]);
        Some(
            discovered
                .skills()
                .iter()
                .map(|skill| skill.name.clone())
                .collect::<Vec<_>>(),
        )
    };
    LiveState {
        provider: jack_config::env_first_set(jack_config::PROVIDER_KEYS),
        model: jack_config::env_first_set(jack_config::MODEL_KEYS),
        permission_mode: None,
        trust,
        cwd: Some(ctx.cwd.clone()),
        session,
        plugin_commands: None,
        skills,
        mcp_tools: None,
        counters: None,
    }
}

/// The embedded artifact, parsed once.
pub(crate) fn embedded_map() -> Result<&'static Value, String> {
    static MAP: OnceLock<Result<Value, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        serde_json::from_str::<Value>(EMBEDDED)
            .map_err(|err| format!("the embedded self-map artifact is not valid JSON: {err}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// The artifact's schema number.
fn schema_of(map: &Value) -> u64 {
    map.get("schema").and_then(Value::as_u64).unwrap_or(1)
}

/// Whether `name` is one of the generated sections.
fn is_section(name: &str) -> bool {
    SECTION_SUMMARIES
        .iter()
        .any(|(section, _)| *section == name)
}

/// The selectable section names, `live` included, in the order the schema enum lists them.
fn selectable() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = SECTION_SUMMARIES
        .iter()
        .map(|(section, _)| *section)
        .collect();
    names.push(LIVE);
    names
}

/// The summary for a section, or an empty string for a name outside the table.
fn summary_of(name: &str) -> &'static str {
    SECTION_SUMMARIES
        .iter()
        .find(|(section, _)| *section == name)
        .map(|(_, summary)| *summary)
        .unwrap_or("")
}

/// Whether a section carries live fields.
fn has_live(name: &str) -> bool {
    LIVE_SECTIONS.contains(&name)
}

/// The message an unknown `section` fails with: the known names, never a fallback to the index.
fn unknown_section(name: &str) -> String {
    format!(
        "unknown section '{name}' — known sections are {}",
        selectable().join(", ")
    )
}

/// The live overlay for one section, or `null` when the section carries no live fields.
fn live_for(state: &LiveState, name: &str, ctx: &ToolContext) -> Value {
    if !has_live(name) {
        return Value::Null;
    }
    match name {
        "tools" => json!({"mcp_tools": state.mcp_tools_json()}),
        "permissions" => json!({
            "permission_mode": state.permission_mode,
            "trust": state.trust,
            "cwd": state.cwd_string(),
        }),
        "config" => {
            let home = crate::config_home();
            let layers = SettingsLayers::resolve(&ctx.cwd, &home);
            json!({
                "config_home": home.display().to_string(),
                "layers": {
                    "managed": layers.managed.display().to_string(),
                    "user": layers.user.display().to_string(),
                    "project": layers.project.display().to_string(),
                    "local": layers.local.display().to_string(),
                },
            })
        }
        "skills" => json!({"loaded": state.skills}),
        "commands" => json!({"loaded_plugins": state.plugin_commands}),
        _ => Value::Null,
    }
}

/// The whole live overlay the `live` pseudo-section returns (§4).
fn full_live(state: &LiveState) -> Value {
    json!({
        // No git/build sha is embedded today. `null` is the honest answer; inventing one would be
        // the one thing this map must never do.
        "build": Value::Null,
        "version": env!("CARGO_PKG_VERSION"),
        "provider": state.provider,
        "model": state.model,
        "permission_mode": state.permission_mode,
        "trust": state.trust,
        "cwd": state.cwd_string(),
        "session": state.session,
        "skills": state.skills,
        "commands": state.plugin_commands,
        "features": {
            "live_transport": cfg!(feature = "live-transport"),
            "tui": cfg!(feature = "tui"),
        },
        "counters": state.counters,
        "mcp_tools": state.mcp_tools_json(),
    })
}

// --- redaction --------------------------------------------------------------------------------

/// Whether a key name looks like it carries a credential — fail-closed, so a superset.
fn looks_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    ["key", "token", "secret", "password"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Replace every credential-looking value with [`REDACTED`], in place, at any depth.
fn redact_secret_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if looks_secret(key) {
                    *inner = Value::String(REDACTED.to_string());
                } else {
                    redact_secret_keys(inner);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_secret_keys(item);
            }
        }
        _ => {}
    }
}

/// Scrub every string with the shared credit-card/URL/header/assignment scrubber.
fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = jack_core::redact_secrets(text),
        Value::Object(map) => {
            for inner in map.values_mut() {
                redact_strings(inner);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_strings(item);
            }
        }
        _ => {}
    }
}

/// Replace a path root with `~` in every string, so the overlay names a location without naming
/// the operator's home directory.
fn scrub_root(value: &mut Value, root: &str) {
    if root.is_empty() {
        return;
    }
    match value {
        Value::String(text) => {
            if text.contains(root) {
                *text = text.replace(root, "~");
            }
        }
        Value::Object(map) => {
            for inner in map.values_mut() {
                scrub_root(inner, root);
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_root(item, root);
            }
        }
        _ => {}
    }
}

/// Redact the live overlay in place: credential keys, free text, then the home path.
fn redact_live(value: &mut Value) {
    redact_secret_keys(value);
    redact_strings(value);
    let mut roots: Vec<String> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).display().to_string());
    }
    roots.push(crate::config_home().display().to_string());
    roots.sort_by_key(|root| std::cmp::Reverse(root.len()));
    roots.dedup();
    for root in roots {
        scrub_root(value, &root);
    }
}

// --- bounding ---------------------------------------------------------------------------------

/// The compact length of a value, for budgeting.
fn compact_len(value: &Value) -> usize {
    serde_json::to_string(value)
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

/// The pretty length of a value, which is what the response actually carries.
fn pretty_len(value: &Value) -> usize {
    serde_json::to_string_pretty(value)
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

/// The key of the largest non-empty top-level array, or `None` when the value has none.
fn largest_array_key(value: &Value) -> Option<String> {
    value
        .as_object()?
        .iter()
        .filter_map(|(key, inner)| inner.as_array().map(|items| (key, items.len())))
        .filter(|(_, len)| *len > 0)
        .max_by_key(|(_, len)| *len)
        .map(|(key, _)| key.clone())
}

/// Shrink the largest top-level array so that a measured overflow of `current - cap` bytes is
/// removed in ONE pass. Returns how many entries went, or `None` when there is no array to drop
/// from — which the caller reports as an unbounded payload rather than emitting an over-cap
/// response.
///
/// **Why a batch, not one entry per pass.** The caller measures by serialising, so dropping a
/// single entry per pass re-serialises the whole value every time — quadratic in the entry count.
/// The `config` section alone carries 633 environment-name rows, and a large synthetic payload
/// would take minutes that way. Sizing the batch from the measured ratio converges in a pass or
/// two; the caller still ends by measuring, so the cap binds on the real rendering and not on this
/// estimate. The estimate can over-shoot slightly when entries differ in size, which costs a few
/// entries more than strictly necessary and never under-counts what was dropped.
///
/// Every generated section's bulk sits in exactly one top-level array (`entries`, `members`,
/// `servers`, `env_names`, `events`), and the live overlay's in `skills`, `commands` or
/// `mcp_tools`, so the largest-array heuristic is where the bulk actually is. A payload whose bulk
/// is nested somewhere else cannot be trimmed this way; the caller then returns an error instead of
/// an over-cap response, so overflow is never silent.
fn trim_batch(value: &mut Value, current: usize, cap: usize) -> Option<u64> {
    let key = largest_array_key(value)?;
    let items = value.get_mut(&key)?.as_array_mut()?;
    let len = items.len();
    // `len - 1` keeps at least one entry, so every call makes progress and the caller's loop
    // cannot spin on a value that is still over cap for a reason other than array count.
    let keep = len.saturating_mul(cap) / current.max(1);
    let keep = keep.min(len - 1);
    items.truncate(keep);
    Some((len - keep) as u64)
}

/// The error an unbounded payload produces: named, never a silent over-cap response.
fn unbounded(envelope: &Value, cap: usize) -> String {
    let label = envelope
        .get("kind")
        .and_then(Value::as_str)
        .or_else(|| envelope.get("section").and_then(Value::as_str))
        .unwrap_or(LIVE);
    format!("self_map: '{label}' cannot be bounded to {cap} bytes")
}

/// The envelope half carrying the larger top-level array — where the bulk, and so the trimming, is.
fn bulkiest_half(envelope: &Value) -> Option<&'static str> {
    ["data", "live"]
        .into_iter()
        .filter_map(|half| {
            let value = envelope.get(half)?;
            let key = largest_array_key(value)?;
            let len = value.get(&key)?.as_array()?.len();
            Some((half, len))
        })
        .max_by_key(|(_, len)| *len)
        .map(|(half, _)| half)
}

/// Render an envelope in the requested format.
fn render(envelope: &Value, format: Format) -> String {
    match format {
        Format::Json => serde_json::to_string_pretty(envelope)
            .unwrap_or_else(|err| format!("{{\"error\":\"render failed: {err}\"}}")),
        Format::Text => render_text(envelope),
    }
}

/// The `text` rendering: a short header, then the data and live halves.
fn render_text(envelope: &Value) -> String {
    // The index carries `kind` and no `section`, so the header names what is actually there
    // rather than mislabelling the index as the live overlay.
    let label = envelope
        .get("kind")
        .and_then(Value::as_str)
        .or_else(|| envelope.get("section").and_then(Value::as_str))
        .unwrap_or(LIVE);
    let mut out = String::new();
    out.push_str(&format!(
        "self_map {label} (schema {})\n",
        envelope.get("schema").and_then(Value::as_u64).unwrap_or(1)
    ));
    out.push_str(&format!(
        "bytes: {}  truncated: {}  omitted: {}\n",
        compact_len(envelope),
        envelope
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        envelope.get("omitted").and_then(Value::as_u64).unwrap_or(0)
    ));
    // Only the halves the envelope actually carries. The index has neither `data` nor `live`, and
    // printing `null` for both would read as "the live collector was unavailable" when in fact the
    // index simply has no such field.
    for label in ["data", "live"] {
        if let Some(value) = envelope.get(label) {
            let text = serde_json::to_string_pretty(value)
                .unwrap_or_else(|err| format!("<render failed: {err}>"));
            out.push_str(&format!("{label}:\n{text}\n"));
        }
    }
    if let Some(sections) = envelope.get("sections") {
        let text = serde_json::to_string_pretty(sections)
            .unwrap_or_else(|err| format!("<render failed: {err}>"));
        out.push_str(&format!("sections:\n{text}\n"));
    }
    out
}

/// Bound an envelope to [`RESPONSE_CAP`], trimming the bulkiest array and counting what went.
fn bound(mut envelope: Value, format: Format) -> Result<(String, Value), String> {
    let mut omitted = envelope.get("omitted").and_then(Value::as_u64).unwrap_or(0);
    for _ in 0..MAX_TRIM_PASSES {
        let text = render(&envelope, format);
        let current = text.len();
        if current <= RESPONSE_CAP {
            return Ok((text, envelope));
        }
        // Trim the half that actually carries the bulk; trimming the other one first would spend a
        // pass dropping from a `null` or a small object and change nothing.
        let half = bulkiest_half(&envelope);
        let Some(half) = half else {
            return Err(unbounded(&envelope, RESPONSE_CAP));
        };
        let Some(dropped) = trim_batch(&mut envelope[half], current, RESPONSE_CAP) else {
            return Err(unbounded(&envelope, RESPONSE_CAP));
        };
        omitted += dropped;
        envelope["omitted"] = json!(omitted);
        envelope["truncated"] = json!(true);
    }
    Err(unbounded(&envelope, RESPONSE_CAP))
}

// --- the tool ---------------------------------------------------------------------------------

/// The index: every selectable section with its summary, size and live flag.
fn index(schema: u64) -> Value {
    let mut rows: Vec<Value> = SECTION_SUMMARIES
        .iter()
        .map(|(name, _)| {
            json!({
                "name": name,
                "summary": summary_of(name),
                "bytes": section_bytes(name),
                "live": has_live(name),
            })
        })
        .collect();
    rows.push(json!({
        "name": LIVE,
        "summary": "the live overlay: version, provider, model, permission mode, trust, loaded sets, features and counters",
        "bytes": 0,
        "live": true,
    }));
    json!({
        "schema": schema,
        "kind": "index",
        "sections": rows,
        "truncated": false,
        "omitted": 0,
    })
}

/// The byte size of one generated section, or 0 when it is absent from the artifact.
fn section_bytes(name: &str) -> usize {
    match embedded_map() {
        Ok(map) => map
            .get("static")
            .and_then(|static_map| static_map.get(name))
            .map(compact_len)
            .unwrap_or(0),
        Err(_) => 0,
    }
}

/// Bound an index to [`INDEX_CAP`], keeping the first entries and counting the rest.
fn bound_index(mut envelope: Value, format: Format) -> Result<(String, Value), String> {
    let mut omitted = 0u64;
    for _ in 0..MAX_TRIM_PASSES {
        let text = render(&envelope, format);
        let current = text.len();
        if current <= INDEX_CAP {
            return Ok((text, envelope));
        }
        let Some(dropped) = trim_batch(&mut envelope, current, INDEX_CAP) else {
            return Err(unbounded(&envelope, INDEX_CAP));
        };
        omitted += dropped;
        envelope["omitted"] = json!(omitted);
        envelope["truncated"] = json!(true);
    }
    Err(unbounded(&envelope, INDEX_CAP))
}

/// One section's envelope: verbatim `data`, call-time `live`, both bounded.
fn section_payload(
    state: &LiveState,
    map: &Value,
    name: &str,
    ctx: &ToolContext,
    format: Format,
) -> Result<(String, Value), String> {
    let data = map
        .get("static")
        .and_then(|static_map| static_map.get(name));
    let Some(data) = data else {
        // The table and the artifact disagree. That is a real inconsistency, not a request for a
        // fallback, so it is named rather than served from a neighbour.
        return Err(format!(
            "self_map: section '{name}' is missing from the embedded artifact"
        ));
    };
    let mut data = data.clone();
    let mut live = live_for(state, name, ctx);
    redact_live(&mut live);

    // §3: one section is capped at 32 KiB on its own, before the whole-response cap applies.
    let mut omitted = 0u64;
    for _ in 0..MAX_TRIM_PASSES {
        let current = pretty_len(&data);
        if current <= SECTION_CAP {
            break;
        }
        let Some(dropped) = trim_batch(&mut data, current, SECTION_CAP) else {
            return Err(unbounded(&json!({"section": name}), SECTION_CAP));
        };
        omitted += dropped;
    }
    if pretty_len(&data) > SECTION_CAP {
        return Err(unbounded(&json!({"section": name}), SECTION_CAP));
    }

    let envelope = json!({
        "schema": schema_of(map),
        "section": name,
        "data": data,
        "live": live,
        "truncated": omitted > 0,
        "omitted": omitted,
    });
    bound(envelope, format)
}

/// The `live` pseudo-section: `data` is `null`, `live` is the whole overlay.
fn live_payload(state: &LiveState, map: &Value, format: Format) -> Result<(String, Value), String> {
    let mut live = full_live(state);
    redact_live(&mut live);
    let envelope = json!({
        "schema": schema_of(map),
        "section": LIVE,
        "data": Value::Null,
        "live": live,
        "truncated": false,
        "omitted": 0,
    });
    bound(envelope, format)
}

#[async_trait]
impl Tool for SelfMapTool {
    fn name(&self) -> &str {
        SELF_MAP
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "section": {
                    "type": "string",
                    "enum": selectable(),
                    "description": "A generated section name, or 'live' for the whole live overlay. Omit it for the index."
                },
                "format": {
                    "type": "string",
                    "enum": ["json", "text"],
                    "description": "How to render the result. Defaults to json."
                }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let format = match input.get("format").and_then(Value::as_str) {
            None => Format::Json,
            Some(raw) => match Format::parse(raw) {
                Some(format) => format,
                None => {
                    return Outcome::error(format!(
                        "unknown format '{raw}' — expected json or text"
                    ))
                }
            },
        };
        let map = match embedded_map() {
            Ok(map) => map,
            Err(reason) => return Outcome::error(reason),
        };
        let section = input.get("section").and_then(Value::as_str);
        let rendered = match section {
            None => bound_index(index(schema_of(map)), format),
            // A guard rather than a const pattern: `&str` const patterns are accepted, but the
            // guard is unambiguous and keeps this arm independent of that subtlety.
            Some(name) if name == LIVE => live_payload(&self.collect(ctx), map, format),
            Some(name) if is_section(name) => {
                section_payload(&self.collect(ctx), map, name, ctx, format)
            }
            Some(name) => return Outcome::error(unknown_section(name)),
        };
        match rendered {
            Ok((content, structured)) => Outcome::ok_with_data(content, structured),
            Err(reason) => Outcome::error(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/tmp"),
            cwd: PathBuf::from("/tmp"),
            call_id: "self-map-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn pinned() -> SelfMapTool {
        SelfMapTool::with_live_state(Some(LiveState {
            provider: Some("probe-provider".to_string()),
            model: Some("probe-model".to_string()),
            permission_mode: Some("plan".to_string()),
            trust: Some("trusted".to_string()),
            cwd: Some(PathBuf::from("/tmp/probe")),
            session: Some(json!({"latest_transcript": "probe-session"})),
            plugin_commands: Some(vec!["probe:cmd".to_string()]),
            skills: Some(vec!["probe-skill".to_string()]),
            mcp_tools: Some(vec![McpTool {
                name: "mcp__probe__thing".to_string(),
                summary: "a probe tool".to_string(),
            }]),
            counters: Some(json!({"turns": 1, "tool_calls": 2})),
        }))
    }

    fn content(out: &Outcome) -> &str {
        match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected an ok outcome, got {other:?}"),
        }
    }

    fn structured(out: &Outcome) -> &Value {
        match out {
            Outcome::Ok {
                data: Some(data), ..
            } => data,
            other => panic!("expected structured data, got {other:?}"),
        }
    }

    fn message(out: &Outcome) -> &str {
        match out {
            Outcome::Error { message, .. } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    async fn call(tool: &SelfMapTool, input: Value) -> Outcome {
        tool.call(input, &ctx()).await
    }

    /// The embedded artifact parses, carries a schema and a static object. If this reds, the
    /// committed artifact is broken — not the request.
    #[test]
    fn the_embedded_artifact_is_a_static_map() {
        let map = embedded_map().expect("the embedded artifact parses");
        assert_eq!(schema_of(map), 1);
        assert!(
            map.get("static").and_then(Value::as_object).is_some(),
            "the artifact has a static object"
        );
    }

    /// The section table and the artifact cannot drift: a new generated section without a summary
    /// reds here, which is the only place a hand-maintained name list would otherwise rot.
    #[test]
    fn the_section_table_matches_the_artifact() {
        let map = embedded_map().expect("the embedded artifact parses");
        let mut artifact: Vec<&str> = map["static"]
            .as_object()
            .expect("static is an object")
            .keys()
            .map(String::as_str)
            .collect();
        artifact.sort_unstable();
        let mut table: Vec<&str> = SECTION_SUMMARIES.iter().map(|(name, _)| *name).collect();
        table.sort_unstable();
        assert_eq!(
            table, artifact,
            "the section table must name every generated section and nothing else"
        );
        for name in &artifact {
            assert!(!summary_of(name).is_empty(), "every section has a summary");
        }
        for name in LIVE_SECTIONS {
            assert!(
                artifact.contains(name),
                "live section '{name}' is not in the artifact"
            );
        }
    }

    /// No section, no format: an index listing every selectable name, within the 4 KiB cap.
    #[tokio::test]
    async fn the_index_lists_every_section_and_fits() {
        let out = call(&pinned(), json!({})).await;
        let body = structured(&out);
        assert_eq!(body["kind"], "index");
        let names: Vec<&str> = body["sections"]
            .as_array()
            .expect("sections is an array")
            .iter()
            .map(|row| row["name"].as_str().expect("name is a string"))
            .collect();
        for name in selectable() {
            assert!(names.contains(&name), "index omits '{name}'");
        }
        assert!(
            content(&out).len() <= INDEX_CAP,
            "the index must fit the {} byte cap",
            INDEX_CAP
        );
    }

    /// A named section returns its rows verbatim, and its live half in a separate field.
    #[tokio::test]
    async fn a_section_keeps_data_and_live_apart() {
        let map = embedded_map().expect("artifact");
        let out = call(&pinned(), json!({"section": "permissions"})).await;
        let body = structured(&out);
        assert_eq!(body["section"], "permissions");
        assert_eq!(
            &body["data"], &map["static"]["permissions"],
            "data must be copied verbatim from the artifact"
        );
        // The live half carries the resolved value, and the static half does not: the two are
        // never merged, which is what lets an agent tell a generated fact from a runtime one.
        assert_eq!(body["live"]["permission_mode"], "plan");
        assert_eq!(body["live"]["trust"], "trusted");
        assert!(body["data"].get("trust").is_none());
    }

    /// The live pseudo-section reports the whole overlay, and `build` is null rather than invented.
    #[tokio::test]
    async fn the_live_overlay_never_invents_a_build() {
        let out = call(&pinned(), json!({"section": "live"})).await;
        let body = structured(&out);
        assert_eq!(body["section"], "live");
        assert!(body["data"].is_null(), "live has no static data");
        assert!(body["live"]["build"].is_null(), "build is null by contract");
        assert_eq!(body["live"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["live"]["provider"], "probe-provider");
        assert_eq!(body["live"]["mcp_tools"][0]["name"], "mcp__probe__thing");
    }

    /// An unknown section is an error naming the known sections, never a fallback to the index.
    #[tokio::test]
    async fn an_unknown_section_names_the_known_ones() {
        let out = call(&pinned(), json!({"section": "nonsense"})).await;
        let text = message(&out);
        assert!(text.contains("nonsense"), "the bad name is echoed: {text}");
        assert!(
            text.contains("permissions"),
            "the known names are listed: {text}"
        );
        assert!(
            text.contains("live"),
            "the live pseudo-section is listed: {text}"
        );
    }

    /// An unknown format is an error, not a silent default.
    #[tokio::test]
    async fn an_unknown_format_is_refused() {
        let out = call(&pinned(), json!({"section": "hooks", "format": "yaml"})).await;
        assert!(message(&out).contains("expected json or text"));
    }

    /// The text format renders the same payload without being JSON-shaped prose.
    #[tokio::test]
    async fn the_text_format_renders_a_header() {
        let out = call(&pinned(), json!({"section": "hooks", "format": "text"})).await;
        let text = content(&out);
        assert!(text.starts_with("self_map hooks (schema 1)"), "{text}");
        assert!(text.contains("data:"), "{text}");
        assert!(text.contains("live:"), "{text}");
    }

    /// A credential-looking key is redacted, and free text is scrubbed, while the call succeeds.
    #[test]
    fn redaction_hides_credentials_and_free_text() {
        let mut live = json!({
            "provider": "api_key=supersecretvalue",
            "counters": {"api_key": "supersecretvalue", "turns": 3},
            "mcp_tools": [{"name": "t", "summary": "token=supersecretvalue"}],
        });
        redact_live(&mut live);
        let text = serde_json::to_string(&live).expect("renders");
        assert!(
            !text.contains("supersecretvalue"),
            "a credential survived redaction: {text}"
        );
        assert_eq!(live["counters"]["api_key"], REDACTED);
        assert_eq!(live["counters"]["turns"], 3, "non-secret values survive");
    }

    /// The operator's home path is replaced with `~` wherever it appears.
    #[test]
    fn redaction_scrubs_the_home_path() {
        let Some(home) = std::env::var_os("HOME") else {
            return; // no home in this environment: nothing to scrub
        };
        let home = PathBuf::from(home).display().to_string();
        let mut live = json!({"cwd": format!("{home}/project")});
        redact_live(&mut live);
        let cwd = live["cwd"].as_str().expect("a string");
        assert!(cwd.contains('~'), "the home root is masked: {cwd}");
        assert!(!cwd.contains(&home), "the raw home path survived: {cwd}");
    }

    /// Overflow is reported, never silently dropped: a trim counts exactly what it removed.
    #[test]
    fn trimming_reports_what_it_omitted() {
        let mut value = json!({"entries": (0..1000).collect::<Vec<u32>>()});
        let before = value["entries"].as_array().expect("array").len();
        let current = pretty_len(&value);
        let dropped =
            trim_batch(&mut value, current, 2 * 1024).expect("an array is available to trim");
        let after = value["entries"].as_array().expect("array").len();
        assert_eq!((before - after) as u64, dropped, "every drop was counted");
        assert!(dropped > 0, "the fixture actually overflowed");
        assert!(
            pretty_len(&value) < current,
            "one batch shrinks the payload rather than advancing by a single entry"
        );
    }

    /// A payload over the whole-response cap is trimmed and the envelope says so.
    #[test]
    fn an_oversized_payload_is_bounded_and_flagged() {
        let envelope = json!({
            "schema": 1,
            "section": "probe",
            "data": {"entries": (0..20000).collect::<Vec<u32>>()},
            "live": Value::Null,
            "truncated": false,
            "omitted": 0,
        });
        let (text, body) = bound(envelope, Format::Json).expect("it can be bounded");
        assert!(text.len() <= RESPONSE_CAP, "the response fits the cap");
        assert_eq!(body["truncated"], true, "the truncation is stated");
        assert!(
            body["omitted"].as_u64().unwrap_or(0) > 0,
            "the omitted count is reported"
        );
    }

    /// An unavailable live collector yields null fields and the call still succeeds (§3).
    #[tokio::test]
    async fn an_unavailable_collector_reports_nulls_without_failing() {
        let empty = SelfMapTool::with_live_state(Some(LiveState::default()));
        let out = call(&empty, json!({"section": "live"})).await;
        let body = structured(&out);
        assert!(body["live"]["permission_mode"].is_null());
        assert!(body["live"]["mcp_tools"].is_null());
        assert!(body["live"]["session"].is_null());
    }
}
