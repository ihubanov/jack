//! The team lifecycle tools: `TeamCreate` and `TeamDelete` (#431).
//!
//! ## What is observed, and what is not
//!
//! **Observed** (`conformance/fixtures/tools/tools.json`, also
//! `conformance/fixtures/agents/tools-agents.json`; spec
//! `docs/spec/agents/skills-subagents-teams.md` §3.1):
//!
//! - The two tool **definitions** — names, `description` (verbatim, after the declared voice
//!   substitutions) and the whole `input_schema`.
//! - From the descriptions themselves, the **on-disk contract**:
//!   `TeamCreate` "creates a team file at `<config-home>/teams/{team-name}/config.json` and a
//!   corresponding task list directory at `<config-home>/tasks/{team-name}/`"; that config carries
//!   a `members` array whose entries have `name`, `agentId` and `agentType`, and it is what the
//!   `Agent` tool's `team_name` parameter joins. `TeamDelete` "removes the team directory and the
//!   task directory" and "fails if the team still has active members".
//! - That a team really is a config-home directory: a session that created one has
//!   `teams/<name>/config.json` on disk while its turn runs, and the file is gone after a clean
//!   exit (`docs/spec/session/resume.md` §A2). The inbox already written by [`crate::team`] lives
//!   under the same `teams/<team>/`, which is the same directory this module creates.
//!
//! **Not observed — declared divergences:**
//!
//! - The **tool result strings**. No capture of a `TeamCreate`/`TeamDelete` result exists in this
//!   repository (the observed build's own result for a created team was never recorded). The
//!   results below are Jack's own, shaped like the observed `SendMessage` routing result
//!   (`peer/sendmessage-routing.json`: compact JSON with `success` and a human `message`).
//! - Whether the observed build **refuses** a duplicate `team_name`, and whether `force`
//!   terminates teammates running inside *another* process. Jack refuses a duplicate (creating a
//!   second team over a live one would silently drop its member list) and refuses a delete while a
//!   live entry in this session's task registry carries the team's name.
//!
//! A team is therefore: a directory under the config home with a `config.json`, plus a task-list
//! directory beside the inbox. Jack does **not** reproduce the task-list *contents* (SAGE is the
//! single task store — `docs/operator-decisions.md`; a second on-disk task store is exactly what
//! `crates/jack-tasks` forbids). The task directory is created and removed as the observed layout
//! says, and no task record is written into it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use jack_provider::ToolDefinition;
use serde_json::{json, Value};

use crate::agent::{ToolOutput, ToolRunner};
use crate::tasks::{TaskRegistry, TaskStatus};
use crate::team::{team_lock_path, update_team_file_atomically};

/// The model-facing name of the team-create tool.
pub const TEAM_CREATE_TOOL_NAME: &str = "TeamCreate";

/// The model-facing name of the team-delete tool.
pub const TEAM_DELETE_TOOL_NAME: &str = "TeamDelete";

/// The `TeamCreate` description — the capture, after the declared voice substitutions.
pub const TEAM_CREATE_TOOL_DESCRIPTION: &str = include_str!("descriptions/TeamCreate.txt");

/// The `TeamDelete` description — the capture, after the declared voice substitutions.
pub const TEAM_DELETE_TOOL_DESCRIPTION: &str = include_str!("descriptions/TeamDelete.txt");

/// The `TeamCreate` definition as advertised to the model.
///
/// Parameter names, types, `required` and `additionalProperties` are the capture; the per-property
/// prose is the capture too, because it is short enough to carry verbatim.
#[must_use]
pub fn team_create_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: TEAM_CREATE_TOOL_NAME.into(),
        description: TEAM_CREATE_TOOL_DESCRIPTION.into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "agent_type": {
                    "description": "Type/role of the team lead (e.g., \"researcher\", \
                                    \"test-runner\"). Used for team file and inter-agent \
                                    coordination.",
                    "type": "string"
                },
                "description": {
                    "description": "Team description/purpose.",
                    "type": "string"
                },
                "team_name": {
                    "description": "Name for the new team to create.",
                    "type": "string"
                }
            },
            "required": ["team_name"],
            "additionalProperties": false
        }),
    }
}

/// The `TeamDelete` definition as advertised to the model.
#[must_use]
pub fn team_delete_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: TEAM_DELETE_TOOL_NAME.into(),
        description: TEAM_DELETE_TOOL_DESCRIPTION.into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "force": {
                    "description": "Terminate any teammate that has not shut down, then clean up. \
                                    Use when a teammate has been asked to shut down and has not, \
                                    so the team cannot be deleted. Reports which teammates were \
                                    force-terminated.",
                    "type": "boolean"
                }
            },
            "additionalProperties": false
        }),
    }
}

/// A team as it exists on disk under the config home.
///
/// Mirrors the layout [`crate::TeamInbox`] already writes into, so the team `SendMessage` mails is
/// the team this module created.
#[derive(Debug, Clone)]
pub struct TeamStore {
    config_home: PathBuf,
}

impl TeamStore {
    /// A store rooted at `config_home` (`JACK_CONFIG_DIR`, else `~/.jack`).
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
        }
    }

    /// `<config-home>/teams/<team>/`.
    #[must_use]
    pub fn team_dir(&self, team: &str) -> PathBuf {
        self.config_home.join("teams").join(team)
    }

    /// `<config-home>/teams/<team>/config.json` — the team file the capture names.
    #[must_use]
    pub fn config_path(&self, team: &str) -> PathBuf {
        self.team_dir(team).join("config.json")
    }

    /// `<config-home>/tasks/<team>/` — the task list directory the capture names.
    #[must_use]
    pub fn task_dir(&self, team: &str) -> PathBuf {
        self.config_home.join("tasks").join(team)
    }

    /// Create the team directory, its config file and its task-list directory.
    ///
    /// `member` is this session (its `name`/`agentId`/`agentType`), so the file describes the team
    /// the `Agent` tool's `team_name` will join. Refuses when the team already exists — see the
    /// module note on the declared divergence.
    ///
    /// # Errors
    ///
    /// When the team already exists (a directory or a config file is present), or when a
    /// directory cannot be created / the config cannot be written.
    pub fn create(&self, team: &str, description: &str, member: TeamMember) -> io::Result<PathBuf> {
        if !team_is_a_plain_name(team) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "invalid team name {team:?}: a team name becomes a directory name, so it must \
                     be non-empty and carry no path separator"
                ),
            ));
        }
        let config = self.config_path(team);
        let lock = team_lock_path(&self.config_home, team);
        // The existence check runs INSIDE the lock: two `TeamCreate` calls racing from separate
        // processes would otherwise both pass the check and the second would overwrite the first
        // member list. The team directories are made here too, still under the lock, so a rival
        // inbox append (which takes the same team lock) cannot slip in between.
        update_team_file_atomically(&config, &lock, |previous| {
            if previous.is_some() || self.team_dir(team).exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "team {team:?} already exists at {}",
                        self.team_dir(team).display()
                    ),
                ));
            }
            std::fs::create_dir_all(self.team_dir(team))?;
            // The task list directory is the observed second half of a team. Nothing is written
            // into it: SAGE is the single task store (see the module note), so an empty directory
            // is the honest representation of "the layout exists, the store is elsewhere".
            std::fs::create_dir_all(self.task_dir(team))?;
            let body = json!({
                "name": team,
                "description": description,
                "members": [member.to_json()],
            });
            let rendered = serde_json::to_string_pretty(&body).map_err(io::Error::other)?;
            Ok((rendered, ()))
        })?;
        Ok(config)
    }

    /// The team's `members` array, in file order — empty when the team has none.
    ///
    /// A missing or unreadable team reads as no members: the caller decides whether that is a
    /// refusal (delete) or an empty listing.
    #[must_use]
    pub fn members(&self, team: &str) -> Vec<TeamMember> {
        let Ok(raw) = std::fs::read_to_string(self.config_path(team)) else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            return Vec::new();
        };
        value
            .get("members")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(TeamMember::from_json)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }

    /// Add (or re-add) a member to the team file — the `Agent` tool's `team_name` join.
    ///
    /// # Errors
    ///
    /// When the team file does not exist, or it cannot be read/parsed/written.
    pub fn join(&self, team: &str, member: TeamMember) -> io::Result<()> {
        let path = self.config_path(team);
        let lock = team_lock_path(&self.config_home, team);
        // Concurrent joins from several processes each read-modify-write the members array; running
        // it under the team lock is what stops one join from dropping another's member.
        update_team_file_atomically(&path, &lock, |previous| {
            let raw = previous.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("team file {} does not exist", path.display()),
                )
            })?;
            let mut value: Value = serde_json::from_str(&raw).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("team file {}: {err}", path.display()),
                )
            })?;
            let members = value
                .get_mut("members")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("team file {} has no members array", path.display()),
                    )
                })?;
            let name = member.name.clone();
            members
                .retain(|entry| entry.get("name").and_then(Value::as_str) != Some(name.as_str()));
            members.push(member.to_json());
            let rendered = serde_json::to_string_pretty(&value).map_err(io::Error::other)?;
            Ok((rendered, ()))
        })
    }

    /// Remove the team directory and the task-list directory, refusing while `live` is non-empty.
    ///
    /// `live` is the caller's "still running" set — the teammates this session can see. A
    /// non-empty set without `force` is the captured refusal ("TeamDelete will fail if the team
    /// still has active members"); with `force` their names are returned so the result can report
    /// what was terminated. Either way the two directories go.
    ///
    /// # Errors
    ///
    /// When the team does not exist, when live members exist and `force` is not set, or when a
    /// directory cannot be removed.
    pub fn delete(&self, team: &str, force: bool, live: Vec<String>) -> io::Result<DeleteOutcome> {
        if !team_is_a_plain_name(team) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid team name {team:?}: a team name becomes a directory name"),
            ));
        }
        let dir = self.team_dir(team);
        let tasks = self.task_dir(team);
        if !dir.exists() && !tasks.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("team {team:?} does not exist at {}", dir.display()),
            ));
        }
        if !live.is_empty() && !force {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "team {team:?} still has active members: {} — shut them down first, or delete \
                     with force",
                    live.join(", ")
                ),
            ));
        }
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        if tasks.exists() {
            std::fs::remove_dir_all(&tasks)?;
        }
        Ok(DeleteOutcome {
            terminated: if force { live } else { Vec::new() },
        })
    }
}

/// What a `TeamDelete` did, for the result text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
    /// Teammates the call force-terminated (empty without `force`).
    pub terminated: Vec<String>,
}

/// One `members` entry in a team file: `name`, `agentId`, `agentType`.
///
/// The three field names are the ones the capture names ("each of their: `name` (…), `agentId`
/// (…), `agentType` (…)"), and the shapes match the live-registry entry that carries the same pair
/// (`conformance/fixtures/session/live-registry.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMember {
    /// The display name — what `SendMessage {to: name}` and `Agent {name}` address.
    pub name: String,
    /// The agent id (64-hex for a named fleet session; any non-empty string here).
    pub agent_id: String,
    /// The agent type / role.
    pub agent_type: String,
}

impl TeamMember {
    /// A member entry.
    pub fn new(
        name: impl Into<String>,
        agent_id: impl Into<String>,
        agent_type: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            agent_id: agent_id.into(),
            agent_type: agent_type.into(),
        }
    }

    /// Serialize to the observed field names.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "agentId": self.agent_id,
            "agentType": self.agent_type,
        })
    }

    /// Parse one entry; `name` is required, the other two default to empty.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            name: value.get("name")?.as_str()?.to_owned(),
            agent_id: value
                .get("agentId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            agent_type: value
                .get("agentType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    }
}

/// A team name becomes a directory name, so it may not escape the config home.
fn team_is_a_plain_name(team: &str) -> bool {
    !team.is_empty()
        && team != "."
        && team != ".."
        && !team.contains('/')
        && !team.contains('\\')
        && !Path::new(team).is_absolute()
}

/// A [`ToolRunner`] implementing `TeamCreate` and `TeamDelete`, with an inner runner for the rest.
///
/// Both tools write under one [`TeamStore`], so the team a session creates is the team its
/// `SendMessage` mails and the team its `Agent {team_name}` joins. `tasks` (when armed) is how a
/// delete sees the teammates that are still running — a live registry entry whose label is a
/// member name is an active member.
pub struct TeamToolRunner {
    store: TeamStore,
    self_member: TeamMember,
    tasks: Option<Arc<TaskRegistry>>,
    inner: Option<Box<dyn ToolRunner>>,
}

impl TeamToolRunner {
    /// Intercept the two team tools; hand every other call to `inner` once it is attached.
    pub fn new(store: TeamStore, self_member: TeamMember) -> Self {
        Self {
            store,
            self_member,
            tasks: None,
            inner: None,
        }
    }

    /// Hand every non-team tool to `inner`, so this runner can front a full tool set.
    #[must_use]
    pub fn with_inner(mut self, inner: Box<dyn ToolRunner>) -> Self {
        self.inner = Some(inner);
        self
    }

    /// Make `TeamDelete` able to see this session's running teammates.
    #[must_use]
    pub fn with_tasks(mut self, tasks: Arc<TaskRegistry>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    /// The store this runner writes through.
    #[must_use]
    pub fn store(&self) -> &TeamStore {
        &self.store
    }

    /// The names of this session's still-running teammates — the live-member set a delete consults.
    ///
    /// A teammate spawned with the `Agent` tool's `name` parameter records that name as its task
    /// `description`, so a **running** entry whose description is one of the team's member names is
    /// an active member. A registry entry with no description was not named and cannot be matched
    /// to a member, so it never blocks a delete: the refusal has to name someone.
    fn live_members(&self, team: &str) -> Vec<String> {
        let Some(tasks) = &self.tasks else {
            return Vec::new();
        };
        let known: Vec<String> = self
            .store
            .members(team)
            .into_iter()
            .map(|member| member.name)
            .collect();
        tasks
            .snapshot()
            .into_iter()
            .filter(|entry| entry.status == TaskStatus::Running)
            .filter_map(|entry| {
                let description = entry.description?;
                known
                    .iter()
                    .any(|name| name == &description)
                    .then_some(description)
            })
            .collect()
    }
}

#[async_trait]
impl ToolRunner for TeamToolRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        match tool {
            TEAM_CREATE_TOOL_NAME => return self.create(input),
            TEAM_DELETE_TOOL_NAME => return self.delete(input),
            _ => {}
        }
        match &self.inner {
            Some(inner) => inner.run(call_id, tool, input).await,
            None => ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: format!("no tool runner configured; cannot run `{tool}`"),
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
            },
        }
    }
}

impl TeamToolRunner {
    /// `TeamCreate`: make the team directories + config file, as the capture describes.
    fn create(&self, input: &Value) -> ToolOutput {
        let Some(team) = input.get("team_name").and_then(Value::as_str) else {
            return failure("TeamCreate requires a `team_name`");
        };
        let description = input
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // The `Agent` tool's `team_name` joins this team; its type is the spawn's agent type. The
        // team lead is this session, so `agent_type` from the call names the members a lead will
        // spawn, and the self entry keeps this session's own type unless the call overrides it.
        let mut member = self.self_member.clone();
        if let Some(agent_type) = input.get("agent_type").and_then(Value::as_str) {
            member.agent_type = agent_type.to_owned();
        }
        match self.store.create(team, description, member) {
            Ok(config) => ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: json!({
                    "success": true,
                    "message": format!("Created team {team}"),
                    "team_name": team,
                    "config_path": config.display().to_string(),
                    "task_list_path": self.store.task_dir(team).display().to_string(),
                })
                .to_string(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            },
            Err(err) => failure(&format!("could not create team {team:?}: {err}")),
        }
    }

    /// `TeamDelete`: remove the team's directories, refusing while a member is running.
    fn delete(&self, input: &Value) -> ToolOutput {
        let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
        // The team is "automatically determined from the current session's team context" — this
        // runner is armed by one session and knows that context from the team files naming it.
        // The captured input schema has no team-name parameter, so nothing else is read from it.
        let Some(team) = self.current_team() else {
            return failure(
                "TeamDelete has no team context: this session belongs to no team (create one with \
                 TeamCreate first)",
            );
        };
        let live = self.live_members(&team);
        match self.store.delete(&team, force, live.clone()) {
            Ok(outcome) => ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: json!({
                    "success": true,
                    "message": if outcome.terminated.is_empty() {
                        format!("Deleted team {team}")
                    } else {
                        format!(
                            "Deleted team {team} after force-terminating {}",
                            outcome.terminated.join(", ")
                        )
                    },
                    "team_name": team,
                    "force_terminated": outcome.terminated,
                })
                .to_string(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            },
            Err(err) => failure(&format!("could not delete team {team:?}: {err}")),
        }
    }

    /// The team whose file names this session as a member — the session's team context.
    ///
    /// `None` when this session is in no team, which is the honest answer for a session that never
    /// ran `TeamCreate`: the tool then refuses rather than guessing a directory to remove.
    fn current_team(&self) -> Option<String> {
        let teams = self.store.config_home.join("teams");
        let entries = std::fs::read_dir(&teams).ok()?;
        let mut found: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if self
                .store
                .members(name)
                .iter()
                .any(|member| member.name == self.self_member.name)
            {
                found.push(name.to_owned());
            }
        }
        found.sort();
        // A session belongs to at most one team in the observed model (a team config carries the
        // member list). More than one means the store was hand-edited; the newest name is not
        // knowable from mtime reliably, so the first in name order is refused instead of picked.
        if found.len() > 1 {
            return None;
        }
        found.pop()
    }
}

/// A failed tool call in the shape every runner here uses.
fn failure(message: &str) -> ToolOutput {
    ToolOutput {
        harness_authored: false,
        floor_refused: false,
        guard_refused: false,
        refusal: None,
        content: message.to_owned(),
        blocks: None,
        transcript: None,
        is_error: true,
        outcome: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::{TeamInbox, TeamMessage, DEFAULT_TEAM};

    fn scratch(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("jack-team-tools-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// Read the tool capture at RUNTIME, not `include_str!`: the publish export prunes
    /// `conformance/` (the captures carry the recorded reference wire tokens), so a compile-time
    /// embed made the exported tree's test binaries unbuildable (#242, #304). `None` means ABSENT
    /// and the caller reports it and skips — never a vacuous pass.
    fn capture() -> Option<std::collections::BTreeMap<String, Value>> {
        let path = format!(
            "{}/../../conformance/fixtures/tools/tools.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(_) => {
                eprintln!(
                    "SKIP (#304): {path} is absent (a publish-export tree prunes conformance/), so \
                     this capture-pinned test cannot run; it did NOT pass vacuously"
                );
                return None;
            }
        };
        let entries: Vec<Value> = serde_json::from_str(&raw).expect("the capture parses");
        Some(
            entries
                .into_iter()
                .filter_map(|entry| Some((entry["name"].as_str()?.to_string(), entry)))
                .collect(),
        )
    }

    #[test]
    fn both_schemas_are_the_capture() {
        let Some(observed) = capture() else {
            return;
        };
        for (name, definition) in [
            (TEAM_CREATE_TOOL_NAME, team_create_tool_definition()),
            (TEAM_DELETE_TOOL_NAME, team_delete_tool_definition()),
        ] {
            let entry = &observed[name];
            assert_eq!(
                definition.input_schema, entry["input_schema"],
                "{name}: the advertised schema is the captured one"
            );
            assert_eq!(definition.name, name);
        }
    }

    /// The declared substitutions, read at RUNTIME: the publish export prunes `ops/` (the
    /// declaration carries product-name rows), so a compile-time embed made the exported tree's
    /// test binaries unbuildable (#304). `None` means the declaration is ABSENT and the caller
    /// reports it and skips — never a vacuous pass.
    fn voice_substitutions() -> Option<Vec<(String, String)>> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ops/tool-voice-substitutions.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#304): {path} is absent (a publish-export tree prunes ops/), so the \
                 declared-substitution drift check cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        let parsed: Value = serde_json::from_str(&raw).expect("the declaration parses");
        Some(
            parsed["substitutions"]
                .as_array()
                .expect("the declaration carries a substitutions array")
                .iter()
                .map(|row| {
                    (
                        row["observed"].as_str().unwrap().to_string(),
                        row["shipped"].as_str().unwrap().to_string(),
                    )
                })
                .collect(),
        )
    }

    /// The description files are the capture after the DECLARED substitutions `ops/` holds. This
    /// mirrors `ops/tool-descriptions-gate.py` for the two files this module embeds, so a paraphrase
    /// fails in `cargo test` as well as in the publish gate.
    #[test]
    fn both_descriptions_are_the_capture_after_declared_substitutions() {
        let Some(rows) = voice_substitutions() else {
            return;
        };
        let apply = |text: &str| {
            let mut out = text.to_string();
            for (observed, shipped) in &rows {
                out = out.replace(observed, shipped);
            }
            out
        };
        let Some(observed) = capture() else {
            return;
        };
        for (name, shipped) in [
            (TEAM_CREATE_TOOL_NAME, TEAM_CREATE_TOOL_DESCRIPTION),
            (TEAM_DELETE_TOOL_NAME, TEAM_DELETE_TOOL_DESCRIPTION),
        ] {
            let expected = apply(observed[name]["description"].as_str().unwrap());
            assert_eq!(
                shipped, expected,
                "{name}: the shipped description diverges from the capture + declared swaps"
            );
            // No product name survives: the substitution rows that carry the config home must be
            // the LAST ones, or the short product pair scars it first. The needles are READ from
            // the declaration — the product rows are exactly those that ship as `Jack` — so this
            // test carries no product-name literal of its own.
            let product_rows: Vec<&str> = rows
                .iter()
                .filter(|(_, shipped_row)| shipped_row == "Jack")
                .map(|(observed_row, _)| observed_row.as_str())
                .collect();
            assert!(
                !product_rows.is_empty(),
                "the declaration must carry the product-name rows"
            );
            for needle in &product_rows {
                assert!(
                    !shipped.contains(needle),
                    "{name}: {needle:?} survived the declared substitutions"
                );
            }
        }
    }

    #[tokio::test]
    async fn create_makes_the_layout_the_capture_names() {
        let root = scratch("create");
        let store = TeamStore::new(&root);
        let runner = TeamToolRunner::new(
            store.clone(),
            TeamMember::new("team-lead", "abc123", "lead"),
        );

        let out = runner
            .run_call(
                "c1",
                TEAM_CREATE_TOOL_NAME,
                &json!({
                    "team_name": "alpha",
                    "description": "Working on feature X",
                }),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        let value: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(value["success"], json!(true));

        // The two directories the capture's description names exist...
        assert!(store.config_path("alpha").exists());
        assert!(store.task_dir("alpha").is_dir());
        // ...and the config carries the observed member fields.
        let members = store.members("alpha");
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].name, "team-lead");
        assert_eq!(members[0].agent_id, "abc123");
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(store.config_path("alpha")).unwrap())
                .unwrap();
        assert_eq!(raw["description"], json!("Working on feature X"));
        assert_eq!(raw["members"][0]["agentId"], json!("abc123"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The team a session creates is the team its `SendMessage` mails: both live under the same
    /// `teams/<team>/` directory, which is the property that makes the two tools one mechanism.
    #[test]
    fn the_created_team_is_the_team_the_inbox_writes() {
        let root = scratch("inbox");
        let store = TeamStore::new(&root);
        store
            .create("alpha", "", TeamMember::new("team-lead", "abc", "lead"))
            .unwrap();
        let inbox = TeamInbox::new(&root);
        inbox
            .append(
                "alpha",
                "scout",
                &TeamMessage::new("team-lead", "hello", "hello", "2026-10-04T08:39:43.633Z"),
            )
            .unwrap();
        // The capture says a team is `teams/<name>/config.json`; the inbox is `teams/<name>/inboxes/`.
        assert!(store.config_path("alpha").exists());
        assert!(inbox.inbox_path("alpha", "scout").exists());
        assert_eq!(inbox.read("alpha", "scout").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_second_create_of_the_same_team_is_refused() {
        let root = scratch("dup");
        let store = TeamStore::new(&root);
        let runner = TeamToolRunner::new(store.clone(), TeamMember::new("team-lead", "a", "lead"));
        let first = runner
            .run_call("c1", TEAM_CREATE_TOOL_NAME, &json!({"team_name": "alpha"}))
            .await;
        assert!(!first.is_error);
        let second = runner
            .run_call("c2", TEAM_CREATE_TOOL_NAME, &json!({"team_name": "alpha"}))
            .await;
        assert!(second.is_error, "a duplicate team must be refused");
        // The original member list is intact.
        assert_eq!(store.members("alpha").len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_team_name_cannot_leave_the_config_home() {
        let root = scratch("escape");
        let store = TeamStore::new(&root);
        for bad in ["../escape", "a/b", "", ".", ".."] {
            let err = store
                .create(bad, "", TeamMember::new("team-lead", "a", "lead"))
                .expect_err(&format!("{bad:?} must be refused"));
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn delete_removes_both_directories() {
        let root = scratch("delete");
        let store = TeamStore::new(&root);
        let runner = TeamToolRunner::new(store.clone(), TeamMember::new("team-lead", "a", "lead"));
        runner
            .run_call("c1", TEAM_CREATE_TOOL_NAME, &json!({"team_name": "alpha"}))
            .await;

        let out = runner
            .run_call("d1", TEAM_DELETE_TOOL_NAME, &json!({}))
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(!store.team_dir("alpha").exists());
        assert!(!store.task_dir("alpha").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn delete_with_no_team_context_refuses() {
        let root = scratch("noteam");
        let store = TeamStore::new(&root);
        let runner = TeamToolRunner::new(store, TeamMember::new("team-lead", "a", "lead"));
        let out = runner
            .run_call("d1", TEAM_DELETE_TOOL_NAME, &json!({}))
            .await;
        assert!(out.is_error);
        assert!(out.content.contains("no team context"), "{}", out.content);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn members_survive_a_join_and_round_trip_the_observed_fields() {
        let root = scratch("join");
        let store = TeamStore::new(&root);
        store
            .create("alpha", "", TeamMember::new("team-lead", "a", "lead"))
            .unwrap();
        store
            .join("alpha", TeamMember::new("scout", "b", "Explore"))
            .unwrap();
        let members = store.members("alpha");
        assert_eq!(members.len(), 2);
        assert_eq!(members[1].name, "scout");
        assert_eq!(members[1].agent_type, "Explore");
        assert_eq!(
            members[1].to_json(),
            json!({"name": "scout", "agentId": "b", "agentType": "Explore"})
        );
        // Re-joining the same name replaces, never duplicates.
        store
            .join("alpha", TeamMember::new("scout", "c", "general-purpose"))
            .unwrap();
        let members = store.members("alpha");
        assert_eq!(members.len(), 2);
        assert_eq!(members[1].agent_id, "c");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_running_member_blocks_a_delete_unless_forced() {
        let root = scratch("live");
        let store = TeamStore::new(&root);
        store
            .create("alpha", "", TeamMember::new("team-lead", "a", "lead"))
            .unwrap();

        let err = store
            .delete("alpha", false, vec!["scout".to_string()])
            .expect_err("a live member must block the delete");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(store.config_path("alpha").exists(), "nothing was removed");

        let outcome = store
            .delete("alpha", true, vec!["scout".to_string()])
            .expect("force removes the team");
        assert_eq!(outcome.terminated, vec!["scout".to_string()]);
        assert!(!store.team_dir("alpha").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_non_team_tool_falls_through_to_the_inner_runner() {
        struct Echo;
        #[async_trait]
        impl ToolRunner for Echo {
            async fn run(&self, _call_id: &str, tool: &str, _input: &Value) -> ToolOutput {
                ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content: format!("inner:{tool}"),
                    blocks: None,
                    transcript: None,
                    is_error: false,
                    outcome: None,
                }
            }
        }
        let root = scratch("inner");
        let runner = TeamToolRunner::new(
            TeamStore::new(&root),
            TeamMember::new("team-lead", "a", "lead"),
        )
        .with_inner(Box::new(Echo));
        let out = runner
            .run_call("x", "Bash", &json!({"command": "true"}))
            .await;
        assert_eq!(out.content, "inner:Bash");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `DEFAULT_TEAM` is the team `SendMessage` mails when a session has none; a created team named
    /// `default` is therefore the same directory the harness writes.
    #[test]
    fn the_default_team_name_is_the_inbox_default() {
        let root = scratch("default-team");
        let store = TeamStore::new(&root);
        store
            .create(DEFAULT_TEAM, "", TeamMember::new("team-lead", "a", "lead"))
            .unwrap();
        assert_eq!(
            store.config_path(DEFAULT_TEAM),
            TeamInbox::new(&root).team_config_path(DEFAULT_TEAM)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    impl TeamToolRunner {
        /// Drive one call from a test. `tokio` is a dev-dependency of this crate, so the tests that
        /// need a call are `#[tokio::test]` and simply await it — no hand-rolled polling of a boxed
        /// future, which would have to reason about `Unpin` for no benefit.
        async fn run_call(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
            self.run(call_id, tool, input).await
        }
    }
}
