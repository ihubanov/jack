//! The permission-gated tool-call path (issue #31).
//!
//! Wires `jack-perm`'s policy in front of the `jack-tools` registry: a tool call is
//! **consulted against the permission engine before the tool runs**, and a denial returns
//! [`Outcome::Denied`] without executing anything. This is the call site where the mapping
//! `jack-perm::Decision → Outcome` lives, so `jack-core`'s `ToolRunner` seam stays free of a
//! permission dependency.
//!
//! ## Observed contract
//!
//! `docs/spec/perm/permission-model.md`: a denied call must **not** execute and must surface a
//! denial to the model (the observed outcome is a `tool_result` with `is_error: true` carrying
//! the denial text). A call to a name that is not registered mirrors the observed
//! "No such tool available: <name>" outcome (`deny-outcomes.json`, `tool-unavailable`).
//!
//! ## `Ask`
//!
//! `Decision::Ask` requires a human, and this path installs no approver: it **fails closed** —
//! rendered as a [`Outcome::Denied`] — rather than running unprompted. The interactive TUI does
//! not reach this branch: it wraps its policy engine so `Ask` escalates to the permission dialog
//! and the human's answer comes back as `Allow`/`Deny` (`jack-cli`'s `UiEngine`, #247). Only an
//! unwrapped engine (`-p`, headless) lands here.

use std::path::PathBuf;
use std::sync::Arc;

use jack_perm::{Decision, PermissionContext, PermissionEngine, PermissionRequest, WorkspaceTrust};
use serde_json::Value;

use crate::{Outcome, ToolContext, ToolSet};

/// A tool registry plus the policy that gates it.
pub struct ToolRuntime {
    tools: ToolSet,
    engine: Arc<dyn PermissionEngine>,
    workspace_root: PathBuf,
    trust: WorkspaceTrust,
}

impl ToolRuntime {
    /// Build a runtime over `tools`, judged by `engine` for the workspace at `workspace_root`.
    pub fn new(
        tools: ToolSet,
        engine: Arc<dyn PermissionEngine>,
        workspace_root: impl Into<PathBuf>,
        trust: WorkspaceTrust,
    ) -> Self {
        Self {
            tools,
            engine,
            workspace_root: workspace_root.into(),
            trust,
        }
    }

    /// The registry this runtime dispatches to.
    #[must_use]
    pub fn tools(&self) -> &ToolSet {
        &self.tools
    }

    /// Invoke a tool by name, consulting the permission engine first.
    ///
    /// - unknown tool → [`Outcome::Error`] (`No such tool available: <name>`);
    /// - policy `Deny` / `Ask` → [`Outcome::Denied`] (the tool never runs; an `Ask` lands here
    ///   only when no approver is installed — the interactive TUI wraps its engine, see above);
    /// - policy `Allow` → dispatch to the tool.
    pub async fn invoke(&self, name: &str, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(tool) = self.tools.get(name) else {
            return Outcome::error(format!("No such tool available: {name}"));
        };

        let request = PermissionRequest {
            // #273: the ask is identified by the model's call id, carried on the context that
            // every runner constructs. Never `String::new()` here — an empty id would collide
            // two asks for the same tool.
            call_id: ctx.call_id.clone(),
            tool: name.to_string(),
            input: input.clone(),
        };
        let perm_ctx = PermissionContext {
            workspace_root: self.workspace_root.clone(),
            trust: self.trust,
        };

        match self.engine.evaluate(&request, &perm_ctx).await {
            Decision::Allow => tool.call(input, ctx).await,
            Decision::Deny { reason } => Outcome::Denied { reason },
            // No approver here (see module docs) — fail closed rather than run unprompted.
            Decision::Ask { reason } => Outcome::Denied {
                reason: format!("{reason} (no interactive approver available; denied)"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext, ToolSet};
    use async_trait::async_trait;
    use jack_perm::{
        DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest,
        WorkspaceTrust,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A tool that records how many times it actually ran.
    struct Counting {
        runs: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for Counting {
        fn name(&self) -> &str {
            "Counting"
        }
        fn description(&self) -> &str {
            "records invocations"
        }
        fn schema(&self) -> Value {
            json!({"type": "object"})
        }
        async fn call(&self, _input: Value, _ctx: &ToolContext) -> Outcome {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Outcome::ok("ran")
        }
    }

    /// An engine that returns a fixed decision.
    struct Fixed(Decision);

    #[async_trait]
    impl PermissionEngine for Fixed {
        async fn evaluate(&self, _req: &PermissionRequest, _ctx: &PermissionContext) -> Decision {
            self.0.clone()
        }
        fn dangerous_patterns(&self) -> &[DangerousPattern] {
            &[]
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "rt".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
        }
    }

    fn runtime(decision: Decision, runs: Arc<AtomicUsize>) -> ToolRuntime {
        let mut set = ToolSet::new();
        set.register(Arc::new(Counting { runs }));
        ToolRuntime::new(
            set,
            Arc::new(Fixed(decision)),
            std::env::temp_dir(),
            WorkspaceTrust::Trusted,
        )
    }

    /// #273: the request handed to the policy engine must carry the context's call id. This is
    /// the producer seam — an empty id here is what made every ask indistinguishable downstream.
    #[tokio::test]
    async fn permission_request_carries_the_context_call_id() {
        struct Recording(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

        #[async_trait]
        impl PermissionEngine for Recording {
            async fn evaluate(
                &self,
                request: &PermissionRequest,
                _ctx: &PermissionContext,
            ) -> Decision {
                self.0.lock().unwrap().push(request.call_id.clone());
                Decision::Deny {
                    reason: "recorded".into(),
                }
            }
            fn dangerous_patterns(&self) -> &[DangerousPattern] {
                &[]
            }
        }

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut set = ToolSet::new();
        set.register(Arc::new(Counting {
            runs: Arc::new(AtomicUsize::new(0)),
        }));
        let rt = ToolRuntime::new(
            set,
            Arc::new(Recording(seen.clone())),
            std::env::temp_dir(),
            WorkspaceTrust::Trusted,
        );
        let _ = rt.invoke("Counting", json!({}), &ctx()).await;
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["rt"],
            "the policy must see the same id the caller put on the ToolContext"
        );
    }

    #[tokio::test]
    async fn allowed_call_runs_the_tool() {
        let runs = Arc::new(AtomicUsize::new(0));
        let rt = runtime(Decision::Allow, runs.clone());
        let out = rt.invoke("Counting", json!({}), &ctx()).await;
        assert_eq!(out, Outcome::ok("ran"));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn denied_call_does_not_execute_and_surfaces_the_reason() {
        let runs = Arc::new(AtomicUsize::new(0));
        let rt = runtime(
            Decision::Deny {
                reason: "Permission to use Bash has been denied.".into(),
            },
            runs.clone(),
        );
        let out = rt.invoke("Counting", json!({}), &ctx()).await;
        assert_eq!(
            out,
            Outcome::Denied {
                reason: "Permission to use Bash has been denied.".into()
            }
        );
        // The decisive assertion: a denied tool never ran.
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn ask_fails_closed_without_running() {
        let runs = Arc::new(AtomicUsize::new(0));
        let rt = runtime(
            Decision::Ask {
                reason: "confirm".into(),
            },
            runs.clone(),
        );
        let out = rt.invoke("Counting", json!({}), &ctx()).await;
        assert!(matches!(out, Outcome::Denied { .. }));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unknown_tool_is_no_such_tool_available() {
        let runs = Arc::new(AtomicUsize::new(0));
        let rt = runtime(Decision::Allow, runs);
        let out = rt.invoke("Nope", json!({}), &ctx()).await;
        match out {
            Outcome::Error { message } => assert!(message.contains("No such tool available")),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn end_to_end_with_the_bash_tool_denies_and_runs() {
        // Wire the real Bash tool through the gate: an allowed `printf` runs; the same runtime
        // under a deny never produces output.
        let mut set = ToolSet::new();
        set.register(Arc::new(crate::Bash::new()));

        let allow = ToolRuntime::new(
            set,
            Arc::new(Fixed(Decision::Allow)),
            std::env::temp_dir(),
            WorkspaceTrust::Trusted,
        );
        let out = allow
            .invoke("Bash", json!({"command": "printf gated-ok"}), &ctx())
            .await;
        assert!(matches!(out, Outcome::Ok { ref content, .. } if content.contains("gated-ok")));

        let mut set2 = ToolSet::new();
        set2.register(Arc::new(crate::Bash::new()));
        let deny = ToolRuntime::new(
            set2,
            Arc::new(Fixed(Decision::Deny {
                reason: "denied by rule".into(),
            })),
            std::env::temp_dir(),
            WorkspaceTrust::Trusted,
        );
        let out = deny
            .invoke("Bash", json!({"command": "printf should-not-run"}), &ctx())
            .await;
        assert!(matches!(out, Outcome::Denied { .. }));
    }
}
