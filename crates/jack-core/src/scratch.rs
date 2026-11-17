//! #604 stage 1 — the session scratch directory, and the `TMPDIR` enforcement that points tool
//! processes at it.
//!
//! Operator ruling (issue #604, note 32356): every tool process Jack starts — `Bash`, `Monitor`,
//! Python, an MCP server, a sub-agent — gets `TMPDIR`/`TMP` set to the session's own scratch
//! directory, `<temp root>/jack-<uid>/<project-slug>/<session>/`, so anything that reaches for the
//! temp directory lands there "without the model choosing it". Instruction-only was explicitly
//! rejected: this is enforced in code, the same shape as #515 (a judge decides, the code acts).
//!
//! ## Stage scope
//!
//! This module is the **stage-1** half only: the resolver and the flag. The move-and-diff step
//! (snapshot the scratch tree, diff it after the turn, let the Hunch judge decide what to keep,
//! `jack gc`, worktree cleanup, the `.jack/` relocation) is a later stage and is deliberately
//! absent here.
//!
//! ## The recursion this module is built to make impossible
//!
//! The temp root comes from `TMPDIR` (`std::env::temp_dir()`). With the enforcement on, `TMPDIR` is
//! then set to a directory INSIDE that root. A resolver that re-read the environment in order to
//! answer "what is the temp root?" would make its second call compute
//! `<scratch>/jack-<uid>/<slug>/<session>` — a scratch directory nested inside a scratch directory,
//! and the third call nest again.
//!
//! [`resolve`] therefore never reads the environment: the temp root is a **parameter**. The only
//! function that reads it is [`temp_root_from_process`], and the only place it is called is
//! [`start_session_from_process`], which reads it through [`start_session_with`] BEFORE the point at
//! which anything can mutate `TMPDIR`.
//! [`tests::the_temp_root_is_read_once_before_tmpdir_is_repointed`] pins that ordering with an
//! injected reader, so the property is tested rather than merely asserted in prose, and
//! [`ScratchDir`] carries the captured root so no downstream caller ever has to ask the environment
//! again.

use std::io;
use std::path::{Path, PathBuf};

/// The environment variable that switches the enforcement OFF (`JACK_SCRATCH_TMPDIR`, #604).
///
/// This mirrors `JACK_SANDBOX`'s shape in `jack-tools` (`Bash`'s command confinement, #428) — one
/// setting, read once at session start — with the polarity **inverted**: the operator ruled that
/// this behaviour is on, so unset means ON and only an explicit false-y value turns it off.
pub const TMPDIR_FLAG_ENV: &str = "JACK_SCRATCH_TMPDIR";

/// The child environment variables every tool process is given.
///
/// Both are set, not just one: `TMPDIR` is what `std` and most Unix software reads, and `TMP` is
/// what shell scripts and a good deal of native tooling reads. Setting one and not the other leaves
/// a documented hole.
pub const TMPDIR_VARS: [&str; 2] = ["TMPDIR", "TMP"];

/// The directory name a session id falls back to when the id is not valid.
const NO_SESSION: &str = "no-session";
/// The numeric segment used when the uid cannot be determined at all.
const UNKNOWN_UID: &str = "unknown";
/// The `0700` mode the scratch tree is created with on unix.
#[cfg(unix)]
const SCRATCH_MODE: u32 = 0o700;

/// Whether this session points its tool processes at the scratch directory (#604).
///
/// Two states only, the same shape as `Bash`'s `Confinement` in `jack-tools` (#428), because both
/// answer one question: does this session's code enforce this property, or not. There is no
/// "preferred but optional" middle state — instruction-only was ruled out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetTmpdir {
    /// `TMPDIR`/`TMP` are set on every tool process. **This is the default.**
    #[default]
    On,
    /// An explicit false-y `JACK_SCRATCH_TMPDIR` (`0`/`false`/`no`/`off`) turned it off.
    Off,
}

impl SetTmpdir {
    /// Whether the enforcement applies.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, SetTmpdir::On)
    }

    /// The setting's own truthiness rule, over any `JACK_SCRATCH_TMPDIR` value.
    ///
    /// **Inverted polarity from `JACK_SANDBOX`.** The operator ruled that the enforced behaviour is
    /// the default, so:
    ///
    /// - `0`, `false`, `no`, `off` (case-insensitive, trimmed) → [`SetTmpdir::Off`];
    /// - **unset, empty, and every other value → [`SetTmpdir::On`]**.
    ///
    /// Unset-means-on is the point: a setting a session had to opt into would reproduce the
    /// instruction-only failure the ruling rejected. An unrecognised value is treated as on for the
    /// same reason the enforced direction is the safe one here.
    ///
    /// Pure, so the rule is unit-testable without mutating — or racing on — the process environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "false" | "no" | "off") => SetTmpdir::Off,
            _ => SetTmpdir::On,
        }
    }

    /// Resolve the setting from the process environment (see [`TMPDIR_FLAG_ENV`]).
    ///
    /// Read ONCE at session start, for the reason `JACK_SANDBOX` is: a mid-session change must not
    /// rewrite what a turn actually runs under (#304's stability rule for session facts).
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_value(std::env::var(TMPDIR_FLAG_ENV).ok().as_deref())
    }
}

/// One session's scratch directory, together with the temp root it was resolved from.
///
/// Carrying the captured root is what makes the recursion unreachable downstream: a caller that
/// wants to resolve again — for a child process, for a later stage — has the ORIGINAL root at hand
/// and never needs to ask the environment, which by then names the scratch dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchDir {
    dir: PathBuf,
    temp_root: PathBuf,
}

impl ScratchDir {
    fn new(dir: PathBuf, temp_root: PathBuf) -> Self {
        Self { dir, temp_root }
    }

    /// The session's scratch directory: `<temp root>/jack-<uid>/<project-slug>/<session>/`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The temp root **as captured before** `TMPDIR` was repointed at [`Self::path`].
    #[must_use]
    pub fn temp_root(&self) -> &Path {
        &self.temp_root
    }

    /// The `(name, value)` pairs to set on a child process: `TMPDIR` and `TMP`, both [`Self::path`].
    #[must_use]
    pub fn env_pairs(&self) -> [(&'static str, std::ffi::OsString); 2] {
        let value = self.dir.clone().into_os_string();
        [("TMPDIR", value.clone()), ("TMP", value)]
    }
}

/// The session scratch directory for one `(temp root, uid, project, session)` — **pure**.
///
/// Layout, from the operator's ruling:
///
/// ```text
/// <temp root>/jack-<uid>/<project-slug>/<session>/
/// ```
///
/// - the project slug is the session store's own rule
///   ([`session::project_slug`](crate::session::project_slug)), so the scratch tree names a project
///   exactly the way `<config-home>/projects/` does: every `/` becomes `-`. It is used **verbatim**
///   and deliberately not truncated — a truncated slug could make two deep projects share one
///   scratch directory. It already cannot escape: an absolute cwd has no separator left after the
///   substitution;
/// - the session id is [`session::is_valid_session_id`](crate::session::is_valid_session_id)
///   shaped; an id that is not valid (a test, an embedder, a headless probe) is reduced to a single
///   safe segment rather than producing a path with a separator in it. The session is never refused
///   over this: a scratch dir under a fallback name beats a session that will not start;
/// - the uid falls back to [`UNKNOWN_UID`] when it cannot be determined (see [`current_uid`]).
///
/// **This function does not read the environment, on purpose** — see the module docs. `temp_root` is
/// a parameter so that a second call cannot observe the `TMPDIR` that the first call's caller set.
#[must_use]
pub fn resolve(temp_root: &Path, uid: &str, project_cwd: &Path, session: &str) -> PathBuf {
    let uid = safe_segment(uid, UNKNOWN_UID);
    let project = safe_project_segment(project_cwd);
    let session = if crate::session::is_valid_session_id(session) {
        session.to_string()
    } else {
        safe_segment(session, NO_SESSION)
    };
    temp_root
        .join(format!("jack-{uid}"))
        .join(project)
        .join(session)
}

/// Create `dir` with mode `0700` on unix, on demand.
///
/// The leaf is the session's own tree. The per-uid root one level up
/// (`<temp root>/jack-<uid>`) is set `0700` as well, because otherwise the shared temp directory
/// would expose every session's project names to any local reader.
///
/// # Errors
///
/// [`io::Error`] when the tree cannot be created or the leaf's mode cannot be applied. A path whose
/// slug is too long for the filesystem surfaces here as `ENAMETOOLONG` rather than being silently
/// truncated into a different project's directory.
pub fn create(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(SCRATCH_MODE))?;
        // `<root>/jack-<uid>/<slug>/<session>` — the per-uid root is two levels up.
        if let Some(uid_root) = dir.parent().and_then(Path::parent) {
            // Best effort: a root this process does not own is not a reason to fail a session, and
            // the leaf above is the directory that actually holds the content.
            let _ =
                std::fs::set_permissions(uid_root, std::fs::Permissions::from_mode(SCRATCH_MODE));
        }
    }
    Ok(())
}

/// The current process's effective uid as a decimal string, or a stable non-secret substitute.
///
/// **No dependency is added for this.** `/proc/self/status` carries `Uid:` on Linux; elsewhere the
/// uid comes from the metadata of a file this process just created in `temp_root`, via
/// `std::os::unix::fs::MetadataExt`. Both are std-only — the brief's constraint, and the reason
/// `libc`/`nix` are not used here even though `libc` is already in this crate's graph.
///
/// When neither works the answer is [`UNKNOWN_UID`]: a deliberately stable, non-secret segment that
/// groups every unidentifiable process under one directory, instead of failing the session or
/// leaking something like the hostname or a username into a shared temp path.
///
/// `temp_root` is used only for the non-Linux probe file, so this function reads no environment
/// either; the caller has already captured the root.
#[must_use]
pub fn current_uid(temp_root: &Path) -> String {
    if let Some(uid) = uid_from_proc_status() {
        return uid;
    }
    if let Some(uid) = uid_from_probe_file(temp_root) {
        return uid;
    }
    UNKNOWN_UID.to_string()
}

/// Read the **effective** uid from `/proc/self/status` (`Uid: real effective saved fs`).
fn uid_from_proc_status() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("Uid:") else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let real = fields.next();
        // The EFFECTIVE id is the second field and it is the one that owns the files this process
        // creates, which is what the scratch tree's mode has to match.
        let effective = fields.next();
        return effective.or(real).map(str::to_string);
    }
    None
}

/// Read the uid from a probe file this process creates and removes under `temp_root`.
///
/// Used where `/proc` is unavailable (macOS and other Unix builds). The file is removed before
/// returning and its name is process-unique, so two Jack processes cannot collide on it. A failure
/// at any step is `None`, and the caller falls back rather than failing the session.
#[cfg(unix)]
fn uid_from_probe_file(temp_root: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let path = temp_root.join(format!("jack-uid-probe-{}", std::process::id()));
    let created = std::fs::File::create(&path).is_ok();
    let uid = if created {
        std::fs::metadata(&path).ok().map(|m| m.uid().to_string())
    } else {
        None
    };
    let _ = std::fs::remove_file(&path);
    uid
}

/// No probe file off unix; [`UNKNOWN_UID`] answers instead.
#[cfg(not(unix))]
fn uid_from_probe_file(_temp_root: &Path) -> Option<String> {
    None
}

/// The project slug for `cwd`, or a literal fallback for a cwd that slugs to nothing usable.
///
/// The real slug comes from [`crate::session::project_slug`] so the scratch tree and the session
/// store can never disagree about a project's name. It is not run through [`safe_segment`]: the
/// substitution that produces it already leaves no separator, and filtering it further would let two
/// distinct paths collapse onto one name.
fn safe_project_segment(cwd: &Path) -> String {
    let slug = crate::session::project_slug(cwd);
    if slug.is_empty() || slug == "." || slug == ".." {
        "project".to_string()
    } else {
        slug
    }
}

/// Keep `raw` usable as ONE path segment: ASCII alphanumeric plus `.`, `_`, `-`; never empty and
/// never containing `..`.
///
/// The uid and the session id are the callers. Both are expected to be well-formed, so this is a
/// guard rather than a transformation: an ordinary uid (`1000`) and an ordinary session id (a
/// 36-character uuid) pass through byte-for-byte.
fn safe_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    // `..` would escape the parent and `.` would name the parent itself: neither is a directory
    // this code is willing to create or to point `TMPDIR` at. A `..` ANYWHERE in the segment is
    // refused for that same reason, not only a segment that IS `..`: dropping the separators out
    // of `../../etc` leaves `....etc`, which is not a traversal on disk but still reads as one in
    // every path, log line and `..` check downstream.
    if cleaned.is_empty() || cleaned == "." || cleaned.contains("..") {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// The temp root **as the process environment says it right now**: the session-start read.
///
/// Call this exactly once, before anything can set `TMPDIR` to the scratch directory. It is the only
/// function in this module that reads the environment for the root, and
/// [`start_session_from_process`] is its only caller — which is what keeps the recursion
/// unreachable.
#[must_use]
pub fn temp_root_from_process() -> PathBuf {
    std::env::temp_dir()
}

/// Point **this process's** `TMPDIR`/`TMP` at `dir`.
///
/// This is the one place the process environment is mutated, and it is called only from
/// [`start_session_with`] via [`start_session_from_process`], once, at session start.
///
/// Setting the PARENT rather than only each child is deliberate: a sub-agent and a Python helper
/// inherit the Lead's environment, so one mutation covers every inheritor — including ones this
/// stage's explicit spawn plumbing does not reach. The children that ARE spawned explicitly
/// (`Bash`, `Monitor`, MCP servers) are still given the variable on their own `Command` as well, so
/// they honour the resolved scratch dir even from a caller that embeds this crate and never calls
/// this function.
pub fn set_process_env(dir: &Path) {
    for var in TMPDIR_VARS {
        std::env::set_var(var, dir);
    }
}

/// Resolve this session's scratch directory, create it, and — when the setting is on — repoint the
/// process environment at it, with the temp root and the uid supplied by injected readers.
///
/// The generic readers are not ceremony: they are what let
/// [`tests::the_temp_root_is_read_once_before_tmpdir_is_repointed`] assert the ORDER below without
/// mutating the real process environment.
///
/// **Order is load-bearing.** `read_root()` runs first and `read_uid()` runs against that captured
/// root, both before `mutate` is called — so nothing the resolver sees can already be `TMPDIR`. It
/// also means the non-Linux uid probe file is created under the temp root, not inside the scratch
/// directory. Inverting those statements is the one edit that reintroduces the nesting bug the
/// module docs describe, and the test above is what fails if it happens.
///
/// `mutate` is called only when the setting is on, i.e. only when there is something to enforce.
///
/// # Errors
///
/// [`io::Error`] when the scratch directory cannot be created. The caller decides whether that fails
/// the session; it is not fatal here, because the enforcement is a containment measure and a session
/// that cannot create its scratch tree should still be able to run.
pub fn start_session_with<R, U, M>(
    read_root: R,
    read_uid: U,
    mutate: M,
    setting: SetTmpdir,
    project_cwd: &Path,
    session: &str,
) -> io::Result<ScratchDir>
where
    R: FnOnce() -> PathBuf,
    U: FnOnce(&Path) -> String,
    M: FnOnce(&Path),
{
    // ORDER IS LOAD-BEARING (#604): the root is captured FIRST, before `mutate` can point `TMPDIR`
    // at the scratch dir that `resolve` derives from it.
    let temp_root = read_root();
    let uid = read_uid(&temp_root);
    let dir = resolve(&temp_root, &uid, project_cwd, session);
    if setting.is_on() {
        create(&dir)?;
        mutate(&dir);
    }
    Ok(ScratchDir::new(dir, temp_root))
}

/// The session-start entry point: capture the root, resolve, create, and repoint this process.
///
/// This is the function a live session calls once. Everything it needs is read from the process
/// environment at the moment it runs, in the one order that cannot nest.
///
/// # Errors
///
/// [`io::Error`] when the scratch directory cannot be created (see [`create`]).
pub fn start_session_from_process(project_cwd: &Path, session: &str) -> io::Result<ScratchDir> {
    let setting = SetTmpdir::from_process();
    let scratch = start_session_with(
        || CAPTURED_ROOT.get_or_init(temp_root_from_process).clone(),
        current_uid,
        set_process_env,
        setting,
        project_cwd,
        session,
    )?;
    // Publish the resolved dir for the tool-context builders. Only when the setting is on: with it
    // off nothing was created or exported, and `session_scratch()` must stay `None` so every spawn
    // site keeps the inherited environment it had before #604.
    // A second session in one process keeps the first value: the root was captured once, so a
    // second scratch dir would be derived from the first one's parent and could not be told apart
    // from a nesting bug. One process, one session, one scratch dir. Not an error — an embedder
    // that starts two may simply keep the first.
    let _ = CURRENT.set(if setting.is_on() {
        Some(scratch.path().to_path_buf())
    } else {
        None
    });
    Ok(scratch)
}

/// The temp root, captured **once per process** (#604).
///
/// This is what makes the no-recursion property *structural* rather than a property of how callers
/// happen to be ordered. The first [`start_session_from_process`] captures the environment's root
/// before [`set_process_env`] can repoint `TMPDIR`; every later call in the same process reuses the
/// captured value instead of asking the environment again — at which point it would name the
/// scratch dir itself, and resolving from it would nest `…/<session>/<session>`. Because the guard
/// is a static and not a comment, a second caller (a resumed session, a test, a future entry point)
/// cannot reintroduce the bug by calling in the "wrong" order.
static CAPTURED_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The scratch directory **this process** resolved at session start, if enforcement was on.
///
/// This is how every tool context gets its `scratch_tmpdir` without threading the path through a
/// dozen runner constructors: the value is a per-process session fact, written once
/// by [`start_session_from_process`] and read by the runners that build a tool context. It agrees
/// with the mutated parent environment **by construction** — both are set from the same `dir` in
/// the same call — and, crucially, it is *not* a second resolution: a sub-agent reads the lead's
/// value, so a child cannot derive a path under a different session id.
///
/// `None` when no session resolved one (a unit test, an embedder) or when the flag was off, which
/// keeps every pre-#604 context byte-identical.
pub fn session_scratch() -> Option<PathBuf> {
    CURRENT.get().cloned().flatten()
}

/// The cell [`session_scratch`] reads.
static CURRENT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

#[cfg(test)]
mod tests {
    use super::*;

    /// A canonical v4 session id, so the literal path assertions are readable.
    const SESSION: &str = "87654321-4321-4321-8321-210987654321";

    /// A temp tree unique to this test process, created for one test.
    ///
    /// Reading `std::env::temp_dir()` here is safe even though the production code must not: **no
    /// test in this module calls [`set_process_env`]** — every test drives the mutation through an
    /// injected closure — so the environment these tests read never changes under them.
    fn scratch_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("jack-604-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("the test's temp root");
        root
    }

    // ---- the flag's truthiness rule (pure; no process env is touched) ----

    /// The whole point of the ruling: no explicit value means the enforcement IS on.
    #[test]
    fn the_flag_defaults_on_when_unset() {
        assert_eq!(SetTmpdir::from_value(None), SetTmpdir::On);
        assert!(SetTmpdir::from_value(None).is_on());
        assert_eq!(SetTmpdir::default(), SetTmpdir::On);
    }

    /// Each false-y spelling turns it off, case-insensitively and whitespace-trimmed.
    #[test]
    fn each_false_y_spelling_turns_the_flag_off() {
        for value in ["0", "false", "no", "off"] {
            assert_eq!(
                SetTmpdir::from_value(Some(value)),
                SetTmpdir::Off,
                "`{value}` must turn the enforcement off"
            );
            assert_eq!(
                SetTmpdir::from_value(Some(&value.to_ascii_uppercase())),
                SetTmpdir::Off,
                "`{value}` must be case-insensitive"
            );
            assert_eq!(
                SetTmpdir::from_value(Some(&format!("  {value}  "))),
                SetTmpdir::Off,
                "`{value}` must be trimmed"
            );
        }
    }

    /// The true-y spellings and an empty value all leave it ON — including the value `JACK_SANDBOX`
    /// would accept, because here the default is already the enforced state.
    #[test]
    fn each_true_y_spelling_leaves_the_flag_on() {
        for value in ["1", "true", "yes", "on", ""] {
            assert_eq!(
                SetTmpdir::from_value(Some(value)),
                SetTmpdir::On,
                "`{value}` must leave the enforcement on"
            );
        }
    }

    /// An unrecognised value is NOT a way to turn the enforcement off: the safe direction here is the
    /// enforced one.
    #[test]
    fn an_unrecognised_value_leaves_the_flag_on() {
        for value in ["maybe", "enabled", "2", "-1", "  "] {
            assert_eq!(
                SetTmpdir::from_value(Some(value)),
                SetTmpdir::On,
                "`{value}` must not disable the enforcement"
            );
        }
    }

    // ---- the path shape ----

    /// The literal segments of the ruling's layout, with the project slug transformation applied.
    #[test]
    fn the_scratch_path_has_the_ruled_shape_and_a_slugged_project() {
        let root = Path::new("/tmp/jack-604");
        let cwd = Path::new("/work/alpha/beta");
        let dir = resolve(root, "1000", cwd, SESSION);
        assert_eq!(
            dir,
            Path::new("/tmp/jack-604/jack-1000/-work-alpha-beta").join(SESSION),
            "layout must be <root>/jack-<uid>/<project-slug>/<session>"
        );
        // The slug is the session store's own rule, applied rather than restated here.
        assert_eq!(
            dir.components()
                .rev()
                .nth(1)
                .map(|c| c.as_os_str().to_owned()),
            Some(std::ffi::OsString::from(crate::session::project_slug(cwd))),
            "the project segment must be `session::project_slug`'s output"
        );
        // Every segment of the ruling is present, literally.
        assert!(dir.starts_with(Path::new("/tmp/jack-604/jack-1000")));
        assert!(dir.ends_with(SESSION));
        // Four segments under the root: uid root, slug, session.
        assert_eq!(
            dir.strip_prefix(root)
                .expect("under the root")
                .components()
                .count(),
            3,
            "exactly <uid-root>/<slug>/<session>, never a nested scratch dir"
        );
    }

    /// Neither the uid nor the session id is trusted to be a single safe segment: a separator, a
    /// `..`, or an empty value must not move the directory out of the tree.
    #[test]
    fn hostile_uid_and_session_values_stay_inside_the_tree() {
        let root = Path::new("/tmp/jack-604");
        let dir = resolve(root, "../../etc", Path::new("/work/alpha"), "../../escape");
        assert!(
            dir.starts_with(root),
            "a hostile segment escaped the temp root: {}",
            dir.display()
        );
        assert!(!dir.to_string_lossy().contains(".."), "{}", dir.display());
        // An empty uid falls back rather than producing `jack-`.
        assert!(
            resolve(root, "", Path::new("/work"), SESSION).starts_with(root.join("jack-unknown"))
        );
        // An invalid session id falls back rather than producing a separator.
        assert_eq!(
            resolve(root, "1000", Path::new("/work"), ""),
            root.join("jack-1000").join("-work").join(NO_SESSION)
        );
    }

    // ---- the no-recursion property ----

    /// Resolving twice from the CAPTURED root yields the same path, every time — and the nested
    /// shape a lazy resolver would produce is asserted to be real, so the equality above is the
    /// assertion that fails if [`resolve`] ever grows an environment read.
    #[test]
    fn re_resolving_from_the_captured_root_never_nests() {
        let root = Path::new("/tmp/jack-604-capture");
        let cwd = Path::new("/work/proj");
        let first = resolve(root, "1000", cwd, SESSION);
        // The enforcement has now pointed TMPDIR at `first`. This is what a LAZY resolver reading
        // `std::env::temp_dir()` on its next call would compute.
        let would_nest = resolve(&first, "1000", cwd, SESSION);
        assert_ne!(would_nest, first, "the nesting shape must be real");
        assert!(
            would_nest.starts_with(&first),
            "the nesting shape must nest"
        );
        // A resolver given the captured root cannot produce that, however many times it runs.
        let second = resolve(root, "1000", cwd, SESSION);
        assert_eq!(first, second, "re-resolving must be byte-identical");
        let third = resolve(root, "1000", cwd, SESSION);
        assert_eq!(first, third, "and stable across every later call");
    }

    /// The ordering that makes the recursion unreachable: the temp root is read EXACTLY ONCE and
    /// strictly before the mutation that repoints `TMPDIR` at the scratch directory.
    ///
    /// The readers are injected and record their calls; the mutator records what it was handed. A
    /// resolver that re-read the root after the mutation would produce twice as many segments here,
    /// and `calls` would be greater than one.
    #[test]
    fn the_temp_root_is_read_once_before_tmpdir_is_repointed() {
        let root = scratch_root("order");
        let cwd = Path::new("/work/proj");
        let calls = std::cell::Cell::new(0u32);
        let mutated = std::cell::Cell::new(false);
        let expected = resolve(&root, "1000", cwd, SESSION);

        let scratch = start_session_with(
            || {
                calls.set(calls.get() + 1);
                root.clone()
            },
            |_root| "1000".to_string(),
            |dir| {
                // This is where `set_process_env` runs. Anything read from the environment AFTER
                // this point would see `TMPDIR` = the scratch dir.
                assert_eq!(dir, expected, "the mutator is handed the resolved dir");
                mutated.set(true);
            },
            SetTmpdir::On,
            cwd,
            SESSION,
        )
        .expect("the scratch dir is created under a real temp root");

        assert_eq!(calls.get(), 1, "the temp root must be read exactly once");
        assert!(mutated.get(), "the enforcement must have run");
        assert_eq!(
            scratch.temp_root(),
            root,
            "the CAPTURED root is the pre-mutation one"
        );
        assert_eq!(
            scratch.path(),
            expected,
            "no nesting: four segments, not eight"
        );
        assert!(scratch.path().starts_with(&root));
        // The dir really exists, with the ruling's leaf name.
        assert!(
            scratch.path().is_dir(),
            "the scratch dir must be created on demand"
        );
        // Both child variables are set, to the same directory.
        // Read by index rather than via `[T; N]::map`, which takes `self` by value and so made the
        // loop below a use-after-move (E0382, caught by CI's clippy).
        let pairs = scratch.env_pairs();
        assert_eq!(pairs[0].0, "TMPDIR");
        assert_eq!(pairs[1].0, "TMP");
        for (_, value) in &pairs {
            assert_eq!(Path::new(value), scratch.path());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With the flag explicitly off, the directory is not created and nothing is mutated — the
    /// escape hatch is complete, not a no-op on one of the two paths.
    #[test]
    fn the_flag_off_creates_nothing_and_mutates_nothing() {
        let root = scratch_root("off");
        let mutated = std::cell::Cell::new(false);
        let scratch = start_session_with(
            || root.clone(),
            |_root| "1000".to_string(),
            |_| mutated.set(true),
            SetTmpdir::Off,
            Path::new("/work/proj"),
            SESSION,
        )
        .expect("resolving with the flag off cannot fail");
        assert!(
            !mutated.get(),
            "the flag off must not touch the environment"
        );
        assert!(
            !scratch.path().is_dir(),
            "the flag off must not create a scratch dir"
        );
        // The PATH is still resolved and reported, so a caller can name where it would have been.
        assert_eq!(
            scratch.path(),
            resolve(&root, "1000", Path::new("/work/proj"), SESSION)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- the uid ----

    /// The uid is a decimal string, and the documented fallback is the only non-numeric answer. Both
    /// properties matter: the segment must be usable in a path, and it must never be empty.
    #[test]
    fn the_uid_is_a_stable_non_secret_segment() {
        let root = scratch_root("uid");
        let uid = current_uid(&root);
        assert!(!uid.is_empty(), "the uid must never be empty");
        assert!(
            uid == UNKNOWN_UID || uid.chars().all(|c| c.is_ascii_digit()),
            "the uid must be decimal or the documented fallback, got `{uid}`"
        );
        assert_eq!(
            current_uid(&root),
            uid,
            "the uid must be stable across calls"
        );
        // The probe file is cleaned up whatever happened.
        assert!(!root
            .join(format!("jack-uid-probe-{}", std::process::id()))
            .exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- the on-demand creation and its mode ----

    /// `create` makes the whole tree and applies the ruling's `0700` to the session leaf.
    #[test]
    fn create_makes_the_tree_with_the_ruled_mode() {
        let root = scratch_root("mode");
        let dir = resolve(&root, "1000", Path::new("/work/proj"), SESSION);
        create(&dir).expect("the tree is created on demand");
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir)
                .expect("the leaf's metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "the session leaf must be 0700");
            // The per-uid root is closed too, so project names are not exposed to other users.
            let uid_root = dir.parent().and_then(Path::parent).expect("the uid root");
            let uid_mode = std::fs::metadata(uid_root)
                .expect("the uid root's metadata")
                .permissions()
                .mode();
            assert_eq!(uid_mode & 0o777, 0o700, "the per-uid root must be 0700");
        }
        // Calling it twice is not an error: "on demand" means every caller may ask.
        create(&dir).expect("creating an existing tree is not an error");
        let _ = std::fs::remove_dir_all(&root);
    }
}
