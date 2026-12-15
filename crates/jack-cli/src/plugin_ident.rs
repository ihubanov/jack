//! The plugin-format captured literals — one identifier per concept, never inline (#159/#160).
//!
//! `ops/publish-voice-gate.sh` denylists the vendor word case-insensitively, and its allowlist is
//! `exact path<TAB>exact full line text<TAB>reason` with one pin per occurrence and no line
//! numbers. A literal scattered across a module would need a pin at every use site and orphan one
//! on every edit, so each concept below is named exactly once and pinned exactly once in
//! `ops/publish-voice-allow.txt`.
//!
//! This is the same shape `crate::takeover::ident` uses for the importer's captured names (#558,
//! spec §8): the exception buys **names, not implementation**. Nothing here describes how another
//! product *behaves*; each constant is one on-disk name the reader must open to recognise a plugin
//! root or a marketplace source. Every other module refers to these constants rather than
//! spelling the name, so there is exactly one line per concept for the voice gate to excuse.
//!
//! Deliberately absent: the product's display name. The source gate REDs it on a non-comment line
//! of Jack's own source and the naming exception does not extend to prose, so the wording around
//! these constants says "the source format" / "the format" instead.

/// The manifest directory name every plugin root carries (spec §2) — the on-disk format name the
/// load path opens.
pub const MANIFEST_DIR: &str = ".claude-plugin";

/// The marketplace catalog's file name, inside [`MANIFEST_DIR`] (spec §2.1).
pub const CATALOG_FILE: &str = "marketplace.json";

/// A plugin root's manifest file name, inside [`MANIFEST_DIR`] (spec §2).
pub const PLUGIN_FILE: &str = "plugin.json";

/// A plugin root's MCP-server declaration, beside [`MANIFEST_DIR`] (spec §4.4).
///
/// **Not feature-gated.** It used to be, while both of its users were: the reader in
/// `plugin_interop` (behind `live-transport`) and the install test (behind `test`). jack-cli is a
/// binary, so a `pub const` with no reader is dead code to this compiler. The discovery list in
/// [`crate::dump`] now names it on **every** build — a default build has to know which file a
/// plugin root's servers live in, or `--dump-mcp` cannot report them — so the gate would now be the
/// dead-code arm it existed to prevent.
pub const MCP_FILE: &str = ".mcp.json";

#[cfg(test)]
mod tests {
    use super::MANIFEST_DIR;

    /// The real load path fills `{{MANIFEST_DIR}}` with THIS crate's constant, and no unfilled
    /// token survives into a loaded bundled skill.
    ///
    /// `jack-skills` ships the placeholder but cannot name the directory — it sits below this crate
    /// — so the name is supplied by `crate::skills::discovered_at` from [`MANIFEST_DIR`]. That
    /// join is the whole fact this test pins: a rename here without the fill moving reddens, and a
    /// skill body writing a literal the gate would have to excuse shows up as a leftover token.
    #[test]
    fn the_loaded_bundled_skills_name_the_real_manifest_dir() {
        use jack_skills::bundled::MANIFEST_DIR_PLACEHOLDER as TOKEN;
        let tmp = std::env::temp_dir().join(format!("manifest-fill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let set = crate::skills::discovered_at(&tmp, &tmp, &[], None);
        let body = &set
            .get("plugin-layout")
            .expect("plugin-layout is bundled")
            .body;
        assert!(
            !body.contains(TOKEN),
            "an unfilled token reached a skill: {body}"
        );
        assert!(
            body.contains(&format!("{MANIFEST_DIR}/plugin.json")),
            "the loaded body does not name the real manifest path: {body}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
