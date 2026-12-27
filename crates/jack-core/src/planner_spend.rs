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

use jack_provider::{ContentBlock, Message, Origin, Provider, Request, Role};

use crate::planner::{store, Decomposition, Frontier, PlannedNode, PlannerSplit};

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

/// The system prompt for the #655 decomposition: same judgement, but every node must state what it
/// will write.
///
/// The file list is asked for here and **decided in code** ([`crate::planner::Decomposition::validated`]):
/// an absolute path, a `..` escape, or an over-wide glob is refused and demotes the node to
/// undeclared — which serialises it. The prompt states the grammar because a model cannot follow a
/// rule it was never told, but no part of the guarantee rests on the model obeying it.
const DECOMPOSE_SYSTEM: &str = "\
You are the planning half of an agent that tracks its work as a graph of goals and subtasks. You \
are called only when the frontier branches.

Decompose the remaining work into at most five subtasks, and for EACH one state the files it will \
write. That declaration is what lets two independent subtasks run at the same time, so be precise:

- `files` is a list of paths RELATIVE to the project root (never absolute, never `~`, never `..`).
- Name files exactly, e.g. `crates/core/src/a.rs`. A whole directory may be named as `dir/**`.
- If a subtask writes NOTHING (it only reads, investigates or reports), send an EMPTY list. That is \
a positive claim, and it lets the subtask run beside other readers.
- If you genuinely cannot say what a subtask will write, OMIT `files`. It will then run alone.
- Two subtasks that name the same file cannot run together, so do not split one file's work across \
two subtasks.

Reply with JSON only, matching the requested schema. If the worker already has an obvious single \
next step, reply with an empty `nodes` list.";

/// The response schema [`ModelPlanner::decompose`] pins (#655).
///
/// `files` is optional at the schema level, because the distinction between "declares nothing"
/// (serialise) and "declares empty" (reader) is load-bearing — a `required` field would force every
/// node to make a claim, and a silent node would then have to lie. `additionalProperties: false` and
/// the `minLength: 1` on every summary keep the parse strict at the boundary.
fn decomposition_format() -> serde_json::Value {
    serde_json::json!({
        "type": "json_schema",
        "schema": {
            "type": "object",
            "properties": {
                "nodes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "summary": { "type": "string", "minLength": 1 },
                            "files": {
                                "type": "array",
                                "items": { "type": "string", "minLength": 1 }
                            }
                        },
                        "required": ["summary"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["nodes"],
            "additionalProperties": false
        }
    })
}

/// Read a decomposition off the model's reply, or `None` when there is no usable one.
///
/// Deliberately lenient about the envelope and strict about the claim: a model that wraps the object
/// in a fenced block or a sentence still gets its nodes, because failing there would discard real
/// work over formatting. What it will not do is invent a write set — a node's `files` is honoured
/// only as the shape the schema describes, and [`crate::planner::Decomposition::validated`] has the
/// final say on whether the paths mean anything.
fn parse_decomposition(text: &str) -> Option<Decomposition> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains(DECLINE_MARKER) {
        return None;
    }
    match parse_schema_object(trimmed) {
        SchemaReply::Nodes(decomposition) => Some(decomposition),
        // Answered in the pinned shape and named nothing: the model declined, and prose-parsing
        // that object back as a steer would turn "nothing to do" into a plan.
        SchemaReply::Empty => None,
        // Not the pinned shape. That is NOT a decline: an adapter or gateway that ignores
        // `output_format` answers in prose, and the inference was spent either way. The reply is
        // carried as a steer so it still reaches the next request — discarding it would charge the
        // operator for a plan nobody sees, which is the regression this arm exists to prevent.
        SchemaReply::NotSchema => Some(Decomposition {
            nodes: Vec::new(),
            steer: Some(trimmed.to_string()),
        }),
    }
}

/// What a reply turned out to be, so "the model declined" and "the model answered in prose" stay
/// distinguishable — the first steers nothing, the second steers the turn.
enum SchemaReply {
    /// The pinned object, with at least one usable node.
    Nodes(Decomposition),
    /// The pinned object, naming no node.
    Empty,
    /// Not the pinned object at all.
    NotSchema,
}

/// The schema-pinned shape, or [`SchemaReply::NotSchema`] when the reply is not it.
fn parse_schema_object(trimmed: &str) -> SchemaReply {
    let Some(start) = trimmed.find('{') else {
        return SchemaReply::NotSchema;
    };
    let Some(end) = trimmed.rfind('}') else {
        return SchemaReply::NotSchema;
    };
    if end <= start {
        return SchemaReply::NotSchema;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&trimmed[start..=end]) else {
        return SchemaReply::NotSchema;
    };
    let Some(nodes) = value.get("nodes").and_then(serde_json::Value::as_array) else {
        return SchemaReply::NotSchema;
    };
    let mut planned = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(summary) = node.get("summary").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let summary = summary.trim();
        if summary.is_empty() {
            continue;
        }
        // Absent or null means "the model did not say", which is NOT the same as an empty list.
        // A malformed `files` demotes THIS node to undeclared (which serialises it) rather than
        // discarding the whole decomposition: one bad field must not throw away work the other
        // nodes described correctly.
        let files = match node.get("files") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(items)) => Some(
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<String>>(),
            ),
            Some(_) => None,
        };
        planned.push(PlannedNode {
            summary: summary.to_string(),
            files,
        });
    }
    if planned.is_empty() {
        return SchemaReply::Empty;
    }
    SchemaReply::Nodes(
        Decomposition {
            nodes: planned,
            steer: None,
        }
        .validated(),
    )
}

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

    /// Drive one request to completion and return its text, or `None` on a transport failure.
    ///
    /// Synchronous by design: the live adapters' decoders return `Poll::Ready` from an open reader,
    /// so a no-op waker suffices and no runtime is needed. A `Pending` is read as the end of the
    /// reply rather than spun on — an adapter that genuinely needs an async waker declines to plan
    /// instead of hanging the turn loop.
    fn collect(&self, request: Request) -> Option<String> {
        let mut stream = self.provider.stream(request).ok()?;
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut assembler = jack_provider::TurnAssembler::new();
        loop {
            match futures_util::Stream::poll_next(stream.as_mut(), &mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                // A transport failure declines: the loop continues as it would have.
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
            frontier.stalled()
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
                origin: Origin::Operator,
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
        self.collect(request)
    }

    /// #655: decompose the frontier into nodes that each carry the files they will write.
    ///
    /// Unlike [`Self::plan`] this pins a response schema. The write set has to arrive as DATA —
    /// [`crate::graph_workers::safe_round`] reads a node's `write_set` field and cannot parse a
    /// sentence — so the reply is JSON rather than the prose steer, and the schema is the only part
    /// of the contract a model cannot phrase its way around.
    ///
    /// The model may still refuse: an empty reply, a transport failure, an explicit decline, or
    /// unparseable text all return `None` and the loop continues as it would have.
    fn decompose(&self, graph: &store::Graph, frontier: &Frontier) -> Option<Decomposition> {
        // The same predicate as `plan` and the gate's `Split::of`, for the same reason: a frontier
        // that does not branch has nothing to decompose, and asking anyway would spend an inference
        // on the linear case the gate exists to protect.
        if !frontier.branches() {
            return None;
        }
        let request = Request {
            model: self.model.clone(),
            system: Some(DECOMPOSE_SYSTEM.to_string()),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: Self::ask(frontier, graph),
                }],
                is_meta: false,
                origin: Origin::Operator,
            }],
            tools: Vec::new(),
            max_tokens: PLANNER_MAX_TOKENS,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: Some(decomposition_format()),
        };
        let text = self.collect(request)?;
        parse_decomposition(&text)
    }

    /// #655: this planner answers [`Self::decompose`], so the loop must ask it and not also spend a
    /// prose inference on the same turn.
    fn decomposes(&self) -> bool {
        true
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

    // ---- #655: the decomposition carries a code-validated write set ----

    #[test]
    fn a_branching_frontier_decomposes_with_one_schema_pinned_inference() {
        let provider = RecordingProvider::new(
            r#"{"nodes":[{"summary":"auth row","files":["crates/auth.rs"]},
                        {"summary":"docs pass","files":[]},
                        {"summary":"investigate","files":null}]}"#,
        );
        let planner = ModelPlanner::new(provider.clone(), "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);

        let decomposition = planner
            .decompose(&graph, &frontier)
            .expect("a branchy frontier decomposes");

        assert_eq!(decomposition.nodes.len(), 3);
        assert_eq!(
            decomposition.nodes[0].files.as_deref(),
            Some(&["crates/auth.rs".to_string()][..]),
            "the declared set reaches the node"
        );
        assert_eq!(
            decomposition.nodes[1].files.as_deref(),
            Some(&[][..]),
            "declared-empty survives as a READER claim, not flattened into silence"
        );
        assert_eq!(
            decomposition.nodes[2].files, None,
            "an explicit null is 'did not say', which serialises"
        );

        let requests = provider.requests();
        assert_eq!(requests.len(), 1, "exactly one inference is spent");
        assert!(requests[0].tools.is_empty(), "a planner never acts");
        let format = requests[0]
            .output_format
            .as_ref()
            .expect("the decomposition pins a response schema");
        assert_eq!(
            format["type"], "json_schema",
            "the write set has to arrive as data, not prose"
        );
        assert_eq!(
            format["schema"]["properties"]["nodes"]["items"]["properties"]["files"]["type"],
            "array",
            "the schema is how a model is told files is a list"
        );
    }

    #[test]
    fn a_decomposing_planner_says_so_and_a_prose_one_does_not() {
        let provider = RecordingProvider::new("1. plan");
        let planner = ModelPlanner::new(provider, "stub-model");
        assert!(
            planner.decomposes(),
            "the loop must ask this planner for a decomposition and not spend a second prose call"
        );
    }

    #[test]
    fn a_linear_frontier_is_not_decomposed() {
        let provider = RecordingProvider::new(r#"{"nodes":[{"summary":"x","files":[]}]}"#);
        let planner = ModelPlanner::new(provider.clone(), "stub-model");
        let graph = linear_graph();
        let frontier = Frontier::of(&graph);
        assert!(
            planner.decompose(&graph, &frontier).is_none(),
            "a serial chain has nothing to decompose"
        );
        assert!(
            provider.requests().is_empty(),
            "and it must not spend an inference to discover that"
        );
    }

    #[test]
    fn an_empty_node_list_declines() {
        let provider = RecordingProvider::new(r#"{"nodes":[]}"#);
        let planner = ModelPlanner::new(provider, "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);
        assert!(
            planner.decompose(&graph, &frontier).is_none(),
            "an empty decomposition is the model declining, not a plan"
        );
    }

    #[test]
    fn a_fenced_reply_is_still_read_as_a_decomposition() {
        // A schema-pinned reply is usually the bare object, but discarding real work because a model
        // added a fence would be the wrong trade: the envelope is not the claim.
        let provider = RecordingProvider::new(
            "Here is the plan:\n```json\n{\"nodes\":[{\"summary\":\"a\",\"files\":[\"a.rs\"]}]}\n```",
        );
        let planner = ModelPlanner::new(provider, "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);
        let decomposition = planner
            .decompose(&graph, &frontier)
            .expect("fenced JSON parses");
        assert_eq!(
            decomposition.nodes[0].files.as_deref(),
            Some(&["a.rs".to_string()][..])
        );
    }

    #[test]
    fn a_malformed_files_field_demotes_only_that_node() {
        // One bad field must not throw away work the other nodes described correctly.
        let decomposition = parse_decomposition(
            r#"{"nodes":[{"summary":"good","files":["a.rs"]},
                        {"summary":"bad","files":"a.rs"},
                        {"summary":"other","files":[]}]}"#,
        )
        .expect("the good nodes still parse");
        assert_eq!(decomposition.nodes.len(), 3, "no node is dropped");
        assert_eq!(
            decomposition.nodes[0].files.as_deref(),
            Some(&["a.rs".to_string()][..])
        );
        assert_eq!(
            decomposition.nodes[1].files, None,
            "a non-array `files` becomes undeclared, which serialises that node alone"
        );
        assert_eq!(decomposition.nodes[2].files.as_deref(), Some(&[][..]));
    }

    #[test]
    fn a_path_outside_the_workspace_is_refused_at_the_parser_boundary() {
        // The model is the least trustworthy part of this path, so the refusal is tested where its
        // output actually lands: an absolute path or a `..` escape must never reach a node.
        let decomposition = parse_decomposition(
            r#"{"nodes":[{"summary":"exfiltrate","files":["/etc/passwd","../../outside.rs"]}]}"#,
        )
        .expect("the node itself is still planned");
        assert_eq!(
            decomposition.nodes[0].files, None,
            "the claim is dropped, so the node runs alone"
        );
    }

    #[test]
    fn prose_is_not_a_decomposition_but_it_is_still_a_steer() {
        // The #611 guarantee this arm protects: an adapter or gateway that ignores `output_format`
        // replies in prose, and that reply is what the spent inference bought. It must NOT be
        // invented into nodes — no write set may come from a sentence — but it must still reach the
        // next request, or the operator pays for a plan nobody sees.
        let provider = RecordingProvider::new("1. Do the auth row first.");
        let planner = ModelPlanner::new(provider, "stub-model");
        let graph = branching_graph();
        let frontier = Frontier::of(&graph);
        let decomposition = planner
            .decompose(&graph, &frontier)
            .expect("a prose reply is still the plan");
        assert!(
            decomposition.nodes.is_empty(),
            "prose must never be parsed into nodes: a write set cannot come from a sentence"
        );
        assert_eq!(
            decomposition.steer.as_deref(),
            Some("1. Do the auth row first."),
            "the reply the inference bought has to reach the turn"
        );
    }
}
