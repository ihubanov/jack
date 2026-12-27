//! The **real** [`jack_hooks::agent::AgentTransport`] (#572 §5): a tool-using, read-only sub-run
//! on the session's own model.
//!
//! The kind's contract — the system text, the forced `StructuredOutput` call, the fact that a
//! missing verdict **allows** — lives in [`jack_hooks::agent`], which is deliberately
//! dependency-light. What it cannot do there is *run* anything: a sub-run needs a provider, a tool
//! set and a permission engine. This module is where all three already are, so the driver lives
//! here and `jack-core`'s [`jack_core::hooks_agent::NoAgentTransport`] remains the honest refusal
//! for every caller that has no agent loop to lend.
//!
//! ## Why a separate OS thread
//!
//! [`jack_hooks::agent::AgentTransport::sub_run`] is **synchronous** because its caller is: the
//! `PreToolUse` gate runs on the turn's thread and must answer before the tool call executes, and
//! `UserPromptSubmit` runs on the same path. The sub-run is async (it drives the agent loop).
//! Blocking an async executor thread would deadlock a current-thread runtime and is refused
//! outright by `block_on` when called from inside a runtime context — which is exactly where the
//! gate runs. So the sub-run gets its own OS thread with its own current-thread runtime: no
//! nesting, no thread-local runtime context to violate, and the joined thread is the natural place
//! for the timeout to fire.
//!
//! ## Read-only, by the operator ruling on #601
//!
//! Judging a condition means *looking* — reading the tree, grepping it, running a read-only
//! command. It never means editing, and a hook that could mutate the tree while deciding whether an
//! action may proceed would be a strictly larger blast radius than the action it gates. So the tool
//! surface is the read-only subset (`Bash`, `Read`, `Glob`, `Grep`) with `Bash` constrained by
//! [`jack_perm::ReadOnlyBashEngine`] and no nested Jack. The agent fixture's ten-tool list
//! includes `Edit`/`Write`; Jack deliberately advertises fewer, and
//! `docs/spec/hooks/hook-kinds.md` records that as a declared narrowing rather than an oversight.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jack_core::{Agent, AgentConfig};
use jack_hooks::agent::{AgentVerdict, VerdictSlot};
use jack_hooks::Hook;
use jack_perm::{NoNestedJackEngine, PermissionEngine, ReadOnlyBashEngine, WorkspaceTrust};
use jack_provider::{ContentBlock, Message, Origin, Provider, Role, ToolDefinition};
use jack_tools::{Outcome, Tool, ToolContext, ToolRuntime};

use crate::turn::PermittedRunner;

/// The tools a judging sub-run may hold: read-only inspection, never mutation.
///
/// `Monitor` is absent for the reason `jack-core::agents` excludes it from every read-only type —
/// the read-only Bash engine classifies `Bash` and would not classify a `Monitor` script, so
/// advertising it here would hand the sub-run an unclassified shell.
const ALLOWED_TOOLS: &[&str] = &["Bash", "Read", "Glob", "Grep"];

/// The output cap for one sub-run: the observed request's `max_tokens` (`hook-kinds-agent.json`,
/// `model_request.max_tokens = 32000`). A verdict is a boolean and a reason; the budget is there
/// for the reading, not the answer.
const HOOK_SUBRUN_MAX_TOKENS: u32 = 32_000;

/// The `StructuredOutput` tool the sub-run's verdict is forced through.
///
/// The hook's system text tells the model it MUST call this exactly once. Its only job is to move
/// the call's input into the shared [`VerdictSlot`], where [`AgentHookDriver::sub_run`] reads it
/// after the run joins. A second call is last-wins (see [`VerdictSlot::record`]) — the model
/// corrected itself, and failing closed on that would invert §6's fail-open posture.
struct StructuredOutput {
    slot: Arc<VerdictSlot>,
}

#[async_trait::async_trait]
impl Tool for StructuredOutput {
    fn name(&self) -> &str {
        jack_hooks::agent::STRUCTURED_OUTPUT_TOOL
    }

    fn description(&self) -> &str {
        jack_hooks::agent::STRUCTURED_OUTPUT_DESCRIPTION
    }

    fn schema(&self) -> serde_json::Value {
        jack_hooks::agent::structured_output_schema()
    }

    async fn call(&self, input: serde_json::Value, _ctx: &ToolContext) -> Outcome {
        self.slot.record(&input);
        Outcome::ok("Recorded.")
    }
}

/// Drives one `agent` hook sub-run through the session's own provider and tool machinery.
///
/// Built once per session (`-p` and the TUI both construct it beside the prompt transport) and
/// shared through the seam, so a `type:"agent"` entry configured in any layer can reach it. It
/// holds the session's **own** provider and resolved model — there is no separate model setting for
/// hooks, which is the same ruling the `prompt` kind follows.
pub struct AgentHookDriver {
    provider: Arc<dyn Provider>,
    model: String,
    cwd: PathBuf,
    /// The session's engine, wrapped read-only for this sub-run. Taking the lead's engine (rather
    /// than a fresh allow-all) keeps `JACK_PERM_DENY` and the credential guard in force inside the
    /// sub-run: a guarding sub-run may not do what the session it guards may not do.
    engine: Arc<dyn PermissionEngine>,
    trust: WorkspaceTrust,
}

impl AgentHookDriver {
    /// Build the driver over the session's provider, model, working directory and engine.
    #[must_use]
    pub fn new(
        provider: Arc<dyn Provider>,
        model: impl Into<String>,
        cwd: PathBuf,
        engine: Arc<dyn PermissionEngine>,
        trust: WorkspaceTrust,
    ) -> Self {
        Self {
            provider,
            model: model.into(),
            cwd,
            engine,
            trust,
        }
    }

    /// The read-only tool set the sub-run is given: the shared built-ins narrowed to
    /// [`ALLOWED_TOOLS`], with the verdict tool added last so it is always advertised.
    fn tool_set(&self, slot: Arc<VerdictSlot>) -> jack_tools::ToolSet {
        let mut set = jack_tools::default_set();
        // `disallow` removes by name, so the complement is what gets removed. This is the same
        // removal half of the tool-selection surface `--disallowed-tools` uses, which is what keeps
        // the sub-run's advert and its runtime holding the SAME set.
        let keep: std::collections::BTreeSet<&str> = ALLOWED_TOOLS.iter().copied().collect();
        let drop: std::collections::BTreeSet<String> = set
            .names()
            .filter(|name| !keep.contains(name))
            .map(str::to_owned)
            .collect();
        set.disallow(&drop);
        set.register(Arc::new(StructuredOutput { slot }));
        set
    }
}

impl jack_hooks::agent::AgentTransport for AgentHookDriver {
    fn sub_run(
        &self,
        hook: &Hook,
        payload: &serde_json::Value,
        timeout: Duration,
    ) -> Result<Option<AgentVerdict>, String> {
        // Validated upstream by `run_agent_hook`, but a driver is a public seam: refuse the entry
        // rather than ask the model a blank question.
        let prompt_text = hook
            .prompt
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| "agent hook has no `prompt`".to_string())?;

        let slot = Arc::new(VerdictSlot::new());
        let set = self.tool_set(Arc::clone(&slot));

        // Definitions are snapshotted BEFORE the runtime takes the set by value; the advert and the
        // dispatch must be the same set or the model is told about a tool it cannot call.
        let definitions: Vec<ToolDefinition> = set
            .names()
            .filter_map(|name| set.get(name))
            .map(|tool| ToolDefinition {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.schema(),
            })
            .collect();

        // Read-only over the session's own engine: the sub-run may inspect, never mutate.
        let engine: Arc<dyn PermissionEngine> = Arc::new(NoNestedJackEngine::new(Arc::new(
            ReadOnlyBashEngine::new(self.engine.clone()),
        )));
        let runtime = ToolRuntime::new(set, engine, self.cwd.clone(), self.trust);
        let cwd = self.cwd.clone();

        let config = AgentConfig {
            model: self.model.clone(),
            system: Some(jack_hooks::agent::SYSTEM_TEXT.to_string()),
            max_tokens: HOOK_SUBRUN_MAX_TOKENS,
            stream: true,
            ..AgentConfig::default()
        };

        let agent = Agent::new(
            crate::subagents::shared_provider(Arc::clone(&self.provider)),
            config,
        )
        .with_tools(
            definitions,
            Box::new(PermittedRunner::new(runtime, cwd, Vec::new())),
        );

        let messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: jack_hooks::agent::user_message(prompt_text, payload),
            }],
            is_meta: false,
            // #962 M2: the prompt text a hook (or plugin) hands its sub-run is that run's TASK,
            // like a helper's. Operator would claim the operator wrote a frame they never typed.
            origin: Origin::Task,
        }];

        // The run happens on its own thread — see the module doc for why the turn's thread cannot
        // be blocked and the executor's cannot be nested into.
        let (tx, rx) = std::sync::mpsc::channel();
        let joined = std::thread::Builder::new()
            .name("agent-hook-subrun".to_string())
            .spawn(move || {
                let result = run_on_fresh_runtime(agent, messages);
                // A closed receiver means this thread lost the timeout race and nobody will read
                // the verdict; dropping it is the whole cleanup.
                let _ = tx.send(result);
            })
            .map_err(|err| format!("could not start the sub-run thread: {err}"))?;

        // The driver owns the wait, so the deadline is enforced HERE rather than passed down: a
        // hook that overran its `timeout` is a failure the caller must see (§6), not a hang.
        let result = match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // The thread is left to finish and drop its result; it holds no lock the caller
                // needs and its own provider call is bounded by the transport's read timeout.
                drop(joined);
                return Err(format!(
                    "the sub-run did not finish within {}s",
                    timeout.as_secs()
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the sub-run thread ended without reporting".to_string());
            }
        };
        result?;
        // `None` here is the *documented* allow (§6): the sub-run finished without calling
        // `StructuredOutput`, which is a missing verdict, not a denial.
        Ok(slot.take())
    }
}

/// Drive the agent loop on a runtime of this thread's own, so no surrounding executor context is
/// violated.
fn run_on_fresh_runtime(agent: Agent, messages: Vec<Message>) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("could not start a runtime for the sub-run: {err}"))?;
    runtime
        .block_on(agent.run_with_cancel(messages, None, None))
        .map(|_| ())
        .map_err(|err| err.to_string())
}
