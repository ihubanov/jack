//! # jack-skills — the markdown skill loader (issue #67)
//!
//! Discovers **skills** — one directory per skill, each holding a `SKILL.md` — parses their
//! frontmatter, and exposes them for **progressive disclosure**: the model gets a lightweight
//! summary surface (name + description) up front and the full body is loaded **on demand**.
//!
//! ## Observed contract
//!
//! `docs/spec/skills/skill-loader.md` (fixture `skills/skill-loader.json`) and
//! `docs/spec/agents/skills-subagents-teams.md` §1:
//! - **Load paths / precedence** (§1.1): `managed` `/etc/jack/skills`,
//!   `user` `<config-home>/skills`, `project` `<cwd>/.jack/skills` (cwd-only). Jack's own paths
//!   (#153 class 3); the layer *shape* is the observed contract.
//! - Layout: one skill per `<dir>/SKILL.md`.
//! - Frontmatter: a `---`-fenced block with at least `name` and `description` (spec §2).
//! - **Malformed frontmatter is NOT skipped** (spec §3): a probe with a valid, a
//!   no-frontmatter, and an unterminated `SKILL.md` loaded **all three** — no skip, no warning.
//!   `--debug` accounting printed `Loaded 3 unique skills (… user: 3)`.
//! - Progressive disclosure (§1.4): a summary surface up front; bodies on demand.
//!
//! ## Tolerant by observation — the "skip" instinct was refuted
//!
//! This loader **tolerates** malformed/absent frontmatter: every `SKILL.md` under a skill dir is
//! **loaded**, with `name` falling back to the directory name and the body falling back to the
//! whole document. That is the upstream contract (spec §3), not a safety choice — a
//! "malformed → skip + warn" policy would be a *divergence*. (An operator directive initially
//! asked for skip-loud, on the assumption the spec recorded it; the observation refuted that.)
//!
//! **Not established** (spec §5): whether *any* malformed case is skipped (invalid YAML syntax
//! and non-`key: value` lines were not probed — this loader tolerates them too), `name` source on
//! conflict, and cross-layer name conflicts.
//!
//! ## #883 — frontmatter is YAML, not `key: value`
//!
//! The minimal reader reported a block scalar as the literal `>-` and dropped its body, so every
//! skill written in the usual style indexed with no usable description and could never trigger by
//! description (seen live: 8 operator skills). Frontmatter now goes through [`frontmatter`], which
//! reads block scalars, multi-line plain and quoted scalars, and comments.
//!
//! The old line reader is **kept as the fallback**, because malformed frontmatter must still load
//! the skill (spec §3): a block the YAML reader refuses falls back to it and logs a debug note.
//! That is why the reader returns a `Result` — a fallback nobody recorded would let a parse defect
//! look like absent frontmatter, which is the shape #883 was found in.

#![deny(missing_docs)]

use std::fmt;
use std::path::{Path, PathBuf};

/// The filename every skill directory must contain.
pub const SKILL_FILE: &str = "SKILL.md";

/// The compatibility skill directory the source install owns, under a home or a project (#882).
///
/// One definition of the literal: the loader, the takeover report and the tests all name the same
/// directory, and the publish-voice gate excuses one line per concept rather than one per use site.
pub const COMPAT_SKILL_DIR: &str = ".claude";

/// The compiled-in table and its placeholder consts, `pub` because the `{{MANIFEST_DIR}}` fill is
/// pinned from `jack-cli` — which owns the one real directory definition this copy is checked
/// against.
pub mod bundled;
pub mod frontmatter;

/// Which layer a skill was loaded from (spec §1.1). Order is precedence: **bundled** < squire <
/// managed < user < project — a bundled skill is Jack's own, compiled in, and any user layer
/// overrides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillSource {
    /// A **compatibility root** owned by the source install (#882): `<home>/.claude/skills` and
    /// `<cwd>/.claude/skills`, read LIVE on every start rather than frozen into a copy at takeover
    /// time, so a skill added or edited there reaches Jack with no second takeover.
    ///
    /// Declared FIRST and appended LAST by the loader, so it is the weakest layer: a Jack skill of
    /// the name always wins and this one only fills a gap.
    Source,
    /// Compiled into the binary (`crate::bundled`) — Jack's own shipped skills (#176).
    Bundled,
    /// A skill the **installed Squire** ships (#797), read out of the Squire installation on this
    /// machine rather than compiled in or installed by Jack.
    ///
    /// Ranks directly above `Bundled` and below every on-disk layer: it is a shipped default like a
    /// bundled skill, so a `managed`/`user`/`project` skill of the name overrides it.
    Squire,
    /// `/etc/jack/skills`.
    Managed,
    /// `<config-home>/skills`.
    User,
    /// `<cwd>/.jack/skills` (cwd only).
    Project,
    /// A `--plugin-dir` root's `skills/` directory (#282, spec §2.7). Session-scoped: the plugin
    /// root is a load-time input, never an install. Not part of the layer-precedence order — a
    /// plugin skill is namespaced (`<plugin>:<name>`), so it cannot collide with a layer's name.
    Plugin,
}

impl SkillSource {
    /// **#378** — whether a skill from this layer can have come from a cloned repository's contents.
    ///
    /// A repo can carry `.jack/skills`, a `--plugin-dir` root, or a compatibility root under the
    /// workspace; a body loaded from any of those is **data about the project**, never an
    /// instruction from the operator. The three trusted layers (`Bundled`, `Squire`, `Managed`,
    /// `User`) are installed by the operator and are not tagged.
    #[must_use]
    pub fn is_untrusted(self) -> bool {
        matches!(
            self,
            SkillSource::Source | SkillSource::Project | SkillSource::Plugin
        )
    }

    /// The lowercase label used in the upstream accounting line (§1.2).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SkillSource::Source => "source",
            SkillSource::Bundled => "bundled",
            SkillSource::Squire => "squire",
            SkillSource::Managed => "managed",
            SkillSource::User => "user",
            SkillSource::Project => "project",
            SkillSource::Plugin => "plugin",
        }
    }
}

/// **#879 F6**: drop every terminal control sequence from text that came off disk, consuming the
/// WHOLE sequence so none of its payload survives as innocent printable text.
///
/// A skill file or a `commands/*.md` a cloned repository can supply is written by an agent, and a
/// terminal paints a cell's symbol verbatim. So `description: Ship \x1b]52;c;<b64>\x07 it` reaches
/// the operator's tty with the sequence intact and can rewrite their clipboard the instant the row
/// is merely highlighted — no keypress, no click.
///
/// Stripping at INGESTION rather than only at the draw site is the point of #879: the name and the
/// description are then clean for every surface at once (the `/` menu, the `/skills` listing, the
/// agent-facing `## Skills` catalogue, `find_skills`), and the draw-site strip stays only as a
/// second layer for text that reached a renderer some other way.
///
/// The whole introducer AND its body are consumed: a CSI (`ESC [`, params, one final byte), a
/// string-control sequence (`ESC ]`/`P`/`_`/`^`/`X`, up to BEL or `ESC \`), and a bare two-character
/// escape. Other C0/C1 control characters are dropped too, since a control byte in a cell is never
/// wanted. `\t` and `\n` are kept: a description legitimately spans lines (a folded block, a quoted
/// scalar's `\n`) and the one-line collapse belongs to the renderer, not to ingestion.
///
/// The draw-site second layer, `asset_menu::sanitize`
/// (`crates/jack-tui/src/asset_menu.rs`), is a deliberate copy of this: `jack-tui` has no dependency
/// on `jack-skills`. The only intended difference is that the cell copy drops `\n`. Teach both a new
/// introducer together, and extend both `stripper_parity_fixtures` tests.
#[must_use]
pub fn strip_control_sequences(text: &str) -> String {
    /// Consume one escape sequence's body from `chars`, leaving the iterator just past its end.
    fn skip_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        match chars.next() {
            Some('[') => {
                // CSI: parameter/intermediate bytes 0x20-0x3f, then one final byte 0x40-0x7e.
                while let Some(&c) = chars.peek() {
                    chars.next();
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') | Some('P') | Some('_') | Some('^') | Some('X') => {
                // String-control sequence (OSC/DCS/APC/PM/SOS): ends at BEL or ST (`ESC \`). An
                // unterminated one runs to the end of the text, which is the best that can be done.
                while let Some(c) = chars.next() {
                    if c == '\u{07}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // A two-character escape takes its second character with the `next` above; a trailing
            // lone `ESC` has nothing to take.
            Some(_) | None => {}
        }
    }

    if !text.chars().any(|c| c == '\u{1b}' || c.is_control()) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            skip_sequence(&mut chars);
            continue;
        }
        if ch == '\t' || ch == '\n' {
            out.push(ch);
            continue;
        }
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

/// A loaded skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The skill's name — frontmatter `name`, or the **directory name** when absent (spec §3:
    /// a frontmatter-less skill still loads; the exact name source is not established, §5).
    pub name: String,
    /// A one-line description (frontmatter `description`; empty if absent).
    pub description: String,
    /// The markdown **body** — after a well-formed frontmatter block, else the whole document
    /// (the upstream tool tolerates a missing/unterminated fence; §3).
    pub body: String,
    /// Which layer it came from.
    pub source: SkillSource,
    /// The `SKILL.md` path it was read from.
    pub path: PathBuf,
}

/// Parse a `SKILL.md` document into a [`Skill`].
///
/// **Infallible by observation** (spec §3): malformed or absent frontmatter is **tolerated** —
/// the skill still loads. `fallback_name` is the skill's **directory name**, used when
/// frontmatter has no `name`. A frontmatter block is read only when the document opens with `---`
/// and the fence is closed; otherwise `name`/`description` come from the directory / are empty and
/// `body` is the whole document.
#[must_use]
pub fn parse(content: &str, path: &Path, source: SkillSource, fallback_name: &str) -> Skill {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);

    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut body = text.to_string();

    // Try to read a `---` … `---` frontmatter block. Absent/unterminated → tolerate (whole doc).
    let lines: Vec<&str> = text.lines().collect();
    if matches!(lines.first(), Some(l) if l.trim_end() == "---") {
        let close = lines
            .iter()
            .skip(1)
            .position(|l| l.trim_end() == "---")
            .map(|at| at + 1);
        if let Some(close) = close {
            let block: Vec<&str> = lines[1..close].to_vec();
            match frontmatter::block(&block) {
                Ok(map) => {
                    name = map.get("name").cloned();
                    description = map.get("description").cloned().unwrap_or_default();
                }
                // Malformed YAML: keep loading (spec §3) on the old tolerant reader, and say so.
                // Without the note a parse defect is indistinguishable from absent frontmatter —
                // which is exactly the shape #883 presented as.
                Err(reason) => {
                    jack_provider::debug::log(&format!(
                        "skill frontmatter: {} is not YAML ({reason}); using the line reader",
                        path.display()
                    ));
                    for line in &block {
                        // A non `key: value` line is tolerated (not probed as a skip case, §5).
                        if let Some((k, v)) = line.split_once(':') {
                            let value = v.trim().trim_matches('"').to_string();
                            match k.trim() {
                                "name" => name = Some(value),
                                "description" => description = value,
                                _ => {}
                            }
                        }
                    }
                }
            }
            // body = the lines after the closing fence.
            body = lines[close + 1..].join("\n");
        } else {
            // Unterminated fence (spec §3(c)): the skill still loads and what the lines say is
            // still read — the old reader set `name` here, and losing that would be a regression.
            // The body stays the WHOLE document, since no fence ever closed it.
            jack_provider::debug::log(&format!(
                "skill frontmatter: {} has an unterminated `---`; using the line reader",
                path.display()
            ));
            for line in &lines[1..] {
                if let Some((k, v)) = line.split_once(':') {
                    let value = v.trim().trim_matches('"').to_string();
                    match k.trim() {
                        "name" => name = Some(value),
                        "description" => description = value,
                        _ => {}
                    }
                }
            }
        }
    }

    let name = name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());

    // #879 F6: strip escape sequences HERE, at ingestion, so the name (F2 — it was never sanitised
    // at all) and the description are clean for every surface that draws them: the `/` menu, the
    // `/skills` listing, the `## Skills` catalogue and `find_skills`. A draw-site strip remains as a
    // second layer, but it must no longer be the only one.
    Skill {
        name: strip_control_sequences(&name),
        description: strip_control_sequences(&description),
        body,
        source,
        path: path.to_path_buf(),
    }
}

/// The discovered skills — the result of a load pass.
#[derive(Debug, Clone, Default)]
pub struct SkillSet {
    skills: Vec<Skill>,
}

impl SkillSet {
    /// The loaded skills, in discovery order.
    #[must_use]
    pub fn skills(&self) -> &[Skill] {
        &self.skills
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

    /// How many skills loaded from a given layer (§1.2 per-source accounting).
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

    /// The upstream accounting line shape (§1.2), e.g.
    /// `Loaded N unique skills (N unconditional, …)`.
    #[must_use]
    pub fn accounting_line(&self) -> String {
        format!(
            "Loaded {} unique skills ({} unconditional, 0 conditional, managed: {}, user: {}, project: 0, additional: 0, legacy commands: 0)",
            self.skills.len(),
            self.skills.len(),
            self.count_from(SkillSource::Managed),
            self.count_from(SkillSource::User),
        )
    }
}

impl fmt::Display for Skill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.source.as_str())
    }
}

/// Discover skills under one root: every **immediate subdirectory** containing a `SKILL.md`
/// is a skill (layout per `skill-loader.md` §1). **Every** such `SKILL.md` loads — malformed
/// frontmatter is tolerated, not skipped (§3). A missing root contributes nothing (the upstream
/// tool logs a non-fatal `rg error` there).
#[must_use]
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
        set.skills
            .push(parse(&content, &skill_md, source, &fallback));
    }
    set
}

/// Discover Jack's compiled-in **bundled** skills (#176): Jack's own, shipped in the binary, and
/// overridable by any user layer. The body is parsed the same way a file's is, so frontmatter and
/// name handling are identical.
///
/// A body may write [`bundled::MANIFEST_DIR_PLACEHOLDER`] where the manifest directory belongs. No
/// directory is filled in here — this crate does not know the name — so a caller that wants it
/// filled uses [`discover_bundled_with_manifest_dir`]. On-disk layers are never touched: their
/// authors spell the directory themselves.
#[must_use]
pub fn discover_bundled() -> SkillSet {
    discover_bundled_with_manifest_dir(None)
}

/// [`discover_bundled`], filling [`bundled::MANIFEST_DIR_PLACEHOLDER`] from the caller's own
/// directory name.
///
/// Separated from [`discover_bundled`] rather than taking the name as a parameter there, because
/// every existing caller wants the unfilled form: they are the low-level and test paths, and a
/// parameter would churn them all to pass the one name they do not have. Only the real load path in
/// `jack-cli` knows the directory, and only it calls this.
#[must_use]
pub fn discover_bundled_with_manifest_dir(manifest_dir: Option<&str>) -> SkillSet {
    let mut set = SkillSet::default();
    for b in bundled::BUNDLED {
        let path = Path::new("<bundled>").join(b.name).join(SKILL_FILE);
        let body = match manifest_dir {
            Some(dir) => b.body.replace(bundled::MANIFEST_DIR_PLACEHOLDER, dir),
            None => b.body.to_string(),
        };
        set.skills
            .push(parse(&body, &path, SkillSource::Bundled, b.name));
    }
    set
}

/// The names of Jack's bundled skills, sorted — the surface `jack --dump-skills` accounts as the
/// `bundled` layer.
#[must_use]
pub fn bundled_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = bundled::BUNDLED.iter().map(|b| b.name).collect();
    names.sort_unstable();
    names
}

/// Discover skills across the layers, in precedence order (§1.1): **bundled**, then `managed`,
/// `user`, `project`. All are returned; the conflict rule for duplicate names is not established
/// (§5), so the caller decides.
#[must_use]
pub fn discover_layers(managed: &Path, user: &Path, project: &Path) -> SkillSet {
    let mut out = discover_bundled();
    for (root, source) in [
        (managed, SkillSource::Managed),
        (user, SkillSource::User),
        (project, SkillSource::Project),
    ] {
        out.skills.extend(discover_root(root, source).skills);
    }
    out
}

/// Discover the **installed Squire**'s own `skills/` directory (#797), exactly as a plugin root
/// does, but under its own source.
///
/// Each name is prefixed `squire:` for the same reason a plugin's is prefixed with its plugin
/// name: the prefix keeps a shipped default from colliding with a layer skill of the same bare
/// name. The body and directory layout are Squire's; Jack parses them the way it parses every
/// other `SKILL.md`, and never copies them into its own tree.
#[must_use]
pub fn discover_squire(root: &Path) -> SkillSet {
    let mut set = discover_root(root, SkillSource::Squire);
    for skill in &mut set.skills {
        skill.name = format!("squire:{}", skill.name);
    }
    set
}

/// Discover the source install's **compatibility skill roots** (#882) — each entry is already a
/// `skills/` directory, and every one is read LIVE on every start.
///
/// Read rather than copied, so the two installs share ONE source of truth. The defect this fixes is
/// a takeover that snapshotted the skill set: a skill added on the source side afterwards never
/// arrived, and an edited one silently diverged into two copies.
///
/// The caller builds the list (it owns the config-directory names and the env override), so this
/// crate keeps no vendor path of its own. An absent root contributes nothing, exactly as every
/// other absent layer does, and a repeated root is read once. Names are bare — unlike a plugin's
/// `<plugin>:<name>` — because a compatibility skill IS the same skill under the same name; that
/// identity is the whole point, and the layer ranks below Jack's own so it only fills a gap.
#[must_use]
pub fn discover_compat(roots: &[PathBuf]) -> SkillSet {
    let mut set = SkillSet::default();
    let mut seen: Vec<PathBuf> = Vec::new();
    for root in roots {
        if seen.iter().any(|p| p == root) {
            continue;
        }
        seen.push(root.clone());
        set = set.merged(discover_root(root, SkillSource::Source));
    }
    set
}

/// Discover one `--plugin-dir` root's `skills/` directory (#282, spec §2.7): every immediate
/// subdirectory holding a `SKILL.md`, exactly as a layer does.
///
/// Each skill is named in the **namespaced display form** `<plugin>:<skill>` the observed CLI
/// renders (§2.7, E10) with source [`SkillSource::Plugin`]. Because the prefix is part of the name, a
/// plugin skill cannot collide with a layer's bare name — the §2.6 namespace answer, applied to
/// the one surface Jack carries. Whether the bare name alone *invokes* the skill is not observed
/// (§4) and is not implemented here.
#[must_use]
pub fn discover_plugin(root: &Path, plugin: &str) -> SkillSet {
    let mut set = discover_root(&root.join("skills"), SkillSource::Plugin);
    for skill in &mut set.skills {
        skill.name = format!("{plugin}:{}", skill.name);
    }
    set
}

impl SkillSet {
    /// Append another load pass's skills, preserving discovery order. Used to add plugin roots
    /// after the layer pass without exposing the vector.
    #[must_use]
    pub fn merged(mut self, other: SkillSet) -> SkillSet {
        self.skills.extend(other.skills);
        self
    }

    /// Fill [`bundled::MANIFEST_DIR_PLACEHOLDER`] in every body with `dir`.
    ///
    /// Called on the WHOLE set rather than at a parse site: discovery assembles one in several
    /// passes (bundled, layers, squire, plugins) and only the caller holds the directory name. A
    /// layer that happens to carry the literal token is filled too; one that spells the directory
    /// itself is left alone, because its author wrote what they meant.
    pub fn fill_manifest_dir(&mut self, dir: &str) {
        for skill in &mut self.skills {
            skill.body = skill.body.replace(bundled::MANIFEST_DIR_PLACEHOLDER, dir);
        }
    }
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
        );
        assert_eq!(skill.name, "demo");
        assert_eq!(skill.description, "A demo skill");
        assert!(skill.body.contains("# Demo"), "body={:?}", skill.body);
    }

    /// **#879 F2/F3/F6** — a skill file is data an agent can write, and an ESC in it reaches the
    /// terminal, where an OSC 52 rewrites the operator's clipboard merely by being drawn.
    ///
    /// The whole sequence must go, PAYLOAD included: leaving `]52;c;<b64>` behind as printable text
    /// is what pushed the real words off the cell (#879 F3). The NAME matters most (F2 — it was
    /// never sanitised at all), so both fields are checked here and at ingestion.
    #[test]
    fn escape_sequences_are_stripped_from_a_parsed_name_and_description() {
        let src = "---\nname: de\x1b]52;c;Y29weQ==\x07mo\ndescription: Ships \x1b[1;32mthe\x1b[0m build \x1b]0;title\x07now\n---\nbody\n";
        let skill = parse(
            src,
            Path::new("/x/demo/SKILL.md"),
            SkillSource::Project,
            "demo",
        );
        assert_eq!(
            skill.name, "demo",
            "OSC payload must not survive in the name"
        );
        assert_eq!(
            skill.description, "Ships the build now",
            "CSI and OSC must vanish whole, payload and all"
        );
        assert!(
            !skill.description.contains('\u{1b}'),
            "no ESC may reach a renderer: {:?}",
            skill.description
        );
    }

    /// **#881 G2 — must agree with `asset_menu::sanitize`.** The two scanners are copies and nothing else
    /// pins them together, so they are driven over the SAME fixture here and in that module's
    /// `stripper_parity_fixtures` test. No fixture uses `\n`, the one intended difference (this copy
    /// keeps it, the cell copy drops it); every other row must match byte for byte. A new introducer
    /// taught to one copy and not the other fails one of the two tests.
    #[test]
    fn stripper_parity_fixtures() {
        // (input, expected) — mirror this table in crates/jack-tui/src/asset_menu.rs.
        for (input, want) in [
            ("Ship it.", "Ship it."),
            ("a\x1b[1mb", "ab"),
            ("a\x1b[38;5;9mb", "ab"),
            ("a\x1b]52;c;SGk=\x07b", "ab"),
            ("a\x1b]0;t\x1b\\b", "ab"),
            ("a\x1bMb", "ab"),
            ("ab\x1b", "ab"),
            ("a\x1b]52;c;SGk=", "a"),
            ("a\u{7}\u{85}b\tc", "ab\tc"),
            ("", ""),
        ] {
            assert_eq!(strip_control_sequences(input), want, "fixture {input:?}");
        }
    }

    /// The primitive itself, over each introducer family, with the payload byte-checked, and over
    /// text that has no sequence at all (which must come back byte-for-byte).
    #[test]
    fn strip_control_sequences_consumes_csi_osc_and_bare_escapes_whole() {
        // CSI: parameters then one final byte.
        assert_eq!(strip_control_sequences("a\x1b[38;5;9mb"), "ab");
        // OSC terminated by BEL, and by ST (`ESC \`).
        assert_eq!(strip_control_sequences("a\x1b]52;c;SGk=\x07b"), "ab");
        assert_eq!(strip_control_sequences("a\x1b]0;t\x1b\\b"), "ab");
        // A bare two-character escape consumes its second character only.
        assert_eq!(strip_control_sequences("a\x1bMb"), "ab");
        // A lone trailing ESC has nothing to consume.
        assert_eq!(strip_control_sequences("ab\x1b"), "ab");
        // An unterminated string-control sequence runs to the end rather than leaking its payload.
        assert_eq!(strip_control_sequences("a\x1b]52;c;SGk="), "a");
        // Stray C0/C1 controls go; a tab is kept.
        assert_eq!(strip_control_sequences("a\u{7}\u{85}b\tc"), "ab\tc");
        // Nothing to do: returned unchanged, so an ordinary description is untouched.
        assert_eq!(strip_control_sequences("Ship it."), "Ship it.");
        assert_eq!(strip_control_sequences(""), "");
    }

    /// The stripper is applied on the tolerant line reader too (the malformed-YAML fallback), so a
    /// broken frontmatter block cannot smuggle a sequence past it.
    #[test]
    fn a_malformed_frontmatter_still_yields_a_stripped_description() {
        // An unclosed flow sequence makes the YAML parse fail, which takes the line reader.
        let src = "---\nname: [x\ndescription: Ships \x1b[1mbold\x1b[0m it\n---\nbody\n";
        let skill = parse(src, Path::new("/x/x/SKILL.md"), SkillSource::Project, "x");
        assert_eq!(skill.description, "Ships bold it");
        assert_eq!(skill.name, "[x");
    }

    /// #883: `description: >-` used to parse as the literal `>-`, with the indented body dropped —
    /// so every skill written in the usual style indexed with no usable description and could
    /// never trigger by description. This is that exact shape, seen live.
    #[test]
    fn a_folded_block_scalar_description_is_read_not_literal() {
        let src = "---\nname: folded\ndescription: >-\n  Diagnose and operate stuff.\n  Use before ANY of: a, b.\n---\nbody\n";
        let skill = parse(
            src,
            Path::new("/x/folded/SKILL.md"),
            SkillSource::User,
            "folded",
        );
        assert_eq!(
            skill.description, "Diagnose and operate stuff. Use before ANY of: a, b.",
            "the folded description must reach the model, not the indicator"
        );
        assert!(
            !skill.description.contains(">-"),
            "the indicator is not the value"
        );
    }

    /// Every scalar form the issue names, driven from the fixture so one cannot drift from the
    /// other: each must produce the string a YAML parser produces.
    #[test]
    fn every_scalar_form_parses_like_yaml() {
        let raw = include_str!("../fixtures/skill-frontmatter-yaml.json");
        let fixture: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let forms = fixture["forms"].as_array().expect("forms");
        assert!(
            forms.len() >= 15,
            "the fixture lost scalar forms: {}",
            forms.len()
        );
        for form in forms {
            let frontmatter = form["frontmatter"].as_str().expect("frontmatter");
            let expects = form["expects"].as_str().expect("expects");
            let src = format!("---\n{frontmatter}\n---\nbody\n");
            let skill = parse(&src, Path::new("/x/f"), SkillSource::User, "f");
            assert_eq!(
                skill.description, expects,
                "form {:?} must parse to the YAML value",
                form["form"]
            );
        }
    }

    /// A block scalar is not the only way to take several lines: the BODY must still start after
    /// the closing fence, not inside the scalar. A reader that swallows the fence eats the skill.
    #[test]
    fn a_block_scalar_does_not_swallow_the_body() {
        let src = "---\nname: b\ndescription: |-\n  one\n  two\n---\n# Real body\n";
        let skill = parse(src, Path::new("/x/b/SKILL.md"), SkillSource::User, "b");
        assert_eq!(skill.description, "one\ntwo");
        assert!(skill.body.contains("# Real body"), "body={:?}", skill.body);
        assert!(!skill.body.contains("one"), "the scalar is not in the body");
    }

    /// Unknown keys are ignored, as before (#883 restates it): the reader returns every key and the
    /// caller uses the ones it knows.
    #[test]
    fn unknown_keys_are_ignored() {
        let src = "---\nname: k\nallowed-tools: Read, Grep\ndescription: kept\n---\nbody\n";
        let skill = parse(src, Path::new("/x/k"), SkillSource::User, "k");
        assert_eq!(skill.name, "k");
        assert_eq!(skill.description, "kept");
    }

    /// Malformed YAML falls back to the tolerant line reader rather than failing: the skill still
    /// loads (spec §3), and what it can still read is read.
    #[test]
    fn malformed_yaml_falls_back_to_the_tolerant_reader() {
        let raw = include_str!("../fixtures/skill-frontmatter-yaml.json");
        let fixture: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        for case in fixture["malformed_falls_back"].as_array().expect("cases") {
            let frontmatter = case["frontmatter"].as_str().expect("frontmatter");
            let src = format!("---\n{frontmatter}\n---\nbody\n");
            let skill = parse(&src, Path::new("/x/m"), SkillSource::User, "from-dir");
            assert!(
                !skill.body.is_empty(),
                "case {:?} must still load the skill",
                case["case"]
            );
            // The tolerant reader keeps whatever key: value lines it can still see.
            if frontmatter.contains("name: x") {
                assert_eq!(
                    skill.name, "x",
                    "case {:?}: the fallback still reads",
                    case["case"]
                );
            }
        }
    }

    /// #883: the malformed path must NAME the file in its debug line, so a parse defect cannot be
    /// mistaken for frontmatter that was merely absent — the shape #883 itself presented as.
    #[test]
    fn the_malformed_fallback_names_the_file() {
        use std::sync::{Arc, Mutex, OnceLock};

        struct Recorder(Mutex<Vec<String>>);
        impl jack_provider::debug::DebugSink for Recorder {
            fn log(&self, message: &str) {
                self.0.lock().unwrap().push(message.to_string());
            }
        }
        // Installation is first-wins process-wide and no other test in this binary installs one,
        // so the first test to need it wins it and the rest reuse it.
        static SINK: OnceLock<Arc<Recorder>> = OnceLock::new();
        let sink = SINK
            .get_or_init(|| Arc::new(Recorder(Mutex::new(Vec::new()))))
            .clone();
        let _ = jack_provider::debug::install(sink.clone());
        sink.0.lock().unwrap().clear();

        // An indented line with nothing open to continue it: the YAML reader refuses this. (It must
        // be the FIRST line — after a `key: value` an indented line is a legal folded continuation,
        // which is why `name: x` follows rather than precedes.)
        let skill = parse(
            "---\n  orphan: y\nname: x\n---\nbody\n",
            Path::new("/x/malformed/SKILL.md"),
            SkillSource::User,
            "malformed",
        );
        assert_eq!(skill.name, "x", "the fallback still reads what it can");
        assert!(!skill.body.is_empty(), "and the skill still loads");

        let lines = sink.0.lock().unwrap().clone();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("/x/malformed/SKILL.md") && line.contains("not YAML")),
            "the debug line must name the file it gave up on: {lines:?}"
        );
    }

    /// #883 (c): a description that is the LAST key of the block — the shape the issue was actually
    /// reported in. Nothing follows the indented body, so only the closing fence can end it; a
    /// reader that waits for a following top-level key swallows the fence and eats the real body.
    #[test]
    fn a_block_scalar_as_the_last_key_parses_and_keeps_the_body() {
        let src =
            "---\nname: last\ndescription: >-\n  first line\n  second line\n---\n# Real body\n";
        let skill = parse(
            src,
            Path::new("/x/last/SKILL.md"),
            SkillSource::User,
            "last",
        );
        assert_eq!(
            skill.description, "first line second line",
            "the folded value is read, not the indicator"
        );
        assert!(skill.body.contains("# Real body"), "body={:?}", skill.body);
        assert!(
            !skill.body.contains("first line"),
            "the scalar is not the body: {:?}",
            skill.body
        );
    }

    #[test]
    fn absent_frontmatter_is_tolerated_name_from_dir() {
        // Spec §3(b): a bare `# heading` SKILL.md still loads.
        let skill = parse(
            "# heading only\n",
            Path::new("/x/nofm/SKILL.md"),
            SkillSource::User,
            "nofm",
        );
        assert_eq!(skill.name, "nofm");
        assert_eq!(skill.description, "");
        assert!(skill.body.contains("# heading only"));
    }

    #[test]
    fn unterminated_frontmatter_is_tolerated() {
        // Spec §3(c): an unclosed `---` fence still loads.
        let skill = parse(
            "---\nname: u\n# never closed\n",
            Path::new("/x/unterm/SKILL.md"),
            SkillSource::User,
            "unterm",
        );
        assert_eq!(skill.name, "u");
        assert!(!skill.body.is_empty());
    }

    #[test]
    fn tolerant_of_a_non_key_value_line() {
        // Not probed as a skip case (spec §5) → tolerated.
        let skill = parse(
            "---\nname: x\nnot a pair\n---\nbody\n",
            Path::new("/p"),
            SkillSource::User,
            "p",
        );
        assert_eq!(skill.name, "x");
        assert!(skill.body.contains("body"));
    }

    #[test]
    fn discovery_loads_all_three_like_the_reference_probe() {
        // Mirrors the §3 probe: valid + no-frontmatter + unterminated → all THREE load.
        let root = tmp("three");
        write_skill(
            &root,
            "good",
            "---\nname: good\ndescription: valid\n---\nbody\n",
        );
        write_skill(&root, "nofm", "# no frontmatter\n");
        write_skill(&root, "unterm", "---\nname: unterm\nunclosed\n");
        std::fs::create_dir_all(root.join("notaskill")).unwrap(); // no SKILL.md → ignored

        let set = discover_root(&root, SkillSource::User);
        assert_eq!(
            set.len(),
            3,
            "all three load (tolerant), like the upstream tool"
        );
        assert_eq!(set.count_from(SkillSource::User), 3);
        assert!(set.accounting_line().contains("Loaded 3 unique skills"));
        assert!(set.get("good").is_some());
        assert!(
            set.get("nofm").is_some(),
            "name from dir when frontmatter absent"
        );
        assert!(set.get("unterm").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_root_contributes_no_skills_and_no_error() {
        let set = discover_root(&tmp("absent-root"), SkillSource::Managed);
        assert!(set.is_empty());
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
        assert_eq!(set.summaries(), vec![("s1", "first")]);
        assert!(set.get("s1").unwrap().body.contains("SECRET BODY"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The manifest-dir placeholder is filled from the loader's own const, and the loaded body
    /// therefore names the real directory — no `{{MANIFEST_DIR}}` survives into what the model is
    /// sent.
    ///
    /// The plugin-layout skill is the one that teaches the layout, so it is the one a reader would
    /// be misled by if the token leaked. Both halves are asserted here because either alone passes
    /// vacuously: a body with no placeholder at all would satisfy "none left", and a body with an
    /// unfilled one would satisfy "the token is present".
    #[test]
    fn the_manifest_dir_placeholder_is_filled_on_load() {
        assert!(
            bundled::BUNDLED
                .iter()
                .any(|b| b.body.contains(bundled::MANIFEST_DIR_PLACEHOLDER)),
            "no bundled body writes the placeholder any more, so this test proves nothing"
        );
        let set = discover_bundled_with_manifest_dir(Some("FIXED-DIR"));
        let body = &set
            .get("plugin-layout")
            .expect("plugin-layout is bundled")
            .body;
        assert!(
            !body.contains(bundled::MANIFEST_DIR_PLACEHOLDER),
            "an unfilled placeholder reached the loaded body: {body}"
        );
        assert!(
            body.contains("FIXED-DIR/plugin.json"),
            "the loaded body does not name the real manifest path: {body}"
        );
    }

    #[test]
    fn bundled_skills_are_compiled_in() {
        let set = discover_bundled();
        let names: Vec<&str> = set.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "batch",
                "board",
                "ci-watch",
                "fewer-permission-prompts",
                "init",
                "keybindings",
                "no-local-builds",
                "orchestrate",
                "peers",
                "plugin-agents",
                "plugin-hooks",
                "plugin-layout",
                "plugin-mcp",
                "plugin-publishing",
                "plugin-skills",
                "plugin-testing",
                "remember",
                "review",
                "run",
                "sage-federation",
                "security-review",
                "simplify",
                "skillify",
                "team",
                "update-config"
            ],
            "the compiled-in bundled set (#176, #302, #851, #852, #849, #83, #301)"
        );
        assert!(set.skills.iter().all(|s| s.source == SkillSource::Bundled));
        // each body parsed a non-empty name from its own frontmatter, and carries a body
        assert!(set
            .skills
            .iter()
            .all(|s| !s.name.is_empty() && !s.body.is_empty()));
    }

    #[test]
    fn bundled_skills_load_at_lowest_precedence() {
        // With every on-disk layer empty/absent, the bundled skills are still present.
        let set = discover_layers(
            Path::new("/nonexistent/managed"),
            Path::new("/nonexistent/user"),
            Path::new("/nonexistent/project"),
        );
        assert_eq!(set.count_from(SkillSource::Bundled), bundled_names().len());
        assert!(set.count_from(SkillSource::Bundled) >= 2);
        let mut names = bundled_names();
        names.sort_unstable();
        assert_eq!(
            names,
            vec![
                "batch",
                "board",
                "ci-watch",
                "fewer-permission-prompts",
                "init",
                "keybindings",
                "no-local-builds",
                "orchestrate",
                "peers",
                "plugin-agents",
                "plugin-hooks",
                "plugin-layout",
                "plugin-mcp",
                "plugin-publishing",
                "plugin-skills",
                "plugin-testing",
                "remember",
                "review",
                "run",
                "sage-federation",
                "security-review",
                "simplify",
                "skillify",
                "team",
                "update-config"
            ]
        );
    }

    /// #851: the bundled skill is *discoverable* — listed under its name, and its one-line
    /// description carries the words a routing pass ranks. A skill that is compiled in but whose
    /// description is empty is never a route candidate (`crates/jack-cli/src/skills.rs` drops an
    /// empty-description skill), so "registered" alone does not make it reachable.
    ///
    /// The behavioural half — that a real prompt actually scores this candidate — lives beside the
    /// routing code (`crates/jack-cli/src/skills.rs`), where the embedder is available. This half is
    /// offline and runs on every `cargo test -p jack-skills`.
    #[test]
    fn the_ci_watch_skill_is_listed_with_a_description_that_can_trigger() {
        assert!(
            bundled_names().contains(&"ci-watch"),
            "ci-watch must be a registered bundled skill, not only a directory"
        );
        let set = discover_bundled();
        let skill = set.get("ci-watch").expect("the bundled skill parses");
        let description = skill.description.trim();
        assert!(!description.is_empty(), "an empty description never routes");

        // The vocabulary a user's ask shares with this skill: a request that names a pipeline/CI
        // run, a pushed sha or branch, a failure, or a fix must be able to match on these words.
        // Kept as a LIST, not one assert, so a rewrite that drops a whole axis names the axis.
        for axis in ["watch", "pipeline", "run", "conclusion", "trace", "fix"] {
            assert!(
                description.to_lowercase().contains(axis),
                "the description lost the `{axis}` axis, which a user's ask shares: {description}"
            );
        }

        // The two forge-side commands the body tells the model to use, one per forge: a body that
        // names only one forge is not the generic skill #848 binds it to.
        for command in ["glab", "gh "] {
            assert!(
                skill.body.contains(command),
                "the body must cover the `{}` forge",
                command.trim()
            );
        }
        // ...and it must not hard-code a project, host or stack-specific path.
        for foreign in ["gitlab.com", "github.com", "example-org"] {
            assert!(
                !skill.body.contains(foreign),
                "`{foreign}` is a host/project name; the skill should stay generic"
            );
        }
        // #845's rule is the reason this skill reads a field rather than a log: the body has to say
        // so, or the model re-learns the defect the issue fixed.
        assert!(
            skill.body.contains("conclusion"),
            "the body must state the conclusion-field rule (#845)"
        );
    }

    /// #852: the six session-automation skills must be registered AND carry a description that can
    /// trigger. Same contract as the `ci-watch` test above: a skill whose description shares no word
    /// with a user's ask is never a route candidate. Each axis list is how the ask is phrased, so a
    /// rewrite that drops one names the axis it lost.
    #[test]
    fn the_session_automation_skills_are_listed_and_trigger() {
        let set = discover_bundled();
        let axes: &[(&str, &[&str])] = &[
            ("remember", &["fact", "memory", "scope", "recall"]),
            ("skillify", &["procedure", "skill", "session", "verify"]),
            ("orchestrate", &["subagent", "fan", "concurren", "verify"]),
            // #86 names this item "orchestrate/**batch**": the list-shaped form of the same
            // fan-out, so its axes are the list and the per-item check, not a second `orchestrate`.
            ("batch", &["item", "list", "concurren", "verific"]),
            (
                "update-config",
                &["settings", "hooks", "permission", "scope"],
            ),
            ("keybindings", &["key", "rebind", "tui", "context"]),
            (
                "fewer-permission-prompts",
                &["transcript", "read-only", "allowlist", "prompt"],
            ),
        ];
        for (name, skill_axes) in axes {
            assert!(
                bundled_names().contains(name),
                "{name} must be a registered bundled skill, not only a directory"
            );
            let skill = set.get(name).unwrap_or_else(|| panic!("{name} parses"));
            let description = skill.description.trim().to_lowercase();
            assert!(!description.is_empty(), "an empty description never routes");
            for axis in *skill_axes {
                assert!(
                    description.contains(axis),
                    "{name} lost the `{axis}` axis a user's ask shares: {description}"
                );
            }
            assert!(!skill.body.is_empty(), "{name} carries no body");
        }
    }

    /// #849: the three code-writing skills must be registered AND carry descriptions that can
    /// trigger. Same contract as the `ci-watch` test above, for the same reason: a skill whose
    /// description shares no word with a user's ask is never a route candidate. Each axis list is
    /// the ask the skill answers, so a rewrite that drops one names the axis it lost.
    #[test]
    fn the_code_writing_skills_are_listed_and_trigger() {
        let set = discover_bundled();
        let axes: &[(&str, &[&str])] = &[
            ("run", &["launch", "project", "evidence", "stop"]),
            ("simplify", &["diff", "duplication", "dead", "apply"]),
            ("init", &["instruction", "conventions", "jack.md", "adopt"]),
        ];
        for (name, skill_axes) in axes {
            assert!(
                bundled_names().contains(name),
                "{name} must be a registered bundled skill, not only a directory"
            );
            let skill = set.get(name).unwrap_or_else(|| panic!("{name} parses"));
            let description = skill.description.trim().to_lowercase();
            assert!(!description.is_empty(), "an empty description never routes");
            for axis in *skill_axes {
                assert!(
                    description.contains(axis),
                    "{name} lost the `{axis}` axis a user's ask shares: {description}"
                );
            }
            assert!(!skill.body.is_empty(), "{name} carries no body");
        }
    }

    /// #83 item 8: `no-local-builds` must be a BUILT-IN, not only a skill an operator happens to
    /// have on disk. The tool-layer deny (`crates/jack-perm/src/no_local_build.rs`) already ships
    /// and is gated on `JACK_LOCAL_BUILD` / `policy.local_build`; what was missing is the bundled
    /// skill that tells the model where the build goes instead, so a fresh user who never had the
    /// skill could never switch the policy on.
    ///
    /// The description has to carry the vocabulary a user's ask shares, for the same reason as
    /// every other trigger test here: an unroutable description makes registration inert.
    #[test]
    fn the_no_local_builds_skill_is_listed_and_trigger() {
        assert!(
            bundled_names().contains(&"no-local-builds"),
            "no-local-builds must be a registered bundled skill, not only a directory"
        );
        let set = discover_bundled();
        let skill = set
            .get("no-local-builds")
            .expect("the bundled skill parses");
        let description = skill.description.trim().to_lowercase();
        assert!(!description.is_empty(), "an empty description never routes");
        for axis in ["build", "compile", "test", "ci"] {
            assert!(
                description.contains(axis),
                "the description lost the `{axis}` axis a user's ask shares: {description}"
            );
        }

        // The opt-in has to be stated, or a model applies a host policy that is switched off.
        assert!(
            skill.body.contains("policy.local_build") && skill.body.contains("JACK_LOCAL_BUILD"),
            "the body must name the setting that switches the rule on"
        );
        // ...and it must send the model somewhere, or the deny is just a refusal.
        assert!(
            skill.body.contains("ci-watch"),
            "the body must point at the CI-watching half"
        );
        // The trap this rule exists for: `cargo check` reads as cheap and is a build.
        assert!(
            skill.body.contains("cargo check"),
            "the body must name `cargo check`, the usual escape hatch"
        );
        // Generic product behaviour, not one operator's stack (#848 binding rule).
        for foreign in ["gitlab.com", "github.com", "localhost", "/home/"] {
            assert!(
                !skill.body.contains(foreign),
                "`{foreign}` is a host/project name; the skill should stay generic"
            );
        }
    }
    /// change is safe — config names its layers and asks first; the allowlist skill keeps narrow
    /// over broad. Without these a skill rewrites into generic advice.
    #[test]
    fn the_config_and_allowlist_skills_keep_their_safety_rules() {
        let set = discover_bundled();
        let config = set.get("update-config").expect("update-config parses");
        for layer in [
            ".jack/settings.local.json",
            ".jack/settings.json",
            "settings.json",
        ] {
            assert!(
                config.body.contains(layer),
                "the body must name the `{layer}` scope"
            );
        }
        assert!(
            config.body.contains("confirm"),
            "the body must confirm before writing a widening change"
        );
        let allow = set
            .get("fewer-permission-prompts")
            .expect("fewer-permission-prompts parses");
        assert!(
            allow.body.contains("read-only"),
            "only read-only calls may be proposed"
        );
        assert!(
            allow.body.contains("narrow"),
            "the body must prefer a narrow rule to a bare tool name"
        );
        assert!(
            allow.body.contains("count"),
            "a proposal without a count behind it is a guess"
        );
    }

    /// #849: `review` gained the effort levels and `--fix`, so the body has to name both — and has
    /// to keep the report-only default, which is what stops a plain review mutating the tree.
    #[test]
    fn the_review_skill_names_its_levels_and_the_fix_switch() {
        let set = discover_bundled();
        let skill = set.get("review").expect("review parses");
        for level in ["low", "normal", "high", "max"] {
            assert!(
                skill.body.contains(level),
                "the body must document the `{level}` level"
            );
        }
        assert!(skill.body.contains("--fix"), "the body must document --fix");
        assert!(
            skill.body.contains("report and stop"),
            "the body must keep the report-only default, or --fix stops meaning anything"
        );
    }
}
