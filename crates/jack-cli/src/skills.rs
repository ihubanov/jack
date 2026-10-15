//! Discovered skills → the text the model is sent (#187).
//!
//! The skills loader (`jack-skills`, #67/#176) discovers skills across the compiled-in **bundled**
//! layer and the managed/user/project on-disk layers. Until #187 **nothing in turn construction
//! read them** — only `--dump-skills` did — so the two skills Jack ships were compiled into the
//! binary and invisible to the model (the third capability-present / surface-absent defect in two
//! days, after #140 and #181).
//!
//! This module builds the **`## Skills` section** appended by [`crate::session_facts::compose`] to
//! whatever base system prompt a turn sends — the assembled prompt, or a `--system-prompt` /
//! `--append-system-prompt` override (#155 S1). The section names every discovered skill and carries
//! its body; it is **empty** when nothing is discovered, so the base prompt is unchanged.
//!
//! **Jack's own design, not observed behaviour** (see the provenance fragment, `#187`). The
//! reference exposes a lightweight skill *summary* and loads bodies on demand (spec §1.4); Jack has
//! no on-demand skill-load surface, so it discloses the summary **and** the body up front. That is
//! a deliberate divergence, chosen because a skill the model cannot read is a skill it cannot use,
//! and stated here rather than passed off as parity.

use std::path::{Path, PathBuf};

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

/// Every skill visible to this session (#67/#176): the compiled-in bundled set plus the
/// managed/user/project on-disk layers.
#[must_use]
pub(crate) fn discovered(config_home: &Path, cwd: &Path) -> jack_skills::SkillSet {
    let (managed, user, project) = layer_paths(config_home, cwd);
    jack_skills::discover_layers(&managed, &user, &project)
}

/// The `## Skills` section to **append** to the base system prompt — empty when no skill is
/// discovered, so an unskilled session sends exactly the base prompt it sent before #187. It is
/// appended by [`crate::session_facts::compose`] (the one composer the live turn and
/// `--dump-system-prompt` share).
#[must_use]
pub(crate) fn skills_section(config_home: &Path, cwd: &Path) -> String {
    let set = discovered(config_home, cwd);
    if set.skills().is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n## Skills\n\nYou have these skills. When one fits the task, follow its guidance.\n",
    );
    for skill in set.skills() {
        out.push_str(&format!(
            "\n### {} ({})\n",
            skill.name,
            skill.source.as_str()
        ));
        if !skill.description.is_empty() {
            out.push_str(&format!("\n{}\n", skill.description));
        }
        let body = skill.body.trim();
        if !body.is_empty() {
            out.push_str(&format!("\n{body}\n"));
        }
    }
    out
}

// The full system prompt a turn sends is no longer assembled here: `--dump-system-prompt` and the
// live turn both go through [`crate::session_facts::compose`], which assembles the registry
// sections and appends [`skills_section`]. Keeping a second composer here is what let the dump and
// the live prompt drift apart, so it was removed rather than left as a parallel copy.
