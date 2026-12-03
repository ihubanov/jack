//! `takeover config` — copying the source install's config categories into Jack's home (spec §5.1,
//! §6, §10).
//!
//! Four categories, and only four: `agents`, `skills`, `commands`, `hooks`. Everything else in the
//! source root — the state file, `plugins/`, the settings files, the caches — is §10's excluded set
//! and is never opened here.
//!
//! Two rules govern the copying:
//!
//! * **Live names only** (§5.1): a `.off`, `.bak` or other sidecar is SKIPPED and reported with a
//!   named reason. A structural mismatch is skipped too, never "made to fit" by inventing
//!   frontmatter — the observation found a `SKILL.md.off` and a `SKILL.md.bak-*` in the wild, so
//!   both rules are exercised by real data.
//! * **Prefix-anchored path rewrite** (§6): the source root string becomes Jack's destination, so an
//!   imported script points at paths that exist. Everything else is byte-identical.
//!
//! ## Two layers, and TWO source roots (#743)
//!
//! The source install has the same two layers Jack does: a **user** home (the source config
//! directory under `$HOME`) and a **project** directory (the same directory name under the
//! repository root). The name is a captured literal and lives only in
//! `ident::SOURCE_CONFIG_DIR_NAMES`, so this prose does not spell it (§8, ruling 2). Before #743 the
//! importer had one source root and used it for BOTH passes, so `--project-only` copied the
//! source's USER skills into `<repo>/.jack/skills` — a wrong-layer import the operator measured 18
//! skills wide — and it missed the repository's `agents` directory entirely.
//!
//! Each pass now reads from its own source root:
//!
//! | Pass | Source | Destination |
//! |---|---|---|
//! | user | `<source-root>/…` (`--root`, else the probe order in `ident`) | `<config-home>/…` |
//! | project | the source config directory under `<cwd>`, probed in order | `<cwd>/.jack/…` |
//!
//! A layer with no source directory is a finding, not a failure (§3.3).
//!
//! Jack reads skills from three layers (`skills::layer_paths`), so a USER skill lands in
//! `<config-home>/skills` — the layer Jack discovers without `/etc/jack` and without the user being
//! in a particular repository — and a PROJECT skill lands in `<cwd>/.jack/skills`.
//!
//! ## Hooks are copied, and the report says they are NOT active (#743)
//!
//! Jack fires hooks from the `hooks` block of a settings layer
//! (`jack_core::hooks::session_hooks`), not from the `hooks/` directory, so copying a script does
//! not make it run. §10 excludes `settings.json` from the import — settings merge is a permissions
//! decision — so this module does **not** write Jack's settings. It reads the source's `hooks` block
//! (read-only, never copied) and reports the exact block to paste into Jack's settings, with the
//! paths already rewritten. The report says `copied, NOT active` and carries that snippet, which is
//! the alternative the issue names to translating the wiring itself.

use std::fs;
use std::path::{Path, PathBuf};

use crate::takeover::report::{Action, ItemReport, Layer, Report, SkipReason};
use crate::takeover::source;

/// Which layers a `config` run touches (§3.1 `--project-only` / `--global-only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Both layers — the default.
    Both,
    /// Only the repository's own `.jack` layer.
    ProjectOnly,
    /// Only the config home's layer.
    GlobalOnly,
}

impl Scope {
    /// Whether the config-home layer is in scope.
    #[must_use]
    pub fn global(self) -> bool {
        matches!(self, Self::Both | Self::GlobalOnly)
    }

    /// Whether the repository layer is in scope.
    #[must_use]
    pub fn project(self) -> bool {
        matches!(self, Self::Both | Self::ProjectOnly)
    }
}

/// The four importable categories (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// `<root>/agents/<name>.md` — YAML frontmatter plus markdown body.
    Agents,
    /// `<root>/skills/<name>/SKILL.md` plus `references/`.
    Skills,
    /// `<root>/commands/` — copied if present.
    Commands,
    /// `<root>/hooks/*.sh` — executable, path-rewritten.
    Hooks,
}

impl Category {
    /// Every category, in report order.
    pub const ALL: [Self; 4] = [Self::Agents, Self::Skills, Self::Commands, Self::Hooks];

    /// The lowercase name used in reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "agent",
            Self::Skills => "skill",
            Self::Commands => "command",
            Self::Hooks => "hook",
        }
    }

    /// The source subdirectory this category reads. Destinations share the name.
    #[must_use]
    pub fn dir(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Skills => "skills",
            Self::Commands => "commands",
            Self::Hooks => "hooks",
        }
    }

    /// Whether this category has a repository (`.jack`) layer at all.
    ///
    /// Agents do (#743): the operator's tree carries a repository `agents` directory with 19
    /// project agents, and before #743 they were never imported because this returned `false` for
    /// agents. Hooks do not: Jack reads hook wiring from a SETTINGS layer, not from
    /// `<repo>/.jack/hooks`, so a project hook copy would land in a directory nothing reads.
    #[must_use]
    pub fn has_project_layer(self) -> bool {
        matches!(self, Self::Skills | Self::Commands | Self::Agents)
    }

    /// Whether `path` has the shape this category expects (§5.1 — never "made to fit").
    #[must_use]
    pub fn has_expected_shape(self, path: &Path) -> bool {
        match self {
            // An agent is a flat `<name>.md`.
            Self::Agents | Self::Commands => {
                path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md")
            }
            // A skill is a directory carrying `SKILL.md` (+ optional `references/`).
            Self::Skills => path.is_dir() && path.join("SKILL.md").is_file(),
            // A hook is an executable file; the observation found `.sh`, but the extension is not
            // the contract — a hook is whatever the settings entry names.
            Self::Hooks => path.is_file(),
        }
    }
}

/// Count how many importable items each category holds, for `detect` (§3.2).
#[must_use]
pub fn counts(root: &Path) -> Vec<(&'static str, usize)> {
    Category::ALL
        .iter()
        .map(|cat| {
            let dir = root.join(cat.dir());
            let live = source::entries(&dir)
                .into_iter()
                .filter(|p| is_live_name(p) && cat.has_expected_shape(p))
                .count();
            (cat.label(), live)
        })
        .collect()
}

/// Whether `path`'s name is the live one — not an `.off` / `.bak*` / `~` sidecar (§5.1).
fn is_live_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.starts_with('.') || name.ends_with('~') {
        return false;
    }
    // `SKILL.md.off`, `agent.md.bak-2026-01-01`, `hook.sh.disabled` — a sidecar appends to the live
    // name, so the live name is the one whose extension is the expected final one.
    // `.md-backup` is the spelling the operator's tree carried (#743) — a backup of the live file,
    // not an item, so it is skipped for the same reason an `.off` is.
    !name.contains(".bak")
        && !name.ends_with(".off")
        && !name.ends_with(".disabled")
        && !name.ends_with(".orig")
        && !name.ends_with(".md-backup")
}

/// Rewrite every embedded source-root path to Jack's config home (§6).
///
/// Prefix-anchored and textual: the source root string becomes Jack's home, everywhere it appears.
/// This is deliberately NOT a general path search — a blanket replacement of "anything that looks like a
/// home directory" corrupts content, so relative paths, URLs and unrelated absolute paths stay
/// byte-identical. Idempotent: after one import the prefix is gone, so a second finds nothing to do.
#[must_use]
pub fn rewrite_paths(content: &[u8], source_root: &Path, jack_home: &Path) -> Vec<u8> {
    let from = source_root.to_string_lossy();
    if from.is_empty() || !content.windows(from.len()).any(|w| w == from.as_bytes()) {
        return content.to_vec();
    }
    let to = jack_home.to_string_lossy();
    String::from_utf8_lossy(content)
        .replace(from.as_ref(), to.as_ref())
        .into_bytes()
}

/// The source install's PROJECT layer under `cwd` — the source config directory name under `cwd`,
/// probed in `ident`'s order (#743).
///
/// The user root and the project root are DIFFERENT directories, and before #743 the importer used
/// the user root for both passes, which is how `--project-only` wrote 18 user skills into the
/// project. The official name is probed first, matching [`source::default_under`]'s rule for the
/// user root, so an install carrying both behaves the same way in each layer.
///
/// `None` when neither exists: a repository with no source project directory has no project items
/// to import, which is a finding rather than an error (§3.3).
#[must_use]
pub fn project_source_root(cwd: &Path) -> Option<PathBuf> {
    crate::takeover::ident::SOURCE_CONFIG_DIR_NAMES
        .iter()
        .map(|name| cwd.join(name))
        .find(|dir| source::is_readable_dir(dir))
}

/// Run `takeover config` (spec §5.1, #743).
///
/// # Errors
///
/// A message when a directory cannot be created or a file cannot be read or written. A refusal is
/// NOT an error: it is a row (`exists, kept`) and the walk continues, so one already-imported file
/// does not stop the rest of the tree.
pub fn run(
    source_root: &Path,
    jack_home: &Path,
    cwd: &Path,
    scope: Scope,
    dry_run: bool,
    force: bool,
) -> Result<Report, String> {
    let mut report = Report::default();
    // #759: the adoption pass edits what this copy lands, so the copy has to know the adopted form
    // to recognise it on a re-run. Both inputs are read here, from the DESTINATION layers, so a
    // second `takeover config` reports `already current` instead of `exists, kept` — which exited 1
    // on a tree the previous run had finished.
    let ctx = Ctx {
        dry_run,
        force,
        configured: crate::takeover::adopt::configured_servers(jack_home, cwd),
        facts: fs::read(
            cwd.join(jack_config::PROJECT_SETTINGS_DIR)
                .join(crate::takeover::adopt::PROJECT_FACTS_FILE),
        )
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .filter(|text| !text.trim().is_empty()),
    };

    // The USER pass: the source's own config home into Jack's config home (§5.1).
    if scope.global() {
        import_tree(source_root, jack_home, Layer::User, &ctx, &mut report)?;
        // §10 forbids importing `settings.json`, so the wiring is READ and reported, never copied.
        report_hook_wiring(source_root, jack_home, &mut report);
    }

    // The PROJECT pass: the repository's OWN source directory into `<cwd>/.jack` (#743). Reading the
    // user root here is the defect the operator measured — it wrote 18 user skills into the project
    // — because the project pass had no source of its own.
    if scope.project() {
        let project_dest = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
        match project_source_root(cwd) {
            // When the run happens IN the config home (`cwd` = `$HOME`, `jack_home` = `$HOME/.jack`)
            // the two destinations are the SAME directory, so the user pass already wrote it and a
            // second pass would report every row twice.
            Some(src) if project_dest != jack_home => {
                import_tree(&src, &project_dest, Layer::Project, &ctx, &mut report)?;
            }
            Some(_) => {}
            // Only an EXPLICIT `--project-only` run reports the absence: on the default `both` run a
            // repository with no source project directory is ordinary, and a note on every such run
            // would be noise over the user layer's real rows.
            None if scope == Scope::ProjectOnly => report.notes.push(format!(
                "project: no source layer under {} — nothing project-scoped to import",
                cwd.display()
            )),
            None => {}
        }
    }

    Ok(report)
}

/// Copy every live item under `src_root` into `dest_home`, one category at a time.
fn import_tree(
    src_root: &Path,
    dest_home: &Path,
    layer: Layer,
    ctx: &Ctx,
    report: &mut Report,
) -> Result<(), String> {
    for category in Category::ALL {
        // A category with no layer at this level is not a finding: hooks have no project layer.
        if layer == Layer::Project && !category.has_project_layer() {
            continue;
        }
        let src_dir = src_root.join(category.dir());
        // An absent category is a finding, not a failure (§3.3).
        if !src_dir.is_dir() {
            continue;
        }
        let dest_root = dest_home.join(category.dir());

        for path in source::entries(&src_dir) {
            // §5.1: a sidecar or an unexpected shape is reported as a named skip, never imported
            // and never silently dropped.
            if !is_live_name(&path) {
                let name = item_name(category, &path);
                report
                    .items
                    .push(skip(category, &path, SkipReason::NotTheLiveName, name));
                continue;
            }
            if !category.has_expected_shape(&path) {
                let name = item_name(category, &path);
                report
                    .items
                    .push(skip(category, &path, SkipReason::StructuralMismatch, name));
                continue;
            }
            import_into(
                src_root, dest_home, &path, &dest_root, category, layer, ctx, report,
            )?;
        }
    }
    Ok(())
}

fn skip(category: Category, source: &Path, reason: SkipReason, name: String) -> ItemReport {
    ItemReport {
        category: category.label(),
        source: source.to_path_buf(),
        destination: PathBuf::new(),
        action: Action::Skip(reason),
        layer: None,
        name,
    }
}

/// The name the operator recognises an item by (#743).
///
/// A skill is named by its DIRECTORY: printing `SKILL.md` named the one file every skill shares, so
/// a tree of eighteen skills rendered eighteen identical rows. An agent, command or hook is named by
/// its file stem.
fn item_name(category: Category, path: &Path) -> String {
    let stem = match category {
        Category::Skills => path.file_name(),
        _ => path.file_stem().or_else(|| path.file_name()),
    };
    stem.and_then(|n| n.to_str())
        .unwrap_or(category.label())
        .to_string()
}

/// What every item write needs, bundled so the per-item helpers stay readable.
struct Ctx {
    dry_run: bool,
    force: bool,
    /// The MCP servers this project actually has — the agent tool audit's input (#759).
    configured: std::collections::BTreeSet<String>,
    /// The operator's shared project-facts block, if they wrote one (#759 repair 5).
    facts: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn import_into(
    src_root: &Path,
    dest_home: &Path,
    src: &Path,
    dest_root: &Path,
    category: Category,
    layer: Layer,
    ctx: &Ctx,
    report: &mut Report,
) -> Result<(), String> {
    let Some(name) = src.file_name() else {
        return Ok(());
    };

    // A skill is a directory: `SKILL.md` plus an optional `references/` tree.
    if category == Category::Skills {
        let skill = name.to_string_lossy().into_owned();
        let dest = dest_root.join(name).join("SKILL.md");
        write_one(
            src_root,
            dest_home,
            &src.join("SKILL.md"),
            &dest,
            category,
            layer,
            &skill,
            ctx,
            report,
        )?;
        // §5.1: a `SKILL.md.bak-*` sitting beside the live file is SKIPPED and the skip is
        // reported — the observation found exactly this shape in the wild.
        for sidecar in source::entries(src) {
            if sidecar.is_file() && !is_live_name(&sidecar) {
                let sidecar_name = sidecar
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sidecar");
                report.items.push(skip(
                    category,
                    &sidecar,
                    SkipReason::NotTheLiveName,
                    format!("{skill}/{sidecar_name}"),
                ));
            }
        }
        let refs = src.join("references");
        if refs.is_dir() {
            for entry in source::entries(&refs) {
                if !entry.is_file() || !is_live_name(&entry) {
                    continue;
                }
                let Some(ref_name) = entry.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let ref_dest = dest_root.join(name).join("references").join(ref_name);
                let label = format!("{skill}/{ref_name}");
                write_one(
                    src_root, dest_home, &entry, &ref_dest, category, layer, &label, ctx, report,
                )?;
            }
        }
        return Ok(());
    }

    let dest = dest_root.join(name);
    let label = item_name(category, src);
    write_one(
        src_root, dest_home, src, &dest, category, layer, &label, ctx, report,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_one(
    src_root: &Path,
    dest_home: &Path,
    src: &Path,
    dest: &Path,
    category: Category,
    layer: Layer,
    name: &str,
    ctx: &Ctx,
    report: &mut Report,
) -> Result<(), String> {
    let contents = fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let rewritten = rewrite_paths(&contents, src_root, dest_home);

    // §6 reconciles with §3.5 here, and the order matters: an import that would leave the
    // destination's bytes UNCHANGED is `skip` (already-current) — re-running an import is not an
    // error — and only an import that would actually CHANGE an existing file is `exists, kept`
    // without `--force`. That is a ROW, not an abort (#743): before, the first differing file
    // stopped the whole run with a wall of `refusing to overwrite …` lines.
    // #759: the bytes a finished adoption would leave. The adoption pass edits what this copy
    // lands, so on a re-run the destination holds the ADOPTED form while `rewritten` holds the
    // pristine one — comparing only the pristine bytes reported every adopted file as
    // `exists, kept` (exit 1) on a tree the previous run had already completed.
    let adopted: Option<Vec<u8>> = match category {
        Category::Agents | Category::Skills => {
            let (text, _) = crate::takeover::adopt::adopt_text(
                &String::from_utf8_lossy(&rewritten),
                category.dir(),
                &ctx.configured,
                ctx.facts.as_deref(),
            );
            Some(text.into_bytes())
        }
        _ => None,
    };

    let action = if dest.exists() {
        let existing = fs::read(dest).map_err(|e| format!("read {}: {e}", dest.display()))?;
        if existing == rewritten || adopted.as_deref() == Some(existing.as_slice()) {
            Action::Skip(SkipReason::AlreadyCurrent)
        } else if ctx.force {
            Action::Overwrite
        } else {
            Action::Refused
        }
    } else {
        Action::Create
    };

    if !ctx.dry_run && matches!(action, Action::Create | Action::Overwrite) {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(dest, &rewritten).map_err(|e| format!("write {}: {e}", dest.display()))?;
        // Preserve the executable bit on hooks — an imported hook that cannot run is not imported.
        if category == Category::Hooks {
            copy_mode(src, dest);
        }
    }

    report.items.push(ItemReport {
        category: category.label(),
        source: src.to_path_buf(),
        destination: dest.to_path_buf(),
        action,
        layer: Some(layer),
        name: name.to_string(),
    });
    Ok(())
}

/// Report which copied hooks are wired in the source, and the settings block that would enable the
/// rest (#743).
///
/// Jack fires hooks from the `hooks` block of a settings layer
/// (`jack_core::hooks::session_hooks`), NOT from the `hooks/` directory, so a copied script is inert
/// until a settings entry names it. §10 forbids importing `settings.json` — it also carries
/// `permissions`, and importing them would change Jack's security posture — so this reads the
/// source's `hooks` block (read-only, never copied into Jack) and reports it with the source-root
/// prefix rewritten, which is the exact text the operator pastes into their own settings.
///
/// Emitted only when a hook was actually copied, so a run with no hooks says nothing at all.
fn report_hook_wiring(src_root: &Path, jack_home: &Path, report: &mut Report) {
    let copied: Vec<String> = report
        .items
        .iter()
        .filter(|i| {
            // Every hook that is ON DISK after the walk: created, overwritten, kept, or already
            // current from an earlier run. The two remaining skips mean nothing landed, and there
            // is nothing to wire. Keeping `already current` in is deliberate — the note must not
            // vanish on the second run, when the operator is still the one who has to paste it.
            i.category == Category::Hooks.label()
                && matches!(
                    i.action,
                    Action::Create
                        | Action::Overwrite
                        | Action::Refused
                        | Action::Skip(SkipReason::AlreadyCurrent)
                )
        })
        .map(|i| i.name.clone())
        .collect();
    if copied.is_empty() {
        return;
    }
    let names = copied.join(", ");
    let settings = jack_home.join("settings.json");
    let wiring = fs::read(src_root.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("hooks").cloned())
        .filter(|hooks| !hooks.is_null());

    match wiring {
        Some(hooks) => {
            // §6 applies to the snippet too: a command naming the source root must name Jack's home,
            // or the pasted entry runs a script that is not where it says it is.
            // Compact, not pretty: the note is ONE report line, and a pretty-printed block would
            // break the one-row-per-finding shape the report renders in.
            let text = serde_json::to_string(&hooks).unwrap_or_default();
            let rewritten = rewrite_paths(text.as_bytes(), src_root, jack_home);
            report.notes.push(format!(
                "hooks: copied, NOT active ({names}) — Jack fires hooks from a settings layer, not \
                 the hooks/ dir. Add this `hooks` block to {} to enable them: {}",
                settings.display(),
                String::from_utf8_lossy(&rewritten)
            ));
        }
        None => report.notes.push(format!(
            "hooks: copied, NOT active ({names}) — the source wired none of them in \
             {}/settings.json, so there is nothing to translate. To run one, add a `hooks` entry to \
             {} naming its command and its event (SessionStart, PreToolUse, Stop, …).",
            src_root.display(),
            settings.display()
        )),
    }
}

/// Give `dest` the permission bits of `src`, so an imported hook stays executable.
///
/// A no-op off unix, where the executable bit is not a separate mode.
fn copy_mode(src: &Path, dest: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(src) {
            let _ =
                fs::set_permissions(dest, fs::Permissions::from_mode(meta.permissions().mode()));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecars_are_not_live_names() {
        assert!(is_live_name(Path::new("SKILL.md")));
        assert!(is_live_name(Path::new("dispatch-guard.sh")));
        assert!(!is_live_name(Path::new("SKILL.md.off")));
        assert!(!is_live_name(Path::new("agent.md.bak-20261022")));
        assert!(!is_live_name(Path::new(".DS_Store")));
        assert!(!is_live_name(Path::new("hook.sh~")));
    }

    #[test]
    fn paths_are_rewritten_from_the_source_root_to_the_jack_home() {
        // The literal is built from the captured identifier, so this file carries it nowhere
        // inline (§8) — the module has exactly two pinned occurrences, both in `ident`.
        let src_root = format!(
            "/home/u/{}",
            crate::takeover::ident::SOURCE_CONFIG_DIR_NAMES[0]
        );
        let content = format!("#!/bin/sh\nexec {src_root}/hooks/x.sh\n");
        let out = rewrite_paths(
            content.as_bytes(),
            Path::new(&src_root),
            Path::new("/home/u/.jack"),
        );
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("/home/u/.jack/hooks/x.sh"), "got {text}");
        assert!(
            !text.contains(&src_root),
            "the source prefix must not survive an import (§6)"
        );
    }

    #[test]
    fn content_without_the_prefix_is_byte_identical() {
        let content = b"# a skill that names no absolute path\nrelative/path here\n";
        let out = rewrite_paths(content, Path::new("/src"), Path::new("/dst"));
        assert_eq!(out, content.to_vec());
    }

    #[test]
    fn the_rewrite_is_idempotent() {
        let once = rewrite_paths(b"/src/x", Path::new("/src"), Path::new("/home/u/.jack"));
        let twice = rewrite_paths(&once, Path::new("/src"), Path::new("/home/u/.jack"));
        assert_eq!(once, twice, "a second import must not double-rewrite (§6)");
    }

    /// #743: agents DO have a project layer — the operator's repository `agents` directory was never
    /// imported because this returned `false`. Hooks stay user-only: Jack reads hook wiring from a
    /// settings layer, so a project hook copy would land in a directory nothing reads.
    #[test]
    fn agents_skills_and_commands_have_a_project_layer_but_hooks_do_not() {
        assert!(Category::Agents.has_project_layer());
        assert!(Category::Skills.has_project_layer());
        assert!(Category::Commands.has_project_layer());
        assert!(!Category::Hooks.has_project_layer());
    }

    /// #743: a skill is named by its DIRECTORY, not by the `SKILL.md` every skill shares — the
    /// defect that made eighteen skills render eighteen identical rows.
    #[test]
    fn a_skill_is_named_by_its_directory() {
        assert_eq!(
            item_name(Category::Skills, Path::new("/src/skills/herdr-dispatch")),
            "herdr-dispatch"
        );
        assert_ne!(
            item_name(Category::Skills, Path::new("/src/skills/one")),
            item_name(Category::Skills, Path::new("/src/skills/two")),
            "two skills must not share a name"
        );
        assert_eq!(
            item_name(Category::Agents, Path::new("/src/agents/reviewer.md")),
            "reviewer",
            "an agent is named by its file stem"
        );
    }

    /// #743: `.md-backup` is a backup, not an item.
    #[test]
    fn an_md_backup_is_not_a_live_name() {
        assert!(!is_live_name(Path::new("notes.md-backup")));
    }
}
