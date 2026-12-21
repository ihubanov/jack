//! The plugin-format interop **store and installer** (#159/#160, operator ruling 2026-11-13).
//!
//! Spec: `docs/spec/plugins/plugin-format-interop.md` (§6 composition, §7 writes and confinement)
//! and the two merged contracts it composes with — `marketplace-source.md` (#159, the source and
//! catalog half) and `plugin-install-lockfile.md` (#160, the verbs and the lockfile half).
//!
//! **This module writes, and only inside the config home.** Every path it creates is
//! `<config-home>/plugins/…`; the source a plugin is fetched from is read-only under every verb,
//! which is a fact the confinement gate asserts by hashing a source tree across install/update/
//! uninstall (spec §7). There is no code path here that writes to a source, a cwd, or a temp path
//! outside the config home.
//!
//! **Two records, Jack's own names** (#159 §2.1, #160 §2): `marketplaces.json` (subscribed sources)
//! and `installed.json` (resolved installs + pins). They are separate files with separate owners, and
//! this module is the only writer of either.
//!
//! **Install does not enable.** A payload may carry `hooks/` that run commands and a `.mcp.json` that
//! names a command line to spawn. `install` copies bytes and records a pin; it executes and registers
//! nothing (spec §7). That is what makes installing a third-party plugin safe to do before deciding
//! to trust it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::plugin_interop::{self, EntrySource};

/// `<config-home>/plugins` — the only tree this module writes.
fn plugins_dir(home: &Path) -> PathBuf {
    home.join("plugins")
}

/// `<config-home>/plugins/marketplaces.json` (#159 §2.1).
fn marketplaces_path(home: &Path) -> PathBuf {
    plugins_dir(home).join("marketplaces.json")
}

/// `<config-home>/plugins/installed.json` (#160 §2).
fn installed_path(home: &Path) -> PathBuf {
    plugins_dir(home).join("installed.json")
}

/// The plugin roots the lockfile resolves to (#160 §2, #741), for a session to load.
///
/// `--plugin-dir` is the session-scoped, record-free input (`plugin-load-path.md` §2.4); this is the
/// other half: an install is only useful if a session can load it, so the pins are appended as
/// roots. A pin whose directory is gone is skipped rather than failing the launch — the load path
/// treats an unreadable root as contributing nothing (§3.3), and a stale pin must not break every
/// later session.
///
/// **Only an ENABLED pin is a root** (#741). Install is inert by contract (spec §7): the payload is
/// bytes on disk until `plugin enable` says so. Handing an un-enabled pin to a session would spawn
/// its `.mcp.json` commands and fire its hooks, which is exactly the consent §7 withholds.
pub fn installed_roots(store: &Store) -> Vec<PathBuf> {
    let Ok(installed) = store.installed() else {
        return Vec::new();
    };
    installed
        .values()
        .filter(|entry| entry.enabled)
        .filter_map(|entry| pin_root(store, entry))
        .filter(|root| root.is_dir())
        .collect()
}

/// The plugin root one pin names, or `None` when it escapes `<config-home>/plugins` (#382 review).
///
/// `install_path` is read out of `installed.json`, and the PROJECT store is a file the repository
/// ships (`<cwd>/.jack/plugins/installed.json`), so the value is attacker-controlled. `Path::join`
/// REPLACES the base when the argument is absolute, and a `..` component climbs out — either way
/// the root lands outside the session cwd, where #382's containment premise ("repository-controlled
/// ⇒ inside the cwd") no longer holds and the server would be spawned untrusted. The parse refuses
/// both spellings (`installed`), and this re-checks containment on the resolved path so a symlink
/// planted inside the store cannot escape either.
pub(crate) fn pin_root(store: &Store, entry: &InstalledPlugin) -> Option<PathBuf> {
    let base = plugins_dir(&store.home);
    let lexical_base = crate::update::normalize_lexically(&base);
    let candidate = base.join(&entry.install_path);
    let lexical = crate::update::normalize_lexically(&candidate);
    if !lexical.starts_with(&lexical_base) {
        return None;
    }
    let canonical_base = std::fs::canonicalize(&base).unwrap_or(lexical_base);
    let canonical = std::fs::canonicalize(&candidate).unwrap_or(lexical);
    if !canonical.starts_with(&canonical_base) {
        return None;
    }
    Some(candidate)
}

/// `<config-home>/plugins/cache` — resolved payloads (#160 §3 step 6).
fn cache_root(home: &Path) -> PathBuf {
    plugins_dir(home).join("cache")
}

/// One subscribed source, as `marketplaces.json` records it (#159 §2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRecord {
    /// The operator-facing handle `@<source-id>` matches.
    pub id: String,
    /// The fetch kind. Only `dir` and `https` are accepted (#159 §2.2).
    pub kind: String,
    /// A local directory or an `https://` catalog URL.
    pub location: String,
    /// The catalog as of the last add/update, `(name, version)` in declaration order.
    ///
    /// This is what makes `marketplace update` able to report what *changed* (#159 §2.5). A `dir`
    /// source is read live, so the snapshot is a record of the last observation, not a cache of the
    /// payload — nothing is served from it.
    pub snapshot: Vec<(String, Option<String>)>,
}

/// One resolved install, as `installed.json` records it (#160 §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    /// The plugin's name — the `<plugin>` half of `<plugin>:<name>`.
    pub name: String,
    /// The source it came from, so a key is never ambiguous.
    pub source: String,
    /// The version the pin holds.
    pub version: String,
    /// `sha256:<hex>` over the payload as installed.
    pub digest: String,
    /// Relative to `<config-home>/plugins/` — never absolute (#160 §2), so the record survives a
    /// moved config home.
    pub install_path: String,
    /// When it was pinned, rendered by [`plugin_interop::iso_utc`].
    pub installed_at: String,
    /// Whether the operator has ENABLED the plugin (#741; spec §7/§8 — install is inert).
    ///
    /// An install records `false`: the bytes are copied and pinned and nothing from the payload
    /// runs. `plugin enable` is the explicit consent that flips this, and it is the only thing that
    /// puts the plugin's root in front of a session. A pin written **before** this field existed
    /// reads as `true` — those pins came from a build whose only load rule was "every pin is a
    /// root", so reading them as disabled would silently un-load a plugin that already worked.
    pub enabled: bool,
}

/// Resolve an argument to exactly one lockfile key (#160 §2), or refuse naming the candidates.
///
/// Shared by every verb that addresses an existing pin (`uninstall`, `update`, `enable`, `disable`):
/// one resolver means a name that resolves for one verb cannot resolve differently for another, and
/// an ambiguous name refuses the same way in all four.
fn resolve_key(
    installed: &BTreeMap<String, InstalledPlugin>,
    request: &Request,
) -> Result<String, String> {
    if let Some(source) = &request.source {
        return Ok(format!("{}@{source}", request.name));
    }
    let matches: Vec<&String> = installed
        .keys()
        .filter(|key| key.starts_with(&format!("{}@", request.name)))
        .collect();
    match matches.len() {
        0 => {
            let present: Vec<&String> = installed.keys().collect();
            Err(format!(
                "`{}` is not installed{}",
                request.name,
                if present.is_empty() {
                    " — `jack plugin list` shows everything that is".to_string()
                } else {
                    format!(
                        " (installed: {})",
                        present
                            .iter()
                            .map(|k| k.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            ))
        }
        1 => Ok(matches[0].clone()),
        _ => Err(format!(
            "`{}` is installed from more than one source; name one: {}",
            request.name,
            matches
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The lockfile key: `<name>@<source-id>` (#160 §2).
///
/// One spelling, used by every writer and every lookup: a second inline `format!` is how a pin
/// becomes written under one key and searched under another.
fn lockfile_key(name: &str, source: &str) -> String {
    format!("{name}@{source}")
}

/// The interop store over one config home.
#[derive(Debug, Clone)]
pub struct Store {
    home: PathBuf,
}

impl Store {
    /// The config home this store is rooted at. `pub(crate)` so a caller in another module can
    /// report WHERE a pin landed (#329: takeover says which scope it is installing into) without
    /// re-deriving the directory and risking a different answer than the store's own.
    #[must_use]
    pub(crate) fn home(&self) -> &Path {
        &self.home
    }

    /// Open the store for `home`. Nothing is created until a verb writes.
    #[must_use]
    pub fn at(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
        }
    }

    /// The config home this store reads and writes — test scaffolding only (#282).
    ///
    /// Gated because nothing outside a test uses it: the scope test asserts each scope resolves to
    /// its own directory, which it cannot do through a private field. Ungated it is dead code to a
    /// non-test build, which is what clippy sees.
    #[cfg(test)]
    #[must_use]
    pub fn path(&self) -> PathBuf {
        plugins_dir(&self.home)
    }

    /// The subscribed sources, in the order `marketplaces.json` records them.
    ///
    /// A missing file is an **empty** subscription set (nothing has been added yet), not an error.
    /// A file that exists and cannot be parsed IS an error naming the path: swallowing it would
    /// silently report "nothing subscribed" for a corrupt record, the failure mode
    /// `trust.rs` documents (#342).
    pub fn sources(&self) -> Result<Vec<SourceRecord>, String> {
        let path = marketplaces_path(&self.home);
        let Some(doc) = read_json(&path)? else {
            return Ok(Vec::new());
        };
        let records = doc
            .get("sources")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("{} declares no `sources` array", path.display()))?;
        let mut out = Vec::with_capacity(records.len());
        for record in records {
            let field = |key: &str| {
                record
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let (Some(id), Some(kind), Some(location)) =
                (field("id"), field("kind"), field("location"))
            else {
                return Err(format!(
                    "{} has a source record without `id`/`kind`/`location`",
                    path.display()
                ));
            };
            let snapshot = record
                .get("plugins")
                .and_then(serde_json::Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let name = entry.get("name")?.as_str()?.to_string();
                            let version = entry
                                .get("version")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string);
                            Some((name, version))
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.push(SourceRecord {
                id,
                kind,
                location,
                snapshot,
            });
        }
        Ok(out)
    }

    /// The resolved installs, keyed `<name>@<source-id>`.
    pub fn installed(&self) -> Result<BTreeMap<String, InstalledPlugin>, String> {
        let path = installed_path(&self.home);
        let Some(doc) = read_json(&path)? else {
            return Ok(BTreeMap::new());
        };
        let entries = doc
            .get("plugins")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| format!("{} declares no `plugins` object", path.display()))?;
        let mut out = BTreeMap::new();
        for (key, entry) in entries {
            let field = |name: &str| {
                entry
                    .get(name)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let (Some(name), Some(source), Some(version), Some(digest), Some(install_path)) = (
                field("name"),
                field("source"),
                field("version"),
                field("digest"),
                field("install_path"),
            ) else {
                return Err(format!(
                    "{} entry `{key}` is missing a required field",
                    path.display()
                ));
            };
            // #382 review: `install_path` must stay INSIDE `<config-home>/plugins`. It is read
            // from a file the repository can supply (the project store), and `Path::join` replaces
            // the base when the argument is absolute while `..` climbs out — either spelling would
            // put the plugin root outside the cwd, where the #382 trust gate reads it as not
            // repository-controlled and spawns the repo's MCP server untrusted.
            let is_escape = install_path.is_empty() || install_path.contains('\0') || {
                let path = Path::new(&install_path);
                path.is_absolute()
                    || path.components().any(|component| {
                        matches!(
                            component,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )
                    })
            };
            if is_escape {
                return Err(format!(
                    "{} entry `{key}` has an install_path outside the plugin store: `{install_path}`",
                    path.display()
                ));
            }
            out.insert(
                key.clone(),
                InstalledPlugin {
                    name,
                    source,
                    version,
                    digest,
                    install_path,
                    installed_at: field("installed_at").unwrap_or_default(),
                    // Absent means a pin from before #741, when every pin was a root: keep it
                    // loading rather than silently disabling a plugin the operator was using.
                    enabled: entry
                        .get("enabled")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true),
                },
            );
        }
        Ok(out)
    }

    fn write_sources(&self, sources: &[SourceRecord]) -> Result<(), String> {
        let records: Vec<serde_json::Value> = sources
            .iter()
            .map(|source| {
                let plugins: Vec<serde_json::Value> = source
                    .snapshot
                    .iter()
                    .map(|(name, version)| {
                        let mut entry = serde_json::Map::new();
                        entry.insert("name".to_string(), serde_json::json!(name));
                        if let Some(version) = version {
                            entry.insert("version".to_string(), serde_json::json!(version));
                        }
                        serde_json::Value::Object(entry)
                    })
                    .collect();
                serde_json::json!({
                    "id": source.id,
                    "kind": source.kind,
                    "location": source.location,
                    "plugins": plugins,
                })
            })
            .collect();
        let doc = serde_json::json!({ "schema": 1, "sources": records });
        write_json(&marketplaces_path(&self.home), &doc)
    }

    fn write_installed(&self, installed: &BTreeMap<String, InstalledPlugin>) -> Result<(), String> {
        let mut entries = serde_json::Map::new();
        for (key, entry) in installed {
            entries.insert(
                key.clone(),
                serde_json::json!({
                    "name": entry.name,
                    "source": entry.source,
                    "version": entry.version,
                    "digest": entry.digest,
                    "install_path": entry.install_path,
                    "installed_at": entry.installed_at,
                    "enabled": entry.enabled,
                }),
            );
        }
        let doc = serde_json::json!({ "schema": 1, "plugins": entries });
        write_json(&installed_path(&self.home), &doc)
    }
}

/// Read a JSON document, or `None` when the file does not exist. A present-but-unreadable or
/// present-but-invalid file is an error naming the path.
fn read_json(path: &Path) -> Result<Option<serde_json::Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(body) => serde_json::from_str(&body)
            .map(Some)
            .map_err(|err| format!("{} is not valid JSON: {err}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("cannot read {}: {err}", path.display())),
    }
}

/// Publish a JSON document atomically, creating the parent tree first (#160 §2: keys sorted by the
/// caller's `BTreeMap`, two-space indent, trailing newline).
fn write_json(path: &Path, doc: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        // #578: the parent chain is born owner-only; the file itself is 0600 via write_atomically.
        jack_config::create_private_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(doc)
        .map_err(|err| format!("cannot encode {}: {err}", path.display()))?;
    crate::trust::write_atomically(path, body.as_bytes())
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// A plugin argument, `name` or `name@source-id` (#159 §2.4).
struct Request {
    name: String,
    source: Option<String>,
}

fn parse_request(raw: &str) -> Result<Request, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("no plugin named".to_string());
    }
    match raw.split_once('@') {
        Some((name, source)) if name.is_empty() || source.is_empty() => Err(format!(
            "`{raw}` is not a plugin reference: expected `<name>` or `<name>@<source-id>`"
        )),
        Some((name, source)) => Ok(Request {
            name: name.to_string(),
            source: Some(source.to_string()),
        }),
        None => Ok(Request {
            name: raw.to_string(),
            source: None,
        }),
    }
}

/// Where a resolved catalog entry's payload lives, and the commit to pin it to when the source is
/// object-shaped (#159 §4.2).
struct Resolved {
    root: PathBuf,
    pinned_commit: Option<String>,
}

/// Resolve `entry.source` against the catalog's own directory — never the cwd, never the config home
/// (#159 §2.2), so a catalog is relocatable and internally consistent.
fn resolve_entry_root(
    entry: &plugin_interop::InteropEntry,
    catalog_dir: &Path,
) -> Result<Resolved, String> {
    match &entry.source {
        EntrySource::Relative(path) => Ok(Resolved {
            root: catalog_dir.join(path),
            pinned_commit: None,
        }),
        // Declared non-coverage (spec §11): fetching another git repo's subdirectory is a network
        // operation this module does not perform. Refused by name rather than silently attempted,
        // so the operator learns why instead of watching a wrong path fail.
        EntrySource::Subdir { url, path, .. } => Err(format!(
            "`{}` is published from the git source `{url}` (subdirectory `{path}`), and fetching a \
             remote git subdirectory is not implemented — clone the source and subscribe its \
             directory instead",
            entry.name
        )),
    }
}

/// Pick the catalog entries matching `request` across the subscribed sources (#160 §3 step 2).
///
/// Qualified → exactly the named source. Unqualified → every subscribed source, and the result must
/// be **exactly one**: zero matches refuse naming what *is* subscribed; two or more refuse naming
/// the candidates and the qualified form. Never a silent pick (#159 §2.4).
fn select_source<'a>(
    request: &Request,
    sources: &'a [SourceRecord],
) -> Result<&'a SourceRecord, String> {
    if let Some(wanted) = &request.source {
        return sources
            .iter()
            .find(|source| &source.id == wanted)
            .ok_or_else(|| {
                let subscribed: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
                format!(
                    "no source `{wanted}` is subscribed{}",
                    if subscribed.is_empty() {
                        " — add one with `jack plugin marketplace add <location>`".to_string()
                    } else {
                        format!(" (subscribed: {})", subscribed.join(", "))
                    }
                )
            });
    }
    let matching: Vec<&SourceRecord> = sources
        .iter()
        .filter(|source| {
            catalog_of(source)
                .ok()
                .and_then(|catalog| {
                    catalog
                        .plugins
                        .iter()
                        .find(|entry| entry.name == request.name)
                        .cloned()
                })
                .is_some()
        })
        .collect();
    match matching.len() {
        0 => {
            let subscribed: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
            Err(format!(
                "no subscribed source publishes `{}`{}",
                request.name,
                if subscribed.is_empty() {
                    " — nothing is subscribed yet; add one with \
                     `jack plugin marketplace add <location>`"
                        .to_string()
                } else {
                    format!(" (subscribed: {})", subscribed.join(", "))
                }
            ))
        }
        1 => Ok(matching[0]),
        _ => Err(format!(
            "`{}` is published by more than one source; name one: {}",
            request.name,
            matching
                .iter()
                .map(|s| lockfile_key(&request.name, &s.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Read one source's catalog. A `dir` source reads the manifest directory's catalog file;
/// `https` is refused by name (declared non-coverage, spec §11).
fn catalog_of(source: &SourceRecord) -> Result<plugin_interop::InteropCatalog, String> {
    match source.kind.as_str() {
        "dir" => plugin_interop::read_catalog(Path::new(&source.location)),
        "https" => Err(format!(
            "source `{}` is an `https` catalog, and remote fetch is not implemented — subscribe a \
             local directory instead",
            source.id
        )),
        other => Err(format!(
            "source `{}` has kind `{other}`; only `dir` and `https` are accepted",
            source.id
        )),
    }
}

/// Find the entry for `name` in `catalog`, or refuse naming what the source does publish.
fn find_entry(
    catalog: &plugin_interop::InteropCatalog,
    source: &SourceRecord,
    name: &str,
) -> Result<plugin_interop::InteropEntry, String> {
    catalog
        .plugins
        .iter()
        .find(|entry| entry.name == name)
        .cloned()
        .ok_or_else(|| {
            let published: Vec<&str> = catalog.plugins.iter().map(|e| e.name.as_str()).collect();
            format!(
                "source `{}` does not publish `{name}` (it publishes: {})",
                source.id,
                published.join(", ")
            )
        })
}

/// Every regular file under `root`, as `(relative path, absolute path)`, in a **deterministic**
/// order (sorted by relative path). Both the digest and the copy walk this list, so the two can
/// never disagree about what "the payload" is.
fn payload_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| format!("cannot stat {}: {err}", path.display()))?;
            if file_type.is_dir() {
                walk(base, &path, out)?;
            } else if file_type.is_file() {
                let relative = path
                    .strip_prefix(base)
                    .map_err(|_| format!("{} is not under {}", path.display(), base.display()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((relative, path));
            }
            // Anything else (a symlink, a socket) is skipped rather than followed: a payload is
            // data, and following a link out of the tree is how an install escapes its source.
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// `sha256:<hex>` over the payload as installed (spec §2.1, #160 §2).
///
/// The tree digest is defined, because "the payload" must be one value: for each file in sorted
/// relative-path order, the relative path, a NUL, the file's bytes and a NUL are fed to the hash. The
/// separators are what stop `ab`+`c` colliding with `a`+`bc`.
fn payload_digest(root: &Path) -> Result<String, String> {
    let mut buffer = Vec::new();
    for (relative, path) in payload_files(root)? {
        buffer.extend_from_slice(relative.as_bytes());
        buffer.push(0);
        let bytes =
            std::fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        buffer.extend_from_slice(&bytes);
        buffer.push(0);
    }
    Ok(plugin_interop::sha256_digest(&buffer))
}

/// Copy the payload to `target`, preserving the relative layout. Writes only under the config home.
fn copy_payload(root: &Path, target: &Path) -> Result<(), String> {
    for (relative, path) in payload_files(root)? {
        let destination = target.join(&relative);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
        std::fs::copy(&path, &destination).map_err(|err| {
            format!(
                "cannot copy {} to {}: {err}",
                path.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

/// Everything needed to pin one resolved plugin, computed before a single byte is written (#160 §3
/// steps 4–5: verify first, then write, then pin).
struct Prepared {
    source: String,
    version: String,
    digest: String,
    root: PathBuf,
}

/// Resolve and verify one install without writing anything.
fn prepare(request: &Request, sources: &[SourceRecord]) -> Result<Prepared, String> {
    let source = select_source(request, sources)?;
    let catalog = catalog_of(source)?;
    let entry = find_entry(&catalog, source, &request.name)?;
    let catalog_dir = Path::new(&source.location);
    let resolved = resolve_entry_root(&entry, catalog_dir)?;

    // #160 §3 step 5: the payload must be a plugin root, and its manifest `name` must equal the
    // selected name — never renamed to reconcile, because dispatch namespaces by that name.
    let manifest = plugin_interop::read_manifest(&resolved.root).map_err(|err| {
        format!(
            "`{}` does not resolve to a plugin root: {err}",
            request.name
        )
    })?;
    if manifest.name != request.name {
        return Err(format!(
            "`{}` resolves to a root whose manifest declares `{}` — refusing rather than renaming",
            request.name, manifest.name
        ));
    }

    let version = plugin_interop::resolve_version(
        &request.name,
        entry.version.as_deref(),
        manifest.version.as_deref(),
        resolved.pinned_commit.as_deref(),
    )
    .map_err(|err| err.to_string())?;
    let digest = payload_digest(&resolved.root)?;
    Ok(Prepared {
        source: source.id.clone(),
        version,
        digest,
        root: resolved.root,
    })
}

/// `<config-home>/plugins/cache/<source-id>/<name>/<version>`, relative to `<config-home>/plugins`
/// for the lockfile and absolute for the filesystem (#160 §2, §3 step 6).
fn cache_relative(source: &str, name: &str, version: &str) -> String {
    format!("cache/{source}/{name}/{version}")
}

fn now_stamp() -> String {
    plugin_interop::iso_utc(std::time::SystemTime::now())
}

/// `plugin install <dir>` — install one plugin from a local directory (#741).
///
/// The operator's own complaint was that the only working path was the repeatable `--plugin-dir`
/// launch flag, so nothing persisted across sessions. A directory install records the same pin the
/// marketplace path does, and [`installed_roots`] turns that pin into a session root — so the plugin
/// loads on every later session with no flag at all.
///
/// The `source` half of the lockfile key is the literal `local`, which is not a subscribed
/// marketplace id and cannot collide with one unless an operator names a source `local`; a collision
/// would surface as "already installed", never as a silent overwrite.
fn install_from_dir(store: &Store, dir: &Path) -> Result<String, String> {
    let manifest = plugin_interop::read_manifest(dir)
        .map_err(|err| format!("{} is not a plugin root: {err}", dir.display()))?;
    let name = manifest.name;
    // A local directory has no catalog to carry a version and no commit to pin to, so the manifest
    // is the only rung left. `local` is the honest last resort: it names where the payload came
    // from rather than inventing a semver the source never declared.
    let version =
        match plugin_interop::resolve_version(&name, None, manifest.version.as_deref(), None) {
            Ok(version) => version,
            Err(_) => "local".to_string(),
        };
    let source = "local".to_string();
    let digest = payload_digest(dir)?;

    let key = lockfile_key(&name, &source);
    let mut installed = store.installed()?;
    if installed.contains_key(&key) {
        return Err(format!(
            "`{key}` is already installed; use `jack plugin update {key}` to move its pin"
        ));
    }

    let relative = cache_relative(&source, &name, &version);
    let target = plugins_dir(&store.home).join(&relative);
    // #736: a root already holding a DIFFERENT plugin is refused, never merged. A leftover of the
    // SAME name is the ordinary reinstall and is replaced.
    refuse_foreign_root(&target, &name)?;
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|err| format!("cannot clear {}: {err}", target.display()))?;
    }
    copy_payload(dir, &target)?;

    installed.insert(
        key.clone(),
        InstalledPlugin {
            name: name.clone(),
            source: source.clone(),
            version: version.clone(),
            digest: digest.clone(),
            install_path: relative,
            installed_at: now_stamp(),
            // #741 / spec §7: install is inert. Nothing from the payload runs until `plugin enable`.
            enabled: false,
        },
    );
    store.write_installed(&installed)?;
    Ok(format!(
        "installed {key} {version} ({} files, {digest}) from {}",
        payload_files(&target).map(|files| files.len()).unwrap_or(0),
        dir.display()
    ))
}

/// `plugin install <dir|name>[@<source-id>]` plus the compatibility report (#741, requirement 3).
///
/// The report is built from the payload the install just **landed in the cache**, not from the
/// source: those are the bytes a session will actually read, so a report built anywhere else could
/// describe a tree that no longer exists. It is appended to the install message, which keeps the
/// install a single atomic-looking output: one verb, one thing the operator has to read.
///
/// A report failure is never allowed to fail the install — the bytes and the pin are already
/// committed by the time it runs, and reporting is advisory (§7's "parsed, not fired"). Losing a
/// warning is strictly better than telling the operator their successful install failed.
pub fn install_with_report(store: &Store, raw: &str) -> Result<String, String> {
    let message = install(store, raw)?;
    // Resolve the root this install just wrote, preferring the directory form (where the argument
    // IS the root) and falling back to the manifest name for a marketplace install.
    let root = {
        let as_path = Path::new(raw);
        if as_path.is_dir() {
            Some(as_path.to_path_buf())
        } else {
            parse_request(raw).ok().and_then(|request| {
                store.installed().ok().and_then(|installed| {
                    resolve_key(&installed, &request)
                        .ok()
                        .and_then(|key| installed.get(&key).cloned())
                        .map(|entry| plugins_dir(&store.home).join(&entry.install_path))
                })
            })
        }
    };
    let Some(root) = root.filter(|root| root.is_dir()) else {
        return Ok(message);
    };
    let report = crate::plugin_report::report(&root);
    let mut out = message;
    out.push('\n');
    out.push_str(&format!("{} compatibility:\n", report.plugin));
    out.push_str(&report.render());
    // Spec §7/§8: an install is inert, so the one thing the operator must know is how to change that.
    out.push_str(&format!(
        "\ninstalled but NOT enabled — run `jack plugin enable {}` to load it in a session",
        report.plugin
    ));
    Ok(out)
}

/// `plugin install <name>[@<source-id>]` (#160 §3).
///
/// Writes the payload, then the pin. That order is the contract: a crash between the two leaves an
/// unreferenced cache directory, which is inert; the reverse would leave a pin pointing at bytes that
/// do not exist.
///
/// #741: an argument that names an existing directory is a LOCAL install ([`install_from_dir`]),
/// which is what makes `jack plugin install ./some-plugin` work and what `takeover plugins` drives.
/// The check is on the filesystem rather than on a flag so the two spellings cannot disagree.
pub fn install(store: &Store, raw: &str) -> Result<String, String> {
    let as_path = Path::new(raw);
    if as_path.is_dir() {
        return install_from_dir(store, as_path);
    }
    let request = parse_request(raw)?;
    let sources = store.sources()?;
    let prepared = prepare(&request, &sources)?;

    // Step 1, checked before selection in the spec's order but reported after resolution so the
    // message can name the version already pinned.
    let key = lockfile_key(&request.name, &prepared.source);
    let mut installed = store.installed()?;
    if installed.contains_key(&key) {
        return Err(format!(
            "`{key}` is already installed; use `jack plugin update {key}` to move its pin"
        ));
    }

    let relative = cache_relative(&prepared.source, &request.name, &prepared.version);
    let target = plugins_dir(&store.home).join(&relative);
    // #736: a root already holding a DIFFERENT plugin is refused, never merged.
    refuse_foreign_root(&target, &request.name)?;
    // A leftover directory is replaced, not merged: a merge would mix two payloads into one tree and
    // the recorded digest would describe neither.
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|err| format!("cannot clear {}: {err}", target.display()))?;
    }
    copy_payload(&prepared.root, &target)?;

    installed.insert(
        key.clone(),
        InstalledPlugin {
            name: request.name.clone(),
            source: prepared.source.clone(),
            version: prepared.version.clone(),
            digest: prepared.digest.clone(),
            install_path: relative,
            installed_at: now_stamp(),
            // #741 / spec §7: install is inert. Nothing from the payload runs until `plugin enable`.
            enabled: false,
        },
    );
    store.write_installed(&installed)?;
    Ok(format!(
        "installed {}@{} {} ({} files, {})",
        request.name,
        prepared.source,
        prepared.version,
        payload_files(&target).map(|files| files.len()).unwrap_or(0),
        prepared.digest
    ))
}

/// `plugin uninstall <name>[@<source-id>]` (#160 §5) — the "remove" of the ruling, at this level.
///
/// Removes every cached version of the plugin, then the pin. The cache goes first: dropping the pin
/// first would leave orphaned bytes with no record of what they were.
pub fn uninstall(store: &Store, raw: &str) -> Result<String, String> {
    let request = parse_request(raw)?;
    let mut installed = store.installed()?;
    let key = resolve_key(&installed, &request)?;
    let entry = installed
        .get(&key)
        .ok_or_else(|| format!("`{key}` is not installed"))?
        .clone();

    // lockfile spec §5: deleting the files of a plugin whose hooks are still enabled would leave an
    // enabled entry pointing at vanished bytes. Refusing converts that latent failure into a clear
    // instruction. Before #741 there was no enable state to gate on; now there is.
    if entry.enabled {
        return Err(format!(
            "`{key}` is enabled; run `jack plugin disable {}` first — deleting the files of a \
             plugin whose hooks still fire would leave an enabled entry pointing at nothing",
            entry.name
        ));
    }

    // #160 §5: all versions of that plugin, not only the pinned one.
    let plugin_dir = cache_root(&store.home)
        .join(&entry.source)
        .join(&entry.name);
    if plugin_dir.exists() {
        std::fs::remove_dir_all(&plugin_dir)
            .map_err(|err| format!("cannot remove {}: {err}", plugin_dir.display()))?;
    }
    // Only if now empty — a directory that contains nothing is noise. Never `cache/` itself, and
    // never `marketplaces.json`: uninstalling the last plugin must not silently unsubscribe.
    let source_dir = cache_root(&store.home).join(&entry.source);
    if source_dir.is_dir()
        && std::fs::read_dir(&source_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false)
    {
        let _ = std::fs::remove_dir(&source_dir);
    }

    installed.remove(&key);
    store.write_installed(&installed)?;
    Ok(format!("uninstalled {key} ({})", entry.version))
}

/// `plugin update <name>[@<source-id>]` (#160 §4).
///
/// Only an explicit call moves a pin — a catalog's `autoUpdate` is ignored (spec §6). The pin moves
/// forwards only; a source that now offers an older version, or the same version with different
/// bytes, is refused rather than silently accepted.
pub fn update(store: &Store, raw: &str) -> Result<String, String> {
    let request = parse_request(raw)?;
    let sources = store.sources()?;
    let mut installed = store.installed()?;
    let key = resolve_key(&installed, &request)?;
    let current = installed
        .get(&key)
        .ok_or_else(|| format!("`{key}` is not installed"))?
        .clone();
    let prepared = prepare(&request, &sources)?;

    if prepared.version == current.version && prepared.digest == current.digest {
        return Ok(format!("{key} is up to date ({})", current.version));
    }
    if prepared.version == current.version {
        return Err(format!(
            "`{key}` still declares {} but its payload changed (pinned {}, now {}) — refusing; the \
             source must bump its version to publish different bytes",
            current.version, current.digest, prepared.digest
        ));
    }
    if version_older(&prepared.version, &current.version) {
        return Err(format!(
            "`{key}` is pinned to {} and the source now offers {}; a pin never moves backwards",
            current.version, prepared.version
        ));
    }

    let relative = cache_relative(&prepared.source, &request.name, &prepared.version);
    let target = plugins_dir(&store.home).join(&relative);
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|err| format!("cannot clear {}: {err}", target.display()))?;
    }
    copy_payload(&prepared.root, &target)?;

    let updated = InstalledPlugin {
        name: request.name.clone(),
        source: prepared.source.clone(),
        version: prepared.version.clone(),
        digest: prepared.digest.clone(),
        install_path: relative,
        installed_at: now_stamp(),
        // Moving a pin is not a consent decision: an update must never silently enable a plugin
        // the operator disabled, nor silently disable one they enabled.
        enabled: current.enabled,
    };
    installed.insert(key.clone(), updated);
    store.write_installed(&installed)?;
    Ok(format!(
        "updated {key}: {} -> {}",
        current.version, prepared.version
    ))
}

/// Is `candidate` an older version than `pinned`? Dotted numeric components compared in order; a
/// non-numeric component falls back to string order so a `-rc` suffix never compares as "newer".
fn version_older(candidate: &str, pinned: &str) -> bool {
    let split = |v: &str| -> Vec<String> { v.split('.').map(str::to_string).collect() };
    let (a, b) = (split(candidate), split(pinned));
    for i in 0..a.len().max(b.len()) {
        let left = a.get(i).map(String::as_str).unwrap_or("0");
        let right = b.get(i).map(String::as_str).unwrap_or("0");
        match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(l), Ok(r)) if l != r => return l < r,
            (Ok(_), Ok(_)) => {}
            _ => {
                if left != right {
                    return left < right;
                }
            }
        }
    }
    false
}

/// `plugin marketplace add <location> [<id>]` (#159 §2.1).
pub fn marketplace_add(store: &Store, location: &str, id: Option<&str>) -> Result<String, String> {
    let location = location.trim();
    if location.is_empty() {
        return Err("no marketplace location given".to_string());
    }
    // Only a local directory is accepted here; an `https` catalog needs the fetch this module does
    // not perform, and is refused by name rather than subscribed and then failing on first read.
    if let Some(scheme) = location.split_once("://").map(|(scheme, _)| scheme) {
        return Err(format!(
            "a `{scheme}://` marketplace source needs a fetch, which is not implemented — subscribe \
             a local checkout instead"
        ));
    }
    let root = Path::new(location);
    let catalog = plugin_interop::read_catalog(root)
        .map_err(|err| format!("`{location}` is not a marketplace: {err}"))?;

    // A source must not be under the config home: that would be a self-referential install (#159
    // §2.2).
    if let (Ok(source_abs), Ok(home_abs)) = (
        std::fs::canonicalize(root),
        std::fs::canonicalize(&store.home),
    ) {
        if source_abs.starts_with(&home_abs) {
            return Err(format!(
                "`{location}` is inside the config home; a marketplace source must live outside it"
            ));
        }
    }

    let id = id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| catalog.name.clone());
    let mut sources = store.sources()?;
    // Adding an existing id is REFUSED, never last-wins (#159 §2.1).
    if sources.iter().any(|source| source.id == id) {
        return Err(format!(
            "source `{id}` is already subscribed; use `jack plugin marketplace update {id}` to \
             re-read it"
        ));
    }
    sources.push(SourceRecord {
        id: id.clone(),
        kind: "dir".to_string(),
        location: location.to_string(),
        snapshot: catalog
            .plugins
            .iter()
            .map(|entry| (entry.name.clone(), entry.version.clone()))
            .collect(),
    });
    store.write_sources(&sources)?;
    Ok(format!(
        "subscribed `{id}` at {location} ({} plugins: {})",
        catalog.plugins.len(),
        catalog
            .plugins
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// `plugin marketplace list` (#159) — the subscribed sources, with their catalog size when readable.
pub fn marketplace_list(store: &Store) -> Result<String, String> {
    let sources = store.sources()?;
    if sources.is_empty() {
        return Ok("no sources subscribed".to_string());
    }
    let mut lines = Vec::with_capacity(sources.len());
    for source in &sources {
        let detail = match catalog_of(source) {
            Ok(catalog) => format!("{} plugins", catalog.plugins.len()),
            Err(err) => format!("unreadable: {err}"),
        };
        lines.push(format!(
            "{}  {}  {}  ({detail})",
            source.id, source.kind, source.location
        ));
    }
    Ok(lines.join("\n"))
}

/// `plugin marketplace update [<id>]` (#159 §2.5).
///
/// Re-reads each catalog, **replaces the record's snapshot**, and reports what changed — added,
/// removed, version-changed — **without touching any install**. Changing an install is `plugin
/// update` (#160 §4); this verb only moves the store's picture of what the source publishes.
///
/// A `dir` source is read live, so this is genuinely a re-read rather than a refresh of a cache.
/// With no `<id>` every subscribed source is re-read; a failure on one is reported and the rest still
/// proceed, because one unreadable source must not block the others.
pub fn marketplace_update(store: &Store, id: Option<&str>) -> Result<String, String> {
    let mut sources = store.sources()?;
    if sources.is_empty() {
        return Err(
            "no sources subscribed — add one with `jack plugin marketplace add <dir>`".to_string(),
        );
    }
    let targets: Vec<usize> = match id {
        Some(id) => vec![sources
            .iter()
            .position(|source| source.id == id)
            .ok_or_else(|| {
                let subscribed: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
                format!(
                    "source `{id}` is not subscribed (subscribed: {})",
                    subscribed.join(", ")
                )
            })?],
        None => (0..sources.len()).collect(),
    };

    let mut lines = Vec::with_capacity(targets.len());
    for index in targets {
        let source = &sources[index];
        let catalog = match catalog_of(source) {
            Ok(catalog) => catalog,
            Err(err) => {
                lines.push(format!("{}  unreadable: {err}", source.id));
                continue;
            }
        };
        let fresh: Vec<(String, Option<String>)> = catalog
            .plugins
            .iter()
            .map(|entry| (entry.name.clone(), entry.version.clone()))
            .collect();

        let mut changes = Vec::new();
        for (name, version) in &fresh {
            match source.snapshot.iter().find(|(old, _)| old == name) {
                None => changes.push(format!(
                    "+ {name}{}",
                    version
                        .as_deref()
                        .map(|v| format!(" {v}"))
                        .unwrap_or_default()
                )),
                Some((_, Some(old))) if Some(old) != version.as_ref() => changes.push(format!(
                    "~ {name} {old} -> {}",
                    version.as_deref().unwrap_or("no version")
                )),
                Some((_, None)) if version.is_some() => changes.push(format!(
                    "~ {name} (unversioned) -> {}",
                    version.as_deref().unwrap_or_default()
                )),
                Some(_) => {}
            }
        }
        for (name, _) in &source.snapshot {
            if !fresh.iter().any(|(still, _)| still == name) {
                changes.push(format!("- {name}"));
            }
        }

        let id = source.id.clone();
        let total = fresh.len();
        sources[index].snapshot = fresh;
        // Re-read the mutable borrow before the next iteration.
        lines.push(if changes.is_empty() {
            format!("{id}  no change ({total} plugins)")
        } else {
            format!("{id}  {total} plugins: {}", changes.join(", "))
        });
    }

    store.write_sources(&sources)?;
    Ok(lines.join("\n"))
}

/// `plugin marketplace remove <id> [--force]` (#159).
///
/// Refuses while an install still depends on the source, naming the orphans — the asymmetry #159
/// defines: `uninstall` never touches a subscription, and removing a subscription that something
/// depends on must be a deliberate act, not a silent break.
pub fn marketplace_remove(store: &Store, id: &str, force: bool) -> Result<String, String> {
    let mut sources = store.sources()?;
    let index = sources
        .iter()
        .position(|source| source.id == id)
        .ok_or_else(|| {
            let subscribed: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
            format!(
                "source `{id}` is not subscribed{}",
                if subscribed.is_empty() {
                    String::new()
                } else {
                    format!(" (subscribed: {})", subscribed.join(", "))
                }
            )
        })?;
    let installed = store.installed()?;
    let orphans: Vec<&str> = installed
        .values()
        .filter(|entry| entry.source == id)
        .map(|entry| entry.name.as_str())
        .collect();
    if !orphans.is_empty() && !force {
        return Err(format!(
            "source `{id}` still has installed plugins ({}) — uninstall them first, or pass --force",
            orphans.join(", ")
        ));
    }
    sources.remove(index);
    store.write_sources(&sources)?;
    Ok(format!(
        "unsubscribed `{id}`{}",
        if orphans.is_empty() {
            String::new()
        } else {
            format!(" ({} installs left in place)", orphans.len())
        }
    ))
}

/// `plugin enable <name>[@<source-id>]` (#741).
///
/// This is the explicit consent spec §7/§8 requires: until it runs, the pin is bytes on disk. After
/// it runs the plugin's root is in every session, which is what makes its hooks fire and its
/// `.mcp.json` servers spawn. Enabling an already-enabled plugin is a no-op that says so, not an
/// error — the operator asking twice is not a mistake.
pub fn enable(store: &Store, raw: &str) -> Result<String, String> {
    set_enabled(store, raw, true)
}

/// `plugin disable <name>[@<source-id>]` (#741).
///
/// The inverse, and the reason the payload can stay installed: it leaves the cache and the pin in
/// place and only stops the root from reaching a session. Note that `enable`-only gating means this
/// is the consent that also gates `uninstall` (lockfile spec §5).
pub fn disable(store: &Store, raw: &str) -> Result<String, String> {
    set_enabled(store, raw, false)
}

/// The lockfiles that imply a plugin's runtime dependencies must be installed beside it.
///
/// Only shapes that name a Node-style module graph, and only these: a lockfile alone (`package.json`
/// with no lockfile is a manifest, not a resolved graph) says the plugin expects deps it did not
/// ship.
const DEPENDENCY_LOCKFILES: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml"];

/// What is missing from a cached payload that declared dependencies, or `None` when it declared
/// none or installed them properly (#329 c).
///
/// The check is `node_modules` PRESENT, not "has a plausible subdirectory": the failure being fixed
/// was a hook that could not resolve any of its imports, so any populated-looking tree that does not
/// actually hold the modules is the case to catch.
#[must_use]
pub(crate) fn unmet_dependencies(root: &Path) -> Option<String> {
    let lockfile = DEPENDENCY_LOCKFILES
        .iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())?;
    let modules = root.join("node_modules");
    if modules.is_dir() && std::fs::read_dir(&modules).is_ok_and(|mut dir| dir.next().is_some()) {
        return None;
    }
    let lock = lockfile
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(format!(
        "it ships {lock} but no installed dependencies (node_modules)"
    ))
}

fn set_enabled(store: &Store, raw: &str, want: bool) -> Result<String, String> {
    let request = parse_request(raw)?;
    let mut installed = store.installed()?;
    let key = resolve_key(&installed, &request)?;
    let entry = installed
        .get(&key)
        .ok_or_else(|| format!("`{key}` is not installed"))?
        .clone();
    if entry.enabled == want {
        return Ok(format!(
            "{key} is already {}",
            if want { "enabled" } else { "disabled" }
        ));
    }
    // #329 requirement (c): a payload carrying a dependency lockfile but no installed dependencies
    // is refused rather than enabled silently. Its hooks would run against a missing module graph
    // and fail on EVERY tool call — the failure that ran for a day across every session on the
    // machine — so the loud moment has to be here, where the operator asked for it, not in a log
    // line nobody reads. The pin stays installed and disabled: the bytes are fine, only their
    // dependencies are absent.
    if want {
        if let Some(missing) =
            unmet_dependencies(&plugins_dir(&store.home).join(&entry.install_path))
        {
            return Err(format!(
                "{key} stays DISABLED: {missing}\n\
                 install its dependencies in the cached copy, then run `jack plugin enable {raw}` \
                 again — enabling now would run its hooks against a missing module graph"
            ));
        }
    }
    // `enabled` is the only field this verb moves: an enable is not an install, so nothing is
    // re-copied and no digest changes.
    installed.insert(
        key.clone(),
        InstalledPlugin {
            enabled: want,
            ..entry.clone()
        },
    );
    store.write_installed(&installed)?;
    Ok(if want {
        format!(
            "enabled {key} ({}) — it loads in every later session",
            entry.version
        )
    } else {
        format!(
            "disabled {key} ({}) — it stays installed but no session loads it",
            entry.version
        )
    })
}

/// `plugin list` (#172's leaf, now that there is a registry to list; #736: BOTH scopes).
///
/// Takes the stores to list, each with the label its rows carry (`user` / `project`), so one
/// listing shows every pinned plugin and says WHICH scope pinned it. A listing that showed only the
/// user store would make two pins of one name — one per scope — look like a single row.
pub fn list_scoped(stores: &[(&str, &Store)]) -> Result<String, String> {
    let mut lines = Vec::new();
    for (label, store) in stores {
        for (key, entry) in &store.installed()? {
            // The enabled flag is shown on every row (#741): "installed" and "loads in a session"
            // are different states, and a list that hid the difference would let an operator believe
            // a plugin was live when §7 has deliberately left it inert.
            lines.push(format!(
                "{label}  {key}  version {}  {}  from {}  {}",
                entry.version,
                entry.install_path,
                if entry.source == "local" {
                    "a local directory".to_string()
                } else {
                    format!("marketplace `{}`", entry.source)
                },
                if entry.enabled { "enabled" } else { "disabled" }
            ));
        }
    }
    if lines.is_empty() {
        return Ok("no plugins installed".to_string());
    }
    Ok(lines.join("\n"))
}

/// The root one pin of `name` in `store` points at, or `None` when the store pins no such name
/// (#736). Used by the install warnings, which need the PATH of the other scope's copy so the
/// operator can see where the collision is.
pub fn pin_root_for_name(store: &Store, name: &str) -> Option<PathBuf> {
    store
        .installed()
        .ok()?
        .into_iter()
        .find(|(_, entry)| entry.name == name)
        .and_then(|(_, entry)| pin_root(store, &entry))
}

/// The plugin name an install argument names (#736): the manifest's `name` when the argument is a
/// directory root, otherwise the `<name>` half of the request. `None` when neither parses — the
/// install itself will have already reported that.
pub fn install_name(raw: &str) -> Option<String> {
    let as_path = Path::new(raw);
    if as_path.is_dir() {
        plugin_interop::read_manifest(as_path).ok().map(|m| m.name)
    } else {
        parse_request(raw).ok().map(|request| request.name)
    }
}

/// The install WARNINGS about another copy of the same plugin name (#736).
///
/// Two places can already hold a plugin of this name and neither is the store being written: the
/// OTHER scope (the user store when installing into the project, and the reverse), and the project's
/// built-in `.jack/plugin` slot, which loads on every session and holds exactly ONE plugin. Installing
/// a second copy of the same name into any of them is how two plugins end up looking like one, so
/// the install says where the existing copy is instead of staying silent.
///
/// The warnings are advisory: they never fail an install whose bytes and pin are already committed.
pub fn collision_warnings(
    other_scope: &str,
    other_store: &Store,
    project_slot: &Path,
    name: &str,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(other_root) = pin_root_for_name(other_store, name) {
        warnings.push(format!(
            "warning: the same plugin exists at {} (the {other_scope} scope), another plugin there would collide",
            other_root.display()
        ));
    }
    if let Ok(manifest) = plugin_interop::read_manifest(project_slot) {
        if manifest.name == name {
            warnings.push(format!(
                "warning: the same plugin exists at {}, another plugin there would collide",
                project_slot.display()
            ));
        }
    }
    warnings
}

/// Refuse to write `incoming` into `target` when `target` already holds a plugin root whose
/// manifest names a DIFFERENT plugin (#736).
///
/// This is the code-level half of "two plugins can never merge into one tree": the builder prompt
/// forbids it, but a copy that lands a new payload over an old root would mix two manifests, two
/// skills trees and two versions into one directory that neither plugin can be enabled, disabled or
/// versioned on its own. An existing root with the SAME name is the ordinary reinstall, which the
/// caller replaces.
fn refuse_foreign_root(target: &Path, incoming: &str) -> Result<(), String> {
    let Ok(manifest) = plugin_interop::read_manifest(target) else {
        return Ok(());
    };
    if manifest.name == incoming {
        return Ok(());
    }
    Err(format!(
        "{} already holds a plugin named `{}`; refusing to write `{incoming}` there — two plugins \
         must never merge into one tree, so choose a new root",
        target.display(),
        manifest.name
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A scratch config home, removed on drop. `pub(crate)` for `plugin_cmd`'s `--scope` tests.
    pub(crate) struct Scratch(PathBuf);

    impl Scratch {
        pub(crate) fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("jack-plugin-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).expect("scratch");
            Self(path)
        }
        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Build a marketplace with one plugin, returning the marketplace root.
    fn marketplace(root: &Path, plugin: &str, version: &str, with_commands: bool) -> PathBuf {
        let manifest_dir = root.join(crate::plugin_ident::MANIFEST_DIR);
        std::fs::create_dir_all(&manifest_dir).expect("manifest dir");
        std::fs::write(
            manifest_dir.join(crate::plugin_ident::CATALOG_FILE),
            format!(
                r#"{{"name":"mkt","owner":{{"name":"x"}},"plugins":[
                    {{"name":"{plugin}","source":"./plugin","version":"{version}"}}]}}"#
            ),
        )
        .expect("catalog");
        let plugin_root = root.join("plugin");
        std::fs::create_dir_all(plugin_root.join(crate::plugin_ident::MANIFEST_DIR))
            .expect("plugin manifest dir");
        std::fs::write(
            plugin_root
                .join(crate::plugin_ident::MANIFEST_DIR)
                .join(crate::plugin_ident::PLUGIN_FILE),
            format!(r#"{{"name":"{plugin}","version":"{version}"}}"#),
        )
        .expect("manifest");
        std::fs::create_dir_all(plugin_root.join("skills").join("demo")).expect("skills");
        std::fs::write(
            plugin_root.join("skills").join("demo").join("SKILL.md"),
            "body",
        )
        .expect("skill");
        if with_commands {
            std::fs::create_dir_all(plugin_root.join("commands")).expect("commands");
            std::fs::write(plugin_root.join("commands").join("go.md"), "body").expect("command");
        }
        plugin_root
    }

    #[test]
    fn install_writes_a_payload_and_a_pin_inside_the_config_home() {
        let source = Scratch::new("src");
        let home = Scratch::new("home");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());

        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");

        let installed = store.installed().expect("lockfile");
        let entry = installed.get("widget@mkt").expect("pinned");
        assert_eq!(entry.version, "1.0.0");
        assert_eq!(entry.install_path, "cache/mkt/widget/1.0.0");
        assert!(entry.digest.starts_with("sha256:"));
        // The payload landed, and it landed UNDER the config home.
        let cached = plugins_dir(home.path()).join(&entry.install_path);
        assert!(cached.join("skills/demo/SKILL.md").is_file());
        // install does not enable: nothing was executed and no `.mcp.json` was registered.
        assert!(!cached.join(crate::plugin_ident::MCP_FILE).exists());
    }

    #[test]
    fn install_leaves_the_source_tree_untouched() {
        // The confinement invariant, asserted as a fact: the source is read-only under every verb.
        let source = Scratch::new("src-ro");
        let home = Scratch::new("home-ro");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        let before = payload_digest(source.path()).expect("digest before");
        install(&store, "widget@mkt").expect("install");
        let after = payload_digest(source.path()).expect("digest after");
        assert_eq!(before, after, "install must not modify the source");
    }

    #[test]
    fn a_second_install_refuses_and_names_update() {
        let source = Scratch::new("src-dup");
        let home = Scratch::new("home-dup");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("first");
        let err = install(&store, "widget@mkt").expect_err("second must refuse");
        assert!(err.contains("already installed"), "{err}");
        assert!(err.contains("plugin update"), "{err}");
    }

    #[test]
    fn uninstall_removes_the_cache_and_the_pin_but_not_the_subscription() {
        let source = Scratch::new("src-un");
        let home = Scratch::new("home-un");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");

        uninstall(&store, "widget").expect("uninstall");
        assert!(store.installed().expect("lockfile").is_empty());
        assert!(!cache_root(home.path()).join("mkt").join("widget").exists());
        // The subscription survives — uninstalling the last plugin must not unsubscribe (#160 §5).
        assert_eq!(store.sources().expect("sources").len(), 1);
    }

    #[test]
    fn update_is_a_no_op_when_the_pin_already_matches() {
        let source = Scratch::new("src-up");
        let home = Scratch::new("home-up");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");
        let message = update(&store, "widget@mkt").expect("update");
        assert!(message.contains("up to date"), "{message}");
    }

    #[test]
    fn update_refuses_an_older_offer() {
        let source = Scratch::new("src-old");
        let home = Scratch::new("home-old");
        marketplace(source.path(), "widget", "2.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");
        // Now the catalog offers an OLDER version.
        marketplace(source.path(), "widget", "1.0.0", false);
        let err = update(&store, "widget@mkt").expect_err("must refuse backwards");
        assert!(err.contains("never moves backwards"), "{err}");
    }

    #[test]
    fn update_refuses_same_version_different_bytes() {
        let source = Scratch::new("src-same");
        let home = Scratch::new("home-same");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");
        // Same version, different payload (a command file appears).
        marketplace(source.path(), "widget", "1.0.0", true);
        let err = update(&store, "widget@mkt").expect_err("must refuse");
        assert!(err.contains("payload changed"), "{err}");
    }

    #[test]
    fn a_manifest_name_mismatch_refuses_rather_than_renaming() {
        let source = Scratch::new("src-mm");
        let home = Scratch::new("home-mm");
        marketplace(source.path(), "widget", "1.0.0", false);
        // The catalog says `widget`, the root's manifest says something else.
        std::fs::write(
            source
                .path()
                .join("plugin")
                .join(crate::plugin_ident::MANIFEST_DIR)
                .join(crate::plugin_ident::PLUGIN_FILE),
            r#"{"name":"other","version":"1.0.0"}"#,
        )
        .expect("manifest");
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        let err = install(&store, "widget@mkt").expect_err("must refuse");
        assert!(err.contains("refusing rather than renaming"), "{err}");
    }

    #[test]
    fn an_unqualified_install_with_no_source_refuses_naming_the_fix() {
        // `install` treats a bare name that happens to be a DIRECTORY as a local-dir install, so
        // this test depends on the process cwd: `plugin_cmd`'s `--scope` tests `set_current_dir`
        // into a scratch holding a `widget/`, and without the shared lock this test flakily took
        // the local branch ("installed widget@local …") instead of refusing.
        let _cwd = crate::plugin_cmd::tests::cwd_lock();
        let home = Scratch::new("home-none");
        let store = Store::at(home.path());
        let err = install(&store, "widget").expect_err("must refuse");
        assert!(err.contains("marketplace add"), "{err}");
    }

    #[test]
    fn adding_the_same_source_twice_refuses() {
        let source = Scratch::new("src-twice");
        let home = Scratch::new("home-twice");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        let location = source.path().to_string_lossy().to_string();
        marketplace_add(&store, &location, None).expect("first");
        let err = marketplace_add(&store, &location, None).expect_err("second must refuse");
        assert!(err.contains("already subscribed"), "{err}");
    }

    #[test]
    fn removing_a_source_with_installs_refuses_unless_forced() {
        let source = Scratch::new("src-mr");
        let home = Scratch::new("home-mr");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");
        let err = marketplace_remove(&store, "mkt", false).expect_err("must refuse");
        assert!(err.contains("still has installed plugins"), "{err}");
        marketplace_remove(&store, "mkt", true).expect("forced removal");
        // The install's files remain — removing a source is not uninstalling.
        assert_eq!(store.installed().expect("lockfile").len(), 1);
    }

    #[test]
    fn the_lockfile_is_deterministic_and_relative() {
        let source = Scratch::new("src-lf");
        let home = Scratch::new("home-lf");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        install(&store, "widget@mkt").expect("install");
        let body = std::fs::read_to_string(installed_path(home.path())).expect("lockfile");
        // Relative install_path, so a moved config home still resolves (#160 §2).
        assert!(body.contains("\"install_path\": \"cache/mkt/widget/1.0.0\""));
        assert!(!body.contains(home.path().to_string_lossy().as_ref()));
        assert!(body.ends_with('\n'), "trailing newline: {body:?}");
    }

    #[test]
    fn installing_a_missing_plugin_names_what_the_source_publishes() {
        let source = Scratch::new("src-miss");
        let home = Scratch::new("home-miss");
        marketplace(source.path(), "widget", "1.0.0", false);
        let store = Store::at(home.path());
        marketplace_add(&store, &source.path().to_string_lossy(), None).expect("subscribe");
        let err = install(&store, "absent@mkt").expect_err("must refuse");
        assert!(err.contains("does not publish `absent`"), "{err}");
        assert!(err.contains("widget"), "{err}");
    }

    #[test]
    fn version_ordering_is_numeric_not_lexical() {
        assert!(version_older("9.0.0", "10.0.0"), "10 > 9 numerically");
        assert!(!version_older("10.0.0", "9.0.0"));
        assert!(!version_older("1.0.0", "1.0.0"));
        assert!(version_older("1.0.0", "1.0.1"));
    }

    #[test]
    fn a_payload_digest_is_order_independent_of_the_filesystem() {
        // Two trees with identical content must digest equal regardless of creation order, which is
        // why the walk sorts by relative path.
        let a = Scratch::new("dig-a");
        let b = Scratch::new("dig-b");
        for root in [a.path(), b.path()] {
            std::fs::create_dir_all(root.join("x")).expect("dir");
        }
        std::fs::write(a.path().join("x/1"), "one").expect("w");
        std::fs::write(a.path().join("x/2"), "two").expect("w");
        std::fs::write(b.path().join("x/2"), "two").expect("w");
        std::fs::write(b.path().join("x/1"), "one").expect("w");
        assert_eq!(
            payload_digest(a.path()).expect("a"),
            payload_digest(b.path()).expect("b")
        );
        // And a changed byte changes it.
        std::fs::write(b.path().join("x/1"), "ONE").expect("w");
        assert_ne!(
            payload_digest(a.path()).expect("a"),
            payload_digest(b.path()).expect("b")
        );
    }

    /// A minimal local plugin root: a manifest and one skill (#741's `install <dir>` input).
    pub(crate) fn local_plugin(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join(crate::plugin_ident::MANIFEST_DIR)).expect("manifest dir");
        std::fs::write(
            dir.join(crate::plugin_ident::MANIFEST_DIR)
                .join(crate::plugin_ident::PLUGIN_FILE),
            format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
        )
        .expect("manifest");
        std::fs::create_dir_all(dir.join("skills").join("demo")).expect("skills");
        std::fs::write(dir.join("skills").join("demo").join("SKILL.md"), "# demo\n")
            .expect("skill");
        dir
    }

    #[test]
    fn installing_a_directory_pins_it_locally_and_copies_the_payload() {
        let plugin = Scratch::new("dir-src");
        let home = Scratch::new("dir-home");
        let dir = local_plugin(plugin.path(), "widget");
        let store = Store::at(home.path());

        let message = install(&store, &dir.to_string_lossy()).expect("install");
        assert!(message.contains("widget@local"), "{message}");

        let installed = store.installed().expect("lockfile");
        let entry = installed.get("widget@local").expect("widget@local pin");
        assert_eq!(entry.version, "1.0.0");
        assert_eq!(entry.source, "local");
        // §7: install is inert, so a fresh pin is NOT enabled.
        assert!(!entry.enabled, "an install must not enable");
        // The bytes were COPIED into the cache — the source may be deleted afterwards.
        std::fs::remove_dir_all(&dir).expect("remove source");
        assert!(plugins_dir(home.path()).join(&entry.install_path).is_dir());
    }

    #[test]
    fn a_disabled_pin_is_not_a_session_root_and_enable_makes_it_one() {
        let plugin = Scratch::new("roots-src");
        let home = Scratch::new("roots-home");
        let dir = local_plugin(plugin.path(), "widget");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");

        // Spec §7: the payload is bytes until consent, so nothing reaches a session yet.
        assert!(
            installed_roots(&store).is_empty(),
            "an inert install must not be a session root"
        );

        enable(&store, "widget").expect("enable");
        let roots = installed_roots(&store);
        assert_eq!(
            roots.len(),
            1,
            "an enabled pin is a session root: {roots:?}"
        );
        // The root is `plugins/ + install_path` — `cache/local/widget/1.0.0` — whose last component
        // is the VERSION, so assert the path the code actually promises.
        assert_eq!(
            roots[0],
            plugins_dir(home.path()).join("cache/local/widget/1.0.0"),
            "the enabled pin's own install_path is the session root"
        );

        // Enabling twice is a no-op that says so, not an error.
        let again = enable(&store, "widget").expect("enable twice");
        assert!(again.contains("already enabled"), "{again}");

        disable(&store, "widget").expect("disable");
        assert!(
            installed_roots(&store).is_empty(),
            "disable must take the root back out"
        );
        // The payload survives a disable: only the consent changed.
        let entry = store
            .installed()
            .expect("lockfile")
            .remove("widget@local")
            .expect("pin");
        assert!(plugins_dir(home.path()).join(&entry.install_path).is_dir());
    }

    /// #329 c: a payload that declared dependencies but shipped none is REFUSED at enable and stays
    /// disabled. The case is a lockfile with no `node_modules` — the plugin that failed a hook on
    /// every tool call for a day in every session. Allowing the enable would have reproduced it
    /// silently, which is the whole bug.
    #[test]
    fn a_plugin_with_a_lockfile_and_no_dependencies_is_not_enabled_silently() {
        let plugin = Scratch::new("deps-src");
        let home = Scratch::new("deps-home");
        let dir = local_plugin(plugin.path(), "widget");
        std::fs::write(dir.join("package-lock.json"), "{}").expect("lockfile");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");

        let refused = enable(&store, "widget").expect_err("enable must be refused");
        assert!(refused.contains("stays DISABLED"), "{refused}");
        assert!(refused.contains("package-lock.json"), "{refused}");
        assert!(refused.contains("node_modules"), "{refused}");

        let entry = store
            .installed()
            .expect("lockfile")
            .remove("widget@local")
            .expect("pin");
        assert!(
            !entry.enabled,
            "the refused enable must leave the pin disabled"
        );
        assert!(
            installed_roots(&store).is_empty(),
            "a refused enable must not load it"
        );
    }

    /// The same plugin, with its dependencies installed, enables normally — the check is the
    /// dependency graph, not the presence of a lockfile.
    #[test]
    fn a_plugin_with_its_dependencies_installed_enables() {
        let plugin = Scratch::new("deps-ok-src");
        let home = Scratch::new("deps-ok-home");
        let dir = local_plugin(plugin.path(), "widget");
        std::fs::write(dir.join("package-lock.json"), "{}").expect("lockfile");
        std::fs::create_dir_all(dir.join("node_modules").join("left-pad")).expect("modules");
        // A FILE inside, not just the directory: `copy_payload` copies files and creates
        // directories only as their parents, so an empty tree would vanish from the cache and the
        // check would (correctly) still call it unmet.
        std::fs::write(
            dir.join("node_modules/left-pad/index.js"),
            "module.exports=1",
        )
        .expect("module");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");
        enable(&store, "widget").expect("enable with deps present");
        let entry = store
            .installed()
            .expect("lockfile")
            .remove("widget@local")
            .expect("pin");
        assert!(entry.enabled);
    }

    /// An EMPTY `node_modules` is the unmet case: the directory existed and held nothing, which is
    /// what a bare `npm install --package-lock-only` leaves behind.
    #[test]
    fn an_empty_node_modules_is_still_unmet() {
        let plugin = Scratch::new("deps-empty-src");
        let home = Scratch::new("deps-empty-home");
        let dir = local_plugin(plugin.path(), "widget");
        std::fs::write(dir.join("yarn.lock"), "").expect("lockfile");
        std::fs::create_dir_all(dir.join("node_modules")).expect("modules");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");
        enable(&store, "widget").expect_err("an empty node_modules is not installed deps");
    }

    /// No lockfile at all means the plugin declared no dependencies, so nothing is refused.
    #[test]
    fn a_plugin_without_a_lockfile_enables() {
        let plugin = Scratch::new("nodeps-src");
        let home = Scratch::new("nodeps-home");
        let dir = local_plugin(plugin.path(), "widget");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");
        enable(&store, "widget").expect("a plugin with no lockfile enables");
    }

    /// lockfile spec §5: an ENABLED plugin refuses to uninstall until it is disabled.
    #[test]
    fn an_enabled_plugin_refuses_to_uninstall_until_disabled() {
        let plugin = Scratch::new("gate-src");
        let home = Scratch::new("gate-home");
        let dir = local_plugin(plugin.path(), "widget");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");
        enable(&store, "widget").expect("enable");

        let err = uninstall(&store, "widget").expect_err("must refuse while enabled");
        assert!(err.contains("enabled"), "{err}");
        assert!(err.contains("plugin disable"), "must name the fix: {err}");

        disable(&store, "widget").expect("disable");
        uninstall(&store, "widget").expect("uninstall once disabled");
        assert!(store.installed().expect("lockfile").is_empty());
    }

    /// A pin written before #741 carries no `enabled` key. It came from a build whose only load
    /// rule was "every pin is a root", so it must keep loading rather than silently switch off.
    #[test]
    fn a_pre_741_pin_without_the_enabled_key_still_counts_as_enabled() {
        let home = Scratch::new("legacy-home");
        std::fs::create_dir_all(plugins_dir(home.path()).join("cache/local/widget/1.0.0"))
            .expect("cache");
        std::fs::write(
            installed_path(home.path()),
            r#"{"plugins":{"widget@local":{"name":"widget","source":"local",
                "version":"1.0.0","digest":"abc","install_path":"cache/local/widget/1.0.0",
                "installed_at":"2026-01-01T00:00:00Z"}}}"#,
        )
        .expect("lockfile");
        let store = Store::at(home.path());
        let entry = store
            .installed()
            .expect("lockfile")
            .remove("widget@local")
            .expect("pin");
        assert!(entry.enabled, "a pre-#741 pin must keep loading");
        assert_eq!(installed_roots(&store).len(), 1);
    }

    /// The lockfile round-trips the new flag rather than defaulting it away on the next read.
    #[test]
    fn the_enabled_flag_round_trips_through_the_lockfile() {
        let plugin = Scratch::new("rt-src");
        let home = Scratch::new("rt-home");
        let dir = local_plugin(plugin.path(), "widget");
        let store = Store::at(home.path());
        install(&store, &dir.to_string_lossy()).expect("install");
        enable(&store, "widget").expect("enable");

        let body = std::fs::read_to_string(installed_path(home.path())).expect("lockfile");
        assert!(body.contains("\"enabled\": true"), "{body}");
        // And re-reading it preserves the flag (not a default-to-true artifact of a missing key).
        assert!(store.installed().expect("reread")["widget@local"].enabled);
    }
}
