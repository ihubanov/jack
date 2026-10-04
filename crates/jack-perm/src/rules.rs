//! A minimal rules engine (M1) — [`RulesEngine`].
//!
//! The `ToolRuntime` call path (issue #31) needs a concrete [`PermissionEngine`] so that a
//! **real** model-issued tool call is actually gated (not just allowed by a test double).
//! `RulesEngine` is that engine for M1: first matching rule wins (declaration order), a rule
//! matches by exact tool name or the wildcard `"*"`, and the default when nothing matches is
//! [`Decision::Allow`].
//!
//! ## Scope (M1 subset — deferred, not inferred)
//!
//! `docs/spec/perm/permission-model.md` §2/§3 observes richer behaviour that this subset does
//! **not** reproduce yet, and which lands at M2:
//! - the **scoped pattern** grammar (`Bash(echo:*)`) — refuses only the matching *invocation*;
//! - the bare-name "**tool-unavailable**" *discovery* semantics (§3.1: a bare `Bash` deny
//!   removes the tool from the set, "No such tool available") — here a bare-name deny returns a
//!   [`Decision::Deny`], which the runtime surfaces as a denial;
//! - rule **precedence/specificity** beyond first-match, and argument conditions.

use async_trait::async_trait;

use crate::{
    DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest, Ruleset,
};

/// A first-match rules engine over a [`Ruleset`]; the default is [`Decision::Allow`].
#[derive(Debug, Clone, Default)]
pub struct RulesEngine {
    rules: Ruleset,
}

impl RulesEngine {
    /// An engine over the given ruleset.
    #[must_use]
    pub fn new(rules: Ruleset) -> Self {
        Self { rules }
    }

    /// An engine with no rules — every call is allowed (the permissive M1 posture).
    #[must_use]
    pub fn allow_all() -> Self {
        Self::default()
    }

    /// The rules this engine matches, in declaration order.
    #[must_use]
    pub fn rules(&self) -> &Ruleset {
        &self.rules
    }
}

#[async_trait]
impl PermissionEngine for RulesEngine {
    /// The first rule whose `tool` is an exact match for the request's tool or the wildcard
    /// `"*"`; [`Decision::Allow`] when no rule matches.
    async fn evaluate(&self, request: &PermissionRequest, _ctx: &PermissionContext) -> Decision {
        self.rules
            .rules
            .iter()
            .find(|rule| rule.tool == "*" || rule.tool == request.tool)
            .map(|rule| rule.action.clone())
            .unwrap_or(Decision::Allow)
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PermissionRule, WorkspaceTrust};
    use serde_json::json;
    use std::path::PathBuf;

    fn req(tool: &str) -> PermissionRequest {
        PermissionRequest {
            tool: tool.into(),
            input: json!({ "command": "echo hi" }),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: WorkspaceTrust::Untrusted,
        }
    }

    fn deny(tool: &str) -> PermissionRule {
        PermissionRule {
            tool: tool.into(),
            action: Decision::Deny {
                reason: format!("{tool} denied"),
            },
            note: None,
        }
    }

    #[tokio::test]
    async fn no_rules_allows_everything() {
        assert_eq!(
            RulesEngine::allow_all()
                .evaluate(&req("Bash"), &ctx())
                .await,
            Decision::Allow
        );
    }

    #[tokio::test]
    async fn bare_name_deny_refuses_that_tool_only() {
        let engine = RulesEngine::new(Ruleset {
            rules: vec![deny("Bash")],
        });
        assert_eq!(
            engine.evaluate(&req("Bash"), &ctx()).await,
            Decision::Deny {
                reason: "Bash denied".into()
            }
        );
        assert_eq!(engine.evaluate(&req("Read"), &ctx()).await, Decision::Allow);
    }

    #[tokio::test]
    async fn wildcard_deny_refuses_all() {
        let engine = RulesEngine::new(Ruleset {
            rules: vec![deny("*")],
        });
        assert!(matches!(
            engine.evaluate(&req("Read"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn first_matching_rule_wins() {
        // "*" is declared first, so it wins over the later exact "Bash" allow.
        let allow = PermissionRule {
            tool: "Bash".into(),
            action: Decision::Allow,
            note: None,
        };
        let engine = RulesEngine::new(Ruleset {
            rules: vec![deny("*"), allow],
        });
        assert!(matches!(
            engine.evaluate(&req("Bash"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }
}
