//! # jack-core — the agent core
//!
//! The agent loop lives here: prompt → provider stream → tool calls → results →
//! repeat, until a stop condition holds (plan §5). It is the conductor, not the
//! orchestra — it owns turn/stop logic and context assembly, and reaches outward
//! through seams it does not own:
//!
//! - **models** via [`jack_provider::Provider`] (this crate's one hard dependency);
//! - **tools**, **permissions**, and **Ui** via their own crates, wired in at M1+.
//!
//! Keeping those as seams (rather than this crate depending on each of them now) is
//! deliberate: it lets the core, the tool runtime, and the TUI proceed in parallel
//! worktrees without serializing on one another (plan §11, "contract-first").
//!
//! ## Clean-room note
//!
//! The types here are Jack's own design (§5 names the turn engine, stop conditions, and
//! context assembly as core concerns). No reference behavior is reproduced in this
//! skeleton, so nothing here carries a fixture yet — see `docs/provenance.md`.

#![deny(missing_docs)]

mod agent;
pub mod session;
mod stop;
pub mod testing;

pub use agent::{Agent, AgentConfig, RunResult, ToolOutput, ToolRunner};
pub use stop::{StopCondition, TurnOutcome};
