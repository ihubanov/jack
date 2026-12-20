//! The MCP **resource** tools: `ListMcpResourcesTool` and `ReadMcpResourceTool` (#431).
//!
//! ## What is captured, and what is not
//!
//! The two **model-facing definitions** — name, description, `input_schema` — are the captured
//! `tools` entries (`conformance/fixtures/tools/tools.json`), shipped byte for byte as
//! `descriptions/ListMcpResourcesTool.txt` and `descriptions/ReadMcpResourceTool.txt`. No declared
//! voice substitution applies to either, so the shipped bytes equal the capture outright.
//!
//! The **behaviour** is *not* captured, and this module does not pretend otherwise. The pinned
//! captures show the tools being advertised (`tools/request-shape.json`) and show the client's
//! `resources/list` discovery round (`mcp/discovery.json`, `mcp/probe-server-traffic.log`), but no
//! capture of either tool being **called** exists: the probe servers answer `resources/read` only
//! through their catch-all arm (`conformance/tools/mcp_probe_server.py`), so nothing in the pinned
//! record shows either tool being invoked. Per the supervisor's ruling of 2026-11-02 the wire
//! shapes are therefore taken from the **published MCP specification** — `resources/list` and
//! `resources/read`, revision [`PROTOCOL_VERSION`](jack_mcp::PROTOCOL_VERSION) — instead of from a
//! capture. The provenance row says which claim rests on the specification rather than a run.
//!
//! ## Result text is Jack's own
//!
//! The **model-facing result string** of both tools is unobserved. It is written here in Jack's own
//! words and claims **no parity**: provenance records it as Jack's wording, not a reproduction. A
//! later capture can pin it without this module having invented a false fidelity claim.
//!
//! ## Why the tools are not in `default_set`
//!
//! Neither tool does anything without a connected MCP server, and the tool set is built before any
//! server is reached. They are registered together with the session's server **registry** — see
//! [`resources_tool_set`] — so a session with no MCP server installed is never offered a tool that
//! can only report that it has nothing to talk to.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext, ToolSet};

/// The model-facing name of the MCP resource-listing tool.
pub const LIST_MCP_RESOURCES_TOOL_NAME: &str = "ListMcpResourcesTool";

/// The model-facing name of the MCP resource-reading tool.
pub const READ_MCP_RESOURCE_TOOL_NAME: &str = "ReadMcpResourceTool";

/// The `ListMcpResourcesTool` description — the capture verbatim (no substitution applies).
pub const LIST_MCP_RESOURCES_DESCRIPTION: &str =
    include_str!("descriptions/ListMcpResourcesTool.txt");

/// The `ReadMcpResourceTool` description — the capture verbatim (no substitution applies).
pub const READ_MCP_RESOURCE_DESCRIPTION: &str =
    include_str!("descriptions/ReadMcpResourceTool.txt");

/// A resource as a server advertises it via `resources/list` (MCP spec, `Resource`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpResourceEntry {
    /// The resource URI.
    pub uri: String,
    /// The human-readable name.
    pub name: String,
    /// The MIME type, when the server states one.
    pub mime_type: Option<String>,
    /// The description, when the server states one.
    pub description: Option<String>,
}

/// A resource's contents, as `resources/read` returns them (MCP spec, `ReadResourceResult`).
///
/// A read returns either a `text` chunk or a base64 `blob`; both are modelled so a binary resource
/// is reported rather than silently dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpResourceContent {
    /// The URI this chunk came from (the spec echoes it per contents entry).
    pub uri: String,
    /// The MIME type of this chunk, when stated.
    pub mime_type: Option<String>,
    /// The chunk payload, text or base64 blob.
    pub payload: ResourcePayload,
}

/// A resource contents chunk's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourcePayload {
    /// A `text` chunk.
    Text(String),
    /// A `blob` chunk (base64, as the wire carries it).
    Blob(String),
}

/// The one thing both resource tools need: the session's connected MCP servers.
///
/// A [`Tool`] is reached through `&self` over `Arc<dyn Tool>`, and the server set is fixed once
/// discovery has finished, so the seam is a plain `Send + Sync` handle rather than a mutable
/// registry. `jack-mcp` implements it over its `ServerSession`s; a test implements it over stubs.
///
/// `#[async_trait]` rather than native `async fn`: the registry is held as
/// `Arc<dyn McpResourceServers>`, and a native async-fn-in-trait method would make the trait
/// non-dyn-compatible — so the boxed future is what lets one tool hold the whole session's servers.
#[async_trait]
pub trait McpResourceServers: Send + Sync {
    /// The names of the servers this session has connected, in registration order.
    fn server_names(&self) -> Vec<String>;

    /// `resources/list` against one server: its advertised resources (empty when it has none).
    ///
    /// # Errors
    ///
    /// A message when the named server is not connected, or when the round fails.
    async fn list_resources(&self, server: &str) -> Result<Vec<McpResourceEntry>, String>;

    /// `resources/read` against one server for `uri`.
    ///
    /// # Errors
    ///
    /// A message when the named server is not connected, when the server reports no such
    /// resource, or when the round fails.
    async fn read_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Vec<McpResourceContent>, String>;
}

/// The `ListMcpResourcesTool` tool.
pub struct ListMcpResources {
    servers: Arc<dyn McpResourceServers>,
}

impl ListMcpResources {
    /// A listing tool over this session's connected servers.
    #[must_use]
    pub fn new(servers: Arc<dyn McpResourceServers>) -> Self {
        Self { servers }
    }
}

#[async_trait]
impl Tool for ListMcpResources {
    fn name(&self) -> &str {
        LIST_MCP_RESOURCES_TOOL_NAME
    }

    fn description(&self) -> &str {
        LIST_MCP_RESOURCES_DESCRIPTION
    }

    fn schema(&self) -> Value {
        // The capture: one optional `server` filter, no other properties.
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "server": {
                    "description": "Optional server name to filter resources by",
                    "type": "string"
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let filter = match input.get("server") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(name.clone()),
            Some(_) => return Outcome::error("ListMcpResourcesTool: `server` must be a string"),
        };

        let connected = self.servers.server_names();
        if connected.is_empty() {
            // Jack's own words, not a reproduction: see the module note.
            return Outcome::ok("No MCP servers are connected, so there are no resources to list.");
        }

        let targets: Vec<String> = match &filter {
            Some(name) => {
                if !connected.iter().any(|s| s == name) {
                    return Outcome::error(format!(
                        "ListMcpResourcesTool: no connected MCP server named `{name}`. Connected: {}.",
                        connected.join(", ")
                    ));
                }
                vec![name.clone()]
            }
            None => connected,
        };

        let mut found: Vec<(String, McpResourceEntry)> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for server in targets {
            match self.servers.list_resources(&server).await {
                Ok(resources) => {
                    found.extend(resources.into_iter().map(|r| (server.clone(), r)));
                }
                // One dead server must not hide another's resources: report it and carry on.
                Err(err) => failures.push(format!("{server}: {err}")),
            }
        }

        if found.is_empty() && !failures.is_empty() {
            return Outcome::error(format!(
                "ListMcpResourcesTool: could not list resources — {}",
                failures.join("; ")
            ));
        }

        // The spec's own shape: every resource field, plus the `server` field the captured
        // description promises, so a resource is attributable to the server that advertised it.
        let entries: Vec<Value> = found
            .iter()
            .map(|(server, r)| {
                let mut entry = json!({
                    "uri": r.uri,
                    "name": r.name,
                    "server": server,
                });
                if let Some(mime) = &r.mime_type {
                    entry["mimeType"] = json!(mime);
                }
                if let Some(description) = &r.description {
                    entry["description"] = json!(description);
                }
                entry
            })
            .collect();

        let mut content = render_list(&entries);
        if !failures.is_empty() {
            content.push_str(&format!(
                "\n\nSome servers could not be listed — {}",
                failures.join("; ")
            ));
        }
        Outcome::ok_with_data(content, json!({ "resources": entries }))
    }
}

/// The model-facing text for a listing. Jack's own wording (see the module note), shaped so each
/// resource is one line and its server is always visible.
fn render_list(entries: &[Value]) -> String {
    if entries.is_empty() {
        return "No resources were advertised by the connected MCP servers.".to_string();
    }
    let mut out = format!(
        "{} resource(s) from the connected MCP servers:",
        entries.len()
    );
    for entry in entries {
        let uri = entry["uri"].as_str().unwrap_or_default();
        let name = entry["name"].as_str().unwrap_or_default();
        let server = entry["server"].as_str().unwrap_or_default();
        let mime = entry["mimeType"].as_str().unwrap_or("unknown type");
        out.push_str(&format!("\n  {name} [{server}] {uri} ({mime})"));
    }
    out
}

/// The `ReadMcpResourceTool` tool.
pub struct ReadMcpResource {
    servers: Arc<dyn McpResourceServers>,
}

impl ReadMcpResource {
    /// A reading tool over this session's connected servers.
    #[must_use]
    pub fn new(servers: Arc<dyn McpResourceServers>) -> Self {
        Self { servers }
    }
}

#[async_trait]
impl Tool for ReadMcpResource {
    fn name(&self) -> &str {
        READ_MCP_RESOURCE_TOOL_NAME
    }

    fn description(&self) -> &str {
        READ_MCP_RESOURCE_DESCRIPTION
    }

    fn schema(&self) -> Value {
        // The capture: `server` and `uri`, both required.
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["server", "uri"],
            "properties": {
                "server": {
                    "description": "The MCP server name",
                    "type": "string"
                },
                "uri": {
                    "description": "The resource URI to read",
                    "type": "string"
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(server) = input.get("server").and_then(Value::as_str) else {
            return Outcome::error("ReadMcpResourceTool: missing required `server`");
        };
        let Some(uri) = input.get("uri").and_then(Value::as_str) else {
            return Outcome::error("ReadMcpResourceTool: missing required `uri`");
        };

        match self.servers.read_resource(server, uri).await {
            Ok(contents) => {
                let text = render_contents(uri, &contents);
                Outcome::ok_with_data(text, json!({ "contents": contents_data(&contents) }))
            }
            Err(err) => Outcome::error(format!("ReadMcpResourceTool: {err}")),
        }
    }
}

/// The model-facing text for a read: the resource's chunks, in order. Jack's own wording (see the
/// module note). A blob chunk is labelled as base64 rather than pasted as if it were text.
fn render_contents(uri: &str, contents: &[McpResourceContent]) -> String {
    if contents.is_empty() {
        return format!("The resource {uri} returned no contents.");
    }
    let mut out = format!("Contents of {uri}:");
    for chunk in contents {
        let mime = chunk.mime_type.as_deref().unwrap_or("unknown type");
        match &chunk.payload {
            ResourcePayload::Text(text) => {
                out.push_str(&format!("\n\n[{mime}]\n{text}"));
            }
            ResourcePayload::Blob(blob) => {
                out.push_str(&format!("\n\n[{mime}] (binary resource, base64)\n{blob}"));
            }
        }
    }
    out
}

/// The structured payload for a read: the spec's `contents` array, one object per chunk.
fn contents_data(contents: &[McpResourceContent]) -> Vec<Value> {
    contents
        .iter()
        .map(|chunk| {
            let mut entry = json!({ "uri": chunk.uri });
            if let Some(mime) = &chunk.mime_type {
                entry["mimeType"] = json!(mime);
            }
            match &chunk.payload {
                ResourcePayload::Text(text) => entry["text"] = json!(text),
                ResourcePayload::Blob(blob) => entry["blob"] = json!(blob),
            }
            entry
        })
        .collect()
}

/// The set of MCP resource tools for a session whose connected servers are `servers`.
///
/// Empty when nothing is connected: a session with no MCP server must not advertise a tool whose
/// only possible answer is that there is nothing to read.
#[must_use]
pub fn resources_tool_set(servers: Arc<dyn McpResourceServers>) -> ToolSet {
    let mut set = ToolSet::new();
    if servers.server_names().is_empty() {
        return set;
    }
    set.register(Arc::new(ListMcpResources::new(servers.clone())));
    set.register(Arc::new(ReadMcpResource::new(servers)));
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A stub registry: one server, one resource, recording the calls it received.
    struct Stub {
        calls: Mutex<Vec<String>>,
        resources: Vec<McpResourceEntry>,
    }

    impl Stub {
        fn new(resources: Vec<McpResourceEntry>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                resources,
            }
        }
    }

    #[async_trait]
    impl McpResourceServers for Stub {
        fn server_names(&self) -> Vec<String> {
            vec!["probe".to_string()]
        }
        async fn list_resources(&self, server: &str) -> Result<Vec<McpResourceEntry>, String> {
            self.calls.lock().unwrap().push(format!("list:{server}"));
            Ok(self.resources.clone())
        }

        async fn read_resource(
            &self,
            server: &str,
            uri: &str,
        ) -> Result<Vec<McpResourceContent>, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("read:{server}:{uri}"));
            Ok(vec![McpResourceContent {
                uri: uri.to_string(),
                mime_type: Some("text/plain".into()),
                payload: ResourcePayload::Text("hello-resource body".into()),
            }])
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: "/w".into(),
            cwd: "/w".into(),
            call_id: "c1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn entry() -> McpResourceEntry {
        McpResourceEntry {
            uri: "probe://hello".into(),
            name: "hello-resource".into(),
            mime_type: Some("text/plain".into()),
            description: None,
        }
    }

    /// The shipped bytes are the capture: a paraphrase reds here as well as in the Python gate.
    #[test]
    fn descriptions_are_the_captured_text() {
        assert!(LIST_MCP_RESOURCES_DESCRIPTION.starts_with("\nList available resources"));
        assert!(LIST_MCP_RESOURCES_DESCRIPTION
            .ends_with("resources from all servers will be returned.\n"));
        assert_eq!(LIST_MCP_RESOURCES_DESCRIPTION.len(), 351);
        assert!(READ_MCP_RESOURCE_DESCRIPTION.starts_with("\nReads a specific resource"));
        assert_eq!(READ_MCP_RESOURCE_DESCRIPTION.len(), 234);
    }

    /// The advertised definition is the captured one, field for field.
    #[test]
    fn definitions_match_the_capture() {
        let servers = Arc::new(Stub::new(vec![entry()]));
        let list = ListMcpResources::new(servers.clone());
        assert_eq!(list.name(), "ListMcpResourcesTool");
        assert_eq!(list.schema()["properties"]["server"]["type"], "string");
        assert!(
            list.schema().get("required").is_none(),
            "`server` is optional"
        );

        let read = ReadMcpResource::new(servers);
        assert_eq!(read.name(), "ReadMcpResourceTool");
        assert_eq!(read.schema()["required"][0], "server");
        assert_eq!(read.schema()["required"][1], "uri");
        assert_eq!(
            read.schema()["additionalProperties"],
            serde_json::json!(false)
        );
    }

    #[tokio::test]
    async fn listing_reports_every_resource_with_its_server() {
        let stub = Arc::new(Stub::new(vec![entry()]));
        let tool = ListMcpResources::new(stub.clone());
        let out = tool.call(json!({}), &ctx()).await;
        let Outcome::Ok { content, data } = out else {
            panic!("expected Ok, got {out:?}");
        };
        // Jack's own wording — the resource, its server, its uri and type must all be visible.
        assert!(content.contains("hello-resource"), "{content}");
        assert!(content.contains("probe://hello"), "{content}");
        assert!(content.contains("[probe]"), "{content}");
        assert!(content.contains("text/plain"), "{content}");
        // Structured payload: the spec's fields plus the captured `server` field.
        let resources = data.unwrap()["resources"].clone();
        assert_eq!(resources[0]["server"], "probe");
        assert_eq!(resources[0]["uri"], "probe://hello");
        assert_eq!(stub.calls.lock().unwrap().as_slice(), ["list:probe"]);
    }

    #[tokio::test]
    async fn the_server_filter_narrows_the_round_and_an_unknown_name_is_an_error() {
        let stub = Arc::new(Stub::new(vec![entry()]));
        let tool = ListMcpResources::new(stub.clone());
        tool.call(json!({ "server": "probe" }), &ctx()).await;
        assert_eq!(stub.calls.lock().unwrap().as_slice(), ["list:probe"]);

        let out = tool.call(json!({ "server": "nope" }), &ctx()).await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("no connected MCP server named `nope`"),
                    "{message}"
                );
                // The error names what IS available, so the model can retry correctly.
                assert!(message.contains("probe"), "{message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
        // The unknown filter never reached a server.
        assert_eq!(stub.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn reading_returns_the_chunk_text_and_its_structured_form() {
        let stub = Arc::new(Stub::new(vec![entry()]));
        let tool = ReadMcpResource::new(stub.clone());
        let out = tool
            .call(json!({ "server": "probe", "uri": "probe://hello" }), &ctx())
            .await;
        let Outcome::Ok { content, data } = out else {
            panic!("expected Ok, got {out:?}");
        };
        assert!(content.contains("hello-resource body"), "{content}");
        assert!(content.contains("probe://hello"), "{content}");
        assert_eq!(data.unwrap()["contents"][0]["text"], "hello-resource body");
        assert_eq!(
            stub.calls.lock().unwrap().as_slice(),
            ["read:probe:probe://hello"]
        );
    }

    #[tokio::test]
    async fn reading_requires_both_parameters() {
        let stub = Arc::new(Stub::new(vec![entry()]));
        let tool = ReadMcpResource::new(stub.clone());
        for input in [
            json!({}),
            json!({ "server": "probe" }),
            json!({ "uri": "u" }),
        ] {
            let out = tool.call(input.clone(), &ctx()).await;
            assert!(
                matches!(out, Outcome::Error { .. }),
                "{input} must be an error, got {out:?}"
            );
        }
        assert!(
            stub.calls.lock().unwrap().is_empty(),
            "no round was attempted"
        );
    }

    /// A session with no MCP server gets no resource tools at all — the vacuity guard against
    /// advertising a tool that can only say it has nothing to talk to.
    #[test]
    fn no_connected_server_registers_no_resource_tools() {
        struct None2;
        #[async_trait]
        impl McpResourceServers for None2 {
            fn server_names(&self) -> Vec<String> {
                Vec::new()
            }
            async fn list_resources(&self, _server: &str) -> Result<Vec<McpResourceEntry>, String> {
                Err("none".into())
            }
            async fn read_resource(
                &self,
                _server: &str,
                _uri: &str,
            ) -> Result<Vec<McpResourceContent>, String> {
                Err("none".into())
            }
        }
        let set = resources_tool_set(Arc::new(None2));
        assert!(
            set.is_empty(),
            "no server → no tools: {:?}",
            set.names().collect::<Vec<_>>()
        );

        let set = resources_tool_set(Arc::new(Stub::new(vec![entry()])));
        let names: Vec<&str> = set.names().collect();
        assert_eq!(
            names,
            ["ListMcpResourcesTool", "ReadMcpResourceTool"],
            "both tools, in name order"
        );
    }

    #[tokio::test]
    async fn a_blob_chunk_is_labelled_rather_than_pasted_as_text() {
        let contents = vec![McpResourceContent {
            uri: "probe://bin".into(),
            mime_type: Some("application/octet-stream".into()),
            payload: ResourcePayload::Blob("aGVsbG8=".into()),
        }];
        let text = render_contents("probe://bin", &contents);
        assert!(text.contains("base64"), "{text}");
        assert!(text.contains("aGVsbG8="), "{text}");
        let data = contents_data(&contents);
        assert_eq!(data[0]["blob"], "aGVsbG8=");
        assert!(
            data[0].get("text").is_none(),
            "a blob carries no text field"
        );
    }
}
