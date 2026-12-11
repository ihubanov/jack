//! Squire's own skills and agents, read from the Squire installation that is
//! actually on this machine.
//!
//! Squire is launched as `npx -y @sniffski/squire@latest` (see
//! `builtin_mcp.rs`), so Jack must not carry a copy of Squire's assets: they
//! belong to whatever Squire version the operator installed. Two on-disk
//! sources can carry them, and both are read through the one code path below:
//!
//! 1. the resolved package in the npx cache
//!    (`<home>/.npm/_npx/<hash>/node_modules/@sniffski/squire`),
//! 2. the Squire Claude-plugin checkout
//!    (`<home>/.claude/plugins/marketplaces/squire/plugin`), whose
//!    `.claude-plugin/plugin.json` is Squire's own manifest.
//!
//! The cache is preferred because it is the artefact the launch spec resolved
//! to. As of 1.34.17 the published package carries no `skills/` or `agents/`
//! (its `files` list has no entry for them), so today the cache answers
//! nothing and the plugin checkout answers instead. A future Squire release
//! that starts shipping those entries lights up with no change to Jack: the
//! cache wins the moment it has something to give.
//!
//! The two sources report different version numbers (the plugin manifest says
//! 0.9.16, the package says 1.34.17) because the checkout is versioned apart
//! from the package. `version()` reports whichever source won, so the origin
//! shown to the operator always names the thing that was actually read.

use std::path::{Path, PathBuf};

/// Where the Squire Claude-plugin checkout lives under the user's home.
pub(crate) const PLUGIN_SUBPATH: &str = ".claude/plugins/marketplaces/squire/plugin";
/// The user's home, which is where Squire is installed — **not** the config home.
///
/// `npx` writes its cache under `$HOME`, and the plugin checkout lives under `$HOME` too, so a
/// relocated config home must not move the search. An unset `HOME` resolves to nothing rather
/// than to `/`, so a fresh sandbox lists no Squire assets instead of probing a directory that
/// cannot be Squire's.
#[must_use]
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Where the npx cache lives under the user's home.
const CACHE_SUBPATH: &str = ".npm/_npx";
/// The package the npx cache holds it under.
const CACHE_PACKAGE: [&str; 2] = ["@sniffski", "squire"];

/// One skill or agent Squire ships.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SquireAsset {
    pub name: String,
    pub summary: String,
    pub body: String,
    /// The frontmatter `tools:` list, when the asset pins one (agents only).
    pub tools: Option<Vec<String>>,
    /// The frontmatter `model:` pin, when it names a model rather than `inherit` (agents only).
    pub model: Option<String>,
}

/// The Squire installation the assets are being read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SquireSource {
    root: PathBuf,
    version: Option<String>,
    from_cache: bool,
}

impl SquireSource {
    /// The directory the assets are read out of.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// The version of the source that won, if it declares one.
    pub(crate) fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Whether this source is the resolved package rather than the checkout.
    pub(crate) fn is_from_cache(&self) -> bool {
        self.from_cache
    }

    /// The operator-facing origin of these assets: which of the two sources won, and the version
    /// it declares. Never a bare `squire`, so a listing says where the thing was really read from
    /// instead of implying Jack carries it.
    pub(crate) fn origin(&self) -> String {
        let kind = if self.is_from_cache() {
            "squire-cache"
        } else {
            "squire-plugin"
        };
        match self.version() {
            Some(version) => format!("{kind}:{version}"),
            None => kind.to_string(),
        }
    }

    /// Read every skill this source ships, sorted by name.
    ///
    /// The session's skill layer is parsed by [`jack_skills::discover_squire`], so nothing in the
    /// bin calls this; the tests here use it to check what the source itself answers.
    #[cfg(test)]
    pub(crate) fn skills(&self) -> Vec<SquireAsset> {
        read_skills(&self.root.join("skills"))
    }

    /// Read every agent this source ships, sorted by name.
    pub(crate) fn agents(&self) -> Vec<SquireAsset> {
        read_agents(&self.root.join("agents"))
    }

    /// The same agents as spawnable definitions, named `squire:<agent>`.
    ///
    /// Squire's agents are ordinary `agents/*.md` files, so they resolve through the one
    /// plugin-agent path the session already spawns from — prefix and all — instead of a second
    /// spawn route Jack would have to keep in step.
    pub(crate) fn agent_definitions(&self) -> Vec<jack_core::PluginAgent> {
        self.agents()
            .into_iter()
            .map(|asset| jack_core::PluginAgent {
                name: format!("squire:{}", asset.name),
                description: asset.summary,
                system: asset.body,
                tools: asset.tools,
                model: asset.model,
            })
            .collect()
    }
}

/// Find the Squire installation to read, cache first.
///
/// Returns `None` when Squire is not installed anywhere under `home`, which is
/// the normal state of a fresh config home that has never launched Squire.
pub(crate) fn resolve(home: &Path) -> Option<SquireSource> {
    if let Some(root) = cache_roots(home)
        .into_iter()
        .find(|dir| carries_assets(dir))
    {
        return Some(SquireSource {
            version: package_version(&root),
            root,
            from_cache: true,
        });
    }
    let root = home.join(PLUGIN_SUBPATH);
    if carries_assets(&root) {
        return Some(SquireSource {
            version: manifest_version(&root),
            root,
            from_cache: false,
        });
    }
    None
}

/// Every `@sniffski/squire` in the npx cache, newest first.
fn cache_roots(home: &Path) -> Vec<PathBuf> {
    let npx = home.join(CACHE_SUBPATH);
    let Ok(entries) = std::fs::read_dir(&npx) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|entry| {
            entry
                .path()
                .join("node_modules")
                .join(CACHE_PACKAGE[0])
                .join(CACHE_PACKAGE[1])
        })
        .filter(|dir| dir.join("package.json").is_file())
        .filter_map(|dir| {
            let modified = std::fs::metadata(&dir)
                .and_then(|meta| meta.modified())
                .ok()?;
            Some((modified, dir))
        })
        .collect();
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(_, dir)| dir).collect()
}

/// Whether `root` ships anything loadable.
fn carries_assets(root: &Path) -> bool {
    ["skills", "agents"]
        .iter()
        .any(|kind| root.join(*kind).is_dir() && !read_entries(&root.join(*kind)).is_empty())
}

/// The `version` field of a package manifest, if it parses.
fn package_version(root: &Path) -> Option<String> {
    let path = root.join("package.json");
    let text = std::fs::read_to_string(&path).ok()?;
    frontmatter_field(&text, "version", &path)
}

/// The `version` field of the plugin manifest, if it parses.
fn manifest_version(root: &Path) -> Option<String> {
    let path = root
        .join(crate::plugin_ident::MANIFEST_DIR)
        .join("plugin.json");
    let text = std::fs::read_to_string(&path).ok()?;
    frontmatter_field(&text, "version", &path)
}

#[cfg(test)]
fn read_skills(dir: &Path) -> Vec<SquireAsset> {
    read_entries(dir)
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path().join("SKILL.md");
            let text = std::fs::read_to_string(&path).ok()?;
            Some(parse(&text, &path, &name))
        })
        .collect()
}

fn read_agents(dir: &Path) -> Vec<SquireAsset> {
    read_entries(dir)
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(".md")?.to_owned();
            let path = entry.path();
            let text = std::fs::read_to_string(&path).ok()?;
            Some(parse(&text, &path, &stem))
        })
        .collect()
}

/// Directory entries sorted by name, skipping anything unreadable.
fn read_entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

/// A document split into its declared name, its description and its body.
///
/// Both Squire's `SKILL.md` files and its agent files open with YAML-ish
/// frontmatter carrying `name:` and `description:`. `fallback` is used for the
/// name when the frontmatter omits it.
fn parse(text: &str, path: &Path, fallback: &str) -> SquireAsset {
    let (front, body) = split_frontmatter(text);
    let name = front
        .and_then(|front| frontmatter_field(front, "name", path))
        .unwrap_or_else(|| fallback.to_owned());
    let summary = front
        .and_then(|front| frontmatter_field(front, "description", path))
        .unwrap_or_default();
    let tools = front
        .and_then(|front| frontmatter_field(front, "tools", path))
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|tool| !tool.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|tools: &Vec<String>| !tools.is_empty());
    // `inherit` is the frontmatter sentinel for "follow the lead", not a model name (#674).
    let model = front
        .and_then(|front| frontmatter_field(front, "model", path))
        .filter(|model| !model.is_empty() && model != "inherit");
    SquireAsset {
        name,
        summary,
        body: body.trim_start_matches('-').trim_start().to_owned(),
        tools,
        model,
    }
}

/// The frontmatter block and the body after it.
///
/// `None` for the block when the document does not open with a closed fence — the body is then
/// the whole document, which is how a frontmatter-less file still loads.
fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---") else {
        return (None, text);
    };
    let Some((front, body)) = rest.split_once("\n---") else {
        return (None, text);
    };
    (Some(front), body)
}

/// Read one declared field out of frontmatter-shaped text.
///
/// The same helper serves both the markdown frontmatter and the JSON manifests Squire ships, so a
/// JSON document (`"version": "1.2.3"`) keeps its own line read — trailing comma and quotes
/// tolerated, exactly as before.
///
/// #883: markdown frontmatter is YAML, so it goes through the shared reader the skill loader uses.
/// Read line by line, a `description: >-` came back as the literal indicator `>-` and its indented
/// body was dropped, so the asset indexed with no usable summary. Malformed YAML falls back to that
/// old line reader (the asset still loads) and says so, naming the file.
fn frontmatter_field(text: &str, key: &str, path: &Path) -> Option<String> {
    let json = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.trim_start().starts_with('{'));
    if !json {
        let block: Vec<&str> = text.lines().collect();
        match jack_skills::frontmatter::block(&block) {
            Ok(map) => {
                return map
                    .get(key)
                    .map(|value| value.trim_end_matches('\n').to_owned())
                    .filter(|value| !value.trim().is_empty())
            }
            Err(reason) => jack_provider::debug::log(&format!(
                "squire frontmatter: {} is not YAML ({reason}); using the line reader",
                path.display()
            )),
        }
    }
    // Only the head of the file can hold declared fields.
    for line in text.lines().take(40) {
        let line = line.trim();
        let line = line.strip_suffix(',').unwrap_or(line);
        let Some((found, value)) = line.split_once(':') else {
            continue;
        };
        if found.trim().trim_matches('"') != key {
            continue;
        }
        let value = value.trim().trim_matches('"').trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch HOME (no `tempfile` dep in this crate).
    fn scratch(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-797-squire-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn reads_a_skill_with_its_declared_heading_and_summary() {
        let home = scratch("case");
        let root = &home.join(PLUGIN_SUBPATH);
        write(
            &root.join("skills").join("ci").join("SKILL.md"),
            "---\nname: ci\ndescription: Drive CI.\n---\n\nBody here.\n",
        );
        let source = resolve(&home).expect("source");
        let skills = source.skills();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "ci");
        assert_eq!(skills[0].summary, "Drive CI.");
        assert!(skills[0].body.contains("Body here."));
        assert!(!source.is_from_cache());
    }

    /// #883, the exact defect: a folded (`>-`) description used to index as the literal `>-` and
    /// drop its indented body, so the model never saw a real summary. The full text must come back.
    #[test]
    fn a_folded_description_is_not_the_indicator() {
        let home = scratch("folded");
        write(
            &home
                .join(PLUGIN_SUBPATH)
                .join("skills")
                .join("deploy")
                .join("SKILL.md"),
            "---\nname: deploy\ndescription: >-\n  Deploy a build.\n  Use before ANY release.\n---\n\nBody.\n",
        );
        let skills = resolve(&home).expect("source").skills();
        assert_eq!(skills[0].summary, "Deploy a build. Use before ANY release.");
        assert_ne!(skills[0].summary, ">-");
    }

    /// Every remaining scalar form the issue names — literal, quoted and plain — parses to the
    /// text itself, never to its indicator or its quotes.
    #[test]
    fn every_scalar_form_reads_its_value() {
        for (tag, written, expects) in [
            (
                "literal",
                "description: |-\n  line one\n  line two\n",
                "line one\nline two",
            ),
            (
                "quoted",
                "description: \"A quoted description.\"\n",
                "A quoted description.",
            ),
            (
                "plain",
                "description: A plain single-line description.\n",
                "A plain single-line description.",
            ),
        ] {
            let home = scratch(tag);
            write(
                &home
                    .join(PLUGIN_SUBPATH)
                    .join("agents")
                    .join("presenter.md"),
                &format!("---\nname: presenter\n{written}---\nBODY\n"),
            );
            let agents = resolve(&home).expect("source").agents();
            assert_eq!(agents[0].summary, expects, "the {tag} form reads its value");
        }
    }

    /// The same helper reads JSON manifests: `"version": "1.2.3"` must keep answering.
    #[test]
    fn a_json_manifest_still_yields_its_version() {
        let home = scratch("json");
        let cached = &home
            .join(CACHE_SUBPATH)
            .join("abc123")
            .join("node_modules")
            .join("@sniffski")
            .join("squire");
        write(
            &cached.join("package.json"),
            "{\n  \"name\": \"@sniffski/squire\",\n  \"version\": \"1.2.3\"\n}\n",
        );
        write(
            &cached.join("skills").join("probe").join("SKILL.md"),
            "---\nname: probe\n---\n",
        );
        assert_eq!(
            resolve(&home).expect("source").version(),
            Some("1.2.3"),
            "a JSON manifest is not YAML and keeps its line read"
        );
    }

    #[test]
    fn reads_an_agent_named_after_its_file() {
        let home = scratch("case");
        let root = &home.join(PLUGIN_SUBPATH);
        write(
            &root.join("agents").join("presenter.md"),
            "---\ndescription: Present.\n---\n\nBody.\n",
        );
        let agents = resolve(&home).expect("source").agents();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].name, "presenter");
        assert_eq!(agents[0].summary, "Present.");
    }

    /// #797: a Squire agent becomes a spawnable definition — namespaced, with its body as the
    /// system prompt and its frontmatter `tools:`/`model:` carried through. `inherit` must not
    /// leak as a model id (#674).
    #[test]
    fn an_agent_becomes_a_spawnable_namespaced_definition() {
        let home = scratch("case");
        write(
            &home.join(PLUGIN_SUBPATH).join("agents").join("presenter.md"),
            "---\nname: presenter\ndescription: Present.\ntools: Read, Grep\nmodel: inherit\n---\nBODY-797\n",
        );
        let defs = resolve(&home).expect("source").agent_definitions();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "squire:presenter");
        assert_eq!(defs[0].description, "Present.");
        assert!(defs[0].system.contains("BODY-797"));
        assert_eq!(
            defs[0].tools.as_deref(),
            Some(&["Read".to_string(), "Grep".to_string()][..])
        );
        assert_eq!(
            defs[0].model, None,
            "`inherit` is the sentinel, not a model id"
        );
    }

    #[test]
    fn the_cache_wins_over_the_checkout() {
        let home = scratch("case");
        let cached = &home
            .join(CACHE_SUBPATH)
            .join("abc123")
            .join("node_modules")
            .join("@sniffski")
            .join("squire");
        write(
            &cached.join("package.json"),
            "{\n  \"name\": \"@sniffski/squire\",\n  \"version\": \"1.34.17\"\n}\n",
        );
        write(
            &cached.join("skills").join("mcp-lifecycle").join("SKILL.md"),
            "---\nname: mcp-lifecycle\n---\n",
        );
        write(
            &home
                .join(PLUGIN_SUBPATH)
                .join("agents")
                .join("presenter.md"),
            "---\n---\n",
        );
        let source = resolve(&home).expect("source");
        assert!(source.is_from_cache());
        assert_eq!(source.version(), Some("1.34.17"));
        assert_eq!(source.skills()[0].name, "mcp-lifecycle");
    }

    #[test]
    fn a_cache_entry_with_no_assets_falls_through_to_the_checkout() {
        let home = scratch("case");
        let cached = &home
            .join(CACHE_SUBPATH)
            .join("abc123")
            .join("node_modules")
            .join("@sniffski")
            .join("squire");
        write(
            &cached.join("package.json"),
            "{\n  \"version\": \"1.34.17\"\n}\n",
        );
        let plugin = &home.join(PLUGIN_SUBPATH);
        write(
            &plugin
                .join(crate::plugin_ident::MANIFEST_DIR)
                .join("plugin.json"),
            "{\n  \"version\": \"0.9.16\"\n}\n",
        );
        write(&plugin.join("agents").join("presenter.md"), "---\n---\n");
        let source = resolve(&home).expect("source");
        assert!(!source.is_from_cache());
        assert_eq!(source.version(), Some("0.9.16"));
    }

    #[test]
    fn nothing_installed_resolves_to_nothing() {
        let home = scratch("case");
        assert!(resolve(&home).is_none());
    }

    #[test]
    fn a_document_without_frontmatter_keeps_its_body() {
        let asset = parse("Plain text.\n", Path::new("/x/SKILL.md"), "fallback");
        assert_eq!(asset.name, "fallback");
        assert_eq!(asset.summary, "");
        assert!(asset.body.contains("Plain text."));
    }
}
