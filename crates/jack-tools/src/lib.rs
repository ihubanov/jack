//! # jack-tools — the `Tool` seam
//!
//! This crate owns Jack's [`Tool`] trait and the value types a tool call moves through:
//! the [`ToolContext`] it is given and the [`Outcome`] it returns. Every built-in tool
//! (Read/Write/Edit/Grep/Glob/WebFetch/Bash/Todo) *and* every tool bridged from an MCP
//! server implements this same trait, so built-ins, MCP tools, and subagents compose
//! uniformly — see `JACK_REWRITE_PLAN.md` §5.
//!
//! ## What is (and is not) here
//!
//! This is a **contract skeleton only**. It fixes the *shape* of the seam; it invents no
//! behavior. There are no built-in tools in this crate yet — those land at M2 against the
//! captured tool fixtures.
//!
//! ## Where permission lives
//!
//! The tool does **not** decide whether it is allowed to run. Permission is a separate
//! concern owned by `jack-perm`; [`ToolRuntime`] consults its engine *before* calling
//! [`Tool::call`] and turns a denial into [`Outcome::Denied`]. `jack-tools` therefore
//! depends on `jack-perm` (a leaf) but **not** on `jack-core`: the mapping
//! `jack-perm::Decision → Outcome` lives here (the call site), so `jack-core`'s
//! `ToolRunner` seam stays free of a permission dependency.
//!
//! ## Clean-room note
//!
//! This trait is Jack's own design (§5 names `Tool` as a seam). It reproduces no specific
//! reference behavior, so it carries no fixture. The per-tool *behavior* a built-in must
//! match is captured later, per tool, against the running reference CLI — see
//! `docs/provenance.md`.

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Identifier for a single tool invocation, echoed back by the model's wire protocol.
pub type CallId = String;

/// A tool's stable name, unique within a [`ToolSet`].
pub type ToolName = String;

/// The execution context handed to every [`Tool::call`].
///
/// Deliberately small: a tool needs to know *where* it may act (the workspace root and the
/// current directory) and *which* call it is serving. Anything that is policy — what the
/// tool is allowed to touch — is decided before the call, not passed in here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolContext {
    /// Absolute path to the workspace root. Filesystem tools confine themselves here.
    pub workspace_root: PathBuf,
    /// The process working directory the call should treat as "here".
    pub cwd: PathBuf,
    /// The id of this invocation, for correlation with the wire protocol and the UI.
    pub call_id: CallId,
}

/// The result of a tool invocation.
///
/// This is the tool layer's own outcome. `jack-tui` carries a structurally similar
/// `ToolOutcome` for *display*; that one exists so the UI crate need not depend on this
/// crate, and `jack-core` maps between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    /// The tool ran and produced output.
    Ok {
        /// Human-readable output.
        content: String,
        /// Optional structured payload (e.g. for `--output-format stream-json`).
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// The tool ran and failed.
    Error {
        /// Failure message, fed back to the model.
        message: String,
    },
    /// The call was denied by the permission layer; the tool never ran.
    Denied {
        /// Why it was denied, fed back to the model.
        reason: String,
    },
}

impl Outcome {
    /// A successful outcome with human-readable content and no structured payload.
    #[must_use]
    pub fn ok(content: impl Into<String>) -> Self {
        Outcome::Ok {
            content: content.into(),
            data: None,
        }
    }

    /// A successful outcome with both content and a structured payload.
    #[must_use]
    pub fn ok_with_data(content: impl Into<String>, data: Value) -> Self {
        Outcome::Ok {
            content: content.into(),
            data: Some(data),
        }
    }

    /// A failed outcome.
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Outcome::Error {
            message: message.into(),
        }
    }

    /// A denied outcome.
    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        Outcome::Denied {
            reason: reason.into(),
        }
    }

    /// Whether this outcome was a success.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, Outcome::Ok { .. })
    }
}

/// The contract every built-in and every MCP tool implements.
///
/// Implementations are reached through `&self` (held as `Arc<dyn Tool>`) and must be
/// `Send + Sync`, because the runtime may dispatch calls from concurrent tasks. A tool
/// that needs mutable state keeps it behind its own synchronisation.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The tool's stable name, as it appears in the model's tool list.
    fn name(&self) -> &str;

    /// A one-line description shown to the model alongside the schema.
    fn description(&self) -> &str;

    /// The tool's input schema, as a JSON Schema object.
    ///
    /// Returned by value rather than as a reference so implementations may build it
    /// (e.g. from a struct via a derive) without caching it.
    fn schema(&self) -> Value;

    /// Execute one call.
    ///
    /// `input` is the raw JSON the model supplied, to be validated against [`Tool::schema`]
    /// by the caller or the tool. Errors are returned *as* [`Outcome::Error`] — the trait
    /// deliberately does not return a `Result`, so a failed tool call is a normal value the
    /// loop feeds back to the model rather than a Rust-level error.
    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome;
}

/// An ordered-by-name registry of the tools available to a session.
///
/// This is the composition seam: built-ins and MCP-bridged tools are registered here and
/// become indistinguishable to the runtime. Discovery (name → tool) and presentation
/// ([`ToolSet::definitions`]) live here; dispatch policy does not.
#[derive(Default)]
pub struct ToolSet {
    tools: BTreeMap<ToolName, Arc<dyn Tool>>,
}

impl ToolSet {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool, replacing any existing tool of the same name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Look up a tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// The names of every registered tool, in sorted order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// How many tools are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tools are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// The model-facing tool definitions: `{ name, description, input_schema }` per tool.
    ///
    /// Pure shape marshalling — the same three fields every tool already carries, packaged
    /// the way the wire protocol expects them.
    #[must_use]
    pub fn definitions(&self) -> Vec<Value> {
        self.tools
            .values()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name(),
                    "description": tool.description(),
                    "input_schema": tool.schema(),
                })
            })
            .collect()
    }
}

mod bash;
mod edit;
mod glob;
#[cfg(feature = "grep-tool")]
mod grep;
mod ledger;
mod read;
mod runtime;
mod todo;
mod webfetch;
mod write;

pub use bash::Bash;
pub use edit::Edit;
pub use glob::Glob;
#[cfg(feature = "grep-tool")]
pub use grep::Grep;
pub use ledger::{new_ledger, ReadLedger};
pub use read::Read;
pub use runtime::ToolRuntime;
pub use todo::TodoWrite;
pub use webfetch::WebFetch;
pub use write::Write;

/// The default built-in tool set: the M1 walking-skeleton [`Bash`] tool plus the M2 filesystem
/// tools ([`Read`], [`Glob`], [`Write`], [`Edit`]). `Read`/`Write`/`Edit` share one session
/// [`ReadLedger`] so the read-before-edit precondition holds. The rest land behind the same
/// [`Tool`] trait.
#[must_use]
pub fn default_set() -> ToolSet {
    let ledger = ledger::new_ledger();
    let mut set = ToolSet::new();
    set.register(Arc::new(Bash::new()));
    set.register(Arc::new(Read::new(ledger.clone())));
    set.register(Arc::new(Glob::new()));
    set.register(Arc::new(Edit::new(ledger.clone())));
    set.register(Arc::new(Write::new(ledger)));
    #[cfg(feature = "grep-tool")]
    set.register(Arc::new(Grep::new()));
    set.register(Arc::new(TodoWrite::new()));
    set.register(Arc::new(WebFetch::new()));
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trivial test tool — proves the trait is implementable and the registry works.
    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "Returns its input verbatim."
        }

        fn schema(&self) -> Value {
            serde_json::json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            })
        }

        async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
            match input.get("text").and_then(Value::as_str) {
                Some(text) => Outcome::ok(format!("{}:{text}", ctx.call_id)),
                None => Outcome::error("missing `text`"),
            }
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "c1".into(),
        }
    }

    #[tokio::test]
    async fn registry_dispatches_by_name() {
        let mut set = ToolSet::new();
        set.register(Arc::new(Echo));
        assert_eq!(set.len(), 1);

        let tool = set.get("echo").expect("registered");
        let out = tool.call(serde_json::json!({ "text": "hi" }), &ctx()).await;
        assert_eq!(out, Outcome::ok("c1:hi"));
        assert!(set.get("nope").is_none());
    }

    #[test]
    fn definitions_carry_the_three_wire_fields() {
        let mut set = ToolSet::new();
        set.register(Arc::new(Echo));
        let defs = set.definitions();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0]["name"], "echo");
        assert_eq!(defs[0]["input_schema"]["required"][0], "text");
    }

    #[test]
    fn outcome_wire_shape_is_tagged_and_snake_case() {
        let json = serde_json::to_value(Outcome::denied("outside workspace")).unwrap();
        assert_eq!(json["status"], "denied");
        assert_eq!(json["reason"], "outside workspace");
    }
}
