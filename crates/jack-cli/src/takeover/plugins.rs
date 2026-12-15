//! `takeover plugins` — bringing a source install's plugins over (#741).
//!
//! The source install records every plugin it has pinned in one file,
//! `<source-root>/plugins/installed_plugins.json`, keyed `<plugin>@<source>` and carrying each one's
//! `installPath`, `version` and scope (spec `plugin-format-interop.md` §4.6). This verb reads that
//! record, resolves each `installPath` to a real plugin root, and hands it to the SAME installer
//! `jack plugin install <dir>` uses (`plugin_install::install`) — so a takeover install and a
//! hand-run install produce identical pins, and a later `jack plugin update` treats them the same.
//! There is one installer, not a second importer that drifts from it.
//!
//! Two rules decide what this verb will not do:
//!
//! * **Read-only toward the source** (takeover spec §4). The record is opened for reading and each
//!   `installPath` tree is only ever *copied from*; nothing under the source root is written,
//!   renamed or locked. That is the same guarantee every other takeover verb carries.
//! * **Install is inert** (`plugin-format-interop.md` §7). A plugin copied here is pinned but NOT
//!   enabled: `takeover` transfers *bytes*, and enabling is the explicit act that makes a payload
//!   load, spawn its `.mcp.json` servers and fire its hooks. So the run reports, per plugin, the
//!   components it carries and the fact that it still needs `jack plugin enable`.
//!
//! The compatibility report is the reason this is not just a loop over `install`: a plugin written
//! for another tool commonly interpolates that tool's own root or config variable in its hooks, and
//! Jack sets neither. [`plugin_report`](crate::plugin_report) names those references so the operator
//! learns about them at install time rather than when a hook silently does nothing.

use std::path::{Path, PathBuf};

use crate::plugin_install::{self, InstalledPlugin, Store};
use crate::takeover::source;

/// Where the source install records its plugin pins, under the source root (#741, spec §4.6).
///
/// One file, one shape: `{"plugins": {"<plugin>@<source>": [ {installPath, version, scope, …} ] }}`.
/// The per-key value is an ARRAY because one plugin can be recorded at more than one scope; this
/// verb takes the first entry that names an `installPath`, which is the one carrying a payload.
pub const RECORD_FILE: &str = "installed_plugins.json";

/// Plugins Jack already ships, so importing one would shadow a built-in (#741).
///
/// The built-in MCP server launches from Jack's own bundle (`builtin_mcp`), not from a plugin root,
/// so a source install's copy of it would be a second, competing definition at a stagnant version.
/// The issue names this case explicitly ("skip plugins Jack already ships (e.g. squire)"): a skip
/// with a named reason, never a silent omission.
pub const SHIPPED_PLUGINS: &[&str] = &["squire"];

/// One plugin entry read out of the source install's record (#741).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePlugin {
    /// The record's own key, `<plugin>@<source>` — what the operator sees in the source install.
    pub key: String,
    /// The bare plugin name (the part before `@`).
    pub name: String,
    /// The version the source install recorded; empty when it recorded none.
    pub version: String,
    /// The recorded `installPath`, resolved against the source root when it is relative.
    pub install_path: PathBuf,
}

/// Read the source install's plugin record (#741).
///
/// An ABSENT record is an empty list, not an error: a source install with no plugins is a finding
/// the caller reports, and failing the verb over it would make "there is nothing to take over"
/// indistinguishable from "the importer is broken". A record that EXISTS but will not parse is an
/// error — it is a claim about what to copy, and guessing at a broken one would either copy the
/// wrong thing or quietly copy nothing.
///
/// # Errors
///
/// A message naming the record path when it exists but is not readable JSON, or when its `plugins`
/// value is not an object.
pub fn read_record(root: &Path) -> Result<Vec<SourcePlugin>, String> {
    let path = root.join("plugins").join(RECORD_FILE);
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let doc: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| format!("{} is not valid JSON: {err}", path.display()))?;
    let Some(plugins) = doc.get("plugins").and_then(serde_json::Value::as_object) else {
        return Err(format!(
            "{} declares no `plugins` object — not a plugin record",
            path.display()
        ));
    };

    let mut out = Vec::with_capacity(plugins.len());
    for (key, value) in plugins {
        // One plugin can be recorded at several scopes. The first entry carrying an `installPath`
        // is the one with a payload; a scope with none has nothing to copy.
        let Some(entry) = value
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry.get("installPath").is_some())
        else {
            continue;
        };
        let Some(install_path) = entry.get("installPath").and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        out.push(SourcePlugin {
            name: key.split('@').next().unwrap_or(key).to_string(),
            key: key.clone(),
            version: entry
                .get("version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            install_path: resolve_install_path(root, install_path),
        });
    }
    // A record is a JSON object, so the read order is the map's. Sorting makes the report
    // deterministic between runs, which a `--dry-run` the operator re-reads depends on.
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.key.cmp(&b.key)));
    Ok(out)
}

/// Resolve a recorded `installPath` against the source root when it is relative.
///
/// The captured record always carries an absolute path, but a hand-written or copied one may be
/// relocatable. Treating a relative path as source-root-relative is the only reading that keeps the
/// run read-only toward the source while still finding the payload; it never consults the cwd.
#[must_use]
pub fn resolve_install_path(root: &Path, recorded: &str) -> PathBuf {
    let path = source::expand_home(Path::new(recorded));
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

/// What this run decided about one source plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Copy this payload and pin it.
    Install,
    /// Jack ships this plugin itself — importing it would shadow the built-in.
    Shipped,
    /// The recorded `installPath` is not a directory, so there is no payload to copy.
    MissingPayload,
    /// A pin with this name already exists; `--force` replaces it instead of skipping.
    AlreadyInstalled(String),
}

/// One source plugin with what this run decided about it (#741).
#[derive(Debug, Clone)]
pub struct Planned {
    /// The plugin as the source recorded it.
    pub plugin: SourcePlugin,
    /// What the run will do.
    pub verdict: Verdict,
}

/// Decide what to do with every plugin the source records (#741).
///
/// Pure: the whole plan is computed before anything is written, which is what makes `--dry-run` a
/// true prediction rather than a second code path that can disagree with the real run.
///
/// `only` narrows to the names the operator named, matching either the bare name or the record key.
/// An unknown name is REFUSED rather than ignored: a typo that silently installs nothing reads
/// exactly like a plugin that was already current.
///
/// # Errors
///
/// A message naming every name that matched no recorded plugin, or a store read failure.
pub fn plan(
    recorded: &[SourcePlugin],
    store: &Store,
    only: &[String],
    force: bool,
) -> Result<Vec<Planned>, String> {
    let installed = store.installed()?;
    let selected = select(recorded, only)?;
    Ok(selected
        .into_iter()
        .map(|plugin| Planned {
            verdict: verdict_for(plugin, &installed, force),
            plugin: plugin.clone(),
        })
        .collect())
}

/// The recorded plugins a run should consider, honouring an optional `only` narrowing.
fn select<'a>(
    recorded: &'a [SourcePlugin],
    only: &[String],
) -> Result<Vec<&'a SourcePlugin>, String> {
    if only.is_empty() {
        return Ok(recorded.iter().collect());
    }
    let mut chosen: Vec<&SourcePlugin> = Vec::new();
    let mut unknown: Vec<&String> = Vec::new();
    for wanted in only {
        let hits: Vec<&SourcePlugin> = recorded
            .iter()
            .filter(|plugin| plugin.name == *wanted || plugin.key == *wanted)
            .collect();
        if hits.is_empty() {
            unknown.push(wanted);
        }
        for hit in hits {
            // A name and its key can both be named on one command line; install it once.
            if !chosen.iter().any(|already| already.key == hit.key) {
                chosen.push(hit);
            }
        }
    }
    if !unknown.is_empty() {
        let present: Vec<&str> = recorded.iter().map(|p| p.key.as_str()).collect();
        return Err(format!(
            "no plugin named {} in the source install's record{}",
            unknown
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", "),
            if present.is_empty() {
                String::from(" (the record lists none)")
            } else {
                format!(" (it records: {})", present.join(", "))
            }
        ));
    }
    Ok(chosen)
}

/// Classify one source plugin against what Jack already has and what its payload looks like.
fn verdict_for(
    plugin: &SourcePlugin,
    installed: &std::collections::BTreeMap<String, InstalledPlugin>,
    force: bool,
) -> Verdict {
    if SHIPPED_PLUGINS.contains(&plugin.name.as_str()) {
        return Verdict::Shipped;
    }
    if !plugin.install_path.is_dir() {
        return Verdict::MissingPayload;
    }
    // The source records `<name>@<source>`, but the pin this verb writes is `<name>@local` (the
    // directory install's own source id). Matching on the NAME is the question "do I already have
    // this plugin?", which is the one the operator is asking — a source id that never appears in
    // Jack's lockfile would otherwise make every plugin look new.
    if !force {
        if let Some(existing) = installed
            .keys()
            .find(|key| key.split('@').next() == Some(plugin.name.as_str()))
        {
            return Verdict::AlreadyInstalled(existing.clone());
        }
    }
    Verdict::Install
}

/// What happened to one plugin, for the run's two streams (#741).
#[derive(Debug, Clone)]
pub enum Applied {
    /// Copied and pinned. Carries the installer's message, which already includes the
    /// compatibility report and the `plugin enable` hint.
    Installed(String),
    /// A dry run: this is what a real run would install.
    WouldInstall,
    /// Passed over, with a named reason.
    Skipped(&'static str),
    /// Attempted and failed; the message says why.
    Failed(String),
}

/// One plugin's outcome.
#[derive(Debug, Clone)]
pub struct Done {
    /// The plugin this row is about.
    pub plugin: SourcePlugin,
    /// What happened.
    pub applied: Applied,
}

/// The whole run's result, ready for the streams (§3.3: rows out, diagnostics to stderr).
#[derive(Debug, Default)]
pub struct Run {
    /// One entry per plugin considered, in record order.
    pub done: Vec<Done>,
    /// Whether anything was (or would be) written.
    pub wrote: bool,
    /// Whether any plugin failed.
    pub failed: bool,
}

/// Execute the plan (#741).
///
/// A dry run performs no writes and reports the same plan a real run would, so the two render the
/// same rows in different tenses. A real run installs through
/// [`plugin_install::install_with_report`], which is the single installer `jack plugin install`
/// uses — there is no second importer here to drift from it.
///
/// One plugin failing does not abort the rest: each is an independent copy, and stopping at the
/// first error would leave the operator unsure which of the others had landed. The run is marked
/// failed so the exit code still reports it.
#[must_use]
pub fn apply(store: &Store, plan: &[Planned], dry_run: bool) -> Run {
    let mut run = Run::default();
    for planned in plan {
        let applied = match &planned.verdict {
            Verdict::Shipped => Applied::Skipped(SHIPPED_REASON),
            Verdict::MissingPayload => Applied::Skipped(MISSING_REASON),
            Verdict::AlreadyInstalled(_) => Applied::Skipped(ALREADY_REASON),
            Verdict::Install => {
                if dry_run {
                    Applied::WouldInstall
                } else {
                    install_one(store, &planned.plugin)
                }
            }
        };
        match &applied {
            Applied::Installed(_) | Applied::WouldInstall => run.wrote = true,
            Applied::Failed(_) => run.failed = true,
            Applied::Skipped(_) => {}
        }
        run.done.push(Done {
            plugin: planned.plugin.clone(),
            applied,
        });
    }
    run
}

/// The skip reasons, as the report and the diagnostics print them.
pub const SHIPPED_REASON: &str = "Jack already ships this plugin";
/// A recorded `installPath` that is not a plugin root.
pub const MISSING_REASON: &str = "the recorded payload is not a plugin root";
/// A pin with this name already exists.
pub const ALREADY_REASON: &str = "already installed";

/// Install one plugin root through the shared installer.
fn install_one(store: &Store, plugin: &SourcePlugin) -> Applied {
    // `--force` replaced the pin in `plan`, but the installer refuses an existing key, so the old
    // pin is dropped first. "Replace" means the payload comes from the source again, not a merge:
    // a merge would mix two payloads into one tree and the recorded digest would describe neither.
    let _ = plugin_install::uninstall(store, &plugin.name);
    let raw = plugin.install_path.to_string_lossy().into_owned();
    let message = match plugin_install::install_with_report(store, &raw) {
        Ok(message) => message,
        Err(message) => return Applied::Failed(message),
    };
    // #329: ENABLE what was just adopted. An install is inert, so leaving it disabled is what made
    // a takeover's plugins land and load nothing. The install itself succeeded either way, so a
    // refused enable appends its reason instead of failing the row — and that refusal is the (c)
    // message, which is exactly what the operator must read here.
    Applied::Installed(match plugin_install::enable(store, &plugin.name) {
        Ok(enabled) => format!("{message}\n{enabled}"),
        Err(refused) => format!("{message}\ntakeover: {refused}"),
    })
}

/// The skill names a source plugin's payload carries (`skills/<name>/SKILL.md`), sorted (#882).
///
/// A plugin's skills are the ones a takeover most easily loses sight of: the payload IS copied, but
/// install is inert (§7), so none of them loads until the plugin is enabled. This names them, so the
/// operator is told each skill that will stay invisible until they do that — the project that lost
/// case lost a whole plugin's skills exactly this way.
#[must_use]
pub fn payload_skills(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join("skills")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join(jack_skills::SKILL_FILE).is_file())
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    names
}

/// The width of the action column, matching the config report's (`report.rs`'s `ACTION_COL`).
///
/// Wide enough for the longest word either tense prints — `would install` (13) — so a dry run and a
/// real run of the same plugin render the same columns and can be compared line for line.
const ACTION_COL: usize = 17;

/// Render one row: `<key>  <action>  <version>  (reason)` (#741).
///
/// The rows are the index an operator scans; the installer's multi-line compatibility report is a
/// diagnostic and goes to stderr, so it cannot break this column. A skip names its reason, because
/// "nothing happened to this one" is exactly the case the operator needs explained.
///
/// The action column is a fixed width so a dry run and a real run of the same plugin line up
/// character for character, which is what makes the dry run readable as a prediction of the run.
#[must_use]
pub fn row(done: &Done) -> String {
    let version = if done.plugin.version.is_empty() {
        "-"
    } else {
        done.plugin.version.as_str()
    };
    let action = match &done.applied {
        Applied::Installed(_) => "installed",
        Applied::WouldInstall => "would install",
        Applied::Skipped(_) => "skip",
        Applied::Failed(_) => "failed",
    };
    let base = format!(
        "{:<width$} {:<6} {}",
        action,
        version,
        done.plugin.key,
        width = ACTION_COL
    );
    match &done.applied {
        Applied::Skipped(reason) => format!("{base} ({reason})"),
        _ => base,
    }
}
