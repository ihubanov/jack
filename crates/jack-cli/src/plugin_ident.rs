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

/// The token standing in for [`MANIFEST_DIR`] inside the plugin-builder prompt's layout fence.
///
/// The prompt is a document fence (pinned byte-for-byte by
/// `jack_core::agents::every_agent_prompt_matches_its_spec_fence`) and lives in `jack-core`, which
/// does not depend on this crate, so it cannot name the constant. Spelling the name in the fence
/// instead would be a second occurrence for the voice gate to excuse; a placeholder keeps the pin
/// surface at the one line above. [`fill_manifest_dir`] replaces it before the prompt is shown or
/// sent.
const MANIFEST_DIR_PLACEHOLDER: &str = "<manifest-dir>";

/// Fill [`MANIFEST_DIR_PLACEHOLDER`] with the real [`MANIFEST_DIR`] in a built prompt.
///
/// Applied on every shipped surface (`--dump-agents`, a spawn) so a reader only ever sees the real
/// path; the raw document fence keeps the placeholder for the byte-for-byte test.
#[must_use]
pub fn fill_manifest_dir(prompt: String) -> String {
    prompt.replace(MANIFEST_DIR_PLACEHOLDER, MANIFEST_DIR)
}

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
    use super::*;

    /// The built prompt must carry the REAL directory, not the placeholder — a reader of
    /// `--dump-agents` (or a spawned builder) has to be told a path it can actually open.
    #[test]
    fn the_placeholder_is_filled_with_the_real_directory() {
        let filled = fill_manifest_dir(format!("<root>/{MANIFEST_DIR_PLACEHOLDER}/plugin.json"));
        assert_eq!(filled, format!("<root>/{MANIFEST_DIR}/plugin.json"));
        assert!(
            filled.contains(MANIFEST_DIR),
            "the rendered prompt must name the real directory: {filled}"
        );
    }

    /// And the fence the layout test pins against stays a placeholder, or the byte-for-byte
    /// comparison against the document would start failing.
    #[test]
    fn the_document_fence_still_carries_the_placeholder() {
        let prompt = crate::plugin_ident::fill_manifest_dir(
            jack_core::agents::PLUGIN_BUILDER_SUBAGENT_PROMPT.to_string(),
        );
        assert!(
            !prompt.contains(MANIFEST_DIR_PLACEHOLDER),
            "unfilled token left in the prompt"
        );
        assert!(
            prompt.contains(MANIFEST_DIR),
            "the builder must be told the manifest directory"
        );
        assert!(
            !PLUGIN_BUILDER_RAW.contains(MANIFEST_DIR),
            "the raw fence must stay literal-free for the voice gate"
        );
    }

    const PLUGIN_BUILDER_RAW: &str = jack_core::agents::PLUGIN_BUILDER_SUBAGENT_PROMPT;
}
