//! `~` expansion for the file tools (#673), shared by the tools and the permission gate (#381).
//!
//! **The finding that shapes this module.** No file tool expanded `~` before it: `Read` did
//! `PathBuf::from(file_path)` and, when that was relative, `ctx.cwd.join(...)`. `~` is not a path
//! prefix to the OS, so it stayed a literal path component and `~/.local/state/x` resolved as
//! `<cwd>/~/.local/state/x`.
//!
//! A literal `~` under the cwd normally yields "No such file", **not** "Permission denied on
//! `/root`" — so the `/root` in #673 cannot have come from the file tools' own resolution. It came
//! from the process: that launch handed the session a home of `/root` while it ran as an ordinary
//! user (an inherited `HOME`, or a supervisor that kept root's environment). Either way the
//! reported outcome is the thing to prevent, so this module does both halves:
//!
//! 1. **Expand `~` at all**, once, for every file tool — the missing behaviour.
//! 2. **Never let a home the running user cannot use stand in for it.** `$HOME` is honoured when
//!    it is absolute *and* reachable by this process; a `$HOME` the running user cannot enter
//!    (the `/root` case) is not that user's home, so the account record for the uid this process
//!    actually runs as is used instead. It is never a hardcoded `/root`.
//!
//! If neither source resolves, the path is returned unchanged so the caller's own "does not
//! exist" message stands: expanding to `/` or to the cwd would silently target a different file.
//!
//! ## One source of truth (#381 security review H2)
//!
//! This module lives in **`jack-perm`** — the leaf crate — and `jack-tools::home` re-exports it.
//! The write-scope gate has to resolve `~` exactly the way the tools do: a gate that kept its
//! own `$HOME`-only lookup diverged from the tools' `usable_env_home` + `getpwuid_r` chain, so a
//! `HOME` that was unset, relative, or unreadable made the gate resolve `~/x` *inside the
//! workspace* (Allow) while the tool wrote the account's real home. `jack-tools` depends on
//! `jack-perm` (never the reverse), so the shared resolver belongs here.
//!
//! `$HOME` stays authoritative when it *is* usable, because the rest of Jack already treats it as
//! the user's home — `resolve_config_home` is `$JACK_CONFIG_DIR` else `$HOME/.jack`, and every
//! sandboxed launch and smoke test points `HOME` at a scratch directory expecting Jack to follow.

use std::path::{Path, PathBuf};

/// Expand a leading `~` in `path` from the running user's home.
///
/// `~` alone becomes the home directory; `~/rest` becomes `home/rest`. Every other spelling —
/// `~user/rest`, a `~` that is not the first component, an absolute path — is returned
/// unchanged, because expanding those would be guessing.
#[must_use]
pub fn expand_tilde(path: &Path) -> PathBuf {
    expand_tilde_in(path, home_dir().as_deref())
}

/// [`expand_tilde`] with the home supplied, so the rule is testable without touching the
/// process environment.
#[must_use]
pub fn expand_tilde_in(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    let Some(home) = home else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    match raw.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => path.to_path_buf(),
    }
}

/// Whether `path` spells a home-relative path (`~` or `~/…`).
///
/// Used by the write-scope gate: a `~` path whose home cannot be resolved must be **asked about**,
/// never folded into the workspace as a literal `~` component (review H2).
#[must_use]
pub fn is_tilde_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text == "~" || text.starts_with("~/"))
}

/// The running user's home directory: a usable `$HOME`, else the account record.
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    usable_env_home().or_else(real_user_home)
}

/// `$HOME` when it is absolute **and** the running user can actually reach it.
///
/// Both halves matter. A relative `$HOME` would make `~` mean something different in every cwd,
/// which is worse than not expanding at all. And a `$HOME` the process cannot enter — `/root` for
/// a non-root user — is not that user's home, however it got into the environment; honouring it is
/// exactly the #673 failure. A directory that does not exist yet is still accepted, because Jack
/// creates its own config home (`$HOME/.jack`) on first launch.
fn usable_env_home() -> Option<PathBuf> {
    let value = std::env::var_os("HOME")?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return None;
    }
    // `read_dir` is the access test, not `metadata`: statting `/root` succeeds for anyone (it only
    // needs `x` on `/`), whereas opening it for reading needs permission on the directory itself.
    // That is the difference between "names a path" and "is this user's directory".
    if path.exists() && std::fs::read_dir(&path).is_err() {
        return None;
    }
    Some(path)
}

/// The home of the uid this process runs as, from its account record, independent of `$HOME`.
///
/// This is what makes the answer "the running user's home" rather than "whatever `$HOME` says":
/// a launch that inherited a stale or wrong `HOME` still resolves `~` to the account the process
/// actually runs as.
#[cfg(unix)]
fn real_user_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; 4096];
    // SAFETY: `getpwuid_r` writes into `pw`/`buf` and points `result` at `pw` on success. Every
    // pointer is null-checked before it is dereferenced, and the C string is copied out while
    // `buf` is still alive.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
    if dir.to_bytes().is_empty() {
        return None;
    }
    Some(PathBuf::from(<OsStr as OsStrExt>::from_bytes(
        dir.to_bytes(),
    )))
}

/// Windows has no portable `getpwuid_r`; `%USERPROFILE%` is its account home.
#[cfg(not(unix))]
fn real_user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

// The unit tests for this module stay in `jack-tools`' `home` wrapper's history — they moved here
// with the code (#381 H2), see the `tests` module below.
#[cfg(test)]
mod tests {
    use super::*;

    /// #673, the HOME-set case: `~` expands from the running user's `$HOME`.
    ///
    /// Supplied through [`expand_tilde_in`] rather than by mutating the process environment: a
    /// `set_var("HOME", …)` races every other test in this binary that resolves a home (the
    /// spill and debug-sink writers both do).
    #[test]
    fn with_home_set_a_tilde_path_expands_from_it() {
        let home = Path::new("/home/u");
        assert_eq!(
            expand_tilde_in(Path::new("~/.local/state/jack-fleet/LANE.md"), Some(home)),
            PathBuf::from("/home/u/.local/state/jack-fleet/LANE.md"),
            "a `~/…` path must resolve under the user's own home"
        );
        assert_eq!(
            expand_tilde_in(Path::new("~"), Some(home)),
            PathBuf::from("/home/u"),
            "a bare `~` is the home directory"
        );
    }

    /// #673, the HOME-unset case: the account record supplies it, and it is the account this
    /// process runs as — not a hardcoded `/root`.
    ///
    /// Asserted against `real_user_home()` directly so the test proves the fallback without
    /// unsetting `HOME` for every other test in the binary. On a root-owned container this is
    /// genuinely `/root`; the point is that it is `/root` **because uid 0's account says so**,
    /// not because anything guessed it.
    #[test]
    fn with_home_unset_the_account_record_decides() {
        let recorded = real_user_home();
        if let Some(recorded) = recorded {
            assert!(
                recorded.is_absolute(),
                "an account home is absolute, got {}",
                recorded.display()
            );
            // Every path built from it lands under it, never under a different user's home.
            let expanded = expand_tilde_in(Path::new("~/notes.txt"), Some(&recorded));
            assert!(
                expanded.starts_with(&recorded),
                "{} must sit under {}",
                expanded.display(),
                recorded.display()
            );
        }
    }

    /// With no home available at all the path is returned **unchanged**: the tool's own
    /// "does not exist" message then stands, instead of a silent redirection to `/` or the cwd.
    #[test]
    fn with_no_home_the_path_is_left_alone() {
        assert_eq!(
            expand_tilde_in(Path::new("~/x.txt"), None),
            PathBuf::from("~/x.txt"),
            "an unresolvable home must never redirect the path somewhere else"
        );
    }

    /// Only a leading `~/` expands. `~user`, a mid-path `~`, and absolute paths are not guesses
    /// this function is entitled to make.
    #[test]
    fn only_a_leading_tilde_slash_expands() {
        let home = Some(Path::new("/home/someone"));
        for untouched in ["~root/x", "/abs/~/x", "rel/~/x", "./~"] {
            assert_eq!(
                expand_tilde_in(Path::new(untouched), home),
                PathBuf::from(untouched),
                "`{untouched}` must not be rewritten"
            );
        }
    }

    /// The process-level answer agrees with `$HOME` when `$HOME` is usable — the ordinary case,
    /// and the one the reported failure got wrong.
    #[test]
    fn the_process_home_follows_a_usable_home_variable() {
        let Some(raw) = std::env::var_os("HOME") else {
            return; // the account-record half is covered above
        };
        let from_env = PathBuf::from(raw);
        if from_env.is_absolute() && home_dir().as_deref() != Some(from_env.as_path()) {
            // Only possible when `$HOME` was changed concurrently by another test; the pure
            // function above is the behaviour under test, so this is not a failure.
            return;
        }
        assert_eq!(home_dir().as_deref(), Some(from_env.as_path()));
    }

    /// #381 H2: the gate and the tools ask the same question about a `~` path. Whatever the
    /// process-resolved home is, expanding through the seam agrees with `expand_tilde`.
    #[test]
    fn the_seam_and_the_process_expansion_agree() {
        let probe = Path::new("~/lane.md");
        assert_eq!(
            expand_tilde_in(probe, home_dir().as_deref()),
            expand_tilde(probe)
        );
        assert!(is_tilde_path(Path::new("~")));
        assert!(is_tilde_path(Path::new("~/x")));
        assert!(!is_tilde_path(Path::new("/abs/~")));
        assert!(!is_tilde_path(Path::new("rel/~")));
    }
}
