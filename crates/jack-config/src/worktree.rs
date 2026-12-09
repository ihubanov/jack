//! The one managed worktree root, and the built-in guard that keeps `git worktree add` inside it
//! (#880).
//!
//! Jack used to let every checkout land wherever the writer happened to point it: Jack's own repo
//! carried 328 worktrees (196 of them finished), another repo 78, and model-issued `git worktree add`
//! calls scattered siblings through the operator's folders — `dwork/<app>-wt-*`, `/var/tmp/wt-*`,
//! even `/srv/checkouts/690-memo-debug`. Prose in skills ("create it at …, remove it
//! when done") was the whole mechanism, and the model followed it only sometimes.
//!
//! So the root is a **product** decision, not a convention: one Jack-owned directory
//! ([`resolve_worktree_root`]), every worktree under it, and a guard ([`guard`]) that runs on the
//! `Bash` seam so a model-issued `git worktree add` cannot escape it. The issue's own rule is
//! *make it not create them in the first place*, and a guard that only reported afterwards would
//! leave the scattering in place.
//!
//! ## The guard rewrites rather than refuses, and refuses only when it cannot
//!
//! A refusal costs a round trip and the model re-issues the command; a rewrite lands the checkout
//! where it belongs on the first try and says so. So the path argument is **rewritten** to the root
//! whenever it can be identified confidently, and the tool result names the substitution. A refusal
//! (carrying the exact root path to use) is reserved for the shapes the parser cannot rewrite: a
//! command that is not a surface `git worktree add` at all, or one whose arguments defeat the
//! token walk.
//!
//! This is a **lexical** guard, exactly like the `--debug` sink guard (`jack-tools`' `debug_sink`)
//! — not a shell parser and not a sandbox. `sh -c '…'`, `&&`-chains and variable-expanded paths are
//! seen only as far as the token walk reaches, which is why the arms below are conservative: an
//! unparsed `worktree add` is left alone rather than rewritten into something wrong.

use std::path::{Component, Path, PathBuf};

use crate::{env_first_set, resolve_config_home};

/// The one env var that overrides the managed root.
pub const WORKTREE_ROOT_KEYS: &[&str] = &["JACK_WORKTREE_ROOT"];

/// What the guard decided about one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Not a `git worktree add` — the command runs untouched.
    NotWorktreeAdd,
    /// A `worktree add` already under the root; runs untouched.
    AlreadyUnderRoot,
    /// A `worktree add` outside the root: **refused** before the sandbox is touched, carrying the
    /// exact path to use under the root and the caller's command with only its path argument
    /// replaced.
    ///
    /// Refused rather than silently rewritten (the issue's rule) so the model always SEES where the
    /// checkout belongs — a silent rewrite teaches it nothing and the scattered habit survives.
    /// `suggested` is the same command otherwise intact, so acting on the refusal is a re-run, not
    /// a re-derivation.
    Refused {
        /// The path under the root the checkout must be created at.
        path: PathBuf,
        /// The caller's own command with only the path argument replaced by [`Self::Refused::path`].
        suggested: String,
    },
}

/// Resolve the managed worktree root: `JACK_WORKTREE_ROOT` if set, else `<data dir>/worktrees`.
///
/// `data_dir` is Jack's own data directory — the same home `~/.jack` resolves to, where `scratch/`,
/// `sessions/` and `projects/` already live. It is a parameter rather than a lookup so this stays
/// pure and testable, like the rest of this crate.
#[must_use]
pub fn resolve_worktree_root(explicit: Option<&str>, data_dir: &Path) -> PathBuf {
    match explicit {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => data_dir.join("worktrees"),
    }
}

/// The root the **whole product** uses — the socket/`Bash`/sub-agent side, where no caller holds a
/// data dir to pass in.
///
/// `$JACK_WORKTREE_ROOT`, else `$JACK_CONFIG_DIR`, else `$HOME/.jack` — one home, the same one
/// `resolve_config_home` owns, so a session and the worktrees it creates can never disagree about
/// where Jack keeps its state.
#[must_use]
pub fn worktree_root_from_env() -> PathBuf {
    let data_dir = resolve_config_home(
        env_first_set(&["JACK_CONFIG_DIR"]).as_deref(),
        &std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default(),
    );
    resolve_worktree_root(env_first_set(WORKTREE_ROOT_KEYS).as_deref(), &data_dir)
}

/// The slug a checkout lands on: the last path component, made safe for one directory level.
///
/// A worktree's own `git` metadata writes `.git` inside it and the branch ref lives in the main
/// repo, so the only thing the slug must survive is its own path shape — separators and a leading
/// `.` are what matter.
#[must_use]
pub fn slug_for(requested: &Path) -> String {
    let last = requested
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let trimmed = last.trim_start_matches('.');
    if trimmed.is_empty() {
        "worktree".to_string()
    } else {
        // Separators and a backslash are what would break the one-level shape. A space is legal in
        // a path and is kept, so the checkout still reads as the name that was asked for.
        trimmed.replace(['/', '\\'], "-")
    }
}

/// Whether `path` is the root or lives beneath it, after normalising `.` and `..`.
#[must_use]
pub fn is_under(path: &Path, root: &Path) -> bool {
    normalise(path).starts_with(normalise(root))
}

/// Resolve `.` and `..` lexically. `std::fs::canonicalize` needs the path to EXIST, which a path
/// about to be created does not — and which a guard on every `Bash` call cannot assume.
fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The per-repository level under the root: `<root>/<repo slug>`.
///
/// The issue's layout is `<data dir>/worktrees/<repo>/<slug>`, so two repositories' checkouts are
/// never siblings and a name collision between them cannot happen.
#[must_use]
pub fn repo_root(base: &Path, repo: &Path) -> PathBuf {
    base.join(slug_for(repo))
}

/// Guard one shell command against the worktree root (#880).
///
/// `cwd` resolves a relative target; `root` is the **per-repository** root
/// ([`repo_root`]) — the caller keys it with [`anchor_dir`], not with its own cwd. All three are
/// expected absolute. The arms are deliberately narrow — see the module docs — so an unrecognised
/// shape is [`Verdict::NotWorktreeAdd`] rather than a guess.
#[must_use]
pub fn guard(command: &str, cwd: &Path, root: &Path) -> Verdict {
    let Some(site) = find_worktree_add(command) else {
        return Verdict::NotWorktreeAdd;
    };
    let tokens = tokenize_at(command, site.flags_at);
    let Some((path_at, raw)) = target_token(&tokens) else {
        return Verdict::NotWorktreeAdd;
    };
    let (quote, bare) = unquote(raw);
    let requested = Path::new(bare);
    // #880 A: a relative target is resolved where GIT resolves it — the `-C` directory when the
    // command gave one — so `git -C /other worktree add ../x` is judged against `/other`.
    let absolute = if requested.is_absolute() {
        normalise(requested)
    } else {
        let base = resolve_base(site.dash_c, cwd);
        normalise(&base.join(requested))
    };
    if is_under(&absolute, root) {
        return Verdict::AlreadyUnderRoot;
    }
    // The refused path, and the caller's own command with only the target replaced.
    let target = root.join(slug_for(requested));
    let replacement = if quote == '\0' {
        target.display().to_string()
    } else {
        format!("{quote}{}{quote}", target.display())
    };
    let mut suggested = String::with_capacity(command.len() + replacement.len());
    suggested.push_str(&command[..path_at]);
    suggested.push_str(&replacement);
    suggested.push_str(&command[path_at + raw.len()..]);
    Verdict::Refused {
        path: target,
        suggested,
    }
}

/// The directory a relative target is resolved against, taken from a `-C` when the command gives
/// one, else from `cwd`.
fn resolve_base(dash_c: Option<&str>, cwd: &Path) -> PathBuf {
    match dash_c {
        Some(raw) => {
            let (_, bare) = unquote(raw);
            let given = Path::new(bare);
            if given.is_absolute() {
                normalise(given)
            } else {
                normalise(&cwd.join(given))
            }
        }
        None => normalise(cwd),
    }
}

/// The repository TOP-LEVEL the command will act in — from its `-C` when it gives one, else from
/// `cwd` — and the value the caller keys [`repo_root`] with (#880 A).
///
/// The cwd alone is not enough: a session sitting in `repo/src` used to put its checkout at
/// `<root>/src/<slug>`, giving one repository a directory per subdirectory. `cwd` is the fallback
/// when git cannot answer (not yet a repository, no git), which keeps the guard usable rather than
/// silently passing everything.
#[must_use]
pub fn anchor_dir(command: &str, cwd: &Path) -> PathBuf {
    let base = match find_worktree_add(command) {
        Some(site) => resolve_base(site.dash_c, cwd),
        None => normalise(cwd),
    };
    top_level(&base).unwrap_or(base)
}

/// `git rev-parse --show-toplevel` in `dir`, or `None` when that does not answer.
fn top_level(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let at = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if at.is_empty() {
        None
    } else {
        Some(PathBuf::from(at))
    }
}

/// Where a `git … worktree add` was found in a command: the byte offset its flags/path begin at,
/// and the directory `-C` named, if any.
///
/// `-C` is carried because it, not the shell's cwd, is where git resolves a relative path (#880 A):
/// `git -C /other worktree add ../x` creates `/other/../x`. Anchoring to the cwd instead keyed the
/// managed root to the wrong repository entirely.
struct AddSite<'a> {
    /// Byte offset just past `add` — where the flags and the target token begin.
    flags_at: usize,
    /// The `-C` directory as written, quotes still on, when the command gave one.
    dash_c: Option<&'a str>,
}

/// The byte offset just past the `add` token of a `git … worktree add` command, or `None` when the
/// command is not that shape.
///
/// `git` must be the first word after any `VAR=value` environment assignments, and `-C`/`-c`/
/// `--git-dir`-style options may sit between it and `worktree` — the shapes a session actually
/// issues.
fn find_worktree_add(command: &str) -> Option<AddSite<'_>> {
    let mut offset = 0;
    let mut words = command.split_whitespace().peekable();
    // Leading environment assignments (`FOO=1 git …`) and a leading `env`.
    while let Some(word) = words.peek() {
        let is_assignment = word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c == '_' || c.is_alphanumeric())
        });
        if *word == "env" || is_assignment {
            offset += command[offset..].find(word)? + word.len();
            words.next();
        } else {
            break;
        }
    }
    let git = words.next()?;
    if git != "git" && !git.ends_with("/git") {
        return None;
    }
    offset += command[offset..].find(git)? + git.len();
    // Global git options, with `-C`/`-c` taking a value.
    let mut dash_c = None;
    // `copied()` keeps no borrow on `words`, so `next()` below is free to run.
    while let Some(word) = words.peek().copied() {
        if !word.starts_with('-') {
            break;
        }
        let takes_value = matches!(word, "-C" | "-c" | "--git-dir" | "--work-tree");
        // Only a real `-C` relocates the repository; `-c` sets a config key.
        let is_dash_c = word == "-C";
        offset += command[offset..].find(word)? + word.len();
        words.next();
        if takes_value {
            let value = words.next()?;
            let at = command[offset..].find(value)? + offset;
            if is_dash_c {
                dash_c = Some(value);
            }
            offset = at + value.len();
        }
    }
    let worktree = words.next()?;
    if worktree != "worktree" {
        return None;
    }
    let at = command[offset..].find(worktree)? + offset;
    let after = at + worktree.len();
    let rest = &command[after..];
    let trimmed = rest.trim_start();
    if !trimmed.starts_with("add") {
        return None;
    }
    // Past `add`, and past anything glued to it (`add-x` is not `add`, but `add` followed by a
    // space is the shape) — the offset returned is where the flags/path begin.
    let flags_at = after + (rest.len() - trimmed.len()) + "add".len();
    Some(AddSite { flags_at, dash_c })
}

/// Strip one layer of quotes from `raw`, as `'\''`/`"` wrapping. Tells the caller which quote it
/// was so the refusal can put the same one back (`'\0'` = it was bare).
fn unquote(raw: &str) -> (char, &str) {
    match raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        Some(inner) => ('\'', inner),
        None => match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            Some(inner) => ('"', inner),
            None => ('\0', raw),
        },
    }
}

/// Split `command` from `start` into tokens, with the byte offset each begins at, treating a
/// quoted run as ONE token — `'../wt with space'` must not become three.
///
/// Quoting is tracked but not interpreted; [`guard`] strips one layer from the target itself.
fn tokenize_at(command: &str, start: usize) -> Vec<(usize, &str)> {
    let mut tokens = Vec::new();
    let mut quote: Option<char> = None;
    let mut token_start: Option<usize> = None;
    for (i, ch) in command[start..].char_indices() {
        let at = start + i;
        match ch {
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            _ if Some(ch) == quote => quote = None,
            c if c.is_whitespace() && quote.is_none() => {
                if let Some(begin) = token_start.take() {
                    tokens.push((begin, &command[begin..at]));
                }
                continue;
            }
            _ => {}
        }
        if token_start.is_none() {
            token_start = Some(at);
        }
    }
    if let Some(begin) = token_start {
        tokens.push((begin, &command[begin..]));
    }
    tokens
}

/// The first non-flag token after `add` — the path — skipping the values of the flags that take
/// one. `None` when the walk never reaches a bare token.
///
/// The flags that matter here are `-b`/`-B`/`--branch`: without skipping their value, a
/// `worktree add -b fix/x ../wt` would rewrite the *branch name* and leave the path scattered.
fn target_token<'a>(tokens: &[(usize, &'a str)]) -> Option<(usize, &'a str)> {
    let mut i = 0;
    while let Some((offset, token)) = tokens.get(i) {
        if token.starts_with('-') {
            let takes_value = matches!(*token, "-b" | "-B" | "--branch");
            i += if takes_value { 2 } else { 1 };
            continue;
        }
        return Some((*offset, token));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/data/jack/worktrees")
    }

    #[test]
    fn the_root_prefers_the_env_override_and_defaults_under_the_data_dir() {
        assert_eq!(
            resolve_worktree_root(Some("/mnt/wt"), Path::new("/home/u/.jack")),
            PathBuf::from("/mnt/wt")
        );
        assert_eq!(
            resolve_worktree_root(Some("   "), Path::new("/home/u/.jack")),
            PathBuf::from("/home/u/.jack/worktrees"),
            "an empty override is not a root"
        );
        assert_eq!(
            resolve_worktree_root(None, Path::new("/home/u/.jack")),
            PathBuf::from("/home/u/.jack/worktrees")
        );
    }

    #[test]
    fn a_sibling_of_a_project_is_rewritten_under_the_root() {
        let verdict = guard(
            "git -C /repo worktree add ../repo-wt-x",
            Path::new("/repo"),
            &root(),
        );
        assert_eq!(
            verdict,
            Verdict::Refused {
                path: PathBuf::from("/data/jack/worktrees/repo-wt-x"),
                suggested: "git -C /repo worktree add /data/jack/worktrees/repo-wt-x".into(),
            },
            "the refusal carries the rooted path, and the command keeps its own options"
        );
    }

    #[test]
    fn a_relative_target_is_resolved_against_dash_c_not_the_cwd() {
        // #880 A: git resolves `../x` under `-C`, so the guard must judge it there too. Judging it
        // against the cwd made a `-C /other` command look like it was scattering from `cwd`.
        let verdict = guard(
            "git -C /other worktree add ../wt",
            Path::new("/repo/src"),
            &root(),
        );
        assert_eq!(
            verdict,
            Verdict::Refused {
                path: PathBuf::from("/data/jack/worktrees/wt"),
                suggested: "git -C /other worktree add /data/jack/worktrees/wt".into(),
            },
            "the -C directory is where the relative target lands"
        );
    }

    #[test]
    fn a_dash_c_that_already_points_into_the_root_is_not_refused() {
        assert_eq!(
            guard(
                "git -C /data/jack/worktrees/repo-wt worktree add ../repo-wt-2",
                Path::new("/repo/src"),
                &root()
            ),
            Verdict::AlreadyUnderRoot,
            "a sibling of a checkout under the root stays under the root"
        );
    }

    #[test]
    fn the_anchor_is_the_top_level_of_a_nested_cwd() {
        let base = std::env::temp_dir().join(format!("jack-880-anchor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src/deep")).expect("nested dirs");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "--quiet", "-b", "main"])
            .output()
            .expect("git");
        assert!(out.status.success(), "init failed");
        let top = repo.canonicalize().expect("repo exists");

        // A session in a subdirectory must still key the root by the repository, not by `src`.
        assert_eq!(
            anchor_dir("git worktree add ../wt", &repo.join("src/deep")),
            top,
            "a nested cwd anchors at the repository top-level"
        );
        // A command pointing elsewhere with `-C` anchors at THAT repository.
        std::fs::create_dir_all(base.join("other")).expect("other");
        let other = base.join("other");
        assert_eq!(
            anchor_dir(
                // From `repo/src/deep` up to the sibling of `repo` is three levels.
                "git -C ../../../other worktree add ../wt",
                &repo.join("src/deep")
            ),
            other.canonicalize().expect("other exists"),
            "a -C repository wins over the cwd"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_anchor_falls_back_to_the_cwd_without_git() {
        // Not a repository: the guard must stay usable rather than passing everything.
        assert_eq!(
            anchor_dir("echo hi", Path::new("/nonexistent/x")),
            PathBuf::from("/nonexistent/x")
        );
    }

    #[test]
    fn an_absolute_path_outside_the_root_is_rewritten_to_its_slug() {
        let verdict = guard(
            "git worktree add /srv/checkouts/690-memo-debug",
            Path::new("/repo"),
            &root(),
        );
        assert!(matches!(
            verdict,
            Verdict::Refused { ref path, .. } if path == &PathBuf::from("/data/jack/worktrees/690-memo-debug")
        ));
    }

    #[test]
    fn a_branch_flag_and_its_value_survive_the_rewrite() {
        let verdict = guard(
            "git worktree add -b fix/x /var/tmp/wt-1",
            Path::new("/repo"),
            &root(),
        );
        let Verdict::Refused { suggested, .. } = verdict else {
            panic!("expected a refusal");
        };
        assert_eq!(
            suggested,
            "git worktree add -b fix/x /data/jack/worktrees/wt-1"
        );
    }

    #[test]
    fn a_command_already_under_the_root_is_left_alone() {
        assert_eq!(
            guard(
                "git worktree add /data/jack/worktrees/repo/x",
                Path::new("/repo"),
                &root()
            ),
            Verdict::AlreadyUnderRoot
        );
        assert_eq!(
            guard("git worktree add .", &root(), &root()),
            Verdict::AlreadyUnderRoot
        );
    }

    #[test]
    fn quoting_survives_and_a_quoted_target_is_judged_by_its_content() {
        let verdict = guard(
            "git worktree add '../wt with space'",
            Path::new("/repo"),
            &root(),
        );
        assert_eq!(
            verdict,
            Verdict::Refused {
                suggested: "git worktree add '/data/jack/worktrees/wt with space'".into(),
                path: PathBuf::from("/data/jack/worktrees/wt with space"),
            }
        );
    }

    #[test]
    fn a_leading_env_assignment_does_not_hide_the_command() {
        let verdict = guard(
            "GIT_DIR=/r/.git git worktree add ../x",
            Path::new("/repo"),
            &root(),
        );
        assert!(matches!(verdict, Verdict::Refused { .. }));
    }

    #[test]
    fn other_commands_and_other_worktree_verbs_are_untouched() {
        for command in [
            "git status",
            "git worktree list",
            "git worktree remove /tmp/x",
            "cargo test",
            "worktree add ../x",
            "echo git worktree add ../x",
        ] {
            assert_eq!(
                guard(command, Path::new("/repo"), &root()),
                Verdict::NotWorktreeAdd,
                "{command} must be untouched"
            );
        }
    }

    #[test]
    fn a_dotdot_walk_out_of_a_rooted_path_is_judged_after_normalising() {
        assert_eq!(
            guard(
                "git worktree add /data/jack/worktrees/../worktrees/x",
                Path::new("/repo"),
                &root()
            ),
            Verdict::AlreadyUnderRoot,
            "normalising before comparing is what makes `..` honest"
        );
        assert_eq!(
            guard(
                "git worktree add /data/jack/worktrees/../evil",
                Path::new("/repo"),
                &root()
            ),
            Verdict::Refused {
                path: PathBuf::from("/data/jack/worktrees/evil"),
                suggested: "git worktree add /data/jack/worktrees/evil".into(),
            }
        );
    }
}
