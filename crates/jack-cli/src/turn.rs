//! The live `-p` turn (M1 acceptance, issue #33).
//!
//! Wires the three seams into one run: the live provider wire (its `live_from_env`
//! constructor, talking to `JACK_BASE_URL`), the agent loop
//! (jack-core), and the real built-in tools run through jack-tools' permission-gated
//! [`ToolRuntime`]. The turn's transcript is emitted on stdout.
//!
//! Compiled only under the `live-transport` feature (it needs `reqwest`); the fleet's
//! rustc-1.87 default build stays green without it.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use jack_core::session::{Session, SessionPlan, SessionStore};
use jack_core::{
    Agent, AgentConfig, MutexExt, NotificationChannel, PermissionMode, RunResult,
    SendMessageRunner, SpawnedAgents, TeammateBus, ToolOutput, ToolRunner, TurnOutcome,
    TurnVerdict, DEFAULT_SENDER, DEFAULT_TEAM,
};
use jack_mcp::{
    connect, McpError, McpServerConfig, McpTransport, ServerSession, StdioTransport,
    TransportConfig,
};
use jack_perm::{
    redirect_tools_for_reason, BuiltinRedirectEngine, CredentialStoreEngine, DangerousPattern,
    Decision, PermissionContext, PermissionEngine, PermissionRequest, PermissionRule, RulesEngine,
    Ruleset, WorkspaceTrust,
};
use jack_provider::{ContentBlock, Message, Origin, Provider, Role, ToolDefinition};
use jack_tools::{Tool as _, ToolContext};
use jack_tui::stream_json::{AssistantEvent, ResultEvent, SessionInit};
use jack_tui::{stream_json, RunUsage, StopReason};
use serde_json::Value;

/// The launch options a session run carries, resolved once from `main`'s parsed CLI. Bundled so
/// the `-p` turn, the held session and the interactive launch share one shape (and so `run_held`
/// stays under clippy's argument ceiling).
pub struct Launch<'a> {
    /// `--model`.
    pub model: Option<&'a str>,
    /// `--mcp-config`.
    pub mcp_config: Option<&'a str>,
    /// `--strict-mcp-config` (#917): discover servers from `--mcp-config` ALONE, ignoring the
    /// settings layers, the project `.mcp.json` and plugin roots. Handed to the one discovery call
    /// so a strict launch and `--dump-mcp --strict-mcp-config` agree.
    pub strict_mcp_config: bool,
    /// `--messaging-socket-path` (#168): the held session's peer inbox socket path, when given.
    /// `None` uses Jack's per-uid `<tmp>/jack-<uid>/<pid>.sock`. Only the held session binds an
    /// inbox; a plain `-p` turn ignores this. The path is taken as given (never validated).
    pub messaging_socket_path: Option<&'a std::path::Path>,
    /// The system-prompt OVERRIDE (#155 S1) from `--system-prompt` — a REPLACE. `None` keeps the
    /// default (`JACK_SYSTEM_PROMPT`, #129). The `--append-system-prompt` text rides separately in
    /// [`Self::system_append`] so it cannot bypass the assembler.
    pub system: Option<&'a str>,
    /// The `--append-system-prompt` text (#155 S1), appended by `session_facts::compose` **after**
    /// the prompt is assembled (so the conditional sections, `# Environment` among them, survive).
    /// `None` appends nothing; `--system-prompt` wins when both flags are given.
    pub system_append: Option<&'a str>,
    /// `--permission-mode`.
    pub permission_mode: Option<&'a str>,
    /// `--name` (#142): the session's reported identity, used by the held session's discovery
    /// entry and peer wire name.
    pub name: Option<&'a str>,
    /// The resolved session (new / resume / fork).
    pub plan: &'a SessionPlan,
    /// `--no-guardrails`.
    pub skip_permissions: bool,
    /// `--add-dir` (#142): additional readable roots (a scope gate, not a permission bypass).
    pub add_dir: &'a [PathBuf],
    /// `--add-write-dir` (#381): the WRITE roots, pre-approving a Write/Edit outside the workspace.
    ///
    /// Deliberately a separate list from [`Self::add_dir`]: an `--add-dir` root grants reading
    /// only and stays read-only for writes. Threaded to the one engine chain every launch path
    /// builds, so the interactive host, `-p`, the held session and every child judge the same roots.
    pub add_write_dir: &'a [PathBuf],
    /// `--allowed-tools` / `--allowedTools` (#164) values as given. A **pre-approval** list, not
    /// a whitelist — recorded as `Allow` rules in the permission engine; it removes nothing.
    pub allowed_tools: &'a [String],
    /// `--disallowed-tools` / `--disallowedTools` (#164) values as given. Removes the named bare
    /// tools from the session (advertised set + dispatch).
    pub disallowed_tools: &'a [String],
    /// `--json-schema` (#166), already parsed by `main` (an invalid value never reaches here —
    /// it is refused at startup). When present, the run's final text must satisfy the schema;
    /// a mismatch is a NAMED failure (`exit 1`). Held sessions ignore it (`..`).
    pub json_schema: Option<Value>,
    /// The **resolved** workspace trust (#188) — never a literal. `main` resolves it BEFORE any
    /// bypass flag is consulted; a child inherits the parent's value and has no path to `Trusted`.
    pub trust: WorkspaceTrust,
    /// The **resolved** session effort level (#167): `low|medium|high|max`, default `high`.
    /// Already validated in `main` (an invalid `--effort` was rejected there with exit 1), so this
    /// is always one of the four accepted levels the provider sends as `output_config.effort`.
    pub effort: &'a str,
    /// The **resolved** provider adapter name (#206 MR2): the wire adapter (default) or
    /// `openai-compat`. Resolved in `main` from `--provider`/`JACK_PROVIDER`; the whole session —
    /// lead, background children, held turns — speaks this one adapter.
    pub provider: &'a str,
    /// `--fallback-model` (#167 S5): the model to retry against when the primary model is
    /// **overloaded**. `None` disables fallback. Accepted without validation (the observed contract
    /// — `--fallback-model nosuchmodel -p hi` runs a turn,
    /// `docs/spec/core/observation-sweep-noninteractive.md` §#167).
    pub fallback_model: Option<&'a str>,
    /// `--resident-stats <budget_kib>` (#277 witness, hidden): sample the per-run resident release
    /// on both sides and lower its budget. `None` on every ordinary launch.
    pub resident_stats: Option<usize>,
    /// `--max-turns <n>` (#277): the OPT-IN bound on the turn loop. `None` — the shipped default
    /// and the value every caller gets when the flag is absent — leaves the loop unbounded, as
    /// measured on `origin/main` (`docs/provenance/core/277-unbounded-turn-bound.md`). Set, the
    /// run stops at `n` turns with the `max_turns` outcome instead of running on until the model
    /// (or an interrupt) ends it.
    pub max_turns: Option<u32>,
    /// `--timeout <secs>` (#329): the OPT-IN wall-clock bound on a `-p` run, `--max-turns`'s twin
    /// in intent. `None` — absent, and the value every caller gets today — leaves the run
    /// unbounded, so R5 ("Ctrl-C is the operator's escape") and every existing invocation keep the
    /// behaviour they have. Set, the bound trips the run's own `CancelToken` (one cancellation
    /// path, shared with SIGINT) and the run exits non-zero naming it: an elapsed deadline is a
    /// failure, never an answer. A held session does not arm that stop monitor — it ends when its
    /// stdin closes, not on a wall clock — but it DOES forward this number to the loop as the run's
    /// declared budget (#606 §4.2), because `budget_pressure` is false for an undeclared budget by
    /// construction: dropping it here would make `--timeout` permanently inert on the path every
    /// bench container drives.
    pub timeout: Option<u32>,
    /// `--plugin-dir` roots (#282): session-scoped load inputs. Their `skills/` feed the skills
    /// section of the system prompt, their `hooks/hooks.json` are armed on this session's hook
    /// seam, and their other payload kinds are surfaced by the `--dump-*` family. Empty on an
    /// ordinary launch.
    pub plugin_dirs: &'a [PathBuf],
    /// #531: the herdr lifecycle reporter, when this session runs inside a herdr pane. `None`
    /// outside one, and every report is inert on failure. The interactive launch takes this
    /// separately; the two non-interactive entry points report a turn's start and end from it.
    pub herdr: Option<&'a jack_herdr::state::StateHandle>,
    /// #350: the publisher for the advertised herdr stream, when this launch promoted one. The
    /// session's emitted `stream-json` lines are published through it so a connected client
    /// receives frames instead of only `ready`. `None` outside a herdr pane, or in a mode that
    /// does not emit `stream-json` (which therefore does not advertise the stream).
    pub herdr_stream: Option<&'a crate::herdr_launch::StreamPublisher>,
}

/// Build the live provider for `name` (the resolved adapter), reading the base URL from the
/// `JACK_BASE_URL` chain and using a real `reqwest`+`rustls` transport.
///
/// Emits the startup preconnect line for a denylisted host, then the inference refusal from
/// `stream`. Shared by the `-p` turn, the held
/// session and the interactive launch, so all three select the SAME adapter (#206 MR2) — the
/// selector is explicit (`--provider`/`JACK_PROVIDER`), never sniffed from the URL.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] if no base URL is set or the adapter name is unknown;
/// [`ProviderError::Transport`] if the HTTP client cannot be constructed.
pub fn live_provider(name: &str) -> Result<Arc<dyn Provider>, jack_provider::ProviderError> {
    let base_url = jack_provider::base_url_from_env()?;
    let transport = Box::new(jack_provider::ReqwestTransport::new()?);
    let provider: Arc<dyn Provider> = jack_provider::build_provider_with_knobs(
        name,
        base_url.clone(),
        transport,
        run_thinking(),
        run_sampling(),
    )?
    .into();
    if let Some(line) = jack_provider::preconnect_notice(&base_url) {
        eprintln!("{line}");
    }
    Ok(provider)
}

/// This **run's** actuator thinking mode (#640 stage 3): the `thinking` settings key if one is
/// configured, else `JACK_THINKING`, else nothing.
///
/// The precedence is the point. A settings key makes the arm a property of the **run**, so an A/B
/// whose arms differ only in the actuator's reasoning can be two runs of one binary rather than two
/// processes; `JACK_THINKING` stays as the process-wide escape hatch it always was, and is what an
/// ordinary launch that configures nothing still resolves. Absent from both is `None` — no field on
/// the wire — which is the pre-existing behaviour, byte for byte.
///
/// Resolution happens **here**, once per launch, and `resolve_thinking` is the single validator, so
/// a typo in either source is announced and fails safe (reasoning off) rather than passing through
/// to an endpoint that ignores what it does not recognise.
fn run_thinking() -> Option<&'static str> {
    let configured = {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let layers = jack_config::SettingsLayers::resolve(&cwd, &crate::config_home());
        jack_config::thinking_setting(&layers)
    };
    let env = jack_config::env_first_set(jack_provider::THINKING_KEYS);
    let (mode, warning) =
        jack_provider::resolve_run_thinking(configured.as_deref(), env.as_deref());
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    mode
}

/// This **run's** sampling overrides (#808), or `None` when nothing is configured.
///
/// The settings key `model.sampling` is read as one object (`{"temperature":1.0,"top_p":0.95,…}`)
/// at the established layer precedence, and `JACK_*` variables fill any field the object leaves
/// unset — the settings-then-env order [`run_thinking`] uses, so a harness can pass its numbers as
/// env for one process without writing a config file.
///
/// `None` is the whole point of the type: with nothing configured, no sampling field reaches the
/// wire and an ordinary launch stays byte-identical.
fn run_sampling() -> Option<jack_provider::Sampling> {
    let configured = {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let layers = jack_config::SettingsLayers::resolve(&cwd, &crate::config_home());
        crate::session_facts::resolved_setting(&layers, "model.sampling")
    };
    let from_settings = |key: &str| {
        configured
            .as_ref()
            .and_then(|value| value.get(key))
            .map(|found| {
                // A JSON string or number both read as text; `Sampling::resolve` validates.
                found
                    .as_str()
                    .map_or_else(|| found.to_string(), ToString::to_string)
            })
    };
    let (sampling, warnings) = jack_provider::Sampling::resolve(|key| {
        from_settings(key).or_else(|| {
            let env_key = match key {
                "temperature" => "JACK_TEMPERATURE",
                "top_p" => "JACK_TOP_P",
                "top_k" => "JACK_TOP_K",
                "min_p" => "JACK_MIN_P",
                "presence_penalty" => "JACK_PRESENCE_PENALTY",
                "reasoning_effort" => "JACK_REASONING_EFFORT",
                _ => return None,
            };
            jack_config::env_first_set(&[env_key])
        })
    });
    for warning in warnings {
        eprintln!("{warning}");
    }
    sampling
}

/// The lesson store's directory under the config home (#640).
///
/// Mirrors [`jack_core::reasoning::LESSONS_DIR`], which is the constant the store itself uses, so
/// there is one spelling of where lessons live and the CLI cannot point somewhere the store does
/// not read.
pub(crate) fn lessons_root(config_home: &std::path::Path) -> std::path::PathBuf {
    config_home.join(jack_core::reasoning::LESSONS_DIR)
}

/// Which precedence arm supplied this run's lesson directory (#704 gap 2).
///
/// The chain has **three** arms, not two, so "did it come from the env var or the default" is not a
/// boolean an operator can act on: a `lessons` **settings key** outranks `JACK_LESSONS_DIR`, and a
/// line reporting only "not the default" would hide which of the two named paths won. Naming the arm
/// is the difference between a log that proves the mount was USED and one that proves a variable was
/// SET — the #640 smoke could only get the latter, by reading `/proc/<pid>/environ` in the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LessonsRootSource {
    /// The `lessons` settings key — the highest arm.
    Settings,
    /// `JACK_LESSONS_DIR`.
    Env,
    /// The config home's own `lessons/` — the pre-existing default.
    ConfigHome,
}

impl LessonsRootSource {
    /// The word this arm is reported as.
    ///
    /// Matched to the names an operator actually writes (the settings key `lessons`, the variable
    /// `JACK_LESSONS_DIR`, the config home) so a log line and a launch are read in one vocabulary,
    /// and `grep 'from=env'` finds every run that took the env arm without parsing anything.
    #[must_use]
    fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings-key",
            Self::Env => "env",
            Self::ConfigHome => "config-home",
        }
    }
}

/// This run's lesson directory, **which arm chose it**, and the relative spelling it was given
/// (#704 gap 2).
///
/// A named struct rather than a tuple: all three parts are `PathBuf`-shaped or path-adjacent, so a
/// positional return would let a caller pass `relative` where `dir` was meant and log a
/// workspace-relative path as though it were the absolute one the store opened.
#[derive(Debug, Clone)]
pub(crate) struct LessonsRoot {
    /// The absolute directory the store is opened on.
    pub(crate) dir: PathBuf,
    /// The arm that chose it.
    pub(crate) source: LessonsRootSource,
    /// The path exactly as the settings key or variable wrote it, when that path was **relative**
    /// and therefore joined onto the workspace. `None` for an absolute named path and for the
    /// config-home arm, which was never written down anywhere.
    pub(crate) relative: Option<PathBuf>,
}

/// The lesson directory for **this run** (#640 stage 4).
///
/// Precedence: the `lessons` settings key, else `JACK_LESSONS_DIR`, else [`lessons_root`].
///
/// The first two make the directory a property of the **run**, which is the whole point of the
/// stage. Design note §12.6 rule 1 has a batch mount **one** lesson directory into every trial, and
/// a trial is a fresh container with no config home of its own — so if the path could only come
/// from the config home, the mounted lessons would never be found and every arm would be a cold
/// start that looked like a null result. The last arm of the chain is the config home, which is the
/// pre-existing location, so an unconfigured launch reads exactly where it read before.
///
/// A **relative** path resolves against the workspace rather than the config home: the harness names
/// its mount relative to the tree it runs in, and resolving it against `~/.jack` would silently
/// point at a directory nobody mounted.
///
/// Delegates to [`resolve_lessons_root`] rather than resolving a second time, so the directory the
/// store opens and the directory #704 reports are ONE value and cannot drift apart.
pub(crate) fn run_lessons_root(
    cwd: &std::path::Path,
    config_home: &std::path::Path,
) -> std::path::PathBuf {
    resolve_lessons_root(cwd, config_home).dir
}

/// The resolved lesson directory together with the arm that produced it (#704 gap 2).
#[must_use]
pub(crate) fn resolve_lessons_root(
    cwd: &std::path::Path,
    config_home: &std::path::Path,
) -> LessonsRoot {
    let configured = {
        let layers = jack_config::SettingsLayers::resolve(cwd, config_home);
        jack_config::lessons_setting(&layers)
    };
    let env = jack_config::env_first_set(jack_config::LESSONS_DIR_KEYS);
    choose_lessons_root(configured, env, cwd, config_home)
}

/// The arm selection over an **injected** settings value and env value.
///
/// Split from [`resolve_lessons_root`] because the precedence is the part that must be tested, and a
/// test that drove the shipped resolver would have to set a process variable (racy against every
/// other test in the binary) and write a settings file into a directory it does not own. Every arm
/// is reachable here with no filesystem and no environment.
fn choose_lessons_root(
    configured: Option<String>,
    env: Option<String>,
    cwd: &std::path::Path,
    config_home: &std::path::Path,
) -> LessonsRoot {
    let (named, source) = match (configured, env) {
        (Some(dir), _) => (dir, LessonsRootSource::Settings),
        (None, Some(dir)) => (dir, LessonsRootSource::Env),
        (None, None) => {
            return LessonsRoot {
                dir: lessons_root(config_home),
                source: LessonsRootSource::ConfigHome,
                relative: None,
            }
        }
    };
    // Trimmed before the absolute/relative test: `" /srv/lessons"` is not absolute (it starts with
    // a space), so an untrimmed padded path would be joined onto the workspace and the run would
    // read an empty directory — a cold start caused by a stray newline in a settings file.
    let path = PathBuf::from(named.trim());
    if path.is_absolute() {
        LessonsRoot {
            dir: path,
            source,
            relative: None,
        }
    } else {
        LessonsRoot {
            dir: cwd.join(&path),
            source,
            relative: Some(path),
        }
    }
}

/// The startup line reporting the resolved lesson directory (#704 gap 2).
///
/// One line, `key=value` fields, on the same `jack: reasoning: ` prefix every other reasoning
/// diagnostic carries, so a smoke trial's single grep finds it. It names the **absolute** directory
/// the store will open (`dir=`), the arm that chose it (`from=`), and — when the run was given a
/// relative path — the spelling it was given (`relative=`), because the join is the step that can
/// silently land somewhere nobody mounted.
///
/// A pure function of the resolved values, so its exact shape is pinned without a store, a settings
/// file, or a directory that exists.
#[must_use]
fn lessons_root_line(root: &LessonsRoot) -> String {
    format!(
        "jack: reasoning: lessons: dir={} from={} relative={}",
        root.dir.display(),
        root.source.as_str(),
        root.relative
            .as_deref()
            .map_or_else(|| "-".to_string(), |raw| raw.display().to_string()),
    )
}

/// Emit the line for a resolved lesson directory (#704 gap 2).
///
/// Gated by the debug sink itself: `jack_provider::debug::log` is a no-op when no
/// `--debug`/`--debug-file` installed one, so an ordinary launch writes nothing and stdout, stderr
/// and every frame stay byte-identical to a run without it.
///
/// Called from [`reasoning_window`] — the one seam every driver reaches (`-p`, the held
/// `stream-json` session, the interactive host) — so there is no per-driver call site to keep in
/// step and the line cannot describe a path the store did not open.
fn log_lessons_root(root: &LessonsRoot) {
    jack_provider::debug::log(&lessons_root_line(root));
}

/// The `(project, role)` a run reads its lessons under (#640).
///
/// Project is the workspace directory's name and role is the lane name when the fleet set one
/// (`JACK_SAGE_ROLE`, the same reader `sage_role` uses), else `actor`. The role is *not* taken from
/// the reasoning domain: scope is `(project, role, domain)` and the domain is the recovery domain,
/// so folding the two together would leave the role unimplemented.
///
/// `actor` is the default because it names what the arm actually is — the agent taking the actions.
/// Design note §3.2 puts the scope in the arm name; until the harness owns that partition, an
/// ordinary launch must still resolve to ONE predictable scope, or a hand-placed seed is only found
/// by a name some other document happens to know.
pub(crate) fn reasoning_scope(
    cwd: &std::path::Path,
    config_home: &std::path::Path,
) -> jack_core::reasoning::LessonScope {
    let project = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("jack")
        .to_string();
    // #640 stage 4: the arm wins the `role` slot, because §12.6 mounts ONE directory into every
    // trial and the arm is what must stay apart inside it. Without this, two arms sharing a mount
    // would share generations and numbers, and each would score the other's lessons.
    let configured = {
        let layers = jack_config::SettingsLayers::resolve(cwd, config_home);
        jack_config::arm_setting(&layers)
    };
    let role = configured
        .or_else(|| jack_config::env_first_set(jack_config::ARM_KEYS))
        .or_else(|| jack_config::env_first_set(&["JACK_SAGE_ROLE"]))
        .unwrap_or_else(|| jack_core::reasoning::DEFAULT_SCOPE_ROLE.to_string());
    jack_core::reasoning::LessonScope {
        project,
        role,
        domain: jack_core::reasoning::RECOVERY_DOMAIN_ID.to_string(),
    }
}

/// Build this run's reasoning window (#640 item 1) — or `None`, which is every ordinary launch.
///
/// ## Why this function had to exist
///
/// Before it, `Agent::with_reasoning` was called only from tests and `ReasoningSettings::from_env`
/// had **no production caller**, so `JACK_REASONING_AGENT=on` armed nothing and every arm of the
/// recovery A/B collapsed to "agent off". The switch was readable but unread.
///
/// ## The shape
///
/// The window is built **always** (it is cheap: a provider handle, a matcher, a store handle, and
/// the resolved switches) and the gate is decided by the settings inside it. Arming it with the gate
/// off is still byte-identical, because [`jack_core::reasoning::ReasoningWindow::consult_recovery`]
/// returns before reading the store when the gate is off — so there is one code path here, not two
/// that could diverge.
///
/// The store is the durable [`jack_core::reasoning::LessonFileStore`] at the directory
/// [`resolve_lessons_root`] names — **not** unconditionally under the config home: a settings key or
/// `JACK_LESSONS_DIR` moves it, which is what lets a batch mount one directory into every trial. A
/// seed placed by hand or by an adapter at that path is what the run reads, and since #704 gap 2 the
/// run writes a startup line naming the resolved directory and the arm that chose it, so "which
/// directory did this run read" is answerable from the debug log instead of guessed from the
/// environment. A store that cannot be opened is not fatal: lessons are an optimisation, and a
/// session that refused to start because a lessons directory was unreadable would be a worse failure
/// than a session with no lessons.
pub(crate) fn reasoning_window(
    provider: Arc<dyn Provider>,
    model: impl Into<String>,
    config_home: &std::path::Path,
    surface: Option<&crate::sage::SageSurface>,
) -> Option<jack_core::reasoning::ReasoningWindow> {
    // #428: the reasoning window was one opaque step of up to 25.6 s median on a resumed session,
    // with its cost visible only as the gap between the step's start and end lines. These three
    // sub-steps attribute it: the gate/scope/lessons-root resolve (cheap), the node resolve, and
    // the store open (which is where the SAGE round trip lands). Reusing the same
    // `jack-startup-step` vocabulary so one grep still finds every startup step.
    let gate_step = std::time::Instant::now();
    crate::startup_overlap::log_step("reasoning-window-gate", "start", None);
    let settings = jack_core::reasoning::ReasoningSettings::from_env();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let scope = reasoning_scope(&cwd, config_home);
    let lessons = resolve_lessons_root(&cwd, config_home);
    // #704 gap 2: say WHERE this run reads before any decision does. Emitted here — the one seam
    // every driver reaches — and only when the debug sink is installed, so the line reports the
    // same value the store is opened with and an ordinary launch stays silent.
    log_lessons_root(&lessons);
    crate::startup_overlap::log_step("reasoning-window-gate", "end", Some(gate_step.elapsed()));
    // #397: the SAGE-backed store when this session has a live wire, the file store alone
    // otherwise. The file store stays the fallback and the offline mirror inside the node store,
    // so a session with no node (or a node that stops answering) reads exactly what it did before.
    //
    // #433: the reasoning gate is answered BEFORE the node is resolved or opened. A gate-off
    // session must make zero SAGE lesson requests — no pointer/generation reads and no
    // migrate_from_file upload — so the node is not even built when `settings.is_on()` is false.
    let node_step = std::time::Instant::now();
    crate::startup_overlap::log_step("reasoning-window-node", "start", None);
    let node: Option<Arc<dyn crate::lesson_store::LessonNode>> = if settings.is_on() {
        match surface {
            Some(surface) => crate::lesson_store::lesson_node_for(surface),
            None => crate::lesson_store::live_session_lesson_node(),
        }
    } else {
        None
    };
    crate::startup_overlap::log_step("reasoning-window-node", "end", Some(node_step.elapsed()));
    let store_step = std::time::Instant::now();
    crate::startup_overlap::log_step("reasoning-window-store", "start", None);
    let store: Arc<dyn jack_core::reasoning::LessonStorage> =
        crate::lesson_store::open_lesson_store(
            lessons.dir.clone(),
            node,
            &reasoning_scope(&cwd, config_home),
            settings.is_on(),
        );
    crate::startup_overlap::log_step("reasoning-window-store", "end", Some(store_step.elapsed()));
    let mut window = jack_core::reasoning::ReasoningWindow::new(
        provider,
        model,
        Box::new(jack_core::reasoning::TokenOverlap),
        store,
        scope,
        settings,
    );
    // #318 (fix E): the stop evidence, beside the lessons it is the retrospective half of. Armed only
    // with `stops`, because an install that never turns the rule on has not asked for the file — and
    // the path is the RESOLVED lessons directory, so a batch that mounts one sees its own evidence
    // rather than the config home's.
    if settings.stops {
        window.with_stop_evidence(lessons.dir.join(STOP_EVIDENCE_FILE));
    }
    Some(window)
}

/// #318: the stop evidence sidecar's file name inside the lessons directory.
///
/// Public because `vitals` resolves the same file for its arming row: a second literal there could
/// drift from the one the run actually writes.
pub(crate) const STOP_EVIDENCE_FILE: &str = "stop-evidence.jsonl";

/// Begin a `-p` turn: fire `SessionStart`, record the user prompt, then fire
/// `UserPromptSubmit`.
///
/// # The refusal case (#572 §5)
///
/// `Ok(Some(text))` means a `UserPromptSubmit` hook **refused the turn**: the caller must emit
/// `text` as the run's `result` with `num_turns: 0` and must NOT start the loop. That is the
/// spec's observable (`hook-kinds.md` §2: `num_turns: 0`, `result` = `Operation stopped by
/// hook[:
/// <reason>]`), and it is only reachable because this event is now **decided** rather than merely
/// emitted — a verdict nobody reads is not a refusal.
///
/// `Ok(None)` means proceed.
///
/// # Errors
///
/// The session write error, surfaced to the caller as its `error: session:` line.
fn begin_turn(
    session: Option<&mut Session>,
    hooks: &jack_core::hooks::SubagentHookSeam,
    permission_mode: Option<&str>,
    prompt: &str,
    plan: &SessionPlan,
) -> Result<Option<String>, String> {
    // The observed `source` is `"startup"` for a fresh session (fixture
    // `hooks/hook-payloads.json`). The resume/fork spellings are unobserved, so a resumed session
    // emits no `SessionStart` rather than inventing one (umbrella #256).
    if plan.resume_from.is_none() && !plan.fork {
        hooks.session_start("startup");
    }
    if let Some(session) = session {
        session
            .record_prompt(prompt)
            .map_err(|err| err.to_string())?;
    }
    let outcomes = hooks.user_prompt_submit(permission_mode, prompt);
    // #572 §5: read the verdict with the `prompt` kind's OWN reader. `interpret_control` is
    // command/http's vocabulary (`decision`/`permissionDecision`) and would never see this kind's
    // `ok:false`, so reusing it would ship a hook that looks implemented and never fires.
    Ok(jack_hooks::prompt::blocking_verdict(&outcomes))
}

/// Finish a `-p` turn: record its messages and last prompt, **then** fire `Stop`.
///
/// The order is load-bearing, not incidental: `Stop` carries `transcript_path`, and the
/// observation records the event at the end of a completed turn — the transcript the hook reads
/// must already contain the reply. The acceptance test asserts the file's contents at the emit
/// instant, so moving this call ahead of the recording fails it.
///
/// # Errors
///
/// The session write error, surfaced to the caller as its `error: session:` line.
fn finish_turn(
    session: Option<&mut Session>,
    hooks: &jack_core::hooks::SubagentHookSeam,
    permission_mode: Option<&str>,
    messages: &[Message],
    initial_len: usize,
    prompt: &str,
    last_assistant_message: &str,
) -> Result<(), String> {
    // #661: a START marker before the step, not only the `ms=` line after it. A run KILLED inside
    // this step leaves `session-write-start` with no matching `session-write`, which names the step
    // it died in instead of leaving the reader to infer it from an absence.
    jack_core::exit_stage::log_start("session-write-start");
    let session_start = Instant::now();
    // #661 item 5 (note 34806): every error return from this step closes the marker with its own
    // token before it leaves. A start marker with NO close is the shape a KILL leaves, so without
    // this a session write that failed in a handled way and a process that died inside the step
    // would read identically in the log.
    let mut write_error: Option<String> = None;
    if let Some(session) = session {
        for message in &messages[initial_len..] {
            if let Err(err) = session.record_message(message) {
                write_error = Some(err.to_string());
                break;
            }
        }
        if write_error.is_none() {
            write_error = session
                .record_last_prompt(prompt)
                .err()
                .map(|err| err.to_string());
        }
    }
    if let Some(err) = write_error {
        jack_core::exit_stage::log_failed("session-write", session_start);
        return Err(err);
    }
    // #661: `session-write`, then `stop-hook` — two stages of the exit path that were previously a
    // single unmeasured step. Both lines are written after their step returns; neither changes it.
    jack_core::exit_stage::log_exit("session-write", session_start);
    jack_core::exit_stage::log_start("stop-hook-start");
    let stop_hook_start = Instant::now();
    hooks.stop_turn(permission_mode, last_assistant_message);
    jack_core::exit_stage::log_exit("stop-hook", stop_hook_start);
    Ok(())
}

/// #329: why a `-p` run stopped before it finished. A stopped run produced NO answer, so it must
/// never fall through to the ordinary verdict, which judges only the final message and would let a
/// truncated turn read as success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// Ctrl-C. Exits 130 (128+SIGINT), the conventional code for a signal death.
    Sigint,
    /// #621: SIGTERM — what a harness timeout (`timeout`, a killed pane) actually sends. Exits 143
    /// (128+SIGTERM), symmetric with [`Stopped::Sigint`]'s 130. Before this, SIGTERM belonged to
    /// the `sage_node` watcher alone, which detached the node and RE-RAISED: the run never
    /// unwound, so the terminal `result` frame was never written and a timed-out trial reported
    /// nothing at all.
    Sigterm,
    /// The opt-in `--timeout` bound elapsed. Exits 1: a deadline is a failure, never an answer.
    Timeout,
}

/// #329: the `-p` driver's run-ends marker. A drop guard rather than a store at each return: the
/// driver has many exits (a refused session, a provider error, the schema gate, the ordinary end),
/// and the signal backstop must never force `process::exit` over a result the caller already has.
struct RunEnded(Arc<AtomicBool>);

impl Drop for RunEnded {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// #621: everything a signal thread needs to write the terminal `result` frame for a run it is
/// about to abandon, owned so it can outlive the driver's stack frame.
///
/// The two arms that end the process on a signal — [`spawn_peer_cleanup`] (the held session) and
/// [`run_turn`]'s bounded backstop — cannot borrow `&Prepared`: the first outlives `run_held`'s
/// borrow entirely, and the second is a detached task. Handing them this bundle is what lets both
/// reach [`emit_interrupted_result`], the ONE writer, instead of a second emitter that could drift.
///
/// `counters` is why [`jack_core::RunCounters`] exists: the tallies are read from the agent's own
/// storage through a shared handle, so the frame reports the numbers actually spent.
#[derive(Clone)]
pub(crate) struct StopFrame {
    session_id: String,
    format: String,
    started: Instant,
    counters: jack_core::RunCounters,
    seq: Arc<AtomicU64>,
    herdr_stream: Option<crate::herdr_launch::StreamPublisher>,
    /// #678: set once a COMPLETED turn has written its own terminal `result` frame.
    ///
    /// The frame now lands at the END OF EACH TURN, inside the settle — before the run parks on
    /// stdin (held) or on background work (`-p`). A harness that kills the process from that park
    /// would otherwise reach this signal arm and write a SECOND `result` for a turn that had
    /// already reported. That breaks "one result per turn" and, worse, lets a consumer that reads
    /// the LAST frame — the benchmark adapter does — score the answer the turn produced as a
    /// truncated stop.
    result_written: Arc<AtomicBool>,
}

impl StopFrame {
    /// Write the terminal `error`/`interrupted` frame and flush it.
    ///
    /// Called only on a path that is about to `process::exit`, so the flush inside [`emit_line`] is
    /// what makes the frame survive the exit — the process never reaches its ordinary epilogue.
    ///
    /// Every count is what the run had actually SPENT when the signal arrived: #669, the turn and
    /// usage figures come from the shared mirror the loop advances as it goes, because the loop's
    /// own locals die with the future this thread never awaits. A kill before the first completed
    /// call still reports `calls == 0` — the frame renders that as `null`, so "nothing measured"
    /// stays distinct from a measured zero. The frame says `subtype: "error"` /
    /// `stop_reason: "interrupted"` so a consumer can never read a truncated trial as a completed
    /// one.
    fn emit(&self) {
        if self.format != "stream-json" {
            return;
        }
        // #678 (ruling A, note 34987): a stop that lands after a COMPLETED turn already wrote its
        // result does NOT synthesize a second frame. The stream keeps the one honest frame carrying
        // the answer and the run-level counts, which is the frame a last-frame reader must score;
        // the kill is carried by the exit status (143/130) and this line.
        if self.result_written.load(Ordering::SeqCst) {
            jack_provider::debug::log(
                "result-frame: suppressed a stop frame; this turn already wrote its result",
            );
            return;
        }
        let mut seq = self.seq.load(Ordering::Relaxed);
        // #669: the turns and tokens this run had spent, read from the loop's own mirrored
        // storage rather than reported as a flat zero.
        let (num_turns, spent) = self.counters.turns_and_usage();
        emit_interrupted_result(
            &self.session_id,
            String::new(),
            num_turns,
            run_usage_of(spent),
            graph_counts_of(&self.counters),
            Some(language_guard_counter_of(&self.counters)),
            self.counters.malformed_tool_calls(),
            // #640 item 1: the signal thread holds the counter handle, so a run killed mid-trial
            // still reports what the seam had counted.
            self.counters.done_or_continue().to_value(),
            // #659: the handle CAN read the tally, so a killed run still reports whatever the gate
            // had already done. `None` as the outcome is the honest ending here: the process is
            // being ended from outside, so no verdict ever returned.
            Some(stop_gate_facts_of(&self.counters.stop_gate(), None)),
            // #663: and the verified bit says the same thing the gate block does — no verdict was
            // reachable, because the process is being ended from outside.
            "interrupted_from_outside",
            self.counters.api_ms(),
            self.started,
            "error",
            // #711 S2: from the handle, so a killed run still says whether the duty ever fired.
            memory_duty_counts_of(self.counters.memory_duty_counts()),
            // #711 S3: from the handle, so a killed run still says whether the stage ever fired.
            companion_steer_counts_of(
                self.counters.companion_steer_counts(),
                self.counters.companion_steer_waste_counts(),
            ),
            // #721 / #640: from the handle, so a killed run still says what the agent had asked.
            reasoning_directives_of(self.counters.reasoning_directive_counts()),
            &mut seq,
            self.herdr_stream.as_ref(),
        );
    }
}

/// #329: the exit code a STOPPED `-p` run owes, or `None` when it was not stopped from outside.
/// One place, so Ctrl-C keeps the conventional 130 and an elapsed bound is a plain failure — and
/// so neither can fall through to the ordinary verdict, which would judge a truncated turn's final
/// message and could let an empty truncation read as success.
fn stop_exit(stopped: Option<Stopped>, timeout: Option<u32>) -> Option<ExitCode> {
    match stopped? {
        Stopped::Sigint => {
            eprintln!("error: interrupted; the run was stopped before it finished");
            Some(ExitCode::from(130))
        }
        // #621: 143 = 128+SIGTERM — the conventional code for a signal death, symmetric with the
        // SIGINT arm above. The run was stopped from outside, so it produced no answer.
        Stopped::Sigterm => {
            eprintln!("error: terminated; the run was stopped before it finished");
            Some(ExitCode::from(143))
        }
        Stopped::Timeout => {
            eprintln!(
                "error: the run exceeded the --timeout bound of {} s",
                timeout.unwrap_or_default()
            );
            Some(ExitCode::from(1))
        }
    }
}

/// #329: how long a STOPPED `-p` run may spend unwinding before the process exits anyway.
///
/// Deliberately NOT `SIGNAL_TEARDOWN_DEADLINE` (which is `#[cfg(unix)]` and bounds the *peer* arm's
/// filesystem teardown): this one bounds the run's own return, so it must exist on every target —
/// the `--timeout` stop is not unix-only.
const STOP_TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// #604 stage 2: the session scratch directory to exclude **exactly** from the cwd snapshot.
///
/// This was a **seam** while stage 1 (`crates/jack-core/src/scratch.rs`) was unmerged: it answered
/// `None` rather than re-deriving the resolver's path here, because a second derivation that
/// disagreed with the first is exactly how a scratch tree ends up back in the candidate list.
///
/// Stage 1 has since landed on `main`, so the body is now the real answer and nothing else changed —
/// the exclusion was already plumbed through
/// [`jack_core::cwd_snapshot::SnapshotConfig::with_exclude_path`]. `None` still means "no scratch
/// tree for this session" (the flag was off, or no session resolved one), and the structural
/// `jack-`-prefixed rule in [`jack_core::cwd_snapshot::SnapshotConfig`] still carries the exclusion
/// in that case.
fn session_scratch_seam() -> Option<std::path::PathBuf> {
    jack_core::scratch::session_scratch()
}

/// #604 stage 2: one session's cwd observation — the walk config and the baseline taken with it.
///
/// The two are stored **together** because they are only valid together. The config captures the
/// temp root at session start; re-deriving it at the after-turn boundary would read an environment
/// stage 1 has already repointed (`JACK_SCRATCH_TMPDIR` sets `TMPDIR` to the session scratch dir),
/// so the after walk would compute a different temp root than the before walk and the structural
/// `jack-<uid>` exclusion would silently stop matching between the two walks of one session. One
/// config, one baseline, both walks.
struct CwdObservation {
    config: jack_core::cwd_snapshot::SnapshotConfig,
    baseline: jack_core::cwd_snapshot::Snapshot,
}

/// #604 stage 2: the walk config, built ONCE at session start.
///
/// Reading the temp root here rather than per walk is the same discipline stage 1's resolver
/// applies, for the reason [`CwdObservation`] states.
///
/// Exclusions, in the order the walk considers them:
///
/// - `.git` and `.jack` at any depth — version-control internals and Jack's own worktree directory
///   (all worktrees are created under `.jack/wt/`, so a nested one is Jack's too). Reporting either
///   would be a false positive on every turn;
/// - every `jack-`-prefixed **child of the temp root**, the structural shape of stage 1's
///   `<temp root>/jack-<uid>/<project-slug>/<session>/` tree. A name rule, not a resolver: it
///   hardcodes no uid, slug or session id, so it cannot disagree with the resolver's layout and it
///   still works in a build that does not carry stage 1;
/// - the session scratch directory **exactly**, once [`session_scratch_seam`] can answer. This is
///   the belt to the structural rule's braces — a tool handed `TMPDIR` may well have pointed a
///   write at it, and those files are plumbing, not the session's artefacts.
fn cwd_snapshot_config() -> jack_core::cwd_snapshot::SnapshotConfig {
    let config = jack_core::cwd_snapshot::SnapshotConfig::from_process();
    if let Some(scratch) = session_scratch_seam() {
        config.with_exclude_path(scratch)
    } else {
        config
    }
}

/// #604 stage 2: take the cwd baseline the after-turn diff is taken against, at `SessionStart`.
///
/// Returns `None` when the observation is off (the default) **or** when the walk fails. Both mean
/// the same thing downstream — nothing to diff against, so no candidates and no line — and keeping
/// them the same is the fail-open policy: this is a diagnostic, a cwd that cannot be read must
/// never fail a session, and the ruling's own mechanic is that a false move is a failure.
fn cwd_observation_at_session_start(cwd: &std::path::Path) -> Option<CwdObservation> {
    if !jack_core::cwd_snapshot::CwdSnapshotSetting::from_process().is_on() {
        return None;
    }
    let config = cwd_snapshot_config();
    match jack_core::cwd_snapshot::Snapshot::walk(cwd, &config) {
        Ok(baseline) => Some(CwdObservation { config, baseline }),
        Err(err) => {
            jack_provider::debug::log(&format!(
                "cwd snapshot: the session-start walk of {} failed ({err}); \
                 no candidates for this session",
                cwd.display()
            ));
            None
        }
    }
}

/// #604 stage 2: the after-turn observation. Diffs the cwd against the session-start baseline and
/// returns the one line to show, if any.
///
/// The line has the SHAPE the operator's ruling names for the acting step (`moved 301 intermediate
/// files -> <scratch>`) with no move in it: a count and a pointer to `--debug`, never a path list
/// on every turn. `None` on a quiet turn, so a session that created nothing says nothing.
///
/// Full paths go to `--debug` through [`jack_core::cwd_snapshot::observe_after_turn`], which also
/// owns the fail-open degrade to "no candidates".
fn cwd_changes_after_turn(
    observation: Option<&CwdObservation>,
    cwd: &std::path::Path,
) -> Option<jack_core::cwd_snapshot::Changes> {
    let observation = observation?;
    let changes = jack_core::cwd_snapshot::observe_after_turn(
        &observation.baseline,
        cwd,
        &observation.config,
    );
    // No candidates means no line AND no list for stage 3 to judge — the caller reads the `None`.
    if changes.is_empty() {
        return None;
    }
    Some(changes)
}

/// #604 stage 3: the after-turn ACTING half — judge the candidates and move the non-deliverables
/// into the session scratch directory. Returns the one line to show, if anything moved.
///
/// **Off by default, and `None` here is the proof:** the transport is `None` unless
/// `JACK_CWD_JUDGE` was truthy at session start, so an ordinary session returns on the first line
/// without a judge call and without touching the filesystem.
///
/// Runs on `spawn_blocking` because the live Hunch transport `block_on`s its own runtime, which
/// panics inside the session's async runtime (see `jack_dynmem::thread_judge`'s arming notes). The
/// candidate list is the stage-2 diff — this function never re-walks and never re-excludes.
async fn cwd_move_after_turn(
    judge: Option<Arc<dyn jack_dynmem::JudgeTransport>>,
    request: String,
    cwd: PathBuf,
    candidates: Vec<PathBuf>,
) -> Option<String> {
    // The flag: no transport, no judge call, no move.
    let judge = judge?;
    if candidates.is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        // Resolved INSIDE the blocking call, so the stage-1 root is read on this thread and not
        // carried across the boundary; `None` (stage 1 off, or no session started) means no move.
        let scratch = jack_core::scratch::session_scratch();
        let report = jack_core::cwd_deliverable::run(
            jack_core::cwd_deliverable::CwdJudgeSetting::On,
            judge.as_ref(),
            &request,
            &cwd,
            scratch.as_deref(),
            &candidates,
            jack_core::cwd_deliverable::JUDGE_TIMEOUT_MS,
        );
        scratch
            .as_deref()
            .and_then(|scratch| report.notice_line(scratch))
    })
    .await
    .ok()
    .flatten()
}

/// #672 F1: the POSITIVE `Operator` origin latch an operator-driven turn installs for its duration.
///
/// Every entry point that starts an ORDINARY operator turn (the `-p` one-shot, the held
/// `--input-format stream-json` session, the interactive TUI's per-turn driver and the
/// single-tool surfaces) calls this so that "no origin scope installed at all" only ever happens
/// on a path we forgot. `Agent::enter_tool_origin_scope` installs the same latch per tool call,
/// which is what a tool evaluation inside a turn actually reads; this entry-point latch also
/// covers an evaluation that runs outside that per-call scope (a `--check-permission` decision,
/// an intercept seam, a background permission check) and makes the origin explicit from the
/// first instruction of the turn.
///
/// It never weakens an untrusted turn: `peer_origin::enter` refuses to clear an enclosing
/// untrusted scope (#469), and a tool call whose turn carries an untrusted origin replaces this
/// latch with its own untrusted scope for the duration of the call.
pub(crate) fn operator_turn_scope() -> jack_perm::peer_origin::Scope {
    jack_perm::peer_origin::enter(
        jack_perm::peer_origin::TurnOrigin::Operator,
        jack_perm::peer_origin::UntrustedText::default(),
    )
}

/// Run one turn against the live gateway, printing its transcript.
///
/// When `launch.mcp_config` is given (`--mcp-config`), its `mcpServers` are connected (stdio, #55)
/// and their tools are advertised to the model and dispatched through the same loop as built-ins.
///
/// The `launch.plan` decides the session: a new transcript, an in-place `--resume`, or a
/// `--fork-session` copy. On resume the prior messages are loaded and sent as context, so the model
/// continues the same conversation; each record is `fsync`ed as it is written, so the transcript
/// survives an abrupt process death (spec `docs/spec/session/session-store.md`; issue #65/#69).
pub async fn run_turn(prompt: &str, format: &str, launch: Launch<'_>) -> ExitCode {
    let Launch {
        model,
        mcp_config,
        strict_mcp_config,
        system,
        system_append,
        plan,
        permission_mode,
        skip_permissions,
        add_dir,
        add_write_dir,
        allowed_tools,
        disallowed_tools,
        json_schema,
        trust,
        effort,
        provider,
        fallback_model,
        resident_stats,
        max_turns,
        timeout,
        plugin_dirs,
        herdr,
        herdr_stream,
        ..
    } = launch;
    // #708 layer 2: the local-only startup pass, same as the interactive host's. It prints at
    // most one line per process, so a driver reaching two startup paths cannot repeat it.
    crate::vitals::print_startup_line();

    let mut prep = match prepare(
        model,
        mcp_config,
        strict_mcp_config,
        plan,
        permission_mode,
        skip_permissions,
        add_dir,
        add_write_dir,
        system,
        system_append,
        allowed_tools,
        disallowed_tools,
        trust,
        effort,
        provider,
        fallback_model,
        resident_stats,
        max_turns,
        timeout,
        plugin_dirs,
        // `-p` keeps no held loop to answer on, so it has no inbound queue and no viewer.
        None,
    )
    .await
    {
        Ok(prep) => prep,
        Err(code) => return code,
    };

    let history = match prep.session.as_ref() {
        Some(session) => match session.history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };

    let mut messages = history;
    // #610 Stage 1 (RFC #609 §2/§5): recover the plan from the persisted graph. A resumed session
    // gets its TODO list back as a meta turn, so the task continues from the graph on disk rather
    // than from the dead process's context. Guarded on the history already holding the note, so a
    // history that was resumed once does not accumulate a copy per resume; an absent/short journal
    // yields nothing, leaving a fresh session byte-identical.
    restore_todos_from_graph(&mut messages, prep.graph_path.as_deref());
    // #611 Stage 2: anchor the root goal to this run's task prompt. Must precede the `TodoWrite`
    // write-through — that is what makes the subtask `spawns` edges legal — and must precede the
    // first turn, so the very first loop iteration already sees a frontier.
    seed_planner_goal(prep.graph_path.as_deref(), prompt);
    // #304: the `Agent` description is a static pointer; the per-machine agent-type list arrives
    // here, once per session, as a meta `<system-reminder>` turn — so the tool schemas stay
    // cache-stable and a different agent set changes only this reminder. #388d: the `--plugin-dir`
    // agents are advertised in the SAME reminder, by their plugin-qualified names.
    //
    // #762 item 3: the reminder is capped like the skill catalogue, from the session's own layers
    // and env. Under the cap the bytes are unchanged; over it the tail moves behind `find_agents`.
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    let agents_cap = crate::catalog::agents_inline_cap(&jack_config::SettingsLayers::resolve(
        &prep.cwd,
        &prep.config_home,
    ));
    jack_core::ensure_agent_types_reminder_with_capped(&mut messages, &plugin_agents, agents_cap);
    // #680 fix 2: with `JACK_MISSING_TOOL_HINT` on, tell the session ONCE which of a fixed list of
    // commonly reached-for tools this environment has. Off (the default) this returns without
    // probing, so the session start is byte-identical to the pre-#680 path.
    jack_core::tool_inventory::ensure_tool_inventory(&mut messages, &prep.cwd);
    // #332 phase 2: a prompt ABOUT JACK gets the matching self-map rows ahead of it, so the first
    // answer is read off the artifact rather than recalled. Best-effort (`Err` means only a broken
    // embedded artifact, which `self_map` itself reports) and pushed BEFORE the ask below.
    if let Ok(map) = crate::self_map_tool::embedded_map() {
        crate::self_knowledge::inject(&mut messages, prompt, map);
    }
    // #299 part C: the same once-a-day update check the interactive host runs. This driver has no
    // footer, so the answer goes to stderr at exit instead. Spawned HERE, not at the end, so the
    // network time overlaps the turn; the receiver is read once on the way out and never awaited,
    // so a check still in flight simply says nothing rather than holding the exit.
    let update_rx = {
        let layers = jack_config::SettingsLayers::resolve(&prep.cwd, &prep.config_home);
        crate::update::check_enabled_from(&layers)
            .then(crate::update::spawn_background_check_channel)
            .flatten()
    };
    messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: prompt.to_string(),
        }],
        is_meta: false,
        origin: Origin::Operator,
    });
    // #592: arm the deliverable check with THIS run's task statement. #822 made it unconditional
    // (the switch is gone): the axis (E) stop-gate arm is the real enforcement and it must always
    // have the statement.
    //
    // It has to be armed here rather than in `prepare`: the agent is assembled there, but the task
    // statement only exists in this driver, and the check must be extracted from the prompt the user
    // actually wrote — not re-derived later from the transcript.
    prep.agent.seed_deliverable_check(prompt);
    // #805: arm the evidence tag when its OWN switch is on. Same seam and the same opt-in rule as
    // the #592 arm above: unset means off, so an ordinary launch reaches the accept site as it was.
    if jack_core::evidence_tag::EvidenceTagSetting::from_process().is_on() {
        prep.agent.set_evidence_tag(true);
    }
    let initial_len = messages.len();

    // The payload's `permission_mode` is the EFFECTIVE mode when known: `--no-guardrails`
    // resolves to bypass, otherwise the value as given. Unknown mode omits the field.
    let hook_permission_mode = if skip_permissions {
        Some("bypassPermissions".to_owned())
    } else {
        permission_mode.map(str::to_owned)
    };
    let refusal = match begin_turn(
        prep.session.as_mut(),
        &prep.hooks,
        hook_permission_mode.as_deref(),
        prompt,
        plan,
    ) {
        Ok(refusal) => refusal,
        Err(err) => {
            eprintln!("error: session: {err}");
            return ExitCode::from(1);
        }
    };
    // #572 §5: a `UserPromptSubmit` hook refused the turn. The loop must NOT run — the observed
    // contract is `num_turns: 0` with the verdict as this run's `result` — so the refusal IS the
    // answer, emitted here rather than dressed up as a turn that ran and produced nothing.
    if let Some(text) = refusal {
        emit_hook_refusal(
            &prep,
            format,
            hook_permission_mode.as_deref().unwrap_or("default"),
            &text,
            herdr_stream,
        );
        eprintln!("error: {text}");
        return ExitCode::from(1);
    }
    // #604 stage 2: the cwd baseline, taken right after `SessionStart` fired and BEFORE the model
    // gets a chance to write anything. Deliberately positioned here and not in `prepare`: the
    // snapshot describes the session's cwd at its start, and `prepare` builds the agent before the
    // session-start hook fires. `None` when the observation is off (the default) or the walk fails.
    let cwd_observation = cwd_observation_at_session_start(&prep.cwd);
    prep.cwd_observation = cwd_observation;

    // #298: a resume of THIS id inherits the watches its dead run was holding. Positioned here for
    // the same reason as the baseline above — `SessionStart` has fired, and the model has not run
    // — and gated on the resume, so a fresh session stays byte-identical: it has no record of its
    // own and must inherit nothing.
    //
    // The block is a judgement call handed to the model, not a plan: code re-arms only what the
    // record's `read_only` says is free to run twice and lists the rest, because re-running a
    // build, deploy or push can duplicate work or push somebody else's commit again. The notice
    // goes out first so the counts are visible whether or not the model acts on any of them.
    if plan.resume_from.is_some() && prep.session.is_some() {
        let (outcome, block) = crate::watch_restore::restore(&crate::watch_restore::Restore {
            config_home: &prep.config_home,
            cwd: &prep.cwd,
            session_id: &prep.session_id,
            monitors: Some(Arc::clone(&prep.monitor_watches)),
            jobs: prep.shell_jobs.get().cloned(),
        })
        .await;
        if let Some(block) = block {
            eprintln!("{}", outcome.notice());
            messages.push(crate::watch_restore::message(&block));
        }
    }

    // #690: open the turn on the SAGE surface, which clears the dedupe memo — no recall answer
    // bought by a previous turn may be served to this one.
    prep.sage.begin_turn();
    // #232: open the user turn before the tools run (so each edit snapshots against it) and close
    // it after, scanning for changes made outside the edit tools.
    let history_turn = prep.history.as_ref().map(|h| h.begin_turn());
    // #256 slice 3: fire `PreToolUse` / `PostToolUse` from the loop's dispatch seam. The observer
    // is armed for this turn only; without it the two event names never leave the binary even
    // when a settings file configures them.
    // #711 S1: owned so the companion tap can layer UNDER it (innermost) and still be handed to
    // the tee as a `&dyn` — the one ordering that needs no second 30-method forwarding shim.
    let hook_observer = std::sync::Arc::new(
        jack_core::hooks::HookTurnObserver::new(prep.hooks.clone(), hook_permission_mode.clone())
            // #74: the class a `SendMessage` target carries, so a project hook can refuse an
            // `uncleared` peer. Resolved ONCE here, as the #749 listing is, so a hook never reads
            // ambient socket state mid-turn. Jack adds no rule — the project's hook does.
            .with_clearance(crate::peer_locations::clearance_resolver(
                crate::peer_locations::peer_locations(),
            )),
    );
    // #711 S1: the companion's observation bus, armed once per process by the switch. With it off
    // `armed_bus()` is one `OnceLock` load and no tap is built, so the chain is the pre-#711 one.
    let companion_tap: Option<jack_core::companion::CompanionTap> =
        jack_core::companion::armed_bus().map(|bus| {
            jack_core::companion::CompanionTap::new(
                bus,
                jack_core::companion::AgentId::turn(),
                std::sync::Arc::clone(&hook_observer)
                    as std::sync::Arc<dyn jack_core::TurnObserver>,
            )
        });
    let base_observer: &dyn jack_core::TurnObserver = match companion_tap.as_ref() {
        Some(tap) => tap,
        None => &*hook_observer,
    };
    // #878: the `SessionStart` / `UserPromptSubmit` half of §8.2. Their hooks have already fired by
    // now (both inside `begin_turn`), so any `additionalContext` they queued is drained here into
    // the opening context, BEFORE the model's first call. Each line is its own meta message, so
    // hook-supplied context is never mistaken for the operator's own words.
    messages.extend(
        hook_observer
            .take_context()
            .into_iter()
            .map(|text| Message {
                role: Role::User,
                // #377: the model sees a visible provenance frame, not raw text.
                content: vec![ContentBlock::Text {
                    text: jack_core::hooks::hook_context_frame(&text),
                }],
                is_meta: true,
                origin: Origin::Harness,
            }),
    );
    // #529: the plain `-p` stream-json path emits the SAME frame group the held session does, so it
    // owns the same monotonic event ids and measures the model turn once, around the loop.
    let mut frame_seq: u64 = 0;
    let started = Instant::now();

    // #605: for `stream-json`, the `system`/`init` preamble and every per-event frame are written
    // BEFORE this run's turn loop returns, each flushed as it is produced. A harness that kills the
    // trial at its timeout now keeps the session header and the tool calls it got through, instead
    // of a log holding nothing but startup warnings.
    //
    // The seq is shared with `emit_result` (which still owns the terminal frame) so event ids stay
    // monotonic across both emitters.
    let stream_seq = Arc::new(AtomicU64::new(0));
    let stream_observer = if format == "stream-json" {
        let mut init = build_init(&prep, hook_permission_mode.as_deref().unwrap_or("default"));
        init.uuid = next_event_id(&mut frame_seq);
        stream_seq.store(frame_seq, Ordering::Relaxed);
        if let Ok(line) = stream_json::system_init(&init) {
            emit_line(&line);
            publish(&line, herdr_stream);
        }
        Some(StreamJsonObserver::new(
            stream_seq.clone(),
            prep.session_id.clone(),
            prep.model.clone(),
            herdr_stream.cloned(),
        ))
    } else {
        None
    };
    // #531: report `working` for this run and `idle` when the guard drops on ANY return path.
    let _herdr_turn = herdr.map(|state| state.turn());

    // #329: Ctrl-C and the opt-in `--timeout` are ONE cancellation path, and a plain `-p` run now
    // owns it. Before this, `-p` had no owner of its own: the process-wide `sage_node` watcher
    // caught SIGINT, detached only the node and RE-RAISED, so the process died OF the signal and the
    // code after `runtime.block_on` — where #396 kills background shell process groups — never ran.
    // A hung run therefore left its children behind and could never report a plain failure. This arm
    // trips a token the loop ALREADY polls, so the run RETURNS and main's ordinary epilogue tears
    // down; the bounded backstop below still ends a process whose transport never returns.
    let cancel = jack_core::CancelToken::new();
    let stopped: Arc<OnceLock<Stopped>> = Arc::new(OnceLock::new());
    // Set on EVERY return path by the drop guard below, so the signal backstop can never force an
    // exit over a result the caller already holds.
    let finished = Arc::new(AtomicBool::new(false));
    let _run_ended = RunEnded(finished.clone());
    // #678: set once a COMPLETED turn has written its own terminal `result` frame. This driver now
    // emits one frame per finished turn, INSIDE the relay loop and before the park, so a stop that
    // lands while parked arrives with a frame already on the wire. The signal arms below consult it
    // and stay silent rather than writing a second result for a turn that already reported. Declared
    // here, above the backstop, because the backstop's `StopFrame` captures it.
    let result_written = Arc::new(AtomicBool::new(false));

    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigint) = signal(SignalKind::interrupt()) {
            // Stand the watcher down for SIGINT. Without this handoff BOTH owners act (tokio's
            // registration CHAINS to the recorded-signal handler) and the loser of that race
            // decides the exit status — the `held_sigint_329` flake, in this path.
            //
            // #621 changed what the next comment can claim: SIGTERM used to stay with the watcher
            // here. It now has its own arm below, for the same reason SIGINT does, so a `timeout`
            // or a killed pane RETURNS through this driver and reports its counts instead of dying
            // of the signal. SIGHUP alone still stays with the watcher.
            //
            // This handoff is PERMANENT for the process, so the listener below must live for the
            // WHOLE run (the relay loop included): aborting it after the first turn would leave
            // SIGINT with no owner at all — the watcher stood down and nothing listening.
            crate::sage_node::yield_sigint_to_print_driver();
            let cancel = cancel.clone();
            let stopped = stopped.clone();
            let finished = finished.clone();
            tokio::spawn(async move {
                let _ = sigint.recv().await;
                let _ = stopped.set(Stopped::Sigint);
                cancel.cancel();
                // A SECOND Ctrl-C is the operator insisting. The graceful path is to let the run
                // return; a wedged transport cannot, and waiting out the backstop is not what
                // someone pressing Ctrl-C twice wants. Guarded by `finished` so a stray signal
                // during the post-run epilogue cannot turn a successful run into an exit 130.
                if sigint.recv().await.is_some() && !finished.load(Ordering::SeqCst) {
                    let _ = tokio::task::spawn_blocking(jack_tools::kill_live_children).await;
                    let _ = tokio::task::spawn_blocking(crate::sage_node::detach_on_exit).await;
                    std::process::exit(130);
                }
            });
        }
        // #621: SIGTERM — the signal a harness TIMEOUT actually sends. Same handoff, same single
        // cancellation path, same bounded backstop as Ctrl-C above; only the exit code (143) and
        // the `Stopped` variant differ.
        //
        // Before this arm, SIGTERM belonged to the `sage_node` watcher alone: it detached the node
        // and RE-RAISED, so the turn loop never unwound and the terminal `result` frame was never
        // written. Half the trials in the planner-only A/B are timeouts, so half the arm reported
        // no `graph_counts` at all — the number was absent, not zero. Handing the signal to this
        // driver lets the run RETURN, which is what re-enables the frame (#605's flush then does
        // the rest).
        //
        // Deliberately no second-signal escalation here: a harness sends one SIGTERM and then
        // escalates to SIGKILL itself, which is uncatchable. A wedged transport is covered by the
        // shared 5 s backstop below, which exits non-zero rather than hanging.
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            // Stand the watcher down BEFORE the socket/run can outlive this registration — the
            // same "registered and handed over cannot drift apart" rule the SIGINT arm follows.
            crate::sage_node::yield_sigterm_to_print_driver();
            let cancel = cancel.clone();
            let stopped = stopped.clone();
            tokio::spawn(async move {
                let _ = sigterm.recv().await;
                let _ = stopped.set(Stopped::Sigterm);
                cancel.cancel();
            });
        }
    }

    // #329: the OPT-IN bound. Absent (the shipped default) nothing is armed, so R5 — "Ctrl-C is the
    // operator's escape" — and every existing invocation keep today's behaviour exactly. Set, it
    // trips the SAME token, so there is one cancellation path, not two.
    if let Some(secs) = timeout {
        let cancel = cancel.clone();
        let stopped = stopped.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(u64::from(secs))).await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = stopped.set(Stopped::Timeout);
            cancel.cancel();
        });
    }

    // #329: the BOUNDED backstop, shared by both stops. It exists only for a transport that never
    // reaches a boundary — where `run_with_cancel` polls the token before each model/tool call and
    // the wire polls it while waiting for headers — and the bound is what stops Ctrl-C (or a
    // `--timeout`) from becoming the hang this ticket is about. Without it a wedged socket would
    // hold the process forever and no stop would ever be reported.
    {
        let cancel = cancel.clone();
        let stopped = stopped.clone();
        let finished = finished.clone();
        // #621: the frame this arm owes, built BEFORE the move so the bundle is owned by the task.
        let stop_frame = StopFrame {
            session_id: prep.session_id.clone(),
            format: format.to_string(),
            started,
            counters: prep.agent.run_counters(),
            seq: stream_seq.clone(),
            herdr_stream: herdr_stream.cloned(),
            result_written: result_written.clone(),
        };
        tokio::spawn(async move {
            cancel.cancelled().await;
            tokio::time::sleep(STOP_TEARDOWN_DEADLINE).await;
            if finished.load(Ordering::SeqCst) {
                return;
            }
            // The run never returned: tear down here, because nothing else will. `main`'s epilogue
            // (which kills the shell groups, #396) is past a `block_on` this process never leaves.
            // Name the stop first — an exit code alone leaves a driven caller guessing which of the
            // two stops fired.
            //
            // #621: this arm DOES write the terminal frame now. Reaching here means the transport
            // never reached a cancellation boundary, so no `RunResult` exists — `num_turns` is 0 and
            // `usage` is zero, which is the honest measurement of what the run got through rather
            // than a guess. The frame says `error`/`interrupted`, so a consumer can never read this
            // truncated trial as a completed one. Writing it is the whole point: before, a wedged
            // transport produced an exit code and a stderr line, and the trial's log ended with
            // whatever the stream observer had managed — no `result`, therefore no `graph_counts`.
            stop_frame.emit();
            let code = match stopped.get().copied() {
                Some(Stopped::Sigint) => {
                    eprintln!("error: interrupted; the run did not stop within {STOP_TEARDOWN_DEADLINE:?}");
                    130
                }
                Some(Stopped::Sigterm) => {
                    eprintln!(
                        "error: terminated; the run did not stop within {STOP_TEARDOWN_DEADLINE:?}"
                    );
                    143
                }
                _ => {
                    eprintln!("error: the run exceeded the --timeout bound and did not stop within {STOP_TEARDOWN_DEADLINE:?}");
                    1
                }
            };
            // `kill_live_children` is `#[cfg(unix)]` (it signals process GROUPS); a non-unix build
            // has none to kill but still owes the node teardown, which is unconditional.
            #[cfg(unix)]
            let _ = tokio::task::spawn_blocking(jack_tools::kill_live_children).await;
            let _ = tokio::task::spawn_blocking(crate::sage_node::detach_on_exit).await;
            // #166: `process::exit` runs NO destructors, so a `Screen` guard in an interactive
            // session never gets its `Drop` and the operator's shell is handed back every mode the
            // session took — measured: the shell then reads the next paste's framing literally
            // (`zsh: bad pattern: [200~cd`), and only `reset` clears it.
            //
            // `restore_line_settings` is the one shared restorer the signal, panic and `Drop` paths
            // already use, and it is at-most-once (`SCREEN_TAKEN` is swapped), so calling it here
            // is a no-op for a session whose handler already ran, and the whole fix for any that
            // reached this arm some other way. A `-p` run took no modes, so it writes nothing.
            #[cfg(feature = "tui")]
            crate::interactive::restore_line_settings(crate::interactive::RestoreCaller::ExitPath);
            std::process::exit(code);
        });
    }

    // #605: `stream-json` runs through the streaming emitter layered over the hook adapter, so
    // frames appear while the turn runs. Every other format keeps the hook observer alone.
    let tee_observer = stream_observer.as_ref().map(|stream| TeeObserver {
        stream,
        inner: base_observer,
    });
    let observer: &dyn jack_core::TurnObserver = match tee_observer.as_ref() {
        Some(tee) => tee,
        None => base_observer,
    };
    jack_core::exit_stage::log_start("run-with-return-start");
    let run_with_start = Instant::now();
    let run_result = prep
        .agent
        .run_with_cancel(messages, Some(observer), Some(cancel.clone()))
        .await;
    // #661: the first exit stage. Written after the call returns, so it observes and never decides.
    jack_core::exit_stage::log_exit("run-with-return", run_with_start);

    // #329: a run that was stopped from outside did NOT produce an answer, so it must not fall
    // through to the ordinary verdict — which judges only the FINAL MESSAGE and would let a
    // truncated turn read as success.
    //
    // #621: and it must still REPORT. `stop_exit` returns before `emit_result`, so without the
    // emit below a harness timeout received no terminal frame at all — the counts were not zero,
    // they were absent. The loop did return here, so its tallies are real and are what we write.
    if let Some(code) = stop_exit(stopped.get().copied(), timeout) {
        emit_stopped_result(
            &prep,
            run_result.as_ref().ok(),
            started,
            "error",
            format,
            &stream_seq,
            herdr_stream,
        );
        return code;
    }

    match run_result {
        Ok(result) => {
            // #232: persist the turn BEFORE the file-history scan. The external scan runs a
            // synchronous `git` subprocess; keeping it off the session-write path means a slow or
            // stalled scan can never prevent the reply from being recorded (a --continue/--resume
            // would then reload the prompt but lose the reply). The scan stays best-effort.
            // #520: stamp the assistant rows with the model the provider reported for this turn.
            if let Some(session) = prep.session.as_mut() {
                session.set_effective_model(result.last_turn.model.as_deref());
                // #722: and with the turn's own stop word, so a blank or truncated reply is
                // diagnosable from the transcript alone.
                session.set_turn_stop_reason(Some(result.last_turn.stop_word()));
            }
            if let Err(err) = finish_turn(
                prep.session.as_mut(),
                &prep.hooks,
                hook_permission_mode.as_deref(),
                &result.messages,
                initial_len,
                prompt,
                &final_text(&result.messages),
            ) {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
            // #695 part B: tell the node what became of each choice this run RESOLVED.
            //
            // Here rather than at the choice itself because `progressed` is not known until the
            // calls after the steer have run: the witness is folded from what happened next, so
            // only a finished run can say whether an attempt advanced. Best-effort and gated on
            // `JACK_SAGE_OUTCOME_RANKING` (default OFF) — with the arm off this is one env read and
            // nothing else, so the shipped default stays byte-identical.
            if let Some(path) = prep.graph_path.as_deref() {
                let tally = crate::outcome_wiring::report_resolved_choices(
                    path,
                    &prep.sage,
                    &prep.config_home,
                );
                if tally.attempted() > 0 || tally.skipped_no_memory_id > 0 {
                    jack_provider::debug::log(&format!("#695: {}", tally.summary_line()));
                }
            }
            // #604 stage 2: the after-turn observation, immediately after `Stop` fired — the turn's
            // messages are recorded and the files are written, so the diff describes a completed
            // turn. OBSERVATION ONLY: one line, no path list, nothing moved. A quiet turn prints
            // nothing, and a walk that fails degrades to "no candidates" inside
            // `observe_after_turn` rather than failing this turn.
            //
            // The baseline is the SESSION-START snapshot and is deliberately not advanced per turn:
            // the ruling asks for one snapshot at session start and a listing after each turn, and
            // a cumulative list is the candidate set the later stages actually want — the judge
            // classifies each path once, and the move step acts on the union of what the session
            // created rather than on whichever files happened to change in the last turn.
            //
            // #604 stage 3 consumes the SAME `Changes` this call returns: the line and the
            // candidate list come from one diff, so the judge can never classify a path the stage-2
            // exclusions were supposed to hide, and a turn that reports nothing has nothing to move.
            let cwd_changes = cwd_changes_after_turn(prep.cwd_observation.as_ref(), &prep.cwd);
            if let Some(changes) = cwd_changes.as_ref() {
                if let Some(line) = changes.notice_line() {
                    eprintln!("{line}");
                }
            }
            // #604 stage 3: the ACTING half. `prep.cwd_judge` is `None` unless `JACK_CWD_JUDGE` was
            // truthy at session start, so an ordinary session returns here immediately — no judge
            // call, no filesystem touch, no line.
            if let Some(line) = cwd_move_after_turn(
                prep.cwd_judge.clone(),
                prompt.to_string(),
                prep.cwd.clone(),
                cwd_changes
                    .map(|changes| changes.paths().to_vec())
                    .unwrap_or_default(),
            )
            .await
            {
                eprintln!("{line}");
            }
            if let (Some(h), Some(turn)) = (prep.history.as_ref(), history_turn) {
                if let Err(err) = h.end_turn(turn) {
                    eprintln!("error: file-history: {err}");
                }
                // A file changed outside the edit tools is not in the tracked set `end_turn`
                // scans; flag the working tree's changes too so `/rewind` warns.
                // #661: `git-scan` — `external_changes` runs two `git` subprocesses with NO
                // timeout of their own, so this is the second unbounded step on the exit path
                // (`crate::git::external_changes`). Observed after the fact only.
                jack_core::exit_stage::log_start("git-scan-start");
                let git_scan_start = Instant::now();
                let external = crate::git::external_changes(&prep.cwd);
                jack_core::exit_stage::log_exit("git-scan", git_scan_start);
                if let Err(err) = h.note_external(turn, external) {
                    eprintln!("error: file-history: {err}");
                }
            }
            // #306 S1 (headless half): a background child can outlive the turn that dispatched it.
            // The process must not exit while a child is still running or a finished report is
            // still pending — otherwise the child dies with the runtime and its report is lost.
            // Each relay is an ORDINARY turn: the same `run_with` path, the same fold (which injects
            // the report as a meta user message) and the same report-back gate. No default timeout
            // (R5): Ctrl-C is the operator's escape. The FIRST answer is not printed when a relay
            // follows, so `-p` still ends with one answer — the final one, which names the outcome.
            let mut result = result;
            let mut messages = result.messages.clone();
            // #468: the lead's own file inbox. A worker's `SendMessage {to: "team-lead"}` appends
            // here; draining it before the run is declared over is what stops a headless lead from
            // exiting with unread messages.
            let team_inbox = jack_core::TeamInbox::new(prep.config_home.clone());
            // #678: the RUN-level totals, seeded from the asked turn's own run (the #669 mirror
            // still holds it: nothing has run since). Each relay turn's spend is added below, so
            // the frames report what the whole run cost rather than whichever turn wrote last.
            let (mut run_turns, mut run_usage) = prep.agent.run_counters().turns_and_usage();
            // #678: whether the turn currently in `result` still owes its terminal frame. It starts
            // owed (the asked turn has completed) and is owed again after every relay. A BOOL, not
            // an emit at the top of the loop: the park arm below `continue`s when a report wakes it,
            // and an unconditional top-of-loop emit would write a SECOND frame for the turn that
            // already reported — the duplicate the ruling forbids.
            let mut needs_frame = true;
            // #699 note 3 follow-up: the instant the answer turn now in `result` completed, which
            // is what the `-p` settle bound is measured from. Stamped where `needs_frame` is
            // cleared (a completed turn) and read in the park, so the deadline survives the park's
            // per-wake re-entry instead of being restarted on every chatty-child tick.
            let mut settle_clock = std::time::Instant::now();
            loop {
                if needs_frame {
                    // #678 (ruling A, note 34987): a turn that COMPLETED writes its terminal frame
                    // HERE — before the break/park below can hold the process. A harness that kills
                    // a parked run therefore still captures the answer and its usage; before this
                    // the frame waited until the park ended, so that window held nothing.
                    //
                    // Writing one frame per completed turn is also what keeps a relay's answer in
                    // the stream: the last frame written is the relay's, so `-p` still ends with one
                    // answer — the final one, which names the outcome.
                    //
                    // The counts come from the run-level pair, NOT from `result` — `result` is
                    // REPLACED by each relay, so reading the counts off it would report the last
                    // relay's spend as the whole run's.
                    //
                    // `stream-json` only: `text`/`json` have no frame vocabulary, and their single
                    // answer is printed by the post-loop `emit` below. Emitting here would put a
                    // frame on a surface that must carry only the answer.
                    // `--json-schema` is the one exception: it validates the FINAL answer, and that
                    // check runs after the loop. A frame written here could therefore say `success`
                    // for a run that then exits 1 on a schema mismatch — the very last-frame lie
                    // this ruling exists to stop. So the frame is deferred to the post-loop path
                    // below, after validation, exactly as it was before this change.
                    if format == "stream-json" && json_schema.is_none() {
                        frame_seq = stream_seq.load(Ordering::Relaxed);
                        jack_core::exit_stage::log_start("result-write-start");
                        let turn_frame_start = Instant::now();
                        emit_result(
                            &prep,
                            &result,
                            &final_text(&result.messages),
                            started.elapsed().as_millis() as u64,
                            result.verdict(&prep.model).subtype(),
                            &mut frame_seq,
                            herdr_stream,
                            (run_turns, run_usage),
                        );
                        jack_core::exit_stage::log_exit("result-write", turn_frame_start);
                        stream_seq.store(frame_seq, Ordering::Relaxed);
                        // A frame for this turn is on the wire: a stop from here on must not
                        // synthesize a second one (the signal and park arms both consult this).
                        result_written.store(true, Ordering::SeqCst);
                    }
                    // #699 note 3 follow-up: the `-p` settle bound is anchored to the completion
                    // of the turn `result` holds right now, NOT re-stamped on each park re-entry.
                    // `relay_wake` fires on every registry change (a chatty shell's log growing
                    // stamps `touch` about once a second), the park's `&mut notified => break`
                    // arm falls through to `continue`, and control re-enters this loop — so a
                    // deadline stamped inside the park restarted a full `min(opt-in, cap)` window
                    // on every tick and a chatty child held `-p` open forever, which is the hole
                    // note 3 exists to close. Anchoring here gives the same single bound the held
                    // driver's `relay_background` gets, measured from the answer turn; the frame
                    // is owed once per completed turn, so the anchor moves per relay the same way.
                    settle_clock = std::time::Instant::now();
                    needs_frame = false;
                }
                // #468: fold any newly-arrived team message onto the queued-prompt channel, so the
                // next turn injects it at the same seam a steered prompt uses. A read error is
                // reported, not fatal — the message stays unread for the next poll.
                match team_inbox.take_unread(DEFAULT_TEAM, DEFAULT_SENDER) {
                    Ok(entries) if entries.is_empty() => {}
                    Ok(entries) => {
                        let text = jack_core::render_inbox_for_turn(&entries);
                        // #400: the headless loop enqueues untrusted team-inbox text into the SAME
                        // queue a turn peeks, so the origin must travel with it.
                        prep.prompts
                            .enqueue(jack_core::QueuedPrompt::team_inbox(text));
                    }
                    Err(err) => eprintln!("error: team inbox: {err}"),
                }
                // #467: a live monitor also holds this loop open. The sink used to register nothing
                // that `running()` could see, so `monitors.count()` was the only witness; #789
                // registers the watch as a registry row as well (so `TaskStop` can resolve the id it
                // printed), which is why this reads `running_tasks` — a watch must not also satisfy
                // the task half and cap itself at the settle bound. Without `monitors.count()` the
                // run was declared over the instant its turn settled and the process exited,
                // killing the script AND the "you will be woken when it exits" promise the tool
                // result had just made. Bounded by the monitor's own `timeoutSeconds`.
                if prep.reports.is_empty()
                    && prep.tasks.running_tasks() == 0
                    && prep.prompts.is_empty()
                    && prep.monitors.count() == 0
                {
                    break;
                }
                if prep.reports.is_empty() && prep.prompts.is_empty() {
                    // A child or a monitor still runs but has nothing to fold yet. `notify_one`
                    // leaves a permit, so a report that landed between the check above and this
                    // wait still wakes us immediately. A monitor deposit fires this same waker
                    // (#467), so waiting here is never a wait on something that cannot wake us.
                    //
                    // #329: the cancel arm is why this park cannot become the hang. The signal
                    // owner stands down permanently for SIGINT, so a Ctrl-C that arrived HERE has
                    // no other listener — without this arm the run would sit out the backstop's 5 s
                    // and then `process::exit` instead of returning a named failure.
                    // #661: park, but say WHAT we are parked on every 10 s. Observation only —
                    // no behaviour change. The two wake arms are exactly the ones this `select!`
                    // already had, and a heartbeat tick re-enters the same select rather than
                    // breaking it, so nothing about when the run exits or what it exits with moves.
                    //
                    // The `Notified` future is created ONCE and pinned. `notify_one` only stores a
                    // permit when no waiter is registered, so rebuilding the future on every tick
                    // would drop the waiter periodically and could swallow the very report this
                    // loop exists to wait for. One pinned future keeps a single waiter for as long
                    // as we are parked, so a heartbeat can never lose a wakeup.
                    // #699 note 3: this park had NO bound at all. The stall arm and the note-2 hard
                    // cap both live on the held path (`relay_background`), so a `shell-silent` — or
                    // merely chatty — background shell held `-p` open forever once its answer frame
                    // was on the wire. The SAME two rules now apply here through the SAME helpers.
                    //
                    // The bound only applies while background TASKS hold this loop: `#467` monitors
                    // carry their own `timeoutSeconds`, and `prep.prompts` is dealt with by the arm
                    // above, so a monitor-only park keeps the behaviour it already had.
                    let settle_bound = background_wait();
                    let cap = settle_cap();
                    let settle_wait = settle_bound.map_or(cap, |wait| wait.min(cap));
                    let cap_is_the_bound = settle_bound.is_none_or(|wait| cap <= wait);
                    // #699 note 3 follow-up: anchored to when the answer turn completed, not to
                    // this park re-entry — `relay_wake` fires on every chatty-child tick and
                    // re-enters the park, so a fresh `now()` here restarted the whole window and
                    // the bound never fired (see `settle_clock`'s declaration).
                    let settle_at = settle_clock + settle_wait;
                    // Armed only while a background TASK holds this park: a monitor carries its own
                    // `timeoutSeconds` (#467) and must keep the behaviour it already had.
                    let deadline_armed = prep.tasks.running_tasks() > 0;
                    let park_since = std::time::Instant::now();
                    // #661: an ABSOLUTE next-tick instant, not a fresh `sleep(HOLD_HEARTBEAT)` per
                    // iteration — the #699 poll below re-enters this loop every `SETTLE_POLL`, which
                    // would restart a relative 10 s sleep forever and silence the heartbeat.
                    let mut next_heartbeat = park_since + jack_core::exit_stage::HOLD_HEARTBEAT;
                    let notified = prep.relay_wake.notified();
                    tokio::pin!(notified);
                    loop {
                        // Check the two bounds BEFORE sleeping again, so the park ends on the
                        // watcher's verdict or the cap rather than on the outer timeout.
                        //
                        // Both are armed only while a background TASK holds this park: a monitor
                        // carries its own `timeoutSeconds` (#467), so a monitor-only park keeps the
                        // behaviour it already had AND pays no registry read per poll.
                        if deadline_armed {
                            let stalled = stalled_shells(&prep);
                            if !stalled.is_empty() {
                                abandon_stalled_shells(&prep, &stalled);
                                return ExitCode::from(1);
                            }
                            if std::time::Instant::now() >= settle_at {
                                let secs = settle_wait.as_secs();
                                if cap_is_the_bound {
                                    eprintln!(
                                        "error: background work was still running after {secs} s; \
                                         the settle cap (JACK_SETTLE_CAP_SECS) fired and its report \
                                         was not relayed"
                                    );
                                } else {
                                    eprintln!(
                                        "error: background work was still running after {secs} s; \
                                         its report was not relayed"
                                    );
                                }
                                return ExitCode::from(1);
                            }
                        }
                        let heartbeat_at = tokio::time::Instant::from_std(next_heartbeat);
                        tokio::select! {
                            _ = &mut notified => break,
                            _ = cancel.cancelled() => break,
                            // #699: the poll is the bound's own cadence, so it is armed ONLY while
                            // a background task holds this park. Without the precondition a
                            // monitor-only park (`deadline_armed == false`) would wake 5x/s to
                            // re-check a bound it does not have, forever.
                            _ = tokio::time::sleep(SETTLE_POLL), if deadline_armed => continue,
                            _ = tokio::time::sleep_until(heartbeat_at) => {
                                next_heartbeat = std::time::Instant::now()
                                    + jack_core::exit_stage::HOLD_HEARTBEAT;
                                // #661: the heartbeat's operands are four registry reads (and the
                                // live list clones every entry), which is more work than the line
                                // they feed. Ask the log first, so a run WITHOUT `--debug` pays one
                                // atomic load per tick instead of four locks every 10 s for the
                                // whole life of a park.
                                if jack_core::exit_stage::enabled() {
                                    // MR review item 4: BOTH kinds that can hold this loop are
                                    // named — a registry task and a live monitor — each as
                                    // `kind[id "label"]`, and the label is the model's
                                    // `description` only. `TaskEntry::label()` must not be used
                                    // here: for a background shell its brief IS the command line,
                                    // which is exactly what a pasted `--debug` line must not carry.
                                    let mut live: Vec<String> = prep
                                        .tasks
                                        .live_background()
                                        .iter()
                                        .map(|entry| {
                                            jack_core::exit_stage::live_entry(
                                                entry.hold_kind(),
                                                &entry.id,
                                                entry.hold_label(),
                                            )
                                        })
                                        .collect();
                                    live.extend(prep.monitor_watches.live().iter().map(|watch| {
                                        jack_core::exit_stage::live_entry(
                                            "monitor",
                                            &watch.id,
                                            &watch.description,
                                        )
                                    }));
                                    jack_core::exit_stage::log_hold(
                                        park_since.elapsed(),
                                        prep.reports.count(),
                                        prep.tasks.running(),
                                        prep.prompts.len(),
                                        prep.monitors.count(),
                                        &live,
                                    );
                                }
                            }
                        }
                    }
                    if let Some(code) = stop_exit(stopped.get().copied(), timeout) {
                        // #678 (ruling A, note 34987): THIS is the arm the ruling is about — the
                        // loop parked after a COMPLETED turn, and a signal arrived while it
                        // waited. That turn already wrote its result before parking, so a stop
                        // frame here would be a second one and a last-frame reader (the benchmark
                        // adapter) would score it over the answer. Stay silent; the kill is
                        // carried by the exit status and this line.
                        if result_written.load(Ordering::SeqCst) {
                            jack_provider::debug::log(
                                "result-frame: suppressed a stop frame; this turn already wrote its result",
                            );
                        } else {
                            // #621: nothing has reported for the turn in flight, so write the
                            // honest minimum (zero turns) rather than inventing a count.
                            emit_stopped_result(
                                &prep,
                                None,
                                started,
                                "error",
                                format,
                                &stream_seq,
                                herdr_stream,
                            );
                        }
                        return code;
                    }
                    continue;
                }
                let queued_before = prep.prompts.len();
                let start = messages.len();
                // #678: a new turn is starting, so no frame describes it yet. Cleared BEFORE the
                // request, deliberately: a stop that lands while this turn is still working must
                // still write a stop frame (nothing has reported for it). Only the park that
                // follows a COMPLETED turn is the case the flag silences.
                result_written.store(false, Ordering::SeqCst);
                let relay = match prep
                    .agent
                    .run_with_cancel(messages.clone(), Some(base_observer), Some(cancel.clone()))
                    .await
                {
                    Ok(relay) => relay,
                    Err(err) => {
                        // #329: a stop that races a provider error is still a STOP — the error is
                        // the symptom of the cancelled transport, not a separate failure to report.
                        if let Some(code) = stop_exit(stopped.get().copied(), timeout) {
                            // #678: this relay turn reported nothing (the flag was cleared before
                            // the request), so it owes a stop frame. The guard is stated anyway so
                            // every in-park stop arm follows one rule.
                            if result_written.load(Ordering::SeqCst) {
                                jack_provider::debug::log(
                                    "result-frame: suppressed a stop frame; this turn already wrote its result",
                                );
                            } else {
                                // #621: the failed call returned no `RunResult`, so nothing about
                                // this relay turn is countable — report the minimum, not a guess.
                                emit_stopped_result(
                                    &prep,
                                    None,
                                    started,
                                    "error",
                                    format,
                                    &stream_seq,
                                    herdr_stream,
                                );
                            }
                            return code;
                        }
                        eprintln!("error: provider: {err}");
                        return ExitCode::from(1);
                    }
                };
                // The relay turn itself can be the one interrupted, so check before its output is
                // treated as an answer.
                if let Some(code) = stop_exit(stopped.get().copied(), timeout) {
                    // #678: same one rule. The relay returned but its frame is written only at the
                    // top of the next iteration, which this stop pre-empts — so the flag is still
                    // false and the frame is owed.
                    if result_written.load(Ordering::SeqCst) {
                        jack_provider::debug::log(
                            "result-frame: suppressed a stop frame; this turn already wrote its result",
                        );
                    } else {
                        // #621: `relay` DID return, so its tallies are real — report them.
                        emit_stopped_result(
                            &prep,
                            Some(&relay),
                            started,
                            "error",
                            format,
                            &stream_seq,
                            herdr_stream,
                        );
                    }
                    return code;
                }
                // An autonomous turn has no user prompt to record (`record_prompt`), so only its
                // messages are appended — the same shape the interactive driver journals.
                if let Some(session) = prep.session.as_mut() {
                    // #520: the provider's model for the relay turn, not the configured one.
                    session.set_effective_model(relay.last_turn.model.as_deref());
                    // #722: the relay turn's own stop word, for the same reason.
                    session.set_turn_stop_reason(Some(relay.last_turn.stop_word()));
                    for message in &relay.messages[start..] {
                        if let Err(err) = session.record_message(message) {
                            eprintln!("error: session: {err}");
                            return ExitCode::from(1);
                        }
                    }
                }
                // The turn settled normally, so the queued prompts it delivered already reached
                // the model. Drop them (#332's settled action) — otherwise the queue never
                // empties and `-p` would never exit.
                // #803 H3: the lead's marks only. A steer a child delivered is the child's to
                // drop, at its own teardown; dropping it here as well is not wrong but would lose
                // the attribution if the child is still running.
                prep.prompts.discard_delivered();
                if queued_before > 0 && prep.prompts.len() >= queued_before {
                    // The turn ended before it reached the injection seam (an early MaxTurns or
                    // cancel return), so these prompts were never delivered. Drop them, naming
                    // the count: leaving them queued would spin this loop forever.
                    let mut dropped = 0;
                    while prep.prompts.take_one().is_some() {
                        dropped += 1;
                    }
                    eprintln!("error: team inbox: {dropped} message(s) not delivered");
                }
                messages = relay.messages.clone();
                // #678: the relay's spend joins the RUN total, read from the same #669 mirror the
                // held path uses, so both drivers report one measurement. Its frame is written at
                // the top of the next iteration (`needs_frame`), which is also where the previous
                // turn's frame came from — one emitter, one frame per completed turn.
                let (relay_turns, relay_usage) = prep.agent.run_counters().turns_and_usage();
                run_turns = run_turns.saturating_add(relay_turns);
                run_usage = run_usage.plus(relay_usage);
                result = relay;
                needs_frame = true;
            }
            // #193: a turn that produced ZERO content blocks is NOT a success. `verdict` names
            // WHICH empty case it is (no model vs no content); the envelope carries a non-success
            // subtype and the process exits non-zero, so an empty turn can never read as an answer.
            let verdict = result.verdict(&prep.model);
            // #166 S4: `--json-schema <schema>` — structured-output validation. The run's final
            // text must satisfy the schema (the subset `schema_check` implements); a mismatch is a
            // named failure and exit 1. An invalid schema never reaches here (refused at startup).
            if let Some(schema) = json_schema.as_ref() {
                if let Err(reason) = schema_check(schema, &final_text(&result.messages)) {
                    eprintln!("Error: --json-schema validation failed: {reason}");
                    return ExitCode::from(1);
                }
            }

            let last_text = final_text(&result.messages);
            // #529: `--output-format stream-json` is a STREAM, not a one-line summary. Emit the
            // documented per-turn group — `system`/`init` first, one `assistant` frame, then the
            // terminal `result` (`docs/spec/tui/stream-json.md` §2/§3,
            // `conformance/fixtures/tui/stream-json.jsonl`) — through the held session's own
            // `emit_turn`, so the vocabulary has ONE emitter. `json` and `text` are unchanged.
            // #678: the terminal `stream-json` frame for this turn was already written INSIDE the
            // loop above, before the park — so it is deliberately NOT emitted here. A second one
            // would give one turn two result frames and let a last-frame reader score the wrong
            // one. The `text`/`json` surfaces have no streaming frame and keep their single
            // post-loop `emit`, which is what prints the final answer (`RELAYED-306`).
            jack_core::exit_stage::log_start("result-write-start");
            let result_write_start = Instant::now();
            if format != "stream-json" {
                emit(&result, format, &prep.session_id, verdict);
            } else if json_schema.is_some() {
                // #678: the in-loop emit deliberately skips a `--json-schema` run, because the
                // schema is validated ABOVE and only a passing answer may be framed as a success.
                // Reaching here means validation passed, so this is the one frame the run owes —
                // written late for correctness, not twice.
                frame_seq = stream_seq.load(Ordering::Relaxed);
                emit_result(
                    &prep,
                    &result,
                    &last_text,
                    started.elapsed().as_millis() as u64,
                    terminal_subtype(&result, verdict),
                    &mut frame_seq,
                    herdr_stream,
                    (run_turns, run_usage),
                );
                stream_seq.store(frame_seq, Ordering::Relaxed);
                result_written.store(true, Ordering::SeqCst);
            }
            // #661: `result-write` — the terminal frame is an unbounded blocking write on a pipe the
            // harness may have stopped draining (note 34643, B5). Measured here, not bounded here.
            jack_core::exit_stage::log_exit("result-write", result_write_start);
            if let Some(reason) = verdict.failure_reason() {
                eprintln!("error: {reason}");
            }
            // #381: the turn is ending. If its final text told the user Jack will pick the work up
            // again once something outside lands, nothing in this process will wake it — the next
            // turn starts when the user types. The overlay forbids the phrasing; this is the half
            // that NAMES it at the seam where the turn actually ends, so the promise cannot pass as
            // an ordinary answer. Reported, never rewritten: the answer is still the answer.
            note_promised_resume(&last_text, "the turn is ending", true);
            // #711: the process is exiting, so a held submit must not sleep through the held-retry
            // schedule (`HELD_RETRY_BACKOFF_SECS` = 2+4+6 s + jitter per write) while the caller
            // waits on the exit. Every exit-path write below then spools a held answer to the
            // outbox at once for the next session.
            prep.sage.begin_exit();
            // The observed reason for a completed `-p` turn. The other reasons (and the
            // error-exit paths) are unobserved, so Jack does not emit a value it has not seen.
            jack_core::exit_stage::log_start("session-end-hook-start");
            // #298: stamp every watch this session still holds `interrupted_by_exit` BEFORE the
            // hook fires, because the hook payload carries them: a hook that cleans up after the
            // session sees the watches the teardown is about to kill, already marked as taken
            // rather than as ones that finished on their own. Fail-open — the run is ending either
            // way, and a bookkeeping write must not turn a finished turn into a failed one.
            jack_tools::watches_record::interrupt_all();
            let session_end_hook_start = Instant::now();
            prep.hooks.session_end("other");
            jack_core::exit_stage::log_exit("session-end-hook", session_end_hook_start);
            // §13 (#303 S2): the session-end lifecycle observation, fail-soft like every write.
            jack_core::exit_stage::log_start("session-end-write-start");
            let session_end_write_start = Instant::now();
            if let Some(capture) = &prep.memory {
                capture.record_session_end("other", None);
            }
            jack_core::exit_stage::log_exit("session-end-write", session_end_write_start);
            // #640 stage 5: the WRITE half — lessons learned from a failed task. This is the one
            // point in the driver where the run's ending is known, and it is outside the loop that
            // holds the consulting handle.
            //
            // `at_task_end` is `true` because a `-p` run IS the task: there is no subtask boundary
            // above it, so the end of the process is the end of the task. `rewrites_this_task` is 0
            // because this driver rewrites at most once, here — the trigger's own cap. Both are
            // decided inside the helper, so the held driver cannot come to disagree on them.
            let lesson_write = write_task_end_lessons(
                &prep,
                &result.outcome,
                result.verified,
                result.turns,
                final_text(&result.messages),
            );
            // Reported, never fatal: a lesson write is an optimisation, and a store fault must not
            // fail the run it was learning from. Silent when the gate is off (the `None` above).
            if let Some(write) = lesson_write {
                eprintln!("reasoning agent: {}", write.as_str());
                // #957: the two outcomes whose CAUSE is more than a word: the store's fault text and
                // why a kept-old numbered nothing. Printed here, where the operator sees them.
                if let Some(detail) = write.detail_line() {
                    eprintln!("{detail}");
                }
            }
            // #714: the dense tier's counters, once per session and only when the switch is on. Same
            // contract as the interactive host's: `None` with the switch off, so the default costs no
            // line rather than a row of zeroes reading as a tier that ran and did nothing. Logged
            // before the `#661` total line below, because that one is meant to be the last line this
            // driver writes.
            prep.dense_exit
                .emit_once(prep.dense_exit_store.dense_exit_summary());
            // #710: the guard's drift count at the session exit, so a lane that answered in the
            // wrong language leaves a number behind instead of only a trace line. Silent when no
            // reply was ever inspected, and written at most once per process.
            jack_core::language_guard::emit_session_exit(prep.agent.language_stats());
            // #725: the empty-stream counts at the session exit, so a lane stranded by a stream with
            // no content and no stop reason leaves a number behind instead of only a trace line.
            // Silent when the rung never fired, and written at most once per process.
            jack_core::empty_stream::emit_session_exit(prep.agent.empty_stream_stats());
            // #711: one line, after the exit-path writes, saying how many facts are waiting in the
            // durable outbox for the next session. `begin_exit` above made every held submit in
            // those writes spool at once instead of sleeping through the held-retry schedule, so
            // this is the count the next session's startup drain will pick up.
            prep.sage.join_commit_worker();
            let queued = prep.sage.outbox_pending_on_exit();
            if queued > 0 {
                crate::notice_sink::emit(&format!(
                    "memory: {queued} facts queued for the next session"
                ));
            }
            // #299 part C: the update reminder, when the check has an answer to give. A short
            // bounded wait rather than a bare `try_recv`: a fast turn can outrun the request, and a
            // deadline this small is unnoticeable at an exit where the process is ending anyway.
            // The notice goes BEFORE the total line, which is meant to be the driver's last.
            if let Some(rx) = &update_rx {
                if let Ok(Some(line)) = rx.recv_timeout(std::time::Duration::from_millis(250)) {
                    eprintln!("{line}");
                }
            }
            // #661: the last line this driver can write. Whatever happens after it is `main`'s
            // teardown (runtime shutdown, node detach, signal join) and is measured there.
            // Emitted as a TOTAL (`total_ms=`), not a stage cost: `started` is taken before the
            // relay loop, so this figure spans the asked turn and every background relay turn
            // driven inside this one call — not one turn. `run_turn` is invoked once per process
            // (`main.rs`), so it is not a per-session accumulator either.
            jack_core::exit_stage::log_total("run-turn-return", started);
            ExitCode::from(verdict.exit_code())
        }
        Err(err) => {
            eprintln!("error: provider: {err}");
            ExitCode::from(1)
        }
    }
}

/// #306: a held `stream-json` run does not move on while background work may still report, and
/// every finished report earns its OWN relay turn before the next user turn. The report channel is
/// folded at the top of each turn (`Agent::fold_background_reports`), so appending the shared relay
/// line as a meta message is enough to start one — the model narrates the report the turn just
/// folded.
///
/// The wait is UNBOUNDED by default: a headless run must not drop a report it could have relayed,
/// so dropping one can only happen when an operator opted into the bound. `JACK_BACKGROUND_WAIT_SECS`
/// is that opt-in cap for a driven deployment; when it fires the report is still on the channel,
/// so the caller must end the run non-zero rather than exit 0 with the work lost. The returned
/// flag is that "relay abandoned" signal.
#[allow(clippy::too_many_arguments)]
async fn relay_background(
    prep: &Prepared,
    mut result: RunResult,
    observer: Option<&dyn jack_core::TurnObserver>,
    // #678: the settle now OWNS a terminal frame per relay turn. A relay is an ordinary turn with
    // its own answer, so it gets its own `result` — written here, before the next wait, and carrying
    // the run-level totals accumulated so far. Without this the relay's answer would never reach
    // the stream once the answer-turn frame moved ahead of the settle.
    stream_seq: &Arc<AtomicU64>,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
    result_written: &Arc<AtomicBool>,
    run_turns: &mut u32,
    run_usage: &mut jack_core::UsageTotals,
    started: Instant,
) -> (RunResult, bool) {
    let bound = background_wait();
    // #699 note 2: the settle is bounded EVEN WHEN NOBODY OPTED INTO A BOUND. `JACK_BACKGROUND_WAIT_SECS`
    // is an operator opt-in (and an opt-in can be raised without limit, so it is not a cap); the hard
    // cap `JACK_SETTLE_CAP_SECS` is. The earlier of the two is the deadline, so a long opt-in cannot
    // lift the cap and an unset opt-in still gets a bounded settle.
    let cap = settle_cap();
    let deadline = Instant::now() + bound.map_or(cap, |wait| wait.min(cap));
    let cap_is_the_bound = bound.is_none_or(|wait| cap <= wait);
    loop {
        if !prep.reports.is_empty() {
            eprintln!("↳ relaying a background result");
            let mut messages = result.messages.clone();
            messages.push(Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: jack_core::BACKGROUND_RELAY_PROMPT.to_string(),
                }],
                is_meta: true,
                origin: Origin::TaskNotification,
            });
            // #678: a new relay turn is starting, so no frame describes it yet. Cleared BEFORE the
            // request: a stop that lands while this relay is still working must still write a stop
            // frame (nothing has reported for it). Only the park after a COMPLETED turn is silenced.
            result_written.store(false, Ordering::SeqCst);
            match prep.agent.run_with(messages, observer).await {
                Ok(next) => {
                    result = next;
                    // #678: the relay's spend joins the RUN total, read from the #669 mirror the
                    // loop maintains (the same numbers `next.turns`/`next.usage` carry, but through
                    // the handle a kill would read, so both paths report one measurement).
                    let (relay_turns, relay_usage) = prep.agent.run_counters().turns_and_usage();
                    *run_turns = run_turns.saturating_add(relay_turns);
                    *run_usage = run_usage.plus(relay_usage);
                    // The relay turn's own answer, its own outcome, the run's counts.
                    let relay_text = final_text(&result.messages);
                    let mut seq = stream_seq.load(Ordering::Relaxed);
                    emit_result(
                        prep,
                        &result,
                        &relay_text,
                        started.elapsed().as_millis() as u64,
                        TurnVerdict::Success.subtype(),
                        &mut seq,
                        herdr_stream,
                        (*run_turns, *run_usage),
                    );
                    stream_seq.store(seq, Ordering::Relaxed);
                    result_written.store(true, Ordering::SeqCst);
                    continue;
                }
                Err(err) => {
                    // The answer already produced is kept, but a report that never got relayed is
                    // a non-success: say so and let the caller exit non-zero.
                    eprintln!("error: provider (relay turn): {err}");
                    eprintln!("error: the background report was not relayed");
                    return (result, true);
                }
            }
        }
        // #789: `running_tasks`, not `running` — a live `Monitor` watch is a registry row now, so
        // `running` would arm the settle bound for a watch and cap it at the 300 s settle default
        // instead of its own `timeoutSeconds` (up to an hour).
        if prep.tasks.running_tasks() > 0 {
            // #699: a background shell the stall watcher has already flagged `shell-silent` is
            // never going to report, but `running()` counts a stalled entry as live, so the settle
            // waited for it with no bound (a TB4 trial sat here 5.5 h). Act on that flag through the
            // SAME helper the `-p` park uses: stop the shell, say so, and abandon the settle so the
            // run ends instead of hanging until the outer timeout.
            let stalled = stalled_shells(prep);
            if !stalled.is_empty() {
                abandon_stalled_shells(prep, &stalled);
                return (result, true);
            }
            if Instant::now() >= deadline {
                let secs = bound.map_or(cap, |wait| wait.min(cap)).as_secs();
                if cap_is_the_bound {
                    // #699 note 2: the hard cap fired, not the opt-in, so the line names the cap.
                    eprintln!(
                        "error: background work was still running after {secs} s; the settle cap \
                         (JACK_SETTLE_CAP_SECS) fired and its report was not relayed"
                    );
                } else {
                    eprintln!(
                        "error: background work was still running after {secs} s; \
                         its report was not relayed"
                    );
                }
                return (result, true);
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            continue;
        }
        break;
    }
    (result, false)
}

/// The OPT-IN bound on how long a held run waits for background work (#306). Unset — the default —
/// waits until every child has reported and every report is relayed; the knob exists only so a
/// driver can cap a wedged child deliberately.
fn background_wait() -> Option<std::time::Duration> {
    std::env::var("JACK_BACKGROUND_WAIT_SECS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map(std::time::Duration::from_secs)
}

/// The HARD cap on how long a settle stays open after its turn's result was written (#699 note 2).
///
/// `JACK_BACKGROUND_WAIT_SECS` is an opt-in and an opt-in can be raised without limit, so it cannot
/// be the only bound: a chatty never-ending shell never goes `shell-silent`, so the stall arm could
/// never fire either, and the settle sat until the outer timeout. This cap is the bound an operator
/// cannot lift from the other knob — the effective deadline is `min(opt-in, cap)` — and its default
/// is the same long budget the stall default uses, so a legitimate slow child still gets its wait.
fn settle_cap() -> std::time::Duration {
    std::time::Duration::from_secs(
        std::env::var("JACK_SETTLE_CAP_SECS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(jack_core::tasks::DEFAULT_STALL_SECS),
    )
}

/// How often a settle re-reads the registry while it waits (#699). A poll, not a conclusion: the
/// stall watcher raises `shell-silent` on its own cadence, and the cap deadline is checked here too,
/// so the loop must not sleep for the whole window it is bounding.
const SETTLE_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// The background SHELLS the stall watcher has already flagged `shell-silent` (#699).
///
/// ONE implementation for both drivers: the held settle (#703) and the `-p` park (#699 note 3) wait
/// on the same registry and must answer the same question. A stalled shell is never going to report,
/// yet `TaskRegistry::running()` counts a `Stalled` entry as live (`TaskStatus::is_live`), so without
/// this the settle waits for it with no bound. Only shells: a stalled model-call child is still a
/// child that may recover, whereas a silent shell has no first-byte clock to describe it (#259).
fn stalled_shells(prep: &Prepared) -> Vec<String> {
    prep.tasks
        .snapshot()
        .into_iter()
        .filter(|entry| entry.status == jack_core::TaskStatus::Stalled && entry.is_shell())
        .map(|entry| entry.id)
        .collect()
}

/// Act on a `shell-silent` verdict: stop each stalled shell and say so on stderr (#699).
///
/// Both callers treat the report as DROPPED — the run must end non-zero on the same R5 contract the
/// opt-in bound keeps, so the notice names the shell and says the report was not relayed. Stopping
/// is best-effort: a shell that already exited is not an error worth failing over, the abandon is.
fn abandon_stalled_shells(prep: &Prepared, stalled: &[String]) {
    for id in stalled {
        let _ = prep.tasks.stop(id);
        eprintln!(
            "error: background shell {id} stalled with no output; stopped it and its \
             report was not relayed"
        );
    }
}

/// Run a **held session** (#96): read newline-delimited `stream-json` user turns from stdin,
/// run each as a turn, emit the `stream-json` events on stdout, and stay alive until
/// stdin reaches EOF.
///
/// The per-turn frame group is the observed stream-json group
/// (`docs/spec/core/cli-surface.md` §3, `docs/spec/tui/stream-json.md`): one `system`/`init`,
/// one `assistant`, one terminal `result` per turn; the session id is stable across turns.
/// The observed stdin frame is
/// `{"type":"user","message":{"role":"user","content":[{"type":"text","text":"…"}]}}`.
pub async fn run_held(format: &str, launch: Launch<'_>) -> ExitCode {
    let Launch {
        model,
        mcp_config,
        strict_mcp_config,
        messaging_socket_path,
        system,
        system_append,
        permission_mode,
        name,
        plan,
        skip_permissions,
        add_dir,
        add_write_dir,
        allowed_tools,
        disallowed_tools,
        trust,
        effort,
        provider,
        fallback_model,
        resident_stats,
        max_turns,
        timeout,
        plugin_dirs,
        herdr,
        herdr_stream,
        ..
    } = launch;
    // Held framing is only reached with `--output-format stream-json` (validated in `main`).
    let _ = format;
    // #708 layer 2: the local-only startup pass, same as the interactive host's. It prints at
    // most one line per process, so a driver reaching two startup paths cannot repeat it.
    crate::vitals::print_startup_line();

    // #855: inbound `say`/`interrupt` from the stream. The queue is the SAME entry the stdin loop
    // uses below — one prompt path — and `inbound` is the only holder of the cancel token the
    // driver trips, so an `interrupt` rides Ctrl-C's own cancellation path rather than a second one.
    //
    // Built BEFORE `prepare`, unlike the token's original home, because the §7 emitter IS an
    // `Inbound` and the permission engine on that rail wraps with it — the emitter has to exist
    // first. The token stays per turn (Ctrl-C tripped one for the whole process before, and an
    // `interrupt` must stop THIS turn only), so it is re-pointed at each new one.
    let mut cancel = jack_core::CancelToken::new();
    let mut inbound = crate::herdr_launch::inbound_for(&cancel, herdr_stream);

    let mut prep = match prepare(
        model,
        mcp_config,
        strict_mcp_config,
        plan,
        permission_mode,
        skip_permissions,
        add_dir,
        add_write_dir,
        system,
        system_append,
        allowed_tools,
        disallowed_tools,
        trust,
        effort,
        provider,
        fallback_model,
        resident_stats,
        max_turns,
        // #606 §4.2: the run's DECLARED ceiling. A held session does not arm the `-p` stop
        // monitor's wall clock (its own contract: it ends when stdin closes), but the declared
        // budget is a different thing and must still reach the loop. Without it, `budget_pressure`
        // is false for an undeclared budget by construction, so `--timeout` on this path could
        // never steer — measured on an arm64 CI host: `JACK_STAGNATION=1 --timeout 30` over four
        // identical `sleep 10` rounds and six answered requests produced no steer at all. That is
        // the "armed but unreachable" shape the bench queue exists to catch, and the bench adapter
        // drives jack through THIS path, so every in-container `--timeout` was inert.
        timeout,
        plugin_dirs,
        inbound.as_ref().map(|(ib, _)| ib.clone()),
    )
    .await
    {
        Ok(prep) => prep,
        Err(code) => return code,
    };

    // M6 peer gate precondition (C2, #82): a held session binds a unix-socket inbox and
    // publishes `<config-home>/sessions/<pid>.json` for as long as it runs. The socket is taken
    // from the observed per-uid dir and served for the process lifetime (#85).
    //
    // C3 (#104): every inbound `message` frame is journaled to this session's transcript as the
    // observed `<peer-message …>` user record. The peer thread needs its own append handle
    // (the turn loop is blocked on stdin while a message arrives), so clone the session writer.
    let peer_journal = match prep.session.as_ref() {
        Some(session) => match session.peer_writer() {
            Ok(writer) => Some(writer),
            Err(err) => {
                eprintln!("error: peer journal: cannot open transcript for writing: {err}");
                None
            }
        },
        None => {
            eprintln!("warning: peer messages will not be journaled (session persistence is off)");
            None
        }
    };
    // #464: the peer thread also QUEUES each inbound body for the turn loop. Journaling alone
    // only reached the transcript — the loop builds its model context from `messages`, so the
    // receiver's next request never carried the peer text. The queue bridges the two: the inbox
    // thread cannot touch `messages` (the loop owns it, and is blocked on stdin when a frame
    // lands), so it hands the body over here and the loop folds it in before the next turn.
    // #474: the queue now carries the same `PeerMsg` the interactive path uses, so this path's
    // drain can ask the inbox state whether the item was already presented — one implementation,
    // one answer, for both loops.
    let peer_inbox: Arc<std::sync::Mutex<Vec<crate::peer_wake::PeerMsg>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    // #749: the inbound rate limit every peer message passes through, in this path and in the
    // interactive one — the same gate type and the same constants, so the policy cannot drift.
    let peer_inbound_gate = Arc::new(std::sync::Mutex::new(
        jack_core::session::PeerInboundGate::new(),
    ));
    let permission = permission_mode.unwrap_or("default").to_string();
    let mut seq: u64 = 0;

    // #621: the held path now streams, exactly as `-p` does (#605). The TB adapter drives the
    // binary in THIS mode (`--input-format stream-json`, see `bench/tbench2-adapter/jack_agent.py`),
    // so every timed-out trial ran `run_held`: it wired no observer and wrote the entire frame
    // group from one `emit_turn` call after the turn returned, so a trial killed mid-turn left a
    // log holding nothing but startup stderr — not even the `system`/`init` preamble.
    //
    // The preamble is written HERE, before the inbox binds and before the first stdin frame is
    // awaited, so a session killed in the startup window still names itself. It is the FIRST
    // turn's preamble: the per-turn group (one `init` leading each turn) is preserved below by
    // emitting one at the start of every SUBSEQUENT turn, never a second one for this turn.
    let stream_seq = Arc::new(AtomicU64::new(0));
    let stream_observer = Arc::new({
        let mut init = build_init(&prep, &permission);
        init.uuid = next_event_id(&mut seq);
        stream_seq.store(seq, Ordering::Relaxed);
        if let Ok(line) = stream_json::system_init(&init) {
            emit_line(&line);
            publish(&line, herdr_stream);
        }
        StreamJsonObserver::new(
            stream_seq.clone(),
            prep.session_id.clone(),
            prep.model.clone(),
            herdr_stream.cloned(),
        )
    });
    // #727: the companion's tap must be layered on THIS driver too. `prepare` arms the steer desk
    // on the agent for both drivers, but the desk is fed only by what the tap records, and the tap
    // was built in `run_turn` alone. The held driver is the one the benchmark adapter and the
    // #711/#640 smoke gate use (`--input-format stream-json`), so on this path every tool call and
    // its result went unrecorded: the desk sat armed with nothing to judge, `companion_steer` read
    // three zeros, and the smoke gate refused an ON arm that had never been shown any evidence.
    // Gated on the same `armed_bus()`, which is `None` when the switches are off, so the unarmed
    // held path is byte-identical to the pre-#727 one.
    // #878 review: the held driver wired NO hook adapter at all, so `PreToolUse`/`PostToolUse`
    // never fired on this path — which is the benchmark and every `--input-format stream-json`
    // session. Armed here, innermost, exactly as `run_turn` does (`:1074`), so both drivers reach
    // one seam and a hook's `additionalContext` has somewhere to be held and drained.
    let hook_observer = std::sync::Arc::new(
        jack_core::hooks::HookTurnObserver::new(
            prep.hooks.clone(),
            // `None` when the session did not force one, exactly as `run_turn` passes it (`:1081`) —
            // not the "default" string that `permission` was flattened to for the payloads.
            permission_mode.map(str::to_string),
        )
        // #74: same clearance wiring as `run_turn` (`:1087`) — the held driver is the benchmark and
        // every stream-json session, so a project guard that reads the class must gate here too.
        .with_clearance(crate::peer_locations::clearance_resolver(
            crate::peer_locations::peer_locations(),
        )),
    );
    let companion_tap: Option<jack_core::companion::CompanionTap> =
        jack_core::companion::armed_bus().map(|bus| {
            jack_core::companion::CompanionTap::new(
                bus,
                jack_core::companion::AgentId::turn(),
                std::sync::Arc::clone(&hook_observer)
                    as std::sync::Arc<dyn jack_core::TurnObserver>,
            )
        });
    let base_held_observer: &dyn jack_core::TurnObserver = match companion_tap.as_ref() {
        Some(tap) => tap,
        None => &*hook_observer,
    };
    // #878: the held driver needs the same two layers `-p` uses — the stream emitter alongside the
    // hook adapter (#605/#621) — so the frames still stream and the hook seams actually fire. The
    // existing `TeeObserver` is that shape exactly; it is not `-p`-specific, it forwards both
    // sides, and only the hook side holds context, so `take_hook_context` keeps reaching it.
    let held_tee = TeeObserver {
        stream: &stream_observer,
        inner: base_held_observer,
    };
    let held_observer: &dyn jack_core::TurnObserver = &held_tee;
    // #621: the counters the terminal frame reports, read through a handle so the session's signal
    // thread can write that same frame without borrowing `prep` (which it cannot do from its task).
    let run_counters = prep.agent.run_counters();
    // Set once the session-start preamble above has been consumed by a turn, so every LATER turn
    // opens its own group.
    let mut preamble_written = false;
    // #621: the terminal frame the SIGTERM/SIGINT arm owes. Built HERE, from values, so
    // `spawn_peer_cleanup` can write the same frame `run_turn`'s emitter writes without a second
    // implementation — the held arm outlives every borrow of `prep`.
    // #678: the held loop now writes a `result` frame per COMPLETED TURN, before it parks on the
    // next stdin frame. This flag is set once such a frame is on the wire, so the signal arm can
    // tell "killed mid-turn" (it owes a stop frame) from "killed while parked after a finished
    // turn" (it must stay silent — the last-frame reader would otherwise score the stop frame
    // instead of the answer). Declared here because `stop_frame` captures it.
    let held_result_written = Arc::new(AtomicBool::new(false));
    let stop_frame = StopFrame {
        session_id: prep.session_id.clone(),
        format: format.to_string(),
        started: Instant::now(),
        counters: run_counters.clone(),
        seq: stream_seq.clone(),
        herdr_stream: herdr_stream.cloned(),
        result_written: held_result_written.clone(),
    };

    // #329: arm the signal cleanup BEFORE the inbox exists. The arm needs only the two paths
    // (`SessionPeer::paths`), not a bound socket, and ordering it first is what makes the gate
    // race-free: "the socket path exists" must imply "the process has an armed owner that
    // unlinks it". Armed after the bind, a Ctrl-C in the startup window was still owned by the
    // `sage_node` re-raise path — the process then died of SIGINT and left the socket + its
    // discovery entry behind (measured: p6809 `feature-live-transport` 105609, wait status 2).
    let peer = crate::peer::SessionPeer::paths(&prep.config_home, messaging_socket_path)
        .with_peer_inbox(prep.peer_inbox_state.clone());
    spawn_peer_cleanup(peer.clone(), Some(stop_frame));
    // `bind` consumes this same value: the identity of the socket it creates lands in the cell the
    // armed cleanup clone shares (#340), so the #329 guarantee survives.
    let peer_turn_inbox = peer_inbox.clone();
    let peer = match peer.bind(
        &prep.config_home,
        &prep.session_id,
        &prep.cwd,
        name.map(str::to_string),
        move |frame, item_id, sender| {
            let jack_peer::Frame::Message {
                from,
                text,
                reply_to,
                ..
            } = frame
            else {
                return;
            };
            // #749: the inbound limit, shared with the interactive path so the two cannot drift.
            // It applies to EVERY peer: the transport cannot tell Jack's own runtime from the
            // other, so it must not depend on what the sender claims to be.
            if !jack_core::session::admit_peer_message(
                &peer_inbound_gate,
                std::time::SystemTime::now(),
            ) {
                eprintln!(
                    "error: peer inbound limit: dropped a message from `{from}` (more than {} in {}s)",
                    jack_core::session::PEER_INBOUND_MAX_PER_WINDOW,
                    jack_core::session::PEER_INBOUND_WINDOW_SECS
                );
                return;
            }
            // #464: the same body goes into the next turn's model context. Queued whether or not
            // the transcript write succeeded — a lost journal line must not also blind the model.
            // #474: queued as a `PeerMsg`, which carries the inbox item id the listener recorded
            // for this arrival, so `drain` can recognise the item the inbox state already holds.
            //
            // #803: QUEUED BEFORE THE JOURNAL IS WRITTEN. The transcript row is the only external
            // sight of an arrival, so it is what a sender waits on and what the held test's
            // `send_peer` breaks at — it then sends the frame whose turn drains this queue. With
            // the journal written first, the frame could land inside the window before the push
            // and `drain` came up empty, so the body arrived by the agent's `fold_peer_inbox`
            // instead. Same words, and that seam arms the origin too (`note_untrusted`) — but it
            // arms it by the FOLD, inside a later request the drain-seam precondition never looks
            // at, so the held test still read "no drain happened". Pushing first means the row
            // cannot exist before the body is drainable.
            peer_turn_inbox
                .lock_ok()
                .push(crate::peer_wake::PeerMsg::new_tiered(
                    &from, &text, &reply_to, item_id, sender,
                ));
            match &peer_journal {
                Some(journal) => {
                    if let Err(err) = journal.record_peer_message(&from, &text, &reply_to) {
                        // The transport still acked; surface why the transcript is empty.
                        eprintln!("error: peer journal: {err}");
                    }
                }
                None => eprintln!("error: peer journal: no transcript to write the message to"),
            }
        },
    ) {
        Ok(peer) => peer,
        Err(err) => {
            eprintln!("error: peer inbox: {err}");
            return ExitCode::from(1);
        }
    };
    // Resolve this session's peering identity now that the inbox is bound, so outbound
    // `SendMessage to:"uds:…"` frames carry our name and our `replyTo` (#104, C4).
    let _ = prep.peer_identity.set(crate::peer::PeerIdentity::new(
        peer_name(&prep.cwd, &prep.session_id, name),
        peer.socket_path().to_path_buf(),
    ));

    let mut messages = match prep.session.as_ref() {
        Some(session) => match session.history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };

    // #610 Stage 1: same graph-restored plan as `-p`, folded in before the session's first turn.
    restore_todos_from_graph(&mut messages, prep.graph_path.as_deref());
    // #304: same session-start reminder as `-p` — a held session answers several turns, so it is
    // pushed once here, not per turn. A resumed transcript that already carries it is left alone.
    // #388d: the `--plugin-dir` agents join the same reminder.
    // #762 item 3: the same cap as `-p`, resolved from the session's layers and env.
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    let agents_cap = crate::catalog::agents_inline_cap(&jack_config::SettingsLayers::resolve(
        &prep.cwd,
        &prep.config_home,
    ));
    jack_core::ensure_agent_types_reminder_with_capped(&mut messages, &plugin_agents, agents_cap);
    // #680 fix 2: the same once-per-session inventory as `-p`. Off by default.
    jack_core::tool_inventory::ensure_tool_inventory(&mut messages, &prep.cwd);

    let stdin = std::io::stdin();
    // #306: set when a turn's background relay was abandoned (opt-in bound fired, or the relay turn
    // failed). The run must then end non-zero: exiting 0 would claim a report was delivered when
    // it was not.
    let mut relay_abandoned = false;
    // #640 stage 5: the ending of the LAST completed turn, kept for the lesson write after the
    // loop. A held session's task ends where its stdin does, which is outside the loop — so the
    // outcome, the verified bit and the final text have to be carried out of it. `None` means no
    // turn ever completed (EOF before the first frame), and a run that did nothing teaches nothing.
    let mut last_ending: Option<(TurnOutcome, bool, String, u32)> = None;
    // #822: the last completed turn's verdict, carried to the exit for the same reason
    // `last_ending` is carried — the task ends outside the loop, so the ending's own severity has
    // to survive the loop or the process can only guess. Replaced, never accumulated.
    let mut last_verdict: Option<TurnVerdict> = None;

    // #661 item 2 (note 34806): the held session's HOLD is its blocking read of the next user
    // frame — the same "the process is parked and nothing is running" state the `-p` path names
    // with `jack-hold`. Without a marker pair a session killed while parked is indistinguishable
    // from one that was killed mid-turn.
    //
    // The marker must bracket the READ ITSELF, which is why this is a `loop` over an explicit
    // `next()` rather than a `for`: in `for line in lines`, `next()` — the blocking call — runs
    // BEFORE the body, so a marker at the top of the body would open only after the read returned
    // and could never observe a park. Here the open is written, the read blocks, and the close is
    // written the instant it returns; an open `held-stdin-hold-start` with no close is then exactly
    // the signature of a process killed while parked.
    //
    // #855: the read is on its OWN thread, because the loop now has a second wire and a blocking
    // `lines.next()` here would park past every inbound `say` (a chat client speaks while the
    // session is idle, which is exactly when stdin has nothing buffered and the read blocks
    // forever). The park is the `recv` below — same state, same markers around it; only the thread
    // that owns the blocking read moved. EOF and read errors are unchanged: both are the channel
    // closing or carrying an `Err`, and the loop treats them as it did before.
    let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<std::io::Result<String>>();
    std::thread::spawn(move || {
        for line in stdin.lock().lines() {
            if stdin_tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        jack_core::exit_stage::log_start("held-stdin-hold-start");
        let stdin_hold_start = Instant::now();
        // #855: an `interrupt` stops the turn it names and must not also start one, so the queue
        // is drained BEFORE the blocking read and only a `say` becomes this iteration's prompt.
        //
        // Draining the queue must not starve the stdin wait, and must not spin either: the wait
        // runs on `RecvTimeoutError`, so the park is a bounded poll (the cost of one prompt path
        // and the only way one loop can be parked on two wires) while a queued prompt is taken at
        // once. Typed input is unaffected — stdin usually has a line already buffered.
        let next = wait_for_input(&mut inbound, &stdin_rx);
        jack_core::exit_stage::log_exit("held-stdin-hold", stdin_hold_start);
        // EOF is the held session's normal end: stdin closed, so the loop is done.
        let Some(line) = next else { break };
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                eprintln!("error: stdin: {err}");
                return ExitCode::from(1);
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        // #856: a line that is not a usable user frame is REPORTED and SKIPPED, never a reason
        // to end the session. Before this, both arms below `return ExitCode::from(1)`, so a
        // single line of plain text killed a working agent mid-work. Both of herdr's write paths
        // — `/api/reply` and `herdr pane send-text` — put plain text on this stream, so one stray
        // keystroke in a pane was enough: a session with a whole transcript behind it died on the
        // word `hello`.
        //
        // BOTH arms skip, not only the parse failure. A line that parses but is not a user frame
        // — a replayed `assistant`/`result` echo, a herdr control object, a bare `{}` — is the
        // same class of stray input, and the line is dropped either way. Tolerating one shape
        // while refusing the other would leave half the hazard in place for no gain: the report
        // is equally informative in both cases, so the only question is whether it is also fatal.
        //
        // Control then falls to `continue`, so the loop re-enters the blocking read and reopens
        // the `held-stdin-hold-start`/`held-stdin-hold` pair at the top: a skipped line is a park
        // like any other and never leaves an unpaired marker.
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(err) => {
                skip_stdin_line(
                    &format!("{STDIN_NOT_JSON}: {err}"),
                    &line,
                    &prep.session_id,
                    &mut seq,
                    &stream_seq,
                    herdr_stream,
                );
                continue;
            }
        };
        let text = match user_text(&value) {
            Some(text) => text,
            None => {
                skip_stdin_line(
                    STDIN_NOT_A_USER_FRAME,
                    &line,
                    &prep.session_id,
                    &mut seq,
                    &stream_seq,
                    herdr_stream,
                );
                continue;
            }
        };

        // #464: fold peer messages received while this loop was blocked on stdin into the turn
        // that is about to run. They go in AHEAD of the prompt so the model reads them in arrival
        // order. `initial_len` is taken after the fold: each body already has its own chain-root
        // record from the inbox thread, so persisting it again would duplicate the transcript.
        // #474: drained through the interactive path's own `drain`, so a body the fold has already
        // presented is not injected a second time as this turn's input — and the ones that ARE
        // injected are marked presented, so `fold_peer_inbox` does not present them again.
        // #507: the drained peer bodies are untrusted input for THIS turn, exactly as a body the
        // fold presents is — latch `TurnOrigin::UntrustedPeer` (the origin `fold_peer_inbox` arms)
        // for the turn about to run so peer text can never stand as the operator's live ask. The
        // #486 part 2 slot applies it to this turn only; an idle drain latches nothing.
        let drained = crate::peer_wake::drain(&peer_inbox, &prep.peer_inbox_state);
        drained.latch(&prep.agent);
        // #803 M1: the drain no longer marks its items presented — that would consume the body
        // BEFORE any request carried it, and `mark_presented` is first-write-wins with no reset.
        // Seed the ids instead, so the fold skips them (no duplicate block for the same words) and
        // the run's own `commit_peer_presented` marks them once the request carrying the body has
        // ANSWERED, exactly as it does for a folded block. A turn that dies first leaves them
        // unpresented and the next drain re-serves them.
        prep.agent.seed_peer_presented(&drained.ids);
        messages.extend(drained.messages);
        let initial_len = messages.len();
        // #611 Stage 2: seed the root goal from this session's task prompt, exactly as `-p` does.
        // Idempotent, so a held session that answers several turns seeds once. Best-effort and
        // gated on the graph pilot's switch (`JACK_GRAPH`, ON by default since #609), so a held run
        // that opted out writes nothing new.
        seed_planner_goal(prep.graph_path.as_deref(), &text);
        // #592: arm the deliverable check with THIS turn's task statement, exactly as `-p` does.
        //
        // It has to be armed here and not left to `run_turn`: this held driver is the path the
        // benchmark takes (`--input-format stream-json` → `main.rs` → `run_held`), so an arm that
        // existed only in `run_turn` was unreachable from every trial that could have measured it.
        //
        // Per turn, not once per session, because `text` is this turn's task statement and the
        // extraction reads that statement: a held session answering two prompts is two tasks, and
        // arming from the session's first one would make the second turn check the wrong files.
        // `seed_deliverable_check` replaces, so a later turn's arm is the current one.
        //
        // Unconditional since #822: the switch is gone and the axis (E) stop-gate arm is the
        // enforcement, so every held turn must carry its statement.
        prep.agent.seed_deliverable_check(&text);
        // #805: same arm on the held path — the benchmark takes this one, so an arm only in
        // `run_turn` would be unreachable from every trial that could measure it (the #592 lesson).
        if jack_core::evidence_tag::EvidenceTagSetting::from_process().is_on() {
            prep.agent.set_evidence_tag(true);
        }
        // #332 phase 2: the held path's own ask is `text`, so the self-knowledge gate reads it and
        // pushes ahead of the frame below. `inject` is once-per-session, so a held session that
        // answers several Jack questions still carries one copy.
        if let Ok(map) = crate::self_map_tool::embedded_map() {
            crate::self_knowledge::inject(&mut messages, &text, map);
        }
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.clone() }],
            is_meta: false,
            origin: Origin::Operator,
        });
        // #878 review: the same opening drain `run_turn` does (`:1098`) — `SessionStart` and this
        // turn's `UserPromptSubmit` have already fired inside `begin_turn`, so their context is
        // waiting. Drained BEFORE the model's first call, after the prompt so the operator's words
        // still lead. Meta, so hook context is never read as the operator.
        messages.extend(
            held_observer
                .take_hook_context()
                .into_iter()
                .map(|text| Message {
                    role: Role::User,
                    // #377: the model sees a visible provenance frame, not raw text.
                    content: vec![ContentBlock::Text {
                        text: jack_core::hooks::hook_context_frame(&text),
                    }],
                    is_meta: true,
                    origin: Origin::Harness,
                }),
        );
        if let Some(session) = prep.session.as_mut() {
            if let Err(err) = session.record_prompt(&text) {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        }

        let started = Instant::now();
        // #690: every turn of a held session opens its own dedupe memo, so a recall answer is
        // never carried from one turn into the next.
        prep.sage.begin_turn();
        // #232: open the user turn before the tools run and close it after, scanning for changes
        // made outside the edit tools (a shell `sed`, `git checkout`) between checkpoints.
        let history_turn = prep.history.as_ref().map(|h| h.begin_turn());
        // #531: one held turn reports working now and idle when this iteration ends.
        let _herdr_turn = herdr.map(|state| state.turn());
        // #621: the pinned per-turn group is `system/init` → frames → `result`. The first turn's
        // `init` is the session preamble already written before this loop started; every turn after
        // it opens its own group here, so a two-turn session still emits exactly one `init` per
        // turn (`crates/jack-cli/tests/held_session.rs` pins that count).
        if preamble_written {
            let mut init = build_init(&prep, &permission);
            init.uuid = next_event_id(&mut seq);
            // Publish the advanced id BEFORE the observer writes anything: `next_event_id` bumped
            // `seq`, and the observer mints from the shared counter. Without this store the
            // observer would re-issue the id this `init` just consumed (a duplicate event id on
            // the wire), because the two would be counting from different values.
            stream_seq.store(seq, Ordering::Relaxed);
            if let Ok(line) = stream_json::system_init(&init) {
                emit_line(&line);
                publish(&line, herdr_stream);
            }
        }
        preamble_written = true;
        // #621: the same tee `-p` uses (#605) — the stream emitter alongside the lifecycle-hook
        // adapter, so `text_done`/`tool_call` frames are written WHILE the turn runs. The held
        // surface had no observer at all, which is why a killed session's log was empty.
        //
        // No hook adapter is armed on this surface (the held path never built one), so the
        // observer is passed directly rather than teed.
        // #661 item 2 (note 34806): a START marker before the held model run, matching the `-p`
        // path's `run-with-return-start`. A kill that lands while this request is in flight then
        // leaves a start line with no close, which names the step — the held path previously
        // emitted only after-the-fact lines, so a mid-turn kill left nothing new at all.
        // #678: a new turn is starting, so no frame describes it yet. Cleared BEFORE the request:
        // a signal that lands while this turn is still working must still write a stop frame
        // (nothing has reported for it). Only the park after a COMPLETED turn is silenced.
        held_result_written.store(false, Ordering::SeqCst);
        jack_core::exit_stage::log_start("held-run-with-return-start");
        let held_run_start = Instant::now();
        // #855: `busy` is raised for exactly the model run, so an inbound `say` between turns is
        // answered `busy` and an `interrupt` can tell "stopping" from "nothing to stop".
        #[cfg(feature = "live-transport")]
        if let Some((ib, _)) = &inbound {
            ib.turn_started();
        }
        let outcome = prep
            .agent
            .run_with_cancel(messages, Some(held_observer), Some(cancel.clone()))
            .await;
        #[cfg(feature = "live-transport")]
        if let Some((ib, _)) = &inbound {
            ib.turn_finished();
        }
        // The token is per turn and trips once, so a tripped one must not carry into the next.
        // `inbound` outlives the token, so it is re-pointed here — otherwise an `interrupt` during
        // the NEXT turn would trip a token nothing is running on.
        cancel = jack_core::CancelToken::new();
        if let Some((inbound, _)) = &inbound {
            inbound.retarget(&cancel);
        }
        match outcome {
            Ok(result) => {
                // #661 item 2: the held driver is the path the BENCHMARK takes
                // (`--input-format stream-json` → `main.rs:1875` → `run_held`), so the exit stages
                // that `run_turn` reports must be reported HERE too — otherwise every line this
                // MR adds describes a driver the timed-out trials never ran.
                jack_core::exit_stage::log_exit("held-run-with-return", held_run_start);
                // #678: the terminal frame for THIS completed turn is written HERE, before the
                // settle and before the loop parks on the next stdin frame. A harness that kills a
                // parked session at its limit now captures the answer and its usage; before this the
                // frame waited until the settle finished, so that window held nothing.
                //
                // The counts are the RUN-LEVEL pair from the #669 mirror (seeded from this turn's
                // own run), not a relay turn's: `result` is REPLACED by each relay below, so reading
                // the counts off it would report the last relay's spend as the whole run's.
                let (mut run_turns, mut run_usage) = prep.agent.run_counters().turns_and_usage();
                let answer_text = final_text(&result.messages);
                // #822: the held loop DOES have a verdict now. Its terminal record used to hardcode
                // `success` (#96), which meant a run that ended with a named deliverable still
                // missing — `TurnVerdict::Unverified` — was reported as a clean finish and exited 0.
                // The benchmark drives this path, so that is the arm where it mattered most.
                let answer_verdict = result.verdict(&prep.model);
                // #621: the seq is seeded from the shared observer counter so event ids stay
                // monotonic across the frames already on the wire and this terminal one.
                seq = stream_seq.load(Ordering::Relaxed);
                // #661 item 2: this write is unbounded and blocking on a pipe the harness may have
                // stopped draining (note 34643, B5); the marker names the step if a kill lands in it.
                jack_core::exit_stage::log_start("held-result-write-start");
                let held_result_write_start = Instant::now();
                emit_result(
                    &prep,
                    &result,
                    &answer_text,
                    started.elapsed().as_millis() as u64,
                    // #822: the turn's REAL verdict, not a hardcoded success (#96's shortcut). An
                    // unverified ending reaches the frame as `subtype: "error"` with its reason,
                    // which is what the benchmark's driver reads.
                    terminal_subtype(&result, answer_verdict),
                    &mut seq,
                    herdr_stream,
                    (run_turns, run_usage),
                );
                jack_core::exit_stage::log_exit("held-result-write", held_result_write_start);
                stream_seq.store(seq, Ordering::Relaxed);
                // #678: a result for this turn is on the wire, so a kill from here on must not
                // synthesize a second one (the signal arm consults this flag).
                held_result_written.store(true, Ordering::SeqCst);
                // #306: settle this turn's background work before the next stdin turn. The stream
                // observer is not reused for a relay turn (a relay is not the turn the caller asked
                // for, and its frames would arrive after this turn's `result`).
                //
                // #661 item 2: this settle step is a SECOND model run when a report is pending, and
                // it had no instrumentation at all — a run that died inside a relay turn looked
                // exactly like one that died in the answer turn. Bracketed on the same terms as the
                // answer run above.
                jack_core::exit_stage::log_start("held-settle-start");
                let held_settle_start = Instant::now();
                let (result, abandoned) = relay_background(
                    &prep,
                    result,
                    None,
                    &stream_seq,
                    herdr_stream,
                    &held_result_written,
                    &mut run_turns,
                    &mut run_usage,
                    started,
                )
                .await;
                jack_core::exit_stage::log_exit("held-settle", held_settle_start);
                // #232: persist the turn BEFORE the file-history scan. The external scan runs a
                // synchronous `git` subprocess; keeping it off the session-write path means a slow
                // or stalled scan can never prevent the reply from being recorded (a
                // --continue/--resume would then reload the prompt but lose the reply). The scan
                // stays best-effort.
                // #661 item 5 (note 34806): open the marker this block's error return closes. The
                // `failed=1` close below is only readable as "died INSIDE this step" if entry was
                // recorded; without this line the held path's failure line closed a bracket that
                // was never opened, and a kill inside the step still left no trace at all.
                jack_core::exit_stage::log_start("held-session-write-start");
                let held_session_write_start = Instant::now();
                if let Some(session) = prep.session.as_mut() {
                    // #520: the provider's model for this turn, not the configured one.
                    session.set_effective_model(result.last_turn.model.as_deref());
                    // #722: and this turn's own stop word.
                    session.set_turn_stop_reason(Some(result.last_turn.stop_word()));
                    for message in &result.messages[initial_len..] {
                        if let Err(err) = session.record_message(message) {
                            // #661 item 5 (note 34806): close the marker as FAILED, not absent.
                            jack_core::exit_stage::log_failed(
                                "held-session-write",
                                held_session_write_start,
                            );
                            eprintln!("error: session: {err}");
                            return ExitCode::from(1);
                        }
                    }
                    if let Err(err) = session.record_last_prompt(&text) {
                        jack_core::exit_stage::log_failed(
                            "held-session-write",
                            held_session_write_start,
                        );
                        eprintln!("error: session: {err}");
                        return ExitCode::from(1);
                    }
                }
                jack_core::exit_stage::log_exit("held-session-write", held_session_write_start);
                if let (Some(h), Some(turn)) = (prep.history.as_ref(), history_turn) {
                    if let Err(err) = h.end_turn(turn) {
                        eprintln!("error: file-history: {err}");
                    }
                    // A file changed outside the edit tools is not in the tracked set `end_turn`
                    // scans; flag the working tree's changes too so `/rewind` warns.
                    // #661 item 2: `external_changes` runs two `git` subprocesses with no timeout
                    // of their own — the one unbounded step on this path, so it gets a stage line.
                    // The marker is opened for the same reason `git-scan-start` is on the `-p`
                    // path: without it a kill inside the scan leaves no close line, which read
                    // exactly like a step that never started.
                    jack_core::exit_stage::log_start("held-git-scan-start");
                    let held_git_scan_start = Instant::now();
                    let external = crate::git::external_changes(&prep.cwd);
                    jack_core::exit_stage::log_exit("held-git-scan", held_git_scan_start);
                    if let Err(err) = h.note_external(turn, external) {
                        eprintln!("error: file-history: {err}");
                    }
                }
                let final_text = final_text(&result.messages);
                // #381: the held session's own ending seam — one turn just ended, and the next
                // starts only on the next stdin frame. A reply promising to continue once something
                // lands strands the driver exactly as it does in `-p`.
                note_promised_resume(&final_text, "this held turn is ending", true);
                // #640 stage 5: carry this turn's ending out of the loop, BEFORE `result.messages`
                // is moved below. A held session's task end is its stdin EOF, which is after the
                // loop, so the three facts the lesson write needs are the last completed turn's.
                // The set is a REPLACE rather than an append: a multi-turn session's task is the
                // session, and the ending that matters is the one it stopped on.
                last_ending = Some((
                    result.outcome.clone(),
                    result.verified,
                    final_text,
                    result.turns,
                ));
                // #822: and the ending's verdict, judged on the SETTLED result (the relay above may
                // have replaced it), so the exit is decided by the turn as it finally ended.
                last_verdict = Some(result.verdict(&prep.model));
                // #678: NO terminal frame is written here. Each completed turn already wrote its own
                // `result` before this settle ran (the answer turn), or inside the settle (a relay
                // turn) — so a frame here would be a SECOND one for the same turn, which both the
                // "one result per turn" pin and the ruling's exactly-one test forbid.
                messages = result.messages;
                if abandoned {
                    relay_abandoned = true;
                    break;
                }
            }
            Err(err) => {
                // #661 item 2 (note 34806): close the start marker as FAILED. A provider error
                // that ended the session and a process killed inside the request otherwise left
                // the same trace — an open `held-run-with-return-start` and nothing after it —
                // so the one word `failed=1` is what separates "the request returned an error"
                // from "the process died waiting for one".
                jack_core::exit_stage::log_failed("held-run-with-return", held_run_start);
                eprintln!("error: provider: {err}");
                return ExitCode::from(1);
            }
        }
    }

    // Normal exit (stdin EOF): unlink the socket + registry entry.
    peer.cleanup();
    // #711: the held session is exiting (EOF or an abandoned report), so a held submit must not
    // sleep through the held-retry schedule while the caller waits on the exit. Every exit-path
    // write below then spools a held answer to the outbox at once for the next session.
    prep.sage.begin_exit();
    // §13 (#303 S2): the held session's end is still a session end. A run that stopped because a
    // report was abandoned did not reach EOF on its own, so it is `other`, not `eof`.
    if let Some(capture) = &prep.memory {
        capture.record_session_end(if relay_abandoned { "other" } else { "eof" }, None);
    }
    // #640 stage 5: the WRITE half on the HELD driver. This is the path the benchmark takes
    // (`--input-format stream-json` → `run_held`, see `bench/tbench2-adapter/jack_agent.py`), and
    // before this it had no lesson write at all — so an agent-on arm scored a whole batch, failed
    // every task, and taught its store nothing. The `-p` driver reaches the same helper from its
    // own tail; the two callers share one implementation so the gates cannot diverge.
    //
    // EOF is the task end for a held session (`at_task_end` is `true` inside the helper), and the
    // ending is the last COMPLETED turn's — a session that never answered a frame has none, and
    // teaches nothing.
    if let Some((outcome, verified, final_state, turns)) = last_ending {
        if let Some(write) = write_task_end_lessons(&prep, &outcome, verified, turns, final_state) {
            // Reported, never fatal: silent when the gate is off (the `None` above).
            eprintln!("reasoning agent: {}", write.as_str());
            // #957: the fault text and the kept-old reason, as at the `-p` driver's tail.
            if let Some(detail) = write.detail_line() {
                eprintln!("{detail}");
            }
        }
    }
    // #714: the dense tier's counters, once per session and only when the switch is on. Same
    // contract as the other two drivers. This is the path the benchmark takes, so the line has to be
    // here or the arm's own runs would be the one place it never appears.
    prep.dense_exit
        .emit_once(prep.dense_exit_store.dense_exit_summary());
    // #710: the same exit count on the path the benchmark takes, or the arm's own runs would be the
    // one place drift is never counted.
    jack_core::language_guard::emit_session_exit(prep.agent.language_stats());
    // #725: the same exit counts on the path the benchmark takes, or the arm's own runs would be
    // the one place an empty-stream stall is never counted.
    jack_core::empty_stream::emit_session_exit(prep.agent.empty_stream_stats());
    // #711: one line, after the exit-path writes, saying how many facts are waiting in the durable
    // outbox for the next session. `begin_exit` above made every held submit in those writes
    // spool at once instead of sleeping through the held-retry schedule, so this is the count the
    // next session's startup drain will pick up.
    prep.sage.join_commit_worker();
    let queued = prep.sage.outbox_pending_on_exit();
    if queued > 0 {
        crate::notice_sink::emit(&format!(
            "memory: {queued} facts queued for the next session"
        ));
    }
    if relay_abandoned {
        ExitCode::from(1)
    } else {
        // #822: the exit follows the last completed turn's VERDICT, so an unverified ending leaves
        // the process non-zero and a driver keying on the code sees the task did not land. A
        // session that never completed a turn has no verdict and keeps the old exit 0 — there is
        // nothing to have left unverified.
        ExitCode::from(last_verdict.map_or(0, TurnVerdict::exit_code))
    }
}

/// Unlink the peer socket and registry entry on `SIGTERM` — the M6 gate's teardown asserts each
/// bound socket path is gone after the child is terminated (`docs/gates/m6-peer-gate.md` §3).
/// A terminating signal does not run destructors,
/// so the cleanup must be explicit.
///
/// #239: this handler OWNS the `sage_node` SIGTERM handler for a held session, and
/// `std::process::exit` skips the `detach_on_exit` in `main` — so the node teardown must run HERE
/// too, or a SIGTERMed held session leaks the node it started (the reported bug).
///
/// #329: "owns" is enforced, not assumed. Tokio's registration goes through
/// `signal_hook_registry`, which CHAINS to the `record_fatal_signal` handler `sage_node` armed —
/// so without [`crate::sage_node::yield_termination_to_peer`] both owners act and the watcher's
/// re-raise races this exit.
#[cfg(unix)]
pub(crate) fn spawn_peer_cleanup(peer: crate::peer::SessionPeer, stop_frame: Option<StopFrame>) {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
        return;
    };
    // #329: SIGINT (Ctrl-C) runs the SAME cleanup. Without this arm the process-wide `sage_node`
    // handler caught SIGINT, tore down only the SAGE node and re-raised — so the peer socket and
    // its discovery entry survived the process, and a peer that dialled the published path hit a
    // dead socket. Registered here exactly like SIGTERM: it OWNS that handler for a held session
    // (`yield_termination_to_peer` below — the registry CHAINS instead of replacing) and
    // `process::exit` skips `main`'s `detach_on_exit`, so the node teardown runs here
    // too. The in-flight turn is deliberately NOT awaited — jack-provider has no cancel token, so
    // joining a hung stream would deadlock; the signal ends the process with the conventional
    // status 130 (128+SIGINT).
    //
    // Armed BEFORE the inbox binds (`SessionPeer::paths` carries the two paths), so a socket a
    // peer can see always has an armed owner behind it. The teardown below is BOUNDED and a
    // second Ctrl-C is an escape hatch: "clean up then exit" is one blocking call away from the
    // hang this ticket was opened with.
    let sigint = signal(SignalKind::interrupt()).ok();
    // #329: the streams above are registered, so the peer arm is a live owner — stand the
    // `sage_node` watcher down for exactly the signals it owns BEFORE the socket can exist. Kept
    // next to the registrations so "registered" and "handed over" cannot drift apart.
    crate::sage_node::yield_termination_to_peer(sigint.is_some());
    // #678: the held `stream-json` surface is the one that exports a terminal-frame writer
    // (`stop_frame`), and a run there that ends on a signal must not report success — 143
    // (128+SIGTERM) is the same code `-p` gives (`stop_exit`), so a harness reading the status
    // cannot mistake a killed trial for a finished one. The interactive surface passes `None` and
    // keeps its pinned exit 0 (`tui_pty.rs`, "SIGTERM must run the bounded peer teardown and exit
    // 0"), so this cannot move a behaviour that test already fixes.
    let sigterm_code = if stop_frame.is_some() { 143 } else { 0 };
    tokio::spawn(async move {
        // A failed SIGINT registration must not cost us the SIGTERM arm: fall back to it alone.
        let mut sigint = sigint;
        let code = if let Some(sigint) = sigint.as_mut() {
            tokio::select! {
                _ = sigterm.recv() => sigterm_code,
                _ = sigint.recv() => 130,
            }
        } else {
            sigterm.recv().await;
            sigterm_code
        };
        // #329: both streams stay registered after the select above resolves, so a SECOND Ctrl-C
        // lands in `sigint` and is never read unless this arm polls it — without it a wedged
        // teardown would be unkillable by the very signal that asked it to stop.
        let second_signal = async {
            match sigint.as_mut() {
                Some(sigint) => {
                    let _ = sigint.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        // The cleanup is blocking (two unlinks, then the node's start lock), so it runs on the
        // blocking pool: the deadline and the second signal must preempt the WAIT for it, which an
        // inline blocking call could not be interrupted out of.
        let teardown_peer = peer.clone();
        let teardown = async move {
            let _ = tokio::task::spawn_blocking(move || {
                teardown_peer.cleanup();
                crate::sage_node::detach_on_exit();
            })
            .await;
        };
        let code = teardown_window(teardown, second_signal, SIGNAL_TEARDOWN_DEADLINE, code).await;
        // #621: the held session's terminal `result` frame, written AFTER the teardown (so it is
        // the last line the trial's log carries) and BEFORE `process::exit` (which skips the
        // ordinary epilogue, so nothing else would write it). `None` on the interactive path, which
        // has no stream to report on.
        if let Some(stop_frame) = stop_frame {
            stop_frame.emit();
        }
        std::process::exit(code);
    });
}

/// Non-unix builds have no `SIGTERM`; the socket lifecycle is unix-only (`m6-peer-gate.md` §6).
#[cfg(not(unix))]
pub(crate) fn spawn_peer_cleanup(_peer: crate::peer::SessionPeer, _stop_frame: Option<StopFrame>) {}

/// How long a terminating signal's teardown may run before the process exits anyway (#329).
///
/// Bounded because the teardown is filesystem work (two unlinks, then the node's start lock): a
/// wedged unlink must not turn Ctrl-C into the hang this ticket was opened with.
#[cfg(unix)]
const SIGNAL_TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// Race a signal-triggered teardown against its deadline and a second terminating signal, then
/// return the exit code for the caller to hand to `process::exit`.
///
/// `process::exit` stays OUT of this seam so all three paths are proven by futures alone — no
/// production test hook (`JACK_*` delay knob) in the shipped binary (#329): a normal teardown
/// returns at once, a wedged one returns at `deadline`, and a second signal returns before either.
#[cfg(unix)]
async fn teardown_window<C, E>(
    teardown: C,
    second_signal: E,
    deadline: std::time::Duration,
    code: i32,
) -> i32
where
    C: std::future::Future<Output = ()>,
    E: std::future::Future<Output = ()>,
{
    tokio::select! {
        _ = teardown => code,
        // A second Ctrl-C is the escape hatch: no teardown wait, no deadline.
        _ = second_signal => code,
        _ = tokio::time::sleep(deadline) => code,
    }
}

/// #329: the three teardown paths, proven deterministically and without raising a signal.
///
/// The seam is a future pair, so each arm is a plain test — and each arm REDS when its constraint
/// is removed: delete the deadline arm and (a) trips the outer timeout, delete the second-signal
/// arm and (b) waits out a 60s deadline, delete the teardown arm and (c) does too.
#[cfg(all(test, unix))]
mod teardown_tests {
    use super::*;

    /// (a) A teardown that never completes still returns — AT the deadline.
    #[tokio::test]
    async fn a_wedged_teardown_returns_at_the_deadline() {
        let deadline = std::time::Duration::from_millis(50);
        let started = Instant::now();
        let code = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            teardown_window(
                std::future::pending::<()>(),
                std::future::pending::<()>(),
                deadline,
                130,
            ),
        )
        .await
        .expect("a wedged teardown must exit at the deadline, not hang the signal");
        assert_eq!(code, 130);
        assert!(
            started.elapsed() >= deadline,
            "returned before the deadline: {:?}",
            started.elapsed()
        );
    }

    /// (b) A second signal returns before the teardown finishes — and before the deadline.
    #[tokio::test]
    async fn a_second_signal_returns_before_the_deadline() {
        let code = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            teardown_window(
                std::future::pending::<()>(),
                std::future::ready(()),
                std::time::Duration::from_secs(60),
                130,
            ),
        )
        .await
        .expect("a second signal must not wait out the teardown deadline");
        assert_eq!(code, 130);
    }

    /// (c) A normal teardown returns at once, and the signal's code passes through.
    #[tokio::test]
    async fn a_normal_teardown_returns_immediately() {
        let code = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            teardown_window(
                std::future::ready(()),
                std::future::pending::<()>(),
                std::time::Duration::from_secs(60),
                0,
            ),
        )
        .await
        .expect("a completed teardown must not wait out the deadline");
        assert_eq!(code, 0, "the caller's signal code must pass through");
    }
}

/// #610 Stage 1: fold a resumed session's TODO list back in from the persisted graph.
///
/// Stage 1's resumability promise is that a kill + restart recovers the task **from the graph**,
/// with no transcript replay. The write half is `TodoWrite`'s journal (MR 3); this is the read
/// half. The list arrives as a meta turn rather than a fabricated tool call, so a model sees it the
/// same way it sees the #304 agent-type reminder.
///
/// Idempotent on purpose: a history that already carries the note is left alone. A resume that
/// re-folds would otherwise append a copy per resume to a transcript that is itself growing.
/// `None` (an unpersisted run) and an empty journal both inject nothing, so a fresh session stays
/// byte-identical to what it was before this wiring.
pub(crate) fn restore_todos_from_graph(messages: &mut Vec<Message>, graph_path: Option<&Path>) {
    let Some(path) = graph_path else {
        return;
    };
    // #120: BEFORE the idempotency guard, not after. A session resumed a second time already
    // carries the note from the first resume, so the guard would skip the reclaim — and the row
    // the second kill left `running` would stay live in the graph: reported to the model as work
    // in flight, and CAS-refused for the rest of its lease. Reclaiming is about the GRAPH, which
    // every resume needs; the note is about the TRANSCRIPT, which only the first resume needs.
    reclaim_dead_leases(path, resume_plans());
    let already = messages.iter().any(|message| {
        message.is_meta
            && message.content.iter().any(|block| match block {
                ContentBlock::Text { text } => text.contains(jack_graph::RESTORED_TODOS_HEADER),
                _ => false,
            })
    });
    if already {
        return;
    }
    // A journal that cannot be read is not a failure of the resume: the transcript is still the
    // record of what happened, and refusing the run over a hand-edited graph would make the
    // recovery path less available than the thing it recovers. An unreadable graph therefore
    // restores nothing and says so on stderr.
    let restored = match jack_graph::Journal::new(path).replay() {
        Ok(graph) => graph.resumable_todos(),
        Err(err) => {
            eprintln!(
                "warning: #610: could not read the task graph at {}: {err}",
                path.display()
            );
            None
        }
    };
    let Some(text) = restored else {
        return;
    };
    messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
        origin: Origin::HarnessContinuation,
    });
}

/// #246: does a resumed session restart the plan it finds, or leave it paused?
///
/// Off by default, because the restart IS the defect: a resumed row re-opened behind a NEW brief
/// races the brief for the same worktree and branch — both push, CI goes red, and neither knows
/// about the other. `JACK_RESUME_PLAN=1` says the operator wants the dead plan continued instead,
/// which is the pre-#246 behaviour.
///
/// Lives here rather than in `interactive` because `interactive` is `#[cfg(feature = "tui")]` and
/// `restore_todos_from_graph` is not gated.
fn resume_plans() -> bool {
    resume_plans_from(|key| std::env::var(key).ok())
}

/// [`resume_plans`] over an injected lookup, so it is testable without the shared environment.
fn resume_plans_from(get: impl Fn(&str) -> Option<String>) -> bool {
    match get("JACK_RESUME_PLAN") {
        Some(value) => {
            let value = value.trim().to_ascii_lowercase();
            !matches!(value.as_str(), "" | "0" | "false" | "off" | "no")
        }
        None => false,
    }
}

/// Reclaim leases whose holder process is gone, before a resumed session is handed the list (#120).
///
/// The pool sweeps too, but only when it starts — and the note is rendered strictly earlier, so
/// without this the first thing a resumed model reads is "~" against work whose process was killed
/// an instant ago. Worse, the row is also still CAS-refused for the rest of a 90 s lease, so the
/// resume both reports a dead subtask as live and cannot restart it.
///
/// The claimed state is rewritten in the **journal**, not just the lease directory: a swept row's
/// subtask goes to `Paused` (or `Open` under `resume_plans`, #246), exactly as the pool's own sweep
/// records it. Best-effort by design — a resume must not fail because the claims dir is unwritable,
/// and every doubt leaves the old state in place rather than inventing a state for a row somebody
/// may still hold.
fn reclaim_dead_leases(graph_path: &Path, resume_plans: bool) {
    let claims = jack_graph::claims::Claims::new(graph_path.with_extension("claims"));
    let journal = jack_graph::Journal::new(graph_path);
    let mut paused = 0usize;
    let mut resumed = 0usize;
    let mut parked_bg = 0usize;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    // #285: stamp the session start BEFORE anything below re-opens a row, so both land at the same
    // millisecond. The agent's arrival quarantine measures staleness against this stamp, so the
    // rows re-opened here are current and an EXPLICIT resume survives it, while rows from an older
    // plan stay older than the session and are paused. Stamping at the arrival instead would be one
    // instant too late — these re-opens are already journalled by then.
    //
    // Best-effort like the rest of this function: a resume must not fail on an unwritable journal.
    let _ = journal.stamp_arrival(now_ms);
    // The sweep drops the claim files of dead holders. Ignore its returned list: the derivation
    // below is a superset, and it must also catch the row that has NO claim file at all.
    let _ = claims.sweep(now_ms);
    let Ok(graph) = journal.replay() else {
        return;
    };
    for node in graph.nodes() {
        if node.kind != jack_graph::NodeKind::Subtask {
            continue;
        }
        let state = graph.state(&node.id);
        // #977: the child of any row parked in the background is gone with the restart, so its park
        // marker stops standing. This runs on both arms below — a row re-opened by `JACK_RESUME_PLAN`
        // must not still carry a marker for a helper that will never report, and a row left `Paused`
        // must stop reading as "running in the background" (it is now waiting on the operator). A row
        // with no marker is a no-op, so calling it here is cheaper than two conditionals.
        if graph.state(&node.id) == Some(jack_graph::NodeState::Paused) {
            let _ = jack_core::graph_workers::end_parked_marker(&journal, &graph, &node.id, now_ms);
        }
        // #246: a row an EARLIER resume already paused is re-opened here when the operator asks for
        // the plan. Without this arm the switch would only ever work on the one resume that first
        // saw the row `Running`: it is `Paused` from then on, so every later resume would skip it
        // and `JACK_RESUME_PLAN=1` would silently never take effect. Checked before the state guard
        // below, which would otherwise `continue` past it.
        if resume_plans && state == Some(jack_graph::NodeState::Paused) {
            if journal
                .append(&jack_graph::GraphEvent::State {
                    id: node.id.clone(),
                    state: jack_graph::NodeState::Open,
                    ts: now_ms,
                })
                .is_ok()
            {
                resumed += 1;
            }
            continue;
        }
        // #973: a row PARKED by promotion — it was moved to the background and its own child was
        // still running when the session ended. At a resume that child's process is gone, so the
        // state's promise ("still running out of sight") is no longer true, but nothing brings the
        // row back on its own and it HOLDS the sequence behind it. It stays `Paused` — restarting a
        // plan behind a new brief is exactly the defect #246 is about — and it is counted so the
        // note below names it instead of leaving the operator to wonder why nothing moves.
        //
        // After the `resume_plans` arm above: with `JACK_RESUME_PLAN=1` the operator has asked for
        // the plan to continue, and the row is re-opened there like any other paused row.
        if state == Some(jack_graph::NodeState::Paused)
            && graph.nodes().any(|marker| {
                marker.id.contains("#parked-")
                    && marker
                        .fields
                        .get("subtask")
                        .and_then(serde_json::Value::as_str)
                        == Some(node.id.as_str())
            })
        {
            parked_bg += 1;
            continue;
        }
        if state != Some(jack_graph::NodeState::Running) {
            continue;
        }
        // A `running` row with a live lease is genuinely in flight — leave it alone. Anything else
        // (a dead holder's file the sweep just removed, or no file at all) is stale: the state was
        // written by a process that is gone.
        //
        // #246: that used to go straight back to `Open`, which made the dead plan instantly
        // dispatchable — so the first loop iteration of a resume restarted it in the background,
        // beside whatever brief the user was actually typing, and the two pushed to one branch.
        // Now it is `Paused` unless the operator opted into resuming plans. A paused row is
        // invisible to the frontier, still listed in the restored note, and says so on stderr.
        match claims.holder(&node.id) {
            Ok(Some(_)) => {}
            _ => {
                let state = if resume_plans {
                    jack_graph::NodeState::Open
                } else {
                    jack_graph::NodeState::Paused
                };
                if journal
                    .append(&jack_graph::GraphEvent::State {
                        id: node.id.clone(),
                        state,
                        ts: now_ms,
                    })
                    .is_ok()
                {
                    if resume_plans {
                        resumed += 1;
                    } else {
                        paused += 1;
                    }
                }
            }
        }
    }
    if let Some(note) = parked_resume_note(parked_bg) {
        eprintln!("{note}");
    }
    if paused > 0 {
        eprintln!(
            "note: #246: {paused} subtask(s) were interrupted by the last restart and are PAUSED — \
             they will not run on their own. Set JACK_RESUME_PLAN=1 to run them, or leave them \
             paused and ask for what you want."
        );
    }
    if resumed > 0 {
        eprintln!("note: #246: JACK_RESUME_PLAN=1: {resumed} paused subtask(s) resumed.");
    }
}

/// The #973 line for rows a promotion parked in the background and left behind (#246: never silent).
///
/// Told apart from an interrupted row because the thing that is gone is the CHILD, not the row's own
/// process — and because such a row HOLDS the sequence behind it, so the operator has to be able to
/// see why nothing starts. `None` when there is nothing to say, so the caller writes no empty line.
#[must_use]
fn parked_resume_note(parked: usize) -> Option<String> {
    (parked > 0).then(|| {
        format!(
            "note: #973: {parked} subtask(s) were moved to the BACKGROUND and the session ended \
             before their child reported — the child is gone with the restart, so those rows stay \
             PAUSED and nothing behind them starts. Set JACK_RESUME_PLAN=1 to run them, or ask for \
             them by name."
        )
    })
}

/// #611 Stage 2: seed the session's root `goal` node from its task prompt.
///
/// RFC #609 §2 defines the goal as **the task prompt**, and the drivers are the only place that
/// holds one — `prepare` builds the tools and the agent before any prompt is known, and the
/// interactive host learns it only when the operator submits. So this is called from the driver,
/// once, before the session's first turn.
///
/// This is what makes the branch trigger reachable at all. `Frontier::of` counts in-flight
/// subtasks **per unsatisfied goal**, so a graph with no goal yields `ready_total() == 0`,
/// `branches()` is false, and `decide` reports `Collapse` forever — the planner would be armed and
/// structurally unable to fire. Worse, `TodoWrite`'s `write_through` only writes a `spawns` edge
/// when a goal already exists (jack-tools/src/todo.rs), so without this the subtasks are never even
/// anchored.
///
/// No-ops when:
/// * the run is unpersisted (no journal, nothing to seed),
/// * the graph pilot is off (`JACK_GRAPH=0`, or a falsy pre-#609 alias) — a run that opted out
///   writes **nothing** it did not write before,
/// * the journal already holds a goal (a resumed session — `seed_goal` replays first).
///
/// Best-effort: a journal that cannot record its goal leaves the planner declining, and a turn must
/// never fail over an optional inference.
pub(crate) fn seed_planner_goal(graph_path: Option<&Path>, prompt: &str) {
    if !jack_core::planner::PlannerSettings::from_env().planner {
        return;
    }
    let Some(path) = graph_path else {
        return;
    };
    if let Err(err) = jack_graph::Journal::new(path).seed_goal(prompt, 0) {
        eprintln!(
            "warning: #611: could not seed the root goal at {}: {err}",
            path.display()
        );
    }
}

/// #640 stage 5 / #704: the end-of-task view of the journal, read **once**.
///
/// Two facts are needed at the same seam and both come from the same replay: the choice lines the
/// lesson rewrite reads (stage 5), and the inert-consult tally the summary reports (#704). Replaying
/// twice would double the read and, worse, let the two disagree if the journal moved between them —
/// so one `replay()` feeds both, and the summary cannot describe a different run than the rewrite
/// was handed.
///
/// Shared by both drivers rather than written twice: a second inline copy is how `-p` and the held
/// session would come to disagree about what a "choice" is, and the rewrite's input is the thing the
/// whole stage is measured on. Best-effort — an unpersisted run, a journal that cannot be replayed,
/// or a graph holding no choices all yield [`TaskGraphFacts::default`], which the rewrite renders
/// as "no route was recorded" rather than as "nothing was tried".
///
/// **Load-bearing: this opens and reads the journal.** A caller must therefore test the reasoning
/// gate BEFORE reaching it (see [`write_task_end_lessons`]), or a default-off launch would touch a
/// file the run before this feature never opened — which is exactly the byte-identity claim stage 5
/// makes.
fn task_graph_facts(graph_path: Option<&Path>) -> TaskGraphFacts {
    let replayed = graph_path.and_then(|path| jack_graph::Journal::new(path).replay().ok());
    let Some(graph) = replayed else {
        return TaskGraphFacts::default();
    };
    TaskGraphFacts {
        choices: graph
            .choices()
            .iter()
            .map(jack_core::reasoning::ChoiceLine::from_record)
            .collect(),
        // A pick says what the agent CHOSE; this says whether choosing it worked. The two are
        // separate journal records that arrive at different times, and only this one can name the
        // step that failed.
        progressed: graph
            .choice_outcomes()
            .iter()
            .map(|outcome| (outcome.seq, outcome.progressed))
            .collect(),
        inert: Some(graph.inert_counts()),
    }
}

/// What the end-of-task replay yields (#704): the rewrite's input and the summary's tally.
///
/// `Default` is the "could not read the journal" value, and its `inert` is deliberately `None`
/// rather than an all-zero tally. Zeroes render as `inert=0/0`, which reads as "this arm consulted
/// nothing and diluted nothing"; `None` renders as `inert=unreadable`, which is the truth. The two
/// are indistinguishable from outside the process today, which is the defect #704 was filed for.
#[derive(Default)]
struct TaskGraphFacts {
    /// The choice lines the lesson rewrite reads (§640 stage 5).
    choices: Vec<jack_core::reasoning::ChoiceLine>,
    /// #752 candidate 1: `(seq, progressed)` for every RESOLVED choice — the witness a
    /// `ChoiceRecord` cannot carry. This is what tells the rewrite which step failed and what later
    /// step got the run moving again, instead of asking it to infer a verdict from the picks.
    progressed: Vec<(u64, bool)>,
    /// The inert-consult tally (#640 note 36788), or `None` when the journal could not be replayed.
    ///
    /// `None` and not an all-zero [`jack_graph::InertCounts`], because the derive's zero would
    /// render as `inert=0/0` — "this arm consulted nothing and diluted nothing" — where the truth
    /// is that the journal was never read. The distinction is the whole point of the field.
    inert: Option<jack_graph::InertCounts>,
}

/// #704: **the one end-of-task summary line**, rendered as plain `key=value` fields.
///
/// Issue #704's first gap: the reasoning module made no diagnostic call at all, so from a container
/// "the agent was armed and found nothing" and "the agent never ran" produced the same log. This is
/// the line that tells them apart, and it names every switch a #640 smoke trial is supposed to prove
/// reached the process: the run kind, the steer register, whether the turn verified, what the lesson
/// write did, the decision counters the loop itself wrote, and how much of the run's consulting was
/// inert.
///
/// ## Why the gate-off case is a silence, and why that is the evidence
///
/// An off arm reaches neither line: [`write_task_end_lessons`] tests the switch **before** it reads
/// the journal or renders anything, so a default-off launch touches nothing and writes nothing —
/// stage 5's byte-identity claim, intact. That silence is what makes the positive arm *evidence*
/// rather than decoration: the same run with the gate off still has a debug file (holding the
/// startup line), so the ABSENCE of a summary proves the line came from the reasoning path and not
/// from `--debug` merely being on. The negative twin in `reasoning_decision_log_704` is that arm.
///
/// A pure function of its arguments so the line's exact shape is testable without a `Prepared`, a
/// provider, a store or a journal — which is what keeps this cheap to pin.
///
/// Nine arguments, and every one of them is a separate fact the line must report. Bundling them
/// into a struct would move the same nine fields behind a name without making the call harder to
/// read, and the unit test would then build the bundle instead of passing what it means to assert.
///
/// `model` joined the list for #721, and it is not decoration: the directive counts are only
/// readable **per model**, because the finding behind the issue is that one model answers with an
/// option's NAME where the grammar wants its letter. A run cannot attribute `directives_malformed`
/// to anything without saying which model produced it.
#[allow(clippy::too_many_arguments)]
fn task_end_summary(
    kind: jack_core::reasoning::RunKind,
    steer: jack_core::reasoning::SteerMode,
    verified: bool,
    write: &jack_core::reasoning::LessonWrite,
    tally: jack_core::reasoning::DecisionTally,
    inert: Option<&jack_graph::InertCounts>,
    choices: usize,
    scope: &jack_core::reasoning::LessonScope,
    model: &str,
) -> String {
    let generation = match write.stored_generation() {
        Some(number) => number.to_string(),
        None => "-".to_string(),
    };
    // `-` rather than `0`, for the same reason as `generation`: a run that stored nothing must not
    // report that it stored an empty set.
    let lessons_written = match write.stored_lessons() {
        Some(number) => number.to_string(),
        None => "-".to_string(),
    };
    // #957: WHY the two non-obvious outcomes happened, on the line itself. `write=store-failed`
    // alone made every store fault identical and `write=kept-old` alone made a ladder a model could
    // not satisfy read like a trigger that never fired. The summary is one space-separated line, so
    // the text is folded to spaces rather than left to break it.
    let write_reason = match write.detail_line() {
        Some(detail) => detail
            .trim_start_matches("reasoning agent: ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        None => "-".to_string(),
    };
    // A run that reaches here IS armed (see the caller), so the journal fields always describe a
    // read. `None` is the journal that could not be replayed, and it says `unreadable` rather than a
    // flattering `0/0` — "consulted nothing" and "was never read" must not render the same.
    let choices_word = choices.to_string();
    let mut inert_word = "unreadable".to_string();
    let mut share_word = "-".to_string();
    let mut reasons = "-".to_string();
    if let Some(counts) = inert {
        inert_word = format!("{}/{}", counts.inert, counts.consults);
        if let Some(percent) = counts.share() {
            share_word = format!("{:.0}%", percent * 100.0);
        }
        if !counts.by_reason.is_empty() {
            reasons = counts
                .by_reason
                .iter()
                .map(|(reason, count)| format!("{reason}:{count}"))
                .collect::<Vec<_>>()
                .join(",");
        }
    }
    format!(
        // One line, single-spaced: a smoke trial greps these `key=value` fields, and a collapsed
        // continuation would put a run of blanks inside the line it greps. The counters are the
        // `Arc` the loop wrote into, so `consulted=1` here and `kind=consulted` on the decision line
        // are ONE reading of one counter, which is the whole claim the seeded arm makes.
        "jack: reasoning: turn-summary kind={} steer={} verified={} model={} consults={} \
         consulted={} declined={} abandoned={} store_failed={} steers={} stop_refused={} \
         stop_swapped={} stop_force={} {} \
         lessons_written={} write={} write_reason={} generation={} choices={} inert={} share={} reasons={} \
         scope={} role={}",
        kind.as_str(),
        steer.as_str(),
        verified,
        // `-` for a run with no model, for the same reason as `generation`: an empty field would
        // read as a model named nothing, and a count against it would be unattributable.
        if model.trim().is_empty() { "-" } else { model },
        tally.consults,
        tally.consulted,
        tally.declined,
        tally.abandoned,
        tally.store_failed,
        tally.steers,
        // #318: the stop rule's two halves. Always present, so an OFF run's zero is the A/B arm
        // rather than a field the reader has to know is missing.
        tally.stop_refused,
        tally.stop_swapped,
        tally.stop_forced,
        // #721: the four directive counts, rendered by their own type so the field set and the
        // counters cannot drift apart.
        tally.directives.to_fields(),
        lessons_written,
        write.as_str(),
        write_reason,
        generation,
        choices_word,
        inert_word,
        share_word,
        reasons,
        scope.domain,
        scope.role,
    )
}

/// #640 stage 5: **the one end-of-task lesson write**, called by all three drivers.
///
/// The `-p` driver, the held session and the live interactive host reach the end of a task from
/// three different places, and before this helper the first one wrote, then the second. That left
/// the stage inert on each driver in turn — first the benchmark's own path
/// (`--input-format stream-json` → [`run_held`], see `bench/tbench2-adapter/jack_agent.py`), then
/// the interactive surface an operator actually runs (#825) — so a measured arm could report "the
/// agent learned nothing" while the write path was never entered once.
///
/// This wrapper is the [`Prepared`] shape the two batch drivers use; [`task_end_lessons`] below is
/// the same write over bare handles, for the interactive host, which builds its agent inline and has
/// no `Prepared` to hand over. Both reach one implementation so the gates cannot diverge.
///
/// ## The two gate tests, in this order
///
/// 1. `prep.reasoning` is `None` only when the window could not be armed at all — then there is
///    nothing to write with and the answer is `None`, not a skip: an absent window is not a
///    decision by the switch.
/// 2. `settings().is_on()` is the switch itself, tested **below** and again inside
///    `record_task_end`. The second test is load-bearing: [`task_graph_facts`] replays the graph
///    journal, so without it a default-off run would still open and read a file the run before this
///    feature never touched. An ordinary launch must touch nothing.
///
/// `at_task_end` is `true` for every caller because in each one the process or session end IS the
/// task end: `-p` is one task, a held session's ending is its stdin EOF, and the interactive
/// session's is its exit. `rewrites_this_task` is 0 because the trigger's own cap allows one rewrite
/// here and no driver rewrites a second time.
///
/// The returned [`jack_core::reasoning::LessonWrite`] is for the caller's line and is never fatal:
/// a lesson write is an optimisation, and a store fault must not fail the run it was learning from.
///
/// #704: this helper is also the ONE emitter of the end-of-task summary, for the same reason the
/// write itself is shared — two emitters would eventually disagree about which switches were armed.
/// The line goes to the debug sink (silent unless `--debug`/`--debug-file` installed), so stdout,
/// stderr and every frame stay byte-identical to a run without it.
fn write_task_end_lessons(
    prep: &Prepared,
    outcome: &TurnOutcome,
    verified: bool,
    turns: u32,
    final_state: String,
) -> Option<jack_core::reasoning::LessonWrite> {
    task_end_lessons(
        prep.reasoning.as_ref()?,
        prep.graph_path.as_deref(),
        outcome,
        verified,
        turns,
        final_state,
    )
}

/// The same write, over the bare handles rather than a whole [`Prepared`] (#825).
///
/// The `-p` and held drivers reach the write through their `Prepared`; the live interactive host
/// builds its agent inline and has no `Prepared` to hand over. Before this split the two batch
/// drivers wrote and the interactive one never called the path at all, so an operator-armed live
/// lane consulted all session and then dropped every ending — the store learned nothing while the
/// trace still read as armed.
pub(crate) fn task_end_lessons(
    window: &jack_core::reasoning::ReasoningWindow,
    graph_path: Option<&Path>,
    outcome: &TurnOutcome,
    verified: bool,
    turns: u32,
    final_state: String,
) -> Option<jack_core::reasoning::LessonWrite> {
    // Tested FIRST, before the journal is touched and before a line is rendered: an off arm reads
    // nothing and says nothing, so a default-off launch stays byte-identical (see the docs).
    if !window.settings().is_on() {
        return None;
    }
    let settings = window.settings();
    // Read off the settings, NOT re-resolved from the environment: `from_env` already resolved it
    // once, and the exploration gate consulted that same field mid-run. A second env read could
    // disagree with what already steered the task (#788, one environment, one reading).
    let kind = settings.run_kind;
    let facts = task_graph_facts(graph_path);
    // Counted BEFORE the vec is moved into the rewrite, so the line describes the input it was
    // actually given rather than a second reading of the journal.
    let choices = facts.choices.len();
    // #752 candidate 1: the outcome-grounded evidence, built ONLY when its switch is on. Off, no
    // evidence is constructed and the rewrite renders byte for byte what it rendered before — the
    // same default-off discipline every switch in this feature keeps.
    //
    // The failure text is the ending's own plain-English sentence, not a tool message: the journal
    // records `progressed` per choice and no error string, so `failure_detail` is the one honest
    // account of WHY the run ended the way it did. A recovery run that never failed has none.
    let evidence = if settings.outcome_grounded_rewrite {
        jack_core::reasoning::AttemptEvidence::from_run(
            &facts.choices,
            &facts.progressed,
            outcome.failure_detail(turns),
        )
    } else {
        None
    };
    let write = window.record_task_end(
        kind,
        outcome,
        verified,
        true,
        0,
        final_state,
        // A wall with no measured waste answers `not counted` rather than `0`: neither driver
        // counts a route, and a rendered `0` would read as "nothing was wasted", which a failed run
        // cannot claim.
        "not counted".to_string(),
        facts.choices,
        evidence,
        // #752 candidate 2: the per-step witnesses the code-side count fill totals. Handed over
        // unconditionally because no layout renders them — with the fill's switch off the message
        // and the stored set are byte for byte what they were.
        Some(facts.progressed),
    );
    jack_provider::debug::log(&task_end_summary(
        kind,
        settings.steer,
        verified,
        &write,
        // The SAME `Arc` the loop consulted into, read at the end: this is what makes
        // `consulted=N` a statement about the run rather than a second, separate count.
        window.decision_counters().tally(),
        facts.inert.as_ref(),
        choices,
        window.scope(),
        window.model(),
    ));
    Some(write)
}

/// Everything a session needs, wired once and reused across its turns.
struct Prepared {
    agent: Agent,
    session: Option<Session>,
    cwd: PathBuf,
    config_home: PathBuf,
    model: String,
    session_id: String,
    /// #610 Stage 1: where this session's persisted task graph lives, or `None` for an unpersisted
    /// run (no session id to name the file after). The drivers read it at session start to restore
    /// a resumed plan; the `TodoWrite` journal points at the same path.
    graph_path: Option<PathBuf>,
    /// #640 stage 5: the SAME window handed to the agent, kept so the driver can write the lesson
    /// generation at task end — the one moment the run's ending is known, and a moment that is
    /// outside the loop. `Clone` shares the `Arc`s (provider, similarity, store), so the write and
    /// the mid-run consults see one store and one live set. `None` only when the window could not be
    /// armed at all; with `JACK_REASONING_AGENT` off the window is present but inert, and
    /// `record_task_end` refuses on the gate, so an ordinary launch writes nothing.
    reasoning: Option<jack_core::reasoning::ReasoningWindow>,
    tool_names: Vec<String>,
    /// This session's file-edit history (#232), shared with the `Edit`/`Write` tools (each edit
    /// snapshots the file's pre-edit bytes) and closed once per user turn by the driver, which
    /// scans for changes the tools did not make. `None` when the store could not be opened.
    history: Option<Arc<jack_tools::SessionHistory>>,
    /// This session's peering identity, set once the inbox binds (run_held); read by the
    /// outbound `SendMessage to:"uds:…"` transport.
    peer_identity: Arc<OnceLock<crate::peer::PeerIdentity>>,
    /// #876: the inbound peer inbox state — one item per delivered message, each with its own
    /// identity and state. The listener records arrivals and writes the receipt, the agent folds
    /// unpresented items into the next request, and a reply that reaches the peer marks them
    /// answered. Created in `prepare`, so the same state reaches all three.
    peer_inbox_state: jack_core::peer_inbox::PeerInboxState,
    /// This session's lifecycle-hook seam (#256). Armed once here and shared: the `Agent` runner
    /// gets a clone for the subagent pair, the `-p` driver fires the turn-loop quartet over this.
    hooks: jack_core::hooks::SubagentHookSeam,
    /// §13 (#303 S2): the same capture the agent holds, kept for the session-end lifecycle
    /// observation. `None` when no bridge was reachable at startup.
    memory: Option<jack_core::MemoryCapture>,
    /// #690: the ONE session surface the tools and the decisions tier were registered over. The
    /// drivers keep it so they can open each turn on it (`begin_turn`), which is what scopes the
    /// dedupe memo to a turn. The same `Arc` as the copies inside those tools, so this clears theirs.
    sage: crate::sage::SageSurface,
    /// #306 S1 (headless half): the same channel the lead folds and the background dispatcher
    /// deposits into. The `-p` driver keeps the process alive until it is empty.
    reports: NotificationChannel,
    /// #306 S1: the spawn registry, so `-p` also waits for a child that has not finished yet.
    tasks: Arc<jack_core::TaskRegistry>,
    /// #306 S2: woken by [`jack_core::TaskRegistry::on_change`] so the headless wait stops
    /// sleeping the instant the registry settles a child — after the dispatcher has deposited
    /// its report — instead of polling the queue.
    relay_wake: Arc<tokio::sync::Notify>,
    /// #468: the queued-prompt channel the `-p` driver deposits drained team-inbox text on. The
    /// agent holds a clone (`with_queued_prompts`), so the text is injected at the same turn seam
    /// an interactive steer uses; the driver keeps this handle to tell "an autonomous turn is
    /// owed" from "the run is over".
    prompts: jack_core::PromptQueue,
    /// #467: monitors this session is still watching. `TaskRegistry::running()` is 0 for a live
    /// monitor (it is deliberately not a registry entry — see `monitor_relay`'s module docs), so
    /// without this the end-of-run predicate is false the instant the turn settles and `-p` exits,
    /// killing the script and the wake the tool result just promised.
    monitors: crate::monitor_relay::PendingMonitors,
    /// #661 MR review item 4: the same sink `monitors` counts, kept so the hold heartbeat can name
    /// the watches behind `monitors=N` — `live()` is the sink's own set, which is what the tool, the
    /// TUI count and the stop path already read. Held as the trait object rather than the concrete
    /// [`crate::monitor_relay::MonitorRelay`] because that is the handle already in scope here and
    /// `live()` is the only method this needs; nothing about the wiring changes, and the count and
    /// the names therefore cannot disagree.
    monitor_watches: Arc<dyn jack_tools::MonitorSink>,
    /// #298: the background-shell seam, kept so a resumed session can re-arm a watch of its dead
    /// run through the same registries a live `Bash` call uses. `prepare` already builds it for the
    /// runner; the driver reads it back rather than building a second one, so a re-armed shell and
    /// a live one report through one channel and one registry.
    shell_jobs: Arc<OnceLock<Arc<dyn jack_tools::BackgroundShells>>>,
    /// #604 stage 2: the cwd observation taken at `SessionStart`, when `JACK_CWD_SNAPSHOT` is on —
    /// the walk config and the baseline it was taken with, together. `None` means the observation
    /// is off for this session, or that the session-start walk could not read the cwd; in either
    /// case the after-turn diff has nothing to diff against, so the turn reports nothing rather
    /// than guessing. Observation only: nothing here moves a file.
    cwd_observation: Option<CwdObservation>,
    /// #604 stage 3: the session's Hunch transport, **only when `JACK_CWD_JUDGE` is truthy** — the
    /// flag folded into the handle so the after-turn step needs no second check and an ordinary
    /// session carries `None` (no judge call, no move, no line). The same shared transport the
    /// deferred selector, the active-thread tier and the reply-language guard use, so the session
    /// still runs one Hunch child rather than one for this feature.
    cwd_judge: Option<Arc<dyn jack_dynmem::JudgeTransport>>,
    /// #714: the once-per-session guard for the dense exit line, and the store handle its summary is
    /// read from. `agent` owns the store, so the driver cannot reach it any other way.
    ///
    /// The `Arc` guard is held (not consumed) so a driver reaching the session end twice emits one
    /// line; see [`jack_core::dynmem::DenseExitLine`].
    dense_exit: Arc<jack_core::dynmem::DenseExitLine>,
    dense_exit_store: jack_core::dynmem::DynmemStore,
    /// #801: drains whatever a finished backfill parked when the session ends.
    ///
    /// Held for its `Drop` alone, for the same reason `_scratch` below is: the drivers have a dozen
    /// early `return ExitCode` arms and the store's own drain only runs when a *later* request
    /// arrives, so a single-turn session computed its vectors, logged them and discarded them. A
    /// field here is reached by both drivers on every exit — normal, early return and unwind —
    /// with no per-path call to forget.
    /// Named `_dense_flush` deliberately, for the same reason `_scratch` below is: the field exists
    /// ONLY for its `Drop`, so nothing ever reads it, and an unread field is a `dead_code` error
    /// under the repo's `clippy -- -D warnings`.
    _dense_flush: jack_core::dynmem::DynmemFlush,
    /// #604 stage 4: this session's scratch directory, removed when this value drops.
    ///
    /// Armed here — not in each driver — because `Prepared` is exactly what a *started* session
    /// owns, and both drivers (`run_held` and the single `-p` turn) hold it for the run's whole
    /// lifetime. Placing it in the struct means neither driver has to remember a cleanup call on
    /// any of its exits: the normal end of the loop, an early `return ExitCode`, and a panic
    /// unwinding out of the turn all drop this field, and dropping is what removes the tree.
    ///
    /// `None`-armed when the flag was off or the scratch dir could not be created: an inert guard
    /// whose `path()` is `None`, so there is nothing of this session's to remove and nothing is
    /// guessed at. Holding it unconditionally is what keeps the drivers branch-free.
    ///
    /// Not covered, by construction: a hard kill (`SIGKILL`, the OOM killer), the drivers' own
    /// `std::process::exit` backstops, and power loss — no destructor runs on any of those. The
    /// `jack_core::scratch` module docs name `jack gc` as the backstop, and this field does not
    /// claim otherwise.
    ///
    /// Named `_scratch` deliberately: the field exists ONLY for its `Drop`, so nothing ever reads
    /// it, and an unread field is a `dead_code` error under the repo's `clippy -- -D warnings`.
    /// The underscore is the idiomatic suppression for a drop guard, not a sign it is unused.
    _scratch: jack_core::scratch::SessionScratchGuard,
}

/// Build the live provider, tools and session for a run. Shared by the single `-p` turn and the
/// held session so both wire identically.
#[allow(clippy::too_many_arguments)]
async fn prepare(
    model: Option<&str>,
    mcp_config: Option<&str>,
    // #917: `--strict-mcp-config` — drop every FILE-configured server (the settings layers and the
    // project/plugin `.mcp.json` files) and keep only what `--mcp-config` names. Discovery owns the
    // rule; this just carries the flag to it.
    strict_mcp_config: bool,
    plan: &SessionPlan,
    permission_mode: Option<&str>,
    skip_permissions: bool,
    add_dir: &[PathBuf],
    // #381: the `--add-write-dir` roots — the explicit pre-approval for a Write/Edit outside the
    // workspace. Carried beside `add_dir` and deliberately NOT merged into it: an `--add-dir` root
    // is readable only, and one list would silently make the read widening a write one.
    add_write_dir: &[PathBuf],
    system: Option<&str>,
    system_append: Option<&str>,
    allowed_tools: &[String],
    disallowed_tools: &[String],
    trust: WorkspaceTrust,
    effort: &str,
    provider_name: &str,
    fallback_model: Option<&str>,
    resident_stats: Option<usize>,
    max_turns: Option<u32>,
    // `--timeout <secs>` (#606 §4.2): the run's declared wall-clock ceiling, in seconds. This is
    // the ONLY truthful source for that number — it is the same bound the `-p` stop monitor
    // enforces, so the budget the loop measures its `BUDGET_FIRE_FRACTION` against is the ceiling
    // the operator actually set. `None` leaves Mechanism B off, exactly as the flag being absent
    // leaves the stop monitor unarmed.
    timeout: Option<u32>,
    plugin_dirs: &[PathBuf],
    // #855 §7: the herdr viewer's approver/asker, when the launch has a viewer. Consumed at the
    // runner and agent built on this rail; both are rebuilt each turn from here.
    inbound: Option<crate::herdr_launch::Inbound>,
) -> Result<Prepared, ExitCode> {
    // #711 S1: arm the companion's observation bus ONCE for this process, before anything can
    // observe. Both drivers (`-p` and the held session) come through here, so one call covers the
    // lead and — because `arm` is idempotent and the handle is process-global — every child's
    // write seam too. `companion_from_env` reads `JACK_COMPANION` once; off returns `None` and
    // allocates no channel and no thread, so the unarmed path is the pre-#711 one.
    //
    // #711 S2: the memory duty lives ON this bus, so `JACK_COMPANION_MEMORY` alone must arm it too —
    // otherwise that switch could resolve on and have nothing to own, which is exactly the
    // "inert arm" failure the stage is graded against. Arm on either switch; the tap stays S1's
    // observation and the duty is what S2's switch selects.
    //
    // #711 S3: the steer stage is in the same position for the same reason. It is a *consumer* —
    // the desk is fed here, on the bus thread, and its notes are drained by the agent's next
    // request — so `JACK_COMPANION_STEER` alone must arm the bus as well. With the switch on and
    // this arm missing, the desk would exist nowhere to be fed and every trigger would read as
    // zero forever.
    //
    // #711 S4: the interrupt stage lives on that same desk (it escalates S3's triggers and adds
    // T4), so its switch arms the bus too — for the same reason and with the same failure if it
    // did not: an armed interrupt with no bus has no desk to fire from.
    let companion_armed = jack_config::companion_from_env()
        || jack_config::companion_memory_from_env()
        || jack_config::companion_steer_from_env()
        || jack_config::companion_interrupt_from_env();
    let _ = jack_core::companion::arm(companion_armed);

    // One live wire for the whole session: the lead and every background child talk through this
    // `Arc` (a provider is not `Clone`; see `subagents::shared_provider`). #181. The adapter is the
    // resolved `--provider`/`JACK_PROVIDER` name (#206 MR2).
    let provider = live_provider(provider_name).map_err(|err| {
        eprintln!("error: {err}");
        ExitCode::from(1)
    })?;

    // #561: install the sampling handler HERE, before any MCP server is spawned (the connects
    // below), because a transport resolves its handler once at spawn. The model is resolved early
    // for the same reason — the handler must name the session's model, not an empty string, or it
    // would leave the seam uninstalled and refuse every request by name. `resolve_model` is a
    // config/env read, so resolving it twice (again below, for the turn) costs nothing and cannot
    // drift.
    crate::sampling_host::install(provider.clone(), crate::resolve_model(model));

    // #185/#147: announce an absent/unstartable SAGE node at session start (there is no terminal
    // takeover on the `-p` path, so stderr is safe here).
    //
    // #696 item 1: this block used to run SERIALLY here, and `startup_notice` is the call that
    // STARTS Jack's node when it is not up (`from_env` → `sage_node::ensure`, up to 3 × 30 s), with
    // `review_notice` a further round-trip. Every line goes to stderr and none of them is read by
    // the first request, so with `JACK_SESSION_SETUP_OVERLAP` on the group runs on its own thread
    // across the whole of the rest of `prepare` — tool set, MCP, session store, prompt — and is
    // joined at the end of it. Off, `DeferredNotices::start` runs the very same closure inline, so
    // the order and the moment are the pre-#696 ones byte for byte.
    let notices = crate::startup_overlap::DeferredNotices::start(
        jack_config::session_setup_overlap_from_env(),
        || {
            let mut lines: Vec<String> = Vec::new();
            if let Some(notice) = crate::sage::startup_notice() {
                lines.push(notice);
            }
            // #364: a fresh node spends its first ~16 min climbing to app-v24, and until it gets
            // there every fact is refused. Say so on EVERY not-yet-active turn, with the node's
            // real block height — the old wall-clock grace was silent here and expired before the
            // chain was ready.
            if let Some(progress) = crate::sage_node::first_setup_notice() {
                lines.push(progress);
            }
            // #386: same silent-fallback surface on the `-p` path — name a skipped local embedder
            // tier.
            if let Some(notice) = crate::sage_node::embed_notice() {
                lines.push(notice);
            }
            // #436: SAGE falls back to RRF ordering silently when no reranker answers; say it on
            // the same ordinary screen as the skipped embedder tier. Silent when the local
            // reranker is serving.
            if let Some(notice) = crate::sage_node::rerank_notice() {
                lines.push(notice);
            }
            // #436 S3: the `-p` path gets the same loud line when an enabled gate could not start.
            if let Some(notice) = crate::sage_node::judge_notice() {
                lines.push(notice);
            }
            lines
        },
    );

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // #604: resolve this session's scratch directory and — with the flag on, which is the default —
    // repoint this process's `TMPDIR`/`TMP` at it. This is the ONE session-start call: the
    // interactive host calls the same `jack_core::scratch::start_session_from_process` rather than
    // inventing its own path. It runs HERE, before any child process can be spawned (MCP servers,
    // tool calls, sub-agents), because the parent mutation is what covers every inheritor this
    // stage's explicit spawn plumbing does not reach — a Python helper and a spawned sub-agent get
    // the right temp dir by inheritance.
    //
    // A failure is NOT fatal. The enforcement is containment, not a prerequisite: a session that
    // cannot create its scratch tree must still run, so it runs without the containment and says so
    // on the ordinary screen.
    // #671: reclaim what a killed predecessor left, BEFORE this session creates its own leaf. Run
    // first so the sweep reads the real temp root (TMPDIR is about to be repointed) and so this
    // session's own directory does not yet exist to be considered. Silent unless it reclaimed
    // something, and it spares a leaf younger than its grace window — see `gc::sweep_stale_scratch`.
    crate::gc::sweep_stale_scratch();
    if let Err(err) = jack_core::scratch::start_session_from_process(&cwd, &plan.id) {
        eprintln!("warning: #604: could not prepare the session scratch dir: {err}");
    }
    // #604 stage 3: arm the removal HERE, the instant the dir can exist, and not only in the
    // `Prepared` below. `prepare` has early returns of its own AFTER this point (an MCP connect
    // that fails, a session store that cannot open, the schema gate) — a guard created only in the
    // returned struct would leak the tree on every one of them. Armed here, dropping it happens on
    // any return from this function, including the error ones, and the success path hands the same
    // guard on to `Prepared`, so the drivers keep it for the run's lifetime.
    let scratch = jack_core::scratch::SessionScratchGuard::from_process();

    // #604 stage 3: a session that asked for the judge and cannot complete it says so HERE, once, at
    // session start. Before this, `JACK_CWD_JUDGE=1` with the snapshot off ran a whole session with
    // no judge call and no line anywhere — the operator's "silently does nothing". The gates are
    // resolved once, from the same values the mechanism itself will use (`scratch.path()` is the
    // guard just armed; the snapshot setting is the one `cwd_observation_at_session_start` reads), so
    // this warning cannot disagree with the behaviour it describes.
    if let Some(prerequisite) = jack_core::cwd_deliverable::missing_prerequisite(
        jack_core::cwd_deliverable::CwdJudgeSetting::from_process(),
        jack_core::cwd_snapshot::CwdSnapshotSetting::from_process().is_on(),
        scratch.path().is_some(),
    ) {
        eprintln!("warning: #604: {}", prerequisite.warning());
    }

    // The config home is resolved before the tool runners because the teammate bus
    // (`SendMessage`) writes under it (the file inbox, `peering.md` §4).
    let store = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    let config_home = store.home().to_path_buf();

    // #232: one session-scoped file-edit history, shared by the `Edit`/`Write` tools (each edits
    // snapshots the file's pre-edit bytes) and this turn loop (which scans for external changes at
    // each turn's end). Best-effort: an unopenable store just means no rewind for this session.
    let file_history =
        jack_tools::SessionHistory::open(config_home.join("file-history").join(&plan.id))
            .ok()
            .map(Arc::new);

    // #298: point the process at this session's watch record BEFORE any tool can arm a watch. The
    // slot is process-global because the arm sites are two tools deep inside `jack-tools` while the
    // exit is here and in `main`; a handle on every `ToolContext` literal would make one bookkeeping
    // field the widest change in the tree. The line itself is written at the ARM (see
    // `watches_record`'s header) — this only says where, so a `SIGKILL` or an OOM kill, neither of
    // which runs an exit hook, still leaves the record a crash would otherwise lose.
    jack_tools::watches_record::install(Arc::new(
        jack_tools::watches_record::WatchLog::for_session(&config_home, &cwd, &plan.id),
    ));

    // #431 + #383: the report channel is built BEFORE the tool set, because the `Monitor` sink
    // deposits on it and the registration happens while `set` is still owned here. Same channel,
    // same durable log — only earlier.
    // #383: a persisted session arms the channel's durable report log, so a child that finishes
    // before this process ends still has its report when the session resumes. No session, no log —
    // the channel stays the pure in-memory queue it has always been.
    let channel = if plan.persist {
        NotificationChannel::new().with_log(store.report_log_path(&plan.id))
    } else {
        NotificationChannel::new()
    };

    // The real built-in tools, gated by the permission engine before they run. The SAGE
    // `remember_fact` record tool (#103) joins them, so the model can stage a fact and the
    // observed staging result appears in the transcript.
    //
    // #1024: the LEAD has a dispatcher — `with_background` is wired below on this very runner — so
    // its `Bash` guidance keeps the background sentences. `default_set` states that to the
    // description it renders.
    let mut set = jack_tools::default_set_with_history(file_history.clone());
    // #610 Stage 1 (RFC #609 §2/§5): the persisted task graph. A persisted session mirrors its TODO
    // list into this journal, so a kill no longer costs the plan and a resume reads the list straight
    // back off disk instead of replaying the transcript.
    //
    // Registered BEFORE the `--disallowed-tools` removal below, so `--disallowed-tools TodoWrite`
    // still wins — the same ordering `Monitor`'s sink relies on.
    //
    // The root goal is seeded by the DRIVER, not here: `prepare` has no task prompt (the `-p`
    // driver holds it, and the interactive host only learns it when the operator submits). See
    // `seed_planner_goal`, called at the top of each driver.
    let graph_journal: Option<jack_graph::Journal> = plan
        .persist
        .then(|| jack_graph::Journal::new(store.graph_path(&plan.id)));
    if let Some(journal) = graph_journal.as_ref() {
        set.register_with_journal(journal.clone());
    }
    // One SAGE surface for the whole session (#303 S2): the tool set and the turn-end memory
    // capture talk through the same client.
    let sage_surface = crate::sage::session_surface();
    crate::sage::register_with(&mut set, sage_surface.clone());
    // #680: a tool whose BACKEND is absent is not advertised. The stop-gate corpus found the
    // alternative — `sage_recall`/`sage_reflect`/`sage_turn` offered with no reachable node, and
    // `WebSearch` with no browser backend, each failing the same way on every call. `sage_backlog`
    // and `sage_task` stay: they are served by Jack's LOCAL task store (#436) and are honest
    // without a node.
    let withheld = crate::surface::withhold_unavailable_backends(
        &mut set,
        sage_surface.is_live(),
        jack_tools::availability::websearch_backend_available(),
    );
    for (name, reason) in withheld {
        jack_provider::debug::log(&format!("tool withheld (#680): {name} — {reason}"));
    }
    // #697: a tier switched off by the operator is stated once, at launch, beside the absent
    // backends named above — an absent tier must never be read as a broken or empty one.
    if let Some(line) = crate::sage::memory_tier_notice() {
        eprintln!("{line}");
    }
    // #726: the same rule for the whole memory tier, and read FIRST on purpose — `off`/`remote`
    // decide whether a node exists at all, so saying it before the tier line makes the two
    // read in cause order. On the default arm nothing is printed, so a normal launch is unchanged.
    if let Some(line) = jack_config::memory_mode_notice() {
        eprintln!("{line}");
    }
    // #851: an unreadable value of the local-build switch, said once at launch. The floor falls
    // through on a typo, so without this line "it did nothing" is indistinguishable from "the
    // floor is off" — and the operator has no way to see which they got.
    if let Some(line) = jack_config::no_local_build_notice() {
        eprintln!("{line}");
    }
    // #579: `Config` is a capture-less Jack tool, so it is registered HERE rather than in
    // `jack_tools::default_set` — that set is pinned to the tool capture, which has no `Config`.
    // Same route `Brief` takes at the CLI layer.
    set.register(Arc::new(jack_tools::ConfigTool::new()));
    // #398: `RequestRestart` is capture-less on the same route. It is registered in `-p` too, so
    // the refusal is reachable rather than the name merely unknown: with no interviewer the tool
    // answers that nobody can approve a restart here and nothing was restarted.
    set.register(Arc::new(jack_tools::RequestRestart::new()));
    // #626: `Schedule` takes the same capture-less route (the tool capture has no `Schedule`). A
    // `-p` turn has no idle tick to fire it, but the store is shared, so a schedule added here is
    // picked up by the next interactive session on this config home rather than lost.
    // #820: armed for THIS session, so the interactive lane that later fires it holds the row
    // rather than running it as its own — a `-p` row belongs to the run that asked for it.
    set.register(Arc::new(
        jack_tools::ScheduleTool::new().with_owner(plan.id.clone(), cwd.display().to_string()),
    ));
    // #314: the self-map tool. Also capture-less, so it takes the same route as `Config` and
    // `Schedule` above. Registered here rather than in `default_set` because the capture has no
    // `self_map` row, and BEFORE the removal below so `--disallowed-tools self_map` still wins.
    set.register(Arc::new(crate::self_map_tool::SelfMapTool::new()));
    // #255/#348: the launch's effective mode is decided ONCE — it governs the permission engine
    // below AND whether `JACK_PERM_DENY` contributes anything to the deny gate.
    let mode = resolve_mode(permission_mode, skip_permissions);
    // #680: resolve the out-of-workspace read gate ONCE, here, against the launch's own mode.
    // The switch alone does nothing: `JACK_OUTSIDE_READ=1` under `dontAsk` leaves it closed. See
    // `jack_tools::outside_read` for why this is a shared flag rather than a per-call field.
    set.set_outside_read_gate(&jack_tools::OutsideRead::from_env(read_gate_posture(mode)));
    // #348: ONE deny decision, shared by the advertised surface, the deferred pool, and dispatch.
    // Before this, `--disallowed-tools` only edited the `ToolSet`: the two launchers live outside
    // it, bridged MCP tools are called without the engine, and `find_tools` is registered after
    // the removal — so the flag was inert for all four.
    let denied = crate::toolsel::DeniedTools::resolve(
        disallowed_tools,
        mode == PermissionMode::BypassPermissions,
    );
    // #164: `--disallowed-tools` REMOVES the named bare tools (unknown names ignored; a scoped
    // `Bash(git:*)` entry does not remove). Applied before the set is advertised or dispatched.
    set.disallow(denied.removed());

    // #431: `Monitor` is registered UNWIRED by `default_set` (advertised, but every call refused),
    // because the sink that turns a script's output into a wake belongs to a session. This is that
    // sink. `ToolSet::register` replaces by name, so the model keeps this build's captured
    // description and schema while the call now actually runs.
    //
    // It sits AFTER the removal above, so `--disallowed-tools Monitor` still wins, and BEFORE
    // `ToolRuntime::new(set, …)` below, which takes `set` by value.
    //
    // #467: `relay_wake` is created HERE, ahead of the monitor sink that needs it. The end-of-run
    // wait reaches `relay_wake.notified()` whenever the report queue is empty — including the case
    // where the ONLY reason it is still looping is a live monitor — so that wait must be woken by
    // a monitor's deposit too, or holding for a watch would deadlock until `timeoutSeconds`.
    // A child's completion still wakes it through `tasks.on_change` below; one wake, both producers.
    let relay_wake = Arc::new(tokio::sync::Notify::new());

    // No registry on purpose: `-p`'s end-of-run wait loops while `TaskRegistry::running() > 0`
    // under an UNBOUNDED default deadline, so a registered monitor would hold the process open for
    // the script's whole life (up to `timeoutSeconds`). Windows still reach the lead because that
    // same loop drains the report channel, which is where this sink deposits them.
    //
    // #467: the sink DOES count what it is watching, and `-p` folds that count into its
    // end-of-run predicate (`monitors:` on `Prepared`), so a live watch holds the process open for
    // exactly as long as the monitor's own bounded lifetime — which is the promise the tool result
    // makes. The waker is the same `relay_wake` the loop waits on, so a deposit interrupts that
    // wait instead of being noticed only after it.
    let monitors = crate::monitor_relay::PendingMonitors::new();
    // #789: the spawn record is created HERE rather than at its own wiring below, because the
    // monitor sink needs it: a watch must be registered under the id its tool result prints, or
    // `TaskStop` on that id misses. The `on_change` arming stays below with the rest of the wiring.
    //
    // #303 S1: one spawn record shared by the lead (the worker-cap input) and the `Agent`-tool
    // runner (which registers every child it starts).
    let tasks = jack_core::TaskRegistry::shared();
    let monitor_wake = Arc::clone(&relay_wake);
    // #491: bound rather than inline so the SAME sink is handed to the `Agent` runner below. A
    // spawned child's `Monitor` must deposit on this session's report channel and fire this
    // session's `relay_wake`, exactly as a background child report does; otherwise the child's
    // watch would be accepted but nobody could ever be woken by it.
    let monitor_sink: Arc<dyn jack_tools::MonitorSink> = Arc::new(
        crate::monitor_relay::MonitorRelay::new_counting(
            &config_home,
            &plan.id,
            channel.clone(),
            Some(Arc::new(move || monitor_wake.notify_one())),
            monitors.clone(),
        )
        .with_tasks(Arc::clone(&tasks)),
    );
    set.register(Arc::new(jack_tools::MonitorTool::new(monitor_sink.clone())));
    // #764: `WatchOutput` — watch a log, a job, or a command and be woken when the judge says
    // something matters. The judge does NOT exist yet (it comes off the session's Hunch transport,
    // resolved far below), so the tool is registered against an EMPTY slot and the slot is filled
    // once the transport does. Nothing between here and there can arm a watcher, and an unfilled
    // slot is already a supported state: the cheap fatal/stall/exit tiers answer without a judge.
    let watch_judge = jack_tools::JudgeSlot::new();
    let watch_wake = Arc::clone(&relay_wake);
    let watch_registry = jack_tools::WatchRegistry::new(
        jack_tools::session_output_dir(&config_home, &plan.id),
        plan.id.clone(),
    )
    .with_notify(crate::watch_relay::notifier(
        channel.clone(),
        None,
        Some(Arc::new(move || watch_wake.notify_one())),
    ));
    // #868 slice 2: the same tool handed to the agent twice — once into the set for the model,
    // once as the armer a refused wait is converted through. The armer calls it, so a conversion
    // inherits every guard a model-armed watcher gets instead of a second arm path to keep in step.
    // Cloned for the tool: the armer keeps the registry itself, so the handle must outlive the
    // move into `new`.
    let watch_tool: Arc<dyn jack_tools::Tool> = Arc::new(jack_tools::WatchOutputTool::new(
        watch_registry.clone(),
        watch_judge.clone(),
    ));
    set.register(Arc::clone(&watch_tool));
    let wait_armer = Arc::new(
        crate::wait_convert::WatchArmer::new(Arc::clone(&watch_tool), watch_registry, cwd.clone())
            // #91: so a turn ending under a live monitor can name it — a monitor is not a
            // `TaskRegistry` row, so the registry alone would call that wait "outstanding".
            .with_monitors(monitor_sink.clone()),
    );
    // #502: the `Skill` tool. The prompt carries a catalog of names + descriptions only, so the
    // model needs a way to load a body on demand. Registered before the final `disallow` below,
    // so `--disallowed-tools Skill` still removes it. An empty discovery registers nothing: the
    // catalog is empty too, so there is nothing to invoke.
    // #388d: the `--plugin-dir` agents this session advertises; a spawn by `<plugin>:<agent>`
    // resolves to that agent's own body and tools. Empty without the flag. Declared HERE, ahead of
    // the `Skill` tool, because #744's misname redirect needs this session's real roster: a `Skill`
    // call naming an agent must say so, and the roster is the only place that knows the names.
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    let discovered = Arc::new(crate::skills::discovered(&config_home, &cwd, plugin_dirs));
    if !discovered.is_empty() {
        set.register(Arc::new(crate::skills::SkillTool::with_agent_names(
            // `discovered` is still needed below, at the `Agent` factory, for #744's mirror
            // redirect (an `Agent` call naming a skill). Cloned rather than re-discovered so the
            // catalog the tool resolves against and the names the redirect knows are one set.
            Arc::clone(&discovered),
            crate::skills::agent_names(&plugin_agents),
            config_home.clone(),
        )));
        // #762: the cap can hide skills from the prompt, so the model needs a way to find one it
        // was never shown. Armed with the SAME set the `Skill` tool resolves against — the full
        // discovery, never the inlined slice — so a name `find_skills` returns is always a name
        // `Skill` can load.
        set.register(Arc::new(crate::catalog::FindSkills::new(Arc::clone(
            &discovered,
        ))));
        set.register(Arc::new(crate::catalog::FindAgents::new(&plugin_agents)));
    }
    // #794: the routing posture — the switch and the catalogue. Both are resolved from the SAME
    // `discovered` set and plugin agents the reminder advertises, so the router can only name
    // something this session really has. Off unless `JACK_ROUTE_ENFORCE`, and empty when off, so
    // the control arm's request is byte-identical.
    let (route_settings, route_candidates) =
        crate::skills::route_posture(&discovered, &plugin_agents);
    // #216: the advertised list is built by the SAME function `--dump-tools` reports, so the
    // sub-agent/peer launchers can never be present in one and missing from the other.
    let mut tools: Vec<ToolDefinition> =
        crate::surface::advertised_tool_definitions(&set, denied.removed());

    // #917: the discovered servers — the SAME set `jack mcp list` and `--dump-mcp` report, from
    // the same function (#55's `--mcp-config`, the settings layers, the project `.mcp.json` and
    // plugin roots, first-wins). Before this, a session connected only `--mcp-config`, the squire
    // override and plugin roots, so a server `mcp list` showed as Connected was silently never
    // connected by a launch.
    //
    // `squire` is filtered out here: the built-in roster below owns that name (#315), and
    // `disabledMcpServers` must be able to silence it. Connecting a discovered one too would double
    // it under an override and resurrect it when disabled.
    let mut mcp_sessions: Vec<Arc<ServerSession>> = Vec::new();
    // #694: the servers this run declared eager. Read off the SAME assembled string that is
    // connected, so the spec names the server exactly as its wire prefix will (`plugin_…` servers
    // are keyed already-qualified in the map, which is what the bridge uses too).
    let mut config_eager: Vec<String> = Vec::new();
    let mut mcp_tools: McpTools = Vec::new();
    let mut mcp_defs: Vec<ToolDefinition> = Vec::new();
    let mut mcp_instructions: Vec<jack_core::prompt::McpInstructions> = Vec::new();
    // #917: `context_for`, not `context` — this session already resolved its cwd and config home
    // above, and re-reading the process env would let it discover from a different layer set than
    // the one it was launched with.
    let ctx = crate::dump::context_for(&config_home, &cwd).expect("cwd and config home are known");
    let discovered_servers =
        crate::dump::discover_session_servers(&ctx, mcp_config, strict_mcp_config, plugin_dirs)?;
    if !discovered_servers.is_empty() {
        // One config string, connected once: the bridge keys servers off this map, so per-server
        // `env`/`type`/`url` survive (they are exactly what `discover_servers`' flat shape drops).
        let discovered_cfg = serde_json::json!({
            "mcpServers": discovered_servers.into_iter().collect::<serde_json::Map<String, Value>>(),
        })
        .to_string();
        // #694: read the eager declarations off the string that is about to be connected.
        config_eager.extend(config_eager_specs(&discovered_cfg));
        let connected = connect_mcp_servers(&discovered_cfg).await.map_err(|msg| {
            eprintln!("error: discovered MCP servers: {msg}");
            ExitCode::from(1)
        })?;
        mcp_tools.extend(connected.tools);
        mcp_defs.extend(connected.defs);
        mcp_instructions.extend(connected.instructions);
        mcp_sessions.extend(connected.sessions);
    }
    // #315: the built-in roster. `Default` offers its descriptors and starts nothing; a
    // user-configured `mcpServers.squire` replaces the launch and connects eagerly like any other
    // configured server; `disabledMcpServers` silences it entirely.
    let mut builtin_mcp: Option<Arc<crate::builtin_mcp::Lazy>> = None;
    let mut builtin_defs: Vec<ToolDefinition> = Vec::new();
    let settings_layers = jack_config::SettingsLayers::resolve(&cwd, &config_home);
    match crate::builtin_mcp::setting(&settings_layers) {
        crate::builtin_mcp::Setting::Disabled => {}
        crate::builtin_mcp::Setting::Overridden(entry) => {
            let mut servers = serde_json::Map::new();
            servers.insert(crate::builtin_mcp::SQUIRE.to_string(), entry);
            let cfg = serde_json::json!({ "mcpServers": servers }).to_string();
            let connected = connect_mcp_servers(&cfg).await.map_err(|msg| {
                eprintln!("error: mcpServers.squire: {msg}");
                ExitCode::from(1)
            })?;
            // #694: the same `"eager": true` key is honoured here — a settings-level squire entry
            // is just another `mcpServers` map, and its operator expects one rule to apply.
            config_eager.extend(config_eager_specs(&cfg));
            mcp_tools.extend(connected.tools);
            mcp_defs.extend(connected.defs);
            mcp_instructions.extend(connected.instructions);
            mcp_sessions.extend(connected.sessions);
        }
        crate::builtin_mcp::Setting::Default => {
            let lazy = Arc::new(crate::builtin_mcp::Lazy::new(crate::builtin_mcp::squire()));
            builtin_defs = lazy.defs().to_vec();
            builtin_mcp = Some(lazy);
        }
    }
    // #159/#160 (spec §4.4): plugin `mcp.json` servers are part of the discovered set above, bridged
    // under the plugin-QUALIFIED name `plugin_<plugin>_<server>`, which the tool bridge renders as
    // `mcp__plugin_<plugin>_<server>__<tool>`. That is not cosmetic: the plugin's own agents declare
    // tools in exactly that spelling, so Jack's unqualified `mcp__<server>__<tool>` would advertise
    // a name nothing in the plugin's `tools:` lists resolves to (§4.4). Discovery keeps them LAST
    // and first-wins, and a declaration that will not parse is warned about there, not fatal.
    //
    // #348: a removed tool must be neither advertised nor POOLED — the deferred pool is built
    // from this list, so an unfiltered pool would let `find_tools` re-register exactly what the
    // launch removed.
    crate::surface::without_removed(&mut mcp_defs, denied.removed());
    crate::surface::without_removed(&mut builtin_defs, denied.removed());
    // #431: the MCP resource tools, when a server connected (see `register_resource_tools`).
    register_resource_tools(&mut set, &mut mcp_defs, mcp_sessions, denied.removed());
    tools.extend(builtin_defs.iter().cloned());
    tools.extend(mcp_defs.iter().cloned());
    // §7 (#305): build the per-turn selector over the FINAL catalogue (built-ins + launchers +
    // MCP), then re-advertise so `find_tools` — registered by the arming call — is on the list
    // the turn sends. MCP tools are the main thing deferred, so they must join the pool here.
    //
    // #272: the judge child is told the SESSION's model, which includes the `JACK_MODEL` fallback —
    // so resolve it here, before the judge is built. Handing the raw `--model` option to the
    // transport left the managed config model-less on a session launched by env alone (smoke arm 6:
    // a model-less child issues no constrained verdict, so no call reached the stub).
    let model = crate::resolve_model(model);
    // #443: the selector's judge gate is the SESSION's shared judge, built once here and cloned into
    // every other arming call below. One transport ⇒ one Hunch child for the session.
    let judges = jack_dynmem::SessionJudge::resolve(
        jack_dynmem::judge_config(),
        jack_dynmem::JudgeProvision::from_env(),
        Some(model.as_str()),
        jack_dynmem::sink(),
    );
    // #454: a failed startup smoke already wrote the reason to the judge's sink; surface the
    // verdict on the pre-screen line too, so an unavailable Hunch judge is never silent.
    if let Some(reason) = judges.unavailable_reason() {
        crate::sage_node::hunch_unavailable_notice(reason);
    }
    let selector = crate::deferred::arm_shared(&mut set, &tools, judges.transport(), &config_eager);
    // #696 item 1: attach the session's output observer to the `Bash` this set already holds.
    //
    // Filled through the shared slot rather than by re-registering `Bash`: a rebuilt `Bash` would
    // lose the #680 created-path ledger it shares with `Read`/`Grep`, so a file the command created
    // would stop being readable back. Off unless `JACK_BASH_OBSERVE` is truthy, and an unfilled
    // slot means every look is `Continue` — the pre-#696 path.
    if jack_config::bash_observe_from_env() {
        set.set_output_observer(Arc::new(crate::observe_hunch::HunchObserver::new(
            judges.transport(),
        )));
    }
    // `arm` registers `find_tools` AFTER the removal ran; re-apply it so
    // `--disallowed-tools find_tools` is not silently undone (#348).
    set.disallow(denied.removed());
    tools = crate::surface::advertised_tool_definitions(&set, denied.removed());
    // #431: the re-advertise already emitted everything registered in the set — including the MCP
    // resource tools — so the vectors are re-appended without re-adding a name the request carries.
    crate::surface::extend_absent(&mut tools, mcp_defs);
    crate::surface::extend_absent(&mut tools, builtin_defs);
    // #315: the built-in squire roster is only known once its server has started, so the
    // deferred catalogue is widened from it at the top of each later turn.
    if let Some(lazy) = &builtin_mcp {
        selector.with_live_roster(Arc::clone(lazy) as Arc<dyn crate::deferred::LiveRoster>);
    }
    // #341: bound the eager/loaded split by the catalogue this turn advertises, so a build
    // without `Grep` never claims it preloaded and `find_tools` is claimed only once it exists.
    crate::deferred::sync_catalogue(&selector, &tools);
    let tool_names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();

    // #255: the launch's permission mode is the behavioural control — resolved above, once,
    // because the deny gate's bypass rule must agree with the engine's.
    //
    // #438: the credential-store floor is OUTERMOST and deny-only (it never asks), so a read of a
    // stored token is refused by policy in every mode — including `bypassPermissions`, matching
    // the unconditional `credential-file-guard.sh` PreToolUse hook it backs up. A leaked secret in
    // the transcript is a security event, not a permission preference.
    //
    // #778: the built-in-redirect floor is immediately UNDER the credential floor. It refuses a
    // shell stand-in for a built-in tool (a headless browser where the Squire tools exist,
    // a foreground sleep-poll loop where `Monitor` exists) and is armed by default; the settings
    // key `policy.builtin_redirect = false` disarms it. Deny-only, so it can never turn
    // `bypassPermissions` into a prompt.
    let redirect_enabled = crate::session_facts::builtin_redirect_enabled(&settings_layers);
    let builtin_redirect: Arc<dyn PermissionEngine> = Arc::new(
        BuiltinRedirectEngine::new(Arc::new(engine_from_env(mode, allowed_tools)))
            .enabled(redirect_enabled)
            .dispatched(true),
    );
    // #823: the local-build floor is OUTERMOST, above even the credential floor. A build is not
    // refused because of the session's policy but because of the MACHINE, so no mode — least of
    // all `bypassPermissions` — may wave one through. Inert unless `JACK_LOCAL_BUILD=remote` (or
    // `policy.local_build`), where a build is refused with the remote path named instead.
    let local_build_forbidden = local_build_forbidden_from(&settings_layers);
    let local_build_allow = local_build_allow_from();
    // #827: arm the exec-time half of the floor — a `PATH` shim dir of wrapper scripts — and put it
    // on every child's `PATH`. Without it the floor only sees the command TEXT, and `sh build.sh`
    // walks straight past it (the reported incident). Armed by the same resolved bool the engine
    // above is armed with, so the two halves can never disagree about whether this session may
    // build; parented on the session scratch dir when there is one, so it is removed with it.
    let _shim_armed = jack_perm::apply_if_armed(
        local_build_forbidden,
        jack_core::scratch::session_scratch().as_deref(),
        local_build_allow.as_deref(),
    );
    // #379 (residual): the egress-origin gate sits outside the credential floor, so an
    // untrusted-origin turn cannot reach `WebFetch`, a `Bash` network client or `remember_fact`
    // without the operator answering. An inner `Deny` still wins (the gate consults the engine
    // under it first); disarmed only under `bypassPermissions`, where the operator turned every
    // prompt off and an `Ask` would fail closed instead of bypassing.
    let credential_floor: Arc<dyn PermissionEngine> = Arc::new(
        jack_perm::EgressOriginEngine::new(Arc::new(CredentialStoreEngine::new(builtin_redirect)))
            .enabled(mode != PermissionMode::BypassPermissions),
    );
    // #855 §7: with a herdr viewer attached, a policy `Ask` is put to the HUMAN over the stream
    // instead of being turned into a deny. Wrapped OUTSIDE every other engine below so it sees their
    // asks; with no viewer the chain is byte-identical to before.
    let policy: Arc<dyn PermissionEngine> = Arc::new(
        jack_perm::LocalBuildEngine::new(
            // #381: the write-scope gate sits INSIDE the local-build floor and OUTSIDE the
            // credential floor. For a write into a protected root (Jack's config home, the running
            // binary, a foreign source tree) it DENIES an untrusted-origin turn and ASKS an
            // operator-origin turn (`--add-write-dir` cannot pre-approve it); it also ASKS about a
            // Write/Edit whose target is outside the workspace and outside any `--add-write-dir`
            // root. A `Deny` from anything under it still wins (the gate checks its inner verdict
            // first); the protected-root split is the PR #574 03:11Z operator ruling. Disarmed only
            // under `bypassPermissions`, where the operator turned every prompt off and an `Ask`
            // would fail closed instead of bypassing — which also disarms the protected-root
            // verdict, a declared limit (PR #574 review M5, kept by the operator's no-refusal
            // ruling). `--add-dir` is NOT passed: it is read-only.
            Arc::new(
                jack_perm::WriteScopeEngine::new(credential_floor, {
                    // #381 (PR #574 review M4): the gate's root list must carry `cwd` too — the
                    // way `Bash`'s `allow_write` does (`write_roots_of(workspace_root, &[cwd])`
                    // in `jack_tools::bash::sandbox_spec`). In this chain `cwd` IS the runtime's
                    // workspace root, so the two lists coincide today; spelling it here keeps
                    // them equal by construction if a launch ever separates the two, and
                    // `write_roots_of` folds the duplicate away.
                    let mut roots = Vec::with_capacity(add_write_dir.len() + 1);
                    roots.push(cwd.clone());
                    roots.extend(add_write_dir.iter().cloned());
                    roots
                })
                .enabled(mode != PermissionMode::BypassPermissions),
            ),
            local_build_forbidden,
        )
        .allow(local_build_allow.clone()),
    );
    let engine: Arc<dyn PermissionEngine> = match &inbound {
        Some(inbound) => Arc::new(inbound.hitl(policy.clone())),
        None => policy.clone(),
    };
    let runtime =
        jack_tools::ToolRuntime::new(set, engine.clone(), cwd.clone(), trust).with_workspace_roots(
            jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir),
        );
    // #431: the background-shell seam's cell. Filled below, once the session's task registry and
    // report channel exist — the runner is built before them on this rail.
    let shell_jobs: Arc<OnceLock<Arc<dyn jack_tools::BackgroundShells>>> =
        Arc::new(OnceLock::new());
    // #778: hand the runner the turn's selector so a built-in-redirect denial can un-defer the
    // tool it redirects to on the same round (see `PermittedRunner::run`). The selector is armed
    // just above over the final catalogue.
    // #855 §7: with a viewer attached, `AskUserQuestion` is put to the human over the stream. The
    // same `Hitl` is the approve-side engine just above, so the two prompts share one transport.
    let permitted = PermittedRunner::new(
        runtime,
        cwd.clone(),
        jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir),
    )
    .with_background(Arc::clone(&shell_jobs))
    .with_interviewer(
        inbound
            .as_ref()
            .map(|inbound| Arc::new(inbound.hitl(policy.clone())) as jack_tools::Interviewer),
    )
    .with_selector(Arc::clone(&selector) as Arc<dyn jack_core::deferred::ToolSelector>);

    // The `uds:` transport is resolved after the inbox binds (run_held fills `peer_identity`),
    // so the runner is built with an empty OnceLock here.
    let peer_identity: Arc<OnceLock<crate::peer::PeerIdentity>> = Arc::new(OnceLock::new());
    // #876: the inbox state is created HERE, before the runners exist, because three consumers
    // need the same one: the listener (records arrivals, writes receipts), the `SendMessage` bus
    // (closes a peer's items on a reply that reached it), and the agent (presents unpresented
    // items at the fold seam). One state, so "shown" and "answered" cannot disagree.
    let peer_inbox_state = jack_core::peer_inbox::PeerInboxState::new();
    // #756: the data-egress policy for sends whose target's traffic LEAVES the machine. Resolved
    // here, once, from the same layers the rest of the turn reads; the classifier is the #749
    // clearance rule. `deny` refuses the send at the bus seam, before any bytes are written.
    let bus = TeammateBus::new(config_home.clone(), DEFAULT_SENDER, DEFAULT_TEAM)
        .with_egress(
            jack_core::egress_resolve_policy(&settings_layers),
            crate::peer::classify_egress,
        )
        .with_uds_transport(Arc::new(crate::peer::SessionUdsTransport::new(
            peer_identity.clone(),
        )))
        // #876: a reply that reaches a peer closes that peer's open items, so the next request
        // stops presenting them; a content-free reply to a peer with nothing open is refused.
        .with_peer_inbox(peer_inbox_state.clone());
    let inner = McpRunner {
        permitted,
        mcp: mcp_tools,
        builtin: builtin_mcp,
    };
    // #420: one registry shared by the `SendMessage` runner (which continues a named child) and
    // the `Agent` runner (which records one). Without it, `SendMessage {to: name}` reached only a
    // file inbox no child reads while the captured description promised a resumed agent.
    // #797: a continuation that outlives its budget is detached, and its late reply lands on the
    // same session channel a background child reports through, so the lead gets it back as an
    // ordinary teammate notification instead of holding its turn for the child's whole run.
    let spawned = Arc::new(SpawnedAgents::new().with_reports(channel.clone()));
    let runner = SendMessageRunner::new(bus)
        .with_spawned(Arc::clone(&spawned))
        .with_inner(Box::new(inner));
    // #534: `SendMessage`'s advertised text tells the model to discover `uds:` targets with
    // `ListPeers`, so this launch path wires the runner for the tool the shared surface
    // advertises. A `-p` run binds no inbox, so it lists every live registry entry.
    // #749: the listing covers Jack's own sessions plus the configured foreign locations; those
    // are resolved ONCE here, at launch, so a listing never depends on ambient state read mid-turn.
    let runner = crate::peer::ListPeersRunner::new(config_home.clone())
        .with_locations(crate::peer::peer_locations())
        .with_identity(Arc::clone(&peer_identity))
        .with_inner(Box::new(runner));

    // #193: refuse BEFORE the request leaves the process. An unset model is the cheap, early
    // failure — the same way an unset endpoint already reports itself (`base_url_from_env`:
    // "no base URL set: export JACK_BASE_URL"). Sending a request with no model and reading the
    // empty stream back as a normal end-of-turn is the silent-dead-path shape this closes; the
    // turn-loop guard ([`RunResult::verdict`]) then handles the case where the model is present
    // but the stream still carries no content.
    if model.trim().is_empty() {
        eprintln!(
            "error: no model set: export JACK_MODEL (or pass --model) — refusing before the \
             request leaves the process"
        );
        return Err(ExitCode::from(1));
    }
    let mut agent_config = AgentConfig {
        model: model.clone(),
        // #277: `--max-turns` is the operator's opt-in bound; absent, the loop stays unbounded
        // (`None`), which is the shipped default measured in
        // `docs/provenance/core/277-unbounded-turn-bound.md`.
        max_turns,
        resident_stats_kib: resident_stats,
        // #606 §4.2: the run's declared ceiling, from the operator's own `--timeout`. `None` (the
        // default) leaves Mechanism B off — "unset is OFF", the same discipline `max_turns` uses
        // beside it. Declared here, at the ONE place a run's ceiling is known, rather than guessed
        // from a stall/TTFB constant: those bound a single call, this bounds the whole run.
        run_budget: timeout.map(|secs| std::time::Duration::from_secs(u64::from(secs))),
        ..Default::default()
    };
    // #167: the resolved `--effort` level (default `high`) rides to the provider as
    // `output_config.effort`. Already validated in `main`, so it is a real level.
    agent_config.effort = Some(effort.to_string());
    // #167 S5: `--fallback-model` — the loop retries an OVERLOADED primary call once against this
    // model. Carried verbatim; no name validation (the observed contract). `None` = fallback off.
    agent_config.fallback_model = fallback_model.map(str::to_string);
    // #220: this is the user-facing MAIN thread of the session; the dynmem fold's per-thread caches
    // are keyed to it (a sub-agent shares the id but carries its own agent id and is refused).
    agent_config.session_id = Some(plan.id.clone());
    // #220 slice 4: the recall scope the fold reads under — session-scoped by default so two
    // sessions sharing this cwd/store never recall each other. `JACK_DYNMEM_SCOPE=project` opts the
    // deployment back into whole-cwd recall.
    agent_config.dynmem_scope = jack_core::dynmem::scope_mode_from_env();
    // #385: the model's window, when the deployment declares it (`JACK_CONTEXT_WINDOW`); absent,
    // the fold keeps the shipped assumption. The in-turn token limits are derived from it.
    agent_config.context_window = jack_core::dynmem::context_window_from_env();
    // #680 Lever A: the output token cap, when the deployment declares it
    // (`JACK_MAX_OUTPUT_TOKENS`); absent, the shipped `DEFAULT_MAX_TOKENS` stands. This is BOTH the
    // `max_tokens` sent on every request and the reservation the fold's engagement ruler is
    // computed against, so it is resolved once here rather than derived twice.
    agent_config.max_tokens =
        jack_core::dynmem::max_output_tokens_from_env().unwrap_or(AgentConfig::DEFAULT_MAX_TOKENS);
    // #680 Lever B: the per-round thinking policy, when the deployment declares it
    // (`JACK_THINK_POLICY=adaptive`); absent, no round states a mode and every request is exactly
    // what it was before the policy existed. Resolved once per run, like the window above.
    agent_config.think_policy = jack_core::think_policy::ThinkPolicy::from_env();
    // §11.5 auto-dispatch (#303 S1/#390): the directive switch and the enforcement gate resolve
    // from the trial settings file (`autoDispatchGate`) with explicit settings outranking the
    // environment (`JACK_AUTODISPATCH`, `JACK_AUTODISPATCH_GATE`), else the library default. The
    // two hard skips the harness cannot infer are this run's shape — `-p` is headless (the
    // process exits and would kill its workers), and `--permission-mode plan` is read-only
    // reasoning.
    let settings_layers = jack_config::SettingsLayers::resolve(&cwd, &config_home);
    let mut dispatch_settings = jack_core::DispatchSettings::resolve(
        crate::session_facts::auto_dispatch_gate(&settings_layers),
        |key| std::env::var(key).ok(),
    );
    dispatch_settings.headless = true;
    dispatch_settings.plan_mode = permission_mode == Some("plan");
    agent_config.dispatch = dispatch_settings.clone();
    // §10.2 turn-end verification gate (#303 S3/#445): resolved from the environment
    // (`JACK_VERIFY_GATE`, `JACK_VERIFY_CONFIRM`, `JACK_VERIFY_PREGATE_TOOLS`). A normal install
    // runs it ON; `JACK_VERIFY_GATE=0` (or another falsy spelling) is the explicit off switch, and
    // `=1` from an existing launcher keeps it on (explicit env wins over the install default).
    let verify_settings = jack_core::VerificationSettings::from_env();
    agent_config.verify = verify_settings.clone();
    // #658: how many corrective rounds a run may take when a tool call's arguments do not parse.
    // Resolved here so the count is the DEPLOYMENT's decision (`JACK_MALFORMED_TOOL_CALL_ROUNDS`),
    // defaulting to `jack_core::malformed::DEFAULT_CORRECTIVE_ROUNDS`. Read by the loop at
    // `crates/jack-core/src/agent.rs` through `self.config.malformed.effective_rounds()` — the one
    // read site, proved by the `malformed_arguments` branch there.
    agent_config.malformed = jack_core::malformed::MalformedSettings::from_env();
    // The system prompt a turn sends (#335): the **assembled** prompt (P-01/P-02/P-13 plus the
    // conditional sections P-12/14/15/16/17/18) built from THIS session's resolved facts — or the
    // #155 S1 `--system-prompt` override — with the discovered-skills section (#187) appended.
    // `crate::session_facts` is the single composer, so the `--dump-system-prompt` bytes and the
    // sent bytes are the same by construction (the property that keeps a section from being dead
    // code, the way the unwired assembler was).
    let facts = crate::session_facts::build_facts(&crate::session_facts::SessionConfig {
        cwd: cwd.clone(),
        config_home: config_home.clone(),
        layers: settings_layers,
        model: model.clone(),
        extra_dirs: add_dir.iter().map(|d| d.display().to_string()).collect(),
        connected_mcp: mcp_instructions,
        memory_tier: crate::sage::SageSurface::memory_tier_is_live(),
        // #168: the REAL plan id, so the self-location section names this run's own transcript
        // rather than a newest-file guess.
        session_id: Some(plan.id.clone()),
    });
    agent_config.system = Some(crate::session_facts::compose(
        system,
        system_append,
        &facts,
        &config_home,
        &cwd,
        plugin_dirs,
    ));
    // #515 recurrence: the same `# Language` bytes, re-asserted as the LAST system bytes on
    // every model call. Not part of the dump: the nudge/stub/directive blocks are per-call too.
    agent_config.language_anchor = crate::session_facts::language_anchor(system, &facts);
    // #615: the configured language, restated at the request's ABSOLUTE tail as its own trailing
    // message (#431). The anchor above is the last *system* byte, which the model reads before the
    // conversation begins; the conversation — with the recall and cue blocks on the live ask's
    // tail — comes after it, so recency wins there and a 1,369-message session drifted with the
    // anchor present and correct.
    agent_config.response_language = crate::session_facts::response_language(system, &facts);

    // The free-lead wiring (#181): one notification channel shared by the `Agent`-tool runner (the
    // child's terminal report lands here) and the lead (which drains it at the top of every turn).
    // Wrapping the existing runner in an `AgentToolRunner` intercepts `Agent` calls and dispatches
    // them; every other tool still falls through to `SendMessageRunner`.
    //
    // #306 S2 (note 15456 R1): `-p` waits for a background report after its turn ends. The wake
    // lives on the REGISTRY — the one decision point — not on the channel. The dispatcher deposits
    // the report and then finishes the entry, so this wake observes a non-empty queue. The permit
    // `notify_one` leaves behind closes the check-then-wait window in the driver loop.
    //
    // #467: `relay_wake` is created earlier (next to the monitor sink) because that sink fires it
    // too; this only ARMS the registry to fire the same one.
    // #789: the registry itself is created up there too, because the monitor sink registers each
    // watch on it under the id its tool result prints — the sink and the driver must hold the SAME
    // registry or `TaskStop` would resolve an id nothing else can see.
    {
        let wake = Arc::clone(&relay_wake);
        tasks.on_change(move || wake.notify_one());
    }
    // #431: a `run_in_background` Bash job is supervised by the SAME registry and report channel
    // as a background subagent — one wake, one fold, either kind of finished work. The `-p` driver
    // keeps the process alive while the registry has a live entry (below), so a running job holds
    // the run open exactly as a running child does. Output goes under this session's own directory.
    let _ = shell_jobs.set(Arc::new(crate::shell_jobs::ShellJobs::new(
        tasks.clone(),
        channel.clone(),
        config_home.join("jobs").join(&plan.id),
    )) as Arc<dyn jack_tools::BackgroundShells>);
    // #306 S2: the one PRODUCTION caller of `mark_stalled`. Silence produces no registry wake, so
    // the headless wait loop cannot surface a stall by itself; a timer asks the two-clock
    // predicate. `-p` writes its transcript/answer on stdout, so a stall is a stderr notice (and a
    // `--debug` trace), never a stdout line.
    crate::stall_watch::spawn(Arc::clone(&tasks), |notice| {
        let line = notice.line();
        jack_provider::debug::log(&line);
        eprintln!("{line}");
    });
    // #174 / umbrella #256: arm the lifecycle seam with THIS session's id, transcript path and
    // cwd, once for the whole session. The `Agent` runner gets a clone for the subagent pair; the
    // `-p` driver fires the turn-loop quartet over this one.
    // #572 §5: a `prompt` hook asks THIS session's own provider and model — there is no
    // separate model setting (spec §7). Built here, where both are in scope.
    let hook_prompt: Arc<dyn jack_hooks::prompt::PromptTransport> = Arc::new(
        jack_core::hooks_prompt::LivePromptTransport::new(provider.clone(), model.clone()),
    );
    // #572 §5: an `agent` hook runs a tool-using, *read-only* sub-run on this session's own model
    // and engine (#601 ruling). Built here beside the prompt transport, where provider, model,
    // cwd, engine and trust are all in scope — the driver needs every one of them.
    let hook_agent: Arc<dyn jack_hooks::agent::AgentTransport> =
        Arc::new(crate::hooks_agent_driver::AgentHookDriver::new(
            provider.clone(),
            model.clone(),
            cwd.clone(),
            engine.clone(),
            trust,
        ));
    let hooks = jack_core::hooks::open_session_seam(
        &config_home,
        &cwd,
        plugin_dirs,
        crate::plugin_ident::MANIFEST_DIR,
        &plan.id,
        Some(hook_prompt),
        Some(hook_agent),
    );
    // #346: one store handle for the session — the lead arms the write seam, each spawned child
    // gets a clone as a **recall source only**, so a long sub-agent run folds like the lead.
    let dynmem = jack_core::dynmem::DynmemStore::open(&config_home)
        .with_workspace(cwd.to_string_lossy().into_owned());
    // #714: the dense tier's counters, reported ONCE at session end. The store handle is duplicated
    // here because `dynmem` itself is moved into the agent's builder below (`with_dynmem_store`,
    // which leaves the handle with the agent). Duplicating it costs nothing — its state is behind
    // `Arc`s — and the once-guard lives beside it, so an exit path that reaches the session end twice
    // still emits one line.
    let dense_exit = Arc::new(jack_core::dynmem::DenseExitLine::default());
    let dense_exit_store = dynmem.clone();
    // #801: the vectors a finished backfill parked must reach disk when the session ends. A drop
    // guard, for the same reason `Prepared` carries the scratch guard: it lives on the prepared
    // session, so BOTH drivers (`-p` and the held run) reach it from every exit — the normal end
    // of the loop, each early `return ExitCode`, the provider error arm, and a panic unwinding the
    // turn — with no call site to remember.
    let dense_flush = jack_core::dynmem::DynmemFlush::arm(dynmem.clone());
    // #609 (3): ONE cell for this run's write-set violations, shared by the lead and every graph
    // subtask's guard, so a refusal inside a child is counted where the terminal frame reads it.
    let write_set_violations = Arc::new(std::sync::atomic::AtomicU32::new(0));
    // #684: the run's model-time cell and its sub-agent token total, shared on the same rule as the
    // counter above — a sub-agent's model calls happen in the child, so without these the frame's
    // `duration_api_ms` and `usage` reported the lead alone.
    let api_ms = Arc::new(AtomicU64::new(0));
    let children_usage = Arc::new(std::sync::Mutex::new(jack_core::UsageTotals::default()));
    // #468: the driver keeps this handle to deposit drained team-inbox text; the agent gets a
    // clone so the text enters a turn through `peek_queued_prompts`, the same seam a steered
    // interactive prompt uses.
    //
    // #797: created BEFORE the `Agent` runner is built rather than after it, because a child
    // spawned through that runner now gets the same queue — a steer typed while the lead is
    // blocked inside an `Agent` call has to reach the child's next tool round, not the lead's.
    let prompts = jack_core::PromptQueue::new();
    let (runner, graph_spawner) = crate::subagents::agent_tool_runner(
        provider.clone(),
        agent_config.clone(),
        cwd.clone(),
        engine.clone(),
        // #862 N1: the UNION, never `add_dir` alone — a child of a `--add-write-dir` launch must
        // inherit the grant or the #419 latch refuses it the same subtrees it refused the lead.
        // Fed once for both uses (`extra_roots` and the child's read scope via `PermittedRunner`).
        jack_perm::peer_origin::authorised_roots(add_dir, add_write_dir),
        // #749 F3: the operator's resolved write roots (workspace + `--add-write-dir`), so the tree
        // fence allows a child's write into a directory the lead was granted. A child cannot widen
        // this set itself — it only inherits the lead's launch flags.
        crate::subagents::child_fence_write_roots(&cwd, add_write_dir),
        trust,
        // The session facts the lead's own assembled prompt renders from. `ChildFactory::build`
        // derives the sub-agent trailer's `# Environment` block from them (P-22), so the child
        // carries the same §2.11 text the lead does — no empty block is passed here.
        facts.clone(),
        // #356: the same deny decision the lead's own surface uses, so a spawned child inherits
        // `--disallowed-tools` (removal) and `JACK_PERM_DENY` (permission rule) instead of
        // rebuilding `default_set` and regaining the removed tool.
        denied.clone(),
        // #491: the same sink the lead's own `Monitor` reports through, so a child's watch deposits
        // on this session's channel and fires `relay_wake` — the end-of-run wait already listens.
        Some(monitor_sink.clone()),
        channel.clone(),
        // #797: the same queued-prompt channel the lead arms, so a steer typed while the lead is
        // blocked inside an `Agent` call reaches a model at the child's next tool round.
        prompts.clone(),
        // The same seam, cloned into the `Agent` runner: a real spawn fires
        // `SubagentStart`/`SubagentStop` — not just the unit test.
        Some(hooks.clone()),
        // #303 S1: the same registry the lead holds, so a spawn counts against the worker cap.
        tasks.clone(),
        // #319: `-p` draws no tree, so no observer is wired (it would have no renderer to feed).
        None,
        // #346: the same handle the lead arms below — children fold against this session's store.
        Some(dynmem.clone()),
        // #388d: the plugin agents the session advertises; a spawn by name resolves to its own
        // body/tools through the child factory.
        plugin_agents,
        // #744: the skill catalog names, so an `Agent` call naming a skill is redirected to the
        // `Skill` tool rather than refused as an unknown agent type.
        crate::skills::skill_names(&discovered),
        // #823: the session's resolved local-build posture, so a spawned child arms the same floor
        // and a `cargo test` from a sub-agent is refused by the same rule the lead answers to.
        local_build_forbidden,
        // …and the operator's per-command exemptions, so a child inherits the session's escape too
        // rather than refusing a command the operator already exempted for the lead.
        local_build_allow.clone(),
        // #420: the same registry the `SendMessage` runner above holds — a named spawn is
        // continuable, and a name never silently resumes one.
        Some(Arc::clone(&spawned)),
        // #445: the same §10.2 judge the lead holds, so a spawned child's gate can actually
        // judge its own tool-free turn instead of reporting `unjudged` (and now blocking).
        Some(judges.transport()),
        // #609 (3): the same counter the lead reports from — the child's guard increments it.
        Arc::clone(&write_set_violations),
        // #684: the same two cells the lead reports from — a child's model time and tokens land
        // there, so the frame reports the run tree's totals rather than the lead's alone.
        Arc::clone(&api_ms),
        Arc::clone(&children_usage),
        // #743: `-p` creates no worktree and arms no cwd cell (§#167), so there is no live tree to
        // follow — the child roots at the launch cwd, exactly as before.
        None,
        Box::new(runner),
        // #973: the plan journal, so a row a promoted child was parked on is settled at its join.
        // `None` on an unpersisted run, where nothing was parked.
        graph_journal.clone(),
    );
    // #348: the deny gate is OUTERMOST, so a removed/denied `Agent`, `SendMessage`, MCP, or
    // `find_tools` call is refused before any by-name intercept can run it.
    // #399: inside the gate, `StopWorker` fronts the whole set so a lead can stop exactly one of
    // several running workers; every other tool falls through unchanged.
    let stop = jack_core::StopWorkerRunner::new(tasks.clone()).with_inner(runner);
    // #431: the same registry also answers `TaskOutput` (read a task's output) and `TaskStop`
    // (stop one task by id). Each fronts the set and falls through, so nesting is only routing.
    let output = jack_core::TaskOutputRunner::new(tasks.clone()).with_inner(Box::new(stop));
    let task_stop = jack_core::TaskStopRunner::new(tasks.clone()).with_inner(Box::new(output));
    // #431: the team lifecycle. It sits INSIDE the deny gate (a removed `TeamCreate` must be
    // refused before it writes a directory) and outside the `SendMessage` layer, because it owns
    // the two directories that bus mails into. The lead's own `agent_type` is `general-purpose`:
    // this session names no type, and an omitted type is the documented `general-purpose` default.
    let teams = jack_core::TeamToolRunner::new(
        jack_core::TeamStore::new(config_home.clone()),
        jack_core::TeamMember::new(
            jack_core::DEFAULT_SENDER,
            plan.id.clone(),
            "general-purpose",
        ),
    )
    .with_tasks(tasks.clone())
    .with_inner(Box::new(task_stop));
    // #672 F2: inside the deny gate (a removed/denied name is refused by the gate first) and
    // outside EVERY runner that intercepts a name ahead of the gated runtime, so an
    // untrusted-origin `SendMessage` or `mcp__*` call is answered by the same engine the runtime
    // would have consulted.
    let intercepted =
        EgressInterceptRunner::new(Box::new(teams), engine.clone(), cwd.clone(), trust);
    let runner: Box<dyn ToolRunner> =
        Box::new(DenyRunner::new(denied.clone(), Box::new(intercepted)));
    // #468: `prompts` is created above, before the `Agent` runner, so its children share it
    // (#797). The driver keeps this handle to deposit drained team-inbox text; the agent gets a
    // clone so the text enters a turn through `peek_queued_prompts`, the same seam a steered
    // interactive prompt uses.
    // #515: one `Arc` to the session's Hunch transport, taken before `with_session_judges` consumes
    // `judges` — the reply-language guard must outlive that move.
    let language_judge = judges.transport();
    // #764: the `WatchOutput` judge, from the SAME session transport and for the same reason as
    // `language_judge` — the slot taken at registration was empty, and this is what fills it before
    // any turn runs. A watcher armed after this point is judged; one armed before it is not, which
    // is why registration and this line are both ahead of the first request.
    watch_judge.set(Arc::new(crate::watch_hunch::HunchWatchJudge::new(
        Arc::clone(&language_judge),
    )));
    // #604 stage 3: the ACTING half's transport, taken from the SAME `Arc` for the same reason —
    // and folded with the flag HERE so the after-turn step carries no second gate. `None` unless
    // `JACK_CWD_JUDGE` is truthy, so a default session makes no judge call and moves nothing.
    let cwd_judge: Option<Arc<dyn jack_dynmem::JudgeTransport>> =
        if jack_core::cwd_deliverable::CwdJudgeSetting::from_process().is_on() {
            Some(Arc::clone(&language_judge))
        } else {
            None
        };
    // #600: the general done-check's deriver — one bounded side-call on the session's own provider
    // and model, over the run's call log. Armed unconditionally and INERT until
    // `VerificationSettings::done_check` is on: the flag is the A/B switch, so arming must not be a
    // second gate that could silently disagree with it. Taken before `agent_config` moves below.
    //
    // #651 (A.5): the derivation is held to the task's own stated acceptance — a criterion with no
    // span in the task text is dropped rather than judged. Wrapped here, not inside the loop, so the
    // rule covers the deriver this run actually arms and `Agent::with_criteria_deriver` stays a seam
    // that hands a scripted derivation through unchanged (the #600/#608 rows depend on that).
    let criteria_deriver = Arc::new(jack_core::verify::SpannedDeriver::new(Arc::new(
        jack_core::verify::ProviderDeriver::new(provider.clone(), agent_config.model.clone()),
    )));
    // #611 Stage 2: the planner split — resolved BEFORE `agent_config` moves into `Agent::new`
    // below, and `None` unless the graph pilot's switch (`JACK_GRAPH`, ON by default since #609) is
    // truthy. Taking the model here rather than
    // re-resolving it is what keeps the planner on the session's own model, so a planner turn can
    // never be charged to a model the session was not configured to run.
    let planner_split: Option<Arc<dyn jack_core::planner::PlannerSplit>> = (graph_journal
        .is_some()
        && jack_core::planner::PlannerSettings::from_env().planner)
        .then(|| {
            Arc::new(jack_core::planner_spend::ModelPlanner::new(
                provider.clone(),
                agent_config.model.clone(),
            )) as Arc<dyn jack_core::planner::PlannerSplit>
        });
    // #640 item 1: arm the reasoning agent's producer on the SHIPPED path. `--print` is the driver
    // the bench adapter runs, so without this line every arm of the recovery experiment is "agent
    // off" no matter what `JACK_REASONING_AGENT` says. Built before `agent_config` moves so the
    // window's model is read from the session's own config and can never be a model this run was
    // not configured to call.
    let reasoning = reasoning_window(
        // `shared_provider` returns the `Box<dyn Provider>` that `Agent::new` takes; the window
        // shares its provider across consults and so takes an `Arc`. Converting here keeps the
        // `SharedProvider` wrapper (which forwards the attempt tag) instead of unwrapping it.
        Arc::from(crate::subagents::shared_provider(provider.clone())),
        agent_config.model.clone(),
        &config_home,
        // #397: the session's SAGE surface, so the -p driver's lesson store is node-backed too.
        Some(&crate::sage::session_surface()),
    );
    // #640 item 3: a seed that is present-but-unusable must not read as "there are no lessons".
    // Announced once, at launch, because by the time the choice fires the run cannot tell the two
    // apart — and an experiment that thinks its seed loaded would report "no effect" with full
    // confidence. Silent when the switch is off or the scope is simply empty.
    if let Some(problem) = reasoning.as_ref().and_then(|window| window.seed_problem()) {
        eprintln!("reasoning agent: {problem}");
    }
    // #794: routing travels as LOCALS, not through `AgentConfig`, because `agent_config` is moved
    // into `Agent::new` on the next statement and `with_route` runs after it. Armed only when the
    // switch resolved ON, so an off run keeps the judge `None` and the candidate list empty.
    let route_enforce = route_settings.enforce;
    let route_candidates = if route_enforce {
        route_candidates
    } else {
        Vec::new()
    };
    let route_judge = route_enforce.then(|| judges.transport());
    let agent = Agent::new(
        crate::subagents::shared_provider(provider.clone()),
        agent_config,
    )
    .with_tools(tools, runner)
    // #868 slice 2: the armer a refused wait is converted through. Both gates are required, as
    // with every arm here — this call and the `JACK_WAIT_CONVERT` switch — so an agent built by an
    // embedder keeps its pre-#868 behaviour.
    .with_wait_armer(wait_armer)
    // §7 (#305): choose the advertised subset at each turn start (shortlist → judge), carry the
    // stub block on the system prompt, and age the loaded set at turn end for eviction.
    .with_tool_selector(selector)
    // #306 S1: the driver keeps a clone so it can tell a pending report from none after `run`.
    .with_background_reports(channel.clone())
    // #468: same channel for a drained team-inbox message, so a headless lead's turn carries it.
    .with_queued_prompts(prompts.clone())
    // #876: peer messages are presented at the fold seam as their own block with their own
    // marks and item list — never merged into the goal of the turn in flight.
    .with_peer_inbox(peer_inbox_state.clone())
    // #220 slices 2+3: arm the fold's recall AND the store WRITE seam over one shared store, so the
    // fold recalls what this session has written (#235). Fail-open — an empty store leaves the
    // request byte-identical until memory exists (invariant 3).
    .with_dynmem_store(dynmem)
    // #699 stage 1: arm the memory prefetch for this run. Two gates are required and
    // both are unchanged — this call, and the `JACK_MEMORY_PREFETCH` switch resolved at
    // construction (default OFF). Without this line the switch could never arm anything:
    // `prefetch_armed` would stay false for every Agent the CLI builds, so the arm would be
    // unreachable from the binary and the A/B could only ever be driven from a unit test.
    .with_memory_prefetch()
    // #699 stage 2: arm the turn-scoped hot set. Same two gates as above — this call and the
    // `JACK_MEMORY_HOTSET` switch resolved at construction (default OFF) — because stage 2 is the
    // first stage that can change WHAT the model is told, so an environment variable alone must
    // never select it for every Agent the process builds.
    .with_memory_hotset()
    // #711 S2: the companion's memory duty. Same two-gate shape as the #699 pair above — the
    // `JACK_COMPANION_MEMORY` switch AND this call — but the OWNER is the observation bus: the
    // warm set lives on it, so a write by any agent (the lead's or a sub-agent's) invalidates it
    // through the bus consumer. With the switch off, or no bus, this is `None` and the agent keeps
    // its own #699 hot set exactly as before.
    .with_companion_memory(
        jack_config::companion_memory_from_env()
            .then(jack_core::companion::armed_bus)
            .flatten()
            .map(|bus| bus.memory()),
    )
    // #711 S3: the steer stage. The same two gates as the pair above — the `JACK_COMPANION_STEER`
    // switch AND an armed bus to own — because the desk is a bus consumer: with either gate closed
    // this is `None`, nothing is drained, and the agent's message assembly is byte-identical to the
    // turn it made before S3 existed.
    .with_companion_steer(
        (jack_config::companion_steer_from_env() || jack_config::companion_interrupt_from_env())
            .then(jack_core::companion::armed_bus)
            .flatten()
            .map(|bus| bus.steer()),
    )
    // #711 S4: the interrupt stage rides the SAME desk (it is what already sees T1/T2 and T4), on
    // its own switch. With this off the desk behaves exactly as it did in S3 and an interrupt
    // trigger degrades to a steer; with it on, the stage is armed and T4/ignored-steers cancel.
    .with_companion_interrupt(jack_config::companion_interrupt_from_env())
    // #201: the cross-session decisions tier — a short (below-budget) session still sees SAGE
    // recall. Wraps the transcript store armed on the line above; the adapter is fail-open and
    // bounds the wire call so an unreachable node can never stall the turn.
    // #221 arming: build the active-thread tier (its done file beside the dynmem store, restored
    // for this session) and the live judge, then arm it. Fail-open — an unreachable judge leaves
    // the tier a quiet no-op.
    //
    // #443: `with_session_judges` also arms the report-back gate, auto-dispatch and the
    // verification gate from the SAME transport the deferred selector above holds, so the session
    // runs one Hunch child rather than one per call site.
    // #515: the reply-language guard rides the SAME Hunch transport, on the main lane only. A
    // sub-agent leaves it off: a child's report is the lead's to relay, and redoing a child's turn
    // would charge the work twice. Its `Arc` was taken before `with_session_judges` moves `judges`,
    // so the transport outlives the move.
    .with_language_guard(Some(language_judge))
    // #806: the drift CORRECTION, resolved once here from the process switch. Separate from the
    // guard above because it changes the request bytes; off (the default) and the redo request is
    // byte-identical to the pre-#806 path.
    .with_language_correction(jack_core::language_guard::CorrectionSettings::from_env())
    // #794: the same session transport, so the routing judge is the one every other judge site
    // uses. Armed only when the switch resolved ON, so an off run keeps the field `None`.
    .with_route(route_settings, route_candidates, route_judge)
    .with_session_judges(
        judges,
        &config_home,
        &plan.id,
        dispatch_settings,
        verify_settings,
    )
    .with_task_registry(tasks.clone())
    // #611 Stage 2: arm the branch-triggered planner split — the settings switch, the graph it
    // reads its frontier from, and the inference it spends.
    //
    // The journal is the SAME value Stage 3 arms below (one `Journal` cloned per holder, never a
    // second `Journal::new`), so the planner reads exactly the graph `TodoWrite` writes. The
    // contiguous `with_planner_*` / `with_graph_*` block is deliberate: the graph journal is what
    // makes the planner meaningful, so a reader sees the three arms together.
    //
    // Every arm is gated on the graph pilot's one switch (`JACK_GRAPH`, ON by default since #609),
    // and the split additionally on a persisted session
    // (no graph on disk ⇒ nothing to plan over), so the switch on with nothing to plan over builds
    // the linear loop: no planner, no inference.
    .with_planner_settings(jack_core::planner::PlannerSettings::from_env())
    // #612 Stage 3: give the agent the SAME journal the `TodoWrite` tool mirrors into (above) and
    // the SAME sub-agent dispatch the `Agent` tool uses, so the worker pool can run a ready
    // subtask as a normal child. Both are armed only for a persisted session: an unpersisted run
    // has no graph on disk and no id to name a claims dir after.
    //
    // Arming changes nothing by itself — `run_graph_pool` returns immediately unless the switch is
    // on AND the deprecated size parse is above its default of 1, so the shipped path is the one
    // that ran before this MR.
    .with_graph_journal(graph_journal.clone())
    .with_graph_workers(
        graph_spawner,
        store.graph_path(&plan.id).with_extension("claims"),
    )
    .with_planner_split(planner_split)
    // #609 (3): the counter the children's guards increment — the same cell this agent reports
    // through `graph_counts`, so a refused write is visible in the terminal frame.
    .with_write_set_violations(Arc::clone(&write_set_violations))
    // #684: the two cells every child adopts — the lead's own calls land here and its children's
    // are summed from here, so `duration_api_ms` and `usage` are the run tree's totals.
    .with_tree_accounting(Arc::clone(&api_ms), Arc::clone(&children_usage))
    // #600: the general done-check's deriver. Inert until `done_check` is on (see above), so this
    // changes nothing for a run that has not opted in.
    .with_criteria_deriver(Some(criteria_deriver))
    // #640 item 1: the reasoning producer built above. Armed unconditionally and INERT while
    // `JACK_REASONING_AGENT` is off — `consult_recovery` returns before reading the store, so an
    // ordinary launch is byte-identical to the one that ran before this line existed.
    //
    // #640 stage 5: `clone()` because the window is shared by two owners on purpose — the loop
    // consults with one handle mid-run and the driver writes with the other after the run returns.
    // The clone shares provider, similarity and store, so both see one live set.
    .with_reasoning(reasoning.clone());
    // #201 + #697: the cross-session decisions tier — a short (below-budget) session still sees
    // SAGE recall. Wraps the transcript store armed above; the adapter is fail-open and bounds the
    // wire call so an unreachable node can never stall the turn.
    //
    // #697 arms it AFTER the chain on purpose: `decision_tier` answers `None` when the memory tier
    // is off (`JACK_SAGE_MEMORY_TIER=off`), and then `with_decision_tier` is never called —
    // deliberately no tier-shaped object is left behind for a refresh to talk to. Splitting the
    // chain to express that is what rustfmt rejected, and the shipped chain reads better whole.
    let agent = match crate::sage::decision_tier(sage_surface.clone()) {
        Some(tier) => agent.with_decision_tier(tier),
        None => agent,
    };
    // §13 (#303 S2): arm the harness-side turn-end memory capture over the live bridge. No live
    // node leaves it off — the startup notice above already names the absent bridge, and the turn
    // path stays byte-identical.
    let memory = crate::sage::memory_capture(&sage_surface).ok();
    let agent = match &memory {
        Some(capture) => agent.with_memory_capture(capture.clone()),
        None => agent,
    };
    // #682: a repository-supplied project memory file (`<cwd>/JACK.md`, model-visible by design)
    // arms the named-paths-only untrusted latch for EVERY turn of this session, so a path the file
    // names outside the workspace is refused. Seeded through `with_untrusted_origin` (the
    // inherited slot) rather than a per-turn latch, so the reset in `run_with_inner` keeps it.
    let agent = match crate::session_facts::untrusted_project_memory(&facts) {
        Some((origin, text)) => agent.with_untrusted_origin(origin, text),
        None => agent,
    };

    // Open (or copy, or create) the transcript before the model call, so the user turn is on
    // disk even if this process is killed mid-turn (§5, §6).
    let session: Option<Session> = if plan.persist {
        // #753: the session being opened, so a refusal can name the one that is held.
        let opening = plan.resume_from.as_deref().unwrap_or(&plan.id);
        let opened = match &plan.resume_from {
            Some(parent) if plan.fork => store.fork(parent, &plan.id),
            Some(parent) => store.resume(parent),
            None => store.create(&plan.id),
        };
        Some(opened.map_err(|err| {
            // A session open elsewhere is not a generic I/O failure: name the holder and the way
            // out, in the same words the interactive launch uses.
            if err.kind() == std::io::ErrorKind::WouldBlock {
                eprintln!("error: {}", store.refused_message(opening));
            } else {
                eprintln!("error: session: {err}");
            }
            ExitCode::from(1)
        })?)
    } else {
        None
    };

    // #696 item 1: the tier notices deferred near the top are DELIVERED here — off, the same
    // collect-then-write loop in place; on, handed to a printer thread so the join no longer sits
    // between setup and the first request at all. `-p` may write them on stderr: no terminal
    // takeover has happened, and each line is a whole `write` of its own so it cannot interleave
    // mid-line with anything.
    notices.deliver(|notice| eprintln!("{notice}"));

    Ok(Prepared {
        agent,
        session,
        cwd,
        config_home,
        model,
        session_id: plan.id.clone(),
        peer_inbox_state: peer_inbox_state.clone(),
        graph_path: plan.persist.then(|| store.graph_path(&plan.id)),
        // #640 stage 5: the handle the driver writes with once the run's ending is known. `agent`
        // holds the other clone; both share the same store, so a write here is visible to the next
        // run's read through the stage 4 file store.
        reasoning,
        tool_names,
        history: file_history,
        peer_identity,
        hooks,
        memory,
        sage: sage_surface.clone(),
        reports: channel,
        prompts,
        tasks,
        relay_wake,
        monitors,
        monitor_watches: monitor_sink.clone(),
        shell_jobs,
        cwd_observation: None,
        cwd_judge,
        // #604 stage 4: the guard armed the instant the dir could exist, moved in here so the
        // drivers hold the removal for the whole run. Moving it (rather than resolving a second
        // one) is what keeps the arm-then-hand-off a single guard: two guards would remove the
        // same path twice, which is harmless but would make "armed once" untrue.
        _scratch: scratch,
        // #714: the once-per-session guard and the handle its line is read from, moved to the driver
        // so the session end can report the dense tier's counters after `agent` owns the store.
        dense_exit,
        dense_exit_store,
        // #801: held for its `Drop` alone, like `_scratch` above.
        _dense_flush: dense_flush,
    })
}

/// The sender name this session puts on the wire. With `--name <n>` (#142) it is that name
/// verbatim — the session identity a workspace manager and the peer board address it by. Without
/// it, the observed cwd-basename + 2-char-suffix form (`peerC-yj` for cwd `/tmp/peerC`,
/// `peer-message-frame.md` §2): the exact suffix rule is **held** (spec §5), so Jack derives a
/// stable, session-unique 2-hex suffix so two sessions in one cwd do not collide.
pub(crate) fn peer_name(cwd: &std::path::Path, session_id: &str, name: Option<&str>) -> String {
    if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
        return name.to_string();
    }
    let base = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("jack");
    let suffix: String = session_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(2)
        .collect();
    format!("{base}-{suffix}")
}

/// The final assistant text of a transcript (the run's answer). Shared with the free-lead
/// dispatcher (`subagents::RuntimeDispatcher`) so a background child's terminal report is the same
/// text a foreground child would have folded (#181).
pub(crate) fn final_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|message| {
            if message.role != Role::Assistant {
                return None;
            }
            let joined: String = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            (!joined.is_empty()).then_some(joined)
        })
        .unwrap_or_default()
}

/// #381: report a final text that promises a resume this process cannot perform.
///
/// The operating-discipline overlay forbids the phrasing ("Never end the turn promising to continue
/// later: nothing will wake you"), but an instruction is not enforcement — a model that ignores it
/// leaves the operator waiting for a follow-up that never comes. Every driver that can end a turn
/// calls this at its own ending seam, so the same phrasing is named the same way in `-p`, the held
/// session and the TUI.
///
/// A promise that NAMES its handoff is honest — either it names who must resume, or it names an
/// armed mechanism (a `Monitor`, a watch, a background child that genuinely holds the run open).
/// Those are left alone: the overlay asks for exactly that form. What is reported is the bare
/// promise, which is the shape that strands the user.
///
/// `to_stderr` is the only difference between the drivers, and it is not cosmetic: `-p` and the held
/// session print to a normal stderr, while the TUI owns the alternate screen and an `eprintln!`
/// there would corrupt the display (#325). The debug log is written in every case, so `--debug`
/// carries the notice whichever driver ran.
pub(crate) fn note_promised_resume(text: &str, seam: &str, to_stderr: bool) {
    for hit in jack_core::promised_resume::promised_resume(text) {
        if hit.named_handoff {
            continue;
        }
        let wait = if hit.waits_for_event {
            "waits for an outside event"
        } else {
            "names no event"
        };
        let line = format!(
            "notice: this turn ends promising to continue later — nothing will wake it (#381). \
             {seam}, and the promise {wait}: \"{}\". Keep watching the event inside the turn, arm a \
             watch that wakes it, or say who must resume it.",
            hit.sentence
        );
        jack_provider::debug::log(&line);
        if to_stderr {
            eprintln!("{line}");
        }
    }
}

/// Check a run's final text against a `--json-schema` (#166, surface parity S4).
///
/// The observed contract (`docs/spec/core/observation-sweep-noninteractive.md` §#166,
/// `docs/spec/core/cli-surface.md` §3) is *structured-output validation*: the model returns a
/// value that must satisfy the schema. Jack implements the **subset** it can defend from
/// observation — the output must be valid JSON, its `type` must match, and every name in the
/// schema's `required` array must be present. The full JSON-Schema keyword set (properties,
/// `$ref`, `oneOf`, …) is **non-coverage** (#166). The value is returned as a `String` reason on
/// mismatch so the caller can print it after `Error: --json-schema validation failed: `.
fn schema_check(schema: &Value, output: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(output)
        .map_err(|err| format!("the run's output is not valid JSON: {err}"))?;
    check_schema(schema, &value)
}

/// The JSON-Schema subset described on [`schema_check`], over already-parsed values.
fn check_schema(schema: &Value, value: &Value) -> Result<(), String> {
    if let Some(expected) = schema.get("type").and_then(Value::as_str) {
        let ok = match expected {
            // `integer` is a numeric JSON-Schema type; `number` also admits a float.
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            other => return Err(format!("unsupported schema type `{other}`")),
        };
        if !ok {
            return Err(format!(
                "expected type `{expected}`, got `{}`",
                type_name(value)
            ));
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        let object = value
            .as_object()
            .ok_or_else(|| "`required` applies only to an object output".to_string())?;
        for key in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(key) {
                return Err(format!("missing required property `{key}`"));
            }
        }
    }
    Ok(())
}

/// The JSON type name of a value, for the diagnostic in [`check_schema`].
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// #855: one inbound prompt, as the `stream-json` line the stdin path would have read.
///
/// Going through the same LINE rather than round the `user_text` reader is what keeps the two wires
/// one path: a queued prompt is parsed, validated and echoed by exactly the code a typed one is, so
/// neither can drift and the skip-a-bad-line rule applies to both.
///
/// ## A web `say` does NOT dispatch a slash command (#855 review)
///
/// Slash dispatch lives at the `-p`/TUI entry point (`main.rs`, before any turn exists), not in this
/// held loop — so a typed line beginning with `/` is not dispatched here either. A `say` inherits
/// exactly that: `/foo` reaches the model as the literal text `/foo`. Sending it through
/// `slash::classify` here instead would make the web wire quietly STRONGER than the pane wire, and
/// a `/model`-style switch would then change session state from a chat client while doing nothing
/// from a pane. Fixed by documenting, and pinned by
/// `inbound_tests::a_slash_say_is_literal_text_like_a_typed_line`.
#[cfg(feature = "live-transport")]
fn say_as_line(text: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] },
    })
    .to_string()
}

/// #855: park until EITHER wire produces the next prompt: a typed stdin line, or an inbound `say`.
///
/// The queue is checked first on every pass, so a queued prompt is taken immediately and a typed
/// line cannot starve it. The stdin wait carries the poll window — short enough that an idle
/// session picks a `say` up promptly, long enough not to spin.
///
/// A `busy` is NOT consumed here: the responder already answered it without queueing, so this
/// only ever sees a prompt the session agreed to run.
#[cfg(feature = "live-transport")]
fn wait_for_input(
    inbound: &mut Option<(
        crate::herdr_launch::Inbound,
        std::sync::mpsc::Receiver<jack_herdr::server::SayRequest>,
    )>,
    stdin: &std::sync::mpsc::Receiver<std::io::Result<String>>,
) -> Option<std::io::Result<String>> {
    loop {
        if let Some((_, rx)) = inbound.as_ref() {
            match rx.try_recv() {
                Ok(say) => return Some(Ok(say_as_line(&say.text))),
                // The responder thread is gone, so nothing can ever arrive again: leaving the arm
                // bound would re-check a dead channel forever.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => *inbound = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        match stdin.recv_timeout(std::time::Duration::from_millis(25)) {
            Ok(line) => return Some(line),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                // EOF. A prompt queued just before it still deserves its turn; the next pass
                // finds stdin closed again and ends the loop.
                return match inbound.as_ref().map(|(_, rx)| rx.try_recv()) {
                    Some(Ok(say)) => Some(Ok(say_as_line(&say.text))),
                    _ => None,
                };
            }
        }
    }
}

/// #855 without the live transport: no inbound wire, so this is the plain blocking read the loop
/// always had.
#[cfg(not(feature = "live-transport"))]
fn wait_for_input(
    _inbound: &mut Option<()>,
    stdin: &std::sync::mpsc::Receiver<std::io::Result<String>>,
) -> Option<std::io::Result<String>> {
    stdin.recv().ok()
}

/// Extract the user text from one observed `stream-json` input frame:
/// `{"type":"user","message":{"role":"user","content":[{"type":"text","text":"…"}]}}`.
fn user_text(value: &Value) -> Option<String> {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let blocks = value.get("message")?.get("content")?.as_array()?;
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            out.push_str(block.get("text").and_then(Value::as_str)?);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// #856: the stderr wording for a line that is not JSON, minus the parser's own message.
///
/// Fixed prefix, so the report is greppable and the same on every run; the `serde_json` error is
/// appended by the caller because it says WHERE in the line the parse died, which is the half a
/// sender needs to fix it.
const STDIN_NOT_JSON: &str = "error: --input-format stream-json expects one JSON object per line";

/// The second kind — a line that IS JSON but is not a user frame.
///
/// It carries the expected shape because a plain-text sender has no other way of learning it, and
/// the message is the only documentation a stray keystroke is going to reach.
const STDIN_NOT_A_USER_FRAME: &str = "error: --input-format stream-json expects a user frame: \
     {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"…\"}]}}";

/// The `code` every skipped-line event carries. An OPEN string in an existing taxonomy, not a new
/// one: `error.code` is already defined as an open string with `busy` as its one v1 member
/// (`docs/spec/herdr/pane-protocol.md` §5, `jack_herdr::AgentFrame::Error`), so a second code is
/// the vocabulary's own way of saying "this is a different error".
///
/// This is the whole answer to "how does a consumer tell a skipped line from a real failure": a
/// real failure ends the run and arrives as `result` with `subtype`/`is_error` set; a skip arrives
/// as `type: "error"` with THIS code and the session carries on to its next turn.
const STDIN_SKIPPED_CODE: &str = "stdin_skipped";

/// How much of the offending line the event echoes back. A skip report is a diagnostic, not a
/// replay: the whole line is the caller's own input, and it is already on the stderr side of a
/// local reader.
const SKIP_INPUT_MAX_BYTES: usize = 512;

/// The stream-json event for a skipped stdin line: `{"type":"error","code":…,"message":…}`.
///
/// The shape is the codebase's EXISTING error frame — `jack_herdr::AgentFrame::Error`, pinned by
/// `docs/spec/herdr/pane-protocol.md` §5 and by `conformance/fixtures/herdr/renderer-contract.md`
/// ("`f.type === \"error\"` → shows `f.code` / `f.message`") — rather than a new one. `stream_json`
/// has no error event of its own (`is_error` is a flag on `result` and `tool_result`, not a frame
/// kind), so this is the nearest pinned shape and the one a herdr renderer already knows how to
/// draw.
///
/// It is deliberately NOT a `result` frame: a skipped line ran no turn and owes no terminal
/// answer, so emitting one would break "one `result` per turn" for a turn that never happened, and
/// every adapter that reads the LAST `result` (`bench/tbench2-adapter/jack_agent.py`) would take a
/// skip for the turn's answer.
///
/// Unlike the herdr frame this carries `session_id` and `uuid`, like every other line on this
/// stream, so a local consumer can attribute the skip to a session and order it. `input` is the
/// offending line cut to [`SKIP_INPUT_MAX_BYTES`]; `message` is the stderr wording, character for
/// character, so both surfaces say the same thing.
///
/// Written once per skipped line, and never repeated.
fn skipped_stdin_event(reason: &str, line: &str, session_id: &str, seq: &mut u64) -> Value {
    let mut input = line.to_string();
    if input.len() > SKIP_INPUT_MAX_BYTES {
        // Walk BACK to a char boundary rather than assuming one: the cut is a display device, and
        // a line of multi-byte text must not panic the skip path itself.
        let mut cut = SKIP_INPUT_MAX_BYTES;
        while !input.is_char_boundary(cut) {
            cut -= 1;
        }
        input.truncate(cut);
        input.push('…');
    }
    serde_json::json!({
        "type": "error",
        "code": STDIN_SKIPPED_CODE,
        "message": reason,
        "input": input,
        "session_id": session_id,
        "uuid": next_event_id(seq),
    })
}

/// #856: report one unusable stdin line ONCE — one stderr line and one stream event — and let the
/// caller carry on with the session.
///
/// The event goes through [`emit_line`] (flush per line) and then [`publish`], so a local reader
/// and an attached herdr client are told together and neither has to wait for a turn boundary to
/// learn that its last line was dropped.
fn skip_stdin_line(
    reason: &str,
    line: &str,
    session_id: &str,
    seq: &mut u64,
    stream_seq: &std::sync::atomic::AtomicU64,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
) {
    eprintln!("{reason}");
    // The event takes an id from the shared counter, so the observer's next id cannot collide with
    // it; the cursor is stored back for exactly the reason the per-turn `init` stores it.
    let event = skipped_stdin_event(reason, line, session_id, seq);
    stream_seq.store(*seq, Ordering::Relaxed);
    if let Ok(line) = serde_json::to_string(&event) {
        emit_line(&line);
        publish(&line, herdr_stream);
    }
}

/// A monotonic per-event id, so a consumer can distinguish frames (deterministic, like the
/// renderer's).
fn next_event_id(seq: &mut u64) -> String {
    *seq += 1;
    format!("jack-{:08x}", *seq)
}

/// The `system`/`init` `slash_commands` array, DERIVED from the one command registry in
/// [`jack_tui::slash_menu::COMMANDS`] (#512, #528), in registry order.
///
/// The stream-json wire is a surface that names commands, so it must read the registry rather than
/// keep a copy. Before #528 it hand-listed five names while Jack served seven: a client reading the
/// wire contract was never told about `/review-queue` or `/rewind`, precisely the two commands it
/// could not discover. Deriving here keeps the wire, the completion menu, `/help` and the
/// interactive interception table from diverging again.
pub(crate) fn stream_init_slash_commands() -> Vec<String> {
    jack_tui::slash_menu::names().map(str::to_string).collect()
}

/// #605: write one `stream-json` line to stdout and **flush it immediately**.
///
/// The defect this exists for: a harness that pipes the run through `tee` lost every frame of a
/// trial that was killed at its timeout, because `println!` buffers when stdout is a pipe. A
/// grammar that only flushes at process exit writes nothing at all when the process is SIGKILLed
/// — and a benchmark harness kills on timeout, so the trials that need diagnosing most are
/// exactly the ones that leave no record.
///
/// Flushing per line costs one `write` syscall per frame, which a `stream-json` consumer choosing
/// this format has already accepted.
fn emit_line(line: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

/// #660: the text of a tool result, for the result frame.
///
/// Mirrors `jack_core::agent::tool_result_text` (private to that module, so this is a copy rather
/// than a call): a plain string is the result, and a content-block array is the join of its `text`
/// fields — the same extraction the session journal performs, so the frame and the journal agree on
/// what the result's text is.
fn frame_result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// #660: the two frame tallies a run keeps — calls put on the wire, results answered.
///
/// One handle rather than two `Arc`s so a terminal seam takes ONE extra argument instead of two.
/// Shared because the terminal frame is written from three places and two of them hold no
/// reference to the observer that incremented these.
#[derive(Default)]
pub(crate) struct FrameTallies {
    calls: std::sync::atomic::AtomicU32,
    results: std::sync::atomic::AtomicU32,
}

impl FrameTallies {
    /// The process-wide tallies for this run.
    ///
    /// Process-wide rather than threaded through every emitter on purpose. `stream-json` is a
    /// per-process format — one run, one process, one stdout — and the terminal frame is written
    /// from three places, two of which (the stopped path and the signal threads) hold no reference
    /// to the observer. A global read keeps this change to a NEW type plus its emit site, with no
    /// new parameter on `emit_result`, `emit_stopped_result`, `emit_interrupted_result` or
    /// `StopFrame` — the four signatures a second in-flight change (#659) may also touch.
    ///
    /// A held session runs several turns in one process, so its count is cumulative for the
    /// session; it stays 0 unless a call genuinely never received a result. That is stated in the
    /// spec page rather than papered over.
    pub(crate) fn global() -> &'static Self {
        static TALLIES: std::sync::OnceLock<FrameTallies> = std::sync::OnceLock::new();
        TALLIES.get_or_init(FrameTallies::default)
    }

    /// Calls a `tool_use` block went out for and no `tool_result` frame came back for.
    ///
    /// Saturating: a defensive result counted twice must read as `0`, never as a wrapped huge
    /// number that would look like a catastrophically truncated run.
    pub(crate) fn unanswered(&self) -> u32 {
        self.calls
            .load(Ordering::Relaxed)
            .saturating_sub(self.results.load(Ordering::Relaxed))
    }

    /// Start a fresh count for the turn about to run.
    ///
    /// The count belongs to ONE terminal frame, and a held session writes several in one process.
    /// Without this, a turn reports the SURPLUS LEFT BY AN EARLIER TURN: a call left unanswered in
    /// turn 1 would still be counted in turn 2 even if turn 2 answered everything it asked for.
    /// Process-global storage is what makes the reset necessary; the observer's construction is
    /// where a turn begins, so it is the one place that can do this without adding a parameter to
    /// the four emitter signatures #659 also touches.
    pub(crate) fn reset(&self) {
        self.calls.store(0, Ordering::Relaxed);
        self.results.store(0, Ordering::Relaxed);
    }
}

/// #605: the `-p` path's per-event `stream-json` emitter.
///
/// Before this, `-p` wired NO observer (its own comment said "`-p` draws no tree"), and every
/// frame was printed by one `emit_turn` call **after the turn loop returned**. Two consequences
/// made a killed run undiagnosable: nothing was on stdout until the turn ended, and the single
/// `assistant` frame carried only the final text — so no `tool_use` block ever appeared, even in a
/// run that completed.
///
/// This observer emits *as the loop reaches each event*: model text when a call's text completes,
/// and one `assistant` frame carrying a `tool_use` block per tool call. The terminal `result`
/// frame is still `emit_turn`'s job, so the frame vocabulary keeps its one emitter.
struct StreamJsonObserver {
    /// Shared with `emit_turn` so event ids stay monotonic across both emitters.
    seq: Arc<AtomicU64>,
    session_id: String,
    model: String,
    /// Text streamed for the CURRENT model call, emitted when that call's text completes.
    text: std::sync::Mutex<String>,
    /// #873: the advertised herdr stream, when this session promoted one.
    ///
    /// Every event below is written to stdout AND published here. Without this the observer
    /// reached only `emit_line`, so the socket carried the `init` (published by the caller before
    /// the observer exists) and the terminal `result` (published by the settle) — and NOTHING in
    /// between. A chat client then sat on a frozen turn for its whole length while the assistant
    /// text and every tool call went past it, unwatched.
    herdr_stream: Option<crate::herdr_launch::StreamPublisher>,
}

impl StreamJsonObserver {
    fn new(
        seq: Arc<AtomicU64>,
        session_id: String,
        model: String,
        herdr_stream: Option<crate::herdr_launch::StreamPublisher>,
    ) -> Self {
        // A new observer means a new turn is about to run, so the frame tallies start from zero —
        // see `FrameTallies::reset`. Doing it here keeps the emitters' signatures untouched.
        FrameTallies::global().reset();
        Self {
            seq,
            session_id,
            model,
            text: std::sync::Mutex::new(String::new()),
            herdr_stream,
        }
    }

    fn next_id(&self) -> String {
        format!("jack-{:08x}", self.seq.fetch_add(1, Ordering::Relaxed) + 1)
    }
}

impl jack_core::TurnObserver for StreamJsonObserver {
    fn text_delta(&self, text: &str) {
        if let Ok(mut buf) = self.text.lock() {
            buf.push_str(text);
        }
    }

    /// The model call's text is complete: emit it now, so a kill before the next tool round still
    /// shows what the model said. Empty text emits nothing — a call that only requested tools has
    /// no narrative of its own, and an empty `text` block would be noise a reader must skip.
    fn text_done(&self) {
        let Ok(mut buf) = self.text.lock() else {
            return;
        };
        let text = std::mem::take(&mut *buf);
        drop(buf);
        if text.is_empty() {
            return;
        }
        let ev = AssistantEvent::text_early(text, &self.model, &self.session_id, self.next_id());
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }

    fn tool_call(&self, call_id: &str, name: &str, input: &Value) {
        // #660: count the call BEFORE the frame is written, so a run that ends between the call and
        // its answer still has the call on record and the terminal frame can report it.
        FrameTallies::global().calls.fetch_add(1, Ordering::Relaxed);
        let ev = AssistantEvent::tool_use(
            input,
            call_id,
            name,
            &self.model,
            &self.session_id,
            self.next_id(),
        );
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }

    /// #660: the answer to the `tool_use` block [`Self::tool_call`] already emitted.
    ///
    /// Before this the callback was a deliberate no-op: the vocabulary had no result frame and §7
    /// recorded tool-lifecycle frames as NOT pinned. That left a captured run with every call and
    /// no outcome, so nothing about how it handled a failure was measurable — a hand-check of 20
    /// failed trials found no tool result at all. This change creates the frame, and this comment
    /// now records what replaced the absence rather than the absence itself.
    ///
    /// The text is REDACTED here, not in [`stream_json`]: the scrubber lives in `jack-core` and
    /// `jack-tui` does not depend on it, so the frame type accepts already-redacted text. Bounding
    /// and the true byte count stay on the frame side, where they are a property of the wire shape.
    fn tool_result(&self, call_id: &str, content: &Value, outcome: Option<&Value>, is_error: bool) {
        // #660: the answer arrived, so it is no longer outstanding. Counted BEFORE the frame is
        // written, so the terminal total can never include a result already on the wire.
        FrameTallies::global()
            .results
            .fetch_add(1, Ordering::Relaxed);
        let text = jack_core::redact_secrets(&frame_result_text(content));
        let ev = stream_json::ToolResultEvent::new(
            call_id,
            &text,
            outcome,
            is_error,
            &self.session_id,
            self.next_id(),
        );
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }

    /// #612 observability (#592 note 33092): one `system`/`planner_inference` frame per inference
    /// actually SPENT, carrying the trigger and the frontier counts.
    ///
    /// Emitted as the loop commits to the inference, before it runs, so a trial killed at its
    /// timeout still shows that the planner fired — the exact blind spot the graph trials hit.
    fn planner_inference(&self, trigger: &str, ready: usize, stalled: usize) {
        let ev = stream_json::PlannerEvent::inference(
            trigger,
            ready,
            stalled,
            &self.session_id,
            self.next_id(),
        );
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }

    /// #612: the §6 `Stagnation::Repeating` transition — a signal, not a spend, so it is its own
    /// subtype and never inflates `planner_inferences`.
    fn planner_stagnation(&self, repeats: usize, ready: usize, stalled: usize) {
        let ev = stream_json::PlannerEvent::stagnation(
            repeats,
            ready,
            stalled,
            &self.session_id,
            self.next_id(),
        );
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }

    /// #659: one stop-gate decision, on the wire as it is made.
    ///
    /// Before this, the CLI observers did not implement the hook at all, so the gate's reasoning
    /// reached only the debug log: a refused trial could be read from its final message but the
    /// REFUSAL itself — which axis, which probability, what the model was told — was invisible to
    /// anything reading the stream. A `system` frame per decision closes that, and it is written as
    /// the decision happens, so a trial killed at its timeout still shows where the gate stood.
    fn stop_gate_verdict(&self, axis: &str, decision: &str, score: Option<f64>, reason: &str) {
        let ev = stream_json::StopGateEvent::verdict(
            axis,
            decision,
            score,
            reason,
            &self.session_id,
            self.next_id(),
        );
        if let Ok(line) = serde_json::to_string(&ev) {
            emit_line(&line);
            publish(&line, self.herdr_stream.as_ref());
        }
    }
}

/// #605: layer the `stream-json` emitter over another observer (the lifecycle-hook adapter), so
/// `-p` can emit frames AS IT GOES without losing the `PreToolUse`/`PostToolUse` seam (#256) —
/// one `TurnObserver` slot, two consumers. Every other callback forwards untouched.
struct TeeObserver<'a> {
    stream: &'a StreamJsonObserver,
    inner: &'a dyn jack_core::TurnObserver,
}

impl jack_core::TurnObserver for TeeObserver<'_> {
    fn text_delta(&self, text: &str) {
        self.stream.text_delta(text);
        self.inner.text_delta(text);
    }

    fn text_done(&self) {
        self.stream.text_done();
        self.inner.text_done();
    }

    fn tool_call(&self, call_id: &str, name: &str, input: &Value) {
        self.stream.tool_call(call_id, name, input);
        self.inner.tool_call(call_id, name, input);
    }

    /// #660: the stream emitter goes FIRST, then the hook adapter — the same order every other
    /// callback above follows. Before this the tee forwarded only to `inner`, so on the `-p` path
    /// (which wires the tee, not the bare observer) a result frame could never have been written
    /// even once the vocabulary had one.
    fn tool_result(&self, call_id: &str, content: &Value, outcome: Option<&Value>, is_error: bool) {
        self.stream.tool_result(call_id, content, outcome, is_error);
        self.inner.tool_result(call_id, content, outcome, is_error);
    }

    /// #612: the stream emitter owns both planner callbacks. The lifecycle-hook adapter forwards
    /// them to its own defaulted no-ops untouched (a hook has no `planner_inference` seam), so the
    /// layering order stays: emit first, forward second, same as every callback above.
    fn planner_inference(&self, trigger: &str, ready: usize, stalled: usize) {
        self.stream.planner_inference(trigger, ready, stalled);
        self.inner.planner_inference(trigger, ready, stalled);
    }

    fn planner_stagnation(&self, repeats: usize, ready: usize, stalled: usize) {
        self.stream.planner_stagnation(repeats, ready, stalled);
        self.inner.planner_stagnation(repeats, ready, stalled);
    }

    /// #878 review: NOT both halves — this one is a drain, so asking both sides would return two
    /// lists and only the first would mean anything. The hook adapter is the side that holds the
    /// context (the stream emitter carries no hooks), so the tee answers with `inner`'s, exactly as
    /// the trait contract expects. The tee is what `-p`/`stream-json` wires (`:1307`), so without
    /// this forward every `PostToolUse` context was queued and never read on the harness path.
    fn take_hook_context(&self) -> Vec<String> {
        self.inner.take_hook_context()
    }

    /// #659: the gate's decisions reach BOTH sinks. Forwarding to `stream` writes the frame; the
    /// hook adapter keeps whatever it does with the same event, so teeing in stream-json cannot
    /// silently drop a consumer that existed before it.
    fn stop_gate_verdict(&self, axis: &str, decision: &str, score: Option<f64>, reason: &str) {
        self.stream.stop_gate_verdict(axis, decision, score, reason);
        self.inner.stop_gate_verdict(axis, decision, score, reason);
    }

    /// The hook adapter's gate CAN refuse a tool call, so it must stay the deciding one — a tee
    /// that swallowed the verdict would silently disable `PreToolUse`.
    fn pre_tool_decision(
        &self,
        call_id: &str,
        name: &str,
        input: &Value,
    ) -> jack_core::hooks::PreToolGate {
        self.inner.pre_tool_decision(call_id, name, input)
    }

    /// `stream-json` has no frame for a plain-language harness notice, but the hook adapter emits
    /// one (the #388 fail-open "stood down" line). Dropping it here would make the tee hide a
    /// warning the un-teed path showed, so it forwards to the inner observer untouched.
    fn notice(&self, text: &str) {
        self.inner.notice(text);
    }
}

/// Build the `system`/`init` preamble for this session.
///
/// Split out of the turn emitter for #605: the preamble must be written *before* the turn loop runs,
/// so a run killed at a harness timeout still names the session, its model and its tool table.
/// (Before, it was printed after the loop returned, which is why a killed trial's log held only
/// startup warnings.)
fn build_init(prep: &Prepared, permission_mode: &str) -> SessionInit {
    let mut init = SessionInit::new(
        prep.cwd.display().to_string(),
        prep.session_id.clone(),
        prep.model.clone(),
    );
    // Present subsystems report `Some(..)` (possibly empty = configured, nothing loaded); absent
    // ones stay `None` = JSON `null` (#155.2). Jack demonstrably HAS tools — the false `[]` is the
    // defect this fixes — and ships MCP and skills; it has NO plugin or agent subsystem and NO
    // slash-command dispatch (#134), so those three stay `None` rather than a lying `[]`.
    init.tools = Some(prep.tool_names.clone());
    init.mcp_servers = Some(Vec::new());
    init.skills = Some(Vec::new());
    // #213/#528: slash dispatch now EXISTS, so the former `None` ("genuinely ABSENT") is no longer
    // true. Report the REAL table by DERIVING it from the one command registry (#512) — see
    // `stream_init_slash_commands`. A hand-kept copy here omitted the two commands a client cannot
    // otherwise check for (`/review-queue`, `/rewind`); reading the registry means the wire, the
    // menu, `/help` and the interception table all name the same commands.
    init.slash_commands = Some(stream_init_slash_commands());
    // init.agents / init.plugins remain None — genuinely ABSENT.
    init.permission_mode = permission_mode.to_string();
    init
}

/// Emit the terminal `result` frame for one turn.
///
/// The second half of the former turn emitter; split for #605 so the streaming `-p` observer can
/// emit frames DURING the turn and this closes the run at its end.
///
/// #678: "at its end" now means the end of EACH TURN, written from inside the driver's settle path
/// before it parks — one frame per completed turn. The counts come from the RUN-LEVEL mirror, handed
/// in as `run_totals`, while `result` supplies only this turn's answer and its own `outcome`. Those
/// two are deliberately separate: a relay replaces `result`, so reading the counts off it would
/// report the last turn's spend as the run's.
/// The `stop_reason` a run ending maps to (#919: lifted out of [`emit_result`] so a test can drive
/// the mapping without building a whole `Prepared`).
fn stop_reason_of(outcome: &TurnOutcome) -> StopReason {
    match outcome {
        TurnOutcome::EndTurn => StopReason::EndTurn,
        TurnOutcome::Aborted => StopReason::Interrupted,
        // #441: a bound stop is not `EndTurn` (the report is PARTIAL) and not a clean finish; the
        // plain-English cause, with its `child-bound:` tag, rides `failure_detail`.
        TurnOutcome::MaxTurns
        | TurnOutcome::StopCondition(_)
        | TurnOutcome::StopGatePrevented
        | TurnOutcome::ChildBound(_)
        // #960: a helper ended by its own read-only fence — it reported, but the work is not done
        // and the cure is another type. The sentence rides `failure_detail`.
        | TurnOutcome::FenceEnded { .. }
        // #658: the model could not format its tool-call arguments and the corrections ran out —
        // no answer exists, so it is an error, never a finish.
        | TurnOutcome::MalformedToolCalls { .. }
        // §4.4 (#543): the answer was discarded as degenerate and the retry was too — the turn
        // produced nothing, so it is an error, never a finish.
        | TurnOutcome::Degenerate(_)
        // #833: the turn ended WAITING on a CI run — not a finish, because the evidence has not
        // concluded, but the plain-English cause riding `failure_detail` says nothing is wrong.
        | TurnOutcome::Waiting { .. } => StopReason::Error,
        // #919: a spent verify allowance is its OWN stop reason, not `Error`. The operator rule
        // behind the issue is that a budget never stops the job: the run did work and then stopped
        // being able to PROVE the rest, and the named gap rides `failure_detail`. Filing it as an
        // error made every consumer of this field read — and retry — it as a defect.
        //
        // #278: `JudgeUnreachable` shares it, and for the same rule. The loop only reaches this
        // ending after a spent budget was already held once for the missing judge, so what stopped
        // the job is Jack's own infrastructure being absent over unproved work, not a defect in
        // the work. The `judge_unreachable` cause still rides `failure_detail` (and `outcome`),
        // so the two endings stay tellable apart without a new token.
        TurnOutcome::BudgetExhausted { .. } | TurnOutcome::JudgeUnreachable => {
            StopReason::BudgetExhausted
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_result(
    prep: &Prepared,
    result: &RunResult,
    final_text: &str,
    duration_ms: u64,
    terminal_subtype: &str,
    seq: &mut u64,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
    run_totals: (u32, jack_core::UsageTotals),
) {
    let stop_reason = stop_reason_of(&result.outcome);
    let terminal = ResultEvent::from_run(
        prep.session_id.clone(),
        final_text.to_string(),
        stop_reason,
        // #678: the run-level turn count, not `result.turns` (which a relay run reassigns).
        run_totals.0,
        duration_ms,
        // #598: the run-level total the loop accumulated across EVERY model call of the run.
        // Before this the field was a literal zero, so a benchmark harness reading
        // `result.usage` recorded no tokens at all. Zero still means "no call reported a count",
        // never a guess.
        //
        // #678: taken through ONE mapping ([`run_usage_of`]), the same one the stopped-run writer
        // uses, so the cache breakdown cannot ride one arm and be dropped on another.
        run_usage_of(run_totals.1),
        next_event_id(seq),
    )
    .with_subtype(terminal_subtype)
    // #515: the reply-language guard's counter rides the result line, so a session's drift rate
    // is a number a consumer can read rather than a pattern someone has to remember.
    .with_language_guard(language_guard_counter(prep))
    // #612 observability (#592 note 33092): the per-run graph summary. ALWAYS attached, `0`/`0`
    // included — the trials could not tell "the planner never fired" from "nothing reported it",
    // so a reader must be able to SEE the zero in the terminal frame rather than infer it from an
    // absent key.
    .with_graph_counts(graph_counts(prep))
    // #646: same "surface the zero" rule for the gate-switch attempts. The gate cannot be moved by a
    // command, so this number is the operator's only view of how often a model tries.
    .with_gate_attempts(gate_attempts())
    // #711 S2: the memory duty's counters, ALWAYS attached, zeros included — the stage's whole
    // read-out is that an armed-but-inert duty reads as zero rather than as "no effect".
    .with_memory_duty(memory_duty_counts_of(prep.agent.companion_memory_counts()))
    // #711 S3: the steer stage's counters, same always-attached rule — an armed stage that never
    // fired must read as three zeros, and an unarmed one the same, never an absent key.
    .with_companion_steer(companion_steer_counts_of(
        prep.agent.companion_steer_counts(),
        prep.agent.companion_steer_waste_counts(),
    ))
    // #721 / #640: the agent's directive counts. UNLIKE the block above this one is NOT always
    // attached: with `JACK_REASONING_AGENT` off nothing is measured, so the field is omitted
    // rather than rendered as zeros that would read as a measured silence.
    .with_reasoning_directives(reasoning_directives_of(
        prep.agent.run_counters().reasoning_directive_counts(),
    ))
    // #658: the per-run count of tool calls discarded for malformed arguments. ALWAYS attached,
    // `0` included, by the same "surface the zero" rule the two counts above follow: only the
    // EXHAUSTED case changes the outcome, so without this number a benchmark cannot tell
    // "recovered from one bad call" from "never hit the fault at all".
    .with_malformed_tool_calls(prep.agent.run_counters().malformed_tool_calls())
    // #640 item 1: the done-or-continue counters, ALWAYS attached, zeros included. With the agent
    // off this is the measuring pass's whole output — `raised: 0` says the seam was never reached,
    // which is a measurement and the one thing an absent key cannot report.
    .with_done_or_continue(prep.agent.done_or_continue().to_value())
    // #680: the run's measured wire time, summed across every model call it made — so a harness
    // can subtract it from `duration_ms` and see how much of the turn was Jack's own work.
    .with_duration_api_ms(prep.agent.run_counters().api_ms())
    // #649 (A.2 rung 1): the run's verified bit, and its own reason when the turn concluded
    // unjudged. `stop_reason` cannot carry this: a rung-1 conclusion is `end_turn`, the same word a
    // judged pass ends with, so without this a per-trial record could not tell them apart.
    .with_verified_bits(result.verified, result.verified_reason.clone())
    // #659: the stop gate's own facts. ALWAYS attached, `0` included, by the same "surface the
    // zero" rule as the counts above — and here it is what finally separates a refusal that spent
    // its budget from a judge that never answered from a run that was killed, three cases the
    // record shape used to collapse into one.
    .with_stop_gate(stop_gate_facts_of(
        &prep.agent.run_counters().stop_gate(),
        Some(&result.outcome),
    ))
    // #660: how many tool calls went out unanswered. ALWAYS attached, `0` included, by the same
    // "surface the zero" rule the counts above follow: a capture that looks short and a run that
    // genuinely answered every call must be distinguishable without guessing.
    .with_unanswered_calls(FrameTallies::global().unanswered());
    if let Ok(line) = serde_json::to_string(&terminal) {
        emit_line(&line);
        publish(&line, herdr_stream);
    }
}

/// #621: emit the terminal `result` frame for a run stopped from OUTSIDE (SIGTERM, Ctrl-C, or an
/// elapsed `--timeout`).
///
/// Why this exists at all: `emit_result` is reached only on the ordinary verdict path, and a
/// stopped run returns from [`stop_exit`] BEFORE it. So a killed run wrote `system`/`init` and
/// whatever `assistant`/tool frames it got through (#605) and then simply stopped — no terminal
/// frame, therefore no `graph_counts`. In the planner-only A/B half the trials are timeouts, and
/// "the planner never fired" and "nothing reported it" were indistinguishable, which is the whole
/// defect #612 set out to remove. This closes it for the largest remaining class.
///
/// **Honest numbers only.** `run_result` is `Ok` on this path — the loop DID return — so the turn
/// count, the accumulated usage and the graph tallies are the real figures for the part of the run
/// that happened. The frame is deliberately not a verdict: `subtype: "error"` and
/// `stop_reason: "interrupted"` say the run was cut short, so a consumer can never read a truncated
/// trial as a completed one. `Err` (the transport failed instead of returning) reports what is
/// genuinely known — zero turns — rather than a count invented to fill the field.
fn emit_stopped_result(
    prep: &Prepared,
    run_result: Option<&RunResult>,
    started: Instant,
    terminal_subtype: &str,
    format: &str,
    stream_seq: &Arc<AtomicU64>,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
) {
    // Only `stream-json` has a frame vocabulary; the other formats keep their pre-#621 stop
    // behaviour exactly (a named failure on stderr and a non-zero exit).
    if format != "stream-json" {
        return;
    }
    // Share the observer's counter so event ids stay monotonic across the frames it already wrote
    // and this terminal one — the same rule the ordinary `emit_result` call follows.
    let mut seq = stream_seq.load(Ordering::Relaxed);
    let (num_turns, usage, text) = match run_result {
        // #669: one mapping for the run-level total, shared with the signal paths below — the
        // cache breakdown must not be carried on one arm and dropped on another.
        Some(result) => (
            result.turns,
            run_usage_of(result.usage),
            final_text(&result.messages),
        ),
        // #669: no `RunResult` to read — the loop was parked, or the transport failed — so the
        // figures come from the shared mirror the loop advances as it goes. A kill before the
        // first completed call still reports `calls == 0`, which the frame renders as `null`, so
        // "nothing measured" stays distinct from a measured zero.
        None => {
            let (turns, spent) = prep.agent.run_counters().turns_and_usage();
            (turns, run_usage_of(spent), String::new())
        }
    };
    // The shape itself lives in [`emit_interrupted_result`]: the signal threads that owe this same
    // frame have no `Prepared` to borrow, so the ONE writer takes values. Resolving the facts here
    // and handing them over keeps this call site unchanged in meaning.
    emit_interrupted_result(
        &prep.session_id,
        text,
        num_turns,
        usage,
        graph_counts(prep),
        Some(language_guard_counter(prep)),
        prep.agent.run_counters().malformed_tool_calls(),
        // #640 item 1: and the seam's counters, from the same handle.
        prep.agent.done_or_continue().to_value(),
        // #659: a stopped run reports the gate's facts too. `run_result` is `Some` when the loop
        // returned, so the ending is the real one; `None` means the process is being ended from
        // outside, and the block says so explicitly instead of omitting the field.
        Some(stop_gate_facts_of(
            &prep.agent.run_counters().stop_gate(),
            run_result.map(|result| &result.outcome),
        )),
        // #663: this writer is reached ONLY because the run was stopped from outside, so it never
        // reached a verdict. `interrupted_from_outside` is the stop gate's own word for exactly
        // that, so the verified bit and the gate block name the same ending.
        "interrupted_from_outside",
        prep.agent.run_counters().api_ms(),
        started,
        terminal_subtype,
        // #711 S2: a stopped run reports the duty too.
        memory_duty_counts_of(prep.agent.companion_memory_counts()),
        // #711 S3: a stopped run reports the steer stage too, by the same "surface the zero" rule.
        companion_steer_counts_of(
            prep.agent.companion_steer_counts(),
            prep.agent.companion_steer_waste_counts(),
        ),
        // #721 / #640: a stopped run reports the agent's directive counts too.
        reasoning_directives_of(prep.agent.run_counters().reasoning_directive_counts()),
        &mut seq,
        herdr_stream,
    );
}

/// #621: the one terminal-frame writer for a run stopped from OUTSIDE.
///
/// [`emit_stopped_result`] resolves its facts from a returned `RunResult` plus a borrowed
/// `Prepared`. The two signal threads that also owe this frame — the held session's
/// [`spawn_peer_cleanup`] arm, and [`run_turn`]'s bounded backstop — cannot borrow a `Prepared`:
/// they run on their own task and end the process. They hand the facts over as values and land
/// here, so the `error`/`interrupted` shape, the `graph_counts` attachment and the format gate
/// have exactly ONE implementation rather than a second emitter that can drift from this one.
///
/// `guard` is an `Option` on purpose: a thread with no borrow of the agent cannot read the
/// reply-language counter, and an absent measurement must stay ABSENT rather than become a
/// fabricated zero. `language_guard` is `skip_serializing_if`-gated precisely so a consumer can
/// tell "measured zero" from "not measured" — #612's whole lesson is that mixing those two claims
/// is what made a timed-out trial undiagnosable.
#[allow(clippy::too_many_arguments)]
fn emit_interrupted_result(
    session_id: &str,
    text: String,
    num_turns: u32,
    usage: RunUsage,
    graph: stream_json::GraphCounts,
    guard: Option<serde_json::Value>,
    // #658: the run's malformed-tool-call count. A plain `u32`, not an `Option`, by the opposite
    // rule to `guard`: every caller here DOES hold the agent's counters, so a zero is a
    // measurement ("the fault was never hit") and never an absent reading.
    malformed_calls: u32,
    // #640 item 1: the done-or-continue counters. A value like `malformed_calls` and for the same
    // reason — every caller holds the agent's counter handle, so a zero here is a measurement.
    done_or_continue: serde_json::Value,
    // #659: the stop gate's own facts. `Option` ONLY for the signal threads that end the process
    // without holding the loop's tally — and even then the frame says `decided: false` with the
    // ending `interrupted_from_outside`, so the absence is stated rather than inferred.
    stop_gate: Option<stream_json::StopGateFacts>,
    // #663: the ending that cut the run short, in the stop gate's own vocabulary
    // (`interrupted_from_outside`). Every caller of this writer reaches it because the run was
    // stopped, so the verified bit is ALWAYS "no verdict was reachable" here — never `false`.
    ending: &'static str,
    // #680: the wire time the run had already spent when it was stopped. A killed trial reports it
    // for the same reason it reports turns and tokens: the model work that DID happen is a
    // measurement, and a stopped run is exactly the case where someone asks where the time went.
    api_ms: u64,
    started: Instant,
    terminal_subtype: &str,
    // #711 S2: the duty's counts, resolved by the caller because the two signal threads hold a
    // `RunCounters` handle and never a `Prepared`. Like `malformed_calls`, a zero is a
    // measurement: an armed-but-inert duty must read as zero, not as an absent key.
    memory_duty: stream_json::MemoryDutyCounts,
    // #711 S3: the steer stage's counts, resolved by the caller for the same reason: the signal
    // threads hold a `RunCounters` handle and never a `Prepared`. A zero is a measurement here too.
    companion_steer: stream_json::CompanionSteerCounts,
    // #721 / #640: the directive counts. `Option` here, unlike the blocks above, because "the
    // agent was off" is a real state this frame must be able to report by OMISSION — see
    // `reasoning_directives_of`.
    reasoning_directives: Option<stream_json::DirectiveCounts>,
    seq: &mut u64,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
) {
    let mut terminal = ResultEvent::from_run(
        session_id.to_string(),
        text,
        StopReason::Interrupted,
        num_turns,
        started.elapsed().as_millis() as u64,
        usage,
        next_event_id(seq),
    )
    .with_subtype(terminal_subtype)
    .with_duration_api_ms(api_ms)
    // The point of the ticket: the summary is present on a killed run too, `0`/`0` included.
    .with_graph_counts(graph)
    // #646: the gate-attempt count rides a killed run's frame too — a run stopped mid-trial is
    // exactly where "the model tried to switch the gate off" is worth seeing.
    .with_gate_attempts(gate_attempts())
    // #711 S2: a killed run reports the duty's counters too, so a truncated trial still says
    // whether the companion ever prefetched or invalidated before the stop.
    .with_memory_duty(memory_duty)
    // #711 S3: and the steer stage's counters, on a killed run too — a truncated trial should say
    // whether the companion had already spoken before the stop.
    .with_companion_steer(companion_steer)
    // #721 / #640: a killed run reports the directive counts too, so a truncated trial still says
    // whether the agent had asked for a directive before the stop. `None` stays absent.
    .with_reasoning_directives(reasoning_directives)
    // #658: a killed run reports the count too, so a truncated trial still says whether the
    // malformed-arguments fault had been hit before the stop.
    .with_malformed_tool_calls(malformed_calls)
    // #640 item 1: a killed run reports the counters too — a truncated trial still says whether
    // the seam was reached before the stop.
    .with_done_or_continue(done_or_continue)
    // #660: and the unanswered-call count, which matters MOST here: a run interrupted between a
    // call and its result is exactly the case the count exists to make readable, and this is the
    // seam a killed run reaches.
    .with_unanswered_calls(FrameTallies::global().unanswered())
    // #663: the verified bit for a run that reached NO verdict. This is the emitter that used to
    // omit the key entirely, so a consumer defaulting a missing field to false read a killed
    // trial as a judged-and-refused one. `with_no_verdict` renders `verified: null` and names the
    // ending, which is neither `true` nor `false` — the distinction the third state exists for.
    .with_no_verdict(ending);
    if let Some(facts) = stop_gate {
        terminal = terminal.with_stop_gate(facts);
    }
    if let Some(guard) = guard {
        terminal = terminal.with_language_guard(guard);
    }
    if let Ok(line) = serde_json::to_string(&terminal) {
        emit_line(&line);
        publish(&line, herdr_stream);
    }
}

/// Emit a run that a `UserPromptSubmit` hook **refused** (#572 §5).
///
/// The observed contract (`docs/spec/hooks/hook-kinds.md` §2) is `num_turns: 0` and a `result`
/// string that is the verdict itself — `Operation stopped by hook: <reason>`, or
/// `Operation stopped by hook` with no colon and no suffix when the model gave no reason. No model
/// call of the turn ever happened, so there are no `assistant` frames and no usage to report: zero
/// is the honest count, not a guess.
///
/// Deliberately does NOT fabricate an `outcome`/`messages` pair for `--output-format json`: this
/// run has no transcript, and inventing one would report a turn that never ran.
fn emit_hook_refusal(
    prep: &Prepared,
    format: &str,
    permission_mode: &str,
    text: &str,
    herdr_stream: Option<&crate::herdr_launch::StreamPublisher>,
) {
    match format {
        "stream-json" => {
            let mut seq: u64 = 0;
            // The `system`/`init` preamble leads every turn group (the pinned frame order), then
            // the terminal `result`. No `assistant` frame exists because no model was asked.
            let mut init = build_init(prep, permission_mode);
            init.uuid = next_event_id(&mut seq);
            if let Ok(line) = stream_json::system_init(&init) {
                emit_line(&line);
                publish(&line, herdr_stream);
            }
            let terminal = ResultEvent::from_run(
                prep.session_id.clone(),
                text.to_string(),
                StopReason::Error,
                // The loop made zero round-trips.
                0,
                // No model call ran, so there is no elapsed API time to report.
                0,
                RunUsage {
                    // #657: a refused turn ran no model call, so nothing was measured.
                    input_tokens: 0,
                    output_tokens: 0,
                    calls: 0,
                    unreported_calls: 0,
                    // #661: the turn was refused before any model call, so there is no cache
                    // breakdown to report — `None`, never a fabricated `0`.
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                },
                next_event_id(&mut seq),
            )
            .with_subtype("error")
            .with_language_guard(language_guard_counter(prep))
            // #592 note 33092: attach the graph summary on this path too. The trials could not
            // tell "the planner never fired" from "this frame omitted the key", and a refused run
            // that reports nothing is indistinguishable from one that reported zero. `0`/`0` here
            // is a measurement (no loop ran), not an absence.
            .with_graph_counts(graph_counts(prep))
            // #646: a refused turn ran no tool, so this is `0` by measurement, not by omission.
            .with_gate_attempts(gate_attempts())
            // #711 S2: a refused turn ran no model request and no tool, so nothing can have
            // prefetched or been invalidated in it. Literal zeros rather than the process tally,
            // for the same reason the count above uses `0`: a held session reaches this seam with
            // the previous turn's counters, and reporting that surplus would blame this turn for
            // work it never did.
            .with_memory_duty(stream_json::MemoryDutyCounts::none())
            // #711 S3: same reasoning, literal zeros: a refused turn assembled no request at all,
            // so nothing can have been delivered into it — the held session's previous-turn
            // counters would blame this turn for rows it never carried.
            .with_companion_steer(stream_json::CompanionSteerCounts::none())
            // #721 / #640: a refused turn ran no loop, so nothing was asked for. Read from the
            // agent rather than forced to zero, so an ARMED agent reads as five zeros (armed,
            // never reached) while an unarmed one omits the field (not measured).
            .with_reasoning_directives(reasoning_directives_of(
                prep.agent.run_counters().reasoning_directive_counts(),
            ))
            // #660: a refused turn put no `tool_use` on the wire, so nothing could be left
            // unanswered. `0` here is a measurement, not an omission — and it is the literal `0`
            // rather than the process tally on purpose: a held session reaches this seam with the
            // previous turn's counters, and reporting that surplus would blame this turn for a
            // call it never made.
            .with_unanswered_calls(0)
            // #659: a hook refusal never reached the loop, so the gate made no evaluation — and
            // `decided: false` says exactly that. This is the fourth emitter the issue names, and
            // the one that previously carried no `verified` key at all: a consumer could not tell
            // "the gate never ran" from "the gate passed".
            .with_stop_gate(stream_json::StopGateFacts::undecided(
                0,
                0,
                // #661 (B, item 4): a hook refusal never reached the loop, so the process total is
                // zero too. Reported as a value, not omitted, by the same "surface the zero" rule.
                0,
                0,
                Vec::new(),
                // #663: one name for this ending, used by BOTH the gate block and the verified
                // bit below, so a consumer reads a single vocabulary rather than two spellings of
                // the same event.
                REFUSAL_ENDING,
                Some("a UserPromptSubmit hook refused the turn before any model call".to_string()),
            ))
            // #663: the second emitter that used to omit the key. A refused turn made no model
            // call, so nothing judged it — that is "no verdict was reachable", NOT "judged and not
            // verified", and `null` is the only value that says so without lying either way.
            .with_no_verdict(REFUSAL_ENDING);
            if let Ok(line) = serde_json::to_string(&terminal) {
                emit_line(&line);
                publish(&line, herdr_stream);
            }
        }
        // `json`: the same facts, without the transcript this run does not have.
        "json" => {
            let record = serde_json::json!({
                "type": "result",
                "subtype": "error",
                "is_error": true,
                "session_id": prep.session_id,
                "num_turns": 0,
                "result": text,
            });
            emit_line(&record.to_string());
        }
        // `text`: the verdict is the answer, exactly as observed.
        _ => emit_line(text),
    }
}

/// #515: the reply-language guard's counter, as the result frame carries it.
///
/// Always an object: `checked` is the denominator and may legitimately be 0 (a session with no
/// answer yet, or a lane with no judge), and a reader needs to SEE that zero rather than infer it
/// from an absent field. `drift_rate` is `null` until something was checked — a fabricated `0%`
/// would read as proof the guard works when nothing was ever guarded.
fn language_guard_counter(prep: &Prepared) -> serde_json::Value {
    language_guard_counter_of(&prep.agent.run_counters())
}

/// #621: the same counter, built from a [`jack_core::RunCounters`] handle.
///
/// Split out so the signal threads — which hold a handle rather than a `Prepared` — report the
/// identical object. One shape, two readers.
fn language_guard_counter_of(counters: &jack_core::RunCounters) -> serde_json::Value {
    let stats = counters.language_stats();
    serde_json::json!({
        "checked": stats.checked,
        // The drift RATE's own denominator: turns Hunch actually ruled on. The free same-script
        // skips and the judge outages are reported beside it, never folded in.
        "judged": stats.judged(),
        "mismatches": stats.mismatches,
        "redos": stats.redos,
        "marked": stats.marked,
        "unavailable": stats.unavailable,
        "skipped": stats.skipped,
        "drift_rate": stats.drift_rate(),
    })
}

/// #612: the per-run graph summary the terminal `result` frame carries.
///
/// Read off the agent's own tallies, so the number reported is the number spent — never a recount
/// of the stream. `worker_runs` is `0` on the default single-worker path, which runs no pool: that
/// is the honest answer, not a missing measurement.
/// #646: this turn's gate-switch attempts, taken (and so reset) once per terminal frame.
///
/// The count lives in `jack-tools`, written at the point where the sentence is decided, because a
/// tool call has no handle on the run's own counters. Taking rather than reading is what makes a
/// held session report each turn's own count instead of a session total that repeats forever.
fn gate_attempts() -> u32 {
    jack_tools::take_gate_attempts()
}

fn graph_counts(prep: &Prepared) -> stream_json::GraphCounts {
    graph_counts_of(&prep.agent.run_counters())
}

/// #711 S2: the companion's memory-duty counts for the terminal frame.
///
/// An agent that never armed the duty reports every counter as **zero** rather than omitting the
/// block: §7's activation rule is that an inert stage must read as zero, and a consumer defaulting
/// a missing key would otherwise turn "never armed" into an indistinguishable absence. The zeros
/// here are a measurement, not a guess.
fn memory_duty_counts_of(counts: Option<(u64, u64, u64, u64)>) -> stream_json::MemoryDutyCounts {
    match counts {
        Some((prefetches, hits, invalidations, misses)) => stream_json::MemoryDutyCounts::new(
            u32::try_from(prefetches).unwrap_or(u32::MAX),
            u32::try_from(hits).unwrap_or(u32::MAX),
            u32::try_from(invalidations).unwrap_or(u32::MAX),
            u32::try_from(misses).unwrap_or(u32::MAX),
        ),
        None => stream_json::MemoryDutyCounts::none(),
    }
}

/// #711 S3: the companion's steer-stage counts for the terminal frame.
///
/// Same rule as [`memory_duty_counts_of`] directly above: `None` is reported as **zeros**, not as an
/// absent block, so "armed and inert" and "never armed" are both readable in the frame rather than
/// indistinguishable from each other. The zeros here are a measurement, not a guess.
fn companion_steer_counts_of(
    counts: Option<(u64, u64, u64, u64)>,
    waste: Option<(u64, u64)>,
) -> stream_json::CompanionSteerCounts {
    let (reread, repeat) = match waste {
        Some((reread, repeat)) => (
            u32::try_from(reread).unwrap_or(u32::MAX),
            u32::try_from(repeat).unwrap_or(u32::MAX),
        ),
        None => (0, 0),
    };
    match counts {
        Some((advises, steers, interrupts, suppressed)) => stream_json::CompanionSteerCounts::new(
            u32::try_from(advises).unwrap_or(u32::MAX),
            u32::try_from(steers).unwrap_or(u32::MAX),
            u32::try_from(interrupts).unwrap_or(u32::MAX),
            u32::try_from(suppressed).unwrap_or(u32::MAX),
        )
        .with_waste(reread, repeat),
        None => stream_json::CompanionSteerCounts::none(),
    }
}

/// #721 / #640: the reasoning agent's directive counts for the terminal frame.
///
/// The ONE place these cross from `jack-core`'s counters into the frame's block, so the two crates
/// cannot drift. `None` in means **no field** out - and `None` means the agent is OFF, not "nothing
/// measured": with the switch off no directive call is ever made, so a zero would claim a
/// measurement that never happened. `Some` in means zeros ARE attached, because an armed agent that
/// asked for nothing must be able to read as exactly that.
///
/// The `u64 -> u32` narrowing saturates rather than wrapping, matching the two converters above: a
/// counter past `u32::MAX` is a measurement artifact, and a wrapped number would read as a small
/// real one.
fn reasoning_directives_of(
    counts: Option<jack_core::reasoning::DirectiveCounts>,
) -> Option<stream_json::DirectiveCounts> {
    counts.map(|c| {
        stream_json::DirectiveCounts::new(
            u32::try_from(c.asked).unwrap_or(u32::MAX),
            u32::try_from(c.applied).unwrap_or(u32::MAX),
            u32::try_from(c.not_relevant).unwrap_or(u32::MAX),
            u32::try_from(c.malformed).unwrap_or(u32::MAX),
            u32::try_from(c.mapped).unwrap_or(u32::MAX),
        )
    })
}

/// #621: the same summary, from a [`jack_core::RunCounters`] handle — see
/// [`language_guard_counter_of`].
fn graph_counts_of(counters: &jack_core::RunCounters) -> stream_json::GraphCounts {
    let (planner_inferences, worker_runs, max_width_used, write_set_violations) =
        counters.graph_counts();
    stream_json::GraphCounts::new(
        planner_inferences,
        worker_runs,
        max_width_used,
        write_set_violations,
    )
}

/// #669: the frame's usage shape from a run-level total.
///
/// One conversion, used by every writer that reports what a run SPENT rather than what a returned
/// `RunResult` holds — so the cache breakdown can never be carried on one path and dropped on
/// another.
fn run_usage_of(totals: jack_core::UsageTotals) -> RunUsage {
    RunUsage {
        input_tokens: totals.input_tokens,
        output_tokens: totals.output_tokens,
        // #657: `calls == 0` is "no call reported a count", which the frame renders as `null`.
        calls: totals.calls,
        unreported_calls: totals.unreported_calls,
        // #661: a breakdown of `input_tokens`, never added to it, and `None` when unreported.
        cache_read_input_tokens: totals.cache_read_input_tokens,
        cache_creation_input_tokens: totals.cache_creation_input_tokens,
    }
}

/// #659: the gate's internal trace word, translated to the frame's own vocabulary.
///
/// The loop records what it did in its trace spelling (`ok`, `block`, `confirmed`, …); the frame
/// says what the evaluation CONCLUDED (`passed`, `refused`, …). Two vocabularies on purpose: the
/// trace word has to stay byte-identical because the debug log and the existing tests read it,
/// while the wire word is the one a consumer counts. Keeping the translation in one place means a
/// new trace word shows up as `unknown_*` in a frame rather than being silently reported as a pass.
fn gate_verdict_word(verdict: &str) -> &'static str {
    match verdict {
        "ok" => "passed",
        "block" | "confirmed" => "refused",
        "prevented" => "prevented",
        "overturned" => "overturned",
        "unjudged" => "unjudged",
        "unavailable" => "unavailable",
        "skipped" => "skipped",
        // #680 lever 2 (1): the gate evaluated the turn and formed a block, and the evidence
        // requirement withdrew it. Not `passed` — nothing was proved — and not `skipped` — the gate
        // did look. A consumer counting passes must not see this one as a pass.
        "noop" => "noop",
        // A trace word this build does not know. Reported verbatim-ish rather than folded into an
        // existing class: a silently mislabelled verdict is worse than an unrecognised one.
        _ => "unknown",
    }
}

/// #659: the stop gate's own facts, mapped from the loop's tally onto the frame type.
///
/// Vendor-neutral in every name and value: the axis letters and the trace words are the gate's own
/// internal spelling, and the ending is described in plain English rather than borrowed from a
/// competitor's vocabulary. `ending` says how the run stopped and `ending_reason` says why, so a
/// reader can count endings without re-deriving them from `stop_reason`, which is `end_turn` for
/// several very different outcomes.
fn stop_gate_facts_of(
    tally: &jack_core::StopGateTally,
    outcome: Option<&jack_core::TurnOutcome>,
) -> stream_json::StopGateFacts {
    let verdicts = tally
        .verdicts()
        .iter()
        .map(|record| {
            stream_json::StopGateVerdict::new(
                record.axis,
                gate_verdict_word(record.verdict),
                record.score,
                record.reason.clone(),
            )
        })
        .collect::<Vec<_>>();
    let (ending, ending_reason) = stop_gate_ending(outcome);
    // #670: `decided` is the ENDING's answer, never the tally's.
    //
    // `StopGateTally::decided()` is `evaluations > 0` (`jack-core/src/agent.rs`), which is the
    // run's HISTORY. A trial that passed the gate on three turns and was then killed reported
    // `decided: true` beside a `verdicts` entry reading `passed` — while `ending` said
    // `interrupted_from_outside`, i.e. the process never reached a verdict for the turn in
    // flight. A consumer keying on `decided` read a truncated trial as a concluded one.
    //
    // `outcome == None` is exactly the from-outside case (`stop_gate_ending` returns
    // `interrupted_from_outside` for it), so the block is built `undecided`: the counts and the
    // verdicts still ride along — "the gate had already passed three turns when the kill landed"
    // is what the block is FOR — but `decided` can no longer disagree with `ending`.
    if outcome.is_some() {
        stream_json::StopGateFacts::new(
            // A returned outcome means the loop itself decided; the tally's own answer stands.
            tally.decided(),
            tally.evaluations(),
            tally.refusals(),
            // #661 (B, item 4): the whole process's totals beside this prompt's window.
            tally.run_evaluations(),
            tally.run_refusals(),
            verdicts,
            ending,
            ending_reason,
        )
    } else {
        stream_json::StopGateFacts::undecided(
            tally.evaluations(),
            tally.refusals(),
            tally.run_evaluations(),
            tally.run_refusals(),
            verdicts,
            ending,
            ending_reason,
        )
    }
}

/// #663: the ending name for a `UserPromptSubmit` hook refusal, written once because THREE facts on
/// that frame must agree on it: the stop gate's `decided: false` block, the `verified` bit's
/// absence-of-verdict, and the reason text beside it. Two literal spellings would let one drift.
const REFUSAL_ENDING: &str = "hook_refusal";

/// #659: the ending vocabulary for the gate block — how the run stopped, in the gate's own terms,
/// with the supervision prompt's categories kept distinct.
///
/// Each arm is a genuinely different event, which is the point: before this, `stop_reason` alone
/// collapsed a judged pass, a rung-1 conclusion, a refusal budget, an unreachable judge and a
/// harness kill into three words.
fn stop_gate_ending(outcome: Option<&jack_core::TurnOutcome>) -> (&'static str, Option<String>) {
    use jack_core::TurnOutcome;
    let Some(outcome) = outcome else {
        // The signal paths: the process was ended from outside before the loop returned a verdict.
        // Named separately from `aborted`, which is the loop's OWN cancellation: a killed process
        // never got the chance to decide, and that is the fact a benchmark needs.
        return (
            "interrupted_from_outside",
            Some("the process was stopped from outside before the run returned".to_string()),
        );
    };
    match outcome {
        TurnOutcome::EndTurn => ("end_of_turn_accepted", None),
        TurnOutcome::MaxTurns => (
            "max_turns",
            Some("the configured turn allowance ran out".to_string()),
        ),
        TurnOutcome::StopCondition(condition) => ("stop_condition", Some(format!("{condition:?}"))),
        TurnOutcome::Aborted => (
            "aborted",
            Some("the run was cancelled or interrupted from outside".to_string()),
        ),
        // #960: its own token, not `refusal_budget`. The gate's budget is a different refusal
        // family and a bench row that counted the fence as one would hide it.
        TurnOutcome::FenceEnded { refusals } => (
            "read_only_fence",
            Some(format!(
                "three replies in a row were refused entirely by the read-only fence ({refusals} \
                 refusals); this helper can run no program"
            )),
        ),
        TurnOutcome::StopGatePrevented => (
            // The refusal budget is what this ending IS: the gate refused as often as it was
            // allowed to and the turn was prevented from concluding.
            "refusal_budget",
            Some("the gate refused again after its refusal budget was spent".to_string()),
        ),
        // #821: the named sentence, so a bench row and the pane say WHICH allowance went and what
        // was left unproven rather than the generic footer.
        //
        // #430: the ending token is derived from the allowance too. A transport-empty burst used to
        // read `refusal_budget`, which told the operator the gate had refused as often as it was
        // allowed when the run had used only 3 of its 5 refusals and was cut by the gateway.
        TurnOutcome::BudgetExhausted { budget, .. } => (
            match *budget {
                jack_core::EMPTY_EXHAUSTED_BUDGET => "empty_reply_escape",
                jack_core::EMPTY_TRANSPORT_BUDGET => "transport_failure",
                jack_core::EMPTY_SILENCE_BUDGET => "empty_reply_silence",
                _ => "refusal_budget",
            },
            // `stop_gate_ending` has no turn count and this sentence never quotes one.
            outcome.failure_detail(0),
        ),
        TurnOutcome::ChildBound(bound) => (
            "child_bound",
            Some(format!("a child hit its progress bound: {bound:?}")),
        ),
        TurnOutcome::Degenerate(class) => (
            "degenerate_reply",
            Some(format!("the reply was unusable: {class:?}")),
        ),
        TurnOutcome::MalformedToolCalls { rounds, calls } => (
            "malformed_tool_calls",
            Some(format!(
                "the model's tool arguments would not parse after {rounds} corrections ({calls} \
                 malformed calls)"
            )),
        ),
        TurnOutcome::JudgeUnreachable => (
            "judge_unreachable",
            Some("no judge answered and the code chain could not settle the goal".to_string()),
        ),
        // #833: its own ending row, so a bench count separates "stopped for a pipeline" from "ran
        // out of budget" and "the gate blocked" — the three used to read the same.
        //
        // #91: the row is split the same way the sentence is. `ci_waiting` was the only token, so a
        // turn that ended on the operator, or on nothing at all, still counted as a CI wait in the
        // bench tally; `operator_waiting` and `wait_outstanding` now name those.
        TurnOutcome::Waiting { on, .. } => (
            match on {
                jack_core::WaitingOn::Ci => "ci_waiting",
                jack_core::WaitingOn::Operator => "operator_waiting",
                // A live watcher/child of ours resumes the turn by itself; an outstanding ending
                // has nothing armed, which is the fact a bench wants separated.
                jack_core::WaitingOn::Watcher => "watcher_waiting",
                jack_core::WaitingOn::Outstanding => "wait_outstanding",
            },
            outcome.failure_detail(0),
        ),
    }
}

/// Publish one emitted `stream-json` line to the advertised herdr stream, when this session
/// promoted one (#350).
///
/// The line IS the frame payload (§10.1: byte-for-byte the `--output-format stream-json` shape), so
/// the wire is already correct and nothing is re-shaped. A no-op when no stream was advertised,
/// which is every launch outside a herdr pane and every non-`stream-json` format.
fn publish(line: &str, herdr_stream: Option<&crate::herdr_launch::StreamPublisher>) {
    if let Some(publisher) = herdr_stream {
        publisher.publish_line(line);
    }
}

/// MCP tools bridged into the loop, held for dispatch by name.
pub(crate) type McpTools = Vec<Arc<jack_mcp::McpTool>>;

/// What a `--mcp-config` connection round hands back.
///
/// `sessions` is what the MCP **resource** tools read through (#431): the bridged tools are
/// per-tool, but a resource belongs to a server, so the resource tools need the servers. Shared as
/// `Arc`s so one handshake serves both.
pub(crate) struct McpConnected {
    /// The bridged tools, one per advertised tool.
    pub tools: McpTools,
    /// Their model-facing definitions.
    pub defs: Vec<ToolDefinition>,
    /// The instructions of the servers that actually connected (P-16).
    pub instructions: Vec<jack_core::prompt::McpInstructions>,
    /// The connected servers themselves, for the resource tools (#431).
    pub sessions: Vec<Arc<ServerSession>>,
}

/// Connect every server in the `--mcp-config` value and collect their bridged tools + defs, **plus**
/// the instructions supplied by the servers that **actually connected** (P-16).
///
/// The value is a JSON object (or a path to one) with an `mcpServers` map. A server that fails
/// to connect is warned about and skipped (it does not abort the run), matching §4's per-server
/// `failed` status — and, crucially, it is **absent** from the returned instruction list, so a dead
/// server is never advertised to the model as available.
pub(crate) async fn connect_mcp_servers(cfg: &str) -> Result<McpConnected, String> {
    let servers = load_mcp_servers(cfg)?;
    let mut tools: McpTools = Vec::new();
    let mut defs: Vec<ToolDefinition> = Vec::new();
    let mut instructions: Vec<jack_core::prompt::McpInstructions> = Vec::new();
    let mut sessions: Vec<Arc<ServerSession>> = Vec::new();
    for server in servers {
        match spawn_and_connect(&server).await {
            Ok(session) => {
                let session = Arc::new(session);
                for tool in &session.tools {
                    defs.push(ToolDefinition {
                        name: tool.name().to_string(),
                        description: tool.description().to_string(),
                        input_schema: tool.schema(),
                    });
                    tools.push(Arc::new(tool.clone()));
                }
                // P-16: only a CONNECTED server reaches here, so only its instructions are kept.
                instructions.push(jack_core::prompt::McpInstructions {
                    name: session.name.clone(),
                    instructions: session.instructions.clone(),
                });
                // #431: the session outlives the round so the resource tools can reach it.
                sessions.push(Arc::clone(&session));
            }
            Err(err) => eprintln!("warning: MCP server `{}` unavailable: {err}", server.name),
        }
    }
    Ok(McpConnected {
        tools,
        defs,
        instructions,
        sessions,
    })
}

/// Register the MCP **resource** tools for a session that connected at least one server (#431).
///
/// Does nothing when `sessions` is empty: a session with no MCP server is never offered a tool whose
/// only possible answer is that there is nothing to read. Otherwise the two tools are registered
/// into `set` — so dispatch reaches them, and `find_tools` can load them — and their definitions are
/// appended to `defs`, which the caller has already filtered, so the `--disallowed-tools` rule is
/// re-applied to the names just added (`#348`: a removed tool must be neither advertised nor POOLED).
///
/// Both launch paths call this: the catalogue and the removal rule are the same on each, so the
/// registration must not be either.
pub(crate) fn register_resource_tools(
    set: &mut jack_tools::ToolSet,
    defs: &mut Vec<ToolDefinition>,
    sessions: Vec<Arc<jack_mcp::ServerSession>>,
    removed: &std::collections::BTreeSet<String>,
) {
    if sessions.is_empty() {
        return;
    }
    let resource_set =
        jack_tools::resources_tool_set(Arc::new(jack_mcp::SessionServers::new(sessions)));
    for name in resource_set.names() {
        if let Some(tool) = resource_set.get(name) {
            defs.push(ToolDefinition {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.schema(),
            });
            set.register(tool);
        }
    }
    crate::surface::without_removed(defs, removed);
}

/// The eager declarations in an `mcpServers` config (#694).
///
/// A server whose entry says `"eager": true` contributes the family spec `mcp__<server>__*`, so
/// everything it advertises is surfaced on the first turn instead of being pooled behind a
/// "not loaded in this turn … retry" refusal.
///
/// Read from the raw JSON rather than through [`McpServerConfig`]: `eager` is a selection
/// preference, not part of how the server is reached, and the untagged transport enum must not
/// grow a field it never sends on the wire. A config that will not parse yields no specs, which
/// leaves the surface exactly as it is today — [`load_mcp_servers`] reports the real error.
pub(crate) fn config_eager_specs(cfg: &str) -> Vec<String> {
    let raw = if cfg.trim_start().starts_with('{') {
        cfg.to_string()
    } else {
        match std::fs::read_to_string(cfg) {
            Ok(raw) => raw,
            Err(_) => return Vec::new(),
        }
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(map) = value.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    map.iter()
        .filter(|(_, entry)| entry.get("eager").and_then(Value::as_bool).unwrap_or(false))
        .map(|(name, _)| format!("mcp__{name}__*"))
        .collect()
}

/// Parse the `mcpServers` map and map each `name → entry` to a [`McpServerConfig`] (#55 —
/// the caller-side mapping jack-tools' dep-light `jack-config` loader leaves to us).
fn load_mcp_servers(cfg: &str) -> Result<Vec<McpServerConfig>, String> {
    let raw = if cfg.trim_start().starts_with('{') {
        cfg.to_string()
    } else {
        std::fs::read_to_string(cfg).map_err(|e| format!("reading `{cfg}`: {e}"))?
    };
    let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let map = value
        .get("mcpServers")
        .and_then(Value::as_object)
        .ok_or("no `mcpServers` object in the config")?;
    let mut out = Vec::new();
    for (name, entry) in map {
        let mut obj = entry
            .as_object()
            .cloned()
            .ok_or_else(|| format!("server `{name}` is not an object"))?;
        obj.insert("name".to_string(), Value::String(name.clone()));
        let config: McpServerConfig = serde_json::from_value(Value::Object(obj))
            .map_err(|e| format!("server `{name}`: {e}"))?;
        out.push(config);
    }
    Ok(out)
}

/// Spawn a stdio server and run the handshake/discovery. (SSE/HTTP land with #52.)
///
/// Shared with the `mcp list` subcommand (#170), which connects every discovered server to report
/// its health — so it is `pub(crate)` rather than private to the turn loop.
pub(crate) async fn spawn_and_connect(server: &McpServerConfig) -> Result<ServerSession, McpError> {
    match &server.transport {
        TransportConfig::Stdio { command, args, env } => {
            let transport: Arc<dyn McpTransport> =
                Arc::new(StdioTransport::spawn_with_env(command, args, env)?);
            connect(server.name.clone(), transport).await
        }
        _ => Err(McpError::Unavailable(
            "only the stdio transport is wired at M3 (#52 adds SSE/HTTP)".into(),
        )),
    }
}

/// Map a jack-tools [`Outcome`](jack_tools::Outcome) onto the loop's [`ToolOutput`].
///
/// The plain-string cases are unchanged. An `Ok` whose `data` is a bridge content block is routed
/// by **type** (#94, #107): an `image` block is a genuine wire content block and becomes the
/// `tool_result.content` array; a `pdf` block is **transcript-only** and rides in
/// [`ToolOutput::transcript`] while the model gets the short string; any other structured digest
/// (Read's `text` toolUseResult) is not content at all and is dropped, so the string stays a
/// string.
pub(crate) fn tool_output(outcome: jack_tools::Outcome) -> ToolOutput {
    match outcome {
        jack_tools::Outcome::Ok { content, data } => {
            // #283: the tool's own structured outcome travels ALONGSIDE the content string, so the
            // hook seam can emit it. `route_read_payload` consumes `data`, so take the outcome
            // first. Whether it is the emitted `tool_response` is decided in `jack-hooks` (by tool
            // name); this site only plumbs, it does not choose.
            let tool_outcome = data.clone();
            let (blocks, transcript) = route_read_payload(data);
            ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content,
                blocks,
                transcript,
                outcome: tool_outcome,
                is_error: false,
            }
        }
        // #978: the authorship FLAG and the refusal CLASS travel separately. A refusal that showed
        // lines of the file is no longer wholly jack's own text, so the flag is `false` and the
        // latch runs on it; the class rides `refusal` so `tool_failure` still types it.
        jack_tools::Outcome::Error {
            message,
            harness_authored,
            refusal,
        } => ToolOutput {
            content: message,
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
            harness_authored,
            floor_refused: false,
            guard_refused: false,
            refusal,
        },
        // #375: a denial is always the permission engine's own sentence — Jack wrote it, so it is
        // harness-authored. The reason may NAME a path, and may never re-latch it.
        //
        // #702 row 7: whether this denial came from the BUILT-IN REDIRECT floor is decided HERE,
        // where the permission layer's own sentence is still in hand, and carried to the loop as a
        // typed flag — never re-derived there from the result text.
        jack_tools::Outcome::Denied {
            reason,
            guard_refused,
        } => {
            // `reason` here IS the permission layer's own sentence (the `Deny(DECISION)` arm of
            // `ToolRuntime::invoke`), so recognising this floor at the producer is not the text
            // guess #702 row 7 removed — the loop never re-derives it from a tool result.
            let floor_refused = reason.starts_with(jack_perm::BUILTIN_REDIRECT_DENIAL_PREFIX);
            // #800: and the same treatment for the two HARD guards. Their refusals are prose from
            // `jack-perm` like the floor's, so a text read in the loop cannot tell them apart from
            // any other denial; the flag is set by the seam that knew it was a guard
            // (`Outcome::guard_denied`). The floor's denial types `other` and still converts; a
            // guard's types `guard-refused`, which `is_refusal_tag` answers true for.
            ToolOutput {
                content: reason,
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
                harness_authored: true,
                floor_refused,
                guard_refused,
                refusal: None,
            }
        }
    }
}

/// Split a Read `Outcome.data` payload into `(wire_blocks, transcript_only)` (#107).
///
/// jack-bridge's Read path puts one of three shapes in `Outcome.data`:
///
/// - `{"type":"image","source":{…}}` -- the as-is image block the model **does** receive. It is
///   wrapped into a one-block array and sent on the wire.
/// - `{"type":"pdf","file":{…}}` -- a document's binary. Per jack-bridge's contract this is
///   transcript-only ("never sent to the model"); it goes to [`ToolOutput::transcript`] and the
///   model instead gets the short `content` string.
/// - `{"type":"text","file":{…}}` -- Read's plain-text *toolUseResult* digest. It is neither a
///   wire block nor sent history Jack models, so it is dropped: the numbered text stays a string.
///
/// Only the `image` and `pdf` types are recognised by name; everything else is left a plain
/// string, which is what keeps an ordinary text Read from over-wrapping.
///
/// **Array payloads (#191).** A `Value::Array` is passed through as wire content blocks ONLY when
/// every element carries one of these types; any other array is a tool's data digest, not content.
pub(crate) const WIRE_BLOCK_TYPES: &[&str] = &[
    "text",
    "image",
    "document",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
];

pub(crate) fn route_read_payload(data: Option<Value>) -> (Option<Value>, Option<Value>) {
    match data {
        // An array is wire-shaped ONLY if it is non-empty AND every element is an object carrying a
        // RECOGNISED content-block `type`. #191: a blanket passthrough here assumed ANY array was a
        // block array, so a tool that returned a bare LIST (e.g. `sage_backlog`'s `Vec` of task
        // objects, none of which carry a `type`) had its human-readable `content` string silently
        // REPLACED by raw data the model cannot read — an empty board gave the model `"content": []`,
        // literally nothing, though the string was non-empty. Anything not wire-shaped is a digest:
        // the string stays the model's content, and the data is kept OFF the wire in the transcript
        // (the same model-safe channel the `pdf` case uses). An EMPTY array never beats a non-empty
        // string — it carries no data worth keeping, so it is dropped outright.
        Some(Value::Array(items)) => {
            let wire_shaped = !items.is_empty()
                && items.iter().all(|b| {
                    b.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| WIRE_BLOCK_TYPES.contains(&t))
                });
            if wire_shaped {
                (Some(Value::Array(items)), None)
            } else if items.is_empty() {
                (None, None)
            } else {
                (None, Some(Value::Array(items)))
            }
        }
        Some(block @ Value::Object(_)) => match block.get("type").and_then(Value::as_str) {
            Some("image") => (Some(Value::Array(vec![block])), None),
            Some("pdf") => (None, Some(Value::Array(vec![block]))),
            _ => (None, None),
        },
        _ => (None, None),
    }
}

/// Refuses a denied tool call BEFORE any by-name intercept can run it (#348).
///
/// The `--disallowed-tools` removal only edits the `ToolSet`, and three call paths never read it:
/// `AgentToolRunner` and `SendMessageRunner` intercept their own names ahead of the gated runtime,
/// bridged MCP tools are called without consulting the permission engine, and `find_tools` is
/// registered after the removal. This gate sits OUTSIDE every one of them, so one removal decision
/// reaches a launcher, an MCP tool, and a re-registered loader alike.
///
/// It is placed outside deliberately: a-launcher refusal must be `is_error: true` and must NOT
/// count as a hand-off (`dispatch::is_handoff_tool` only stands the directive down on success),
/// which is exactly what a refused call at this seam produces.
pub(crate) struct DenyRunner {
    denied: crate::toolsel::DeniedTools,
    /// The LIVE bypass toggle (`shift+tab`, interactive only): while set, `JACK_PERM_DENY` is
    /// inert — the most permissive mode bypasses every permission rule — but a tool the launch
    /// REMOVED stays removed, because a surface edit cannot be undone by a permission mode.
    live_bypass: Option<Arc<AtomicBool>>,
    inner: Box<dyn ToolRunner>,
}

impl DenyRunner {
    pub(crate) fn new(denied: crate::toolsel::DeniedTools, inner: Box<dyn ToolRunner>) -> Self {
        Self {
            denied,
            live_bypass: None,
            inner,
        }
    }

    pub(crate) fn with_live_bypass(mut self, bypass: Arc<AtomicBool>) -> Self {
        self.live_bypass = Some(bypass);
        self
    }
}

#[async_trait]
impl ToolRunner for DenyRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        let ignore_env = self
            .live_bypass
            .as_ref()
            .is_some_and(|bypass| bypass.load(std::sync::atomic::Ordering::Relaxed));
        if let Some(reason) = self.denied.refusal(tool, ignore_env) {
            return ToolOutput {
                // #375 security review: a refusal JACK wrote about the call is harness-authored
                // bytes — it names no external content, so it must not taint the turn.
                harness_authored: true,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: reason,
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
            };
        }
        self.inner.run(call_id, tool, input).await
    }
}

/// #672 F2: put the egress-origin gate in front of the names the gated runtime never sees.
///
/// `SendMessage` is intercepted by `SendMessageRunner` and a bridged/built-in MCP tool by
/// `McpRunner` BEFORE `ToolRuntime::invoke` is reached (see [`DenyRunner`]'s doc) — so the
/// engine chain's `EgressOriginEngine` answered a question nobody ever put to it, and on an
/// untrusted-origin turn an `mcp__…` tool or a message send passed unguarded. This layer asks
/// the SAME engine, with the SAME request and context the runtime would build, and answers
/// with the SAME verdict the runtime would produce.
///
/// The routing rule is deliberately NARROW — exactly the two families [`is_unseen_by_runtime`]
/// names. Every other egress tool the gate knows (`WebFetch`, `WebSearch`, `remember_fact`, the
/// two MCP resource tools, a `Bash` network client) IS registered in the session's `ToolSet` and
/// is already evaluated by the runtime, so intercepting it here would put the same call to the
/// operator twice. `Bash` is also excluded on its own account: the runtime's `refusal_in` check
/// has to keep its `Deny` precedence over any ask.
pub(crate) struct EgressInterceptRunner {
    inner: Box<dyn ToolRunner>,
    engine: Arc<dyn PermissionEngine>,
    cwd: std::path::PathBuf,
    trust: WorkspaceTrust,
}

/// Whether `tool` reaches its runner without ever meeting the permission engine so far (#672 F2).
///
/// True for the two families the dispatch chain intercepts ahead of `ToolRuntime::invoke`:
/// `SendMessage` (the teammate/peer bus) and any `mcp__…` name (an arbitrary third-party MCP
/// server's capability, bridged or built-in). A registered built-in is `false` — the runtime
/// already gates it.
fn is_unseen_by_runtime(tool: &str) -> bool {
    tool == "SendMessage" || tool.starts_with("mcp__")
}

impl EgressInterceptRunner {
    pub(crate) fn new(
        inner: Box<dyn ToolRunner>,
        engine: Arc<dyn PermissionEngine>,
        cwd: std::path::PathBuf,
        trust: WorkspaceTrust,
    ) -> Self {
        Self {
            inner,
            engine,
            cwd,
            trust,
        }
    }
}

#[async_trait]
impl ToolRunner for EgressInterceptRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        if is_unseen_by_runtime(tool) {
            let request = PermissionRequest {
                call_id: call_id.to_string(),
                tool: tool.to_string(),
                input: input.clone(),
            };
            // Only on a turn the gate would question: `egress_gate_question` answers `None` on an
            // operator-driven turn, so the common path costs one thread-local read and falls
            // straight through. It is the SAME rule `EgressOriginEngine` consults — one spelling,
            // never a second.
            if jack_perm::egress_gate_question(&request).is_some() {
                let ctx = PermissionContext {
                    workspace_root: self.cwd.clone(),
                    trust: self.trust,
                };
                let refusal = match self.engine.evaluate(&request, &ctx).await {
                    Decision::Allow => None,
                    Decision::Deny { reason } => Some(reason),
                    // No interactive approver lives at this seam (the interactive rail's `UiEngine`
                    // already resolved an ask into Allow/Deny inside the chain), so an ask is a
                    // fail-closed refusal — the same wording the runtime uses.
                    Decision::Ask { reason } => Some(format!(
                        "{reason} (no interactive approver available; denied)"
                    )),
                };
                if let Some(reason) = refusal {
                    return ToolOutput {
                        // #375: the egress-gate refusal is JACK's own sentence about the call —
                        // harness-authored bytes naming no external content, so it must not taint
                        // the turn that reads it (the same rule as `DenyRunner`'s refusal).
                        harness_authored: true,
                        floor_refused: false,
                        guard_refused: false,
                        refusal: None,
                        content: reason,
                        blocks: None,
                        transcript: None,
                        is_error: true,
                        outcome: None,
                    };
                }
            }
        }
        self.inner.run(call_id, tool, input).await
    }
}

/// A [`ToolRunner`] that dispatches a bridged MCP tool by its `mcp__…` name, and falls through
/// to the built-in permission-gated runtime otherwise.
struct McpRunner {
    permitted: PermittedRunner,
    mcp: McpTools,
    /// #315: a built-in server that has not started yet. Nothing is spawned until a call for one
    /// of its tools arrives — an idle session pays no process.
    builtin: Option<Arc<crate::builtin_mcp::Lazy>>,
}

/// #480 (note 25663): the cancellation poll the tool context carries, read from the ambient scope
/// [`jack_core::Agent`] opens around the call. `None` outside a turn with a token (tests, embedders,
/// `-p` with no run signal), which keeps every pre-#480 path unchanged.
pub(crate) fn cancel_signal() -> Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>> {
    jack_core::tool_cancel::current().map(|token| {
        std::sync::Arc::new(move || token.is_cancelled())
            as std::sync::Arc<dyn Fn() -> bool + Send + Sync>
    })
}

#[async_trait]
impl ToolRunner for McpRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        if let Some(builtin) = &self.builtin {
            if builtin.owns(tool) {
                let ctx = ToolContext {
                    workspace_root: self.permitted.cwd.clone(),
                    cwd: self.permitted.cwd.clone(),
                    call_id: call_id.to_string(),
                    allowed_roots: self.permitted.allowed_roots.clone(),
                    // #319: `McpRunner` carries no sink — the interactive runner is the one
                    // that holds `live_output` and forwards it for built-in calls.
                    output: None,
                    background: None,
                    interviewer: None,
                    cancelled: cancel_signal(),
                    // #604: the same session-start value `PermittedRunner` hands its own
                    // context, so a built-in MCP call and a built-in tool call in one session
                    // cannot see different temp dirs.
                    scratch_tmpdir: jack_core::scratch::session_scratch(),
                    shim_path: jack_perm::session_shim(),
                };
                // #82: the call and the browser session it needs are ONE step, so the first
                // request against a fresh server works without a second round trip.
                return match builtin.call_with_session(tool, input, &ctx).await {
                    Ok(out) => tool_output(out),
                    // A failed start is a normal tool error: the model sees the cause and the
                    // session keeps running (the same posture a dead configured server has).
                    Err(message) => ToolOutput {
                        refusal: None,
                        harness_authored: false,
                        floor_refused: false,
                        guard_refused: false,
                        content: message,
                        blocks: None,
                        transcript: None,
                        is_error: true,
                        outcome: None,
                    },
                };
            }
        }
        if let Some(mcp) = self.mcp.iter().find(|t| t.name() == tool) {
            let ctx = ToolContext {
                workspace_root: self.permitted.cwd.clone(),
                cwd: self.permitted.cwd.clone(),
                call_id: call_id.to_string(),
                allowed_roots: self.permitted.allowed_roots.clone(),
                output: None,
                background: None,
                interviewer: None,
                cancelled: cancel_signal(),
                scratch_tmpdir: jack_core::scratch::session_scratch(),
                shim_path: jack_perm::session_shim(),
            };
            return tool_output(mcp.call(input.clone(), &ctx).await);
        }
        self.permitted.run(call_id, tool, input).await
    }
}

/// #919: the `result` `subtype` for a finished run — the verdict's, except for a spent allowance.
///
/// A `BudgetExhausted` run was previously `NotEndTurn`, whose subtype is `"error"`; since
/// `ResultEvent::with_subtype` also derives `is_error` from `subtype != "success"`
/// (`jack-tui/stream_json.rs`), that one word made the whole run report as a defect — a harness
/// read it as a failure and retried it. The operator rule behind the issue is the opposite: a
/// budget never stops the job. The run stopped being able to PROVE its remaining work, which the
/// named gap in `failure_detail` already says, so the ending is `"evidence_gap"`: not a success
/// (nothing proved the rest) and not an error either.
///
/// `"success"` still requires the verdict's own success, so an EMPTY or degenerate turn that also
/// spent a budget stays `"error"` — it produced no answer at all (#193, §4.4 #543, #658).
fn terminal_subtype(result: &RunResult, verdict: TurnVerdict) -> &'static str {
    match (&result.outcome, verdict.is_success()) {
        (TurnOutcome::BudgetExhausted { .. }, false) => "evidence_gap",
        // #278: the missing-judge ending reads the same way, by the same rule and through the same
        // mapping — `stop_reason` files it under the spent allowance too, and the run only reaches
        // it after that allowance was held once for the judge. `"error"` here made a harness retry
        // a run nothing was wrong with. The `judge_unreachable` cause still rides `failure_detail`.
        (TurnOutcome::JudgeUnreachable, false) => "evidence_gap",
        _ => verdict.subtype(),
    }
}

/// Print the turn's transcript in the requested format.
///
/// `session_id` is included in the JSON result so the turn is resumable by id (spec
/// session-store §5).
///
/// #193: `verdict` decides the `subtype`. It is `"success"` ONLY for a real answer — a turn with
/// zero content blocks carries `"error"` (and a `reason`), so an empty assistant message can never
/// be reported as a success in `--output-format json`.
///
/// #529: this is the `json`/`text` emitter only. `stream-json` runs go through [`emit_result`], the
/// one emitter for the documented frame group; this function no longer collapses a stream to one
/// record.
fn emit(result: &RunResult, format: &str, session_id: &str, verdict: TurnVerdict) {
    if format == "json" {
        let mut record = serde_json::json!({
            "type": "result",
            "subtype": terminal_subtype(result, verdict),
            "session_id": session_id,
            "num_turns": result.turns,
            "outcome": format!("{:?}", result.outcome),
            // #646: the gate-switch attempt count, on the same "surface the zero" rule as
            // `graph_counts` below (#612). The `json` format carries this run's transcript, so it
            // is the format in which a caller can see BOTH the count and the tool result that
            // earned it; `stream-json` carries the count on its own terminal frame.
            "gate_attempts": gate_attempts(),
            "messages": result.messages,
        });
        if let Some(reason) = verdict.failure_reason() {
            record["reason"] = serde_json::Value::String(reason.to_string());
        }
        println!("{record}");
        return;
    }
    // text: the final assistant text.
    println!("{}", final_text(&result.messages));
}

/// A `jack-core` [`ToolRunner`] over jack-tools' permission-gated runtime.
pub(crate) struct PermittedRunner {
    runtime: jack_tools::ToolRuntime,
    cwd: PathBuf,
    /// Additional readable roots (`--add-dir`, #142), carried into every tool call's scope.
    allowed_roots: Vec<PathBuf>,
    /// #431: the background-shell seam, resolved after this runner is built (the session's task
    /// registry and report channel are assembled further down the rail). An empty cell means this
    /// session has no supervision, and a `run_in_background` call is refused rather than run in
    /// the foreground.
    background: Arc<OnceLock<Arc<dyn jack_tools::BackgroundShells>>>,
    /// #778: the turn's deferred selector, when this runner belongs to a session that armed one.
    /// A built-in-redirect denial un-defers its redirect target through this, so the refusal and
    /// the capability that answers it arrive in the SAME round. `None` for a runner with no
    /// selector (a task-less child, a test), where the redirect target is simply not pooled.
    selector: Option<Arc<dyn jack_core::deferred::ToolSelector>>,
    /// #855 §7: the asker a herdr viewer answers through. `None` for every launch with no viewer,
    /// which is when `AskUserQuestion` takes the long-standing "no human" path.
    interviewer: Option<jack_tools::Interviewer>,
    /// #827 (B): whether a local-build refusal has already happened on this runner's turn.
    ///
    /// The refusal text now says "report or hand off", but a model that ignores it goes looking
    /// for the guard instead — grepping `~/.jack`, `strings` on the binary, reading the rule's
    /// source — and each probe costs a round to relearn what it was already told. Once this is
    /// set, a tool call that is itself a probe ([`jack_perm::local_build_evasion_probe`]) is
    /// annotated with the one-line directive, so the turn ends with a report rather than a search.
    /// A counter rather than a flag: the runner is built per turn, and the count is what tells a
    /// test it saw the same event twice.
    build_refused: Arc<AtomicBool>,
    /// #743: the scratch directory this runner points its tools at, when its owner resolved one that
    /// is NOT the session's. A spawned child is handed a `.tmp-*` directory inside its own working
    /// tree (`jack_core::scratch::child_scratch_dir`), so its scratch lands on the checkout's disk
    /// rather than in the temp root. `None` keeps the session scratch, byte-identical to before.
    scratch_tmpdir: Option<PathBuf>,
}

impl PermittedRunner {
    /// Build a runner over `runtime` for the workspace at `cwd`, with additional readable roots.
    /// Shared with the free-lead child factory (`subagents::ChildFactory`), so a background child's
    /// tools are judged by the same permission-gated runtime as the lead's (#181).
    pub(crate) fn new(
        runtime: jack_tools::ToolRuntime,
        cwd: PathBuf,
        allowed_roots: Vec<PathBuf>,
    ) -> Self {
        Self {
            runtime,
            cwd,
            allowed_roots,
            interviewer: None,
            background: Arc::new(OnceLock::new()),
            selector: None,
            build_refused: Arc::new(AtomicBool::new(false)),
            scratch_tmpdir: None,
        }
    }

    /// #743: point this runner's tools at a scratch directory of its owner's choosing — the child
    /// factory hands a spawned child a `.tmp-*` dir inside the tree the child edits.
    #[must_use]
    pub(crate) fn with_scratch_tmpdir(self, dir: Option<PathBuf>) -> Self {
        Self {
            scratch_tmpdir: dir,
            ..self
        }
    }

    /// #431: hand this runner the shared cell the session fills once its registry and channel
    /// exist. Cloning the `Arc` is what lets the assembly order stay the readable one.
    pub(crate) fn with_background(
        self,
        background: Arc<OnceLock<Arc<dyn jack_tools::BackgroundShells>>>,
    ) -> Self {
        Self { background, ..self }
    }

    /// #855 §7: install the asker a herdr viewer answers `AskUserQuestion` through.
    #[must_use]
    pub(crate) fn with_interviewer(self, interviewer: Option<jack_tools::Interviewer>) -> Self {
        Self {
            interviewer,
            ..self
        }
    }

    /// #778: give this runner the session's deferred selector, so a built-in-redirect denial can
    /// load the tool it redirects to on the same round it refuses.
    pub(crate) fn with_selector(
        self,
        selector: Arc<dyn jack_core::deferred::ToolSelector>,
    ) -> Self {
        Self {
            selector: Some(selector),
            ..self
        }
    }
}

#[async_trait]
impl ToolRunner for PermittedRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &serde_json::Value) -> ToolOutput {
        let ctx = jack_tools::ToolContext {
            workspace_root: self.cwd.clone(),
            cwd: self.cwd.clone(),
            call_id: call_id.to_string(),
            allowed_roots: self.allowed_roots.clone(),
            output: None,
            background: self.background.get().cloned(),
            interviewer: self.interviewer.clone(),
            cancelled: cancel_signal(),
            // #604: the session-start resolution, read from the process cell rather than carried on
            // the runner — the same "not known when the runner is built" shape `background`
            // handles, but the answer is a plain session fact. A child factory in this process
            // reads this SAME value, so a sub-agent cannot mint a path under its own session id.
            //
            // #743: a spawned child is handed a `.tmp-*` dir inside its own tree
            // (`with_scratch_tmpdir`), and that wins over the session scratch; `None` (the lead, and
            // any runner that never resolved one) keeps the session scratch byte-identical.
            scratch_tmpdir: self
                .scratch_tmpdir
                .clone()
                .or_else(jack_core::scratch::session_scratch),
            // #827: the session's shim dir, read from the process cell like the scratch dir above.
            shim_path: jack_perm::session_shim(),
        };
        // #827 (B): is this call aimed at the guard rather than at the work? Only meaningful once
        // a refusal has already happened on this turn — before that, a grep that happens to mention
        // the switch is an ordinary step. Classified BEFORE the invoke so the annotation applies to
        // the probe's own result, which is the round that would otherwise be spent re-learning it.
        let probe = if self.build_refused.load(Ordering::Relaxed) {
            input
                .get("command")
                .and_then(serde_json::Value::as_str)
                .and_then(jack_perm::local_build_evasion_probe)
        } else {
            None
        };
        // #945 point 4: the scratch directory can vanish under a running session — the system cleans
        // `/tmp`, or an older Jack swept it believing nobody was here. Every later `mktemp` in that
        // session then fails, and a git hook that uses one checks nothing without saying so. This
        // sits BEFORE the invoke so the command being dispatched always finds a directory, and it is
        // one `is_dir` test on the normal path.
        //
        // #945 review 3: the heal follows the directory this runner RESOLVED, not always the session
        // one. `scratch_tmpdir` is a spawned child's `.tmp-*` leaf in its own tree (#743), which the
        // session heal would never remake — a child's Bash then failed exactly as the session's did.
        // The three paths that reach here are the interactive lead, a `-p` turn and a child's Bash
        // (the child factory builds this same runner, `subagents.rs`); all three carry the right
        // directory, and the child is the one that could not be walked past.
        let scratch = self
            .scratch_tmpdir
            .clone()
            .or_else(jack_core::scratch::session_scratch);
        jack_core::scratch::ensure_scratch_for(scratch.as_deref());
        let outcome = self.runtime.invoke(tool, input.clone(), &ctx).await;
        // The refusal arms the annotation for the rest of the turn. Keyed on the prefix so no other
        // denial (a credential floor, a rules denial) can arm it — the two texts are distinct.
        if let jack_tools::Outcome::Denied { reason, .. } = &outcome {
            if reason.starts_with(jack_perm::LOCAL_BUILD_DENIAL_PREFIX) {
                self.build_refused.store(true, Ordering::Relaxed);
            }
        }
        // #778: a built-in-redirect refusal names the tool that replaces what it refused. Loading
        // that tool HERE is what makes the refusal actionable rather than a dead end: the redirect
        // target is pooled, so without this the model would need a `find_tools` round-trip before
        // its retry could succeed. Only this floor's own reasons are recognised (the text is
        // matched against jack-perm's constants), so no other denial sets the loaded set.
        if let jack_tools::Outcome::Denied { reason, .. } = &outcome {
            if let (Some(selector), Some(names)) =
                (self.selector.as_ref(), redirect_tools_for_reason(reason))
            {
                for name in names {
                    selector.mark_used(name);
                }
            }
        }
        let mut output = tool_output(outcome);
        // #827 (B): the evasion stop. The probe still RAN — this annotates it, it does not replace
        // it — so a model that really does want the source still has the output, and one that was
        // only looking for a way past is told in the same breath that there is none and that the
        // turn should end in a report.
        if let Some(probe) = probe {
            output.content.push_str("\n\n");
            output
                .content
                .push_str(&jack_perm::local_build_evasion_note(probe));
        }
        output
    }
}

/// The permission engine for this run — a [`ModeEngine`] that carries the launch's
/// [`PermissionMode`] and wraps a [`RulesEngine`] built from the environment.
///
/// The wrapped ruleset's deny rules come from `JACK_PERM_DENY` (a comma-separated list of tool
/// names, e.g. `JACK_PERM_DENY=Bash,Write`); each name becomes a `Deny` rule. A denied tool is
/// refused by the runtime **before** it runs (`docs/spec/perm/permission-model.md`): the call
/// surfaces as a `tool_result` with `is_error: true`, and the tool never executes.
///
/// `mode` is the launch's effective permission mode, already reconciled with `--no-guardrails`
/// (see [`resolve_mode`]). **This is the behavioural control** (#255): the mode governs the
/// default verdict for a tool that **no explicit rule names**, and `bypassPermissions` makes the
/// engine allow-all. The earlier signature took a bare `skip_permissions` bool, which could only
/// express allow-all-vs-not; the mode is the richer carrier.
///
/// `allowed_tools` is the `--allowed-tools` / `--allowedTools` **pre-approval** list (#164): each
/// named tool becomes an `Allow` rule. It is NOT a whitelist — a tool that is not named keeps the
/// mode's default, so nothing is removed (matching the observed behaviour). The engine's
/// `deny beats allow` still governs a tool that is also in `JACK_PERM_DENY` (§3.4).
pub(crate) fn engine_from_env(mode: PermissionMode, allowed_tools: &[String]) -> ModeEngine {
    engine_from_env_with_latch(mode, allowed_tools, Arc::new(AtomicBool::new(false)))
}

/// [`engine_from_env`] with an explicit plan-approval latch. Production always starts a fresh
/// (unapproved) latch; tests pass an existing one to build two engines over one approval (T-43).
fn engine_from_env_with_latch(
    mode: PermissionMode,
    allowed_tools: &[String],
    plan_approved: Arc<AtomicBool>,
) -> ModeEngine {
    // `--no-guardrails` / `bypassPermissions` bypasses every check, including `JACK_PERM_DENY`
    // (docs/spec/core/cli-surface.md §3: "Bypass all permission checks").
    if mode == PermissionMode::BypassPermissions {
        return ModeEngine {
            mode,
            inner: RulesEngine::allow_all(),
            plan_approved,
            plan_entered: Arc::new(AtomicBool::new(false)),
        };
    }
    // #348: the names AND the refusal text come from `toolsel`, so the dispatch gate (which never
    // sees this engine when it intercepts a launcher or an MCP call) answers byte-identically.
    let mut rules: Vec<PermissionRule> = crate::toolsel::env_deny_names()
        .into_iter()
        .map(|name| PermissionRule {
            tool: name.clone(),
            action: Decision::Deny {
                reason: crate::toolsel::env_deny_reason(&name),
            },
            note: None,
        })
        .collect();
    // #247: tools that must PROMPT — `JACK_PERM_ASK=<tool>[,...]` yields `Ask` rules, so the
    // interactive path escalates to the permission dialog (a deny still wins, §3.4). Placed before
    // the allow list so an explicit ask beats a pre-approval for the same tool.
    rules.extend(
        std::env::var("JACK_PERM_ASK")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| PermissionRule {
                tool: name.to_string(),
                action: Decision::Ask {
                    reason: format!(
                        "Permission to use {name} requires confirmation (JACK_PERM_ASK)."
                    ),
                },
                note: None,
            }),
    );
    // #164: record the pre-approval list as `Allow` rules (deny still wins — see doc above).
    rules.extend(
        crate::toolsel::split_names(allowed_tools)
            .into_iter()
            .map(|name| PermissionRule {
                tool: name,
                action: Decision::Allow,
                note: None,
            }),
    );
    let inner = if rules.is_empty() {
        RulesEngine::allow_all()
    } else {
        RulesEngine::new(Ruleset { rules })
    };
    ModeEngine {
        mode,
        inner,
        plan_approved,
        plan_entered: Arc::new(AtomicBool::new(false)),
    }
}

// ============================================================================================
// #823 — the local-build floor: the launch-side RESOLVER.
//
// The classifier and the engine live in `jack-perm` (`no_local_build.rs`), beside the other
// policy floors; what stays here is only the part that needs this crate's settings plumbing —
// reading the switch off the environment or the `policy.local_build` key. The floor is INERT
// unless the machine opts in: an untuned machine constructs the decorator and changes nothing.
// ============================================================================================

/// Resolve [`jack_perm::local_build_forbidden`] for this launch, from the three carriers in
/// priority order: the boolean switch `JACK_NO_LOCAL_BUILD`, the mode word `JACK_LOCAL_BUILD`, then
/// the settings key `policy.local_build`.
///
/// The ladder itself is [`jack_config::resolve_no_local_build`], so the precedence is stated once
/// rather than here. Read once at construction, like every other Jack switch (#304's stability
/// rule): a floor that changed halfway through a session would be neither armed nor disarmed.
pub(crate) fn local_build_forbidden_from(layers: &jack_config::SettingsLayers) -> bool {
    let setting = match crate::session_facts::resolved_setting(layers, "policy.local_build") {
        Some(Value::Bool(on)) => Some(if on { "1" } else { "0" }.to_string()),
        Some(Value::String(raw)) => Some(raw),
        _ => None,
    };
    jack_config::resolve_no_local_build(
        jack_config::env_first_set(jack_config::NO_LOCAL_BUILD_KEYS).as_deref(),
        jack_config::env_first_set(jack_perm::LOCAL_BUILD_ENV_KEYS).as_deref(),
        setting.as_deref(),
    )
}

/// Read `JACK_LOCAL_BUILD_ALLOW` for this launch — the operator's per-command exemptions, a
/// comma-separated substring list. `None` when unset, like the switch itself, so an untuned
/// launch passes `None` straight through and the list costs nothing.
///
/// Also launch-time, read once, and never derived from the command: that is the property that
/// matters (#823 review finding 1) — a model can type anything and still not exempt itself.
pub(crate) fn local_build_allow_from() -> Option<String> {
    jack_config::env_first_set(jack_perm::LOCAL_BUILD_ALLOW_ENV_KEYS)
        .filter(|v| !v.trim().is_empty())
}

/// Resolve the launch's effective [`PermissionMode`] from the CLI (#255).
///
/// `--no-guardrails` (`skip_permissions`) forces [`PermissionMode::BypassPermissions`] — the
/// allow-all posture — so the flag and the `bypassPermissions` **mode value** are ONE carrier,
/// reconciled here rather than two independent switches (the mode then drives the allow-all
/// engine inside [`engine_from_env`]). Otherwise the `--permission-mode` string decides, with any
/// absent/unparseable value defaulting to [`PermissionMode::Default`]. (`main` validates the
/// string against the five accepted spellings, so `parse` only fails on `None`.)
pub(crate) fn resolve_mode(
    permission_mode: Option<&str>,
    skip_permissions: bool,
) -> PermissionMode {
    if skip_permissions {
        return PermissionMode::BypassPermissions;
    }
    permission_mode
        .and_then(PermissionMode::parse)
        .unwrap_or(PermissionMode::Default)
}

/// #680: the launch's permission mode reduced to the one fact the out-of-workspace read gate needs.
///
/// `dontAsk` is the only mode that does NOT already allow unprompted tool use — its contract is
/// that nothing runs without pre-approval, and no path outside the workspace was pre-approved.
/// Every other mode lets a tool call run without a prompt, so the read gate's second condition
/// holds there. Kept next to [`resolve_mode`] so the mapping is read against the enum it maps, and
/// [`Posture`] stays in `jack-tools` (which must not depend on `jack-core` to name the mode).
pub(crate) fn read_gate_posture(mode: PermissionMode) -> jack_tools::Posture {
    match mode {
        PermissionMode::DontAsk => jack_tools::Posture::PreApprovedOnly,
        PermissionMode::AcceptEdits
        | PermissionMode::BypassPermissions
        | PermissionMode::Default
        | PermissionMode::Plan => jack_tools::Posture::Unprompted,
    }
}

/// The tool names that MUTATE the workspace (the **edit class**). Used by the `plan` and
/// `acceptEdits` arms of [`ModeEngine`].
///
/// `NotebookEdit` belongs here because it replaces a cell's source in a `.ipynb` file — it is a
/// whole-file write in disguise. It was registered (#591) without being named here, so a plan-mode
/// session could rewrite a notebook while `Write` and `Edit` were refused, and `acceptEdits` would
/// still prompt for it. The appending order matches `READ_ONLY_WRITE_TOOLS`
/// (`jack_core::agents`) and `WRITE_TOOLS` (`jack_core::read_budget`), which already list it.
const EDIT_TOOLS: &[&str] = &["Write", "Edit", "NotebookEdit"];

/// The registered plan-exit tool (#263 / T-43). Under `plan` this tool's call is the plan
/// **approval** path: the engine asks instead of denying, and a human answer of "approve" latches
/// plan mode open. The latch is keyed on the **request** carrying this tool — not on which engine
/// arm produced the ask — and the name is meaningful only because `ToolRuntime` dispatches only
/// registered tools: a call merely named `ExitPlanMode` that is not in the set is refused as
/// "No such tool available" before any permission verdict (see `jack-tools::runtime`).
pub(crate) const EXIT_PLAN_TOOL: &str = "ExitPlanMode";

/// The registered plan-**entry** tool (#431). A call to it under any non-bypass mode is the
/// request to go read-only; the engine answers `Ask`, and an approval closes the plan gate (the
/// session becomes read-only) until a plan is approved through [`EXIT_PLAN_TOOL`]. Like the exit
/// name, this is meaningful only because `ToolRuntime` dispatches registered tools: an
/// unregistered name is refused as "No such tool available" before any permission verdict.
pub(crate) const ENTER_PLAN_TOOL: &str = "EnterPlanMode";

/// Whether `tool` is an edit-class tool (writes files).
fn is_edit_tool(tool: &str) -> bool {
    EDIT_TOOLS.contains(&tool)
}

/// Whether a request mutates state: an edit-class tool, or a `Bash` command that is not
/// read-only (reusing the same classifier the read-only engine uses). A `Bash` call whose
/// command is missing/not a string is treated as mutating (fail safe).
fn is_mutating(request: &PermissionRequest) -> bool {
    if is_edit_tool(&request.tool) {
        return true;
    }
    if request.tool == "Bash" {
        return match request.input.get("command").and_then(Value::as_str) {
            Some(command) => !jack_perm::is_read_only_command(command),
            None => true,
        };
    }
    false
}

/// A [`PermissionEngine`] that makes the launch's [`PermissionMode`] a **behavioural control**
/// (#255), not just a recorded attribute.
///
/// The mode governs the **default verdict** for a tool that **no explicit rule names** (§3.4:
/// an explicit rule — deny, ask or allow — always wins; within the ruleset, deny still beats
/// allow). With no matching rule the verdict is:
///
/// - `default` — `Allow` (the permissive M1 posture, unchanged);
/// - `bypassPermissions` — `Allow` (allow-all; reconciled with `--no-guardrails`);
/// - `acceptEdits` — `Allow`, and an **edit-class** tool that an explicit rule marked `Ask` is
///   upgraded to `Allow` (auto-approve edits without prompting);
/// - `dontAsk` — `Deny` (nothing is pre-approved → fail closed), and any `Ask` becomes `Deny`
///   (the mode never prompts);
/// - `plan` — `Deny` for a **mutating** request (an edit-class tool or a non-read-only `Bash`),
///   `Allow` otherwise (read-only analysis is permitted); the registered [`EXIT_PLAN_TOOL`] asks
///   for the plan block, and once the human approves it this engine's **latch** leaves read-only
///   while `mode` stays `Plan` (T-43 — an engine-local override, not a mode transition).
///
/// Independently of `mode`, the registered [`ENTER_PLAN_TOOL`] (#431) is the **entry** path: a
/// call to it always asks, and an approval **closes** the gate — `plan_approved` and `plan_entered`
/// are set together, so `plan_approved` means "the human entered plan mode (via this tool, or the
/// launch's `plan` mode) and has not approved a plan yet". [`EXIT_PLAN_TOOL`] approval then opens
/// it again in the same two-flag step. The pair is therefore one small state machine over a single
/// piece of human intent:
///
/// | state | `plan_approved` | `plan_entered` | mutation | `EnterPlanMode` | `ExitPlanMode` |
/// |---|---|---|---|---|---|
/// | not planning | false | false | normal | **Ask** | `Allow` (no-op) |
/// | planning, no plan yet | false | true | `Deny` | **Ask** (no-op) | **Ask** |
/// | plan approved | true | true | normal | **Ask** (re-plan) | `Allow` (no-op) |
///
/// The entry asks in every state, including "planning, no plan yet": it is the human's consent to
/// being read-only, so it is never skipped — a second entry is a no-op by EFFECT (its approval
/// re-closes the gate and never latches an approval), not by verdict.
///
/// That is why the entry arm asks in a *non-`plan`* mode as well: on entry the engine itself
/// becomes the read-only gate (`plan_entered`), which is what makes "read-only until the plan is
/// approved" true without moving `PermissionMode` — the mode stays exactly as the launch set it.
/// The mutation refusal is keyed on the **gate** for the same reason
/// ([`ModeEngine::plan_is_read_only`]): keying it on `mode == plan` would leave a session that
/// entered from `default` mutating freely.
///
/// **Declared non-coverage (§8).** The mode-specific effects are *unobserved*
/// (`docs/spec/perm/permission-model.md` §8: "plan (no writes), acceptEdits (auto-approve
/// edits)"). This mapping is therefore **Jack's own design**, named here, not claimed against any
/// observed contract; the same holds for the entry arm above.
pub(crate) struct ModeEngine {
    mode: PermissionMode,
    inner: RulesEngine,
    /// T-43 plan-approval latch. Set only when the human approves the registered plan-exit
    /// request; shared across clones so every layer of one launch (and a cross-mode test) sees the
    /// same approval. `mode` is never rewritten — the latch is consulted by
    /// [`ModeEngine::plan_is_read_only`], which gates mutations independently of `mode`.
    plan_approved: Arc<AtomicBool>,
    /// #431 plan-**entry** gate. Set when the human approves the registered `EnterPlanMode`
    /// request (or cleared together with `plan_approved` on that same approval) and consulted by
    /// [`ModeEngine::plan_is_read_only`]. Kept beside the latch rather than folded into it because
    /// the entry approval and the plan approval are different events, and the engine must tell
    /// them apart to refuse the former's mutations.
    plan_entered: Arc<AtomicBool>,
}

impl ModeEngine {
    /// The plan-approval latch, for building a second engine over one approval (tests).
    #[cfg(test)]
    pub(crate) fn plan_approval_latch(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.plan_approved)
    }

    /// Whether plan mode is holding the session read-only: entered (by the launch's `plan` mode,
    /// or by an approved `EnterPlanMode`) with no approved plan yet (#431).
    ///
    /// Read by the `plan` arms *and* by the entry arm, so "entered but unapproved" means one thing
    /// on every path: mutations are refused until a plan is approved.
    fn plan_is_read_only(&self) -> bool {
        let approved = self.plan_approved.load(Ordering::SeqCst);
        let entered = self.mode == PermissionMode::Plan || self.plan_entered.load(Ordering::SeqCst);
        entered && !approved
    }
}

#[async_trait]
impl PermissionEngine for ModeEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        // `bypassPermissions` short-circuits to allow-all, exactly like `--no-guardrails`.
        if self.mode == PermissionMode::BypassPermissions {
            return Decision::Allow;
        }
        // Did an explicit rule (deny/ask/allow) name this tool? If so its verdict wins; the mode
        // only supplies the default for an *unnamed* tool.
        let matched = self
            .inner
            .rules()
            .rules
            .iter()
            .any(|rule| rule.tool == "*" || rule.tool == request.tool);
        let verdict = self.inner.evaluate(request, ctx).await;
        // An explicit `Deny` wins in every mode (§3.4) — including over the plan block below.
        if matched && matches!(verdict, Decision::Deny { .. }) {
            return verdict;
        }
        // T-43: while plan mode is holding the session read-only, the registered plan-exit tool is
        // the **approval** path and it ASKS — a plan review, not a permission denial, so the human
        // can tell the two apart. This comes before an explicit `Allow` (a pre-approved
        // `--allowed-tools ExitPlanMode` must not skip the plan review); the explicit `Deny` above
        // still wins. #431 keys this on the GATE rather than on the launch's mode, so a session
        // that ENTERED plan mode through `EnterPlanMode` in a normal mode can leave it too — the
        // exit must be reachable from wherever the entry was.
        if request.tool == EXIT_PLAN_TOOL && self.plan_is_read_only() {
            return Decision::Ask {
                reason: plan_approval_reason(),
            };
        }
        // #431: the registered plan-ENTRY tool asks in every non-bypass mode. It is the human's
        // consent to going read-only, so there is no state in which it may run silently — a second
        // entry (or a re-plan after an approved plan) asks again, and approving it re-closes the
        // gate without ever latching an approval. Gating the ask on `!plan_approved` instead made
        // a re-plan silent while the engine still closed the gate on its approval. Like the exit
        // arm this precedes an explicit `Allow`; bypass already returned above, an explicit `Deny`
        // still wins.
        if request.tool == ENTER_PLAN_TOOL {
            return Decision::Ask {
                reason: plan_entry_reason(),
            };
        }
        // The plan gate applies to the GATE, not to `mode` (#431). A session that entered plan mode
        // through `EnterPlanMode` keeps `mode` exactly as the launch set it, so keying the refusal
        // on `PermissionMode::Plan` left that session mutating freely while its own entry prompt
        // had just told the human it was read-only. A mutating request is therefore refused
        // whenever the gate is closed — entered-but-unapproved, by either path — ahead of every
        // mode arm, including an explicit `Allow`: a pre-approval must not outrank the plan block.
        // The explicit `Deny` above and the two ask arms above still precede it.
        if self.plan_is_read_only() && is_mutating(request) {
            return Decision::Deny {
                reason: plan_deny_reason(&request.tool),
            };
        }
        if matched {
            match self.mode {
                // auto-approve edits: an `Ask` on an edit tool becomes `Allow`.
                PermissionMode::AcceptEdits
                    if matches!(verdict, Decision::Ask { .. }) && is_edit_tool(&request.tool) =>
                {
                    return Decision::Allow;
                }
                // never prompt: an `Ask` becomes `Deny`.
                PermissionMode::DontAsk => {
                    if let Decision::Ask { reason } = verdict {
                        return Decision::Deny {
                            reason: format!("{reason} (denied: dontAsk mode)"),
                        };
                    }
                }
                _ => {}
            }
            return verdict;
        }
        // No explicit rule — the mode's default verdict. The plan block is already settled above,
        // so `plan` reaches its own `Allow` here: a mutation under a closed gate never gets this
        // far, and a read-only call is analysis either way.
        match self.mode {
            PermissionMode::Default
            | PermissionMode::AcceptEdits
            | PermissionMode::BypassPermissions
            | PermissionMode::Plan => Decision::Allow,
            PermissionMode::DontAsk => Decision::Deny {
                reason: format!(
                    "Permission to use {} is not pre-approved (permission mode dontAsk).",
                    request.tool
                ),
            },
        }
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }

    /// T-43: latch plan approval when the human approves the **plan-exit request**, keyed on the
    /// request identity — not on which arm produced the ask (an explicit `JACK_PERM_ASK` on the
    /// same request approves too). Any other tool's approval, in any mode, does nothing.
    ///
    /// #431 adds the complementary entry: approving `EnterPlanMode` **closes** the plan gate (the
    /// session becomes read-only until a plan is approved), in any non-bypass mode, because the
    /// entry tool is what a normal-mode session calls to enter plan mode. The two answers are
    /// therefore one event each on the same small state machine — see [`ModeEngine`].
    fn note_permission_answer(&self, request: &PermissionRequest, approved: bool) {
        if !approved {
            // A rejected answer never moves the gate: declining to enter is not entering, and
            // declining a plan is not approving it.
            return;
        }
        if request.tool == ENTER_PLAN_TOOL {
            self.plan_approved.store(false, Ordering::SeqCst);
            self.plan_entered.store(true, Ordering::SeqCst);
            return;
        }
        if request.tool == EXIT_PLAN_TOOL && self.plan_is_read_only() {
            self.plan_approved.store(true, Ordering::SeqCst);
            self.plan_entered.store(true, Ordering::SeqCst);
        }
    }
}

/// The refusal message for a mutation blocked by `plan` mode. The parenthetical is the plan
/// block's *reason* — distinct from a permission denial, and gone once the plan is approved
/// (the latch makes the verdict `Allow` instead).
fn plan_deny_reason(tool: &str) -> String {
    format!("{tool} is not permitted in plan mode (read-only until the plan is approved).")
}

/// The prompt shown when the registered plan-entry tool asks to switch the session to read-only
/// (#431). Names the tool the human is answering for, so a plan review and a plan entry are never
/// confused in the dialog.
fn plan_entry_reason() -> String {
    format!(
        "{} asks to work read-only until you approve a plan.",
        ENTER_PLAN_TOOL
    )
}

/// The prompt shown when the registered plan-exit tool asks for the plan block under `plan` mode.
fn plan_approval_reason() -> String {
    format!(
        "{} requires the plan to be approved before leaving read-only plan mode.",
        EXIT_PLAN_TOOL
    )
}

/// A [`PermissionEngine`] that consults the interactive session's **live permission mode** (**T-40**).
///
/// While `bypass` is set the verdict is [`Decision::Allow`] — the same posture `--no-guardrails`
/// produces; otherwise the wrapped engine (the ruleset [`engine_from_env`] builds) decides. The
/// interactive key reader flips `bypass` when `shift+tab` cycles the mode, so the key changes
/// whether a tool call is gated **mid-session** rather than only relabelling a mode (#145/T-50).
pub(crate) struct ModeGatedEngine {
    bypass: Arc<std::sync::atomic::AtomicBool>,
    inner: Arc<dyn PermissionEngine>,
}

impl ModeGatedEngine {
    pub(crate) fn new(
        bypass: Arc<std::sync::atomic::AtomicBool>,
        inner: Arc<dyn PermissionEngine>,
    ) -> Self {
        Self { bypass, inner }
    }
}

#[async_trait]
impl PermissionEngine for ModeGatedEngine {
    /// Allow-all while bypass is on; otherwise defer to the wrapped ruleset.
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if self.bypass.load(std::sync::atomic::Ordering::Relaxed) {
            return Decision::Allow;
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }

    /// Forward the human's answer to the wrapped engine (T-43 plan approval passes through this
    /// layer; the outer toggle must not swallow it).
    fn note_permission_answer(&self, request: &PermissionRequest, approved: bool) {
        self.inner.note_permission_answer(request, approved);
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;
    use jack_perm::{PermissionContext, PermissionRequest};
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    fn request(tool: &str) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: tool.into(),
            input: json!({}),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: WorkspaceTrust::Trusted,
        }
    }

    /// #438: the production `-p` rail wraps `engine_from_env` in the credential-store floor. A
    /// Read of `~/.git-credentials` or the glab config is refused with the policy reason, while an
    /// ordinary file read still passes through to the inner engine.
    #[tokio::test]
    async fn credential_store_floor_is_wired_over_the_production_engine() {
        let engine: Arc<dyn PermissionEngine> = {
            let _guard = env_guard();
            std::env::remove_var("JACK_PERM_DENY");
            std::env::remove_var("JACK_PERM_ASK");
            Arc::new(CredentialStoreEngine::new(Arc::new(engine_from_env(
                PermissionMode::Default,
                &[],
            ))))
        };
        let read = |path: &str| PermissionRequest {
            call_id: "test-call".into(),
            tool: "Read".into(),
            input: json!({ "file_path": path }),
        };
        match engine
            .evaluate(&read("/tmp/u/.git-credentials"), &ctx())
            .await
        {
            Decision::Deny { reason } => assert!(
                reason.contains("credential-store-guard"),
                "policy reason names the rule: {reason:?}"
            ),
            other => panic!("a credential-store read must be denied, got {other:?}"),
        }
        match engine
            .evaluate(&read("/tmp/u/.config/glab-cli/config.yml"), &ctx())
            .await
        {
            Decision::Deny { reason } => assert!(
                reason.contains("credential-store-guard"),
                "glab config read is refused by the same rule: {reason:?}"
            ),
            other => panic!("a glab-config read must be denied, got {other:?}"),
        }
        assert_eq!(
            engine
                .evaluate(&read("/tmp/u/project/README.md"), &ctx())
                .await,
            Decision::Allow,
            "an ordinary file read still succeeds"
        );
    }

    /// #379 (residual): the production `-p` rail's chain carries the egress-origin gate. On a turn
    /// prompted by untrusted input, `WebFetch` ASKS (the operator can confirm; a rail with no
    /// approver fails closed), while an operator-driven turn and a non-egress command are left
    /// exactly as the floors under the gate answer them.
    #[tokio::test]
    async fn the_egress_origin_gate_is_wired_over_the_production_engine() {
        let engine: Arc<dyn PermissionEngine> = {
            let _guard = env_guard();
            std::env::remove_var("JACK_PERM_DENY");
            std::env::remove_var("JACK_PERM_ASK");
            let policy = Arc::new(engine_from_env(PermissionMode::Default, &[]));
            let redirect = Arc::new(
                BuiltinRedirectEngine::new(policy)
                    .enabled(true)
                    .dispatched(true),
            );
            let credential = Arc::new(CredentialStoreEngine::new(redirect));
            Arc::new(jack_perm::EgressOriginEngine::new(credential).enabled(true))
        };
        let webfetch = PermissionRequest {
            call_id: "test-call".into(),
            tool: "WebFetch".into(),
            input: json!({ "url": "https://example.com/", "prompt": "p" }),
        };
        // #672 F1: "no origin latched at all" now fails closed to an ask, so the operator control
        // installs the same `Operator` latch a live operator turn does (`enter_tool_origin_scope`
        // in jack-core) rather than relying on the pre-#672 spelling that read "no scope" as
        // `Operator`.
        let _operator = jack_perm::peer_origin::enter(
            jack_perm::peer_origin::TurnOrigin::Operator,
            jack_perm::peer_origin::UntrustedText::default(),
        );
        assert_eq!(
            engine.evaluate(&webfetch, &ctx()).await,
            Decision::Allow,
            "an operator-driven turn keeps its egress"
        );
        let _scope = jack_perm::peer_origin::enter(
            jack_perm::peer_origin::TurnOrigin::UntrustedRecall,
            jack_perm::peer_origin::UntrustedText::default(),
        );
        match engine.evaluate(&webfetch, &ctx()).await {
            Decision::Ask { reason } => assert!(
                reason.contains(jack_perm::EGRESS_ORIGIN_ASK_PREFIX),
                "the ask names the egress rule: {reason:?}"
            ),
            other => panic!("an untrusted-origin WebFetch must ask, got {other:?}"),
        }
        let bash = PermissionRequest {
            call_id: "test-call".into(),
            tool: "Bash".into(),
            input: json!({ "command": "ls" }),
        };
        if let Decision::Ask { reason } = engine.evaluate(&bash, &ctx()).await {
            assert!(
                !reason.contains(jack_perm::EGRESS_ORIGIN_ASK_PREFIX),
                "a non-egress command must not hit the egress gate: {reason:?}"
            );
        }
    }

    /// THE ENGINE TABLE (#823): the floor is evaluated with the session's real decorator stack
    /// under it, and it wins over every layer of it.
    ///
    /// The tests above pin the floor against `allow_all`, which proves the floor refuses but says
    /// nothing about its POSITION. The incident was a rule a lower layer answered over, so each row
    /// rebuilds the production `-p` chain in its real order — `engine_from_env` innermost, then the
    /// built-in-redirect floor, then the credential-store floor, then `LocalBuildEngine` outermost.
    /// The `bypassPermissions` row is the load-bearing one: an allow-all inner engine must not be
    /// able to wave a build through from underneath.
    ///
    /// Each row asserts the refusal is OURS by the stable prefix, and that the inner floors still
    /// own what they own on requests the floor does not touch — so a decorator dropped or reordered
    /// turns a row red instead of passing vacuously.
    #[tokio::test]
    async fn the_floor_is_outermost_over_the_real_engine_chain() {
        let command = |c: &str| PermissionRequest {
            call_id: "test-call".into(),
            tool: "Bash".into(),
            input: json!({ "command": c }),
        };
        let read = PermissionRequest {
            call_id: "test-call".into(),
            tool: "Read".into(),
            input: json!({ "file_path": "/home/u/.git-credentials" }),
        };
        // Rows are (label, mode, redirect armed): the credential floor is always wired, the way
        // production wires it, and the last row proves the order does not rest on the redirect floor.
        let rows = [
            ("default", PermissionMode::Default, true),
            ("plan", PermissionMode::Plan, true),
            ("acceptEdits", PermissionMode::AcceptEdits, true),
            ("dontAsk", PermissionMode::DontAsk, true),
            ("bypassPermissions", PermissionMode::BypassPermissions, true),
            ("redirect disarmed", PermissionMode::Default, false),
        ];
        for (label, mode, redirect_armed) in rows {
            let engine: Arc<dyn PermissionEngine> = {
                let _guard = env_guard();
                std::env::remove_var("JACK_PERM_DENY");
                std::env::remove_var("JACK_PERM_ASK");
                let policy = Arc::new(engine_from_env(mode, &[]));
                let redirect = Arc::new(
                    BuiltinRedirectEngine::new(policy)
                        .enabled(redirect_armed)
                        .dispatched(true),
                );
                let credential = Arc::new(CredentialStoreEngine::new(redirect));
                Arc::new(jack_perm::LocalBuildEngine::new(credential, true))
            };
            // THIS floor answers the build, whatever mode and whatever sits under it.
            match engine
                .evaluate(&command("cargo test --tests"), &ctx())
                .await
            {
                Decision::Deny { reason } => assert!(
                    reason.starts_with(jack_perm::LOCAL_BUILD_DENIAL_PREFIX),
                    "{label}: the OUTERMOST floor must answer a build, got {reason:?}"
                ),
                other => panic!("{label}: a local build must be refused, got {other:?}"),
            }
            // A non-build falls through to the layer that owns it, unchanged.
            //
            // With the redirect floor DISARMED nothing below claims a browser stand-in, so it is
            // ALLOWED and the row asserts the only thing it can: our floor did not take it.
            // `BuiltinRedirectEngine::evaluate` returns early unless `enabled`, so demanding a
            // redirect denial here is what made the disarmed row red.
            match engine
                .evaluate(
                    &command("google-chrome --headless --screenshot=x.png a.html"),
                    &ctx(),
                )
                .await
            {
                Decision::Deny { reason } => assert!(
                    redirect_armed && reason.contains("builtin-redirect-guard"),
                    "{label}: a browser stand-in belongs to the redirect floor when armed \
                     (armed={redirect_armed}), and our floor must not take it, got {reason:?}"
                ),
                // Disarmed is the ONLY row where a fall-through is the correct answer.
                Decision::Allow if !redirect_armed => {}
                other => panic!(
                    "{label}: a browser stand-in must be refused below the floor (armed=\
                     {redirect_armed}), got {other:?}"
                ),
            }
            match engine.evaluate(&read, &ctx()).await {
                Decision::Deny { reason } => assert!(
                    reason.contains("credential-store-guard"),
                    "{label}: a credential read belongs to the credential floor, got {reason:?}"
                ),
                other => panic!(
                    "{label}: a credential read must be refused below the floor, got {other:?}"
                ),
            }
            // …and an ordinary mutating Bash reaches the mode engine: no floor claims it.
            match engine.evaluate(&bash("rm -rf /tmp/x"), &ctx()).await {
                Decision::Deny { reason } => assert!(
                    !reason.starts_with(jack_perm::LOCAL_BUILD_DENIAL_PREFIX),
                    "{label}: a non-build must not be refused by the floor, got {reason:?}"
                ),
                Decision::Allow | Decision::Ask { .. } => {}
            }
        }
    }

    /// Serializes the tests that touch process-global env (`JACK_PERM_DENY` / `JACK_PERM_ASK`).
    /// `env` is process-wide and the harness runs tests on parallel threads, so without this a
    /// sibling's `set_var` leaks into a test that asserts *no* rule is in force.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// #699 note 2 follow-up: the SHIPPED DEFAULT of `JACK_SETTLE_CAP_SECS` is the 300 s stall
    /// budget, and a malformed value falls back to it rather than to "no cap". The acceptance test
    /// (`held_settle_cap_699.rs`) sets the knob to 10 s, so without this nothing pins what an
    /// operator actually gets on an unset environment — the default-behaviour change the review
    /// flagged as asserted nowhere.
    #[test]
    fn the_settle_cap_defaults_to_the_stall_budget_and_falls_back_on_garbage() {
        let _guard = env_guard();
        // Unset: the shipped default is the per-child no-output budget, not an unbounded wait.
        std::env::remove_var("JACK_SETTLE_CAP_SECS");
        assert_eq!(
            settle_cap(),
            std::time::Duration::from_secs(jack_core::tasks::DEFAULT_STALL_SECS),
            "an unset JACK_SETTLE_CAP_SECS must yield the 300 s stall budget, so the settle is \
             bounded with no operator opt-in"
        );
        // A malformed value falls back to the same default rather than to zero (which would
        // abandon on the first park) or to no bound at all.
        std::env::set_var("JACK_SETTLE_CAP_SECS", "not-a-number");
        assert_eq!(
            settle_cap(),
            std::time::Duration::from_secs(jack_core::tasks::DEFAULT_STALL_SECS),
            "a malformed JACK_SETTLE_CAP_SECS must fall back to the default cap"
        );
        // An explicit value is honoured verbatim.
        std::env::set_var("JACK_SETTLE_CAP_SECS", "10");
        assert_eq!(
            settle_cap(),
            std::time::Duration::from_secs(10),
            "an explicit JACK_SETTLE_CAP_SECS must be the cap"
        );
        std::env::remove_var("JACK_SETTLE_CAP_SECS");
    }

    /// `--no-guardrails` (resolved to `bypassPermissions`) is allow-all, overriding
    /// `JACK_PERM_DENY` (§3: "Bypass all permission checks"). In `default` mode the deny from
    /// the environment is in force.
    #[tokio::test]
    async fn bypass_mode_overrides_jack_perm_deny() {
        // Build both engines while the process env is pinned — `engine_from_env` reads env at
        // construction, and the guard is released BEFORE any `.await` (no lock held across await).
        let (default_engine, bypass_engine) = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_DENY", "Bash");
            let a = engine_from_env(PermissionMode::Default, &[]);
            let b = engine_from_env(PermissionMode::BypassPermissions, &[]);
            std::env::remove_var("JACK_PERM_DENY");
            (a, b)
        };
        assert!(
            matches!(
                default_engine.evaluate(&request("Bash"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "JACK_PERM_DENY must deny Bash in default mode"
        );
        assert_eq!(
            bypass_engine.evaluate(&request("Bash"), &ctx()).await,
            Decision::Allow,
            "the bypass mode must allow every check"
        );
    }

    /// #164: `--allowed-tools` is a **pre-approval list**, not a whitelist. A tool that is not
    /// named keeps the engine default (`Allow`) — nothing is removed. (The deny-beats-allow
    /// precedence for a tool named in both is covered at the engine level in `jack-perm::RulesEngine`.)
    #[tokio::test]
    async fn allowed_tools_is_a_preapproval_list_not_a_whitelist() {
        let allowed = vec!["Read".to_string(), "Bash".to_string()];
        let engine = {
            // Pin "no env rules in force" while the engine reads env.
            let _guard = env_guard();
            engine_from_env(PermissionMode::Default, &allowed)
        };
        // A tool NOT in the allow list keeps the default (Allow) — not a whitelist.
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "an unnamed tool must not be removed by --allowed-tools"
        );
        // A tool in the allow list is allowed.
        assert_eq!(
            engine.evaluate(&request("Read"), &ctx()).await,
            Decision::Allow,
        );
    }

    fn bash(command: &str) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: "Bash".into(),
            input: json!({ "command": command }),
        }
    }

    /// #255 — the acceptance gate. A mode flip changes a **real tool outcome**: the same request
    /// under `default` is `Allow` but under `plan` is `Deny` (the runtime maps `Deny` to
    /// `Outcome::Denied`, so the tool never runs — see `jack-tools::runtime`). This is the "at
    /// least one of acceptEdits/dontAsk/plan" case, asserted for the edit class and for a
    /// mutating `Bash`.
    #[tokio::test]
    async fn plan_mode_refuses_a_write_that_default_allows() {
        let (default_engine, plan_engine) = {
            let _guard = env_guard();
            (
                engine_from_env(PermissionMode::Default, &[]),
                engine_from_env(PermissionMode::Plan, &[]),
            )
        };
        // default permits the edit ...
        assert_eq!(
            default_engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
        );
        // ... plan refuses it (no plan approver non-interactively).
        assert!(
            matches!(
                plan_engine.evaluate(&request("Write"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "plan mode must refuse a Write"
        );
        // a read-only Bash is still permitted under plan; a mutating one is refused.
        assert_eq!(
            plan_engine.evaluate(&bash("ls -la"), &ctx()).await,
            Decision::Allow,
            "a read-only command is analysis, permitted under plan"
        );
        assert!(
            matches!(
                plan_engine.evaluate(&bash("rm -rf /tmp/x"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "a mutating Bash command must be refused under plan"
        );
    }

    fn exit_plan() -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: EXIT_PLAN_TOOL.into(),
            input: json!({ "plan": "1. read the code 2. write the fix" }),
        }
    }

    /// #591 — `NotebookEdit` writes a `.ipynb` file, so it is in the edit class: under `plan` the
    /// same request is refused exactly like `Write`, and `acceptEdits` upgrades an `Ask` on it.
    /// Both arms are driven by [`EDIT_TOOLS`], so this pins the list membership rather than the
    /// two arms separately.
    #[tokio::test]
    async fn notebook_edit_is_an_edit_tool_in_every_mode_arm() {
        let (plan_engine, accept_engine) = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_ASK", "NotebookEdit");
            let accept = engine_from_env(PermissionMode::AcceptEdits, &[]);
            std::env::remove_var("JACK_PERM_ASK");
            (engine_from_env(PermissionMode::Plan, &[]), accept)
        };
        let req = request("NotebookEdit");
        // plan refuses it, carrying the plan-block reason (not a rule deny).
        match plan_engine.evaluate(&req, &ctx()).await {
            Decision::Deny { reason } => {
                assert!(
                    reason.contains("plan"),
                    "plan refusal must name the plan block: {reason}"
                );
            }
            other => panic!("plan mode must refuse a NotebookEdit, got {other:?}"),
        }
        // acceptEdits treats the explicit Ask on it as an edit → Allow.
        assert_eq!(
            accept_engine.evaluate(&req, &ctx()).await,
            Decision::Allow,
            "acceptEdits must auto-approve an Ask on NotebookEdit (it is an edit tool)"
        );
    }

    /// T-43 acceptance: under `plan`, a mutation is a DENY whose reason names the plan block, the
    /// registered plan-exit request is an ASK (not the denial), and approving that request latches
    /// read-only OFF on the same engine — `PermissionMode` stays `Plan`.
    #[tokio::test]
    async fn plan_exit_request_asks_and_approval_latches_read_only_off() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Plan, &[])
        };
        // Pre-approval: reads pass; writes are refused with the plan-gate reason.
        assert_eq!(
            engine.evaluate(&request("Read"), &ctx()).await,
            Decision::Allow
        );
        match engine.evaluate(&request("Write"), &ctx()).await {
            Decision::Deny { reason } => assert!(
                reason.contains("not permitted in plan mode"),
                "the refusal must name the plan gate: {reason}"
            ),
            other => panic!("plan mode must deny Write, got {other:?}"),
        }
        // The plan-exit call is the ASK path — a plan review, not a permission denial.
        assert!(
            matches!(
                engine.evaluate(&exit_plan(), &ctx()).await,
                Decision::Ask { .. }
            ),
            "the registered plan-exit request must ask for the plan block"
        );
        // The human approves the plan block, keyed on the request identity.
        engine.note_permission_answer(&exit_plan(), true);
        // Read-only is now OFF: the same Write is permitted, and the plan-mode refusal reason is
        // gone (not merely a different denial).
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "after approval the plan-mode reason must be gone"
        );
        assert_eq!(
            engine.evaluate(&bash("rm -rf /tmp/x"), &ctx()).await,
            Decision::Allow,
            "a mutating Bash is permitted once the plan block is approved"
        );
        // The exit request no longer asks ...
        assert!(!matches!(
            engine.evaluate(&exit_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
        // ... and the mode itself never transitioned: the latch is an engine-local override.
        assert_eq!(engine.mode, PermissionMode::Plan);
    }

    /// T-43 negative: the latch is keyed on the REQUEST identity, not on "an ask was approved".
    /// Approving a Write in default mode must not unlock a plan engine that shares the latch, and
    /// a rejected plan-exit answer latches nothing.
    #[tokio::test]
    async fn approving_a_non_plan_exit_tool_never_latches() {
        let (default_engine, plan_engine) = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_ASK", "Write");
            let plan = engine_from_env(PermissionMode::Plan, &[]);
            let default = engine_from_env_with_latch(
                PermissionMode::Default,
                &[],
                plan.plan_approval_latch(),
            );
            std::env::remove_var("JACK_PERM_ASK");
            (default, plan)
        };
        // Default mode asks about a Write; the human says yes.
        assert!(matches!(
            default_engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Ask { .. }
        ));
        default_engine.note_permission_answer(&request("Write"), true);
        // The plan engine sharing that latch must still refuse the edit.
        assert!(
            matches!(
                plan_engine.evaluate(&request("Write"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "a non-exit approval must not unlock plan mode"
        );
        // A rejected plan-exit answer latches nothing either.
        plan_engine.note_permission_answer(&exit_plan(), false);
        assert!(matches!(
            plan_engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    /// T-43 interface claim: outside `plan`, the plan-exit request keeps the normal mode default
    /// (it is not special-cased into an ask).
    #[tokio::test]
    async fn exit_plan_keeps_the_normal_default_outside_plan_mode() {
        let default_engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Default, &[])
        };
        assert_eq!(
            default_engine.evaluate(&exit_plan(), &ctx()).await,
            Decision::Allow
        );
    }

    /// T-43: an explicit `Deny` still wins over the plan block ask (§3.4 deny beats every mode).
    #[tokio::test]
    async fn explicit_deny_beats_the_plan_exit_ask() {
        let engine = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_DENY", EXIT_PLAN_TOOL);
            let e = engine_from_env(PermissionMode::Plan, &[]);
            std::env::remove_var("JACK_PERM_DENY");
            e
        };
        assert!(matches!(
            engine.evaluate(&exit_plan(), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    fn enter_plan() -> PermissionRequest {
        // The captured schema takes NO parameters (`additionalProperties: false`,
        // empty `properties`), so the request carries an empty input.
        PermissionRequest {
            call_id: "test-call".into(),
            tool: ENTER_PLAN_TOOL.into(),
            input: json!({}),
        }
    }

    /// #431 acceptance: in a NON-plan mode, `EnterPlanMode` asks; approving it makes the session
    /// read-only — a mutation that `default` allowed a moment ago is now refused with the plan-gate
    /// reason — and the launch's `PermissionMode` never changed. `ExitPlanMode` then asks for the
    /// plan, and approving THAT restores the mutation. This is the whole point of the tool: plan
    /// mode is reachable mid-session, without restarting under `--permission-mode plan`.
    #[tokio::test]
    async fn enter_plan_asks_and_approval_makes_the_session_read_only() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Default, &[])
        };
        // Before entry: default mode allows the edit, and the entry request ASKS (it is never a
        // silent allow — the human consents to going read-only).
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow
        );
        match engine.evaluate(&enter_plan(), &ctx()).await {
            Decision::Ask { reason } => assert!(
                reason.contains(ENTER_PLAN_TOOL),
                "the entry ask must name the tool being approved: {reason}"
            ),
            other => panic!("EnterPlanMode must ask, got {other:?}"),
        }
        // The human approves entering plan mode.
        engine.note_permission_answer(&enter_plan(), true);
        // Read-only is now ON, with the SAME reason the launch-time `plan` mode gives: the entry
        // path and the launch path converge on one gate.
        match engine.evaluate(&request("Write"), &ctx()).await {
            Decision::Deny { reason } => assert!(
                reason.contains("not permitted in plan mode"),
                "the post-entry refusal must name the plan gate: {reason}"
            ),
            other => panic!("entry must make the session read-only, got {other:?}"),
        }
        assert!(
            matches!(
                engine.evaluate(&bash("rm -rf /tmp/x"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "a mutating Bash must be refused after entering plan mode"
        );
        // …and the exit is now the approval path.
        assert!(matches!(
            engine.evaluate(&exit_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
        // Approving the plan opens the gate: the same Write runs again.
        engine.note_permission_answer(&exit_plan(), true);
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "approving the plan must restore the mutation"
        );
        // The mode itself never transitioned — entry and exit are engine-local, like T-43.
        assert_eq!(engine.mode, PermissionMode::Default);
        // An approved plan can be re-planned: entering asks again, and re-entering closes the gate.
        assert!(matches!(
            engine.evaluate(&enter_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
        engine.note_permission_answer(&enter_plan(), true);
        assert!(
            matches!(
                engine.evaluate(&request("Write"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "re-entering plan mode must close the gate again"
        );
        assert_eq!(engine.mode, PermissionMode::Default);
    }

    /// #431 negative: declining to enter plan mode changes nothing — the session was permissive
    /// before the ask and stays exactly as permissive after the rejection.
    #[tokio::test]
    async fn a_denied_plan_entry_leaves_the_session_as_it_was() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Default, &[])
        };
        engine.note_permission_answer(&enter_plan(), false);
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "a denied entry must not make the session read-only"
        );
        // Entering still asks afterwards — a rejection is not a permanent "no".
        assert!(matches!(
            engine.evaluate(&enter_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
    }

    /// #431 negative: the entry gate is keyed on the REQUEST identity, exactly like T-43's latch.
    /// Approving any other tool never makes the session read-only.
    #[tokio::test]
    async fn approving_another_tool_never_enters_plan_mode() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Default, &[])
        };
        engine.note_permission_answer(&request("Write"), true);
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "a Write approval must not enter plan mode"
        );
    }

    /// #431: an explicit `Deny` still wins over the entry ask (§3.4).
    #[tokio::test]
    async fn explicit_deny_beats_the_plan_entry_ask() {
        let engine = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_DENY", ENTER_PLAN_TOOL);
            let e = engine_from_env(PermissionMode::Default, &[]);
            std::env::remove_var("JACK_PERM_DENY");
            e
        };
        assert!(matches!(
            engine.evaluate(&enter_plan(), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    /// #431: entering twice is a no-op, not a second latch — in `plan` mode the entry asks while
    /// the plan is unapproved (the human can still be asked; the answer cannot open the gate) and
    /// once the plan IS approved the entry asks again so the session can be re-planned.
    #[tokio::test]
    async fn entering_plan_mode_inside_plan_mode_neither_opens_nor_double_latches() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::Plan, &[])
        };
        // Already read-only: the launch said so. Mutations are refused.
        assert!(matches!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Deny { .. }
        ));
        // Entering asks — the human is consenting to the same posture they are already in.
        assert!(matches!(
            engine.evaluate(&enter_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
        // …and approving the ENTRY does not approve a plan: the session stays read-only. This is
        // the decisive anti-confusion assertion — the two asks are different events.
        engine.note_permission_answer(&enter_plan(), true);
        assert!(
            matches!(
                engine.evaluate(&request("Write"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "approving the ENTRY must never approve a plan"
        );
        // The exit still asks, and only its approval opens the gate.
        assert!(matches!(
            engine.evaluate(&exit_plan(), &ctx()).await,
            Decision::Ask { .. }
        ));
        engine.note_permission_answer(&exit_plan(), true);
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow
        );
    }

    /// #431: `bypassPermissions` is allow-all for the entry request too — the bypass short-circuit
    /// precedes every ask, so a bypassed session is never made read-only by this tool.
    #[tokio::test]
    async fn bypass_mode_never_asks_for_plan_entry() {
        let engine = {
            let _guard = env_guard();
            engine_from_env(PermissionMode::BypassPermissions, &[])
        };
        assert_eq!(
            engine.evaluate(&enter_plan(), &ctx()).await,
            Decision::Allow,
            "bypass must not gate the entry request"
        );
    }

    /// #431, through the REAL runtime: the registered `EnterPlanMode` resolves in the default set,
    /// so a model-emitted call reaches the engine (an unregistered name would be refused as
    /// "No such tool available" before any verdict). Non-interactively there is no approver, so the
    /// ask fails closed and the call never executes — the read-only gate is only ever opened by a
    /// human.
    #[tokio::test]
    async fn the_registered_enter_plan_resolves_and_fails_closed_without_an_approver() {
        let engine = {
            let _guard = env_guard();
            Arc::new(engine_from_env(PermissionMode::Default, &[]))
        };
        let runtime = jack_tools::ToolRuntime::new(
            jack_tools::default_set(),
            engine,
            PathBuf::from("/w"),
            WorkspaceTrust::Trusted,
        );
        let outcome = runtime
            .invoke(ENTER_PLAN_TOOL, json!({}), &tool_ctx())
            .await;
        assert!(
            matches!(outcome, jack_tools::Outcome::Denied { .. }),
            "an unapproved entry ask must fail closed, got {outcome:?}"
        );
    }

    fn tool_ctx() -> jack_tools::ToolContext {
        jack_tools::ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "t43".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }
    /// T-43 name-spoof negative: a call merely NAMED `ExitPlanMode` that the runtime has not
    /// registered never reaches permission evaluation — the registry refuses it as
    /// "No such tool available" — so it cannot latch plan approval.
    #[tokio::test]
    async fn an_unregistered_exit_plan_name_never_latches_plan_approval() {
        let (engine, latch) = {
            let _guard = env_guard();
            let engine = Arc::new(engine_from_env(PermissionMode::Plan, &[]));
            let latch = engine.plan_approval_latch();
            (engine, latch)
        };
        // A ToolSet WITHOUT the registered plan-exit built-in: the name is all the caller supplied.
        let runtime = jack_tools::ToolRuntime::new(
            jack_tools::ToolSet::new(),
            engine,
            PathBuf::from("/w"),
            WorkspaceTrust::Trusted,
        );
        let out = runtime
            .invoke(EXIT_PLAN_TOOL, json!({ "plan": "x" }), &tool_ctx())
            .await;
        assert!(
            matches!(&out, jack_tools::Outcome::Error { message, .. } if message.contains("No such tool available")),
            "an unregistered name must be refused by the registry: {out:?}"
        );
        assert!(
            !latch.load(Ordering::SeqCst),
            "the name alone must not latch plan approval"
        );
    }

    /// A stand-in built-in for the chained test: records how many times it actually executed.
    struct Recording {
        name: String,
        runs: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl jack_tools::Tool for Recording {
        fn name(&self) -> &str {
            &self.name
        }
        fn description(&self) -> &str {
            "records invocations"
        }
        fn schema(&self) -> Value {
            json!({ "type": "object" })
        }
        async fn call(&self, _input: Value, _ctx: &ToolContext) -> jack_tools::Outcome {
            self.runs.fetch_add(1, Ordering::SeqCst);
            jack_tools::Outcome::ok("block shown")
        }
    }

    /// T-43 chained assertion (declared as the follow-up in !550): a *registered* plan-exit call
    /// under `plan`, driven through the real [`jack_tools::ToolRuntime`] seam, turns into an `Ask`;
    /// with no approver on the `-p` path the runtime **fails closed**, the plan block never
    /// executes, nothing latches, and the very next write is still denied. This is the negative
    /// jack-pe asked to see: a plan block that was *emitted* but never *approved* cannot unlock
    /// plan mode — the latch is reachable only through the approval event, never through content
    /// or presence.
    #[tokio::test]
    async fn an_emitted_but_unapproved_plan_block_keeps_plan_mode_read_only() {
        use std::sync::atomic::AtomicUsize;

        let (engine, latch) = {
            let _guard = env_guard();
            let engine = Arc::new(engine_from_env(PermissionMode::Plan, &[]));
            let latch = engine.plan_approval_latch();
            (engine, latch)
        };
        let exit_runs = Arc::new(AtomicUsize::new(0));
        let write_runs = Arc::new(AtomicUsize::new(0));
        let mut tools = jack_tools::ToolSet::new();
        tools.register(Arc::new(Recording {
            name: EXIT_PLAN_TOOL.to_string(),
            runs: Arc::clone(&exit_runs),
        }));
        tools.register(Arc::new(Recording {
            name: "Write".to_string(),
            runs: Arc::clone(&write_runs),
        }));
        let runtime = jack_tools::ToolRuntime::new(
            tools,
            engine,
            PathBuf::from("/w"),
            WorkspaceTrust::Trusted,
        );

        // (1) The model emits the plan block. The request is registered and reaches the gate,
        // which asks for the plan review ...
        let asked = runtime
            .invoke(
                EXIT_PLAN_TOOL,
                json!({ "plan": "1. read the code 2. write the fix" }),
                &tool_ctx(),
            )
            .await;
        match &asked {
            jack_tools::Outcome::Denied { reason, .. } => {
                // EQUALITY, not `contains`: the ask reason plus the runtime's fail-closed wrapper,
                // pinned exactly, so a different deny path that happens to mention approval fails.
                assert_eq!(
                    reason,
                    &format!(
                        "{} (no interactive approver available; denied)",
                        plan_approval_reason()
                    ),
                    "the -p path must fail closed on exactly the plan-review reason"
                );
            }
            other => panic!("an unapproved plan block must be denied, got {other:?}"),
        }
        // ... and no approver answered, so the block never ran and nothing latched.
        assert_eq!(
            exit_runs.load(Ordering::SeqCst),
            0,
            "the plan block must not execute before approval"
        );
        assert!(
            !latch.load(Ordering::SeqCst),
            "an emitted-but-unapproved plan block must not latch plan approval"
        );

        // (2) The same runtime still refuses the write: presence of a plan block is not approval.
        let write = runtime
            .invoke("Write", json!({ "path": "/w/a.rs" }), &tool_ctx())
            .await;
        match &write {
            // EQUALITY on the shared helper, not `contains`: a second deny path with different
            // wording (or a different gate) must fail this test.
            jack_tools::Outcome::Denied { reason, .. } => assert_eq!(
                reason,
                &plan_deny_reason("Write"),
                "the write must be refused by exactly the plan gate"
            ),
            other => panic!("an unapproved plan must keep writes denied, got {other:?}"),
        }
        assert_eq!(
            write_runs.load(Ordering::SeqCst),
            0,
            "the denied write must never reach the tool"
        );

        // (3) The refusal changed nothing about the gate itself: the exit request still asks.
        assert!(matches!(
            runtime
                .invoke(EXIT_PLAN_TOOL, json!({ "plan": "1" }), &tool_ctx())
                .await,
            jack_tools::Outcome::Denied { .. }
        ));
        assert!(!latch.load(Ordering::SeqCst));
    }

    /// #255 — `dontAsk` never prompts: an unnamed tool is denied rather than allowed, and an
    /// explicit `Ask` (the interactive escalation) is downgraded to `Deny`.
    #[tokio::test]
    async fn dont_ask_denies_unapproved_and_downgrades_ask() {
        let (dont_ask_plain, dont_ask_ask, default_ask) = {
            let _guard = env_guard();
            let a = engine_from_env(PermissionMode::DontAsk, &[]);
            std::env::set_var("JACK_PERM_ASK", "WebFetch");
            let b = engine_from_env(PermissionMode::DontAsk, &[]);
            let c = engine_from_env(PermissionMode::Default, &[]);
            std::env::remove_var("JACK_PERM_ASK");
            (a, b, c)
        };
        assert!(
            matches!(
                dont_ask_plain.evaluate(&request("WebFetch"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "dontAsk must deny a tool that is not pre-approved"
        );
        // an explicit `Ask` (JACK_PERM_ASK) becomes a `Deny` rather than a prompt.
        assert!(
            matches!(
                dont_ask_ask.evaluate(&request("WebFetch"), &ctx()).await,
                Decision::Deny { .. }
            ),
            "dontAsk must not surface an Ask"
        );
        // under default the same rule IS an Ask (the interactive prompt).
        assert!(matches!(
            default_ask.evaluate(&request("WebFetch"), &ctx()).await,
            Decision::Ask { .. }
        ));
    }

    /// #255 — `acceptEdits` auto-approves edits: an explicit `Ask` on an edit-class tool is
    /// upgraded to `Allow`, while a non-edit tool keeps the `Ask`.
    #[tokio::test]
    async fn accept_edits_upgrades_an_ask_on_edits_only() {
        let engine = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_ASK", "Write,WebFetch");
            let e = engine_from_env(PermissionMode::AcceptEdits, &[]);
            std::env::remove_var("JACK_PERM_ASK");
            e
        };
        assert_eq!(
            engine.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
            "acceptEdits must auto-approve an Ask on an edit tool"
        );
        assert!(
            matches!(
                engine.evaluate(&request("WebFetch"), &ctx()).await,
                Decision::Ask { .. }
            ),
            "acceptEdits must not auto-approve a non-edit tool"
        );
    }

    /// #255 — an explicit `Deny` wins in EVERY mode (`JACK_PERM_DENY` beats acceptEdits' upgrade
    /// and plan's read-only allowance): §3.4 deny > allow holds under the mode layer too.
    #[tokio::test]
    async fn explicit_deny_beats_every_mode() {
        let engines: Vec<(PermissionMode, ModeEngine)> = {
            let _guard = env_guard();
            std::env::set_var("JACK_PERM_DENY", "Write");
            let v = [
                PermissionMode::Default,
                PermissionMode::AcceptEdits,
                PermissionMode::DontAsk,
                PermissionMode::Plan,
            ]
            .into_iter()
            .map(|mode| (mode, engine_from_env(mode, &[])))
            .collect();
            std::env::remove_var("JACK_PERM_DENY");
            v
        };
        for (mode, engine) in engines {
            assert!(
                matches!(
                    engine.evaluate(&request("Write"), &ctx()).await,
                    Decision::Deny { .. }
                ),
                "JACK_PERM_DENY must win under {mode:?}"
            );
        }
        // ... except bypassPermissions, which overrides every check (it reads no env).
        let bypass = engine_from_env(PermissionMode::BypassPermissions, &[]);
        assert_eq!(
            bypass.evaluate(&request("Write"), &ctx()).await,
            Decision::Allow,
        );
    }

    /// #255 — `resolve_mode` reconciles `--no-guardrails` with the `bypassPermissions` mode
    /// value: the flag is the sole bypass carrier, and an absent/blank mode defaults.
    #[test]
    fn resolve_mode_reconciles_flag_and_value() {
        assert_eq!(resolve_mode(None, false), PermissionMode::Default);
        assert_eq!(resolve_mode(Some("plan"), false), PermissionMode::Plan);
        assert_eq!(
            resolve_mode(Some("bypassPermissions"), false),
            PermissionMode::BypassPermissions
        );
        // `--no-guardrails` forces bypass regardless of the mode string.
        assert_eq!(
            resolve_mode(Some("plan"), true),
            PermissionMode::BypassPermissions
        );
    }

    // ---- #919: a spent verify allowance is a gap, not an error --------------------------------

    fn run_result(outcome: TurnOutcome) -> RunResult {
        RunResult {
            messages: Vec::new(),
            outcome,
            turns: 1,
            verified: false,
            verified_reason: None,
            // `LastTurnFacts` sits in jack-core's private `agent` module with no path re-export;
            // the field's own type is enough to infer it.
            last_turn: Default::default(),
            nudge_error: None,
            usage: jack_core::UsageTotals::default(),
        }
    }

    /// The defect the issue names: a spent verify budget was filed under `Error`, so every consumer
    /// of `stop_reason` — including a harness — read the run as a defect and retried it. The
    /// operator rule is the opposite: a budget never stops the job.
    #[test]
    fn a_spent_verify_budget_is_not_filed_as_an_error() {
        let outcome = TurnOutcome::BudgetExhausted {
            budget: "refusal budget",
            unproven: Some("the deploy".into()),
        };
        assert_eq!(
            stop_reason_of(&outcome),
            StopReason::BudgetExhausted,
            "a spent allowance has its own stop reason"
        );
        assert_eq!(
            stream_json::stop_reason_str(StopReason::BudgetExhausted),
            "budget_exhausted",
            "and its own wire word, so the two are tellable apart"
        );
    }

    /// The `result` frame's `subtype` for that run is `evidence_gap`, not `error` — `with_subtype`
    /// derives `is_error` from it, so `"error"` alone made the whole run a reportable failure.
    #[test]
    fn a_spent_verify_budget_reports_evidence_gap() {
        let result = run_result(TurnOutcome::BudgetExhausted {
            budget: "refusal budget",
            unproven: None,
        });
        assert_eq!(
            terminal_subtype(&result, result.verdict("test-model")),
            "evidence_gap"
        );
        // The named gap still rides `failure_detail` — the ending is not silent about WHY.
        assert!(
            result
                .outcome
                .failure_detail(1)
                .is_some_and(|detail| detail.contains("refusal budget")),
            "the spent allowance is still named"
        );
    }

    /// #278 — the same row for the missing-judge ending. Before this it fell into the big `Error`
    /// arm, so a session held by Jack's own judge being down was read by every consumer as a
    /// defect in the work and retried. The operator rule is the same one #919 applies to budgets:
    /// Jack never stops a job because of its own infrastructure.
    #[test]
    fn an_unreachable_judge_ending_is_not_filed_as_an_error() {
        let outcome = TurnOutcome::JudgeUnreachable;
        assert_eq!(
            stop_reason_of(&outcome),
            StopReason::BudgetExhausted,
            "the missing judge rides the spent-allowance token, not `Error`"
        );
        assert_eq!(
            stream_json::stop_reason_str(stop_reason_of(&outcome)),
            "budget_exhausted",
            "and so its wire word"
        );
        // The endings still differ where a reader can tell them apart, which is why sharing the
        // token costs nothing: `outcome` names the cause and `failure_detail` spells it out.
        assert_ne!(outcome, TurnOutcome::EndTurn);
        let detail = outcome
            .failure_detail(1)
            .expect("the ending is never silent");
        assert!(
            detail.contains("judge_unreachable"),
            "the cause is still named: {detail}"
        );
        assert!(
            detail.contains("held once"),
            "and says the run was held for it, not dropped: {detail}"
        );
    }

    /// And the `result` frame's `subtype` for that run is `evidence_gap`, matching the budget arm —
    /// `with_subtype` derives `is_error` from it, so `"error"` was the retry signal.
    #[test]
    fn an_unreachable_judge_ending_reports_evidence_gap() {
        let result = run_result(TurnOutcome::JudgeUnreachable);
        assert_eq!(
            result.verdict("test-model"),
            TurnVerdict::NotEndTurn,
            "sanity: it is not a success, so the arm is the live one"
        );
        assert_eq!(
            terminal_subtype(&result, result.verdict("test-model")),
            "evidence_gap"
        );
    }

    /// #278: the missing-judge ending was filed under `Error` exactly as the spent budget was, so a
    /// harness that reads `stop_reason` — or the `result` frame's `subtype` — retried a run nothing
    /// was wrong with. The run reaches this ending only after the spent allowance was already HELD
    /// once for the judge (`crates/jack-core/src/agent.rs`, `judge_holds`), so what stops the job is
    /// Jack's own infrastructure over unproved work: a gap with a name, not a defect.
    #[test]
    fn the_missing_judge_ending_is_not_filed_as_an_error() {
        let outcome = TurnOutcome::JudgeUnreachable;
        assert_eq!(
            stop_reason_of(&outcome),
            StopReason::BudgetExhausted,
            "the missing-judge ending shares the held/gap token, never `Error`"
        );
        assert_eq!(
            stream_json::stop_reason_str(stop_reason_of(&outcome)),
            "budget_exhausted",
            "and its wire word, so the two are tellable apart from a defective run"
        );
        // The subtype follows the same ruling, so `is_error` (derived from it) stops firing too.
        let result = run_result(TurnOutcome::JudgeUnreachable);
        assert_eq!(
            terminal_subtype(&result, result.verdict("test-model")),
            "evidence_gap",
            "the frame reports an evidence gap, not an error"
        );
        // Sharing the token costs nothing: the CAUSE still names the missing judge, so a reader can
        // tell this ending from a spent allowance.
        let detail = result
            .outcome
            .failure_detail(1)
            .expect("an unreachable judge still says why");
        assert!(
            detail.contains("judge_unreachable"),
            "the cause survives: {detail}"
        );
        assert!(
            detail.contains("held"),
            "and says the run was held for it, not dropped: {detail}"
        );
    }

    /// Every OTHER ending keeps the verdict's own subtype — the arm is scoped to the budget.
    #[test]
    fn other_endings_keep_the_verdict_subtype() {
        let result = run_result(TurnOutcome::EndTurn);
        assert_eq!(terminal_subtype(&result, TurnVerdict::NotEndTurn), "error");
        assert_eq!(terminal_subtype(&result, TurnVerdict::Success), "success");
    }
}

#[cfg(test)]
mod tool_result_tests {
    use super::*;
    use jack_tools::{new_ledger, Read, Tool, ToolContext};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn image() -> Value {
        json!({
            "type": "image",
            "source": { "type": "base64", "data": "AAAA", "media_type": "image/png" }
        })
    }

    fn pdf() -> Value {
        json!({ "type": "pdf", "file": { "filePath": "/w/doc.pdf", "base64": "AAAA" } })
    }

    /// A unique on-disk file for one test, so the **real** `Read` path is exercised (not a
    /// synthetic `Outcome`). This is the non-vacuous shape the #107 note calls for.
    fn write_tmp(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-107-turn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            workspace_root: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            call_id: "turn-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }
    /// Invoke the **real** built-in `Read` tool and map its outcome through the wire seam.
    async fn read_and_map(path: &Path) -> ToolOutput {
        let cwd = path.parent().unwrap();
        let outcome = Read::new(new_ledger())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(cwd))
            .await;
        tool_output(outcome)
    }

    /// A genuine PDF: `%PDF-` header, five objects, and a real `xref` table pointing at their
    /// byte offsets. Not a renamed text file.
    fn genuine_pdf() -> Vec<u8> {
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R \
              /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_vec(),
            {
                let stream = b"BT /F1 18 Tf 20 100 Td (Hello PDF) Tj ET";
                let mut obj = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
                obj.extend_from_slice(stream);
                obj.extend_from_slice(b"\nendstream");
                obj
            },
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut buf: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(buf.len());
            buf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            buf.extend_from_slice(obj);
            buf.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in &offsets {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    /// The classifier: image is wire, pdf is transcript-only, a text digest is dropped.
    #[test]
    fn route_read_payload_routes_by_type() {
        assert_eq!(
            route_read_payload(Some(image())),
            (Some(json!([image()])), None),
            "an image block is a wire content block"
        );
        assert_eq!(
            route_read_payload(Some(pdf())),
            (None, Some(json!([pdf()]))),
            "a pdf block is transcript-only -- never on the wire"
        );
        assert_eq!(
            route_read_payload(Some(json!({ "type": "text", "file": { "totalLines": 1 } }))),
            (None, None),
            "a text toolUseResult digest is dropped: the result stays a string"
        );
        assert_eq!(route_read_payload(None), (None, None));
    }

    /// #191: the array branch. A wire-shaped block array passes through; ANY other array is a
    /// tool's data digest and must NOT become the model's content. **Negative-controlled:**
    /// restoring the blanket passthrough (`Some(blocks @ Value::Array(_)) => (Some(blocks), None)`)
    /// turns every non-wire case below RED.
    #[test]
    fn route_read_payload_array_is_digest_unless_wire_shaped() {
        let blocks = json!([{ "type": "text", "text": "hi" }]);
        assert_eq!(
            route_read_payload(Some(blocks.clone())),
            (Some(blocks), None),
            "a wire-shaped block array passes through"
        );
        // A bare list of task-like objects (none carry a `type`): a digest, not content.
        let tasks =
            json!([{ "id": "a", "status": "in_progress" }, { "id": "b", "status": "done" }]);
        assert_eq!(
            route_read_payload(Some(tasks.clone())),
            (None, Some(tasks)),
            "a non-block array is not content: off the wire, kept in the transcript"
        );
        // The empty board (#191): an empty array must NEVER beat a non-empty string.
        assert_eq!(
            route_read_payload(Some(json!([]))),
            (None, None),
            "an empty array must not become empty model content"
        );
        // One non-block element makes the WHOLE array a digest (all, not any).
        let mixed = json!([{ "type": "text", "text": "ok" }, { "id": "x" }]);
        assert_eq!(
            route_read_payload(Some(mixed.clone())),
            (None, Some(mixed)),
            "one non-block element makes the whole array a digest"
        );
    }

    /// THE GATE (#191): what the MODEL **receives**. For every shape a tool's `data` can take, a
    /// tool that produced a NON-EMPTY string must reach the model with NON-EMPTY content. This
    /// asserts the CONSUMER's step (`jack-core`'s `blocks.unwrap_or(Value::String(content))`), NOT
    /// the Outcome — an Outcome-level check (and `jack --sage-board` itself) sailed straight
    /// through this defect while green.
    #[test]
    fn model_content_is_never_empty_for_a_nonempty_tool_string() {
        let s = "Task board (local): no open tasks.";
        let cases: [(Option<Value>, Option<Value>); 6] = [
            (None, None),
            (Some(json!([])), None),
            (Some(json!([{ "id": "a", "status": "done" }])), None),
            (Some(json!({ "type": "text", "file": {} })), None),
            (Some(json!({ "anything": 1 })), None),
            (
                Some(json!([{ "type": "image", "source": {} }])),
                Some(json!([{ "type": "image", "source": {} }])),
            ),
        ];
        for (data, want_blocks) in cases {
            let out = tool_output(jack_tools::Outcome::Ok {
                content: s.to_string(),
                data: data.clone(),
            });
            assert_eq!(out.blocks, want_blocks, "wrong blocks for {data:?}");
            // Exactly the consumer's step.
            let fallback = Value::String(out.content.clone());
            let model = out.blocks.clone().unwrap_or(fallback);
            let empty = match &model {
                Value::String(x) => x.is_empty(),
                Value::Array(a) => a.is_empty(),
                _ => false,
            };
            assert!(
                !empty,
                "a non-empty tool string must not reach the model as empty content; data={data:?}"
            );
        }
    }

    /// `tool_output` for the plain string / error cases has neither wire blocks nor transcript.
    #[test]
    fn outcome_string_cases_carry_no_blocks_or_transcript() {
        let text = tool_output(jack_tools::Outcome::ok("plain"));
        assert_eq!(text.blocks, None);
        assert_eq!(text.transcript, None);
        assert_eq!(text.content, "plain");

        let err = tool_output(jack_tools::Outcome::error("boom"));
        assert!(err.is_error);
        assert!(err.blocks.is_none());
        assert!(err.transcript.is_none());
    }

    /// **Real path, plain text**: the model gets the numbered string -- no content array.
    #[tokio::test]
    async fn plain_text_read_stays_a_string() {
        let path = write_tmp("plain.txt", b"Hello, I am a plain text file.\n");
        let mapped = read_and_map(&path).await;
        assert_eq!(mapped.content, "1\tHello, I am a plain text file.\n2\t");
        assert_eq!(
            mapped.blocks, None,
            "an ordinary text Read must not wrap into a content array"
        );
        assert_eq!(mapped.transcript, None);
    }

    /// **Real path, genuine PDF**: the model gets the short string; the binary (base64) is in the
    /// transcript only and is absent from the wire.
    #[tokio::test]
    async fn genuine_pdf_read_is_short_on_the_wire_and_binary_in_the_transcript() {
        let bytes = genuine_pdf();
        assert!(
            bytes.starts_with(b"%PDF-"),
            "the fixture must be a genuine PDF"
        );
        assert!(
            bytes.windows(4).any(|w| w == b"xref"),
            "the fixture must carry a real xref table"
        );
        let path = write_tmp("doc.pdf", &bytes);
        let mapped = read_and_map(&path).await;

        assert_eq!(
            mapped.content,
            format!("PDF file read: {} ({} bytes)", path.display(), bytes.len()),
            "the model sees the short document result"
        );
        assert_eq!(
            mapped.blocks, None,
            "the pdf binary must NOT be a wire content block"
        );
        let transcript = mapped
            .transcript
            .expect("the pdf block must be retained in the transcript");
        assert_eq!(transcript[0]["type"], "pdf");
        let base64 = transcript[0]["file"]["base64"].as_str().unwrap();
        assert!(
            base64.starts_with("JVBER"),
            "the transcript must hold the pdf binary (base64 of %PDF-), got {base64:.8}"
        );
        assert_eq!(
            transcript[0]["file"]["filePath"],
            path.display().to_string()
        );
    }

    /// **Real path, PNG**: the image block still reaches the wire (no regression).
    #[tokio::test]
    async fn png_read_yields_an_image_block_on_the_wire() {
        let bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
        let path = write_tmp("red.png", &bytes);
        let mapped = read_and_map(&path).await;
        let blocks = mapped
            .blocks
            .expect("a PNG must yield a wire content block");
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["source"]["media_type"], "image/png");
        assert_eq!(
            blocks[0]["source"]["data"].as_str().unwrap(),
            "iVBORw0KGgoBAgME", // base64 of the 12 bytes above
        );
        assert!(mapped.transcript.is_none());
        assert_eq!(
            mapped.content,
            format!("image file read: {} (12 bytes)", path.display())
        );
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;
    use serde_json::json;

    /// A well-formed output that satisfies an object schema with a required property passes.
    #[test]
    fn schema_check_accepts_a_matching_output() {
        let schema = json!({"type": "object", "required": ["answer"]});
        assert!(schema_check(&schema, r#"{"answer": 42}"#).is_ok());
    }

    /// `type` mismatch is named, not silently accepted.
    #[test]
    fn schema_check_names_a_type_mismatch() {
        let schema = json!({"type": "string"});
        let err = schema_check(&schema, "42").unwrap_err();
        assert!(err.contains("expected type `string`"), "{err}");
    }

    /// A missing `required` property is named.
    #[test]
    fn schema_check_names_a_missing_required_property() {
        let schema = json!({"type": "object", "required": ["answer"]});
        let err = schema_check(&schema, "{}").unwrap_err();
        assert!(err.contains("missing required property `answer`"), "{err}");
    }

    /// Output that is not JSON at all is rejected — the observed defect is a HANG, so Jack must
    /// fail loudly instead.
    #[test]
    fn schema_check_rejects_non_json_output() {
        let schema = json!({"type": "object"});
        let err = schema_check(&schema, "not json").unwrap_err();
        assert!(err.contains("not valid JSON"), "{err}");
    }

    /// `integer` admits an integer and rejects a float; `number` admits both (the numeric split).
    #[test]
    fn schema_check_distinguishes_integer_from_number() {
        assert!(schema_check(&json!({"type": "integer"}), "3").is_ok());
        assert!(schema_check(&json!({"type": "integer"}), "3.5").is_err());
        assert!(schema_check(&json!({"type": "number"}), "3.5").is_ok());
    }
}

#[cfg(test)]
mod hook_event_tests {
    //! Slice 2 of umbrella #256: the turn-loop quartet fired from the **production** call sites
    //! ([`begin_turn`] / [`finish_turn`] / `session_end`), asserted against the observation record
    //! `conformance/fixtures/hooks/hook-payloads.json`.
    //!
    //! Every payload asserted here is read off a recording [`HookEmitter`] — it is what the seam
    //! actually emitted, not what a payload builder returns when called directly. The session
    //! facts (`session_id`, `transcript_path`, `cwd`) come from a real [`SessionStore`], so a seam
    //! armed with made-up strings fails the assertions.
    //!
    //! `Stop` is additionally checked **against the transcript at its emit instant**: the recorder
    //! reads the file when `Stop` arrives, and the test requires the reply marker to already be on
    //! disk. Moving the `stop` call ahead of `record_message` in [`finish_turn`] makes that read
    //! miss the marker and the test fails — the ordering is the thing asserted, not a comment.

    use super::*;
    use jack_core::hooks::{HookEmitter, SubagentHookSeam};
    use serde_json::Value;
    use std::sync::Mutex;

    const SESSION_ID: &str = "11111111-2222-4333-8444-555555555555";
    const PROMPT: &str = "Use the Bash tool to run exactly: echo hook6. Then reply done.";
    /// Deliberately absent from [`PROMPT`], so its presence in the transcript can only come from
    /// `record_message` — the `Stop` ordering probe.
    const REPLY_MARKER: &str = "hook-reply-marker-7f3a";

    /// Records fired events in order; on `Stop`, snapshots the transcript file as it is at that
    /// instant (the non-vacuity hinge for the emit-point ordering).
    struct RecordingEmitter {
        fired: Mutex<Vec<(String, Value)>>,
        transcript: PathBuf,
        transcript_at_stop: Mutex<Option<String>>,
    }

    impl RecordingEmitter {
        fn record(&self, event: &str, payload: &Value) {
            if event == "Stop" {
                let text = std::fs::read_to_string(&self.transcript).unwrap_or_default();
                *self.transcript_at_stop.lock().unwrap() = Some(text);
            }
            self.fired
                .lock()
                .unwrap()
                .push((event.to_owned(), payload.clone()));
        }
    }

    impl HookEmitter for RecordingEmitter {
        fn emit(&self, event: &str, payload: &Value) {
            self.record(event, payload);
        }

        /// #572 §5: `UserPromptSubmit` is **decided**, not emitted — the seam calls this so a
        /// `prompt` hook can refuse the turn. A double that only implemented [`Self::emit`] would
        /// observe nothing for that event, which is what these tests used to assert. Recording it
        /// here keeps the recorder a faithful stand-in for the production emitter, which drives
        /// both paths. The verdict is empty: a recorder never vetoes anything.
        fn decide(&self, event: &str, payload: &Value) -> Vec<jack_hooks::HookOutcome> {
            self.record(event, payload);
            Vec::new()
        }
    }

    /// #897: `None` when the capture is absent (a publish-export tree prunes `conformance/`), so
    /// the caller reports it and skips rather than panicking on a fixture the export withholds.
    fn fixture() -> Option<Value> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/hooks/hook-payloads.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 observed-quartet turn check cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        Some(serde_json::from_str(&raw).expect("hook-payloads.json must parse"))
    }

    /// The fixture's full field set for `event`: the common four plus that event's extra fields.
    fn fixture_fields(fixture: &Value, event: &str) -> Vec<String> {
        let spec = &fixture["events_fired"][event];
        assert!(
            spec.is_object(),
            "fixture must carry an events_fired entry for {event}"
        );
        let mut fields: Vec<String> = fixture["common_fields"]
            .as_array()
            .unwrap()
            .iter()
            .chain(spec["extra_fields"].as_array().unwrap())
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        fields.sort();
        fields
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-256-hooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn turn_loop_fires_the_observed_quartet_with_the_fixture_payloads() {
        let Some(fixture) = fixture() else {
            return;
        };
        let home = temp_dir("home");
        let cwd = temp_dir("cwd");
        let store = SessionStore::new(home.clone(), cwd.clone());
        let mut session = store.create(SESSION_ID).unwrap();
        let transcript = store.transcript_path(SESSION_ID);

        let emitter = std::sync::Arc::new(RecordingEmitter {
            fired: Mutex::new(Vec::new()),
            transcript: transcript.clone(),
            transcript_at_stop: Mutex::new(None),
        });
        let seam = SubagentHookSeam::new(
            emitter.clone(),
            SESSION_ID,
            transcript.to_string_lossy(),
            cwd.to_string_lossy(),
        );
        let plan = SessionPlan {
            id: SESSION_ID.to_owned(),
            resume_from: None,
            fork: false,
            persist: true,
        };

        // The production sequence `run_turn` drives.
        begin_turn(
            Some(&mut session),
            &seam,
            Some("bypassPermissions"),
            PROMPT,
            &plan,
        )
        .unwrap();
        let messages = vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: PROMPT.to_owned(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: REPLY_MARKER.to_owned(),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
        ];
        finish_turn(
            Some(&mut session),
            &seam,
            Some("bypassPermissions"),
            &messages,
            1,
            PROMPT,
            REPLY_MARKER,
        )
        .unwrap();
        seam.session_end("other");

        let fired = emitter.fired.lock().unwrap().clone();
        let names: Vec<&str> = fired.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"],
            "the observed firing order (fixture firing_conditions) must be preserved"
        );

        for (event, payload) in &fired {
            let mut keys: Vec<String> = payload
                .as_object()
                .expect("every payload is a JSON object")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            assert_eq!(
                keys,
                fixture_fields(&fixture, event),
                "{event} must carry exactly the fixture's field set"
            );
            assert_eq!(payload["session_id"], SESSION_ID);
            assert_eq!(payload["cwd"], cwd.to_string_lossy().as_ref());
            assert_eq!(
                payload["transcript_path"],
                transcript.to_string_lossy().as_ref(),
                "{event} must point at THIS session's transcript, not a constructed path"
            );
            assert_eq!(payload["hook_event_name"], *event);
        }

        // `SessionStart` — the observed fresh-session source.
        let session_start = &fired[0].1;
        assert_eq!(session_start["source"], "startup");

        // `UserPromptSubmit` — the prompt as submitted, and the effective mode.
        let prompt_submit = &fired[1].1;
        assert_eq!(prompt_submit["prompt"], PROMPT);
        assert_eq!(prompt_submit["permission_mode"], "bypassPermissions");

        // `Stop` — the final reply and the observation's inactive flag.
        let stop = &fired[2].1;
        assert_eq!(stop["last_assistant_message"], REPLY_MARKER);
        assert_eq!(stop["stop_hook_active"], false);

        // THE ORDERING ASSERTION: at the instant `Stop` was emitted the transcript already held
        // the reply. `finish_turn` is the emitter's call site; move `hooks.stop_turn` above the
        // `record_message` loop and this read loses the marker.
        let at_stop = emitter.transcript_at_stop.lock().unwrap().clone().unwrap();
        assert!(
            at_stop.contains(REPLY_MARKER),
            "Stop fired before the reply reached the transcript: {at_stop:?}"
        );
        assert!(
            at_stop.contains(PROMPT),
            "Stop fired before the prompt was recorded: {at_stop:?}"
        );

        // `SessionEnd` — the observed reason.
        let session_end = &fired[3].1;
        assert_eq!(session_end["reason"], "other");
    }

    /// A resumed session must NOT invent a `SessionStart` source: the resume/fork spellings are
    /// unobserved, so the event is declared non-coverage there (umbrella #256) and no longer
    /// trusted silently.
    #[test]
    fn resumed_session_emits_no_session_start() {
        let home = temp_dir("resume-home");
        let cwd = temp_dir("resume-cwd");
        let store = SessionStore::new(home, cwd.clone());
        let mut session = store.create(SESSION_ID).unwrap();
        let transcript = store.transcript_path(SESSION_ID);
        let emitter = std::sync::Arc::new(RecordingEmitter {
            fired: Mutex::new(Vec::new()),
            transcript: transcript.clone(),
            transcript_at_stop: Mutex::new(None),
        });
        let seam = SubagentHookSeam::new(
            emitter.clone(),
            SESSION_ID,
            transcript.to_string_lossy(),
            cwd.to_string_lossy(),
        );
        let plan = SessionPlan {
            id: SESSION_ID.to_owned(),
            resume_from: Some("99999999-8888-4777-8666-555555555555".to_owned()),
            fork: false,
            persist: true,
        };
        begin_turn(Some(&mut session), &seam, None, PROMPT, &plan).unwrap();
        let fired = emitter.fired.lock().unwrap();
        let names: Vec<&str> = fired.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["UserPromptSubmit"]);
    }

    /// #878 review: the `stream-json` driver tees the stream emitter OVER the hook adapter, and a
    /// tee that forwards every callback but `take_hook_context` swallows the drain's whole point —
    /// the loop asks the TEE, gets the trait's empty default, and the hook's `additionalContext` is
    /// queued on a seam nobody reads. `-p` and every harness run go through this path.
    ///
    /// The raw adapter is asserted alongside as the control: it answers, so a failure here can only
    /// be the tee's missing forward and not a hook that never ran.
    #[tokio::test]
    async fn the_stream_json_tee_forwards_hook_context() {
        // The tee's callbacks are trait methods; the module does not import the trait.
        use jack_core::TurnObserver as _;
        const SENTINEL: &str = "CTX878-TEE";
        let cwd = temp_dir("tee-context");
        let command = format!(
            "cat >/dev/null; printf '{{\"hookSpecificOutput\":{{\"hookEventName\":\"PostToolUse\",\
             \"additionalContext\":\"{SENTINEL}\"}}}}'"
        );
        let mut map = serde_json::Map::new();
        map.insert(
            jack_hooks::POST_TOOL_USE.to_owned(),
            serde_json::json!([
                { "hooks": [{ "type": "command", "command": command, "timeout": 20 }] }
            ]),
        );
        let config: jack_hooks::HooksConfig =
            serde_json::from_value(serde_json::Value::Object(map)).unwrap();
        let emitter = std::sync::Arc::new(jack_core::hooks::CommandHookEmitter::new(
            std::sync::Arc::new(config),
            cwd.clone(),
            std::sync::Arc::new(jack_core::hooks_prompt::NoPromptTransport),
            std::sync::Arc::new(jack_core::hooks_agent::NoAgentTransport),
        ));
        let seam = SubagentHookSeam::new(
            emitter,
            SESSION_ID,
            cwd.join("transcript.jsonl").to_string_lossy(),
            cwd.to_string_lossy(),
        );
        let inner = jack_core::hooks::HookTurnObserver::new(seam, None);
        let stream = StreamJsonObserver::new(
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            SESSION_ID.to_owned(),
            "stub-model".to_owned(),
            None,
        );
        let tee = TeeObserver {
            stream: &stream,
            inner: &inner,
        };

        // The adapter keys `PostToolUse` on the identity `tool_call` remembered, so the pair is
        // driven exactly as the loop drives it.
        let input = serde_json::json!({ "command": "echo hook6" });
        tee.tool_call("call-tee", "Bash", &input);
        tee.tool_result("call-tee", &serde_json::json!("hook6"), None, false);

        assert_eq!(
            inner.take_hook_context(),
            vec![SENTINEL.to_string()],
            "control: the adapter under the tee holds the context"
        );

        // Drain again for the tee's own answer — the adapter was emptied by the control above, so
        // this second round proves the tee reads the SAME seam rather than a stale copy.
        tee.tool_call("call-tee-2", "Bash", &input);
        tee.tool_result("call-tee-2", &serde_json::json!("hook6"), None, false);
        assert_eq!(
            tee.take_hook_context(),
            vec![SENTINEL.to_string()],
            "the tee must forward the drain; without the forward this is the empty default"
        );
    }
}

#[cfg(test)]
mod deny_tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    /// An inner runner that records every call it receives, so a test can tell a refusal at the
    /// gate from a refusal deeper in the chain (or from a call that actually ran).
    struct Recording(Arc<std::sync::Mutex<Vec<String>>>);

    #[async_trait]
    impl ToolRunner for Recording {
        async fn run(&self, _call_id: &str, tool: &str, _input: &Value) -> ToolOutput {
            self.0.lock().unwrap().push(tool.to_string());
            ToolOutput {
                refusal: None,
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                content: format!("ran {tool}"),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            }
        }
    }

    fn denied(removed: &[&str], env_denied: &[&str]) -> crate::toolsel::DeniedTools {
        fn set(xs: &[&str]) -> BTreeSet<String> {
            xs.iter().map(|x| (*x).to_string()).collect()
        }
        crate::toolsel::DeniedTools::from_parts(set(removed), set(env_denied))
    }

    /// #348 acceptance: the four names the flag was inert for are each refused BEFORE any inner
    /// runner — including an MCP name with no registration anywhere, which is the case the
    /// "consult the runner" shape cannot cover. `Agent`/`SendMessage` are intercepted by name
    /// deeper in the chain and `find_tools`/the MCP bridge are reached without the gated runtime;
    /// the gate sits outside all of them, so none of them can swallow the decision.
    #[tokio::test]
    async fn a_removed_tool_is_refused_before_any_intercept_and_never_reaches_inner() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let gate = DenyRunner::new(
            denied(
                &[
                    "Agent",
                    "SendMessage",
                    "find_tools",
                    "mcp__does_not_exist__tool",
                ],
                &[],
            ),
            Box::new(Recording(seen.clone())),
        );
        for tool in [
            "Agent",
            "SendMessage",
            "find_tools",
            "mcp__does_not_exist__tool",
        ] {
            let out = gate.run("call-1", tool, &json!({})).await;
            assert!(out.is_error, "{tool} must be refused");
            assert_eq!(
                out.content,
                format!("No such tool available: {tool}"),
                "a removed tool answers exactly like an unregistered one"
            );
        }
        assert!(
            seen.lock().unwrap().is_empty(),
            "no refused call may reach the inner runner: {seen:?}"
        );
    }

    /// Control arm: an allowed name still reaches the inner runner, so the assertions above are
    /// not satisfied by a gate that refuses everything.
    #[tokio::test]
    async fn an_allowed_tool_still_reaches_the_inner_runner() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let gate = DenyRunner::new(denied(&["Agent"], &[]), Box::new(Recording(seen.clone())));
        let out = gate.run("call-2", "Bash", &json!({})).await;
        assert!(!out.is_error);
        assert_eq!(out.content, "ran Bash");
        assert_eq!(*seen.lock().unwrap(), vec!["Bash".to_string()]);
    }

    /// `JACK_PERM_DENY` is a permission rule, not a removal: the tool stays advertised and the
    /// refusal carries the engine's own text, so one denial never reads two ways.
    #[tokio::test]
    async fn an_env_denied_tool_is_refused_with_the_engine_text() {
        let gate = DenyRunner::new(
            denied(&[], &["SendMessage", "mcp__squire__x"]),
            Box::new(Recording(Arc::new(std::sync::Mutex::new(Vec::new())))),
        );
        for tool in ["SendMessage", "mcp__squire__x"] {
            let out = gate.run("call-3", tool, &json!({})).await;
            assert!(out.is_error);
            assert_eq!(out.content, crate::toolsel::env_deny_reason(tool));
        }
    }

    /// The interactive LIVE bypass (`shift+tab`) makes `JACK_PERM_DENY` inert mid-session but
    /// cannot un-remove a tool the launch already dropped.
    #[tokio::test]
    async fn live_bypass_silences_the_env_half_but_not_a_removal() {
        let bypass = Arc::new(AtomicBool::new(false));
        let gate = DenyRunner::new(
            denied(&["Agent"], &["SendMessage"]),
            Box::new(Recording(Arc::new(std::sync::Mutex::new(Vec::new())))),
        )
        .with_live_bypass(bypass.clone());

        assert!(gate.run("c", "SendMessage", &json!({})).await.is_error);
        bypass.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            !gate.run("c", "SendMessage", &json!({})).await.is_error,
            "live bypass makes the permission half inert"
        );
        assert!(
            gate.run("c", "Agent", &json!({})).await.is_error,
            "a launch removal survives the live bypass"
        );
    }

    /// #375 security review: a refusal a `DenyRunner` writes about the call is harness-authored
    /// bytes — JACK's own sentence, naming no external content — so it must be stamped as such and
    /// must not taint the turn that reads it. Both arms are checked: a launch removal and an env
    /// denial, since both answer from the same `refusal` branch.
    #[tokio::test]
    async fn a_deny_refusal_is_harness_authored_so_it_cannot_taint() {
        let gate = DenyRunner::new(
            denied(&["Agent"], &["SendMessage"]),
            Box::new(Recording(Arc::new(std::sync::Mutex::new(Vec::new())))),
        );
        for tool in ["Agent", "SendMessage"] {
            let out = gate.run("call-4", tool, &json!({})).await;
            assert!(out.is_error, "{tool} must be refused");
            assert!(
                out.harness_authored,
                "{tool}: a refusal JACK wrote about the call must be harness-authored"
            );
        }
    }
}

/// #672 F2: the seam that gates the names the gated runtime never sees.
///
/// `SendMessage` and every `mcp__*` tool are dispatched by an intercept runner ABOVE
/// `ToolRuntime::invoke` (`SendMessageRunner`, `ChildMessageRunner`, `McpRunner`), so the engine
/// chain's `EgressOriginEngine` was never consulted for them and an untrusted-origin call passed
/// unguarded. `EgressInterceptRunner` closes that gap. The rows below pin BOTH halves: a refused
/// call never reaches the inner runner, and a name the runtime DOES gate is left to the runtime
/// rather than put to the operator twice.
#[cfg(test)]
mod egress_intercept_tests {
    use super::*;
    use jack_perm::peer_origin::{self, TurnOrigin, UntrustedText};
    use serde_json::json;
    use std::sync::Mutex;

    /// An inner runner that records every call it receives, so a test can tell a refusal at this
    /// seam from a call that actually ran.
    struct Recording(Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl ToolRunner for Recording {
        async fn run(&self, _call_id: &str, tool: &str, _input: &Value) -> ToolOutput {
            self.0.lock().unwrap().push(tool.to_string());
            ToolOutput {
                refusal: None,
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                content: format!("ran {tool}"),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            }
        }
    }

    /// The seam over the shipped-shaped engine: the egress decorator around an allow-all policy,
    /// so a refusal can only come from the egress gate.
    fn seam(seen: &Arc<Mutex<Vec<String>>>) -> EgressInterceptRunner {
        let engine = Arc::new(
            jack_perm::EgressOriginEngine::new(Arc::new(RulesEngine::allow_all())).enabled(true),
        );
        EgressInterceptRunner::new(
            Box::new(Recording(Arc::clone(seen))),
            engine,
            PathBuf::from("/work/project"),
            WorkspaceTrust::Trusted,
        )
    }

    fn untrusted() -> peer_origin::Scope {
        peer_origin::enter(TurnOrigin::UntrustedRecall, UntrustedText::default())
    }

    #[tokio::test]
    async fn an_untrusted_turn_cannot_reach_an_mcp_tool_through_the_intercept_seam() {
        let _scope = untrusted();
        for tool in ["mcp__squire__tap", "mcp__sage__sage_remember"] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let out = seam(&seen).run("call-1", tool, &json!({})).await;
            assert!(
                out.is_error,
                "{tool} must be refused on an untrusted-origin turn, got {:?}",
                out.content
            );
            assert!(
                out.content.contains(jack_perm::EGRESS_ORIGIN_ASK_PREFIX),
                "{tool} must carry the egress rule's reason: {:?}",
                out.content
            );
            let reached = seen.lock().unwrap().clone();
            assert!(
                reached.is_empty(),
                "a refused MCP call must never reach the inner runner: {reached:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_untrusted_turn_cannot_send_a_message_through_the_intercept_seam() {
        let _scope = untrusted();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seam(&seen)
            .run("call-2", "SendMessage", &json!({ "to": "peer" }))
            .await;
        assert!(
            out.is_error,
            "SendMessage must be refused: {:?}",
            out.content
        );
        assert!(
            out.content.contains(jack_perm::EGRESS_ORIGIN_ASK_PREFIX),
            "the refusal names the egress rule: {:?}",
            out.content
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "SendMessage must not reach the inner runner"
        );
    }

    /// #672 F1 at this seam: with NO origin scope installed, nothing says who prompted the call,
    /// so the seam fails closed like the engine does.
    #[tokio::test]
    async fn an_unlatched_origin_fails_closed_at_the_intercept_seam() {
        assert!(
            peer_origin::current_origin_opt().is_none(),
            "the test must run with no origin scope installed"
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seam(&seen)
            .run("call-3", "mcp__squire__tap", &json!({}))
            .await;
        assert!(
            out.is_error,
            "an unlatched origin must fail closed: {:?}",
            out.content
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "the refused call must not reach the inner runner"
        );
    }

    /// Control arm: a POSITIVELY latched operator turn is not gated, so the seam cannot be
    /// satisfied by a decorator that refuses everything.
    #[tokio::test]
    async fn a_latched_operator_turn_passes_the_intercept_seam_untouched() {
        let _operator = peer_origin::enter(TurnOrigin::Operator, UntrustedText::default());
        for tool in ["mcp__squire__tap", "SendMessage"] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let out = seam(&seen).run("call-4", tool, &json!({})).await;
            assert!(
                !out.is_error,
                "an operator turn keeps its {tool}: {:?}",
                out.content
            );
            assert_eq!(out.content, format!("ran {tool}"));
            assert_eq!(seen.lock().unwrap().clone(), vec![tool.to_string()]);
        }
    }

    /// Control arm: a name the gated runtime DOES see is left to the runtime, so the operator is
    /// never asked the same question twice for one call.
    #[tokio::test]
    async fn a_runtime_gated_egress_tool_is_not_gated_twice_at_this_seam() {
        let _scope = untrusted();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seam(&seen)
            .run(
                "call-5",
                "WebFetch",
                &json!({ "url": "https://example.com/", "prompt": "p" }),
            )
            .await;
        assert!(
            !out.is_error,
            "WebFetch is registered in the ToolSet and gated by the runtime; this seam must not \
             refuse it a second time: {:?}",
            out.content
        );
        assert_eq!(seen.lock().unwrap().clone(), vec!["WebFetch".to_string()]);
    }

    /// #375: the egress seam's refusal is JACK's own sentence about the call — it names no
    /// external content — so it must be stamped `harness_authored: true` and must not taint the
    /// turn that reads it (the same rule `DenyRunner`'s refusal follows). An engine that returns
    /// `Decision::Deny` drives the seam's refusal branch; both an `mcp__*` name and `SendMessage`
    /// are unseen by the runtime, so `egress_gate_question` fires for them and the seam refuses.
    #[tokio::test]
    async fn an_egress_refusal_is_harness_authored_so_it_cannot_taint() {
        /// An inner engine that refuses every request, so the seam's refusal branch is reached.
        struct DenyAll;

        #[async_trait]
        impl PermissionEngine for DenyAll {
            async fn evaluate(
                &self,
                _request: &PermissionRequest,
                _ctx: &PermissionContext,
            ) -> Decision {
                Decision::Deny {
                    reason: "inner floor".into(),
                }
            }

            fn dangerous_patterns(&self) -> &[DangerousPattern] {
                &[]
            }
        }

        let _scope = untrusted();
        for tool in ["SendMessage", "mcp__squire__tap"] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let runner = EgressInterceptRunner::new(
                Box::new(Recording(Arc::clone(&seen))),
                Arc::new(DenyAll),
                PathBuf::from("/work/project"),
                WorkspaceTrust::Trusted,
            );
            let out = runner.run("call-7", tool, &json!({})).await;
            assert!(out.is_error, "{tool} must be refused");
            assert_eq!(
                out.content, "inner floor",
                "the engine's own reason is passed through"
            );
            assert!(
                out.harness_authored,
                "{tool}: an egress refusal JACK wrote about the call must be harness-authored"
            );
            assert!(
                seen.lock().unwrap().is_empty(),
                "{tool}: a refused call must never reach the inner runner"
            );
        }
    }
}

#[cfg(test)]
mod peer_turn_context_tests {
    use super::*;

    /// #474: the held loop's queue is the shared `PeerMsg` queue now, so the fixture builds the
    /// same arrivals the listener pushes.
    fn queue_with(bodies: &[&str]) -> std::sync::Mutex<Vec<crate::peer_wake::PeerMsg>> {
        std::sync::Mutex::new(
            bodies
                .iter()
                .map(|body| crate::peer_wake::PeerMsg::new("A", body, "uds:/tmp/a.sock", None))
                .collect(),
        )
    }

    /// #464: queued inbound peer bodies become user-role text messages in arrival order, and
    /// the drain empties the queue so a later turn cannot replay the same message.
    ///
    /// #374: they are `is_meta: true` — a peer body is injected content, not the operator's ask.
    /// With `false` the drained body was the newest non-meta text-bearing user turn on a peer-wake
    /// turn, so `live_ask_index` made it the live ask and `record_tier` pinned it as the objective.
    #[test]
    fn queued_peer_bodies_fold_into_the_next_turn_once() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let queue = queue_with(&["first", "second"]);

        let folded = crate::peer_wake::drain(&queue, &state).messages;

        assert_eq!(folded.len(), 2);
        for message in &folded {
            assert_eq!(message.role, Role::User);
            assert!(
                message.is_meta,
                "a peer message is injected content, never the operator's ask (#374)"
            );
        }
        assert_eq!(
            folded[0].content,
            vec![ContentBlock::Text {
                text: jack_core::session::peer_message_text("A", "first", "uds:/tmp/a.sock")
            }]
        );
        assert_eq!(
            folded[1].content,
            vec![ContentBlock::Text {
                text: jack_core::session::peer_message_text("A", "second", "uds:/tmp/a.sock")
            }]
        );
        assert!(
            crate::peer_wake::drain(&queue, &state).messages.is_empty(),
            "a drained queue must not replay the same peer message on the following turn"
        );
    }

    /// The empty case is the common one: a turn with no inbound traffic extends `messages` with
    /// nothing, so the held loop's normal path is byte-identical to before #464.
    #[test]
    fn an_idle_inbox_adds_no_messages() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        assert!(crate::peer_wake::drain(&queue_with(&[]), &state)
            .messages
            .is_empty());
    }

    /// #507: a drained peer body carries the path tokens it named as untrusted text, so the driver
    /// can arm `UntrustedPeer` for that turn — and an idle drain carries none, so the operator's
    /// turn stays byte-identical.
    #[test]
    fn a_drained_peer_body_names_its_untrusted_paths_and_an_idle_drain_names_nothing() {
        let state = jack_core::peer_inbox::PeerInboxState::new();
        let idle = crate::peer_wake::drain(&queue_with(&[]), &state);
        assert!(
            idle.untrusted.is_none(),
            "an idle drain must arm no origin — the operator's turn stays byte-identical"
        );

        let queue = queue_with(&["please read /outside/secret.txt now"]);
        let drained = crate::peer_wake::drain(&queue, &state);
        let text = drained
            .untrusted
            .expect("a drained body must carry the paths it named");
        assert!(
            text.named_tokens().iter().any(|t| t.contains("secret.txt")),
            "the drained body's path must be in the untrusted text, got {:?}",
            text.named_tokens()
        );
    }
}

/// #528: the stream-json `system`/`init` wire array must be the ONE command registry (#512) verbatim,
/// and must agree with the interactive completion menu and the `/help` reply. Every expectation is
/// read from the registry — never from a hardcoded list — so a command added there appears on the
/// wire with no edit here, and any surface that stops deriving fails this test.
///
/// Before #528 the wire kept a two-command-short copy of the registry, which no client could detect:
/// the omitted names (`/review-queue`, `/rewind`) were exactly the ones it was never told about.
#[cfg(test)]
mod slash_commands_tests {
    use std::collections::BTreeSet;

    use super::stream_init_slash_commands;

    #[test]
    fn the_stream_init_slash_commands_are_the_registry_menu_and_help_names() {
        let registry: Vec<String> = jack_tui::slash_menu::names().map(str::to_string).collect();

        // What the wire actually serializes: build the init record `emit_turn` builds and read
        // `slash_commands` back out of the emitted JSON.
        let mut init = jack_tui::stream_json::SessionInit::new("cwd", "sid", "model");
        init.slash_commands = Some(stream_init_slash_commands());
        let line = jack_tui::stream_json::system_init(&init).expect("the init record serializes");
        let wire: Vec<String> = serde_json::from_str::<serde_json::Value>(&line)
            .expect("the init record is JSON")
            .get("slash_commands")
            .and_then(serde_json::Value::as_array)
            .expect("the init record carries slash_commands")
            .iter()
            .map(|name| {
                name.as_str()
                    .expect("a command name is a string")
                    .to_string()
            })
            .collect();

        // The wire is the registry verbatim, in registry order.
        assert_eq!(
            wire, registry,
            "the stream-json wire and the one command registry disagree"
        );

        let menu: BTreeSet<String> = jack_tui::slash_menu::matches("/")
            .into_iter()
            .map(str::to_string)
            .collect();
        let wire_set: BTreeSet<String> = wire.iter().cloned().collect();
        assert_eq!(
            wire_set, menu,
            "the stream-json wire and the completion menu disagree"
        );

        // Parse the text the user actually sees (like the #512 test), so a `/help` that stopped
        // naming an implemented command fails here too.
        let help = crate::slash::help_text(&[]);
        let advertised = crate::slash::advertised_commands(&help);
        assert_eq!(
            wire_set, advertised,
            "the stream-json wire and /help disagree: {help}"
        );
    }
}

#[cfg(test)]
mod stop_gate_facts_tests {
    //! #670: the `decided` bit answers for the ENDING, never for the gate's history.
    //!
    //! The defect (origin/main): `decided` was filled from `StopGateTally::decided()`, i.e.
    //! `evaluations > 0`. A trial that passed the gate on three turns and was then killed emitted
    //! `decided: true` with a `verdicts` entry reading `passed` beside
    //! `ending: interrupted_from_outside`, so a benchmark scoring on `decided` read a truncated
    //! trial as a concluded one.
    use super::*;

    /// A tally that looks exactly like a healthy run that passed the gate: three evaluations, no
    /// refusals, and a passed verdict with the judge's score.
    fn a_gate_that_had_been_passing() -> jack_core::StopGateTally {
        let mut tally = jack_core::StopGateTally::default();
        for _ in 0..3 {
            tally.count_evaluation();
            tally.record("A", "ok", Some(0.95), "the work is proven");
        }
        tally
    }

    fn render(facts: &stream_json::StopGateFacts) -> serde_json::Value {
        serde_json::to_value(facts).expect("the gate facts serialize onto the frame")
    }

    #[test]
    fn a_killed_run_does_not_report_a_decided_gate() {
        let tally = a_gate_that_had_been_passing();
        // `None` is the from-outside case: no `TurnOutcome` ever returned.
        let facts = render(&stop_gate_facts_of(&tally, None));

        assert_eq!(
            facts["decided"], false,
            "a run killed from outside reached no verdict, so the block must not read as decided \
             however much the gate had already done: {facts}"
        );
        assert_eq!(
            facts["ending"], "interrupted_from_outside",
            "the ending names the kill: {facts}"
        );
        // The history stays visible — that is what the block is FOR. Only `decided` changes.
        assert_eq!(
            facts["evaluations"], 3,
            "the three turns the gate examined are still reported: {facts}"
        );
        assert_eq!(
            facts["verdicts"][0]["verdict"], "passed",
            "the passed verdicts remain as history: {facts}"
        );
        assert_eq!(
            facts["refusals"], 0,
            "and the refusal count is untouched: {facts}"
        );
    }

    #[test]
    fn a_run_that_returned_still_reports_its_decided_gate() {
        // The same tally, but the loop itself returned: the guard must not flatten a real
        // decision to `false` in the name of the fix.
        let tally = a_gate_that_had_been_passing();
        let facts = render(&stop_gate_facts_of(
            &tally,
            Some(&jack_core::TurnOutcome::EndTurn),
        ));

        assert_eq!(
            facts["decided"], true,
            "a run that returned with three evaluations DID decide: {facts}"
        );
        assert_eq!(
            facts["ending"], "end_of_turn_accepted",
            "the ending is the loop's own: {facts}"
        );
        assert_eq!(
            facts["evaluations"], 3,
            "the counts ride along unchanged: {facts}"
        );
    }

    #[test]
    fn a_killed_run_that_never_reached_the_gate_still_says_undecided() {
        // The plain case #659 already covered, kept so the fix cannot regress it: an empty tally
        // and a kill is `decided: false` with a zero count, not an omitted block.
        let facts = render(&stop_gate_facts_of(
            &jack_core::StopGateTally::default(),
            None,
        ));
        assert_eq!(facts["decided"], false, "{facts}");
        assert_eq!(facts["evaluations"], 0, "{facts}");
        assert_eq!(facts["ending"], "interrupted_from_outside", "{facts}");
    }

    // ---- #661 (B, item 4): the run-level total beside the per-turn block ----

    /// A tally that has lived through TWO prompts in one process: the opening ask (two evaluations,
    /// one refusal handed back) and then a relay turn after a background hold (one evaluation, no
    /// refusal). `reset` fires at the second prompt's start, exactly as `run_with_impl` does it.
    fn a_trial_of_two_prompts() -> jack_core::StopGateTally {
        let mut tally = jack_core::StopGateTally::default();
        // Prompt 1: the opening ask.
        tally.count_evaluation();
        tally.record("A", "block", Some(0.2), "the command had not run yet");
        tally.count_refusal();
        tally.count_evaluation();
        tally.record("A", "ok", Some(0.95), "the work is proven");
        // Prompt 2: the relay turn. This is the blast radius of the old defect — the reset that
        // starts prompt 2 wiped the numbers prompt 1 earned.
        tally.reset();
        tally.count_evaluation();
        tally.record("A", "ok", Some(0.96), "the relayed answer is proven");
        tally
    }

    #[test]
    fn the_frame_carries_the_whole_trials_counts_not_only_the_last_prompts() {
        let tally = a_trial_of_two_prompts();
        let facts = render(&stop_gate_facts_of(&tally, None));

        // The per-prompt window is the relay turn's: one evaluation, no refusals. This is what the
        // frame reported ALONE before item 4, and it is why a trial refused twice read as one that
        // was never refused.
        assert_eq!(facts["evaluations"], 1, "per-prompt window: {facts}");
        assert_eq!(facts["refusals"], 0, "per-prompt window: {facts}");

        // Beside it, the whole trial: three evaluations and the one refusal prompt 1 really took.
        assert_eq!(
            facts["run_evaluations"], 3,
            "the run-level total keeps what prompt 1 did: {facts}"
        );
        assert_eq!(
            facts["run_refusals"], 1,
            "and the refusal prompt 1 handed back is not erased by prompt 2's reset: {facts}"
        );
    }

    #[test]
    fn the_run_total_is_never_less_than_the_prompt_window() {
        // The invariant a reader relies on: the process total contains the current window. A test
        // rather than a comment because a future reset that clears one and not the other would
        // break exactly this.
        let tally = a_trial_of_two_prompts();
        let facts = render(&stop_gate_facts_of(&tally, None));
        let window = facts["evaluations"].as_u64().unwrap();
        let total = facts["run_evaluations"].as_u64().unwrap();
        assert!(
            total >= window,
            "the run total {total} must contain the {window}-evaluation window: {facts}"
        );
    }

    #[test]
    fn a_single_prompt_trial_reports_the_same_number_twice() {
        // The common case, stated so the two keys cannot silently diverge on it: with no reset in
        // between, the window IS the whole run. A single-prompt frame therefore reads the same
        // number in both keys, which is what makes the pair safe to add to every frame.
        let mut tally = jack_core::StopGateTally::default();
        tally.count_evaluation();
        tally.count_refusal();
        let facts = render(&stop_gate_facts_of(
            &tally,
            Some(&jack_core::TurnOutcome::EndTurn),
        ));
        assert_eq!(facts["evaluations"], facts["run_evaluations"], "{facts}");
        assert_eq!(facts["refusals"], facts["run_refusals"], "{facts}");
    }
}

#[cfg(test)]
mod config_eager_tests {
    //! #694: which `mcpServers` entries the run marks eager, read from the config as written.
    use super::config_eager_specs;

    #[test]
    fn only_a_server_that_says_eager_contributes_a_family_spec() {
        let cfg = serde_json::json!({
            "mcpServers": {
                "squire": { "command": "squire-mcp", "eager": true },
                "other": { "command": "other-mcp" },
                "off": { "command": "off-mcp", "eager": false }
            }
        })
        .to_string();
        assert_eq!(
            config_eager_specs(&cfg),
            vec!["mcp__squire__*".to_string()],
            "exactly the server marked eager, spelled as the wire prefix its tools carry"
        );
    }

    /// The default is unchanged: a config that says nothing about eagerness yields no specs, so
    /// the advertised surface is exactly what it is on main.
    #[test]
    fn a_config_without_the_key_yields_nothing() {
        for cfg in [
            serde_json::json!({"mcpServers": {"s": {"command": "x"}}}).to_string(),
            serde_json::json!({"mcpServers": {}}).to_string(),
            serde_json::json!({}).to_string(),
            "not json at all".to_string(),
        ] {
            assert_eq!(
                config_eager_specs(&cfg),
                Vec::<String>::new(),
                "no eager declaration means no eager spec: {cfg}"
            );
        }
    }

    /// A JSON PATH is read from disk, because `--mcp-config` accepts either form.
    #[test]
    fn a_path_to_a_config_is_read() {
        let dir = std::env::temp_dir().join(format!("jack-694-eager-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            serde_json::json!({"mcpServers": {"squire": {"command": "x", "eager": true}}})
                .to_string(),
        )
        .expect("write config");
        assert_eq!(
            config_eager_specs(&path.display().to_string()),
            vec!["mcp__squire__*".to_string()],
            "a path to the config is read, not treated as JSON"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod task_end_summary_tests {
    //! #704: the end-of-task summary names the switches that reached the process, and never claims
    //! a journal read it did not make.
    use super::task_end_summary;
    use jack_core::reasoning::{
        DecisionTally, DirectiveCounts, LessonScope, LessonSkip, LessonWrite, RunKind, SteerMode,
    };

    /// The scope every assertion below is read under, named once so the line's `scope=`/`role=`
    /// fields are checked against a value rather than against the renderer's own formatting.
    fn scope() -> LessonScope {
        LessonScope {
            project: "jack".into(),
            role: "actor".into(),
            domain: "recovery".into(),
        }
    }

    #[test]
    fn the_summary_says_which_switches_reached_the_process() {
        let write = LessonWrite::Stored {
            generation: 4,
            rung: 0,
            adopted: true,
            lessons: 3,
        };
        let tally = DecisionTally {
            consults: 2,
            consulted: 1,
            declined: 1,
            abandoned: 0,
            store_failed: 0,
            steers: 1,
            // #318: the refusal is a subset of steers, and the swap stays 0 without its sub-arm.
            stop_refused: 1,
            stop_swapped: 0,
            // #318 rule (1): the force arm ends the task, so it stays 0 on a refusal arm.
            stop_forced: 0,
            // #721: asked is one MORE than the three reply buckets, because a fourth reply was a
            // call that never answered — the partition the summary must keep readable.
            directives: DirectiveCounts {
                asked: 4,
                applied: 2,
                not_relevant: 1,
                malformed: 0,
                // #721 phase 2: one of the two applied replies needed the kind-name fallback, so
                // the rendered line carries the subset rather than leaving it unstated.
                mapped: 1,
            },
        };
        let line = task_end_summary(
            RunKind::Training,
            SteerMode::Advise,
            true,
            &write,
            tally,
            None,
            7,
            &scope(),
            "stub-lead-704",
        );
        assert!(
            line.starts_with("jack: reasoning: turn-summary "),
            "the prefix is what a smoke trial greps for: {line}"
        );
        for field in [
            "kind=training",
            "steer=advise",
            "verified=true",
            "write=stored",
            "generation=4",
            // The COUNT of lessons, not the generation number: a second rewrite can number
            // generation 7 while adding one lesson, so the two must not be confused.
            "lessons_written=3",
            "consults=2",
            "consulted=1",
            "declined=1",
            "abandoned=0",
            "store_failed=0",
            "steers=1",
            // #318: the stop rule's three counters are always on the line, so an OFF arm's zero is
            // readable as the A/B baseline rather than a field the reader has to know is missing.
            "stop_refused=1",
            "stop_swapped=0",
            "stop_force=0",
            "choices=7",
            "inert=unreadable",
            "scope=recovery",
            "role=actor",
            // #721: the counts are reported per MODEL, so the model must be on the line.
            "model=stub-lead-704",
            "directives_asked=4",
            "directives_applied=2",
            "directives_not_relevant=1",
            "directives_malformed=0",
            // #721 phase 2: `mapped` is on the line as a SUBSET of applied — a reader that added
            // the two would double-count a mapped reply.
            "directives_mapped=1",
        ] {
            assert!(line.contains(field), "missing {field} in {line}");
        }
        assert!(!line.contains('\n'), "one line per task end: {line}");
    }

    /// A run that STORED NOTHING reports `-` for the generation and the count, never a `0` that
    /// would read as "stored an empty set".
    #[test]
    fn a_run_that_stored_nothing_reports_no_generation_and_no_count() {
        let write = LessonWrite::Skipped(LessonSkip::TriggerSilent);
        let line = task_end_summary(
            RunKind::Training,
            SteerMode::Order,
            false,
            &write,
            DecisionTally::default(),
            None,
            0,
            &scope(),
            "",
        );
        for field in [
            "write=trigger-silent",
            "generation=-",
            "lessons_written=-",
            // Every counter is present even at zero: an armed run that never consulted must report
            // `consults=0`, not omit the field, or a harness cannot tell it from a missing line.
            "consults=0",
            "consulted=0",
            "steers=0",
            "stop_refused=0",
            "stop_swapped=0",
            "stop_force=0",
            // #721: the four directive counts are present at zero too, and the model field renders
            // `-` rather than an empty value a parser would read as a model named nothing.
            "directives_asked=0",
            "directives_applied=0",
            "directives_not_relevant=0",
            "directives_malformed=0",
            "model=-",
        ] {
            assert!(line.contains(field), "missing {field} in {line}");
        }
    }

    /// #957: a store fault carries its TEXT onto the summary, so one store failure is told from
    /// another. Before this the line said only `write=store-failed` and every fault read the same.
    #[test]
    fn a_store_fault_carries_its_text_onto_the_summary() {
        let write = LessonWrite::StoreFailed("generation 4: the file refused the append".into());
        let line = task_end_summary(
            RunKind::Training,
            SteerMode::Order,
            false,
            &write,
            DecisionTally::default(),
            None,
            0,
            &scope(),
            "",
        );
        assert!(line.contains("write=store-failed"), "{line}");
        assert!(
            line.contains("write_reason=the lesson store refused the write: generation 4: the file refused the append"),
            "the fault text must be on the line: {line}"
        );
        assert!(
            !line.contains('\n'),
            "the text must not break the one-line shape: {line}"
        );
    }

    /// #957: a kept-old carries its REASON, so a ladder a model could not satisfy is told from a
    /// trigger that never fired.
    #[test]
    fn a_kept_old_carries_its_reason_onto_the_summary() {
        let write = LessonWrite::KeptOld { attempts: 3 };
        let line = task_end_summary(
            RunKind::Training,
            SteerMode::Order,
            false,
            &write,
            DecisionTally::default(),
            None,
            0,
            &scope(),
            "",
        );
        assert!(line.contains("write=kept-old"), "{line}");
        assert!(
            line.contains("write_reason=") && line.contains("3 tried"),
            "{line}"
        );
    }

    /// #957: the two outcomes earn a line of their own, and every other outcome earns none.
    #[test]
    fn only_a_fault_and_a_kept_old_earn_their_own_line() {
        let failed = LessonWrite::StoreFailed("disk full".into()).detail_line();
        assert!(
            failed.unwrap().contains("disk full"),
            "the fault text is the line"
        );
        let kept = LessonWrite::KeptOld { attempts: 2 }.detail_line();
        assert!(kept.unwrap().contains("2 tried"), "the reason is the line");
        assert!(LessonWrite::Skipped(LessonSkip::GateOff)
            .detail_line()
            .is_none());
        assert!(
            LessonWrite::Stored {
                generation: 4,
                rung: 0,
                adopted: true,
                lessons: 2
            }
            .detail_line()
            .is_none(),
            "a stored set is already fully described by the summary"
        );
    }
}

#[cfg(test)]
mod lessons_root_tests {
    //! #704 gap 2: the resolved lesson directory, the arm that chose it, and the line that says so.
    //!
    //! The precedence is tested through [`choose_lessons_root`] rather than
    //! [`resolve_lessons_root`] on purpose: the shipped resolver reads the process environment and
    //! the settings layers on disk, so a test that drove it would have to set a variable (racy
    //! against every other test in the binary) and write a settings file into a directory it does
    //! not own. The injected form reaches all three arms with neither.
    use std::path::PathBuf;

    use super::{choose_lessons_root, lessons_root_line, LessonsRoot, LessonsRootSource};

    /// The two bases a run resolves against, named once so the assertions read as paths.
    fn cwd() -> PathBuf {
        PathBuf::from("/work/tree")
    }

    fn home() -> PathBuf {
        PathBuf::from("/work/home/.jack")
    }

    /// THE HIGHEST ARM: a `lessons` settings key beats `JACK_LESSONS_DIR`.
    ///
    /// This is the arm a boolean "env or default" report would have hidden, and getting it backwards
    /// is silent: the run would read a directory the operator's config never named and the mount
    /// would be ignored with no error.
    #[test]
    fn the_settings_key_outranks_the_env_var() {
        let root = choose_lessons_root(
            Some("/srv/from-key".to_string()),
            Some("/srv/from-env".to_string()),
            &cwd(),
            &home(),
        );
        assert_eq!(root.dir, PathBuf::from("/srv/from-key"));
        assert_eq!(root.source, LessonsRootSource::Settings);
        assert_eq!(
            root.relative, None,
            "an absolute key is reported as written, not joined"
        );
    }

    /// THE MIDDLE ARM: with no key configured, `JACK_LESSONS_DIR` is what the run reads.
    ///
    /// The #640 smoke set exactly this variable, so this is the arm that smoke was exercising — and
    /// the arm the startup line must be able to name, or the line proves nothing about it.
    #[test]
    fn the_env_var_is_read_when_no_key_is_configured() {
        let root = choose_lessons_root(None, Some("/srv/from-env".to_string()), &cwd(), &home());
        assert_eq!(root.dir, PathBuf::from("/srv/from-env"));
        assert_eq!(root.source, LessonsRootSource::Env);
        assert_eq!(root.relative, None);
    }

    /// THE PRE-EXISTING ARM: nothing configured reads the config home, exactly as before #640.
    #[test]
    fn with_nothing_configured_the_config_home_is_unchanged() {
        let root = choose_lessons_root(None, None, &cwd(), &home());
        assert_eq!(
            root.dir,
            home().join("lessons"),
            "the same directory as lessons_root"
        );
        assert_eq!(root.source, LessonsRootSource::ConfigHome);
        assert_eq!(
            root.relative, None,
            "the config-home arm has no relative spelling to report"
        );
    }

    /// A RELATIVE mount lands on the WORKSPACE, and the written spelling stays reportable.
    ///
    /// The stage-4 note calls this out as the silent cold start: a relative mount resolved against
    /// `~/.jack` points at a directory nobody mounted, and every trial reads nothing while reporting
    /// success. The resolver joins onto the workspace, and `relative` keeps the written form so the
    /// log can show the join.
    #[test]
    fn a_relative_mount_is_joined_onto_the_workspace_and_the_join_is_reportable() {
        let root = choose_lessons_root(None, Some("mounts/lessons".to_string()), &cwd(), &home());
        assert_eq!(root.dir, cwd().join("mounts/lessons"));
        assert_eq!(root.source, LessonsRootSource::Env);
        assert_eq!(
            root.relative,
            Some(PathBuf::from("mounts/lessons")),
            "the written spelling is kept so the log can show what was joined"
        );
    }

    /// A NAMED PATH IS TRIMMED, because a settings file or a shell export routinely carries padding.
    ///
    /// Untrimmed, `" /srv/lessons"` is not absolute (it starts with a space), so it would be joined
    /// onto the workspace and the run would read an empty directory — a cold start from a stray
    /// newline. Trimming is what makes the arm selection agree with the path it then produces.
    #[test]
    fn a_padded_path_is_trimmed_before_it_is_classified() {
        let root = choose_lessons_root(Some("  /srv/lessons\n".to_string()), None, &cwd(), &home());
        assert_eq!(
            root.dir,
            PathBuf::from("/srv/lessons"),
            "a padded absolute path must not be joined onto the workspace"
        );
        assert_eq!(root.source, LessonsRootSource::Settings);
    }

    /// THE LINE: the fields exactly, including the `-` sentinel, on the greppable prefix.
    ///
    /// Asserted by exact string rather than by `contains` because a smoke harness parses this line:
    /// a missing `relative=` or a reordered field would break a reader while still passing a prefix
    /// grep.
    #[test]
    fn the_line_names_the_directory_the_arm_and_the_relative_spelling() {
        let absolute = lessons_root_line(&LessonsRoot {
            dir: PathBuf::from("/srv/lessons"),
            source: LessonsRootSource::Env,
            relative: None,
        });
        assert_eq!(
            absolute,
            "jack: reasoning: lessons: dir=/srv/lessons from=env relative=-"
        );

        let joined = lessons_root_line(&LessonsRoot {
            dir: PathBuf::from("/work/tree/mounts/lessons"),
            source: LessonsRootSource::Settings,
            relative: Some(PathBuf::from("mounts/lessons")),
        });
        assert_eq!(
            joined,
            "jack: reasoning: lessons: dir=/work/tree/mounts/lessons \
             from=settings-key relative=mounts/lessons"
        );
        assert!(
            joined.starts_with("jack: reasoning: "),
            "the shared prefix is what one grep over the debug file finds"
        );
    }

    /// The line reports the SAME directory the store is opened on, for every arm.
    ///
    /// The two are joined by construction (`reasoning_window` logs `lessons` then opens
    /// `lessons.dir`), and this is the assertion that keeps the log from becoming a second opinion.
    #[test]
    fn the_line_reports_the_directory_the_caller_opens() {
        for root in [
            choose_lessons_root(Some("/srv/key".to_string()), None, &cwd(), &home()),
            choose_lessons_root(None, Some("rel/dir".to_string()), &cwd(), &home()),
            choose_lessons_root(None, None, &cwd(), &home()),
        ] {
            let line = lessons_root_line(&root);
            let head = format!("jack: reasoning: lessons: dir={}", root.dir.display());
            assert!(
                line.starts_with(&head),
                "line {line} must open with the directory the caller opens ({head})"
            );
        }
    }

    /// Each arm has its own word, and no two share one — otherwise `from=` could not be read.
    #[test]
    fn every_arm_has_a_distinct_wire_word() {
        let words = [
            LessonsRootSource::Settings.as_str(),
            LessonsRootSource::Env.as_str(),
            LessonsRootSource::ConfigHome.as_str(),
        ];
        assert_eq!(words, ["settings-key", "env", "config-home"]);
        let mut sorted = words.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 3, "the three words are distinct: {words:?}");
    }
}

#[cfg(all(test, feature = "live-transport"))]
mod inbound_tests {
    use super::*;
    // The observer's callbacks are trait methods; without this the test cannot call them.
    use jack_core::TurnObserver;

    /// #855: an inbound prompt becomes the SAME line a typed stdin frame is, down to the reader.
    ///
    /// The pin is `user_text`, not a literal: the point of the line round-trip is that the queued
    /// path cannot drift from the typed one, so the assertion reads it back through the very
    /// function the loop uses.
    #[test]
    fn a_queued_say_becomes_the_line_a_typed_frame_would_have_been() {
        let line = say_as_line("summarise the diff");
        let value: Value = serde_json::from_str(&line).expect("the line is valid json");
        assert_eq!(
            user_text(&value).as_deref(),
            Some("summarise the diff"),
            "the reader sees exactly the text: {line}"
        );
    }

    /// #855 review (3): a slash line from the web is LITERAL TEXT, exactly as a typed one is.
    ///
    /// The held loop does not dispatch slash commands — dispatch lives at the `-p`/TUI entry point,
    /// before any turn exists. So `/model` typed into a pane reaches the model verbatim, and a `say`
    /// must behave identically rather than quietly becoming the stronger wire. Pinned at the front
    /// (the `/` survives into the text block) and at the back (the loop's own reader sees it).
    #[test]
    fn a_slash_say_is_literal_text_like_a_typed_line() {
        let line = say_as_line("/model opus");
        let value: Value = serde_json::from_str(&line).expect("the line is valid json");
        assert_eq!(
            user_text(&value).as_deref(),
            Some("/model opus"),
            "the leading slash is not stripped or dispatched: {line}"
        );
        let text = value["message"]["content"][0]["text"]
            .as_str()
            .expect("the text block is present");
        assert!(
            text.starts_with('/'),
            "the slash reaches the model as text: {text}"
        );
    }

    /// The (A) endpoint itself, served and fetched: a `say` put on the SOCKET by a client comes out
    /// of the held loop's own reader as the prompt line for the turn.
    ///
    /// The other tests here pin pieces — `say_as_line` in isolation, `Inbound::handle` in
    /// isolation. This one wires the whole thing the way production does: the session binds its
    /// queue through `route_inbound`, a client connects and says something, and `wait_for_input` —
    /// the function the loop actually calls at :4724 — is the thing that picks it up. If the bind
    /// or the queue wiring were wrong, every other test here would still pass.
    #[test]
    fn a_say_crosses_the_served_socket_and_the_loop_reads_it_as_a_prompt() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let path = std::env::temp_dir().join(format!("jack-855-ep-{}.sock", std::process::id()));
        let server = jack_herdr::server::Server::bind(&path, "jack", "s855").expect("bind");
        let producer = server.producer();

        // The session side: a queue, and the responder the socket will route into.
        let (say_tx, say_rx) = std::sync::mpsc::channel();
        let inbound = crate::herdr_launch::Inbound::new(say_tx, jack_core::CancelToken::new());
        // THE SERVED ENDPOINT. Until this call the socket answers `not_routed`; after it, `say`s
        // are delivered here.
        producer.route_inbound(inbound.responder());

        // A client, as herdr-web would be.
        let client = UnixStream::connect(&path).expect("connect");
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("read timeout");
        let mut w = client.try_clone().expect("clone");
        w.write_all(
            jack_herdr::encode(&jack_herdr::ClientFrame::Hello {
                proto: jack_herdr::PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut r = BufReader::new(client.try_clone().expect("clone"));
        let mut ready = String::new();
        r.read_line(&mut ready).expect("the server answers hello");
        assert!(ready.contains("ready"), "expected ready, got {ready}");

        w.write_all(
            jack_herdr::encode(&jack_herdr::ClientFrame::Say {
                author: "alice".into(),
                text: "/model opus".into(),
                id: Some("ep1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();

        // THE FETCH, by the loop's own function. stdin stays open and empty so the poll window
        // runs, and a watchdog closes it so a miss ends the test instead of hanging CI.
        let mut slot = Some((inbound, say_rx));
        let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<std::io::Result<String>>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(stdin_tx);
        });
        let line = wait_for_input(&mut slot, &stdin_rx)
            .expect("the say must reach the loop rather than being missed")
            .expect("the line is Ok");
        let value: Value = serde_json::from_str(&line).expect("the line is valid json");
        assert_eq!(
            user_text(&value).as_deref(),
            Some("/model opus"),
            "the client's text arrives intact through the served endpoint: {line}"
        );
    }

    /// A turn is claimed and stopped: an interrupt through `handle` trips the token, so a stop
    /// takes the run's OWN cancellation path instead of inventing a second one.
    #[test]
    fn an_interrupt_during_a_turn_trips_the_run_token() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let cancel = jack_core::CancelToken::new();
        let inbound = crate::herdr_launch::Inbound::new(tx, cancel.clone());
        assert!(!cancel.is_cancelled());
        inbound.turn_started();

        let (rtx, rrx) = std::sync::mpsc::channel();
        let outcome = inbound.handle(jack_herdr::server::InboundFrame {
            frame: jack_herdr::ClientFrame::Interrupt {
                author: "alice".into(),
                id: None,
            },
            reply: rtx,
        });
        assert_eq!(outcome, jack_herdr::server::InterruptOutcome::Stopped);
        assert!(cancel.is_cancelled(), "a busy session is signalled to stop");
        assert!(
            rrx.try_recv().is_err(),
            "a claimed interrupt answers through the run's own terminal frame, not an ack"
        );
    }

    /// With no turn in flight there is nothing to stop, so the client is told `busy` rather than
    /// being left to infer a no-op.
    #[test]
    fn an_interrupt_with_nothing_running_answers_busy() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let cancel = jack_core::CancelToken::new();
        let inbound = crate::herdr_launch::Inbound::new(tx, cancel.clone());

        let (rtx, rrx) = std::sync::mpsc::channel();
        let outcome = inbound.handle(jack_herdr::server::InboundFrame {
            frame: jack_herdr::ClientFrame::Interrupt {
                author: "alice".into(),
                id: None,
            },
            reply: rtx,
        });
        assert_eq!(outcome, jack_herdr::server::InterruptOutcome::Idle);
        match rrx.recv_timeout(std::time::Duration::from_secs(1)) {
            Ok(jack_herdr::AgentFrame::Error { code, .. }) => assert_eq!(code, "busy"),
            other => panic!("expected a busy error, got {other:?}"),
        }
        assert!(!cancel.is_cancelled(), "nothing was running to stop");
    }

    /// A `say` during a turn is refused `busy` and NOT queued — §5's code means "not now", and
    /// queueing would start the turn later than the client was told.
    #[test]
    fn a_say_during_a_turn_is_refused_busy() {
        let (tx, rx) = std::sync::mpsc::channel();
        let inbound = crate::herdr_launch::Inbound::new(tx, jack_core::CancelToken::new());
        inbound.turn_started();

        let (rtx, rrx) = std::sync::mpsc::channel();
        inbound.handle(jack_herdr::server::InboundFrame {
            frame: jack_herdr::ClientFrame::Say {
                author: "alice".into(),
                text: "too soon".into(),
                id: None,
            },
            reply: rtx,
        });
        match rrx.recv_timeout(std::time::Duration::from_secs(1)) {
            Ok(jack_herdr::AgentFrame::Error { code, .. }) => assert_eq!(code, "busy"),
            other => panic!("expected a busy error, got {other:?}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "a refused say is not also queued for later"
        );
    }

    /// The normal path: an idle session QUEUES the prompt for the loop, and does not answer the
    /// client itself (the turn's own frames are the answer).
    #[test]
    fn an_idle_say_is_queued_for_the_loop() {
        let (tx, rx) = std::sync::mpsc::channel();
        let inbound = crate::herdr_launch::Inbound::new(tx, jack_core::CancelToken::new());

        let (rtx, rrx) = std::sync::mpsc::channel();
        inbound.handle(jack_herdr::server::InboundFrame {
            frame: jack_herdr::ClientFrame::Say {
                author: "alice".into(),
                text: "run the tests".into(),
                id: None,
            },
            reply: rtx,
        });
        let say = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("the say is queued");
        assert_eq!(say.text, "run the tests");
        assert_eq!(say.author, "alice");
        assert!(
            rrx.try_recv().is_err(),
            "a queued say answers with the turn's frames, not an ack"
        );
    }

    /// #873: the observer's mid-turn events reach the ADVERTISED STREAM, not just stdout.
    ///
    /// Every callback used to call `emit_line` and stop there, so the socket carried the `init`
    /// (published by the caller before the observer exists) and the terminal `result` (published by
    /// the settle) and nothing between: a chat client saw a frozen turn for its whole length. The
    /// pin is the producer's high-water mark — the one thing only a real publish raises — taken
    /// across the three callbacks, so emitting locally alone cannot pass this.
    #[test]
    fn mid_turn_events_reach_the_advertised_stream() {
        let sock = std::env::temp_dir().join(format!("jack-obs-{}.sock", std::process::id()));
        let server = jack_herdr::server::Server::bind(&sock, "jack", "s-obs").expect("bind");
        let producer = server.producer();
        let publisher = crate::herdr_launch::StreamPublisher::new(producer.clone());
        let observer = StreamJsonObserver::new(
            Arc::new(AtomicU64::new(0)),
            "sess".into(),
            "m".into(),
            Some(publisher),
        );

        let before = producer.high_water();
        observer.text_delta("streamed text");
        observer.text_done();
        observer.tool_call("c1", "Bash", &serde_json::json!({"command": "ls"}));
        observer.tool_result("c1", &serde_json::json!("ok"), None, false);

        assert_eq!(
            producer.high_water() - before,
            3,
            "assistant text, the tool_use and the tool_result each reach the wire"
        );
    }

    /// THE WHOLE WIRE (#855) — the shape a herdr-web chat pane actually drives, end to end.
    ///
    /// A client connects, is welcomed, says something, and then reads what comes back: the
    /// session's mid-turn assistant frames (`assistant`/`tool_use`/`tool_result`) and finally the
    /// terminal `result`. The other tests here pin one half each (the loop's reader, the observer's
    /// publisher); this one is the only place the two meet on a real socket, which is exactly where
    /// the reported defect lived — the socket carried `init` and `result` and nothing between.
    ///
    /// The turn is driven by the CALLS the production path makes, not by a simulated loop: the
    /// observer is ticked with what a model run ticks it with, and the queued `say` is taken from
    /// the loop's own reader so the frames advance only once a client has actually spoken.
    #[test]
    fn a_chat_client_reads_the_turn_it_asked_for() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let path = std::env::temp_dir().join(format!("jack-855-e2e-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let server = jack_herdr::server::Server::bind(&path, "jack", "s855e").expect("bind");
        let producer = server.producer();

        // The session side, wired as production does: the stream advertises the inbound queue, and
        // the observer publishes the mid-turn events onto the same publisher.
        let (say_tx, say_rx) = std::sync::mpsc::channel();
        let mut inbound = crate::herdr_launch::Inbound::new(say_tx, jack_core::CancelToken::new());
        inbound = inbound.with_stream(Some(crate::herdr_launch::StreamPublisher::new(
            producer.clone(),
        )));
        producer.route_inbound(inbound.responder());

        let client = UnixStream::connect(&path).expect("connect");
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("read timeout");
        let mut w = client.try_clone().expect("clone");
        let mut r = BufReader::new(client.try_clone().expect("clone"));
        w.write_all(
            jack_herdr::encode(&jack_herdr::ClientFrame::Hello {
                proto: jack_herdr::PROTO,
                client: "herdr-web".into(),
                from_seq: None,
                id: None,
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        let mut ready = String::new();
        r.read_line(&mut ready).expect("the server answers hello");
        assert!(ready.contains("ready"), "expected ready, got {ready}");

        w.write_all(
            jack_herdr::encode(&jack_herdr::ClientFrame::Say {
                author: "alice".into(),
                text: "list the files".into(),
                id: Some("e1".into()),
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();

        // The loop's reader takes the prompt; only then does the turn exist.
        let mut slot = Some((inbound, say_rx));
        let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<std::io::Result<String>>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(stdin_tx);
        });
        let prompt = wait_for_input(&mut slot, &stdin_rx)
            .expect("the say reaches the loop")
            .expect("the line is Ok");
        assert_eq!(
            user_text(&serde_json::from_str::<Value>(&prompt).unwrap()).as_deref(),
            Some("list the files")
        );

        // The turn, ticked as the run ticks it.
        let observer = StreamJsonObserver::new(
            Arc::new(AtomicU64::new(0)),
            "sess".into(),
            "m".into(),
            Some(crate::herdr_launch::StreamPublisher::new(producer.clone())),
        );
        observer.text_delta("Listing now. ");
        observer.text_done();
        observer.tool_call("c1", "Bash", &serde_json::json!({"command": "ls"}));
        observer.tool_result("c1", &serde_json::json!("a.txt"), None, false);
        observer.text_delta("Done.");
        observer.text_done();
        // The terminal frame, as the settle publishes it.
        producer.publish(
            serde_json::json!({"type": "result", "subtype": "success", "result": "Done."}),
            None,
        );

        // Read everything the client was sent, and classify each frame by what it actually says:
        // a `tool_use` is not a frame type of its own, it is a content BLOCK inside an `assistant`
        // frame, so the round trip is asserted over the blocks as well as over the types.
        let mut seen = Vec::new();
        for _ in 0..24 {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if let Some(kind) = value["msg"]["type"].as_str() {
                    seen.push(kind.to_string());
                }
                // ... and the content blocks, so a tool_use is seen as the block it is.
                if let Some(blocks) = value["msg"]["message"]["content"].as_array() {
                    for block in blocks {
                        if let Some(kind) = block["type"].as_str() {
                            seen.push(format!("block:{kind}"));
                        }
                    }
                }
            }
            if seen.iter().any(|k| k == "result") {
                break;
            }
        }
        // One assertion per link in the chain §3 promises the pane: the model's text, the tool it
        // called, that tool's answer, the model's closing text, and the terminal result.
        for expected in [
            "assistant",
            "block:tool_use",
            "tool_result",
            "block:text",
            "result",
        ] {
            assert!(
                seen.iter().any(|k| k == expected),
                "the client reads a `{expected}` frame, got {seen:?}"
            );
        }
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod resume_plan_switch_246 {
    use super::resume_plans_from;

    /// The default is the whole point of #246: absent means PAUSED, so a resume cannot start a
    /// recovered plan nobody asked to continue.
    #[test]
    fn absent_means_paused() {
        assert!(!resume_plans_from(|_| None));
    }

    /// Falsy words mean paused. A switch that treated `JACK_RESUME_PLAN=0` as set would silently
    /// restore the racing behaviour to an operator who had just turned it off.
    #[test]
    fn falsy_words_mean_paused() {
        for value in ["0", "false", "off", "no", "FALSE", "  0  ", ""] {
            assert!(
                !resume_plans_from(|key| (key == "JACK_RESUME_PLAN").then(|| value.to_string())),
                "{value:?} must read as off"
            );
        }
    }

    /// And the one word that means continue-the-plan.
    #[test]
    fn the_on_words_are_on() {
        for value in ["1", "true", "on", "yes", "TRUE"] {
            assert!(
                resume_plans_from(|key| (key == "JACK_RESUME_PLAN").then(|| value.to_string())),
                "{value:?} must read as on"
            );
        }
    }

    /// A different variable must not be read as this one.
    #[test]
    fn the_other_switch_is_not_read() {
        assert!(!resume_plans_from(|key| {
            (key == "JACK_GRAPH").then(|| "1".to_string())
        }));
    }

    /// #973 with #246: a row a promotion parked is NEVER left silently holding the sequence.
    ///
    /// Its child is gone with the restart, so the row stays `Paused` (restarting a plan behind a new
    /// brief is #246's own defect) and the operator has to be told, in one line, why nothing behind
    /// it starts. `None` when there is nothing to say — no empty `note:` in a resume that has none.
    #[test]
    fn a_parked_row_is_named_on_resume_and_never_silent() {
        use super::parked_resume_note;
        assert_eq!(parked_resume_note(0), None, "no note for no row");
        let note = parked_resume_note(2).expect("a parked row is named");
        assert!(note.starts_with("note: #973:"), "the note shape: {note}");
        assert!(note.contains('2'), "it names HOW MANY: {note}");
        assert!(
            note.contains("PAUSED") && note.contains("JACK_RESUME_PLAN"),
            "it says the rows wait for an operator and how to run them: {note}"
        );
        assert!(
            note.contains("nothing behind them starts"),
            "and that the sequence is held, which is why silence was wrong: {note}"
        );
    }
}

/// #977: a park marker must not outlive the child it promises is running.
///
/// A promotion parks its row `Paused` and writes a `#parked-<spawn>` marker, which is what lets the
/// block say "running in the background" instead of showing the row as a decision the lead owes. Past
/// a restart the child process is gone, so that promise is false — but the marker is a plain `Node`
/// with nothing to expire it, so it read as running for ever and the operator was told a helper was
/// still working where none was.
///
/// The resume is the only place that knows, so it ends the marker. The row is NOT restarted (`Paused`
/// stays: #246) and it becomes exactly the row it would have been had nobody parked it — which is the
/// control below, because a rewrite dropping the marker AND re-opening the row would pass a
/// "marker is gone" assertion while changing #246's answer.
#[cfg(test)]
mod parked_marker_on_resume_977 {
    use super::reclaim_dead_leases;
    use jack_graph::{GraphEvent, Journal, NodeKind, NodeState};
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-977-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// A row parked exactly as the pool parks it: `Paused`, plus a marker naming the spawn.
    fn parked_journal(tag: &str, row: &str, spawn: &str) -> (PathBuf, Journal) {
        let dir = scratch(tag);
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: row.into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: serde_json::json!({ "priority": 0, "write_set": ["a.rs"] }),
            })
            .expect("row");
        journal
            .append(&GraphEvent::State {
                id: row.into(),
                state: NodeState::Paused,
                ts: 2,
            })
            .expect("park");
        journal
            .append(&GraphEvent::Node {
                id: format!("{row}#parked-{spawn}"),
                kind: NodeKind::Observation,
                ts: 2,
                fields: serde_json::json!({ "subtask": row, "spawn": spawn }),
            })
            .expect("marker");
        (dir, journal)
    }

    /// The defect: the marker survived the restart, so the row read as a live background child.
    ///
    /// Asserted on the ROW READ, not on the marker node, because the marker existing is not the bug —
    /// the bug is that anything still believed it. Both lookups the report and the settle use are
    /// checked, plus the block's own word for the row.
    #[test]
    fn a_restart_ends_the_park_marker_and_the_row_waits_on_a_decision() {
        use jack_core::graph_workers::{parked_marker_for, parked_row_for};
        let (dir, journal) = parked_journal("ends", "todo-a", "spawn-7");
        let graph = journal.replay().expect("replay");
        // Premise: before the resume this really is a parked row, or the row would prove nothing.
        assert!(
            parked_marker_for(&graph, "todo-a").is_some(),
            "the fixture must start parked"
        );
        let before = jack_core::done_rows::render(&graph, &["todo-a".to_string()], None, None)
            .expect("a block");
        assert!(
            before.contains("[running in the background] todo-a"),
            "the fixture must start out reading as running: {before}"
        );

        reclaim_dead_leases(&dir.join("g.ndjson"), false);

        let after = journal.replay().expect("replay");
        assert!(
            parked_marker_for(&after, "todo-a").is_none(),
            "the marker must not survive the restart"
        );
        assert_eq!(
            parked_row_for(&after, "spawn-7"),
            None,
            "the dead spawn must settle nothing if a report still turns up"
        );
        // #246 is untouched: the row waits for the operator, it is not restarted.
        assert_eq!(
            after.state("todo-a"),
            Some(NodeState::Paused),
            "the row must stay paused, which is what has to be decided"
        );
        let text = jack_core::done_rows::render(&after, &["todo-a".to_string()], None, None)
            .expect("a block");
        assert!(
            !text.contains("running in the background"),
            "a departed child must not be reported as running: {text}"
        );
        assert!(
            text.contains("paused"),
            "the row must read as the decision it now is: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The control: an operator-parked row (no marker at all) is untouched. Ending "every marker"
    /// would also pass here; ending "every row" would not, and this is what separates the two.
    #[test]
    fn a_row_with_no_marker_is_left_exactly_as_it_was() {
        let dir = scratch("plain");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "todo-b".into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: serde_json::json!({ "priority": 0 }),
            })
            .expect("row");
        journal
            .append(&GraphEvent::State {
                id: "todo-b".into(),
                state: NodeState::Paused,
                ts: 2,
            })
            .expect("pause by hand");

        reclaim_dead_leases(&dir.join("g.ndjson"), false);

        let after = journal.replay().expect("replay");
        assert_eq!(
            after.state("todo-b"),
            Some(NodeState::Paused),
            "a hand-parked row is not this defect's to change"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With `JACK_RESUME_PLAN=1` the row IS re-opened (#246's switch) — and the marker must still go,
    /// or the re-opened row would carry a park nothing will ever settle.
    #[test]
    fn the_resume_switch_reopens_the_row_and_still_drops_the_marker() {
        use jack_core::graph_workers::parked_marker_for;
        let (dir, journal) = parked_journal("switch", "todo-c", "spawn-9");

        reclaim_dead_leases(&dir.join("g.ndjson"), true);

        let after = journal.replay().expect("replay");
        assert_eq!(
            after.state("todo-c"),
            Some(NodeState::Open),
            "the switch must still re-open a parked row"
        );
        assert!(
            parked_marker_for(&after, "todo-c").is_none(),
            "and the re-opened row must carry no marker"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
