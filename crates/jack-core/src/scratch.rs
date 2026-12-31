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
//! This module carries the **stage-1** half — the resolver and the flag — and the **session-end
//! removal** of that same directory ([`discard`], [`end_session`], [`SessionScratchGuard`]).
//!
//! The move-and-diff step (snapshot the scratch tree, diff it after the turn, let the Hunch judge
//! decide what to keep, `jack gc`, worktree cleanup, the `.jack/` relocation) is a later stage and
//! is deliberately absent here.
//!
//! ## Removal at session end
//!
//! The directory is created at session start and removed at session end, by the session's **own**
//! id — see [`discard`] for what "own" is enforced to mean. The two live drivers (`turn.rs`'s `-p`
//! path and the interactive host in `jack-cli`) both call [`end_session`] on every return path they
//! control, so:
//!
//! - the normal end of the turn loop,
//! - the interactive host's quit, and
//! - an early error return (a failed launch, a provider that cannot resolve, a fatal input event)
//!
//! all leave the tree gone. A failure to remove is a **warning on stderr and nothing else**: this
//! is a housekeeping step, and it must never turn a session that succeeded into one that failed.
//! [`discard`] is idempotent, so a cleanup that runs twice is not an error and a directory that was
//! already removed is success.
//!
//! **A hard kill is NOT covered, and this module does not pretend otherwise.** `SIGKILL` (or the
//! kernel's `OOM` killer) ends the process with no handler and no destructor, so nothing in this
//! process can run — the session leaf stays on disk. The same is true of a driver's own
//! `std::process::exit` backstops, which deliberately skip destructors (`turn.rs`, the #329 stop
//! path), and of a power loss.
//!
//! The ruled backstop for those residuals is `jack gc`, the sweep that must exist for the general
//! case anyway (a crash, a `SIGKILL`, a machine that lost power). **That sweep is not in this tree
//! yet** — it is a later stage of #604, and `jack worktree-gc` (#550) is a different command that
//! sweeps worktrees, not temp trees. So the honest statement of this stage is: every path this
//! process can run leaves the tree gone, and a hard kill can leave a leaf on disk until `jack gc`
//! lands. Nothing here claims the directory is always removed.
//!
//! Every signal the process *does* handle runs the guard, and every ordinary return runs it too;
//! the dir is removed on all of those, and is not guaranteed on the ones no in-process code can
//! reach.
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

/// The file, inside a session leaf, recording which session owns it (#777).
///
/// The leaf is an 8-character hash, so the session id is no longer readable off the path. `gc` reads
/// this file (and falls back to the leaf name for trees written before #777).
pub const OWNER_FILE: &str = "owner";

/// The file, beside a managed node's record, naming the process that watches it (#923).
///
/// A managed node outlives the Jack that started it, and the only thing that ends it when nobody
/// comes back is a watcher. A watcher is spawned by a START, so a node whose watcher died had none
/// at all until the next start — a session that merely ATTACHED never replaced it. This record is
/// what lets such an attach see the gap: same fields, same read-back and the same identity rule as
/// [`OWNER_FILE`], beside the node record rather than in a session leaf.
pub const WATCHER_FILE: &str = "watcher";

/// The `s` segment the shortened layout hangs every session leaf under.
const SESSIONS_SEGMENT: &str = "s";

/// `sun_path` is 108 bytes including the NUL on Linux, so a path must stay under this (#777).
const SUN_PATH_MAX: usize = 108;

/// What a leaf must still fit AFTER the scratch path: a socket file inside it, plus margin (#777).
///
/// Chrome's `ProcessSingleton` names its socket with a uuid, so the reservation is the 37-character
/// name plus room. A path that leaves less than this is not usable by the tools this exists for.
const SOCKET_RESERVE: usize = 40;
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
    let leaf = leaf_name(project_cwd, session);
    // #777: the short layout. A project slug is arbitrarily long (a deep worktree path is common)
    // and a uuid adds 36 more, which pushed any socket a tool opened under TMPDIR past `sun_path`
    // — Chrome's ProcessSingleton, tmux, an ssh ControlPath. The leaf is a hash of exactly the pair
    // that used to be spelled out, so two sessions still never collide.
    let mut dir = temp_root
        .join(format!("jack-{uid}"))
        .join(SESSIONS_SEGMENT)
        .join(&leaf);
    if dir.as_os_str().len() + SOCKET_RESERVE < SUN_PATH_MAX {
        return dir;
    }
    // The temp root itself is long (a `TMPDIR` under a deep home). Fall back to the shortest root
    // there is, and only then to dropping the uid segment, rather than handing back a path that
    // cannot hold a socket. The session keeps its own hash leaf either way.
    crate::diag::emit(&format!(
        "warning: #777: scratch path {} is too long for a unix socket; shortening it",
        dir.display()
    ));
    // The fallback leaf carries a token for the root it replaced. Without one, two sessions under
    // DIFFERENT long roots (a test tree, a second workspace) would hash to the same `/tmp` leaf and
    // share — then delete — one directory.
    let leaf = format!("{}{leaf}", root_token(temp_root));
    dir = Path::new("/tmp")
        .join(format!("jack-{uid}"))
        .join(SESSIONS_SEGMENT)
        .join(&leaf);
    if dir.as_os_str().len() + SOCKET_RESERVE < SUN_PATH_MAX {
        return dir;
    }
    Path::new("/tmp").join(format!("j{uid}")).join(&leaf)
}

/// A 4-hex token naming a temp root, for the shortened fallback's leaf.
///
/// Only ever used by the fallback: it is what keeps two long-but-different roots from colliding in
/// `/tmp` once their own segment is gone. Four characters is 16 bits, and the leaf beside it is
/// already 32 more.
fn root_token(temp_root: &Path) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in temp_root.as_os_str().as_encoded_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", hash & 0xffff)
}

/// The 8-character leaf name for one `(project, session)` pair — the short layout's only variable.
///
/// FNV-1a over `<slug>\0<session>`, the same construction `companion_steer` uses for a call
/// signature: stable across runs and rebuilds, unlike `DefaultHasher`, whose seed is unspecified.
/// Eight hex characters give 32 bits, which is far more than the handful of live sessions on one
/// machine. The session id is still validated first, so an invalid one is hashed in its fallback
/// spelling (and [`OWNER_FILE`] records it, for `gc`).
fn leaf_name(project_cwd: &Path, session: &str) -> String {
    let project = safe_project_segment(project_cwd);
    let session = if crate::session::is_valid_session_id(session) {
        session.to_string()
    } else {
        safe_segment(session, NO_SESSION)
    };
    let mut hash: u32 = 0x811c_9dc5;
    for byte in project
        .as_bytes()
        .iter()
        .chain(b"\0")
        .chain(session.as_bytes())
    {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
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

/// The fields of an [`OWNER_FILE`] record, as `gc` reads them back.
///
/// #945: the record names the **process** beside the session. A registry can only speak for its own
/// configuration home, so a start from a second home saw every other session as dead and deleted
/// their `TMPDIR` — measured at 18 of 20 sessions on one machine, where `mktemp` then failed. The
/// pid and its start time are the evidence that survives a foreign or absent registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Owner {
    /// The owning session id, or the literal `no-session`.
    pub session: String,
    /// The process that resolved this directory, when the record was written after #945.
    pub pid: Option<u32>,
    /// That process's start time in clock ticks, so a reused pid is not mistaken for the original.
    pub started: Option<u64>,
    /// #945 review 2: the pid namespace the number was written IN (`/proc/self/ns/pid`).
    ///
    /// A pid is only a proof inside its own namespace. A Jack in a container sharing `/tmp` writes a
    /// number that, read from the host, names an entirely different process — so an agreeing
    /// namespace is a precondition for believing the pid at all.
    pub ns: Option<String>,
}

impl Owner {
    /// Read a record. A record written before #945 is the bare session id, so a missing field is an
    /// OLD record rather than an error — `gc` treats those more cautiously, never less.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut owner = Self::default();
        for (index, line) in raw.lines().map(str::trim).enumerate() {
            if index == 0 && !line.contains('=') {
                owner.session = line.to_string();
            } else if let Some(value) = line.strip_prefix("pid=") {
                owner.pid = value.trim().parse().ok();
            } else if let Some(value) = line.strip_prefix("start=") {
                owner.started = value.trim().parse().ok();
            } else if let Some(value) = line.strip_prefix("ns=") {
                owner.ns = Some(value.trim().to_string());
            }
        }
        owner
    }

    /// #945 review 2: was this record written in the pid namespace we are reading it from?
    ///
    /// Only then does the pid mean anything here. An unreadable namespace either side is `false`
    /// (unproven), which spares the folder — the cautious answer, and the same shape the pid gets
    /// when `/proc` will not answer.
    #[must_use]
    pub fn namespace_agrees(&self) -> bool {
        let Some(written) = self.ns.as_deref() else {
            return false;
        };
        current_namespace().is_some_and(|ours| ours == written)
    }

    /// The probing form of [`Self::process_is_the_owner`]: that same process, **read from here**.
    ///
    /// #923: identity and namespace are two halves of one question, and a caller that asks only the
    /// first half can be answered by a stranger in another namespace. Use this where the record is
    /// read by a process that did not write it.
    #[must_use]
    pub fn process_is_that_process(&self) -> bool {
        self.process_is_the_owner() && self.namespace_agrees()
    }

    /// Whether the process this record names is still that same process.
    ///
    /// A pid alone is not enough: pids are reused, and the record outlives a reboot. Both halves
    /// must match, so a live stranger holding the number proves nothing.
    #[must_use]
    pub fn process_is_the_owner(&self) -> bool {
        let Some(pid) = self.pid else { return false };
        match self.started {
            Some(started) => process_start_time(pid) == Some(started),
            // A pid with no start time is a half-written record; it still outranks the registry,
            // because a foreign registry said nothing at all.
            None => Path::new(&format!("/proc/{pid}")).exists(),
        }
    }
}

/// This process's id and start time — the pair written to the owner record.
///
/// Start time is field 22 of `/proc/<pid>/stat`. The `comm` field is parenthesised and may contain
/// spaces and brackets, so the split starts after its LAST `)` rather than at a fixed offset.
#[must_use]
pub fn process_identity() -> Option<(u32, u64)> {
    let pid = std::process::id();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.get(stat.rfind(')')? + 1..)?;
    // Field 3 (state) follows the comm, so field 22 is 19 fields further on.
    let started = after_comm.split_whitespace().nth(19)?.parse().ok()?;
    Some((pid, started))
}

/// One process's start time, or `None` when it does not exist or cannot be read.
#[must_use]
pub fn process_start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.get(stat.rfind(')')? + 1..)?;
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

/// #945 review 2: this process's pid namespace, as the kernel names it.
///
/// `/proc/self/ns/pid` is a symlink like `pid:[4026531836]`, and the number is the namespace's
/// inode: equal inodes mean one namespace, so a pid written here can be read here.
#[must_use]
pub fn current_namespace() -> Option<String> {
    std::fs::read_link("/proc/self/ns/pid")
        .ok()
        .map(|target| target.to_string_lossy().into_owned())
}

/// Write the record naming this session and the process that holds its scratch directory.
///
/// Best effort throughout: the directory itself is what a session needs, and a record that cannot be
/// written costs only the extra evidence in `gc`'s hands.
pub fn write_owner(dir: &Path, session: &str) {
    let mut body = format!("{}\n", safe_segment(session, NO_SESSION));
    if let Some((pid, started)) = process_identity() {
        body.push_str(&format!("pid={pid}\nstart={started}\n"));
    }
    // #945 review 2: the namespace the pid belongs to. Written last so a record whose namespace
    // cannot be read still carries the session and the pid, and reads as unproven rather than dead.
    if let Some(ns) = current_namespace() {
        body.push_str(&format!("ns={ns}\n"));
    }
    let _ = std::fs::write(dir.join(OWNER_FILE), body);
}

/// Write the [`WATCHER_FILE`] record naming `pid` as the watcher of `dir`'s node (#923).
///
/// The same fields, the same best-effort rule and the same reasoning as [`write_owner`]: a record
/// that cannot be written costs the next attacher only the evidence that a watcher lives, and it
/// then starts one, which is the safe direction. `pid` is passed rather than taken from
/// [`process_identity`] because the spawner writes this the moment the watcher is forked — from
/// there the watcher's own pid is the child handle's, and its start time is read the same way.
/// The session field carries a marker rather than a session id: a watcher belongs to no session,
/// and `gc` must not read it as one.
pub fn write_watcher(dir: &Path, pid: u32) {
    let mut body = String::from("sage-watch\n");
    body.push_str(&format!("pid={pid}\n"));
    if let Some(started) = process_start_time(pid) {
        body.push_str(&format!("start={started}\n"));
    }
    if let Some(ns) = current_namespace() {
        body.push_str(&format!("ns={ns}\n"));
    }
    // #959 review: written to a temporary and renamed, because an attach may read this the moment
    // it appears — a half-written record would read as a watcher with no pid, so a second one
    // would be started. The rename is the atomicity; the temporary is this process's own name so
    // two writers never share it.
    let temporary = dir.join(format!("{WATCHER_FILE}.{pid}.tmp"));
    if std::fs::write(&temporary, body).is_ok() {
        let _ = std::fs::rename(&temporary, dir.join(WATCHER_FILE));
    }
}

/// Clear the [`WATCHER_FILE`] record, but only while it still names `pid` (#959 review).
///
/// Removing whatever record is there loses a NEWER watcher's: after a node restart the new watcher
/// has written its record, and the old one leaving then deletes it, so the next attach finds none
/// and starts a second. Only the writer clears its own.
pub fn clear_watcher(dir: &Path, pid: u32) {
    let names_this_process = read_watcher(dir).is_some_and(|record| record.pid == Some(pid));
    if names_this_process {
        let _ = std::fs::remove_file(dir.join(WATCHER_FILE));
    }
}

/// Does the watcher this record names still live, **as itself, here** (#923)?
///
/// Three questions, and all three are needed:
///
/// * the pid exists with the recorded start time ([`Owner::process_is_owner`]'s rule);
/// * it was written in this pid namespace, so the number names that process *from here*;
/// * its command line really is `sage watch` for `home` — otherwise a pid that was reused by a
///   matching-starttime stranger would read as a watcher forever.
///
/// Anything unreadable is `false`, i.e. "no watcher" — the answer that costs one extra watcher
/// rather than leaving a node unguarded.
#[must_use]
pub fn watcher_is_live(dir: &Path, home: &Path) -> bool {
    let Some(owner) = read_watcher(dir) else {
        return false;
    };
    let Some(pid) = owner.pid else { return false };
    if !owner.process_is_that_process() {
        return false;
    }
    command_line_matches(pid, home)
}

/// The watcher record, if there is one.
#[must_use]
pub fn read_watcher(dir: &Path) -> Option<Owner> {
    std::fs::read_to_string(dir.join(WATCHER_FILE))
        .ok()
        .map(|raw| Owner::parse(&raw))
}

/// Is `pid`'s command line `sage watch` **for `home`**?
///
/// Both halves matter: `watch` alone would accept a watcher of another node in another home, and
/// the home alone would accept any process merely mentioning the path. The two verbs must be
/// ADJACENT, which a real spawn always satisfies (`<jack> sage watch --home <home>`) and so does a
/// stand-in script (`/bin/sh <script> sage watch …`, where the interpreter shifts them one slot).
/// The binary is not matched by name: under test it is the test binary, and in a build it is
/// whatever path the install chose.
#[must_use]
fn command_line_matches(pid: u32, home: &Path) -> bool {
    let argv = read_argv(pid);
    let home = home.to_string_lossy();
    let verbs = argv
        .windows(2)
        .any(|pair| pair[0] == "sage" && pair[1] == "watch");
    verbs && argv.iter().any(|a| *a == *home)
}

/// A process's argv, or an empty vector when `/proc` will not answer.
#[must_use]
fn read_argv(pid: u32) -> Vec<String> {
    let raw = match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(),
    };
    raw.split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

/// Make this session's own scratch directory again when it is gone, and rewrite its record.
///
/// #945: the directory can vanish under a running session — the system cleans `/tmp`, or an older
/// Jack swept it believing nobody was here. Either way every later `mktemp` in that session fails,
/// and a git hook using one checks nothing without saying so. One line to the debug log names it;
/// the caller's command then runs against a directory that exists.
pub fn ensure_session_scratch() {
    let Some(dir) = session_scratch() else { return };
    ensure_scratch_at(&dir, CURRENT_SESSION.get().map_or("", String::as_str));
}

/// Remake whatever scratch directory a caller RESOLVED — the session's, or a spawned child's own
/// `.tmp-*` leaf inside its tree (#945 review 3).
///
/// The tool runner calls this before every dispatch, and the three paths that reach it are the
/// interactive lead, a `-p` turn and a child's Bash. The child is the one the session-only heal
/// could not serve: its leaf lives in its own tree, so `ensure_session_scratch` would remake a
/// directory the child never uses.
pub fn ensure_scratch_for(scratch: Option<&Path>) {
    match scratch {
        Some(dir) => ensure_scratch_at(dir, CURRENT_SESSION.get().map_or("", String::as_str)),
        None => ensure_session_scratch(),
    }
}

/// [`ensure_session_scratch`] with the directory injected, so a test can drive one.
pub fn ensure_scratch_at(dir: &Path, session: &str) {
    if dir.is_dir() {
        return;
    }
    match create(dir) {
        Ok(()) => {
            write_owner(dir, session);
            jack_provider::debug::log(&format!(
                "scratch: {} was gone, remade it for session {session}",
                dir.display()
            ));
        }
        // Not fatal, and not repeated per call: the next call tries again, and the session can still
        // run on whatever temp directory its environment already carries.
        Err(err) => jack_provider::debug::log(&format!(
            "scratch: could not remake {}: {err}",
            dir.display()
        )),
    }
}

/// Remove **one session's own** scratch directory (#604, session end).
///
/// This is the enforced half of "Jack does not litter the temp directory": what
/// [`start_session_from_process`] created, this removes.
///
/// ## What "own" is enforced to mean
///
/// The directory is addressed by the **session id**, and nothing else is accepted:
///
/// - it must be a valid session id ([`crate::session::is_valid_session_id`]), which is a canonical
///   hyphenated uuid. Anything else is refused **without touching the filesystem**. This is what
///   makes a glob, a `..`, an absolute path and an empty string unreachable here rather than
///   filtered: there is no shape a caller can pass that is not exactly one uuid-shaped segment;
/// - the removed path is then that id resolved the **one** way the layout defines it, through
///   [`resolve`], off the callers's own uid and project cwd. The caller cannot supply a path, so a
///   value from user input has no route into this function;
/// - the leaf is never a parent directory: a uuid has no separator and never ends in `.`/`..`, so
///   the path this builds is always the session leaf, never `<slug>` or `jack-<uid>`.
///
/// ## Symlinks
///
/// The leaf is deleted with [`std::fs::remove_dir_all`], which is `unlinkat(2)`-based and does not
/// follow a symlink for the directory it is given or for any entry it meets — a symlink inside the
/// tree is deleted as a link, and the directory it points at is untouched. `scanned` is therefore
/// the only place this function looks at the shape of the tree at all, and it only ever uses
/// [`std::fs::symlink_metadata`] (never `metadata`), which does not follow links either.
///
/// ## Idempotence
///
/// A directory that is already gone is **success**, not an error: two cleanup paths can race, and
/// the second one observing "nothing there" is the outcome it wanted. Missing is checked before any
/// removal so that this is stated, not merely incidental to how `remove_dir_all` reports `ENOENT`.
///
/// The per-uid root and the project slug are deliberately left in place. They may hold another live
/// session's tree, and this function's contract is that it removes one id and nothing else.
///
/// # Errors
///
/// [`io::Error`] when the id is not a valid session id ([`io::ErrorKind::InvalidInput`]), or when the
/// tree exists and cannot be fully removed (a permission, a busy mount, an I/O failure). The caller
/// is expected to treat any error as a **warning** — see [`end_session`], which is the entry point
/// the drivers call.
pub fn discard(root: &Path, uid: &str, project_cwd: &Path, session: &str) -> io::Result<()> {
    let dir = session_leaf(root, uid, project_cwd, session)?;
    discard_path(&dir)
}

/// Resolve one session's leaf, refusing anything but a valid session id.
///
/// This is the single door both [`discard`] and [`SessionScratchGuard::new`] go through, so the
/// "addressed by session id and nothing else" rule cannot be enforced on one entry point and
/// forgotten on the other. An id that is not uuid-shaped never reaches [`resolve`], which means no
/// caller — including one a future stage adds — can turn this into a glob, a parent directory, or a
/// path of its choosing.
///
/// # Errors
///
/// [`io::ErrorKind::InvalidInput`] when `session` is not a valid session id.
fn session_leaf(root: &Path, uid: &str, project_cwd: &Path, session: &str) -> io::Result<PathBuf> {
    if !crate::session::is_valid_session_id(session) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a session id: {session:?}"),
        ));
    }
    Ok(resolve(root, uid, project_cwd, session))
}

/// Remove exactly `dir`, tolerating its absence — the path-taking half of [`discard`].
///
/// Split out so the removal mechanic is testable against a directory a test owns, and so the
/// production path has no branch a test cannot reach. Callers outside this module go through
/// [`discard`], which is what constrains the path to a session id.
///
/// # Errors
///
/// [`io::Error`] only when the tree is present and cannot be fully removed. Absent is `Ok`.
pub fn discard_path(dir: &Path) -> io::Result<()> {
    // Idempotence stated, not inherited: an already-removed dir (or one that was never created —
    // the flag can be off) is the outcome this function wanted, so it is `Ok`, never `NotFound`.
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    // A leaf that is a symlink or a regular file is NOT the session's directory: it is unlinked
    // itself and whatever it points at is left alone. This is the one place a hostile or accidental
    // symlink at the leaf could have sent the removal somewhere else, and taking the link's own
    // `symlink_metadata` (never `metadata`) is what closes it. `remove_dir_all` alone would also
    // refuse or unlink rather than recurse, but stating it here means the guarantee does not depend
    // on the standard library's implementation choice for that input.
    if !meta.is_dir() {
        return std::fs::remove_file(dir);
    }
    // `remove_dir_all` walks with `unlinkat(2)` and does not follow symlinks it meets inside the
    // tree: a link entry is deleted as a link, never traversed.
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        // A concurrent cleanup won the race between the check above and this call: the postcondition
        // — "the dir is gone" — holds, so this is success. Reported as such rather than as a warning
        // the operator would read as litter still on disk.
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// This process's session scratch directory, removed when the value is dropped (#604).
///
/// The drivers hold this for the session's lifetime, so the cleanup runs on **every** return path —
/// the normal end of the turn loop, a quit, and an early `return ExitCode` — without each path
/// having to remember to call something. It is also why the drivers need not enumerate their own
/// exits: a `Drop` is not a place a future arm can forget.
///
/// The value is cheap to hold: it captures the temp root, uid and session id at construction and
/// resolves the path once, from those, so a later environment mutation (`TMPDIR` is repointed at
/// this very directory at session start) cannot change what gets removed.
///
/// **What this does NOT cover, by construction:** a hard kill. `Drop` does not run on `SIGKILL`, on
/// the drivers' own `std::process::exit` backstops, or on a power loss — see the module docs, which
/// name `jack gc` as the backstop for those residuals rather than claiming the dir always goes.
///
/// The removal is silent on success and **never panics and never propagates an error**: a failing
/// `Drop` has no caller to return to, so a problem is reported as a warning line naming the path,
/// exactly as [`end_session`] does. A housekeeping failure must not be able to fail a session.
#[derive(Debug)]
pub struct SessionScratchGuard {
    /// `None` once the directory has been claimed by [`SessionScratchGuard::release`] or removed by
    /// `Drop` — so the removal is attempted exactly once, by whichever happens first.
    dir: Option<PathBuf>,
}

impl SessionScratchGuard {
    /// Arm the guard for one session. The directory is resolved from the session's **id** (see
    /// [`discard`]) and is not touched until the guard is dropped or released.
    ///
    /// # Errors
    ///
    /// [`io::Error`] when `session` is not a valid session id — the same door [`discard`] enforces.
    pub fn new(
        root: &Path,
        uid: &str,
        project_cwd: &Path,
        session: &str,
    ) -> io::Result<SessionScratchGuard> {
        Ok(SessionScratchGuard {
            dir: Some(session_leaf(root, uid, project_cwd, session)?),
        })
    }

    /// The directory this guard will remove.
    ///
    /// `None` once the guard has been released or has already run, so a caller can tell "still
    /// armed" from "already cleaned".
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Arm a guard for **this process's** session scratch dir — the drivers' constructor.
    ///
    /// The path is taken from the value [`start_session_from_process`] published, not from a
    /// caller-supplied argument and not from a re-resolution. That is what makes it impossible for a
    /// driver to name a different directory than the one that was created: there is exactly one
    /// published path per process, it was resolved from a validated session id, and this constructor
    /// cannot be handed anything else.
    ///
    /// `None` when no session resolved a scratch dir — the flag was off, or this is an embedder that
    /// never called [`start_session_from_process`]. A `None` guard is the correct outcome there:
    /// there is nothing to remove, so it is returned as an inert guard rather than as `None`, and
    /// the driver holds it with a plain `let _scratch = …` and never branches.
    #[must_use]
    pub fn from_process() -> SessionScratchGuard {
        SessionScratchGuard {
            dir: session_scratch(),
        }
    }

    /// Remove the directory NOW and disarm the guard, reporting the outcome.
    ///
    /// A driver that wants the removal to happen at a point it chooses — before it prints a summary,
    /// say — calls this; the later `Drop` then finds nothing armed and does nothing. Idempotent, so
    /// the "already released" and "already removed" cases are both `Ok(())`.
    ///
    /// # Errors
    ///
    /// As [`discard_path`]: only a present-and-unremovable tree.
    pub fn release(&mut self) -> io::Result<()> {
        let Some(dir) = self.dir.take() else {
            return Ok(());
        };
        discard_path(&dir)
    }
}

impl Drop for SessionScratchGuard {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else {
            return;
        };
        if let Err(err) = discard_path(&dir) {
            // stderr, not an error return: there is no caller to return to, and this step is
            // housekeeping. Naming the path is what lets an operator clear it by hand, or name it
            // to `jack gc`.
            crate::diag::emit(&format!(
                "warning: #604: could not remove the session scratch dir {}: {err}",
                dir.display()
            ));
        }
    }
}

/// Remove this session's scratch directory, if this process resolved one — the drivers' call.
///
/// Reads the value [`start_session_from_process`] published, so the drivers do not have to thread a
/// path through their signatures, and cannot disagree with the directory that was actually created.
///
/// Returns the path that was removed, so a caller can log or assert it; `None` when no session
/// resolved a scratch dir (the flag was off, or this is an embedder that never called
/// [`start_session_from_process`]) — a no-op, not a failure.
///
/// **Idempotent**: the `OnceLock` is left armed, so a second call re-attempts a removal that is
/// already a success. That is deliberate — one process, one session (see [`CAPTURED_ROOT`]) — and
/// it means a driver that cleans up on an early error path and again on its normal return needs no
/// "have I already done this" flag of its own.
///
/// A failure is **printed as a warning and swallowed**, never returned: cleanup must not be able to
/// turn a successful session into a failed one. That is the whole contract of this entry point, and
/// it is why it answers `Option<PathBuf>` (what it cleaned) rather than a `Result`.
pub fn end_session() -> Option<PathBuf> {
    let dir = session_scratch()?;
    if let Err(err) = discard_path(&dir) {
        crate::diag::emit(&format!(
            "warning: #604: could not remove the session scratch dir {}: {err}",
            dir.display()
        ));
    }
    Some(dir)
}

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

/// The environment variable that overrides the scratch root outright (#886).
pub const ROOT_ENV: &str = "JACK_SCRATCH_ROOT";

/// The segment appended to the cache home for the disk fallback (#886).
const CACHE_SCRATCH: &str = "jack/scratch";

/// Whether `path` sits on a tmpfs mount, from its filesystem magic (#886).
///
/// A path that cannot be probed answers `false`: an unreadable candidate is treated as ordinary
/// disk, so a permissions blip cannot flap the root to a worse one.
/// Public so a test can run the REAL probe against a genuine tmpfs — otherwise nothing
/// would prove the probe detects tmpfs at all.
#[cfg(target_os = "linux")]
pub fn on_tmpfs_mount(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `statfs` fills a plain struct, and `c` is a valid NUL-terminated path.
    let mut out = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(c.as_ptr(), out.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: the zero return means `statfs` initialised the struct.
    let fs = unsafe { out.assume_init() };
    // `TMPFS_MAGIC` from `linux/magic.h`; spelled out because not every `libc` version exports it.
    const TMPFS_MAGIC: i128 = 0x0102_1994;
    // Compare in one fixed type: `f_type` is `i64` on gnu but `u64` on musl (and `i32` on a 32-bit
    // target), so a bare `==` against the constant does not even typecheck on musl — that was the
    // red arm64-musl release build. An `as` cast would fix musl and then trip clippy's
    // `unnecessary_cast` on gnu, where the cast is a no-op. `i128` is the one width wider than all
    // three, and `From` into it exists for every narrower integer of BOTH signs (`u128` would not
    // do: it has no `From<i64>`, so the gnu side would not compile either), so this widens on every
    // target with no cast to deny and no sign to reconcile.
    i128::from(fs.f_type) == TMPFS_MAGIC
}

/// Off Linux the temp dir is already on disk, so nothing is probed (#886).
#[cfg(not(target_os = "linux"))]
pub fn on_tmpfs_mount(_path: &Path) -> bool {
    false
}

/// The root the scratch tree is created under, ordered most-to-least suitable (#886, #905 M3).
///
/// #886: `/tmp` is tmpfs on a stock host, so a session's tree competes for RAM with the tools it
/// holds; the rule is about the MOUNT, never about the name, so a non-tmpfs temp dir still wins.
///
/// #905 M3: `/var/tmp` is shared and `1777`, so a `jack-<uid>` there may belong to another account.
/// The candidates are only ordered here; [`choose_scratch_root`] applies the ownership gate, which
/// is why a skipped candidate leaves a later one to answer instead of failing the session.
///
/// Decision order, each candidate dropped when unusable:
///
/// 1. `JACK_SCRATCH_ROOT`, used verbatim when it is absolute;
/// 2. the temp dir, when it is not tmpfs — a host that already points `TMPDIR` at disk keeps the
///    pre-#886 behaviour byte for byte, and macOS (whose `TMPDIR` is disk) is unaffected;
/// 3. `/var/tmp`, the conventional disk-backed temporary directory. FHS has it surviving reboots,
///    which is what the `jack gc` backstop wants; skipped when it is tmpfs (a container may mount it
///    so) or absent;
/// 4. `$XDG_CACHE_HOME/jack/scratch`, or `~/.cache/jack/scratch`, on the operator's own disk;
/// 5. the temp dir regardless — a RAM scratch still beats no scratch.
#[must_use]
pub fn scratch_root_candidates_with(
    temp_dir: Option<PathBuf>,
    override_root: Option<PathBuf>,
    is_tmpfs: impl Fn(&Path) -> bool,
    exists: impl Fn(&Path) -> bool,
    cache_home: Option<PathBuf>,
) -> Vec<PathBuf> {
    if let Some(root) = override_root {
        if root.is_absolute() {
            return vec![root];
        }
    }
    let mut candidates = Vec::new();
    if let Some(temp) = temp_dir.as_deref() {
        if !is_tmpfs(temp) {
            candidates.push(temp.to_path_buf());
        }
    }
    let var_tmp = Path::new("/var/tmp");
    if !is_tmpfs(var_tmp) && exists(var_tmp) && !candidates.iter().any(|c| c == var_tmp) {
        candidates.push(var_tmp.to_path_buf());
    }
    if let Some(cache) = cache_home {
        if cache.is_absolute() {
            candidates.push(cache.join(CACHE_SCRATCH));
        }
    }
    // Last, so the old root still answers when nothing better does, and never duplicated — on a
    // machine with neither `/var/tmp` nor a cache home this IS the only candidate (#905 M1).
    if let Some(temp) = temp_dir {
        if !candidates.contains(&temp) {
            candidates.push(temp);
        }
    }
    candidates
}

/// The candidates for this process's own environment.
#[must_use]
pub fn scratch_root_candidates() -> Vec<PathBuf> {
    scratch_root_candidates_with(
        Some(std::env::temp_dir()),
        std::env::var_os(ROOT_ENV).map(PathBuf::from),
        on_tmpfs_mount,
        Path::exists,
        cache_home(),
    )
}

/// The per-user cache directory's `jack` leaf, for the candidate list above.
///
/// `XDG_CACHE_HOME` wins when set, `$HOME/.cache` otherwise. `None` when neither is set, which the
/// caller drops from the list rather than resolving to a relative path.
fn cache_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".cache"))
}

/// The scratch root this process should use.
#[must_use]
pub fn scratch_root_from_process() -> PathBuf {
    let candidates = scratch_root_candidates();
    choose_scratch_root_from(&candidates)
}

/// The resolved root, with `temp_dir` supplied rather than read (#905 M1).
///
/// `gc` needs this: inside a session `std::env::temp_dir()` is the session's own leaf, which it has
/// already stepped out of, so it cannot call [`scratch_root_from_process`] without re-reading a
/// repointed environment.
#[must_use]
pub fn scratch_root_with(temp_dir: PathBuf) -> PathBuf {
    let candidates = scratch_root_candidates_with(
        Some(temp_dir),
        std::env::var_os(ROOT_ENV).map(PathBuf::from),
        on_tmpfs_mount,
        Path::exists,
        cache_home(),
    );
    choose_scratch_root_from(&candidates)
}

/// [`choose_scratch_root`] with the ownership probe bound to this process's own uid.
fn choose_scratch_root_from(candidates: &[PathBuf]) -> PathBuf {
    // The uid is probed against the first candidate that exists, because the non-Linux ownership
    // probe writes its file under the root it is given and a root that is not there cannot take one.
    let probe_root = candidates
        .iter()
        .find(|candidate| candidate.is_dir())
        .cloned()
        .unwrap_or_else(std::env::temp_dir);
    let uid = current_uid(&probe_root);
    // The same uid, read the same way, is the answer to "is it ours" — so the resolver and `gc`'s
    // refusal compare one number against itself rather than two derivations of it.
    choose_scratch_root(candidates, &uid, &uid, path_uid)
}

/// Pick the first usable candidate, or the last one when none is (#905 M3).
///
/// `/var/tmp` is shared and persistent, so a `jack-<uid>` there is only ours while nobody else got
/// to it first. Another local user who owns that directory owns the parent of every session leaf
/// below it, and a symlink there points the whole tree wherever they chose. Either way the two
/// controls below are theirs, so the candidate is skipped.
///
/// `uid_of` is the ownership probe, injected so a foreign owner is testable without a second user.
/// A `jack-<uid>` that does not exist is usable: it is created by [`create`] and belongs to us.
///
/// The final candidate is taken even when it is unusable. A machine where every candidate is hostile
/// still needs a root, and refusing outright would cost the session its scratch tree.
#[must_use]
pub fn choose_scratch_root<U>(candidates: &[PathBuf], uid: &str, own: &str, uid_of: U) -> PathBuf
where
    U: Fn(&Path) -> Option<String>,
{
    for candidate in candidates {
        if root_is_usable(candidate, uid, own, &uid_of) {
            return candidate.clone();
        }
    }
    candidates
        .last()
        .cloned()
        .unwrap_or_else(std::env::temp_dir)
}

/// Whether `<candidate>/jack-<uid>` is one we can own — see [`choose_scratch_root`].
///
/// An unreadable owner is USABLE, matching `gc`'s `uid_root_refusal`, which refuses only a proven
/// foreign owner. Two different readings of the same unreadable directory would let the resolver put
/// the tree somewhere its own sweep then refuses to judge.
fn root_is_usable<U>(candidate: &Path, uid: &str, own: &str, uid_of: &U) -> bool
where
    U: Fn(&Path) -> Option<String>,
{
    let root = candidate.join(format!("jack-{uid}"));
    match std::fs::symlink_metadata(&root) {
        // A symlink's own bits say nothing about the tree it points at; skip rather than follow.
        Ok(meta) if meta.file_type().is_symlink() => false,
        Ok(_) => uid_of(&root).is_none_or(|owner| owner == own),
        // Nothing there yet: ours to create.
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        // Unreadable is not proof of ownership; the next candidate can answer.
        Err(_) => false,
    }
}

/// The uid owning `path`, or `None` when it cannot be read.
///
/// `metadata` follows links, but the caller has already excluded a symlinked root, so this answers
/// about the directory that will actually hold content.
fn path_uid(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path)
            .ok()
            .map(|meta| meta.uid().to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The root a session is CREATED under, resolved once at session start.
///
/// Call this exactly once, before anything can set `TMPDIR` to the scratch directory. It is the only
/// function in this module that reads the environment for the root, and
/// [`start_session_from_process`] is its only caller — which is what keeps the recursion
/// unreachable.
///
/// #905 M1: this is the RESOLVED root, not `TMPDIR` — [`scratch_root_from_process`] chooses it from
/// [`scratch_root_candidates`] (`/var/tmp`, then the cache dir). `TMPDIR` remains the LAST candidate,
/// so a machine with neither resolves exactly where it did before — which is why the name is kept
/// even though the answer is no longer the raw environment value.
///
/// Because a session can now be created somewhere `TMPDIR` does not name, `gc` sweeps the old
/// `TMPDIR` root as well as the resolved one (M1); a tree left at the old root is still reclaimed.
#[must_use]
pub fn temp_root_from_process() -> PathBuf {
    scratch_root_from_process()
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
        // #777: the leaf is a hash now, so `gc` cannot read the owning session off the path.
        // #945: nor may it trust a registry it cannot see — the record names the process too.
        // Best effort: the session-end removal works without it, so a write failure must not cost
        // the session.
        write_owner(&dir, session);
        let _ = CURRENT_SESSION.set(session.to_string());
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
    // #1144: the peer-origin guard reads the session's own scratch directory as a trusted root.
    // Published HERE, where the directory is created, so the root exists in a real session and not
    // only in a test that calls the setter itself.
    if setting.is_on() {
        jack_perm::peer_origin::note_session_scratch_root(scratch.path());
    }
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

/// The session id this process started with, so a self-heal can rewrite the owner record.
static CURRENT_SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// #743: the scratch directory for a **spawned child**, inside the child's own working tree.
///
/// The operator ruling on #743: "a helper put 36 scratch files in /tmp (laptop RAM) instead of its
/// tree. … Write scratch into the worktree's `.tmp-*` dir, never `/tmp`." The session scratch of
/// [#session_scratch] lives under the **temp root**, which is `/tmp` on a stock Linux box (a small
/// tmpfs); a child that needs a scratch space is therefore given one inside the checkout it edits,
/// named `.tmp-*` so the repository's own `/.tmp-*/` ignore rule keeps it out of `git status`.
///
/// `root` is the root the child's tools actually run in (the lead's live working tree, or the
/// child's own `isolation: "worktree"` checkout). `tag` is the child's agent id, so two concurrent
/// children in one tree do not share — and delete — one directory.
///
/// #749 N3: a REFUSAL is no longer a fail-open to the session scratch. Returning `None` put the
/// child back on the session scratch under the temp root — the exact #743 symptom — for a leaf that
/// was right there but unusable. So every refusal (`:838-845`'s planted symlink, a non-directory
/// leaf, a failed `mkdir`, a leaf that resolves outside `root`) now answers **`root` itself**: the
/// child's own tree. The placement stays inside the checkout the child edits, which is what #743
/// asks for; the cost of the degrade is only that the scratch files land beside the tree's own
/// files instead of in a `.tmp-*` leaf of ours, and that [`ChildScratchGuard`] therefore leaves the
/// root alone.
///
/// `None` is now only the "there is no tree to place anything in" case — `root` itself will not
/// canonicalise — where the session scratch is the only thing left to name.
///
/// #749 F4 (LOW), three parts, all fixed here:
/// (a) the directory is created with mode 0700 (not the default 0777 & umask) so a child's scratch
///     files are not group/world-readable on a shared host;
/// (b) a leaf that is a SYMLINK (or whose resolved path lands outside `root`) is not followed, so a
///     pre-planted `root/.tmp-subagent-subagent-N -> /elsewhere` cannot redirect the child's
///     `TMPDIR` outside its tree;
/// (c) the directory is removed when the child ends by [`ChildScratchGuard`], confined to `root`.
#[must_use]
pub fn child_scratch_dir(root: &Path, tag: &str) -> Option<PathBuf> {
    // Keep the tag to a filename-safe alphabet: an agent id may carry characters a path should not.
    let safe: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let base = root.join(format!(".tmp-subagent-{safe}"));
    // The one "nothing to place it in" case, and so the only `None`: with no resolvable root there
    // is no tree to keep the child in and the session scratch is all that is left to name.
    let canonical_root = std::fs::canonicalize(root).ok()?;
    // #749 F4(b): a pre-planted symlink at the leaf would redirect the child's scratch outside the
    // tree. #749 N3: refuse the LEAF, not the tree — the child stays on `root` itself rather than
    // falling through to the session scratch under the temp root (see the doc above).
    if let Ok(meta) = std::fs::symlink_metadata(&base) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Some(root.to_path_buf());
        }
    }
    // #749 M1: the leaf is claimed PER SPAWN, not per tag. Two sessions' first spawn in one tree
    // both carry the default tag `subagent`, so a tag-derived name had them share one directory and
    // the second child's `ChildScratchGuard` removed the first child's still-live leaf. The claim
    // is exclusive, and a taken name takes a pid+counter suffix, so each child owns its own leaf
    // and a guard's removal can only ever touch the one it was armed on.
    // #749 F4(a): the claim creates with 0700, never the default 0777 & umask. A failed claim is
    // the same refusal as a failed `mkdir`: keep the child on its tree.
    let Ok(dir) = claim_child_leaf(&base) else {
        return Some(root.to_path_buf());
    };
    // #749 F4(b): confirm the created dir actually resolves inside `root` — a symlinked ANCESTOR
    // (`root` itself being a link, or a parent component) could still land elsewhere.
    let Ok(canonical_dir) = std::fs::canonicalize(&dir) else {
        return Some(root.to_path_buf());
    };
    if !canonical_dir.starts_with(&canonical_root) {
        return Some(root.to_path_buf());
    }
    Some(dir)
}

/// #749 M1: claim a child's scratch leaf **exclusively**, so two spawns can never share one directory.
///
/// The bare name is claimed first, for the ordinary one-spawn-per-tag case. When it is taken — a
/// sibling spawn, or a leaf an earlier child left behind — a `pid-counter` suffix is claimed
/// instead. The counter is process-wide and monotonic, so two spawns of the same tag in one process
/// never land on the same name, and the pid keeps two processes apart. That is what makes the leaf
/// unique per SPAWN rather than per tag: [`ChildScratchGuard`] armed on one child's leaf can then
/// only ever remove that child's own directory, never a live sibling's.
///
/// `create_dir_all` is not enough on its own — it silently succeeds on an existing directory, which
/// is exactly how two spawns ended up sharing one leaf. The claim is a bare `create_dir`, then the
/// existing [`create_private_dir`] tightens the fresh leaf to 0700 through the fd.
fn claim_child_leaf(base: &Path) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let claim = |dir: &Path| -> std::io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // EXCLUSIVE: no `recursive(true)`, so a name already in use is refused rather than shared.
        std::fs::create_dir(dir)?;
        create_private_dir(dir)
    };
    if claim(base).is_ok() {
        return Ok(base.to_path_buf());
    }
    let stem = base
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(".tmp-subagent");
    // A handful of attempts is plenty: the counter is monotonic, so another miss can only be a
    // stale directory left behind by an earlier process.
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = base.with_file_name(format!("{stem}-{}-{n}", std::process::id()));
        if claim(&candidate).is_ok() {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::other("no free child scratch leaf"))
}

/// Create `dir` (and any missing parents) and set its leaf mode to 0700.
///
/// Parents created on the way get the default mode deliberately: they are the tree's own existing
/// directories in the normal case, and the leaf is the directory that holds the scratch files.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // `mode` is masked by the process umask, which can only REMOVE bits — so 0700 stays private.
        // #749 N3: `recursive(true)` so a leaf that ALREADY EXISTS is not an `AlreadyExists` error.
        // Without it, a `.tmp-subagent-N` left behind by an earlier child of the same tag made this
        // whole resolver answer `None` — the fail-open to the session scratch — even though the
        // directory was right there and only its mode was in doubt. Directory creation is
        // idempotent here precisely because the leaf being present is the case that used to fail.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        // A dir that already existed keeps its old mode; tighten it to 0700 as well.
        // #749 N4: through an OPEN HANDLE, not by path. `path.chmod` re-resolves the whole path, so
        // a leaf swapped between the create above and the chmod below would have had the wrong
        // inode tightened — and on a symlinked leaf, a different one entirely. `File::set_permissions`
        // is `fchmod` on the fd we opened, so the mode lands on the inode this call resolved once.
        //
        // #749 N4 (residual): the OPEN was still a path resolution, and a plain `File::open` follows
        // a symlink — so a leaf swapped for a link between the `symlink_metadata` gate in
        // [`child_scratch_dir`] and here would have had its TARGET tightened while the child went on
        // scratching at the path. `O_NOFOLLOW` refuses the swap (`ELOOP`), and `O_DIRECTORY` pins
        // the kind, so the fd can only be the directory this resolver meant. `libc` is already a
        // dependency of this crate for `flock` (#465); both flags land in `.custom_flags` because
        // `OpenOptions::custom_flags` ADDS rather than replaces.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(dir)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// #749 F4(c): removes a child's scratch directory when the child ends, **confined to the root**.
///
/// Armed from `root` and the directory [`child_scratch_dir`] returned; the `Drop` is best-effort
/// (a cleanup failure never fails a run) and refuses to touch anything whose parent resolves
/// outside `root` — a symlinked leaf is unlinked, never traversed, so a planted link cannot make
/// the cleanup delete an unrelated directory.
#[derive(Debug)]
pub struct ChildScratchGuard {
    root: PathBuf,
    dir: PathBuf,
}

impl ChildScratchGuard {
    /// Arm cleanup of `dir` when this guard drops.
    #[must_use]
    pub fn arm(root: &Path, dir: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            dir: dir.to_path_buf(),
        }
    }

    /// Remove the scratch directory now (best-effort, confined to the root). Idempotent.
    pub fn cleanup(&self) {
        let Ok(canonical_root) = std::fs::canonicalize(&self.root) else {
            return;
        };
        let Some(parent) = self.dir.parent() else {
            return;
        };
        let Ok(canonical_parent) = std::fs::canonicalize(parent) else {
            return;
        };
        if !canonical_parent.starts_with(&canonical_root) {
            return;
        }
        match std::fs::symlink_metadata(&self.dir) {
            // A symlink at the leaf: unlink the link itself; never traverse it.
            Ok(meta) if meta.file_type().is_symlink() => {
                let _ = std::fs::remove_file(&self.dir);
            }
            Ok(meta) if meta.is_dir() => {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
            _ => {}
        }
    }
}

impl Drop for ChildScratchGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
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

    // ---- #923: is the watcher a record names actually a watcher, here? ----

    /// Spawn a stand-in with a chosen argv tail, so a row can control what `/proc/<pid>/cmdline`
    /// says. `sh -c 'sleep 30' sage watch --home <home>` is the shape `spawn_watchdog` produces,
    /// with the interpreter in slot 0 exactly as a script-run watcher has it.
    ///
    /// The body is `sleep 30 && true` rather than a bare `sleep 30` because the shell execs a
    /// lone command in place of itself, which replaces the very argv this row is about.
    fn stand_in(args: &[&str]) -> std::process::Child {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("sleep 30 && true");
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn().expect("spawn the stand-in")
    }

    /// The whole rule, and every arm of it: a record is believed only when the process still is
    /// that process, in this namespace, AND its command line really is `sage watch` for OUR home.
    ///
    /// Each refusal is what makes the answer useful: without the command-line half a reused pid
    /// reads as a watcher forever and nothing is ever repaired; without the home half a watcher of
    /// another node stops the repair; without the start time a recycled pid counts as alive.
    #[cfg(unix)]
    #[test]
    fn a_watcher_is_live_only_when_it_is_one_for_this_home() {
        let root = scratch_root("923-live");
        let home = root.join("mine");
        let other = root.join("elsewhere");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&other).expect("other home");

        // No record at all: no watcher.
        assert!(
            !watcher_is_live(&home, &home),
            "a missing record must read as no watcher"
        );

        // The positive arm: a live stand-in whose argv IS `sage watch --home <home>`.
        let home_s = home.to_string_lossy().into_owned();
        let mut mine = stand_in(&["sage", "watch", "--home", &home_s]);
        let mine_pid = mine.id();
        write_watcher(&home, mine_pid);
        assert!(
            watcher_is_live(&home, &home),
            "a live `sage watch` for this home is the watcher of it"
        );

        // ... but not for a DIFFERENT home, even though the pid is alive and the record agrees.
        assert!(
            !watcher_is_live(&home, &other),
            "a watcher of another home does not guard this one"
        );

        // A record whose process is gone is no watcher.
        let mut dead = stand_in(&["sage", "watch", "--home", &home_s]);
        let dead_pid = dead.id();
        write_watcher(&home, dead_pid);
        let _ = dead.kill();
        let _ = dead.wait();
        assert!(
            !watcher_is_live(&home, &home),
            "the recorded process is gone, so nothing guards the node"
        );

        // A record naming a LIVE process that is not a watcher at all: the pid was reused.
        let mut stranger = stand_in(&["something", "else"]);
        write_watcher(&home, stranger.id());
        assert!(
            !watcher_is_live(&home, &home),
            "a live pid whose argv is not `sage watch` for this home is a recycled pid (#923: \
             otherwise a stranger reads as a watcher forever and the gap is never repaired)"
        );
        let _ = stranger.kill();
        let _ = stranger.wait();

        // The record's own pid wins over the caller's: a stale pid in the record is asked about,
        // not the pid of whoever happens to be asking.
        write_watcher(&home, 999_999_999);
        assert!(
            !watcher_is_live(&home, &home),
            "an impossible pid in the record reads as no watcher"
        );

        let _ = mine.kill();
        let _ = mine.wait();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The record carries the WATCHER's pid, its start time and this namespace — that is what makes
    /// it checkable, and it is written even when nothing else about the node is known.
    #[cfg(unix)]
    #[test]
    fn the_watcher_record_names_that_pid_with_its_identity() {
        let root = scratch_root("923-record");
        let mut stand = stand_in(&["sage", "watch"]);
        write_watcher(&root, stand.id());

        let record = read_watcher(&root).expect("the record is readable");
        assert_eq!(record.pid, Some(stand.id()), "the pid is the one named");
        assert!(
            record.started.is_some(),
            "a start time must be recorded, or a recycled pid reads as alive"
        );
        assert_eq!(
            record.ns,
            current_namespace(),
            "the namespace is this one, so the number means something here"
        );
        assert_ne!(record.session, SESSION, "a watcher is no session");

        // Clearing it is what says no watcher lives any more.
        clear_watcher(&root, stand.id());
        assert!(read_watcher(&root).is_none(), "cleared means gone");
        assert!(!watcher_is_live(&root, &root));

        let _ = stand.kill();
        let _ = stand.wait();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #959 review (2): clearing a record touches it only when it names THIS process.
    ///
    /// `clear_watcher` used to remove whatever record was there. After a node restart the NEW
    /// watcher has already written its record, then the OLD one sees `own_node_gone` and deletes
    /// it: the next attach finds none and starts a second watcher. Only the writer may clear.
    #[cfg(unix)]
    #[test]
    fn a_record_naming_another_process_is_not_cleared_by_this_one() {
        let root = scratch_root("959-clear");
        let mut stranger = stand_in(&["sage", "watch"]);
        let mine = std::process::id();
        write_watcher(&root, stranger.id());

        // The stranger's record is there; this process clears what it thinks is its own.
        clear_watcher(&root, mine);
        let record = read_watcher(&root).expect("another process's record must survive");
        assert_eq!(
            record.pid,
            Some(stranger.id()),
            "the record still names the watcher that wrote it, so the next attach is not told \
             none lives (#959)"
        );

        // Clearing as the process it names does remove it.
        clear_watcher(&root, stranger.id());
        assert!(read_watcher(&root).is_none(), "its own writer clears it");

        let _ = stranger.kill();
        let _ = stranger.wait();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #959 review: the record is written atomically, so an attach never reads it half written.
    ///
    /// A rename is the atomicity: the reader sees the old record or the whole new one, never a
    /// truncated file. What is observable here is that the record is complete on arrival and that
    /// no temporary file is left behind for the next reader to trip over.
    #[cfg(unix)]
    #[test]
    fn the_watcher_record_arrives_whole_and_leaves_no_temporary() {
        let root = scratch_root("959-atomic");
        let mut stand = stand_in(&["sage", "watch"]);
        write_watcher(&root, stand.id());

        let raw = std::fs::read_to_string(root.join(WATCHER_FILE)).expect("the record is readable");
        let record = Owner::parse(&raw);
        assert_eq!(
            record.pid,
            Some(stand.id()),
            "the whole record is there, not a prefix"
        );
        assert!(
            record.started.is_some() && record.ns.is_some(),
            "every field the identity rule needs arrived with it, in one write"
        );
        assert!(
            !root
                .join(format!("{WATCHER_FILE}.{}.tmp", std::process::id()))
                .exists(),
            "the temporary file is renamed away, leaving nothing for a reader to see"
        );

        let _ = stand.kill();
        let _ = stand.wait();
        let _ = std::fs::remove_dir_all(&root);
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

    /// The literal segments of the layout (#777 shortened the tail to an 8-char hash leaf).
    #[test]
    fn the_scratch_path_has_the_ruled_shape_and_a_hashed_leaf() {
        let root = Path::new("/tmp/jack-604");
        let cwd = Path::new("/work/alpha/beta");
        let dir = resolve(root, "1000", cwd, SESSION);
        assert!(dir.starts_with(Path::new("/tmp/jack-604/jack-1000/s")));
        // The leaf is the hash and the uid root is the ruling's segment: still three under the root,
        // so this never nests a scratch dir inside one.
        assert_eq!(
            dir.strip_prefix(root)
                .expect("under the root")
                .components()
                .count(),
            3,
            "exactly <uid-root>/s/<hash>, never a nested scratch dir"
        );
        let leaf = dir.file_name().and_then(|n| n.to_str()).expect("a leaf");
        assert_eq!(leaf.len(), 8, "the leaf is an 8-char hash, got `{leaf}`");
        assert!(
            leaf.bytes().all(|b| b.is_ascii_hexdigit()),
            "the leaf is hex, got `{leaf}`"
        );
        assert_eq!(dir, resolve(root, "1000", cwd, SESSION), "and stable");
    }

    /// The issue's acceptance: a 120-character project path still leaves room for a socket.
    ///
    /// The budget is `SUN_PATH_MAX` minus what a socket file inside the leaf needs, so this asserts
    /// the path a real deep worktree actually produces rather than a round number.
    #[test]
    fn a_120_char_project_path_stays_under_the_socket_budget() {
        let root = Path::new("/tmp/jack-1000");
        let deep = format!("/work/{}", "d".repeat(112));
        assert_eq!(deep.len(), 118, "the fixture is a ~120-char path");
        let dir = resolve(root, "1000", Path::new(&deep), SESSION);
        assert!(
            dir.as_os_str().len() + SOCKET_RESERVE < SUN_PATH_MAX,
            "a 120-char project must still fit a socket: {} is {} bytes",
            dir.display(),
            dir.as_os_str().len()
        );
    }

    /// A socket really can be bound under the resolved path — the defect is concrete, not a length.
    #[cfg(unix)]
    #[test]
    fn a_unix_socket_can_be_bound_under_the_scratch_path() {
        let root = scratch_root("socket");
        let deep = format!("/work/{}", "d".repeat(112));
        let dir = resolve(&root, "1000", Path::new(&deep), SESSION);
        create(&dir).expect("the deep tree");
        // A uuid-named socket, the shape Chrome's ProcessSingleton uses.
        let sock = dir.join(format!("{SESSION}.sock"));
        std::os::unix::net::UnixListener::bind(&sock)
            .unwrap_or_else(|err| panic!("bind under {} failed: {err}", dir.display()));
        let _ = std::fs::remove_dir_all(&root);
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
        // An invalid session id falls back rather than producing a separator: it is hashed into
        // the leaf like any other, and the leaf stays one segment.
        let fallback = resolve(root, "1000", Path::new("/work"), "");
        assert_eq!(
            fallback,
            root.join("jack-1000")
                .join("s")
                .join(leaf_name(Path::new("/work"), ""))
        );
        assert_eq!(
            fallback
                .strip_prefix(root)
                .expect("under the root")
                .components()
                .count(),
            3,
            "no separator from the id"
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
        // Under the captured root, unless that root is itself too long for a socket — then the
        // documented /tmp fallback is correct and the only requirement is that it fits.
        assert!(
            scratch.path().starts_with(&root) || scratch.path().starts_with("/tmp"),
            "the path is either under the root or the fallback: {}",
            scratch.path().display()
        );
        assert!(
            scratch.path().as_os_str().len() + SOCKET_RESERVE < SUN_PATH_MAX,
            "a socket must fit under the scratch path: {} is {} bytes",
            scratch.path().display(),
            scratch.path().as_os_str().len()
        );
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
        // #857: the resolved path is NOT private to this test. When the temp root is too long for a
        // socket the documented fallback drops the root and the uid, leaving `/tmp/jack-<uid>/s/`
        // plus a token and a leaf hashed from the cwd and the session — all constants here — so
        // this test's path is shared with every concurrent run of the same test. A recycled pid
        // then makes the path collide with a leaf an earlier run left behind, and the assertion
        // below ("the flag off must not create a scratch dir") goes red on a real directory this
        // test did not make. A PID-carrying session keeps the leaf its own while leaving the
        // shared-root question the test is about intact.
        let session = format!("{SESSION}-off-{}", std::process::id());
        let expected = resolve(&root, "1000", Path::new("/work/proj"), &session);
        // The PID can itself be recycled, and in the fallback the path does not depend on the
        // (fresh) root at all — so a leaf an earlier process left behind can still be sitting
        // there. This test is about what THIS call creates, so start from a known-absent path
        // rather than from whatever a previous run of the same PID left.
        let _ = std::fs::remove_dir_all(&expected);
        let scratch = start_session_with(
            || root.clone(),
            |_root| "1000".to_string(),
            |_| mutated.set(true),
            SetTmpdir::Off,
            Path::new("/work/proj"),
            &session,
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
        assert_eq!(scratch.path(), expected);
        // Still the documented fallback when the root is too long, or under the root otherwise —
        // the uniqueness above must not be bought by weakening what the path has to be.
        assert!(
            scratch.path().starts_with(&root) || scratch.path().starts_with("/tmp"),
            "the path is either under the root or the fallback: {}",
            scratch.path().display()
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

    // ---- removal at session end ----

    /// Removing a session's own tree leaves its siblings, the slug, and the per-uid root alone.
    ///
    /// This is the property that makes "identified by the session id" worth anything: the walk up
    /// the layout stops at the leaf, so a second live session in the same project keeps its files.
    /// #945 point 4 — the folder deleted under a running session comes back before the next use.
    ///
    /// The system cleans `/tmp`, or an older Jack swept this leaf believing nobody was here. Either
    /// way every later `mktemp` in the session fails, and a git hook using one checks nothing while
    /// saying nothing. The repair is the pair: the directory is made again at 0700, and its owner
    /// record is rewritten so the next sweep can still prove who lives there.
    #[test]
    fn a_vanished_scratch_directory_is_made_again_with_its_record() {
        let root = scratch_root("heal");
        let dir = root.join("jack-4242").join("-work-proj").join("abcd1234");
        // Deliberately NOT created: this is the state after something removed it.
        assert!(!dir.exists(), "the leaf starts gone");

        ensure_scratch_at(&dir, SESSION);

        assert!(dir.is_dir(), "the next command must find its directory");
        let record = std::fs::read_to_string(dir.join(OWNER_FILE)).expect("record rewritten");
        let owner = Owner::parse(&record);
        assert_eq!(owner.session, SESSION, "the record still names the session");
        assert_eq!(
            owner.pid,
            Some(std::process::id()),
            "and names THIS process, so the next sweep sees it alive"
        );
        assert!(
            owner.process_is_the_owner(),
            "the rewritten record must prove liveness on its own"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #945 review 3: a spawned child's OWN `.tmp-*` leaf is remade, not the session's directory.
    ///
    /// The child's Bash reaches the same runner as the lead's, but its runner carries the child's
    /// leaf in the child's tree (#743). Healing only the session scratch left the child broken: the
    /// directory its `mktemp` uses was the one that never came back.
    #[test]
    fn a_child_leaf_is_remade_rather_than_the_session_directory() {
        let root = scratch_root("heal-child");
        let session_dir = root.join("jack-4242").join("-work-proj").join("abcd1234");
        let child = root
            .join("jack-4242")
            .join("-work-proj")
            .join("tree")
            .join("sub");
        std::fs::create_dir_all(session_dir.parent().expect("slug")).expect("slug");
        std::fs::create_dir_all(child.parent().expect("tree")).expect("tree");
        assert!(!child.exists(), "the child leaf starts gone");

        ensure_scratch_for(Some(&child));

        assert!(child.is_dir(), "the child's own directory must come back");
        assert!(
            !session_dir.exists(),
            "and the session's directory is not the one remade in its place"
        );
        let record = std::fs::read_to_string(child.join(OWNER_FILE)).expect("record rewritten");
        // The seam takes the session from the process cell, which a `cargo test` process does not
        // necessarily fill, and `write_owner` runs it through `safe_segment` — so the expectation is
        // that same value, not the fixture id.
        let expected = safe_segment(CURRENT_SESSION.get().map_or("", String::as_str), NO_SESSION);
        assert_eq!(
            Owner::parse(&record).session,
            expected,
            "the child's leaf is recorded as this session's, so a sweep can still prove its owner"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discard_removes_only_the_named_session_and_leaves_siblings() {
        let root = scratch_root("discard-scope");
        let proj = Path::new("/work/alpha");
        let other = "11111111-1111-4111-8111-111111111111";
        let mine = resolve(&root, "1000", proj, SESSION);
        let theirs = resolve(&root, "1000", proj, other);
        create(&mine).expect("my tree");
        create(&theirs).expect("the sibling tree");
        std::fs::write(mine.join("mine.txt"), b"x").expect("a file in my tree");
        std::fs::write(theirs.join("theirs.txt"), b"y").expect("a file in the sibling's tree");

        discard(&root, "1000", proj, SESSION).expect("discarding my own tree succeeds");

        assert!(!mine.exists(), "the named session's tree must be gone");
        assert!(theirs.is_dir(), "a sibling session's tree must survive");
        assert!(
            theirs.join("theirs.txt").is_file(),
            "a sibling session's files must survive"
        );
        // Nothing above the leaf was removed: the slug dir and the uid root both remain.
        let slug = mine.parent().expect("the slug dir");
        assert!(slug.is_dir(), "the project slug dir must survive");
        let uid_root = slug.parent().expect("the uid root");
        assert!(uid_root.is_dir(), "the per-uid root must survive");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A tree that is already gone is SUCCESS — the requirement that cleanup is idempotent.
    #[test]
    fn discarding_an_already_absent_tree_is_success() {
        let root = scratch_root("discard-twice");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        create(&dir).expect("the tree");
        discard(&root, "1000", proj, SESSION).expect("the first removal");
        assert!(!dir.exists());
        // Second call: exactly the "already removed" state a racing cleanup finds.
        discard(&root, "1000", proj, SESSION)
            .expect("an already-absent tree must be success, not an error");
        // And a session that was NEVER created is the same outcome (the flag can be off).
        discard(&root, "1000", proj, "22222222-2222-4222-8222-222222222222")
            .expect("a never-created tree must be success, not an error");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Anything that is not one canonical session id is refused without touching the filesystem.
    ///
    /// The cases are the ones the issue names: a glob, a traversal, an absolute path, an empty
    /// string. Each must be a hard refusal, and — the load-bearing half — nothing may be removed,
    /// so the test keeps a file next to the tree and asserts it survives each attempt.
    #[test]
    fn discard_refuses_anything_but_one_session_id() {
        let root = scratch_root("discard-door");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        create(&dir).expect("the tree");
        let canary = dir.join("canary.txt");
        std::fs::write(&canary, b"alive").expect("the canary");

        for bad in [
            "",
            "*",
            "..",
            "../..",
            "/etc",
            "../../../",
            "87654321-4321-4321-8321",
            "87654321432143218321210987654321",
            "87654321-4321-4321-8321-21098765432z",
            "87654321-4321-4321-8321-210987654321/..",
        ] {
            let err = discard(&root, "1000", proj, bad)
                .expect_err(&format!("`{bad}` must be refused as a session id"));
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidInput,
                "`{bad}` must be refused as InvalidInput, got {err:?}"
            );
            assert!(
                canary.is_file(),
                "a refused id must not remove anything (`{bad}` removed the canary)"
            );
        }
        assert!(dir.is_dir(), "the real session tree must survive refusals");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The guard removes the tree when it drops, and reports nothing on success.
    #[test]
    fn the_guard_removes_its_tree_on_drop() {
        let root = scratch_root("guard-drop");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        create(&dir).expect("the tree");
        std::fs::write(dir.join("payload"), b"x").expect("content");
        {
            let guard = SessionScratchGuard::new(&root, "1000", proj, SESSION).expect("armed");
            assert_eq!(
                guard.path(),
                Some(dir.as_path()),
                "the guard names the leaf"
            );
            assert!(dir.is_dir(), "arming must not remove anything");
        }
        assert!(
            !dir.exists(),
            "dropping the guard must remove the session tree"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `release` removes early and is idempotent; the later `Drop` then does nothing.
    #[test]
    fn release_removes_now_and_a_second_release_is_success() {
        let root = scratch_root("guard-release");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        create(&dir).expect("the tree");
        let mut guard = SessionScratchGuard::new(&root, "1000", proj, SESSION).expect("armed");
        guard.release().expect("the early removal succeeds");
        assert!(!dir.exists(), "release must remove the tree");
        assert_eq!(guard.path(), None, "a released guard is disarmed");
        guard
            .release()
            .expect("releasing a disarmed guard must be success");
        drop(guard); // The Drop now finds nothing armed: no second attempt, no warning.
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A symlink inside the tree is unlinked as a link; its target is untouched.
    ///
    /// This is the "do not follow symlinks out of the scratch dir" requirement, made checkable: the
    /// 0700 leaf plus `remove_dir_all`'s unlink-based walk are what deliver it, and a change to
    /// either would show up here as a deleted target.
    #[cfg(unix)]
    #[test]
    fn a_symlink_inside_the_tree_is_not_followed_out() {
        let root = scratch_root("symlink");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        create(&dir).expect("the tree");
        // The target sits OUTSIDE the session tree, and holds a file we must not lose.
        let outside = root.join("outside-target");
        std::fs::create_dir_all(&outside).expect("the outside target");
        let treasure = outside.join("treasure.txt");
        std::fs::write(&treasure, b"keep me").expect("the outside file");
        std::os::unix::fs::symlink(&outside, dir.join("escape-link")).expect("the symlink");

        discard(&root, "1000", proj, SESSION).expect("discard succeeds");

        assert!(!dir.exists(), "the session tree must be gone");
        assert!(
            treasure.is_file(),
            "the symlink must be unlinked, never followed out of the tree"
        );
        assert_eq!(
            std::fs::read(&treasure).expect("the outside file is still readable"),
            b"keep me"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #749 F4(a): the child's scratch leaf must be mode 0700, not the default 0777 & umask.
    #[cfg(unix)]
    #[test]
    fn child_scratch_dir_is_mode_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_root("child-scratch-perms");
        let dir = child_scratch_dir(&root, "subagent-9").expect("scratch dir");
        let mode = std::fs::metadata(&dir).expect("stat").permissions().mode() & 0o777;
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(mode, 0o700, "child scratch dir must be 0700, got {mode:o}");
    }

    /// #749 F4(b) + N3: a pre-planted symlink at the leaf must never be followed out of root — and
    /// #749 N3: the refusal must not be plain `None`, which drops the child on the session scratch
    /// under the temp root (the #743 symptom). It answers the tree itself instead.
    #[cfg(unix)]
    #[test]
    fn child_scratch_dir_refuses_a_planted_symlink() {
        let root = scratch_root("child-scratch-symlink");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        let leaf = root.join(".tmp-subagent-subagent-7");
        std::os::unix::fs::symlink(&elsewhere, &leaf).expect("plant the symlink");
        let got = child_scratch_dir(&root, "subagent-7");
        let _ = std::fs::remove_dir_all(&root);
        let got = got.expect("a refused leaf must still name a place to scratch, not None");
        assert_eq!(
            got,
            root,
            "a symlinked scratch leaf must fail closed to the tree itself, got {}",
            got.display()
        );
        assert!(
            !got.starts_with(&elsewhere),
            "the refused leaf must not be the link target {}, got {}",
            elsewhere.display(),
            got.display()
        );
    }

    /// #749 N4: the tighten must land on the fd, opened `O_NOFOLLOW|O_DIRECTORY`. The witness is a
    /// leaf that a swapped symlink sits on: with a plain `File::open` the open FOLLOWS the link and
    /// chmods the link's TARGET (elsewhere, and not what the child will scratch in); with
    /// `O_NOFOLLOW` the open refuses the link, so the caller's fail-closed arm keeps the child on
    /// the tree and the foreign target's mode is untouched.
    #[cfg(unix)]
    #[test]
    fn create_private_dir_refuses_a_leaf_that_is_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_root("child-scratch-nofollow");
        let target = root.join("target-dir");
        std::fs::create_dir_all(&target).expect("target dir");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o777))
            .expect("loosen the target");
        let leaf = root.join(".tmp-subagent-subagent-8");
        std::os::unix::fs::symlink(&target, &leaf).expect("plant the leaf link");

        let got = create_private_dir(&leaf);
        let target_mode = std::fs::metadata(&target)
            .expect("stat the link target")
            .permissions()
            .mode()
            & 0o777;
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            got.is_err(),
            "a leaf that is a symlink must be refused by O_NOFOLLOW, got {got:?}"
        );
        assert_eq!(
            target_mode, 0o777,
            "the foreign link target must not have been chmodded, got {target_mode:o}"
        );
    }

    /// #749 F4(c): the guard removes the scratch dir on drop, and a symlinked leaf is unlinked
    /// without touching its target.
    #[cfg(unix)]
    #[test]
    fn child_scratch_guard_removes_the_dir_and_never_follows_a_leaf_link() {
        let root = scratch_root("child-scratch-guard");
        let dir = child_scratch_dir(&root, "subagent-3").expect("scratch dir");
        std::fs::write(dir.join("scratch.txt"), b"x").expect("scratch file");
        {
            let _guard = ChildScratchGuard::arm(&root, &dir);
        }
        assert!(
            !dir.exists(),
            "dropping the guard must remove the scratch dir"
        );

        // Now a symlinked leaf: the guard must unlink the link, not delete the target.
        let victim = root.join("victim");
        std::fs::create_dir_all(&victim).expect("victim");
        let treasure = victim.join("keep.txt");
        std::fs::write(&treasure, b"keep").expect("keep");
        let leaf = root.join(".tmp-subagent-subagent-4");
        std::os::unix::fs::symlink(&victim, &leaf).expect("plant the leaf symlink");
        let _guard = ChildScratchGuard::arm(&root, &leaf);
        _guard.cleanup();
        assert!(
            std::fs::symlink_metadata(&leaf).is_err(),
            "the leaf symlink itself must be gone"
        );
        assert!(
            treasure.is_file(),
            "the guard must never traverse a leaf link and delete its target"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A symlink AT the leaf is unlinked itself; the directory it points at survives.
    ///
    /// Distinct from the case above and the more dangerous one: here the removal's own argument is
    /// the link, so following it would delete an unrelated directory wholesale.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_leaf_is_unlinked_not_traversed() {
        let root = scratch_root("symlink-leaf");
        let proj = Path::new("/work/alpha");
        let dir = resolve(&root, "1000", proj, SESSION);
        // The real victim: a directory that is NOT this session's scratch tree.
        let victim = root.join("victim");
        std::fs::create_dir_all(&victim).expect("the victim dir");
        let treasure = victim.join("treasure.txt");
        std::fs::write(&treasure, b"keep me").expect("the victim's file");
        // Put the link exactly where the session leaf belongs.
        std::fs::create_dir_all(dir.parent().expect("the slug dir")).expect("the parent chain");
        std::os::unix::fs::symlink(&victim, &dir).expect("the leaf symlink");

        discard(&root, "1000", proj, SESSION).expect("discard succeeds");

        assert!(
            std::fs::symlink_metadata(&dir).is_err(),
            "the leaf symlink itself must be gone"
        );
        assert!(victim.is_dir(), "the symlink target must NOT be removed");
        assert!(treasure.is_file(), "the target's contents must survive");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- #905 M3: which root is ours to use ----

    /// A `jack-<uid>` that does not exist yet is ours: we create it and it belongs to us.
    #[test]
    fn a_missing_uid_root_is_usable() {
        let root = scratch_root("m3-missing");
        let candidates = vec![root.clone()];
        let got = choose_scratch_root(&candidates, "1000", "1000", |_| None);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, root, "an uncreated root must be taken, not skipped");
    }

    /// M3, the headline: `/var/tmp` is shared, so a `jack-<uid>` another account owns is theirs —
    /// they own the parent of every leaf below it. The resolver must step to the next candidate.
    #[test]
    fn a_root_owned_by_another_uid_is_skipped() {
        let shared = scratch_root("m3-foreign");
        let fallback = scratch_root("m3-foreign-fallback");
        std::fs::create_dir_all(shared.join("jack-1000")).expect("foreign uid root");
        let candidates = vec![shared.clone(), fallback.clone()];
        // The probe answers "somebody else" for the shared root, "us" for the fallback.
        let got = choose_scratch_root(&candidates, "1000", "1000", |path| {
            if path.starts_with(&shared) {
                Some("4242".to_string())
            } else {
                Some("1000".to_string())
            }
        });
        let _ = std::fs::remove_dir_all(&shared);
        let _ = std::fs::remove_dir_all(&fallback);
        assert_eq!(
            got,
            fallback,
            "a foreign-owned root must be skipped to the next candidate, got {}",
            got.display()
        );
    }

    /// A root we own is used — the skip must not become "always skip".
    #[test]
    fn a_root_owned_by_us_is_used() {
        let root = scratch_root("m3-ours");
        std::fs::create_dir_all(root.join("jack-1000")).expect("our uid root");
        let candidates = vec![root.clone()];
        let got = choose_scratch_root(&candidates, "1000", "1000", |_| Some("1000".to_string()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, root, "our own root must be used");
    }

    /// M3, the other half: a symlink says nothing about the tree it points at, so it is skipped
    /// even when the link itself is owned by us — proven with the REAL probe, not an injection.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_uid_root_is_skipped() {
        let shared = scratch_root("m3-link");
        let elsewhere = scratch_root("m3-link-target");
        std::os::unix::fs::symlink(&elsewhere, shared.join("jack-1000")).expect("plant the link");
        let fallback = scratch_root("m3-link-fallback");
        let candidates = vec![shared.clone(), fallback.clone()];
        let got = choose_scratch_root(&candidates, "1000", "1000", path_uid);
        let _ = std::fs::remove_dir_all(&shared);
        let _ = std::fs::remove_dir_all(&elsewhere);
        let _ = std::fs::remove_dir_all(&fallback);
        assert_eq!(
            got,
            fallback,
            "a symlinked uid root must be skipped, got {}",
            got.display()
        );
    }

    /// An owner that cannot be read is USABLE. It has to match `gc`'s `uid_root_refusal`, which
    /// refuses only a PROVEN foreign owner: otherwise the resolver picks a root its own sweep then
    /// refuses to judge, and the litter is never reclaimed.
    #[test]
    fn an_unreadable_owner_is_usable_so_the_resolver_agrees_with_gc() {
        let root = scratch_root("m3-unreadable");
        std::fs::create_dir_all(root.join("jack-1000")).expect("uid root");
        let candidates = vec![root.clone()];
        let got = choose_scratch_root(&candidates, "1000", "1000", |_| None);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, root, "an unreadable owner must not skip the candidate");
    }

    /// Every candidate hostile still yields a root: the last one is taken rather than refusing,
    /// because a session with no scratch root has no enforced `TMPDIR` at all.
    #[test]
    fn the_last_candidate_is_taken_when_all_are_hostile() {
        let first = scratch_root("m3-all-first");
        let last = scratch_root("m3-all-last");
        std::fs::create_dir_all(first.join("jack-1000")).expect("first uid root");
        std::fs::create_dir_all(last.join("jack-1000")).expect("last uid root");
        let candidates = vec![first.clone(), last.clone()];
        let got = choose_scratch_root(&candidates, "1000", "1000", |_| Some("4242".to_string()));
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&last);
        assert_eq!(
            got, last,
            "the final candidate must be taken even when hostile"
        );
    }

    /// The candidate order the union of #886 and M3 rules: an absolute override is the whole list, a
    /// non-tmpfs temp dir comes first (#886 — a host already pointing `TMPDIR` at disk must not be
    /// moved), and a temp root equal to `/var/tmp` is not appended again (M3's dedupe).
    #[test]
    fn the_candidates_are_ordered_and_deduplicated() {
        let none = |_: &Path| false;
        let yes = |_: &Path| true;

        // An absolute override short-circuits every other candidate.
        assert_eq!(
            scratch_root_candidates_with(
                Some(PathBuf::from("/tmp")),
                Some(PathBuf::from("/opt/scratch")),
                yes,
                yes,
                None,
            ),
            vec![PathBuf::from("/opt/scratch")],
            "an absolute override must be the only candidate"
        );

        // A non-tmpfs temp dir is first, and `/var/tmp` behind it.
        let got =
            scratch_root_candidates_with(Some(PathBuf::from("/var/tmp")), None, none, yes, None);
        assert_eq!(
            got.first().map(PathBuf::as_path),
            Some(Path::new("/var/tmp")),
            "the non-tmpfs temp root must come first, got {got:?}"
        );
        assert_eq!(
            got.iter()
                .filter(|path| path.as_path() == Path::new("/var/tmp"))
                .count(),
            1,
            "a temp root equal to /var/tmp must not be appended again, got {got:?}"
        );

        // A tmpfs temp dir is skipped, so `/var/tmp` leads and the cache follows it. The probe is
        // keyed on the path, never a blanket `yes`: `/var/tmp` itself is disk, and a blanket answer
        // would skip it too. A cache home is supplied because with `None` the temp dir is
        // legitimately re-appended LAST as the fallback root (#905 M1), making "before the cache"
        // meaningless.
        let got = scratch_root_candidates_with(
            Some(PathBuf::from("/tmp")),
            None,
            |path: &Path| path == Path::new("/tmp"),
            yes,
            Some(PathBuf::from("/home/u/.cache")),
        );
        assert_eq!(
            got,
            vec![
                PathBuf::from("/var/tmp"),
                PathBuf::from("/home/u/.cache/jack/scratch"),
                PathBuf::from("/tmp"),
            ],
            "the tmpfs temp root must sit last, behind the disk root and the cache"
        );
    }
}
