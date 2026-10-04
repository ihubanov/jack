//! # jack-skills — the markdown skill loader (issue #67)
//!
//! Discovers **skills** — one directory per skill, each holding a `SKILL.md` — parses their
//! frontmatter, and exposes them for **progressive disclosure**: the model gets a lightweight
//! summary surface (name + description) up front and the full body is loaded **on demand**.
//!
//! ## Observed contract
//!
//! `docs/spec/agents/skills-subagents-teams.md` §1 (fixture `agents/startup-log.txt`):
//! - **Load paths / precedence** (§1.1): `managed` `/etc/claude-code/.claude-local/skills`,
//!   `user` `<config-home>/skills`, `project` `<cwd>/.claude-local/skills` — project is cwd-only.
//! - **Accounting** (§1.2): skills are counted per source, split unconditional/conditional.
//! - **Progressive disclosure** (§1.4): a summary surface up front; bodies on demand.
//! - Layout: a skill lives at `…/skills/<name>/SKILL.md` (`startup-log.txt` header).
//!
//! ## Not reproduced — the malformed-frontmatter rule is *not* yet pinned
//!
//! The exact `SKILL.md` frontmatter schema and the reference's **malformed-frontmatter**
//! handling are **not** in the spec page (§4) or the fixture. Per the operator's directive —
//! and the principle that *a skill that loads when it should not is worse than one that fails
//! loudly* — a malformed `SKILL.md` is **skipped and warned about**, never silently accepted.
//! The precise rule is pending jack-spec's observation (#70); this module's
//! [`Malformed`] variants mark where it will be reconciled. Until then, treat the parsing
//! strictness here as Jack's own policy, not a reproduced behavior.
//!
//! Frontmatter is parsed by a **minimal `key: value` reader** (no YAML dependency), matching the
//! small, flat frontmatter skills use. Rich YAML is out of scope pending the spec.

#![deny(missing_docs)]

use std::fmt;
use std::path::{Path, PathBuf};

/// The filename every skill directory must contain.
pub const SKILL_FILE: &str = "SKILL.md";

/// Which layer a skill was loaded from (spec §1.1). Order is precedence: managed < user < project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillSource {
    /// `/etc/claude-code/.claude-local/skills`.
    Managed,
    /// `<config-home>/skills`.
    User,
    /// `<cwd>/.claude-local/skills` (cwd only).
    Project,
}

impl SkillSource {
    /// The lowercase label used in the reference's accounting line (spec §1.2).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SkillSource::Managed => "managed",
            SkillSource::User => "user",
            SkillSource::Project => "project",
        }
    }
}

/// A fully parsed skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The skill's name (frontmatter `name`; falls back to the directory name — see [`parse`]).
    pub name: String,
    /// A one-line description (frontmatter `description`; empty if absent).
    pub description: String,
    /// The markdown **body** after the frontmatter — the part disclosed on demand (§1.4).
    pub body: String,
    /// Which layer it came from.
    pub source: SkillSource,
    /// The `SKILL.md` path it was read from.
    pub path: PathBuf,
}

/// Why a `SKILL.md` was **rejected** and skipped.
///
/// A malformed skill is *skipped*, not accepted ([module docs](self)). The variants mark the
/// cases; the exact reference rule is pending jack-spec (#70).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Malformed {
    /// The document does not open with a `---` frontmatter fence.
    NoFrontmatter,
    /// The opening fence was never closed by a second `---`.
    UnterminatedFrontmatter,
    /// A frontmatter line was not a `key: value` pair.
    BadFrontmatterLine(String),
    /// No usable `name` (frontmatter `name` absent/empty **and** no directory name).
    MissingName,
}

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Malformed::NoFrontmatter => write!(f, "no `---` frontmatter"),
            Malformed::UnterminatedFrontmatter => {
                write!(f, "unterminated frontmatter (no closing `---`)")
            }
            Malformed::BadFrontmatterLine(l) => write!(f, "malformed frontmatter line: {l:?}"),
            Malformed::MissingName => write!(f, "no `name`"),
        }
    }
}

/// Parse a `SKILL.md` document into a [`Skill`].
///
/// `fallback_name` is the skill's **directory name**; it is used when frontmatter has no `name`
/// (the layout is `<dir>/SKILL.md`, so the directory is a reasonable name source — pinned by
/// jack-spec). Returns [`Malformed`] for anything that must be **skipped**.
pub fn parse(
    content: &str,
    path: &Path,
    source: SkillSource,
    fallback_name: &str,
) -> Result<Skill, Malformed> {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = text.lines();

    // Frontmatter must open with a `---` line.
    match lines.next() {
        Some(l) if l.trim_end() == "---" => {}
        _ => return Err(Malformed::NoFrontmatter),
    }

    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(Malformed::BadFrontmatterLine(line.to_string()));
        };
        let value = v.trim().trim_matches('"').to_string();
        match k.trim() {
            "name" => name = Some(value),
            "description" => description = value,
            // Unknown keys are tolerated (forward-compatible); the pinned key set is pending #70.
            _ => {}
        }
    }
    if !closed {
        return Err(Malformed::UnterminatedFrontmatter);
    }

    let name = name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    if name.is_empty() {
        return Err(Malformed::MissingName);
    }

    // The rest is the body, disclosed on demand.
    let body = lines.collect::<Vec<_>>().join("\n");

    Ok(Skill {
        name,
        description,
        body,
        source,
        path: path.to_path_buf(),
    })
}

/// One warning emitted while discovering skills (a malformed skill that was skipped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// The `SKILL.md` that was skipped.
    pub path: PathBuf,
    /// Why it was skipped.
    pub reason: Malformed,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "skipping malformed skill {}: {}",
            self.path.display(),
            self.reason
        )
    }
}

/// The discovered skills plus any skip warnings — the result of a load pass.
#[derive(Debug, Clone, Default)]
pub struct SkillSet {
    skills: Vec<Skill>,
    warnings: Vec<Warning>,
}

impl SkillSet {
    /// The loaded skills, in discovery order.
    #[must_use]
    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }

    /// The malformed skills that were **skipped** (never accepted).
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Look up a skill by name — the on-demand path (§1.4).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|s| s.name == name)
    }

    /// The lightweight summary surface handed to the model up front (§1.4):
    /// `(name, description)` pairs, no bodies.
    #[must_use]
    pub fn summaries(&self) -> Vec<(&str, &str)> {
        self.skills
            .iter()
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect()
    }

    /// How many skills loaded from a given layer (spec §1.2 per-source accounting).
    #[must_use]
    pub fn count_from(&self, source: SkillSource) -> usize {
        self.skills.iter().filter(|s| s.source == source).count()
    }

    /// How many skills loaded in total.
    #[must_use]
    pub fn len(&self) -> usize {
        self.skills.len()
    }

    /// Whether no skill loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

/// Discover skills under one root: every **immediate subdirectory** containing a `SKILL.md`
/// is a skill (layout per `startup-log.txt`). Malformed skills are skipped and warned.
///
/// A missing root is not an error — it simply contributes no skills (the reference logs a
/// missing-directory `rg error`, not a failure: `startup-log.txt`).
pub fn discover_root(root: &Path, source: SkillSource) -> SkillSet {
    let mut set = SkillSet::default();
    let Ok(entries) = std::fs::read_dir(root) else {
        return set; // absent/unreadable root → no skills
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort(); // deterministic order

    for dir in dirs {
        let skill_md = dir.join(SKILL_FILE);
        let Ok(content) = std::fs::read_to_string(&skill_md) else {
            continue; // a dir without SKILL.md is not a skill
        };
        let fallback = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match parse(&content, &skill_md, source, &fallback) {
            Ok(skill) => set.skills.push(skill),
            Err(reason) => set.warnings.push(Warning {
                path: skill_md,
                reason,
            }),
        }
    }
    set
}

/// Discover skills across the three layers, in precedence order (spec §1.1):
/// `managed`, `user`, `project`. Later layers do not overwrite earlier ones here — the
/// conflict rule for duplicate names is pending jack-spec (#70); all are returned and the
/// caller decides.
#[must_use]
pub fn discover_layers(managed: &Path, user: &Path, project: &Path) -> SkillSet {
    let mut out = SkillSet::default();
    for (root, source) in [
        (managed, SkillSource::Managed),
        (user, SkillSource::User),
        (project, SkillSource::Project),
    ] {
        let s = discover_root(root, source);
        out.skills.extend(s.skills);
        out.warnings.extend(s.warnings);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "jack-skills-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn write_skill(root: &Path, name: &str, content: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SKILL_FILE), content).unwrap();
    }

    #[test]
    fn a_valid_skill_parses_with_frontmatter_and_body() {
        let src = "---\nname: demo\ndescription: A demo skill\nextra: ignored\n---\n\n# Demo\n\nDo the thing.\n";
        let skill = parse(
            src,
            Path::new("/x/demo/SKILL.md"),
            SkillSource::Project,
            "demo",
        )
        .unwrap();
        assert_eq!(skill.name, "demo");
        assert_eq!(skill.description, "A demo skill");
        assert!(skill.body.contains("# Demo"), "body={:?}", skill.body);
        assert_eq!(skill.source, SkillSource::Project);
    }

    #[test]
    fn name_falls_back_to_the_directory() {
        let src = "---\ndescription: no name here\n---\nbody\n";
        let skill = parse(
            src,
            Path::new("/x/fallback-dir/SKILL.md"),
            SkillSource::User,
            "fallback-dir",
        )
        .unwrap();
        assert_eq!(skill.name, "fallback-dir");
    }

    #[test]
    fn malformed_frontmatter_is_rejected() {
        // No fence.
        assert_eq!(
            parse(
                "# no frontmatter\n",
                Path::new("/p"),
                SkillSource::Project,
                "p"
            ),
            Err(Malformed::NoFrontmatter)
        );
        // Unterminated.
        assert_eq!(
            parse("---\nname: x\n", Path::new("/p"), SkillSource::Project, "p"),
            Err(Malformed::UnterminatedFrontmatter)
        );
        // A non `key: value` line.
        assert!(matches!(
            parse(
                "---\nnot a pair\n---\n",
                Path::new("/p"),
                SkillSource::Project,
                "p"
            ),
            Err(Malformed::BadFrontmatterLine(_))
        ));
    }

    #[test]
    fn discovery_loads_valid_and_skips_malformed_loudly() {
        let root = tmp("discover");
        write_skill(
            &root,
            "good",
            "---\nname: good\ndescription: ok\n---\nbody\n",
        );
        write_skill(&root, "bad", "no frontmatter at all\n");
        // A directory without SKILL.md is ignored (not an error).
        std::fs::create_dir_all(root.join("notaskill")).unwrap();

        let set = discover_root(&root, SkillSource::Project);
        assert_eq!(set.len(), 1, "only the valid skill loads");
        assert_eq!(set.get("good").unwrap().description, "ok");
        assert_eq!(
            set.warnings().len(),
            1,
            "the malformed skill is skipped, with a warning"
        );
        assert!(set.warnings()[0]
            .to_string()
            .contains("skipping malformed skill"));
        assert_eq!(set.count_from(SkillSource::Project), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_root_contributes_no_skills_and_no_error() {
        let set = discover_root(&tmp("absent-root"), SkillSource::Managed);
        assert!(set.is_empty());
        assert!(set.warnings().is_empty());
    }

    #[test]
    fn summaries_carry_no_bodies() {
        let root = tmp("summary");
        write_skill(
            &root,
            "s1",
            "---\nname: s1\ndescription: first\n---\nSECRET BODY\n",
        );
        let set = discover_root(&root, SkillSource::User);
        let summaries = set.summaries();
        assert_eq!(summaries, vec![("s1", "first")]);
        assert!(set.get("s1").unwrap().body.contains("SECRET BODY"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
