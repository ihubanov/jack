//! The generated-artifact guard (#460).
//!
//! `Edit`/`Write` refuse to touch a file that its own repository script **generates**, and the
//! refusal names that script. A generated artifact is evidence of what the tree produces; copying
//! a CI-reported expected diff into it by hand yields the same bytes and none of the proof, and it
//! defeats the drift gate it was meant to satisfy.
//!
//! ## What is guarded, and why so little
//!
//! Only artifacts with a real generator are listed. The guard is deliberately not a suffix list:
//! `mcp-servers.lock` is an **input** the self-map generator *reads* (a missing one makes it write
//! nothing), and `bundle.lock` is staged into a release artifact by `scripts/release.sh` rather than
//! produced from the tree, so neither has a script that could regenerate it. Refusing a hand edit
//! to those would be a guard with no correct way to comply.
//!
//! The `docs/provenance/<area>/*.md` fragments are the **source** of the rollups — they are the one
//! place a row is written by hand — so only the rollups are guarded, never the fragments.
//!
//! ## Scope
//!
//! The guard applies only when the regenerator script exists in the same root as the artifact. A
//! Jack user editing their own repository is unaffected; this is a Jack-repository rule, not a
//! filesystem policy, and it stays advisory rather than a permission decision (which is
//! `jack-perm`'s job).

use std::path::{Path, PathBuf};

/// The self-map artifact, relative to the repository root.
const SELF_MAP: &str = "crates/jack-cli/src/generated/self-map.json";

/// The script that writes [`SELF_MAP`].
const SELF_MAP_SCRIPT: &str = "ops/self-map-regen.sh";

/// The script that writes the `docs/provenance/<area>.md` rollups.
const PROVENANCE_SCRIPT: &str = "ops/provenance-build.sh";

/// The regenerator script for `rel`, when `rel` names a generated artifact.
///
/// Pure: it reads no filesystem. Whether the script is actually present is a separate question
/// ([`refusal_for`] asks it), so the path rule can be unit-tested on its own.
fn script_for(rel: &Path) -> Option<&'static str> {
    if rel == Path::new(SELF_MAP) {
        return Some(SELF_MAP_SCRIPT);
    }
    if is_provenance_rollup(rel) {
        return Some(PROVENANCE_SCRIPT);
    }
    None
}

/// Whether `rel` is a provenance **rollup**: exactly `docs/provenance/<area>.md`.
///
/// Three components, so `docs/provenance.md` (the hand-written index) and
/// `docs/provenance/<area>/<issue>-<slug>.md` (a hand-written fragment) both fail to match.
fn is_provenance_rollup(rel: &Path) -> bool {
    let Some(text) = rel.to_str() else {
        return false;
    };
    let parts: Vec<&str> = text.split('/').collect();
    parts.len() == 3
        && parts[0] == "docs"
        && parts[1] == "provenance"
        && parts[2].ends_with(".md")
        && parts[2].len() > ".md".len()
}

/// `path` expressed relative to `root`, or `None` when it lies outside.
///
/// Lexical only — never canonicalised through the filesystem, because the guard has to answer for
/// a file that does not exist yet (a hand-written new `self-map.json` is the same defect).
fn repo_relative(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    if path.is_relative() {
        return Some(path.to_path_buf());
    }
    None
}

/// The refusal message for `path`, or `None` when the edit may proceed.
///
/// `workspace_root` is the session's repository root: it both anchors the relative-path rule and
/// decides whether the named regenerator actually exists here.
#[must_use]
pub(crate) fn refusal_for(path: &Path, workspace_root: &Path) -> Option<String> {
    let rel = repo_relative(path, workspace_root)?;
    let script = script_for(&rel)?;
    // No regenerator in this tree -> this is not the repository the rule is about.
    if !workspace_root.join(script).is_file() {
        return None;
    }
    Some(format!(
        "<tool_use_error>refusing to modify a GENERATED file: {} is produced by `{script}`, \
         not written by hand (#460). Run that script (in a full `--workspace --all-features` \
         build — on the fleet host, or from the CI job's artifact) and commit its output. If you \
         cannot run it, stop and ask the operator: do not hand-apply the expected diff, even \
         when it is byte-identical.{}</tool_use_error>",
        rel.display(),
        merge_note(&rel)
    ))
}

/// The extra sentence for a path whose conflicts a merge driver already resolves (#123).
///
/// The driver does not loosen the rule — it runs the SAME script a hand edit imitates — so this
/// only tells the agent where the run comes from when the file is in front of it *because of a
/// merge*.
fn merge_note(rel: &Path) -> &'static str {
    if rel == Path::new(SELF_MAP) {
        " A merge that conflicts here is resolved by the `merge=jack-regen` driver \
         (`ops/merge-regen.sh`) where it is configured; where it is not (and on GitHub's merge \
         button, which ignores drivers), run the script yourself — the rule is unchanged."
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_with(script: &str) -> crate::scratch::ScratchDir {
        let leaf = format!("jack-generated-{}", script.replace(['/', '.'], "_"));
        let root = crate::scratch::ScratchDir::scratch(&leaf);
        std::fs::create_dir_all(root.join("ops")).unwrap();
        std::fs::write(root.join(script), "#!/bin/sh\n").unwrap();
        root
    }

    #[test]
    fn the_self_map_is_guarded_by_its_regen_script() {
        let root = root_with("ops/self-map-regen.sh");
        let msg = refusal_for(
            &root.join("crates/jack-cli/src/generated/self-map.json"),
            &root,
        )
        .expect("self-map.json is generated");
        assert!(msg.contains("ops/self-map-regen.sh"), "{msg}");
        assert!(msg.contains("#460"), "{msg}");
        // #123: the self-map names its merge driver so a conflict is not read as a hand-edit case.
        assert!(msg.contains("merge=jack-regen"), "{msg}");
    }

    #[test]
    fn only_the_self_map_names_a_merge_driver() {
        // A rollup is no longer committed (#123), so it has no conflict to drive.
        let root = root_with("ops/provenance-build.sh");
        let msg = refusal_for(&root.join("docs/provenance/tools.md"), &root).expect("rollup");
        assert!(!msg.contains("merge=jack-regen"), "{msg}");
    }

    #[test]
    fn a_provenance_rollup_is_guarded_but_its_fragments_are_the_source() {
        let root = root_with("ops/provenance-build.sh");
        let rollup = refusal_for(&root.join("docs/provenance/tools.md"), &root);
        assert!(rollup.expect("rollup").contains("ops/provenance-build.sh"));

        // The fragment is where a row is written by hand; the index is hand-written.
        assert_eq!(
            refusal_for(&root.join("docs/provenance/tools/460-guard.md"), &root),
            None
        );
        assert_eq!(refusal_for(&root.join("docs/provenance.md"), &root), None);
    }

    #[test]
    fn an_ordinary_file_is_never_guarded() {
        let root = root_with("ops/self-map-regen.sh");
        assert_eq!(
            refusal_for(&root.join("crates/jack-tools/src/lib.rs"), &root),
            None
        );
        // Outside the root entirely.
        assert_eq!(refusal_for(Path::new("/etc/hostname"), &root), None);
    }

    #[test]
    fn the_guard_is_inert_in_a_tree_with_no_regenerator() {
        // A Jack *user's* repository: no ops/ scripts, so the rule does not apply.
        let root = crate::scratch::ScratchDir::scratch("jack-generated-bare");
        std::fs::create_dir_all(root.join("crates/jack-cli/src/generated")).unwrap();
        assert_eq!(
            refusal_for(
                &root.join("crates/jack-cli/src/generated/self-map.json"),
                &root
            ),
            None
        );
    }
}
