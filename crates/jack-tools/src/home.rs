//! `~` expansion for the file tools (#673) — a **re-export** of `jack_perm::home`.
//!
//! **One source of truth (#381 security review H2).** This module used to own the expansion, and
//! `crates/jack-perm/src/write_scope.rs` carried a second, weaker copy (`$HOME` only: no
//! `is_absolute` check, no reachability test, no passwd fallback) because `jack-tools` depends on
//! `jack-perm` and not the other way round. The two disagreed on an unusable `$HOME`: the gate
//! resolved `~/x` to `<workspace>/~/x` (Allow, in-root) while the tool expanded it to the account's
//! real home and wrote there.
//!
//! The resolver therefore now lives in the leaf crate, [`jack_perm::home`], and this module
//! re-exports it. There is no second implementation to drift.
//!
//! The behaviour is unchanged, and the finding that shaped it still stands: `~` is not a path
//! prefix to the OS, so it stayed a literal path component; and `$HOME` is honoured only when it
//! is absolute *and* reachable by this process, else the account record for the uid this process
//! runs as is used. It is never a hardcoded `/root`. If neither source resolves, the path is
//! returned unchanged so the caller's own "does not exist" message stands.

pub use jack_perm::home::expand_tilde_in;

/// [`jack_perm::home::expand_tilde`], except that a test may supply the home (#919).
///
/// The expansion answers from `$HOME`, which is process-wide. A test that edits it is only right if
/// every other test in the binary that reads `$HOME` holds the same lock — several do not — so a
/// test installs the home on its own thread ([`crate::policy_paths::set_homes`]) and every caller
/// here picks it up without a call-site change.
pub fn expand_tilde(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(home) = crate::policy_paths::test_home() {
        return expand_tilde_in(path, Some(&home));
    }
    jack_perm::home::expand_tilde(path)
}

/// [`jack_perm::home::home_dir`], with the same test override as [`expand_tilde`] (#919).
///
/// A plain re-export was enough while every reader was locked against every `$HOME` writer. Two
/// reads of the ambient variable are two reads: `home::tests::the_reexport...` compares this against
/// `jack_perm::home::home_dir()` and a write in between made them disagree, so the answer is now
/// taken from the thread's own home when a test supplied one.
pub fn home_dir() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(home) = crate::policy_paths::test_home() {
        return Some(home);
    }
    jack_perm::home::home_dir()
}

#[cfg(test)]
mod tests {
    // The tests moved with the code to `crates/jack-perm/src/home.rs` (#381 H2). One smoke test
    // here pins the re-export, so a caller of `jack_tools::home` cannot lose the edge silently.
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_reexport_is_the_shared_resolver() {
        let home = Path::new("/home/u");
        assert_eq!(
            expand_tilde_in(Path::new("~/x.txt"), Some(home)),
            PathBuf::from("/home/u/x.txt")
        );
        assert_eq!(
            expand_tilde_in(Path::new("~/x.txt"), None),
            PathBuf::from("~/x.txt")
        );
        // And the process-level entry point resolves to the same answer the gate will see.
        assert_eq!(home_dir(), jack_perm::home::home_dir());
    }
}
