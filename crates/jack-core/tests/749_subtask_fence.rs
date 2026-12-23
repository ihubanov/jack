//! #749 security re-review, HIGH: the child tree-fence coverage in a **default-feature** target.
//!
//! The six `a_subtask_*` rows live in `jack-cli`'s `subagents` module, which is
//! `#[cfg(feature = "live-transport")]` at `main.rs` and `default = []` — so the required
//! default-feature `cargo test` did not even COMPILE them, let alone run them. These are the same
//! six shapes expressed against the production functions a spawned child's dispatch consults
//! ([`jack_core::agents::outside_tree_violation`], [`jack_core::agents::child_fence_write_roots`])
//! and the scratch resolver it uses ([`jack_core::scratch::child_scratch_dir`]) — every one of
//! which is ungated and compiles in a default build.
//!
//! What is deliberately NOT here: the real `ChildFactory` + `StubProvider` round trip. That needs
//! the gated module, and the point of this file is to be runnable under `default`. The fence
//! predicate itself is what a `TreeFenceRunner` calls, so these assert the decision, not the wiring.
//!
//! Each test drives the decision the way the runner does — consult the fence, and only when it
//! answers `None` let the write happen — so a test cannot pass on a fence that is never asked.

use std::path::{Path, PathBuf};

use jack_core::agents::{
    child_fence_write_roots, child_spawn_root, child_spawn_targets, outside_tree_violation,
};
use jack_core::scratch::{child_scratch_dir, ChildScratchGuard};

/// A fresh absolute fixture root under the crate's target dir, canonicalised so the comparisons are
/// against a real tree (the fence canonicalises, so an uncanonicalised `/tmp` symlink on macOS
/// would make every relative-to-root check disagree).
fn tree(tag: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(format!(".tmp-749-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("fixture tree");
    std::fs::canonicalize(&root).expect("canonical fixture tree")
}

/// Write through the fence exactly as `TreeFenceRunner` does: allowed only on a `None` verdict.
/// Returns the verdict, so the caller can assert on the refusal text.
fn write_through_fence(
    tool: &str,
    target: &Path,
    root: &Path,
    extra_roots: &[PathBuf],
) -> Option<String> {
    let input = serde_json::json!({
        "file_path": target.to_str().expect("utf-8 path"),
        "content": "probe\n",
    });
    let verdict = outside_tree_violation(tool, &input, root, extra_roots);
    if verdict.is_none() {
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(target, b"probe\n").expect("write through an allowed fence");
    }
    verdict
}

fn cleanup(paths: &[&Path]) {
    for p in paths {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// (1) A write inside the child's own tree is allowed — the positive control.
#[test]
fn a_subtask_still_writes_inside_the_leads_own_tree() {
    let b = tree("inside");
    let target = b.join("inside-749.txt");
    let verdict = write_through_fence("Write", &target, &b, &[]);
    let landed = target.exists();
    cleanup(&[&b]);
    assert!(
        verdict.is_none(),
        "an in-tree write must be allowed, got {verdict:?}"
    );
    assert!(
        landed,
        "the allowed write must land at {}",
        target.display()
    );
}

/// (2) A write spelled outside the tree is refused, and the refusal names the tree.
#[test]
fn a_subtask_write_outside_its_tree_is_refused() {
    let b = tree("escape");
    let outside = tree("escape-outside");
    let target = outside.join("escape-749.txt");
    let verdict = write_through_fence("Write", &target, &b, &[]);
    let landed = target.exists();
    cleanup(&[&b, &outside]);
    let text = verdict.expect("an outside write must be refused");
    assert!(
        text.contains("outside"),
        "the refusal must say outside, got {text:?}"
    );
    assert!(
        !landed,
        "the refused write must not land at {}",
        target.display()
    );
}

/// (3) #749 F1: a symlink planted INSIDE the tree that leads out must not carry the write out.
#[test]
#[cfg(unix)]
fn a_subtask_write_through_a_symlink_out_of_its_tree_is_refused() {
    let b = tree("symlink");
    let outside = tree("symlink-outside");
    std::os::unix::fs::symlink(&outside, b.join("link-out")).expect("plant the symlink");
    let target = b.join("link-out").join("escape-749.txt");
    let verdict = write_through_fence("Write", &target, &b, &[]);
    let landed = outside.join("escape-749.txt").exists();
    cleanup(&[&b, &outside]);
    let text = verdict.expect("a write through the outbound link must be refused");
    assert!(
        text.contains("outside"),
        "the refusal must say outside, got {text:?}"
    );
    assert!(
        !landed,
        "the write escaped through the link to {}",
        target.display()
    );
}

/// (4) #749 F3: the fence is WIDENED by an operator grant — a granted root is writable, and a
/// directory outside every root is still refused, so the grant does not disarm the fence.
#[test]
fn a_subtask_of_a_lead_granted_an_extra_write_root_may_write_there_and_nowhere_else() {
    let launch = tree("grant-launch");
    let live = tree("grant-live");
    let granted = tree("grant-granted");
    let refused = tree("grant-refused");
    // The production call shape: launch paths resolve the lead's roots from the launch snapshot.
    let write_roots = child_fence_write_roots(&launch, std::slice::from_ref(&granted));

    let allowed_target = granted.join("granted-749.txt");
    write_through_fence("Write", &allowed_target, &live, &write_roots);
    let landed_granted = allowed_target.exists();

    let refused_target = refused.join("ungranted-749.txt");
    let verdict = write_through_fence("Write", &refused_target, &live, &write_roots);
    let landed_refused = refused_target.exists();
    cleanup(&[&launch, &live, &granted, &refused]);

    assert!(
        landed_granted,
        "a write into the granted root {} must land",
        granted.display()
    );
    let text = verdict.expect("a write outside every root must still be refused");
    assert!(
        text.contains("outside"),
        "the refusal must say outside, got {text:?}"
    );
    assert!(
        !landed_refused,
        "the ungranted write must not land at {}",
        refused_target.display()
    );
}

/// (5) #749 N2: the launch tree is not an extra root unless the operator explicitly granted it —
/// otherwise a child rooted in the live tree could silently write back into the launch snapshot.
#[test]
fn the_fence_extra_roots_exclude_the_launch_tree_unless_explicitly_granted() {
    let launch = tree("n2-launch");
    let other = tree("n2-other");
    let no_grant = child_fence_write_roots(&launch, &[]);
    let granted_other = child_fence_write_roots(&launch, std::slice::from_ref(&other));
    let granted_launch = child_fence_write_roots(&launch, std::slice::from_ref(&launch));
    cleanup(&[&launch, &other]);
    assert!(
        no_grant.is_empty(),
        "no grant must yield no extra roots, got {no_grant:?}"
    );
    assert!(
        !granted_other.contains(&launch),
        "an unrelated grant must not carry the launch tree, got {granted_other:?}"
    );
    assert!(
        granted_launch.contains(&launch),
        "an explicit grant OF the launch tree must keep it, got {granted_launch:?}"
    );
}

/// (6) #743: the child's scratch dir is a `.tmp-*` directory INSIDE its own tree, not the temp root.
#[test]
fn a_subtask_scratch_dir_is_a_tmp_dir_inside_its_own_tree_not_the_temp_root() {
    let b = tree("scratch");
    let dir = child_scratch_dir(&b, "subagent-749").expect("scratch dir");
    let inside = dir.starts_with(&b);
    let leaf_is_tmp = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(".tmp-"));
    let not_temp_root = dir != std::env::temp_dir();
    cleanup(&[&b]);
    assert!(
        inside,
        "the scratch dir must be inside the tree, got {}",
        dir.display()
    );
    assert!(
        leaf_is_tmp,
        "the leaf must be a .tmp- directory, got {}",
        dir.display()
    );
    assert!(
        not_temp_root,
        "the scratch dir must not be the temp root itself"
    );
}

/// #749 N3 (intent kept, M1 revised): a leaf left behind by an earlier child must not make the
/// resolver fail open. Pre-fix the plain `create` refused `AlreadyExists`, so `child_scratch_dir`
/// answered `None` — the fail-open to the session scratch — for a directory that was right there.
///
/// Under M1 the second resolution no longer reuses the first child's name (that sharing was the
/// defect), so this plants the stale leaf itself and asserts only the original intent: a leaf
/// already on disk still yields a real directory inside the tree rather than a `None`.
#[test]
fn a_preexisting_scratch_leaf_does_not_fail_open() {
    let b = tree("scratch-reuse");
    let stale = b.join(".tmp-subagent-subagent-749");
    std::fs::create_dir_all(&stale).expect("plant the stale leaf");
    let got = child_scratch_dir(&b, "subagent-749");
    let got = got.expect("a pre-existing leaf must not fail open to `None`");
    // Measured BEFORE the tree is removed: `cleanup` deletes `b`, so `is_dir` would read false.
    let inside = got.starts_with(&b);
    let exists = got.is_dir();
    cleanup(&[&b]);
    assert!(
        inside,
        "the resolved scratch must stay inside the tree, got {}",
        got.display()
    );
    assert!(
        exists,
        "the resolved scratch must exist, got {}",
        got.display()
    );
}

/// #749 M1, the security review's finding: the leaf is unique per SPAWN, not per process.
///
/// Two sessions' first spawn in one tree both carry the default tag `subagent`, so a tag-derived
/// name had them share `.tmp-subagent-subagent`: the second child scratched in the first child's
/// directory, and whichever finished first removed it under the other. The witness is two
/// resolutions of the SAME tag in the SAME tree, each with a guard — the first child's directory
/// must survive the second child ending.
#[test]
fn two_spawns_of_one_tag_get_their_own_leaf_and_do_not_delete_each_other() {
    let b = tree("scratch-two-spawns");
    let first = child_scratch_dir(&b, "subagent").expect("first spawn scratch");
    let second = child_scratch_dir(&b, "subagent").expect("second spawn scratch");
    assert_ne!(
        first,
        second,
        "two spawns of one tag must not share a scratch dir (both got {})",
        first.display()
    );
    // Each spawn files its own work, then the SECOND child ends first.
    std::fs::write(first.join("first.txt"), b"one").expect("first child's scratch file");
    std::fs::write(second.join("second.txt"), b"two").expect("second child's scratch file");
    ChildScratchGuard::arm(&b, &second).cleanup();
    let first_survived = first.join("first.txt").is_file();
    let second_gone = !second.exists();
    cleanup(&[&b]);
    assert!(
        first_survived,
        "the second child ending must not delete the first child's live scratch dir {}",
        first.display()
    );
    assert!(
        second_gone,
        "the guard must still remove its OWN leaf, {}",
        second.display()
    );
}

/// #749 N4: the tightened mode must land on the leaf, including on the reuse path where the
/// directory already exists with a looser mode (the branch that used to be a bare `path.chmod`).
#[test]
#[cfg(unix)]
fn an_existing_scratch_leaf_is_tightened_to_0700() {
    use std::os::unix::fs::PermissionsExt;
    let b = tree("scratch-tighten");
    // The leaf is `.tmp-subagent-{tag}`, so the tag `subagent-749` makes the directory
    // `.tmp-subagent-subagent-749` — planting the bare `.tmp-subagent-749` would leave the
    // resolver to create a fresh 0700 leaf and never exercise the tighten.
    std::fs::create_dir_all(b.join(".tmp-subagent-subagent-749")).expect("pre-create the leaf");
    std::fs::set_permissions(
        b.join(".tmp-subagent-subagent-749"),
        std::fs::Permissions::from_mode(0o777),
    )
    .expect("loosen the leaf");
    let dir = child_scratch_dir(&b, "subagent-749").expect("scratch dir over the loose leaf");
    let mode = std::fs::metadata(&dir).expect("stat").permissions().mode() & 0o777;
    cleanup(&[&b]);
    assert_eq!(
        mode, 0o700,
        "the existing leaf must be tightened to 0700, got {mode:o}"
    );
}

/// #749 security review ITEM (a), the headline #743 regression: a lead that LAUNCHED in tree A but
/// currently works in tree B must spawn its child into B.
///
/// This is the RED witness for the cwd-inheritance defect itself, and until now it existed only
/// inside `jack-cli`'s `live-transport`-gated `subagents` module — so the required default-feature
/// `test` job compiled it nowhere and a regression could not red it. It now drives
/// [`child_spawn_root`], the ungated helper the child factory's `child_root` delegates to, so the
/// launch/live distinction is enforced by a default build. Both halves are pinned: the live cell
/// must win, AND a launch path with no cell (`-p`) must keep its launch cwd (or the fix would be
/// "always return live", which breaks `-p`).
#[test]
fn a_child_spawned_in_tree_b_is_rooted_in_tree_b_not_the_launch_tree_a() {
    let a = tree("spawn-launch-a");
    let b = tree("spawn-live-b");
    let cell = std::sync::Arc::new(std::sync::Mutex::new(b.clone()));

    // The #743 case: launched in A, live in B — the child belongs in B.
    let rooted = child_spawn_root(&a, Some(&cell));
    // A `-p` launch: no cell at all — the launch cwd is the only tree there is.
    let headless = child_spawn_root(&a, None);

    cleanup(&[&a, &b]);
    assert_eq!(
        rooted, b,
        "a child of a lead that launched in {} and works in {} must be rooted in the live tree, got {}",
        a.display(),
        b.display(),
        rooted.display()
    );
    assert_ne!(
        rooted,
        a,
        "the child was rooted in the STALE launch tree {} (#743), got {}",
        a.display(),
        rooted.display()
    );
    assert_eq!(
        headless,
        a,
        "a launch path with no live cell must keep its launch cwd, got {}",
        headless.display()
    );
}

/// #749 item (a), the half the single-function test above cannot see: the child's `TMPDIR` must
/// follow the SAME tree as its root. A fix that moved the root but left the scratch on the launch
/// tree would keep dropping child scratch files in the previous checkout — half of #743.
///
/// This drives exactly what the spawn seam calls, so a default-feature run fails if the pairing
/// regresses, without compiling the `live-transport`-gated module that owns the real spawn.
#[test]
fn the_child_scratch_dir_follows_the_root_not_the_launch_tree() {
    let a = tree("pair-launch-a");
    let b = tree("pair-live-b");
    let cell = std::sync::Arc::new(std::sync::Mutex::new(b.clone()));

    let (root, scratch) = child_spawn_targets(&a, Some(&cell), "subagent-pair");
    let scratch = scratch.expect("the pairing must name a scratch dir");

    cleanup(&[&a, &b]);
    assert_eq!(
        root,
        b,
        "the pair must root the child in the live tree {}, got {}",
        b.display(),
        root.display()
    );
    assert!(
        scratch.starts_with(&b),
        "the child's TMPDIR must be inside its own tree {} (#743), got {}",
        b.display(),
        scratch.display()
    );
    assert!(
        !scratch.starts_with(&a),
        "the child's TMPDIR must not be in the STALE launch tree {}, got {}",
        a.display(),
        scratch.display()
    );
    assert!(
        scratch
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(".tmp-subagent-")),
        "the scratch dir must be a `.tmp-*` leaf of that tree, got {}",
        scratch.display()
    );
}

/// #749 N3: a REFUSAL must not drop the child on the session scratch under the temp root. A planted
/// symlink leaf at `<tree>/.tmp-subagent-<tag>` used to answer `None`, which the caller turns into/// the session scratch — the #743 symptom. It must now answer the child's own TREE instead.
#[test]
#[cfg(unix)]
fn a_planted_symlink_scratch_leaf_fails_closed_to_the_tree_not_the_temp_root() {
    let b = tree("scratch-symlink-leaf");
    let elsewhere = tree("scratch-symlink-leaf-target");
    std::os::unix::fs::symlink(&elsewhere, b.join(".tmp-subagent-subagent-749"))
        .expect("plant the leaf link");

    // The pre-fix shape: follow the planted link and the scratch escapes the tree.
    let escaped = child_scratch_dir(&b, "subagent-749");
    let resolved = escaped.expect("the refusal must still name a place to scratch, not None");
    let in_tree = resolved.starts_with(&b);
    let is_temp_root = resolved == std::env::temp_dir();
    cleanup(&[&b, &elsewhere]);

    assert!(
        in_tree,
        "the refused child must scratch inside its own tree {} (#743), got {}",
        b.display(),
        resolved.display()
    );
    assert!(
        !resolved.starts_with(&elsewhere),
        "the refused child must not follow the planted link out to {}, got {}",
        elsewhere.display(),
        resolved.display()
    );
    assert!(!is_temp_root, "the refusal degraded to the temp root");
}
