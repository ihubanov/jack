//! The agent loop and its configuration.
//!
//! Skeleton: this pins the shape the core will grow into. The `run` entry point — which
//! will assemble context, stream a turn through [`Provider`], execute any requested
//! tools, and consult [`crate::TurnOutcome`] — lands with the M1 walking skeleton, once
//! the tool and permission seams are wired.

use jack_provider::Provider;

/// Static configuration for an [`Agent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Model id, passed through to the provider.
    pub model: String,
    /// Hard cap on turns (model round-trips) before the loop stops.
    pub max_turns: u32,
    /// Whether to request the streaming path. When the provider's
    /// [`jack_provider::Quirks::no_stream_toolcalls`] is set, the loop may force this
    /// off for tool turns to recover dropped calls.
    pub stream: bool,
}

/// The agent loop, over a provider (plan §5).
pub struct Agent {
    provider: Box<dyn Provider>,
    config: AgentConfig,
}

impl Agent {
    /// Build an agent over a provider and configuration.
    pub fn new(provider: Box<dyn Provider>, config: AgentConfig) -> Self {
        Self { provider, config }
    }

    /// The provider this agent streams through.
    pub fn provider(&self) -> &dyn Provider {
        self.provider.as_ref()
    }

    /// The active configuration.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }
}
