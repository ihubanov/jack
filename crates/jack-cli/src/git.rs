//! Read-only git queries about the workspace, for the #232 external-change scan.
//!
//! `/rewind` must not silently clobber a file changed **outside** the edit tools — a `bash`
//! redirect, a `git checkout`, another editor. Detecting that needs the working tree, which the
//! file-history *store* deliberately never reads (jack-tools `file_history`, "Not a VCS"); the scan
//! therefore lives here, at the caller seam, and feeds `SessionHistory::note_external`. These
//! helpers only **query** git — they never write, stage, or otherwise touch the user's git state.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run `git -C cwd <args>` and return its stdout, or `None` when git is absent, `cwd` is not a git
/// work tree, or the command exits non-zero. Read-only and best-effort.
fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Absolute paths in the workspace that differ from `HEAD` or are untracked — i.e. changed by
/// something other than an edit tool. `git status --porcelain` honors `.gitignore`, so build output
/// is excluded; each entry is resolved against the repository root, so it compares equal to the
/// absolute paths the edit tools snapshot.
///
/// Best-effort: empty when `cwd` is not a git work tree or git is unavailable. A scan can therefore
/// never fail a turn — its worst case is a missed warning, never a wrong restore.
#[must_use]
pub fn external_changes(cwd: &Path) -> Vec<PathBuf> {
    let Some(root) = git_stdout(cwd, &["rev-parse", "--show-toplevel"]) else {
        return Vec::new();
    };
    let root = PathBuf::from(root.trim());
    let Some(status) = git_stdout(&root, &["status", "--porcelain"]) else {
        return Vec::new();
    };
    status
        .lines()
        .filter_map(|line| porcelain_path(line).map(|rel| root.join(rel)))
        // Only the workspace: a scan launched from a subdirectory must not report the whole
        // repository. When `cwd` is the root this keeps every entry.
        .filter(|path| path.starts_with(cwd))
        .collect()
}

/// The on-disk path from one `git status --porcelain` line — `<XY> <path>`, or `<XY> <old> -> <new>`
/// for a rename/copy, where the *new* path is the one on disk. A C-style quoted path is unquoted
/// (best-effort; the scan only needs to compare equal to a plain absolute path).
fn porcelain_path(line: &str) -> Option<&str> {
    // "XY " — a two-byte status field followed by one space (git's fixed porcelain prefix).
    let rest = line.get(3..)?;
    let path = match rest.rsplit_once(" -> ") {
        Some((_, new)) => new,
        None => rest,
    };
    Some(path.trim_matches('"'))
}

#[cfg(test)]
mod tests {
    use super::porcelain_path;

    #[test]
    fn porcelain_path_reads_a_modified_entry() {
        assert_eq!(porcelain_path(" M src/main.rs"), Some("src/main.rs"));
    }

    #[test]
    fn porcelain_path_reads_an_untracked_entry() {
        assert_eq!(porcelain_path("?? notes.txt"), Some("notes.txt"));
    }

    #[test]
    fn porcelain_path_takes_the_new_side_of_a_rename() {
        assert_eq!(
            porcelain_path("R  old/name.rs -> new/name.rs"),
            Some("new/name.rs")
        );
    }

    #[test]
    fn porcelain_path_unquotes_a_spaced_path() {
        assert_eq!(porcelain_path(" M \"a b.rs\""), Some("a b.rs"));
    }

    #[test]
    fn porcelain_path_ignores_a_short_line() {
        assert_eq!(porcelain_path(" M"), None);
    }
}
