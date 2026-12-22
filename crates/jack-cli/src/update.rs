//! #299 — unattended self-update: the client side of the trust chain.
//!
//! The client downloads a prebuilt, signed tarball and must decide, entirely offline, whether to
//! run it. A checksum cannot answer that on its own: the digest is served by the same host as the
//! tarball, so whoever can replace one can replace the other. The signature is what binds the
//! build to the project's key, and this constant is the verifier — compiled into the binary, so it
//! cannot be swapped by the same attacker who serves the bytes.
//!
//! The secret key is an Actions secret (`secrets.JACK_UPDATE_SIGNING_KEY`, owned by the
//! supervisor); no lane ever holds it. This value is PUBLIC and safe to commit — it is the
//! minisign public-key line's base64 payload, byte-for-byte what `minisign -G` writes to the
//! `.pub` file.
//!
//! # Layout
//!
//! ```text
//! <prefix>/opt/jack/versions/<version>/bin/jack   every installed version, side by side
//! <prefix>/opt/jack/current -> versions/<version> the one that runs
//! <prefix>/bin/jack            -> ../opt/jack/current/bin/jack
//! ```
//!
//! Versions are siblings rather than an in-place rewrite, so a running process keeps executing the
//! tree it started from and the swap is one symlink rename. Nothing is ever overwritten in place.
//!
//! # Order of operations
//!
//! Download, verify and unpack all run OUTSIDE the lock. Only the `current` swap is locked, and a
//! smoke test follows it; if the smoke test fails the swap is undone and the version is marked
//! bad, so a broken build costs one launch instead of stranding the user.
//!
//! The one-shot migration of a flat install is the second writer on `current`, so it takes the
//! same lock. It MOVES the whole installed payload (see [`migrate_flat`]), not just the `jack`
//! binary: `install.sh` fills a prefix with `sage-gui`, the `jack-hunch` shim and `lib/jack`, and a
//! version torn down to one binary would take the node and the judge with it.
//!
//! # What this module does NOT do
//!
//! It never restarts a running session and never touches per-version data stores. Those are PR C
//! (the stale-session notice) and the documented forward-only stores respectively.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
#[cfg(any(feature = "tui", feature = "live-transport"))]
use serde_json::Value;

use crate::flip_lock::FlipLock;

/// The compiled-in minisign public key for the update manifest and its tarballs.
///
/// The RELEASE key: the public half of the secret the release job signs with. A build carrying a
/// different key rejects every genuine manifest, and that looks exactly like tampering, so this
/// must be the release key and not a stand-in.
pub const PUBLIC_KEY: &str = "RWSjL3wc4ePgfd1nrVEfHpHHBRoNhp/idqhvGahBiTO1WIIkHKHV6lK6";

/// Marker used before the key existed, so an unfilled build can say why verification failed
/// instead of claiming the signature is wrong. Kept for the `has_real_key` distinction.
pub const PLACEHOLDER_KEY: &str = "PLACEHOLDER_JACK_UPDATE_PUBLIC_KEY";

/// Override the compiled-in key, as the base64 payload alone.
///
/// The trust argument for a compiled-in key is that it cannot be swapped by whoever serves the
/// bytes. A RELEASE build therefore ignores the environment: the trust root is whatever the binary
/// was compiled with. The override exists only for builds that are not releases — the test suite,
/// which signs with a committed fixture key, and which reaches the key across a process boundary
/// `cfg(test)` cannot cross.
///
/// Which side of that a build is on is decided at COMPILE time, by whether the release workflow
/// baked in the repo (`JACK_RELEASE_REPO`, below). Deciding it then, rather than at run time, is
/// what keeps the rule intact: no reachable environment can move a shipped build off its key.
pub const PUBLIC_KEY_ENV: &str = "JACK_UPDATE_PUBLIC_KEY";

/// Whether this is a release build: only the release workflow sets `JACK_RELEASE_REPO`.
const IS_RELEASE_BUILD: bool = option_env!("JACK_RELEASE_REPO").is_some();

/// The environment's key, trimmed, when it carries one.
fn env_public_key() -> Option<String> {
    std::env::var(PUBLIC_KEY_ENV)
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// The key a verification actually runs against.
///
/// A release build always gets [`PUBLIC_KEY`]; any other build (tests, a local `cargo run`, a
/// `--all-features` CI job) may override it. `cfg(test)` adds the override to unit-test binaries of
/// a release build too, which cost nothing and keeps this testable.
#[must_use]
pub fn active_public_key() -> String {
    #[cfg(test)]
    if let Some(key) = env_public_key() {
        return key;
    }
    if !IS_RELEASE_BUILD {
        if let Some(key) = env_public_key() {
            return key;
        }
    }
    PUBLIC_KEY.to_owned()
}

/// Whether this build carries a real key yet (compiled in, or overridden).
#[must_use]
pub fn has_real_key() -> bool {
    active_public_key() != PLACEHOLDER_KEY
}

/// The platform slug this binary matches in the manifest.
///
/// The manifest keys are the release artifact names, so this is the only place the naming has to
/// agree with CI's.
#[must_use]
pub fn platform_slug() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-arm64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

// ---------------------------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------------------------

/// One platform's artifact, exactly as the signed manifest states it.
#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    /// Where to fetch the tarball.
    pub url: String,
    /// The sha256 the download must hash to.
    pub sha256: String,
    /// The byte length the download must have.
    pub size: u64,
    /// The tarball's own minisign signature, over the tarball bytes.
    pub signature: String,
}

/// The signed `jack-update.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    /// The version this manifest is for, e.g. `v0.2.3700`.
    pub version: String,
    /// The commit the artifacts were built from.
    pub sha: String,
    /// Per-platform artifacts, keyed by the same slug `platform_slug` produces.
    pub platforms: BTreeMap<String, Asset>,
}

impl Manifest {
    /// The artifact for one platform, if the manifest carries it.
    #[must_use]
    pub fn asset(&self, slug: &str) -> Option<&Asset> {
        self.platforms.get(slug)
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

/// Why an update did not happen.
///
/// Every variant stops before the flip except [`UpdateError::Smoke`], which is raised *after* it
/// so the caller knows a rollback already ran.
#[derive(Debug)]
pub enum UpdateError {
    /// No key was compiled into this build.
    NoKey,
    /// The manifest signature did not verify against [`PUBLIC_KEY`].
    BadManifestSignature(String),
    /// The tarball's sha256 or length disagreed with the manifest.
    BadDigest(String),
    /// The tarball signature did not verify.
    BadAssetSignature(String),
    /// The download failed.
    Fetch(String),
    /// Unpacking failed.
    Unpack(String),
    /// The manifest named a version that is not a safe single path component (#439).
    InvalidVersion(String),
    /// The smoke test after the flip failed; the swap has already been undone.
    Smoke(String),
    /// A filesystem step failed.
    Io(io::Error),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKey => write!(
                f,
                "no update public key is compiled into this build — every signature must fail"
            ),
            Self::BadManifestSignature(e) => write!(f, "manifest signature did not verify: {e}"),
            Self::BadDigest(e) => write!(f, "download did not match the manifest: {e}"),
            Self::BadAssetSignature(e) => write!(f, "tarball signature did not verify: {e}"),
            Self::Fetch(e) => write!(f, "download failed: {e}"),
            Self::Unpack(e) => write!(f, "unpack failed: {e}"),
            Self::InvalidVersion(e) => write!(f, "invalid version: {e}"),
            Self::Smoke(e) => write!(f, "the new build failed its smoke test: {e}"),
            Self::Io(e) => write!(f, "filesystem: {e}"),
        }
    }
}

impl From<io::Error> for UpdateError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

type Result<T> = std::result::Result<T, UpdateError>;

/// Whether `version` is a safe single path component (#439).
///
/// Only ASCII alphanumerics plus `.`, `-` and `+`, non-empty, with no `/`, `\`, `..`, or
/// leading/trailing `.`. This is the check both [`checked_version`] (after stripping the optional
/// release-tag `v`) and the on-disk directory-name checks use, so a name read back from disk is
/// never normalised into a different directory.
fn is_valid_version_component(version: &str) -> bool {
    !version.is_empty()
        && version != "."
        && version != ".."
        && !version.contains("..")
        && !version.contains('/')
        && !version.contains('\\')
        && !version.starts_with('.')
        && !version.ends_with('.')
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// Validate a version string before it is ever used as a path component (#439).
///
/// The manifest is signed, but a signed manifest can still carry `"version": ".."`, and
/// [`install_and_flip`] removes `<versions>/<version>` before renaming the staging tree into
/// place — so a malformed version would delete or write outside the version tree. The same string
/// also becomes the `current` symlink target and is read back from `.previous` during rollback.
///
/// One optional leading `v` is stripped (the release tag form `v0.2.999`); the remainder must be a
/// single safe path component ([`is_valid_version_component`]): ASCII alphanumerics plus `.`, `-`
/// and `+`, with no `/`, `\`, `..`, or leading/trailing `.`. That accepts the release forms
/// (`0.2.999`, `main-<hex>`) and RC/build forms (`0.2.1-rc.1+build`) while refusing anything that
/// could name another directory.
fn checked_version(raw: &str) -> Result<String> {
    let version = raw.strip_prefix('v').unwrap_or(raw);
    if !is_valid_version_component(version) {
        return Err(UpdateError::InvalidVersion(format!(
            "{raw:?} is not a single safe path component (ASCII letters, digits and '.', '-', '+' only; no '/', '\\', '..', or leading/trailing '.')"
        )));
    }
    Ok(version.to_owned())
}

/// The contained placeholder [`Layout::version_dir`] addresses when handed an invalid version.
const INVALID_VERSION_DIR: &str = ".invalid-version";

// ---------------------------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------------------------

/// The on-disk install, addressed off a prefix so it is testable against a temp dir.
#[derive(Debug, Clone)]
pub struct Layout {
    prefix: PathBuf,
}

impl Layout {
    /// Address an install prefix.
    #[must_use]
    pub fn new(prefix: impl Into<PathBuf>) -> Self {
        Self {
            prefix: prefix.into(),
        }
    }

    /// The default install, `~/.local` — the prefix `install.sh` defaults to.
    #[must_use]
    pub fn default_prefix() -> Self {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self::new(base.join(".local"))
    }

    /// The root the versions and `current` live under.
    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.prefix.join("opt").join("jack")
    }

    /// The `current` symlink.
    #[must_use]
    pub fn current(&self) -> PathBuf {
        self.root().join("current")
    }

    /// The versions directory.
    #[must_use]
    pub fn versions(&self) -> PathBuf {
        self.root().join("versions")
    }

    /// One version's directory.
    ///
    /// Defensively contained: a version that is not a safe single path component never escapes
    /// `versions/`, even if a caller forgot the entry-point check (#439). Entry points validate
    /// first and report the invalid value themselves.
    #[must_use]
    pub fn version_dir(&self, version: &str) -> PathBuf {
        if is_valid_version_component(version) {
            self.versions().join(version)
        } else {
            self.versions().join(INVALID_VERSION_DIR)
        }
    }

    /// The launcher the user types, `bin/jack` under the prefix.
    #[must_use]
    pub fn launcher(&self) -> PathBuf {
        self.prefix.join("bin").join("jack")
    }

    /// Prepare the directory skeleton.
    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(self.versions())?;
        if let Some(parent) = self.launcher().parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    /// The version `current` names, if any — only when it is a safe version component (#439).
    #[must_use]
    pub fn current_version(&self) -> Option<String> {
        let target = fs::read_link(self.current()).ok()?;
        let name = target.file_name()?.to_str()?;
        is_valid_version_component(name).then(|| name.to_owned())
    }
}

// ---------------------------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------------------------

/// What a migration did, for the caller to report.
#[derive(Debug, PartialEq, Eq)]
pub enum Migrated {
    /// Nothing to do: `current` already exists.
    AlreadyVersioned,
    /// A flat install was moved to `version` and `current` now points at it.
    Moved { version: String },
    /// There was no flat install to migrate.
    NothingToDo,
}

/// Every entry under Jack's OWN root (`<prefix>/opt/jack`) that a flat version has to carry:
/// the sibling payload in `bin/` and the judge's `lib/jack`. The shared `<prefix>/bin` is the
/// user's XDG bin directory, not Jack's, so nothing there is ever moved or renamed (#427).
/// Anything else in the prefix (`etc/`, `share/`, a user's own files) is not version-scoped and
/// stays where it is; `etc/jack` is per-install state that [`shape_version_tree`] copies forward
/// on each update instead.
const MOVED_ENTRIES: [&str; 2] = ["bin", "lib/jack"];

/// The relative target `bin/jack` must have for the launcher to follow `current`.
fn expected_launcher_target() -> PathBuf {
    Path::new("..")
        .join("opt")
        .join("jack")
        .join("current")
        .join("bin")
        .join("jack")
}

/// Whether a regular file is a Jack ELF — never execute it to find out, because a user-owned
/// file at `bin/jack` may be a wrapper script and running it would run arbitrary code.
///
/// The check is static: ELF magic plus Jack's own embedded strings (`jack ` and either the
/// running version or the updater's `jack update` prefix), which every Jack binary carries and a
/// shell wrapper, a random tool, or a copy of another program does not. This identifies a Jack
/// ELF across versions, so an older flat launcher is still adopted by a newer build (#427).
fn is_jack_elf(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if !bytes.starts_with(b"\x7fELF") || !bytes.windows(5).any(|w| w == b"jack ") {
        return false;
    }
    let version = running_version();
    let has_version = !version.is_empty()
        && bytes
            .windows(version.len())
            .any(|w| w == version.as_bytes());
    let has_updater_marker = bytes.windows(11).any(|w| w == b"jack update");
    has_version || has_updater_marker
}

/// Whether `<prefix>/bin/jack` may be replaced or linked by Jack.
///
/// Absent is fine (a fresh prefix), an already-correct symlink is fine, and a regular file is
/// fine only when it is a Jack ELF. Anything else — notably a user's shell-script wrapper — is
/// left completely untouched (#427).
fn launcher_is_safe(layout: &Layout) -> bool {
    let launcher = layout.launcher();
    match fs::symlink_metadata(&launcher) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::read_link(&launcher).is_ok_and(|t| t == expected_launcher_target())
        }
        Ok(meta) if meta.file_type().is_file() => is_jack_elf(&launcher),
        Ok(_) => false,
    }
}

/// Migrate a flat install to the versioned layout ONCE, then repoint the launcher through
/// `current`.
///
/// The move is a RENAME within one prefix, so it is atomic per entry and preserves modes, symlinks
/// and the payload's identity; a copy would double a ~100 MB Python runtime and silently diverge
/// from the flat tree the user has been running. Only Jack's OWN root (`<prefix>/opt/jack/bin`
/// and `<prefix>/opt/jack/lib/jack`) is adopted: the shared `<prefix>/bin` holds unrelated user
/// tools and is never touched (#427).
///
/// Ordering is the whole safety argument. The binary first is hard links into the version — same
/// inode, no copy of the binary — so the version is complete before anything points at it, and the
/// two steps that follow (`current`, then the launcher) are each a single rename over a name that
/// still resolves. The prefix therefore never has a moment without a working `bin/jack`.
///
/// A prefix that already carries `current` is left alone: the migration is one-shot, and re-running
/// it against a half-converted tree would move `bin/` out from under a live launcher. A launcher
/// that is not a Jack ELF (e.g. the operator's wrapper script) also stops the migration before
/// anything moves, leaving the whole prefix untouched.
pub fn migrate_flat(layout: &Layout, version: &str) -> Result<Migrated> {
    let version = checked_version(version)?;
    let version = version.as_str();
    layout.ensure()?;
    if layout.current().exists() {
        return Ok(Migrated::AlreadyVersioned);
    }
    if !launcher_is_safe(layout) {
        eprintln!(
            "jack update: {} was not created by Jack (not a Jack ELF); leaving the flat install untouched",
            layout.launcher().display()
        );
        return Ok(Migrated::NothingToDo);
    }
    // The payload lives under Jack's own root, never in the shared `<prefix>/bin`.
    let flat_root = layout.root();
    let flat = flat_root.join("bin").join("jack");
    // A symlink here means a previous migration already ran; `current` is the authority and it
    // exists by this point only if that migration completed, so nothing is owed.
    if !flat.is_file() || flat.is_symlink() {
        return Ok(Migrated::NothingToDo);
    }

    let dest = layout.version_dir(version);
    let dest_bin = dest.join("bin");
    fs::create_dir_all(&dest_bin)?;

    let lock = FlipLock::acquire(&flat_root);
    if lock.is_none() {
        eprintln!("jack update: the flip lock is held during the migration; continuing without it");
    }

    // The binary first, under its final name. A hard link shares the inode, so this costs nothing
    // and both the flat `bin/jack` and the version's stay runnable until the launcher is replaced.
    if fs::hard_link(&flat, dest_bin.join("jack")).is_err() {
        fs::copy(&flat, dest_bin.join("jack"))?;
    }

    // The payload, `bin/jack` excluded: it is already in place. Only Jack's OWN root is read.
    for entry in MOVED_ENTRIES {
        let from = flat_root.join(entry);
        if !from.exists() {
            continue;
        }
        let to = dest.join(entry);
        if entry == "bin" {
            // `to` already exists; merge the children in rather than renaming onto it, which would
            // fail on a non-empty directory.
            for child in fs::read_dir(&from)? {
                let child = child?;
                if child.file_name() == "jack" {
                    continue;
                }
                fs::rename(child.path(), to.join(child.file_name()))?;
            }
        } else {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            let _ = fs::remove_file(&to);
            let _ = fs::remove_dir_all(&to);
            fs::rename(&from, &to)?;
        }
    }
    let _ = fs::remove_file(&flat);
    let _ = fs::remove_dir(flat_root.join("bin"));

    // The version resolves the judge's managed config relative to ITSELF (`<exe_dir>/../etc`), so
    // the migrated tree needs the same snapshot `shape_version_tree` writes for a downloaded one.
    copy_managed_etc(layout, &dest)?;

    point_current(layout, version)?;
    link_launcher(layout)?;
    drop(lock);

    Ok(Migrated::Moved {
        version: version.to_owned(),
    })
}

/// Repoint `bin/jack` at the `current` symlink, so the launcher follows every flip.
///
/// Only a launcher Jack may own is replaced: absent, already the expected symlink, or a Jack ELF.
/// A user's wrapper script (or any other non-Jack file) is refused and left exactly as it was
/// (#427) — overwriting it would destroy the user's own configuration.
pub fn link_launcher(layout: &Layout) -> Result<()> {
    let launcher = layout.launcher();
    let target = expected_launcher_target();
    // Already correct: rewriting it would only risk a window with no launcher.
    if fs::read_link(&launcher).is_ok_and(|t| t == target) {
        return Ok(());
    }
    if !launcher_is_safe(layout) {
        eprintln!(
            "jack update: refusing to replace {} because Jack did not create it",
            launcher.display()
        );
        return Err(UpdateError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to replace {} because Jack did not create it",
                launcher.display()
            ),
        )));
    }
    if let Some(parent) = launcher.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = launcher.parent().unwrap_or_else(|| Path::new("."));
    let tmp = create_unique_symlink(parent, "jack", &target)?;
    if let Err(err) = fs::rename(&tmp, &launcher) {
        // Only the temp path THIS call created is removed — a pre-existing `jack.new` belongs to
        // whoever wrote it and is never named here (#440).
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Create a symlink to `target` at a **unique** temp name beside the target file, returning the
/// path it was created at.
///
/// The name is claimed exclusively (`create_new` / `O_EXCL`) under a fresh pid+seq suffix, and the
/// symlink is created only after that claim, so two writers never share one temp path and this
/// process never removes a file it did not itself create. A pre-existing fixed name such as
/// `jack.new` or `current.new` is simply not a candidate: it is left exactly as it was (#440).
///
/// A racing claim on the same generated name retries with the next sequence number; the loop is
/// bounded so a hostile directory cannot spin forever.
fn create_unique_symlink(parent: &Path, stem: &str, target: &Path) -> io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.tmp.{}.{seq}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                drop(file);
                // `symlink` refuses an existing path (`EEXIST`), so the empty placeholder this
                // call just claimed is removed first; a race for this exact name retries.
                let created = fs::remove_file(&candidate)
                    .and_then(|()| std::os::unix::fs::symlink(target, &candidate));
                match created {
                    Ok(()) => return Ok(candidate),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(err),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "could not create a unique temp link for {}",
            parent.join(stem).display()
        ),
    ))
}

/// Atomically point `current` at `version`.
///
/// The symlink is created under a temporary name and renamed over `current`, so a reader sees
/// either the old target or the new one and never a missing link. The caller holds the flip lock.
fn point_current(layout: &Layout, version: &str) -> Result<()> {
    let version = checked_version(version)?;
    let root = layout.root();
    let tmp = create_unique_symlink(&root, "current", &Path::new("versions").join(&version))?;
    if let Err(err) = fs::rename(&tmp, layout.current()) {
        // Only the temp path THIS call created is removed (#440).
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------------------------

/// Verify a minisign signature over `bytes` with the compiled-in key.
fn verify_signature(bytes: &[u8], signature: &str) -> Result<()> {
    if !has_real_key() {
        return Err(UpdateError::NoKey);
    }
    let key = minisign_verify::PublicKey::from_base64(&active_public_key())
        .map_err(|e| UpdateError::BadManifestSignature(e.to_string()))?;
    let sig = minisign_verify::Signature::decode(signature)
        .map_err(|e| UpdateError::BadAssetSignature(e.to_string()))?;
    key.verify(bytes, &sig, false)
        .map_err(|e| UpdateError::BadAssetSignature(e.to_string()))
}

/// Verify the manifest's own signature with the compiled-in key.
pub fn verify_manifest(manifest_bytes: &[u8], signature: &str) -> Result<()> {
    verify_signature(manifest_bytes, signature).map_err(|e| match e {
        UpdateError::BadAssetSignature(m) => UpdateError::BadManifestSignature(m),
        other => other,
    })
}

/// Verify a downloaded tarball against the manifest's digest, length AND signature.
///
/// The digest catches truncation and corruption; the signature is what catches a substituted but
/// well-formed tarball. Both are checked because either alone lets a real failure class through.
pub fn verify_asset(bytes: &[u8], asset: &Asset) -> Result<()> {
    if bytes.len() as u64 != asset.size {
        return Err(UpdateError::BadDigest(format!(
            "expected {} bytes, got {}",
            asset.size,
            bytes.len()
        )));
    }
    use sha2::{Digest, Sha256};
    let got = Sha256::digest(bytes);
    let got_hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
    if !got_hex.eq_ignore_ascii_case(&asset.sha256) {
        return Err(UpdateError::BadDigest(format!(
            "sha256 {got_hex} != {}",
            asset.sha256
        )));
    }
    verify_signature(bytes, &asset.signature)
}

// ---------------------------------------------------------------------------------------------
// Fetch + unpack
// ---------------------------------------------------------------------------------------------

/// Fetch `url` into `dest` with curl.
///
/// `curl` rather than an HTTP client dependency: it is present on every target this ships on, it
/// already handles redirects and TLS, and the live-transport HTTP stack is feature-gated off in
/// the default build. `--fail` makes an HTTP error an error instead of a saved error page.
///
/// UNBOUNDED — no `--max-time`. Only a caller that is NOT holding a launch up may use it (the
/// explicit `jack update`); anything on the launch path must use [`fetch_within`] with a finite
/// cap, because the stall case (an ESTABLISHED connection that stops moving) is bounded by nothing
/// else (#714 review M3).
pub fn fetch(url: &str, dest: &Path) -> Result<()> {
    fetch_within(url, dest, None)
}

/// [`fetch`] under a wall-clock cap: curl gives up after `timeout`, so a mirror that accepts the
/// connection and then stalls cannot hold the caller past it.
///
/// This is what makes the background check's budget real. curl's own connect timeout does not help
/// here — the stall case is an ESTABLISHED connection that stops moving, which only `--max-time`
/// bounds.
fn fetch_within(url: &str, dest: &Path, timeout: Option<Duration>) -> Result<()> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--output",
    ])
    .arg(dest);
    // `--max-time` and its value as SEPARATE argv entries: a curl patched to accept only the
    // space-separated form (seen on Ubuntu 22.04 aarch64, curl 7.81) rejects `--max-time=5` as
    // "is unknown", while both forms accept the two-argument shape.
    if let Some(t) = timeout {
        cmd.args(["--max-time", &t.as_secs().to_string()]);
    }
    let out = cmd
        .arg(url)
        .output()
        .map_err(|e| UpdateError::Fetch(format!("could not run curl: {e}")))?;
    if !out.status.success() {
        return Err(UpdateError::Fetch(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}

/// A private, per-process directory holding the fetched manifest pair, removed on drop (#388).
///
/// Under Jack's config home rather than the shared temp dir: the config home is the user's own
/// tree, so another local user cannot pre-create a name in it. The directory is created `0700`
/// with `create_dir` (which fails `EEXIST`, atomically), and the two files inside are claimed with
/// `create_new` + `O_NOFOLLOW` before curl is handed their paths — so a symlink planted at a
/// predictable name is never followed and never written through.
struct ManifestDir {
    dir: PathBuf,
}

impl ManifestDir {
    /// Create the private directory under the config home's `tmp/`.
    fn new() -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = crate::config_home().join("tmp");
        fs::create_dir_all(&base)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for _ in 0..64 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("update-{}-{nanos}-{seq}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => return Ok(Self { dir: candidate }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "could not create a private manifest directory under {}",
                base.display()
            ),
        ))
    }

    /// The manifest path, claimed exclusively and never a symlink.
    fn manifest(&self) -> io::Result<PathBuf> {
        claim_private_file(&self.dir.join("manifest.json"))
    }

    /// The signature path, claimed exclusively and never a symlink.
    fn signature(&self) -> io::Result<PathBuf> {
        claim_private_file(&self.dir.join("manifest.minisig"))
    }
}

impl Drop for ManifestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Claim `path` exclusively with mode `0600` and `O_NOFOLLOW`, returning it for curl to write.
///
/// `create_new` is `O_CREAT|O_EXCL`: an existing path — regular file or symlink — is an error,
/// never a follow. `O_NOFOLLOW` is the belt to that brace, so the open cannot traverse a link even
/// if the flags were ever reordered.
fn claim_private_file(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    Ok(path.to_path_buf())
}

/// Unpack a gzipped tarball into `dest`, which must not already exist.
///
/// The caller passes the `.tmp` path and renames after, so a half-unpacked tree is never `current`.
pub fn unpack(bytes: &[u8], dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    // #498 test seam: the staging root exists, no member written yet — the exact window in which a
    // concurrent launch's `gc()` could delete another launch's scratch tree. See the function.
    hold_unpack_for_test(dest)?;
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(dest)
        .map_err(|e| UpdateError::Unpack(e.to_string()))?;
    refuse_escaping_symlinks(dest)?;
    Ok(())
}

/// Test-only seam (#498): hold the FIRST `unpack` in this process so a test can force the exact
/// cross-launch ordering WITHOUT a sleep.
///
/// When `JACK498_HOLD_UNPACK` names a directory, the first `unpack` call in this process
/// writes `<dir>/unpack-ready` (whose contents name the staging directory it paused on) and then
/// blocks until `<dir>/unpack-go` exists, or the 60 s bound expires. The hold fires AFTER the root
/// `create_dir_all` and BEFORE `tar` writes any member, so the staging tree is on disk and this
/// launch is demonstrably mid-unpack — which is the condition `two_launches_leave_one_untorn_current`
/// needs in order to prove that a second launch's `gc()` does not collect it.
///
/// Only the first unpack pauses (the nested `python-runtime.tar.gz` unpack in
/// `shape_version_tree` must not). Unset in every ordinary run, and read once, so the cost when
/// unset is a single `env::var`.
fn hold_unpack_for_test(dest: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HELD: AtomicBool = AtomicBool::new(false);
    let Ok(dir) = std::env::var("JACK498_HOLD_UNPACK") else {
        return Ok(());
    };
    if dir.is_empty() || HELD.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let dir = PathBuf::from(dir);
    let ready = dir.join("unpack-ready");
    let go = dir.join("unpack-go");
    fs::write(&ready, dest.display().to_string())
        .map_err(|e| UpdateError::Unpack(format!("test hold sentinel: {e}")))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !go.exists() {
        if std::time::Instant::now() >= deadline {
            return Err(UpdateError::Unpack(format!(
                "test hold on `{}` timed out waiting for {}",
                dest.display(),
                go.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Refuse any symlink in the just-unpacked tree whose target leaves `dest` (#441).
///
/// `tar` validates member PATHS (so a member cannot traverse a symlink to write outside), but it
/// deliberately allows a symlink entry whose TARGET points anywhere — the link itself is created
/// inside `dest`. The shaping step that follows (`shape_version_tree`, `copy_managed_etc`) then
/// follows those links and writes outside the tree: a `bin -> /outside` link makes every rename
/// and the shim write escape, and a `lib/jack -> /outside` link makes the inner
/// `python-runtime.tar.gz` unpack outside.
///
/// The walk never follows symlinks (cycles are impossible): `fs::read_dir` lists entries and
/// `fs::symlink_metadata` reports a link without resolving it. Every link target is resolved
/// relative to the link's parent (absolute targets used as-is), normalized lexically, and required
/// to stay inside the canonicalised root. A link whose target stays inside the tree is allowed,
/// since release artifacts may carry relative internal links.
fn refuse_escaping_symlinks(dest: &Path) -> Result<()> {
    let root = fs::canonicalize(dest).map_err(|e| UpdateError::Unpack(e.to_string()))?;
    refuse_escaping_symlinks_under(&root, &root)
}

/// Recursive worker for [`refuse_escaping_symlinks`]: walk `dir` without following symlinks.
///
/// `dir` is always rooted at the canonical `root`, so relative targets join correctly even when
/// the caller's `dest` path traverses a symlink (e.g. `/var` -> `/private/var`).
fn refuse_escaping_symlinks_under(root: &Path, dir: &Path) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| UpdateError::Unpack(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| UpdateError::Unpack(e.to_string()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| UpdateError::Unpack(e.to_string()))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            let target = fs::read_link(&path).map_err(|e| UpdateError::Unpack(e.to_string()))?;
            let link_display = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let resolved = resolve_link_target(root, &path, &target);
            if !resolved.starts_with(root) {
                return Err(UpdateError::Unpack(format!(
                    "refusing unsafe symlink {link_display} -> {}: target leaves the staging tree",
                    target.display()
                )));
            }
        } else if file_type.is_dir() {
            refuse_escaping_symlinks_under(root, &path)?;
        }
    }
    Ok(())
}

/// Resolve `target` as a symlink at `link_path` would resolve, lexically and WITHOUT touching the
/// filesystem beyond `root`, so both existing and dangling targets are covered (#441).
///
/// An absolute target is used as-is; a relative one is joined to the link's parent. `.` components
/// are dropped and `..` pops a component (never past the filesystem root), then the result is
/// compared against the canonical root. The path is resolved through the deepest existing
/// ancestor's `canonicalize`, so a chain of symlinks or `..` cannot smuggle a resolution out of the
/// tree even when the final component is dangling.
fn resolve_link_target(root: &Path, link_path: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        link_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(target)
    };
    let normalized = normalize_lexically(&joined);
    if !normalized.starts_with(root) {
        return normalized;
    }
    // Canonicalize the deepest EXISTING ancestor (following any symlinks along the way) and append
    // the remaining (possibly dangling) components. If no ancestor exists at all, the normalized
    // path is already vetted against the root.
    let mut existing = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canonical) = fs::canonicalize(existing) {
            let mut out = canonical;
            for component in tail.iter().rev() {
                out.push(component);
            }
            return out;
        }
        let Some(parent) = existing.parent() else {
            return normalized;
        };
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
        }
        existing = parent;
    }
}

/// Lexically resolve `.` and `..` in `path` without touching the filesystem.
///
/// Used for dangling symlink targets (where `canonicalize` fails): a `..` pops the previous
/// component, but never above the root (`/`), so an escaping target still starts outside `root`.
pub(crate) fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    // Past the filesystem root: keep the `..` so containment still fails.
                    out.push(Component::ParentDir);
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The `jack-hunch` shim `install.sh` writes, reproduced for a version the updater installs.
///
/// The updater cannot reuse `install.sh`'s copy: a downloaded artifact is never run through the
/// installer, and the shim is a GENERATED file rather than an artifact member. Copied from the
/// installer's heredoc with only the header line naming the updater instead; `install.sh` stays the
/// one place a behaviour change belongs, and this constant follows it.
const HUNCH_SHIM: &str = r#"#!/bin/sh
# jack-hunch — run the bundled Hunch judge (#269 A2 / #516). Installed by the updater.
# Resolve the prefix with shell BUILTINS only. The #516 no-host-interpreter proof runs this shim
# with a PATH holding nothing but this directory, so an external `dirname` cannot be assumed.
SELF=$0
case "$SELF" in
  */*) DIR=${SELF%/*} ;;
  *)   DIR=$(command -v -- "$SELF") || { echo "jack-hunch: cannot locate itself ($SELF)" >&2; exit 127; }
       case "$DIR" in */*) DIR=${DIR%/*} ;; *) DIR=. ;; esac ;;
esac
[ -n "$DIR" ] || DIR=.
# Find the judge payload. The prefix layout puts `lib/jack` beside `bin`, but a benchmark mounts
# the judge tree SEPARATELY and read-only at /opt/jack-judge (only `bin/jack-hunch`), while
# `lib/jack` still comes from the prefix at /usr/local/lib/jack — so a self-relative-only lookup
# computes /opt/jack-judge/bin/../lib/jack/hunch.pyz, which no mount provides, and the child dies
# with "can't open file" on every call (#815). Search the sibling layout first (#516 keeps the
# bundled interpreter preferred), then the well-known prefix lib dirs.
find_payload() {
    for base in "$DIR/.." "${JACK_PREFIX:-}" /usr/local /usr; do
        [ -n "$base" ] || continue
        if [ -f "$base/lib/jack/hunch.pyz" ]; then
            printf '%s' "$base/lib/jack"
            return 0
        fi
    done
    return 1
}
LIBJACK=$(find_payload) || LIBJACK=
ZIP="$LIBJACK/hunch.pyz"
BUNDLED="$LIBJACK/python/bin/python3"
# An exec bit is not proof the interpreter RUNS: an arm64 bundle installed into an amd64 container
# has the bit set and `exec` still dies ENOEXEC, which `sh` then reports as a mystery "not found"
# (#815). Probe with one no-op run and let a wrong-arch bundle fall through to the host python3
# instead of killing every judge call. The child is spawned once per session and shared, so this
# costs one exec per session, not one per call.
if [ -n "$LIBJACK" ] && [ -x "$BUNDLED" ] && "$BUNDLED" -c '' >/dev/null 2>&1; then
    exec "$BUNDLED" "$ZIP" "$@"
fi
if [ -n "$LIBJACK" ] && command -v python3 >/dev/null 2>&1; then
    exec python3 "$ZIP" "$@"
fi
if [ -z "$LIBJACK" ]; then
    echo "jack-hunch: the judge payload hunch.pyz is missing: found no lib/jack beside $DIR/.., \$JACK_PREFIX, /usr/local or /usr. Mount the prefix lib/jack (#815)" >&2
    exit 127
fi
echo "jack-hunch: no interpreter: the bundled Python runtime is missing or cannot run here, and no python3 is on PATH (Hunch needs python3 >= 3.10; #516/#272/#815)" >&2
exit 127
"#;

/// Re-shape an unpacked FLAT release artifact into the version layout.
///
/// `scripts/release.sh` builds the artifact flat — `jack`, `sage-gui`, `hunch.pyz`,
/// `python-runtime.tar.gz` at the top level — because `install.sh` consumes it that way and lays the
/// prefix out itself. A VERSION directory has to carry the same shape `install.sh` produces, because
/// everything downstream resolves against the running binary: the judge looks at
/// `<exe_dir>/jack-hunch` and `<exe_dir>/../etc/jack/judge-managed.json`, the node at a sibling
/// `sage-gui`, and the shim at `<exe_dir>/../lib/jack/hunch.pyz`. Unpacked flat and left alone, an
/// installed version would smoke-run only by accident and would lose the node and the judge.
///
/// Both shapes are accepted, since an artifact may one day ship pre-nested: a member already under
/// `bin/` is left alone, and only a top-level one is moved. Best-effort per entry otherwise: a
/// bundle-less artifact carries no judge and no node, and that is a valid install, so absence moves
/// nothing and only the binary is required.
fn shape_version_tree(layout: &Layout, dir: &Path) -> Result<()> {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin)?;
    let lib = dir.join("lib").join("jack");

    // The binary is the one member that MUST be there; `smoke` re-checks it in its own words.
    let flat_bin = dir.join("jack");
    if flat_bin.is_file() && !bin.join("jack").exists() {
        fs::rename(&flat_bin, bin.join("jack"))?;
    }

    if dir.join("sage-gui").is_file() && !bin.join("sage-gui").exists() {
        fs::rename(dir.join("sage-gui"), bin.join("sage-gui"))?;
    }

    if let Some(pyz) = ["hunch.pyz", "ops/hunch.pyz"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
    {
        fs::create_dir_all(&lib)?;
        fs::rename(&pyz, lib.join("hunch.pyz"))?;
        // A version carrying the judge needs the shim beside the binary that looks for it.
        let shim = bin.join("jack-hunch");
        fs::write(&shim, HUNCH_SHIM)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
        }
    }

    // The interpreter travels as its own archive and is unpacked BELOW `lib/jack` (it holds
    // `python/bin/python3`), so the shim's `$LIBJACK/python/bin/python3` resolves.
    let runtime = dir.join("python-runtime.tar.gz");
    if runtime.is_file() {
        fs::create_dir_all(&lib)?;
        let bytes = fs::read(&runtime)?;
        unpack(&bytes, &lib)?;
        let _ = fs::remove_file(&runtime);
    }

    copy_managed_etc(layout, dir)
}

/// Copy the judge's managed config into a version directory.
///
/// `<exe_dir>/../etc/jack/judge-managed.json` is how the judge finds it, and `exe_dir` is the
/// `bin/` INSIDE a version — so the file has to exist per version. It is per-INSTALL state, not
/// per-version: the prefix copy stays the master and each install carries a snapshot of it forward,
/// so an operator's file survives an update instead of being reset to `{}`.
fn copy_managed_etc(layout: &Layout, dir: &Path) -> Result<()> {
    let etc = layout.prefix.join("etc").join("jack");
    let Ok(entries) = fs::read_dir(&etc) else {
        return Ok(());
    };
    let dest = dir.join("etc").join("jack");
    fs::create_dir_all(&dest)?;
    for entry in entries.flatten() {
        let _ = fs::copy(entry.path(), dest.join(entry.file_name()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Smoke test
// ---------------------------------------------------------------------------------------------

/// Smoke-test an unpacked version: the binary must exist, answer `--version`, and answer with the
/// commit the manifest named.
///
/// Deliberately cheap. It runs while the flip is undone on failure, so it must not depend on
/// anything a half-broken build could take a long time to discover.
///
/// The `expected_sha` comparison is what stops a MIX-AND-MATCH: a manifest entry and a tarball are
/// verified separately, so a valid older tarball paired with a newer (validly signed) manifest
/// entry would otherwise install a build whose version is not the one recorded. The stamp names the
/// commit it was built from, so an unpacked binary that does not match is refused. A build that did
/// not record a commit prints `unknown` and cannot be bound, so it is accepted as before.
pub fn smoke(version_dir: &Path, expected_sha: &str) -> Result<()> {
    let bin = version_dir.join("bin").join("jack");
    if !bin.is_file() {
        return Err(UpdateError::Smoke(format!(
            "{} is missing from the unpacked build",
            bin.display()
        )));
    }
    let out = Command::new(&bin)
        .arg("--version")
        .output()
        .map_err(|e| UpdateError::Smoke(format!("{} did not run: {e}", bin.display())))?;
    if !out.status.success() {
        return Err(UpdateError::Smoke(format!(
            "`--version` exited {}",
            out.status
        )));
    }
    let stamp = String::from_utf8_lossy(&out.stdout);
    match stamped_commit(&stamp) {
        Some(commit) if commit.starts_with(expected_sha) => Ok(()),
        // `unknown`, or no parenthesised stamp at all: the build did not record a commit, so it
        // cannot be bound and is accepted rather than refusing every unstamped build.
        None => Ok(()),
        Some(commit) => Err(UpdateError::Smoke(format!(
            "the unpacked build is commit {commit}, but the manifest names {expected_sha}"
        ))),
    }
}

/// The commit a `--version` stamp names, as `jack <ver> (<commit> <date>)`.
///
/// `None` means the build did not record one — `unknown`, or the shape is not the stamped one at
/// all — and callers treat that as unbindable rather than as a mismatch, so a build without a stamp
/// still installs. Every parenthesised group is considered and the first token that could be a
/// commit wins; matching on hex rather than taking the first group is what keeps a test fixture that
/// answers with `true (GNU coreutils) 9.1` from reading as the commit `GNU`.
#[must_use]
fn stamped_commit(stamp: &str) -> Option<&str> {
    stamp
        .match_indices('(')
        .filter_map(|(i, _)| stamp[i + 1..].split_once(')'))
        .filter_map(|(inner, _)| inner.split_whitespace().next())
        .find(|token| token.len() >= 7 && token.bytes().all(|b| b.is_ascii_hexdigit()))
}

// ---------------------------------------------------------------------------------------------
// Bad marking + garbage collection
// ---------------------------------------------------------------------------------------------

fn bad_marker(version_dir: &Path) -> PathBuf {
    version_dir.join(".bad")
}

/// Where the version that ran before the last flip is recorded, for `--rollback`.
fn previous_record(layout: &Layout) -> PathBuf {
    layout.root().join(".previous")
}

/// Record `version` as the version to return to.
fn record_previous(layout: &Layout, version: Option<&str>) -> Result<()> {
    let path = previous_record(layout);
    match version {
        Some(v) => fs::write(path, v)?,
        None => {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

/// The recorded rollback target, if one survives, validated with [`checked_version`] (#439).
///
/// A `.previous` file is operator-visible state, so `--rollback` must not trust it as a path
/// component: a corrupted or hostile value must read as "no valid rollback target", never address a
/// directory outside `versions/`.
#[must_use]
pub fn recorded_previous(layout: &Layout) -> Option<String> {
    let recorded = fs::read_to_string(previous_record(layout))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    checked_version(&recorded).ok()
}

/// Mark a version bad so it is skipped until a newer one appears.
pub fn mark_bad(version_dir: &Path) -> Result<()> {
    fs::write(bad_marker(version_dir), b"failed its smoke test\n")?;
    Ok(())
}

/// Whether a version was marked bad.
#[must_use]
pub fn is_bad(version_dir: &Path) -> bool {
    bad_marker(version_dir).is_file()
}

/// Versions a live process is still executing, read from `/proc/*/exe`.
///
/// Where `/proc` is absent (macOS) every version is reported live, which is the safe direction: a
/// tree is kept rather than deleted out from under a running session.
#[must_use]
pub fn live_versions(layout: &Layout) -> Vec<String> {
    live_versions_except(layout, None)
}

/// [`live_versions`] ignoring one pid — the launch asking about its OWN version directory.
///
/// A launch running `versions/<v>/bin/jack` must not count itself as another session holding
/// `<v>`, or the unattended flip on every launch from `<v>` would refuse forever.
fn live_versions_except(layout: &Layout, exclude_pid: Option<u32>) -> Vec<String> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return installed_versions(layout);
    };
    let exclude = exclude_pid.map(|p| p.to_string());
    let root = layout.versions();
    let mut live = Vec::new();
    for entry in entries.flatten() {
        if exclude.as_deref() == Some(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let Ok(exe) = fs::read_link(entry.path().join("exe")) else {
            continue;
        };
        let Ok(rest) = exe.strip_prefix(&root) else {
            continue;
        };
        if let Some(first) = rest.components().next() {
            let v = first.as_os_str().to_string_lossy().into_owned();
            if !live.contains(&v) {
                live.push(v);
            }
        }
    }
    live
}

/// Every installed version name.
#[must_use]
pub fn installed_versions(layout: &Layout) -> Vec<String> {
    let Ok(entries) = fs::read_dir(layout.versions()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect()
}

/// Delete every version except `keep` and the ones a live process runs.
///
/// Returns the names removed, so a caller can report them.
pub fn gc(layout: &Layout, keep: &[&str]) -> Result<Vec<String>> {
    let mut protected: Vec<String> = keep.iter().map(|s| (*s).to_owned()).collect();
    protected.extend(live_versions(layout));
    // `current` must survive even if the caller forgot to name it.
    if let Some(cur) = layout.current_version() {
        protected.push(cur);
    }

    let mut removed = Vec::new();
    for version in installed_versions(layout) {
        if protected.contains(&version) {
            continue;
        }
        // A directory whose name is not a safe version is never addressed through version_dir.
        // This is also what keeps EVERY per-process scratch tree out of gc: `.download`, `.stage`
        // and (since #498) the unpack tree all start with `.` precisely so `checked_version`
        // refuses them. Were a scratch tree named like a version, gc would delete another launch's
        // tree while it was still unpacking into it — the #498 race.
        if checked_version(&version).is_err() {
            continue;
        }
        fs::remove_dir_all(layout.version_dir(&version))?;
        removed.push(version);
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// The update itself
// ---------------------------------------------------------------------------------------------

/// Outcome of a successful install-and-flip.
#[derive(Debug)]
pub struct Applied {
    /// The version now current.
    pub version: String,
    /// The commit it was built from — the only way to tie an installed build to a release.
    pub sha: String,
    /// The version that was current before, kept for rollback.
    pub previous: Option<String>,
    /// Versions garbage-collected afterwards.
    pub removed: Vec<String>,
}

/// Whether two commit names are the same commit.
///
/// The manifest may carry a SHORT sha (`main-<sha12>`) while a stamp carries the full one, so this
/// is a prefix match, not equality, and case-insensitive because the two are rendered by different
/// producers. The shorter side must still be at least git's minimum useful abbreviation, so a
/// truncated or empty value cannot match everything.
#[must_use]
fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 7
        && long
            .to_ascii_lowercase()
            .starts_with(&short.to_ascii_lowercase())
}

/// Whether `candidate` is strictly newer than `installed`.
///
/// A release version is `MAJOR.MINOR.BUILD`; the rolling `main` arm is `main-<sha12>`, which is a
/// distinct and comparable channel (see the release job): a `main` build always outranks a tag, and
/// one `main` build is not "newer" than another — they are rebuilt from the same line, so only a
/// different sha is an update. A tag is only newer when a numeric component actually rises; equal
/// or lower is a downgrade.
#[must_use]
pub fn is_newer(candidate: &str, installed: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|p| p.parse().unwrap_or(u64::MAX))
            .collect()
    };
    match (
        candidate.starts_with("main-"),
        installed.starts_with("main-"),
    ) {
        (true, false) => true,
        (false, true) => false,
        (true, true) => candidate != installed,
        (false, false) => parts(candidate) > parts(installed),
    }
}

/// Install `manifest` and flip to it, rolling back if the new build fails its smoke test.
///
/// `manifest_bytes` is what the downloaded bytes are, so the signature is checked over exactly
/// those bytes — not over a re-serialisation that could differ.
pub fn install_and_flip(
    layout: &Layout,
    manifest_bytes: &[u8],
    manifest_signature: &str,
) -> Result<Applied> {
    verify_manifest(manifest_bytes, manifest_signature)?;
    let manifest: Manifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| UpdateError::Fetch(format!("manifest is not valid JSON: {e}")))?;
    // #439: validate BEFORE any filesystem use (scratch names, `is_bad`, `version_dir`) so an
    // escaped version can never name a directory outside `versions/`.
    let version = checked_version(&manifest.version)?;
    let slug = platform_slug();
    let asset = manifest
        .asset(slug)
        .ok_or_else(|| UpdateError::Fetch(format!("the manifest has no {slug} artifact")))?;

    let previous = layout.current_version();
    // The SAME version is a no-op, not an error: an `update` that runs on every launch must not
    // reinstall the build already on disk. An OLDER one is a downgrade and is refused, so a stale
    // mirror cannot walk the install backwards — `--rollback` is the deliberate way to go back.
    if previous.as_deref() == Some(version.as_str()) {
        return Ok(Applied {
            version,
            sha: manifest.sha.clone(),
            previous,
            removed: Vec::new(),
        });
    }
    if let Some(current) = &previous {
        if !is_newer(&version, current) {
            return Err(UpdateError::Fetch(format!(
                "v{version} is not newer than the installed v{current} (use --rollback to go back)"
            )));
        }
    }
    if is_bad(&layout.version_dir(&version)) {
        return Err(UpdateError::Smoke(format!(
            "v{version} is marked bad; waiting for a newer version"
        )));
    }

    layout.ensure()?;
    // Never update over a launcher Jack did not create (#427): an explicit `jack update` must
    // leave a user's wrapper script (and everything around it) untouched, not half-flip.
    if !launcher_is_safe(layout) {
        return Err(UpdateError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to update: {} was not created by Jack",
                layout.launcher().display()
            ),
        )));
    }

    // Everything below up to the flip runs OUTSIDE the lock, so TWO launches of the same version
    // can be here at once: every scratch path is therefore per-process. A shared `.tmp` would let
    // the second launch delete the tree the first was still unpacking.
    let pid = std::process::id();
    let tarball = layout.versions().join(format!(".{version}.{pid}.download"));
    // #714 M3: BOUNDED. `update_on_launch` reaches this function inline, before any session starts,
    // so the download is holding a LAUNCH up — `fetch` is unbounded (curl with no `--max-time`), and
    // a mirror that accepts the connection and then stops sending would hold that launch forever.
    // The cap is generous (an install may be large) but finite; on a timeout the launch proceeds on
    // the installed build.
    fetch_within(&asset.url, &tarball, Some(ASSET_BUDGET))?;
    let bytes = fs::read(&tarball)?;
    verify_asset(&bytes, asset)?;

    // #498: the unpack tree is DOT-PREFIXED for the same reason `.download` and `.stage` are. A
    // name like `{version}.{pid}.tmp` reads as a valid version component to
    // `is_valid_version_component`, so a concurrent launch's `gc()` — which walks every DIRECTORY
    // in `versions/` and deletes what `checked_version` accepts — collected this tree while this
    // process was still unpacking into it, and the next tar member create failed with
    // `failed to create …/versions/0.2.999.<pid>.tmp/bin`. The leading `.` is rejected by
    // `checked_version`, so no consumer of `installed_versions` can ever mistake scratch for an
    // installed version.
    let staging = layout.versions().join(format!(".{version}.{pid}.tmp"));
    let _ = fs::remove_dir_all(&staging);
    // The artifact is FLAT (it is also what `install.sh` consumes); a version directory has to be
    // shaped like an installed prefix before it can be smoked or run.
    if let Err(e) = unpack(&bytes, &staging).and_then(|()| shape_version_tree(layout, &staging)) {
        // #498: gc no longer collects this tree, so an abandoned one would leak. It is ours alone
        // (per-pid), so removing it here cannot touch another launch's work.
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }
    let _ = fs::remove_file(&tarball);

    // The flip: the only locked region.
    let lock = FlipLock::acquire(&layout.root());
    // A caller that cannot take the lock still flips: the swap is one rename, and sitting out an
    // update because another process was slow is worse than an unserialised rename.
    if lock.is_none() {
        eprintln!("jack update: the flip lock is held; flipping without it");
    }

    // PUBLISHING is inside the lock because `final_dir` is the one path the scratch work above does
    // not make per-process: a second launch that re-published over it would delete the tree the
    // first is still smoking. Both launches can arrive here with the same version in hand, so the
    // loser adopts the winner's tree instead of replacing it.
    let final_dir = layout.version_dir(&version);
    if layout.current_version().as_deref() == Some(version.as_str()) && !is_bad(&final_dir) {
        // #498: the staging tree is per-pid and gc can no longer see it, so the launch that LOSES
        // the flip has to drop its own tree — otherwise it leaks in `versions/` forever.
        let _ = fs::remove_dir_all(&staging);
        drop(lock);
        return Ok(Applied {
            version,
            sha: manifest.sha.clone(),
            previous,
            removed: Vec::new(),
        });
    }
    let _ = fs::remove_dir_all(&final_dir);
    fs::rename(&staging, &final_dir)?;

    // Record the rollback target BEFORE the swap, so a `--rollback` after a crash still has
    // somewhere to go.
    record_previous(layout, previous.as_deref())?;
    point_current(layout, &version)?;
    // Make the launcher follow `current` too. On an install the migration already did this, but a
    // fresh prefix (or one whose migration had nothing to move) still carries no launcher at all or
    // a stale flat file, and without this every later update would keep re-running the old binary.
    link_launcher(layout)?;
    drop(lock);

    if let Err(e) = smoke(&final_dir, &manifest.sha) {
        // Undo: point back at what ran before, or leave `current` unset if there was nothing.
        if let Some(prev) = &previous {
            let _ = point_current(layout, prev);
        } else {
            let _ = fs::remove_file(layout.current());
        }
        mark_bad(&final_dir)?;
        // `smoke` already returns `Smoke`; re-wrapping would double its prefix.
        return Err(e);
    }

    let keep: Vec<&str> = previous
        .iter()
        .map(String::as_str)
        .chain([version.as_str()])
        .collect();
    let removed = gc(layout, &keep).unwrap_or_default();

    Ok(Applied {
        version,
        sha: manifest.sha.clone(),
        previous,
        removed,
    })
}

/// The version of the build that is RUNNING.
///
/// #700/#299 gap 3: the manifest literal `CARGO_PKG_VERSION` sat at `0.2.0` for thousands of
/// commits, so a binary that reported it called itself `0.2.0` on `0.2.3899`. The stamped build
/// version is the derived `MAJOR.MINOR.PATCH` `jack --version` prints
/// ([`jack_tui::build_stamp::version`]), falling back to the manifest literal only when the build
/// could not derive one. Everything the updater names as "the running version" — the `--check`
/// report, the flat-install migration, the newer-than comparison, the background notice — reads
/// it from here.
#[must_use]
fn running_version() -> &'static str {
    jack_tui::build_stamp::version()
}

/// The commit the build that is RUNNING was built from, or `None` when it recorded none.
///
/// Read from the very stamp `jack --version` prints, through the one extractor that already parses
/// it ([`stamped_commit`], which [`smoke`] also uses), so this names the BINARY's commit and never
/// the checkout's. `None` — `unknown`, or a stamp with no parenthesised commit — is
/// [`stamped_commit`]'s documented "unbindable" case, and callers fall back to the channel verdict
/// rather than guessing at one.
#[must_use]
fn running_commit() -> Option<String> {
    stamped_commit(&jack_tui::build_stamp::build_stamp()).map(str::to_owned)
}

/// The version a manifest offers, as the installer records it: the leading `v` stripped, so
/// `v0.2.999` compares and prints as `0.2.999`.
///
/// The strip matters for [`is_newer`]: its numeric fields parse a leading `v` as `u64::MAX`, so
/// comparing the raw manifest string would make even `v0.0.1` look newer than any running build.
/// The version is validated with [`checked_version`] (#439): the comparison entry points must not
/// treat a hostile `version` as a real release, so it returns the error for [`verdict_for`] to
/// report `Unavailable` instead of comparing it.
fn offered_version(manifest: &Manifest) -> Result<String> {
    checked_version(&manifest.version)
}

// ---------------------------------------------------------------------------------------------
// #299 gap 4: the unattended update — stage in the background, flip at the NEXT launch
// ---------------------------------------------------------------------------------------------
//
// Compiled with the background check it serves: the staging half is reached only from
// `background_pass` (called by the TUI and `-p` launches), and the flip half only from the
// launch seam in `main.rs`, both gated on the same features. The default build starts no
// session at all, so nothing here has a caller there. `jack update` / `--check` / `--rollback`
// stay ungated: they are a subcommand, not a launch.

/// `JACK_AUTO_UPDATE=0` is the operator's off switch for the unattended stage+flip.
///
/// This and the once-a-day REMINDER switch (`policy.background_update_check` /
/// `JACK_BACKGROUND_UPDATE_CHECK`, see [`check_enabled`]) are separate gates: the reminder switch
/// decides whether the background pass runs at all, and therefore whether a newer release is
/// noticed and downloaded into a staged version directory; this switch is the hard "do not install
/// unattended" gate — a launch neither stages nor flips a staged version while it is `0`. An
/// explicit `jack update` still installs, and `--now` overrides it for that command (see [`run`]).
///
/// UNGATED: the explicit `jack update` subcommand reads it in the default build too.
pub const AUTO_UPDATE_ENV: &str = "JACK_AUTO_UPDATE";

/// Whether unattended stage+flip is allowed (`JACK_AUTO_UPDATE=0` disables it).
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn unattended_enabled() -> bool {
    !std::env::var(AUTO_UPDATE_ENV).is_ok_and(|v| v.trim() == "0")
}

/// One greppable line from the unattended path.
///
/// Always on stderr — a headless `-p` launch or a pre-TUI launch has no footer to put it in — and
/// mirrored into the `JACK_DEBUG` log, so the debug lines the issue asks for are visible either way.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn unattended_line(msg: &str) {
    eprintln!("jack update: {msg}");
    jack_provider::debug::log(&format!("jack-update: {msg}"));
}

/// Marker inside a version directory that says a background pass staged it and it has not been
/// flipped yet. It carries the manifest's `sha`, which is what [`smoke`] binds the build to.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn staged_marker(version_dir: &Path) -> PathBuf {
    version_dir.join(".staged")
}

/// Whether `version_dir` holds a staged, not-yet-flipped build.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn is_staged(version_dir: &Path) -> bool {
    staged_marker(version_dir).is_file()
}

/// The manifest sha a staged version recorded, empty when it did not.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn staged_sha(version_dir: &Path) -> String {
    fs::read_to_string(staged_marker(version_dir))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// What one background staging pass did, for the greppable debug line.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub enum StageOutcome {
    /// Downloaded, verified, unpacked and published into `versions/<version>`, not yet flipped.
    Staged { version: String, sha: String },
    /// `versions/<version>` already held a complete staged tree.
    AlreadyStaged { version: String },
    /// The version is already what `current` (or a flat install) runs.
    Current { version: String },
    /// The offered version is not newer than what is installed.
    NotNewer { version: String, installed: String },
    /// The version previously failed its smoke test and is marked bad.
    Bad { version: String },
}

/// Download, verify and stage `manifest`'s build into `versions/<v>`, WITHOUT flipping `current`.
///
/// Everything runs outside the flip lock: a staged version directory is not `current`, so nothing
/// reads it until the next launch's flip decides to point `current` at it. The manifest itself has
/// already been signature-verified by the caller ([`verified_manifest`]); the tarball is checked
/// against the manifest's declared length, sha256 and its own minisign signature by
/// [`verify_asset`], and only then unpacked and shaped exactly the way [`install_and_flip`] does.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn stage_manifest(layout: &Layout, manifest: &Manifest) -> Result<StageOutcome> {
    // #439: validate before ANY filesystem use (is_bad/version_dir/scratch names) in the
    // unattended staging path too.
    let version = checked_version(&manifest.version)?;
    let installed = layout
        .current_version()
        .unwrap_or_else(|| running_version().to_owned());
    if installed == version {
        return Ok(StageOutcome::Current { version });
    }
    if !is_newer(&version, &installed) {
        return Ok(StageOutcome::NotNewer { version, installed });
    }
    let final_dir = layout.version_dir(&version);
    if is_bad(&final_dir) {
        return Ok(StageOutcome::Bad { version });
    }
    if is_staged(&final_dir) && final_dir.join("bin/jack").is_file() {
        return Ok(StageOutcome::AlreadyStaged { version });
    }
    let slug = platform_slug();
    let asset = manifest
        .asset(slug)
        .ok_or_else(|| UpdateError::Fetch(format!("the manifest has no {slug} artifact")))?;

    layout.ensure()?;
    // Per-process scratch, as in `install_and_flip`: two launches staging at once must not share a
    // download path or an unpack tree.
    let pid = std::process::id();
    let tarball = layout.versions().join(format!(".{version}.{pid}.download"));
    fetch(&asset.url, &tarball)?;
    let bytes = fs::read(&tarball)?;
    let verified = verify_asset(&bytes, asset);
    let _ = fs::remove_file(&tarball);
    verified?;

    let staging = layout.versions().join(format!(".{version}.{pid}.stage"));
    let _ = fs::remove_dir_all(&staging);
    unpack(&bytes, &staging)?;
    shape_version_tree(layout, &staging)?;

    // PUBLISH by rename. A leftover directory that is not a complete staged tree (a crashed
    // unpack from an earlier attempt) is replaced; a concurrent launch that finished first wins
    // and its tree is adopted instead of overwritten.
    if final_dir.exists() && !is_staged(&final_dir) {
        let _ = fs::remove_dir_all(&final_dir);
    }
    if fs::rename(&staging, &final_dir).is_err() {
        let _ = fs::remove_dir_all(&staging);
        if is_staged(&final_dir) && final_dir.join("bin/jack").is_file() {
            return Ok(StageOutcome::AlreadyStaged { version });
        }
        return Err(UpdateError::Unpack(format!(
            "could not publish the staged tree to {}",
            final_dir.display()
        )));
    }
    fs::write(staged_marker(&final_dir), &manifest.sha)?;
    Ok(StageOutcome::Staged {
        version,
        sha: manifest.sha.clone(),
    })
}

/// The newest staged, non-bad version that is newer than what is installed, if one exists.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn next_staged(layout: &Layout) -> Option<(String, String)> {
    let installed = layout
        .current_version()
        .unwrap_or_else(|| running_version().to_owned());
    let mut best: Option<String> = None;
    for version in installed_versions(layout) {
        // Never address a directory name that is not a safe version component (#439).
        if checked_version(&version).is_err() {
            continue;
        }
        let dir = layout.version_dir(&version);
        if !is_staged(&dir) || is_bad(&dir) || !is_newer(&version, &installed) {
            continue;
        }
        if best
            .as_deref()
            .is_none_or(|current_best| is_newer(&version, current_best))
        {
            best = Some(version);
        }
    }
    best.map(|version| {
        let sha = staged_sha(&layout.version_dir(&version));
        (version, sha)
    })
}

// ---------------------------------------------------------------------------------------------
// #709: update ON LAUNCH — the newest signed build runs in THIS launch, with no polling
// ---------------------------------------------------------------------------------------------
//
// The operator ask (2026-12-21): "I just want to have updated jack on restart", on every install.
// The launch seam therefore checks the signed manifest BEFORE the session starts, and when it
// names a newer build it installs, flips and RE-EXECS into it, so this launch already runs the
// newest release. Everything is fail-open: an offline machine, a stalled mirror, a bad signature
// or a failed smoke test leaves the installed build running. `JACK_AUTO_UPDATE=0` makes NO network
// call at all. The once-a-day background pass is kept only as the offline fallback: a launch that
// could not reach the mirror asks nothing of it, and a build it stages later still flips on the
// next launch through [`flip_staged_on_launch`].

/// How a launch-time manifest fetch went, split so the caller can be QUIET about an outage and LOUD
/// about a verification failure.
#[cfg(any(feature = "tui", feature = "live-transport"))]
enum LaunchManifest {
    /// A signature-verified manifest, with the exact bytes and signature it came from.
    Signed { bytes: Vec<u8>, signature: String },
    /// The mirror could not be read: offline, stalled, or a failed transfer. Fail-open and quiet.
    Unreachable(String),
    /// The mirror answered with something that failed verification. Logged loudly.
    Refused(String),
}

/// Fetch and signature-verify the manifest under [`CHECK_BUDGET`].
///
/// The signature is checked HERE rather than left to [`install_and_flip`] because the two outcomes
/// deserve different voices: an unreachable mirror is a routine outage and says nothing, a
/// signature that does not verify is loud. [`check_manifest`] folds both into `Unavailable`, which
/// is right for a one-line reminder and wrong for a launch that is about to install code.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn fetch_launch_manifest(url: &str) -> LaunchManifest {
    let dir = match ManifestDir::new() {
        Ok(dir) => dir,
        Err(e) => return LaunchManifest::Unreachable(format!("no private manifest dir: {e}")),
    };
    let (tmp, sig_tmp) = match (dir.manifest(), dir.signature()) {
        (Ok(tmp), Ok(sig_tmp)) => (tmp, sig_tmp),
        (Err(e), _) | (_, Err(e)) => {
            return LaunchManifest::Unreachable(format!("could not claim a manifest path: {e}"))
        }
    };
    if let Err(e) = fetch_within(url, &tmp, Some(CHECK_BUDGET)) {
        return LaunchManifest::Unreachable(e.to_string());
    }
    if let Err(e) = fetch_within(&format!("{url}.minisig"), &sig_tmp, Some(CHECK_BUDGET)) {
        return LaunchManifest::Unreachable(format!("could not fetch the signature: {e}"));
    }
    let bytes = match fs::read(&tmp) {
        Ok(bytes) => bytes,
        Err(e) => return LaunchManifest::Unreachable(format!("could not read the manifest: {e}")),
    };
    let signature = fs::read_to_string(&sig_tmp).unwrap_or_default();
    if let Err(e) = verify_manifest(&bytes, &signature) {
        return LaunchManifest::Refused(e.to_string());
    }
    LaunchManifest::Signed { bytes, signature }
}

/// The stamp recording when the last launch-time manifest check STARTED (#714 M4).
///
/// UNGATED: `--rollback` clears it in every build, so the next launch of an install that has just
/// been rolled back is never throttled past the refusal it must reach.
fn launch_check_stamp(layout: &Layout) -> PathBuf {
    layout.root().join("launch-check")
}

/// Time since the Unix epoch.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn unix_now() -> Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

/// Whether this launch should run the manifest check, claiming the interval when it does
/// (#714 M4).
///
/// The stamp is written BEFORE the fetch, so the interval is spent even when the check fails or
/// stalls: a dead mirror costs one [`CHECK_BUDGET`] wait per interval rather than one per launch.
/// A missing or unreadable stamp reads as "never checked", which fails open into running the check.
/// A clock that stepped backwards (a stamp in the future) also runs the check rather than wedging
/// the feature off. `now` is a parameter so the interval is testable without a clock.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn claim_launch_check(layout: &Layout, now: Duration) -> bool {
    let stamp = launch_check_stamp(layout);
    let last = fs::read_to_string(&stamp)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let throttled =
        last.is_some_and(|recorded| now >= recorded && now - recorded < LAUNCH_CHECK_INTERVAL);
    if throttled {
        return false;
    }
    let _ = fs::write(&stamp, now.as_secs().to_string());
    true
}

/// One line about an update this launch is about to apply (#709, TTY-gated by #714 L1).
///
/// On a TTY the operator sees it; off a TTY — `-p`, a held session, `stream-json` — stderr stays
/// byte-quiet, because those consumers' contracts are asserted byte-exact. The line always reaches
/// the debug sink, so nothing is lost for diagnosis.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn launch_notice(msg: &str) {
    if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        eprintln!("jack: {msg}");
    }
    jack_provider::debug::log(&format!("jack-update: {msg}"));
}

/// #709: check the signed manifest and run a newer build in THIS launch.
///
/// Runs on every real launch (interactive, held and `-p`), before the session starts. The manifest
/// fetch is bounded by [`CHECK_BUDGET`]; a newer build is installed through [`install_and_flip`]
/// (signature, sha256, length, unpack, atomic flip, smoke test, rollback on smoke failure) and the
/// process is then replaced by the new binary with the SAME argv and environment, so the rest of
/// this launch runs it.
///
/// The cost is TWO sequential [`CHECK_BUDGET`] fetches (manifest + signature), so a mirror that
/// blackholes packets rather than refusing them adds up to ~10 s before the session starts
/// (#714 review M4). The check is therefore THROTTLED to one attempt per [`LAUNCH_CHECK_INTERVAL`]
/// per install — short enough that a restart a few minutes after a publish still runs the new build
/// in that launch, long enough that a burst of scripted launches pays one round-trip rather than
/// one each. `JACK_AUTO_UPDATE=0` remains the hard off switch and makes NO network call at all; the
/// fetch and the asset download are both bounded ([`CHECK_BUDGET`] and [`ASSET_BUDGET`]), so the
/// check can never hold a launch indefinitely.
///
/// The floor for "newer" is what `current` NAMES rather than the stamp of the running binary: after
/// the re-exec the new build reads its own `current`, finds the version it already runs, and stops.
/// Comparing against the running stamp instead would re-install forever on a build that cannot name
/// its own version.
///
/// Returns whether this launch installed and re-exec'd into a newer build. Fail-open throughout: a
/// verification failure is logged loudly, a broken pipe or failed smoke is logged and skipped, and
/// nothing here ever refuses the launch.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn update_on_launch(layout: &Layout) -> bool {
    // The operator's off switch: `JACK_AUTO_UPDATE=0` makes no network call at all.
    if !unattended_enabled() {
        return false;
    }
    // A dev build with no release repo and no `JACK_UPDATE_URL` has nothing to check; staying
    // silent keeps every ordinary launch free of a configuration complaint.
    let Ok(url) = manifest_url() else {
        return false;
    };
    // #714 M4: at most one launch check per LAUNCH_CHECK_INTERVAL per install, so a burst of
    // scripted launches (and the re-exec'd image of an updating launch) pays one round trip rather
    // than one each, and a blackholed mirror cannot add ~10 s to every launch. The stamp is claimed
    // BEFORE the fetch, so a check that fails or stalls spends the interval too.
    if !claim_launch_check(layout, unix_now()) {
        jack_provider::debug::log(
            "jack-update: launch check throttled; last check is inside the interval",
        );
        return false;
    }
    let (bytes, signature) = match fetch_launch_manifest(&url) {
        LaunchManifest::Signed { bytes, signature } => (bytes, signature),
        LaunchManifest::Unreachable(reason) => {
            jack_provider::debug::log(&format!("jack-update: launch check failed open: {reason}"));
            return false;
        }
        LaunchManifest::Refused(reason) => {
            eprintln!("jack: update failed: {reason}");
            return false;
        }
    };
    let manifest: Manifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(e) => {
            eprintln!("jack: update failed: the manifest is not valid JSON: {e}");
            return false;
        }
    };
    let offered = match checked_version(&manifest.version) {
        Ok(version) => version,
        Err(e) => {
            eprintln!("jack: update failed: {e}");
            return false;
        }
    };
    let installed = layout
        .current_version()
        .unwrap_or_else(|| running_version().to_owned());
    if !is_newer(&offered, &installed) {
        return false;
    }
    // #714 M2: a `jack update --rollback` refuses the version it rolled back FROM until a NEWER one
    // appears, by marking that tree bad ([`mark_bad`]). Until this check existed the launch seam
    // re-installed and re-exec'd straight back into the build the operator had just rejected: the
    // rollback survived exactly ONE launch, and a build bad in a way the smoke test does not catch
    // re-installed on every restart. Quiet, not loud: a bad mark is a deliberate refusal, not a
    // fault, so it is debug-logged and the launch proceeds on the installed build.
    if is_bad(&layout.version_dir(&offered)) {
        jack_provider::debug::log(&format!(
            "jack-update: launch update skipped: {offered} is marked bad; waiting for a newer version"
        ));
        return false;
    }
    // Refuse to flip `current` out from under another live Jack process — the #299 safety property
    // a staged flip already keeps. Our own pid is excluded (this launch runs from that directory),
    // and a launch that cannot flip simply keeps the installed build: fail-open, and the next
    // launch retries.
    if let Some(current) = layout.current_version() {
        if live_versions_except(layout, Some(std::process::id())).contains(&current) {
            jack_provider::debug::log(&format!(
                "jack-update: launch update skipped: another jack process still runs {current}"
            ));
            return false;
        }
    }
    launch_notice(&format!("updating to v{offered}"));
    match install_and_flip(layout, &bytes, &signature) {
        Ok(applied) => {
            launch_notice(&format!("now on v{}", applied.version));
            let bin = layout
                .version_dir(&applied.version)
                .join("bin")
                .join("jack");
            reexec(&bin);
            true
        }
        // `install_and_flip` has already rolled back and marked the build bad on a smoke failure,
        // so the installed build is intact: say why and launch it.
        Err(e) => {
            eprintln!("jack: update failed: {e}");
            false
        }
    }
}

/// Replace this process with `bin`, keeping argv and the environment, so the rest of THIS launch
/// runs the build just installed. A failed exec is logged and the launch continues on the installed
/// build.
#[cfg(all(any(feature = "tui", feature = "live-transport"), unix))]
fn reexec(bin: &Path) {
    use std::os::unix::process::CommandExt as _;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let err = Command::new(bin).args(&args).exec();
    eprintln!("jack: could not run {}: {err}", bin.display());
}

/// The default build starts no session, so nothing reaches the launch seam there.
#[cfg(all(any(feature = "tui", feature = "live-transport"), not(unix)))]
fn reexec(_bin: &Path) {}

/// Flip the version a previous launch staged: the unattended update's NEXT-LAUNCH half.
///
/// Runs on every real launch (interactive and `-p`), BEFORE the session starts, and does only the
/// fast local work — no network. A staged version is otherwise left alone: `JACK_AUTO_UPDATE=0`,
/// another jack process still running from the version directory `current` points at, or a held
/// flip lock each skip the flip and leave the staged tree for a later launch.
///
/// On success `current` is swapped atomically under [`FlipLock`], the previous version is recorded
/// for `jack update --rollback`, the new build is smoke-tested (rolling back and marking it bad on
/// failure, exactly like [`install_and_flip`]) and old versions are garbage-collected.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn flip_staged_on_launch(layout: &Layout) -> Result<Option<Applied>> {
    let Some((version, _)) = next_staged(layout) else {
        return Ok(None);
    };
    if !unattended_enabled() {
        unattended_line(&format!(
            "flip skipped: {version} is staged, but JACK_AUTO_UPDATE=0"
        ));
        return Ok(None);
    }
    // Refuse to flip while another jack process still runs from the version directory this flip
    // would move `current` away from: a live session must keep executing the tree it started on.
    // Our own pid is excluded — this launch runs from that very directory.
    if let Some(current) = layout.current_version() {
        if live_versions_except(layout, Some(std::process::id())).contains(&current) {
            unattended_line(&format!(
                "flip skipped: {version} is staged, but another jack process still runs {current}"
            ));
            return Ok(None);
        }
    }
    // A flat install has no `current` yet: adopt it first so the flip has a rollback target and
    // the launcher follows `current` afterwards.
    if layout.current_version().is_none() {
        match migrate_flat(layout, running_version()) {
            Ok(Migrated::Moved { version: adopted }) => {
                unattended_line(&format!("adopted the flat install as {adopted}"));
            }
            Ok(_) => {}
            Err(e) => unattended_line(&format!("could not adopt the flat install first: {e}")),
        }
    }
    // A launcher Jack did not create (e.g. the operator's wrapper script) is never replaced or
    // adopted from (#427): refuse, leave it untouched, and leave the flip to the user.
    if !launcher_is_safe(layout) {
        unattended_line(&format!(
            "flip skipped: {} was not created by Jack; leaving the flip to the user",
            layout.launcher().display()
        ));
        return Ok(None);
    }

    let lock = FlipLock::acquire(&layout.root());
    if lock.is_none() {
        unattended_line(&format!(
            "flip skipped: the flip lock is held; {version} stays staged"
        ));
        return Ok(None);
    }
    // Re-read under the lock: a racing launch may already have flipped this version.
    let Some((version, sha)) = next_staged(layout) else {
        return Ok(None);
    };
    let previous = layout.current_version();
    let final_dir = layout.version_dir(&version);
    // Every step that can fail BEFORE the smoke test is guarded the same way the smoke failure is:
    // a half-done flip must never leave `current` moved without its rollback target recorded and
    // the launcher linked. Without this, an error from `record_previous`/`point_current`/
    // `link_launcher` propagated while `current` already pointed at the un-smoke-tested tree.
    let moved = record_previous(layout, previous.as_deref())
        .and_then(|()| point_current(layout, &version))
        .and_then(|()| link_launcher(layout));
    if let Err(e) = moved {
        if let Some(prev) = &previous {
            let _ = point_current(layout, prev);
        } else {
            let _ = fs::remove_file(layout.current());
        }
        let _ = link_launcher(layout);
        let _ = fs::remove_file(staged_marker(&final_dir));
        drop(lock);
        unattended_line(&format!(
            "flip of {version} could not be applied; left {version} staged: {e}"
        ));
        return Err(e);
    }
    drop(lock);

    if let Err(e) = smoke(&final_dir, &sha) {
        // Undo exactly as `install_and_flip` does: back to what ran before (or `current` unset if
        // there was nothing), and mark the broken build bad so no later launch retries it.
        if let Some(prev) = &previous {
            let _ = point_current(layout, prev);
        } else {
            let _ = fs::remove_file(layout.current());
        }
        let _ = link_launcher(layout);
        let _ = mark_bad(&final_dir);
        let _ = fs::remove_file(staged_marker(&final_dir));
        unattended_line(&format!(
            "flip of {version} failed its smoke test; rolled back: {e}"
        ));
        return Err(e);
    }
    let _ = fs::remove_file(staged_marker(&final_dir));
    let keep: Vec<&str> = previous
        .iter()
        .map(String::as_str)
        .chain([version.as_str()])
        .collect();
    let removed = gc(layout, &keep).unwrap_or_default();
    unattended_line(&format!(
        "flipped current -> {version} ({sha}; was {}) — restart to run it",
        previous.as_deref().unwrap_or("none")
    ));
    for gone in &removed {
        unattended_line(&format!("removed old version {gone}"));
    }
    Ok(Some(Applied {
        version,
        sha,
        previous,
        removed,
    }))
}

// ---------------------------------------------------------------------------------------------
// The `jack update` command
// ---------------------------------------------------------------------------------------------

/// Release repo the artifacts are published to, baked in at BUILD time.
///
/// The owner name is on the publish voice denylist, so it is not spelled here: the release workflow
/// passes `github.repository` and `install.sh`'s default is the same slug, so the two stay in step
/// without a second copy of the word in the source. A dev build carries nothing, and rather than
/// guess a URL it says the build is not configured.
const RELEASE_REPO: Option<&str> = option_env!("JACK_RELEASE_REPO");

/// The manifest URL: `JACK_UPDATE_URL` (a mirror) wins, else the latest release's asset.
fn manifest_url() -> Result<String> {
    if let Ok(url) = std::env::var("JACK_UPDATE_URL") {
        if !url.trim().is_empty() {
            return Ok(url);
        }
    }
    let repo = RELEASE_REPO.ok_or_else(|| {
        UpdateError::Fetch(
            "self-update is not configured for this build (no release repo was baked in), so an \
             update needs JACK_UPDATE_URL"
                .to_owned(),
        )
    })?;
    Ok(format!(
        "https://github.com/{repo}/releases/latest/download/jack-update.json"
    ))
}

/// `jack update [--check] [--now] [--rollback]`.
///
/// `--check` and `--rollback` return before any install. `--now` overrides `JACK_AUTO_UPDATE=0`.
pub fn run(check: bool, now: bool, rollback: bool) -> std::process::ExitCode {
    let layout = Layout::default_prefix();

    if rollback {
        return rollback_to_previous(&layout);
    }
    if check {
        return report(&layout);
    }
    if !now && std::env::var(AUTO_UPDATE_ENV).is_ok_and(|v| v.trim() == "0") {
        println!("jack: updates are off (JACK_AUTO_UPDATE=0)");
        return std::process::ExitCode::SUCCESS;
    }

    // Adopt a flat install before the first update so there is a version to fall back to. Only a
    // run that actually moved something says so; every later run is a silent no-op.
    match migrate_flat(&layout, running_version()) {
        Ok(Migrated::Moved { version }) => println!(
            "jack: moved the flat install to versions/{version} and pointed `current` at it"
        ),
        Ok(_) => {}
        Err(e) => {
            eprintln!("jack update: could not prepare the install: {e}");
            return std::process::ExitCode::from(1);
        }
    }

    let url = match manifest_url() {
        Ok(url) => url,
        Err(e) => {
            eprintln!("jack update: {e}");
            return std::process::ExitCode::from(1);
        }
    };

    match install_from(&layout, &url) {
        Ok(applied) => {
            println!(
                "jack: updated to v{} (was {})",
                applied.version,
                applied.previous.as_deref().unwrap_or("none")
            );
            // Name the commit: it is how the operator ties a running build to a release.
            println!("jack: built from {}", applied.sha);
            for gone in &applied.removed {
                println!("jack: removed old version {gone}");
            }
            println!("jack: restart to run it — a running session keeps the build it started on");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("jack update: {e}");
            std::process::ExitCode::from(1)
        }
    }
}

/// Fetch, verify and install from `manifest_url`, plus its `.minisig` sibling.
fn install_from(layout: &Layout, url: &str) -> Result<Applied> {
    // #388: the manifest pair lands in a private per-process dir under the config home, never the
    // shared temp dir, and each file is claimed `create_new` + `O_NOFOLLOW` before curl sees it.
    let dir = ManifestDir::new()?;
    let tmp = dir.manifest()?;
    fetch(url, &tmp)?;
    let bytes = fs::read(&tmp)?;
    let sig_url = format!("{url}.minisig");
    let sig_tmp = dir.signature()?;
    fetch(&sig_url, &sig_tmp)?;
    let signature = fs::read_to_string(&sig_tmp)?;
    install_and_flip(layout, &bytes, &signature)
    // `dir` is dropped here, removing both files and the directory.
}

/// `--rollback`: put the recorded previous version back.
fn rollback_to_previous(layout: &Layout) -> std::process::ExitCode {
    let raw = recorded_previous(layout);
    // Distinguish "nothing recorded" from "recorded, but not a safe version" when the raw record
    // fails the #439 check.
    let previous = if let Some(previous) = raw {
        previous
    } else {
        let recorded = fs::read_to_string(previous_record(layout))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        match recorded {
            Some(bad) => {
                eprintln!(
                    "jack update: the recorded version {bad:?} is not a valid version; refusing to roll back"
                );
                return std::process::ExitCode::from(1);
            }
            None => {
                eprintln!("jack update: no previous version is recorded");
                return std::process::ExitCode::from(1);
            }
        }
    };
    if !layout.version_dir(&previous).is_dir() {
        eprintln!("jack update: the recorded version {previous} is no longer on disk");
        return std::process::ExitCode::from(1);
    }
    let lock = FlipLock::acquire(&layout.root());
    // #714 M2: mark the version we are rolling back FROM as bad, so the launch seam does not put it
    // straight back. `update_on_launch` runs on every launch and would otherwise see the rejected
    // build still offered, still `is_newer` than the version just restored, and re-install and
    // re-exec into it — a rollback that survives exactly one launch, and a self-reinstalling loop
    // whenever the fault is one the smoke test cannot catch. A bad mark is "refuse until a NEWER
    // version appears", which is the same rule a failed smoke test already records.
    //
    // Read under the same lock as the flip, so a racing launch cannot move `current` between the
    // read and the point.
    let abandoned = layout.current_version();
    if let Err(e) = point_current(layout, &previous) {
        eprintln!("jack update: {e}");
        return std::process::ExitCode::from(1);
    }
    drop(lock);
    if let Some(abandoned) = abandoned {
        let _ = mark_bad(&layout.version_dir(&abandoned));
    }
    // #714 M4: clear the launch-check throttle so the next launch reaches the refusal above at
    // once. Without this a launch inside the interval would be throttled before it ever read the
    // bad mark, and the operator would have to wait the interval out to see the refusal honoured.
    let _ = fs::remove_file(launch_check_stamp(layout));
    let _ = record_previous(layout, None);
    println!("jack: rolled back to {previous} — restart to run it");
    std::process::ExitCode::SUCCESS
}

/// `--check`: report the layout and whether a newer release is published, without touching it.
///
/// #299 gap 2: this command's own help promises it reports "whether a newer version exists", so it
/// fetches and VERIFIES the signed manifest (through [`check_manifest`], the same path the
/// background pass uses) and prints the verdict. It never installs and never migrates.
///
/// A check that cannot COMPLETE (unconfigured build, unreachable or stalled mirror, bad signature,
/// unparseable manifest, missing platform artifact) prints an explicit "could not complete ...
/// unverified" line and NEVER claims the install is up to date. The exit code stays 0: `--check`
/// is a report, and the pre-existing contract (`tests/cli.rs`) runs it against an unconfigured
/// dev build where no manifest is reachable at all.
fn report(layout: &Layout) -> std::process::ExitCode {
    match layout.current_version() {
        Some(v) => println!("jack: current version {v}"),
        None => println!("jack: no versioned install yet (fresh prefix)"),
    }
    // A flat install is only worth naming while an update would actually convert it: it is the one
    // state `--check` reports that the next run will change. It has to live under Jack's OWN root
    // (`<prefix>/opt/jack/bin`) with a launcher Jack may adopt (#427); a wrapper script in the
    // shared `<prefix>/bin` is not a flat install `jack update` would migrate.
    let flat = layout.root().join("bin/jack");
    if flat.is_file()
        && !flat.is_symlink()
        && layout.current_version().is_none()
        && launcher_is_safe(layout)
    {
        println!("jack: a flat install is in place; the next update migrates it under versions/");
    }
    println!("jack: running {}", running_version());
    match check_manifest() {
        ManifestCheck::Newer { version } => println!(
            "jack: newer v{version} available (running {}); run `jack update` to install it",
            running_version()
        ),
        ManifestCheck::UpToDate { offered } => println!(
            "jack: up to date (running {}; mirror offers v{offered})",
            running_version()
        ),
        ManifestCheck::Unavailable { reason } => {
            println!("jack: update check could not complete: {reason} (status unverified)")
        }
    }
    let installed = installed_versions(layout);
    if !installed.is_empty() {
        println!("jack: installed: {}", installed.join(", "));
    }
    if let Some(previous) = recorded_previous(layout) {
        println!("jack: rollback target: {previous}");
    }
    if !has_real_key() {
        println!("jack: WARNING no update key is compiled in; every signature must fail");
    }
    std::process::ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------------------------
// #299 part C: the background version check
// ---------------------------------------------------------------------------------------------

/// The settings key that switches the background check off (`policy.background_update_check`).
///
/// A *policy* key like `policy.local_build`, so it answers to the same three-rung ladder every
/// other Jack switch uses: the env switch, then the key, then the default — see [`check_enabled`].
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub const SETTING_KEY: &str = "policy.background_update_check";

/// The env switch, the first rung: `JACK_BACKGROUND_UPDATE_CHECK=0`.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub const ENV_KEYS: &[&str] = &["JACK_BACKGROUND_UPDATE_CHECK"];

/// The per-request cap for a manifest check's two fetches (the manifest and its signature).
///
/// [`fetch`] alone is UNBOUNDED — it is curl with no timeout — so a launch (or a `--check` report)
/// must never sit behind a mirror that accepts the connection and then stops sending. The check
/// therefore uses [`fetch_within`] with this cap, which goes to curl as `--max-time`: that is the
/// only thing that bounds a stalled connection, which is the case that actually happens on a bad
/// network.
const CHECK_BUDGET: Duration = Duration::from_secs(5);

/// The wall-clock cap for the ASSET download inside [`install_and_flip`] (#714 M3).
///
/// Generous — an install may ship a large binary and a slow link is not an error — but FINITE.
/// `update_on_launch` reaches that download INLINE, before any session starts, so an unbounded
/// fetch there lets a mirror that accepts the connection and then stops sending hold every launch
/// forever; only curl's `--max-time` bounds that case.
const ASSET_BUDGET: Duration = Duration::from_secs(300);

/// The minimum gap between two launch-time manifest checks, per install (#714 M4).
///
/// Without a throttle every `jack -p …`, held session and herdr launch paid two sequential
/// [`CHECK_BUDGET`] fetches before the session started — up to ~10 s added to EACH launch when the
/// mirror blackholes packets rather than refusing them. Five minutes keeps "a restart runs the
/// newest build" honest (a restart a few minutes after a publish still installs it in that launch)
/// while a burst of scripted launches pays one round trip rather than one each. The stamp is
/// written BEFORE the check, so a check that fails or stalls spends the interval too: a dead mirror
/// costs one wait per interval, not one per launch.
#[cfg(any(feature = "tui", feature = "live-transport"))]
const LAUNCH_CHECK_INTERVAL: Duration = Duration::from_secs(300);

/// What one manifest check found, with a reason when it could not complete.
///
/// Shared by `jack update --check` (which prints the answer) and the background pass (which turns
/// `Newer` into a reminder and ignores the rest). It is NOT feature-gated: `--check` must work in
/// the default build, where the background check's launch hooks are compiled out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestCheck {
    /// The signed mirror offers a release strictly newer than the running build.
    Newer {
        /// The version the mirror offers, the leading `v` stripped.
        version: String,
    },
    /// The mirror's answer is verified and is not newer than the running build.
    UpToDate {
        /// The version the mirror offers, the leading `v` stripped.
        offered: String,
    },
    /// The check could not COMPLETE — no manifest URL, offline, a stalled mirror, a tampered or
    /// unsigned manifest, unparseable JSON, or no artifact for this platform. The reason is for
    /// the operator's eyes; it is never reported as "up to date".
    Unavailable {
        /// Why the check is unverified.
        reason: String,
    },
}

/// Fetch and VERIFY the signed manifest, compare it with the running build, and answer.
///
/// The one implementation behind both `jack update --check` and the background pass, so the two
/// can never disagree about whether a mirror's answer counts. The signature is a precondition of
/// any answer: an unsigned or tampered manifest is `Unavailable`, never a version nobody stands
/// behind. It only ever reads the manifest — nothing is unpacked or installed.
#[must_use]
pub fn check_manifest() -> ManifestCheck {
    let url = match manifest_url() {
        Ok(url) => url,
        Err(e) => {
            return ManifestCheck::Unavailable {
                reason: e.to_string(),
            }
        }
    };
    let dir = match ManifestDir::new() {
        Ok(dir) => dir,
        Err(e) => {
            return ManifestCheck::Unavailable {
                reason: format!("could not create a private manifest directory: {e}"),
            }
        }
    };
    let (tmp, sig_tmp) = match (dir.manifest(), dir.signature()) {
        (Ok(tmp), Ok(sig_tmp)) => (tmp, sig_tmp),
        (Err(e), _) | (_, Err(e)) => {
            return ManifestCheck::Unavailable {
                reason: format!("could not claim a private manifest path: {e}"),
            }
        }
    };
    let result = match fetch_within(&url, &tmp, Some(CHECK_BUDGET)) {
        Err(e) => ManifestCheck::Unavailable {
            reason: e.to_string(),
        },
        Ok(()) => match fetch_within(&format!("{url}.minisig"), &sig_tmp, Some(CHECK_BUDGET)) {
            Err(e) => ManifestCheck::Unavailable {
                reason: format!("could not fetch the manifest signature: {e}"),
            },
            Ok(()) => match fs::read(&tmp) {
                Err(e) => ManifestCheck::Unavailable {
                    reason: format!("could not read the fetched manifest: {e}"),
                },
                Ok(bytes) => {
                    let sig = fs::read_to_string(&sig_tmp).unwrap_or_default();
                    interpret_manifest(&bytes, &sig)
                }
            },
        },
    };
    // `dir` drops here and removes both files and the directory.
    result
}

/// Verify, parse and compare a fetched manifest against the running build.
///
/// Split out of [`check_manifest`] so the signature-then-parse-then-compare order is one
/// function, shared with nothing that skips it.
fn interpret_manifest(bytes: &[u8], sig: &str) -> ManifestCheck {
    if let Err(e) = verify_manifest(bytes, sig) {
        return ManifestCheck::Unavailable {
            reason: e.to_string(),
        };
    }
    let manifest: Manifest = match serde_json::from_slice(bytes) {
        Ok(manifest) => manifest,
        Err(e) => {
            return ManifestCheck::Unavailable {
                reason: format!("manifest is not valid JSON: {e}"),
            }
        }
    };
    let slug = platform_slug();
    if manifest.asset(slug).is_none() {
        return ManifestCheck::Unavailable {
            reason: format!("the manifest has no {slug} artifact"),
        };
    }
    verdict_for(&manifest)
}

/// Whether an offer and the running build are the SAME BUILD, by commit and channel (#774).
///
/// [`running_version`] is always NUMERIC, even on a `main` build — the stamp derives
/// `MAJOR.MINOR.PATCH` from the tag and the commit count, and the manifest offers the `main-<sha12>`
/// channel string. So [`is_newer`] alone sees a channel mismatch on every main build and takes its
/// `(true, false) => true` arm: the rolling build reports "newer" against its OWN commit, and with
/// no `versions/` ledger (a fresh prefix) there is nothing else to correct it.
///
/// The commit settles it, prefix-aware in both directions, because the manifest carries a short sha
/// and the stamp may carry a longer one. The offered commit is the `main-` suffix for a rolling
/// offer, or the manifest's own `sha` for a tag offer — and a tag is only "the same build" when its
/// version EQUALS the running one too, or an older tag built from the running commit would read as
/// up to date instead of a downgrade.
///
/// `false` hands the caller back to [`is_newer`], which is also what an unstamped build (no known
/// commit), a non-sha offer and a sha-less tag manifest get: a missing value must never turn into
/// an invented answer.
///
/// The running commit is passed rather than read, so a test binary without a build stamp can still
/// pin every arm; [`verdict_against`] is the production caller that reads it.
#[must_use]
fn same_build(
    offered: &str,
    manifest_sha: &str,
    running: &str,
    running_commit: Option<&str>,
) -> bool {
    let Some(running_commit) = running_commit else {
        return false;
    };
    let offered_commit = match offered.strip_prefix("main-") {
        Some(suffix) => suffix,
        // A tag: the manifest's `sha` is the only commit it names, and only an equal version is
        // the same build.
        None if offered == running => manifest_sha,
        None => return false,
    };
    same_commit(offered_commit, running_commit)
}

/// Compare a VERIFIED manifest's offered version with the running build.
///
/// The one place the comparison against the running build happens, so the unit tests can pin that
/// the floor is the stamped build version and not the manifest literal.
fn verdict_for(manifest: &Manifest) -> ManifestCheck {
    verdict_against(manifest, running_version(), running_commit().as_deref())
}

/// [`verdict_for`] with the running build handed in, so every case is pinnable without a build that
/// happens to carry a particular stamp.
///
/// `running_commit` is `None` for a build that recorded no commit, and that build keeps the channel
/// verdict: there is nothing to compare a commit to, and guessing would be worse than the noisy
/// answer.
fn verdict_against(
    manifest: &Manifest,
    running: &str,
    running_commit: Option<&str>,
) -> ManifestCheck {
    // #439: an invalid offered version is not a release, so it must read as `Unavailable` rather
    // than being compared (and possibly advertised as newer).
    let offered = match offered_version(manifest) {
        Ok(offered) => offered,
        Err(e) => {
            return ManifestCheck::Unavailable {
                reason: e.to_string(),
            }
        }
    };
    // #774: a `main` offer of the commit that is already RUNNING is nothing to install. `is_newer`
    // alone cannot see that — it settles on the channel first, and a `main-<sha>` candidate
    // outranks every numeric version unconditionally while a running build is always NAMED by one
    // (#700) — so `--check` told an operator on that very commit to update, led there by the
    // fresh-prefix line having no ledger to contradict it. Only the `main` channel carries a commit
    // to match: a tag's identity is its version, which the comparison below already decides.
    if same_build(&offered, &manifest.sha, running, running_commit) {
        return ManifestCheck::UpToDate { offered };
    }
    if is_newer(&offered, running) {
        ManifestCheck::Newer { version: offered }
    } else {
        ManifestCheck::UpToDate { offered }
    }
}

/// What one background check did.
///
/// A FAILURE is deliberately not an error: the caller is a detached thread that cannot report one
/// anywhere useful, and a reminder is the whole output. Only an answer worth printing is carried.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub enum Checked {
    /// A release newer than the running build: [`available_notice`] turns it into the reminder.
    Newer {
        /// The version the mirror offers.
        version: String,
    },
    /// Nothing to say — an offline machine, a mirror with no newer release, a parse failure.
    Nothing,
}

/// Whether the background check should run at all, given the three carriers in priority order:
/// the env switch, the settings key, then the default of **on**.
///
/// OFF is the exception, so every malformed value leaves it armed — a typo must never silently
/// stop the reminders. The switch and the key are read the same way, an explicit falsy word being
/// the opt-out, which is exactly [`jack_config::bash_observe_enabled`]'s inversion and is reused
/// rather than restated.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn check_enabled(switch: Option<&str>, setting: Option<&str>) -> bool {
    let carrier = switch
        .filter(|v| jack_config::is_boolean_value(Some(v)))
        .or(setting);
    jack_config::bash_observe_enabled(carrier)
}

/// Resolve [`check_enabled`] from this launch's environment and settings layers.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn check_enabled_from(layers: &jack_config::SettingsLayers) -> bool {
    let setting = match crate::session_facts::resolved_setting(layers, SETTING_KEY) {
        Some(Value::Bool(on)) => Some(if on { "1" } else { "0" }.to_string()),
        Some(Value::String(raw)) => Some(raw),
        _ => None,
    };
    check_enabled(
        jack_config::env_first_set(ENV_KEYS).as_deref(),
        setting.as_deref(),
    )
}

/// The day, as seconds since the epoch, that the next check is due.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn due_path(layout: &Layout) -> PathBuf {
    layout.root().join("check-due")
}

/// Run one check **now**, off the startup path, and return what it found.
///
/// `None` means the check could not COMPLETE — offline, a mirror that stalled, a tampered
/// manifest, unparseable JSON. The distinction from `Some(Checked::Nothing)` matters to the day
/// rule: a failure must not spend the day, or one bad network at launch would silence the feature
/// until tomorrow. Nothing is reported in either case; there is no one to fail to.
///
/// Non-blocking is the caller's job: this does the network, through [`check_manifest`] (whose two
/// fetches run under [`CHECK_BUDGET`]).
///
/// Deliberately NOT an install: the brief is that the new build applies at the NEXT launch, never
/// mid-session, so this only ever reads the signed manifest and compares versions.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn check_once() -> Option<Checked> {
    match check_manifest() {
        ManifestCheck::Newer { version } => Some(Checked::Newer { version }),
        ManifestCheck::UpToDate { .. } => Some(Checked::Nothing),
        ManifestCheck::Unavailable { .. } => None,
    }
}

/// Whether this launch should run the check, against a day already completed.
///
/// The stamp is written by [`record_completion`], NOT here, so a check that never finished leaves
/// no stamp and is retried at the next launch rather than burning the day. Two launches racing
/// within the same instant can therefore both proceed and both check — harmless, since the check
/// only reads — while a burst over a day still checks once, which is what the rule is for.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn claim_today(layout: &Layout, today: &str) -> bool {
    let due = due_path(layout);
    if let Ok(recorded) = fs::read_to_string(due.join("day")) {
        if !check_due(Some(&recorded), today) {
            return false;
        }
    }
    fs::create_dir_all(&due).is_ok()
}

/// Record the day as completed, so the rest of the day's launches skip the check.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn record_completion(layout: &Layout, today: &str) {
    let _ = fs::write(due_path(layout).join("day"), today);
}

/// Whether a check is DUE: never checked, or last checked on an earlier day.
///
/// Whole local dates are compared rather than a duration subtracted, so "once a day" means once per
/// calendar day (a launch at 23:59 followed by one at 00:01 checks twice, which is what was asked
/// for) and a clock stepping backwards cannot wedge the feature off.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn check_due(last: Option<&str>, today: &str) -> bool {
    last.map(str::trim) != Some(today)
}

/// The day stamp used by the record, as `YYYY-MM-DD` in UTC.
///
/// UTC rather than the local calendar because the record's only job is to stop a second check in
/// the same day; which midnight bounds it does not matter, and this keeps it free of a timezone
/// dependency.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn today_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since the Unix epoch to `(year, month, day)`, by Howard Hinnant's civil-from-days.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// One line announcing a newer release, or `None` when the installed version is current.
///
/// The installed build is the floor: a manifest no newer than it is not an update, and that is the
/// same [`is_newer`] rule the installer refuses a downgrade on. A `check`/`install` disagreement
/// would advertise a version `jack update` then declined to apply.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn available_notice(candidate: &str, installed: &str) -> Option<String> {
    is_newer(candidate, installed)
        .then(|| format!("jack {candidate} available, restart to update (`jack update`)"))
}

/// Fetch and VERIFY the signed manifest, returning the parsed manifest when its signature holds.
///
/// The unattended staging pass needs the parsed manifest (tarball URL and sha) while the reminder
/// path only needs the version comparison. This is the same fetch-and-verify sequence as
/// [`check_manifest`], with [`verify_manifest`] gating the parse: an unsigned or tampered manifest
/// yields `None`, so nothing is ever staged from bytes nobody stands behind.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn verified_manifest() -> Option<Manifest> {
    let url = manifest_url().ok()?;
    // #388: private per-process dir under the config home, both files claimed exclusively.
    let dir = ManifestDir::new().ok()?;
    let tmp = dir.manifest().ok()?;
    let sig_tmp = dir.signature().ok()?;
    let result = (|| {
        fetch_within(&url, &tmp, Some(CHECK_BUDGET)).ok()?;
        fetch_within(&format!("{url}.minisig"), &sig_tmp, Some(CHECK_BUDGET)).ok()?;
        let bytes = fs::read(&tmp).ok()?;
        let sig = fs::read_to_string(&sig_tmp).unwrap_or_default();
        verify_manifest(&bytes, &sig).ok()?;
        serde_json::from_slice(&bytes).ok()
    })();
    // `dir` drops here and removes both files and the directory.
    result
}

/// The whole background pass, for ONE launch: claim the day, check unless already claimed, STAGE the
/// offered release unattended, and hand the version to `emit` for the reminder.
///
/// Staging is a download + verify + unpack into `versions/<v>` with a `.staged` marker, NEVER a
/// flip: the flip happens at the NEXT launch ([`flip_staged_on_launch`]). `JACK_AUTO_UPDATE=0`
/// suppresses the stage entirely (the reminder still shows, since the check itself is harmless).
///
/// `emit` is a callback rather than a return because the two callers surface the answer very
/// differently — a TUI footer slot and a stderr line — and neither should have to re-run the check
/// to get at it. `today` is a parameter so the day boundary is testable without a clock.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn background_pass(layout: &Layout, today: &str, emit: impl FnOnce(&str)) {
    if !claim_today(layout, today) {
        return;
    }
    // Only a COMPLETED check spends the day: `None` is a failure and is retried at the next launch.
    let Some(checked) = check_once() else {
        return;
    };
    record_completion(layout, today);
    if let Checked::Newer { version } = checked {
        if unattended_enabled() {
            if let Some(manifest) = verified_manifest() {
                match stage_manifest(layout, &manifest) {
                    Ok(StageOutcome::Staged { version, sha }) => unattended_line(&format!(
                        "staged {version} ({sha}) — flips at the next launch"
                    )),
                    Ok(StageOutcome::AlreadyStaged { version }) => {
                        unattended_line(&format!("{version} is already staged"));
                    }
                    Ok(StageOutcome::Current { version }) => {
                        unattended_line(&format!("{version} is already current"));
                    }
                    Ok(StageOutcome::NotNewer { version, installed }) => {
                        unattended_line(&format!("{version} is not newer than {installed}"));
                    }
                    Ok(StageOutcome::Bad { version }) => {
                        unattended_line(&format!("{version} is marked bad; not staging"));
                    }
                    Err(e) => unattended_line(&format!("stage failed: {e}")),
                }
            }
        } else {
            unattended_line(&format!(
                "stage skipped: {version} is available, but JACK_AUTO_UPDATE=0"
            ));
        }
        if let Some(line) = available_notice(&version, running_version()) {
            emit(&line);
        }
    }
}

/// Spawn the pass on a detached thread so nothing about it can delay a launch.
///
/// The closure owns everything it needs; the caller's `emit` must therefore be `Send`. Returned
/// handle is dropped, so a launcher never joins — a check still in flight when the process exits
/// dies with it, which is the correct trade for a reminder.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn spawn_background_check<F>(layout: Layout, emit: F)
where
    F: FnOnce(&str) + Send + 'static,
{
    std::thread::spawn(move || background_pass(&layout, &today_stamp(), emit));
}

/// [`spawn_background_check`] for a caller with no place to push the notice — it hands the answer
/// back on a channel instead, so a driver can read it whenever it next looks.
///
/// `None` means the thread could not be spawned; the caller is expected to treat that as "no
/// reminder" rather than as a failure, since the check is an optimisation either way.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn spawn_background_check_channel() -> Option<std::sync::mpsc::Receiver<Option<String>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("jack-update-check".into())
        .spawn(move || {
            // Always send, even for "nothing": the receiver is on a bounded wait, and an answer
            // that never arrives would cost the reader the whole timeout for no reason.
            let mut found = None;
            background_pass(&Layout::default_prefix(), &today_stamp(), |line| {
                found = Some(line.to_owned());
            });
            let _ = tx.send(found);
        })
        .ok()?;
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> (tempdir::TempDir, Layout) {
        let dir = tempdir::TempDir::new("jack-update").expect("temp dir");
        let layout = Layout::new(dir.path());
        (dir, layout)
    }

    /// Serialises the env-var writes these tests make (`JACK_UPDATE_URL`, `TMPDIR`,
    /// `JACK_CONFIG_DIR`), because the process environment is global state.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Sets a process env var for the rest of the test, restoring the previous value on drop
    /// (including when an assertion panics).
    struct EnvVar {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// #388: a manifest fetch must never write through a symlink planted at a predictable temp
    /// path. Before the fix, `check_manifest` fetched with `curl --output` straight into
    /// `<temp_dir>/jack-check-<pid>.json`; curl follows whatever symlink is already there, so a
    /// local user could redirect the write onto a file they do not own.
    ///
    /// Isolation (#585): the symlink is planted in the process temp dir under the per-pid name the
    /// pre-fix code used, and every assertion is scoped to THAT name. The test does not repoint
    /// `TMPDIR` process-wide (which put every concurrently running test's `temp_dir()` inside our
    /// scratch tree, and then deleted it when the `TempDir` dropped), and it does not assert on the
    /// whole directory listing, where a sibling test's own `jack-...` entry would read as a failure.
    #[cfg(unix)]
    #[test]
    fn the_manifest_temp_path_is_private_and_never_follows_a_planted_symlink() {
        let _guard = env_lock();
        let root = tempdir::TempDir::new("jack-388").expect("temp root");
        let cfg_home = root.path().join("cfg");
        let served = root.path().join("served");
        for d in [&cfg_home, &served] {
            fs::create_dir_all(d).unwrap();
        }

        // The bytes only have to be fetched, not verify: this is about WHERE they land.
        let manifest_file = served.join("jack-update.json");
        fs::write(&manifest_file, b"{\"version\":\"9.9.9\"}").unwrap();
        fs::write(served.join("jack-update.json.minisig"), b"minisig").unwrap();
        let url = format!("file://{}", manifest_file.display());

        // The victim file the attacker's symlink points at.
        let victim = root.path().join("victim.txt");
        fs::write(&victim, b"SENTINEL").unwrap();
        // The path the PRE-fix code fetched into: the process temp dir, per pid. It is planted
        // there, and this test owns that one name and asserts only about it.
        let planted_name = format!("jack-check-{}.json", std::process::id());
        let predictable = std::env::temp_dir().join(&planted_name);
        let _ = fs::remove_file(&predictable);
        std::os::unix::fs::symlink(&victim, &predictable).unwrap();
        let _unplant = RemoveOnDrop(predictable.clone());

        let _cfgdir = EnvVar::set("JACK_CONFIG_DIR", &cfg_home);
        let _url = EnvVar::set("JACK_UPDATE_URL", &url);

        // Prove the served manifest was actually FETCHED: the fake signature cannot verify, so the
        // ONLY way to reach a signature verdict is to have fetched and read both served files.
        // A fetch failure would say "could not fetch"/"could not read" instead.
        match check_manifest() {
            ManifestCheck::Unavailable { reason } => assert!(
                reason.contains("manifest signature did not verify"),
                "the served manifest must have been fetched and read before verification; got: {reason}"
            ),
            other => panic!("a bogus served signature must be Unavailable; got: {other:?}"),
        }

        assert_eq!(
            fs::read(&victim).unwrap(),
            b"SENTINEL",
            "the fetch must NOT write through a symlink planted at the predictable temp path"
        );
        assert!(
            cfg_home.join("tmp").is_dir(),
            "the private per-process temp dir must live under Jack's config home"
        );
        // The planted symlink is exactly as this test left it: the fetch neither wrote through it
        // nor removed it. Only this one name is inspected — the shared temp dir is nobody else's
        // to assert on, and a sibling test's entries there are not this test's business.
        assert!(
            fs::symlink_metadata(&predictable)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "the planted symlink must be untouched in the shared temp dir"
        );
    }

    /// Removes the planted symlink when the test ends, whether it passed or panicked.
    #[cfg(unix)]
    struct RemoveOnDrop(std::path::PathBuf);

    #[cfg(unix)]
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn fake_asset(bytes: &[u8]) -> Asset {
        use sha2::{Digest, Sha256};
        Asset {
            url: "file:///nonexistent".to_owned(),
            sha256: Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            size: bytes.len() as u64,
            signature: "untrusted comment: test\nbad\n".to_owned(),
        }
    }

    #[test]
    fn a_truncated_download_is_refused() {
        let asset = fake_asset(b"hello world");
        let err = verify_asset(b"hello", &asset).expect_err("truncated must refuse");
        assert!(matches!(err, UpdateError::BadDigest(_)), "{err}");
    }

    #[test]
    fn a_same_length_but_different_download_is_refused_by_the_digest() {
        let asset = fake_asset(b"hello world");
        let err = verify_asset(b"HELLO world", &asset).expect_err("digest must refuse");
        assert!(matches!(err, UpdateError::BadDigest(_)), "{err}");
    }

    #[test]
    fn a_good_digest_still_needs_a_signature() {
        let asset = fake_asset(b"hello world");
        let err = verify_asset(b"hello world", &asset).expect_err("bad signature must refuse");
        assert!(matches!(err, UpdateError::BadAssetSignature(_)), "{err}");
    }

    #[test]
    fn a_build_without_a_release_repo_says_so_instead_of_guessing() {
        let _guard = env_lock();
        // `option_env!` is a BUILD-time read, so which half this asserts is decided by how the test
        // binary was compiled: CI's pr-gate builds pass no `JACK_RELEASE_REPO`, exactly like a local
        // `cargo build`, so the unset arm is the one that runs there.
        std::env::remove_var("JACK_UPDATE_URL");
        match RELEASE_REPO {
            Some(repo) => assert_eq!(
                manifest_url().unwrap(),
                format!("https://github.com/{repo}/releases/latest/download/jack-update.json")
            ),
            None => {
                let err = manifest_url().expect_err("a dev build must not guess a URL");
                assert!(
                    err.to_string().contains("not configured"),
                    "the refusal must name the missing build setting: {err}"
                );
            }
        }
    }

    #[test]
    fn the_launcher_follows_current_through_every_flip() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        for v in ["0.2.1", "0.2.2"] {
            let dir = layout.version_dir(v);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin/jack"), b"x").unwrap();
            point_current(&layout, v).unwrap();
            link_launcher(&layout).unwrap();
            assert_eq!(layout.current_version().as_deref(), Some(v));
            // The launcher resolves to the CURRENT version's binary, not the first one.
            let resolved = fs::read_to_string(layout.launcher()).unwrap();
            assert_eq!(resolved, "x");
        }
    }

    fn fake_jack_elf() -> Vec<u8> {
        let mut bytes = b"\x7fELF".to_vec();
        bytes.extend_from_slice(b"fake jack update binary");
        bytes
    }

    #[test]
    fn a_preexisting_jack_new_and_current_new_survive_the_launcher_and_flip() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        // Someone else's files at the fixed temp names the old code used to delete (#440).
        let old_jack_new = layout.launcher().with_file_name("jack.new");
        let old_current_new = layout.root().join("current.new");
        fs::write(&old_jack_new, b"operator-owned jack.new").unwrap();
        fs::write(&old_current_new, b"operator-owned current.new").unwrap();

        let v = layout.version_dir("0.2.1");
        fs::create_dir_all(v.join("bin")).unwrap();
        fs::write(v.join("bin/jack"), b"x").unwrap();
        point_current(&layout, "0.2.1").unwrap();
        link_launcher(&layout).unwrap();

        assert_eq!(layout.current_version().as_deref(), Some("0.2.1"));
        assert!(layout.launcher().is_symlink());
        assert_eq!(
            fs::read(&old_jack_new).unwrap(),
            b"operator-owned jack.new",
            "a pre-existing jack.new must not be removed or overwritten"
        );
        assert_eq!(
            fs::read(&old_current_new).unwrap(),
            b"operator-owned current.new",
            "a pre-existing current.new must not be removed or overwritten"
        );
    }

    #[test]
    fn no_fixed_temp_name_is_left_behind_after_a_successful_link() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        let v = layout.version_dir("0.2.1");
        fs::create_dir_all(v.join("bin")).unwrap();
        fs::write(v.join("bin/jack"), b"x").unwrap();
        point_current(&layout, "0.2.1").unwrap();
        link_launcher(&layout).unwrap();
        // The unique temp path was renamed into place or removed; no `.jack.tmp.*`/`.current.tmp.*`
        // litter remains beside the target.
        for dir in [
            layout.root(),
            layout.launcher().parent().unwrap().to_path_buf(),
        ] {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.contains(".tmp."),
                    "temp file {name} was left behind in {}",
                    dir.display()
                );
            }
        }
    }

    #[test]
    fn migration_carries_the_whole_payload_and_empties_the_flat_tree() {
        let (d, _layout) = layout();
        let layout = Layout::new(d.path());
        layout.ensure().unwrap();
        // A flat Jack install lives under Jack's OWN root, not in the shared `<prefix>/bin`.
        let flat_root = layout.root();
        fs::create_dir_all(flat_root.join("bin")).unwrap();
        fs::create_dir_all(flat_root.join("lib/jack")).unwrap();
        fs::write(flat_root.join("bin/jack"), b"binary").unwrap();
        // The rest of a real install: the sibling node, the judge shim and its payload.
        fs::write(flat_root.join("bin/sage-gui"), b"node").unwrap();
        fs::write(flat_root.join("bin/jack-hunch"), b"shim").unwrap();
        fs::write(flat_root.join("lib/jack/hunch.pyz"), b"judge").unwrap();
        // The launcher is a Jack ELF, so Jack may replace it with the `current` symlink.
        fs::write(layout.launcher(), fake_jack_elf()).unwrap();
        // An unrelated user file in the shared `<prefix>/bin` must never be adopted.
        fs::write(layout.prefix.join("bin/user-tool"), b"user").unwrap();

        let did = migrate_flat(&layout, "0.2.0").unwrap();
        assert_eq!(
            did,
            Migrated::Moved {
                version: "0.2.0".to_owned()
            }
        );

        // The launcher is now the `current` symlink and resolves to the version's binary.
        assert!(layout.launcher().is_symlink());
        assert_eq!(fs::read_to_string(layout.launcher()).unwrap(), "binary");
        let v = layout.version_dir("0.2.0");
        assert_eq!(fs::read(v.join("bin/jack")).unwrap(), b"binary");
        assert_eq!(fs::read(v.join("bin/sage-gui")).unwrap(), b"node");
        assert_eq!(fs::read(v.join("bin/jack-hunch")).unwrap(), b"shim");
        assert_eq!(fs::read(v.join("lib/jack/hunch.pyz")).unwrap(), b"judge");
        assert_eq!(layout.current_version().as_deref(), Some("0.2.0"));
        // The shared `<prefix>/bin` keeps its unrelated files; only Jack's launcher is touched.
        let mut left: Vec<String> = fs::read_dir(layout.prefix.join("bin"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec!["jack".to_owned(), "user-tool".to_owned()],
            "unrelated files in the shared bin must stay put"
        );
        assert_eq!(
            fs::read(layout.prefix.join("bin/user-tool")).unwrap(),
            b"user"
        );
        // The flat payload under Jack's own root is consumed, not copied.
        assert!(!flat_root.join("bin").exists());
        assert!(!flat_root.join("lib/jack/hunch.pyz").exists());
        // A second call is a no-op rather than a second migration.
        assert_eq!(
            migrate_flat(&layout, "0.2.0").unwrap(),
            Migrated::AlreadyVersioned
        );
    }

    #[test]
    fn a_shared_prefix_bin_with_a_wrapper_survives_migration_untouched() {
        let (d, _layout) = layout();
        let layout = Layout::new(d.path());
        layout.ensure().unwrap();
        let wrapper = b"#!/bin/sh\nexport JACK_MODEL=operator\nexec /opt/jack/bin/jack \"$@\"\n";
        fs::write(layout.launcher(), wrapper).unwrap();
        fs::write(layout.prefix.join("bin/herdr"), b"herdr-binary").unwrap();
        fs::write(layout.prefix.join("bin/jack-lane"), b"lane-script").unwrap();
        // A flat payload exists, but the launcher is not Jack's, so NONE of it may be adopted.
        fs::create_dir_all(layout.root().join("bin")).unwrap();
        fs::write(layout.root().join("bin/jack"), b"payload").unwrap();

        assert_eq!(
            migrate_flat(&layout, "0.2.0").unwrap(),
            Migrated::NothingToDo
        );
        assert_eq!(fs::read(layout.launcher()).unwrap(), wrapper);
        assert!(!layout.launcher().is_symlink());
        assert_eq!(
            fs::read(layout.prefix.join("bin/herdr")).unwrap(),
            b"herdr-binary"
        );
        assert_eq!(
            fs::read(layout.prefix.join("bin/jack-lane")).unwrap(),
            b"lane-script"
        );
        assert!(layout.root().join("bin/jack").is_file());
        assert!(!layout.current().exists());
        assert!(link_launcher(&layout).is_err());
        assert_eq!(fs::read(layout.launcher()).unwrap(), wrapper);
        assert!(!layout.launcher().is_symlink());
    }

    #[test]
    fn a_jack_elf_launcher_is_still_linked_to_current() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        fs::write(layout.launcher(), fake_jack_elf()).unwrap();
        link_launcher(&layout).unwrap();
        assert!(layout.launcher().is_symlink());
        assert_eq!(
            fs::read_link(layout.launcher()).unwrap(),
            expected_launcher_target()
        );
    }

    #[test]
    fn a_flat_artifact_is_shaped_into_the_version_layout() {
        // The real tarball is FLAT (it is also what `install.sh` consumes): shaping is what turns it
        // into something a version directory can run, so every downstream relative path exists.
        let (d, layout) = layout();
        let dir = d.path().join("unpacked");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("jack"), b"binary").unwrap();
        fs::write(dir.join("sage-gui"), b"node").unwrap();
        fs::write(dir.join("hunch.pyz"), b"judge").unwrap();
        fs::create_dir_all(layout.prefix.join("etc/jack")).unwrap();
        fs::write(
            layout.prefix.join("etc/jack/judge-managed.json"),
            b"{\"model\":\"m\"}\n",
        )
        .unwrap();

        shape_version_tree(&layout, &dir).unwrap();

        assert_eq!(fs::read(dir.join("bin/jack")).unwrap(), b"binary");
        assert_eq!(fs::read(dir.join("bin/sage-gui")).unwrap(), b"node");
        assert_eq!(fs::read(dir.join("lib/jack/hunch.pyz")).unwrap(), b"judge");
        // The shim is written beside the binary that resolves it, and is executable.
        let shim = dir.join("bin/jack-hunch");
        assert!(
            shim.is_file(),
            "a version carrying the judge must carry its shim"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&shim).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        // The operator's managed config is carried forward, not reset.
        assert_eq!(
            fs::read(dir.join("etc/jack/judge-managed.json")).unwrap(),
            b"{\"model\":\"m\"}\n"
        );
        assert!(
            !dir.join("jack").exists(),
            "the flat binary is moved, not copied"
        );
    }

    #[test]
    fn a_bundleless_artifact_still_shapes_to_a_binary() {
        let (d, layout) = layout();
        let dir = d.path().join("unpacked");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("jack"), b"binary").unwrap();

        shape_version_tree(&layout, &dir).unwrap();

        assert_eq!(fs::read(dir.join("bin/jack")).unwrap(), b"binary");
        assert!(!dir.join("bin/jack-hunch").exists());
        assert!(!dir.join("lib/jack").exists());
    }

    #[test]
    fn gc_keeps_current_and_the_previous_version() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        for v in ["0.1.0", "0.2.0", "0.3.0"] {
            fs::create_dir_all(layout.version_dir(v)).unwrap();
        }
        point_current(&layout, "0.3.0").unwrap();
        let removed = gc(&layout, &["0.2.0", "0.3.0"]).unwrap();
        assert_eq!(removed, vec!["0.1.0".to_owned()]);
        assert!(layout.version_dir("0.2.0").exists());
        assert!(layout.version_dir("0.3.0").exists());
    }

    /// #498: gc must never collect another launch's per-process scratch, so EVERY scratch naming
    /// convention in `versions/` has to be invisible to `checked_version`. The unpack tree
    /// (`{version}.{pid}.tmp`) used to be named like a version, and gc deleted it mid-unpack.
    #[test]
    fn gc_spares_per_process_scratch_trees() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        fs::create_dir_all(layout.version_dir("0.1.0")).unwrap();
        point_current(&layout, "0.1.0").unwrap();
        // The three per-process scratch names: download temp, stage tree, unpack tree.
        let scratch = [
            ".0.2.999.1234.download",
            ".0.2.999.1234.stage",
            ".0.2.999.1234.tmp",
        ];
        for name in scratch {
            fs::create_dir_all(layout.versions().join(name)).unwrap();
        }
        let removed = gc(&layout, &["0.1.0"]).unwrap();
        assert!(
            !removed.iter().any(|r| r.starts_with(".0.2.999")),
            "gc must never collect per-process scratch: {removed:?}"
        );
        for name in scratch {
            assert!(
                layout.versions().join(name).is_dir(),
                "gc collected the scratch tree {name}"
            );
        }
    }

    #[test]
    fn a_bad_version_is_skipped() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        fs::create_dir_all(layout.version_dir("0.2.5")).unwrap();
        mark_bad(&layout.version_dir("0.2.5")).unwrap();
        assert!(is_bad(&layout.version_dir("0.2.5")));
        assert!(!is_bad(&layout.version_dir("0.2.6")));
    }

    #[test]
    fn unpack_creates_the_tree_and_smoke_rejects_a_missing_binary() {
        // Build a tiny tar.gz in memory holding bin/jack.
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "bin/jack", &b"x"[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let mut gz = Vec::new();
        {
            use std::io::Write;
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            enc.write_all(&tar_bytes).unwrap();
            enc.finish().unwrap();
        }

        let (_d, layout) = layout();
        let dest = layout.version_dir("0.9.9");
        unpack(&gz, &dest).unwrap();
        assert!(dest.join("bin/jack").is_file());

        let empty = layout.version_dir("0.9.8");
        fs::create_dir_all(&empty).unwrap();
        let err = smoke(&empty, "abc123").expect_err("no binary must fail smoke");
        assert!(matches!(err, UpdateError::Smoke(_)), "{err}");
    }

    fn gzip(tar_bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut gz = Vec::new();
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
        enc.write_all(tar_bytes).unwrap();
        enc.finish().unwrap();
        gz
    }

    /// A gzipped tarball with `files` data members and `links` symlink members `(path, target)`.
    fn tar_with_symlinks(files: &[(&str, &[u8], u32)], links: &[(&str, &str)]) -> Vec<u8> {
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            for (path, data, mode) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(*mode);
                builder
                    .append_data(&mut header, *path, *data)
                    .expect("append file");
            }
            for (path, target) in links {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o777);
                header
                    .set_link_name_literal(target.as_bytes())
                    .expect("link target fits");
                builder
                    .append_data(&mut header, *path, &[][..])
                    .expect("append symlink");
            }
            builder.finish().unwrap();
        }
        gzip(&tar_bytes)
    }

    /// #441: a symlink entry whose target leaves the staging tree is refused by `unpack`, before
    /// `shape_version_tree`/`copy_managed_etc` could follow it and write outside.
    #[test]
    fn unpack_refuses_a_symlink_that_leaves_the_staging_tree() {
        let outside = tempdir::TempDir::new("jack-update-outside").expect("outside dir");
        let escape_dir = outside.path().join("escaped");
        let escape_file = outside.path().join("escaped.txt");
        let gz = tar_with_symlinks(
            &[("bin/jack", &b"x"[..], 0o755)],
            &[
                ("lib/jack", escape_dir.to_str().expect("utf-8 dir")),
                ("bin/jack-hunch", escape_file.to_str().expect("utf-8 file")),
            ],
        );

        let (_d, layout) = layout();
        let dest = layout.version_dir("0.9.9");
        let err = unpack(&gz, &dest).expect_err("an escaping symlink must be refused");
        assert!(matches!(err, UpdateError::Unpack(_)), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unsafe symlink"), "{msg}");
        assert!(msg.contains("leaves the staging tree"), "{msg}");
        assert!(!escape_dir.exists());
        assert!(!escape_file.exists());
    }

    /// #441: containment is by target, so a symlink that stays inside the staging tree is allowed.
    #[test]
    fn unpack_allows_a_symlink_that_stays_inside_the_tree() {
        let gz = tar_with_symlinks(
            &[("bin/jack", &b"x"[..], 0o755)],
            &[("bin/jack-alias", "jack")],
        );
        let (_d, layout) = layout();
        let dest = layout.version_dir("0.9.9");
        unpack(&gz, &dest).expect("an internal symlink must be allowed");
        assert!(dest
            .join("bin/jack-alias")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(dest.join("bin/jack").is_file());
    }

    #[test]
    fn the_flip_lock_is_exclusive_and_released_on_drop() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        let held = FlipLock::acquire(&layout.root()).expect("first acquire");
        let lock_path = layout.root().join(".flip.lock");
        assert!(lock_path.is_dir());
        drop(held);
        assert!(!lock_path.is_dir());
        // And it can be taken again immediately.
        let again = FlipLock::acquire(&layout.root()).expect("lock is reusable");
        drop(again);
    }

    #[test]
    fn platform_slug_matches_a_manifest_key() {
        assert!(["linux-x64", "linux-arm64", "macos-arm64"].contains(&platform_slug()));
    }

    /// The compiled-in key must PARSE. A well-formatted-looking constant the verifier rejects
    /// would fail every update with `BadManifestSignature`, blaming the signature rather than the
    /// key — so decode it here, where the failure names the real cause.
    #[test]
    fn the_compiled_in_key_decodes_as_a_minisign_key() {
        assert!(has_real_key(), "PLACEHOLDER_KEY is still in place");
        minisign_verify::PublicKey::from_base64(PUBLIC_KEY)
            .expect("the compiled-in update key must decode");
    }

    /// The trust-root rule (#307 review): a RELEASE build must ignore the environment, so an
    /// attacker who can set a variable cannot swap the key the signatures are checked against.
    /// Asserted against `IS_RELEASE_BUILD` itself, so the test states which side it proved.
    #[test]
    fn the_environment_overrides_the_key_only_outside_a_release_build() {
        // SAFETY-free single-threaded use: these tests do not set the var anywhere else.
        std::env::set_var(PUBLIC_KEY_ENV, "RWSfromtheenvironment");
        let active = active_public_key();
        if cfg!(test) || !IS_RELEASE_BUILD {
            assert_eq!(active, "RWSfromtheenvironment");
        } else {
            assert_eq!(active, PUBLIC_KEY);
        }
        std::env::remove_var(PUBLIC_KEY_ENV);
        assert_eq!(active_public_key(), PUBLIC_KEY);
    }

    /// A downgrade must be refused, an equal version is a no-op, and a real rise is an update.
    #[test]
    fn only_a_strictly_newer_version_counts_as_an_update() {
        assert!(is_newer("0.3.0", "0.2.9"));
        assert!(is_newer("0.2.10", "0.2.9"), "numeric, not lexical");
        assert!(!is_newer("0.2.9", "0.2.9"), "the same version is a no-op");
        assert!(!is_newer("0.2.8", "0.2.9"), "an older one is a downgrade");
        assert!(!is_newer("0.1.99", "0.2.0"));
    }

    /// A `main` build is a distinct channel and outranks a tag; two `main` builds differ only by
    /// sha, so the same sha is not an update.
    #[test]
    fn a_main_build_outranks_a_tag_but_not_itself() {
        assert!(is_newer("main-abc123", "0.2.9"));
        assert!(!is_newer("0.2.9", "main-abc123"));
        assert!(is_newer("main-def456", "main-abc123"));
        assert!(!is_newer("main-abc123", "main-abc123"));
    }

    /// #774: commit identity is a case-insensitive PREFIX match, because the manifest carries a
    /// short sha while a stamp carries the full one — but a value too short to be an abbreviation
    /// must not match everything.
    #[test]
    fn a_commit_is_the_same_by_prefix_either_way_round() {
        let full = "c07868e852c643e0d097b4eba3da0f3598b168a8";
        assert!(same_commit("c07868e852c6", full), "short offer, full stamp");
        assert!(same_commit(full, "c07868e852c6"), "order must not matter");
        assert!(same_commit(full, full), "identical");
        assert!(same_commit("C07868E852C6", full), "case-insensitive");
        assert!(!same_commit("c07868e852c7", full), "a different commit");
        assert!(
            !same_commit("c07868", full),
            "6 chars is too short to abbreviate"
        );
        assert!(
            same_commit("c07868e", full),
            "7 is git's minimum abbreviation"
        );
        assert!(!same_commit("", ""), "empty must not match everything");
    }

    /// #774: the decision the INSTALL path makes is deliberately NOT the `--check` verdict.
    ///
    /// `install_and_flip` deliberately still takes a `main-<sha>` offer of the running commit: on a
    /// tag build of that same commit it moves the operator onto the `main` channel, which is a real
    /// switch of channel and of installed version string. Only the report claims "up to date", which
    /// is what the issue is about. Pinned here so a later change to either side is deliberate.
    #[test]
    fn the_install_gate_still_takes_a_main_offer_of_the_running_commit() {
        let commit = "c07868e852c643e0d097b4eba3da0f3598b168a8";
        // `install_and_flip`'s gate is `is_newer` on the VERSION strings, untouched by #774.
        assert!(is_newer("main-c07868e852c6", "0.2.4986"));
        // ...while the report compares commits and says there is nothing to do.
        let manifest = Manifest {
            version: "main-c07868e852c6".to_owned(),
            sha: commit.to_owned(),
            platforms: BTreeMap::new(),
        };
        assert!(matches!(
            verdict_against(&manifest, "0.2.4986", Some(commit)),
            ManifestCheck::UpToDate { .. }
        ));
        // A build with no recorded commit keeps the channel verdict.
        assert!(matches!(
            verdict_against(&manifest, "0.2.4986", None),
            ManifestCheck::Newer { .. }
        ));
    }

    /// The stamp parser behind the sha binding, including both shapes that are NOT a mismatch.
    #[test]
    fn a_stamp_yields_the_commit_or_nothing() {
        assert_eq!(
            stamped_commit("jack 0.2.0 (c0fbd7f4d621 2026-11-24)"),
            Some("c0fbd7f4d621")
        );
        assert_eq!(stamped_commit("jack 0.2.0 (unknown unknown)"), None);
        assert_eq!(stamped_commit("jack 0.2.0"), None);
        // The suite's fixtures are coreutils binaries, so the first group is not the commit.
        assert_eq!(stamped_commit("true (GNU coreutils) 9.1"), None);
    }
    /// #299 C: the switch is ON unless something says otherwise, and a malformed value must never
    /// silently disarm the reminders — a typo is not an opt-out.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn the_background_check_is_on_by_default() {
        assert!(check_enabled(None, None));
        assert!(check_enabled(Some("1"), None));
        assert!(check_enabled(None, Some("1")));
        // Malformed values leave it armed, on both carriers.
        assert!(check_enabled(Some("maybe"), None));
        assert!(check_enabled(None, Some("maybe")));
    }

    /// The opt-out, in each spelling the settings ladder accepts.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn each_falsy_word_turns_the_background_check_off() {
        for off in ["0", "false", "no", "off"] {
            assert!(!check_enabled(Some(off), None), "switch {off}");
            assert!(!check_enabled(None, Some(off)), "setting {off}");
        }
    }

    /// The env switch is the FIRST rung: an explicit "on" there outranks a stored "off", which is
    /// what makes it usable as a one-off launch override.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn the_env_switch_outranks_the_setting() {
        assert!(check_enabled(Some("1"), Some("0")));
        assert!(!check_enabled(Some("0"), Some("1")));
    }

    /// A day boundary is the trigger, in both directions: the same day is not due, an earlier day
    /// is, and never having checked is. A clock that steps BACKWARDS still reads as due, which is
    /// what stops the feature wedging itself off behind a bad timestamp.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn a_check_is_due_once_a_day() {
        assert!(check_due(None, "2026-12-14"));
        assert!(!check_due(Some("2026-12-14"), "2026-12-14"));
        assert!(check_due(Some("2026-12-13"), "2026-12-14"));
        assert!(check_due(Some("2026-12-15"), "2026-12-14"));
        // The record is written with a newline by nothing in particular; trailing space must not
        // make the same day look different.
        assert!(!check_due(Some(" 2026-12-14\n"), "2026-12-14"));
    }

    /// The day arithmetic, including the leap rules that a naive `/ 365` gets wrong.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn the_day_number_converts_to_a_civil_date() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(20_700), (2026, 9, 4));
    }

    /// Only a NEWER offered version is a notice, and the line is the brief's wording verbatim.
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn a_notice_is_only_offered_for_a_newer_version() {
        assert_eq!(
            available_notice("0.2.9999", "0.2.0").as_deref(),
            Some("jack 0.2.9999 available, restart to update (`jack update`)")
        );
        assert!(available_notice("0.2.0", "0.2.0").is_none());
        assert!(available_notice("0.1.0", "0.2.0").is_none());
    }

    /// #299 gap 3: the updater's running version IS the stamped build version `jack --version`
    /// prints, not the frozen `CARGO_PKG_VERSION` literal. Pinning it to the same accessor is what
    /// stops a regression to `env!("CARGO_PKG_VERSION")` from passing silently.
    #[test]
    fn the_running_version_is_the_stamped_build_version() {
        assert_eq!(running_version(), jack_tui::build_stamp::version());
    }

    /// #774: the running build's own commit makes its own manifest "up to date", prefix-aware in
    /// both directions — the manifest's sha12 is a prefix of the full running sha, and a longer
    /// offered sha is a prefix match the other way.
    #[test]
    fn the_running_commit_is_not_an_update_against_itself() {
        let full = "c07868e852c643e0d097b4eba3da0f3598b168a8";
        assert!(same_build("main-c07868e852c6", "", "0.2.4986", Some(full)));
        assert!(same_build(
            &format!("main-{full}"),
            "",
            "0.2.4986",
            Some(full)
        ));
        // Case is not a difference: git shas are hex, and a stamp may be uppercased by hand.
        assert!(same_build("main-C07868E852C6", "", "0.2.4986", Some(full)));
        // A DIFFERENT main build is still a real update — the fix must not swallow it.
        assert!(!same_build("main-aaaabbbbcccc", "", "0.2.4986", Some(full)));
    }

    /// #774: a TAGGED manifest is the same build only when its version matches too, so an older tag
    /// built from the running commit still compares as the downgrade it is.
    #[test]
    fn a_tag_offer_is_the_same_build_only_at_the_same_version() {
        let sha = "c07868e852c643e0d097b4eba3da0f3598b168a8";
        assert!(same_build("0.2.4986", sha, "0.2.4986", Some(sha)));
        assert!(!same_build("0.2.4985", sha, "0.2.4986", Some(sha)));
    }

    /// #774: the fallback arms. No running commit (an unstamped build), a sha-less tag manifest, and
    /// an offer whose sha is not hex all leave the answer to `is_newer` rather than inventing one.
    #[test]
    fn a_missing_commit_falls_back_to_the_version_comparison() {
        let sha = "c07868e852c643e0d097b4eba3da0f3598b168a8";
        assert!(!same_build("main-c07868e852c6", "", "0.2.4986", None));
        assert!(!same_build(
            "main-c07868e852c6",
            "",
            "0.2.4986",
            Some("unknown")
        ));
        assert!(!same_build(
            "main-c07868e852c6",
            "",
            "0.2.4986",
            Some("short")
        ));
        assert!(!same_build("main-notahash", "", "0.2.4986", Some(sha)));
        assert!(!same_build("main-", "", "0.2.4986", Some(sha)));
        assert!(!same_build("0.2.4986", "", "0.2.4986", Some(sha)));
    }

    /// #774: the shipped bug, end to end through `verdict_for` — a fresh-prefix check against the
    /// running commit's own manifest says up to date instead of offering a no-op upgrade, and a
    /// different sha still says newer.
    #[test]
    fn a_manifest_for_the_running_commit_is_up_to_date() {
        let commit = jack_tui::build_stamp::commit();
        // The unit-test binary is only stamped under a release build; without a commit the fallback
        // is all these cases can prove, which the two tests above already pin.
        let Some(commit) = commit else { return };
        let manifest = |version: &str, sha: &str| Manifest {
            version: version.to_owned(),
            sha: sha.to_owned(),
            platforms: BTreeMap::new(),
        };
        match verdict_for(&manifest(&format!("main-{commit}"), commit)) {
            ManifestCheck::UpToDate { offered } => assert_eq!(offered, format!("main-{commit}")),
            other => panic!("the running commit must be up to date, got {other:?}"),
        }
        let other_sha = "0000000000000000000000000000000000000000";
        match verdict_for(&manifest("main-000000000000", other_sha)) {
            ManifestCheck::Newer { version } => assert_eq!(version, "main-000000000000"),
            other => panic!("a different commit must still be newer, got {other:?}"),
        }
    }

    /// A manifest's `v`-prefixed version compares as the installer records it: `v0.0.1` must be
    /// OLDER than the running build rather than parsing its leading `v` as `u64::MAX`.
    #[test]
    fn an_offered_version_is_compared_without_its_leading_v() {
        let manifest = |version: &str| Manifest {
            version: version.to_owned(),
            sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            platforms: BTreeMap::new(),
        };
        assert_eq!(offered_version(&manifest("v0.0.1")).unwrap(), "0.0.1");
        assert_eq!(offered_version(&manifest("v0.2.999")).unwrap(), "0.2.999");
        assert!(
            !is_newer(
                &offered_version(&manifest("v0.0.1")).unwrap(),
                running_version()
            ),
            "v0.0.1 must not look newer than the running build"
        );
        // #439: a hostile version is refused as an unverified answer, never compared as newer.
        for bad in ["..", ".", "../escape", "a/b", ""] {
            match verdict_for(&manifest(bad)) {
                ManifestCheck::Unavailable { reason } => {
                    assert!(
                        reason.contains("invalid version"),
                        "the refusal must name the invalid version: {reason}"
                    );
                }
                other => panic!("{bad:?} must be unavailable, got {other:?}"),
            }
        }
        // Whatever the stamped running version is, a manifest advertising the same version (with
        // or without the `v`) is up to date, and a strictly larger patch is newer.
        match verdict_for(&manifest(&format!("v{}", running_version()))) {
            ManifestCheck::UpToDate { offered } => assert_eq!(offered, running_version()),
            other => panic!("same version must be up to date, got {other:?}"),
        }
        let bumped = bump_patch(running_version());
        match verdict_for(&manifest(&format!("v{bumped}"))) {
            ManifestCheck::Newer { version } => assert_eq!(version, bumped),
            other => panic!("a bumped patch must be newer, got {other:?}"),
        }
    }

    /// #774: a `main-<sha>` offer of the commit this build IS RUNNING is up to date, not an update.
    ///
    /// `is_newer` on its own cannot see this: it decides on the CHANNEL first and a `main-<sha>`
    /// candidate outranks every numeric version unconditionally, while a running build is always
    /// NAMED by a numeric version (#700) — even when it was built from `main`. So re-offering the
    /// very commit that is running read as an update, and `--check` told an operator who was already
    /// on that commit to run `jack update`; on a fresh prefix there is no ledger to contradict it.
    ///
    /// The commit comes from this binary's own stamp (`JACK_BUILD_COMMIT` is a build INPUT), so this
    /// runs the real accessor rather than an injected value. A build that recorded no commit is the
    /// other half of the contract and is asserted too: it must keep the channel verdict.
    #[test]
    fn a_main_offer_of_the_running_commit_is_up_to_date() {
        fn manifest(sha: &str, version: &str) -> Manifest {
            Manifest {
                version: version.to_owned(),
                sha: sha.to_owned(),
                platforms: BTreeMap::new(),
            }
        }
        let stamp = jack_tui::build_stamp::build_stamp();
        let Some(full) = stamped_commit(&stamp) else {
            // Unbindable build: today's channel verdict stands — a `main` offer still outranks it,
            // because there is no commit to compare and guessing one would be worse than the
            // noisy answer.
            assert!(
                matches!(
                    verdict_for(&manifest("c07868e852c6", "main-c07868e852c6")),
                    ManifestCheck::Newer { .. }
                ),
                "an unbindable build must keep the channel verdict"
            );
            return;
        };

        // The issue's shape: the manifest carries a SHORT sha (12, as `main-<sha12>` holds it)
        // against the full running commit. Without the prefix rule this is the reported line.
        let short = &full[..full.len().min(12)];
        match verdict_for(&manifest(short, &format!("main-{short}"))) {
            ManifestCheck::UpToDate { offered } => {
                assert_eq!(offered, format!("main-{short}"), "the offer is echoed back");
            }
            other => {
                panic!("the same commit offered as main-{short} must be up to date: {other:?}")
            }
        }

        // The same answer when the manifest names the FULL running sha instead of a prefix.
        match verdict_for(&manifest(full, &format!("main-{short}"))) {
            ManifestCheck::UpToDate { .. } => {}
            other => panic!("the full running sha must be up to date too: {other:?}"),
        }

        // A DIFFERENT commit on the same channel is still an update.
        let different = "0000000000000000000000000000000000000000";
        match verdict_for(&manifest(different, "main-000000000000")) {
            ManifestCheck::Newer { version } => assert_eq!(version, "main-000000000000"),
            other => panic!("a different commit is still an update: {other:?}"),
        }

        // And the tag channel keeps its existing ordering, unaffected by the commit rule: the same
        // numeric version is a no-op, a raised one is an update.
        match verdict_for(&manifest(different, &format!("v{}", running_version()))) {
            ManifestCheck::UpToDate { .. } => {}
            other => panic!("the same version must stay up to date: {other:?}"),
        }
        let bumped = bump_patch(running_version());
        match verdict_for(&manifest(different, &format!("v{bumped}"))) {
            ManifestCheck::Newer { version } => assert_eq!(version, bumped),
            other => panic!("a bumped patch must stay newer: {other:?}"),
        }
    }

    /// #439: every entry point that turns a version into a path component goes through
    /// `checked_version`, which strips one optional leading `v` and then requires a single safe
    /// component: ASCII alphanumerics plus `.`, `-`, `+`, no `/`, `\`, `..`, and no leading or
    /// trailing `.`.
    #[test]
    fn version_must_be_a_single_safe_path_component() {
        for (raw, expected) in [
            ("v0.2.999", "0.2.999"),
            ("0.2.5", "0.2.5"),
            ("main-abcdef123456", "main-abcdef123456"),
            ("0.2.1-rc.1+build", "0.2.1-rc.1+build"),
        ] {
            assert_eq!(
                checked_version(raw).unwrap_or_else(|e| panic!("{raw:?} must be valid: {e}")),
                expected
            );
        }
        for bad in [
            "..",
            ".",
            "../x",
            "../escape",
            "a/b",
            "",
            "v",
            "0.2.1/../../x",
            "..foo",
            ".hidden",
            "trailing.",
            "a\\b",
        ] {
            let err = checked_version(bad).unwrap_err();
            assert!(
                matches!(err, UpdateError::InvalidVersion(_)),
                "{bad:?} must be InvalidVersion, got {err}"
            );
            assert!(
                err.to_string().contains("invalid version"),
                "the refusal must name the invalid version: {err}"
            );
        }
        // `Layout::version_dir` stays contained even if a caller skips the entry-point check.
        let (_d, layout) = layout();
        let dir = layout.version_dir("..");
        assert!(
            dir.starts_with(layout.versions()),
            "version_dir must never escape versions/: {}",
            dir.display()
        );
        assert_ne!(dir, layout.root());
    }

    /// #439: the unattended staging path validates the manifest version before touching the
    /// filesystem.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn staging_an_invalid_version_is_refused_before_any_path_use() {
        let (_d, layout) = layout();
        let manifest = |version: &str| Manifest {
            version: version.to_owned(),
            sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            platforms: BTreeMap::new(),
        };
        for bad in ["..", "../escape", "a/b"] {
            match stage_manifest(&layout, &manifest(bad)) {
                Err(UpdateError::InvalidVersion(msg)) => {
                    assert!(msg.contains(bad), "must name the bad version: {msg}");
                }
                Ok(_) => panic!("{bad:?} must be refused by stage_manifest"),
                Err(other) => panic!("{bad:?} must fail validation, got {other}"),
            }
        }
        assert!(!layout.versions().exists(), "nothing may be created");
    }

    /// #439: `migrate_flat` and the recorded rollback target both validate before path use.
    #[test]
    fn rollback_and_migration_refuse_invalid_versions() {
        let (_d, layout) = layout();
        let err = migrate_flat(&layout, "../escape").expect_err("an escaped version must refuse");
        assert!(matches!(err, UpdateError::InvalidVersion(_)), "{err}");

        layout.ensure().unwrap();
        fs::write(previous_record(&layout), "../escape\n").unwrap();
        assert_eq!(recorded_previous(&layout), None);
        fs::write(previous_record(&layout), "v0.2.5\n").unwrap();
        assert_eq!(recorded_previous(&layout).as_deref(), Some("0.2.5"));
    }

    /// #714 M4: the launch-time manifest check is throttled to one attempt per interval.
    ///
    /// A burst of scripted launches against one install pays ONE round trip rather than one each,
    /// and a blackholed mirror costs one `CHECK_BUDGET` wait per interval instead of ~10 s per
    /// launch. The clock is a parameter, so the interval is testable without sleeping.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn the_launch_check_is_throttled_to_one_attempt_per_interval() {
        let (_d, layout) = layout();
        layout.ensure().unwrap();
        let t0 = Duration::from_secs(1_000_000);

        assert!(
            claim_launch_check(&layout, t0),
            "the first launch must claim the check"
        );
        assert!(
            !claim_launch_check(&layout, t0 + Duration::from_secs(1)),
            "a launch inside the interval must be throttled"
        );
        assert!(
            !claim_launch_check(&layout, t0 + LAUNCH_CHECK_INTERVAL - Duration::from_secs(1)),
            "the last second of the interval is still inside it"
        );
        assert!(
            claim_launch_check(&layout, t0 + LAUNCH_CHECK_INTERVAL),
            "the interval expiring must re-arm the check"
        );

        // A stamp in the FUTURE means the clock stepped backwards; run the check rather than
        // wedging the feature off until the clock catches up.
        fs::write(
            launch_check_stamp(&layout),
            (t0 + Duration::from_secs(100_000)).as_secs().to_string(),
        )
        .unwrap();
        assert!(
            claim_launch_check(&layout, t0),
            "a backwards clock must not wedge the check off"
        );

        // A missing stamp (fresh or cleaned install) reads as "never checked".
        let _ = fs::remove_file(launch_check_stamp(&layout));
        assert!(claim_launch_check(&layout, t0), "no stamp means check now");
    }

    /// The next patch above a derived version, for the comparison test above.
    fn bump_patch(version: &str) -> String {
        let mut parts: Vec<u64> = version
            .split('.')
            .map(|p| p.parse().expect("derived version fields are numeric"))
            .collect();
        assert_eq!(parts.len(), 3, "running version is MAJOR.MINOR.PATCH");
        *parts.last_mut().unwrap() += 1;
        format!("{}.{}.{}", parts[0], parts[1], parts[2])
    }
}
