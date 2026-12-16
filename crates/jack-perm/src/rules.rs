//! A rules engine — [`RulesEngine`].
//!
//! The `ToolRuntime` call path (issue #31) needs a concrete [`PermissionEngine`] so that a
//! **real** model-issued tool call is actually gated (not just allowed by a test double).
//! `RulesEngine` matches by exact tool name or the wildcard `"*"`, and among the matching rules
//! **a `Deny` beats an `Allow`** — the one precedence relation observed in the captured contract
//! (`docs/spec/perm/permission-model.md` §3.4, `perm/rule-precedence.json`). With no matching
//! rule the default is [`Decision::Allow`].
//!
//! ## Scope — what is deliberately NOT reproduced (§8)
//!
//! Named, not inferred (`docs/spec/perm/permission-model.md` §8):
//! - the **scoped pattern** grammar (`Bash(echo:*)`) — this engine matches by *name*, so a scoped
//!   rule does not match an invocation;
//! - the bare-name "**tool-unavailable**" *discovery* semantics (§3.1: a bare `Bash` deny removes
//!   the tool from the set) — here a bare-name deny returns a [`Decision::Deny`], surfaced as a
//!   denial;
//! - where **`Ask`** sits in the order, **specificity** among same-kind rules, and dangerous-pattern
//!   **refusal strings** (never observed).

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
    /// Judge a request against the ruleset.
    ///
    /// Matching is by exact tool name or the wildcard `"*"` (the scoped `Tool(pattern)` grammar
    /// is **not** reproduced — `docs/spec/perm/permission-model.md` §8). Among the matching rules,
    /// **a `Deny` beats an `Allow`** — the one precedence relation observed in the captured
    /// contract (§3.4, `perm/rule-precedence.json`). With no matching rule the default is
    /// [`Decision::Allow`]. Ordering among same-kind rules, and where `Ask` sits, are **not**
    /// established (§8); first-declared wins there.
    async fn evaluate(&self, request: &PermissionRequest, _ctx: &PermissionContext) -> Decision {
        let matching = || {
            self.rules
                .rules
                .iter()
                .filter(|rule| rule.tool == "*" || rule.tool == request.tool)
        };
        // §3.4: deny beats allow for an overlapping call.
        if let Some(deny) = matching().find(|rule| matches!(rule.action, Decision::Deny { .. })) {
            return deny.action.clone();
        }
        matching()
            .next()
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
            call_id: "test-call".into(),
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
    async fn deny_beats_allow_regardless_of_order() {
        let allow = || PermissionRule {
            tool: "Bash".into(),
            action: Decision::Allow,
            note: None,
        };
        // allow declared FIRST, deny second — deny still wins (§3.4).
        let engine = RulesEngine::new(Ruleset {
            rules: vec![allow(), deny("Bash")],
        });
        assert!(matches!(
            engine.evaluate(&req("Bash"), &ctx()).await,
            Decision::Deny { .. }
        ));
        // a wildcard deny still beats an exact allow.
        let engine = RulesEngine::new(Ruleset {
            rules: vec![allow(), deny("*")],
        });
        assert!(matches!(
            engine.evaluate(&req("Bash"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }
}
