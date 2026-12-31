//! #1144 Proposal C: the session's scratch directory is a trusted root once it is published.
//!
//! `note_session_scratch_root` writes a process-global static, so this lives in its own test binary
//! — publishing here must not leak into the other rows' process.
//!
//! The caller is real: `crates/jack-core/src/scratch.rs` publishes the directory where it creates it
//! (`start_session_from_process`). Without publication the scratch directory is just another folder
//! outside the workspace, so the same line is refused; publishing it frees the line.

use jack_perm::peer_origin::{
    enter, note_session_scratch_root, refusal, TurnOrigin, UntrustedText,
    UNTRUSTED_ORIGIN_REFUSAL_PREFIX,
};
use jack_perm::{PermissionContext, PermissionRequest, WorkspaceTrust};
use std::path::{Path, PathBuf};

fn ctx(root: &Path) -> PermissionContext {
    PermissionContext {
        workspace_root: root.to_path_buf(),
        trust: WorkspaceTrust::Trusted,
    }
}

fn bash(command: &str) -> PermissionRequest {
    PermissionRequest {
        call_id: "call-1".into(),
        tool: "Bash".into(),
        input: serde_json::json!({ "command": command }),
    }
}

#[test]
fn publishing_the_scratch_root_frees_a_line_inside_it() {
    let base: PathBuf = std::env::temp_dir().join(format!("jack-1144c-sc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("ws");
    let scratch = base.join("scratch");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(scratch.join("dir")).unwrap();
    std::fs::write(scratch.join("dir").join("file.py"), "print(1)\n").unwrap();

    let command = format!("cd {} && cat dir/file.py", scratch.display());
    let latched = UntrustedText::from_tool_output("dir/file.py\n");
    assert!(
        !latched.is_empty(),
        "the latch must name dir/file.py or the row is vacuous"
    );
    let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);

    // BEFORE publication: the scratch directory is not a trusted root yet, so the base is outside
    // every root and the line keeps today's refusal.
    let before = refusal(&bash(&command), &ctx(&workspace));
    assert!(
        before
            .as_deref()
            .is_some_and(|r| r.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX)),
        "without publication the scratch base must stay refused, got: {before:?}"
    );

    // AFTER publication: the scratch directory is a trusted root, and a line whose base and operand
    // both lie in it is freed.
    note_session_scratch_root(&scratch);
    let after = refusal(&bash(&command), &ctx(&workspace));
    assert!(
        after.is_none(),
        "with the scratch root published the line inside it must be freed, got: {after:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
