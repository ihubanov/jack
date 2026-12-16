//! Compiled-in **bundled** skills (#176).
//!
//! Jack ships its own skills, **compiled into the binary**, so a built-in never waits on the plugin
//! mechanism (#155) or reads the user's config home. They load at the **lowest** precedence: a
//! `managed`/`user`/`project` skill of the same name overrides the bundled one.
//!
//! The source form — compiled-in `SKILL.md` rather than an on-disk bundle or a plugin — is a
//! **supervisor ruling under precedent** (`docs/operator-decisions.md`, #176), not an operator
//! ruling: the plugin mechanism is itself an open issue, and making every built-in depend on it
//! would make each wait on it. If plugins later deliver these, the *sources* move; the decision does
//! not reverse.

/// The token a bundled body writes where the manifest directory belongs.
///
/// The body cannot spell the directory itself: `ops/publish-voice-gate.sh` denylists the vendor
/// word, and every spelling of it in a bundled skill is a hit that then needs an allowlist row.
/// A placeholder is not prose — it survives rewording, and the loaded body still shows the real
/// name.
///
/// Deliberately a **token only, no value**: `jack-skills` sits BELOW `jack-cli`, which already
/// defines the one real name as `plugin_ident::MANIFEST_DIR`, so keeping a copy here would be a
/// second literal the gate has to excuse. [`crate::SkillSet::fill_manifest_dir`] takes the directory
/// from the caller instead.
pub const MANIFEST_DIR_PLACEHOLDER: &str = "{{MANIFEST_DIR}}";

/// One compiled-in bundled skill.
pub struct BundledSkill {
    /// The skill's name (matches its directory under `bundled/`).
    pub name: &'static str,
    /// The `SKILL.md` text, compiled in.
    pub body: &'static str,
}

/// The bundled skills Jack ships. Ordered by name; precedence is lowest (overridable per layer).
pub const BUNDLED: &[BundledSkill] = &[
    BundledSkill {
        name: "batch",
        body: include_str!("../bundled/batch/SKILL.md"),
    },
    BundledSkill {
        name: "board",
        body: include_str!("../bundled/board/SKILL.md"),
    },
    BundledSkill {
        name: "ci-watch",
        body: include_str!("../bundled/ci-watch/SKILL.md"),
    },
    BundledSkill {
        name: "fewer-permission-prompts",
        body: include_str!("../bundled/fewer-permission-prompts/SKILL.md"),
    },
    BundledSkill {
        name: "init",
        body: include_str!("../bundled/init/SKILL.md"),
    },
    BundledSkill {
        name: "keybindings",
        body: include_str!("../bundled/keybindings/SKILL.md"),
    },
    BundledSkill {
        name: "no-local-builds",
        body: include_str!("../bundled/no-local-builds/SKILL.md"),
    },
    BundledSkill {
        name: "orchestrate",
        body: include_str!("../bundled/orchestrate/SKILL.md"),
    },
    BundledSkill {
        name: "peers",
        body: include_str!("../bundled/peers/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-agents",
        body: include_str!("../bundled/plugin-agents/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-hooks",
        body: include_str!("../bundled/plugin-hooks/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-layout",
        body: include_str!("../bundled/plugin-layout/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-mcp",
        body: include_str!("../bundled/plugin-mcp/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-publishing",
        body: include_str!("../bundled/plugin-publishing/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-skills",
        body: include_str!("../bundled/plugin-skills/SKILL.md"),
    },
    BundledSkill {
        name: "plugin-testing",
        body: include_str!("../bundled/plugin-testing/SKILL.md"),
    },
    BundledSkill {
        name: "remember",
        body: include_str!("../bundled/remember/SKILL.md"),
    },
    BundledSkill {
        name: "review",
        body: include_str!("../bundled/review/SKILL.md"),
    },
    BundledSkill {
        name: "run",
        body: include_str!("../bundled/run/SKILL.md"),
    },
    BundledSkill {
        name: "sage-federation",
        body: include_str!("../bundled/sage-federation/SKILL.md"),
    },
    BundledSkill {
        name: "security-review",
        body: include_str!("../bundled/security-review/SKILL.md"),
    },
    BundledSkill {
        name: "simplify",
        body: include_str!("../bundled/simplify/SKILL.md"),
    },
    BundledSkill {
        name: "skillify",
        body: include_str!("../bundled/skillify/SKILL.md"),
    },
    BundledSkill {
        name: "team",
        body: include_str!("../bundled/team/SKILL.md"),
    },
    BundledSkill {
        name: "update-config",
        body: include_str!("../bundled/update-config/SKILL.md"),
    },
];
