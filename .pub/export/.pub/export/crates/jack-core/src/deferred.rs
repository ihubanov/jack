//! The deferred-tool seam (#305): the advertised tool set is chosen per turn.
//!
//! `jack-tools` owns the catalogue mechanics (eager core, stubs, relevance preload, the judge
//! gate, idle eviction). Core owns the *turn*: it decides when a turn begins, which text is
//! the request, which definitions reach the wire, and what happens when the model calls a
//! pooled tool whose schema was not sent. This module is that boundary, kept as a trait so
//! core does not depend on `jack-tools`.
//!
//! Every method is **fail-open at the seam**: a selector that cannot answer returns the
//! currently loaded set (or, for [`ToolSelector::direct_call_hint`], `None`, and for
//! [`ToolSelector::loaded_now`], `None` meaning "keep the snapshot"), and the turn proceeds
//! with the catalogue it had. A deferral layer must never be the reason a turn cannot run.

use std::collections::BTreeSet;

use async_trait::async_trait;

/// The advertised set for one turn.
///
/// `loaded` is every name whose definition is sent (the eager core plus this turn's preloads);
/// `stubs` is the rendered deferred-tools block for everything else, empty when nothing is
/// pooled or everything is loaded. `degraded` says the selector could not score this turn —
/// the loaded set was kept unchanged and eviction skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSelection {
    /// Names whose full definitions are advertised this turn.
    pub loaded: BTreeSet<String>,
    /// The `<available-deferred-tools>` block, or empty when there is nothing to defer.
    pub stubs: String,
    /// Why preload could not score this turn, when it could not.
    pub degraded: Option<String>,
}

impl ToolSelection {
    /// Whether `name` is advertised in full this turn.
    #[must_use]
    pub fn is_loaded(&self, name: &str) -> bool {
        self.loaded.contains(name)
    }
}

/// Chooses the advertised tool set for a turn, and tracks use across turns.
///
/// One selector is shared by an agent for its whole session; it is the *state*, not the turn.
#[async_trait]
pub trait ToolSelector: Send + Sync {
    /// Score `request` for a turn identified by `key` and return its selection.
    ///
    /// The same `key` must be answered from the previous selection: a request rebuilt within
    /// one turn must not preload twice.
    async fn begin_turn(&self, key: u64, request: &str) -> ToolSelection;

    /// Record that `name` was called, refreshing its eviction window.
    fn mark_used(&self, name: &str);

    /// The result text for a direct call to a pooled tool that was not advertised.
    ///
    /// `Some` means the call must NOT execute this round: the hint tells the model to retry,
    /// and the implementation loads the tool so the retry succeeds (the safety net — the turn
    /// does not stall). `None` means the name is not pooled, so normal dispatch applies.
    fn direct_call_hint(&self, name: &str) -> Option<String>;

    /// The selector's currently loaded set, re-read mid-turn (#392).
    ///
    /// [`ToolSelector::begin_turn`] answers with a snapshot taken before the first model call,
    /// but a tool can join the loaded set *during* the turn: `find_tools` loads every match it
    /// reports, and [`ToolSelector::direct_call_hint`] loads the tool it refuses. Without this
    /// the snapshot stays stale for every remaining step — the loaded tool keeps being refused
    /// as unadvertised, and its schema never reaches the next request.
    ///
    /// `None` means the selector cannot answer, and the turn keeps the snapshot it has. Like
    /// every method in this seam it is fail-open: a deferral layer must never stall a turn.
    fn loaded_now(&self) -> Option<BTreeSet<String>> {
        None
    }

    /// Age every loaded tool by one completed turn, evicting those past the idle window.
    fn end_turn(&self);
}
