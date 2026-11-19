//! #611 Stage 2 (#609 §3): the **real** planner inference — the other half of the split.
//!
//! [`crate::planner`] decides *when* a planner turn is spent and keeps that decision pure. This
//! module spends it: a [`PlannerSplit`] that asks the model to re-plan a branched frontier.
//! Splitting the two is what lets the gate be tested without a network and the inference be
//! replaced without touching the gate.
//!
//! ## Why this is synchronous while the loop is async
//!
//! [`PlannerSplit::plan`] takes `&self` and returns `Option<String>`, but it is called from
//! `Agent::apply_planner_split` inside the async turn loop. Making the trait `async` would spread a
//! new bound through every implementor; instead this drives the stream to completion synchronously
//! with a no-op waker — the same pattern
//! [`crate::hooks_prompt::LivePromptTransport::judge`] already uses for the #572 `prompt` hook.
//! The live adapters' decoders return `Poll::Ready` from an open reader, so no runtime is needed.
//!
//! That makes the planner call **blocking work on the loop thread**, which is acceptable only
//! because [`crate::planner`] has already bounded it: at most one evaluation per turn, at most
//! `PLANNER_TURNS_MAX` planner turns per run, and only when the frontier branches. A `Pending` is
//! read as "no plan" rather than spun on, so an adapter that genuinely needs an async waker
//! declines to re-plan instead of hanging the loop.
//!
//! ## Declining is a first-class answer
//!
//! A plan is an improvement, never a requirement. An empty reply, a transport failure, or an
//! explicit decline all return `None` and the loop continues exactly as it would have.

use std::sync::Arc;

use jack_provider::{ContentBlock, Message, Provider, Request, Role};

use crate::planner::{store, Frontier, PlannerSplit};

/// Output cap for the planner call. The reply is a short numbered plan folded into a steer, not a
/// deliverable, so this sits far below a turn's budget.
pub const PLANNER_MAX_TOKENS: u32 = 4_000;

/// The system prompt: one job, and an explicit way to decline it.
const PLANNER_SYSTEM: &str = "\
You are the planning half of an agent that tracks its work as a graph of goals and subtasks. You \
are called only when the frontier branches: several ready subtasks compete for the next turn, a \
goal has no subtask serving it, or a subtask came back blocked or exhausted.

Your only job is to decide what the worker should do next. Reply with a short numbered plan of at \
most five lines: which subtask to prioritise and why, what to prune, and any subtask that should be \
spawned. Be concrete and brief. Do not explain at length, do not ask questions, and do not use \
tools. If the worker already has an obvious single next step, reply with exactly NOTHING_TO_REPLAN.";

/// The marker a declining planner replies with, so an explicit decline is distinguishable from a
/// truncated or empty reply.
pub const DECLINE_MARKER: &str = "NOTHING_TO_REPLAN";

/// A [`PlannerSplit`] backed by one bounded model inference.
pub struct ModelPlanner {
    provider: Arc<dyn Provider>,
    model: String,
}

impl ModelPlanner {
    /// Build a planner over the session's **own** provider and model — the rule
    /// [`crate::hooks_prompt::LivePromptTransport::new`] follows, so a planner never becomes a
    /// second place a model is configured.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }

    /// The user turn: the frontier, stated as the decision it poses.
    ///
    /// "In progress" rather than "ready", because that is what the gate counted: a serial TODO list
    /// has one row in progress and a queue behind it, and only the former is a competing choice.
    fn ask(frontier: &Frontier, graph: &store::Graph) -> String {
        let mut text = format!(
            "The work graph's frontier:\n- subtasks in progress in total: {}\n",
            frontier.ready_total()
        );
        if frontier.ready_by_goal.is_empty() {
            text.push_str("- no goal currently has a subtask in progress\n");
        } else {
            text.push_str("- subtasks in progress by goal:\n");
            for (goal, ready) in &frontier.ready_by_goal {
                let summary = graph
                    .node(goal)
                    .and_then(|node| node.fields.get("summary"))
                    .and_then(|value| value.as_str())
                    .unwrap_or(goal.as_str());
                text.push_str(&format!(
                    "  - goal {goal} ({summary}): {ready} in progress\n"
                ));
            }
        }
        text.push_str(&format!(
            "- stalled subtasks (blocked or exhausted): {}\n\nWhat should the worker do next?",
            frontier.stalled
        ));
        text
    }
}

impl PlannerSplit for ModelPlanner {
    fn plan(&self, graph: &store::Graph, frontier: &Frontier) -> Option<String> {
        // A frontier that does not actually branch has nothing to re-plan. This is the SAME
        // predicate the gate's `Split::of` uses — deliberately, because when the two disagreed
        // they disagreed in the worst possible way: the gate said `Planner` for the zero-ready
        // case (an open goal with no subtask yet) while this declined here *without making a
        // model call*, so the spend bound in `Agent::apply_planner_split` never advanced and the
        // reported `planner_inferences` grew every turn without bound (#611 note 33216).
        // Sharing `branches()` makes that divergence unrepresentable rather than merely fixed.
        if !frontier.branches() {
            return None;
        }
        let request = Request {
            model: self.model.clone(),
            system: Some(PLANNER_SYSTEM.to_string()),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: Self::ask(frontier, graph),
                }],
                is_meta: false,
            }],
            // A planner decides; it does not act. Tools here would make a "plan" turn that
            // executes — the worker's job, charged twice.
            tools: Vec::new(),
            max_tokens: PLANNER_MAX_TOKENS,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            // The steer is prose; pinning a schema would wrap a short plan in JSON for no benefit.
            output_format: None,
        };
        let mut stream = self.provider.stream(request).ok()?;
        // Synchronous decoders return `Ready`; the same no-op drive the `prompt` hook uses.
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut assembler = jack_provider::TurnAssembler::new();
        loop {
            match futures_util::Stream::poll_next(stream.as_mut(), &mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                // A transport failure declines the re-plan: the loop continues as it would have.
                std::task::Poll::Ready(Some(Err(_))) => return None,
                std::task::Poll::Ready(None) => break,
                std::task::Poll::Pending => break,
            }
        }
        let turn = assembler.finish();
        let text: String = turn
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.contains(DECLINE_MARKER) {
            return None;
        }
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::{Event, ProviderError};
    use serde_json::json;
    use std::sync::Mutex;

    /// A provider that records the requests it was handed and replays a fixed reply. The recording
    /// is the point: it is how a test proves a real inference was requested rather than a decision
    /// made locally.
    struct RecordingProvider {
        reply: String,
        seen: Mutex<Vec<Request>>,
    }

    impl RecordingProvider {
        fn new(reply: impl Into<String>) -> Arc<Self> {
            Arc::new(Self {
                reply: reply.into(),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn requests(&self) -> Vec<Request> {
            self.seen.lock().expect("requests").clone()
        }
    }

    impl Provider for RecordingProvider {
        fn name(&self) -> &str {
            "recording"
        }
        fn quirks(&self) -> jack_provider::Quirks {
            jack_provider::Quirks::VANILLA
        }
        fn stream(&self, request: Request) -> Result<jack_provider::EventStream, ProviderError> {
            self.seen.lock().expect("requests").push(request);
            let frames = vec![
                Event::TextDelta {
                    text: self.reply.clone(),
                },
                Event::MessageStop {
                    stop_reason: jack_provider::StopReason::EndTurn,
                },
            ];
            Ok(Box::pin(futures_util::stream::iter(
                frames.into_iter().map(Ok::<_, ProviderError>),
            )))
        }
    }

    fn node(id: &str, kind: store::NodeKind) -> store::Event {
        store::Event::Node {
            id: id.to_string(),
            kind,
            ts: 1,
            fields: json!({"summary": id}),
        }
    }

    fn edge(from: &str, to: &str, kind: store::EdgeKind) -> store::Event {
        store::Event::Edge {
            from: from.to_string(),
            to: to.to_string(),
            kind,
        }
    }

    fn state(id: &str, state: store::NodeState) -> store::Event {
        store::Event::State {
            id: id.to_string(),
            state,
            ts: 2,
        }
    }

    fn build(events: &[store::Event]) -> store::Graph {
        let mut graph = store::Graph::default();
        for event in events {
            graph.apply(event).expect("apply");
        }
        graph
    }

    /// One goal with two subtasks **in flight**: two claims competing for the next turn.
    ///
    /// Both rows are `running` because that is what `Frontier::of` counts as ready. Two `open` rows
    /// would be a queue, not a branch — and reading a queue as a branch is the bug #611's A/B
    /// measured, so the fixture has to state the distinction it depends on.
    fn branching_graph() -> store::Graph {
        build(&[
            node("goal", store::NodeKind::Goal),
            node("a", store::NodeKind::Subtask),
            node("b", store::NodeKind::Subtask),
            edge("goal", "a", store::EdgeKind::Spawns),
            edge("goal", "b", store::EdgeKind::Spawns),
            state("a", store::NodeState::Running),
            state("b", store::NodeState::Running),
        ])
    }

    /// One goal with one subtask in flight: a serial chain, so the frontier does not branch.
    fn linear_graph() -> store::Graph {
        build(&[
            node("goal", store::NodeKind::Goal),
            node("a", store::NodeKind::Subtask),
            edge("goal", "a", store::EdgeKind::Spawns),
            state("a", store::NodeState::Running),
        ])
    }

    /// The case #611's A/B actually lost on: a serial TODO list — several queued rows, one in
    /// flight — must spend nothing. Before the fix, every `open` row counted as a competitor.
    #[test]
    fn a_serial_todo_list_spends_nothing() {
        let provider = RecordingProvider::new("should not be called");
        let planner = ModelPlanner::new(provider.clone(), "stub-model");
        let graph = build(&[
            node("goal", store::NodeKind::Goal),
            node("a", store::NodeKind::Subtask),
            node("b", store::NodeKind::Subtask),
            node("c", store::NodeKind::Subtask),
            node("d", store::NodeKind::Subtask),
            edge("goal", "a", store::EdgeKind::Spawns),
            edge("goal", "b", store::EdgeKind::Spawns),
            edge("goal", "c", store::EdgeKind::Spawns),
            edge("goal", "d", store::EdgeKind::Spawns),
            // One row in progress, the rest queued behind it.
            state("a", store::NodeState::Running),
        ]);
        let frontier = Frontier::of(&graph);
        assert_eq!(frontier.ready_total(), 1, "one row is in flight");
        assert!(planner.plan(&graph, &frontier).is_none());
        assert!(
            provider.requests().is_empty(),
            "a serial chain must not spend an inference"
        );
    }

    #[test]
    fn a_branching_frontier_spends_one_inference_with_no_tools() {
        let provider = RecordingProvider::new("1. Do the auth row first.");
        let planner = ModelPlanner::new(provider.clone(), "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);

        let plan = planner
            .plan(&graph, &frontier)
            .expect("a branchy frontier plans");

        assert_eq!(plan, "1. Do the auth row first.");
        let requests = provider.requests();
        assert_eq!(requests.len(), 1, "exactly one inference is spent");
        assert!(requests[0].tools.is_empty(), "a planner never acts");
        assert_eq!(requests[0].model, "stub-model");
        assert!(
            requests[0].system.as_deref() == Some(PLANNER_SYSTEM),
            "the planner's own system prompt is what rides the request"
        );
    }

    #[test]
    fn a_linear_frontier_spends_nothing() {
        let provider = RecordingProvider::new("should not be called");
        let planner = ModelPlanner::new(provider.clone(), "stub-model");
        let graph = linear_graph();
        let frontier = Frontier::of(&graph);

        assert!(planner.plan(&graph, &frontier).is_none());
        assert!(
            provider.requests().is_empty(),
            "a frontier of <=1 ready subtask must not spend an inference"
        );
    }

    #[test]
    fn an_explicit_decline_is_read_as_no_plan() {
        let provider = RecordingProvider::new(DECLINE_MARKER);
        let planner = ModelPlanner::new(provider, "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);
        assert!(planner.plan(&graph, &frontier).is_none());
    }

    #[test]
    fn an_empty_reply_is_read_as_no_plan() {
        let provider = RecordingProvider::new("   ");
        let planner = ModelPlanner::new(provider, "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);
        assert!(planner.plan(&graph, &frontier).is_none());
    }
}
