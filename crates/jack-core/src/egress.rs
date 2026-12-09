//! #756: the data-egress policy for `SendMessage` targets whose traffic leaves the machine.
//!
//! #749 made Jack able to SEE and MESSAGE the operator's other local agent sessions. A peer whose
//! runtime is not Jack's own is clearer-labelled `uncleared-official`, and the `ListPeers`
//! description warns the model that what it sends there **leaves this machine**. That was a
//! warning in text and a redaction backstop — neither is a policy. This module is the policy.
//!
//! **Jack's own design** (provenance `docs/provenance/peer/756-peer-egress.md`). The operator's
//! item 4 framed the need — "a per-project policy hook can mark targets whose traffic leaves the
//! machine … Jack refuses to send project data to those targets, though a plain platform or ops
//! note is fine. The default for a cloud runtime target is to warn." The *rule* is the operator's;
//! the *encoding here* (a settings key, three arms, one decision function) is Jack's, and nothing
//! in this file is copied from another runtime's implementation.
//!
//! ## What is deliberately NOT here
//!
//! - **No notion of "project data" vs "a plain platform/ops note."** The operator's sentence draws
//!   that line; nothing in the wire, the tool schema, or the message payload distinguishes the two,
//!   so a classifier would be invented rather than observed. Instead the policy is a single
//!   per-target arm: `deny` refuses *everything* to an uncleared target, `warn` allows everything
//!   and says so. Pretending to separate "project data" from "an ops note" by inspecting text
//!   would be the success-result-for-work-that-cannot-happen this crate refuses elsewhere.
//! - **No replacement for the project hook.** A `PreToolUse` hook that marks or refuses a target
//!   keeps running at its own seam; this policy composes with it (the hook decides *before* the
//!   tool runs, this decides *at* the send). See `tests/peer_egress_756.rs`.

use jack_config::{read_layer, SettingsLayers};
use serde_json::Value;

/// The settings key carrying the resolved policy: `"allow"`, `"warn"`, or `"deny"`.
///
/// Jack's own key name (no other runtime's spelling is reproduced). It lives in the ordinary
/// settings layers, so a project sets it in `.jack/settings.json` and an operator overrides it
/// per-machine in `settings.local.json`.
pub const EGRESS_SETTINGS_KEY: &str = "peerEgress";

/// What Jack does when a `SendMessage` target's traffic leaves the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EgressPolicy {
    /// Send it and say nothing about egress.
    Allow,
    /// Send it, and attach an explicit warning to the result so the model sees it left the machine.
    ///
    /// This is the **default** (operator item 4: "The default for a cloud runtime target is to
    /// warn"), and it is also what an unrecognised settings value falls back to — a typo must not
    /// silently escalate to a silent send.
    #[default]
    Warn,
    /// Refuse the send. The tool result names why, and no bytes are written to the socket.
    Deny,
}

impl EgressPolicy {
    /// Parse the settings token. Unknown tokens return `None` so the caller can fall back to
    /// [`EgressPolicy::default`] rather than silently selecting a permissive arm.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "warn" => Some(Self::Warn),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    /// The token this policy is written and printed as.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Warn => "warn",
            Self::Deny => "deny",
        }
    }
}

/// Whether a send target's traffic stays on the machine.
///
/// The embedder classifies the target — `jack-core` does not depend on the discovery crate that
/// knows which runtime a socket belongs to. [`Self::Cleared`] covers Jack's own sessions and a
/// self-hosted runtime reaching the operator's own gateway; [`Self::Uncleared`] is a stock session
/// whose conversation is sent to a hosted model API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetClass {
    /// The traffic does not leave the machine; no policy applies.
    Cleared,
    /// The traffic leaves the machine; the policy applies.
    Uncleared,
}

/// The outcome of applying the policy to one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressDecision {
    /// Proceed; nothing to say.
    Allow,
    /// Proceed, and attach `reason` to the result.
    Warn {
        /// The sentence the model (and operator) sees.
        reason: String,
    },
    /// Refuse; `reason` is the whole tool result.
    Deny {
        /// The sentence the model (and operator) sees.
        reason: String,
    },
}

/// Resolve [`EGRESS_SETTINGS_KEY`] through the established layer precedence (local, project, user).
///
/// The precedence is the one [`jack_config::arm_setting`] already uses — project-local first, so a
/// developer's `.jack/settings.local.json` wins over the committed `.jack/settings.json`. A present
/// but unrecognised value falls back to the default rather than being treated as `allow`.
#[must_use]
pub fn resolve_policy(layers: &SettingsLayers) -> EgressPolicy {
    for path in [
        layers.local.as_path(),
        layers.project.as_path(),
        layers.user.as_path(),
    ] {
        if let Ok(Some(value)) = read_layer(path) {
            if let Some(token) = value.get(EGRESS_SETTINGS_KEY).and_then(Value::as_str) {
                if let Some(policy) = EgressPolicy::from_token(token) {
                    return policy;
                }
            }
        }
    }
    EgressPolicy::default()
}

/// Apply `policy` to a target of `class` addressed at `address`.
///
/// A [`TargetClass::Cleared`] target is always allowed: the policy exists for traffic that leaves
/// the machine, and applying it to a local peer would be a rule with no subject.
#[must_use]
pub fn decide(policy: EgressPolicy, class: TargetClass, address: &str) -> EgressDecision {
    if class == TargetClass::Cleared {
        return EgressDecision::Allow;
    }
    match policy {
        EgressPolicy::Allow => EgressDecision::Allow,
        EgressPolicy::Warn => EgressDecision::Warn {
            reason: format!(
                "egress: `{address}` is an uncleared peer whose conversation reaches a hosted \
                 model API, so what you sent LEAVES this machine (policy `warn`; set \
                 `{EGRESS_SETTINGS_KEY}` to `deny` in .jack/settings.json to refuse these sends)"
            ),
        },
        EgressPolicy::Deny => EgressDecision::Deny {
            reason: format!(
                "egress: refused. `{address}` is an uncleared peer whose conversation reaches a \
                 hosted model API, so sending to it would send project data OFF this machine. \
                 Policy `{EGRESS_SETTINGS_KEY}` is `deny` for this project. Nothing was sent. \
                 Change `{EGRESS_SETTINGS_KEY}` in .jack/settings.json to `warn` or `allow` to \
                 permit it."
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_layers(tag: &str) -> SettingsLayers {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = PathBuf::from("/tmp").join(format!("jack-egress-{tag}-{nanos}"));
        std::fs::create_dir_all(root.join(".jack")).unwrap();
        SettingsLayers {
            managed: PathBuf::from("/nonexistent/managed.json"),
            user: root.join("settings.json"),
            project: root.join(".jack/settings.json"),
            local: root.join(".jack/settings.local.json"),
        }
    }

    #[test]
    fn the_default_is_warn() {
        let layers = temp_layers("default");
        assert_eq!(resolve_policy(&layers), EgressPolicy::Warn);
    }

    #[test]
    fn a_project_sets_deny() {
        let layers = temp_layers("deny");
        std::fs::write(&layers.project, r#"{"peerEgress":"deny"}"#).unwrap();
        assert_eq!(resolve_policy(&layers), EgressPolicy::Deny);
    }

    #[test]
    fn project_local_wins_over_project() {
        let layers = temp_layers("precedence");
        std::fs::write(&layers.project, r#"{"peerEgress":"deny"}"#).unwrap();
        std::fs::write(&layers.local, r#"{"peerEgress":"allow"}"#).unwrap();
        assert_eq!(resolve_policy(&layers), EgressPolicy::Allow);
    }

    #[test]
    fn an_unrecognised_token_falls_back_to_warn_not_allow() {
        let layers = temp_layers("typo");
        std::fs::write(&layers.project, r#"{"peerEgress":"dney"}"#).unwrap();
        assert_eq!(resolve_policy(&layers), EgressPolicy::Warn);
    }

    #[test]
    fn deny_refuses_an_uncleared_target_and_names_it() {
        let out = decide(
            EgressPolicy::Deny,
            TargetClass::Uncleared,
            "uds:/run/x/1.sock",
        );
        match out {
            EgressDecision::Deny { reason } => {
                assert!(reason.contains("uds:/run/x/1.sock"), "{reason}");
                assert!(reason.contains("Nothing was sent"), "{reason}");
            }
            other => panic!("expected deny, got {other:?}"),
        }
    }

    #[test]
    fn a_cleared_target_passes_through_even_under_deny() {
        assert_eq!(
            decide(
                EgressPolicy::Deny,
                TargetClass::Cleared,
                "uds:/tmp/j/2.sock"
            ),
            EgressDecision::Allow
        );
    }

    #[test]
    fn warn_allows_the_send_and_says_it_left_the_machine() {
        match decide(
            EgressPolicy::Warn,
            TargetClass::Uncleared,
            "uds:/run/x/1.sock",
        ) {
            EgressDecision::Warn { reason } => {
                assert!(reason.contains("LEAVES this machine"), "{reason}");
            }
            other => panic!("expected warn, got {other:?}"),
        }
    }
}
