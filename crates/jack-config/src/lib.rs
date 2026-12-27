//! # jack-config — the config & environment resolution seam
//!
//! This crate owns the *shape* of Jack's config-dir / settings-layer / env resolution — see
//! `docs/spec/config/config-resolution.md` (M0, issue #2) and plan §4.4.
//!
//! ## What is here (contract)
//!
//! - [`resolve_config_home`] — the **single** config-home resolver: `JACK_CONFIG_DIR` if set, else
//!   `$HOME/.jack`. `~/.jack` is the ONLY config home Jack reads or writes (operator ruling,
//!   2026-10-13, `docs/operator-decisions.md`): Jack falls back to no other config home.
//! - [`SettingsLayers::resolve`] — the four settings layer **paths** (§2). Jack's own directory
//!   names are used (`.jack`).
//! - [`first_set`] — the *shape* of Jack's env lookup: the first non-empty of the keys a caller
//!   passes. The chains ([`BASE_URL_KEYS`], …) are `JACK_*` ONLY — the legacy vendor-prefixed
//!   fallbacks were removed (operator ruling; #153 class 2). Pure: the caller passes
//!   a getter, so it is testable and reads no env itself.
//!
//! ## What is deliberately NOT here
//!
//! - **Layer precedence / ordering** — §2.1 marks the four layers' *relative precedence* as not
//!   established ("Do not implement a precedence order from this page"). This crate returns the
//!   paths, not an order.
//! - **`settings.json` schema / merge semantics, `--settings` sources, `.env` profiles** — out of
//!   scope here (separate specs).
//!
//! ## Design note
//!
//! The `.jack` home and the `JACK_*`-only env chains are Jack's own design (plan §4.4).

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod host;
pub mod worktree;

pub use host::{host_of_url, is_local_or_private_host, is_private_v4, url_may_receive_bearer_key};

/// Jack's managed (policy) settings file path. Jack reads its OWN managed path
/// (#153 class 3 — the config-dir/socket collision).
pub const MANAGED_SETTINGS_PATH: &str = "/etc/jack/managed-settings.json";
/// Jack's managed *content* directory (its `skills/`, `agents/`, `commands/` subdirs live under
/// it), under its own `/etc/jack`.
pub const MANAGED_CONTENT_DIR: &str = "/etc/jack";
/// The per-project settings directory name under the cwd — Jack's own `.jack` (#153 class 3).
pub const PROJECT_SETTINGS_DIR: &str = ".jack";
/// Jack's own config-dir name under `$HOME` (plan §4.4), `~/.jack`. This is the ONLY config home
/// Jack reads or writes (operator ruling, 2026-10-13).
pub const JACK_CONFIG_DIR_NAME: &str = ".jack";

/// The per-user **workspace-trust** record (#188): a JSON allow-list of the workspace roots this
/// user has trusted, kept under Jack's own config home (`<config-home>/trusted-workspaces.json`).
/// The *shape* — a per-workspace boolean, a first-run prompt, and a persisted allow-list — is
/// Jack's own; the **storage location and key are Jack's own design**.
pub const TRUST_RECORD_NAME: &str = "trusted-workspaces.json";

/// The four settings layers, by their observed file paths (§2).
///
/// Only the *paths* are modelled; their relative precedence is **not** established (§2.1) and is
/// deliberately not encoded here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsLayers {
    /// Managed (policy) settings: [`MANAGED_SETTINGS_PATH`].
    pub managed: PathBuf,
    /// User settings: `<config-home>/settings.json`.
    pub user: PathBuf,
    /// Project settings: `<cwd>/.jack/settings.json`.
    pub project: PathBuf,
    /// Project-local settings: `<cwd>/.jack/settings.local.json`.
    pub local: PathBuf,
}

impl SettingsLayers {
    /// Resolve the four layer paths from the cwd and the config home (§2).
    ///
    /// The project layer is **cwd only** — no ancestor or git-root walk (§3).
    #[must_use]
    pub fn resolve(cwd: &Path, config_home: &Path) -> Self {
        let project_dir = cwd.join(PROJECT_SETTINGS_DIR);
        Self {
            managed: PathBuf::from(MANAGED_SETTINGS_PATH),
            user: config_home.join("settings.json"),
            project: project_dir.join("settings.json"),
            local: project_dir.join("settings.local.json"),
        }
    }
}

/// The one operator-facing notice for a config home Jack just narrowed (#386, #578 LOW 7).
///
/// `None` unless the home was actually [`ConfigHomePrivacy::Tightened`]: creation is normal,
/// already-private is a no-op, and an EMPTY home is narrowed without a word
/// ([`ConfigHomePrivacy::TightenedEmpty`]) — there was nothing in it for another user to read, so
/// only a home that already held content warrants a line. Every call site (the startup check in
/// `main.rs` and the writers in `session`, `trust`, `tips`, `plugin_cmd`) reports through this so
/// none of them tighten a populated home silently.
#[must_use]
pub fn privacy_notice(privacy: ConfigHomePrivacy, home: &Path) -> Option<String> {
    matches!(privacy, ConfigHomePrivacy::Tightened).then(|| {
        format!(
            "jack: tightened {} to owner-only (0700) — it was group- or world-readable",
            home.display()
        )
    })
}

/// Emit [`privacy_notice`] to stderr when a home was actually narrowed (#578 LOW 7).
///
/// The writer-side counterpart of the startup check in `main.rs` — a home first created by a
/// writer is born 0700, and one that an older Jack left group-readable is narrowed here. A home
/// that already held content is reported, so the operator hears about the mode change instead of
/// finding it silently later; an empty one is narrowed without a word (#578).
pub fn report_tightened(privacy: ConfigHomePrivacy, home: &Path) {
    if let Some(notice) = privacy_notice(privacy, home) {
        eprintln!("{notice}");
    }
}

/// Resolve **the** config home: an explicit `JACK_CONFIG_DIR` (non-empty) if set, else
/// `$HOME/.jack`. Jack has exactly ONE config home — `~/.jack` — so there is no candidate list and
/// no legacy fallback (#153; operator ruling 2026-10-13).
#[must_use]
pub fn resolve_config_home(config_dir: Option<&str>, home: &Path) -> PathBuf {
    match config_dir {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => home.join(JACK_CONFIG_DIR_NAME),
    }
}

/// The mode a Jack-created config home carries: **owner-only** (#386).
///
/// The config home is the parent of every transcript, trust record and ledger Jack writes, so its
/// mode is what keeps them private. Restating `0600` at each of the writers is the shape that
/// decays; one owner-only directory inherits privacy down the whole tree.
pub const CONFIG_HOME_MODE: u32 = 0o700;

/// What [`ensure_private_config_home`] found and did to the config home (#386).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigHomePrivacy {
    /// The home did not exist and was created [`CONFIG_HOME_MODE`].
    Created,
    /// The home existed and was already owner-only.
    AlreadyPrivate,
    /// The home existed group- or world-accessible, held content, and was tightened to
    /// [`CONFIG_HOME_MODE`] — the one case worth a notice (#578).
    Tightened,
    /// The home existed group- or world-accessible but held no entries, so nothing an outsider
    /// could have read was exposed; it is tightened to [`CONFIG_HOME_MODE`] silently (#578).
    TightenedEmpty,
}

/// Ensure the config home exists and is **owner-only** — the ONE choke point (#386).
///
/// A fresh config home is created [`CONFIG_HOME_MODE`] whatever the umask, so nothing created
/// below it is ever born group- or world-readable. An EXISTING home that is group- or
/// world-accessible is tightened to the same mode, and [`ConfigHomePrivacy::Tightened`] is what a
/// caller reports to the operator so a silent mode change is not silent.
///
/// Best-effort by contract: the I/O error is returned for a caller that wants to log it, but no
/// caller may REFUSE a run because of it — this is a permission fix, never a gate.
///
/// # Errors
///
/// The underlying I/O error from creating the directory, reading its metadata, or setting its mode.
pub fn ensure_private_config_home(config_home: &Path) -> std::io::Result<ConfigHomePrivacy> {
    reject_parent_components(config_home)?;
    let existed = match std::fs::symlink_metadata(config_home) {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    if !existed {
        // Created at 0700 by `mkdir(2)` itself (#578): the create-then-chmod pair left a window in
        // which the home existed group- or world-readable before the chmod landed.
        create_dir_all_owner_only(config_home)?;
        return Ok(ConfigHomePrivacy::Created);
    }
    tighten_existing_config_home(config_home)
}

/// Tighten an EXISTING config home that is group- or world-accessible; never create one (#386).
///
/// This is the startup call site: it runs on every path that can write state, but a read-only verb
/// (`takeover session list`, `--dump-*`) must not leave a directory behind that was not there
/// before — several acceptance rows assert exactly that. A missing home means no state was ever
/// written, so creation is left to [`ensure_private_config_home`] at the site that first writes.
///
/// `JACK_CONFIG_DIR` is user-supplied, so the target is checked before its mode is touched (#578):
/// a path with `..` (`~/.jack/..` is `$HOME`), a symlink, a non-directory and a directory owned by
/// another user are all REFUSED with an error instead of being chmodded. The error gates nothing —
/// callers treat tightening as best-effort — but a refused target is never silently narrowed.
///
/// # Errors
///
/// `InvalidInput` for a path that is not a directory Jack may own (see above), or the underlying
/// I/O error from reading the metadata or setting the mode.
pub fn tighten_existing_config_home(config_home: &Path) -> std::io::Result<ConfigHomePrivacy> {
    reject_parent_components(config_home)?;
    let meta = match std::fs::symlink_metadata(config_home) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ConfigHomePrivacy::AlreadyPrivate)
        }
        Err(err) => return Err(err),
    };
    // `symlink_metadata` does not follow a link, so a symlink is refused here rather than having
    // its target narrowed (`chmod` on a path follows the link).
    if !meta.is_dir() {
        return Err(invalid_target(
            config_home,
            "not a plain directory (symlink or non-directory)",
        ));
    }
    if !owned_by_current_user(&meta) {
        return Err(invalid_target(config_home, "not owned by the current user"));
    }
    if meta_mode(&meta) & 0o077 != 0 {
        // An EMPTY home is tightened without a word (#578): there was nothing in it for another
        // user to read, so a notice would only report a mode change on a directory that holds
        // nothing yet. A home that already had entries is the one worth telling the operator about.
        let empty = directory_is_empty(config_home);
        set_mode(config_home, CONFIG_HOME_MODE)?;
        return Ok(if empty {
            ConfigHomePrivacy::TightenedEmpty
        } else {
            ConfigHomePrivacy::Tightened
        });
    }
    Ok(ConfigHomePrivacy::AlreadyPrivate)
}

/// Whether `dir` holds no entries at all (#578).
///
/// An UNREADABLE directory is reported as non-empty: when the contents cannot be observed, the
/// notice is the safe default rather than silence.
fn directory_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false)
}

/// A path this module refuses to touch, with the reason in the error text (#578).
fn invalid_target(path: &Path, why: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("refusing to tighten {}: {why}", path.display()),
    )
}

/// Refuse a path carrying a `..` component (#578).
///
/// `~/.jack/..` resolves to `$HOME`: `metadata` and `set_permissions` would then check and chmod
/// the home directory instead of the config home.
fn reject_parent_components(path: &Path) -> std::io::Result<()> {
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(invalid_target(path, "path contains `..`"));
    }
    Ok(())
}

/// Whether `meta`'s owner is the process's effective uid (#578).
///
/// Unix only: Windows carries a different ownership model, and the mode calls there are no-ops.
#[cfg(unix)]
fn owned_by_current_user(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` takes no argument, has no precondition and cannot fail.
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_current_user(_meta: &std::fs::Metadata) -> bool {
    true
}

/// The permission bits of `meta`, or `0` where the platform has none.
fn meta_mode(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

/// Create `dir` (and any missing ancestor) at [`CONFIG_HOME_MODE`] in the `mkdir` itself (#578).
///
/// `DirBuilderExt::mode(0o700)` is applied by `mkdir(2)` BEFORE the directory is visible, so a
/// watcher cannot traverse it in the create-to-chmod window the old pair left open. The umask can
/// only REMOVE bits from the requested mode, so `0o700` comes out `0o700` whatever the umask.
///
/// # Errors
///
/// The underlying I/O error from creating a directory or reading an existing one.
fn create_dir_all_owner_only(dir: &Path) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => return Err(invalid_target(dir, "path exists and is not a directory")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    if let Some(parent) = dir.parent() {
        create_dir_all_owner_only(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(CONFIG_HOME_MODE);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        // Another writer won the race and made it; fine as long as it IS a directory.
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

/// Write `body` to `path` as an owner-only file, creating the parent chain owner-only too (#578).
///
/// The replacement for a plain `create_dir_all(parent)` + `std::fs::write(path, …)` pair: both of
/// those apply the umask, which is how a secret-bearing settings file landed 0644 under a 0755
/// home. An existing file is opened for truncation and narrowed on the open HANDLE, never by path.
///
/// # Errors
///
/// The underlying I/O error from creating the directories or the file, or from writing `body`.
pub fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // Read first, so a later report can tell whether this write MERGED a command's content in
    // (#929 point 7): the digest of what stood here is the only trace of that.
    let read = std::fs::read(path).ok();
    note_own_write(path, read.as_deref(), body);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_dir_all_owner_only(parent)?;
        }
    }
    let mut file = open_private_truncate(path)?;
    file.write_all(body)
}

/// The most of a body that is kept, so a later report can still show what Jack's own write replaced.
const OWN_BODY_CAP: usize = 256 * 1024;

/// How many own writes are remembered. Only a path that can be WATCHED is recorded at all, so this is
/// a backstop for a pathological tree rather than the ordinary bound (#950).
pub const MAX_OWN_WRITES: usize = 256;

/// Whether `path` can ever appear in the effect check's watched set (#950).
///
/// The config writer is a general one — eleven call sites over seven files — and almost nothing it
/// writes is a policy path: every elided tool result spills a NEW `narrow-<sess>-<serial>.txt` under
/// the config home, one more key per result for the life of the process, each holding that result's
/// full capped body. Recording those made the map grow without bound and be deep-cloned around every
/// shell call — and, until #961, one entry per spilled result could evict the entry for a watched
/// file. What can be watched is the four settings files, the two MCP configs, the trust record, and
/// the immediate children of the policy directories — so a path is worth recording when its own
/// NAME is one of those files, or its PARENT is one of those directories.
///
/// A name test, not a resolved comparison: the writer runs before the parents are known to exist and
/// has to stay cheap. Recording a path that turns out unwatched costs one entry; missing one that can
/// be watched would report the operator's own edit.
fn can_be_watched(path: &Path) -> bool {
    const POLICY_NAMES: [&str; 6] = [
        "settings.json",
        "settings.local.json",
        "managed-settings.json",
        "mcp.json",
        ".mcp.json",
        TRUST_RECORD_NAME,
    ];
    const POLICY_DIRS: [&str; 4] = ["plugin", "plugins", "hooks", "guards"];
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| POLICY_NAMES.contains(&name))
    {
        return true;
    }
    // The PARENT only, and no ancestor at all (#961 point 1). The watch side lists each policy
    // directory one level deep and never walks it, so a file twenty levels inside an installed
    // plugin was recorded here while nothing ever looked for it — and each one took a slot from
    // [`MAX_OWN_WRITES`], so a big plugin install could push out the entry for `settings.json` and
    // the operator's own later write came back reported as foreign. Same rule on both sides now.
    path.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| POLICY_DIRS.contains(&name))
}

/// What Jack last did to one of its own policy paths.
///
/// A bare per-path COUNT was not enough (#929 point 7): while a permission prompt is up any command
/// a shell call has running writes the same file in that window, and the count moved for Jack's
/// write, so the model's part was swallowed. What Jack wrote is recorded instead, and the change is
/// only Jack's if the file ends up holding exactly that.
#[derive(Clone, Default)]
pub struct OwnWrite {
    /// A monotonic stamp, so a reader that snapshotted before can tell Jack wrote at all since.
    pub stamp: u64,
    /// Digest of the content Jack read just before writing, when its writer reads first.
    pub read: Option<u64>,
    /// Digest of whatever Jack had written here BEFORE this write, if anything.
    pub previous: Option<u64>,
    /// Digest of the content Jack wrote.
    pub written: u64,
    /// The content itself while it is small, so a report can keep Jack's version rather than the
    /// stale one from before the call.
    pub body: Option<std::sync::Arc<[u8]>>,
}

/// Every own write so far in this process, by absolute path.
static OWN_WRITES: Mutex<BTreeMap<PathBuf, std::sync::Arc<OwnWrite>>> = Mutex::new(BTreeMap::new());

/// The stamp source. One counter for all paths, so "moved" is a comparison of two numbers.
static OWN_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A cheap content fingerprint. Not cryptographic: it only ever decides `same or not` between two
/// buffers, and nothing else rests on it.
#[must_use]
pub fn content_digest(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Tell the effect check (#929 layer B) that Jack itself is about to write `path`.
///
/// A permission the operator just granted, a `/config` change and the workspace trust record are
/// Jack's OWN writes, not a finding: without this, a shell call that a permission prompt overtook
/// would tell the model to stop for the operator's own action.
///
/// Keyed by PATH, so one of Jack's own writes does not mask a different file moving in the same
/// window, and by CONTENT, so a command that wrote the same file in between is not masked either.
/// `read` is what the writer saw before it wrote — a writer that merged the command's content in
/// passes a digest that is neither what it wrote last nor what stood before the call, and that is
/// the one case the end state cannot show.
pub fn note_own_write(path: &Path, read: Option<&[u8]>, body: &[u8]) {
    let key = absolute(path);
    // Only what can be watched is recorded (#950): the general writer is used for spills and ledgers
    // too, and one entry per elided result was unbounded memory for a path nothing watches.
    if !can_be_watched(&key) {
        return;
    }
    let Ok(mut map) = OWN_WRITES.lock() else {
        return;
    };
    let previous = map.get(&key).map(|entry| entry.written);
    // Bounded: evict the oldest other entry once the limit is reached. A dropped entry means the
    // reader finds no own-write for that path and reports the change — a report too many, which is
    // the safe direction, never a silent one.
    if map.len() >= MAX_OWN_WRITES && !map.contains_key(&key) {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, entry)| entry.stamp)
            .map(|(path, _)| path.clone())
        {
            map.remove(&oldest);
        }
    }
    let stamp = OWN_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    map.insert(
        key,
        std::sync::Arc::new(OwnWrite {
            stamp,
            read: read.map(content_digest),
            previous,
            written: content_digest(body),
            body: (body.len() <= OWN_BODY_CAP).then(|| std::sync::Arc::from(body)),
        }),
    );
}

/// What Jack has written, for a reader that takes one snapshot before and compares after.
///
/// The values are `Arc`s, so this snapshot copies a refcount per path and never a body (#950).
#[must_use]
pub fn own_writes() -> BTreeMap<PathBuf, std::sync::Arc<OwnWrite>> {
    OWN_WRITES.lock().map(|map| map.clone()).unwrap_or_default()
}

/// `path` made absolute against the process cwd, so a relative spelling and an absolute one are the
/// same key. Falls back to the word itself if the cwd cannot be read.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Open `path` for writing, creating it owner-only and truncating an existing one (#578).
///
/// The handle-based sibling of [`write_private`] for a caller that streams to the file (a monitor
/// log, an atomic-write temp file). `mode` applies at creation; an existing file is narrowed on
/// the HANDLE, never by path.
///
/// # Errors
///
/// The underlying I/O error from opening the file.
pub fn open_private_truncate(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
        // #578 LOW 6: a symlink at the target path would redirect the open elsewhere. On unix we
        // refuse to follow one outright rather than narrow its target.
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    narrow_handle(&file);
    Ok(file)
}

/// Narrow an open file's HANDLE to [`PRIVATE_FILE_MODE`] (#578).
///
/// On the handle, not the path: `std::fs::set_permissions(path, …)` follows a symlink and races a
/// replacement, so a pre-existing symlink at the path would get its TARGET chmod-ed. Best-effort:
/// `mode` applied at creation is already right for a fresh file.
fn narrow_handle(file: &std::fs::File) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(PRIVATE_FILE_MODE));
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
}

/// The mode a Jack-created private FILE carries: owner read/write only (#386).
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// Set `path`'s mode where the platform has mode bits, and do nothing where it does not.
///
/// Windows carries the user's own DACL under `%APPDATA%`; mapping `0600` onto an ACL would be a
/// different, unmeasured mechanism, so the call is a no-op there rather than a wrong claim.
///
/// # Errors
///
/// The underlying I/O error from setting the permissions.
pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Open `path` for appending, creating it owner-only and narrowing one that already exists.
///
/// Defence in depth for the session transcript (#386): the config home is already `0700`, so the
/// directory is what carries the guarantee; this restates it on the FILE in case a transcript
/// written before #386 is still `0644`.
///
/// The narrowing goes through the open handle (#578), never `set_mode(path, …)`: the path form
/// follows a symlink, so a pre-existing link at a transcript path would have its TARGET chmod-ed.
///
/// # Errors
///
/// The underlying I/O error from opening the file.
pub fn open_private_append(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
        // #578 LOW 6: a symlink at the target path would redirect the open elsewhere. On unix we
        // refuse to follow one outright rather than narrow its target.
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    // `mode` applies at CREATION only, so an existing transcript keeps its old bits until now.
    narrow_handle(&file);
    Ok(file)
}

/// Create `path` exclusively (`create_new`) owner-only — the atomic-write temp file (#386).
///
/// # Errors
///
/// The underlying I/O error from creating the file, including
/// [`std::io::ErrorKind::AlreadyExists`] when `path` is already taken.
pub fn open_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
        // #578 LOW 6: a symlink at the target path would redirect the open elsewhere. On unix we
        // refuse to follow one outright rather than narrow its target.
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Create `dir` (and any missing ancestor) **owner-only**, whatever the umask (#386).
///
/// The second choke point, for a writer that creates a SUBDIRECTORY rather than the config home
/// itself (`<config-home>/dynmem`, `/debug`, `/sessions`, `/ledger`). A plain `create_dir_all(dir)`
/// creates every missing ancestor — including the config home — at the umask's 0755, so the whole
/// tree is world-readable even though no file inside it is. This narrows every directory it
/// created, the config home among them, to [`CONFIG_HOME_MODE`].
///
/// Best-effort by contract, like [`ensure_private_config_home`]: a permission fix, never a gate.
///
/// # Errors
///
/// The underlying I/O error from creating the directory or setting a created directory's mode.
pub fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    // Each directory is created at 0700 by `mkdir(2)` itself, so nothing this call creates is ever
    // visible group- or world-readable, and an existing ancestor above the config home — `$HOME` —
    // is never touched (only a missing directory is created) (#578).
    create_dir_all_owner_only(dir)
}

/// Jack's managed *content* directory (skills/agents/commands), under `/etc/jack`.
#[must_use]
pub fn managed_content_dir() -> PathBuf {
    PathBuf::from(MANAGED_CONTENT_DIR)
}

/// The *shape* of Jack's env lookup: the first key that is set (and non-empty), left to right —
/// e.g. `["JACK_MODEL"]`.
///
/// Pure with respect to the process environment: the caller supplies `get`, so this is testable
/// and reads no environment itself.
pub fn first_set<F>(get: F, keys: &[&str]) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    keys.iter()
        .find_map(|key| get(key).filter(|value| !value.is_empty()))
}

/// The env name for the provider **base URL** (plan §4.4): `JACK_BASE_URL`. The legacy
/// vendor-prefixed fallbacks were removed (#153 class 2; operator ruling 2026-10-13). The wire
/// vocabulary itself stays the Messages protocol (see issue #130's keep-list).
pub const BASE_URL_KEYS: &[&str] = &["JACK_BASE_URL"];
/// The env name for the provider **API key** (plan §4.4): `JACK_API_KEY` (legacy fallbacks
/// removed, #153 class 2).
pub const API_KEY_KEYS: &[&str] = &["JACK_API_KEY"];
/// The env name for the **model** (plan §4.4): `JACK_MODEL` (legacy fallbacks removed, #153
/// class 2).
pub const MODEL_KEYS: &[&str] = &["JACK_MODEL"];
/// The env name for the **`sonnet` model alias** (#674): `JACK_DEFAULT_SONNET_MODEL`.
///
/// An aliased `model:` on a sub-agent resolves through these, one name per alias, exactly as every
/// other knob is Jack's own. Vendor-namespaced equivalents are **not** read: a shared name lets an
/// unrelated tool's profile decide what Jack runs (#153 class 2), which is the same defect #207
/// measured for the brain's URL.
pub const SONNET_MODEL_KEYS: &[&str] = &["JACK_DEFAULT_SONNET_MODEL"];
/// The env name for the **`opus` model alias** (#674): `JACK_DEFAULT_OPUS_MODEL`. See
/// [`SONNET_MODEL_KEYS`] for why the name is Jack's own.
pub const OPUS_MODEL_KEYS: &[&str] = &["JACK_DEFAULT_OPUS_MODEL"];
/// The env name for the **`haiku` model alias** (#674): `JACK_DEFAULT_HAIKU_MODEL`. See
/// [`SONNET_MODEL_KEYS`] for why the name is Jack's own.
pub const HAIKU_MODEL_KEYS: &[&str] = &["JACK_DEFAULT_HAIKU_MODEL"];
/// The env name for the **config dir**: `JACK_CONFIG_DIR` (the legacy vendor fallback was
/// removed, #153 class 2).
pub const CONFIG_DIR_KEYS: &[&str] = &["JACK_CONFIG_DIR"];
/// The env name for the provider **adapter** (#206 MR2): `JACK_PROVIDER`, one of the adapter
/// names (the Messages-wire adapter is the default when unset). Jack's
/// own name, like every other knob.
pub const PROVIDER_KEYS: &[&str] = &["JACK_PROVIDER"];
/// The env name for the **SAGE node URL opt-in** (plan §4.4; #207): `JACK_SAGE_URL`. Pointing
/// Jack at an external SAGE node is a deliberate act by someone configuring *Jack*, so it is
/// Jack's own name like every other knob.
///
/// `SAGE_API_URL` is deliberately **NOT** a fallback and is never read. It is a name
/// another tool's profile exports for its own node, so a shared name means an unrelated
/// tool's profile can silently redirect Jack's brain — the #153 class-2 vendor-shared-name defect
/// (#207). Reading it is what let Jack answer from another tool's store while every output looked
/// right.
pub const SAGE_URL_KEYS: &[&str] = &["JACK_SAGE_URL"];
/// The env name for the **memory switch** (#726): `JACK_MEMORY`, one of `managed` (the default),
/// `remote` or `off`.
///
/// This is the ONE switch that says how a session relates to long-term memory and to the judge that
/// governs it. It exists because there was no supported way to run Jack without its managed SAGE
/// node and local judge: a sandbox that forbids the node had no way to say so, so every absence
/// looked like a fault instead of a choice.
pub const MEMORY_KEYS: &[&str] = &["JACK_MEMORY"];

/// How this session relates to SAGE and its judge (#726).
///
/// Three arms, and the names are the ones an operator types: an absent switch is [`Self::Managed`],
/// so every install that never heard of this behaves exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryMode {
    /// Default: Jack's OWN managed SAGE node — attach if it is listening, else start it — and the
    /// local judge the node provisions.
    Managed,
    /// `JACK_MEMORY=remote`: use the node named by `JACK_SAGE_URL` and **never** start or provision
    /// anything locally. The ownership check is unchanged: a configured node that cannot be proven
    /// Jack's own is still refused loudly, never read silently (#207).
    Remote,
    /// `JACK_MEMORY=off`: no node, no judge, no SAGE recall and no SAGE write. The transcript tier
    /// may still use `JACK_EMBED_URL` — it is a separate tier with its own switch.
    Off,
}

impl MemoryMode {
    /// The word this arm is selected by (and prints as).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Remote => "remote",
            Self::Off => "off",
        }
    }
}

/// Resolve the switch from its raw env value: the arm, plus the line to say about it (if any).
///
/// Pure, so the rule is a test rather than something only a launch can exercise — the same shape as
/// `resolve_memory_tier` in `jack-cli`'s `sage` module and `recall_dedupe_enabled_from` in
/// `jack-sage`.
///
/// Only an explicit, readable value selects a non-default arm. An unset variable, an explicit
/// `managed`, and an UNREADABLE value are all the default: a typo in the *disabling* direction
/// fails invisibly, so it must never be able to switch a whole backend off. The unreadable case
/// still returns a line, because silence about a typo is the other failure.
#[must_use]
pub fn resolve_memory_mode(raw: Option<&str>) -> (MemoryMode, Option<String>) {
    let Some(value) = raw else {
        return (MemoryMode::Managed, None);
    };
    let trimmed = value.trim();
    // #923: the falsy spellings select the SAME arm as `off` — they are not unreadable values. The
    // arms are words, so an operator reaches for the numeric form, and `0` is the token this crate's
    // own switches already read as falsy (`cap_escape_enabled`). Read as unreadable, `0` left memory
    // MANAGED and bypassed every `off` guard in `jack-cli`: the session spawned the SAGE node and its
    // watchdog it was told not to run, and both outlived it. The notice names the value it read, so
    // an operator who typed `0` is not told about a value they did not use.
    if trimmed.eq_ignore_ascii_case("off")
        || matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "false" | "no")
    {
        return (
            MemoryMode::Off,
            Some(format!(
                "{}=off: this session runs with NO SAGE node, NO local judge and no SAGE recall \
                 or write — the operator stated that, so it is a choice and not a breakage. \
                 `jack vitals` reports memory OFF by request. The transcript tier is unaffected \
                 (it uses JACK_EMBED_URL). Set {}=(managed|remote) to restore the tier.",
                MEMORY_KEYS[0], MEMORY_KEYS[0]
            )),
        );
    }
    if trimmed.eq_ignore_ascii_case("remote") {
        return (
            MemoryMode::Remote,
            Some(format!(
                "{}=remote: memory runs against the node named by JACK_SAGE_URL and this session \
                 never starts or provisions one locally — no managed node, no managed judge.",
                MEMORY_KEYS[0]
            )),
        );
    }
    if trimmed.eq_ignore_ascii_case("managed") {
        return (MemoryMode::Managed, None);
    }
    (
        MemoryMode::Managed,
        Some(format!(
            "warning: {}=`{value}` is not a value this build reads (accepted: managed, remote, \
             off), so memory stays MANAGED. A switch that cannot be read must never silently \
             remove a backend; set {}=off if that is what you meant.",
            MEMORY_KEYS[0], MEMORY_KEYS[0]
        )),
    )
}

/// The switch as the current process resolves it. Reads the environment once per call site.
#[must_use]
pub fn memory_mode() -> MemoryMode {
    resolve_memory_mode(env_first_set(MEMORY_KEYS).as_deref()).0
}

/// The launch line for the switch, or `None` on the unchanged default (#726).
#[must_use]
pub fn memory_mode_notice() -> Option<String> {
    resolve_memory_mode(env_first_set(MEMORY_KEYS).as_deref()).1
}

/// Where the system prompt rides the request (#826).
///
/// Two arms, and the ONLY reason the non-default one exists: a backend can ignore a client system
/// turn outright, and no prompt wording fixes a message the server never reads. It is a *placement*
/// switch — the system TEXT is untouched either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPlacement {
    /// Default: a `{"role":"system"}` message, exactly as sent today (byte-identical).
    System,
    /// The system text becomes a delimited prefix of the request's FIRST user message instead.
    User,
}

impl SystemPlacement {
    /// The word this arm is selected by.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
}

/// Resolve the placement from its raw env value.
///
/// Pure, so the rule is a test rather than only a launch. Only an explicit `user` moves the prompt;
/// **unset, blank, `system`, and any unparsable value are all [`SystemPlacement::System`]**, which
/// is today's body byte for byte. A typo therefore fails toward "unchanged", never toward a
/// silently re-shaped prompt.
#[must_use]
pub fn resolve_system_placement(raw: Option<&str>) -> SystemPlacement {
    match raw {
        Some(value) if value.trim().eq_ignore_ascii_case("user") => SystemPlacement::User,
        _ => SystemPlacement::System,
    }
}

/// The per-model default placement from the #826 harness results (#372).
///
/// `user` wins on Qwen4 and DeepSeek V4.x; `system` on Qwen3.6; a model the harness did not name
/// keeps today's placement (`system`). Pure, so the mapping is a test rather than a launch.
#[must_use]
pub fn default_system_placement_for_model(model: &str) -> SystemPlacement {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("qwen4")
        || lower.contains("qwen-4")
        || lower.contains("qwen_4")
        || lower.contains("qwen 4")
        || (lower.contains("deepseek") && lower.contains("v4"))
    {
        SystemPlacement::User
    } else {
        SystemPlacement::System
    }
}

/// Resolve the placement for a model: an explicit env value wins, else the per-model default.
///
/// `raw` is `JACK_SYSTEM_PLACEMENT` as [`env_first_set`] read it. An explicit `user`/`system`
/// is honoured verbatim; absent, blank or unparsable falls through to
/// [`default_system_placement_for_model`].
#[must_use]
pub fn resolve_system_placement_for_model(raw: Option<&str>, model: &str) -> SystemPlacement {
    if let Some(value) = raw {
        let value = value.trim();
        if value.eq_ignore_ascii_case("user") {
            return SystemPlacement::User;
        }
        if value.eq_ignore_ascii_case("system") {
            return SystemPlacement::System;
        }
    }
    default_system_placement_for_model(model)
}

/// The placement as the current process resolves it (`JACK_SYSTEM_PLACEMENT`).
///
/// Read at request-build time rather than once per session: the request builder is a pure function
/// of the [`crate::request`] it is handed plus the environment, and a byte-stable prefix (no
/// counter, timestamp or tool list in it) makes a mid-session flip harmless.
#[must_use]
pub fn system_placement() -> SystemPlacement {
    resolve_system_placement(env_first_set(SYSTEM_PLACEMENT_KEYS).as_deref())
}

/// The placement for a **named model** as the current process resolves it (#372): an explicit
/// `JACK_SYSTEM_PLACEMENT` wins, else the per-model default from the harness results.
#[must_use]
pub fn system_placement_for(model: &str) -> SystemPlacement {
    resolve_system_placement_for_model(env_first_set(SYSTEM_PLACEMENT_KEYS).as_deref(), model)
}

/// The env name for the **embedding endpoint** used by the dynamic-memory transcript tier
/// (`POST /v1/embeddings`): `JACK_EMBED_URL`. Jack's own name (#153 class 2) — never a
/// vendor-shared or tool-shared one (#207 is what happens when we break that rule). **Absent is a
/// valid state**: the embedding tier fails **open** to token-overlap scoring, never a failed turn.
pub const EMBED_URL_KEYS: &[&str] = &["JACK_EMBED_URL"];
/// The env name for the **embedding model**: `JACK_EMBED_MODEL` (Jack's own name, #153 class 2).
pub const EMBED_MODEL_KEYS: &[&str] = &["JACK_EMBED_MODEL"];
/// The env name for the **embedding endpoint's API key** (#475): `JACK_EMBED_API_KEY`. Jack's own
/// name (#153 class 2), the sibling of [`JUDGE_API_KEY_KEYS`] — a key for ONE service, never a
/// shared vendor name. When set it is sent to a remote embedder as
/// `Authorization: Bearer <key>`; the loopback `llama-server` the install ships never needs it.
///
/// This value is a SECRET and is held as a [`Secret`] everywhere it travels, so it cannot be
/// printed by accident: the tier/report lines, the node sentinel record, every error string and
/// any `Debug` output render a fixed placeholder instead of the key (#475).
pub const EMBED_API_KEY_KEYS: &[&str] = &["JACK_EMBED_API_KEY"];
/// The env name for the **embedder's context window in tokens** (#811): `JACK_EMBED_MAX_TOKENS`.
/// Jack's own name (#153 class 2). The window a transcript chunk is cut to before it is sent for a
/// vector — text past the window can never be embedded and the endpoint answers HTTP 400 for it.
///
/// **Opt-in**: unset means the window is *learned* from that 400 once, so an operator need not know
/// their embedder's window. Set it to skip the learning request and pin the number.
pub const EMBED_MAX_TOKENS_KEYS: &[&str] = &["JACK_EMBED_MAX_TOKENS"];

/// The env name for the **remote reranker endpoint** (#676): `JACK_RERANK_URL`. Jack's own name
/// (#153 class 2). **Opt-in only**: absent means today's behaviour is untouched — no remote
/// reranker is probed and no local engine behaves any differently. When set (to a non-empty
/// value) Jack starts **no local reranking engine** and hands the node this endpoint instead, so
/// one remote reranker can serve many per-user nodes (the downstream deployment shape).
///
/// The value is a BASE URL (`http://host:8082`), never a `/v1/rerank` path: the node appends the
/// path, and `jack_sage::configured_rerank_target` normalises a supplied path away rather than
/// letting it become `.../v1/rerank/v1/rerank`.
pub const RERANK_URL_KEYS: &[&str] = &["JACK_RERANK_URL"];
/// The env name for the **remote reranker's model label** (#676): `JACK_RERANK_MODEL`. Jack's own
/// name (#153 class 2). Sent to the remote as `model` and recorded so the node's read-back can be
/// compared against it. Optional: when unset the endpoint's own label is used.
pub const RERANK_MODEL_KEYS: &[&str] = &["JACK_RERANK_MODEL"];
/// The env name for the **remote reranker's dialect** (#676): `JACK_RERANK_KIND`. Jack's own name
/// (#153 class 2). Accepts `tei` (a TEI-shaped `POST /rerank` answering a bare
/// `[{index,score}]` array) or `llamacpp` (llama.cpp's `POST /v1/rerank` answering
/// `{results:[{index,relevance_score}]}`). **Default `llamacpp`**, so every install that set only
/// `JACK_RERANK_URL` keeps the dialect #676 shipped with. The dialect is threaded to the node as
/// `SAGE_RERANK_KIND`, used by Jack's own reachability probe, and persisted by the node-operator
/// save — all three must agree or the node would parse a healthy answer as a broken one.
pub const RERANK_KIND_KEYS: &[&str] = &["JACK_RERANK_KIND"];
/// The env name for the **remote reranker's API key** (#676): `JACK_RERANK_API_KEY`. Jack's own
/// name (#153 class 2), the sibling of [`EMBED_API_KEY_KEYS`] and [`JUDGE_API_KEY_KEYS`] — a key
/// for ONE service, never a shared vendor name.
///
/// This value is a SECRET and is held as a [`Secret`] everywhere it travels, so it cannot be
/// printed by accident: every tier/report line, the node sentinel record, every error string and
/// any `Debug` output render a fixed placeholder instead of the key (#475).
///
/// **Scope, stated honestly (#676 note 35162):** this key authenticates Jack's OWN reachability
/// probe of the remote. SAGE has no `SAGE_RERANK_API_KEY` in this tree, so the node itself is not
/// handed a credential — a keyed remote that the node must authenticate to is not yet supported.
/// Jack WARNS when a key is set rather than pretending the node can use it.
pub const RERANK_API_KEY_KEYS: &[&str] = &["JACK_RERANK_API_KEY"];

/// The ONE canonical namespace for the gte-Qwen2 1.5B embedding space (#475).
///
/// Measured, not assumed: the fleet host serves `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop's
/// `llama-server` serves the Q8_0 GGUF as `gte-Qwen2-1.5B-instruct`, and the two agree at cosine
/// 0.999+ on plain text (#475 notes 24991/25004). They are the SAME space, so they must share ONE
/// namespace — otherwise a vector written by the remote would never match a locally embedded query
/// and recall would silently split in two.
///
/// It lives in `jack-config` because that is the only crate **both** sides depend on: `jack-sage`
/// stamps the recall space with it, and `jack-dynmem` namespaces stored chunks with it. One
/// declaration, so the writer and the reader cannot drift.
pub const CANONICAL_GTE_NAMESPACE: &str = "gte-Qwen2-1.5B-instruct";

/// The model stems **measured** to be the same 1536-dim space as
/// [`CANONICAL_GTE_NAMESPACE`] (#475).
///
/// An explicit list, not a pattern. A quantization tag is a *shape* that a different fine-tune can
/// share — `gte-Qwen2-1.5B-instruct-v2-chat` is dash-separated too, and it is a different space.
/// Merging it would score incomparable vectors, and that corruption is SILENT, where a split is
/// loud and fixable. So a stem joins this table only by being measured and named here, and
/// anything absent stays its own namespace. Extending it means measuring, not guessing.
pub const GTE_SAME_SPACE_MODELS: &[&str] = &[
    CANONICAL_GTE_NAMESPACE,
    // The Q8_0 GGUF this laptop's `llama-server` serves; measured at cosine 0.999+ vs the fleet host.
    "gte-Qwen2-1.5B-instruct-Q8_0",
];

/// Map a producing model name onto the **canonical namespace** of the embedding space it belongs
/// to (#475).
///
/// Two normalisations, both narrow and named:
/// - a leading org/user segment is dropped (`org/model` → `model`): the fleet host's vLLM serves the
///   HuggingFace id, the laptop's `llama-server` the bare name;
/// - a stem listed in [`GTE_SAME_SPACE_MODELS`] maps to it — the measured same-space list, so the
///   Q8_0 GGUF stays in the same space as the canonical name.
///
/// Every other model is its own namespace, verbatim: this table is the measured-interchangeability
/// list, not a guess, and an unlisted model must never be silently merged with another space.
#[must_use]
pub fn canonical_namespace(model: &str) -> String {
    let model = model.trim();
    let stem = model.rsplit('/').next().unwrap_or(model);
    if GTE_SAME_SPACE_MODELS.contains(&stem) {
        return CANONICAL_GTE_NAMESPACE.to_string();
    }
    stem.to_string()
}

/// A secret read from the environment (an API key) that **cannot be printed**.
///
/// `Debug` renders a fixed placeholder, and there is deliberately no `Display` impl, so the value
/// can only leave this type through [`Secret::expose`] — the one place a caller states that it is
/// about to put the secret on the wire. A struct that holds one can therefore keep deriving
/// `Debug` (a config, a probe candidate) without leaking it (#475).
///
/// `PartialEq`/`Eq` compare the bytes so two secrets with the same value are equal; that is a
/// value comparison and renders nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a value as a secret.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Read a secret from the environment through `keys`, treating absent and empty alike: an
    /// empty key is **no key**, never an empty `Authorization` header.
    #[must_use]
    pub fn from_env(keys: &[&str]) -> Option<Self> {
        env_first_set(keys)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(Self)
    }

    /// The secret itself. Call this only where the value is about to be SENT (a request header),
    /// never to build a log line, an error, or a record.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the secret is empty — an empty key is "no key".
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A fixed placeholder — never a length or a prefix: either would narrow a guess.
        f.write_str("<redacted>")
    }
}
/// The env name for the **dynmem debug-sink master switch** (#225): `JACK_DYN_MEM_DEBUG`. Jack's
/// own name (#153 class 2). Any explicit truthy value (`1`/`true`/`yes`/`on`, case-insensitive)
/// turns the sink on; absent, falsy, or unrecognized is off. The switch is inert **without** a
/// file ([`DYN_MEM_DEBUG_FILE_KEYS`]) — Jack's sink is a file or nothing, never stdout/stderr,
/// because a diagnostic on a TUI-owned terminal is either swallowed or painted into the screen.
pub const DYN_MEM_DEBUG_KEYS: &[&str] = &["JACK_DYN_MEM_DEBUG"];
/// The env name for the **dynmem debug-sink file** (#225): `JACK_DYN_MEM_DEBUG_FILE`. When set to
/// a non-empty path, diagnostics are **appended** to it through the sink's own handle and
/// stdout/stderr are never written (the TUI-immune property). Jack's own name (#153 class 2).
pub const DYN_MEM_DEBUG_FILE_KEYS: &[&str] = &["JACK_DYN_MEM_DEBUG_FILE"];
/// The env name for the **active-thread tier switch** (#221): `JACK_DYN_MEM_THREAD`. Jack's own
/// name (#153 class 2). Unlike every other dynmem switch this one is **default ON**: absent counts
/// as enabled, and only an explicit falsy value (`0`/`false`/`no`/`off`, case-insensitive) turns it
/// off. An empty value is treated as unset (still on). The tier is **fail-open** — with no
/// reachable judge it is a quiet no-op, never an error on the turn path.
pub const DYN_MEM_THREAD_KEYS: &[&str] = &["JACK_DYN_MEM_THREAD"];
/// The env name for the **working-memory groups** switch (#221 slice 8, ledger #228 trio
/// `13d31e79`/`00e3795e`/`e7c20c97`): `JACK_DYN_MEM_THREAD_GROUPS`. Jack's own name (#153 class 2).
/// Like [`DYN_MEM_THREAD_KEYS`] it is
/// **default ON**: absent counts as enabled, and only an explicit falsy value (`0`/`false`/`no`/
/// `off`, case-insensitive) opts out; an empty value is treated as unset (still on). Groups act only
/// when the thread tier itself is on, and fall back to the flat tier when no head has been
/// classified — so with the flag off the injection is **byte-identical** to the flat tier.
pub const DYN_MEM_THREAD_GROUPS_KEYS: &[&str] = &["JACK_DYN_MEM_THREAD_GROUPS"];
/// The env name for the **query-expansion** switch (#222): `JACK_DYN_MEM_QEXPAND`. Jack's own name
/// (#153 class 2). **Default ON**: absent counts as enabled, and only an explicit falsy value
/// (`0`/`false`/`no`/`off`, case-insensitive) opts out; an empty value is treated as unset (still
/// on). Expansion only ever **adds** transcript hits (the live cue plus each pinned objective,
/// unioned and de-duped); decisions recall stays on the live cue, so a flag-off build is
/// **byte-identical** to today.
pub const DYN_MEM_QEXPAND_KEYS: &[&str] = &["JACK_DYN_MEM_QEXPAND"];
/// The env name for the **report-back gate** switch (#223): `JACK_DYN_MEM_REPORTBACK`. Jack's own
/// name (#153 class 2). **Default ON**: absent counts as enabled, and only an explicit falsy
/// value (`0`/`false`/`no`/`off`, case-insensitive) opts out; an empty value is treated as unset
/// (still on). The gate forces **exactly one** extra turn when a turn was driven by a finished
/// background *work* report and the model's final message did not report the outcome — and it is
/// **fail-open**: with the flag off, or no reachable judge, it is a quiet no-op and the turn path
/// is byte-identical to today.
pub const DYN_MEM_REPORTBACK_KEYS: &[&str] = &["JACK_DYN_MEM_REPORTBACK"];
/// The env name for the **sufficiency gate** switch (#549): `JACK_DYN_MEM_SUFFICIENCY_GATE`.
/// Jack's own name (#153 class 2). **Default OFF** — the opposite of [`DYN_MEM_THREAD_KEYS`] and
/// its siblings, and deliberately so. Those switches select among behaviours the tree already
/// trusts; this one changes **what the model is shown**: a fold that today always commits is
/// instead refused when the judge says the recalled context cannot answer the cue. A flag that can
/// withhold context must win an A/B before it is on for anyone, so absent means off and only an
/// explicit truthy value arms it.
pub const DYN_MEM_SUFFICIENCY_GATE_KEYS: &[&str] = &["JACK_DYN_MEM_SUFFICIENCY_GATE"];
/// The env name for the **cue-less bound** switch (#707): `JACK_DYN_MEM_CUELESS_BOUND`.
///
/// Over budget with no cue to recall against, the request is exactly the history, so nothing bounds
/// it and it grows to the window. Arming this caps the verbatim tail to the same token cap a fold
/// uses and lets the older history out of the request **without** a recalled attachment. **ON by
/// default** (#76); an explicit falsy value is the opt-out and restores the byte-identical pre-#707
/// request.
pub const DYN_MEM_CUELESS_BOUND_KEYS: &[&str] = &["JACK_DYN_MEM_CUELESS_BOUND"];
/// The env name for the **judge endpoint** (#221/#224): `JACK_JUDGE_URL`. The judge is Jack's own
/// client for a local calibrated-yes/no service; Jack uses its own name (#153 class 2) rather than
/// the service's `HUNCH_URL`, and defaults to the service's loopback address when unset.
/// **Fail-open**: an unreachable judge is a quiet no-op, never an error on the turn path.
pub const JUDGE_URL_KEYS: &[&str] = &["JACK_JUDGE_URL"];
/// The env name for the **judge model override**: `JACK_JUDGE_MODEL`. Unset means the judge service
/// uses its own configured default (the session's own model). Jack's own name (#153 class 2).
pub const JUDGE_MODEL_KEYS: &[&str] = &["JACK_JUDGE_MODEL"];
/// The env name for the **judge API key**: `JACK_JUDGE_API_KEY`. Only needed when the judge listens
/// beyond localhost; sent as a `Bearer` token. Jack's own name (#153 class 2).
pub const JUDGE_API_KEY_KEYS: &[&str] = &["JACK_JUDGE_API_KEY"];
/// The env name for the **library judge child entry point** (#224): `JACK_JUDGE_CHILD`. A **path**
/// only — provisioning supplies an installed executable; all *behavioural* configuration (the model,
/// the locked release ref) lives in the managed config file, never in env vars. Unset means no child
/// is provisioned and the library mode is fail-open absent.
pub const JUDGE_CHILD_KEYS: &[&str] = &["JACK_JUDGE_CHILD"];
/// The env name for the **library judge managed config path** (#224): `JACK_JUDGE_MANAGED_CONFIG`.
/// A **path** only. The child is spawned with `--config <path>`; env-only configuration is the trap
/// #224 already paid for (it silently falls back to a low-accuracy single-token mode).
pub const JUDGE_MANAGED_CONFIG_KEYS: &[&str] = &["JACK_JUDGE_MANAGED_CONFIG"];
/// The env name for the **library judge provision manifest path** (#224): `JACK_JUDGE_MANIFEST`.
/// A **path** only. The manifest records the child release `ref` resolved at provision time plus an
/// offline `fallback_ref`; Jack reads it for the release-lock precedence and never performs network
/// provisioning itself (the #202 launch-safety note).
pub const JUDGE_MANIFEST_KEYS: &[&str] = &["JACK_JUDGE_MANIFEST"];
/// The env name for the **automatic Hunch judge-provider selection** (#562 piece B):
/// `JACK_JUDGE_PROVIDER_AUTO`. Jack's own name (#153 class 2). **Default OFF**: absent, blank,
/// falsy, or an unrecognized value keeps today's spawn exactly as it is — the probe-driven mode
/// selection is off, no provider fragment is injected, and the child's environment is
/// **byte-identical**. Only an explicit truthy value (`1`/`true`/`yes`/`on`, case-insensitive)
/// turns it on. The flag gates a *selection*, not a behaviour: the judge stays fail-open on every
/// path either way.
pub const JUDGE_PROVIDER_AUTO_KEYS: &[&str] = &["JACK_JUDGE_PROVIDER_AUTO"];
/// The env name for the **system-prompt placement** (#826): `JACK_SYSTEM_PLACEMENT`, one of
/// `system` (the default) or `user`. Jack's own name (#153 class 2).
///
/// The switch exists because a backend can ignore the client's system turn outright — the reported
/// Qwen4 behaviour — and no prompt wording fixes a message the server never reads. `user` moves the
/// same text into a clearly delimited prefix of the request's **first user message** instead of a
/// `{"role":"system"}` message; nothing else about the request moves with it.
///
/// **`system` is the default and is byte-identical to today**, so an install that never heard of
/// this key sends the exact body it always did, and an absent, blank or unparsable value keeps it:
/// the wrong direction here is "same as before", never a silently different prompt. There is
/// deliberately **no** auto-Qwen4 rule — the A/B decides that, not a model-name guess.
pub const SYSTEM_PLACEMENT_KEYS: &[&str] = &["JACK_SYSTEM_PLACEMENT"];
/// The env name for the **debug-only judge request capture path** (#455):
/// `JACK_JUDGE_CAPTURE`. A **path** only. When set, every request Jack sends to the judge is
/// appended to that file as one JSON line (the payload the judge sees), so a no-regression replay
/// can run on real requests. Setting the path activates capture even without `--debug`; when unset
/// and `--debug` is on, capture defaults to `~/.jack/debug/judge-capture.jsonl`. Absent both, no
/// file is opened and no I/O is done. The file holds session content and is **local only** — it is
/// never shipped in an artifact and its default path is gitignored.
pub const JUDGE_CAPTURE_KEYS: &[&str] = &["JACK_JUDGE_CAPTURE"];

/// The env name for the **cold judge window** (#735): `JACK_JUDGE_COLD_TIMEOUT_MS`.
///
/// The value is the bound in **milliseconds** for a *cold* judge's first answer — the window that
/// covers a child's startup plus its model's (possibly cold-loaded) first reply. The default is
/// `JUDGE_COLD_WINDOW_MS` (60 s, owned by `jack-dynmem::judge_child`), sized above the measured
/// cold tails (18.6 s in-tree; 26-118 s in #735).
///
/// # Raise-or-tighten, unlike `JACK_JUDGE_DEADLINE_MS`
///
/// `JACK_JUDGE_DEADLINE_MS` is a **cap**: it can only make a site's budget smaller. This knob is
/// not a cap — a deployment that measures a longer cold load uses it to **widen** the window so a
/// legitimate cold start is not cut, while one that owes a shorter bound narrows it. Both are
/// honoured; the value simply replaces the default. A bare truthy word keeps the default (`on` is
/// not one millisecond), and every falsy spelling, every malformed value, and every explicit `0`
/// leave the default in place, so a typo can never silently disarm the cold bound. Jack's own name
/// (#153 class 2).
///
/// Read **once** at session resolution (`SessionJudge::resolve`), so a session's cold window cannot
/// change halfway through it.
pub const JUDGE_COLD_TIMEOUT_MS_KEYS: &[&str] = &["JACK_JUDGE_COLD_TIMEOUT_MS"];
/// The env name for the dynmem **recall scope** opt-out (#220 slice 4): `JACK_DYNMEM_SCOPE`.
///
/// The default (absent/empty) is **session-scoped** recall — only this session's chunks may be
/// recalled. `JACK_DYNMEM_SCOPE=project` opts a deployment back into **project (whole-cwd)** scope.
/// Jack's own name (#153 class 2): the operator's original opt-out is renamed to Jack's namespace
/// on the port, exactly as `SAGE_API_URL` became `JACK_SAGE_URL` (#207).
pub const DYNMEM_SCOPE_KEYS: &[&str] = &["JACK_DYNMEM_SCOPE"];

/// The env name for the dynmem **store backend** switch (#861): `JACK_DYNMEM_STORE`.
///
/// `sqlite` opens the indexed `<config_home>/dynmem/index.sqlite`; `jsonl` (or absent/empty, or any
/// unrecognised value) keeps the flat `chunks.jsonl`. **`jsonl` is the default** until the A/B on the
/// operator's real store passes, so this ships opt-in like every other behaviour change and the
/// default flips in a later change, not this one.
///
/// Only the *backend* is switched: the JSONL transcripts under `projects/` stay the source of truth
/// either way, so a sqlite session writes the same transcripts a jsonl one does and the index is
/// rebuildable (`jack dynmem reindex`).
///
/// A store that fails to open is not a session failure: the open falls back to `jsonl` with one
/// notice, which is the same fail-open posture the rest of the tier takes.
pub const DYNMEM_STORE_KEYS: &[&str] = &["JACK_DYNMEM_STORE"];
/// The env name for the provider **output token cap**: `JACK_MAX_OUTPUT_TOKENS`.
///
/// This is the `max_tokens` ceiling Jack puts on every model request, and the number it hands the
/// dynmem fold's engagement ruler (`jack_core::dynmem::fold_limits_with_threshold`) as the model's
/// max-output reservation. **Unset (or empty, unparsable or zero) keeps
/// `jack_core::AgentConfig::DEFAULT_MAX_TOKENS`** — the `32_000` the pinned capture records — so a
/// deployment whose model needs a different ceiling declares it rather than editing the shipped
/// default. The default VALUE deliberately lives in `jack-core` beside its provenance (`#313`);
/// this crate owns the env NAME.
///
/// A declared value is a **deployment fact, not a per-call knob**: a reasoning model bills its
/// hidden thinking against this cap, so raising it buys thinking headroom and lowering it bounds a
/// spend. Jack's own name (#153 class 2).
pub const MAX_OUTPUT_TOKENS_KEYS: &[&str] = &["JACK_MAX_OUTPUT_TOKENS"];
/// The env name for the **missing-tool hint** (#680 fix 2): `JACK_MISSING_TOOL_HINT`.
///
/// **ON by default**; an explicit falsy value is the opt-out. One switch governs both halves of
/// the fix, because they are one behaviour measured as one A/B cell:
///
/// - the `Bash` tool renders an `exit 127` whose own output names the command as
///   "`<tool>` is not installed in this environment" instead of a bare `Exit code 127`
///   (`jack-tools::bash`), and
/// - the session is told **once**, at task start, which of a fixed list of commonly reached-for
///   tools this environment actually has (`jack-core::tool_inventory`).
///
/// Off, both halves are exactly the pre-#680 path: the same `Exit code 127` bytes and no extra
/// turn. It lives here rather than in either consumer because **both** read it and neither may
/// depend on the other (`jack-tools` and `jack-core` are siblings; this crate is the shared seam).
pub const MISSING_TOOL_HINT_KEYS: &[&str] = &["JACK_MISSING_TOOL_HINT"];

/// The env name for **repeat shrink** (#817): `JACK_REPEAT_SHRINK`.
///
/// **ON by default** (#76); an explicit falsy value is the opt-out. #817 measured 1,877 model calls
/// — **3.33% of all model calls**, across 66
/// sessions — that re-ran a command already in the agent's own transcript merely to re-learn what
/// it already had: one identical `ssh ... 'hostname; uptime; ls ...'` re-issued 26 s and 50 s
/// apart (`jack-1451235.txt:2573, 2604, 2908`), `date -u +%H:%M:%S; glab api ...` twice inside a
/// few seconds. Nothing on that path needs the spawn or the reasoning pass that re-reads text.
///
/// On, the [`Bash`](jack_tools::bash) tool answers a repeat **it already has a successful result
/// for**, when the call is a read-only shape and the previous result is still inside the window,
/// with that result verbatim plus a marker naming the round it serves. It then does not spawn.
/// `force` always re-runs. Off, not one byte of the pre-#817 path changes: nothing is remembered,
/// nothing is looked at, and every call spawns exactly as it did before.
///
/// It lives here rather than in `jack-tools` so the switch follows every other Jack operating knob
/// (and so a session can report it beside them). Jack's own name (#153 class 2).
pub const REPEAT_SHRINK_KEYS: &[&str] = &["JACK_REPEAT_SHRINK"];

/// #153: the switch that lets an unsuccessful reasoning-overflow escape keep ESCALATING instead of
/// ending the run: `JACK_CAP_ESCAPE`.
///
/// Truthy (the default) walks the whole ladder — a larger budget, effort `low`, thinking OFF with an
/// act-now nudge, then a fresh context — and a round that overflows at every setting keeps cycling,
/// bounded by the wall clock. Falsy restores the pre-#153 behaviour, where the ladder ran out after
/// two rungs and the next empty cap turn ENDED the run, which is what a benchmark arm needs to
/// A/B. Read once per run: a switch that flipped mid-run would make the ladder's own account of
/// itself a lie.
pub const CAP_ESCAPE_KEYS: &[&str] = &["JACK_CAP_ESCAPE"];

/// Resolve the cap-escape switch from the process environment (see [`CAP_ESCAPE_KEYS`]).
///
/// **ON by default** — the direction the issue rules for: a budget never stops the job.
#[must_use]
pub fn cap_escape_enabled(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => true,
        Some(value) => !matches!(
            value.to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
    }
}

/// Resolve the cap-escape switch from the process environment.
#[must_use]
pub fn cap_escape_from_env() -> bool {
    cap_escape_enabled(env_first_set(CAP_ESCAPE_KEYS).as_deref())
}

/// The env name for the per-round **thinking policy** (#680 Lever B): `JACK_THINK_POLICY`.
///
/// **OFF by default.** Unset (or empty) keeps today's behaviour exactly: the run states no
/// per-round thinking mode, so each wire emits whatever the session's `JACK_THINKING` resolved to.
/// `adaptive` turns hidden reasoning OFF on the rounds that cannot justify it — the plain
/// continuations that follow a single successful tool result — and leaves it ON everywhere else
/// (the first round, after any failure, after a user or meta message, after a round that planned).
///
/// It is a **cost** lever: measured over b2-control's passing trials, that OFF class is 69.1% of
/// rounds and 70.2% of output tokens. It is a separate switch from `JACK_THINKING` because the two
/// answer different questions — `JACK_THINKING` is the session-wide mode, this decides one round at
/// a time — and a deployment must be able to run the A/B without also touching the arm that sets
/// neither. Jack's own name (#153 class 2).
pub const THINK_POLICY_KEYS: &[&str] = &["JACK_THINK_POLICY"];

/// The env name for the **capped effort** the `budget` thinking policy states on a routine round
/// (#661): `JACK_THINK_BUDGET_EFFORT`.
///
/// **Unset keeps `low`**, the one rung #661 measured (496 → 355 completion tokens), so a deployment
/// that says nothing sends exactly the request the measurement covers. The value is one of the
/// per-call effort levels the CLI already understands — `low`, `medium`, `high`, `max` (with
/// `xhigh`, the spelling a provider states on the wire, accepted as `max`).
///
/// It is a separate key from `JACK_THINK_POLICY` because the two answer different questions: the
/// policy says *whether* a routine round is capped, this says *by how much*. The cap is a
/// **deployment's** choice rather than a per-round one, so it is read once per run beside the
/// policy. An unrecognised value warns and keeps `low`: the cap is a cost lever, and a typo must
/// never silently send a level nobody measured on the rounds the lever exists for.
///
/// Jack's own name (#153 class 2), like every other knob.
pub const THINK_BUDGET_EFFORT_KEYS: &[&str] = &["JACK_THINK_BUDGET_EFFORT"];

/// Whether a `JACK_MISSING_TOOL_HINT` value leaves the hint on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out.
///
/// Pure, so the rule is unit-testable without mutating — or racing on — the process environment.
/// The same rule `JACK_CWD_SNAPSHOT` and `JACK_CWD_JUDGE` use, deliberately: one promotion
/// convention for Jack's own operating switches (#824).
#[must_use]
pub fn missing_tool_hint_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the missing-tool hint from the process environment (see [`MISSING_TOOL_HINT_KEYS`]).
///
/// Read **once** per decision site, never re-read mid-session: a switch that flipped halfway
/// through would make the session's own account of its environment a lie (#304's stability rule).
#[must_use]
pub fn missing_tool_hint_from_env() -> bool {
    missing_tool_hint_enabled(env_first_set(MISSING_TOOL_HINT_KEYS).as_deref())
}

/// The one switch that arms **output observation** for long `Bash` calls (#696).
///
/// #696 measured 41 block-2 control trials: 173 tool calls (9.5%) failed on the wall-clock limit
/// and burned 1,546.6 s doing so, and two of them were the agent's own `until` loops that sat
/// silent for the full 600 s tool timeout (1,237.1 s, 4.6% of all wall clock) before failing with
/// nothing to show. Nothing about waiting those 600 s helped: the command was never going to
/// produce the thing it waited for.
///
/// The operator's ruling on the fix is **observe, do not pattern-match**: no silence timer and no
/// grep or regex rule decides anything. Jack keeps a bounded tail of the call's live output plus
/// cheap signals, looks at it on a backing-off schedule (never per chunk), and asks **Hunch** —
/// Jack's own small judge, on the model route it is already configured with — whether to
/// `continue`, `abort`, or `steer` the model. Code enforces the action; Hunch only picks it.
///
/// Off (an explicit falsy value) is the exact pre-#696 path: no tail is kept, no look is
/// scheduled and no model is asked. The default is ON.
pub const BASH_OBSERVE_KEYS: &[&str] = &["JACK_BASH_OBSERVE"];

/// Whether a `JACK_BASH_OBSERVE` value leaves output observation on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn bash_observe_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve output observation from the process environment (see [`BASH_OBSERVE_KEYS`]).
///
/// Read **once** per [`Bash`] construction, never re-read mid-session (#304's stability rule).
#[must_use]
pub fn bash_observe_from_env() -> bool {
    bash_observe_enabled(env_first_set(BASH_OBSERVE_KEYS).as_deref())
}

/// The one switch that arms **agent-side poll backoff** for `Bash` (#816).
///
/// #661's measurement (note 43043) found 2,439 model calls — **4.33% of all model calls** — spent
/// re-issuing a poll that had already run: the same `glab api .../pipelines/13019` three times in
/// 14 s (`jack-3181431.txt:8252`, `:8253`, `:8274`), or one `ssh ... uptime` four times 10 s apart
/// (`jack-1451235.txt:629`). Each re-issue costs a round-trip AND a model reasoning pass, to learn
/// something the previous result already said.
///
/// With this on, a repeated poll does not return to the model at once: the call holds, re-running
/// the command on a backing-off schedule until its output CHANGES or the cap is reached, and
/// returns one result carrying a note that names the repeat. The model pays one call instead of
/// several, and is told the loop exists so it can stop polling by reflex. An explicit `force`
/// (or any change to the command) opts a single call out.
///
/// Off (an explicit falsy value) is the exact pre-#816 path: no state is kept and nothing
/// holds. The default is ON. The hold is bounded and interruptible — a hard cap, and the turn's
/// own stop signal ends it, because a tool that blocks its thread cannot be reached by dropping
/// its future.
pub const POLL_BACKOFF_KEYS: &[&str] = &["JACK_POLL_BACKOFF"];

/// Whether a `JACK_POLL_BACKOFF` value leaves the hold on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn poll_backoff_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Whether a `JACK_REPEAT_SHRINK` value leaves repeat shrink on (#817).
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn repeat_shrink_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve poll backoff from the process environment (see [`POLL_BACKOFF_KEYS`]).
///
/// Read **once** per agent construction, never re-read mid-session (#304's stability rule): a hold
/// that switched off halfway through a session would leave the model unable to predict whether a
/// repeated poll returns now or later.
#[must_use]
pub fn poll_backoff_from_env() -> bool {
    poll_backoff_enabled(env_first_set(POLL_BACKOFF_KEYS).as_deref())
}

/// Resolve repeat shrink from the process environment (see [`REPEAT_SHRINK_KEYS`]).
///
/// Read **once** per tool construction, never re-read mid-session (#304's stability rule): a switch
/// that flipped halfway would make a session's own account of its environment a lie.
#[must_use]
pub fn repeat_shrink_from_env() -> bool {
    repeat_shrink_enabled(env_first_set(REPEAT_SHRINK_KEYS).as_deref())
}

/// The switch that forbids a **local build** (#823): `JACK_NO_LOCAL_BUILD`.
///
/// #823's floor already has a mode spelling — `JACK_LOCAL_BUILD=remote`, beside the classifier in
/// `jack-perm` — which says *which* machine this is. This is the boolean twin, for a deployment
/// that only needs one bit: a container, a lane whose runner does the compiling, a trial box. A
/// truthy value forbids a local build, exactly as `remote` does: the `Bash` call that would compile
/// is refused at the permission seam and the refusal names the remote route instead.
///
/// **The plural `JACK_NO_LOCAL_BUILDS` is accepted as an alias**, and it comes SECOND in the chain
/// so the original name keeps winning where both are set. It exists because the issue that asked
/// for the floor spells the key in the plural (#851): an operator who reads the ticket and types
/// what it says must get the floor, not a silent no-op, and the ticket is the operator's own
/// vocabulary rather than a slip to be corrected. Two names, one rule — the alias is a spelling,
/// never a second switch with its own semantics.
///
/// A launch site that also knows the #823 mode spelling (`JACK_LOCAL_BUILD=remote`) calls
/// [`resolve_no_local_build`] rather than reading either name alone: the boolean switch is asked
/// first, so an explicit `0` says "this machine is fine" even when an inherited environment names
/// `remote` — the nearest explicit statement wins, the same direction [`first_set`] takes — while a
/// value that is not one of the boolean words at all (`remote` itself, or a typo of it) falls
/// through to the mode spelling instead of reading as `false`.
///
/// **OFF by default**, and off is byte-identical: unset, empty and **every malformed value** leave
/// the pre-#823 path — nothing is refused, and a machine that never opted in does not start
/// refusing commands.
pub const NO_LOCAL_BUILD_KEYS: &[&str] = &["JACK_NO_LOCAL_BUILD", "JACK_NO_LOCAL_BUILDS"];

/// Whether an explicit `JACK_NO_LOCAL_BUILD` value forbids local builds.
///
/// The same truthiness rule every Jack switch uses: only `1`/`true`/`yes`/`on`, case-insensitive
/// and trimmed, enable it. Unset, empty and **every malformed value** leave the floor disarmed — a
/// typo must never start refusing commands, which is the property the switch is graded on. Pure, so
/// the rule is tested without mutating — or racing on — the process environment.
#[must_use]
pub fn no_local_build_enabled(value: Option<&str>) -> bool {
    is_truthy(value)
}

/// Whether `value` is one of the eight boolean words — the four truthy ones and the four offs.
///
/// The complement of [`no_local_build_enabled`]'s enabling arm, widened to the offs, because
/// [`resolve_no_local_build`] has to tell "this switch said off" from "this switch said something
/// else entirely" — a distinction truthiness alone cannot draw.
#[must_use]
pub fn is_boolean_value(value: Option<&str>) -> bool {
    is_truthy(value) || is_falsey(value)
}

/// Whether `value` is a value ANY rung of [`resolve_no_local_build`] understands: the eight boolean
/// words, the `remote` mode spelling beside them, and the explicit `allow`.
///
/// A rung concludes on one of these and falls through on anything else, so a typo at a high rung
/// never masquerades as an answer while a recognised value still wins from wherever it is set.
///
/// `allow` is here for the #823 review's sake: an operator who writes `JACK_NO_LOCAL_BUILD=allow`
/// means "not on this machine, whatever else is set", so it must CONCLUDE the rung as an off
/// rather than fall through and be re-armed by a `remote` inherited from a lower one.
#[must_use]
pub fn is_recognised_value(value: Option<&str>) -> bool {
    is_boolean_value(value) || value.is_some_and(is_remote) || value.is_some_and(is_allow)
}

/// Whether an explicit value forbids local builds — the whole #823 ladder, in one place.
///
/// The three inputs are the three carriers a launch site has, highest priority first: the boolean
/// switch (`JACK_NO_LOCAL_BUILD`), the mode word (`JACK_LOCAL_BUILD`), the settings value
/// (`policy.local_build`). Each is consulted only when the one above it is absent or not a value of
/// the right shape, so a deployment that sets one of them never has to know the others exist.
///
/// **`remote` forbids**, as it does at the floor itself: it is the mode spelling #823's classifier
/// already reads, and the boolean is only its one-bit twin. So every rung accepts `remote` as well
/// as its own vocabulary — a lane that sets the mode word in the boolean's name, or the reverse,
/// still gets the floor it asked for. Anything unrecognised at the LAST rung also leaves the floor
/// disarmed, keeping the pre-#823 behaviour.
#[must_use]
pub fn resolve_no_local_build(
    switch: Option<&str>,
    mode: Option<&str>,
    setting: Option<&str>,
) -> bool {
    if is_recognised_value(switch) {
        return no_local_build_enabled(switch) || switch.is_some_and(is_remote);
    }
    if let Some(mode) = mode.filter(|m| !m.trim().is_empty()) {
        return is_remote(mode);
    }
    match setting {
        Some(setting) => no_local_build_enabled(Some(setting)) || is_remote(setting),
        None => false,
    }
}

/// Whether `value` is the #823 mode word that forbids a build — `remote`, trimmed and
/// case-insensitive, and nothing else.
#[must_use]
pub fn is_remote(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("remote")
}

/// Whether `value` is the explicit permission word — `allow`, trimmed and case-insensitive.
///
/// The counterpart of [`is_remote`], and the operator's way out: `remote`/`on`/`1` arm the floor,
/// `allow` says "yes, but let it through here". It exists so the escape is a launch value and never
/// a word in the judged command (#823 review finding 1).
#[must_use]
pub fn is_allow(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("allow")
}

/// `1`/`true`/`yes`/`on`, trimmed and case-insensitive.
fn is_truthy(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

/// `0`/`false`/`no`/`off`, trimmed and case-insensitive.
fn is_falsey(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Resolve the local-build switch from the process environment (see [`NO_LOCAL_BUILD_KEYS`]).
///
/// Read **once** per launch, never re-read mid-session (#304's stability rule): a floor that
/// changed halfway through a session would be neither armed nor disarmed.
///
/// This is the switch alone — a site that knows the #823 mode spelling wants
/// [`resolve_no_local_build`], which also gives an unrecognised value somewhere to land.
#[must_use]
pub fn no_local_build_from_env() -> bool {
    no_local_build_enabled(env_first_set(NO_LOCAL_BUILD_KEYS).as_deref())
}

/// The launch warning for an unrecognised value of this switch, or `None` when it is recognised,
/// empty or unset — the shape [`memory_mode_notice`] takes for the same reason.
///
/// Falling through on a malformed value is deliberate (a typo must never start refusing commands),
/// but silently falling through is not: the operator typed something, and "it did nothing" is
/// indistinguishable from "the floor is off". So the value concludes no rung and still says so,
/// naming the accepted words.
///
/// The name printed is the one that CARRIED the value — the alias included — so a plural spelling
/// is answered in its own vocabulary rather than being corrected to the singular.
#[must_use]
pub fn no_local_build_value_notice(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    if is_recognised_value(Some(value)) {
        return None;
    }
    Some(format!(
        "warning: {key}=`{value}` is not a value this build reads (accepted: 1/true/yes/on, \
         0/false/no/off, remote, allow), so it decides nothing here and the floor falls through \
         to the mode word and the setting. Set {key}=off if that is what you meant."
    ))
}

/// The launch warning for this switch's value from the process environment, if unreadable.
///
/// Reads the value through [`first_set`] and reports it under the key that actually carried it, so
/// the alias is answered in its own name. Read once at launch, beside [`no_local_build_from_env`].
#[must_use]
pub fn no_local_build_notice() -> Option<String> {
    let (key, value) = NO_LOCAL_BUILD_KEYS
        .iter()
        .find_map(|key| std::env::var(key).ok().map(|value| (*key, value)))?;
    no_local_build_value_notice(key, Some(value.as_str()))
}

/// The switch for **#680 step 2**: cap how many characters of each tool's description are
/// advertised — `JACK_TOOL_DESC_CAP`.
///
/// #680 measured the fixed prefix at **34.5%** of a median request and the tool block at
/// **19,508 tokens** of it. Split by field the schemas are small and the *prose* is not: `Agent`
/// alone is 4,329 tokens of description against a 466-token schema, and 73–77% of the whole block
/// is description. The model needs to know what a tool does and how to call it; it does not need
/// the tail of that documentation re-sent on every request of every turn.
///
/// The cap keeps the **opening** of each description — where "what this does", the argument
/// guidance and the load-bearing warnings live — and cuts the remainder at a sentence boundary.
/// A **character** budget, not a token budget: it is applied before any tokenizer runs, and a
/// second ruler here would disagree with `estimate_text`'s at exactly the moments both are used
/// (#547's rule).
///
/// **OFF by default**, and off is byte-identical: unset, empty, `0`, negative and **every
/// malformed value** leave every description exactly as it is. A typo must never silently rewrite
/// the text a model is told about a tool.
pub const TOOL_DESC_CAP_KEYS: &[&str] = &["JACK_TOOL_DESC_CAP"];

/// Parse an explicit `JACK_TOOL_DESC_CAP` value into a character budget.
///
/// `None` means **off**. Only a positive integer enables the cap; unset, empty, `0`, `-1` and
/// every non-numeric value return `None`. Pure, so the rule is tested without racing on env.
#[must_use]
pub fn tool_desc_cap(value: Option<&str>) -> Option<usize> {
    let n: usize = value?.trim().parse().ok()?;
    (n > 0).then_some(n)
}

/// Resolve the tool-description cap from the process environment (see [`TOOL_DESC_CAP_KEYS`]).
///
/// Read **once** per surface assembly, never re-read mid-session: a description that shrank
/// halfway through would break the prompt prefix this switch exists to keep stable (#304).
#[must_use]
pub fn tool_desc_cap_from_env() -> Option<usize> {
    tool_desc_cap(env_first_set(TOOL_DESC_CAP_KEYS).as_deref())
}

/// The switch for **#696 item 1**, overlapping the parts of session setup the first request does
/// not need: `JACK_SESSION_SETUP_OVERLAP`.
///
/// The measured defect is a SERIAL setup — 6.8 s median and 51 s worst between launch and the
/// first model request — most of it waiting on things that request never reads: the SAGE node
/// attach/start (up to 3 × 30 s) and the startup tier notices that trigger it, the Hunch spawn and
/// its health smoke, the MCP connect. The request needs the provider, the tool set and the system
/// prompt; a notice on stderr, a judge not consulted until the turn ends, and an MCP server the
/// model has not called are none of them on that path. With the switch on, those run on their own
/// threads alongside the work the request DOES need and are joined where their value is consumed,
/// so the request leaves earlier and a slow tier is awaited only by the stage that reads it.
///
/// Off (an explicit falsy value) is the exact pre-#696 setup: same order, same threads, same
/// notices at the same moment. The default is ON.
pub const SESSION_SETUP_OVERLAP_KEYS: &[&str] = &["JACK_SESSION_SETUP_OVERLAP"];

/// Whether a `JACK_SESSION_SETUP_OVERLAP` value leaves the overlap on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn session_setup_overlap_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the setup overlap from the process environment (see [`SESSION_SETUP_OVERLAP_KEYS`]).
///
/// Read **once** per session launch, never re-read mid-session (#304's stability rule).
#[must_use]
pub fn session_setup_overlap_from_env() -> bool {
    session_setup_overlap_enabled(env_first_set(SESSION_SETUP_OVERLAP_KEYS).as_deref())
}

/// The switch for **#711 S1**, the companion's **observation bus**: `JACK_COMPANION`.
///
/// S1 is the stage that proves the pairing claim — "the companion sees every agent" — before any
/// stage is built on it. It observes and logs, and **acts on nothing**, so it can neither move a
/// pass nor a timing figure; an A/B at S1 would measure noise, and S1's own read-out is coverage
/// measured from its log (`docs/spec/dynmem/companion.md` §7-§9).
///
/// Off is the exact pre-#711 path: no bus is constructed, no thread is spawned, no tap is
/// installed, and every observer chain is the one it was before this existed. The default is ON.
/// Read **once** at construction, never re-read mid-session (#304's stability rule) — a mid-session
/// change would produce a run that is half-observed.
pub const COMPANION_KEYS: &[&str] = &["JACK_COMPANION"];

/// Whether a `JACK_COMPANION` value leaves the companion's observation bus on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn companion_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the companion switch from the process environment (see [`COMPANION_KEYS`]).
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule).
#[must_use]
pub fn companion_from_env() -> bool {
    companion_enabled(env_first_set(COMPANION_KEYS).as_deref())
}

/// The switch for **#711 S2**, the companion's **memory duty**: `JACK_COMPANION_MEMORY`.
///
/// S2 folds #699's two arms — the latency-only prefetch and the turn-scoped hot set — into one
/// behaviour owned by one component, with the hot set invalidated through the companion's own bus
/// on every write by any agent. It is a **separate switch from `JACK_COMPANION`** on purpose: S1
/// observes and acts on nothing, so a session that turns S1 on must not silently acquire a duty
/// that can change what the model is told. A stage's switch is the only thing that selects it.
///
/// Off (an explicit falsy value) is the exact pre-S2 path: the companion owns no hot set, nothing
/// is re-scored, and the request is byte-identical to the prefetch/hot-set pair as it shipped. The
/// default is ON. Read **once** at construction, never re-read mid-session (#304's stability rule).
pub const COMPANION_MEMORY_KEYS: &[&str] = &["JACK_COMPANION_MEMORY"];

/// Whether a `JACK_COMPANION_MEMORY` value leaves the companion's memory duty on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn companion_memory_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the companion's memory-duty switch from the process environment (see
/// [`COMPANION_MEMORY_KEYS`]).
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule): an arm whose
/// switch changed halfway through a session would be neither arm.
#[must_use]
pub fn companion_memory_from_env() -> bool {
    companion_memory_enabled(env_first_set(COMPANION_MEMORY_KEYS).as_deref())
}

/// The switch for **#696 item 2**, a bounded deadline on every judged decision:
/// `JACK_JUDGE_DEADLINE_MS`.
///
/// Each judge site already carries a generous per-call budget (the language guard's is 10 s, the
/// stop-confirm call 60 s), sized for "a slow judge still deserves to answer" rather than as a
/// ceiling for a turn. On the operator's block the worst turn spent 34 s inside judgements for a
/// verdict that only steers, so this arms one ceiling across all of them.
///
/// The value is the cap in **milliseconds**. A bare truthy word is also accepted and reads as
/// `DEFAULT_JUDGE_DEADLINE_MS` (5 s, owned by `jack-dynmem::judge_deadline`) — one character should
/// mean the feature, not one millisecond. Off is the shipped default and is the exact pre-#696
/// numbers.
///
/// Read **per judgement**, never latched: an environment read is nanoseconds against a call that
/// costs milliseconds to seconds, and latching would leave no way for a test in a shared binary to
/// try a second cap.
pub const JUDGE_DEADLINE_KEYS: &[&str] = &["JACK_JUDGE_DEADLINE_MS"];

/// The switch for **#711 S3**, the companion's **steer** stage: `JACK_COMPANION_STEER`.
///
/// S3 is the first stage that changes what the model is **told**. S1 only observes, and S2's duty
/// changes what a turn can recall without ever putting a word in front of the model — so a session
/// that turned either of them on would have acquired transcript rows an A/B is trying to attribute,
/// invisibly. S3 is a switch of its own for exactly that reason: a stage's switch is the only thing
/// that selects it (`docs/spec/dynmem/companion.md` §3, §7).
///
/// Off (an explicit falsy value) is the exact pre-S3 path: no desk is armed, nothing is drained,
/// and every request is byte-identical to the one the turn would have sent without this existing.
/// The default is ON.
/// An explicit value is **not sufficient on its own**: the stage is a consumer of the bus and needs
/// a bus to own, so the arm site ANDs this with [`companion_from_env`] — with S1 off it stays
/// inert rather than becoming an armed arm with nowhere to write.
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule): a stage whose
/// switch changed halfway through a session would be neither arm.
pub const COMPANION_STEER_KEYS: &[&str] = &["JACK_COMPANION_STEER"];

/// Whether a `JACK_COMPANION_STEER` value leaves the companion's steer stage on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn companion_steer_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the companion's steer switch from the process environment (see
/// [`COMPANION_STEER_KEYS`]).
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule): an arm whose
/// switch changed halfway through a session would be neither arm.
#[must_use]
pub fn companion_steer_from_env() -> bool {
    companion_steer_enabled(env_first_set(COMPANION_STEER_KEYS).as_deref())
}

/// The switch for **#711 S4**, the companion's **interrupt** stage: `JACK_COMPANION_INTERRUPT`.
///
/// S4 is the first stage that can **stop** something. A steer only adds a row the model may ignore,
/// so a session that turned S3 on still assembled a request nothing could cut short; S4 cancels a
/// live sub-agent, and its effect — the child ends `Aborted` and the work it had already done is
/// lost — is exactly the kind of thing an A/B must be able to attribute. S4 has a switch of its own
/// for that reason and only for that reason: a stage's switch is the only thing that selects it
/// (`docs/spec/dynmem/companion.md` §3, §7, §8).
///
/// Off (an explicit falsy value) is the exact pre-S4 path: the desk's interrupt is never honoured,
/// no `TaskRegistry::cancel` is called, and every turn ends exactly as it would have. The
/// default is ON.
///
/// An explicit value is **not sufficient on its own**: the stage is a consumer of the bus and needs
/// a bus to own, so the arm site ANDs this with [`companion_from_env`] — with S1 off the stage stays
/// inert rather than becoming an armed stage with nowhere to write.
///
/// The neighbouring switch does NOT gate it. S4 escalates T1/T2 and fires T4 on evidence of its
/// own, so requiring `JACK_COMPANION_STEER` too would make an interrupt arm unexplainable by either
/// switch, and an A/B control would have to leave two switches off instead of one. The desk is
/// therefore built when EITHER switch is on, and the switches choose which actions it may take: with
/// steering off and interrupting on, T1/T2/T3/T5 are still delivered as the rows they always were,
/// but none of them can escalate to a cancel.
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule): an arm whose
/// switch changed halfway through a session would be neither arm.
pub const COMPANION_INTERRUPT_KEYS: &[&str] = &["JACK_COMPANION_INTERRUPT"];

/// Whether a `JACK_COMPANION_INTERRUPT` value leaves the companion's interrupt stage on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn companion_interrupt_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the companion's interrupt switch from the process environment (see
/// [`COMPANION_INTERRUPT_KEYS`]).
///
/// Read **once** at construction, never re-read mid-session (#304's stability rule): an arm whose
/// switch changed halfway through a session would be neither arm.
#[must_use]
pub fn companion_interrupt_from_env() -> bool {
    companion_interrupt_enabled(env_first_set(COMPANION_INTERRUPT_KEYS).as_deref())
}

/// The switch for #699 stage 1, the **memory prefetch**: `JACK_MEMORY_PREFETCH`.
///
/// The companion's stage 1 is a *latency-only* change — it moves the mid-turn recall off the
/// request-assembly path without changing its answer — so it was measurable as its own arm and
/// shipped inert until the A/B said otherwise. Off (an explicit falsy value) is the exact
/// pre-#699 path: no thread is spawned, no slot is read, and the request is byte-identical. The
/// default is ON.
pub const MEMORY_PREFETCH_KEYS: &[&str] = &["JACK_MEMORY_PREFETCH"];

/// Whether a `JACK_MEMORY_PREFETCH` value leaves the memory prefetch on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn memory_prefetch_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the memory-prefetch switch from the process environment (see
/// [`MEMORY_PREFETCH_KEYS`]).
///
/// Read **once** at agent construction, never re-read mid-session (#304's stability rule): an arm
/// whose switch changed halfway through a session would be neither arm.
#[must_use]
pub fn memory_prefetch_from_env() -> bool {
    memory_prefetch_enabled(env_first_set(MEMORY_PREFETCH_KEYS).as_deref())
}

/// The switch for #699 stage 2, the **memory hot set**: `JACK_MEMORY_HOTSET`.
///
/// Stage 1 is latency-only: it moves a recall off the request path and admits only an answer
/// produced for the **same** cue, so it cannot change what the model is told. Stage 2 is the first
/// stage that **can** — it keeps a warm, re-scored pool of already-recalled items for the length of
/// one turn, so a *different* cue inside that turn can be answered from what recall already
/// returned instead of paying the slow distinct search again. That is a quality change, not a
/// latency one, so it ships behind its own switch and its A/B waits for stage 1's read-out.
///
/// Off (an explicit falsy value) is the exact pre-#699 path: no pool is filled, nothing is
/// re-scored, the memo is built by the synchronous recall alone, and the request is
/// byte-identical. The default is ON.
pub const MEMORY_HOTSET_KEYS: &[&str] = &["JACK_MEMORY_HOTSET"];

/// Whether a `JACK_MEMORY_HOTSET` value leaves the memory hot set on.
///
/// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit falsy
/// value — `0`, `false`, `no` or `off`, case-insensitive and trimmed — is the opt-out. Pure, so
/// the rule is tested without racing on process env.
#[must_use]
pub fn memory_hotset_enabled(value: Option<&str>) -> bool {
    !is_falsey(value)
}

/// Resolve the memory-hot-set switch from the process environment (see [`MEMORY_HOTSET_KEYS`]).
///
/// Read **once** at agent construction, never re-read mid-session (#304's stability rule): an arm
/// whose switch changed halfway through a session would be neither arm.
#[must_use]
pub fn memory_hotset_from_env() -> bool {
    memory_hotset_enabled(env_first_set(MEMORY_HOTSET_KEYS).as_deref())
}

/// The settings key that selects the **actuator's `thinking` mode for one run** (#640 stage 3).
///
/// Until this existed the mode could only come from `JACK_THINKING`, which is a *process*
/// environment fact: every run a process starts shares it, so an A/B whose arms differ in the
/// actuator's reasoning needed two processes even though the two arms are otherwise identical runs
/// of the same binary. A settings key makes the arm a property of the **run** — the harness points
/// the same binary at a different settings file instead of exporting a different environment.
///
/// It is Jack's own name (#153 class 2), and it is a *mode*, not a switch: the values are the three
/// [`jack-provider`]'s `resolve_thinking` accepts (`disabled`, `adaptive`, `enabled`), validated
/// there rather than here so the config seam stays free of provider vocabulary. **Absent is the
/// neutral state** — the run then resolves `JACK_THINKING` exactly as it did before this key
/// existed, which is what keeps every existing invocation byte-identical.
pub const THINKING_SETTINGS_KEY: &str = "thinking";

/// Resolve [`THINKING_SETTINGS_KEY`] through the **established** settings precedence
/// (`docs/spec/config/config-resolution.md` §2.1), highest first: **local**
/// (`<cwd>/.jack/settings.local.json`), then **project** (`<cwd>/.jack/settings.json`), then
/// **user** (`<config-home>/settings.json`).
///
/// The managed layer's position is **not established** (§2.1) and is deliberately not consulted,
/// the same rule `--dump-config` and the session-facts knobs already follow. A layer whose key is
/// present but empty or not a string is skipped and the next layer is consulted, matching
/// [`first_set`]'s "an empty value is not a value" convention rather than letting a blank line in
/// one file mask a real setting in the next.
///
/// Fail-open by design: a layer that will not parse contributes nothing, because a broken settings
/// file must not be able to change what the actuator does with its reasoning.
#[must_use]
pub fn thinking_setting(layers: &SettingsLayers) -> Option<String> {
    for path in [&layers.local, &layers.project, &layers.user] {
        if let Ok(Some(value)) = read_layer(path) {
            if let Some(mode) = value.get(THINKING_SETTINGS_KEY).and_then(Value::as_str) {
                let mode = mode.trim();
                if !mode.is_empty() {
                    return Some(mode.to_string());
                }
            }
        }
    }
    None
}

/// The env name for the **lesson directory** (#640 stage 4): `JACK_LESSONS_DIR`.
///
/// A batch of headless trials is many processes, most in a fresh container (§12.6), so the arm's
/// lessons must be found at a path the harness gives each run rather than only under the config
/// home. Jack's own name, like every other knob.
pub const LESSONS_DIR_KEYS: &[&str] = &["JACK_LESSONS_DIR"];

/// The settings key naming the **lesson directory** (#640 stage 4).
///
/// The per-**run** form of [`LESSONS_DIR_KEYS`], for the same reason `thinking` exists: it makes the
/// arm a property of the run, so two arms can be two runs of one binary against one mounted
/// directory rather than two differently-provisioned processes. **Absent is the neutral state** — the
/// run then resolves `JACK_LESSONS_DIR`, else the config home's own `lessons/`, so every existing
/// invocation reads exactly where it read before.
///
/// Design note §12.6's first rule is why a *directory* and not a file: a batch mounts one directory
/// into every trial, so the path is the only thing that must agree across containers.
pub const LESSONS_SETTINGS_KEY: &str = "lessons";

/// Resolve [`LESSONS_SETTINGS_KEY`] through the **established** settings precedence
/// (`docs/spec/config/config-resolution.md` §2.1), highest first: **local**, then **project**, then
/// **user**.
///
/// The managed layer's position is **not established** (§2.1) and is deliberately not consulted,
/// the same rule `--dump-config` and the session-facts knobs already follow. A value that is empty
/// or not a string is skipped rather than masking a real setting in the next layer, and a layer
/// that will not parse contributes nothing: a broken settings file must not be able to relocate a
/// run's lessons.
#[must_use]
pub fn lessons_setting(layers: &SettingsLayers) -> Option<String> {
    for path in [&layers.local, &layers.project, &layers.user] {
        if let Ok(Some(value)) = read_layer(path) {
            if let Some(dir) = value.get(LESSONS_SETTINGS_KEY).and_then(Value::as_str) {
                let dir = dir.trim();
                if !dir.is_empty() {
                    return Some(dir.to_string());
                }
            }
        }
    }
    None
}

/// The env name for the **arm** a run belongs to (#640 stage 4): `JACK_REASONING_ARM`.
///
/// §12.6 rule 1 has a batch mount **one** lesson directory into every trial, so the directory
/// cannot separate the arms inside it — the scope must. The arm name occupies the scope's `role`
/// slot (§6.1), which is what keeps two arms' generations and numbers apart in the same file tree.
pub const ARM_KEYS: &[&str] = &["JACK_REASONING_ARM"];

/// The settings key naming the **arm** (#640 stage 4) — the per-run form of [`ARM_KEYS`].
///
/// Absent is the neutral state: the scope then falls back to the lane role (`JACK_SAGE_ROLE`), else
/// `actor`, exactly as before this key existed.
pub const ARM_SETTINGS_KEY: &str = "arm";

/// Resolve [`ARM_SETTINGS_KEY`] through the established precedence (local, project, user).
#[must_use]
pub fn arm_setting(layers: &SettingsLayers) -> Option<String> {
    for path in [&layers.local, &layers.project, &layers.user] {
        if let Ok(Some(value)) = read_layer(path) {
            if let Some(arm) = value.get(ARM_SETTINGS_KEY).and_then(Value::as_str) {
                let arm = arm.trim();
                if !arm.is_empty() {
                    return Some(arm.to_string());
                }
            }
        }
    }
    None
}

/// Resolve the first non-empty value among `keys` from the **process environment**, via
/// [`first_set`]. Thin convenience over the pure function: the *shape* (which key wins, and that
/// an empty value is skipped) lives in [`first_set`]; this only supplies the env getter.
///
/// This is the one place a call site should reach for a `JACK_*` value; code that reads
/// `std::env::var` of a vendor name directly bypasses the chain (guarded by
/// `ops/first-set-gate.sh`).
#[must_use]
pub fn env_first_set(keys: &[&str]) -> Option<String> {
    first_set(|key| std::env::var(key).ok(), keys)
}

/// The raw parsed contents of each settings layer.
///
/// Held as uninterpreted JSON: **no merge or precedence** is applied (§2.1 marks precedence as
/// not established). A missing file is `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerValues {
    /// Managed (policy) settings, parsed.
    pub managed: Option<Value>,
    /// User settings, parsed.
    pub user: Option<Value>,
    /// Project settings, parsed.
    pub project: Option<Value>,
    /// Project-local settings, parsed.
    pub local: Option<Value>,
}

/// Read one settings file as raw JSON: `Ok(None)` if the file is absent, `Ok(Some(v))` if it
/// parses, `Err` on another I/O error or invalid JSON.
///
/// **A symlink or a non-regular file is refused (#856).** `read_to_string` follows a link silently, so
/// a settings file could be a link to a path the session DOES own (or to a fifo, which blocks on
/// open) and every reader would believe it read the layer. The open uses `O_NOFOLLOW`, matching the
/// writers in this file (`open_private_truncate:377`, `open_private_append:446`,
/// `open_private_new:469`) and [`ensure_private_config_home`]: the same "a link must be refused, not
/// followed" rule on the read side as on the write side. Only the FINAL component is covered —
/// `O_NOFOLLOW` is exactly that — so a symlinked parent directory still resolves, which is what a
/// `/home` on another volume needs.
///
/// An `ELOOP` from the open is reported as `InvalidData` with a message naming the reason, so a
/// caller that skips the `Err` (several do, with `if let Ok(Some(..))`) still gets a stated cause
/// rather than a silent pass-through.
pub fn read_layer(path: &Path) -> std::io::Result<Option<Value>> {
    let text = match read_settings_or_link(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

/// `ELOOP` where the platform has it, for the race-window case below.
#[cfg(unix)]
const ELOOP_CODE: Option<i32> = Some(libc::ELOOP);
#[cfg(not(unix))]
const ELOOP_CODE: Option<i32> = None;

/// How many links a settings path may chain through before it is refused (#856 M1). A dotfile
/// manager uses one or two (a stow link, then a link into the store); a chain longer than this is
/// more likely a loop than a layout.
const MAX_LINK_HOPS: usize = 8;

/// Read `path`, following a symlink the OPERATOR made inside their own home (#856 M1).
///
/// A regular file is read; a missing one is `NotFound`; a fifo or any other non-regular target is an
/// `InvalidData` naming which, because the callers' next move differs ("there is no layer" vs "there
/// is one and it is unusable"). A fifo matters as much as a link: `read_to_string` on one BLOCKS
/// until a writer appears, which for a settings layer is an indefinite hang at startup.
///
/// **A link is followed only when the operator plausibly made it.** Refusing every link made sense on
/// the write side, where Jack must not be redirected. On the read side it breaks the commonest real
/// setup: a dotfile manager (stow, chezmoi) installs `~/.jack/settings.json` AS a link, and refusing
/// it silently drops the layer. So a link that resolves to a regular file whose target is inside
/// `$HOME` is read; a link escaping the home (system, another user, `/tmp`) is still refused, as are
/// chains longer than [`MAX_LINK_HOPS`]. The writes in this file keep `O_NOFOLLOW`: they run from a
/// session that chooses what the target will be, and that choice is the operator's.
fn read_settings_or_link(path: &Path) -> std::io::Result<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    read_settings_with_home(path, home.as_deref())
}

/// [`read_settings_or_link`] with the home passed in, so the link rule is testable without depending
/// on where the test's own scratch directory happens to sit.
fn read_settings_with_home(path: &Path, home: Option<&Path>) -> std::io::Result<String> {
    let Some(resolved) = readable_link(path, home)? else {
        return read_no_symlink(path);
    };
    read_regular(&resolved, path)
}

/// The operator-owned file `path` links to, `Ok(None)` when `path` is not a link, or an
/// `InvalidData` when it is one the read may not take.
fn readable_link(path: &Path, home: Option<&Path>) -> std::io::Result<Option<PathBuf>> {
    let link_meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !link_meta.file_type().is_symlink() {
        return Ok(None);
    }
    let mut current = path.to_path_buf();
    for _ in 0..MAX_LINK_HOPS {
        let target = std::fs::read_link(&current)?;
        // A relative target is relative to the LINK's directory, not to the process.
        current = if target.is_absolute() {
            target
        } else {
            current.parent().unwrap_or(Path::new(".")).join(target)
        };
        let meta = std::fs::symlink_metadata(&current)?;
        if !meta.file_type().is_symlink() {
            if !meta.is_file() {
                return Err(non_regular(
                    path,
                    "a link to something that is not a regular file",
                ));
            }
            // Only a link the OPERATOR made may be followed: a regular file another user owns can
            // be rewritten underneath Jack, so following it is not an operator decision (#863 M1).
            if !owned_by_current_user(&meta) {
                return Err(non_regular(path, "a symlink to a file another user owns"));
            }
            // Canonicalise BOTH sides for the containment test. `starts_with` is component-wise on
            // the spelling, so a `..` target (`$HOME/../etc/settings.json`) walks straight through
            // a bare lexical test and a link out of the home would be followed (#863 M1).
            let resolved = std::fs::canonicalize(&current)?;
            let inside = home.is_some_and(|home| {
                std::fs::canonicalize(home).is_ok_and(|home| resolved.starts_with(home))
            });
            return if inside {
                Ok(Some(resolved))
            } else {
                Err(non_regular(path, "a symlink out of $HOME"))
            };
        }
    }
    Err(non_regular(path, "a symlink chain"))
}

/// Read an already-checked regular file.
fn read_regular(path: &Path, reported: &Path) -> std::io::Result<String> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|err| std::io::Error::new(err.kind(), format!("{}: {err}", reported.display())))?;
    Ok(text)
}

fn read_no_symlink(path: &Path) -> std::io::Result<String> {
    use std::io::Read;

    // `symlink_metadata`, not `metadata`: this is the only way to SEE a link at all.
    let link_meta = std::fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() {
        return Err(non_regular(path, "a symlink"));
    }
    if !link_meta.is_file() {
        return Err(non_regular(path, "not a regular file"));
    }
    // `O_NOFOLLOW` on the open is the actual guarantee: the kernel, not a second `stat`, refuses a
    // link, so a swap between the calls above and this one cannot get past it.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        // A link that appeared after the check above.
        Err(err) if err.raw_os_error() == ELOOP_CODE => {
            return Err(non_regular(path, "a symlink"));
        }
        Err(err) => return Err(err),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// The `InvalidData` a [`read_no_symlink`] refusal carries, naming the file and the reason.
fn non_regular(path: &Path, what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "{} is {what}; a settings layer must be a regular file (a link inside $HOME is the one \
             link Jack takes, so a dotfile-manager link works — anything else, replace it with a \
             real file) (#856)",
            path.display()
        ),
    )
}

/// Read all four layers as raw JSON. Missing files → `None`. **No merge or precedence** (§2.1).
pub fn load_layers(layers: &SettingsLayers) -> std::io::Result<LayerValues> {
    Ok(LayerValues {
        managed: read_layer(&layers.managed)?,
        user: read_layer(&layers.user)?,
        project: read_layer(&layers.project)?,
        local: read_layer(&layers.local)?,
    })
}

/// Read an `.mcp.json`-style file and return its `mcpServers` object as a raw
/// `name → server-config` map. `Ok(None)` when the file is absent or carries no `mcpServers`.
///
/// The **shape** is established (`docs/spec/mcp/mcp-client.md` §1: an `mcpServers` object keyed by
/// server name; stdio `{command,args}` or remote `{type:"sse"|"http", url}`). The **file
/// locations** and the **merge/precedence** between `.mcp.json`, `.mcp-local.json`, and the
/// settings layers are **not** yet established (jack-spec #58) and are deliberately not
/// implemented here — this returns only what one file declares.
///
/// Returned as raw JSON so `jack-config` stays a dep-light leaf; the caller maps each entry to
/// `jack_mcp::McpServerConfig` (the MCP/tools tree is not a config dependency).
pub fn read_mcp_servers(path: &Path) -> std::io::Result<Option<BTreeMap<String, Value>>> {
    let Some(root) = read_layer(path)? else {
        return Ok(None);
    };
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(Some(
        servers
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// #680 fix 2: the switch is ON unless explicitly falsy (#76): the merged improvement is the
    /// shipped default and an explicit `0`/`off` is the opt-out. Unset, empty and every typo stay
    /// ON. Tested as a pure function so the process environment is never mutated (and two tests can
    /// never race on it).
    #[test]
    fn missing_tool_hint_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("YES"),
            Some("On"),
            Some(" on "),
            Some("maybe"),
            Some("2"),
            Some("true-ish"),
        ] {
            assert!(
                missing_tool_hint_enabled(on),
                "{on:?} must leave the hint ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " Off "] {
            assert!(
                !missing_tool_hint_enabled(Some(off)),
                "{off:?} must turn the hint OFF"
            );
        }
    }

    #[test]
    fn config_home_is_env_then_default_jack_name() {
        let home = Path::new("/home/u");
        // JACK_CONFIG_DIR set → that path.
        assert_eq!(
            resolve_config_home(Some("/tmp/cfgA"), home),
            PathBuf::from("/tmp/cfgA")
        );
        // unset (or empty) → $HOME/.jack — the ONLY config home Jack reads or writes.
        assert_eq!(
            resolve_config_home(None, home),
            PathBuf::from("/home/u/.jack")
        );
        assert_eq!(
            resolve_config_home(Some("  "), home),
            PathBuf::from("/home/u/.jack")
        );
    }

    /// #696: output observation is ON unless explicitly falsy (#76). Unset, empty and every typo
    /// stay ON; only an explicit `0`/`off` opts out. Pure, so no test mutates (or races on) the
    /// process environment.
    #[test]
    fn bash_observe_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("nonsense"),
            Some("2"),
            Some("30s"),
        ] {
            assert!(
                bash_observe_enabled(on),
                "{on:?} must leave output observation ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !bash_observe_enabled(Some(off)),
                "{off:?} must leave output observation OFF"
            );
        }
    }

    /// #816: poll backoff is ON unless explicitly falsy (#76), so the hold ships and only a
    /// deliberate `0`/`off` opts out. Unset, empty and every malformed value stay ON. Pure, so no
    /// test mutates (or races on) the process environment.
    #[test]
    fn poll_backoff_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("nonsense"),
            Some("very true"),
        ] {
            assert!(
                poll_backoff_enabled(on),
                "{on:?} must leave poll backoff ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !poll_backoff_enabled(Some(off)),
                "{off:?} must leave poll backoff OFF"
            );
        }
    }

    /// #817: repeat shrink is ON unless explicitly falsy (#76). Unset, empty and every typo stay
    /// ON; only an explicit `0`/`off` opts out. Pure, so no test mutates (or races on) the process
    /// environment.
    #[test]
    fn repeat_shrink_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("nonsense"),
            Some("2"),
            Some("3"),
        ] {
            assert!(
                repeat_shrink_enabled(on),
                "{on:?} must leave repeat shrink ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !repeat_shrink_enabled(Some(off)),
                "{off:?} must leave repeat shrink OFF"
            );
        }
    }

    /// #153: the cap-escape switch is the OPPOSITE direction to its neighbours — ON unless
    /// explicitly falsy. The issue's ruling is that a budget never stops the job, so the shipped
    /// default must escalate; only a deliberate `0`/`off` restores the old ending, which is what an
    /// A/B arm sets. Pure, so no test mutates (or races on) the process environment.
    #[test]
    fn cap_escape_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("YES"),
            Some("nonsense"),
        ] {
            assert!(
                cap_escape_enabled(on),
                "{on:?} must leave the cap escape ON"
            );
        }
        for off in ["0", "off", "false", "no", "FALSE", " off "] {
            assert!(
                !cap_escape_enabled(Some(off)),
                "{off:?} must turn the cap escape OFF"
            );
        }
    }

    /// #823: the local-build switch is OFF unless explicitly truthy, exactly like every other Jack
    /// switch. A typo must never start refusing commands, and here the refusal is a compile the
    /// model was about to run. Pure, so no test mutates (or races on) the process environment.
    #[test]
    fn no_local_build_is_off_unless_explicitly_truthy() {
        for off in [
            None,
            Some(""),
            Some("   "),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some("nonsense"),
            Some("remote"),
            Some("2"),
        ] {
            assert!(
                !no_local_build_enabled(off),
                "{off:?} must leave local builds ALLOWED"
            );
        }
        for on in ["1", "true", "YES", "On", " on ", "TRUE"] {
            assert!(
                no_local_build_enabled(Some(on)),
                "{on:?} must forbid local builds"
            );
        }
    }

    /// #823: the ladder itself. The three rungs are the three carriers a launch site has, and the
    /// property that matters is that only a RECOGNISED boolean at the top can conclude the
    /// resolution — a malformed `JACK_NO_LOCAL_BUILD` must fall through to the mode spelling rather
    /// than read as "not truthy, therefore allowed", which would disarm a floor the operator meant
    /// to keep. Pure, so no test mutates (or races on) the process environment.
    #[test]
    fn resolve_no_local_build_prefers_the_nearest_explicit_statement() {
        // The boolean switch, when it really is a boolean, decides outright.
        assert!(resolve_no_local_build(Some("1"), None, None));
        assert!(!resolve_no_local_build(
            Some("0"),
            Some("remote"),
            Some("1")
        ));
        assert!(!resolve_no_local_build(Some(" false "), None, None));
        // Not a boolean word → the mode spelling is consulted, `remote` and its typo alike.
        assert!(resolve_no_local_build(Some("remot"), Some("remote"), None));
        assert!(resolve_no_local_build(Some("remote"), None, None));
        assert!(!resolve_no_local_build(Some("remot"), Some("local"), None));
        // No switch value at all → the mode word alone.
        assert!(resolve_no_local_build(None, Some(" Remote "), None));
        assert!(!resolve_no_local_build(None, Some(""), None));
        // Nothing above the settings rung → that rung, which takes a boolean or the mode word.
        assert!(resolve_no_local_build(None, None, Some("on")));
        assert!(resolve_no_local_build(None, None, Some("remote")));
        assert!(!resolve_no_local_build(Some("nonsense"), None, Some("0")));
        // Nothing set anywhere → the pre-#823 path, disarmed.
        assert!(!resolve_no_local_build(None, None, None));
        assert!(!resolve_no_local_build(
            Some(""),
            Some("   "),
            Some("nonsense")
        ));
    }

    /// #823 review finding 1: `allow` is the operator's explicit escape, and it must CONCLUDE the
    /// rung rather than fall through — writing it at the top has to beat a `remote` that a lower
    /// rung still carries, or the escape would be silently re-armed by an inherited value.
    #[test]
    fn allow_is_an_explicit_off_at_every_rung() {
        // At the switch rung, against `remote` below it.
        assert!(!resolve_no_local_build(
            Some("allow"),
            Some("remote"),
            Some("remote")
        ));
        assert!(!resolve_no_local_build(Some(" ALLOW "), None, None));
        // At the mode rung, against a `remote` setting below it.
        assert!(!resolve_no_local_build(None, Some("allow"), Some("remote")));
        // At the settings rung.
        assert!(!resolve_no_local_build(None, None, Some("allow")));
        // `remote` still wins where it is stated, and `allow` is not a boolean word.
        assert!(resolve_no_local_build(Some("remote"), Some("allow"), None));
        assert!(!is_boolean_value(Some("allow")));
    }

    /// The boolean words are exactly the four truthy ones and the four offs — `remote` is a value,
    /// but NOT a boolean, and telling those apart is what [`resolve_no_local_build`] is built on.
    #[test]
    fn only_the_eight_boolean_words_count_as_a_boolean() {
        for yes in ["1", "true", "YES", "On", " on "] {
            assert!(is_boolean_value(Some(yes)), "{yes:?} is a boolean word");
        }
        for no in ["0", "false", "NO", "Off", " off "] {
            assert!(is_boolean_value(Some(no)), "{no:?} is a boolean word");
        }
        for other in [None, Some(""), Some("   "), Some("remote"), Some("remot")] {
            assert!(!is_boolean_value(other), "{other:?} is NOT a boolean word");
        }
    }

    /// #680 step 2: the description cap is OFF unless a POSITIVE integer is given. A typo must
    /// never silently rewrite the text a model is told about a tool, so every malformed value —
    /// including `0` and a negative — leaves the surface untouched. Pure, so no test mutates (or
    /// races on) the process environment.
    #[test]
    fn tool_desc_cap_is_off_unless_positive_integer() {
        for off in [
            None,
            Some(""),
            Some("   "),
            Some("0"),
            Some("-1"),
            Some("off"),
            Some("nonsense"),
            Some("800x"),
            Some("800.5"),
        ] {
            assert_eq!(tool_desc_cap(off), None, "{off:?} must leave the cap OFF");
        }
        assert_eq!(tool_desc_cap(Some("800")), Some(800));
        assert_eq!(
            tool_desc_cap(Some(" 800 ")),
            Some(800),
            "outer space is trimmed"
        );
        assert_eq!(tool_desc_cap(Some("1")), Some(1));
    }

    /// #699 stage 1: the memory prefetch is ON unless explicitly falsy (#76). Unset, empty and
    /// every typo stay ON; only an explicit `0`/`off` opts out. Pure, so no test mutates (or races
    /// on) the process environment.
    #[test]
    fn memory_prefetch_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("2"),
            Some("enabled"),
        ] {
            assert!(
                memory_prefetch_enabled(on),
                "{on:?} must leave the memory prefetch ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !memory_prefetch_enabled(Some(off)),
                "{off:?} must leave the memory prefetch OFF"
            );
        }
    }

    /// #699 stage 2: the memory hot set is ON unless explicitly falsy (#76). Unset, empty and
    /// every typo stay ON; only an explicit `0`/`off` opts out. Pure, so no test mutates (or races
    /// on) the process environment.
    #[test]
    fn memory_hotset_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("2"),
            Some("enabled"),
        ] {
            assert!(
                memory_hotset_enabled(on),
                "{on:?} must leave the memory hot set ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !memory_hotset_enabled(Some(off)),
                "{off:?} must leave the memory hot set OFF"
            );
        }
    }

    /// #711 S2: the companion's memory duty is ON unless explicitly falsy (#76), and it is a
    /// switch of its OWN, so turning S1's `JACK_COMPANION` off must never silently disarm it via
    /// this helper. Pure, so no test mutates (or races on) the process environment.
    #[test]
    fn companion_memory_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("2"),
            Some("enabled"),
        ] {
            assert!(
                companion_memory_enabled(on),
                "{on:?} must leave the companion's memory duty ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !companion_memory_enabled(Some(off)),
                "{off:?} must leave the companion's memory duty OFF"
            );
        }
    }

    /// #711 S3: the companion's steer stage is ON unless explicitly falsy (#76), and like S2 it is
    /// a switch of its OWN. Pure, so no test mutates (or races on) the process environment.
    #[test]
    fn companion_steer_is_on_unless_explicitly_falsy() {
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("2"),
            Some("maybe"),
            Some("enabled"),
        ] {
            assert!(
                companion_steer_enabled(on),
                "{on:?} must leave the companion's steer stage ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !companion_steer_enabled(Some(off)),
                "{off:?} must leave the companion's steer stage OFF"
            );
        }
    }

    #[test]
    fn companion_interrupt_is_on_unless_explicitly_falsy() {
        // The same table as S3's switch, and deliberately so: a stage switch that accepted a value
        // the neighbour's rejects would make one operator env file mean two different things.
        for on in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("2"),
            Some("maybe"),
            Some("enabled"),
        ] {
            assert!(
                companion_interrupt_enabled(on),
                "{on:?} must leave the companion's interrupt stage ON"
            );
        }
        for off in ["0", "false", "no", "off", "FALSE", " off "] {
            assert!(
                !companion_interrupt_enabled(Some(off)),
                "{off:?} must leave the companion's interrupt stage OFF"
            );
        }
    }

    #[test]
    fn settings_layers_use_jacks_own_paths() {
        let layers = SettingsLayers::resolve(Path::new("/w/proj"), Path::new("/cfg"));
        assert_eq!(
            layers.managed,
            PathBuf::from("/etc/jack/managed-settings.json")
        );
        assert_eq!(layers.user, PathBuf::from("/cfg/settings.json"));
        assert_eq!(layers.project, PathBuf::from("/w/proj/.jack/settings.json"));
        assert_eq!(
            layers.local,
            PathBuf::from("/w/proj/.jack/settings.local.json")
        );
    }

    #[test]
    fn first_set_picks_the_first_populated_key() {
        let env: HashMap<&str, &str> = [
            ("PROBE_A", "value-a"),
            ("PROBE_B", "value-b"),
            ("EMPTY", ""),
        ]
        .into_iter()
        .collect();
        let get = |k: &str| env.get(k).map(|v| (*v).to_string());
        assert_eq!(
            first_set(get, &["JACK_MODEL", "PROBE_A", "PROBE_B"]),
            Some("value-a".to_string())
        );
        // an empty value is skipped.
        assert_eq!(
            first_set(get, &["EMPTY", "PROBE_B"]),
            Some("value-b".into())
        );
        // none set → None.
        assert_eq!(first_set(get, &["MISSING"]), None);
    }

    /// #726: the memory switch's rule, pinned as a value rather than only through a launch.
    ///
    /// Three things matter and each is its own assertion: the default is UNCHANGED (an install that
    /// never heard of `JACK_MEMORY` must run exactly as before), the two non-default arms are
    /// selected by the words an operator types, and an UNREADABLE value never disables anything —
    /// the typo direction that fails invisibly.
    #[test]
    fn resolve_memory_mode_defaults_to_managed_and_never_disables_on_a_typo() {
        // Unset: today's behaviour, and nothing said about it.
        assert_eq!(resolve_memory_mode(None), (MemoryMode::Managed, None));
        // An explicit `managed` is the default too, and is silent for the same reason.
        assert_eq!(
            resolve_memory_mode(Some("managed")),
            (MemoryMode::Managed, None)
        );
        assert_eq!(
            resolve_memory_mode(Some(" MANAGED ")),
            (MemoryMode::Managed, None)
        );

        // The two arms the issue names; each says what it did.
        for raw in ["off", "OFF", " off "] {
            let (mode, notice) = resolve_memory_mode(Some(raw));
            assert_eq!(mode, MemoryMode::Off, "{raw:?}");
            let notice = notice.expect("an OFF tier must state itself at launch");
            assert!(notice.contains("NO SAGE node"), "{notice}");
            assert!(
                notice.contains("choice and not a breakage"),
                "an absent tier must never read as broken: {notice}"
            );
        }
        for raw in ["remote", "REMOTE"] {
            let (mode, notice) = resolve_memory_mode(Some(raw));
            assert_eq!(mode, MemoryMode::Remote, "{raw:?}");
            let notice = notice.expect("the remote arm must name the node it uses");
            assert!(notice.contains("JACK_SAGE_URL"), "{notice}");
            assert!(notice.contains("never starts or provisions"), "{notice}");
        }

        // The typo direction: `of`, `remot`, the empty string. Each stays MANAGED and warns, so a
        // misspelling can never remove a backend silently.
        for raw in ["of", "remot", "", "yes", "on", "local"] {
            let (mode, notice) = resolve_memory_mode(Some(raw));
            assert_eq!(mode, MemoryMode::Managed, "{raw:?} must not disable memory");
            let notice = notice.expect("an unreadable value must be reported, never silent");
            assert!(notice.contains("warning:"), "{notice}");
            assert!(notice.contains("stays MANAGED"), "{notice}");
        }
        // The empty string is the one subtle case: it is SET but carries no word, so it is not a
        // readable arm. `first_set` skips it and falls through to the next key, which is what
        // keeps the process-level read on the default when an operator exports an empty switch.
        // Both cases are pinned through the pure `first_set` with a supplied getter: reading the
        // REAL environment here would make the test depend on how the runner was invoked.
        let empty_then_value = |key: &str| match key {
            "EMPTY_PROBE" => Some(String::new()),
            "VALUE_PROBE" => Some("off".to_string()),
            _ => None,
        };
        assert_eq!(
            first_set(empty_then_value, &["EMPTY_PROBE", "VALUE_PROBE"]),
            Some("off".to_string()),
            "an exported-but-empty switch is skipped, never read as a value"
        );
        assert_eq!(first_set(|_: &str| None, MEMORY_KEYS), None);
    }

    /// #923: the OFF words include the numeric one, `0`.
    ///
    /// The three arms are words, so an operator reaches for the numeric form — and `0` is the exact
    /// falsy token this crate's own switches already read (`cap_escape_enabled`). Falling into the
    /// unreadable arm here is not a cosmetic miss: `Managed` bypasses every `off` guard in
    /// `jack-cli`, so the session spawns the SAGE node and its orphan watchdog it was told not to
    /// run, and both outlive it (#923, observed on the operator's laptop).
    #[test]
    fn the_off_words_include_the_numeric_one() {
        for raw in ["0", " 0 ", "false", "FALSE", "no", "NO"] {
            let (mode, notice) = resolve_memory_mode(Some(raw));
            assert_eq!(mode, MemoryMode::Off, "{raw:?} must disable memory");
            let notice = notice.expect("an OFF tier must state itself at launch");
            assert!(notice.contains("NO SAGE node"), "{notice}");
        }
        // `on` is still not a word — only `off` and its falsy spellings are — so it stays MANAGED.
        assert_eq!(resolve_memory_mode(Some("on")).0, MemoryMode::Managed);
    }

    /// #372: the per-model defaults from the #826 harness results — user on Qwen4 and DeepSeek
    /// V4.x, system on Qwen3.6 and on any model the harness did not name; an explicit env value
    /// still wins over the default in both directions.
    #[test]
    fn the_system_placement_default_follows_the_model() {
        use super::SystemPlacement::{System, User};
        for model in [
            "Qwen4",
            "qwen4-flash",
            "Qwen-4-32B",
            "DeepSeek-V4.1-Flash",
            "deepseek/DeepSeek-V4.1",
        ] {
            assert_eq!(default_system_placement_for_model(model), User, "{model}");
            assert_eq!(
                resolve_system_placement_for_model(None, model),
                User,
                "{model}"
            );
        }
        for model in [
            "Qwen3.6",
            "qwen3.6-plus",
            "some-other-model",
            "",
            "unknown-model",
        ] {
            assert_eq!(default_system_placement_for_model(model), System, "{model}");
            assert_eq!(
                resolve_system_placement_for_model(None, model),
                System,
                "{model}"
            );
        }
        // Explicit env wins in both directions, and a blank/unparsable value falls to the default.
        assert_eq!(
            resolve_system_placement_for_model(Some("system"), "DeepSeek-V4.1-Flash"),
            System
        );
        assert_eq!(
            resolve_system_placement_for_model(Some("user"), "Qwen3.6"),
            User
        );
        assert_eq!(
            resolve_system_placement_for_model(Some("  "), "DeepSeek-V4.1-Flash"),
            User
        );
        assert_eq!(
            resolve_system_placement_for_model(Some("bogus"), "Qwen3.6"),
            System
        );
    }

    /// #826: the placement rule, pinned as a value. The DEFAULT must be today's `system` for every
    /// spelling except one readable `user`, because that is the only direction whose wrong answer is
    /// "the body we already trust".
    #[test]
    fn resolve_system_placement_defaults_to_system_on_everything_but_user() {
        assert_eq!(resolve_system_placement(None), SystemPlacement::System);
        assert_eq!(resolve_system_placement(Some("")), SystemPlacement::System);
        assert_eq!(
            resolve_system_placement(Some("   ")),
            SystemPlacement::System
        );
        assert_eq!(
            resolve_system_placement(Some("system")),
            SystemPlacement::System
        );
        // A typo or an arm from another switch keeps today's body.
        for raw in ["usr", "user2", "prompt", "on", "1", "userr"] {
            assert_eq!(
                resolve_system_placement(Some(raw)),
                SystemPlacement::System,
                "{raw:?} must not move the prompt"
            );
        }
        // The one arm that moves it, in the spellings an operator types.
        for raw in ["user", "USER", " user ", "User"] {
            assert_eq!(
                resolve_system_placement(Some(raw)),
                SystemPlacement::User,
                "{raw:?}"
            );
        }
    }

    /// #726: the arms' own spellings, so a log line or a vitals row cannot drift from the word the
    /// operator typed.
    #[test]
    fn memory_mode_words_are_the_ones_an_operator_types() {
        assert_eq!(MemoryMode::Managed.as_str(), "managed");
        assert_eq!(MemoryMode::Remote.as_str(), "remote");
        assert_eq!(MemoryMode::Off.as_str(), "off");
    }

    /// The env chains carry the `JACK_*` name ONLY — the legacy vendor fallbacks were removed
    /// (#153 class 2; operator ruling 2026-10-13). A vendor name reappearing here would silently
    /// re-admit legacy resolution, so this is asserted, not assumed.
    #[test]
    fn env_key_chains_are_jack_only() {
        for chain in [
            BASE_URL_KEYS,
            API_KEY_KEYS,
            MODEL_KEYS,
            CONFIG_DIR_KEYS,
            SAGE_URL_KEYS,
            // #726: the memory switch. Jack's own name like every other knob — a shared spelling
            // here would let another tool's profile decide whether Jack runs a memory tier.
            MEMORY_KEYS,
            PROVIDER_KEYS,
            JUDGE_URL_KEYS,
            JUDGE_MODEL_KEYS,
            JUDGE_API_KEY_KEYS,
            EMBED_API_KEY_KEYS,
            EMBED_URL_KEYS,
            EMBED_MODEL_KEYS,
            // #811: the embedder window. Jack's own name like the triple above it.
            EMBED_MAX_TOKENS_KEYS,
            // #676: the remote reranker triple. Opt-in, and every name is Jack's own (#153
            // class 2) — a shared vendor name here would let another tool's profile redirect
            // Jack's reranker.
            RERANK_URL_KEYS,
            RERANK_MODEL_KEYS,
            RERANK_KIND_KEYS,
            RERANK_API_KEY_KEYS,
            JUDGE_CHILD_KEYS,
            JUDGE_MANAGED_CONFIG_KEYS,
            JUDGE_MANIFEST_KEYS,
            JUDGE_PROVIDER_AUTO_KEYS,
            // #826: the system-prompt placement. Jack's own name like every other knob.
            SYSTEM_PLACEMENT_KEYS,
            // #735: the cold judge window. Jack's own name like every other knob.
            JUDGE_COLD_TIMEOUT_MS_KEYS,
            DYNMEM_SCOPE_KEYS,
            DYNMEM_STORE_KEYS,
            DYN_MEM_QEXPAND_KEYS,
            DYN_MEM_REPORTBACK_KEYS,
            DYN_MEM_SUFFICIENCY_GATE_KEYS,
            DYN_MEM_CUELESS_BOUND_KEYS,
            // #680 Lever A: the output token cap. Jack's own name like every other knob.
            MAX_OUTPUT_TOKENS_KEYS,
            // #817: repeat shrink. Jack's own name, like every other knob.
            REPEAT_SHRINK_KEYS,
            // #153: the cap-escape escalation switch. Jack's own name, like every other knob.
            CAP_ESCAPE_KEYS,
            // #680 Lever B: the per-round thinking policy. Jack's own name, like every knob.
            THINK_POLICY_KEYS,
            // #661: the capped effort the `budget` policy states. Jack's own name, like every knob.
            THINK_BUDGET_EFFORT_KEYS,
            // #823: the local-build switch. Jack's own name, like every other knob.
            NO_LOCAL_BUILD_KEYS,
        ] {
            assert!(!chain.is_empty(), "a chain cannot be empty");
            for key in chain {
                assert!(
                    key.starts_with("JACK_"),
                    "chain must be JACK_ names: {chain:?}"
                );
            }
        }
    }

    /// #851: the same standard held to the plural spelling. `JACK_NO_LOCAL_BUILDS` is the name the
    /// issue uses, so it is the operator's vocabulary and is accepted as an alias — but every entry
    /// is still a `JACK_` name, and the original stays FIRST so it keeps winning where both are set.
    #[test]
    fn the_plural_switch_spelling_is_an_alias_behind_the_original() {
        assert_eq!(NO_LOCAL_BUILD_KEYS.first(), Some(&"JACK_NO_LOCAL_BUILD"));
        assert!(NO_LOCAL_BUILD_KEYS.contains(&"JACK_NO_LOCAL_BUILDS"));
        // Both spellings arm it through the same truthiness rule, so the alias is a spelling and
        // not a second switch with semantics of its own.
        for key in NO_LOCAL_BUILD_KEYS {
            assert!(no_local_build_enabled(Some("1")), "{key} must accept `1`");
            assert!(!no_local_build_enabled(Some("0")), "{key} must accept `0`");
        }
        // …and the alias really reaches the value, THROUGH THE CHAIN the launch site reads — not
        // merely through the truthiness rule, which would pass for a key nothing ever looks up.
        std::env::remove_var(NO_LOCAL_BUILD_KEYS[0]);
        std::env::set_var(NO_LOCAL_BUILD_KEYS[1], "1");
        assert_eq!(
            env_first_set(NO_LOCAL_BUILD_KEYS),
            Some("1".to_string()),
            "the plural spelling must carry the value on its own"
        );
        // With both set the singular wins, which is the ordering the doc comment promises.
        std::env::set_var(NO_LOCAL_BUILD_KEYS[0], "0");
        assert_eq!(
            env_first_set(NO_LOCAL_BUILD_KEYS),
            Some("0".to_string()),
            "the original spelling must win where both are set"
        );
        std::env::remove_var(NO_LOCAL_BUILD_KEYS[0]);
        std::env::remove_var(NO_LOCAL_BUILD_KEYS[1]);
    }

    /// #851 review: a value the switch cannot read is WARNED about, under the name that carried it
    /// — and a recognised value or an unset switch says nothing, so a correct launch stays silent.
    #[test]
    fn an_unreadable_switch_value_warns_once_and_names_the_accepted_words() {
        assert_eq!(
            no_local_build_value_notice("JACK_NO_LOCAL_BUILD", None),
            None
        );
        for recognised in ["1", "0", "on", "off", "YES", " remote ", "allow"] {
            assert_eq!(
                no_local_build_value_notice("JACK_NO_LOCAL_BUILD", Some(recognised)),
                None,
                "{recognised:?} is a value the switch reads"
            );
        }
        let notice = no_local_build_value_notice("JACK_NO_LOCAL_BUILDS", Some("yess"))
            .expect("a typo must be reported");
        assert!(notice.starts_with("warning: "), "{notice}");
        // Answered in the spelling the operator used, not corrected to the singular.
        assert!(notice.contains("JACK_NO_LOCAL_BUILDS=`yess`"), "{notice}");
        // It names the accepted words, so the line is actionable rather than merely a complaint.
        for accepted in ["1/true/yes/on", "0/false/no/off", "remote", "allow"] {
            assert!(notice.contains(accepted), "{notice}");
        }
    }

    /// #207: the SAGE node opt-in is Jack's OWN name. `SAGE_API_URL` is a name another tool's
    /// profile exports for its own node; a shared name let another tool's profile silently
    /// redirect Jack's brain. Assert the chain NEVER names it, so it cannot be re-admitted as a
    /// fallback without this going RED.
    #[test]
    fn sage_url_chain_is_jack_sage_url_never_the_vendor_shared_name() {
        assert_eq!(SAGE_URL_KEYS.len(), 1);
        assert_eq!(SAGE_URL_KEYS[0], "JACK_SAGE_URL");
        assert!(
            !SAGE_URL_KEYS.iter().any(|k| k.contains("SAGE_API_URL")),
            "SAGE_API_URL must never be a SAGE URL key: {SAGE_URL_KEYS:?}"
        );
    }

    /// `env_first_set` reads the real process environment through [`first_set`]. Proven WITHOUT
    /// mutating shared process state (a name no process sets → `None`; the primary key of a
    /// chain we set HERE is race-free because the names are unique to this test).
    #[test]
    fn env_first_set_reads_the_process_env_through_first_set() {
        std::env::set_var("JACK_FIRST_SET_PROBE", "primary");
        std::env::set_var("FALLBACK_FIRST_SET_PROBE", "legacy");
        assert_eq!(
            env_first_set(&[
                "JACK_FIRST_SET_PROBE",
                "FALLBACK_FIRST_SET_PROBE",
                "MISSING_FIRST_SET_PROBE",
            ]),
            Some("primary".to_string()),
            "the primary key wins when set"
        );
        std::env::remove_var("JACK_FIRST_SET_PROBE");
        assert_eq!(
            env_first_set(&["JACK_FIRST_SET_PROBE", "FALLBACK_FIRST_SET_PROBE"]),
            Some("legacy".to_string()),
            "the fallback is used when the primary is unset"
        );
        std::env::remove_var("FALLBACK_FIRST_SET_PROBE");
        assert_eq!(
            env_first_set(&["JACK_FIRST_SET_PROBE", "FALLBACK_FIRST_SET_PROBE"]),
            None
        );
    }

    #[test]
    fn read_layer_absent_is_none_present_parses() {
        let dir = std::env::temp_dir().join(format!("jack-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("nope.json");
        assert_eq!(read_layer(&missing).unwrap(), None);

        let present = dir.join("settings.json");
        std::fs::write(&present, r#"{"model":"m"}"#).unwrap();
        assert_eq!(read_layer(&present).unwrap().unwrap()["model"], "m");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #856 item 3: a settings file that is a SYMLINK is refused, not silently followed.
    ///
    /// `read_to_string` used to follow the link, so a layer could be a link to a file the session
    /// does own while every reader believed it read the layer. The refusal must be an `Err` (not
    /// `Ok(None)`, which every caller reads as "no layer") and must name the path.
    #[cfg(unix)]
    #[test]
    fn read_layer_refuses_a_symlinked_settings_file() {
        let dir = std::env::temp_dir().join(format!("jack-cfg856-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real-settings.json");
        std::fs::write(&real, r#"{"model":"m"}"#).unwrap();
        let link = dir.join("settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        // #856 M1: a link resolving inside the home is now READ, so the refusal is asserted with an
        // explicit home that does not contain the target — that keeps the case deterministic
        // wherever the test's scratch directory happens to sit.
        let elsewhere = dir.join("other-home");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert_eq!(
            read_settings_with_home(&link, Some(&dir)).unwrap(),
            r#"{"model":"m"}"#,
            "a link inside the home is followed (#856 M1)"
        );
        let err = read_settings_with_home(&link, Some(&elsewhere))
            .expect_err("a symlinked layer out of the home must be refused");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let message = err.to_string();
        assert!(message.contains("symlink"), "{message}");
        assert!(message.contains("settings.json"), "{message}");
        assert!(message.contains("$HOME"), "{message}");
        assert!(message.contains("#856"), "{message}");
        // The target itself is always readable, so the refusal is about the LINK, not the content.
        assert_eq!(
            read_settings_with_home(&real, Some(&dir)).unwrap(),
            r#"{"model":"m"}"#
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #856 M1: a link the OPERATOR made inside their own home is followed on the read side.
    ///
    /// Refusing every link broke the commonest real layout — a dotfile manager (stow, chezmoi)
    /// installs the settings file AS a link — and dropped the layer silently. So a link resolving
    /// inside the home is read; the writes keep `O_NOFOLLOW`.
    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_home_is_followed_when_reading() {
        let home = std::env::temp_dir().join(format!("jack-cfg856m1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let store = home.join("dotfiles");
        std::fs::create_dir_all(&store).unwrap();
        let real = store.join("settings.json");
        std::fs::write(&real, r#"{"model":"m"}"#).unwrap();
        let link = home.join("settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(
            read_settings_with_home(&link, Some(&home)).unwrap(),
            r#"{"model":"m"}"#
        );
        // The same link is still refused when the home is somewhere else — the rule is the target's
        // location, not the mere fact of being a link.
        let elsewhere = home.join("other-home");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let err = read_settings_with_home(&link, Some(&elsewhere))
            .expect_err("a link out of the home must still be refused");
        assert!(err.to_string().contains("out of $HOME"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A RELATIVE link target is resolved against the link's own directory, which is what a
    /// hand-made `ln -s ../dotfiles/settings.json` produces.
    #[cfg(unix)]
    #[test]
    fn a_relative_link_inside_the_home_is_followed() {
        let home = std::env::temp_dir().join(format!("jack-cfg856rel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("dotfiles")).unwrap();
        std::fs::create_dir_all(home.join("cfg")).unwrap();
        std::fs::write(home.join("dotfiles/settings.json"), r#"{"model":"r"}"#).unwrap();
        let link = home.join("cfg/settings.json");
        std::os::unix::fs::symlink("../dotfiles/settings.json", &link).unwrap();

        assert_eq!(
            read_settings_with_home(&link, Some(&home)).unwrap(),
            r#"{"model":"r"}"#
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #863 M1: the containment test is canonicalised, so a `..` target cannot walk through it. A
    /// `starts_with` on the spelling matches `$HOME/../outside`, which resolves outside the home.
    #[cfg(unix)]
    #[test]
    fn a_link_that_dots_out_of_the_home_is_refused() {
        let base = std::env::temp_dir().join(format!("jack-cfg863dot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let outside = base.join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("settings.json"), r#"{"model":"o"}"#).unwrap();
        let link = home.join("settings.json");
        std::os::unix::fs::symlink("../outside/settings.json", &link).unwrap();

        // The lexical test the old code used would have passed: it is the same spelling prefix.
        let lexical = home.join("../outside/settings.json");
        assert!(
            lexical.starts_with(&home),
            "{lexical:?} passes the lexical test"
        );

        let err =
            read_settings_with_home(&link, Some(&home)).expect_err("a `..` target is outside");
        assert!(err.to_string().contains("out of $HOME"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// #863 M1: only a link the OPERATOR made may be followed — a target another user owns can be
    /// rewritten underneath Jack, so following it is not an operator decision.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_another_user_owns_is_refused() {
        // `/etc/hostname` is root-owned and the suite does not run as root.
        if std::fs::metadata("/etc/hostname").is_err() {
            return;
        }
        let home = std::env::temp_dir().join(format!("jack-cfg863own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let link = home.join("settings.json");
        std::os::unix::fs::symlink("/etc/hostname", &link).unwrap();

        let err = read_settings_with_home(&link, Some(&home)).expect_err("not operator-owned");
        assert!(err.to_string().contains("another user owns"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A link to a FIFO is refused even inside the home, and a link chain is cut off rather than
    /// followed forever.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_non_file_or_a_loop_is_refused() {
        let home = std::env::temp_dir().join(format!("jack-cfg856loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let dir_link = home.join("settings.json");
        std::fs::create_dir_all(home.join("a-directory")).unwrap();
        std::os::unix::fs::symlink(home.join("a-directory"), &dir_link).unwrap();
        let err = read_settings_with_home(&dir_link, Some(&home))
            .expect_err("a link to a directory is not a layer");
        assert!(err.to_string().contains("not a regular file"), "{err}");

        let one = home.join("one.json");
        let two = home.join("two.json");
        std::os::unix::fs::symlink(&two, &one).unwrap();
        std::os::unix::fs::symlink(&one, &two).unwrap();
        let err =
            read_settings_with_home(&one, Some(&home)).expect_err("a link loop must be refused");
        assert!(err.to_string().contains("symlink chain"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #856 item 3 on the LOCAL layer specifically: `settings.local.json` is the file a per-project
    /// operator override lands in, and the symlink refusal must cover it and not only `settings.json`.
    #[cfg(unix)]
    #[test]
    fn read_layer_refuses_a_symlinked_local_settings_file() {
        let dir = std::env::temp_dir().join(format!("jack-cfg856c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real-local.json");
        std::fs::write(&real, r#"{"model":"n"}"#).unwrap();
        let link = dir.join("settings.local.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        // #856 M1: a link inside the home is read, so the refusal is asserted against an explicit
        // home that does not contain the target.
        let elsewhere = dir.join("other-home");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert_eq!(
            read_settings_with_home(&link, Some(&dir)).unwrap(),
            r#"{"model":"n"}"#,
            "a link inside the home is followed (#856 M1)"
        );
        let err = read_settings_with_home(&link, Some(&elsewhere))
            .expect_err("a symlinked local layer out of the home must be refused");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let message = err.to_string();
        assert!(message.contains("symlink"), "{message}");
        assert!(message.contains("settings.local.json"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #856 item 3, the other non-regular case: a DIRECTORY at a layer path is refused rather than
    /// reported as an ordinary read error from a different place.
    #[test]
    fn read_layer_refuses_a_non_regular_settings_file() {
        let dir = std::env::temp_dir().join(format!("jack-cfg856b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layer = dir.join("settings.json");
        std::fs::create_dir_all(&layer).unwrap();
        let err = read_layer(&layer).expect_err("a directory is not a layer");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("not a regular file"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (local > project > user), and an absent key is `None` — the neutral state that leaves the
    /// run resolving `JACK_THINKING` as it did before the key existed.
    #[test]
    fn thinking_setting_follows_layer_precedence_and_absent_is_none() {
        let root = std::env::temp_dir().join(format!("jack-thinking-{}", std::process::id()));
        let cwd = root.join("proj");
        let home = root.join("home");
        let _ = std::fs::remove_dir_all(&root);
        for dir in [cwd.join(PROJECT_SETTINGS_DIR), home.clone()] {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let layers = SettingsLayers::resolve(&cwd, &home);

        // Nothing configured anywhere: absent is None, not a default mode. A default here would
        // silently override every existing launch's `JACK_THINKING`.
        assert_eq!(thinking_setting(&layers), None, "absent must stay absent");

        // user -> project -> local, each layer winning over the one below it.
        std::fs::write(&layers.user, r#"{"thinking":"user-mode"}"#).unwrap();
        assert_eq!(thinking_setting(&layers).as_deref(), Some("user-mode"));

        std::fs::write(&layers.project, r#"{"thinking":"project-mode"}"#).unwrap();
        assert_eq!(
            thinking_setting(&layers).as_deref(),
            Some("project-mode"),
            "project must beat user"
        );

        std::fs::write(&layers.local, r#"{"thinking":"local-mode"}"#).unwrap();
        assert_eq!(
            thinking_setting(&layers).as_deref(),
            Some("local-mode"),
            "local must beat project and user"
        );

        // A present-but-blank key is not a value: the next layer is consulted rather than letting a
        // blank line in the highest-precedence file mask a real setting below it.
        std::fs::write(&layers.local, r#"{"thinking":"   "}"#).unwrap();
        assert_eq!(
            thinking_setting(&layers).as_deref(),
            Some("project-mode"),
            "a blank key must fall through to the next layer"
        );
        // A non-string value is not a mode either.
        std::fs::write(&layers.local, r#"{"thinking":true}"#).unwrap();
        assert_eq!(thinking_setting(&layers).as_deref(), Some("project-mode"));

        // A layer that will not parse contributes nothing (fail-open), so the layer below still
        // answers: a broken settings file must not change what the actuator does with its reasoning.
        std::fs::write(&layers.local, "{not json").unwrap();
        assert_eq!(
            thinking_setting(&layers).as_deref(),
            Some("project-mode"),
            "an unparseable layer must be skipped, not fatal"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The clean break: Jack does NOT fall back to a legacy config home. A HOME holding only a
    /// populated legacy config dir resolves to `.jack` — this is the negative assertion the
    /// operator's ruling turns on (#153).
    #[test]
    fn a_populated_legacy_home_is_not_consulted() {
        let home = Path::new("/home/u");
        let resolved = resolve_config_home(None, home);
        assert_eq!(resolved, PathBuf::from("/home/u/.jack"));
        assert_ne!(resolved, PathBuf::from("/home/u/.legacy"));
    }

    #[test]
    fn read_mcp_servers_returns_raw_entries() {
        let dir = std::env::temp_dir().join(format!("jack-mcp-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(".mcp.json");
        std::fs::write(
            &file,
            r#"{"mcpServers":{"probe":{"command":"python3","args":["s.py"]},"sse1":{"type":"sse","url":"http://h/sse"}}}"#,
        )
        .unwrap();
        let servers = read_mcp_servers(&file).unwrap().unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers["probe"]["command"], "python3");
        assert_eq!(servers["probe"]["args"][0], "s.py");
        assert_eq!(servers["sse1"]["type"], "sse");
        assert_eq!(servers["sse1"]["url"], "http://h/sse");
        // a file with no `mcpServers` → None (not an empty map).
        std::fs::write(&file, r#"{"other":1}"#).unwrap();
        assert!(read_mcp_servers(&file).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #386: a fresh config home is born owner-only (0700) whatever the umask, an existing private
    /// one is left alone, and a group/world-readable one is tightened AND reported — the one choke
    /// point every writer goes through.
    #[cfg(unix)]
    #[test]
    fn a_new_config_home_is_born_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg386a-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("cfg");

        assert_eq!(
            ensure_private_config_home(&home).unwrap(),
            ConfigHomePrivacy::Created
        );
        let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, CONFIG_HOME_MODE,
            "a fresh config home must be owner-only"
        );

        // Second call: already private, nothing to report.
        assert_eq!(
            ensure_private_config_home(&home).unwrap(),
            ConfigHomePrivacy::AlreadyPrivate
        );

        // An EMPTY home that is group/world-readable is tightened silently (#578): there was
        // nothing in it for another user to read, so no notice is warranted.
        set_mode(&home, 0o755).unwrap();
        assert_eq!(
            ensure_private_config_home(&home).unwrap(),
            ConfigHomePrivacy::TightenedEmpty
        );
        assert_eq!(
            privacy_notice(ConfigHomePrivacy::TightenedEmpty, &home),
            None,
            "an empty home must be tightened without a word"
        );
        let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, CONFIG_HOME_MODE);

        // A home that already HELD content is tightened AND reported — that is the case an
        // outsider could have read.
        std::fs::write(home.join("settings.json"), "{}").unwrap();
        set_mode(&home, 0o755).unwrap();
        assert_eq!(
            ensure_private_config_home(&home).unwrap(),
            ConfigHomePrivacy::Tightened
        );
        assert!(
            privacy_notice(ConfigHomePrivacy::Tightened, &home).is_some(),
            "a populated home must report the tightening"
        );
        let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, CONFIG_HOME_MODE);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// #386: the startup call tightens an existing home but must NOT create one — a read-only verb
    /// (`--dump-*`, `takeover session list`) must leave no directory behind.
    #[test]
    fn tightening_never_creates_a_missing_config_home() {
        let root = std::env::temp_dir().join(format!("jack-cfg386b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("cfg");
        assert_eq!(
            tighten_existing_config_home(&home).unwrap(),
            ConfigHomePrivacy::AlreadyPrivate
        );
        assert!(!home.exists(), "tighten must not create the config home");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #386: a Jack-created state file is owner-only at creation, and an existing world-readable
    /// one is narrowed on the next append.
    #[cfg(unix)]
    #[test]
    fn private_files_are_born_0600_and_older_ones_are_narrowed() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg386c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let fresh = root.join("fresh.jsonl");
        let created = open_private_append(&fresh).unwrap();
        drop(created);
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, PRIVATE_FILE_MODE, "a fresh file must be 0600");

        // A file written before #386 keeps its old 0644 bits until the next write narrows it.
        let old = root.join("old.jsonl");
        std::fs::write(&old, "x").unwrap();
        set_mode(&old, 0o644).unwrap();
        let appended = open_private_append(&old).unwrap();
        drop(appended);
        let mode = std::fs::metadata(&old).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, PRIVATE_FILE_MODE,
            "an existing transcript must be narrowed to 0600"
        );

        // The atomic-write temp file: created exclusively, owner-only.
        let tmp = root.join(".tmp");
        let new = open_private_new(&tmp).unwrap();
        drop(new);
        let mode = std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, PRIVATE_FILE_MODE);
        assert!(
            open_private_new(&tmp).is_err(),
            "create_new must refuse an existing file"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// #386: a SUBDIRECTORY writer creates the config home too, so `create_private_dir_all` narrows
    /// every directory it created — the home among them — while leaving an existing ancestor alone.
    #[cfg(unix)]
    #[test]
    fn create_private_dir_all_narrows_every_directory_it_creates() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg386d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // The ancestor the caller already had is NOT Jack's to chmod.
        set_mode(&root, 0o755).unwrap();

        let home = root.join(".jack");
        let dynmem = home.join("dynmem");
        create_private_dir_all(&dynmem).unwrap();

        for dir in [home.as_path(), dynmem.as_path()] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode,
                CONFIG_HOME_MODE,
                "a directory this call created must be owner-only: {}",
                dir.display()
            );
        }
        let root_mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            root_mode, 0o755,
            "an existing ancestor above the config home must be left alone"
        );

        // A second call on an existing tree is a no-op, not an error.
        create_private_dir_all(&dynmem).unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    /// #578 MEDIUM 3: tightening REFUSES a path that is not a plain directory Jack may own — a path
    /// with `..` (which would chmod `$HOME`), a symlink (which would chmod its target), a regular
    /// file, and a directory owned by another user. None of them is narrowed; each names why.
    #[cfg(unix)]
    #[test]
    fn tightening_refuses_a_path_that_is_not_a_plain_owned_directory() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg578m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // `..` is refused before any metadata call — `~/.jack/..` is `$HOME`.
        let dotdot = root.join("cfg").join("..");
        let err = tighten_existing_config_home(&dotdot).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
        assert!(err.to_string().contains(".."), "{err}");

        // A symlink is refused rather than having its TARGET narrowed.
        let target = root.join("shared");
        std::fs::create_dir_all(&target).unwrap();
        set_mode(&target, 0o755).unwrap();
        let link = root.join("cfg-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = tighten_existing_config_home(&link).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
        assert!(err.to_string().contains("directory"), "{err}");
        let target_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            target_mode, 0o755,
            "the symlink's target must not be narrowed"
        );

        // A regular file is not a config home.
        let file = root.join("regular");
        std::fs::write(&file, "x").unwrap();
        set_mode(&file, 0o644).unwrap();
        let err = tighten_existing_config_home(&file).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
        let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o644, "a file must not be chmod-ed as a home");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// #578 LOW 6: a private open refuses to follow a symlink at the target path, so a pre-existing
    /// link at a transcript or ledger path cannot redirect the write or its narrowing elsewhere.
    #[cfg(unix)]
    #[test]
    fn private_opens_refuse_a_symlink_at_the_target() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg578l6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let victim = root.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        set_mode(&victim, 0o644).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(
            open_private_append(&link).is_err(),
            "append must not follow a symlink"
        );
        assert!(
            open_private_truncate(&link).is_err(),
            "truncate must not follow a symlink"
        );
        assert!(
            open_private_new(&link).is_err(),
            "create_new must refuse a symlink"
        );

        // The target keeps its content and its mode — the refusal narrowed nothing.
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(
            std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #578 HIGH 2 + MEDIUM 4: `write_private` is the spill/writer path — it creates the parent
    /// chain 0700 and the file 0600 whatever the umask, so a pasted payload is never world-readable.
    #[cfg(unix)]
    #[test]
    fn write_private_creates_owner_only_dirs_and_files() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jack-cfg578h2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let spill = root.join("tool-output").join("paste-1.txt");

        write_private(&spill, b"secret pasted text").unwrap();
        assert_eq!(
            std::fs::read_to_string(&spill).unwrap(),
            "secret pasted text"
        );
        let file_mode = std::fs::metadata(&spill).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, PRIVATE_FILE_MODE, "the spill file must be 0600");
        let dir_mode = std::fs::metadata(spill.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, CONFIG_HOME_MODE, "the spill dir must be 0700");

        let _ = std::fs::remove_dir_all(&root);
    }
}
