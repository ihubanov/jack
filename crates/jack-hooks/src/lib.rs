//! # jack-hooks — the hook bus seam
//!
//! This crate owns the *shape* of Jack's lifecycle hook bus, grounded in
//! `docs/spec/hooks/hook-events.md` (M0, issue #6) and plan §5.
//!
//! ## What is here (observed, §1–§3)
//!
//! - [`HooksConfig`] — the settings `hooks` block: **event name → matcher containers → hooks**
//!   (§1). A command hook receives the event payload as **JSON on stdin**.
//! - The **event set + order** (§2): [`SESSION_START`] → [`USER_PROMPT_SUBMIT`] →
//!   [`PRE_TOOL_USE`] → [`POST_TOOL_USE`] → [`STOP`] → [`SESSION_END`], plus
//!   [`SUBAGENT_START`] — the **10th** event, fired when a **subagent spawns** (§3.1, observed on
//!   a real `Agent`-tool spawn; jack-spec #174). [`subagent_start_payload`] builds its payload and
//!   [`HooksConfig::emit`] is the fire path. [`PRE_COMPACT`] is the one name that is neither: it is
//!   **accepted as a config key and can never fire** — summary compaction is `WONT` (H-04), so
//!   there is no trigger to fire it from and none is planned (#572 §3).
//! - [`run_command_hooks`] — runs an event's **command** hooks, feeding the payload (§3) on
//!   stdin, **fail-open** (plan §5): a hook that is not a command, has no command, exits
//!   non-zero (other than exit code `2`), or times out is **warned and skipped — never blocks**
//!   the turn. A child that exits **`2`** **blocks** ([`HookOutcome::Blocked`]).
//!
//! ## What is deliberately NOT here
//!
//! - **Applying a control decision** — [`interpret_control`] *parses* the observed forms into a
//!   [`HookOutcome`]: `{"decision":"block","reason":…}` → [`HookOutcome::Blocked`] (§8);
//!   `{"decision":"approve"}` → [`HookOutcome::Approved`] (§8.1); the newer nested
//!   `{"hookSpecificOutput":{"permissionDecision":"deny"/"allow",…}}` → `Blocked`/`Approved`;
//!   `hookSpecificOutput.additionalContext` → [`HookOutcome::ContextAdded`] (§8.2). The **turn
//!   engine** acts on the outcome; this crate never aborts a tool call itself. The **ask/modify**
//!   decision is **not** established and is not parsed. (The older note here — that the prompt
//!   decision was "not established (§7 / jack-spec #70)" — was stale: the decision contract for
//!   all four kinds is now specced in `docs/spec/hooks/hook-kinds.md`, and #70 was the
//!   conformance-fixtures umbrella, which never covered hook kinds.)
//! - **Matcher grammar beyond the supported forms** — absent matcher and `"*"` match every tool
//!   (§2.3, measured); an exact tool name matches that tool (§8.1); `A|B` alternation is a
//!   **declared extension** (the observed CLI's grammar beyond exact tool names is unmeasured —
//!   §8.1 "not reproduced"). General wildcards/regex are not implemented.
//! - **Hook types beyond `command` and `http`** — `prompt` and `agent` are parsed and preserved but
//!   never run (they need a model request, a separate lane), so such an entry yields
//!   [`HookOutcome::Skipped`] and is **named** by [`HooksConfig::inert_hooks`], so an inert guard
//!   is reported once at config load rather than looking like a working one (#572 §5).
//!
//! ## Clean-room note
//!
//! The config schema, event set, and payload *field sets* are observed from the running
//! reference; fail-open is plan §5 (not observed — §7). No reference source was read.

#![deny(missing_docs)]

/// The **`agent`** kind (#572 §5): a tool-using sub-run, gated on a `StructuredOutput` call. See
/// [`agent`].
pub mod agent;
/// The **child-environment scrub** (#385): the matcher that keeps secret-bearing variables out of
/// a hook child. See [`child_env`].
pub mod child_env;
pub mod http;
/// The **`prompt`** kind (#572 §5): one model request, gated on `ok`. See [`prompt`].
pub mod prompt;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `SessionStart` — fired first, carries a `source` (§3).
pub const SESSION_START: &str = "SessionStart";
/// `UserPromptSubmit` — carries `prompt` + `permission_mode`.
pub const USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
/// `PreToolUse` — carries `tool_name`/`tool_input`/`tool_use_id`.
pub const PRE_TOOL_USE: &str = "PreToolUse";
/// `PostToolUse` — carries `tool_name`/`tool_input`/`tool_response`/`tool_use_id`.
pub const POST_TOOL_USE: &str = "PostToolUse";
/// `PostToolUseFailure` — the `PostToolUse` call fields plus `error`/`is_interrupt` (§3.3).
///
/// It **replaces** the success arm rather than joining it: a call that ran and came back an error
/// fires this and not `PostToolUse` (spec §3.3), so a hook watching either one sees every call
/// exactly once.
pub const POST_TOOL_USE_FAILURE: &str = "PostToolUseFailure";
/// `Stop` — carries `stop_hook_active`/`last_assistant_message`.
pub const STOP: &str = "Stop";
/// `SessionEnd` — carries `reason`.
pub const SESSION_END: &str = "SessionEnd";
/// Configured-but-not-fired in the observed run (§2).
pub const NOTIFICATION: &str = "Notification";
/// Configured-but-not-fired in the observed run (§2).
pub const SUBAGENT_STOP: &str = "SubagentStop";
/// `PreCompact` — **reserved and unsupported**: accepted as a config key, never fired.
///
/// Summary compaction is `WONT` (`docs/harness-implementation-plan.md` H-04, superseded by the
/// operator's 2026-10-17 ruling that dynamic memories replace conversation compaction), so there is
/// nothing to fire this event from and no firing site is planned. The **name** is kept because the
/// reference accepts it as a `hooks` key: a config that spells it must still parse rather than
/// fail. The self-map lists it under `unsupported_events`, never under `events` (#572 §3).
pub const PRE_COMPACT: &str = "PreCompact";
/// `SubagentStart` — the **10th** event, fired when a **subagent spawns** (§2/§3.1, jack-spec
/// #174). Carries `agent_id` + `agent_type`; see [`subagent_start_payload`].
pub const SUBAGENT_START: &str = "SubagentStart";

/// The hook **kinds** that execute: `command`, `http` and `prompt`.
///
/// `http` runs as of #572 §5 — the kind POSTs the event payload to the configured URL and
/// gates on the `decision`/`permissionDecision` vocabulary, with the **status checked before the
/// body** (`docs/spec/hooks/hook-kinds.md` §4/§6). It shares the `command` kind's verdict
/// vocabulary and, deliberately, NOT the `prompt` kind's `ok`.
///
/// `prompt` runs as of #572 §5 too ([`prompt`]): it issues **one** model request with no tools and
/// gates on `ok`. It is only reachable through [`HooksConfig::decide_with`], never through
/// [`HooksConfig::emit_with`] — a prompt hook needs a **verdict**, and `emit` has no way to return
/// one (see [`prompt::skipped_in_emit`]).
///
/// `agent` runs as of #572 §5 too ([`agent`]): it spawns a **tool-using sub-run** whose verdict
/// arrives as a `StructuredOutput` tool call — never as the reply text, and never through
/// [`interpret_control`]. Like `prompt` it is reachable only through [`HooksConfig::decide_with`],
/// because a fire-and-forget `emit` has nowhere to put a verdict.
pub const RUNNABLE_HOOK_KINDS: [&str; 4] = ["command", "http", "prompt", "agent"];

/// The fired event order observed for a one-tool `-p` turn (§2).
pub const FIRING_ORDER: &[&str] = &[
    SESSION_START,
    USER_PROMPT_SUBMIT,
    PRE_TOOL_USE,
    POST_TOOL_USE,
    STOP,
    SESSION_END,
];

/// One hook entry (§1): a `type`, plus the fields that kind needs, and an optional `timeout`
/// (seconds).
///
/// `command`, `http`, `prompt` and `agent` all run ([`RUNNABLE_HOOK_KINDS`]). An `http` entry's
/// `url` is **required and absolute** (§4);
/// `headers` is an optional map merged into the POST **verbatim**. A `prompt` entry's `prompt` is
/// **required** (§2): omitting it discards the entry at load and [`HooksConfig::inert_hooks`]
/// reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hook {
    /// The hook type (`"command"`, `"http"`, `"prompt"` and `"agent"` run).
    #[serde(rename = "type")]
    pub kind: String,
    /// The shell command a `command` hook runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The absolute URL an `http` hook POSTs the event payload to (§4). Required for that kind; a
    /// missing or relative value drops the entry fail-open and is reported by
    /// [`HooksConfig::inert_hooks`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Extra request headers for an `http` hook, merged **verbatim** (§4) — a configured
    /// `Authorization` value arrives at the server intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// The natural-language instruction a **`prompt`** hook judges against (§2). Required for that
    /// kind: the text becomes the first half of the hook's own model request, so an entry without
    /// it has nothing to ask and is discarded at load rather than sent as a blank question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional timeout in **seconds** (§1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// The **absolute paths this command addresses through the plugin root**, filled in by whoever
    /// expanded the root (`jack_core::hooks::merge_plugin_hooks`) and empty otherwise.
    ///
    /// A plugin hook whose script is not there cannot run at all, and until #715 the failure looked
    /// like an ordinary `Failed` — a notice, i.e. a passing guard. Keeping the words here (rather
    /// than re-parsing the command later) lets [`unrunnable_hooks`] check the very paths the command
    /// will open, and lets a caller report them at startup, before the first tool call.
    ///
    /// Expansion single-quotes each path, so a whitespace split of the command would be ambiguous;
    /// this is the unambiguous record of the same words. It is **not** serialized: the field is
    /// derived from the command, and a round-trip through JSON passes the unexpanded text anyway.
    #[serde(skip)]
    pub probe_paths: Vec<std::path::PathBuf>,
    /// The **plugin whose `hooks/hooks.json` declared this entry**, for the failure line.
    ///
    /// A failing hook used to log as a bare `hook PostToolUse failed: …` — the event and an exit
    /// code, with no way to tell WHICH plugin it belonged to. Measured on a live fleet: one broken
    /// plugin's hook fired on every tool call for 22 h (11,730 firings, all failing) and the log
    /// never named it, so the cost was visible while the cause was not.
    ///
    /// Filled in by [`jack_core::hooks::merge_plugin_hooks`], the one place a plugin root is known.
    /// `None` for a user/project/local layer hook, which has no plugin and needs none — the config
    /// layer itself is the provenance there (and the path is a `settings.json` the operator wrote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

/// The outcome, with `hook`'s plugin named when it is a failure (#329).
///
/// Only the two failure kinds are qualified: an `Ok`/`Blocked` line is read once and is not the
/// signal this exists for, and a `Skipped` already says why. Applied at every dispatch site rather
/// than at the four `format!` sites, so a new failure branch cannot forget it — and a hook from a
/// settings layer carries no plugin, so its line is returned unchanged.
///
/// The prefix itself is #340's [`label`], not a second spelling of it: #340 names the plugin at the
/// `format!` sites, this names it at the outcome, and both now read the one function. Only the
/// wrapper differs, so the two cannot drift apart on punctuation or on which kinds are qualified.
fn qualify(hook: &Hook, outcome: HookOutcome) -> HookOutcome {
    // #722: a `Blocked` outcome names the hook that refused the call, so the `--debug` tool-call
    // line can carry `failure=hook-deny:<name>` and a watcher can count denies — and tell two
    // guards apart — from the log alone. Attached HERE, the one place that still holds the `Hook`,
    // and BEFORE the plugin-prefix early return below: a settings-layer hook has no plugin and its
    // deny needs the name just as much.
    let outcome = match outcome {
        HookOutcome::Blocked { reason, hook: None } => HookOutcome::Blocked {
            reason,
            hook: Some(hook_name(hook)),
        },
        other => other,
    };
    let prefix = label(hook);
    if prefix.is_empty() {
        return outcome;
    }
    let name = |reason: String| format!("{prefix}{reason}");
    match outcome {
        HookOutcome::Failed { reason } => HookOutcome::Failed {
            reason: name(reason),
        },
        HookOutcome::Unrunnable { reason } => HookOutcome::Unrunnable {
            reason: name(reason),
        },
        other => other,
    }
}

/// A **matcher container** — the outer array element (§1): an optional `matcher` and its hooks.
///
/// A matcher is applied as a tool filter: an absent matcher and `"*"` match every tool (§2.3,
/// measured); an exact tool name matches that tool (§8.1); `A|B` alternation is a **declared
/// extension**. See [`run_command_hooks`] for the measured/declared split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookMatcher {
    /// Optional tool matcher: absent or `"*"` matches all; otherwise `|`-separated exact tool
    /// names (whitespace-trimmed; an empty alternative matches nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    /// The hooks to run for a matching event.
    pub hooks: Vec<Hook>,
}

/// The settings `hooks` block (§1): **event name → matcher containers**.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HooksConfig(pub BTreeMap<String, Vec<HookMatcher>>);

impl HooksConfig {
    /// The matcher containers configured for an event name.
    #[must_use]
    pub fn for_event(&self, event: &str) -> &[HookMatcher] {
        self.0.get(event).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The hooks of `event` whose matcher admits the payload's tool, flattened and in **configured
    /// order** (#1056).
    ///
    /// The order is the config's, because both dispatch paths resolve verdicts by walking the
    /// result slice in order — the first `Blocked` wins — so the winner must not depend on which
    /// hook happened to finish first once they run side by side.
    fn matching_hooks<'a>(&'a self, event: &str, payload: &Value) -> Vec<&'a Hook> {
        let tool = payload.get("tool_name").and_then(Value::as_str);
        self.for_event(event)
            .iter()
            .filter(|matcher| matcher_matches(matcher.matcher.as_deref(), tool))
            .flat_map(|matcher| matcher.hooks.iter())
            .collect()
    }

    /// **Emit** an event on the bus: run its **command** hooks with `payload` (§3) on stdin and its
    /// **http** hooks with the same payload POSTed to their `url` (§4), fail-open (plan §5).
    ///
    /// This is the thin fire path used by the lifecycle seam — e.g. the subagent spawn calls
    /// `emit(SUBAGENT_START, &subagent_start_payload(..), cwd)`. The http kind runs through the
    /// built-in [`http::StdHttpTransport`]; a caller that needs a different client (a reqwest-backed
    /// one, say) calls [`Self::emit_with`] instead. Both are **synchronous** and bounded by each
    /// hook's configured timeout, which is why the transport seam in [`http`] is a sync trait.
    #[must_use]
    pub fn emit(&self, event: &str, payload: &Value, cwd: &Path) -> Vec<HookOutcome> {
        self.emit_with(event, payload, cwd, &http::StdHttpTransport::new())
    }

    /// **Emit** an event, driving the `http` kind through `transport` rather than the built-in one.
    ///
    /// The seam exists so the http kind is testable without a live server, and so a caller already
    /// holding an HTTP client (an async one, driven from its own runtime — the shape
    /// `jack-provider`'s `ReqwestTransport` uses) can supply it without this crate taking a
    /// dependency on it. Command hooks are unaffected by the choice.
    #[must_use]
    pub fn emit_with(
        &self,
        event: &str,
        payload: &Value,
        cwd: &Path,
        transport: &dyn http::HttpTransport,
    ) -> Vec<HookOutcome> {
        // #1056: one ordered pass over the config to collect the hooks that match, then those hooks
        // run side by side and their outcomes come back in the SAME order they were configured in.
        // Running all commands and then all http would fire them out of order and (before the skip
        // in `run_command_hooks`) report each http hook twice.
        let hooks = self.matching_hooks(event, payload);
        run_together(&hooks, false, |hook| {
            qualify(
                hook,
                if hook.kind == http::KIND {
                    http::run_http_hook(hook, payload, transport, None)
                } else if hook.kind == prompt::KIND {
                    // #572 §5 ruling 3: `emit` deliberately does NOT run a prompt hook. Its
                    // contract is a fire-and-forget side effect, but this kind exists to produce a
                    // **verdict**, which `emit` cannot return — running it here would spend a model
                    // request nobody reads. It is dispatched by [`Self::decide`] instead, and the
                    // skip says so rather than silently dropping the hook.
                    prompt::skipped_in_emit()
                } else if hook.kind == agent::KIND {
                    // Same ruling for `agent`, and a stronger version of the same waste: this kind
                    // spends a whole tool-using sub-run. `emit` has nowhere to put its verdict, so
                    // it is dispatched by [`Self::decide_with`] and skipped here by name.
                    agent::skipped_in_emit()
                } else {
                    run_one(hook, payload, cwd)
                },
            )
        })
    }

    /// **Decide** an event: run its `command`, `http` **and `prompt`** hooks in configured order
    /// and return every outcome, so a caller can act on a control verdict.
    ///
    /// This is the synchronous counterpart of [`Self::emit`], and the only path on which the
    /// `prompt` kind runs (#572 §5 ruling 3): a prompt hook needs its answer read, so it cannot be
    /// a fire-and-forget side effect. A caller that has no model to ask passes a transport whose
    /// [`prompt::PromptTransport::judge`] fails, which is reported (fail-open) rather than silently
    /// running nothing.
    ///
    /// The walk is **shared with `emit_with` in shape**: one ordered pass over the config,
    /// dispatching each hook to ITS kind's runner, so hooks keep their configured order within an
    /// event. Only an explicit negative verdict from a kind blocks; everything else is returned for
    /// the caller to interpret by its own rules.
    #[must_use]
    pub fn decide_with(
        &self,
        event: &str,
        payload: &Value,
        cwd: &Path,
        http_transport: &dyn http::HttpTransport,
        prompt_transport: &dyn prompt::PromptTransport,
        agent_transport: &dyn agent::AgentTransport,
    ) -> Vec<HookOutcome> {
        // #1056: the same shape as `emit_with` — the matching hooks are collected in one ordered
        // pass, run side by side, and their outcomes come back in configured order (a caller walks
        // them and takes the first deny, so completion order would pick a winner at random).
        let hooks = self.matching_hooks(event, payload);
        run_together(&hooks, true, |hook| {
            qualify(
                hook,
                if hook.kind == http::KIND {
                    http::run_http_hook(hook, payload, http_transport, None)
                } else if hook.kind == prompt::KIND {
                    prompt::run_prompt_hook(hook, payload, prompt_transport, None)
                } else if hook.kind == agent::KIND {
                    // #572 §5: an `agent` hook is a tool-using **sub-run**. The driver that owns
                    // the agent loop is supplied by the caller (it holds the provider and the tool
                    // set); this crate only adapts it to the borrowed `Fn` shape the kind's
                    // contract is written against. A caller with no agent loop passes
                    // [`agent::AgentTransport`]'s refusal, which reports `Failed` (fail-open)
                    // rather than judging the entry with a mechanism that is not what it asked
                    // for.
                    agent::run_agent_hook(
                        hook,
                        payload,
                        &|hook, payload, timeout| agent_transport.sub_run(hook, payload, timeout),
                        None,
                    )
                } else {
                    run_one(hook, payload, cwd)
                },
            )
        })
    }

    /// [`Self::decide_with`] over the built-in HTTP transport.
    ///
    /// The prompt and agent transports are still required — there is no built-in *model* to ask and
    /// no built-in *agent loop* to drive — so this stays explicit about the caller's responsibility
    /// rather than defaulting either to a silent no-op.
    #[must_use]
    pub fn decide(
        &self,
        event: &str,
        payload: &Value,
        cwd: &Path,
        prompt_transport: &dyn prompt::PromptTransport,
        agent_transport: &dyn agent::AgentTransport,
    ) -> Vec<HookOutcome> {
        self.decide_with(
            event,
            payload,
            cwd,
            &http::StdHttpTransport,
            prompt_transport,
            agent_transport,
        )
    }

    /// The entries in this config that can **never run**, as operator-facing lines (#572 §5).
    ///
    /// Only [`RUNNABLE_HOOK_KINDS`] execute. Every other kind is preserved by the parser and then
    /// inert, so without this the silence is indistinguishable from a working guard: the config
    /// parses, the matcher matches, and nothing happens — the exact failure the `plugin` surface
    /// exists to prevent.
    ///
    /// **Each kind is validated on its own required field.** A `command` hook with no `command`
    /// cannot run, and an `http` hook with a missing or relative `url` is dropped at load (§4) —
    /// being dropped silently is the same #572 §5 failure, so it is reported in the spec's
    /// own wording. The two are separate arms: an `http` hook legitimately has **no** `command`,
    /// so a shared "no `command`" arm would warn about a hook that now works.
    ///
    /// Reporting is per **config**, not per firing: a `prompt` hook on `PreToolUse` would
    /// otherwise print once per tool call, which is noise rather than a warning.
    #[must_use]
    pub fn inert_hooks(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (event, matchers) in &self.0 {
            for matcher in matchers {
                for hook in &matcher.hooks {
                    if !RUNNABLE_HOOK_KINDS.contains(&hook.kind.as_str()) {
                        out.push(format!(
                            "{event}: hook type '{}' never runs — only {} is executed (#572 §5)",
                            hook.kind,
                            RUNNABLE_HOOK_KINDS.join("/")
                        ));
                    } else if hook.kind == http::KIND {
                        if let Err(reason) = http::validate_http_url(hook.url.as_deref()) {
                            out.push(format!(
                                "{event}: {}",
                                http::invalid_http_entry("url", &reason)
                            ));
                        }
                    } else if hook.kind == prompt::KIND {
                        // §2: `prompt` is required. Reported in the spec's validator wording, and
                        // as its OWN arm — a prompt hook legitimately has no `command`, so the
                        // commandless arm below must stay gated on the kind.
                        if let Err(reason) = prompt::validate_prompt(hook.prompt.as_deref()) {
                            out.push(format!(
                                "{event}: {}",
                                prompt::invalid_prompt_entry("prompt", &reason)
                            ));
                        }
                    } else if hook.kind == agent::KIND {
                        // §3/§7: `agent` requires `prompt` by the same rule, but reports it with
                        // its OWN wording — the two kinds are deliberately not normalised, here as
                        // in their block texts.
                        if let Err(reason) = agent::validate_prompt(hook.prompt.as_deref()) {
                            out.push(format!(
                                "{event}: {}",
                                agent::invalid_agent_entry("prompt", &reason)
                            ));
                        }
                    } else if hook.kind == "command" && hook.command.is_none() {
                        out.push(format!(
                            "{event}: command hook has no `command` — it can never run (#572 §5)"
                        ));
                    }
                }
            }
        }
        out
    }
}

/// The **`SubagentStart`** payload (§3.1) — built when a subagent spawns (jack-spec #174).
///
/// Observed from an `Agent`-tool spawn (fixture `hooks/subagent-start.json`): the
/// **common** four fields (`session_id`, `transcript_path`, `cwd`, `hook_event_name`) plus
/// `agent_id` and `agent_type`. It carries **no** `permission_mode` — unlike its sibling
/// `SubagentStop`. `transcript_path` is the **parent** session's transcript, not the child's.
#[must_use]
pub fn subagent_start_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    agent_id: &str,
    agent_type: &str,
) -> Value {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "agent_id": agent_id,
        "agent_type": agent_type,
        "hook_event_name": SUBAGENT_START,
    })
}

/// The **`SubagentStop`** payload (§3.1) — built when a subagent joins (jack-spec #174).
///
/// Observed from the same `Agent`-tool spawn that captured `SubagentStart`
/// (fixture `hooks/subagent-start.json`): the **common** four fields, plus
/// `permission_mode`, `agent_id`, `agent_type`, `stop_hook_active`,
/// `agent_transcript_path` and `last_assistant_message`. `agent_id` is the **same** opaque id
/// `SubagentStart` carried.
///
/// **Declared, not observed** (and therefore left out rather than invented):
/// `agent_transcript_path` — Jack does not yet write a per-subagent transcript file, so there is
/// no honest value to send. `permission_mode` is included **only** when the caller knows the
/// child's resolved mode (`None` omits it), rather than fabricating a default.
#[must_use]
pub fn subagent_stop_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    permission_mode: Option<&str>,
    agent_id: &str,
    agent_type: &str,
    last_assistant_message: &str,
) -> Value {
    let mut payload = serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "agent_id": agent_id,
        "agent_type": agent_type,
        "hook_event_name": SUBAGENT_STOP,
        "stop_hook_active": false,
        "last_assistant_message": last_assistant_message,
    });
    if let (Some(mode), Some(map)) = (permission_mode, payload.as_object_mut()) {
        map.insert("permission_mode".to_owned(), Value::String(mode.to_owned()));
    }
    payload
}

/// The **`SessionStart`** payload (§3) — built when a session begins.
///
/// Observed from a one-tool `-p` turn (fixture `hooks/hook-payloads.json`):
/// the **common** four fields plus `source`. The capture recorded a fresh session, so `source` is
/// `"startup"`; the resume/fork variants are **unobserved** and are declared non-coverage rather
/// than invented (umbrella #256).
///
/// `watches` (#298) is the session's own addition, not part of the capture: the background watches
/// this session has already armed, so a hook can see on the way in what the previous one left
/// behind instead of asking Jack's internals. It is omitted entirely when the caller has no list
/// to give, so a run with no watch store at all keeps the captured shape byte for byte.
#[must_use]
pub fn session_start_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    source: &str,
    watches: Option<&[Value]>,
) -> Value {
    let mut payload = serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": SESSION_START,
        "source": source,
    });
    if let (Some(list), Some(map)) = (watches, payload.as_object_mut()) {
        map.insert("watches".to_owned(), Value::Array(list.to_vec()));
    }
    payload
}

/// The **`UserPromptSubmit`** payload (§3) — built when a user turn is submitted.
///
/// Observed from the same capture: the common four fields plus `permission_mode` and `prompt`.
/// `permission_mode` is included **only** when the effective mode is known (`None` omits the
/// field rather than fabricating a value), matching the `SubagentStop` precedent.
#[must_use]
pub fn user_prompt_submit_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    permission_mode: Option<&str>,
    prompt: &str,
) -> Value {
    let mut payload = serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": USER_PROMPT_SUBMIT,
        "prompt": prompt,
    });
    if let (Some(mode), Some(map)) = (permission_mode, payload.as_object_mut()) {
        map.insert("permission_mode".to_owned(), Value::String(mode.to_owned()));
    }
    payload
}

/// Which subagent a tool call belongs to (#310).
///
/// Carried as one parameter so the payload builders stay within clippy's argument budget, and so the
/// two halves can never be supplied apart. `None` — the lead's own turn — inserts neither key.
#[derive(Debug, Clone, Copy)]
pub struct AgentIdentity<'a> {
    /// The same opaque id the child's spawned event carries.
    pub id: &'a str,
    /// The spawn's agent type.
    pub agent_type: &'a str,
}

/// Add the subagent identity to a tool-call payload (#310).
///
/// A tool call made **inside** a subagent carries the same opaque `agent_id` its `SubagentStart`
/// carried and the spawn's `agent_type`, so a guard can tell a child's call from the lead's. The
/// lead's calls carry neither key, so existing hooks see an unchanged payload: a hook tests for the
/// key's presence, never for a value.
fn insert_agent_fields(payload: &mut Value, agent: Option<AgentIdentity<'_>>) {
    if let (Some(agent), Some(map)) = (agent, payload.as_object_mut()) {
        map.insert("agent_id".to_owned(), Value::String(agent.id.to_owned()));
        map.insert(
            "agent_type".to_owned(),
            Value::String(agent.agent_type.to_owned()),
        );
    }
}

/// The fields every tool-call payload shares, in one parameter (#310).
///
/// Grouped so the three builders stay within clippy's argument budget without an allow attribute: the
/// common spine is the same for all of them, and only the event-specific extras differ.
#[derive(Debug, Clone, Copy)]
pub struct ToolCall<'a> {
    /// The session the call belongs to.
    pub session_id: &'a str,
    /// The transcript file the session is recording to.
    pub transcript_path: &'a str,
    /// The session's working directory.
    pub cwd: &'a str,
    /// Included only when the effective mode is known; `None` omits the field.
    pub permission_mode: Option<&'a str>,
    /// The tool being called.
    pub tool_name: &'a str,
    /// The arguments the model passed.
    pub tool_input: &'a Value,
    /// The call's opaque id, passed through unchanged.
    pub tool_use_id: &'a str,
}

impl ToolCall<'_> {
    /// The shared spine of the emitted object.
    fn seed(&self, event: &str) -> Value {
        let mut payload = serde_json::json!({
            "session_id": self.session_id,
            "transcript_path": self.transcript_path,
            "cwd": self.cwd,
            "hook_event_name": event,
            "tool_name": self.tool_name,
            "tool_input": self.tool_input,
            "tool_use_id": self.tool_use_id,
        });
        if let (Some(mode), Some(map)) = (self.permission_mode, payload.as_object_mut()) {
            map.insert("permission_mode".to_owned(), Value::String(mode.to_owned()));
        }
        payload
    }
}

/// The **`PreToolUse`** payload (§3) — built when a tool call is dispatched, **before** it runs.
///
/// Observed from the same `-p` one-tool capture (fixture `hooks/hook-payloads.json`): the common
/// four fields plus `permission_mode`, `tool_name`, `tool_input` and `tool_use_id`.
/// `permission_mode` is included **only** when the effective mode is known (`None` omits the
/// field), matching the `UserPromptSubmit` precedent. There is **no** `tool_response` here — the
/// tool has not run yet.
///
/// `agent` is `Some` when the call runs inside a subagent (#310) and `None` on the lead's own turn;
/// see [`insert_agent_fields`].
#[must_use]
pub fn pre_tool_use_payload(call: ToolCall<'_>, agent: Option<AgentIdentity<'_>>) -> Value {
    let mut payload = call.seed(PRE_TOOL_USE);
    insert_agent_fields(&mut payload, agent);
    payload
}

/// The tool whose `tool_response` shape the observed capture pins: a Bash result is a structured
/// outcome object, not the content string.
pub const BASH_TOOL: &str = "Bash";

/// Choose the `PostToolUse.tool_response` value — **the** place the emitted shape is decided.
///
/// The observation carries Bash's structured outcome object
/// (`{stdout, stderr, interrupted, isImage, noOutputExpected}`), so for a `Bash` call whose
/// structured outcome is an object, that object is emitted. Every other case keeps `content`: a
/// tool with no structured outcome has no observed shape to reproduce, and inventing one would be
/// the same fabrication the content-string version was.
#[must_use]
pub fn post_tool_use_response<'a>(
    tool_name: &str,
    content: &'a Value,
    tool_outcome: Option<&'a Value>,
) -> &'a Value {
    if tool_name == BASH_TOOL {
        if let Some(outcome) = tool_outcome {
            if outcome.is_object() {
                return outcome;
            }
        }
    }
    content
}

/// The **`PostToolUse`** payload (§3) — built when a tool call has finished, **after** it ran.
///
/// Observed from the same capture: the `PreToolUse` fields plus `tool_response`.
///
/// `tool_response` is the observed **per-tool structured outcome object**, reproduced for
/// Bash — `{stdout, stderr, interrupted, isImage, noOutputExpected}`. The value is chosen by
/// [`post_tool_use_response`], which takes the tool name, the model-facing content and the tool's
/// own structured outcome; a tool that carries no structured outcome keeps the content string.
/// Reproduced at the child seam by
/// `crates/jack-core/src/hooks.rs::tests::a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam`,
/// which reads the payload the child process actually received.
///
/// `agent` is `Some` inside a subagent and `None` on the lead (#310).
#[must_use]
pub fn post_tool_use_payload(
    call: ToolCall<'_>,
    content: &Value,
    tool_outcome: Option<&Value>,
    agent: Option<AgentIdentity<'_>>,
) -> Value {
    let tool_response = post_tool_use_response(call.tool_name, content, tool_outcome);
    let mut payload = call.seed(POST_TOOL_USE);
    if let Some(map) = payload.as_object_mut() {
        map.insert("tool_response".to_owned(), serde_json::json!(tool_response));
    }
    insert_agent_fields(&mut payload, agent);
    payload
}

/// The **`PostToolUseFailure`** payload (§3.3) — built when a tool ran and came back an **error**.
///
/// Observed from the §3.3 capture (`ls` on a missing path, exit 2): the `PreToolUse` call fields
/// plus `error` and `is_interrupt`, and **no** `tool_response` — the failure arm replaces the
/// success arm rather than joining it. `error` is the human-readable reason ("Exit code 2");
/// `is_interrupt` marks a call the user cut short rather than one that failed on its own.
///
/// `agent` is `Some` inside a subagent and `None` on the lead (#310).
#[must_use]
pub fn post_tool_use_failure_payload(
    call: ToolCall<'_>,
    error: &str,
    is_interrupt: bool,
    agent: Option<AgentIdentity<'_>>,
) -> Value {
    let mut payload = call.seed(POST_TOOL_USE_FAILURE);
    if let Some(map) = payload.as_object_mut() {
        map.insert("error".to_owned(), serde_json::json!(error));
        map.insert("is_interrupt".to_owned(), serde_json::json!(is_interrupt));
    }
    insert_agent_fields(&mut payload, agent);
    payload
}

/// The **`Stop`** payload (§3) — built when the session's turn ends.
///
/// Observed from the same capture: the common four fields plus `permission_mode`,
/// `stop_hook_active` and `last_assistant_message`. `stop_hook_active` is `false` in the
/// observation (not a hook-triggered continuation); Jack emits `false` and declares the
/// `true` case non-coverage.
#[must_use]
pub fn stop_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    permission_mode: Option<&str>,
    last_assistant_message: &str,
) -> Value {
    let mut payload = serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": STOP,
        "stop_hook_active": false,
        "last_assistant_message": last_assistant_message,
    });
    if let (Some(mode), Some(map)) = (permission_mode, payload.as_object_mut()) {
        map.insert("permission_mode".to_owned(), Value::String(mode.to_owned()));
    }
    payload
}

/// The **`SessionEnd`** payload (§3) — built when a session ends.
///
/// Observed from the same capture: the common four fields plus `reason`. The capture recorded
/// `"other"` for a completed `-p` turn; the other reasons are **unobserved** and declared
/// non-coverage.
///
/// `watches` (#298) is the session's own addition: the background watches this session was holding
/// when it ended, each carrying its `end_reason`. A watch the session took down with it reads
/// `"interrupted_by_exit"`, so a hook cleaning up after the session can tell that from one that had
/// already finished on its own. Omitted entirely when the caller has no list, so a run with no watch
/// store keeps the captured shape.
#[must_use]
pub fn session_end_payload(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    reason: &str,
    watches: Option<&[Value]>,
) -> Value {
    let mut payload = serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": SESSION_END,
        "reason": reason,
    });
    if let (Some(list), Some(map)) = (watches, payload.as_object_mut()) {
        map.insert("watches".to_owned(), Value::Array(list.to_vec()));
    }
    payload
}

/// The result of running one hook entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// The hook ran, exited `0`, and its stdout carried **no** control decision.
    Ok {
        /// Captured stdout (a control object is parsed by [`interpret_control`]; other output is
        /// preserved here).
        stdout: String,
    },
    /// A hook **blocked** the tool call: its stdout was `{"decision":"block","reason":…}` (§8),
    /// the nested `{"hookSpecificOutput":{"permissionDecision":"deny",…}}` form, or the hook
    /// **exited `2`** (a declared extension). The tool does **not** run and the `reason` is the
    /// model-visible denial.
    Blocked {
        /// The denial text (the hook's `reason`/`permissionDecisionReason`, its stderr on exit 2,
        /// or a default), surfaced to the model.
        reason: String,
        /// #722: the bounded, log-safe name of the hook that refused the call ([`hook_name`]),
        /// filled in by [`qualify`] at the one dispatch site that still holds the [`Hook`]. `None`
        /// for an outcome a caller built by hand (a test, `interpret_control`).
        hook: Option<String>,
    },
    /// A **PreToolUse** hook **approved** the tool call: its stdout was `{"decision":"approve"}`
    /// (§8.1) or the nested `{"hookSpecificOutput":{"permissionDecision":"allow",…}}` form — the
    /// tool **runs** (no block).
    Approved,
    /// A **PostToolUse** hook **added context**: its stdout was `{"hookSpecificOutput":
    /// {"hookEventName":"PostToolUse","additionalContext":…}}` (§8.2). The text reaches the model
    /// as a **hook-context message**; the tool result is **unchanged** (not appended).
    ContextAdded {
        /// The `additionalContext` text.
        text: String,
    },
    /// The hook was **skipped** (not a command, or no command) — warn, do not block.
    Skipped {
        /// Why it was skipped.
        reason: String,
    },
    /// The hook **failed**: it ran and came back with a non-zero exit **other than `2`** (whose
    /// stderr names the cause), or it timed out — warn, do not block. It came back at all, so this
    /// stays on the measured fail-open side (§8.1).
    Failed {
        /// Why it failed.
        reason: String,
    },
    /// The hook **could not run at all** — a spawn error, or the shell's `command not found` /
    /// `not executable` exits `127` and `126`. Distinct from [`Self::Failed`] because there is no
    /// hook answer at all, only the absence of one: a guard whose script is missing reports `127`,
    /// and letting that pass silently is the #715 bug.
    ///
    /// Both `Unrunnable` and [`Self::Failed`] are **fail-open** at the [`crate::PRE_TOOL_USE`]
    /// gate, which warns once per reason and lets the call run (#124): a broken hook is a defect in
    /// the hook, and refusing every tool call over it costs more than the guard is worth. The two
    /// stay distinct so the warning can say "skipped" (it never ran) instead of "failed".
    Unrunnable {
        /// The command, the concrete cause, and the exit code when there was one.
        reason: String,
    },
}

/// Run the **command** hooks of an event, feeding `payload` (§3) on stdin, **fail-open**.
///
/// Every `command` hook in each matcher container that matches the payload is attempted; each
/// result is returned in order. A `command` hook that has no `command`, exits non-zero (**other
/// than `2`**), or times out is reported as [`HookOutcome::Skipped`]/[`HookOutcome::Failed`] — it
/// never blocks the calling turn (plan §5). A hook that never came back at all — a spawn error, or
/// the shell's own `127`/`126` — is [`HookOutcome::Unrunnable`] instead (#715), which the gate also
/// treats as fail-open (#124). A child that exits
/// **`2`** (or prints a deny control object) yields [`HookOutcome::Blocked`]. The caller (the turn
/// engine) holds the payload and decides what to do with the outcomes; each command's stdout is
/// interpreted by [`interpret_control`] into a [`HookOutcome`], but this crate never aborts a tool
/// call itself.
///
/// Two kinds are **left alone rather than reported**: a `prompt`/`agent` hook (never implemented —
/// §7/§8) yields [`HookOutcome::Skipped`], and an `http` hook is **not touched at all**, because it
/// is runnable and has its own runner ([`http::run_http_hooks`]) — reporting it as skipped here
/// would attach a false "not implemented" outcome next to its real verdict. Use
/// [`HooksConfig::emit`] to run **both** kinds for an event.
pub fn run_command_hooks(
    matchers: &[HookMatcher],
    payload: &Value,
    cwd: &Path,
) -> Vec<HookOutcome> {
    let mut out = Vec::new();
    let tool = payload.get("tool_name").and_then(Value::as_str);
    for matcher in matchers {
        if !matcher_matches(matcher.matcher.as_deref(), tool) {
            continue;
        }
        for hook in &matcher.hooks {
            // A kind that RUNS but is not this runner's (today: `http`) is left to its own runner
            // rather than reported as skipped. Without this, `emit` would attach a "not
            // implemented" `Skipped` to every http hook next to the real verdict from
            // [`http::run_http_hooks`] — two outcomes for one hook, one of them false. The model
            // kinds (`prompt`/`agent`) take the same path: they are runnable, so this runner must
            // not claim them; their own dispatchers report them.
            if hook.kind != "command" && RUNNABLE_HOOK_KINDS.contains(&hook.kind.as_str()) {
                continue;
            }
            out.push(qualify(hook, run_one(hook, payload, cwd)));
        }
    }
    out
}

/// Does a matcher container fire for a payload's tool?
///
/// - absent matcher → match all (measured, §2.3);
/// - `"*"` → match all (measured, §2.3);
/// - otherwise, match when any `|`-separated alternative, with surrounding whitespace trimmed,
///   equals the payload's `tool_name` exactly.
///
/// `"*"` and absent both firing is **measured** (§2.3: three `PreToolUse` containers — absent,
/// `"*"`, and `"Bash"` — all fired for one `Bash` call; absent means match-all). An exact tool name
/// restricting the hook is **measured** too (§8.1). The `A|B` **alternation** is a **declared
/// extension**: the shipped plugin configs use forms like `"Read|Grep|Glob|NotebookRead"` and
/// `"Write|Edit"`, which exact-only matching never fires; the observed CLI's matcher grammar beyond
/// exact tool name is **unmeasured** (§8.1 "not reproduced"). An empty alternative matches nothing;
/// a payload with no `tool_name` (e.g. `SessionStart`) matches only an absent/`"*"` matcher.
#[must_use]
pub(crate) fn matcher_matches(matcher: Option<&str>, tool: Option<&str>) -> bool {
    match matcher {
        None | Some("*") => true,
        Some(spec) => match tool {
            None => false,
            Some(name) => spec.split('|').any(|alt| {
                let alt = alt.trim();
                !alt.is_empty() && alt == name
            }),
        },
    }
}

/// Interpret a command hook's stdout against the established control forms
/// (`hook-events.md` §8/§8.1/§8.2):
/// - `{"decision":"block","reason":…}` blocks a call; `{"decision":"approve"}` runs it;
/// - `{"hookSpecificOutput":{"permissionDecision":"deny"/"allow",…}}` blocks/runs it (the newer
///   nested form the org's guard hook prints; a `deny` reason comes from
///   `permissionDecisionReason`, else a top-level `reason`, else `"denied by hook"`);
/// - `{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":…}}` adds context.
///
/// The `permissionDecision` arm is checked **before** `additionalContext`; a value other than
/// `deny`/`allow` falls through to it. The **ask/modify** decision is **not** established (§7 /
/// jack-spec #70) and is not parsed (an unrecognized stdout → `None`).
#[must_use]
pub fn interpret_control(stdout: &str) -> Option<HookOutcome> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    match value.get("decision").and_then(Value::as_str) {
        Some("block") => Some(HookOutcome::Blocked {
            reason: value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("blocked by hook")
                .to_string(),
            hook: None,
        }),
        Some("approve") => Some(HookOutcome::Approved),
        _ => {
            let specific = value.get("hookSpecificOutput");
            // The newer nested permission-decision form (§8's `decision` field is the established
            // capture; this shape is what the org's own guard hooks emit). Checked before the
            // add-context arm; an unrecognized value falls through to it.
            if let Some(decision) = specific
                .and_then(|o| o.get("permissionDecision"))
                .and_then(Value::as_str)
            {
                match decision {
                    "deny" => {
                        let reason = specific
                            .and_then(|o| o.get("permissionDecisionReason"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| {
                                value
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            })
                            .unwrap_or_else(|| "denied by hook".to_string());
                        return Some(HookOutcome::Blocked { reason, hook: None });
                    }
                    "allow" => return Some(HookOutcome::Approved),
                    _ => {}
                }
            }
            // §8.2: PostToolUse add-context — the NESTED `hookSpecificOutput.additionalContext`
            // form. A bare top-level `additionalContext` delivers nothing and is NOT parsed.
            specific
                .and_then(|o| o.get("additionalContext"))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| HookOutcome::ContextAdded {
                    text: text.to_string(),
                })
        }
    }
}

/// How a hook is named in a failure reason: the **plugin it came from** when it has one.
///
/// The event and the reason were never enough to locate a broken hook — a fleet-wide failure read
/// `hook PostToolUse failed: hook exited with 1` on every tool call and named nothing. The plugin
/// is the provenance a reader can act on (find the file, fix its `node_modules`, disable it), so
/// it leads the reason. A layer hook has no plugin and keeps its bare text: its provenance is the
/// `settings.json` the operator wrote, which the config layer already identifies.
fn label(hook: &Hook) -> String {
    match &hook.plugin {
        Some(plugin) => format!("plugin '{plugin}': "),
        None => String::new(),
    }
}

/// Longest hook name [`hook_name`] keeps (#722).
///
/// The name lands in a `--debug` field (`failure=hook-deny:<name>`), where a bounded width is what
/// keeps one pathological config from pushing the rest of the line out of view.
pub const HOOK_NAME_CHARS: usize = 48;

/// The name [`hook_name`] reports when a hook cannot be named at all (#722). Never empty: an
/// unnameable guard is still a deny, and a watcher counting `hook-deny:` rows must not lose it.
pub const HOOK_NAME_FALLBACK: &str = "hook";

/// The bounded, log-safe name of the hook that refused a call (#722).
///
/// `failure=hook-deny:<name>` is what a watcher counts, so this has to be **bounded** (at most
/// [`HOOK_NAME_CHARS`] chars of `[A-Za-z0-9._-]`) and **log-safe** — no spaces, no newlines, and
/// never a credential or an absolute path. Three candidate shapes, best first:
///
/// 1. `plugin` — the plugin whose `hooks/hooks.json` declared the entry. The actionable provenance
///    and already a display name (`plugin_ident`), so a plugin hook is told apart from another.
/// 2. the **basename of the script** a `command` hook runs — a path token (it carries a `/`) whose
///    leaf has an extension (`/…/guard.sh` → `guard.sh`). The directory is dropped so no home path
///    is published, and a token carrying `=` is skipped outright: `KEY=value` is a credential
///    assignment, never a name.
/// 3. the hook's `kind` (`command`, `http`, `prompt`, `agent`) — the honest answer when neither of
///    the above exists, and still a countable class.
///
/// Every character outside `[A-Za-z0-9._-]` becomes `-` and leading/trailing `-` is trimmed, so the
/// value can neither break the field syntax nor inject a second line.
#[must_use]
pub fn hook_name(hook: &Hook) -> String {
    let candidate = hook
        .plugin
        .as_deref()
        .or_else(|| hook.command.as_deref().and_then(script_basename))
        .unwrap_or(hook.kind.as_str());
    let name = sanitise_name(candidate);
    if name.is_empty() {
        HOOK_NAME_FALLBACK.to_string()
    } else {
        name
    }
}

/// The basename of the script a `command` hook runs, when the command names one.
///
/// A word qualifies only when it carries a `/` (a path) and its leaf a `.` (an extension) — which
/// is what a hook script looks like, and which excludes a bare word that could be a credential
/// value. `=` disqualifies the word, because `KEY=value` is an assignment, not a script.
fn script_basename(command: &str) -> Option<&str> {
    command
        .split(|c: char| c.is_whitespace() || c == ';')
        .filter(|word| !word.contains('='))
        .rev()
        .find_map(|word| {
            let leaf = word.rsplit('/').next()?;
            (word.contains('/') && leaf.contains('.') && !leaf.starts_with('.')).then_some(leaf)
        })
}

/// Reduce a candidate to the log-safe `[A-Za-z0-9._-]` alphabet, capped at [`HOOK_NAME_CHARS`].
fn sanitise_name(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .take(HOOK_NAME_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    kept.trim_matches('-').to_string()
}

/// A hook command shortened for a one-line log entry.
///
/// A plugin hook's command is the whole expanded shell line — a root export prefix plus the real
/// script — which pushed the identifying tail far enough right to be useless in a log. The first
/// token that is not the `export <var>=…;` prefix is what a reader actually needs: for the measured
/// failure it was `node .../worker-service.cjs hook ... observation`, which named the culprit.
/// Bounded at [`SHORT_COMMAND_CHARS`] so a pathological command cannot dominate the line.
fn short(command: &str) -> String {
    let tail = command
        .split(';')
        .map(str::trim)
        .find(|word| !word.starts_with("export "))
        .filter(|word| !word.is_empty())
        .unwrap_or(command)
        .trim();
    match tail.char_indices().nth(SHORT_COMMAND_CHARS) {
        // `…` is one char, so the result stays inside the bound whatever the input encodes.
        Some((at, _)) => format!("{}…", &tail[..at]),
        None => tail.to_string(),
    }
}

/// Longest command excerpt [`short`] keeps.
const SHORT_COMMAND_CHARS: usize = 120;

/// Run `hooks` **at the same time** and return their outcomes in **configured order** (#1056).
///
/// The walk used to run one hook after the other, and the cost was the SUM: 12 `PreToolUse` hooks
/// on a lane measured 3.2 s in sum and the tool call took about that long, so every small command
/// (`grep`, `ls`, `cat`) cost 3 to 5 s against 0.03 s for the same command in a shell — a session
/// with 1000 commands lost an hour. Nothing in a hook's contract needs the hook before it to have
/// finished: each one reads the same payload on stdin and writes its own verdict.
///
/// **Order is kept** because a caller resolves the verdicts by walking them (`Blocked` before
/// `Approved`, first deny wins), and a result set in completion order would make the winning deny
/// depend on which script happened to run faster. Each hook keeps **its own** timeout, enforced
/// inside its runner, so a slow hook bounds itself and never the whole event.
///
/// **What a hook may no longer assume.** The outcomes keep their configured order, but two hooks of
/// the SAME event no longer *finish* one after the other: a `SessionStart` hook that prepares a file
/// for the next hook of that event can be read before it has written it. The format promises this
/// — its documentation says the matching hooks of an event "run in parallel" — so hooks of one
/// event must stand on their own. Width is bounded and a hook's clock starts when it starts, the
/// same way, so at most `available_parallelism` hooks of the event are in flight at once.
///
/// **A lost verdict is a lost deny.** Before #1056 a hook runner panicked on the caller's own
/// thread, so the panic unwound out of `pre_tool_use_gate`, out of `run_tool_guarded` and past the
/// tool: nothing caught it between the gate and the call (`catch_unwind` appears in `jack-core` for
/// the sufficiency judge only), so the tool did **not** run. On the gate path that must keep
/// holding — a forbidden command must not execute because a script panicked — so an empty slot is a
/// [`HookOutcome::Blocked`] there, named after the hook. Every other event is a side effect whose
/// panic may pass, and stays [`HookOutcome::Failed`].
/// The two ways a hook comes back with no verdict of its own.
///
/// **`rust_panic`** is a hook whose runner unwound, caught by [`drain_queue`] around that ONE hook.
/// **The empty slot** is the last net under it: a slot no worker ever filled, so the honest word is
/// "never ran" rather than "panicked" — after the catch in the worker the only way to strand a hook
/// is the inline path or width 1 dying before it is reached.
///
/// On the gate path both deny; a forbidden command must not execute because a script broke. Every
/// other event is a side effect whose panic may pass, and stays [`HookOutcome::Failed`].
fn lost_slot(hook: &Hook, deny: bool, rust_panic: bool) -> HookOutcome {
    let what = if rust_panic { "panicked" } else { "never ran" };
    if deny {
        HookOutcome::Blocked {
            reason: format!(
                "hook `{}` {what} while judging; the call is refused rather than run unguarded",
                hook_name(hook)
            ),
            hook: Some(hook_name(hook)),
        }
    } else {
        HookOutcome::Failed {
            reason: format!("hook `{}` {what} (fail-open: continuing)", hook_name(hook)),
        }
    }
}

/// Run the hooks **side by side**, at most [`width`](run_together_with) at a time.
fn run_together<F>(hooks: &[&Hook], deny_on_panic: bool, per_hook: F) -> Vec<HookOutcome>
where
    F: Fn(&Hook) -> HookOutcome + Sync + Send,
{
    let width = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    run_together_with(
        hooks,
        deny_on_panic,
        width,
        spawn_inline_on_refusal,
        &per_hook,
    )
}

/// How a scoped worker is started. A **function** rather than `Scope::spawn` so a test can supply a
/// spawner that always refuses and drive the inline path.
type ScopedSpawn = for<'s, 'e> fn(
    &'s std::thread::Scope<'s, 'e>,
    Box<dyn FnMut() + Send + 's>,
) -> Option<std::thread::ScopedJoinHandle<'s, ()>>;

/// Start `work` on its own thread, `None` when the system gives none.
fn spawn_inline_on_refusal<'s, 'e>(
    scope: &'s std::thread::Scope<'s, 'e>,
    work: Box<dyn FnMut() + Send + 's>,
) -> Option<std::thread::ScopedJoinHandle<'s, ()>> {
    std::thread::Builder::new().spawn_scoped(scope, work).ok()
}

/// Run `hooks` at most `width` at a time, keeping their outcomes in **configured order**.
///
/// **Width is bounded by the machine** ([`available_parallelism`]). Serially every hook had the
/// machine to itself; twelve Python starts at once on a laptop that is 95 % busy then compete, and
/// a hook that comes back at its 10 s timeout is read as "fail-open: continuing" when what ran out
/// was the machine, not the hook. The queue also makes the bound honest: a hook's clock starts when
/// **it** starts, never while it waits for a worker.
///
/// **No thread to be had is not a failure.** `Scope::spawn` panics when the system refuses one —
/// inside the gate, on a lane already at its thread limit — so the workers are started through
/// [`std::thread::Builder::spawn_scoped`], whose `Err` runs the remaining queue inline on the
/// calling thread. The verdicts are then serial, which is what the event cost before, rather than a
/// session falling over.
fn run_together_with<F>(
    hooks: &[&Hook],
    deny_on_panic: bool,
    width: usize,
    spawn: ScopedSpawn,
    per_hook: &F,
) -> Vec<HookOutcome>
where
    F: Fn(&Hook) -> HookOutcome + Sync + Send,
{
    let mut slots: Vec<Option<HookOutcome>> = Vec::new();
    slots.resize_with(hooks.len(), || None);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let next_cursor = &next;
    let (tx, rx) = std::sync::mpsc::channel::<(usize, HookOutcome)>();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        while handles.len() < width.min(hooks.len()) {
            let tx = tx.clone();
            let work =
                Box::new(move || drain_queue(hooks, next_cursor, per_hook, deny_on_panic, &tx));
            match spawn(scope, work) {
                Some(handle) => handles.push(handle),
                None => break,
            }
        }
        // The system gave no thread at all: the queue runs here, serially — what the event cost
        // before — rather than the gate giving up its verdict.
        if handles.is_empty() {
            drain_queue(hooks, next_cursor, per_hook, deny_on_panic, &tx);
        }
        // Everything a worker could send has been sent once its copy of the sender is gone, so
        // this ends; a worker still in flight has already taken its hook from the queue.
        drop(tx);
        for (index, outcome) in rx.iter() {
            slots[index] = Some(outcome);
        }
        // Joined, not merely dropped: a dropped scoped handle re-panics at scope end instead of
        // leaving the slot empty, and the whole point is that an empty slot becomes the verdict.
        for handle in handles {
            let _ = handle.join();
        }
    });
    hooks
        .iter()
        .zip(slots)
        .map(|(hook, slot)| slot.unwrap_or_else(|| lost_slot(hook, deny_on_panic, false)))
        .collect()
}

/// Take hooks from the shared cursor until it is empty. Several workers share one cursor, so a
/// refused spawn costs width and nothing else.
///
/// **A panic is one hook's, not the worker's.** `per_hook` runs under
/// [`std::panic::catch_unwind`]: unwound, it would end the worker and — on the inline path, and at
/// width 1, where the worker IS the caller — strand every hook behind it with no verdict at all,
/// and the empty-slot net would then call the healthy ones "panicked" too. Caught, the panicking
/// hook takes its own verdict ([`lost_slot`]) and the worker carries on with the next.
fn drain_queue<F>(
    hooks: &[&Hook],
    next: &std::sync::atomic::AtomicUsize,
    per_hook: &F,
    deny_on_panic: bool,
    tx: &std::sync::mpsc::Sender<(usize, HookOutcome)>,
) where
    F: Fn(&Hook) -> HookOutcome + Sync + Send,
{
    loop {
        let index = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let Some(hook) = hooks.get(index) else { return };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| per_hook(hook)))
            .unwrap_or_else(|_| lost_slot(hook, deny_on_panic, true));
        // A closed receiver only means the walk is over and its verdict cannot matter.
        let _ = tx.send((index, outcome));
    }
}

/// Run a single hook entry with its configured timeout.
fn run_one(hook: &Hook, payload: &Value, cwd: &Path) -> HookOutcome {
    run_one_with_timeout(
        hook,
        payload,
        cwd,
        Duration::from_secs(hook.timeout.unwrap_or(600)),
    )
}

/// Run a single hook entry, polling the child until it exits or `timeout` elapses.
///
/// The timeout is a parameter rather than read here so a test can drive the timeout path with a
/// short, deterministic deadline instead of waiting on a production-length one.
///
/// **Did it run at all?** Two outcomes mean it did not: a failed `spawn` (no `/bin/sh`), and the
/// shell's own **exit `126` / `127`** — 126 is "found but not executable", 127 "not found", and
/// both are what a hook whose script path is wrong reports (#715). They are
/// [`HookOutcome::Unrunnable`], not `Failed`, because the caller has to tell "the guard said no
/// trouble" apart from "the guard never spoke". The reason names the command and the offending
/// probe path when there is one, so the operator can see WHICH script is absent.
///
/// **Exit-code handling — measured vs declared.** The capture measured **`exit 1`** as
/// **fail-open**: the tool ran, so a non-zero exit that is not `2` yields [`HookOutcome::Failed`]
/// (a warn-and-continue, never a block). Treating **exit code `2`** as **blocking** is a
/// **declared extension**, *not* an observation — it is the observed CLI's documented convention,
/// and this project does not present an inference as a measurement. On exit `2` the child's
/// **stderr**, trimmed, becomes the denial reason (`"blocked by hook (exit 2)"` when empty).
fn run_one_with_timeout(
    hook: &Hook,
    payload: &Value,
    cwd: &Path,
    timeout: Duration,
) -> HookOutcome {
    if hook.kind != "command" {
        return HookOutcome::Skipped {
            reason: format!(
                "hook type '{}' is not exercised/implemented (§7)",
                hook.kind
            ),
        };
    }
    let Some(command) = hook.command.as_deref() else {
        return HookOutcome::Skipped {
            reason: "command hook has no `command`".into(),
        };
    };

    let stdin_json = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());

    // #363: a hook command must not keep Jack's controlling terminal. Even with piped stdio it
    // could still `open("/dev/tty")` and take the alternate screen or the line discipline away
    // from the TUI, so start it in its own session. `setsid` is async-signal-safe and touches
    // only the child.
    let mut builder = Command::new("/bin/sh");
    builder
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // #385: a hook child inherits the session's environment, and its stdout is fed back to the
    // model as `additionalContext` — so a hook running `env` printed `JACK_API_KEY` straight into
    // context. Strip the secret-bearing names by NAME and inherit the rest (`PATH` and friends
    // survive). Same rule as every tool/MCP child: `crate::child_env` mirrors
    // `jack_tools::child_env` because this crate is a dep-light leaf and cannot depend on
    // `jack-tools` (that edge exists in `[dev-dependencies]` only).
    child_env::apply_child_env_scrub(&mut builder);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe,
        // which is what the between-fork-and-exec contract requires.
        unsafe {
            builder.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = match builder.spawn() {
        Ok(child) => child,
        Err(err) => {
            return HookOutcome::Unrunnable {
                reason: format!(
                    "{}hook command `{command}` could not be spawned: {err}",
                    label(hook)
                ),
            }
        }
    };

    // #1066: the deadline starts at the SPAWN, not after the payload is written.
    //
    // `write_all` blocks once the payload is over the pipe buffer (64 KiB) and a hook that never
    // reads stdin never drains it, so with the write inline **no deadline was in force while it
    // blocked** — the time the write took was outside the bound, and a write that never completed
    // hung the gate for good. A `Write` of a large file is one `PostToolUse` payload, so that is
    // the ordinary case and not an exotic one.
    //
    // The write therefore runs on its own thread and the deadline holds from here on. The thread
    // owns the pipe; when the child dies its read end closes, the write fails with EPIPE and the
    // thread ends — so killing the child on the timeout is also what unblocks the writer. Every
    // path then [`settle_writer`]s, which is what stops the writer outliving the event.
    //
    // **No thread to be had is not a failure.** `std::thread::spawn` PANICS when the system refuses
    // one — a lane at its thread limit — and a panic here lands on the gate path, where it denies
    // every tool call, with the child just started left behind unkilled. So the spawn goes through
    // [`spawn_writer`] (`Builder`) and its `Err` writes the payload **inline on this thread**, as
    // before this change. That fallback can still block on a big payload, but it is the old
    // behaviour rather than a lost hook, and the child that has to drain the pipe is already
    // running. The payload and the pipe are held OUTSIDE the closure for exactly that reason:
    // `Builder::spawn` drops the closure when it refuses, so a `move`d-in pipe would be gone.
    let deadline = Instant::now() + timeout;
    let (writer_tx, writer_rx) = std::sync::mpsc::channel::<()>();
    let pipe: Pipe = std::sync::Arc::new(std::sync::Mutex::new(child.stdin.take()));
    let payload: Payload = std::sync::Arc::new(stdin_json);
    let writer = {
        let thread_pipe = std::sync::Arc::clone(&pipe);
        let thread_payload = std::sync::Arc::clone(&payload);
        let done = writer_tx.clone();
        match spawn_writer(move || write_payload(&thread_pipe, &thread_payload, &done)) {
            Ok(handle) => Some(handle),
            Err(_) => {
                write_payload(&pipe, &payload, &writer_tx);
                None
            }
        }
    };
    loop {
        match poll_child(&mut child) {
            Ok(Some(status)) => {
                // Before the output is read: an exited child has closed the pipe, so this is where
                // a writer still parked on it is released.
                settle_writer(&writer_rx, writer, WRITER_GRACE);
                let out = child.wait_with_output().unwrap_or_else(|_| empty_output());
                return if status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                    interpret_control(&stdout).unwrap_or(HookOutcome::Ok { stdout })
                } else if status.code() == Some(2) {
                    // Declared extension (see the doc comment): exit 2 blocks, its stderr is the
                    // denial. The measured fail-open case (`exit 1`) stays in the branch below.
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let reason = match stderr.trim() {
                        "" => "blocked by hook (exit 2)".to_string(),
                        text => text.to_string(),
                    };
                    HookOutcome::Blocked { reason, hook: None }
                } else if let Some(code) = status.code().filter(|code| *code == 126 || *code == 127)
                {
                    // #715: the shell itself never reached the script. Exit 127 is "not found",
                    // 126 "found but not executable"; either way the hook produced no answer, so
                    // this cannot be an ordinary fail-open failure. The static probe paths say
                    // WHICH script is absent, which the exit code alone does not.
                    let missing = match first_missing_probe(hook) {
                        Some(path) => format!(" ({} does not exist)", path.display()),
                        None => String::new(),
                    };
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let stderr = stderr.trim();
                    let detail = if stderr.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr}")
                    };
                    HookOutcome::Unrunnable {
                        reason: format!(
                            "{}hook command `{command}` could not run: exit {code}{missing}{detail}",
                            label(hook)
                        ),
                    }
                } else {
                    HookOutcome::Failed {
                        reason: format!(
                            "{}hook `{}` exited with {} (fail-open: continuing)",
                            label(hook),
                            short(command),
                            status.code().map_or("signal".into(), |c| c.to_string())
                        ),
                    }
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // The child is gone, so its read end is closed and a writer still on the pipe
                    // fails at once; this is what ends the writer's thread rather than leaving it
                    // blocked for the life of the process.
                    settle_writer(&writer_rx, writer, WRITER_GRACE);
                    return HookOutcome::Failed {
                        reason: format!(
                            "{}hook `{}` timed out after {}s (fail-open: continuing)",
                            label(hook),
                            short(command),
                            timeout.as_secs()
                        ),
                    };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                // #1073: this arm ends the hook exactly like the timeout arm above. A failed
                // `try_wait` says nothing about the child, so it is ended rather than trusted —
                // without the kill it kept running with NOTHING covering it any more (the deadline
                // had not fired and now never would), and the un-waited `Child` is a zombie. The
                // settle has to come AFTER the kill: the writer is parked on a pipe that still has
                // a reader until the child is gone, so settling first sits out the whole grace.
                let _ = child.kill();
                let _ = child.wait();
                settle_writer(&writer_rx, writer, WRITER_GRACE);
                return HookOutcome::Failed {
                    reason: format!(
                        "{}waiting on hook `{}` failed: {err} (fail-open: continuing)",
                        label(hook),
                        short(command)
                    ),
                };
            }
        }
    }
}

/// #1066: the closed payload, shared by the writer thread and the inline fallback.
type Payload = std::sync::Arc<Vec<u8>>;

/// #1066: the child's stdin, taken once and handed to whichever side writes it.
///
/// Shared rather than moved into the closure because [`std::thread::Builder::spawn`] DROPS the
/// closure when it refuses a thread, and a pipe dropped there is gone.
type Pipe = std::sync::Arc<std::sync::Mutex<Option<std::process::ChildStdin>>>;

/// How long a writer thread is given to notice the child is gone, once every seam that ends a hook
/// has already closed the child's read end. [`settle_writer`] waits this long and no longer.
///
/// It is not a bound on the hook, and it is not added to the timeout: after the child has died the
/// writer is parked on a pipe with no reader, so it fails at once. The grace only covers the
/// scheduling gap between `kill` (or the child's own exit) and the thread waking.
///
/// "At once" holds only while the CHILD is the only reader. A hook that leaves a grandchild on
/// stdin (`sh -c 'cmd &'`) keeps the pipe open after the child itself is gone, so the writer stays
/// blocked and [`settle_writer`] sits out the full grace — 250 ms paid per such hook, not the
/// instant case. The grace is the bound to quote here, never "at once".
const WRITER_GRACE: Duration = Duration::from_millis(250);

/// #1066: wait for the payload writer to finish, and no longer than `grace`.
///
/// The writer runs on its own thread so the deadline can cover the write. That leaves one thing the
/// inline write did not need: the thread must not outlive the event. Every seam that ends the hook
/// closes the pipe first — the child exchanged its read end away by dying — so the writer is already
/// unblocked by the time this runs and returns at once; the grace is only the wake-up gap.
///
/// A writer that somehow misses even that is left to finish on its own. It holds nothing of the
/// caller's (`stdin_json` and the sender are moved in), so a late thread is invisible.
fn settle_writer(
    rx: &std::sync::mpsc::Receiver<()>,
    writer: Option<std::thread::JoinHandle<()>>,
    grace: Duration,
) {
    let Some(handle) = writer else {
        return;
    };
    if rx.recv_timeout(grace).is_ok() {
        let _ = handle.join();
        #[cfg(test)]
        SETTLE_JOINS.with(|n| n.set(n.get() + 1));
    }
}

// How many writers this row has actually JOINED, so a test can prove the settle by its own sign
// rather than by a wall-clock budget. `thread_local` for the same reason as the other seams here:
// a neighbouring row settling must not count for this one.
#[cfg(test)]
thread_local! {
    static SETTLE_JOINS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// #1066: write the payload and signal `done`.
///
/// Run on the writer thread, or on the calling thread when no thread could be had — one definition
/// for both so the fallback cannot drift from the real path.
fn write_payload(pipe: &Pipe, payload: &Payload, done: &std::sync::mpsc::Sender<()>) {
    let taken = pipe.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut stdin) = taken {
        // A short reader (`exit 0`, or a hook that only answers) closes the pipe early: the EPIPE
        // stays as harmless as it was when the error was dropped inline.
        let _ = stdin.write_all(payload);
        // drop → EOF, so a hook that reads all stdin sees the whole payload.
    }
    let _ = done.send(());
}

/// #1073: `try_wait`, or the error a failing handle reports.
///
/// The `Err` arm is otherwise unreachable from a test — `try_wait` on a live child practically
/// never fails — so the seam below stages it.
///
/// It fires once the armed PATH EXISTS, not at a fixed poll number. A poll count is a race (#953):
/// the first poll lands before the hook's shell has executed, so firing there kills a command that
/// has not started and the row then reads a pid file nobody wrote. A path is the guard's own
/// condition, so the poll that fires is the first one at which the row can assert anything at all.
#[cfg(test)]
fn poll_child(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    // Fire only once the armed PATH EXISTS, then disarm. A poll count is a race (#953): the first
    // poll lands before the hook's shell has executed, so firing there kills a command that has not
    // started and the row then reads a pid file nobody wrote. The path is the guard's own condition.
    let fire = {
        let ready = FAIL_TRY_WAIT_ONCE.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|path| std::fs::metadata(path).is_ok_and(|m| m.len() > 0))
        });
        if ready {
            FAIL_TRY_WAIT_ONCE.with(|slot| *slot.borrow_mut() = None);
        }
        ready
    };
    if fire {
        return Err(std::io::Error::other("try_wait failed for the test"));
    }
    child.try_wait()
}

/// #1073: [`poll_child`] without the seam, where it is compiled out.
#[cfg(not(test))]
fn poll_child(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    child.try_wait()
}

// The path whose existence arms the failure seam; `None` disarms it.
//
// `thread_local` for the same reason as `REFUSE_THREADS` below: the rows run side by side, and a
// process-wide flag would fire the arm inside whichever OTHER row polls next. `poll_child` runs on
// the row's own thread, so a thread-local reaches it and neighbours never see it.
#[cfg(test)]
thread_local! {
    static FAIL_TRY_WAIT_ONCE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

// Set by the try_wait row only: fail the first poll taken after `path` appears.
#[cfg(test)]
fn fail_try_wait_once_when(path: std::path::PathBuf) {
    FAIL_TRY_WAIT_ONCE.with(|slot| *slot.borrow_mut() = Some(path));
}

/// #1066: start the writer thread, or `Err` when the system refuses one.
///
/// [`std::thread::Builder::spawn`] rather than [`std::thread::spawn`], which PANICS on a refusal —
/// inside the gate, on a lane at its thread limit, where a panic denies every tool call. The caller
/// writes inline on `Err`.
fn spawn_writer<F>(work: F) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    #[cfg(test)]
    if REFUSE_THREADS.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("refused for the test"));
    }
    std::thread::Builder::new().spawn(work)
}

// Set by the refusal row only: makes `spawn_writer` take the inline fallback.
//
// **`thread_local`, not a process-wide static** (#953). The rows of this crate run side by side,
// and while a process-wide flag is up it lands the inline write on every OTHER row too — above all
// `tests::a_hook_that_never_reads_a_big_payload_times_out_and_leaves_no_child`, which then hangs
// for the full 30 s its hook sleeps instead of timing out in about one. A flake of exactly the
// shape that takes days to find. `spawn_writer` is called on the row's own thread, so a
// thread-local reaches it and neighbouring rows never see the flag.
//
// Plain `//` and not `///`: rustdoc does not document a macro invocation's expansion, so a doc
// comment here is `unused_doc_comments` under `-D warnings`.
#[cfg(test)]
thread_local! {
    static REFUSE_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn empty_output() -> std::process::Output {
    // Only reached if `wait_with_output` errors after a successful `try_wait`; return an empty
    // output so the outcome stays Ok-with-empty-stdout rather than panicking.
    std::process::Output {
        status: zero_exit_status(),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

/// The zero exit status [`empty_output`] reports. `ExitStatusExt::from_raw` is the only
/// constructor, and it lives in a different module per platform (`unix` takes an `i32`, `windows`
/// a `u32`) — so the arm is per-platform while the value is 0 on both.
#[cfg(unix)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[cfg(windows)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

/// The first entry of [`Hook::probe_paths`] that is not a **readable file**, if any (#715).
///
/// Readability is checked by opening, not just by `is_file`: a script that exists but cannot be
/// read is refused by the shell with `126` exactly like a missing one reports `127`, so "a file is
/// there" alone would let that case through as a pass.
///
/// One definition serves both the runtime reason ([`run_one_with_timeout`]) and the startup
/// report ([`unrunnable`]) so the two can never disagree about which path is the problem.
fn first_missing_probe(hook: &Hook) -> Option<&std::path::Path> {
    hook.probe_paths
        .iter()
        .map(std::path::PathBuf::as_path)
        .find(|path| !path.is_file() || std::fs::File::open(path).is_err())
}

/// Why this hook **cannot run at all**, or `None` when its probe paths are all readable files
/// (#715).
///
/// A `command` hook whose script is missing exits `127` and — before #715 — looked exactly like a
/// guard that ran and had nothing to say. Checking the static probe paths catches that before the
/// first tool call, which is what the startup warning and the vitals row print. The reason names
/// the command and the offending path so the operator can fix the config rather than guess.
///
/// Only a `command` hook has paths to check, and only a command that addressed one has probe paths
/// at all; anything else (an `http`/`prompt`/`agent` hook, or a command with no plugin root in it)
/// is `None` — reporting those here would be a guess about a different kind's requirements.
#[must_use]
pub fn unrunnable(hook: &Hook) -> Option<String> {
    if hook.kind != "command" {
        return None;
    }
    let path = first_missing_probe(hook)?;
    let command = hook.command.as_deref().unwrap_or("(no command)");
    Some(format!(
        "hook command `{command}` cannot run: {} does not exist",
        path.display()
    ))
}

/// Every hook in `config` that cannot run, one fully-formatted report per hook (#715).
///
/// The startup warning and the vitals row both print exactly these lines, so the two surfaces
/// agree word for word instead of each re-deriving the sentence. Each line names the **event**, the
/// **matcher**, the offending path and the **command** — the four things needed to find the entry
/// in the config that produced it.
///
/// Only `command` hooks are counted (see [`unrunnable`]).
#[must_use]
pub fn unrunnable_hooks(config: &HooksConfig) -> Vec<String> {
    let mut out = Vec::new();
    for (event, matchers) in &config.0 {
        for container in matchers {
            let matcher = container.matcher.as_deref().unwrap_or("*");
            for hook in &container.hooks {
                let Some(reason) = unrunnable(hook) else {
                    continue;
                };
                out.push(format!("{event} [{matcher}]: {reason}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("jack-hooks-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Two transports that answer nothing, for the tests that only care about `command` hooks.
    struct NoPrompt;

    impl prompt::PromptTransport for NoPrompt {
        fn judge(&self, _s: &str, _u: &str, _t: Duration) -> Result<String, String> {
            Err("no model".into())
        }
    }

    struct NoAgent;

    impl agent::AgentTransport for NoAgent {
        fn sub_run(
            &self,
            _hook: &Hook,
            _payload: &Value,
            _timeout: Duration,
        ) -> Result<Option<agent::AgentVerdict>, String> {
            Err("no agent loop".into())
        }
    }

    #[test]
    fn config_deserializes_the_observed_shape() {
        // §1: event -> [{ matcher?, hooks: [{type,command,timeout}] }]
        let cfg: HooksConfig = serde_json::from_value(json!({
            "SessionStart": [ { "hooks": [ { "type": "command", "command": "bash reg.sh", "timeout": 10 } ] } ],
            "SessionEnd": [ { "hooks": [ { "type": "command", "command": "bash deregr.sh", "timeout": 8 } ] } ]
        }))
        .unwrap();
        let ss = cfg.for_event(SESSION_START);
        assert_eq!(ss.len(), 1);
        assert_eq!(ss[0].hooks[0].kind, "command");
        assert_eq!(ss[0].hooks[0].timeout, Some(10));
        assert!(cfg.for_event(PRE_TOOL_USE).is_empty());
    }

    #[test]
    fn command_hook_receives_the_payload_on_stdin() {
        let dir = tmp();
        let out_file = dir.join("hook.log");
        let _ = std::fs::remove_file(&out_file);
        let cmd = format!("cat > {}", out_file.display());
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some(cmd),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let payload =
            json!({"session_id": "s", "hook_event_name": "PreToolUse", "tool_name": "Bash"});
        let outcomes = run_command_hooks(&matchers, &payload, &dir);
        assert!(matches!(outcomes[0], HookOutcome::Ok { .. }));
        let written = std::fs::read_to_string(&out_file).unwrap();
        let back: Value = serde_json::from_str(written.trim()).unwrap();
        assert_eq!(back["hook_event_name"], "PreToolUse");
        assert_eq!(back["tool_name"], "Bash");
    }

    #[test]
    fn failing_hook_is_skipped_not_blocked() {
        // The landmine: a non-zero hook must NOT block — reported as Failed, never a panic/abort.
        // `exit 1` is the MEASURED fail-open case (§8.1: a non-zero exit and the tool ran). Exit 2
        // is the separate, declared blocking case (see `exit_two_blocks_with_stderr`).
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("exit 1".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let outcomes = run_command_hooks(&matchers, &json!({}), &dir);
        assert!(matches!(outcomes[0], HookOutcome::Failed { .. }));
    }

    /// #329: a failure from a PLUGIN's hook names the plugin.
    ///
    /// The incident's line read `hook PostToolUse failed: hook exited with 1` — it named the event,
    /// which the operator already knew, not the plugin, which is the only thing they could disable.
    /// Stamped here (the emit path, where `plugin` is set) rather than at the log call, so a caller
    /// that reports the outcome in its own words still carries the name.
    #[test]
    fn a_failure_names_the_plugin_it_came_from() {
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("exit 1".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: Some("memory-kit".into()),
            }],
        }];
        let outcomes = run_command_hooks(&matchers, &json!({}), &dir);
        let HookOutcome::Failed { reason } = &outcomes[0] else {
            panic!("expected Failed, got {:?}", outcomes[0]);
        };
        assert!(reason.contains("plugin 'memory-kit'"), "{reason}");
        assert!(
            reason.contains("exited with 1"),
            "the cause survives: {reason}"
        );
    }

    /// A hook from a settings layer has no plugin, and its line is unchanged — the prefix appears
    /// only where there is something to name.
    #[test]
    fn a_failure_from_a_settings_layer_names_no_plugin() {
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("exit 1".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let HookOutcome::Failed { reason } = &run_command_hooks(&matchers, &json!({}), &dir)[0]
        else {
            panic!("expected Failed");
        };
        assert!(!reason.contains("plugin `"), "{reason}");
    }

    #[test]
    fn exit_two_blocks_with_stderr() {
        // Declared extension: exit code 2 blocks; the child's stderr is the denial reason.
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("echo 'denied by guard' >&2; exit 2".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let outcomes = run_command_hooks(&matchers, &json!({}), &dir);
        assert_eq!(
            outcomes[0],
            HookOutcome::Blocked {
                reason: "denied by guard".into(),
                hook: Some("command".into()),
            }
        );
        // Empty stderr → the default reason.
        let quiet = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("exit 2".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let outcomes = run_command_hooks(&quiet, &json!({}), &dir);
        assert_eq!(
            outcomes[0],
            HookOutcome::Blocked {
                reason: "blocked by hook (exit 2)".into(),
                hook: Some("command".into()),
            }
        );
    }

    #[test]
    fn permission_decision_nested_forms() {
        // The newer nested form the org's guard hook prints: {hookSpecificOutput:{permissionDecision}}.
        assert_eq!(
            interpret_control(
                r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"nope"}}"#
            ),
            Some(HookOutcome::Blocked {
                reason: "nope".into(),
                hook: None,
            })
        );
        // A `deny` with no permissionDecisionReason falls back to a top-level `reason`.
        assert_eq!(
            interpret_control(
                r#"{"hookSpecificOutput":{"permissionDecision":"deny"},"reason":"fallback"}"#
            ),
            Some(HookOutcome::Blocked {
                reason: "fallback".into(),
                hook: None,
            })
        );
        // ... and to the default when neither is present.
        assert_eq!(
            interpret_control(r#"{"hookSpecificOutput":{"permissionDecision":"deny"}}"#),
            Some(HookOutcome::Blocked {
                reason: "denied by hook".into(),
                hook: None,
            })
        );
        assert_eq!(
            interpret_control(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#),
            Some(HookOutcome::Approved)
        );
        // An unrecognized permissionDecision falls through to the add-context arm.
        assert_eq!(
            interpret_control(
                r#"{"hookSpecificOutput":{"permissionDecision":"maybe","additionalContext":"ctx"}}"#
            ),
            Some(HookOutcome::ContextAdded { text: "ctx".into() })
        );
    }

    #[test]
    fn matcher_star_and_alternation() {
        let dir = tmp();
        let hook = Hook {
            kind: "command".into(),
            command: Some("true".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let with_matcher = |m: Option<&str>| {
            vec![HookMatcher {
                matcher: m.map(str::to_owned),
                hooks: vec![hook.clone()],
            }]
        };
        let bash = json!({"tool_name": "Bash"});
        let grep = json!({"tool_name": "Grep"});

        // `"*"` matches every tool (§2.3, measured).
        assert_eq!(
            run_command_hooks(&with_matcher(Some("*")), &bash, &dir).len(),
            1
        );

        // Alternation (declared extension): matches Grep, not Bash.
        let alt = "Read|Grep|Glob|NotebookRead";
        assert_eq!(
            run_command_hooks(&with_matcher(Some(alt)), &grep, &dir).len(),
            1
        );
        assert!(run_command_hooks(&with_matcher(Some(alt)), &bash, &dir).is_empty());

        // Whitespace-trimmed alternatives; an empty alternative matches nothing.
        assert_eq!(
            run_command_hooks(&with_matcher(Some(" Read | Grep ")), &grep, &dir).len(),
            1
        );
        assert!(
            run_command_hooks(&with_matcher(Some("|Read|")), &bash, &dir).is_empty(),
            "empty alternatives must not match Bash"
        );

        // Absent matcher matches anything — including a payload with no tool_name (SessionStart).
        assert_eq!(run_command_hooks(&with_matcher(None), &bash, &dir).len(), 1);
        assert_eq!(
            run_command_hooks(&with_matcher(None), &json!({}), &dir).len(),
            1
        );
        // A non-`*` matcher does not match a payload with no tool_name.
        assert!(run_command_hooks(&with_matcher(Some("Bash")), &json!({}), &dir).is_empty());
    }

    #[test]
    fn non_command_and_commandless_are_skipped() {
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: Some("Bash".into()),
            hooks: vec![
                Hook {
                    kind: "prompt".into(),
                    command: None,
                    url: None,
                    headers: None,
                    prompt: None,
                    timeout: None,
                    probe_paths: Vec::new(),
                    plugin: None,
                },
                Hook {
                    kind: "command".into(),
                    command: None,
                    url: None,
                    headers: None,
                    prompt: None,
                    timeout: None,
                    probe_paths: Vec::new(),
                    plugin: None,
                },
            ],
        }];
        let outcomes = run_command_hooks(&matchers, &json!({"tool_name": "Bash"}), &dir);
        // Only the `command` entry is this runner's to report. `prompt` is a *runnable* kind
        // ([`RUNNABLE_HOOK_KINDS`]) dispatched by its own runner — `emit_with` reports it through
        // [`prompt::skipped_in_emit`] and `decide_with` actually runs it — so this helper leaves it
        // alone instead of attaching a second, false outcome to it. Before `prompt` was runnable it
        // fell through to the `Skipped` arm here, which is what the old assertion counted.
        assert_eq!(
            outcomes.len(),
            1,
            "a prompt hook belongs to its own runner, not this one: {outcomes:?}"
        );
        // The commandless `command` entry IS ours, and an entry with no `command` can never run —
        // so it must be reported as skipped rather than silently ignored.
        assert!(matches!(outcomes[0], HookOutcome::Skipped { .. }));
    }

    /// #572 §5: a hook that can never run must be REPORTED, not merely skipped.
    ///
    /// This is the failure the audit flags: the config parses, the matcher matches, and nothing
    /// happens — indistinguishable from a working guard. Revert arm: empty `inert_hooks` (or drop
    /// the kind check) and every assert here reds.
    ///
    /// The count is **4**, derived by hand from the config below, one line per dead entry:
    ///
    /// 1. `PreToolUse` `prompt` with no `prompt` → a *prompt* complaint (the kind runs, the entry
    ///    cannot: `prompt` is required);
    /// 2. `PreToolUse` `http` with **no `url`** → a *url* complaint (an `http` hook needs no
    ///    `command`, so the commandless arm must not claim it);
    /// 3. `PreToolUse` the second `command` → genuinely has no `command`;
    /// 4. `Stop` `agent` with no `prompt` → an *agent* complaint, in the `agent` kind's **own**
    ///    wording (`Invalid agent hook (...)`), not the `prompt` kind's.
    ///
    /// `command "exit 0"` reports nothing — that is what keeps this from being "one line per hook".
    /// The number has stayed 4 across three kinds becoming runnable by coincidence: each dead entry
    /// still yields exactly one line, and what changed is *which* arm names it. The assertions below
    /// pin that composition, not just the count.
    #[test]
    fn every_inert_hook_is_named_with_its_event() {
        let cfg: HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [{ "matcher": "Bash", "hooks": [
                { "type": "prompt", "command": null },
                { "type": "http",   "command": null },
                { "type": "command", "command": "exit 0" },
                { "type": "command" }
            ]}],
            "Stop": [{ "hooks": [ { "type": "agent" } ] }]
        }))
        .expect("config parses");
        let lines = cfg.inert_hooks();
        assert_eq!(
            lines.len(),
            4,
            "one per dead entry (see this test's doc): {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("PreToolUse:")
                && l.contains("Invalid prompt hook")
                && l.contains("expected string, received undefined")),
            "a prompt hook with no `prompt` must be named as such: {lines:?}"
        );
        // `prompt` is no longer an inert KIND — it is reported for its missing `prompt` instead.
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("hook type 'prompt' never runs")),
            "prompt RUNS — a kind complaint about it would be false: {lines:?}"
        );
        // `http` is no longer an inert KIND — it is reported for its missing url instead.
        assert!(
            lines.iter().any(|l| l.starts_with("PreToolUse:")
                && l.contains("Invalid http hook")
                && l.contains("url")
                && l.contains("expected string, received undefined")),
            "an http hook with no url must be named as such: {lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("hook type 'http' never runs")),
            "http RUNS — a kind complaint about it would be false: {lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("Invalid http hook") && l.contains("has no `command`")),
            "an http hook legitimately has no command: {lines:?}"
        );
        // `agent` is no longer an inert KIND — it is reported for its missing `prompt` instead,
        // in its own wording (never the `prompt` kind's, the same non-normalisation rule the block
        // texts follow).
        assert!(
            lines.iter().any(|l| l.starts_with("Stop:")
                && l.contains("Invalid agent hook")
                && l.contains("expected string, received undefined")),
            "an agent hook with no `prompt` must be named as such: {lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("hook type 'agent' never runs")),
            "agent RUNS — a kind complaint about it would be false: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("PreToolUse:") && l.contains("has no `command`")),
            "a command hook with no command is just as inert: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("'command' never runs")),
            "a runnable command hook must not be reported: {lines:?}"
        );
    }

    /// The clean case: an ordinarily runnable config reports NOTHING. Without this, a reporter
    /// that emitted a line per hook would still satisfy the test above.
    ///
    /// The `http` entry is part of the point: it has **no `command`**, so if the commandless arm
    /// were not gated on the kind, this config would produce a false warning and red here.
    #[test]
    fn a_fully_runnable_config_reports_nothing() {
        let cfg: HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [{ "matcher": "Bash", "hooks": [
                { "type": "command", "command": "exit 0" },
                { "type": "http", "url": "http://127.0.0.1:8799/hook" }
            ]}]
        }))
        .expect("config parses");
        assert_eq!(cfg.inert_hooks(), Vec::<String>::new());
    }

    #[test]
    fn a_hung_hook_is_proven_timed_out_and_fail_open() {
        // #327: deterministically prove the timeout path. The child hangs (`sleep 3600`) and can
        // never finish on its own; the deadline is injected at 100ms so the test does not wait on
        // a production timeout or risk a sleep-vs-timeout race. A `Failed` alone would not prove
        // the timeout fired (a spawn error is also `Failed`), so the reason must name the timeout.
        let dir = tmp();
        let hook = Hook {
            kind: "command".into(),
            // Never exits on its own. The loop keeps the process a shell (no exec'd `sleep` that
            // could outlive a SIGKILL of the shell by more than the current one-second nap).
            command: Some("while :; do sleep 1; done".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(600),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let started = Instant::now();
        let outcome = run_one_with_timeout(&hook, &json!({}), &dir, Duration::from_millis(100));
        let elapsed = started.elapsed();
        match outcome {
            HookOutcome::Failed { reason } => assert!(
                reason.contains("timed out"),
                "a hung hook must be reported as timed out, got {reason:?}"
            ),
            other => panic!("a hung hook must be Failed (fail-open), got {other:?}"),
        }
        assert!(
            elapsed >= Duration::from_millis(100),
            "returned before the injected deadline: {elapsed:?}"
        );
        // The child sleeps an hour; returning in under a minute proves the timeout, not the child,
        // ended the wait (fail-open and prompt).
        assert!(
            elapsed < Duration::from_secs(60),
            "a timed-out hook must not wait for the child: {elapsed:?}"
        );
    }

    /// #1066: the deadline covers the PAYLOAD WRITE, not only the child's own run.
    ///
    /// The pipe buffer is 64 KiB, so a payload over it blocks `write_all` until the child drains
    /// some of it. A hook that never reads stdin therefore hung the gate with **no deadline at
    /// all** — the write happened before the deadline existed.
    ///
    /// The payload is 1 MiB (a `Write` of a large file is one) and the hook is a bare `sleep 30`
    /// that never reads: red before the repair, where this returns after the whole 30s and as the
    /// child's own zero exit rather than as a timeout.
    ///
    /// The command `exec`s the sleep so the shell IS the sleep and the pid in the file is the
    /// child; killing it really ends the hook instead of leaving an orphan behind. The file is
    /// then the reap check.
    #[test]
    fn a_hook_that_never_reads_a_big_payload_times_out_and_leaves_no_child() {
        let dir = tmp();
        let pidfile = dir.join("1066.pid");
        let _ = std::fs::remove_file(&pidfile);
        let payload = json!({ "content": "x".repeat(1024 * 1024) });
        assert!(
            serde_json::to_vec(&payload).unwrap().len() > 64 * 1024,
            "the payload must be over one pipe buffer, or the write never blocks"
        );
        let hook = Hook {
            kind: "command".into(),
            command: Some(format!("echo $$ > {} && exec sleep 30", pidfile.display())),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(1),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let started = Instant::now();
        let outcome = run_one_with_timeout(&hook, &payload, &dir, Duration::from_secs(1));
        let elapsed = started.elapsed();

        match outcome {
            HookOutcome::Failed { reason } => assert!(
                reason.contains("timed out"),
                "a hook that never reads must be reported as timed out, got {reason:?}"
            ),
            other => panic!("must be Failed (fail-open), got {other:?}"),
        }
        // The child sleeps 30s. Well inside that proves the DEADLINE ended the wait; the bound is
        // generous only to keep a loaded host from flaking.
        assert!(
            elapsed < Duration::from_secs(10),
            "the write was not covered by the deadline: returned after {elapsed:?} on a 1s timeout"
        );
        // The write never completed on its own; the pid has to be reaped all the same.
        #[cfg(target_os = "linux")]
        {
            let pid =
                std::fs::read_to_string(&pidfile).expect("the hook wrote its pid before blocking");
            let pid: i32 = pid.trim().parse().expect("a pid");
            // `kill(pid, 0)` succeeding means the process is still there to be signalled.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            assert!(!alive, "the hook child {pid} was left running");
        }
    }

    /// #1073: a `try_wait` that FAILS leaves no child and no parked writer.
    ///
    /// The `Err` arm used to return `Failed` and nothing else: no kill, no `wait`, no
    /// `settle_writer`. Two leaks followed from that, and this row measures both rather than
    /// trusting the code to still look right.
    ///
    /// The leak is staged as closely as a seam can: the payload is over a pipe buffer and the hook
    /// never reads, so the writer is BLOCKED on the pipe when the seam fails the poll — which is the
    /// state the arm is really reached in, a live child with a parked writer, not an idle one.
    ///
    /// The seam fires once the PID FILE EXISTS, not at a poll number. A count is a race (#953): the
    /// first polls land before the hook's shell has executed, so firing early kills a command that
    /// has not started and the row then reads a pid file nobody wrote. The path is the condition the
    /// row needs, so the poll that fires is the first at which both assertions can be checked.
    ///
    /// Both assertions are load-bearing and each fails on its own:
    /// - **the child**: without the kill it was still running, and nothing covered it any more.
    /// - **the writer**: a writer is only JOINED once its message arrives, and only the kill closes
    ///   the pipe it is parked on — so on the un-fixed code, which never calls `settle_writer` at
    ///   all, the join count does not move. Proven by that count, not by wall clock: the row counts
    ///   `SETTLE_JOINS` around the call and requires exactly one more.
    ///
    /// The verdict stays exactly what it was — `Failed`, fail-open — so this is a leak row, not a
    /// behaviour change.
    #[test]
    fn a_failing_try_wait_kills_the_child_and_settles_the_writer() {
        let dir = tmp();
        let pidfile = dir.join("1073.pid");
        let _ = std::fs::remove_file(&pidfile);
        let payload = json!({ "content": "x".repeat(1024 * 1024) });
        assert!(
            serde_json::to_vec(&payload).unwrap().len() > 64 * 1024,
            "the payload must be over one pipe buffer, or the writer never blocks"
        );
        let hook = Hook {
            kind: "command".into(),
            command: Some(format!("echo $$ > {} && exec sleep 30", pidfile.display())),
            url: None,
            headers: None,
            prompt: None,
            // Long, so the DEADLINE cannot be what ends this: the failing arm must.
            timeout: Some(30),
            probe_paths: Vec::new(),
            plugin: None,
        };
        fail_try_wait_once_when(pidfile.clone());
        let joins_before = SETTLE_JOINS.with(std::cell::Cell::get);
        let started = Instant::now();
        let outcome = run_one_with_timeout(&hook, &payload, &dir, Duration::from_secs(30));
        let elapsed = started.elapsed();

        match outcome {
            HookOutcome::Failed { reason } => {
                assert!(
                    reason.contains("waiting on hook"),
                    "the failing arm's own sentence must be the one reported, got {reason:?}"
                );
                assert!(
                    reason.contains("try_wait failed for the test"),
                    "the seam's error must survive into the reason, got {reason:?}"
                );
            }
            other => panic!("must be Failed (fail-open), got {other:?}"),
        }
        // The settled writer, by its OWN sign (#953): a writer is joined only once its message
        // arrives, and only the kill closes the pipe it is parked on. The un-fixed arm never calls
        // `settle_writer` at all, so this count does not move and the row is RED there. Deliberately
        // not the clock: 250 ms of wall time around a process start and three polls is noise.
        let joins_after = SETTLE_JOINS.with(std::cell::Cell::get);
        assert_eq!(
            joins_after - joins_before,
            1,
            "the writer was not settled on the failing arm (took {elapsed:?})"
        );
        #[cfg(target_os = "linux")]
        {
            let pid =
                std::fs::read_to_string(&pidfile).expect("the hook wrote its pid before blocking");
            let pid: i32 = pid.trim().parse().expect("a pid");
            // `kill(pid, 0)` succeeding means the process is still there to be signalled.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            assert!(!alive, "the hook child {pid} was left running");
        }
    }

    /// #1066 control: a hook that really DRAINS the big payload gets all of it.
    ///
    /// The writer now lives on another thread, so the obvious way to get this wrong is to stop
    /// feeding early or to close the pipe under a reader that is still working. `wc -c` reads to
    /// EOF and prints what it got, so the exact byte count is the assertion.
    #[test]
    fn a_hook_that_reads_the_big_payload_gets_all_of_it() {
        let dir = tmp();
        let payload = json!({ "content": "x".repeat(1024 * 1024) });
        let want = serde_json::to_vec(&payload).unwrap().len();
        let hook = Hook {
            kind: "command".into(),
            command: Some("wc -c".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(30),
            probe_paths: Vec::new(),
            plugin: None,
        };
        match run_one_with_timeout(&hook, &payload, &dir, Duration::from_secs(30)) {
            HookOutcome::Ok { stdout } => assert_eq!(
                stdout
                    .trim()
                    .parse::<usize>()
                    .expect("wc -c prints a count"),
                want,
                "the reader got a short payload"
            ),
            other => panic!("the hook reads and exits 0, want Ok, got {other:?}"),
        }
    }

    /// #1066 control: a hook that ANSWERS without reading still counts, with its verdict.
    ///
    /// This is the broken-pipe case — the child closes stdin by exiting while the writer is still
    /// going. The EPIPE is dropped exactly as the inline write dropped it, and the verdict the hook
    /// printed is what comes back rather than an error about the pipe.
    #[test]
    fn a_hook_that_never_reads_still_answers_with_its_verdict() {
        let dir = tmp();
        let payload = json!({ "content": "x".repeat(1024 * 1024) });
        let hook = Hook {
            kind: "command".into(),
            command: Some(r#"printf '{"decision":"approve"}'"#.into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(10),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let started = Instant::now();
        let outcome = run_one_with_timeout(&hook, &payload, &dir, Duration::from_secs(10));
        assert!(
            matches!(outcome, HookOutcome::Approved),
            "a hook that answers without reading must keep its verdict, got {outcome:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the short reader must not wait on the write: {:?}",
            started.elapsed()
        );
    }

    /// #1066: a refUSED writer thread is not a lost hook.
    ///
    /// `std::thread::spawn` PANICS when the system gives no thread (a lane at its thread limit), and
    /// a panic here is a deny on the gate path: every tool call refused, and the child just started
    /// left behind. So the spawn goes through `Builder` and a refusal writes inline instead.
    ///
    /// The payload is small here: the point is the fallback, not the blocking write. What is
    /// asserted is the whole of the rule — the verdict is the HOOK's own (so nothing panicked and
    /// nothing was denied), and no child is left running.
    #[test]
    fn a_refused_thread_still_writes_inline_and_keeps_the_verdict() {
        let dir = tmp();
        let pidfile = dir.join("1066-refused.pid");
        let _ = std::fs::remove_file(&pidfile);
        let payload = json!({ "content": "small" });
        let hook = Hook {
            kind: "command".into(),
            command: Some(format!(
                "echo $$ > {} && printf '{{\"decision\":\"approve\"}}'",
                pidfile.display()
            )),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(10),
            probe_paths: Vec::new(),
            plugin: None,
        };
        /// Arms the flag and puts it back however this row ends: a failing assert below panics
        /// straight past a plain reset, and the flag would stay up on this thread for the rest of
        /// the binary.
        struct Refused;
        impl Refused {
            fn arm() -> Self {
                REFUSE_THREADS.set(true);
                Self
            }
        }
        impl Drop for Refused {
            fn drop(&mut self) {
                REFUSE_THREADS.set(false);
            }
        }

        let _refused = Refused::arm();
        let outcome = run_one_with_timeout(&hook, &payload, &dir, Duration::from_secs(10));

        assert!(
            matches!(outcome, HookOutcome::Approved),
            "a refused thread must write inline and keep the hook's own verdict, got {outcome:?}"
        );
        // The inline write still ends in a dropped pipe → the hook sees EOF and exits normally, so
        // there is nothing left to reap either.
        #[cfg(target_os = "linux")]
        {
            let pid = std::fs::read_to_string(&pidfile).expect("the hook wrote its pid");
            let pid: i32 = pid.trim().parse().expect("a pid");
            assert!(
                unsafe { libc::kill(pid, 0) } != 0,
                "the hook child {pid} was left running by the refused-spawn path"
            );
        }
    }

    /// #385 [high]: a hook child must not inherit the session's secret-bearing variables.
    ///
    /// The defect: `run_one_with_timeout` spawned `/bin/sh -c <command>` with the session's whole
    /// environment, and `HookOutcome::Ok { stdout }` is fed back to the model as
    /// `additionalContext` — so a hook running `env` printed `JACK_API_KEY` / `SAGE_AGENT_KEY`
    /// straight into context. This drives the REAL runner (`run_one_with_timeout`) with an `env`
    /// hook and asserts what the child actually received: no secret name and no secret value,
    /// while `PATH` survives (the strip is not an `env_clear()`).
    ///
    /// Serialised on [`ENV_LOCK`]: `std::env::set_var` is process-wide and cargo runs the rows of
    /// one binary in parallel, so a row that left `JACK_CHILD_ENV_ALLOW` set would be read by
    /// another hook spawn in this same module.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_hook_child_never_inherits_a_secret_bearing_variable() {
        // Poisoning would only come from another env-mutating row panicking mid-way; the state we
        // read is re-set below, so recover the guard rather than cascade a spurious failure.
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("JACK_CHILD_ENV_ALLOW");
        std::env::set_var("TEST_API_KEY", "hook-test-secret-value");

        let dir = tmp();
        let hook = Hook {
            kind: "command".into(),
            command: Some("env".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let outcome = run_one_with_timeout(&hook, &json!({}), &dir, Duration::from_secs(5));

        std::env::remove_var("TEST_API_KEY");

        let stdout = match outcome {
            HookOutcome::Ok { stdout } => stdout,
            other => panic!("an `env` hook must exit 0 and be Ok, got {other:?}"),
        };
        assert!(
            !stdout.contains("TEST_API_KEY"),
            "the hook child printed a secret-bearing NAME in its environment:\n{stdout}"
        );
        assert!(
            !stdout.contains("hook-test-secret-value"),
            "the hook child printed a secret VALUE (under any name):\n{stdout}"
        );
        assert!(
            stdout.contains("PATH="),
            "the hook child must keep a usable environment (PATH):\n{stdout}"
        );
    }

    /// #385: `JACK_CHILD_ENV_ALLOW=NAME` lets exactly the named variable through a hook child, and
    /// no other secret — the exception is an exact name, never a widening of the matcher.
    #[test]
    fn the_allow_list_lets_a_named_secret_into_a_hook_child_only() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var("TEST_API_KEY", "hook-test-secret-value");
        std::env::set_var("SAGE_TEST_AGENT_KEY", "hook-test-sage-value");
        std::env::set_var("JACK_CHILD_ENV_ALLOW", "TEST_API_KEY");

        let dir = tmp();
        let hook = Hook {
            kind: "command".into(),
            command: Some("env".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let outcome = run_one_with_timeout(&hook, &json!({}), &dir, Duration::from_secs(5));

        std::env::remove_var("JACK_CHILD_ENV_ALLOW");
        std::env::remove_var("TEST_API_KEY");
        std::env::remove_var("SAGE_TEST_AGENT_KEY");

        let stdout = match outcome {
            HookOutcome::Ok { stdout } => stdout,
            other => panic!("an `env` hook must exit 0 and be Ok, got {other:?}"),
        };
        assert!(
            stdout.contains("TEST_API_KEY=hook-test-secret-value"),
            "the allow-listed variable must reach the hook child:\n{stdout}"
        );
        assert!(
            !stdout.contains("SAGE_TEST_AGENT_KEY"),
            "the allow-list must not widen: the other secret is still stripped:\n{stdout}"
        );
        assert!(
            !stdout.contains("hook-test-sage-value"),
            "the value of the unlisted secret leaked under another name:\n{stdout}"
        );
    }

    #[test]
    fn pretooluse_block_decision_is_surfaced() {
        // §8: a PreToolUse hook printing {"decision":"block","reason":…} blocks the call; the
        // reason is the model-visible denial.
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some(r#"printf '{"decision":"block","reason":"nope"}'"#.into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        let outcomes = run_command_hooks(
            &matchers,
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            &dir,
        );
        assert_eq!(
            outcomes[0],
            HookOutcome::Blocked {
                reason: "nope".into(),
                hook: Some("command".into()),
            }
        );
    }

    #[test]
    fn approve_decision_runs_the_tool() {
        assert_eq!(
            interpret_control(r#"{"decision":"approve"}"#),
            Some(HookOutcome::Approved)
        );
        // an unknown/held decision is not parsed (→ None).
        assert_eq!(interpret_control(r#"{"decision":"ask"}"#), None);
    }

    /// #715: a hook that never came back is `Unrunnable`, not `Failed` — the distinction the whole
    /// fail-closed arm rests on. Exit 127 is the shell's "not found"; the reason must carry the exit
    /// code AND the probe path, or an operator is told only that something went wrong.
    #[test]
    fn a_missing_executed_script_is_unrunnable_not_failed() {
        let dir = tmp();
        let missing = dir.join("not-there-715.sh");
        let hook = Hook {
            kind: "command".into(),
            command: Some(missing.display().to_string()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: vec![missing.clone()],
            plugin: None,
        };
        let outcome = run_command_hooks(
            &[HookMatcher {
                matcher: None,
                hooks: vec![hook],
            }],
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            &dir,
        );
        let HookOutcome::Unrunnable { reason } = &outcome[0] else {
            panic!("a missing script must be Unrunnable, got {:?}", outcome[0]);
        };
        assert!(reason.contains("127"), "{reason}");
        assert!(reason.contains("not-there-715.sh"), "{reason}");
    }

    /// The counterpart: exit 1 means the hook RAN and failed, and must stay `Failed` (fail-open).
    #[test]
    fn exit_one_stays_failed_and_is_not_unrunnable() {
        let dir = tmp();
        let hook = Hook {
            kind: "command".into(),
            command: Some("exit 1".into()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: Vec::new(),
            plugin: None,
        };
        let outcome = run_command_hooks(
            &[HookMatcher {
                matcher: None,
                hooks: vec![hook],
            }],
            &json!({}),
            &dir,
        );
        assert!(
            matches!(outcome[0], HookOutcome::Failed { .. }),
            "{:?}",
            outcome[0]
        );
    }

    /// `unrunnable` and `unrunnable_hooks` are what both jack-cli surfaces print, so the wording is
    /// part of the contract: the report names event, matcher, path and command, and a readable file
    /// (or a non-command kind, or a hook with no probe paths) reports nothing.
    #[test]
    fn unrunnable_hooks_reports_only_missing_command_paths() {
        let dir = tmp();
        let present = dir.join("present-715.sh");
        std::fs::write(&present, "#!/bin/sh\nexit 0\n").unwrap();
        let missing = dir.join("absent-715.sh");
        let hook = |command: &std::path::Path, probe: Vec<std::path::PathBuf>| Hook {
            kind: "command".into(),
            command: Some(command.display().to_string()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(5),
            probe_paths: probe,
            plugin: None,
        };
        let mut cfg = HooksConfig::default();
        cfg.0.insert(
            "PreToolUse".into(),
            vec![
                HookMatcher {
                    matcher: Some("Bash".into()),
                    hooks: vec![hook(&present, vec![present.clone()])],
                },
                HookMatcher {
                    matcher: None,
                    hooks: vec![
                        hook(&missing, vec![missing.clone()]),
                        // A non-command kind never reports, even with paths on it.
                        Hook {
                            kind: "http".into(),
                            probe_paths: vec![missing.clone()],
                            plugin: None,
                            ..hook(&missing, Vec::new())
                        },
                        // Neither does a command with no plugin root in it.
                        hook(std::path::Path::new("exit 0"), Vec::new()),
                    ],
                },
            ],
        );

        let reports = unrunnable_hooks(&cfg);
        assert_eq!(reports.len(), 1, "{reports:?}");
        let line = &reports[0];
        assert!(line.starts_with("PreToolUse [*]:"), "{line}");
        assert!(line.contains("absent-715.sh"), "{line}");
        assert!(line.contains("cannot run"), "{line}");
        assert_eq!(
            unrunnable(&cfg.0["PreToolUse"][0].hooks[0]),
            None,
            "a readable file reports nothing"
        );
    }

    #[test]
    fn matcher_is_a_tool_name_filter() {
        let dir = tmp();
        let matchers = vec![HookMatcher {
            matcher: Some("Read".into()),
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("true".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(5),
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        // a Bash call does not match matcher "Read" → the hook did not fire (no outcomes).
        let bash = run_command_hooks(&matchers, &json!({"tool_name": "Bash"}), &dir);
        assert!(
            bash.is_empty(),
            "matcher Read must not fire for Bash: {bash:?}"
        );
        // a Read call matches → it fires.
        let read = run_command_hooks(&matchers, &json!({"tool_name": "Read"}), &dir);
        assert_eq!(read.len(), 1);
    }

    #[test]
    fn posttooluse_add_context_nested_form() {
        // §8.2: the NESTED `hookSpecificOutput.additionalContext` form adds context.
        let nested = r#"{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"ctx-here"}}"#;
        assert_eq!(
            interpret_control(nested),
            Some(HookOutcome::ContextAdded {
                text: "ctx-here".into()
            })
        );
        // a BARE top-level `additionalContext` delivers nothing → NOT parsed.
        assert_eq!(
            interpret_control(r#"{"additionalContext":"ctx-here"}"#),
            None
        );
    }

    #[test]
    fn firing_order_is_the_observed_order() {
        assert_eq!(
            FIRING_ORDER,
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd"
            ]
        );
    }

    #[test]
    fn subagent_start_payload_has_the_observed_fields() {
        // §3.1 (fixture hooks/subagent-start.json): the common four + agent_id + agent_type,
        // and NO permission_mode.
        let p = subagent_start_payload(
            "0f8a6c2e-1b3d-4a5e-9c7f-1234567890ab",
            "/cfg/projects/-tmp-cwd/0f8a6c2e.jsonl",
            "/tmp/cwd",
            "a7540b846934e3f71",
            "general-purpose",
        );
        assert_eq!(p["hook_event_name"], "SubagentStart");
        assert_eq!(p["agent_id"], "a7540b846934e3f71");
        assert_eq!(p["agent_type"], "general-purpose");
        assert_eq!(p["cwd"], "/tmp/cwd");
        assert!(
            p.get("permission_mode").is_none(),
            "no permission_mode: {p}"
        );
    }

    #[test]
    fn subagent_start_emit_runs_configured_hooks() {
        // The fire path: a SubagentStart command hook receives the payload on stdin when the
        // spawn seam emits the event.
        let dir = tmp();
        let out_file = dir.join("subagent-start.log");
        let _ = std::fs::remove_file(&out_file);
        let cmd = format!("cat > {}", out_file.display());
        let cfg: HooksConfig = serde_json::from_value(json!({
            "SubagentStart": [
                { "hooks": [ { "type": "command", "command": cmd, "timeout": 5 } ] }
            ]
        }))
        .unwrap();
        let payload = subagent_start_payload("s", "t", "/cwd", "agent-1", "general-purpose");
        let outcomes = cfg.emit(SUBAGENT_START, &payload, &dir);
        assert!(matches!(outcomes[0], HookOutcome::Ok { .. }));
        let back: Value =
            serde_json::from_str(std::fs::read_to_string(&out_file).unwrap().trim()).unwrap();
        assert_eq!(back["hook_event_name"], "SubagentStart");
        assert_eq!(back["agent_type"], "general-purpose");
    }

    /// #1056: hooks of one event run **side by side** — judged by a handshake, not by the clock.
    ///
    /// Measured on a lane: 12 `PreToolUse` hooks summed 3.2 s, so every `grep`/`ls`/`cat` cost 3 to
    /// 5 s against 0.03 s in a shell. A wall-clock bound is exactly the kind #953 is removing, so
    /// each hook writes its own file and waits for the **other's**: that ends only if both are
    /// running at once, and on the serial walk the first one hangs into its 10 s bound (RED).
    #[test]
    fn hooks_of_one_event_run_side_by_side() {
        let dir = tmp();
        for name in ["hs-a", "hs-b"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        let cfg: HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [ { "hooks": [
                { "type": "command", "timeout": 10,
                  "command": "touch hs-a; until [ -f hs-b ]; do sleep 0.05; done; echo one" },
                { "type": "command", "timeout": 10,
                  "command": "touch hs-b; until [ -f hs-a ]; do sleep 0.05; done; echo two" }
            ] } ]
        }))
        .unwrap();
        let outcomes = cfg.emit(PRE_TOOL_USE, &json!({}), &dir);
        assert_eq!(
            outcomes,
            vec![
                HookOutcome::Ok {
                    stdout: "one\n".into()
                },
                HookOutcome::Ok {
                    stdout: "two\n".into()
                },
            ],
            "both hooks see each other's file: neither timed out waiting"
        );
    }

    /// The order rule by handshake: the FIRST configured hook completes last, because it waits for
    /// the second hook's file before it prints. A completion-ordered result set would come back
    /// `[second, first]`, and that is what the first deny would win by.
    #[test]
    fn the_configured_order_holds_even_when_the_first_finishes_last() {
        let dir = tmp();
        for name in ["ord-a", "ord-b"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        let cfg: HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [ { "hooks": [
                { "type": "command", "timeout": 10,
                  "command": "until [ -f ord-b ]; do sleep 0.05; done; echo first" },
                { "type": "command", "timeout": 10, "command": "touch ord-b; echo second" }
            ] } ]
        }))
        .unwrap();
        let outcomes = cfg.emit(PRE_TOOL_USE, &json!({}), &dir);
        assert_eq!(
            outcomes,
            vec![
                HookOutcome::Ok {
                    stdout: "first\n".into()
                },
                HookOutcome::Ok {
                    stdout: "second\n".into()
                },
            ],
            "the first configured hook stays first although it finished last"
        );
    }

    /// The system refusing a thread is not a lost verdict. `Scope::spawn` would have panicked —
    /// on a lane at its thread limit, inside the gate — so a refused spawn runs the queue inline on
    /// the calling thread and every verdict is still produced.
    #[test]
    fn a_refused_thread_still_produces_every_verdict() {
        fn no_threads<'s, 'e>(
            _scope: &'s std::thread::Scope<'s, 'e>,
            _work: Box<dyn FnMut() + Send + 's>,
        ) -> Option<std::thread::ScopedJoinHandle<'s, ()>> {
            None
        }
        let dir = tmp();
        let hooks = [
            Hook {
                kind: "command".into(),
                command: Some("echo one".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(10),
                probe_paths: Vec::new(),
                plugin: None,
            },
            Hook {
                kind: "command".into(),
                command: Some("echo two".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(10),
                probe_paths: Vec::new(),
                plugin: None,
            },
        ];
        let refs: Vec<&Hook> = hooks.iter().collect();
        let outcomes = run_together_with(&refs, true, 8, no_threads, &|hook| {
            run_one(hook, &json!({}), &dir)
        });
        assert_eq!(
            outcomes,
            vec![
                HookOutcome::Ok {
                    stdout: "one\n".into()
                },
                HookOutcome::Ok {
                    stdout: "two\n".into()
                },
            ],
            "the inline fallback ran both, in order"
        );
    }

    /// A panicking runner is a lost verdict, so it must not be a lost DENY on the gate path. The
    /// panic is caught around THAT hook, so its own slot becomes a [`HookOutcome::Blocked`] naming
    /// it, and the walk carries on. Every other event is a side effect, so there it stays
    /// [`HookOutcome::Failed`] (fail-open).
    #[test]
    fn a_panicking_runner_denies_on_the_gate_path_and_fails_elsewhere() {
        let mk = |command: &str| Hook {
            kind: "command".into(),
            command: Some(command.to_owned()),
            url: None,
            headers: None,
            prompt: None,
            timeout: Some(10),
            probe_paths: Vec::new(),
            plugin: None,
        };
        // The first hook's runner falls over; the second still answers, so the slot is the only
        // thing missing and the outcome proves what the walk did with it.
        let hooks = [mk("boom"), mk("fine")];
        let refs: Vec<&Hook> = hooks.iter().collect();
        let panicky = |hook: &Hook| -> HookOutcome {
            if hook.command.as_deref() == Some("boom") {
                panic!("the runner fell over");
            }
            HookOutcome::Ok {
                stdout: "fine\n".into(),
            }
        };

        // Gate path: the lost slot is a deny that names its hook (`command` here: a bare word has
        // no path to name it by, so the kind is the fallback).
        let gate = run_together_with(&refs, true, 8, spawn_inline_on_refusal, &panicky);
        assert!(
            matches!(&gate[0], HookOutcome::Blocked { reason, hook }
                if reason.contains("panicked") && hook.is_some()),
            "a panicking judge must deny the call, named: {gate:?}"
        );
        assert!(
            matches!(&gate[1], HookOutcome::Ok { .. }),
            "the other hook still answered: {gate:?}"
        );

        // Any other event: the same lost slot fails open instead.
        let side = run_together_with(&refs, false, 8, spawn_inline_on_refusal, &panicky);
        assert!(
            matches!(&side[0], HookOutcome::Failed { reason } if reason.contains("panicked")),
            "a side-effect event fails open: {side:?}"
        );
    }

    /// Width 1: ONE worker takes them one at a time, so an unwound panic would end the only worker
    /// and strand the four behind it with no verdict at all — and the empty-slot net would then
    /// call the healthy ones "panicked" too. Caught around the hook, the panic is slot 0's own deny
    /// and all four others still run and carry their own verdicts.
    #[test]
    fn a_panic_at_width_one_strands_no_later_hook() {
        let hooks: Vec<Hook> = ["boom", "b", "c", "d", "e"]
            .iter()
            .map(|c| Hook {
                kind: "command".into(),
                command: Some((*c).to_owned()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(10),
                probe_paths: Vec::new(),
                plugin: None,
            })
            .collect();
        let refs: Vec<&Hook> = hooks.iter().collect();
        let ran = std::sync::Mutex::new(Vec::<String>::new());
        let per_hook = |hook: &Hook| -> HookOutcome {
            let command = hook.command.clone().unwrap();
            ran.lock().unwrap().push(command.clone());
            if command == "boom" {
                panic!("the runner fell over");
            }
            HookOutcome::Ok {
                stdout: format!("{command}\n"),
            }
        };

        let gate = run_together_with(&refs, true, 1, spawn_inline_on_refusal, &per_hook);
        assert!(
            matches!(&gate[0], HookOutcome::Blocked { reason, .. } if reason.contains("panicked")),
            "the panicking hook denies, as its OWN slot: {gate:?}"
        );
        for (index, name) in ["b", "c", "d", "e"].iter().enumerate() {
            assert!(
                matches!(&gate[index + 1], HookOutcome::Ok { stdout }
                    if stdout == &format!("{name}\n")),
                "hook {name} carries its OWN verdict, not a 'panicked' one: {gate:?}"
            );
        }
        assert_eq!(
            ran.lock().unwrap().len(),
            5,
            "every hook ran, the four behind the panic included"
        );
    }

    /// A spawner that refuses every thread AND a first runner that panics: the inline path must not
    /// let the panic unwind out of `run_together_with`, and must reach the same verdicts.
    #[test]
    fn a_refused_thread_and_a_panic_still_produce_every_other_verdict() {
        fn no_threads<'s, 'e>(
            _scope: &'s std::thread::Scope<'s, 'e>,
            _work: Box<dyn FnMut() + Send + 's>,
        ) -> Option<std::thread::ScopedJoinHandle<'s, ()>> {
            None
        }
        let hooks: Vec<Hook> = ["boom", "b", "c", "d", "e"]
            .iter()
            .map(|c| Hook {
                kind: "command".into(),
                command: Some((*c).to_owned()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(10),
                probe_paths: Vec::new(),
                plugin: None,
            })
            .collect();
        let refs: Vec<&Hook> = hooks.iter().collect();
        let per_hook = |hook: &Hook| -> HookOutcome {
            let command = hook.command.clone().unwrap();
            if command == "boom" {
                panic!("the runner fell over inline");
            }
            HookOutcome::Ok {
                stdout: format!("{command}\n"),
            }
        };

        let gate = run_together_with(&refs, true, 1, no_threads, &per_hook);
        assert!(
            matches!(&gate[0], HookOutcome::Blocked { .. }),
            "the caller's own thread survives the panic: {gate:?}"
        );
        for (index, name) in ["b", "c", "d", "e"].iter().enumerate() {
            assert!(
                matches!(&gate[index + 1], HookOutcome::Ok { stdout } if stdout == &format!("{name}\n")),
                "hook {name} still ran inline after the panic: {gate:?}"
            );
        }
    }

    /// The same walk on a side-effect event: the lost slot fails open, and the later hooks still run
    /// rather than being stranded behind it.
    #[test]
    fn a_side_effect_event_still_runs_the_hooks_behind_a_panic() {
        let hooks: Vec<Hook> = ["boom", "b", "c"]
            .iter()
            .map(|c| Hook {
                kind: "command".into(),
                command: Some((*c).to_owned()),
                url: None,
                headers: None,
                prompt: None,
                timeout: Some(10),
                probe_paths: Vec::new(),
                plugin: None,
            })
            .collect();
        let refs: Vec<&Hook> = hooks.iter().collect();
        let ran = std::sync::Mutex::new(Vec::<String>::new());
        let per_hook = |hook: &Hook| -> HookOutcome {
            let command = hook.command.clone().unwrap();
            ran.lock().unwrap().push(command.clone());
            if command == "boom" {
                panic!("the runner fell over");
            }
            HookOutcome::Ok {
                stdout: format!("{command}\n"),
            }
        };

        let side = run_together_with(&refs, false, 1, spawn_inline_on_refusal, &per_hook);
        assert!(
            matches!(&side[0], HookOutcome::Failed { reason } if reason.contains("panicked")),
            "a side-effect event fails open: {side:?}"
        );
        for (index, name) in ["b", "c"].iter().enumerate() {
            assert!(
                matches!(&side[index + 1], HookOutcome::Ok { stdout } if stdout == &format!("{name}\n")),
                "hook {name} still ran: {side:?}"
            );
        }
        assert_eq!(ran.lock().unwrap().len(), 3, "all three ran");
    }

    /// The same rule on the verdict path, where order decides the ANSWER: the first configured deny
    /// wins even when it finishes last. It sleeps 400 ms against its neighbour's zero, so completion
    /// order would put the second reason first.
    #[test]
    fn the_first_configured_deny_wins_even_when_it_finishes_last() {
        let dir = tmp();
        let cfg: HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [ { "hooks": [
                { "type": "command", "command": "sleep 0.4; echo '{\"decision\":\"block\",\"reason\":\"first says no\"}'", "timeout": 10 },
                { "type": "command", "command": "echo '{\"decision\":\"block\",\"reason\":\"second says no\"}'", "timeout": 10 }
            ] } ]
        }))
        .unwrap();
        let outcomes = cfg.decide(PRE_TOOL_USE, &json!({}), &dir, &NoPrompt, &NoAgent);
        let reasons: Vec<&str> = outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                HookOutcome::Blocked { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasons, vec!["first says no", "second says no"]);
    }

    /// #283: the emitted `PostToolUse.tool_response` for a Bash call is the structured outcome
    /// OBJECT, verbatim — not the content string, and not a re-serialised string.
    #[test]
    fn bash_tool_response_is_the_structured_outcome_object() {
        let content = json!("hook6");
        let outcome = json!({
            "stdout": "hook6",
            "stderr": "",
            "interrupted": false,
            "isImage": false,
            "noOutputExpected": false,
        });
        let payload = post_tool_use_payload(
            ToolCall {
                session_id: "s",
                transcript_path: "/t",
                cwd: "/cwd",
                permission_mode: Some("bypassPermissions"),
                tool_name: BASH_TOOL,
                tool_input: &json!({"command": "echo hook6", "description": "Echo hook6"}),
                tool_use_id: "chatcmpl-tool-8faf8b3be0bababa",
            },
            &content,
            Some(&outcome),
            None,
        );
        assert_eq!(
            payload["tool_response"], outcome,
            "Bash's tool_response must be the observed structured object"
        );
        assert!(
            payload["tool_response"].is_object(),
            "an object, not a re-serialised string: {payload}"
        );
        assert_ne!(
            payload["tool_response"], content,
            "the content string must not be the emitted value"
        );
    }

    /// The control: a tool that carries NO structured outcome keeps the content string. Without
    /// this arm, "always emit the outcome" would pass the Bash test while fabricating a shape for
    /// every other tool.
    #[test]
    fn a_tool_without_a_structured_outcome_keeps_the_content_string() {
        let content = json!("plain output");
        let payload = post_tool_use_payload(
            ToolCall {
                session_id: "s",
                transcript_path: "/t",
                cwd: "/cwd",
                permission_mode: None,
                tool_name: "Read",
                tool_input: &json!({}),
                tool_use_id: "id",
            },
            &content,
            None,
            None,
        );
        assert_eq!(payload["tool_response"], content);
        assert!(payload["tool_response"].is_string());
    }

    /// A non-object outcome never replaces the content string: only the shape the observation
    /// actually pinned is reproduced, so an unexpected value cannot masquerade as the observed one.
    #[test]
    fn a_non_object_bash_outcome_keeps_the_content_string() {
        let content = json!("Exit code 1");
        let payload = post_tool_use_payload(
            ToolCall {
                session_id: "s",
                transcript_path: "/t",
                cwd: "/cwd",
                permission_mode: None,
                tool_name: BASH_TOOL,
                tool_input: &json!({}),
                tool_use_id: "id",
            },
            &content,
            Some(&json!("not-an-object")),
            None,
        );
        assert_eq!(payload["tool_response"], content);
    }
}
