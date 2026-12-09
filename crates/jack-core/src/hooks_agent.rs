//! The **refusing** [`AgentTransport`] (#572 §5) — what a session with no agent loop arms.
//!
//! The kind's *contract* lives in [`jack_hooks::agent`]; the real driver needs a provider, a tool
//! set and a runner, so it lives in `jack-cli`, where all three already are. This module holds only
//! the case every non-CLI caller needs: an `agent` hook whose session has no agent loop to lend.
//!
//! ## Why refuse instead of substituting
//!
//! The `agent` kind exists because some conditions can only be judged by **looking** — reading the
//! transcript, grepping the tree, running a read-only command. Answering that condition with the
//! `prompt` kind's single completion would produce the same words from a different question, and a
//! verdict that *looks* authoritative while resting on no evidence is worse than a visible miss. So
//! this reports the miss, in the same fail-open posture [`crate::hooks_prompt::NoPromptTransport`]
//! takes for its sibling kind: the action proceeds and the operator sees that the guard never ran.

use std::time::Duration;

use jack_hooks::agent::{AgentTransport, AgentVerdict};
use jack_hooks::Hook;

/// A transport that cannot sub-run: **fail-open** and says so.
///
/// Used when a caller arms the seam with no agent loop (`open_session_seam(..., None)`). The
/// request fails with a reason naming the cause, and
/// [`jack_hooks::agent::run_agent_hook`] turns that into
/// [`jack_hooks::HookOutcome::Failed`] — visible, never a silent allow and never a block.
pub struct NoAgentTransport;

impl AgentTransport for NoAgentTransport {
    fn sub_run(
        &self,
        _hook: &Hook,
        _payload: &serde_json::Value,
        _timeout: Duration,
    ) -> Result<Option<AgentVerdict>, String> {
        Err("no agent loop is armed, so an `agent` hook has no sub-run to judge with".to_string())
    }
}
