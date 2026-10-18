//! Free-lead wiring (#181): the real [`BackgroundDispatcher`] and child factory that make
//! `run_in_background` reachable from the shipped binary.
//!
//! `jack-core` owns the seam — [`SubagentRunner`], [`BackgroundDispatcher`], [`NotificationChannel`]
//! (`crates/jack-core/src/agents.rs`) — and deliberately leaves two things to the caller: the
//! **execution** (a scheduler that runs the child off the lead's turn) and the **child factory**
//! (a provider plus the allowlisted tool set). This module supplies both, so the `-p` binary (and
//! the interactive session) honour a `run_in_background` spec: the model receives a
//! [`SpawnHandle`](jack_core::SpawnHandle) at once, and the lead folds the child's terminal report
//! in on its next turn (`Agent::with_background_reports`) — no user prompt, nothing silent.
//!
//! Before this module, `SubagentRunner::new` set `dispatcher: None` and nothing in `jack-cli`
//! attached one, so the shipped binary took the seam's error branch ("run_in_background subagents
//! are not yet supported …"): the crown jewel existed in the library and was refused by the binary
//! (the #140 shape, second instance; issue #181).
//!
//! Compiled only under `live-transport` (it needs the live provider + this process's tokio runtime).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use jack_core::{
    Agent, AgentConfig, AgentToolRunner, BackgroundDispatcher, BackgroundJob, ChildAgentFactory,
    CompletionNotification, NotificationChannel, SubagentRunner, SubagentSpec, ToolAllowlist,
    ToolRunner,
};
use jack_perm::{PermissionEngine, WorkspaceTrust};
use jack_provider::{
    ContentBlock, EventStream, Message, Provider, ProviderError, Quirks, Request, Role,
    ToolDefinition,
};

/// A process-unique sequence for minting sub-agent ids (#220). Each child gets its own id so a
/// sub-agent thread is never confused with the main thread (which shares the session id).
static SUBAGENT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A child [`Provider`] that shares the lead's one live wire.
///
/// The live wire is not `Clone` (it owns its transport), so the whole session — the lead and
/// every background child — talks through one `Arc`. `Provider::stream` takes `&self` and returns
/// an owned stream, so concurrent streams over the shared wire are sound.
struct SharedProvider(Arc<dyn Provider>);

impl Provider for SharedProvider {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn quirks(&self) -> Quirks {
        self.0.quirks()
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        self.0.stream(request)
    }
}

/// Wrap a shared wire as the lead's provider, so the lead and its child factory use one transport.
pub fn shared_provider(wire: Arc<dyn Provider>) -> Box<dyn Provider> {
    Box::new(SharedProvider(wire))
}

/// The real [`BackgroundDispatcher`]: run each background child on this process's tokio runtime and
/// deposit its terminal report on the job's [`NotificationChannel`], attributed to its
/// [`BackgroundJob::handle`] (orchestration spec §4.1 required result-return; §7 invariant 9 — a
/// completion is never silent).
///
/// `dispatch` returns as soon as the task is spawned, so the lead's turn does not block.
///
/// It holds the **session runtime's** [`Handle`], not a bare `tokio::spawn`. The interactive turn
/// (#212 T-08) runs on a dedicated per-turn thread with its own runtime so a blocking model call
/// can never wedge the input loop; a plain `tokio::spawn` there would put the child on THAT thread's
/// runtime, which is dropped when the turn ends — killing a `run_in_background` child and losing its
/// report. Spawning through the captured session handle pins every child to the long-lived runtime
/// the session was started on, so a background report still folds in on the lead's next turn (#181).
pub struct RuntimeDispatcher(tokio::runtime::Handle);

impl RuntimeDispatcher {
    /// A dispatcher that spawns background children on `handle` — the session runtime
    /// ([`tokio::runtime::Handle::current`] at the point the session is wired).
    #[must_use]
    pub fn new(handle: tokio::runtime::Handle) -> Self {
        Self(handle)
    }
}

impl BackgroundDispatcher for RuntimeDispatcher {
    fn dispatch(&self, job: BackgroundJob) {
        self.0.spawn(async move {
            // The child's own context: a single user message carrying the task prompt, no parent
            // history (mirrors the foreground path in `SubagentRunner::spawn`).
            let messages = vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: job.prompt.clone(),
                }],
            }];
            let (report, is_error) = match job.child.run(messages).await {
                Ok(result) => (crate::turn::final_text(&result.messages), false),
                Err(err) => (format!("background subagent failed: {err}"), true),
            };
            job.channel.notify(CompletionNotification {
                handle: job.handle,
                report,
                is_error,
            });
        });
    }
}

/// Builds a fresh child [`Agent`] for a spawn: the lead's shared provider, the child's own config,
/// and the tool set narrowed by the spec's [`ToolAllowlist`] (`SubagentSpec::allowlist`).
struct ChildFactory {
    provider: Arc<dyn Provider>,
    config: AgentConfig,
    cwd: PathBuf,
    engine: Arc<dyn PermissionEngine>,
    allowed_roots: Vec<PathBuf>,
    /// The parent's **resolved** trust (#188): a child INHERITS it and has no path to `Trusted`.
    trust: WorkspaceTrust,
    /// This session's resolved [`Facts`](jack_core::prompt::Facts) — the same values the lead's
    /// assembled prompt renders from. [`ChildAgentFactory::build`] derives the `# Environment`
    /// block from them (P-22) with the assembler's own render, so the trailer carries the lead's
    /// environment **by construction**: there is no call site at which an empty block could be
    /// passed.
    facts: jack_core::prompt::Facts,
}

impl ChildAgentFactory for ChildFactory {
    fn build(&self, spec: &SubagentSpec) -> Agent {
        let mut set = jack_tools::default_set();
        crate::sage::register(&mut set);
        let allowlist = spec.allowlist();
        // #219: the allowlist must gate the RUNTIME, not only the advert. Remove every tool this
        // type may not use **from the set itself**, so the SAME set builds both the advertised
        // definitions and the `ToolRuntime`. Filtering only the advert left the runtime holding
        // every tool, so a "read-only" Explore could still invoke a write it was never offered —
        // hallucinated, replayed, or injected — because the allowlist never reached dispatch.
        // Removal is the documented use of `ToolSet::disallow`: a disallowed tool becomes
        // *unavailable*, not merely denied, so the child sees the observed "No such tool available".
        let disallowed: BTreeSet<String> = set
            .names()
            .filter(|name| !allows(&allowlist, name))
            .map(str::to_string)
            .collect();
        set.disallow(&disallowed);
        let definitions: Vec<ToolDefinition> = set
            .names()
            .filter_map(|name| set.get(name))
            .map(|tool| ToolDefinition {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.schema(),
            })
            .collect();
        let runtime =
            jack_tools::ToolRuntime::new(set, self.engine.clone(), self.cwd.clone(), self.trust);
        let runner = crate::turn::PermittedRunner::new(
            runtime,
            self.cwd.clone(),
            self.allowed_roots.clone(),
        );
        let mut config = self.config.clone();
        if let Some(model) = &spec.model {
            config.model = model.clone();
        }
        // #220 thread guard: the child shares the lead's session id but is NOT the main thread — give
        // it its own agent id so the dynmem fold refuses it by construction (it must never fold, or
        // clobber the main thread's cue/prefix caches, with its own task prompt as the "cue").
        config.agent_id = Some(format!(
            "subagent-{}",
            SUBAGENT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        // P-21: a sub-agent runs on its OWN prompt, not the lead's. `self.config.clone()` above
        // carries the lead's `system`, so replace it with the definition's prompt + the P-22
        // trailer. This is the wiring that makes every sub-agent discipline reachable.
        //
        // P-22: the trailer's `# Environment` block is the lead's own §2.11 render, derived HERE
        // from the session facts (the assembler's `environment_block`) — the child sees the same
        // environment text the lead carries. Deriving it in `build` (rather than taking a string
        // from the caller) is what makes an empty trailer unrepresentable: the two call sites
        // passed `String::new()` before, dropping the block on every spawn.
        let environment_block = jack_core::prompt::environment_block(&self.facts);
        config.system = Some(jack_core::subagent_system_prompt(
            spec.subagent_type.as_deref(),
            &environment_block,
        ));
        Agent::new(Box::new(SharedProvider(self.provider.clone())), config)
            .with_tools(definitions, Box::new(runner))
    }
}

/// Whether `name` is inside a subagent type's allowlist (`ToolAllowlist`).
fn allows(allowlist: &ToolAllowlist, name: &str) -> bool {
    match allowlist {
        ToolAllowlist::All => true,
        ToolAllowlist::AllExcept(except) => !except.iter().any(|tool| tool == name),
        ToolAllowlist::Only(only) => only.iter().any(|tool| tool == name),
    }
}

/// Build the `Agent`-tool runner for a session: a [`SubagentRunner`] over [`ChildFactory`] with the
/// real [`RuntimeDispatcher`] attached, wrapped around the `inner` runner so every other tool still
/// dispatches normally.
///
/// `channel` is the shared queue: the caller must hand the **same** channel to the lead via
/// `Agent::with_background_reports` so a completed child's report is folded in on the lead's next
/// turn.
pub fn agent_tool_runner(
    provider: Arc<dyn Provider>,
    config: AgentConfig,
    cwd: PathBuf,
    engine: Arc<dyn PermissionEngine>,
    allowed_roots: Vec<PathBuf>,
    trust: WorkspaceTrust,
    facts: jack_core::prompt::Facts,
    channel: NotificationChannel,
    inner: Box<dyn ToolRunner>,
) -> Box<dyn ToolRunner> {
    let factory = ChildFactory {
        provider,
        config,
        cwd,
        engine,
        allowed_roots,
        trust,
        facts,
    };
    let dispatcher = RuntimeDispatcher::new(tokio::runtime::Handle::current());
    let spawner = SubagentRunner::new(factory).with_background(Arc::new(dispatcher), channel);
    Box::new(AgentToolRunner::new(spawner, inner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_core::prompt::Facts;
    use jack_perm::RulesEngine;

    /// A fixture session, mirroring the lead's own golden facts.
    fn facts() -> Facts {
        Facts {
            cwd: "/work/project".into(),
            is_git: true,
            os: "linux".into(),
            platform: "x86_64".into(),
            shell: "/bin/bash".into(),
            model: "jack-1".into(),
            knowledge_cutoff: "2026-01".into(),
            ..Default::default()
        }
    }

    fn factory(facts: Facts) -> ChildFactory {
        let provider: Arc<dyn Provider> = Arc::new(jack_core::testing::StubProvider::default());
        let engine: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        ChildFactory {
            provider,
            config: AgentConfig::default(),
            cwd: PathBuf::from("/work/project"),
            engine,
            allowed_roots: vec![],
            trust: WorkspaceTrust::Untrusted,
            facts,
        }
    }

    /// THE P-22 GOLDEN TEST — asserted at the **child seam**, the string a spawned child is actually
    /// sent, not on the lead's stream: `ChildFactory::build` → `AgentConfig::system`. The prompt must
    /// carry the sub-agent trailer **and** end with the lead's own `# Environment` render, derived by
    /// the assembler from the same facts the lead renders from (`prompt::environment_block`). Before
    /// the P-22 wire the caller passed `String::new()`, so the trailer's environment block was empty
    /// on every spawn; this pins the child-seam bytes against that regression.
    #[test]
    fn spawned_child_prompt_carries_the_leads_environment_trailer() {
        let facts = facts();
        let environment_block = jack_core::prompt::environment_block(&facts);
        let spec = SubagentSpec::from_input(&serde_json::json!({
            "description": "find it", "prompt": "look at src/", "subagent_type": "Explore"
        }))
        .unwrap();

        let child = factory(facts).build(&spec);
        let system = child
            .config()
            .system
            .as_deref()
            .expect("the child carries a system prompt");

        // The trailer's cwd-reset note is present (P-22's correctness note) …
        assert!(
            system.contains("Agent threads always have their cwd reset between bash calls"),
            "the sub-agent trailer is missing from the child prompt:\n{system}"
        );
        // … and the child carries the lead's `# Environment` block, byte-for-byte, at its tail.
        assert!(
            system.contains("# Environment"),
            "the child prompt must carry the Environment trailer:\n{system}"
        );
        assert!(
            system.ends_with(&environment_block),
            "the child prompt must end with the lead's # Environment render:\n{system}"
        );
        assert!(system.contains(" - Primary working directory: /work/project"));
        assert!(system.contains(" - You are powered by the model named jack-1."));
        // The sub-agent runs on its own prompt, never the lead's.
        assert!(!system.contains(jack_core::JACK_SYSTEM_PROMPT));
    }
}
