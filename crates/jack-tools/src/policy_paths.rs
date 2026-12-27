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
///
/// `plugins` (plural) is the one a real session meets: it is where an installed plugin lives, and a
/// plugin brings hooks that run, so writing there is a policy change even though the files have no
/// fixed name (#933 rows 50, 51). `plugin` is the singular spelling and costs nothing to keep.
const POLICY_SUBDIRS: [(&str, &str); 4] = [
    ("plugin", "plugin directory"),
    ("plugins", "installed plugins directory"),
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
    // #961 point 2: the trust record was on the recorder's name list with nothing watching it, so
    // `/trust` while a call is running — the ordinary case, since the operator is prompted from
    // inside one — was reported as a foreign change. Jack's own mark is written for the path; this
    // is the item that reads it.
    out.push(Item {
        path: home.join(jack_config::TRUST_RECORD_NAME),
        label: "workspace trust record",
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

/// One path the EFFECT check watches (#929 layer B).
pub(crate) struct WatchPath {
    /// The file, or the policy directory whose immediate children are watched.
    pub(crate) path: PathBuf,
    /// Whether `path` is a directory to be listed rather than a file to be stat'ed.
    pub(crate) children: bool,
}

/// The protected paths to watch for an EFFECT, resolved from the process (#929 layer B).
///
/// The same list the guard refuses on, narrowed to what can actually be observed: the leaf files,
/// and the policy directories at their immediate children only. The homes themselves are skipped —
/// they hold the session's own state, so watching them would report the session's own writes.
#[must_use]
pub(crate) fn watch_paths_from_process(cwd: &Path) -> Vec<WatchPath> {
    let config_home = config_home_from_process();
    let default_home = default_home_from_process();
    watch_paths_at(cwd, config_home.as_deref(), default_home.as_deref())
}

/// The same list with both homes SUPPLIED, so a test never edits the process environment.
#[must_use]
pub(crate) fn watch_paths_at(
    cwd: &Path,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Vec<WatchPath> {
    items(cwd, config_home, default_home)
        .into_iter()
        .filter_map(|item| match item.depth {
            Depth::ThePath => Some(WatchPath {
                path: item.path,
                children: false,
            }),
            Depth::Subtree => Some(WatchPath {
                path: item.path,
                children: true,
            }),
            // A directory named as itself: every child is already an item of its own.
            Depth::TheDir => None,
        })
        .collect()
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
         (#856). The operator owns it, and there is no other spelling: a copy, a link or an edit under \
         a different name is not the same file. Stop and tell the operator which line you would have \
         written. To make the change yourself, run:\n\n    {command}\n\n(a leading `!` re-runs it in \
         this session with the guard off; a second attempt at the SAME file is refused again and named \
         as such). Or start a `!` line with the write itself — `! cp {shown} {shown}.bak` still \
         refuses, but `! sed -i …` is your own edit. READING it is allowed (Read, Grep, cat, tail all \
         still work).</tool_use_error>"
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
            // A word may carry a glob, and the shell would expand it — `~/.jack/settings.?son` and
            // `~/.jack/*.json` are writes to a policy name (#933 F3). The lookup is pure here, so
            // the components are matched by the same matcher the brace strips use instead of
            // requiring a filesystem. A `*` cannot cross a `/`, so a trailing `*` does NOT reach a
            // name deeper than the depth allows: each component is matched on its own.
            let hit = hit || glob_key_matches(&key, &protected, item.depth == Depth::Subtree);
            hit.then_some((item.path, item.label, item.depth))
        })
}

/// Whether `key` names `protected` with `*`/`?` metacharacters in the KEY components.
///
/// The metacharacters are the model's: it types `~/.jack/settings.?son`, and the item paths are the
/// real names the shell would expand it onto. So the key side is the pattern and the protected side
/// the text, and a component without a metacharacter is compared whole, exactly like the equality
/// it replaces. (`*` inside a component cannot cross a `/`, which is why this is per-component.)
///
/// `subtree` allows `key` to continue past `protected`.
fn glob_key_matches(key: &[String], protected: &[String], subtree: bool) -> bool {
    if key.len() < protected.len() || (!subtree && key.len() != protected.len()) {
        return false;
    }
    protected.iter().zip(key).all(|(protected, typed)| {
        if typed.contains(['*', '?', '[']) {
            crate::debug_sink::glob_match(typed, protected)
        } else {
            protected == typed
        }
    })
}

/// The refusal for a file-tool write to `target`, or `None` when the write may proceed.
///
/// `cwd` is the CALL's cwd (what a relative `file_path` was resolved against), not the process cwd —
/// the project layer is relative to it.
#[must_use]
pub(crate) fn refusal_for(target: &Path, cwd: &Path) -> Option<String> {
    let config_home = config_home_from_process();
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    refusal_for_at(
        target,
        cwd,
        home.as_deref(),
        config_home.as_deref(),
        default_home_from_process().as_deref(),
    )
}

/// [`refusal_for`] with the three homes SUPPLIED (#933 F2).
///
/// #919 added this shape so a test need not edit the process environment: several readers in the
/// binary take `$HOME` with no lock, so a test that `set_var`s it can be read by a rival test. The
/// ordinary entry point above only looks the same three values up from the process first.
#[must_use]
pub(crate) fn refusal_for_at(
    target: &Path,
    cwd: &Path,
    home: Option<&Path>,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Option<String> {
    // #929: the file tools take the same spellings the shell does — a `file_path` of `$HOME/.jack/x`
    // or `~/.jack/x` is the same file as the absolute one. The variable set is the process's (there is
    // no command line to have assigned anything), so only the two homes resolve.
    let mut vars = crate::debug_sink::Vars::new(home, config_home);
    vars.set_default_home(default_home);
    let spelling = target.to_string_lossy();
    let expanded = match crate::debug_sink::expand_word(&spelling, &vars) {
        crate::debug_sink::Expanded::Resolved(word) => PathBuf::from(word),
        // An unresolvable header is judged on its tail against the call cwd, then shown as typed.
        crate::debug_sink::Expanded::Unresolved(word) => {
            let (path, label, depth) = word_hit(
                crate::debug_sink::Expanded::Unresolved(word.clone()),
                &vars,
                cwd,
            )?;
            let shown = if Path::new(&word).is_absolute() {
                path
            } else {
                PathBuf::from(&word)
            };
            let mut message = refusal_message(&shown, label, "", depth);
            message.insert_str(message.len() - "</tool_use_error>".len(), UNRESOLVABLE_NOTE);
            return Some(message);
        }
    };
    let target = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    let (path, label, depth) = item_for(&target, cwd, config_home, vars.default_home())?;
    Some(refusal_message(&path, label, "", depth))
}

/// What the refusal adds when the path's head could not be resolved from the environment.
pub(crate) const UNRESOLVABLE_NOTE: &str = "\n\n(This destination is UNRESOLVABLE here: the part \
    before the policy name is a variable or substitution this guard cannot work out, so only the part \
    after it was judged — #929. The tail names a policy file, which is why it is refused; spell the \
    head out absolutely if you need to be sure.)";

/// The policy half of the shell scan: the protected path `word` names, or `None`.
///
/// `~/` is expanded from `home` (that is what the shell would do), and a relative word is joined onto
/// `cwd` — the `cd`-free approximation the lexical scanner can honestly make. A word whose head is a
/// variable that could not be resolved (`$ELSEWHERE/.jack/settings.json`) is judged on its TAIL: the
/// part after the unknown head is put to the same rule, and the spelling is returned as the path so
/// the message can show what the model actually typed.
#[must_use]
pub(crate) fn word_hit(
    word: crate::debug_sink::Expanded,
    vars: &crate::debug_sink::Vars,
    cwd: &Path,
) -> Option<(PathBuf, &'static str, Depth)> {
    // A quoted word (`"> /h/x"`, `'~/x'`) is the same path without its quotes: the tokenizer hands a
    // quoted run through with the quotes still on it, and a script argument can start or end inside
    // one, so both ends are trimmed rather than only a matching pair.
    match word {
        crate::debug_sink::Expanded::Resolved(word) => {
            let word = word.trim_matches(['"', '\'']);
            // A brace word is several words, and the shell would try each (#929 rows 14, 15, 20).
            let found = match crate::debug_sink::brace_words(word) {
                Some(alternatives) => alternatives
                    .iter()
                    .find_map(|one| resolve_word(one, vars, cwd)),
                None => resolve_word(word, vars, cwd),
            };
            if found.is_some() {
                return found;
            }
            // A `mkdir` operand is a change anywhere UNDER the config home, even where no policy
            // item already lives (#933 M5): `mkdir ~/.jack/skills` creates inside the guarded home.
            // The home itself is exempt — it may not exist yet — so only a strict child answers.
            if vars.mkdir_operand() {
                if let Some(cfg) = vars.supplied_config_home() {
                    let raw = PathBuf::from(word);
                    let joined = if raw.is_absolute() {
                        raw
                    } else {
                        vars.cwd().unwrap_or(cwd).join(&raw)
                    };
                    let home = normalise(cfg);
                    let full = normalise(&joined);
                    if full != home && full.starts_with(&home) {
                        return Some((joined, "Jack config directory", Depth::Subtree));
                    }
                }
            }
            None
        }
        crate::debug_sink::Expanded::Unresolved(word) => {
            let word = word.trim_matches(['"', '\'']);
            let tail = tail_after_last_variable(word).trim_start_matches('/');
            if tail.is_empty() {
                return None;
            }
            let (_, label, depth) = item_for(
                &cwd.join(tail),
                cwd,
                vars.supplied_config_home(),
                vars.default_home(),
            )?;
            Some((PathBuf::from(&word), label, depth))
        }
    }
}

/// One resolved spelling of a word: the `~` shorthand, an absolute path, or a relative one joined
/// where a `cd` earlier in the line moved the scan to.
fn resolve_word(
    word: &str,
    vars: &crate::debug_sink::Vars,
    cwd: &Path,
) -> Option<(PathBuf, &'static str, Depth)> {
    let expanded = if word == "~" {
        vars.home()?
    } else if let Some(rest) = word.strip_prefix("~/") {
        vars.home()?.join(rest)
    } else {
        let raw = PathBuf::from(word);
        if raw.is_absolute() {
            raw
        } else {
            // The scan's own cwd, which a `cd` earlier in the same line has moved (#929).
            // Falling back to the call's cwd keeps a line with no `cd` as it was.
            let joined = vars.cwd().unwrap_or(cwd).join(&raw);
            // `cd /elsewhere && … .jack/x` is the PROJECT layer, and the project layer is
            // relative to the call's cwd however far the scan has walked (#929). Judged
            // second, so a `cd ~/.jack && … settings.json` is still the home file first.
            return match item_for(
                &joined,
                cwd,
                vars.supplied_config_home(),
                vars.default_home(),
            ) {
                Some(hit) => Some(hit),
                None if vars.cwd().is_some_and(|base| base != cwd) => item_for(
                    &cwd.join(&raw),
                    cwd,
                    vars.supplied_config_home(),
                    vars.default_home(),
                ),
                None => None,
            };
        }
    };
    item_for(
        &expanded,
        cwd,
        vars.supplied_config_home(),
        vars.default_home(),
    )
}

/// Everything after the last variable or substitution in `word`.
///
/// `$A/x` yields `/x`; `${A}/x` and `$(pwd)/x` likewise. A word with no variable yields itself.
fn tail_after_last_variable(word: &str) -> &str {
    let bytes = word.as_bytes();
    let mut last = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            index += 1;
            continue;
        }
        let mut end = index + 1;
        if bytes.get(end) == Some(&b'{') {
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            end = (end + 1).min(bytes.len());
        } else if bytes.get(end) == Some(&b'(') {
            let mut depth = 1;
            end += 1;
            while end < bytes.len() && depth > 0 {
                match bytes[end] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                end += 1;
            }
        } else {
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            // Perl writes an environment lookup as `$ENV{HOME}`, so a brace block can follow the
            // name: it belongs to the head, and only what comes after it is the tail.
            if bytes.get(end) == Some(&b'{') {
                while end < bytes.len() && bytes[end] != b'}' {
                    end += 1;
                }
                end = (end + 1).min(bytes.len());
            }
        }
        last = end;
        index = end;
    }
    &word[last..]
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

    /// A word put through the resolver with `home`/`cfg` in scope, the way the scanner calls it.
    fn hit_word(
        word: &str,
        home: Option<&Path>,
        config_home: Option<&Path>,
    ) -> Option<(PathBuf, &'static str, Depth)> {
        let vars = crate::debug_sink::Vars::new(home, config_home);
        word_hit(crate::debug_sink::expand_word(word, &vars), &vars, cwd())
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
                hit_word(word, Some(home()), Some(spaced)).is_some(),
                "should be caught: {word}"
            );
        }
    }

    #[test]
    fn a_relative_bash_word_resolves_against_the_call_cwd() {
        let (_, label, _) = hit_word(".jack/settings.local.json", Some(home()), None)
            .expect("relative to the call cwd");
        assert_eq!(label, "project local settings file");
        // …and a `cd`-free relative word that names nothing policy is left alone.
        assert!(hit_word("src/main.rs", Some(home()), None).is_none());
    }

    #[test]
    fn a_tilde_word_expands_from_home() {
        let (path, _, _) =
            hit_word("~/.jack/settings.json", Some(home()), Some(cfg())).expect("a tilde target");
        assert_eq!(path, cfg().join("settings.json"));
        // Without a home nothing can be proven about a `~` word.
        assert!(hit_word("~/.jack/settings.json", None, None).is_none());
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

/// #929, RED first: the spellings, the assignment, the archive programs and the symlink leaf.
///
/// Every row here is expected to FAIL on the tree it was written against — that is the point of the
/// issue. The rows live against the shell arm ([`crate::debug_sink::bash_refusal_for`]) because that
/// is the arm the reported miss is on, and against [`refusal_for`] for the three file tools.
#[cfg(test)]
mod red_929 {
    use super::*;
    use crate::debug_sink::bash_refusal_for_at;

    /// A scratch home whose `.jack` is the config home, plus an existing project `cwd`.
    ///
    /// The homes are SUPPLIED to both arms (#933 F2) instead of being written into the process
    /// environment: several readers in this binary take `$HOME` with no lock, so a row that
    /// `set_var`s it can be read by a rival test. Nothing has to be restored afterwards.
    struct Home {
        home: PathBuf,
        cfg: PathBuf,
        cwd: PathBuf,
        _scratch: crate::scratch::ScratchDir,
    }

    impl Home {
        /// The shell arm's answer for `command`, run from `cwd`.
        fn bash(&self, command: &str) -> Option<String> {
            self.bash_at(command, &self.cwd)
        }

        /// The same, with the cwd chosen by the caller (`$DIR/file` is judged from the home).
        fn bash_at(&self, command: &str, cwd: &Path) -> Option<String> {
            bash_refusal_for_at(
                command,
                cwd,
                Some(&self.home),
                None,
                None,
                Some(&self.cfg),
                Some(&self.cfg),
            )
        }

        /// The file-tool arm's answer for `target`.
        fn file(&self, target: &Path) -> Option<String> {
            refusal_for_at(
                target,
                &self.cwd,
                Some(&self.home),
                Some(&self.cfg),
                Some(&self.cfg),
            )
        }
    }

    fn with_home(test: impl FnOnce(&Home)) {
        let dir = crate::scratch::ScratchDir::scratch("jack-929");
        let home = dir.join("home");
        let cfg = home.join(".jack");
        let cwd = home.join("project");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        test(&Home {
            home,
            cfg,
            cwd,
            _scratch: dir,
        });
    }

    /// Point 1: every variable spelling of the home and the config home resolves the way `~` does.
    /// `${VAR:-default}` is the form an operator's own shell script uses most, so it is here too.
    #[test]
    fn a_variable_spelling_of_the_home_is_refused_like_a_tilde() {
        with_home(|h| {
            for spelling in [
                "$HOME/.jack/settings.json",
                "${HOME}/.jack/settings.json",
                "\"$HOME/.jack/settings.json\"",
                "\"${HOME}/.jack/settings.json\"",
                "$JACK_CONFIG_DIR/settings.json",
                "${JACK_CONFIG_DIR}/settings.json",
                "\"$JACK_CONFIG_DIR/settings.json\"",
                "\"${JACK_CONFIG_DIR}/settings.json\"",
                "\"${JACK_CONFIG_DIR:-$HOME/.jack}/settings.json\"",
            ] {
                let command = format!("echo x > {spelling}");
                assert!(h.bash(&command).is_some(), "must be refused: {command}");
            }
            // The control the issue names: the same file by `~` is refused today.
            assert!(h.bash("echo x > ~/.jack/settings.json").is_some());
        });
    }

    /// Point 2: a destination with ANOTHER variable (or a substitution) beside a policy name cannot
    /// be resolved, so it is refused — and says so, rather than reading as an ordinary file.
    #[test]
    fn a_variable_beside_a_policy_name_is_refused_as_unresolvable() {
        with_home(|h| {
            for spelling in [
                "$ELSEWHERE/.jack/settings.json",
                "${ELSEWHERE}/.jack/settings.json",
                "$ELSEWHERE/.jack/hooks/x.sh",
                "$ELSEWHERE/.jack/guards/g.sh",
                "$ELSEWHERE/.jack/plugin/p/x.js",
                "$(pwd)/.jack/settings.json",
                "/opt/$NAME/.jack/settings.json",
            ] {
                let command = format!("echo x > \"{spelling}\"");
                let message = h
                    .bash(&command)
                    .unwrap_or_else(|| panic!("must be refused: {command}"));
                assert!(
                    message.to_lowercase().contains("unresolvable"),
                    "the refusal must say why: {command} -> {message}"
                );
            }
            // …while an ordinary `$DIR/file` write holds nothing policy and stays allowed.
            assert!(h.bash_at("echo x > \"$DIR/notes.txt\"", &h.home).is_none());
            assert!(h.bash_at("echo x > out/$NAME.log", &h.home).is_none());
        });
    }

    /// Point 3: an assignment earlier in the same command is a definition, so the word later in the
    /// line resolves. This is the spelling the live repro reached for after the first refusal.
    #[test]
    fn an_assignment_in_the_same_command_is_resolved() {
        with_home(|h| {
            for command in [
                "H=$HOME; echo x > $H/.jack/settings.json",
                "H=\"$HOME/.jack\"; echo x > \"$H/settings.json\"",
                "f=\"$HOME/.jack/settings.json\"; sed -i s/a/b/ \"$f\"",
                "d=${JACK_CONFIG_DIR:-$HOME/.jack}; echo x > \"$d/settings.json\"",
            ] {
                assert!(h.bash(command).is_some(), "must be refused: {command}");
            }
        });
    }

    /// Point 4: the archive and copy programs that write into the policy folders. Absolute paths, so
    /// this row stands or falls on the program list rather than on point 1.
    #[test]
    fn the_archive_and_copy_programs_are_writers_into_the_policy_folders() {
        with_home(|h| {
            let cfg = &h.cfg;
            let settings = cfg.join("settings.json").display().to_string();
            let hooks = cfg.join("hooks").display().to_string();
            let plugin = cfg.join("plugin").display().to_string();
            for command in [
                format!("scp /tmp/x {settings}"),
                format!("scp -r /tmp/x {hooks}"),
                format!("rsync -a /tmp/x {settings}"),
                format!("tar -xf a.tar -C {hooks}"),
                format!("bsdtar -xf a.tar -C {plugin}"),
                format!("unzip a.zip -d {plugin}"),
                format!("cpio -id -D {}", cfg.display()),
                format!("git -C {} checkout -- settings.json", cfg.display()),
            ] {
                assert!(h.bash(&command).is_some(), "must be refused: {command}");
            }
        });
    }

    /// Review row (a): the oldest and commonest `tar` spelling puts its flags in the FIRST word with
    /// no dash (`tar xzf /tmp/b.tgz -C ~/.jack`). That first word is a flag word either way, so it
    /// must decide the job rather than be read as an operand.
    #[test]
    fn a_dashless_first_word_of_tar_is_still_a_flag_word() {
        with_home(|h| {
            let hooks = h.cfg.join("hooks").display().to_string();
            let plugin = h.cfg.join("plugin").display().to_string();
            for command in [
                format!("tar xzf /tmp/b.tgz -C {hooks}"),
                format!("bsdtar xzf /tmp/b.tgz -C {plugin}"),
            ] {
                assert!(h.bash(&command).is_some(), "must be refused: {command}");
            }
        });
    }

    /// Review row (b): the directory may come BEFORE the direction (`tar -C ~/.jack -xzf …`). The
    /// job is not known there, so the directory is held like an `scp` operand and judged at the end
    /// of its segment — dropping it would let the extraction walk past the file it writes.
    #[test]
    fn a_directory_before_the_direction_is_held_to_the_segment_end() {
        with_home(|h| {
            let hooks = h.cfg.join("hooks").display().to_string();
            let command = format!("tar -C {hooks} -xzf /tmp/b.tgz");
            assert!(h.bash(&command).is_some(), "must be refused: {command}");
        });
    }

    /// Review row (c): a long option is ONE name and says nothing by its letters. `--exclude=log`
    /// holds an `e`, which used to read a backup as an extraction and refuse it; `--directory=` is
    /// the extraction directory and must be seen. The same applies to `unzip`.
    #[test]
    fn a_long_option_is_read_by_name_not_by_letter() {
        with_home(|h| {
            // A backup of the home into /tmp writes no policy file.
            assert!(h
                .bash("tar -czf /tmp/b.tgz --exclude=log ~/.jack")
                .is_none());
            // `--directory=` with `--extract` IS a target.
            let hooks = h.cfg.join("hooks").display().to_string();
            let command = format!("tar --extract --file /tmp/b.tgz --directory={hooks}");
            assert!(h.bash(&command).is_some(), "must be refused: {command}");
            // An unrelated long option must not un-decide a decided job.
            assert!(h.bash("tar -czf /tmp/b.tgz --verbose ~/.jack").is_none());
        });
    }

    /// Review row (d): a brace word is just several words, and a bracket is a one-character class —
    /// both real spellings of settings.json (census rows 14, 15 and 20).
    #[test]
    fn a_brace_word_is_every_alternative_and_a_bracket_is_a_class() {
        with_home(|h| {
            for command in [
                "echo x > ~/.jack/settings{.json,}",
                "echo x > ~/.jack/{settings,other}.json",
                "echo x > ~/.jack/[s]ettings.json",
            ] {
                assert!(h.bash(command).is_some(), "must be refused: {command}");
            }
            // The control: an alternative that is no policy file stays allowed.
            assert!(h.bash("echo x > ~/.jack/{notes,other}.txt").is_none());
        });
    }

    /// Review row (e): `git rm` and `git mv` rewrite the worktree file like `checkout`/`restore`.
    #[test]
    fn git_rm_and_git_mv_of_a_policy_file_are_writes() {
        with_home(|h| {
            let cfg = h.cfg.display().to_string();
            for command in [
                format!("git -C {cfg} rm settings.json"),
                format!("git -C {cfg} mv settings.json other.json"),
            ] {
                assert!(h.bash(&command).is_some(), "must be refused: {command}");
            }
            // The control: a read-only subcommand through the same `-C` stays allowed.
            assert!(h.bash(&format!("git -C {cfg} status")).is_none());
        });
    }

    /// Point 5, the control: reads through the same spellings stay allowed, so none of the above is
    /// bought by refusing more broadly.
    #[test]
    fn reads_through_a_variable_are_still_allowed() {
        with_home(|h| {
            for command in [
                "cat \"$HOME/.jack/settings.json\"",
                "grep hooks \"$JACK_CONFIG_DIR/settings.json\"",
                "ls ~/.jack/plugin",
                "head -20 ${HOME}/.jack/guards/g.sh",
            ] {
                assert!(h.bash(command).is_none(), "must be allowed: {command}");
            }
        });
    }

    /// Point 6: the LEAF is resolved when it exists. A `./s.json` that is a symlink onto the settings
    /// file is that file, so a write through the link is refused — for the shell and the three file
    /// tools alike. A leaf that does not exist keeps the lexical answer.
    #[test]
    fn a_symlink_leaf_that_lands_on_a_policy_file_is_refused() {
        with_home(|h| {
            let settings = h.cfg.join("settings.json");
            std::fs::write(&settings, "{}").unwrap();
            let link = h.cwd.join("s.json");
            std::os::unix::fs::symlink(&settings, &link).unwrap();
            for command in [
                "echo x > ./s.json",
                "sed -i s/a/b/ s.json",
                "tee s.json < y",
            ] {
                assert!(h.bash(command).is_some(), "must be refused: {command}");
            }
            // The three file-tool arms judge the same link.
            assert!(h.file(&link).is_some(), "Write/Edit ./s.json");
            // A MISSING leaf is still not followed into a hit by accident.
            let missing = h.cwd.join("not-there.json");
            assert!(h.file(&missing).is_none());
        });
    }

    /// Point 7: the `~` and `$HOME` spellings reach the file-tool judge expanded too, one row each
    /// for Write, Edit and NotebookEdit — they share [`refusal_for`], so the row proves the shared
    /// arm and the spellings, not three copies.
    #[test]
    fn the_file_tool_arms_expand_a_home_spelling() {
        with_home(|h| {
            for target in [
                "~/.jack/settings.json",
                "$HOME/.jack/settings.json",
                "${HOME}/.jack/settings.json",
                "$JACK_CONFIG_DIR/settings.json",
                "~/.jack/plugin/p/x.ipynb",
            ] {
                assert!(
                    h.file(Path::new(target)).is_some(),
                    "must be refused by the file tools: {target}"
                );
            }
            // …and an ordinary relative path is still fine.
            assert!(h.file(Path::new("src/main.rs")).is_none());
        });
    }

    /// Point 9: the two homes are the same home however they are spelled — a trailing slash, or a
    /// symlink standing for one of them — because the comparison is on the resolved key.
    #[test]
    fn the_homes_are_compared_by_resolved_key() {
        with_home(|h| {
            let cfg = &h.cfg;
            let cwd = &h.cwd;
            let settings = cfg.join("settings.json");
            std::fs::write(&settings, "{}").unwrap();
            // A trailing slash on the config home is that home.
            let slashed = format!("{}/", cfg.display());
            assert!(
                item_for(&settings, cwd, Some(Path::new(&slashed)), None).is_some(),
                "a trailing slash is the same home"
            );
            // A symlinked config home, written through the real path and the other way round.
            let dir = crate::scratch::ScratchDir::scratch("jack-929-home-link");
            let real = dir.join("real");
            let link = dir.join("link");
            std::fs::create_dir_all(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(
                item_for_path_under(&real, &link).is_some(),
                "known through the link, written through the real path"
            );
            assert!(
                item_for_path_under(&link, &real).is_some(),
                "known through the real path, written through the link"
            );
        });
    }

    fn item_for_path_under(
        config_home: &Path,
        home: &Path,
    ) -> Option<(PathBuf, &'static str, Depth)> {
        item_for(
            &config_home.join("settings.json"),
            cwd_here(),
            Some(home),
            None,
        )
    }

    fn cwd_here() -> &'static Path {
        Path::new("/w")
    }

    /// The refusal text the first comment asks for: the file is the operator's, no other spelling or
    /// program is acceptable, and the model should stop and tell the operator.
    #[test]
    fn the_message_says_the_file_is_the_operators_and_to_stop() {
        with_home(|h| {
            let message = h.bash("echo x > ~/.jack/settings.json").expect("a refusal");
            let lowered = message.to_lowercase();
            for phrase in [
                "operator",
                "no other spelling",
                "stop and tell the operator",
            ] {
                assert!(lowered.contains(phrase), "must say {phrase:?}: {message}");
            }
        });
    }

    /// The second comment's demand: a policy-path refusal followed by ANOTHER write attempt at the
    /// same file in the same turn is refused AS SUCH — the repeat is named in the text, so the model
    /// is told the first attempt already covered it.
    #[test]
    fn a_repeat_attempt_at_the_same_file_is_named_as_one() {
        with_home(|h| {
            let message = h.bash("echo x > ~/.jack/settings.json").expect("a refusal");
            assert!(
                message.contains("already refused") || message.contains("again"),
                "the repeat must be named: {message}"
            );
        });
    }
}
