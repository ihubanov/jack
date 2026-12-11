//! `takeover config`'s **adoption pass** (#759) — the hand adaptation, done once by code.
//!
//! A raw copy of agents, skills and hooks is not a usable install. The operator measured the same
//! six repairs by hand on every taken-over project, so this module performs them after the copy and
//! **writes only into Jack's copies** — the source tree is read and never written (spec §4).
//!
//! | # | Repair | Where |
//! |---|---|---|
//! | 1 | swap the source runtime's delegation block for Jack's | adopted agent/skill bodies |
//! | 2 | audit `tools:` against the MCP servers configured for this project | agent frontmatter |
//! | 3 | import skill-shaped `libraries/` dirs as project plugin skills | `<cwd>/.jack/plugin/skills` |
//! | 4 | map every source hook event onto Jack's, naming the ones that have no equivalent | report |
//! | 5 | inject one shared project-facts block | adopted agent/skill bodies |
//! | 6 | snapshot first, show the plan on `--dry-run`, change nothing on a re-run | `<cwd>/.jack` |
//!
//! ## Why an edit pass rather than a smarter copy
//!
//! The copy (`config_import`) must stay byte-faithful apart from the §6 path rewrite: it is the
//! thing a reviewer reads to check the read-only guarantee. Editing during the copy would make that
//! guarantee unauditable. So the copy lands what the source says, and this pass — which runs after
//! it, reports separately, and knows which files it touched — makes the result usable.
//!
//! ## Planned from the SOURCE, written to the DESTINATION
//!
//! Every edit is computed from the source file's own bytes, which are what the copy just landed, and
//! written to the destination path. That is what makes `--dry-run` and a real run compute the SAME
//! plan: a dry run has not created the destination tree yet, so a pass that read the destination
//! would report nothing on the one run where the operator most needs to see it.
//!
//! ## The one rule every edit obeys
//!
//! An edit is written only when the destination's bytes would actually change. That is what makes a
//! re-run a no-op (§6 "idempotent"), and what stops a second adoption from stacking a second facts
//! block or reporting a tool drop that was already made.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::takeover::report::{Action, ItemReport, Layer, Report, SkipReason};
use crate::takeover::source;

/// The comment that opens the source runtime's delegation block.
///
/// Every agent in the operator's real tree carries this exact marker (18 of 18), which is why it is
/// the primary detector rather than a phrasing guess.
pub const RUNTIME_MARKER: &str = "RUNTIME-MODE";

/// The heading the delegation block opens with when the marker comment was stripped.
pub const RUNTIME_HEADING: &str = "runtime mode";

/// The block this pass writes in place of the source runtime's.
///
/// It says the three things the source block says wrongly for Jack: where you run, that the work is
/// yours to do, and that confirmation is still required before a mutating operation.
pub const JACK_RUNTIME_BLOCK: &str = "\
<!-- RUNTIME-MODE (Jack adoption): you run in Jack; do not delegate -->
## Runtime mode — decide before acting
You run **in Jack**, on the operator's own model, so there is no second runtime to hand work to.
Use the configured tools directly: read, edit, run and query yourself, and do not delegate to
another session or another CLI.
Direct access is **read-only by default**: any `INSERT`/`UPDATE`/`DELETE`/`DROP`/`TRUNCATE`/`ALTER`
needs the operator's confirmation first, and every `DELETE`/`UPDATE` needs a `WHERE`.
";

/// The marker pair around the shared project-facts block, so a re-run replaces rather than stacks.
pub const FACTS_OPEN: &str =
    "<!-- PROJECT-FACTS (Jack adoption): keep in sync by re-running `jack takeover config` -->";
/// The closing marker of the shared project-facts block.
pub const FACTS_CLOSE: &str = "<!-- /PROJECT-FACTS -->";

/// The file the operator writes their project facts into, under `<cwd>/.jack` (repair 5).
pub const PROJECT_FACTS_FILE: &str = "project-facts.md";

/// The library directory name in the source's project layer (repair 3).
pub const LIBRARIES_DIR: &str = "libraries";

/// Where an imported library skill lands: the project plugin's `skills/` (repair 3).
pub const PLUGIN_DIR: &str = "plugin";

/// The skill directory name, shared by the layers Jack reads.
pub const SKILLS_DIR: &str = "skills";

/// The agent directory name, shared by the layers Jack reads.
pub const AGENTS_DIR: &str = "agents";

/// The events Jack fires (`jack_core::hooks`). A source event outside this list has no equivalent
/// and is REPORTED, never silently dropped (repair 4).
pub const JACK_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SessionEnd",
];

/// One line of `text`, with the byte range it occupies (trailing newline excluded).
#[derive(Debug, Clone, Copy)]
struct Line<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

/// Split `text` into lines that remember where they are, so a rewrite is a byte splice.
fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    for segment in text.split_inclusive('\n') {
        let raw = segment.strip_suffix('\n').unwrap_or(segment);
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        out.push(Line {
            start: off,
            end: off + raw.len(),
            text: line,
        });
        off += segment.len();
    }
    out
}

/// Where the markdown body starts, or `None` when the file carries no frontmatter.
///
/// The frontmatter is the `---` block at the very first line; the body begins on the line after its
/// closing `---`.
fn body_start(text: &str) -> Option<usize> {
    let lines = lines_of(text);
    if lines.first()?.text.trim_end() != "---" {
        return None;
    }
    for line in lines.iter().skip(1) {
        if line.text.trim_end() == "---" {
            return Some((line.end + 1).min(text.len()));
        }
    }
    None
}

/// Replace `text[start..end]` with `replacement`.
fn splice(text: &str, start: usize, end: usize, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    out
}

/// The byte range of the source runtime's delegation block, if the document carries one.
///
/// Two detectors, in order, because the operator's tree has the marker while a hand-edited copy may
/// have lost it:
///
/// * a line that is an HTML comment naming [`RUNTIME_MARKER`];
/// * a `##` heading naming [`RUNTIME_HEADING`].
///
/// The block runs from that line to the start of the NEXT `##` heading after the block's own, which
/// is the shape every one of the operator's agents has: marker, its `##` section, then real prose.
/// An explicit close marker, when present, ends the block there instead.
fn runtime_block(text: &str) -> Option<(usize, usize)> {
    let lines = lines_of(text);
    let start_idx = lines.iter().position(|line| {
        let trimmed = line.text.trim();
        is_marker_comment(trimmed) || is_runtime_heading(trimmed)
    })?;
    let start = lines[start_idx].start;

    if let Some(close) = lines
        .iter()
        .skip(start_idx + 1)
        .find(|line| line.text.trim().starts_with("<!-- /"))
    {
        return Some((start, (close.end + 1).min(text.len())));
    }

    // The block owns its marker plus its own `##` section; the NEXT `##` heading ends it.
    let mut seen_own_heading = is_runtime_heading(lines[start_idx].text.trim());
    for line in lines.iter().skip(start_idx + 1) {
        if !line.text.trim_start().starts_with("## ") {
            continue;
        }
        if !seen_own_heading {
            seen_own_heading = true;
            continue;
        }
        return Some((start, line.start));
    }
    Some((start, text.len()))
}

/// Whether `trimmed` is the marker comment that opens the delegation block.
fn is_marker_comment(trimmed: &str) -> bool {
    trimmed.starts_with("<!--")
        && trimmed.ends_with("-->")
        && trimmed.to_ascii_uppercase().contains(RUNTIME_MARKER)
}

/// Whether `trimmed` is a `##` heading naming the runtime section.
fn is_runtime_heading(trimmed: &str) -> bool {
    trimmed.starts_with("## ") && trimmed.to_ascii_lowercase().contains(RUNTIME_HEADING)
}

/// The document with [`JACK_RUNTIME_BLOCK`] in place of the source runtime block (repair 1).
///
/// A document with no block is returned unchanged — an agent that never carried one has nothing to
/// swap, and inventing a section would be the "made to fit" §5.1 forbids.
#[must_use]
pub fn swap_runtime_block(text: &str) -> String {
    match runtime_block(text) {
        Some((start, end)) => splice(text, start, end, JACK_RUNTIME_BLOCK),
        None => text.to_string(),
    }
}

/// Every MCP server name configured for this project and home (repair 2).
///
/// The audit compares an agent's `tools:` list against what Jack will actually register. Reading the
/// DESTINATION layers — and the project's `.mcp.json` — rather than the source's is the point: a
/// server the source declared but Jack was never told about is exactly the silent tool loss the
/// operator reported.
#[must_use]
pub fn configured_servers(jack_home: &Path, cwd: &Path) -> BTreeSet<String> {
    let project = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
    let mut out = BTreeSet::new();
    for path in [
        jack_home.join("settings.json"),
        project.join("settings.json"),
        project.join("settings.local.json"),
        cwd.join(".mcp.json"),
    ] {
        if let Ok(Some(map)) = jack_config::read_mcp_servers(&path) {
            out.extend(map.into_keys());
        }
    }
    out
}

/// The server an `mcp__<server>__<tool>` entry names, or `None` for a built-in tool.
///
/// The split is on the SECOND separator: a server name may carry a hyphen (`pgsql-acme`) but not a
/// doubled underscore.
#[must_use]
pub fn mcp_server_of(tool: &str) -> Option<&str> {
    let rest = tool.trim().strip_prefix("mcp__")?;
    let (server, tail) = rest.split_once("__")?;
    (!server.is_empty() && !tail.is_empty()).then_some(server)
}

/// Rewrite an agent's `tools:` frontmatter line, dropping entries from unconfigured servers.
///
/// Returns the new document and, per dropped server, how many of its tools went away — the exact
/// figure the report prints (`agent X: 3 tool(s) from unconfigured server Y removed`).
#[must_use]
pub fn audit_tools(text: &str, configured: &BTreeSet<String>) -> (String, Vec<(String, usize)>) {
    let Some(body) = body_start(text) else {
        return (text.to_string(), Vec::new());
    };
    let lines = lines_of(text);
    let Some(line) = lines
        .iter()
        .take_while(|l| l.start < body)
        .find(|l| l.text.trim_start().starts_with("tools:"))
    else {
        return (text.to_string(), Vec::new());
    };

    let indent: String = line
        .text
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let value = line.text.trim_start().trim_start_matches("tools:").trim();

    let mut kept: Vec<&str> = Vec::new();
    let mut dropped: Vec<(String, usize)> = Vec::new();
    for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        match mcp_server_of(entry) {
            Some(server) if !configured.contains(server) => {
                match dropped.iter_mut().find(|(name, _)| name == server) {
                    Some((_, count)) => *count += 1,
                    None => dropped.push((server.to_string(), 1)),
                }
            }
            _ => kept.push(entry),
        }
    }

    if dropped.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let rebuilt = format!("{indent}tools: {}", kept.join(", "));
    (splice(text, line.start, line.end, &rebuilt), dropped)
}

/// Insert or refresh the shared project-facts block (repair 5).
///
/// Idempotent by construction: an existing block delimited by [`FACTS_OPEN`]/[`FACTS_CLOSE`] is
/// REPLACED in place, so a re-run cannot stack a second copy, and an unchanged block leaves the
/// document byte-identical so the pass reports no change.
#[must_use]
pub fn inject_facts(text: &str, facts: &str) -> String {
    let block = format!("{FACTS_OPEN}\n{}\n{FACTS_CLOSE}", facts.trim_end());
    if let Some((start, end)) = facts_block(text) {
        if text[start..end].trim_end() == block.trim_end() {
            return text.to_string();
        }
        return splice(text, start, end, &block);
    }
    // No block yet: it goes directly after the frontmatter, before the document's own prose.
    let at = body_start(text).unwrap_or(0);
    let (before, after) = text.split_at(at);
    let mut out = String::with_capacity(text.len() + block.len() + 2);
    out.push_str(before);
    out.push_str(&block);
    out.push_str("\n\n");
    out.push_str(after);
    out
}

/// The byte range of an existing facts block, if the document carries one.
fn facts_block(text: &str) -> Option<(usize, usize)> {
    let start = text.find(FACTS_OPEN)?;
    let close = text[start..].find(FACTS_CLOSE)?;
    Some((start, start + close + FACTS_CLOSE.len()))
}

/// The hook events a source install wires, split by whether Jack has an equivalent (repair 4).
#[derive(Debug, Default, Clone)]
pub struct HookMap {
    /// `(source event, command count)` for every event Jack fires too.
    pub mapped: Vec<(String, usize)>,
    /// `(source event, command count)` for every event with NO equivalent in Jack.
    pub unmapped: Vec<(String, usize)>,
}

impl HookMap {
    /// The report lines: the events Jack has NO equivalent for.
    ///
    /// The mapped half is deliberately silent here. `config_import::report_hook_wiring` already
    /// prints the paste-ready `hooks` block and names the copied scripts, so a second line saying
    /// the same thing would be one fact reported twice — and the operator cannot act on either more
    /// than once. What that note CANNOT say is which events have nowhere to go, and that is this.
    #[must_use]
    pub fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.unmapped.is_empty() {
            out.push(format!(
                "hooks: {} event(s) have NO Jack equivalent and were NOT wired — {}; Jack fires \
                 only {}. Re-implement these as an event Jack does fire, or run them by hand.",
                self.unmapped.len(),
                tally(&self.unmapped),
                JACK_HOOK_EVENTS.join(", ")
            ));
        }
        out
    }
}

/// `event (n), event (n)` — the spelling both hook notes use.
fn tally(events: &[(String, usize)]) -> String {
    events
        .iter()
        .map(|(event, count)| format!("{event} ({count})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Map the source's `hooks` block onto Jack's event vocabulary (repair 4).
///
/// Reads the `hooks` object only — never `permissions`, and never writes it back (§10: settings are a
/// permissions decision, so the operator pastes what the report names).
#[must_use]
pub fn map_hooks(src_root: &Path) -> HookMap {
    let mut map = HookMap::default();
    for name in ["settings.json", "settings.local.json"] {
        let Some(hooks) = fs::read(src_root.join(name))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|value| value.get("hooks").cloned())
            .and_then(|hooks| hooks.as_object().cloned())
        else {
            continue;
        };
        for (event, entries) in hooks {
            let count = entries.as_array().map_or(0, Vec::len);
            let bucket = if JACK_HOOK_EVENTS.contains(&event.as_str()) {
                &mut map.mapped
            } else {
                &mut map.unmapped
            };
            match bucket.iter_mut().find(|(name, _)| *name == event) {
                Some((_, total)) => *total += count,
                None => bucket.push((event, count)),
            }
        }
    }
    map
}

/// One library directory the source's project layer holds (repair 3).
#[derive(Debug, Clone)]
pub struct Library {
    /// The directory name — the skill name.
    pub name: String,
    /// Where it lives in the source.
    pub path: PathBuf,
}

/// The skill-shaped directories under `<src_project>/libraries`, sorted (repair 3).
///
/// "Skill-shaped" is the same test the copy uses — a directory carrying `SKILL.md` — so a library
/// that is not a skill is not imported as one.
#[must_use]
pub fn libraries(src_project: &Path) -> Vec<Library> {
    let dir = src_project.join(LIBRARIES_DIR);
    source::entries(&dir)
        .into_iter()
        .filter(|path| path.is_dir() && path.join("SKILL.md").is_file())
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_string();
            Some(Library { name, path })
        })
        .collect()
}

/// What the pass did, as rows and notes for the one shared report.
#[derive(Debug, Default)]
pub struct Adopt {
    /// Item rows: adopted files, imported libraries, clashes.
    pub items: Vec<ItemReport>,
    /// Prose lines: the tool audit and the hook mapping — both computed from the SOURCE, so a dry
    /// run and a real run print the same ones.
    pub notes: Vec<String>,
    /// Where this run snapshotted the tree, for the caller to print on stderr.
    ///
    /// It is NOT a note: a note prints on stdout in both modes, and a snapshot only exists on a real
    /// run — which would make the two reports differ in length (spec §11.1(3)).
    pub snapshot: Option<PathBuf>,
    /// How many files this pass would write, or wrote.
    pub changed: usize,
}

/// One file the pass plans to rewrite.
struct Planned {
    destination: PathBuf,
    text: String,
    layer: Layer,
    category: &'static str,
    name: String,
    /// The tool-audit notes this file's rewrite produces.
    notes: Vec<String>,
}

/// The adopted form of one imported document, and the tool drops that produced it.
///
/// This is the WHOLE adoption transform in one place, because two callers must agree on it byte for
/// byte: the pass below, which writes it, and the copy, which has to recognise its own previous
/// output as `already current` on a re-run (without this, a second `takeover config` saw the adopted
/// bytes differ from the source it had just re-read and reported the file as `exists, kept` — exit 1
/// on a tree the previous run had already finished).
///
/// `text` is the document as the COPY would land it — already path-rewritten (§6) — so the pass
/// never reintroduces a source path the copy removed. `category` is `agents` or `skills`; only an
/// agent has `tools:` to audit.
#[must_use]
pub fn adopt_text(
    text: &str,
    category: &str,
    configured: &BTreeSet<String>,
    facts: Option<&str>,
) -> (String, Vec<(String, usize)>) {
    let mut out = swap_runtime_block(text);
    let mut dropped = Vec::new();
    if category == AGENTS_DIR {
        let (audited, audit_dropped) = audit_tools(&out, configured);
        out = audited;
        dropped = audit_dropped;
    }
    if let Some(facts) = facts {
        out = inject_facts(&out, facts);
    }
    (out, dropped)
}

/// Run the adoption pass over the layers a `config` run just copied (#759).
///
/// `targets` is `(destination root, layer)` — the same pairs the copy used, so a `--project-only`
/// run adopts only the project layer, and a `global_only` run only the config home.
///
/// # Errors
///
/// A message when a file cannot be read or written. A clash or a skip is a row, never an error.
pub fn run(
    src_user: &Path,
    src_project: Option<&Path>,
    jack_home: &Path,
    cwd: &Path,
    targets: &[(PathBuf, Layer)],
    dry_run: bool,
    force: bool,
) -> Result<Adopt, String> {
    let mut out = Adopt::default();
    let configured = configured_servers(jack_home, cwd);
    let facts = fs::read(
        cwd.join(jack_config::PROJECT_SETTINGS_DIR)
            .join(PROJECT_FACTS_FILE),
    )
    .ok()
    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    .filter(|text| !text.trim().is_empty());

    // Every byte this pass will write, collected first so the snapshot precedes the first write and
    // a dry run can print exactly the same plan.
    let mut plan: Vec<Planned> = Vec::new();

    for (dest_root, layer) in targets {
        let source_root = match layer {
            Layer::User => src_user,
            Layer::Project => match src_project {
                Some(src) => src,
                // No project source: nothing for this layer to adopt (the copy wrote nothing).
                None => continue,
            },
        };
        for category in [AGENTS_DIR, SKILLS_DIR] {
            for (relative, name) in adopted_entries(&source_root.join(category), category) {
                // The bytes the COPY lands: the source's own, with §6's path rewrite applied.
                // Adopting the raw source instead would put the source root back into the
                // destination the copy had just cleaned of it — so the rewrite comes FIRST, and
                // this pass only ever edits what the copy wrote.
                let raw = fs::read(source_root.join(category).join(&relative)).map_err(|e| {
                    format!(
                        "read {}: {e}",
                        source_root.join(category).join(&relative).display()
                    )
                })?;
                let original = String::from_utf8_lossy(
                    &crate::takeover::config_import::rewrite_paths(&raw, source_root, dest_root),
                )
                .into_owned();
                let (text, dropped) =
                    adopt_text(&original, category, &configured, facts.as_deref());
                let mut notes = Vec::new();
                for (server, count) in dropped {
                    notes.push(format!(
                        "agent {name}: {count} tool(s) from unconfigured server {server} \
                         removed — Jack has no such MCP server, so those tools never existed"
                    ));
                }
                if text == original {
                    // Already adopted: nothing to plan, and nothing to report as a drop.
                    continue;
                }
                let destination = dest_root.join(category).join(&relative);
                // Who owns the bytes on disk decides whether this pass may write (#759). The copy
                // has already run, so `exists` alone says nothing:
                //
                // * the adopted text is there — a previous run finished this file, so nothing to do;
                // * the pristine copy is there — the copy just landed it (`created` / `overwritten`),
                //   and adopting it is the whole point of this pass;
                // * anything else — the operator's own edited file, which the copy kept and reported
                //   as `exists, kept`. Writing here would make that row untrue (§3.5).
                let existing = fs::read(&destination)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                match existing {
                    Some(ref on_disk) if *on_disk == text => continue,
                    Some(ref on_disk) if *on_disk == original || force => {}
                    Some(_) => continue,
                    None => {}
                }
                plan.push(Planned {
                    destination,
                    text,
                    layer: *layer,
                    category: if category == AGENTS_DIR {
                        "agent"
                    } else {
                        "skill"
                    },
                    name,
                    notes,
                });
            }
        }
    }

    // Repair 3: libraries become project plugin skills. Only the project layer can hold them.
    if let Some(src_project) = src_project {
        adopt_libraries(src_project, cwd, dry_run, &mut out)?;
    }

    // Repair 4: report the hook mapping, naming what has no equivalent. Every source is read — a
    // project layer can wire an event the user layer never mentions.
    for src in [Some(src_user), src_project].into_iter().flatten() {
        out.notes.extend(map_hooks(src).notes());
    }

    if plan.is_empty() {
        if !out.changed_anything() {
            out.notes
                .push("adoption: nothing to change — this tree is already adopted".to_string());
        }
        return Ok(out);
    }

    // Repair 6: snapshot before the first write, so a wrong swap is one `cp` away from undone.
    if !dry_run {
        let snap = snapshot_dir(cwd);
        for planned in &plan {
            backup(cwd, &planned.destination, &snap)?;
        }
        out.snapshot = Some(snap);
    }

    for planned in plan {
        // Every planned file is written: a plan entry exists only because the adopted text differs
        // from the SOURCE bytes the copy just landed, and the copy rewrites the destination each
        // run. So a re-run reproduces the same tree rather than needing a "nothing to do" branch —
        // and a destination the copy refused was never planned in the first place.
        if !dry_run {
            if let Some(parent) = planned.destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            fs::write(&planned.destination, &planned.text)
                .map_err(|e| format!("write {}: {e}", planned.destination.display()))?;
        }
        out.changed += 1;
        out.notes.extend(planned.notes);
        out.items.push(ItemReport {
            category: planned.category,
            source: planned.destination.clone(),
            destination: planned.destination,
            action: Action::Overwrite,
            layer: Some(planned.layer),
            name: planned.name,
        });
    }
    Ok(out)
}

/// Import skill-shaped library directories into the project plugin's `skills/` (repair 3).
///
/// A name already taken — by a layer skill or by a different library — is a [`SkipReason::NameClash`]
/// row, never a silent overwrite.
fn adopt_libraries(
    src_project: &Path,
    cwd: &Path,
    dry_run: bool,
    out: &mut Adopt,
) -> Result<(), String> {
    let project_dir = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
    let dest_plugin = project_dir.join(PLUGIN_DIR).join(SKILLS_DIR);
    let layer_skills = project_dir.join(SKILLS_DIR);
    // #882: a skill the loader serves LIVE answers to its name just as a copied one would, so a
    // library of that name would shadow it — the same clash, one layer out. Without this a source
    // skill no longer copied here would quietly stop being a clash at all.
    let live = crate::skills::live_skill_dirs(
        cwd,
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .as_deref(),
    );

    for library in libraries(src_project) {
        let dest = dest_plugin.join(&library.name);
        if layer_skills.join(&library.name).is_dir()
            || live.iter().any(|root| {
                root.join(&library.name)
                    .join(jack_skills::SKILL_FILE)
                    .is_file()
            })
            || (dest.is_dir() && !same_skill(&library.path, &dest))
        {
            out.items.push(ItemReport {
                category: "skill",
                source: library.path,
                destination: dest,
                action: Action::Skip(SkipReason::NameClash),
                layer: Some(Layer::Project),
                name: library.name,
            });
            continue;
        }
        let created = !dest.is_dir();
        if !dry_run {
            copy_tree(&library.path, &dest)?;
        }
        out.changed += usize::from(created);
        out.items.push(ItemReport {
            category: "skill",
            source: library.path,
            destination: dest,
            action: if created {
                Action::Create
            } else {
                Action::Skip(SkipReason::AlreadyCurrent)
            },
            layer: Some(Layer::Project),
            name: library.name,
        });
    }
    Ok(())
}

impl Adopt {
    /// Whether anything at all was planned, written or reported.
    #[must_use]
    pub fn changed_anything(&self) -> bool {
        self.changed > 0 || !self.items.is_empty()
    }

    /// Fold this pass into the run's report, so both surfaces render one list.
    pub fn absorb(self, report: &mut Report) {
        report.items.extend(self.items);
        report.notes.extend(self.notes);
    }
}

/// The `agent`/`skill` entries under `base` the pass edits, as `(path relative to base, name)`.
///
/// An agent is a flat `<name>.md`; a skill is a directory carrying `SKILL.md`, named by its DIRECTORY
/// (#743) — printing `SKILL.md` would name the file every skill shares instead of the skill.
fn adopted_entries(base: &Path, category: &str) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for path in source::entries(base) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if category == AGENTS_DIR {
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                out.push((PathBuf::from(name), name.to_string()));
            }
        } else if path.is_dir() && path.join("SKILL.md").is_file() {
            out.push((PathBuf::from(name).join("SKILL.md"), name.to_string()));
        }
    }
    out
}

/// Whether `dest` already holds exactly this library, so a re-run imports nothing.
fn same_skill(src: &Path, dest: &Path) -> bool {
    match (
        fs::read(src.join("SKILL.md")),
        fs::read(dest.join("SKILL.md")),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Copy a library directory, so `bin/` and `references/` travel with it (repair 3).
fn copy_tree(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    for entry in source::entries(src) {
        let Some(name) = entry.file_name() else {
            continue;
        };
        let target = dest.join(name);
        if entry.is_dir() {
            copy_tree(&entry, &target)?;
        } else if entry.is_file() {
            let bytes = fs::read(&entry).map_err(|e| format!("read {}: {e}", entry.display()))?;
            fs::write(&target, bytes).map_err(|e| format!("write {}: {e}", target.display()))?;
        }
    }
    Ok(())
}

/// The directory this run's snapshot goes in, under `<cwd>/.jack`.
fn snapshot_dir(cwd: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    cwd.join(jack_config::PROJECT_SETTINGS_DIR)
        .join(format!("adoption-snapshot-{stamp}"))
}

/// Copy `path` into the snapshot, preserving its path under `<cwd>/.jack`.
///
/// A destination that does not exist yet (this run would create it) has nothing to back up, and that
/// is not a failure.
fn backup(cwd: &Path, path: &Path, snapshot: &Path) -> Result<(), String> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(());
    };
    let base = cwd.join(jack_config::PROJECT_SETTINGS_DIR);
    let relative = path.strip_prefix(&base).unwrap_or(path);
    let target = snapshot.join(relative);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(&target, bytes).map_err(|e| format!("write {}: {e}", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real pre-adoption shape, trimmed: marker comment, its `##` section, then the agent.
    const AGENT: &str = "\
---
name: example
tools: Read, Edit, mcp__pgsql-acme__query, mcp__absent__do, mcp__absent__see
---

<!-- RUNTIME-MODE: do not remove; read before acting -->
## Runtime mode — decide before acting
There are **three** runtimes. Only one has no direct access and must delegate to a live
session (ListAgents + SendMessage). Decide from your config path.

**In every runtime, unchanged:** no mutating DB operation without confirmation.

## Canonical procedure

You are the example specialist; the procedure follows this heading.
";

    #[test]
    fn the_runtime_block_is_swapped_and_the_real_prose_survives() {
        let out = swap_runtime_block(AGENT);
        assert!(out.contains("you run in Jack"), "got {out}");
        assert!(
            !out.contains("ListAgents + SendMessage"),
            "the delegation phrasing must be gone: {out}"
        );
        assert!(
            out.contains("## Canonical procedure"),
            "the next section survives the swap: {out}"
        );
        assert!(
            out.contains("You are the example specialist; the procedure follows this heading."),
            "the document's own prose is untouched: {out}"
        );
        assert!(
            out.starts_with("---\nname: example"),
            "frontmatter kept: {out}"
        );
    }

    #[test]
    fn swapping_twice_is_the_same_as_swapping_once() {
        let once = swap_runtime_block(AGENT);
        assert_eq!(once, swap_runtime_block(&once), "a re-run must not grow it");
    }

    #[test]
    fn a_document_with_no_block_is_untouched() {
        let plain = "---\nname: x\n---\n\nJust prose, nothing to delegate.\n";
        assert_eq!(swap_runtime_block(plain), plain);
    }

    #[test]
    fn an_explicit_close_marker_ends_the_block() {
        let text = "<!-- RUNTIME-MODE -->\n## Runtime mode\nold\n<!-- /RUNTIME-MODE -->\n\nafter\n";
        let out = swap_runtime_block(text);
        assert!(
            out.contains("after"),
            "prose after the close survives: {out}"
        );
        assert!(out.contains("you run in Jack"));
    }

    #[test]
    fn the_whole_section_body_is_replaced_not_just_its_heading() {
        let out = swap_runtime_block(AGENT);
        assert!(out.contains("<!-- RUNTIME-MODE (Jack adoption)"));
        assert!(
            !out.contains("There are **three** runtimes"),
            "the section body went with the heading: {out}"
        );
    }

    /// A document whose runtime block is the LAST thing in it: the swap still happens, to EOF.
    #[test]
    fn a_block_at_end_of_file_is_still_swapped() {
        let text = "---\nname: x\n---\n\n<!-- RUNTIME-MODE -->\n## Runtime mode\nold rules\n";
        let out = swap_runtime_block(text);
        assert!(out.contains("you run in Jack"), "got {out}");
        assert!(!out.contains("old rules"), "got {out}");
    }

    #[test]
    fn a_built_in_tool_has_no_server() {
        assert_eq!(mcp_server_of("Read"), None);
        assert_eq!(mcp_server_of("mcp__pgsql-acme__query"), Some("pgsql-acme"));
        assert_eq!(mcp_server_of("mcp__no-separator"), None);
    }

    #[test]
    fn tools_from_an_unconfigured_server_are_dropped_and_counted() {
        let configured: BTreeSet<String> = ["pgsql-acme".to_string()].into_iter().collect();
        let (out, dropped) = audit_tools(AGENT, &configured);
        assert_eq!(
            dropped,
            vec![("absent".to_string(), 2)],
            "one row per server"
        );
        assert!(
            out.contains("tools: Read, Edit, mcp__pgsql-acme__query"),
            "the configured server and the built-ins survive: {out}"
        );
        assert!(
            !out.contains("mcp__absent__"),
            "both tools of the missing server are gone: {out}"
        );
    }

    #[test]
    fn an_agent_with_every_server_configured_is_unchanged() {
        let configured: BTreeSet<String> = ["pgsql-acme".to_string(), "absent".to_string()]
            .into_iter()
            .collect();
        let (out, dropped) = audit_tools(AGENT, &configured);
        assert!(dropped.is_empty());
        assert_eq!(out, AGENT, "nothing to remove means nothing is rewritten");
    }

    #[test]
    fn a_document_without_frontmatter_is_not_audited() {
        let configured: BTreeSet<String> = BTreeSet::new();
        let (out, dropped) = audit_tools("# no frontmatter\n", &configured);
        assert!(dropped.is_empty());
        assert_eq!(out, "# no frontmatter\n");
    }

    #[test]
    fn facts_are_injected_once_and_refreshed_in_place() {
        let first = inject_facts(AGENT, "repo: /w/proj\nbranch: main\n");
        assert!(first.contains(FACTS_OPEN), "the block is marked: {first}");
        assert!(first.contains("repo: /w/proj"));
        assert_eq!(
            inject_facts(&first, "repo: /w/proj\nbranch: main\n"),
            first,
            "an unchanged block is a no-op"
        );
        let refreshed = inject_facts(&first, "repo: /w/other\n");
        assert!(refreshed.contains("repo: /w/other"));
        assert!(
            !refreshed.contains("repo: /w/proj"),
            "the old facts are replaced, not stacked: {refreshed}"
        );
        assert_eq!(
            refreshed.matches(FACTS_OPEN).count(),
            1,
            "exactly one block survives"
        );
    }

    #[test]
    fn the_hook_map_names_what_has_no_equivalent() {
        let scratch = std::env::temp_dir().join(format!("jack-759-hooks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir_all(&scratch).expect("scratch");
        fs::write(
            scratch.join("settings.local.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"","hooks":[{"type":"command","command":"x"}]}],
                "PreCompact":[{"matcher":"","hooks":[{"type":"command","command":"y"}]}]}}"#,
        )
        .expect("write");
        let map = map_hooks(&scratch);
        let _ = fs::remove_dir_all(&scratch);

        assert_eq!(map.mapped.len(), 1);
        assert_eq!(map.mapped[0].0, "PreToolUse");
        assert_eq!(map.unmapped.len(), 1);
        assert_eq!(map.unmapped[0].0, "PreCompact");
        let notes = map.notes();
        assert!(
            notes.iter().any(|n| n.contains("NO Jack equivalent")),
            "an unmapped hook is named, never dropped: {notes:?}"
        );
    }

    #[test]
    fn a_library_without_skill_md_is_not_skill_shaped() {
        let scratch = std::env::temp_dir().join(format!("jack-759-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir_all(scratch.join("libraries/real")).expect("dir");
        fs::write(scratch.join("libraries/real/SKILL.md"), "# real\n").expect("write");
        fs::create_dir_all(scratch.join("libraries/not-a-skill")).expect("dir");

        let found = libraries(&scratch);
        let _ = fs::remove_dir_all(&scratch);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "real");
    }

    /// A skill is named by its directory, and its row points at `SKILL.md` — one row per skill, and
    /// two skills never render identically (#743).
    #[test]
    fn a_skill_entry_is_named_by_its_directory() {
        let scratch = std::env::temp_dir().join(format!("jack-759-named-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir_all(scratch.join("skills/alpha")).expect("dir");
        fs::write(scratch.join("skills/alpha/SKILL.md"), "# alpha\n").expect("write");
        fs::create_dir_all(scratch.join("skills/beta")).expect("dir");
        fs::write(scratch.join("skills/beta/SKILL.md"), "# beta\n").expect("write");

        let found = adopted_entries(&scratch.join("skills"), SKILLS_DIR);
        let _ = fs::remove_dir_all(&scratch);
        let names: Vec<&str> = found.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        assert_eq!(
            found[0].0,
            PathBuf::from("alpha").join("SKILL.md"),
            "the path is the file, the name is the skill"
        );
    }
}
