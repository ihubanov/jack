//! Jack's own **policy paths**: the config files and directories that decide how Jack behaves (#856).
//!
//! A session may already write almost anywhere — `Write` has no path fence at all. That is mostly
//! right, but it is wrong for one small set: the files Jack itself reads on the way up. A settings
//! file decides which hooks run, `SshPolicy` re-reads `layers.user` on **every** call with no cache,
//! and a plugin directory carries more hooks. So a session that writes one changes how this session
//! *and every later one* behaves, with no notice and no diff shown. Those writes are refused here
//! so the operator makes them deliberately.
//!
//! This is the sibling of [`crate::debug_sink`] (#504) and is deliberately built the same way: one
//! pure rule ([`item_for`]) behind two thin resolvers — [`refusal_for`] for the three file tools and
//! the policy arm of [`crate::debug_sink::bash_refusal_for`] for the shell — so the four arms cannot
//! drift about what is protected.
//!
//! ## The list, and its one owner
//!
//! The **settings layers** are the fields of [`jack_config::SettingsLayers`] (managed, user,
//! project, local), not a re-spelling of them; the plugin, hook and guards directories and the MCP
//! configs sit beside them. The config home comes from [`jack_config::resolve_config_home`], never
//! from a hardcoded `~/.jack`: under a launcher that sets `JACK_CONFIG_DIR` (the fleet lanes do) the
//! literal `~/.jack` is the *wrong* file, and a guard that named it would appear to fire while
//! nothing it named was ever read.
//!
//! ## Lexical, and component-wise
//!
//! The **leaf** is never resolved — the target may not exist yet (a `Write` creates it), and a
//! resolving call on a missing path fails, so a guard that resolved the leaf would fail OPEN. `.`
//! and `..` are folded by hand and the comparison is component-wise, so `/h/.jack/settings.json.bak`
//! is NOT the settings file while `/h/./.jack/../.jack/settings.json` IS.
//!
//! The **existing ancestors** are resolved, though (#863 L1), so a symlinked config home — the
//! stow/chezmoi layout — is recognised through whichever spelling arrives. The comparison is also
//! lowercased, so a case-varied spelling matches; on a case-sensitive filesystem that over-refuses
//! two case-only-distinct spellings, which is the safe direction.
//!
//! ## What is deliberately not fenced
//!
//! - **Permission mode.** It is a CLI flag only; nothing on disk chooses it, and there is no
//!   `permissions` settings block either (a grep over `jack-config`, `jack-core` and `jack-perm` is
//!   empty). Writing files cannot move it, so it is not pretended here.
//! - **Project MCP config does not load on its own.** `--mcp-config` ignores the settings layers and
//!   `.mcp.json`. The `.mcp.json` entry is kept in the list anyway because the launch may name it.
//! - **Every path outside the list.** Ordinary source files, and the operator's own edits, behave
//!   exactly as before. A subagent is not special-cased.

use std::path::{Component, Path, PathBuf};

/// One protected path, with the operator-facing name and reason for it.
struct Item {
    path: PathBuf,
    /// What it is, for the refusal (`the user settings file`).
    label: &'static str,
    /// How much of the path is claimed.
    depth: Depth,
}

/// How far an [`Item`] reaches.
///
/// [`Depth::ThePath`] and [`Depth::TheDir`] differ only in how the refusal is worded, so an operand
/// that *names* a file reads differently from one that names a directory. [`Depth::Subtree`] is the
/// one that claims children, and it is deliberately not the default: a config home holds a great deal
/// beside policy (sessions, dynmem, the ledger), so claiming everything under it would refuse the
/// session's own working files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Depth {
    /// This exact path, which is a file.
    ThePath,
    /// This exact path, which is a directory (the operand names the directory itself).
    TheDir,
    /// This path and everything under it.
    Subtree,
}

impl Depth {
    /// Whether the operand names a directory, for the refusal's wording.
    fn is_dir(self) -> bool {
        !matches!(self, Self::ThePath)
    }
}

/// `path` with `.` dropped and `..` applied lexically (never through the filesystem).
///
/// The same fold [`crate::debug_sink`] uses; kept local so the two guards stay independently
/// testable, and identical in behaviour on purpose — two folds that disagreed would be two answers
/// to "is this the same file".
fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let climbs = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if climbs {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    /// The homes a test SUPPLIED, standing in for the process environment (#919).
    ///
    /// The guard answers from `$JACK_CONFIG_DIR`/`$HOME`, which are process-wide. A test that edits
    /// them is only right if every other test in the binary that reads `$HOME` holds the same lock —
    /// and several do not (`runtime`, `spill`, `debug_sink`, `websearch`, `home`), so an env-editing
    /// test can make those read a directory it invented.
    ///
    /// A thread-local avoids that without threading a parameter through every tool: `#[tokio::test]`
    /// is `current_thread` here, so the whole call runs on the test's own thread while every other
    /// test keeps reading the real process environment.
    static HOMES: std::cell::RefCell<Option<Homes>> = const { std::cell::RefCell::new(None) };
}

/// The three answers a test can stand in for. `home` is the `~` base; the two homes are the guard's
/// resolved and default config directories.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Homes {
    pub(crate) home: PathBuf,
    pub(crate) config_home: Option<PathBuf>,
    pub(crate) default_home: Option<PathBuf>,
}

#[cfg(test)]
fn test_homes() -> Option<Homes> {
    HOMES.with(|h| h.borrow().clone())
}

/// The `~` base a test supplied, if any — read by [`crate::home::expand_tilde`].
#[cfg(test)]
pub(crate) fn test_home() -> Option<PathBuf> {
    test_homes().map(|homes| homes.home)
}

/// Install `homes` for this thread, restoring the previous value when the guard drops.
#[cfg(test)]
pub(crate) fn set_homes(homes: Option<Homes>) -> HomesGuard {
    let previous = HOMES.with(|h| h.replace(homes));
    HomesGuard(previous)
}

#[cfg(test)]
pub(crate) struct HomesGuard(Option<Homes>);

#[cfg(test)]
impl Drop for HomesGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        HOMES.with(|h| *h.borrow_mut() = previous);
    }
}

/// The config home from the process environment, or `None` when neither `$JACK_CONFIG_DIR` nor
/// `$HOME` resolves.
///
/// `None` makes the config-home half of this guard INERT rather than pointing it at some other path
/// a session cannot write — the same posture as the sink guard.
pub(crate) fn config_home_from_process() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(homes) = test_homes() {
        return homes.config_home;
    }
    let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if config_dir.is_none() && home.is_none() {
        return None;
    }
    // Only reaches for `/` when the config dir is set, which `resolve_config_home` prefers anyway.
    let home = home.unwrap_or_else(|| PathBuf::from("/"));
    Some(jack_config::resolve_config_home(
        config_dir.as_deref(),
        &home,
    ))
}

/// The **default** config home, `$HOME/.jack`, or `None` when `$HOME` does not resolve.
///
/// [`config_home_from_process`] answers the *resolved* home, which is `$JACK_CONFIG_DIR` when it is
/// set — and that is one directory, so a session given a private config dir left `$HOME/.jack`
/// covered by no arm at all. The two are the same directory in a normal session, and the default
/// home is then only listed once; this exists for the session whose config dir is elsewhere, where
/// the operator's real `~/.jack` is still a policy root Jack reads the moment `JACK_CONFIG_DIR` is
/// unset again.
///
/// Resolved through the same [`jack_config::resolve_config_home`] the default is spelled with
/// everywhere else, so a changed default moves this guard with it rather than leaving a stale `~/.jack`.
pub(crate) fn default_home_from_process() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(homes) = test_homes() {
        return homes.default_home;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some(jack_config::resolve_config_home(None, &home))
}

/// The directory names under a Jack root that hold policy: installed plugins, hook scripts, guards.
const POLICY_SUBDIRS: [(&str, &str); 3] = [
    ("plugin", "plugin directory"),
    ("hooks", "hook directory"),
    ("guards", "guards directory"),
];

/// Push every policy item that sits under ONE config home.
///
/// `settings` is false for the *resolved* home, whose settings file [`items`] already pushes from
/// `SettingsLayers` — that is the resolver the readers call, so a change to where the user layer
/// lives moves the guard with it instead of leaving a stale spelling behind. It is true for the
/// default home, which no other item names.
///
/// The home itself goes in at [`Depth::TheDir`] and only the policy files and directories under it
/// deeper, so the session's own state (`sessions/`, `debug/`, the ledger) stays writable: pushing
/// the home at [`Depth::Subtree`] would refuse the session its own working files.
fn push_home_items(out: &mut Vec<Item>, home: &Path, settings: bool) {
    if settings {
        out.push(Item {
            path: home.join("settings.json"),
            label: "user settings file",
            depth: Depth::ThePath,
        });
    }
    out.push(Item {
        path: home.to_path_buf(),
        label: "Jack config directory",
        depth: Depth::TheDir,
    });
    out.push(Item {
        path: home.join("mcp.json"),
        label: "user MCP config",
        depth: Depth::ThePath,
    });
    for (name, label) in POLICY_SUBDIRS {
        out.push(Item {
            path: home.join(name),
            label,
            depth: Depth::Subtree,
        });
    }
}

/// Every protected path for this `cwd` and config home.
///
/// The four settings files come from [`jack_config::SettingsLayers::resolve`] — the resolver the
/// readers actually call, so a change to where a layer lives moves this guard with it instead of
/// leaving a stale spelling behind. `cwd` matters only for the project layer (`.jack/*`), which is
/// **cwd only**: no ancestor or git walk, the rule `resolve` itself applies.
fn items(cwd: &Path, config_home: Option<&Path>, default_home: Option<&Path>) -> Vec<Item> {
    let project = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
    let mut out = Vec::new();
    // A `None` config home still yields the managed and project layers; the managed path is
    // absolute and `resolve` needs only a base, so `/` stands in for the unreachable user half.
    let layers = jack_config::SettingsLayers::resolve(cwd, config_home.unwrap_or(Path::new("/")));
    for (path, label) in [
        (layers.managed, "managed settings file"),
        (layers.user, "user settings file"),
        (layers.project, "project settings file"),
        (layers.local, "project local settings file"),
    ] {
        // With no config home the user layer resolves to `/settings.json`, which is not a real file;
        // dropping it keeps the list honest instead of guarding a path nothing reads.
        if config_home.is_none() && path == Path::new("/settings.json") {
            continue;
        }
        out.push(Item {
            path,
            label,
            depth: Depth::ThePath,
        });
    }
    out.push(Item {
        path: cwd.join(".mcp.json"),
        label: "project MCP config",
        depth: Depth::ThePath,
    });
    for (name, label) in POLICY_SUBDIRS {
        out.push(Item {
            path: project.join(name),
            label,
            depth: Depth::Subtree,
        });
    }
    // The config home ITSELF is an item, but only at its own depth: `rsync -a src/ ~/.jack/` and
    // `cp -t ~/.jack` name the directory rather than a file in it, and they are the natural forms,
    // yet the home also holds the session's own state (`projects/`, `dynmem/`, the ledger), so
    // claiming the whole subtree would refuse the session's working files. The policy files and
    // policy directories under it are their own items below, at the depths that do claim children.
    // The sink arm is consulted first, so a debug path keeps the sink's message rather than
    // falling here.
    //
    // The user settings file is NOT pushed here: the layer loop above already names it from
    // `SettingsLayers`, which is the resolver the readers call.
    let mut homes: Vec<(&Path, bool)> = Vec::new();
    if let Some(config_home) = config_home {
        homes.push((config_home, false));
    }
    // The DEFAULT home too, when it is a different directory (#856). `config_home_from_process`
    // answers one home, and it is `$JACK_CONFIG_DIR` whenever that is set — so a session given a
    // private config dir left the operator's real `~/.jack` covered by no arm, and every policy
    // write under it passed as an ordinary file. Appended AFTER the resolved home so that when the
    // two are the same directory the resolved one is found first and labelled as the live one.
    if let Some(default_home) = default_home {
        if config_home != Some(default_home) {
            homes.push((default_home, true));
        }
    }
    for (home, settings) in homes {
        push_home_items(&mut out, home, settings);
    }
    out
}

/// The house-style refusal naming `path` (already known to be protected).
///
/// The message has to leave the operator with a move (#856 H3): a refusal that only says "the
/// operator owns it" still leaves them to work out *how*. So it names the command to run, in that
/// operator's own shell, with the file spelled out. `prefix` is `!` when the refusal came from a
/// `Bash` call — inside the session that re-runs the command with the guard bypassed — and empty
/// when it came from `Write`/`Edit`, where the command line is what they would have to run anyway.
fn refusal_message(path: &Path, label: &str, prefix: &str, depth: Depth) -> String {
    let shown = path.display();
    let edit = if depth.is_dir() {
        format!("${{EDITOR:-vi}} <a file under {shown}>")
    } else {
        format!("${{EDITOR:-vi}} {shown}")
    };
    // `prefix` already carries its own trailing space, so an empty one must not add another.
    let command = if prefix.is_empty() {
        edit
    } else {
        format!("{prefix} {edit}")
    };
    format!(
        "<tool_use_error>refusing to write Jack's own policy: {shown} is {label}. Jack reads it on the \
         way up — settings layers, hooks and the SSH allow-list all come from these files — so a write \
         here silently changes how THIS session and every later one behaves, with no diff shown \
         (#856). The operator owns it. To make the change yourself, run:\n\n    {command}\n\n(a \
         leading `!` re-runs it in this session with the guard off). Or start a `!` line with the \
         write itself — `! cp {shown} {shown}.bak` still refuses, but `! sed -i …` is your own edit. \
         READING it is allowed (Read, Grep, cat, tail all still work).</tool_use_error>"
    )
}

/// The pure rule: the protected item `target` hits, or `None`.
///
/// `target` must already be absolute — the callers resolve it, because each has a different base and
/// a relative path resolved against the wrong one would judge a different file.
/// `path` with its longest EXISTING ancestor directory resolved through the filesystem, and the
/// missing tail appended back on (#863 L1).
///
/// The leaf may not exist yet — a `Write` creates it — so a plain `canonicalize` fails and would make
/// the rule fail OPEN on exactly the interesting case. Walking up until something resolves keeps the
/// leaf out of the filesystem while still seeing a symlinked **parent**: `~/.jack` being a stow link
/// is the common layout, and comparing against the link spelling alone let a write through the real
/// path miss. When nothing at all exists this returns the folded path.
fn resolve_existing_ancestors(path: &Path) -> PathBuf {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(cursor) {
            let mut out = real;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The shape both sides are compared in: folded, ancestor-resolved, and lowercased.
///
/// Lowercasing is the case half of #863 L1: `$HOME/.Jack/SETTINGS.JSON` is the same file on a
/// case-insensitive filesystem. On a case-sensitive one, two spellings differing only in case are
/// different files and this over-refuses — the safe direction, and stated as a residual.
fn comparison_key(path: &Path) -> Vec<String> {
    resolve_existing_ancestors(&normalise(path))
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

fn item_for(
    target: &Path,
    cwd: &Path,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Option<(PathBuf, &'static str, Depth)> {
    let key = comparison_key(target);
    items(cwd, config_home, default_home)
        .into_iter()
        .find_map(|item| {
            let protected = comparison_key(&item.path);
            let hit = if item.depth == Depth::Subtree {
                key.starts_with(&protected)
            } else {
                key == protected
            };
            hit.then_some((item.path, item.label, item.depth))
        })
}

/// The refusal for a file-tool write to `target`, or `None` when the write may proceed.
///
/// `cwd` is the CALL's cwd (what a relative `file_path` was resolved against), not the process cwd —
/// the project layer is relative to it.
#[must_use]
pub(crate) fn refusal_for(target: &Path, cwd: &Path) -> Option<String> {
    let config_home = config_home_from_process();
    let default_home = default_home_from_process();
    refusal_for_at(target, cwd, config_home.as_deref(), default_home.as_deref())
}

/// [`refusal_for`] with both homes SUPPLIED instead of read from the process environment (#919).
///
/// The guard answers from `$JACK_CONFIG_DIR`/`$HOME`, and those are process-wide: a test that edits
/// them is only correct if every other test in the binary that reads `$HOME` holds the same lock,
/// which they do not. Passing the homes in keeps a test off the environment entirely.
#[must_use]
pub(crate) fn refusal_for_at(
    target: &Path,
    cwd: &Path,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Option<String> {
    let (path, label, depth) = item_for(target, cwd, config_home, default_home)?;
    Some(refusal_message(&path, label, "", depth))
}

/// The policy half of the shell scan: the protected path `word` names, or `None`.
///
/// `~/` is expanded from `home` (that is what the shell would do), and a relative word is joined onto
/// `cwd` — the `cd`-free approximation the lexical scanner can honestly make.
#[must_use]
pub(crate) fn word_hit(
    word: &str,
    home: Option<&Path>,
    cwd: &Path,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Option<(PathBuf, &'static str, Depth)> {
    // A quoted word (`"> /h/x"`, `'~/x'`) is the same path without its quotes: the tokenizer hands a
    // quoted run through with the quotes still on it, and a script argument can start or end inside
    // one, so both ends are trimmed rather than only a matching pair.
    let word = word.trim_matches(['"', '\'']);
    let expanded = if word == "~" {
        home.map(Path::to_path_buf)?
    } else if let Some(rest) = word.strip_prefix("~/") {
        home?.join(rest)
    } else {
        let raw = PathBuf::from(word);
        if raw.is_absolute() {
            raw
        } else {
            cwd.join(raw)
        }
    };
    item_for(&expanded, cwd, config_home, default_home)
}

/// [`refusal_message`] for the shell arm, plus the scanner's known-miss note.
///
/// The `!` prefix is right here and only here: a refusal reached through `Bash` is answered by
/// re-running the same line as a `!` line, which the session executes without consulting the guard.
#[must_use]
pub(crate) fn bash_message(path: &Path, label: &str, depth: Depth) -> String {
    format!(
        "{}\n\n(Bash is checked lexically, so an interpreter or a `$VAR` target can slip past. A \
         variable-assembled redirect, a heredoc and a script a shell runs are covered or listed as \
         known misses in the spec page — #856.)",
        refusal_message(path, label, "!", depth)
    )
}

/// Shared scaffolding for the tool-side tests of #856.
///
/// The guard resolves the config home from the PROCESS environment, so testing it means editing
/// `$JACK_CONFIG_DIR` process-wide. That is only safe held under [`lock`], and only restored by
/// [`ConfigDir`]'s `Drop` — including on the panic path — or one test's config dir would follow the
/// next test into a file it never made.
#[cfg(test)]
pub(crate) mod test_support {
    use std::ffi::OsString;
    use std::path::Path;

    /// Serialises the tests that touch the process environment. `poison` is ignored: an env edit
    /// cannot be half-applied, so a panic elsewhere leaves the variable usable.
    pub fn lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Points `$JACK_CONFIG_DIR` at `dir` for as long as this value lives.
    pub struct ConfigDir(Option<OsString>);

    impl ConfigDir {
        pub fn set(dir: &Path) -> Self {
            let previous = std::env::var_os("JACK_CONFIG_DIR");
            std::env::set_var("JACK_CONFIG_DIR", dir);
            Self(previous)
        }
    }

    impl Drop for ConfigDir {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("JACK_CONFIG_DIR", value),
                None => std::env::remove_var("JACK_CONFIG_DIR"),
            }
        }
    }

    /// #919: a private home and config dir installed on THIS thread only, so no process-wide
    /// `$HOME`/`$JACK_CONFIG_DIR` edit is made and no lock is needed.
    ///
    /// `#[tokio::test]` is `current_thread`, so the whole call stays on this thread. This replaced
    /// the `$HOME`-editing helpers, which needed [`lock`] because several tests in the binary read
    /// the process environment without holding it.
    pub struct Injected {
        /// Held only for its `Drop`, which puts the previous homes back.
        _guard: super::HomesGuard,
    }

    impl Injected {
        /// A config dir ELSEWHERE and a default home of `$HOME/.jack` — the #856 shape: the default
        /// home is a second, different directory.
        pub fn elsewhere(home: &Path, config: &Path) -> Self {
            Self {
                _guard: super::set_homes(Some(super::Homes {
                    home: home.to_path_buf(),
                    config_home: Some(config.to_path_buf()),
                    default_home: Some(home.join(".jack")),
                })),
            }
        }

        /// One home doing both jobs — a normal session, where the resolved and the default home are
        /// the same directory and the guard must list it once.
        pub fn same_home(home: &Path) -> Self {
            let jack = home.join(".jack");
            Self {
                _guard: super::set_homes(Some(super::Homes {
                    home: home.to_path_buf(),
                    config_home: Some(jack.clone()),
                    default_home: Some(jack),
                })),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn home() -> &'static Path {
        Path::new("/h")
    }
    fn cfg() -> &'static Path {
        Path::new("/h/.jack")
    }
    fn cwd() -> &'static Path {
        Path::new("/w")
    }

    /// The wrong-file case security's survey names: under `JACK_CONFIG_DIR` the literal `~/.jack`
    /// is NOT the live settings file, and the guard must follow the resolver rather than the literal.
    #[test]
    fn the_user_settings_file_is_refused_at_the_resolved_config_home() {
        let elsewhere = Path::new("/srv/alt-home");
        let target = elsewhere.join("settings.json");
        let (hit, label, depth) =
            item_for(&target, cwd(), Some(elsewhere), None).expect("user settings");
        assert_eq!(hit, target);
        assert_eq!(label, "user settings file");
        assert_eq!(depth, Depth::ThePath);
        // The literal `~/.jack/settings.json` is now a DIFFERENT file and is not this item.
        assert!(item_for(&cfg().join("settings.json"), cwd(), Some(elsewhere), None).is_none());
    }

    #[test]
    fn the_project_layers_and_directories_are_refused() {
        for (name, label) in [
            ("settings.json", "project settings file"),
            ("settings.local.json", "project local settings file"),
        ] {
            let target = cwd().join(".jack").join(name);
            let (_, got, _) = item_for(&target, cwd(), None, None).expect(name);
            assert_eq!(got, label);
        }
        let plugin = cwd().join(".jack/plugin/jack-dev/hooks/hooks.json");
        let (_, got, depth) =
            item_for(&plugin, cwd(), None, None).expect("a file inside the plugin dir");
        assert_eq!(got, "plugin directory");
        assert_eq!(depth, Depth::Subtree);
    }

    /// The LOCAL layer on its own. It is the fourth `SettingsLayers` field and the file an
    /// operator's per-project override lands in — and it sat only as the second iteration of the
    /// loop above, so in RED the loop panicked on `settings.json` first and this artifact was never
    /// actually exercised. Named test, so it can fail by itself.
    #[test]
    fn the_local_settings_file_is_refused() {
        let target = cwd().join(".jack").join("settings.local.json");
        let (hit, label, _) =
            item_for(&target, cwd(), None, None).expect("the local settings file");
        assert_eq!(hit, target);
        assert_eq!(label, "project local settings file");
    }

    #[test]
    fn the_managed_settings_path_is_refused() {
        let managed = PathBuf::from(jack_config::MANAGED_SETTINGS_PATH);
        assert!(item_for(&managed, cwd(), None, None).is_some());
    }

    /// The negative control: ordinary paths, and a file that merely shares a policy file's stem.
    #[test]
    fn ordinary_paths_are_not_refused() {
        assert!(item_for(Path::new("/w/src/main.rs"), cwd(), Some(cfg()), None).is_none());
        assert!(item_for(
            &cwd().join(".jack/settings.json.bak"),
            cwd(),
            Some(cfg()),
            None
        )
        .is_none());
        // A directory item is a prefix match; a sibling with the same stem is not inside it.
        assert!(item_for(&cwd().join(".jack/plugin-cache/x.json"), cwd(), None, None).is_none());
    }

    /// The config home ITSELF, which `rsync -a src/ ~/.jack/` and `cp -t ~/.jack` name, and the
    /// policy files and directories inside it, which are separate `Subtree` items.
    #[test]
    fn the_config_home_and_the_policy_paths_inside_it_are_refused() {
        for target in [
            cfg().to_path_buf(),
            cfg().join("settings.json"),
            cfg().join("plugin/some-plugin/x.js"),
        ] {
            assert!(
                item_for(&target, cwd(), Some(cfg()), None).is_some(),
                "should be refused: {}",
                target.display()
            );
        }
        // The trailing-slash form `rsync` is often given, which `Path::components` collapses.
        assert!(item_for(Path::new("/h/.jack/"), cwd(), Some(cfg()), None).is_some());
    }

    /// …but the config home claims only ITSELF, not the whole tree beneath it: it also holds the
    /// session's own state (`projects/`, `dynmem/`, the ledger), which a write to `~/.jack/projects/x`
    /// must not be refused for. The policy paths inside it are separate items at their own depths, so
    /// narrowing the home keeps those covered (asserted just above) while freeing the state.
    #[test]
    fn the_config_home_does_not_claim_the_sessions_own_state_beneath_it() {
        let (_, _, depth) = item_for(cfg(), cwd(), Some(cfg()), None).expect("the home");
        assert_eq!(depth, Depth::TheDir);
        for target in ["projects/x.json", "dynmem/y.json", "ledger/z.jsonl"] {
            assert!(
                item_for(&cfg().join(target), cwd(), Some(cfg()), None).is_none(),
                "state must stay writable: {target}"
            );
        }
    }

    /// #856: the DEFAULT home is covered even when the resolved home is elsewhere.
    ///
    /// `config_home_from_process` answers ONE home, and it is `$JACK_CONFIG_DIR` whenever that is
    /// set — so a session given a private config dir had the operator's real `~/.jack` covered by no
    /// arm at all, and every policy write under it passed as an ordinary file. RED before the fix:
    /// `/h/.jack/settings.json` was not an item at all when the config home was `/srv/alt-home`.
    #[test]
    fn the_default_home_is_still_refused_when_the_config_dir_is_elsewhere() {
        let elsewhere = Path::new("/srv/alt-home");
        // The settings file is its own item, answered exactly.
        let settings = cfg().join("settings.json");
        let (hit, label, _) = item_for(&settings, cwd(), Some(elsewhere), Some(cfg()))
            .expect("the default home's settings file");
        assert_eq!(hit, settings);
        assert_eq!(label, "user settings file");
        // A file inside a policy subdirectory is answered by the DIRECTORY item — the label names
        // the directory, which is the thing the refusal is about.
        for (target, label, dir) in [
            (cfg().join("hooks/hooks.json"), "hook directory", "hooks"),
            (cfg().join("guards/x.rs"), "guards directory", "guards"),
            (cfg().join("plugin/p/x.js"), "plugin directory", "plugin"),
        ] {
            let (hit, got, _) = item_for(&target, cwd(), Some(elsewhere), Some(cfg()))
                .unwrap_or_else(|| panic!("should be refused: {}", target.display()));
            assert_eq!(hit, cfg().join(dir));
            assert_eq!(got, label);
        }
        // The default home itself, which `cp -t ~/.jack` names.
        assert!(item_for(cfg(), cwd(), Some(elsewhere), Some(cfg())).is_some());
    }

    /// …and the session's own state under the default home stays writable, exactly as under the
    /// resolved one: the second home must not claim its whole subtree either.
    #[test]
    fn the_default_home_does_not_claim_the_sessions_own_state_either() {
        let elsewhere = Path::new("/srv/alt-home");
        for target in ["sessions/x.json", "debug/jack-1.txt", "ledger/z.jsonl"] {
            assert!(
                item_for(&cfg().join(target), cwd(), Some(elsewhere), Some(cfg())).is_none(),
                "state must stay writable: {target}"
            );
        }
    }

    /// When the resolved home IS the default one there is one home, not two: the guard must not list
    /// it twice. The resolved home's label wins, because that is the live file.
    #[test]
    fn one_home_is_listed_once_when_both_resolve_to_it() {
        let found = items(cwd(), Some(cfg()), Some(cfg()));
        let homes = found.iter().filter(|item| item.path == cfg()).count();
        assert_eq!(homes, 1, "the home was listed {homes} times");
        let settings: Vec<_> = found
            .iter()
            .filter(|i| i.path == cfg().join("settings.json"))
            .collect();
        assert_eq!(settings.len(), 1, "the settings file was listed twice");
        assert_eq!(settings[0].label, "user settings file");
    }

    /// A `.`/`..` spelling of a policy path is still that path.
    #[test]
    fn a_devious_spelling_is_still_refused() {
        let devious = Path::new("/w/.jack/../.jack/./settings.json");
        assert!(item_for(devious, cwd(), None, None).is_some());
    }

    /// L1, now closed: the longest existing ancestor is resolved, so a write through the REAL path
    /// of a symlinked config home is still recognised. Real dirs and a real link, because the
    /// resolution is a filesystem call — `/h` never exists.
    #[test]
    fn a_symlinked_config_home_is_the_same_file_both_ways() {
        let dir = crate::scratch::ScratchDir::scratch("jack-863-l1");
        let real = dir.join("real-home");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("link-home");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // The guard knows the LINK spelling; the write arrives through the REAL path.
        assert!(
            item_for_path_under(&real, &link).is_some(),
            "the real spelling hits through the link"
        );
        // …and the other way round: known real, written through the link.
        assert!(
            item_for_path_under(&link, &real).is_some(),
            "the link spelling hits through the real path"
        );
    }

    fn item_for_path_under(
        config_home: &Path,
        home: &Path,
    ) -> Option<(PathBuf, &'static str, Depth)> {
        item_for(&config_home.join("settings.json"), cwd(), Some(home), None)
    }

    /// The case half of L1: a spelling differing only in case is refused, since it is the same file
    /// on a case-insensitive filesystem. Over-refusing on a case-sensitive one is the safe direction.
    #[test]
    fn a_case_varied_spelling_is_still_refused() {
        assert!(item_for(
            Path::new("/h/.jack/SETTINGS.JSON"),
            cwd(),
            Some(cfg()),
            None
        )
        .is_some());
        assert!(item_for(
            Path::new("/h/.JACK/settings.json"),
            cwd(),
            Some(cfg()),
            None
        )
        .is_some());
    }

    /// L2, now closed: quote state is tracked, so a path holding a SPACE is one word rather than two
    /// halves and the quoted word is still the path. The old pin named `/h/my dir/settings.json`,
    /// which is not under the home `/h/.jack`; the directory carries the space here.
    #[test]
    fn a_quoted_path_with_a_space_is_still_caught() {
        let spaced = Path::new("/h/my dir/.jack");
        for word in [
            "\"/h/my dir/.jack/settings.json\"",
            "'/h/my dir/.jack/settings.json'",
        ] {
            assert!(
                word_hit(word, Some(home()), cwd(), Some(spaced), None).is_some(),
                "should be caught: {word}"
            );
        }
    }

    #[test]
    fn a_relative_bash_word_resolves_against_the_call_cwd() {
        let (_, label, _) = word_hit(".jack/settings.local.json", Some(home()), cwd(), None, None)
            .expect("relative to the call cwd");
        assert_eq!(label, "project local settings file");
        // …and a `cd`-free relative word that names nothing policy is left alone.
        assert!(word_hit("src/main.rs", Some(home()), cwd(), None, None).is_none());
    }

    #[test]
    fn a_tilde_word_expands_from_home() {
        let (path, _, _) = word_hit(
            "~/.jack/settings.json",
            Some(home()),
            cwd(),
            Some(cfg()),
            None,
        )
        .expect("a tilde target");
        assert_eq!(path, cfg().join("settings.json"));
        // Without a home nothing can be proven about a `~` word.
        assert!(word_hit("~/.jack/settings.json", None, cwd(), None, None).is_none());
    }

    #[test]
    fn the_message_names_the_file_and_says_reading_is_allowed() {
        let message = refusal_message(
            Path::new("/h/.jack/settings.json"),
            "user settings file",
            "",
            Depth::ThePath,
        );
        assert!(message.starts_with("<tool_use_error>"), "{message}");
        assert!(message.ends_with("</tool_use_error>"), "{message}");
        assert!(message.contains("/h/.jack/settings.json"), "{message}");
        assert!(message.contains("user settings file"), "{message}");
        assert!(message.contains("operator owns it"), "{message}");
        assert!(message.contains("READING it is allowed"), "{message}");
        assert!(message.contains("#856"), "{message}");
    }

    /// #856 H3: the refusal leaves the operator a command to run, naming THIS file — a refusal that
    /// only says "the operator owns it" still leaves them to work out how.
    #[test]
    fn the_message_gives_the_operator_a_command_to_run() {
        let message = refusal_message(
            Path::new("/h/.jack/settings.json"),
            "user settings file",
            "",
            Depth::ThePath,
        );
        assert!(message.contains("run:"), "{message}");
        assert!(
            message.contains("${EDITOR:-vi} /h/.jack/settings.json"),
            "{message}"
        );
        // A directory item has no single file, so the command says so rather than opening the dir.
        let directory = refusal_message(
            Path::new("/h/.jack/hooks"),
            "hook directory",
            "",
            Depth::TheDir,
        );
        assert!(directory.contains("a file under"), "{directory}");
    }

    /// The `Bash` arm is the one that gets the `!` prefix: that is what re-runs the line with the
    /// guard off, whereas a `Write` refusal is answered in the operator's own shell.
    #[test]
    fn only_the_bash_message_prefixes_the_command_with_a_bang() {
        let bash = bash_message(
            Path::new("/h/.jack/settings.json"),
            "user settings file",
            Depth::ThePath,
        );
        assert!(
            bash.contains("! ${EDITOR:-vi} /h/.jack/settings.json"),
            "{bash}"
        );
        let dir = bash_message(Path::new("/h/.jack/hooks"), "hook directory", Depth::TheDir);
        assert!(dir.contains("a file under"), "{dir}");
        let tool = refusal_message(
            Path::new("/h/.jack/settings.json"),
            "user settings file",
            "",
            Depth::ThePath,
        );
        assert!(
            tool.contains("\n    ${EDITOR:-vi} /h/.jack/settings.json"),
            "{tool}"
        );
    }
}
