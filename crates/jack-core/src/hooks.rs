//! The lifecycle-hook firing seam (#174, umbrella #256).
//!
//! `jack-hooks` owns the config schema, the event names, the payload shapes and the fail-open
//! command runner. Before this module existed, **nothing outside that crate reached them**: the
//! config was parsed and dumped, and no event ever fired from a running binary. A constant with no
//! caller is not a hook.
//!
//! This module is the call seam. It carries only what slice 1 needs — the subagent pair — and is
//! shaped so the turn-loop events can reuse it without a second abstraction:
//!
//! - [`HookEmitter`] is where a fired event goes. It is a trait so the acceptance assertion can run
//!   against a recording sink **at the child boundary** instead of scraping the lead's stream.
//! - [`CommandHookEmitter`] is the real one: it hands the run to a detached thread and returns.
//! - [`SubagentHookSeam`] fixes the session facts once and builds the two payloads.
//!
//! ## Non-blocking, fail-open
//!
//! Emission never gates a turn. The real emitter returns as soon as the thread is spawned, so a
//! slow or hung hook cannot delay the caller; `jack-hooks` already treats a non-zero exit, a skip
//! and a timeout as reported outcomes rather than errors. Slice 1 deliberately does **not** assert
//! timeout behaviour — that semantic is unobserved (umbrella #256, acceptance constraints).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jack_hooks::{HooksConfig, SUBAGENT_START, SUBAGENT_STOP};
use serde_json::Value;

/// Where a fired lifecycle event goes.
///
/// Implementations must not block the caller: emission happens on the turn's path, and a hook that
/// hangs must never stall a session.
pub trait HookEmitter: Send + Sync {
    /// Fire `event` with `payload`. Fail-open by contract — this returns nothing to handle.
    fn emit(&self, event: &str, payload: &Value);
}

/// The real emitter: run the configured **command** hooks for `event`, off the calling thread.
///
/// `jack-hooks`' [`HooksConfig::emit`] is synchronous (it polls child hooks up to their timeout),
/// so it runs on a detached thread here. The thread owns everything it needs; the caller keeps no
/// handle and never joins it.
#[derive(Clone)]
pub struct CommandHookEmitter {
    config: Arc<HooksConfig>,
    cwd: PathBuf,
}

impl CommandHookEmitter {
    /// Build an emitter over the resolved hooks config, running commands in `cwd`.
    #[must_use]
    pub fn new(config: Arc<HooksConfig>, cwd: PathBuf) -> Self {
        Self { config, cwd }
    }
}

impl HookEmitter for CommandHookEmitter {
    fn emit(&self, event: &str, payload: &Value) {
        // Nothing configured for this event, nothing to spawn.
        if self
            .config
            .0
            .get(event)
            .is_none_or(|matchers| matchers.is_empty())
        {
            return;
        }
        let config = Arc::clone(&self.config);
        let cwd = self.cwd.clone();
        let event = event.to_owned();
        let payload = payload.clone();
        std::thread::spawn(move || {
            // Fail-open: the outcomes are the crate's report, not this seam's error.
            let _ = config.emit(&event, &payload, &cwd);
        });
    }
}

/// Resolve the session's hooks config and arm the subagent seam for `session_id` in `cwd`.
///
/// Hook arrays **combine** across the user → project → local layers (the observed aggregation;
/// the exact merge semantics beyond combination are not established, `hooks/hook-events.md` §2.1).
/// A layer that will not parse contributes nothing rather than aborting the session — the same
/// fail-open posture the bus itself takes.
///
/// `transcript_path` is the **parent** session's transcript (`<config-home>/projects/<slug>/
/// <session-id>.jsonl`), as observed in both subagent payload fixtures.
#[must_use]
pub fn open_session_seam(config_home: &Path, cwd: &Path, session_id: &str) -> SubagentHookSeam {
    let layers = jack_config::SettingsLayers::resolve(cwd, config_home);
    let mut config = HooksConfig::default();
    for path in [&layers.user, &layers.project, &layers.local] {
        if let Ok(Some(root)) = jack_config::read_layer(path) {
            let Some(hooks) = root.get("hooks") else {
                continue;
            };
            if let Ok(layer) = serde_json::from_value::<HooksConfig>(hooks.clone()) {
                for (event, matchers) in layer.0 {
                    config.0.entry(event).or_default().extend(matchers);
                }
            }
        }
    }
    let store = crate::session::SessionStore::new(config_home.to_path_buf(), cwd.to_path_buf());
    let transcript = store.transcript_path(session_id);
    let emitter = CommandHookEmitter::new(Arc::new(config), cwd.to_path_buf());
    SubagentHookSeam::new(
        Arc::new(emitter),
        session_id,
        transcript.to_string_lossy(),
        cwd.to_string_lossy(),
    )
}

/// The fixed session facts a subagent hook payload carries, plus the sink to fire at.
///
/// Cloned into a background job's completion path so `SubagentStop` fires where the child actually
/// joins, not where it was dispatched.
#[derive(Clone)]
pub struct SubagentHookSeam {
    emitter: Arc<dyn HookEmitter>,
    session_id: String,
    transcript_path: String,
    cwd: String,
}

impl SubagentHookSeam {
    /// Fix the session facts. `transcript_path` is the **parent** session's transcript — the same
    /// value `SessionStart` carries, not the child's own file (observed, `hooks/subagent-start.json`).
    #[must_use]
    pub fn new(
        emitter: Arc<dyn HookEmitter>,
        session_id: impl Into<String>,
        transcript_path: impl Into<String>,
        cwd: impl Into<String>,
    ) -> Self {
        Self {
            emitter,
            session_id: session_id.into(),
            transcript_path: transcript_path.into(),
            cwd: cwd.into(),
        }
    }

    /// Fire `SubagentStart` for a spawn that is about to run.
    pub fn start(&self, agent_id: &str, agent_type: &str) {
        let payload = jack_hooks::subagent_start_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            agent_id,
            agent_type,
        );
        self.emitter.emit(SUBAGENT_START, &payload);
    }

    /// Fire `SubagentStop` for a spawn that has joined, carrying the child's final message.
    ///
    /// `permission_mode` is the child's **resolved** mode when the caller knows it; `None` omits
    /// the field rather than inventing a default (umbrella #256).
    pub fn stop(
        &self,
        agent_id: &str,
        agent_type: &str,
        permission_mode: Option<&str>,
        last_assistant_message: &str,
    ) {
        let payload = jack_hooks::subagent_stop_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            agent_id,
            agent_type,
            last_assistant_message,
        );
        self.emitter.emit(SUBAGENT_STOP, &payload);
    }
}
