//! The importer's captured literals — one identifier per concept, never inline (#558, spec §8).
//!
//! `ops/publish-voice-gate.sh` denylists the vendor word case-insensitively, and its allowlist is
//! `exact path<TAB>exact full line text<TAB>reason` with one pin per occurrence and no line
//! numbers. A literal scattered across a module would need a pin at every use site and orphan one
//! on every edit, so each concept below is named exactly once and pinned exactly once in
//! `ops/publish-voice-allow.txt`.
//!
//! Deliberately absent: the product's display name. The vendor-trace gate in `ops/` REDs a vendor
//! name on a non-comment line of Jack's own source, and the spec's naming exception (§8) does not
//! extend to it. The user-facing wording therefore says "the source install" / "the upstream
//! install", which is also what the #558 sub-agent prompt calls it.
//!
//! The two constants below are the ONLY occurrences of the denylisted literal in this module, and
//! each is pinned by exact line text in `ops/publish-voice-allow.txt` (#558, spec §8 rule 2).

/// The source install's config-directory names under `$HOME`, in probe order (#587, spec §2).
///
/// The operator's real source install is the **renamed** layout, not the official one, so a single
/// constant would miss it. `source::resolve` probes these in order and stops at the first readable
/// directory; `detect` prints which one it used (`RootOrigin::Default` carries the name).
///
/// Order matters and is deliberate: the official name is probed FIRST so an install that has both
/// keeps its historical meaning (#558's behaviour is unchanged for it), and the renamed layout is
/// the fallback. `--root DIR` and the env override still win outright over both.
pub const SOURCE_CONFIG_DIR_NAMES: &[&str] = &[".claude", ".claude-local"];

/// The env override for the source root (spec §2). Read through `jack_config::env_first_set` so no
/// call site touches the process environment directly (`ops/first-set-gate.sh`).
pub const SOURCE_ROOT_KEYS: &[&str] = &["CLAUDE_CONFIG_DIR"];
