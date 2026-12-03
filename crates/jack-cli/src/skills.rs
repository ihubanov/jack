//! Discovered skills → the text the model is sent, and the `Skill` tool that loads a body (#187,
//! #502).
//!
//! The skills loader (`jack-skills`, #67/#176) discovers skills across the compiled-in **bundled**
//! layer, the managed/user/project on-disk layers, and each session plugin root's `skills/`
//! directory (#282, namespaced `<plugin>:<skill>`). Until #187 nothing in turn construction read
//! them — only `--dump-skills` did — so the two skills Jack ships were compiled into the binary and
//! invisible to the model.
//!
//! ## Progressive disclosure (#502)
//!
//! The prompt carries a **catalog only**: each skill's name and description, no body. The body is
//! loaded **on demand** by the [`SkillTool`], which returns it as the tool result for that turn.
//! This is the same shape #305 uses for deferred tools — a cheap summary up front, the full text
//! only when the model asks for it. See `docs/spec/skills/skill-loader.md` §1.4.
//!
//! Before #502 the section carried every body up front, so every discovered skill occupied prompt
//! space whether or not the turn ever used it. That was a declared divergence from the observed
//! contract; this module now follows the observed contract instead.
//!
//! The section is appended by [`crate::session_facts::compose`] to whatever base system prompt a
//! turn sends — the assembled prompt, or a `--system-prompt` / `--append-system-prompt` override
//! (#155 S1). It is **empty** when nothing is discovered, so the base prompt is unchanged.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jack_skills::SkillSet;
use jack_tools::{Outcome, Tool, ToolContext};
use serde_json::{json, Value};

/// The tool's registered name — the name the model calls to load a skill body.
pub(crate) const SKILL_TOOL_NAME: &str = "Skill";

/// The three on-disk skill layers for a session, in precedence order (spec §1.1): managed, user,
/// project. `bundled` is not a path — it is compiled in.
#[must_use]
pub(crate) fn layer_paths(config_home: &Path, cwd: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (
        jack_config::managed_content_dir().join("skills"),
        config_home.join("skills"),
        cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills"),
    )
}

/// Every skill visible to this session (#67/#176, #282): the compiled-in bundled set, the
/// managed/user/project on-disk layers, then each `--plugin-dir` root's `skills/` directory.
///
/// A plugin skill is named `<plugin>:<skill>` (spec §2.7's namespaced display form) and carries
/// [`jack_skills::SkillSource::Plugin`], so the prefix — not a precedence rule — keeps it distinct
/// from a layer skill of the same bare name (§2.6 applied to non-agent kinds).
#[must_use]
pub(crate) fn discovered(config_home: &Path, cwd: &Path, plugin_dirs: &[PathBuf]) -> SkillSet {
    let (managed, user, project) = layer_paths(config_home, cwd);
    let mut set = jack_skills::discover_layers(&managed, &user, &project);
    for root in plugin_dirs {
        let Some(plugin) = crate::plugin_cmd::plugin_name(root) else {
            continue;
        };
        set = set.merged(jack_skills::discover_plugin(root, &plugin));
    }
    set
}

/// The `## Skills` catalog to **append** to the base system prompt — empty when no skill is
/// discovered, so an unskilled session sends exactly the base prompt it sent before #187.
///
/// Every entry is `- <name> — <description>`; a body is never included (#502). The model asks for
/// one with the [`SkillTool`].
#[must_use]
pub(crate) fn skills_section(config_home: &Path, cwd: &Path, plugin_dirs: &[PathBuf]) -> String {
    catalog_section(&discovered(config_home, cwd, plugin_dirs))
}

/// Render the catalog for an already-discovered [`SkillSet`].
///
/// Split out of [`skills_section`] so the body-absence property is testable as a value, without a
/// session or a live launch.
#[must_use]
pub(crate) fn catalog_section(set: &SkillSet) -> String {
    if set.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n## Skills\n\nThe following skills are available. Each is listed by name and \
         description only; call the `Skill` tool with a skill's name to load its full \
         instructions when it fits the task.\n",
    );
    for (name, description) in set.summaries() {
        out.push_str(&format!("\n- {name}"));
        if !description.trim().is_empty() {
            out.push_str(&format!(" — {description}"));
        }
        out.push('\n');
    }
    out
}

/// The `Skill` tool (#502): load one skill's body by name.
///
/// Registered by each live launch with the session's discovered set, so a name resolves against
/// exactly the skills the prompt catalog advertised. The body comes back as the tool result — that
/// is the on-demand application: it enters the conversation for this turn and only this turn.
pub(crate) struct SkillTool {
    skills: Arc<SkillSet>,
    /// #744: this session's agent-type roster — the built-ins plus its `--plugin-dir` agents.
    ///
    /// The `Skill` tool answers "no skill named X" for a name it does not hold, and before this the
    /// answer was the same whether X was a typo or an **agent** the session could actually spawn.
    /// That is the incident: the model called `Skill` with an agent's name, read a bare "no skill
    /// named X", and retried instead of switching tools. Holding the roster lets the error say which
    /// tool resolves the name.
    ///
    /// Empty by default (see `new`), which is the "no roster is known here" case — an embedder,
    /// a `--invoke-tool` surface with no plugin roots, or a unit test — and the pre-#744 wording is
    /// kept exactly there.
    agent_names: Vec<String>,
}

impl SkillTool {
    /// A tool over `skills`, with no agent roster (#744 keeps the old wording).
    ///
    /// Test-only since #744: every shipped surface arms the roster through
    /// [`Self::with_agent_names`], so leaving this reachable in a product build would be dead code
    /// (and a clippy `-D warnings` failure). The unit tests use it for the unarmed shape.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new(skills: Arc<SkillSet>) -> Self {
        Self {
            skills,
            agent_names: Vec::new(),
        }
    }

    /// A tool over `skills`, armed with this session's agent roster so a misnamed `Skill` call can
    /// point at the `Agent` tool (#744).
    #[must_use]
    pub(crate) fn with_agent_names(skills: Arc<SkillSet>, agent_names: Vec<String>) -> Self {
        Self {
            skills,
            agent_names,
        }
    }
}

/// #744: the skill names an `Agent` call is checked against — built from the same discovered set
/// the `Skill` tool resolves against, so the catalog the prompt advertises and the names a redirect
/// knows cannot drift.
#[must_use]
// Its two callers are the live launch (`turn.rs`, `live-transport`) and the interactive launch
// (`interactive.rs`, `tui`). Neither is on in a default build, and clippy runs `-D warnings`, so the
// "no launch compiled" shape would otherwise fail as dead code — the same reason `gc.rs`
// carries it rather than an unconditional allow.
#[cfg_attr(
    not(any(feature = "live-transport", feature = "tui")),
    allow(dead_code)
)]
pub(crate) fn skill_names(skills: &SkillSet) -> Vec<String> {
    skills.skills().iter().map(|s| s.name.clone()).collect()
}

/// #744: the name list a `Skill` call is checked against — the built-ins plus this session's
/// `--plugin-dir` agents, the same roster the agent-type reminder advertises.
///
/// Split out so the two live launches and the `--invoke-tool` surface build it identically; a copy
/// per call site is how the advertised roster and the redirected roster would drift.
#[must_use]
pub(crate) fn agent_names(plugin_agents: &[jack_core::PluginAgent]) -> Vec<String> {
    let mut names: Vec<String> = jack_core::SUBAGENT_TYPES
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    names.extend(plugin_agents.iter().map(|agent| agent.name.clone()));
    names
}

impl std::fmt::Debug for SkillTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillTool")
            .field("skills", &self.skills.len())
            .finish()
    }
}

#[async_trait::async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &str {
        SKILL_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Load a skill's full instructions by name. The ## Skills section of the system prompt \
         lists the available skills by name and description only; call this tool with one of \
         those names to apply its body to the current turn."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The skill to load, exactly as listed in the ## Skills section."
                }
            },
            "required": ["name"]
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(name) = input
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            return Outcome::error("missing `name`");
        };
        let Some(skill) = self.skills.get(name) else {
            // #744: an agent's name is a wrong-TOOL mistake, not a bad name, so it is answered
            // with the tool that resolves it. Checked first: a name the session can spawn should
            // never read as "no such skill".
            if let Some(redirect) = jack_core::agent_name_as_skill(name, &self.agent_names) {
                // The name WAS on the roster — it went to the wrong tool, which is a roster hit on
                // the agent surface, not an improvisation. Logged once, under the surface it names.
                jack_provider::debug::log(&roster_line("agent", name, true));
                return Outcome::error(redirect);
            }
            // #744: a name the catalog does not hold — the improvisation signal a later A/B reads.
            jack_provider::debug::log(&roster_line("skill", name, false));
            let available: Vec<&str> = self
                .skills
                .skills()
                .iter()
                .map(|s| s.name.as_str())
                .collect();
            return Outcome::error(format!(
                "no skill named `{name}`; available: {}",
                available.join(", ")
            ));
        };
        // The `--debug` witness: one line naming the skill and its source layer (#502). With no
        // instrumentation armed this is a no-op (the sink is absent), so the call path is unchanged.
        jack_provider::debug::log(&invocation_line(&skill.name, skill.source.as_str()));
        // #744: the roster-used line, so an A/B can count roster hits against improvisation.
        jack_provider::debug::log(&roster_line("skill", &skill.name, true));
        let body = skill.body.trim();
        if body.is_empty() {
            return Outcome::ok(format!(
                "skill `{}` has no body; description: {}",
                skill.name, skill.description
            ));
        }
        Outcome::ok(body)
    }
}

/// The `--debug` line one skill invocation writes.
///
/// Split out of [`SkillTool::call`] so the CLAIM it makes — which skill was invoked, from which
/// layer — is testable as a value rather than read back out of the process-global log.
#[must_use]
pub(crate) fn invocation_line(name: &str, source: &str) -> String {
    format!("skill-invoked name={name} source={source}")
}

/// #744: the roster-used / roster-miss line, for a later A/B on "did the turn consult the
/// catalogue, or improvise?".
///
/// `hit` is whether the name resolved from the advertised roster. The kind (`skill` or `agent`)
/// is carried so one grep can count both surfaces without knowing which tool wrote the line.
#[must_use]
pub(crate) fn roster_line(kind: &str, name: &str, hit: bool) -> String {
    format!(
        "roster kind={kind} name={name} source={}",
        if hit { "roster" } else { "improvised" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_skills::SkillSource;

    /// #744 item 4: one line per roster decision, in a form a later A/B can count with a single
    /// grep. The `source=` field is the decision, so a hit and a miss are distinguishable without
    /// knowing which tool wrote the line.
    #[test]
    fn the_roster_line_distinguishes_a_hit_from_an_improvisation() {
        assert_eq!(
            roster_line("skill", "probe", true),
            "roster kind=skill name=probe source=roster"
        );
        assert_eq!(
            roster_line("agent", "improvised-type", false),
            "roster kind=agent name=improvised-type source=improvised"
        );
    }

    /// A unique scratch dir under the system temp dir (no `tempfile` dep).
    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "jack-502-skills-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_skill(root: &Path, dir_name: &str, content: &str) {
        let dir = root.join(dir_name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(jack_skills::SKILL_FILE), content).unwrap();
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "c1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
        }
    }

    /// The prompt catalog names a skill and its description and NEVER carries its body (#502).
    /// Fails if the body text leaks in, which is the defect this issue closes.
    #[test]
    fn catalog_names_a_skill_without_its_body() {
        let root = scratch("catalog");
        write_skill(
            &root,
            "demo",
            "---\nname: demo\ndescription: A demo skill.\n---\nSECRET-BODY-502\n",
        );
        let set = jack_skills::discover_root(&root, SkillSource::User);
        let section = catalog_section(&set);
        assert!(
            section.contains("demo"),
            "the skill must be named: {section}"
        );
        assert!(
            section.contains("A demo skill."),
            "the description must be in the catalog: {section}"
        );
        assert!(
            !section.contains("SECRET-BODY-502"),
            "the skill BODY leaked into the prompt catalog: {section}"
        );
        assert!(
            section.contains("`Skill` tool"),
            "the catalog must point the model at the invoker: {section}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Invocation applies the body to the turn — and the debug line names the skill (#502).
    /// Fails if invoking the tool does not return the body.
    #[tokio::test]
    async fn invocation_returns_the_body_and_the_debug_line_names_the_skill() {
        let root = scratch("invoke");
        write_skill(
            &root,
            "demo",
            "---\nname: demo\ndescription: A demo skill.\n---\nSECRET-BODY-502\n",
        );
        let set = jack_skills::discover_root(&root, SkillSource::User);
        assert!(!catalog_section(&set).contains("SECRET-BODY-502"));
        let tool = SkillTool::new(Arc::new(set));
        let out = tool.call(json!({ "name": "demo" }), &ctx()).await;
        match out {
            Outcome::Ok { content, .. } => assert!(
                content.contains("SECRET-BODY-502"),
                "invocation must apply the body, got: {content:?}"
            ),
            other => panic!("expected the body, got {other:?}"),
        }
        let line = invocation_line("demo", "user");
        assert!(line.contains("skill-invoked"), "debug line: {line}");
        assert!(line.contains("name=demo"), "debug line: {line}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn an_unknown_skill_is_a_named_error() {
        let root = scratch("unknown");
        write_skill(
            &root,
            "demo",
            "---\nname: demo\ndescription: d\n---\nbody\n",
        );
        let set = jack_skills::discover_root(&root, SkillSource::User);
        let out = SkillTool::new(Arc::new(set))
            .call(json!({ "name": "nope" }), &ctx())
            .await;
        match out {
            Outcome::Error { message } => {
                assert!(message.contains("no skill named `nope`"), "{message}");
                assert!(
                    message.contains("demo"),
                    "must list what is available: {message}"
                );
            }
            other => panic!("expected an error, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_missing_name_is_refused() {
        let set = SkillSet::default();
        let out = SkillTool::new(Arc::new(set)).call(json!({}), &ctx()).await;
        assert!(matches!(out, Outcome::Error { .. }), "got {out:?}");
    }
}
