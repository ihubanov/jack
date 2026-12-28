//! # jack-perm — the permission seam
//!
//! This crate owns Jack's permission vocabulary: the three-way [`Decision`] (allow / deny /
//! ask), [`WorkspaceTrust`], the declarative [`PermissionRule`] and [`DangerousPattern`]
//! shapes, and the [`PermissionEngine`] interface that judges a proposed tool call.
//!
//! ## What is (and is not) here
//!
//! The vocabulary (the seam) plus a concrete [`RulesEngine`] (in `rules.rs`, issue #43)
//! that matches by tool name or the wildcard `"*"` with `Deny` beating `Allow`. What is
//! *not* reproduced is named in that module's scope: the scoped pattern grammar
//! (`Bash(echo:*)`), specificity among same-kind rules, and the `Ask` ordering (§8).
//!
//! ## The boundary with `jack-tui`
//!
//! [`Decision`] here is **policy's** verdict. When policy says [`Decision::Ask`], the tool
//! runtime (in `jack-core`) escalates to the UI, and `jack-tui`'s `PermissionDecision`
//! (`Allow` / `AllowAlways` / `Deny`) is the **human's answer** to that escalation. The two
//! are related but distinct layers — this crate never models a human's reply, and the UI
//! crate never models policy.
//!
//! ## Clean-room note
//!
//! This contract is Jack's own design (§5 names the permission model as a seam). It
//! reproduces no behaviour of another implementation, so it carries no fixture. The *behavior* a
//! rule must produce is captured against the shipped CLI — see `docs/provenance.md`.

#![deny(missing_docs)]

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod builtin_redirect;
mod credentials;
mod egress_origin;
pub mod home;
mod no_local_build;
pub mod peer_origin;
mod readonly;
pub mod recall_origin;
mod remote_shim;
mod rules;
mod ssh_guard;
// #875: the read-budget classifier judges a shell command line and needs the same heredoc grammar
// the guard already has, rather than a second parser that can drift from it.
pub use ssh_guard::{split_heredocs, Heredoc};
mod verification;
mod write_scope;
pub use builtin_redirect::{
    redirect_tools_for_reason, refused_rule, unrefused_nap, BuiltinRedirectEngine, RedirectRule,
    ALLOW_SHELL_MARKER, BROWSER_REDIRECT_REASON, BROWSER_REDIRECT_TOOLS,
    BUILTIN_REDIRECT_DENIAL_PREFIX, POLL_REDIRECT_REASON, POLL_REDIRECT_TOOLS,
};
pub use credentials::{
    CredentialStoreEngine, CREDENTIAL_STORE_DENIAL_PREFIX, CREDENTIAL_STORE_DENIAL_REASON,
};
pub use egress_origin::{egress_gate_question, EgressOriginEngine, EGRESS_ORIGIN_ASK_PREFIX};
pub use no_local_build::{
    local_build_allow_listed, local_build_denial_reason, local_build_forbidden, local_build_hit,
    local_build_hit_with_allow, LocalBuildEngine, LOCAL_BUILD_ALLOW_ENV,
    LOCAL_BUILD_ALLOW_ENV_KEYS, LOCAL_BUILD_DENIAL_PREFIX, LOCAL_BUILD_ENV, LOCAL_BUILD_ENV_KEYS,
    LOCAL_BUILD_POLICY, LOCAL_BUILD_REMOTE_PATH,
};
pub use readonly::{
    git_is_read_only, has_write_option, is_descriptor_word, is_read_only_command, ssh_is_read_only,
    writes_via_redirection, NoNestedJackEngine, ReadOnlyBashEngine, NESTED_JACK_REFUSAL,
    READ_ONLY_COMMANDS, READ_ONLY_FENCE_REFUSED_PREFIX,
};
pub use remote_shim::{
    apply_if_armed, local_build_evasion_note, local_build_evasion_probe, session_shim,
    EvasionProbe, EVASION_NOTE_PREFIX, GUARDED_TOOLS, NO_REAL_BINARY_EXIT, REFUSED_EXIT,
    SHIM_DIR_NAME,
};
pub use ssh_guard::{SshPolicy, SshRefusal, DEFAULT_ALLOW_HOSTS, SSH_ALLOW_HOSTS_ENV};
pub use verification::VerificationBashEngine;
pub use write_scope::{
    protected_root_for, write_roots_of, WriteScopeEngine, WRITE_SCOPE_ASK_PREFIX,
    WRITE_SCOPE_PROTECTED_PREFIX, WRITE_SCOPE_UNRESOLVABLE_PREFIX,
};

pub use rules::RulesEngine;

/// Policy's verdict on a proposed action: allow it, deny it, or ask the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// Run the action without prompting.
    Allow,
    /// Refuse the action; the tool does not run.
    Deny {
        /// Why it was denied, surfaced to the user and fed back to the model.
        reason: String,
    },
    /// Escalate to the user before the action runs.
    Ask {
        /// Why the user is being asked.
        reason: String,
    },
}

/// Whether the workspace (project folder) is trusted.
///
/// An untrusted workspace is the posture that makes destructive actions prompt rather than
/// proceed. The exact rules a trusted workspace relaxes are policy, filled in at M2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrust {
    /// The workspace has not been trusted (the default).
    Untrusted,
    /// The user has trusted this workspace.
    Trusted,
}

/// A proposed tool call awaiting a permission verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// The model's tool-call id for this invocation (#273).
    ///
    /// This is the identity of the ask, not a label: a consumer that keys an answer by call id
    /// must be able to tell two asks for the same tool apart. It is threaded from the turn loop
    /// through every caller; an empty value is a producer defect, never a legal "anonymous"
    /// request.
    pub call_id: String,
    /// The name of the tool being proposed.
    pub tool: String,
    /// The raw arguments the model supplied.
    pub input: Value,
}

/// Where a request originates and under what trust — the context policy is judged against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionContext {
    /// Absolute path to the workspace root.
    pub workspace_root: PathBuf,
    /// Whether that workspace is trusted.
    pub trust: WorkspaceTrust,
}

/// A declarative permission rule: for a tool, the verdict to apply.
///
/// `tool` is an exact name or the wildcard `"*"`. Name/wildcard matching with `Deny`
/// beating `Allow` is implemented (`rules.rs`); specificity and argument conditions are
/// not (see that module's scope). This is the rule's shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRule {
    /// The tool name this rule applies to, or `"*"` for all tools.
    pub tool: String,
    /// The verdict to apply when the rule matches.
    pub action: Decision,
    /// Optional human note explaining the rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A named dangerous pattern the engine watches for (e.g. a destructive shell command).
///
/// The pattern carries its identity and the verdict to apply when it matches; how it
/// *matches* is engine behavior, filled in at M2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DangerousPattern {
    /// Stable identifier for the pattern.
    pub id: String,
    /// Human-readable description of what it detects.
    pub description: String,
    /// The verdict to apply when the pattern matches (conventionally `Deny` or `Ask`).
    pub action: Decision,
}

/// A static, in-memory list of rules.
///
/// Pure data — the carrier an engine reads. No matching semantics are attached here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ruleset {
    /// The rules, in declaration order.
    pub rules: Vec<PermissionRule>,
}

/// The policy interface: judge a request, and expose the dangerous patterns in play.
///
/// Implementations are held as `Arc<dyn PermissionEngine>` and reached through `&self`, so
/// they must be `Send + Sync`. The concrete engine ships at M2.
#[async_trait]
pub trait PermissionEngine: Send + Sync {
    /// Judge a proposed action against the context.
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision;

    /// The dangerous patterns this engine watches for.
    fn dangerous_patterns(&self) -> &[DangerousPattern];

    /// Record that the human answered a prompt the engine escalated with [`Decision::Ask`] (#T-43).
    ///
    /// The interactive engine calls this when its dialog resolves, passing the **same request**
    /// that was asked about so the implementor can key an effect on the request's identity. The
    /// default is a no-op; the mode-aware engine in `jack-cli` uses it to latch plan approval.
    fn note_permission_answer(&self, request: &PermissionRequest, approved: bool) {
        let _ = (request, approved);
    }
}

/// Where workspace trust is read from (and, in a fuller impl, persisted).
///
/// Kept as a trait so trust storage — a settings file today, something else later — is not
/// baked into the model.
pub trait TrustStore: Send + Sync {
    /// The trust posture for a workspace root.
    fn trust_for(&self, root: &Path) -> WorkspaceTrust;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_wire_shape_is_tagged_and_snake_case() {
        assert_eq!(
            serde_json::to_value(Decision::Allow).unwrap(),
            serde_json::json!({ "decision": "allow" })
        );
        assert_eq!(
            serde_json::to_value(Decision::Ask {
                reason: "writes outside workspace".into()
            })
            .unwrap(),
            serde_json::json!({ "decision": "ask", "reason": "writes outside workspace" })
        );
    }

    #[test]
    fn ruleset_carries_rules_and_roundtrips() {
        let set = Ruleset {
            rules: vec![PermissionRule {
                tool: "Bash".into(),
                action: Decision::Deny {
                    reason: "blocked".into(),
                },
                note: Some("no shell".into()),
            }],
        };
        let json = serde_json::to_string(&set).unwrap();
        assert_eq!(serde_json::from_str::<Ruleset>(&json).unwrap(), set);
    }

    #[test]
    fn trust_is_snake_case() {
        assert_eq!(
            serde_json::to_value(WorkspaceTrust::Untrusted).unwrap(),
            serde_json::json!("untrusted")
        );
    }
}
