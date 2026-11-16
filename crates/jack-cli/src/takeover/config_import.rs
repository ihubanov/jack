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
//! * **Prefix-anchored path rewrite** (§6): the source root string becomes Jack's config home, so an
//!   imported script points at paths that exist. Everything else is byte-identical.
//!
//! ## Destinations (verified constants, spec §5.1's table)
//!
//! | Category | Jack destination |
//! |---|---|
//! | skills | `managed_content_dir()/skills` (managed), `<config-home>/skills` (user), `<cwd>/.jack/skills` (project) |
//! | agents | `<config-home>/agents/` |
//! | hooks | `<config-home>/hooks/` |
//! | commands | `<config-home>/commands/` |
//!
//! Jack reads skills from three layers (`skills::layer_paths`), so a skill import lands in the USER
//! layer (`<config-home>/skills`) — the one Jack discovers without `/etc/jack` and without the user
//! being in a particular repository. `--project-only` puts it in the project layer instead.

use std::fs;
use std::path::{Path, PathBuf};

use crate::takeover::report::{Action, ItemReport, Report, SkipReason};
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
    /// Jack discovers skills from `<cwd>/.jack/skills` (`skills::layer_paths`), but agents come only
    /// from a plugin root or the built-in set and hooks only from `hooks/hooks.json`, so a
    /// `--project-only` run has nowhere to put either.
    #[must_use]
    pub fn has_project_layer(self) -> bool {
        matches!(self, Self::Skills | Self::Commands)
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
    !name.contains(".bak")
        && !name.ends_with(".off")
        && !name.ends_with(".disabled")
        && !name.ends_with(".orig")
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

/// Run `takeover config` (spec §5.1).
///
/// # Errors
///
/// A message when a directory cannot be created or a file cannot be read or written. A refusal is
/// not an error: it is reported, and the caller maps it to exit `1` (§3.5).
pub fn run(
    source_root: &Path,
    jack_home: &Path,
    cwd: &Path,
    scope: Scope,
    dry_run: bool,
    force: bool,
) -> Result<Report, String> {
    let mut report = Report::default();
    let project_layer = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
    let mut ctx = Ctx {
        source_root,
        jack_home,
        dry_run,
        force,
    };

    for category in Category::ALL {
        let src_dir = source_root.join(category.dir());
        // An absent category is a finding, not a failure (§3.3).
        if !src_dir.is_dir() {
            continue;
        }

        for path in source::entries(&src_dir) {
            // §5.1: a sidecar or an unexpected shape is reported as a named skip, never imported
            // and never silently dropped.
            if !is_live_name(&path) {
                report
                    .items
                    .push(skip(category, &path, SkipReason::NotTheLiveName));
                continue;
            }
            if !category.has_expected_shape(&path) {
                report
                    .items
                    .push(skip(category, &path, SkipReason::StructuralMismatch));
                continue;
            }

            if scope.global() {
                let dest_root = jack_home.join(category.dir());
                import_into(&mut ctx, &path, &dest_root, category, &mut report)?;
            }
            // The two layers are the config home and `<cwd>/.jack` (§5.1). When the run happens IN
            // the home directory those are the SAME directory, so the project pass would write the
            // same destination a second time and report it twice — seen live from `$HOME`, where
            // `~/.jack/skills/herdr-dispatch/SKILL.md` appeared as two identical rows.
            if scope.project() && category.has_project_layer() && project_layer != jack_home {
                let dest_root = project_layer.join(category.dir());
                import_into(&mut ctx, &path, &dest_root, category, &mut report)?;
            }
        }
    }

    Ok(report)
}

fn skip(category: Category, source: &Path, reason: SkipReason) -> ItemReport {
    ItemReport {
        category: category.label(),
        source: source.to_path_buf(),
        destination: PathBuf::new(),
        action: Action::Skip(reason),
    }
}

/// What every item write needs, bundled so the per-item helpers stay readable.
struct Ctx<'a> {
    source_root: &'a Path,
    jack_home: &'a Path,
    dry_run: bool,
    force: bool,
}

fn import_into(
    ctx: &mut Ctx<'_>,
    src: &Path,
    dest_root: &Path,
    category: Category,
    report: &mut Report,
) -> Result<(), String> {
    let Some(name) = src.file_name() else {
        return Ok(());
    };

    // A skill is a directory: `SKILL.md` plus an optional `references/` tree.
    if category == Category::Skills {
        let dest = dest_root.join(name).join("SKILL.md");
        write_one(ctx, &src.join("SKILL.md"), &dest, category, report)?;
        // §5.1: a `SKILL.md.bak-*` sitting beside the live file is SKIPPED and the skip is
        // reported — the observation found exactly this shape in the wild, so it is a rule the
        // report has to state out loud rather than a case the walk quietly passes over.
        for sidecar in source::entries(src) {
            if sidecar.is_file() && !is_live_name(&sidecar) {
                report
                    .items
                    .push(skip(category, &sidecar, SkipReason::NotTheLiveName));
            }
        }
        let refs = src.join("references");
        if refs.is_dir() {
            for entry in source::entries(&refs) {
                if !entry.is_file() || !is_live_name(&entry) {
                    continue;
                }
                let Some(ref_name) = entry.file_name() else {
                    continue;
                };
                let ref_dest = dest_root.join(name).join("references").join(ref_name);
                write_one(ctx, &entry, &ref_dest, category, report)?;
            }
        }
        return Ok(());
    }

    let dest = dest_root.join(name);
    write_one(ctx, src, &dest, category, report)
}

fn write_one(
    ctx: &Ctx<'_>,
    src: &Path,
    dest: &Path,
    category: Category,
    report: &mut Report,
) -> Result<(), String> {
    let contents = fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let rewritten = rewrite_paths(&contents, ctx.source_root, ctx.jack_home);

    // §6 reconciles with §3.5 here, and the order matters: an import that would leave the
    // destination's bytes UNCHANGED is `skip` (already-current) — re-running an import is not an
    // error — and only an import that would actually CHANGE an existing file is `refused` without
    // `--force`.
    let action = if dest.exists() {
        let existing = fs::read(dest).map_err(|e| format!("read {}: {e}", dest.display()))?;
        if existing == rewritten {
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
    });
    Ok(())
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

    #[test]
    fn agents_and_hooks_have_no_project_layer() {
        assert!(!Category::Agents.has_project_layer());
        assert!(!Category::Hooks.has_project_layer());
        assert!(Category::Skills.has_project_layer());
        assert!(Category::Commands.has_project_layer());
    }
}
